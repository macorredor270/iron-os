//! `JSON.parse` and `JSON.stringify`, with every option of the language.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};
use core::fmt::Write;

use crate::JsError;
use crate::stdlib::argument;
use crate::units::Text;
use crate::value::{Attr, ObjId, Object, Value};
use crate::vm::{Engine, NativeFn};

type Res = Result<Value, JsError>;

/// Deeper data would exhaust the native stack.
/// A proxy may claim any length.
const MAX_PROXY_LENGTH: usize = 1_000_000;
const MAX_DEPTH: usize = 200;

pub const STATICS: &[(&str, NativeFn)] = &[
    ("parse", parse),
    ("stringify", stringify),
    ("rawJSON", raw_json),
    ("isRawJSON", is_raw_json),
];

// ------------------------------------------------------------------ stringify

pub fn write_string(text: &str, out: &mut String) {
    out.reserve(text.len() + 2);
    out.push('"');
    let mut done = 0;
    for (at, byte) in text.bytes().enumerate() {
        // Controls, quotes, and the lead byte of half a pair; the rest is
        // copied in runs.
        if byte >= 0x20 && byte != b'"' && byte != b'\\' && byte != 0xf4 {
            continue;
        }
        let Some(character) = text.get(at..).and_then(|rest| rest.chars().next()) else {
            continue;
        };
        let code = crate::units::code_of(character);
        if byte == 0xf4 && code == u32::from(character) {
            continue;
        }
        out.push_str(&text[done..at]);
        done = at + character.len_utf8();
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            _ => out.push_str(&format!("\\u{code:04x}")),
        }
    }
    out.push_str(&text[done..]);
    out.push('"');
}

struct Writer {
    out: String,
    /// The function that may replace each value, or `undefined`.
    replacer: Value,
    /// The only keys to write, when the replacer is a list.
    allowed: Option<Vec<String>>,
    gap: String,
    path: Vec<ObjId>,
}

impl Writer {
    fn new_line(&mut self) {
        if !self.gap.is_empty() {
            self.out.push('\n');
            for _ in 0..self.path.len() {
                self.out.push_str(&self.gap);
            }
        }
    }

    /// Writes anything that is not an object; false when it has no JSON form.
    fn write_primitive(&mut self, engine: &Engine, value: Value) -> Result<bool, JsError> {
        match &value {
            Value::Undefined | Value::Tdz => Ok(false),
            Value::BigInt(_) => Err(JsError::new(
                "TypeError: Do not know how to serialize a BigInt",
                0,
                0,
            )),
            Value::Number(number) if !number.is_finite() => {
                self.out.push_str("null");
                Ok(true)
            }
            // A whole number needs no text of its own.
            Value::Number(number) if *number == (*number as i64) as f64 && number.abs() < 1e15 => {
                let _ = write!(self.out, "{}", *number as i64);
                Ok(true)
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {
                self.out.push_str(&value.to_js_string(engine.heap()));
                Ok(true)
            }
            Value::Str(text) => {
                write_string(text, &mut self.out);
                Ok(true)
            }
            Value::Object(_) => Ok(false),
        }
    }

    /// Writes `holder[key]`; false when it has no JSON form.
    fn write(
        &mut self,
        engine: &mut Engine,
        holder: &Value,
        key: &str,
        value: Value,
    ) -> Result<bool, JsError> {
        let mut value = value;
        if matches!(value, Value::Object(_) | Value::BigInt(_)) {
            let method = engine.read_known(&value, crate::known::Known::ToJson)?;
            if method.typeof_str(engine.heap()) == "function" {
                value = engine.call_function(method, value, vec![Value::str(key)])?;
            }
        }
        if !matches!(self.replacer, Value::Undefined) {
            let args = vec![Value::str(key), value];
            value = engine.call_function(self.replacer.clone(), holder.clone(), args)?;
        }
        let Value::Object(id) = value else {
            return self.write_primitive(engine, value);
        };
        if let Some(text) = raw_text(engine, id) {
            self.out.push_str(&text);
            return Ok(true);
        }
        if let Some(primitive) = engine.heap().primitive_of(id) {
            // `new String('a')` and its family: what they convert to is written.
            let primitive = match primitive {
                Value::Str(_) => Value::Str(engine.text_of(&value)?.into()),
                Value::Number(_) => Value::Number(engine.number_of(&value)?),
                other => other,
            };
            return self.write_primitive(engine, primitive);
        }
        let is_array = match engine.heap().get(id) {
            Some(Object::Array(_)) => !engine.heap().is_arguments(id),
            Some(Object::Function { .. } | Object::Native { .. } | Object::Symbol { .. }) => {
                return Ok(false);
            }
            Some(Object::Proxy { .. }) => engine.heap().is_array_or_proxy(id),
            _ => false,
        };
        if self.path.contains(&id) {
            return Err(JsError::new(
                "TypeError: Converting circular structure to JSON",
                0,
                0,
            ));
        }
        if self.path.len() >= MAX_DEPTH {
            return Err(JsError::new("RangeError: JSON nested too deeply", 0, 0));
        }
        self.path.push(id);
        let mut first = true;
        if is_array {
            self.out.push('[');
            let length = match engine.heap().array_elements(id) {
                Some(list) => list.len(),
                // A proxy answers through its traps.
                None => {
                    let length = engine.read_known(&value, crate::known::Known::Length)?;
                    let length = engine.number_of(&length)? as usize;
                    length.min(MAX_PROXY_LENGTH)
                }
            };
            for index in 0..length {
                if !first {
                    self.out.push(',');
                }
                first = false;
                self.new_line();
                // A plain element is read without looking it up by name.
                let stored = match engine.heap().get(id) {
                    Some(Object::Array(elements)) => elements.get(index),
                    _ => None,
                };
                let element = match stored {
                    Some(element) if *element != Value::Tdz => element.clone(),
                    _ => engine.read(&value, &format!("{index}"))?,
                };
                // Only a hook sees the key, and a primitive has none of its own.
                let hooked = matches!(element, Value::Object(_) | Value::BigInt(_))
                    || !matches!(self.replacer, Value::Undefined);
                let key = if hooked {
                    format!("{index}")
                } else {
                    String::new()
                };
                if !self.write(engine, &value, &key, element)? {
                    self.out.push_str("null");
                }
            }
        } else {
            self.out.push('{');
            let keys = match &self.allowed {
                Some(keys) => keys.clone(),
                None => engine.keys_of(id)?,
            };
            for key in keys {
                let start = self.out.len();
                if !first {
                    self.out.push(',');
                }
                self.new_line();
                write_string(&key, &mut self.out);
                self.out
                    .push_str(if self.gap.is_empty() { ":" } else { ": " });
                let member = engine.read(&value, &key)?;
                if self.write(engine, &value, &key, member)? {
                    first = false;
                } else {
                    self.out.truncate(start);
                }
            }
        }
        self.path.pop();
        if !first {
            self.new_line();
        }
        self.out.push(if is_array { ']' } else { '}' });
        Ok(true)
    }
}

fn stringify(engine: &mut Engine, _this: Value, args: &[Value]) -> Res {
    let mut writer = Writer {
        out: String::new(),
        replacer: Value::Undefined,
        allowed: None,
        gap: String::new(),
        path: Vec::new(),
    };
    let replacer = argument(args, 1);
    if replacer.typeof_str(engine.heap()) == "function" {
        writer.replacer = replacer;
    } else if let Value::Object(id) = replacer
        && engine.heap().is_array_or_proxy(id)
    {
        let mut keys: Vec<String> = Vec::new();
        let length = crate::array::length_of(engine, &replacer)?.min(MAX_PROXY_LENGTH);
        for index in 0..length {
            let item = engine.read(&replacer, &format!("{index}"))?;
            // Only strings and numbers, plain or wrapped, name a property.
            let named = match &item {
                Value::Object(id) => matches!(
                    engine.heap().primitive_of(*id),
                    Some(Value::Str(_) | Value::Number(_))
                ),
                other => matches!(other, Value::Str(_) | Value::Number(_)),
            };
            if named {
                let key = engine.text_of(&item)?;
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        writer.allowed = Some(keys);
    }
    let mut gap = argument(args, 2);
    if let Value::Object(id) = gap {
        gap = match engine.heap().primitive_of(id) {
            Some(Value::Number(_)) => Value::Number(engine.number_of(&gap)?),
            Some(Value::Str(_)) => Value::Str(engine.text_of(&gap)?.into()),
            _ => Value::Undefined,
        };
    }
    writer.gap = match gap {
        Value::Number(count) => " ".repeat(count.clamp(0.0, 10.0) as usize),
        Value::Str(text) => text.chars().take(10).collect(),
        _ => String::new(),
    };
    let value = argument(args, 0);
    let holder = Value::Object(engine.heap_mut().alloc_plain());
    if let Value::Object(id) = holder {
        engine.heap_mut().set_property(id, "", value.clone());
    }
    Ok(if writer.write(engine, &holder, "", value)? {
        Value::str(&writer.out)
    } else {
        Value::Undefined
    })
}

// ------------------------------------------------------------------- rawJSON

/// The text of an object made by `JSON.rawJSON`.
fn raw_text(engine: &Engine, id: ObjId) -> Option<Text> {
    // Sealed, so that an ordinary object with such a name is not taken for one.
    if !engine.heap().sealed.contains(&id) {
        return None;
    }
    match engine.heap().get(id) {
        Some(Object::Plain(plain)) => match plain.props.get("$raw")?.1 {
            Value::Str(text) => Some(text.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn raw_json(engine: &mut Engine, _this: Value, args: &[Value]) -> Res {
    let text = engine.text_of(&argument(args, 0))?;
    let space = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
    let bytes = text.as_bytes();
    // One primitive, with nothing around it.
    if bytes
        .first()
        .is_none_or(|b| space(b) || matches!(b, b'{' | b'['))
        || bytes.last().is_some_and(space)
    {
        return Err(JsError::new("SyntaxError: not a JSON primitive", 0, 0));
    }
    let mut parser = Parser {
        text: &text,
        at: 0,
        depth: 0,
        records: None,
    };
    parser.value(engine)?;
    if parser.at != text.len() {
        return Err(parser.error());
    }
    let id = engine.heap_mut().alloc_plain();
    let value = Value::str(&text);
    let heap = engine.heap_mut();
    heap.set_prototype(id, None);
    heap.set_hidden_property(id, "$raw", value.clone());
    heap.define(id, "rawJSON", value, Attr::frozen());
    heap.sealed.insert(id);
    Ok(Value::Object(id))
}

fn is_raw_json(engine: &mut Engine, _this: Value, args: &[Value]) -> Res {
    let raw = matches!(argument(args, 0), Value::Object(id) if raw_text(engine, id).is_some());
    Ok(Value::Bool(raw))
}

// ---------------------------------------------------------------------- parse

struct Parser<'a> {
    text: &'a str,
    at: usize,
    depth: usize,
    /// What was read where, kept only when there is a reviver to tell.
    records: Option<Vec<Record<'a>>>,
}

struct Record<'a> {
    /// The name in the object around, if it is one.
    key: String,
    value: Value,
    source: &'a str,
    members: Vec<Record<'a>>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_spaces(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn error(&self) -> JsError {
        let message = match self
            .text
            .get(self.at..)
            .and_then(|rest| rest.chars().next())
        {
            Some(found) => format!(
                "SyntaxError: Unexpected token '{found}' in JSON at position {}",
                self.at
            ),
            None => String::from("SyntaxError: Unexpected end of JSON input"),
        };
        JsError::new(message, 0, 0)
    }

    fn take(&mut self, wanted: u8) -> bool {
        let found = self.peek() == Some(wanted);
        self.at += usize::from(found);
        found
    }

    fn digits(&mut self) -> Result<(), JsError> {
        let start = self.at;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
        if self.at == start {
            return Err(self.error());
        }
        Ok(())
    }

    fn number(&mut self) -> Res {
        let start = self.at;
        self.take(b'-');
        if !self.take(b'0') {
            self.digits()?;
        }
        if self.take(b'.') {
            self.digits()?;
        }
        if self.take(b'e') || self.take(b'E') {
            let _ = self.take(b'+') || self.take(b'-');
            self.digits()?;
        }
        let digits = &self.text[start..self.at];
        // Up to fifteen digits are exact as an integer.
        if digits.len() <= 15
            && !digits.contains(['.', 'e', 'E'])
            && digits != "-0"
            && let Ok(number) = digits.parse::<i64>()
        {
            return Ok(Value::Number(number as f64));
        }
        digits.parse().map(Value::Number).map_err(|_| self.error())
    }

    fn unit(&mut self) -> Result<u32, JsError> {
        let code = self
            .text
            .get(self.at..self.at + 4)
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|digits| u32::from_str_radix(digits, 16).ok())
            .ok_or_else(|| self.error())?;
        self.at += 4;
        Ok(code)
    }

    fn string(&mut self) -> Result<Cow<'a, str>, JsError> {
        if !self.take(b'"') {
            return Err(self.error());
        }
        let text: &'a str = self.text;
        let mut out = String::new();
        loop {
            let start = self.at;
            while !matches!(self.peek(), None | Some(b'"' | b'\\' | 0..0x20)) {
                self.at += 1;
            }
            let run = &text[start..self.at];
            if self.take(b'"') {
                // Without escapes the text is used where it is.
                if out.is_empty() {
                    return Ok(Cow::Borrowed(run));
                }
                out.push_str(run);
                return Ok(Cow::Owned(out));
            }
            out.push_str(run);
            if !self.take(b'\\') {
                return Err(self.error());
            }
            let escape = self.peek().ok_or_else(|| self.error())?;
            self.at += 1;
            out.push(match escape {
                b'"' | b'\\' | b'/' => escape as char,
                b'n' => '\n',
                b't' => '\t',
                b'r' => '\r',
                b'b' => '\u{8}',
                b'f' => '\u{c}',
                b'u' => {
                    let mut code = self.unit()?;
                    if (0xD800..0xDC00).contains(&code)
                        && self.text.as_bytes()[self.at..].starts_with(b"\\u")
                    {
                        let mark = self.at;
                        self.at += 2;
                        let low = self.unit()?;
                        if (0xDC00..0xE000).contains(&low) {
                            code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                        } else {
                            self.at = mark;
                        }
                    }
                    crate::units::from_code(code)
                }
                _ => {
                    self.at -= 1;
                    return Err(self.error());
                }
            });
        }
    }

    fn word(&mut self, word: &str, value: Value) -> Res {
        for byte in word.bytes() {
            if !self.take(byte) {
                return Err(self.error());
            }
        }
        Ok(value)
    }

    fn value(&mut self, engine: &mut Engine) -> Res {
        self.skip_spaces();
        let start = self.at;
        let mark = self.records.as_ref().map_or(0, Vec::len);
        let value = match self.peek() {
            Some(b'"') => match self.string()? {
                Cow::Borrowed(text) => Value::str(text),
                Cow::Owned(text) => Value::Str(text.into()),
            },
            Some(b'-' | b'0'..=b'9') => self.number()?,
            Some(b't') => self.word("true", Value::Bool(true))?,
            Some(b'f') => self.word("false", Value::Bool(false))?,
            Some(b'n') => self.word("null", Value::Null)?,
            Some(open @ (b'[' | b'{')) => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(JsError::new("RangeError: JSON nested too deeply", 0, 0));
                }
                self.at += 1;
                let value = if open == b'[' {
                    self.array(engine)?
                } else {
                    self.object(engine)?
                };
                self.depth -= 1;
                value
            }
            _ => return Err(self.error()),
        };
        if let Some(records) = &mut self.records {
            let members = records.split_off(mark);
            records.push(Record {
                key: String::new(),
                value: value.clone(),
                source: &self.text[start..self.at],
                members,
            });
        }
        self.skip_spaces();
        Ok(value)
    }

    fn array(&mut self, engine: &mut Engine) -> Res {
        let mut items = Vec::new();
        self.skip_spaces();
        if !self.take(b']') {
            loop {
                items.push(self.value(engine)?);
                if self.take(b']') {
                    break;
                }
                if !self.take(b',') {
                    return Err(self.error());
                }
            }
        }
        Ok(Value::Object(engine.heap_mut().alloc_array(items)))
    }

    fn object(&mut self, engine: &mut Engine) -> Res {
        let id = engine.heap_mut().alloc_plain();
        self.skip_spaces();
        if !self.take(b'}') {
            loop {
                self.skip_spaces();
                let key = self.string()?;
                self.skip_spaces();
                if !self.take(b':') {
                    return Err(self.error());
                }
                let value = self.value(engine)?;
                if let Some(record) = self.records.as_mut().and_then(|list| list.last_mut()) {
                    record.key = String::from(&*key);
                }
                engine.heap_mut().define(id, &key, value, Attr::data());
                if self.take(b'}') {
                    break;
                }
                if !self.take(b',') {
                    return Err(self.error());
                }
            }
        }
        Ok(Value::Object(id))
    }
}

/// Runs the reviver from the leaves up; `undefined` removes a member.
/// `record` is what the text said here, while the value is still the parsed one.
fn revive(
    engine: &mut Engine,
    reviver: &Value,
    holder: &Value,
    key: &str,
    record: Option<&Record>,
    depth: usize,
) -> Res {
    if depth > MAX_DEPTH {
        return Err(JsError::new("RangeError: JSON nested too deeply", 0, 0));
    }
    let value = engine.read(holder, key)?;
    let record = record.filter(|record| same(&record.value, &value));
    let context = engine.heap_mut().alloc_plain();
    if let Value::Object(id) = value {
        let members = record.map_or(&[][..], |record| &record.members);
        if engine.heap().is_array_or_proxy(id) {
            let length = crate::array::length_of(engine, &value)?.min(MAX_PROXY_LENGTH);
            for index in 0..length {
                let name = format!("{index}");
                let member = members.get(index);
                revive_member(engine, reviver, id, &name, member, depth)?;
            }
        } else {
            // A repeated name keeps the last one, as the object does.
            let named: BTreeMap<&str, &Record> = members
                .iter()
                .map(|member| (member.key.as_str(), member))
                .collect();
            for name in engine.keys_of(id)? {
                let member = named.get(name.as_str()).copied();
                revive_member(engine, reviver, id, &name, member, depth)?;
            }
        }
    } else if let Some(record) = record {
        let source = Value::str(record.source);
        engine.heap_mut().set_property(context, "source", source);
    }
    engine.call_function(
        reviver.clone(),
        holder.clone(),
        vec![Value::str(key), value, Value::Object(context)],
    )
}

fn revive_member(
    engine: &mut Engine,
    reviver: &Value,
    id: ObjId,
    name: &str,
    record: Option<&Record>,
    depth: usize,
) -> Result<(), JsError> {
    // A refusal is ignored; an exception is not.
    match revive(engine, reviver, &Value::Object(id), name, record, depth + 1)? {
        Value::Undefined => {
            let done = engine.delete(id, name);
            done.map_err(|unwind| engine.js_error(unwind))?;
        }
        new => {
            crate::array::try_create_data(engine, id, name, new)?;
        }
    }
    Ok(())
}

/// `SameValue`, for what a parsed value can be.
fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.to_bits() == b.to_bits(),
        _ => left == right,
    }
}

fn parse(engine: &mut Engine, _this: Value, args: &[Value]) -> Res {
    let text = engine.text_of(&argument(args, 0))?;
    let reviver = argument(args, 1);
    let revived = reviver.typeof_str(engine.heap()) == "function";
    let mut parser = Parser {
        text: &text,
        at: 0,
        depth: 0,
        records: revived.then(Vec::new),
    };
    let value = parser.value(engine)?;
    if parser.at != text.len() {
        return Err(parser.error());
    }
    if !revived {
        return Ok(value);
    }
    let record = parser.records.and_then(|mut records| records.pop());
    let id = engine.heap_mut().alloc_plain();
    engine.heap_mut().set_property(id, "", value);
    revive(engine, &reviver, &Value::Object(id), "", record.as_ref(), 0)
}
