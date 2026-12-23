//! Nivel 5: la biblioteca estándar, escrita desde cero sobre la VM.
//!
//! Nada de esto usa `std`: los métodos son funciones nativas que reciben el
//! `this` de la llamada y trabajan sobre el [`Heap`]. Las cadenas se indexan por
//! carácter (no por unidad UTF-16), igual que el resto del motor.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::JsError;
use crate::math;
use crate::value::{Attr, ObjId, Object, PlainObject, Value};
use crate::vm::{Engine, NativeFn};

// ---------------------------------------------------------------- utilidades

fn argument(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

fn number_argument(
    engine: &Engine,
    args: &[Value],
    index: usize,
    default: f64,
) -> Result<f64, JsError> {
    match args.get(index) {
        None | Some(Value::Undefined) => Ok(default),
        Some(value) => value.to_number(engine.heap()),
    }
}

fn text_argument(engine: &Engine, args: &[Value], index: usize) -> String {
    match args.get(index) {
        None => String::new(),
        Some(value) => value.to_js_string(engine.heap()),
    }
}

fn array_this(engine: &Engine, this: &Value) -> Result<ObjId, JsError> {
    match this {
        Value::Object(id) if matches!(engine.heap().get(*id), Some(Object::Array(_))) => Ok(*id),
        _ => Err(JsError::new("not an array", 0, 0)),
    }
}

fn string_this(engine: &Engine, this: &Value) -> Result<String, JsError> {
    match this {
        Value::Str(text) => Ok(text.to_string()),
        Value::Object(id) => match engine.heap().primitive_of(*id) {
            Some(Value::Str(text)) => Ok(text.to_string()),
            _ => Err(JsError::new("not a string", 0, 0)),
        },
        _ => Err(JsError::new("not a string", 0, 0)),
    }
}

fn make_array(engine: &mut Engine, values: Vec<Value>) -> Value {
    let id = engine.heap_mut().alloc_array(values);
    Value::Object(id)
}

fn native_object(engine: &mut Engine, name: &str, function: NativeFn) -> Value {
    let id = engine.heap_mut().alloc(Object::Native {
        name: String::from(name),
        function,
        props: Vec::new(),
    });
    Value::Object(id)
}

fn clamp_index(index: i64, length: usize, fallback: i64) -> usize {
    let index = if index < 0 {
        index + length as i64
    } else {
        index
    };
    if index < 0 {
        fallback.max(0) as usize
    } else {
        (index as usize).min(length)
    }
}

// ------------------------------------------------------------------- arrays

fn array_push(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap_mut().array_mut(id).expect("array");
    elements.extend(args.iter().cloned());
    Ok(Value::Number(elements.len() as f64))
}

fn array_pop(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap_mut().array_mut(id).expect("array");
    Ok(elements.pop().unwrap_or(Value::Undefined))
}

fn array_shift(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap_mut().array_mut(id).expect("array");
    if elements.is_empty() {
        return Ok(Value::Undefined);
    }
    Ok(elements.remove(0))
}

fn array_unshift(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap_mut().array_mut(id).expect("array");
    for (index, value) in args.iter().enumerate() {
        elements.insert(index, value.clone());
    }
    Ok(Value::Number(elements.len() as f64))
}

fn array_join(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let separator = match args.first() {
        None | Some(Value::Undefined) => String::from(","),
        Some(value) => value.to_js_string(engine.heap()),
    };
    let mut text = String::new();
    for (index, value) in elements.iter().enumerate() {
        if index > 0 {
            text.push_str(&separator);
        }
        if !value.is_nullish() {
            text.push_str(&value.to_js_string(engine.heap()));
        }
    }
    Ok(Value::str(&text))
}

fn array_slice(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let length = elements.len();
    let start = number_argument(engine, args, 0, 0.0)? as i64;
    let end = number_argument(engine, args, 1, length as f64)? as i64;
    let start = clamp_index(start, length, 0);
    let end = clamp_index(end, length, 0).max(start);
    Ok(make_array(engine, elements[start..end].to_vec()))
}

fn array_index_of(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let needle = argument(args, 0);
    for (index, value) in elements.iter().enumerate() {
        if crate::value::strict_equals(value, &needle) {
            return Ok(Value::Number(index as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

fn array_includes(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let needle = argument(args, 0);
    Ok(Value::Bool(
        elements
            .iter()
            .any(|value| crate::value::strict_equals(value, &needle)),
    ))
}

fn array_reverse(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap_mut().array_mut(id).expect("array");
    elements.reverse();
    Ok(Value::Object(id))
}

fn array_concat(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let mut result = engine.heap().array_elements(id).unwrap_or_default();
    for value in args {
        match value {
            Value::Object(other) if matches!(engine.heap().get(*other), Some(Object::Array(_))) => {
                result.extend(engine.heap().array_elements(*other).unwrap_or_default());
            }
            other => result.push(other.clone()),
        }
    }
    Ok(make_array(engine, result))
}

fn array_map(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let callback = argument(args, 0);
    let mut result = Vec::with_capacity(elements.len());
    for (index, value) in elements.iter().enumerate() {
        let mapped = engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![value.clone(), Value::Number(index as f64)],
        )?;
        result.push(mapped);
    }
    Ok(make_array(engine, result))
}

fn array_filter(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let callback = argument(args, 0);
    let mut result = Vec::new();
    for (index, value) in elements.iter().enumerate() {
        let keep = engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![value.clone(), Value::Number(index as f64)],
        )?;
        if keep.truthy() {
            result.push(value.clone());
        }
    }
    Ok(make_array(engine, result))
}

fn array_for_each(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let callback = argument(args, 0);
    for (index, value) in elements.iter().enumerate() {
        engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![value.clone(), Value::Number(index as f64)],
        )?;
    }
    Ok(Value::Undefined)
}

fn array_reduce(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let callback = argument(args, 0);
    let mut index = 0;
    let mut accumulator = match args.get(1) {
        Some(value) => value.clone(),
        None => {
            if elements.is_empty() {
                return Err(JsError::new(
                    "reduce of empty array with no initial value",
                    0,
                    0,
                ));
            }
            index = 1;
            elements[0].clone()
        }
    };
    while index < elements.len() {
        accumulator = engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![
                accumulator,
                elements[index].clone(),
                Value::Number(index as f64)
            ],
        )?;
        index += 1;
    }
    Ok(accumulator)
}

// ------------------------------------------------------------------ cadenas

fn string_char_at(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let index = number_argument(engine, args, 0, 0.0)? as i64;
    if index < 0 {
        return Ok(Value::Undefined);
    }
    Ok(text
        .chars()
        .nth(index as usize)
        .map(|c| Value::str(&c.to_string()))
        .unwrap_or(Value::Undefined))
}

fn string_char_code_at(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let index = number_argument(engine, args, 0, 0.0)? as i64;
    if index < 0 {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(text
        .chars()
        .nth(index as usize)
        .map(|c| Value::Number(c as u32 as f64))
        .unwrap_or(Value::Number(f64::NAN)))
}

fn string_index_of(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let needle = text_argument(engine, args, 0);
    if needle.is_empty() {
        return Ok(Value::Number(0.0));
    }
    let from = number_argument(engine, args, 1, 0.0)?.max(0.0) as usize;
    let chars: Vec<char> = text.chars().collect();
    let start = from.min(chars.len());
    let found = chars[start..]
        .windows(needle.chars().count().max(1))
        .position(|window| window.iter().copied().eq(needle.chars()));
    Ok(Value::Number(match found {
        Some(position) => (start + position) as f64,
        None => -1.0,
    }))
}

fn string_slice(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let chars: Vec<char> = text.chars().collect();
    let length = chars.len();
    let start = clamp_index(number_argument(engine, args, 0, 0.0)? as i64, length, 0);
    let end = clamp_index(
        number_argument(engine, args, 1, length as f64)? as i64,
        length,
        0,
    )
    .max(start);
    let slice: String = chars[start..end].iter().collect();
    Ok(Value::str(&slice))
}

fn string_substring(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let chars: Vec<char> = text.chars().collect();
    let length = chars.len();
    let start = (number_argument(engine, args, 0, 0.0)? as i64).clamp(0, length as i64) as usize;
    let end =
        (number_argument(engine, args, 1, length as f64)? as i64).clamp(0, length as i64) as usize;
    let (start, end) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    let substring: String = chars[start..end].iter().collect();
    Ok(Value::str(&substring))
}

fn string_substr(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let chars: Vec<char> = text.chars().collect();
    let length = chars.len();
    let start =
        (number_argument(engine, args, 0, 0.0)? as i64).clamp(-(length as i64), length as i64);
    let len = number_argument(engine, args, 1, length as f64)? as i64;
    let start = if start < 0 {
        length as i64 + start
    } else {
        start
    };
    let len = if len < 0 { 0 } else { len };
    let end = (start + len).min(length as i64);
    // Cuando start == end, devolver cadena vacía
    if start >= end {
        return Ok(Value::str(""));
    }
    let substring: String = chars[start as usize..end as usize].iter().collect();
    Ok(Value::str(&substring))
}

fn string_to_upper(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let _ = engine;
    Ok(Value::str(&string_this(engine, &this)?.to_uppercase()))
}

fn string_to_lower(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let _ = engine;
    Ok(Value::str(&string_this(engine, &this)?.to_lowercase()))
}

fn string_trim(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let _ = engine;
    Ok(Value::str(string_this(engine, &this)?.trim()))
}

fn string_includes(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let needle = text_argument(engine, args, 0);
    Ok(Value::Bool(text.contains(&needle)))
}

fn string_starts_with(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let needle = text_argument(engine, args, 0);
    Ok(Value::Bool(text.starts_with(&needle)))
}

fn string_ends_with(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let needle = text_argument(engine, args, 0);
    Ok(Value::Bool(text.ends_with(&needle)))
}

fn string_split(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    if let Some((_, regex)) = regex_slot(engine, &argument(args, 0)) {
        let found = regex.find_all(&text);
        if found.is_empty() {
            return Ok(Value::Object(
                engine
                    .heap_mut()
                    .alloc_array(alloc::vec![Value::str(&text)]),
            ));
        }
        let mut parts = Vec::new();
        let mut previous = 0usize;
        for found in &found {
            if found.start == found.end {
                continue;
            }
            parts.push(Value::str(&slice_chars(&text, previous, found.start)));
            previous = found.end;
        }
        parts.push(Value::str(&slice_chars(
            &text,
            previous,
            text.chars().count(),
        )));
        return Ok(Value::Object(engine.heap_mut().alloc_array(parts)));
    }
    let separator = text_argument(engine, args, 0);
    let parts: Vec<Value> = if separator.is_empty() {
        text.chars().map(|c| Value::str(&c.to_string())).collect()
    } else {
        text.split(separator.as_str()).map(Value::str).collect()
    };
    Ok(make_array(engine, parts))
}

fn string_repeat(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let count = number_argument(engine, args, 0, 0.0)?.max(0.0) as usize;
    let mut result = String::new();
    for _ in 0..count {
        result.push_str(&text);
    }
    Ok(Value::str(&result))
}

fn string_replace(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    if let Some((id, regex)) = regex_slot(engine, &argument(args, 0)) {
        let replacement = argument(args, 1);
        return replace_with_regex(engine, &text, id, regex, &replacement, false);
    }
    let needle = text_argument(engine, args, 0);
    match text.find(&needle) {
        Some(position) => {
            let replacement = if let Value::Object(_) = argument(args, 1) {
                let value = engine.call_function(
                    argument(args, 1),
                    Value::Undefined,
                    alloc::vec![
                        Value::str(&needle),
                        Value::Number(text[..position].chars().count() as f64),
                        Value::str(&text),
                    ],
                )?;
                value.to_js_string(engine.heap())
            } else {
                text_argument(engine, args, 1)
            };
            let mut result = String::with_capacity(text.len());
            result.push_str(&text[..position]);
            result.push_str(&replacement);
            result.push_str(&text[position + needle.len()..]);
            Ok(Value::str(&result))
        }
        None => Ok(Value::str(&text)),
    }
}

fn string_concat(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let mut text = string_this(engine, &this)?;
    for value in args {
        text.push_str(&value.to_js_string(engine.heap()));
    }
    Ok(Value::str(&text))
}

fn object_prototype_methods() -> &'static [(&'static str, NativeFn)] {
    &[
        ("hasOwnProperty", object_has_own_property),
        ("isPrototypeOf", object_never),
        ("propertyIsEnumerable", object_always),
        ("toString", object_to_string),
        ("toLocaleString", object_to_string),
        ("valueOf", object_value_of),
    ]
}

fn object_has_own_property(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let key = text_argument(engine, args, 0);
    let Value::Object(id) = this else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(
        engine.heap().own_keys(id).iter().any(|own| own == &key),
    ))
}

fn object_never(_engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Bool(false))
}

fn object_always(_engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Bool(true))
}

fn object_to_string(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let tag = match &this {
        Value::Undefined | Value::Tdz => "Undefined",
        Value::Null => "Null",
        Value::Number(_) => "Number",
        Value::BigInt(_) => "BigInt",
        Value::Str(_) => "String",
        Value::Bool(_) => "Boolean",
        Value::Object(id) => match engine.heap().get(*id) {
            Some(Object::Array(_)) => "Array",
            Some(Object::Function { .. }) | Some(Object::Native { .. }) => "Function",
            Some(Object::Date { .. }) => "Date",
            Some(Object::Error { .. }) => "Error",
            _ => "Object",
        },
    };
    Ok(Value::str(&format!("[object {tag}]")))
}

fn object_value_of(_engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(this)
}

// shortcut: arrays, not iterators (no `next()`), like `Map.keys()` here.
fn array_keys(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let count = list_of(engine, &this).len();
    let keys = (0..count).map(|i| Value::Number(i as f64)).collect();
    Ok(make_list_iterator(engine, keys))
}

fn array_values(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let values = list_of(engine, &this);
    Ok(make_list_iterator(engine, values))
}

fn array_entries(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let pairs = list_of(engine, &this)
        .into_iter()
        .enumerate()
        .map(|(i, v)| make_array(engine, vec![Value::Number(i as f64), v]))
        .collect();
    // shortcut: the iterator walks a snapshot, not the live array.
    Ok(make_list_iterator(engine, pairs))
}

pub fn array_methods() -> &'static [(&'static str, NativeFn)] {
    &[
        ("keys", array_keys),
        ("values", array_values),
        ("entries", array_entries),
        ("push", array_push),
        ("pop", array_pop),
        ("shift", array_shift),
        ("unshift", array_unshift),
        ("join", array_join),
        ("slice", array_slice),
        ("indexOf", array_index_of),
        ("includes", array_includes),
        ("reverse", array_reverse),
        ("concat", array_concat),
        ("map", array_map),
        ("filter", array_filter),
        ("forEach", array_for_each),
        ("reduce", array_reduce),
        ("sort", array_sort),
        ("splice", array_splice),
        ("find", array_find),
        ("findIndex", array_find_index),
        ("some", array_some),
        ("every", array_every),
        ("at", array_at),
        ("fill", array_fill),
        ("flat", array_flat),
        ("flatMap", array_flat_map),
        ("lastIndexOf", array_last_index_of),
    ]
}

pub fn string_methods() -> &'static [(&'static str, NativeFn)] {
    &[
        ("charAt", string_char_at),
        ("charCodeAt", string_char_code_at),
        ("indexOf", string_index_of),
        ("slice", string_slice),
        ("substring", string_substring),
        ("substr", string_substr),
        ("toUpperCase", string_to_upper),
        ("toLowerCase", string_to_lower),
        ("trim", string_trim),
        ("includes", string_includes),
        ("startsWith", string_starts_with),
        ("endsWith", string_ends_with),
        ("split", string_split),
        ("repeat", string_repeat),
        ("replace", string_replace),
        ("concat", string_concat),
        ("padStart", string_pad_start),
        ("padEnd", string_pad_end),
        ("lastIndexOf", string_last_index_of),
        ("trimStart", string_trim_start),
        ("trimEnd", string_trim_end),
        ("replaceAll", string_replace_all),
        ("at", string_at),
        ("match", string_match),
        ("search", string_search),
        ("isWellFormed", string_is_well_formed),
        ("toWellFormed", string_to_well_formed),
    ]
}

pub fn regex_methods() -> &'static [(&'static str, NativeFn)] {
    &[
        ("test", regex_test),
        ("exec", regex_exec),
        ("toString", regex_to_string),
    ]
}

fn regex_slot(engine: &Engine, value: &Value) -> Option<(u32, Rc<crate::regex::Regex>)> {
    if let Value::Object(id) = value
        && let Some(Object::RegExp { regex, .. }) = engine.heap().get(*id)
    {
        return Some((*id, regex.clone()));
    }
    None
}

fn regex_last_index(engine: &Engine, id: u32) -> usize {
    match engine.heap().get_property(id, "lastIndex") {
        Value::Number(number) if number > 0.0 => number as usize,
        _ => 0,
    }
}

fn regex_set_last_index(engine: &mut Engine, id: u32, value: usize) {
    engine
        .heap_mut()
        .set_property(id, "lastIndex", Value::Number(value as f64));
}

fn slice_chars(text: &str, start: usize, end: usize) -> String {
    let start_byte = crate::regex::char_to_byte(text, start);
    let end_byte = crate::regex::char_to_byte(text, end);
    String::from(&text[start_byte..end_byte])
}

fn match_array(engine: &mut Engine, text: &str, found: &crate::regex::Match) -> Value {
    let mut parts = alloc::vec![Value::str(&slice_chars(text, found.start, found.end))];
    for group in &found.groups {
        parts.push(match group {
            Some((start, end)) => Value::str(&slice_chars(text, *start, *end)),
            None => Value::Undefined,
        });
    }
    let array = engine.heap_mut().alloc_array(parts);
    Value::Object(array)
}

fn regex_test(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let Some((id, regex)) = regex_slot(engine, &this) else {
        return Err(JsError::new("test called on a non-RegExp", 0, 0));
    };
    let text = argument(args, 0).to_js_string(engine.heap());
    let from = if regex.is_global() || regex.is_sticky() {
        regex_last_index(engine, id)
    } else {
        0
    };
    match regex.find(&text, from) {
        Some(found) => {
            if regex.is_global() || regex.is_sticky() {
                regex_set_last_index(engine, id, found.end);
            }
            Ok(Value::Bool(true))
        }
        None => {
            if regex.is_global() || regex.is_sticky() {
                regex_set_last_index(engine, id, 0);
            }
            Ok(Value::Bool(false))
        }
    }
}

fn regex_exec(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let Some((id, regex)) = regex_slot(engine, &this) else {
        return Err(JsError::new("exec called on a non-RegExp", 0, 0));
    };
    let text = argument(args, 0).to_js_string(engine.heap());
    let from = if regex.is_global() || regex.is_sticky() {
        regex_last_index(engine, id)
    } else {
        0
    };
    match regex.find(&text, from) {
        Some(found) => {
            if regex.is_global() || regex.is_sticky() {
                regex_set_last_index(engine, id, found.end);
            }
            Ok(match_array(engine, &text, &found))
        }
        None => {
            if regex.is_global() || regex.is_sticky() {
                regex_set_last_index(engine, id, 0);
            }
            Ok(Value::Null)
        }
    }
}

fn regex_to_string(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    match this {
        Value::Object(id) => Ok(Value::str(
            &engine
                .heap()
                .get_property(id, "source")
                .to_js_string(engine.heap()),
        )),
        _ => Err(JsError::new("toString called on a non-RegExp", 0, 0)),
    }
}

fn regexp_constructor(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let pattern = argument(args, 0);
    let flags = argument(args, 1);
    let mut from_regex = None;
    if let Value::Object(id) = &pattern
        && let Some(Object::RegExp { regex, .. }) = engine.heap().get(*id)
    {
        from_regex = Some((String::from(regex.source()), String::from(regex.flags())));
    }
    if let Some((source, inherited)) = from_regex {
        let flags = if flags == Value::Undefined {
            inherited
        } else {
            flags.to_js_string(engine.heap())
        };
        return engine.make_regex(&source, &flags);
    }
    let pattern = match pattern {
        Value::Undefined => String::new(),
        other => other.to_js_string(engine.heap()),
    };
    let flags = match flags {
        Value::Undefined => String::new(),
        other => other.to_js_string(engine.heap()),
    };
    engine.make_regex(&pattern, &flags)
}

fn expand_replacement(template: &str, text: &str, found: &crate::regex::Match) -> String {
    let mut result = String::new();
    let chars: Vec<char> = template.chars().collect();
    let mut at = 0;
    while at < chars.len() {
        if chars[at] != '$' || at + 1 >= chars.len() {
            result.push(chars[at]);
            at += 1;
            continue;
        }
        match chars[at + 1] {
            '$' => {
                result.push('$');
                at += 2;
            }
            '&' => {
                result.push_str(&slice_chars(text, found.start, found.end));
                at += 2;
            }
            '`' => {
                result.push_str(&slice_chars(text, 0, found.start));
                at += 2;
            }
            '\'' => {
                result.push_str(&slice_chars(text, found.end, text.chars().count()));
                at += 2;
            }
            digit if digit.is_ascii_digit() => {
                let mut index = digit.to_digit(10).unwrap_or(0) as usize;
                let mut next = at + 2;
                if next < chars.len() && chars[next].is_ascii_digit() {
                    let two = index * 10 + chars[next].to_digit(10).unwrap_or(0) as usize;
                    if two <= found.groups.len() {
                        index = two;
                        next += 1;
                    }
                }
                if index == 0 {
                    result.push_str(&slice_chars(text, found.start, found.end));
                } else if let Some(Some((start, end))) = found.groups.get(index - 1) {
                    result.push_str(&slice_chars(text, *start, *end));
                }
                at = next;
            }
            _ => {
                result.push('$');
                at += 1;
            }
        }
    }
    result
}

fn replace_with_regex(
    engine: &mut Engine,
    text: &str,
    id: u32,
    regex: Rc<crate::regex::Regex>,
    replacement: &Value,
    all: bool,
) -> Result<Value, JsError> {
    let mut matches = Vec::new();
    if all || regex.is_global() {
        matches = regex.find_all(text);
    } else if let Some(found) = regex.find(text, 0) {
        matches.push(found);
    }
    let mut result = String::new();
    let mut previous = 0usize;
    for found in &matches {
        result.push_str(&slice_chars(text, previous, found.start));
        match replacement {
            Value::Object(_) => {
                let mut call_args =
                    alloc::vec![Value::str(&slice_chars(text, found.start, found.end,))];
                for group in &found.groups {
                    call_args.push(match group {
                        Some((start, end)) => Value::str(&slice_chars(text, *start, *end)),
                        None => Value::Undefined,
                    });
                }
                call_args.push(Value::Number(found.start as f64));
                call_args.push(Value::str(text));
                let value =
                    engine.call_function(replacement.clone(), Value::Undefined, call_args)?;
                result.push_str(&value.to_js_string(engine.heap()));
            }
            other => {
                let template = other.to_js_string(engine.heap());
                result.push_str(&expand_replacement(&template, text, found));
            }
        }
        previous = found.end;
    }
    result.push_str(&slice_chars(text, previous, text.chars().count()));
    if regex.is_global() || regex.is_sticky() {
        regex_set_last_index(engine, id, 0);
    }
    Ok(Value::str(&result))
}

fn string_match(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let pattern = argument(args, 0);
    if let Some((_, regex)) = regex_slot(engine, &pattern) {
        if regex.is_global() {
            let found = regex.find_all(&text);
            if found.is_empty() {
                return Ok(Value::Null);
            }
            let parts: Vec<Value> = found
                .iter()
                .map(|found| Value::str(&slice_chars(&text, found.start, found.end)))
                .collect();
            return Ok(Value::Object(engine.heap_mut().alloc_array(parts)));
        }
        return match regex.find(&text, 0) {
            Some(found) => Ok(match_array(engine, &text, &found)),
            None => Ok(Value::Null),
        };
    }
    let needle = pattern.to_js_string(engine.heap());
    if text.contains(needle.as_str()) {
        Ok(Value::Object(
            engine
                .heap_mut()
                .alloc_array(alloc::vec![Value::str(&needle)]),
        ))
    } else {
        Ok(Value::Null)
    }
}

fn string_search(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let pattern = argument(args, 0);
    if let Some((_, regex)) = regex_slot(engine, &pattern) {
        return Ok(match regex.find(&text, 0) {
            Some(found) => Value::Number(found.start as f64),
            None => Value::Number(-1.0),
        });
    }
    let needle = pattern.to_js_string(engine.heap());
    Ok(Value::Number(
        text.find(needle.as_str())
            .map(|index| text[..index].chars().count() as f64)
            .unwrap_or(-1.0),
    ))
}

fn compare_text(left: &Value, right: &Value, engine: &Engine) -> f64 {
    let left = left.to_js_string(engine.heap());
    let right = right.to_js_string(engine.heap());
    match left.as_str().cmp(right.as_str()) {
        core::cmp::Ordering::Less => -1.0,
        core::cmp::Ordering::Equal => 0.0,
        core::cmp::Ordering::Greater => 1.0,
    }
}

fn array_sort(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let mut elements = engine.heap().array_elements(id).unwrap_or_default();
    let comparator = args.first().cloned().filter(|value| !value.is_nullish());
    // Insertion sort: it can call the comparison back into the VM, which a
    // `sort_by` closure could not do without borrowing the engine twice.
    for index in 1..elements.len() {
        let mut position = index;
        while position > 0 {
            let order = match &comparator {
                Some(callback) => engine
                    .call_function(
                        callback.clone(),
                        Value::Undefined,
                        alloc::vec![elements[position - 1].clone(), elements[position].clone()],
                    )?
                    .to_number(engine.heap())?,
                None => compare_text(&elements[position - 1], &elements[position], engine),
            };
            if order > 0.0 {
                elements.swap(position - 1, position);
                position -= 1;
            } else {
                break;
            }
        }
    }
    if let Some(slot) = engine.heap_mut().array_mut(id) {
        *slot = elements;
    }
    Ok(Value::Object(id))
}

fn array_splice(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let mut elements = engine.heap().array_elements(id).unwrap_or_default();
    let length = elements.len();
    let start = clamp_index(number_argument(engine, args, 0, 0.0)? as i64, length, 0);
    let delete_count = match args.get(1) {
        None | Some(Value::Undefined) => length.saturating_sub(start),
        Some(value) => (value.to_number(engine.heap())?.max(0.0) as usize).min(length - start),
    };
    let removed: Vec<Value> = elements
        .splice(start..start + delete_count, args.iter().skip(2).cloned())
        .collect();
    if let Some(slot) = engine.heap_mut().array_mut(id) {
        *slot = elements;
    }
    Ok(make_array(engine, removed))
}

fn array_find(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let callback = argument(args, 0);
    for (index, value) in elements.iter().enumerate() {
        let hit = engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![value.clone(), Value::Number(index as f64)],
        )?;
        if hit.truthy() {
            return Ok(value.clone());
        }
    }
    Ok(Value::Undefined)
}

fn array_find_index(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let callback = argument(args, 0);
    for (index, value) in elements.iter().enumerate() {
        let hit = engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![value.clone(), Value::Number(index as f64)],
        )?;
        if hit.truthy() {
            return Ok(Value::Number(index as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

fn array_some(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let callback = argument(args, 0);
    for (index, value) in elements.iter().enumerate() {
        let hit = engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![value.clone(), Value::Number(index as f64)],
        )?;
        if hit.truthy() {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn array_every(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let callback = argument(args, 0);
    for (index, value) in elements.iter().enumerate() {
        let hit = engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![value.clone(), Value::Number(index as f64)],
        )?;
        if !hit.truthy() {
            return Ok(Value::Bool(false));
        }
    }
    Ok(Value::Bool(true))
}

// -------------------------------------------------------------------- JSON

fn write_json_string(text: &str, out: &mut String) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            character if (character as u32) < 0x20 => {
                out.push_str("\\u");
                let code = character as u32;
                for shift in [12, 8, 4, 0] {
                    let digit = (code >> shift) & 0xf;
                    let symbol = if digit < 10 {
                        (b'0' + digit as u8) as char
                    } else {
                        (b'a' + (digit - 10) as u8) as char
                    };
                    out.push(symbol);
                }
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

fn write_json(
    engine: &Engine,
    value: &Value,
    out: &mut String,
    path: &mut Vec<ObjId>,
) -> Result<bool, JsError> {
    match value {
        Value::Undefined | Value::Tdz => Ok(false),
        Value::BigInt(_) => Err(JsError::new("TypeError: BigInt has no JSON form", 0, 0)),
        Value::Null => {
            out.push_str("null");
            Ok(true)
        }
        Value::Bool(flag) => {
            out.push_str(if *flag { "true" } else { "false" });
            Ok(true)
        }
        Value::Number(number) => {
            if number.is_finite() {
                out.push_str(&Value::Number(*number).to_js_string(engine.heap()));
            } else {
                out.push_str("null");
            }
            Ok(true)
        }
        Value::Str(text) => {
            write_json_string(text, out);
            Ok(true)
        }
        Value::Object(id) => {
            if path.contains(id) {
                return Err(JsError::new("circular structure in JSON", 0, 0));
            }
            if path.len() > 200 {
                return Err(JsError::new("JSON nested too deeply", 0, 0));
            }
            path.push(*id);
            let result = match engine.heap().get(*id) {
                Some(Object::Array(elements)) => {
                    out.push('[');
                    for (index, element) in elements.iter().enumerate() {
                        if index > 0 {
                            out.push(',');
                        }
                        if !write_json(engine, element, out, path)? {
                            out.push_str("null");
                        }
                    }
                    out.push(']');
                    Ok(true)
                }
                Some(Object::Plain(plain)) => {
                    out.push('{');
                    let mut first = true;
                    for (key, value, attr) in &plain.props {
                        if !attr.enumerable {
                            continue;
                        }
                        let mut item = String::new();
                        if !write_json(engine, value, &mut item, path)? {
                            continue;
                        }
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        write_json_string(key, out);
                        out.push(':');
                        out.push_str(&item);
                    }
                    out.push('}');
                    Ok(true)
                }
                Some(Object::Error { name, message }) => {
                    out.push('{');
                    write_json_string("name", out);
                    out.push(':');
                    write_json_string(name, out);
                    out.push(',');
                    write_json_string("message", out);
                    out.push(':');
                    write_json_string(message, out);
                    out.push('}');
                    Ok(true)
                }
                // Functions and natives have no JSON form.
                _ => Ok(false),
            };
            path.pop();
            result
        }
    }
}

fn json_stringify(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = argument(args, 0);
    let mut out = String::new();
    let mut path = Vec::new();
    match write_json(engine, &value, &mut out, &mut path)? {
        true => Ok(Value::str(&out)),
        false => Ok(Value::Undefined),
    }
}

struct JsonParser {
    chars: Vec<char>,
    pos: usize,
}

impl JsonParser {
    fn skip_whitespace(&mut self) {
        while let Some(character) = self.chars.get(self.pos) {
            if !character.is_whitespace() {
                break;
            }
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn expect(&mut self, wanted: char) -> Result<(), JsError> {
        if self.peek() == Some(wanted) {
            self.pos += 1;
            Ok(())
        } else {
            Err(JsError::new("unexpected character in JSON", 0, 0))
        }
    }

    fn parse_value(&mut self, engine: &mut Engine) -> Result<Value, JsError> {
        self.skip_whitespace();
        match self.peek() {
            Some('{') => self.parse_object(engine),
            Some('[') => self.parse_array(engine),
            Some('"') => Ok(Value::str(&self.parse_string()?)),
            Some('t') => {
                self.literal("true")?;
                Ok(Value::Bool(true))
            }
            Some('f') => {
                self.literal("false")?;
                Ok(Value::Bool(false))
            }
            Some('n') => {
                self.literal("null")?;
                Ok(Value::Null)
            }
            Some(character) if character == '-' || character.is_ascii_digit() => {
                Ok(Value::Number(self.parse_number()?))
            }
            _ => Err(JsError::new("unexpected end of JSON", 0, 0)),
        }
    }

    fn literal(&mut self, text: &str) -> Result<(), JsError> {
        for wanted in text.chars() {
            self.expect(wanted)?;
        }
        Ok(())
    }

    fn parse_number(&mut self) -> Result<f64, JsError> {
        let start = self.pos;
        while let Some(character) = self.peek() {
            if character.is_ascii_digit()
                || character == '-'
                || character == '+'
                || character == '.'
                || character == 'e'
                || character == 'E'
            {
                self.pos += 1;
            } else {
                break;
            }
        }
        let literal: String = self.chars[start..self.pos].iter().collect();
        if literal.is_empty() {
            return Err(JsError::new("number expected in JSON", 0, 0));
        }
        let number = crate::value::string_to_number(&literal);
        if number.is_nan() {
            return Err(JsError::new("bad number in JSON", 0, 0));
        }
        Ok(number)
    }

    fn parse_string(&mut self) -> Result<String, JsError> {
        self.expect('"')?;
        let mut text = String::new();
        loop {
            match self.peek() {
                None => return Err(JsError::new("unterminated string in JSON", 0, 0)),
                Some('"') => {
                    self.pos += 1;
                    return Ok(text);
                }
                Some('\\') => {
                    self.pos += 1;
                    let escaped = self
                        .peek()
                        .ok_or_else(|| JsError::new("unterminated escape in JSON", 0, 0))?;
                    self.pos += 1;
                    match escaped {
                        '"' => text.push('"'),
                        '\\' => text.push('\\'),
                        '/' => text.push('/'),
                        'b' => text.push('\u{8}'),
                        'f' => text.push('\u{c}'),
                        'n' => text.push('\n'),
                        'r' => text.push('\r'),
                        't' => text.push('\t'),
                        'u' => {
                            let first = self.parse_hex4()?;
                            let code = if (0xd800..0xdc00).contains(&first) {
                                if self.peek() == Some('\\')
                                    && self.chars.get(self.pos + 1) == Some(&'u')
                                {
                                    self.pos += 2;
                                    let second = self.parse_hex4()?;
                                    if (0xdc00..0xe000).contains(&second) {
                                        0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
                                    } else {
                                        first
                                    }
                                } else {
                                    first
                                }
                            } else {
                                first
                            };
                            text.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        _ => return Err(JsError::new("bad escape in JSON", 0, 0)),
                    }
                }
                Some(character) => {
                    self.pos += 1;
                    text.push(character);
                }
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u32, JsError> {
        let mut code = 0u32;
        for _ in 0..4 {
            let digit = self
                .peek()
                .and_then(|character| character.to_digit(16))
                .ok_or_else(|| JsError::new("bad unicode escape in JSON", 0, 0))?;
            self.pos += 1;
            code = code * 16 + digit;
        }
        Ok(code)
    }

    fn parse_array(&mut self, engine: &mut Engine) -> Result<Value, JsError> {
        self.expect('[')?;
        let mut elements = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(make_array(engine, elements));
        }
        loop {
            elements.push(self.parse_value(engine)?);
            self.skip_whitespace();
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some(']') => {
                    self.pos += 1;
                    return Ok(make_array(engine, elements));
                }
                _ => return Err(JsError::new("expected , or ] in JSON", 0, 0)),
            }
        }
    }

    fn parse_object(&mut self, engine: &mut Engine) -> Result<Value, JsError> {
        self.expect('{')?;
        let id = engine.heap_mut().alloc_plain();
        self.skip_whitespace();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(Value::Object(id));
        }
        loop {
            self.skip_whitespace();
            let key = self.parse_string()?;
            self.skip_whitespace();
            self.expect(':')?;
            let value = self.parse_value(engine)?;
            engine.heap_mut().set_property(id, &key, value);
            self.skip_whitespace();
            match self.peek() {
                Some(',') => {
                    self.pos += 1;
                }
                Some('}') => {
                    self.pos += 1;
                    return Ok(Value::Object(id));
                }
                _ => return Err(JsError::new("expected , or } in JSON", 0, 0)),
            }
        }
    }
}

fn json_parse(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = text_argument(engine, args, 0);
    let mut parser = JsonParser {
        chars: text.chars().collect(),
        pos: 0,
    };
    let value = parser.parse_value(engine)?;
    parser.skip_whitespace();
    if parser.pos != parser.chars.len() {
        return Err(JsError::new("trailing input after JSON", 0, 0));
    }
    Ok(value)
}

// --------------------------------------------------------------- conversión

fn eval(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    match args.first() {
        Some(Value::Str(source)) => engine.eval_nested(source),
        other => Ok(other.cloned().unwrap_or(Value::Undefined)),
    }
}

/// `Function('a', 'b', 'return a + b')`: compiled in the global scope.
fn function_constructor(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut parts: Vec<String> = args
        .iter()
        .map(|arg| arg.to_js_string(engine.heap()))
        .collect();
    let body = parts.pop().unwrap_or_default();
    engine.eval_nested(&format!("(function({}\n) {{\n{body}\n}})", parts.join(",")))
}

fn parse_int(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = text_argument(engine, args, 0).trim().to_string();
    let radix = match args.get(1) {
        None | Some(Value::Undefined) => 0,
        Some(value) => value.to_number(engine.heap())? as u32,
    };
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(&text)),
    };
    let (radix, digits) = if radix == 0 {
        if let Some(rest) = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
        {
            (16u32, rest.to_string())
        } else {
            (10u32, digits.to_string())
        }
    } else {
        let trimmed = digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
            .unwrap_or(digits);
        (radix, trimmed.to_string())
    };
    if !(2..=36).contains(&radix) {
        return Ok(Value::Number(f64::NAN));
    }
    let mut value = 0f64;
    let mut found = false;
    for character in digits.chars() {
        match character.to_digit(radix) {
            Some(digit) => {
                value = value * radix as f64 + digit as f64;
                found = true;
            }
            None => break,
        }
    }
    if !found {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(Value::Number(if negative { -value } else { value }))
}

fn parse_float(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = text_argument(engine, args, 0);
    let trimmed = text.trim_start();
    let start = trimmed;
    let mut end = 0;
    let mut seen_dot = false;
    let mut seen_exponent = false;
    for (index, character) in start.char_indices() {
        let allowed = match character {
            '-' | '+' if index == 0 => true,
            '0'..='9' => true,
            '.' if !seen_dot && !seen_exponent => {
                seen_dot = true;
                true
            }
            'e' | 'E' if !seen_exponent => {
                seen_exponent = true;
                true
            }
            '-' | '+' if seen_exponent => true,
            _ => false,
        };
        if !allowed {
            break;
        }
        end = index + character.len_utf8();
    }
    if end == 0 {
        return Ok(Value::Number(f64::NAN));
    }
    Ok(Value::Number(crate::value::string_to_number(&start[..end])))
}

fn is_nan(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Bool(
        argument(args, 0).to_number(engine.heap())?.is_nan(),
    ))
}

fn is_finite(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Bool(
        argument(args, 0).to_number(engine.heap())?.is_finite(),
    ))
}

// ------------------------------------------------------------------ Map/Set

fn set_method(engine: &mut Engine, id: ObjId, name: &str, function: NativeFn) {
    let method = native_object(engine, name, function);
    engine.heap_mut().set_property(id, name, method);
}

/// Gives a constructor a `prototype` object with the collection methods.
/// Pages feature-test `Map.prototype.entries` and `Set.prototype.entries`.
fn install_collection_prototype(
    engine: &mut Engine,
    constructor: &Value,
    methods: &[(&str, NativeFn)],
) {
    let Value::Object(constructor) = constructor else {
        return;
    };
    let constructor = *constructor;
    let prototype = engine.heap_mut().alloc_plain();
    for (name, function) in methods {
        let method = native_object(engine, name, *function);
        engine.heap_mut().set_property(prototype, name, method);
    }
    engine
        .heap_mut()
        .set_property(prototype, "constructor", Value::Object(constructor));
    engine
        .heap_mut()
        .set_property(constructor, "prototype", Value::Object(prototype));
}

fn map_constructor(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let object = match this {
        Value::Object(id) => id,
        _ => engine.heap_mut().alloc_plain(),
    };
    let entries = engine.heap_mut().alloc_array(Vec::new());
    engine
        .heap_mut()
        .set_property(object, "$entries", Value::Object(entries));
    for (name, function) in [
        ("set", map_set as NativeFn),
        ("get", map_get),
        ("has", map_has),
        ("delete", map_delete),
        ("clear", map_clear),
        ("keys", map_keys),
        ("values", map_values),
        ("entries", map_entries_method),
        ("@@iterator", map_entries_method),
        ("forEach", map_for_each),
    ] {
        set_method(engine, object, name, function);
    }
    let size = native_object(engine, "size", map_size);
    engine
        .heap_mut()
        .define_accessor(object, "size", size, true);
    let initial = argument(args, 0);
    if let Value::Object(list) = initial {
        let elements = engine.heap().array_elements(list).unwrap_or_default();
        for pair in elements {
            let item = match pair {
                Value::Object(pair) => pair,
                _ => continue,
            };
            let key = engine.heap().get_property(item, "0");
            let value = engine.heap().get_property(item, "1");
            map_set(engine, Value::Object(object), &[key, value])?;
        }
    }
    Ok(Value::Object(object))
}

fn map_entries(engine: &Engine, this: &Value) -> Vec<(Value, Value)> {
    let id = match this {
        Value::Object(id) => *id,
        _ => return Vec::new(),
    };
    let entries = match engine.heap().get_property(id, "$entries") {
        Value::Object(entries) => entries,
        _ => return Vec::new(),
    };
    engine
        .heap()
        .array_elements(entries)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|pair| match pair {
            Value::Object(pair) => Some((
                engine.heap().get_property(pair, "0"),
                engine.heap().get_property(pair, "1"),
            )),
            _ => None,
        })
        .collect()
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Str(a), Value::Str(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a == b || (a.is_nan() && b.is_nan()),
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Object(a), Value::Object(b)) => a == b,
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        _ => false,
    }
}

// ------------------------------------------------------------------- Symbol

fn symbol_constructor(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let description = match args.first() {
        Some(Value::Undefined) | None => String::new(),
        Some(value) => value.to_js_string(engine.heap()),
    };
    let index = engine.next_symbol;
    engine.next_symbol += 1;
    let key = alloc::format!("@@symbol#{index}");
    let id = engine.heap_mut().alloc(Object::Symbol { key, description });
    Ok(Value::Object(id))
}

fn symbol_for(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let description = match args.first() {
        Some(Value::Undefined) | None => String::new(),
        Some(value) => value.to_js_string(engine.heap()),
    };
    if let Some((_, id)) = engine
        .symbol_registry
        .iter()
        .find(|(key, _)| key == &description)
    {
        return Ok(Value::Object(*id));
    }
    let id = engine.heap_mut().alloc(Object::Symbol {
        key: alloc::format!("@@symbol:for:{description}"),
        description: description.clone(),
    });
    engine.symbol_registry.push((description, id));
    Ok(Value::Object(id))
}

fn symbol_key_for(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    if let Some(Value::Object(id)) = args.first()
        && let Some((description, _)) = engine
            .symbol_registry
            .iter()
            .find(|(_, registered)| registered == id)
    {
        return Ok(Value::str(description));
    }
    Ok(Value::Undefined)
}

/// An iterator object over `items`, with the `next()` method the protocol
/// needs.
fn make_list_iterator(engine: &mut Engine, items: Vec<Value>) -> Value {
    let id = engine.heap_mut().alloc_plain();
    let list = engine.heap_mut().alloc_array(items);
    engine
        .heap_mut()
        .set_property(id, "$items", Value::Object(list));
    engine
        .heap_mut()
        .set_property(id, "$index", Value::Number(0.0));
    let next = native_object(engine, "next", list_iterator_next);
    engine.heap_mut().set_property(id, "next", next);
    let itself = engine.heap_mut().alloc(crate::value::Object::Native {
        name: String::from("@@iterator"),
        function: list_iterator_self,
        props: Vec::new(),
    });
    engine
        .heap_mut()
        .set_property(id, "@@iterator", Value::Object(itself));
    Value::Object(id)
}

fn list_iterator_self(
    _engine: &mut Engine,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(this)
}

fn list_iterator_next(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let id = match this {
        Value::Object(id) => id,
        _ => return Err(JsError::new("next on a non-iterator", 0, 0)),
    };
    let items = match engine.heap().get_property(id, "$items") {
        Value::Object(items) => engine.heap().array_elements(items).unwrap_or_default(),
        _ => Vec::new(),
    };
    let index = match engine.heap().get_property(id, "$index") {
        Value::Number(index) => index as usize,
        _ => 0,
    };
    let value = items.get(index).cloned().unwrap_or(Value::Undefined);
    let done = index >= items.len();
    engine
        .heap_mut()
        .set_property(id, "$index", Value::Number((index + 1) as f64));
    let result = engine.heap_mut().alloc_plain();
    engine.heap_mut().set_property(result, "value", value);
    engine
        .heap_mut()
        .set_property(result, "done", Value::Bool(done));
    Ok(Value::Object(result))
}

fn map_set(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = match this.clone() {
        Value::Object(id) => id,
        _ => return Err(JsError::new("set on a non-map", 0, 0)),
    };
    let key = argument(args, 0);
    let value = argument(args, 1);
    let entries_id = match engine.heap().get_property(id, "$entries") {
        Value::Object(entries) => entries,
        _ => {
            let entries = engine.heap_mut().alloc_array(Vec::new());
            engine
                .heap_mut()
                .set_property(id, "$entries", Value::Object(entries));
            entries
        }
    };
    let mut entries = engine.heap().array_elements(entries_id).unwrap_or_default();
    let mut found = false;
    for pair in entries.iter_mut() {
        if let Value::Object(pair_id) = pair {
            let existing = engine.heap().get_property(*pair_id, "0");
            if same_value(&existing, &key) {
                engine.heap_mut().set_property(*pair_id, "1", value.clone());
                found = true;
                break;
            }
        }
    }
    if !found {
        let pair = engine.heap_mut().alloc_array(alloc::vec![key, value]);
        entries.push(Value::Object(pair));
        if let Some(slot) = engine.heap_mut().array_mut(entries_id) {
            *slot = entries;
        }
    }
    Ok(this)
}

fn map_get(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let key = argument(args, 0);
    for (own, value) in map_entries(engine, &this) {
        if same_value(&own, &key) {
            return Ok(value);
        }
    }
    Ok(Value::Undefined)
}

fn map_has(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let key = argument(args, 0);
    Ok(Value::Bool(
        map_entries(engine, &this)
            .iter()
            .any(|(own, _)| same_value(own, &key)),
    ))
}

fn map_delete(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = match this {
        Value::Object(id) => id,
        _ => return Ok(Value::Bool(false)),
    };
    let key = argument(args, 0);
    let entries_id = match engine.heap().get_property(id, "$entries") {
        Value::Object(entries) => entries,
        _ => return Ok(Value::Bool(false)),
    };
    let mut entries = engine.heap().array_elements(entries_id).unwrap_or_default();
    let before = entries.len();
    entries.retain(|pair| match pair {
        Value::Object(pair_id) => {
            let own = engine.heap().get_property(*pair_id, "0");
            !same_value(&own, &key)
        }
        _ => true,
    });
    let removed = entries.len() != before;
    if let Some(slot) = engine.heap_mut().array_mut(entries_id) {
        *slot = entries;
    }
    Ok(Value::Bool(removed))
}

fn map_clear(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    if let Value::Object(id) = this
        && let Value::Object(entries) = engine.heap().get_property(id, "$entries")
        && let Some(slot) = engine.heap_mut().array_mut(entries)
    {
        slot.clear();
    }
    Ok(Value::Undefined)
}

fn map_size(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(map_entries(engine, &this).len() as f64))
}

fn map_keys(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let keys = map_entries(engine, &this)
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    Ok(make_list_iterator(engine, keys))
}

fn map_values(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let values = map_entries(engine, &this)
        .into_iter()
        .map(|(_, value)| value)
        .collect();
    Ok(make_list_iterator(engine, values))
}

fn map_entries_method(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let pairs: Vec<Value> = map_entries(engine, &this)
        .into_iter()
        .map(|(key, value)| {
            let pair = engine.heap_mut().alloc_array(alloc::vec![key, value]);
            Value::Object(pair)
        })
        .collect();
    Ok(make_list_iterator(engine, pairs))
}

fn map_for_each(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let callback = argument(args, 0);
    let entries = map_entries(engine, &this);
    for (key, value) in entries {
        engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![value, key, this.clone()],
        )?;
    }
    Ok(Value::Undefined)
}

fn set_constructor(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let object = match this {
        Value::Object(id) => id,
        _ => engine.heap_mut().alloc_plain(),
    };
    let items = engine.heap_mut().alloc_array(Vec::new());
    engine
        .heap_mut()
        .set_property(object, "$items", Value::Object(items));
    for (name, function) in [
        ("add", set_add as NativeFn),
        ("has", set_has),
        ("delete", set_delete),
        ("values", set_values),
        ("keys", set_values),
        ("entries", set_entries),
        ("@@iterator", set_values),
        ("forEach", set_for_each),
    ] {
        set_method(engine, object, name, function);
    }
    let size = native_object(engine, "size", set_size);
    engine
        .heap_mut()
        .define_accessor(object, "size", size, true);
    if let Value::Object(list) = argument(args, 0) {
        let elements = engine.heap().array_elements(list).unwrap_or_default();
        for item in elements {
            set_add(engine, Value::Object(object), &[item])?;
        }
    }
    Ok(Value::Object(object))
}

fn set_items(engine: &Engine, this: &Value) -> Vec<Value> {
    let id = match this {
        Value::Object(id) => *id,
        _ => return Vec::new(),
    };
    match engine.heap().get_property(id, "$items") {
        Value::Object(items) => engine.heap().array_elements(items).unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn set_add(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = match this.clone() {
        Value::Object(id) => id,
        _ => return Err(JsError::new("add on a non-set", 0, 0)),
    };
    let item = argument(args, 0);
    let items_id = match engine.heap().get_property(id, "$items") {
        Value::Object(items) => items,
        _ => {
            let items = engine.heap_mut().alloc_array(Vec::new());
            engine
                .heap_mut()
                .set_property(id, "$items", Value::Object(items));
            items
        }
    };
    let mut items = engine.heap().array_elements(items_id).unwrap_or_default();
    if !items.iter().any(|own| same_value(own, &item)) {
        items.push(item);
        if let Some(slot) = engine.heap_mut().array_mut(items_id) {
            *slot = items;
        }
    }
    Ok(this)
}

fn set_has(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let item = argument(args, 0);
    Ok(Value::Bool(
        set_items(engine, &this)
            .iter()
            .any(|own| same_value(own, &item)),
    ))
}

fn set_delete(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = match this {
        Value::Object(id) => id,
        _ => return Ok(Value::Bool(false)),
    };
    let item = argument(args, 0);
    if let Value::Object(items_id) = engine.heap().get_property(id, "$items") {
        let mut items = engine.heap().array_elements(items_id).unwrap_or_default();
        let before = items.len();
        items.retain(|own| !same_value(own, &item));
        let removed = items.len() != before;
        if let Some(slot) = engine.heap_mut().array_mut(items_id) {
            *slot = items;
        }
        return Ok(Value::Bool(removed));
    }
    Ok(Value::Bool(false))
}

fn set_size(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(set_items(engine, &this).len() as f64))
}

fn set_values(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let items = set_items(engine, &this);
    Ok(make_list_iterator(engine, items))
}

fn set_entries(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let pairs: Vec<Value> = set_items(engine, &this)
        .into_iter()
        .map(|item| {
            let pair = engine
                .heap_mut()
                .alloc_array(alloc::vec![item.clone(), item]);
            Value::Object(pair)
        })
        .collect();
    Ok(make_list_iterator(engine, pairs))
}

fn set_for_each(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let callback = argument(args, 0);
    let items = set_items(engine, &this);
    for item in items {
        engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![item.clone(), item, this.clone()],
        )?;
    }
    Ok(Value::Undefined)
}

fn fn_call(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let this_arg = argument(args, 0);
    call_on(
        engine,
        this,
        this_arg,
        args.get(1..).unwrap_or(&[]).to_vec(),
    )
}

/// The elements of an array, or of anything with a `length` and indices.
pub(crate) fn list_of(engine: &Engine, value: &Value) -> Vec<Value> {
    let Value::Object(id) = value else {
        return Vec::new();
    };
    if let Some(elements) = engine.heap().array_elements(*id) {
        return elements;
    }
    let length = match engine.heap().get_property(*id, "length") {
        Value::Number(length) if length > 0.0 => (length as usize).min(100_000),
        _ => 0,
    };
    (0..length)
        .map(|i| engine.heap().get_property(*id, &i.to_string()))
        .collect()
}

/// `callee.call(this, …)`. Array methods also work on array-likes, as in
/// `[].push.call(object, item)`: they run on a copy that is written back.
pub(crate) fn call_on(
    engine: &mut Engine,
    callee: Value,
    this: Value,
    args: Vec<Value>,
) -> Result<Value, JsError> {
    let method = match (&callee, &this) {
        (Value::Object(callee), Value::Object(target))
            if engine.heap().array_elements(*target).is_none() =>
        {
            match engine.heap().get(*callee) {
                Some(Object::Native { function, .. }) => array_methods()
                    .iter()
                    .find(|(_, known)| *known as usize == *function as usize)
                    .map(|(name, _)| (*name, *target)),
                _ => None,
            }
        }
        _ => None,
    };
    let Some((name, target)) = method else {
        return engine.call_function(callee, this, args);
    };
    let before = list_of(engine, &this);
    let copy = make_array(engine, before.clone());
    let result = engine.call_function(callee, copy.clone(), args)?;
    if matches!(
        name,
        "push" | "pop" | "shift" | "unshift" | "splice" | "reverse" | "sort"
    ) {
        let after = list_of(engine, &copy);
        for i in after.len()..before.len() {
            engine.heap_mut().delete_property(target, &i.to_string());
        }
        let length = after.len();
        for (i, item) in after.into_iter().enumerate() {
            engine.heap_mut().set_property(target, &i.to_string(), item);
        }
        engine
            .heap_mut()
            .set_property(target, "length", Value::Number(length as f64));
    }
    Ok(result)
}

fn fn_apply(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let this_arg = argument(args, 0);
    let list = list_of(engine, &argument(args, 1));
    call_on(engine, this, this_arg, list)
}

fn fn_bind(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let this_arg = argument(args, 0);
    let bound = native_object(engine, "bound", bound_call);
    if let Value::Object(id) = bound {
        let rest = make_array(engine, args.get(1..).unwrap_or(&[]).to_vec());
        engine.heap_mut().set_property(id, "$target", this);
        engine.heap_mut().set_property(id, "$this", this_arg);
        engine.heap_mut().set_property(id, "$args", rest);
    }
    Ok(bound)
}

fn bound_call(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = match this {
        Value::Object(id) => id,
        _ => return Err(JsError::new("bound function without state", 0, 0)),
    };
    let target = engine.heap().get_property(id, "$target");
    let this_arg = engine.heap().get_property(id, "$this");
    let mut all = match engine.heap().get_property(id, "$args") {
        Value::Object(args_id) => engine.heap().array_elements(args_id).unwrap_or_default(),
        _ => Vec::new(),
    };
    all.extend_from_slice(args);
    engine.call_function(target, this_arg, all)
}

pub fn function_methods() -> &'static [(&'static str, NativeFn)] {
    &[("call", fn_call), ("apply", fn_apply), ("bind", fn_bind)]
}

pub fn number_methods() -> &'static [(&'static str, NativeFn)] {
    &[
        ("toFixed", number_to_fixed),
        ("toString", number_to_string_radix),
    ]
}

// -------------------------------------------------------------------- Math

fn math_abs(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(
        match argument(args, 0).to_number(engine.heap())? {
            value if value < 0.0 => -value,
            value => value,
        },
    ))
}

fn math_floor(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(math::floor(
        argument(args, 0).to_number(engine.heap())?,
    )))
}

fn math_ceil(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(math::ceil(
        argument(args, 0).to_number(engine.heap())?,
    )))
}

fn math_round(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(math::round(
        argument(args, 0).to_number(engine.heap())?,
    )))
}

fn math_trunc(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(math::trunc(
        argument(args, 0).to_number(engine.heap())?,
    )))
}

fn math_sqrt(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(math::sqrt(
        argument(args, 0).to_number(engine.heap())?,
    )))
}

fn math_pow(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let base = argument(args, 0).to_number(engine.heap())?;
    let exponent = argument(args, 1).to_number(engine.heap())?;
    Ok(Value::Number(math::pow(base, exponent)))
}

fn math_min(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let mut result = f64::INFINITY;
    for value in args {
        let value = value.to_number(engine.heap())?;
        if value.is_nan() {
            return Ok(Value::Number(f64::NAN));
        }
        if value < result {
            result = value;
        }
    }
    Ok(Value::Number(result))
}

fn math_max(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let mut result = f64::NEG_INFINITY;
    for value in args {
        let value = value.to_number(engine.heap())?;
        if value.is_nan() {
            return Ok(Value::Number(f64::NAN));
        }
        if value > result {
            result = value;
        }
    }
    Ok(Value::Number(result))
}

fn math_sign(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(if value.is_nan() {
        f64::NAN
    } else if value > 0.0 {
        1.0
    } else if value < 0.0 {
        -1.0
    } else {
        value
    }))
}

fn math_log(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(math::ln(
        argument(args, 0).to_number(engine.heap())?,
    )))
}

fn math_exp(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(math::exp(
        argument(args, 0).to_number(engine.heap())?,
    )))
}

fn math_sin(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::sin(x)))
}

fn math_cos(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::cos(x)))
}

fn math_tan(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::tan(x)))
}

fn math_asin(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::asin(x)))
}

fn math_acos(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::acos(x)))
}

fn math_atan(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::atan(x)))
}

fn math_cbrt(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::cbrt(x)))
}

fn math_log2(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::log_base(x, 2.0)))
}

fn math_log10(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::log_base(x, 10.0)))
}

fn math_log1p(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::ln(1.0 + x)))
}

fn math_expm1(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(math::exp(x) - 1.0))
}

fn math_sinh(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number((math::exp(x) - math::exp(-x)) / 2.0))
}

fn math_cosh(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number((math::exp(x) + math::exp(-x)) / 2.0))
}

fn math_tanh(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(if math::abs(x) > 20.0 {
        if x > 0.0 { 1.0 } else { -1.0 }
    } else {
        let e = math::exp(2.0 * x);
        (e - 1.0) / (e + 1.0)
    }))
}

fn math_fround(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let x = argument(args, 0).to_number(engine.heap())?;
    Ok(Value::Number(x as f32 as f64))
}

fn math_atan2(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let y = argument(args, 0).to_number(engine.heap())?;
    let x = argument(args, 1).to_number(engine.heap())?;
    Ok(Value::Number(math::atan2(y, x)))
}

/// `Math.hypot(...values)`: any infinity wins over NaN, as the spec says.
fn math_hypot(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let mut values = Vec::with_capacity(args.len());
    let mut nan = false;
    let mut infinite = false;
    let mut largest = 0.0f64;
    for value in args {
        let value = math::abs(value.to_number(engine.heap())?);
        if value.is_infinite() {
            infinite = true;
        } else if value.is_nan() {
            nan = true;
        } else if value > largest {
            largest = value;
        }
        values.push(value);
    }
    if infinite {
        return Ok(Value::Number(f64::INFINITY));
    }
    if nan {
        return Ok(Value::Number(f64::NAN));
    }
    if largest == 0.0 {
        return Ok(Value::Number(0.0));
    }
    // Scale by the largest value (no overflow) and add with Kahan
    // compensation, so hypot(3, 4, 12) is exactly 13.
    let (mut sum, mut compensation) = (0.0f64, 0.0f64);
    for value in values {
        let scaled = value / largest;
        let term = scaled * scaled - compensation;
        let next = sum + term;
        compensation = (next - sum) - term;
        sum = next;
    }
    Ok(Value::Number(largest * math::sqrt(sum)))
}

/// xorshift64* state for `Math.random` (not cryptographic, as in every
/// engine). Seeded lazily from the engine clock.
static RANDOM_STATE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn math_random(engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    use core::sync::atomic::Ordering;
    let mut state = RANDOM_STATE.load(Ordering::Relaxed);
    if state == 0 {
        state = (engine.now_ms() ^ 0x9e37_79b9_7f4a_7c15) | 1;
    }
    state ^= state >> 12;
    state ^= state << 25;
    state ^= state >> 27;
    RANDOM_STATE.store(state, Ordering::Relaxed);
    let bits = state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11;
    Ok(Value::Number(bits as f64 / (1u64 << 53) as f64))
}

pub fn math_functions() -> &'static [(&'static str, NativeFn)] {
    &[
        ("abs", math_abs),
        ("floor", math_floor),
        ("ceil", math_ceil),
        ("round", math_round),
        ("trunc", math_trunc),
        ("sqrt", math_sqrt),
        ("pow", math_pow),
        ("min", math_min),
        ("max", math_max),
        ("sign", math_sign),
        ("log", math_log),
        ("exp", math_exp),
        ("sin", math_sin),
        ("cos", math_cos),
        ("tan", math_tan),
        ("asin", math_asin),
        ("acos", math_acos),
        ("atan", math_atan),
        ("cbrt", math_cbrt),
        ("log2", math_log2),
        ("log10", math_log10),
        ("log1p", math_log1p),
        ("expm1", math_expm1),
        ("sinh", math_sinh),
        ("cosh", math_cosh),
        ("tanh", math_tanh),
        ("fround", math_fround),
        ("atan2", math_atan2),
        ("hypot", math_hypot),
        ("random", math_random),
    ]
}

// ------------------------------------------------------------ más cadenas

fn string_pad(
    engine: &mut Engine,
    this: &Value,
    args: &[Value],
    start: bool,
) -> Result<Value, JsError> {
    let text = string_this(engine, this)?;
    let length = number_argument(engine, args, 0, 0.0)?.max(0.0) as usize;
    let padding = match args.get(1) {
        None | Some(Value::Undefined) => String::from(" "),
        Some(value) => value.to_js_string(engine.heap()),
    };
    if text.chars().count() >= length || padding.is_empty() {
        return Ok(Value::str(&text));
    }
    let missing = length - text.chars().count();
    let mut fill = String::new();
    while fill.chars().count() < missing {
        fill.push_str(&padding);
    }
    let fill: String = fill.chars().take(missing).collect();
    let padded = if start {
        alloc::format!("{fill}{text}")
    } else {
        alloc::format!("{text}{fill}")
    };
    Ok(Value::str(&padded))
}

fn string_pad_start(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    string_pad(engine, &this, args, true)
}

fn string_pad_end(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    string_pad(engine, &this, args, false)
}

fn string_last_index_of(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let needle = text_argument(engine, args, 0);
    if needle.is_empty() {
        return Ok(Value::Number(text.chars().count() as f64));
    }
    let chars: Vec<char> = text.chars().collect();
    let needle_chars: Vec<char> = needle.chars().collect();
    if needle_chars.len() > chars.len() {
        return Ok(Value::Number(-1.0));
    }
    let mut found = -1.0;
    for start in 0..=chars.len() - needle_chars.len() {
        if chars[start..start + needle_chars.len()] == needle_chars[..] {
            found = start as f64;
        }
    }
    Ok(Value::Number(found))
}

fn string_trim_start(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let _ = engine;
    Ok(Value::str(string_this(engine, &this)?.trim_start()))
}

fn string_trim_end(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let _ = engine;
    Ok(Value::str(string_this(engine, &this)?.trim_end()))
}

fn string_replace_all(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    if let Some((id, regex)) = regex_slot(engine, &argument(args, 0)) {
        let replacement = argument(args, 1);
        return replace_with_regex(engine, &text, id, regex, &replacement, true);
    }
    let needle = text_argument(engine, args, 0);
    if needle.is_empty() {
        return Ok(Value::str(&text));
    }
    let replacement = text_argument(engine, args, 1);
    Ok(Value::str(
        &text.replace(needle.as_str(), replacement.as_str()),
    ))
}

fn string_at(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    let chars: Vec<char> = text.chars().collect();
    let index = number_argument(engine, args, 0, 0.0)? as i64;
    let index = if index < 0 {
        index + chars.len() as i64
    } else {
        index
    };
    if index < 0 || index as usize >= chars.len() {
        return Ok(Value::Undefined);
    }
    Ok(Value::str(&chars[index as usize].to_string()))
}

// ------------------------------------------------------------- más arrays

fn array_at(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let index = number_argument(engine, args, 0, 0.0)? as i64;
    let index = if index < 0 {
        index + elements.len() as i64
    } else {
        index
    };
    if index < 0 || index as usize >= elements.len() {
        return Ok(Value::Undefined);
    }
    Ok(elements[index as usize].clone())
}

fn array_fill(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let length = engine.heap().array_elements(id).unwrap_or_default().len();
    let value = argument(args, 0);
    let start = clamp_index(number_argument(engine, args, 1, 0.0)? as i64, length, 0);
    let end = clamp_index(
        number_argument(engine, args, 2, length as f64)? as i64,
        length,
        0,
    );
    if let Some(elements) = engine.heap_mut().array_mut(id) {
        for element in elements.iter_mut().take(end).skip(start) {
            *element = value.clone();
        }
    }
    Ok(Value::Object(id))
}

fn flatten(engine: &mut Engine, value: &Value, depth: f64, out: &mut Vec<Value>) {
    match value {
        Value::Object(id) if depth > 0.0 => match engine.heap().get(*id) {
            Some(Object::Array(elements)) => {
                for element in elements.clone() {
                    flatten(engine, &element, depth - 1.0, out);
                }
            }
            _ => out.push(value.clone()),
        },
        _ => out.push(value.clone()),
    }
}

fn array_flat(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let depth = number_argument(engine, args, 0, 1.0)?;
    let mut out = Vec::new();
    for element in elements {
        flatten(engine, &element, depth, &mut out);
    }
    Ok(make_array(engine, out))
}

fn array_flat_map(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let callback = argument(args, 0);
    let mut out = Vec::new();
    for (index, value) in elements.iter().enumerate() {
        let mapped = engine.call_function(
            callback.clone(),
            Value::Undefined,
            alloc::vec![value.clone(), Value::Number(index as f64)],
        )?;
        flatten(engine, &mapped, 1.0, &mut out);
    }
    Ok(make_array(engine, out))
}

fn array_last_index_of(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = array_this(engine, &this)?;
    let elements = engine.heap().array_elements(id).unwrap_or_default();
    let needle = argument(args, 0);
    for (index, value) in elements.iter().enumerate().rev() {
        if crate::value::strict_equals(value, &needle) {
            return Ok(Value::Number(index as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

// -------------------------------------------------------------- más números

fn number_to_fixed(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = match this {
        Value::Number(value) => value,
        _ => return Err(JsError::new("toFixed on a non-number", 0, 0)),
    };
    let digits = number_argument(engine, args, 0, 0.0)?.clamp(0.0, 20.0) as usize;
    if !value.is_finite() {
        return Ok(Value::str(
            &Value::Number(value).to_js_string(engine.heap()),
        ));
    }
    let scale = math::pow(10.0, digits as f64);
    let rounded = math::round(value * scale) / scale;
    let mut text = Value::Number(rounded).to_js_string(engine.heap());
    if digits == 0 {
        return Ok(Value::str(&text));
    }
    match text.find('.') {
        Some(position) => {
            let have = text.len() - position - 1;
            for _ in have..digits {
                text.push('0');
            }
        }
        None => {
            text.push('.');
            for _ in 0..digits {
                text.push('0');
            }
        }
    }
    Ok(Value::str(&text))
}

fn number_is_nan(_engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Bool(match argument(args, 0) {
        Value::Number(value) => value.is_nan(),
        _ => false,
    }))
}

fn number_is_finite(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let _ = engine;
    Ok(Value::Bool(match argument(args, 0) {
        Value::Number(value) => value.is_finite(),
        _ => false,
    }))
}

fn number_is_integer(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let _ = engine;
    Ok(Value::Bool(match argument(args, 0) {
        Value::Number(value) => value.is_finite() && math::trunc(value) == value,
        _ => false,
    }))
}

fn number_is_safe_integer(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let _ = engine;
    Ok(Value::Bool(match argument(args, 0) {
        Value::Number(value) => {
            value.is_finite()
                && math::trunc(value) == value
                && value.abs() <= 9_007_199_254_740_991.0
        }
        _ => false,
    }))
}

// ------------------------------------------------------------- más estáticos

fn array_from(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let source = argument(args, 0);
    let mut values = match &source {
        Value::Object(id)
            if !matches!(
                engine.heap().get_property(*id, "@@iterator"),
                Value::Undefined
            ) =>
        {
            engine.iterate_values(&source)?
        }
        Value::Object(id) => match engine.heap().get(*id) {
            Some(Object::Array(_)) => engine.heap().array_elements(*id).unwrap_or_default(),
            _ => {
                let length = match engine.heap().get_property(*id, "length") {
                    Value::Number(length) => length.max(0.0) as usize,
                    _ => 0,
                };
                (0..length)
                    .map(|index| engine.heap().get_property(*id, &index.to_string()))
                    .collect()
            }
        },
        Value::Str(text) => text.chars().map(|c| Value::str(&c.to_string())).collect(),
        _ => Vec::new(),
    };
    // `Array.from(iterable, fn)` maps every element through `fn`.
    if let Some(mapper) = args.get(1).cloned()
        && matches!(mapper, Value::Object(_))
    {
        for (index, value) in values.iter_mut().enumerate() {
            *value = engine.call_function(
                mapper.clone(),
                Value::Undefined,
                alloc::vec![value.clone(), Value::Number(index as f64)],
            )?;
        }
    }
    Ok(make_array(engine, values))
}

fn array_of(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(make_array(engine, args.to_vec()))
}

fn object_get_prototype_of(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    match argument(args, 0) {
        Value::Object(id) => Ok(match engine.heap().get(id) {
            Some(Object::Plain(plain)) => match plain.prototype {
                Some(prototype) => Value::Object(prototype),
                None => Value::Null,
            },
            _ => Value::Null,
        }),
        _ => Ok(Value::Null),
    }
}

fn object_has_own(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let key = argument(args, 1).to_property_key(engine.heap());
    Ok(Value::Bool(match argument(args, 0) {
        Value::Object(id) => engine.heap().attributes(id, &key).is_some(),
        _ => false,
    }))
}

fn object_entries(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let entries = match argument(args, 0) {
        Value::Object(id) => {
            let keys = engine.heap().own_keys(id);
            let mut entries = Vec::with_capacity(keys.len());
            for key in keys {
                let value = engine.heap().get_property(id, &key);
                let pair = make_array(engine, alloc::vec![Value::str(&key), value]);
                entries.push(pair);
            }
            entries
        }
        _ => Vec::new(),
    };
    Ok(make_array(engine, entries))
}

// ------------------------------------------------- constructores globales

fn wrap_primitive(engine: &mut Engine, this: &Value, primitive: Value) {
    if let Value::Object(id) = this {
        engine
            .heap_mut()
            .set_hidden_property(*id, "$prim", primitive);
    }
}

fn wrapper_value_of(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    match this {
        Value::Object(id) => Ok(engine.heap().primitive_of(id).unwrap_or(Value::Undefined)),
        other => Ok(other),
    }
}

fn wrapper_to_string(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let primitive = match this {
        Value::Object(id) => engine.heap().primitive_of(id).unwrap_or(Value::Undefined),
        other => other,
    };
    Ok(Value::str(&primitive.to_js_string(engine.heap())))
}

fn object_method(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if let Value::Object(id) = &this {
        // `hasOwnProperty` is the only extra method the object cache exposes.
        if !args.is_empty() {
            let key = argument(args, 0).to_js_string(engine.heap());
            return Ok(Value::Bool(match engine.heap().get(*id) {
                Some(Object::Plain(plain)) => plain.props.iter().any(|(name, ..)| name == &key),
                Some(Object::Array(_)) => key == "length",
                _ => false,
            }));
        }
    }
    Ok(Value::str("[object Object]"))
}

pub fn wrapper_methods() -> &'static [(&'static str, NativeFn)] {
    &[
        ("valueOf", wrapper_value_of),
        ("toString", wrapper_to_string),
        ("@@object", object_method),
    ]
}

fn string_constructor(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = match args.first() {
        None => String::new(),
        Some(value) => value.to_js_string(engine.heap()),
    };
    wrap_primitive(engine, &this, Value::str(&text));
    Ok(Value::str(&text))
}

fn number_constructor(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let number = match args.first() {
        None => 0.0,
        // The one explicit BigInt to Number conversion.
        Some(Value::BigInt(big)) => **big as f64,
        Some(value) => value.to_number(engine.heap())?,
    };
    wrap_primitive(engine, &this, Value::Number(number));
    Ok(Value::Number(number))
}

fn boolean_constructor(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = argument(args, 0).truthy();
    wrap_primitive(engine, &this, Value::Bool(value));
    Ok(Value::Bool(value))
}

fn array_constructor(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    if args.len() == 1
        && let Value::Number(length) = args[0]
    {
        let length = length.max(0.0) as usize;
        return Ok(make_array(engine, alloc::vec![Value::Undefined; length]));
    }
    Ok(make_array(engine, args.to_vec()))
}

fn number_to_string_radix(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = match this {
        Value::Number(value) => value,
        _ => return Err(JsError::new("toString on a non-number", 0, 0)),
    };
    let radix = number_argument(engine, args, 0, 10.0)? as u32;
    if radix == 10 || !(2..=36).contains(&radix) || !value.is_finite() {
        return Ok(Value::str(
            &Value::Number(value).to_js_string(engine.heap()),
        ));
    }
    if math::trunc(value) != value {
        // Fractions keep their decimal form; browsers also use letters here,
        // and a wrong digit is worse than an honest decimal.
        return Ok(Value::str(
            &Value::Number(value).to_js_string(engine.heap()),
        ));
    }
    let mut number = value.abs() as u64;
    let mut digits = String::new();
    if number == 0 {
        digits.push('0');
    }
    while number > 0 {
        let digit = (number % radix as u64) as u32;
        let symbol = if digit < 10 {
            (b'0' + digit as u8) as char
        } else {
            (b'a' + (digit - 10) as u8) as char
        };
        digits.insert(0, symbol);
        number /= radix as u64;
    }
    if value < 0.0 {
        digits.insert(0, '-');
    }
    Ok(Value::str(&digits))
}

fn date_parse(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(parse_date(
        &argument(args, 0).to_js_string(engine.heap()),
    )))
}

fn date_now(engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(engine.now_ms() as f64))
}

/// Days since the epoch to a civil (year, month, day) date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_index = (month as i64 + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn date_parts(time: f64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let millis = if time.is_finite() { time as i64 } else { 0 };
    let days = millis.div_euclid(86_400_000);
    let rest = millis.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    (
        year,
        month,
        day,
        (rest / 3_600_000) as u32,
        ((rest / 60_000) % 60) as u32,
        ((rest / 1_000) % 60) as u32,
        (rest % 1_000) as u32,
    )
}

pub fn date_iso(time: f64) -> String {
    if !time.is_finite() {
        return String::from("Invalid Date");
    }
    let (year, month, day, hours, minutes, seconds, millis) = date_parts(time);
    let mut text = alloc::format!(
        "{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z"
    );
    if year < 0 {
        text = alloc::format!(
            "-{:06}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z",
            -year
        );
    }
    text
}

fn parse_date(text: &str) -> f64 {
    let bytes: Vec<char> = text.chars().collect();
    let digits = |start: usize, count: usize| -> Option<i64> {
        let slice: String = bytes.get(start..start + count)?.iter().collect();
        slice.parse::<i64>().ok()
    };
    let Some(year) = digits(0, 4) else {
        return f64::NAN;
    };
    let month = match bytes.get(4).copied() {
        Some('-') => digits(5, 2).unwrap_or(1),
        _ => 1,
    } as u32;
    let day = if bytes.get(7) == Some(&'-') {
        digits(8, 2).unwrap_or(1) as u32
    } else {
        1
    };
    let hours = if bytes.get(10) == Some(&'T') || bytes.get(10) == Some(&' ') {
        digits(11, 2).unwrap_or(0) as u32
    } else {
        0
    };
    let minutes = if bytes.get(13) == Some(&':') {
        digits(14, 2).unwrap_or(0) as u32
    } else {
        0
    };
    let seconds = if bytes.get(16) == Some(&':') {
        digits(17, 2).unwrap_or(0) as u32
    } else {
        0
    };
    let millis = if bytes.get(19) == Some(&'.') {
        digits(20, 3).unwrap_or(0) as u32
    } else {
        0
    };
    ((days_from_civil(year, month, day) * 86_400
        + hours as i64 * 3_600
        + minutes as i64 * 60
        + seconds as i64) as f64)
        * 1_000.0
        + millis as f64
}

fn date_this(engine: &Engine, this: &Value) -> Result<f64, JsError> {
    match this {
        Value::Object(id) => match engine.heap().get(*id) {
            Some(Object::Date { time }) => Ok(*time),
            _ => Err(JsError::new("not a Date", 0, 0)),
        },
        _ => Err(JsError::new("not a Date", 0, 0)),
    }
}

fn date_constructor(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let time = if args.len() >= 2 {
        let field = |index: usize, default: f64| -> f64 {
            match args.get(index) {
                Some(value) => value.to_number(engine.heap()).unwrap_or(default),
                None => default,
            }
        };
        let year = field(0, 0.0) as i64;
        let month = field(1, 0.0) as u32 + 1;
        let day = field(2, 1.0) as u32;
        let hours = field(3, 0.0) as u32;
        let minutes = field(4, 0.0) as u32;
        let seconds = field(5, 0.0) as u32;
        let millis = field(6, 0.0) as u32;
        (days_from_civil(year, month.clamp(1, 12), day.max(1)) * 86_400
            + hours as i64 * 3_600
            + minutes as i64 * 60
            + seconds as i64) as f64
            * 1_000.0
            + millis as f64
    } else {
        match args.first() {
            None | Some(Value::Undefined) => engine.now_ms() as f64,
            Some(Value::Number(number)) => *number,
            Some(other) => parse_date(&other.to_js_string(engine.heap())),
        }
    };
    let _ = &this;
    Ok(Value::Object(
        engine.heap_mut().alloc(Object::Date { time }),
    ))
}

fn date_get_time(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(date_this(engine, &this)?))
}

fn date_iso_string(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::str(&date_iso(date_this(engine, &this)?)))
}

fn date_field(engine: &mut Engine, this: Value, index: usize) -> Result<Value, JsError> {
    let time = date_this(engine, &this)?;
    let (year, month, day, hours, minutes, seconds, millis) = date_parts(time);
    let value = match index {
        0 => year as f64,
        1 => month as f64 - 1.0,
        2 => day as f64,
        3 => hours as f64,
        4 => minutes as f64,
        5 => seconds as f64,
        6 => millis as f64,
        _ => f64::NAN,
    };
    Ok(Value::Number(value))
}

fn date_day_of_week(engine: &mut Engine, this: Value) -> Result<Value, JsError> {
    let time = date_this(engine, &this)?;
    let millis = if time.is_finite() { time as i64 } else { 0 };
    let days = millis.div_euclid(86_400_000);
    Ok(Value::Number((days + 4).rem_euclid(7) as f64))
}

macro_rules! date_getter {
    ($name:ident, $index:expr) => {
        fn $name(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
            date_field(engine, this, $index)
        }
    };
}
date_getter!(date_get_full_year, 0);
date_getter!(date_get_month, 1);
date_getter!(date_get_date, 2);
date_getter!(date_get_hours, 3);
date_getter!(date_get_minutes, 4);
date_getter!(date_get_seconds, 5);
date_getter!(date_get_milliseconds, 6);

fn date_get_day(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    date_day_of_week(engine, this)
}

pub fn date_methods() -> &'static [(&'static str, NativeFn)] {
    &[
        ("getTime", date_get_time),
        ("valueOf", date_get_time),
        ("toISOString", date_iso_string),
        ("toJSON", date_iso_string),
        ("toString", date_iso_string),
        ("getFullYear", date_get_full_year),
        ("getUTCFullYear", date_get_full_year),
        ("getMonth", date_get_month),
        ("getUTCMonth", date_get_month),
        ("getDate", date_get_date),
        ("getUTCDate", date_get_date),
        ("getDay", date_get_day),
        ("getUTCDay", date_get_day),
        ("getHours", date_get_hours),
        ("getUTCHours", date_get_hours),
        ("getMinutes", date_get_minutes),
        ("getUTCMinutes", date_get_minutes),
        ("getSeconds", date_get_seconds),
        ("getUTCSeconds", date_get_seconds),
        ("getMilliseconds", date_get_milliseconds),
        ("getUTCMilliseconds", date_get_milliseconds),
    ]
}

fn promise_all(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let values = match argument(args, 0) {
        Value::Object(id) => match engine.heap().array_elements(id) {
            Some(items) => items,
            None => engine
                .iterate(&Value::Object(id))
                .map_err(|_| JsError::new("Promise.all needs an iterable", 0, 0))?,
        },
        _ => Vec::new(),
    };
    let result = make_promise(engine)?;
    let count = values.len();
    let results = make_array(engine, alloc::vec![Value::Undefined; count]);
    let all = engine.heap_mut().alloc_plain();
    engine
        .heap_mut()
        .set_property(all, "$results", results.clone());
    engine
        .heap_mut()
        .set_property(all, "$promise", Value::Object(result));
    engine
        .heap_mut()
        .set_property(all, "$remaining", Value::Number(count as f64));
    if count == 0 {
        engine.settle_promise(result, 1.0, results);
        return Ok(Value::Object(result));
    }
    let mut pending = 0usize;
    for (index, value) in values.into_iter().enumerate() {
        let then = match &value {
            Value::Object(id) if promise_state(engine, *id) >= 0.0 => {
                engine.heap().get_property(*id, "then")
            }
            _ => Value::Undefined,
        };
        if then.is_nullish() {
            store_all_result(engine, all, index, value);
            continue;
        }
        pending += 1;
        let collect = engine.heap_mut().alloc(Object::Native {
            name: String::from("Promise.all"),
            function: all_collect,
            props: Vec::new(),
        });
        engine
            .heap_mut()
            .set_property(collect, "$all", Value::Object(all));
        engine
            .heap_mut()
            .set_property(collect, "$index", Value::Number(index as f64));
        engine
            .heap_mut()
            .set_property(collect, "$pass_this", Value::Bool(true));
        let reject = engine.heap_mut().alloc(Object::Native {
            name: String::from("Promise.all"),
            function: all_reject,
            props: Vec::new(),
        });
        engine
            .heap_mut()
            .set_property(reject, "$all", Value::Object(all));
        engine
            .heap_mut()
            .set_property(reject, "$pass_this", Value::Bool(true));
        engine.call_function(
            then,
            value,
            alloc::vec![Value::Object(collect), Value::Object(reject)],
        )?;
    }
    if pending == 0 {
        engine.settle_promise(result, 1.0, results);
    }
    Ok(Value::Object(result))
}

fn store_all_result(engine: &mut Engine, all: ObjId, index: usize, value: Value) {
    let results = match engine.heap().get_property(all, "$results") {
        Value::Object(id) => id,
        _ => return,
    };
    engine
        .heap_mut()
        .set_property(results, &index.to_string(), value);
    let remaining = match engine.heap().get_property(all, "$remaining") {
        Value::Number(number) => number - 1.0,
        _ => 0.0,
    };
    engine
        .heap_mut()
        .set_property(all, "$remaining", Value::Number(remaining));
    if remaining <= 0.0 {
        let promise = match engine.heap().get_property(all, "$promise") {
            Value::Object(id) => id,
            _ => return,
        };
        engine.settle_promise(promise, 1.0, Value::Object(results));
    }
}

fn all_collect(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if let Value::Object(id) = this {
        let all = engine.heap().get_property(id, "$all");
        let index = engine.heap().get_property(id, "$index");
        if let (Value::Object(all), Value::Number(index)) = (all, index) {
            store_all_result(engine, all, index as usize, argument(args, 0));
        }
    }
    Ok(Value::Undefined)
}

fn all_reject(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if let Value::Object(id) = this
        && let Value::Object(all) = engine.heap().get_property(id, "$all")
        && let Value::Object(promise) = engine.heap().get_property(all, "$promise")
    {
        engine.settle_promise(promise, 2.0, argument(args, 0));
    }
    Ok(Value::Undefined)
}

// ------------------------------------------------------------ temporizadores

fn timer_delay(engine: &mut Engine, args: &[Value]) -> f64 {
    match args.get(1) {
        None | Some(Value::Undefined) => 0.0,
        Some(value) => value.to_number(engine.heap()).unwrap_or(0.0).max(0.0),
    }
}

fn set_timer(engine: &mut Engine, args: &[Value], every: bool) -> Result<Value, JsError> {
    let callback = argument(args, 0);
    if !matches!(callback, Value::Object(_)) {
        return Err(JsError::new("timer without a function", 0, 0));
    }
    let delay = timer_delay(engine, args) as u64;
    let rest: Vec<Value> = args.iter().skip(2).cloned().collect();
    Ok(Value::Number(
        engine.add_timer(callback, rest, delay, every),
    ))
}

fn set_timeout(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    set_timer(engine, args, false)
}

fn set_interval(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    set_timer(engine, args, true)
}

fn clear_timer(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    if let Some(Value::Number(id)) = args.first() {
        engine.clear_timer(*id);
    }
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------- promesas

fn promise_prototype_id(engine: &Engine) -> Option<ObjId> {
    match engine.global_value("Promise") {
        Value::Object(promise) => match engine.heap().get_property(promise, "prototype") {
            Value::Object(prototype) => Some(prototype),
            _ => None,
        },
        _ => None,
    }
}

fn make_promise(engine: &mut Engine) -> Result<ObjId, JsError> {
    let id = engine.heap_mut().alloc_plain();
    if let Some(prototype) = promise_prototype_id(engine)
        && let Some(Object::Plain(plain)) = engine.heap_mut().get_mut(id)
    {
        plain.prototype = Some(prototype);
    }
    engine
        .heap_mut()
        .set_property(id, "$state", Value::Number(0.0));
    engine
        .heap_mut()
        .set_property(id, "$value", Value::Undefined);
    Ok(id)
}

fn promise_state(engine: &Engine, id: ObjId) -> f64 {
    match engine.heap().get_property(id, "$state") {
        Value::Number(state) => state,
        _ => 0.0,
    }
}

fn promise_this(engine: &Engine, this: &Value) -> Result<ObjId, JsError> {
    match this {
        Value::Object(id) if promise_state(engine, *id) >= 0.0 => Ok(*id),
        _ => Err(JsError::new("not a promise", 0, 0)),
    }
}

/// Promise that a `resolve`/`reject` native belongs to.
fn promise_target(engine: &Engine, this: &Value) -> Option<ObjId> {
    match this {
        Value::Object(id) => match engine.heap().get_property(*id, "$target") {
            Value::Object(target) => Some(target),
            _ => None,
        },
        _ => None,
    }
}

fn settle_from_native(
    engine: &mut Engine,
    this: &Value,
    state: f64,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = engine
        .take_pending_promise()
        .or_else(|| promise_target(engine, this));
    if let Some(id) = target {
        engine.settle_promise(id, state, argument(args, 0));
    }
    Ok(Value::Undefined)
}

fn promise_resolve_native(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    settle_from_native(engine, &this, 1.0, args)
}

fn promise_reject_native(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    settle_from_native(engine, &this, 2.0, args)
}

fn promise_constructor(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = match this {
        Value::Object(id) => id,
        _ => make_promise(engine)?,
    };
    if let Some(prototype) = promise_prototype_id(engine)
        && let Some(Object::Plain(plain)) = engine.heap_mut().get_mut(id)
    {
        plain.prototype = Some(prototype);
    }
    engine
        .heap_mut()
        .set_property(id, "$state", Value::Number(0.0));
    engine
        .heap_mut()
        .set_property(id, "$value", Value::Undefined);

    let executor = argument(args, 0);
    if matches!(executor, Value::Object(_)) {
        let resolve = native_object(engine, "resolve", promise_resolve_native);
        let reject = native_object(engine, "reject", promise_reject_native);
        // The resolvers remember their promise, so they still work later.
        for resolver in [&resolve, &reject] {
            if let Value::Object(resolver_id) = resolver {
                engine
                    .heap_mut()
                    .set_property(*resolver_id, "$target", Value::Object(id));
            }
        }
        engine.set_pending_promise(id);
        let outcome =
            engine.call_function(executor, Value::Undefined, alloc::vec![resolve, reject]);
        engine.take_pending_promise();
        if let Err(error) = outcome {
            engine.settle_promise(id, 2.0, Value::str(&error.message));
        }
    }
    Ok(Value::Object(id))
}

/// Remember a callback for a promise that is still pending.
fn register_continuation(
    engine: &mut Engine,
    id: ObjId,
    callback: Value,
    child: ObjId,
    catching: bool,
) {
    let pair = make_array(
        engine,
        alloc::vec![callback, Value::Object(child), Value::Bool(catching)],
    );
    let list = match engine.heap().get_property(id, "$cb") {
        Value::Object(list) if matches!(engine.heap().get(list), Some(Object::Array(_))) => list,
        _ => {
            let list = match make_array(engine, Vec::new()) {
                Value::Object(list) => list,
                _ => return,
            };
            engine
                .heap_mut()
                .set_property(id, "$cb", Value::Object(list));
            list
        }
    };
    let mut elements = engine.heap().array_elements(list).unwrap_or_default();
    elements.push(pair);
    if let Some(slot) = engine.heap_mut().array_mut(list) {
        *slot = elements;
    }
}

fn promise_then(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let id = promise_this(engine, &this)?;
    let child = make_promise(engine)?;
    let callback = argument(args, 0);
    let state = promise_state(engine, id);
    let value = engine.heap().get_property(id, "$value");
    if state != 0.0 {
        engine.queue_microtask(callback, value, Some(child), state, false);
    } else {
        register_continuation(engine, id, callback, child, false);
    }
    Ok(Value::Object(child))
}

fn promise_catch(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    // `catch` is `then` that only fires on rejection.
    let id = promise_this(engine, &this)?;
    let child = make_promise(engine)?;
    let callback = argument(args, 0);
    let state = promise_state(engine, id);
    let value = engine.heap().get_property(id, "$value");
    if state != 0.0 {
        engine.queue_microtask(callback, value, Some(child), state, true);
    } else {
        register_continuation(engine, id, callback, child, true);
    }
    Ok(Value::Object(child))
}

fn promise_static_resolve(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = make_promise(engine)?;
    engine.settle_promise(id, 1.0, argument(args, 0));
    Ok(Value::Object(id))
}

fn promise_static_reject(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = make_promise(engine)?;
    engine.settle_promise(id, 2.0, argument(args, 0));
    Ok(Value::Object(id))
}

// ------------------------------------------------------- URI encoding

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Percent-encode a string the way `encodeURI`/`encodeURIComponent` do.
fn encode_uri_text(text: &str, component: bool) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        let unreserved = ch.is_ascii_alphanumeric()
            || matches!(ch, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')');
        let reserved = !component
            && matches!(
                ch,
                ';' | '/' | '?' | ':' | '@' | '&' | '=' | '+' | '$' | ',' | '#'
            );
        if unreserved || reserved {
            out.push(ch);
        } else {
            let mut buffer = [0u8; 4];
            for byte in ch.encode_utf8(&mut buffer).as_bytes() {
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0F) as usize] as char);
            }
        }
    }
    out
}

fn decode_uri_text(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode_uri(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::str(&encode_uri_text(
        &text_argument(engine, args, 0),
        false,
    )))
}

fn encode_uri_component(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::str(&encode_uri_text(
        &text_argument(engine, args, 0),
        true,
    )))
}

fn decode_uri(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::str(&decode_uri_text(&text_argument(
        engine, args, 0,
    ))))
}

fn decode_uri_component(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::str(&decode_uri_text(&text_argument(
        engine, args, 0,
    ))))
}

// ------------------------------------------------------------------ Object

/// `===`, except that `NaN` is itself and the two zeros differ.
fn object_is(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let (a, b) = (argument(args, 0), argument(args, 1));
    let same = match (&a, &b) {
        (Value::Number(a), Value::Number(b)) => {
            a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
        }
        (Value::Str(a), Value::Str(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Object(a), Value::Object(b)) => a == b,
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        _ => false,
    };
    let _ = engine;
    Ok(Value::Bool(same))
}

fn object_keys(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let keys = match argument(args, 0) {
        Value::Object(id) => engine.heap().own_keys(id),
        _ => Vec::new(),
    };
    let values: Vec<Value> = keys.iter().map(|key| Value::str(key)).collect();
    Ok(make_array(engine, values))
}

fn object_values(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let values = match argument(args, 0) {
        Value::Object(id) => {
            let keys = engine.heap().own_keys(id);
            keys.iter()
                .map(|key| engine.heap().get_property(id, key))
                .collect()
        }
        _ => Vec::new(),
    };
    Ok(make_array(engine, values))
}

fn object_create(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let prototype = match argument(args, 0) {
        Value::Object(id) => Some(id),
        _ => None,
    };
    let id = engine.heap_mut().alloc(Object::Plain(PlainObject {
        props: Vec::new(),
        prototype,
        getters: Vec::new(),
        setters: Vec::new(),
    }));
    Ok(Value::Object(id))
}

fn object_assign(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let target = match argument(args, 0) {
        Value::Object(id) => id,
        _ => return Err(JsError::new("Object.assign needs an object", 0, 0)),
    };
    for source in args.iter().skip(1) {
        if let Value::Object(id) = source {
            for key in engine.heap().own_keys(*id) {
                let value = engine.heap().get_property(*id, &key);
                engine.heap_mut().set_property(target, &key, value);
            }
        }
    }
    Ok(Value::Object(target))
}

fn object_define_property(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = match argument(args, 0) {
        Value::Object(id) => id,
        _ => return Err(JsError::new("Object.defineProperty needs an object", 0, 0)),
    };
    let key = argument(args, 1).to_property_key(engine.heap());
    let descriptor = match argument(args, 2) {
        Value::Object(id) => id,
        _ => {
            return Err(JsError::new(
                "Object.defineProperty needs a descriptor",
                0,
                0,
            ));
        }
    };
    // An accessor descriptor installs `get`/`set` instead of a data property.
    let getter = engine.heap().get_property(descriptor, "get");
    let setter = engine.heap().get_property(descriptor, "set");
    let callable = |value: &Value| matches!(value, Value::Object(_));
    if callable(&getter) || callable(&setter) {
        if callable(&getter) {
            engine
                .heap_mut()
                .define_accessor(target, &key, getter, true);
        }
        if callable(&setter) {
            engine
                .heap_mut()
                .define_accessor(target, &key, setter, false);
        }
        return Ok(Value::Object(target));
    }
    let value = engine.heap().get_property(descriptor, "value");
    engine.heap_mut().set_property(target, &key, value);
    let flag = |name: &str, engine: &Engine| engine.heap().get_property(descriptor, name).truthy();
    let attr = Attr {
        writable: flag("writable", engine),
        enumerable: flag("enumerable", engine),
        configurable: flag("configurable", engine),
    };
    engine.heap_mut().set_attributes(target, &key, attr);
    Ok(Value::Object(target))
}

fn object_freeze(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    if let Value::Object(id) = argument(args, 0) {
        for key in engine.heap().own_keys(id) {
            engine.heap_mut().set_attributes(id, &key, Attr::frozen());
        }
    }
    Ok(argument(args, 0))
}

fn object_set_prototype_of(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let (Value::Object(target), Value::Object(proto)) = (argument(args, 0), argument(args, 1)) {
        engine.heap_mut().set_prototype(target, proto);
    }
    Ok(argument(args, 0))
}

fn object_define_properties(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Value::Object(target) = argument(args, 0) else {
        return Err(JsError::new(
            "Object.defineProperties needs an object",
            0,
            0,
        ));
    };
    let Value::Object(descriptors) = argument(args, 1) else {
        return Ok(Value::Object(target));
    };
    for key in engine.heap().own_keys(descriptors) {
        let Value::Object(descriptor) = engine.heap().get_property(descriptors, &key) else {
            continue;
        };
        let value = engine.heap().get_property(descriptor, "value");
        engine.heap_mut().set_property(target, &key, value);
    }
    Ok(Value::Object(target))
}

fn string_is_well_formed(
    _engine: &mut Engine,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::Bool(true))
}

fn string_to_well_formed(
    engine: &mut Engine,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let text = string_this(engine, &this)?;
    Ok(Value::str(&text))
}

fn object_is_extensible(
    _engine: &mut Engine,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::Bool(true))
}

fn object_is_sealed(_engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Bool(false))
}

fn object_get_own_property_descriptor(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(Value::Object(id)) = args.first() else {
        return Ok(Value::Undefined);
    };
    let key = text_argument(engine, args, 1);
    if engine.heap().get_property(*id, &key) == Value::Undefined
        && !engine.heap().own_keys(*id).iter().any(|own| own == &key)
    {
        return Ok(Value::Undefined);
    }
    let descriptor = engine.create_object();
    let value = engine.heap().get_property(*id, &key);
    engine.set_property_value(&descriptor, "value", value);
    engine.set_property_value(&descriptor, "writable", Value::Bool(true));
    engine.set_property_value(&descriptor, "enumerable", Value::Bool(true));
    engine.set_property_value(&descriptor, "configurable", Value::Bool(true));
    Ok(descriptor)
}

// ------------------------------------------------------------- text and base64

fn text_encoder_constructor(
    engine: &mut Engine,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let encoder = engine.create_object();
    engine.set_property_value(&encoder, "encoding", Value::str("utf-8"));
    engine.define_method(&encoder, "encode", text_encode);
    Ok(encoder)
}

fn text_decoder_constructor(
    engine: &mut Engine,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let decoder = engine.create_object();
    engine.set_property_value(&decoder, "encoding", Value::str("utf-8"));
    engine.define_method(&decoder, "decode", text_decode);
    Ok(decoder)
}

fn text_encode(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = text_argument(engine, args, 0);
    let mut bytes = Vec::new();
    for character in text.chars() {
        let mut buffer = [0u8; 4];
        bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
    }
    let length = bytes.len() as f64;
    let values: Vec<Value> = bytes
        .into_iter()
        .map(|byte| Value::Number(f64::from(byte)))
        .collect();
    let encoded = engine.heap_mut().alloc_array(values);
    engine
        .heap_mut()
        .set_property(encoded, "byteLength", Value::Number(length));
    Ok(Value::Object(encoded))
}

fn text_decode(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let bytes = match args.first() {
        Some(Value::Object(id)) => engine.heap().array_elements(*id).unwrap_or_default(),
        _ => Vec::new(),
    };
    let bytes: Vec<u8> = bytes
        .into_iter()
        .map(|value| value.to_number(engine.heap()).unwrap_or(0.0) as u8)
        .collect();
    Ok(Value::str(String::from_utf8_lossy(&bytes).as_ref()))
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or(0);
        let c = chunk.get(2).copied().unwrap_or(0);
        out.push(ALPHABET[(a >> 2) as usize] as char);
        out.push(ALPHABET[(((a & 3) << 4) | (b >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(((b & 15) << 2) | (c >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(c & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn btoa(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = text_argument(engine, args, 0);
    let bytes: Vec<u8> = text.chars().map(|c| c as u32 as u8).collect();
    Ok(Value::str(&base64_encode(&bytes)))
}

fn atob(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = text_argument(engine, args, 0);
    let mut bytes = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for character in text.bytes() {
        let value = match character {
            b'A'..=b'Z' => character - b'A',
            b'a'..=b'z' => character - b'a' + 26,
            b'0'..=b'9' => character - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Ok(Value::str(String::from_utf8_lossy(&bytes).as_ref()))
}

// --------------------------------------------------------------- typed arrays

#[derive(Clone, Copy)]
enum TypedElement {
    Uint8,
    Uint8Clamped,
    Int8,
    Uint16,
    Int16,
    Uint32,
    Int32,
    Float32,
    Float64,
}

impl TypedElement {
    fn bytes(self) -> f64 {
        match self {
            TypedElement::Uint8 | TypedElement::Uint8Clamped | TypedElement::Int8 => 1.0,
            TypedElement::Uint16 | TypedElement::Int16 => 2.0,
            TypedElement::Uint32 | TypedElement::Int32 | TypedElement::Float32 => 4.0,
            TypedElement::Float64 => 8.0,
        }
    }

    fn normalize(self, value: f64) -> f64 {
        match self {
            TypedElement::Uint8 => value as i64 as u8 as f64,
            TypedElement::Uint8Clamped => value.clamp(0.0, 255.0) as u8 as f64,
            TypedElement::Int8 => value as i64 as u8 as i8 as f64,
            TypedElement::Uint16 => value as i64 as u16 as f64,
            TypedElement::Int16 => value as i64 as u16 as i16 as f64,
            TypedElement::Uint32 => value as i64 as u32 as f64,
            TypedElement::Int32 => value as i64 as u32 as i32 as f64,
            TypedElement::Float32 | TypedElement::Float64 => value,
        }
    }
}

/// A typed array is represented as an ordinary array of numbers with the
/// `byteLength` an indexed view reports; `set` copies through `Array` methods.
fn typed_array(
    engine: &mut Engine,
    args: &[Value],
    element: TypedElement,
) -> Result<Value, JsError> {
    let values = match argument(args, 0) {
        Value::Number(length) => {
            let length = if length > 0.0 { length as usize } else { 0 };
            let length = length.min(1_000_000);
            let mut values = Vec::with_capacity(length);
            values.resize(length, Value::Number(0.0));
            values
        }
        Value::Object(id) => {
            let source = engine.heap().array_elements(id).unwrap_or_default();
            let mut values = Vec::with_capacity(source.len());
            for value in source {
                let number = value.to_number(engine.heap()).unwrap_or(0.0);
                values.push(Value::Number(element.normalize(number)));
            }
            values
        }
        _ => Vec::new(),
    };
    let length = values.len() as f64;
    let array = engine.heap_mut().alloc_array(values);
    engine
        .heap_mut()
        .set_property(array, "byteLength", Value::Number(length * element.bytes()));
    engine
        .heap_mut()
        .set_property(array, "byteOffset", Value::Number(0.0));
    let buffer = engine.heap_mut().alloc_array(Vec::new());
    engine
        .heap_mut()
        .set_property(array, "buffer", Value::Object(buffer));
    Ok(Value::Object(array))
}

fn uint8_array(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    typed_array(engine, args, TypedElement::Uint8)
}

fn int8_array(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    typed_array(engine, args, TypedElement::Int8)
}

fn uint8_clamped_array(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    typed_array(engine, args, TypedElement::Uint8Clamped)
}

fn uint16_array(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    typed_array(engine, args, TypedElement::Uint16)
}

fn int16_array(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    typed_array(engine, args, TypedElement::Int16)
}

fn uint32_array(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    typed_array(engine, args, TypedElement::Uint32)
}

fn int32_array(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    typed_array(engine, args, TypedElement::Int32)
}

fn float32_array(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    typed_array(engine, args, TypedElement::Float32)
}

fn float64_array(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    typed_array(engine, args, TypedElement::Float64)
}

fn array_buffer_constructor(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let length = argument(args, 0).to_number(engine.heap()).unwrap_or(0.0);
    let length = if length > 0.0 { length as usize } else { 0 };
    let length = length.min(1_000_000);
    let mut bytes = Vec::with_capacity(length);
    bytes.resize(length, Value::Number(0.0));
    let buffer = engine.heap_mut().alloc_array(bytes);
    engine
        .heap_mut()
        .set_property(buffer, "byteLength", Value::Number(length as f64));
    Ok(Value::Object(buffer))
}

fn data_view_constructor(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let buffer = argument(args, 0);
    let view = engine.create_object();
    engine.set_property_value(&view, "buffer", buffer);
    engine.set_property_value(&view, "byteOffset", Value::Number(0.0));
    engine.set_property_value(&view, "byteLength", Value::Number(0.0));
    for name in [
        "getUint8",
        "getInt8",
        "getUint16",
        "getInt16",
        "getUint32",
        "getInt32",
        "getFloat32",
        "getFloat64",
    ] {
        engine.define_method(&view, name, byte_view_get);
    }
    for name in [
        "setUint8",
        "setInt8",
        "setUint16",
        "setInt16",
        "setUint32",
        "setInt32",
        "setFloat32",
        "setFloat64",
    ] {
        engine.define_method(&view, name, byte_view_set);
    }
    Ok(view)
}

fn byte_view_get(_engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(0.0))
}

fn byte_view_set(_engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Undefined)
}

// ------------------------------------------------------------------ Array/String static

fn array_is_array(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Bool(match argument(args, 0) {
        Value::Object(id) => matches!(engine.heap().get(id), Some(Object::Array(_))),
        _ => false,
    }))
}

fn string_from_char_code(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut text = String::new();
    for value in args {
        let code = value.to_number(engine.heap())? as u32;
        text.push(char::from_u32(code).unwrap_or('\u{fffd}'));
    }
    Ok(Value::str(&text))
}

// ------------------------------------------------------------------ console

fn console_log(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let mut line = String::new();
    for (index, value) in args.iter().enumerate() {
        if index > 0 {
            line.push(' ');
        }
        line.push_str(&value.to_js_string(engine.heap()));
    }
    engine.push_log(line);
    Ok(Value::Undefined)
}

// ------------------------------------------------------------------ errores

fn error_of(engine: &mut Engine, args: &[Value], name: &str) -> Result<Value, JsError> {
    let message = text_argument(engine, args, 0);
    let id = engine.heap_mut().alloc(Object::Error {
        name: String::from(name),
        message,
    });
    Ok(Value::Object(id))
}

fn error_constructor(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    error_of(engine, args, "Error")
}

fn type_error_constructor(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    error_of(engine, args, "TypeError")
}

fn range_error_constructor(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    error_of(engine, args, "RangeError")
}

fn syntax_error_constructor(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    error_of(engine, args, "SyntaxError")
}

/// Fill `target` with the given natives, one own property each.
fn install(engine: &mut Engine, target: ObjId, natives: &[(&str, NativeFn)]) {
    for (name, function) in natives {
        let value = native_object(engine, name, *function);
        engine.heap_mut().set_property(target, name, value);
    }
}

/// Install the whole standard library into a fresh [`Engine`].
pub fn install_stdlib(engine: &mut Engine) {
    // Math, with its constants.
    let math_object = engine.heap_mut().alloc_plain();
    install(engine, math_object, math_functions());
    engine
        .heap_mut()
        .set_property(math_object, "PI", Value::Number(core::f64::consts::PI));
    engine
        .heap_mut()
        .set_property(math_object, "E", Value::Number(core::f64::consts::E));
    engine.heap_mut().set_property(
        math_object,
        "SQRT2",
        Value::Number(core::f64::consts::SQRT_2),
    );
    engine.heap_mut().set_property(
        math_object,
        "SQRT1_2",
        Value::Number(core::f64::consts::FRAC_1_SQRT_2),
    );
    engine
        .heap_mut()
        .set_property(math_object, "LN2", Value::Number(core::f64::consts::LN_2));
    engine
        .heap_mut()
        .set_property(math_object, "LN10", Value::Number(core::f64::consts::LN_10));
    engine.heap_mut().set_property(
        math_object,
        "LOG2E",
        Value::Number(core::f64::consts::LOG2_E),
    );
    engine.heap_mut().set_property(
        math_object,
        "LOG10E",
        Value::Number(core::f64::consts::LOG10_E),
    );
    engine.set_global_value("Math", Value::Object(math_object));

    // console.log
    let console = engine.heap_mut().alloc_plain();
    install(engine, console, &[("log", console_log)]);
    engine.set_global_value("console", Value::Object(console));

    // Object.*
    let object_object = engine.heap_mut().alloc_plain();
    install(
        engine,
        object_object,
        &[
            ("keys", object_keys),
            ("values", object_values),
            ("create", object_create),
            ("assign", object_assign),
            ("is", object_is),
            ("defineProperty", object_define_property),
            ("freeze", object_freeze),
            ("seal", object_freeze),
            ("preventExtensions", object_freeze),
            ("isExtensible", object_is_extensible),
            ("isSealed", object_is_sealed),
            ("isFrozen", object_is_sealed),
            ("getOwnPropertyNames", object_keys),
            (
                "getOwnPropertyDescriptor",
                object_get_own_property_descriptor,
            ),
            ("getPrototypeOf", object_get_prototype_of),
            ("setPrototypeOf", object_set_prototype_of),
            ("defineProperties", object_define_properties),
            ("hasOwn", object_has_own),
            ("entries", object_entries),
        ],
    );
    engine
        .heap_mut()
        .set_property(object_object, "name", Value::str("Object"));
    engine.set_global_value("Object", Value::Object(object_object));

    // Array: callable, with its statics.
    let array_constructor_object = native_object(engine, "Array", array_constructor);
    if let Value::Object(id) = array_constructor_object {
        install(
            engine,
            id,
            &[
                ("isArray", array_is_array),
                ("from", array_from),
                ("of", array_of),
            ],
        );
    }
    engine.set_global_value("Array", array_constructor_object);

    // String: callable, with fromCharCode.
    let string_constructor_object = native_object(engine, "String", string_constructor);
    if let Value::Object(id) = string_constructor_object {
        install(engine, id, &[("fromCharCode", string_from_char_code)]);
    }
    engine.set_global_value("String", string_constructor_object);

    // Number: callable, with statics and constants.
    let number_constructor_object = native_object(engine, "Number", number_constructor);
    let number_object = match number_constructor_object {
        Value::Object(id) => id,
        _ => engine.heap_mut().alloc_plain(),
    };
    install(
        engine,
        number_object,
        &[
            ("isNaN", number_is_nan),
            ("isFinite", number_is_finite),
            ("isInteger", number_is_integer),
            ("isSafeInteger", number_is_safe_integer),
            ("parseInt", parse_int),
            ("parseFloat", parse_float),
        ],
    );
    engine.heap_mut().set_property(
        number_object,
        "MAX_SAFE_INTEGER",
        Value::Number(9_007_199_254_740_991.0),
    );
    engine.heap_mut().set_property(
        number_object,
        "MIN_SAFE_INTEGER",
        Value::Number(-9_007_199_254_740_991.0),
    );
    engine
        .heap_mut()
        .set_property(number_object, "EPSILON", Value::Number(f64::EPSILON));
    engine
        .heap_mut()
        .set_property(number_object, "MAX_VALUE", Value::Number(f64::MAX));
    engine.set_global_value("Number", Value::Object(number_object));
    // `Symbol.iterator` is the engine's agreed key for the iteration protocol.
    let symbol_function = native_object(engine, "Symbol", symbol_constructor);
    let iterator_symbol = engine.heap_mut().alloc(Object::Symbol {
        key: String::from("@@iterator"),
        description: String::from("Symbol.iterator"),
    });
    if let Value::Object(id) = symbol_function {
        install(
            engine,
            id,
            &[("for", symbol_for), ("keyFor", symbol_key_for)],
        );
        engine
            .heap_mut()
            .set_property(id, "iterator", Value::Object(iterator_symbol));
    }
    engine.set_global_value("Symbol", symbol_function);
    let map_object = native_object(engine, "Map", map_constructor);
    install_collection_prototype(
        engine,
        &map_object,
        &[
            ("set", map_set as NativeFn),
            ("get", map_get),
            ("has", map_has),
            ("delete", map_delete),
            ("clear", map_clear),
            ("keys", map_keys),
            ("values", map_values),
            ("entries", map_entries_method),
            ("forEach", map_for_each),
        ],
    );
    engine.set_global_value("Map", map_object);
    let set_object = native_object(engine, "Set", set_constructor);
    install_collection_prototype(
        engine,
        &set_object,
        &[
            ("add", set_add as NativeFn),
            ("has", set_has),
            ("delete", set_delete),
            ("values", set_values),
            ("keys", set_values),
            ("entries", set_entries),
            ("forEach", set_for_each),
        ],
    );
    engine.set_global_value("Set", set_object);
    for (name, function, bytes) in [
        ("Uint8Array", uint8_array as NativeFn, 1.0),
        ("Int8Array", int8_array, 1.0),
        ("Uint8ClampedArray", uint8_clamped_array, 1.0),
        ("Uint16Array", uint16_array, 2.0),
        ("Int16Array", int16_array, 2.0),
        ("Uint32Array", uint32_array, 4.0),
        ("Int32Array", int32_array, 4.0),
        ("Float32Array", float32_array, 4.0),
        ("Float64Array", float64_array, 8.0),
    ] {
        let constructor = native_object(engine, name, function);
        if let Value::Object(id) = &constructor {
            let id = *id;
            let prototype = engine.heap_mut().alloc_plain();
            engine
                .heap_mut()
                .set_property(prototype, "BYTES_PER_ELEMENT", Value::Number(bytes));
            engine
                .heap_mut()
                .set_property(id, "prototype", Value::Object(prototype));
            engine
                .heap_mut()
                .set_property(id, "BYTES_PER_ELEMENT", Value::Number(bytes));
        }
        engine.set_global_value(name, constructor);
    }
    let array_buffer = native_object(engine, "ArrayBuffer", array_buffer_constructor);
    engine.set_global_value("ArrayBuffer", array_buffer);
    let data_view = native_object(engine, "DataView", data_view_constructor);
    engine.set_global_value("DataView", data_view);
    let text_encoder = native_object(engine, "TextEncoder", text_encoder_constructor);
    engine.set_global_value("TextEncoder", text_encoder);
    let text_decoder = native_object(engine, "TextDecoder", text_decoder_constructor);
    engine.set_global_value("TextDecoder", text_decoder);
    for (name, function) in [
        ("btoa", btoa as NativeFn),
        ("atob", atob),
        ("BigInt", crate::bigint::constructor),
    ] {
        let object = native_object(engine, name, function);
        engine.set_global_value(name, object);
    }
    if let Value::Object(id) = engine.global_value("BigInt") {
        use crate::bigint;
        install(
            engine,
            id,
            &[("asIntN", bigint::as_int_n), ("asUintN", bigint::as_uint_n)],
        );
        let prototype = engine.heap_mut().alloc_plain();
        install(
            engine,
            prototype,
            &[
                ("toString", bigint::to_string),
                ("toLocaleString", bigint::to_string),
                ("valueOf", bigint::value_of),
            ],
        );
        engine
            .heap_mut()
            .set_property(id, "prototype", Value::Object(prototype));
    }
    let boolean_constructor_object = native_object(engine, "Boolean", boolean_constructor);
    engine.set_global_value("Boolean", boolean_constructor_object);
    let regexp_object = native_object(engine, "RegExp", regexp_constructor);
    engine.set_global_value("RegExp", regexp_object);
    let date_object = native_object(engine, "Date", date_constructor);
    if let Value::Object(id) = date_object {
        install(engine, id, &[("now", date_now), ("parse", date_parse)]);
    }
    engine.set_global_value("Date", date_object);

    // Every constructor exposes a `prototype` object: pages feature-test
    // `Array.prototype.fill`, `String.prototype.trim`, `Map.prototype.entries`.
    for name in [
        "Object", "Array", "String", "Number", "Boolean", "RegExp", "Date",
    ] {
        let constructor = engine.global_value(name);
        if let Value::Object(id) = constructor {
            let prototype = engine.heap_mut().alloc_plain();
            engine
                .heap_mut()
                .set_property(prototype, "constructor", Value::Object(id));
            engine
                .heap_mut()
                .set_property(id, "prototype", Value::Object(prototype));
        }
    }
    for (name, methods) in [
        ("Object", object_prototype_methods()),
        ("Array", array_methods()),
        ("String", string_methods()),
        ("RegExp", regex_methods()),
    ] {
        let Value::Object(constructor) = engine.global_value(name) else {
            continue;
        };
        let Value::Object(prototype) = engine.heap().get_property(constructor, "prototype") else {
            continue;
        };
        install(engine, prototype, methods);
    }

    // `Function` and `Function.prototype.call/apply/bind`.
    // shortcut: functions do not inherit what a page adds to this prototype;
    // needs a real [[Prototype]] on function objects.
    let function_prototype = engine.heap_mut().alloc_plain();
    install(engine, function_prototype, function_methods());
    if let Value::Object(id) = native_object(engine, "Function", function_constructor) {
        engine
            .heap_mut()
            .set_property(id, "prototype", Value::Object(function_prototype));
        engine.set_global_value("Function", Value::Object(id));
    }

    // Promise, with its prototype and statics.
    let promise_prototype = engine.heap_mut().alloc_plain();
    install(
        engine,
        promise_prototype,
        &[("then", promise_then), ("catch", promise_catch)],
    );
    let constructor = native_object(engine, "Promise", promise_constructor);
    if let Value::Object(id) = constructor {
        engine
            .heap_mut()
            .set_property(id, "prototype", Value::Object(promise_prototype));
        let resolve = native_object(engine, "resolve", promise_static_resolve);
        let reject = native_object(engine, "reject", promise_static_reject);
        let all = native_object(engine, "all", promise_all);
        engine.heap_mut().set_property(id, "resolve", resolve);
        engine.heap_mut().set_property(id, "reject", reject);
        engine.heap_mut().set_property(id, "all", all);
    }
    engine.set_global_value("Promise", constructor);

    // Value globals every script expects.
    for (name, value) in [
        ("NaN", Value::Number(f64::NAN)),
        ("Infinity", Value::Number(f64::INFINITY)),
        ("undefined", Value::Undefined),
    ] {
        engine.set_global_value(name, value);
    }

    // Timers. They wait for the host to call `Engine::run_timers`.
    for (name, function) in [
        ("setTimeout", set_timeout as NativeFn),
        ("setInterval", set_interval as NativeFn),
        ("clearTimeout", clear_timer as NativeFn),
        ("clearInterval", clear_timer as NativeFn),
    ] {
        let value = native_object(engine, name, function);
        engine.set_global_value(name, value);
    }

    // JSON.stringify / JSON.parse
    let json = engine.heap_mut().alloc_plain();
    install(
        engine,
        json,
        &[("stringify", json_stringify), ("parse", json_parse)],
    );
    engine.set_global_value("JSON", Value::Object(json));

    // Global conversion helpers.
    for (name, function) in [
        ("eval", eval as NativeFn),
        ("parseInt", parse_int as NativeFn),
        ("parseFloat", parse_float as NativeFn),
        ("isNaN", is_nan as NativeFn),
        ("isFinite", is_finite as NativeFn),
        ("encodeURI", encode_uri as NativeFn),
        ("encodeURIComponent", encode_uri_component as NativeFn),
        ("decodeURI", decode_uri as NativeFn),
        ("decodeURIComponent", decode_uri_component as NativeFn),
    ] {
        let value = native_object(engine, name, function);
        engine.set_global_value(name, value);
    }

    // Error constructors, one per name.
    for (name, function) in [
        ("Error", error_constructor as NativeFn),
        ("TypeError", type_error_constructor as NativeFn),
        ("RangeError", range_error_constructor as NativeFn),
        ("SyntaxError", syntax_error_constructor as NativeFn),
    ] {
        let constructor = native_object(engine, name, function);
        engine.set_global_value(name, constructor);
    }
}
