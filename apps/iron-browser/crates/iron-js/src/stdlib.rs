//! The standard library, written from scratch over the VM: what its modules
//! share, plus functions, symbols, promises, errors, timers, URIs, base64 and
//! the console. The rest is in [`crate::object`], [`crate::array`],
//! [`crate::strings`], [`crate::number`], [`crate::collections`],
//! [`crate::typed`], `date`, `json`, `bigint`, `proxy` and `prelude.js`.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::JsError;
use crate::units::{self, Text};
use crate::value::{Attr, ObjId, Object, Proto, Value};
use crate::vm::{Engine, NativeFn};

type Res = Result<Value, JsError>;

// ------------------------------------------------------------------- helpers

pub(crate) fn argument(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

pub(crate) fn text_argument(
    engine: &mut Engine,
    args: &[Value],
    index: usize,
) -> Result<Text, JsError> {
    engine.text_of(args.get(index).unwrap_or(&Value::Undefined))
}

/// An error whose message starts with its class: `TypeError: …`.
pub(crate) fn fail<T>(message: impl Into<String>) -> Result<T, JsError> {
    Err(JsError::new(message, 0, 0))
}

pub(crate) fn is_callable(engine: &Engine, value: &Value) -> bool {
    value.typeof_str(engine.heap()) == "function"
}

/// An argument that must be a function.
pub(crate) fn callback(engine: &Engine, args: &[Value], index: usize) -> Res {
    let function = argument(args, index);
    if is_callable(engine, &function) {
        return Ok(function);
    }
    let text = function.to_js_string(engine.heap());
    fail(format!("TypeError: {text} is not a function"))
}

pub(crate) fn make_array(engine: &mut Engine, values: Vec<Value>) -> Value {
    Value::Object(engine.heap_mut().alloc_array(values))
}

pub(crate) fn native_object(engine: &mut Engine, name: &str, function: NativeFn) -> Value {
    Value::Object(engine.heap_mut().alloc_native(name, function))
}

/// The elements of an array, or of anything with a `length` and indices.
pub(crate) fn list_of(engine: &mut Engine, value: &Value) -> Result<Vec<Value>, JsError> {
    if let Value::Object(id) = value
        && !engine.heap().has_extras(*id)
        && let Some(elements) = engine.heap().array_elements(*id)
    {
        return Ok(elements);
    }
    let length = crate::array::length_of(engine, value)?;
    (0..length)
        .map(|index| engine.read(value, &format!("{index}")))
        .collect()
}

/// Gives `target` the natives as methods.
pub(crate) fn install(engine: &mut Engine, target: ObjId, natives: &[(&str, NativeFn)]) {
    for (name, function) in natives {
        engine.define_method(&Value::Object(target), name, *function);
    }
}

/// Where a name alone gives the wrong `length`.
pub(crate) fn set_length(engine: &mut Engine, target: ObjId, names: &[&str], length: u8) {
    let attr = Attr {
        writable: false,
        ..Attr::hidden()
    };
    let heap = engine.heap_mut();
    for name in names {
        if let Value::Object(method) = heap.get_property(target, name) {
            heap.define(method, "length", Value::Number(length.into()), attr);
        }
    }
}

/// A property nobody can change.
pub(crate) fn constant(engine: &mut Engine, target: ObjId, name: &str, value: Value) {
    let attr = Attr {
        enumerable: false,
        ..Attr::frozen()
    };
    engine.heap_mut().define(target, name, value, attr);
}

/// What `Object.prototype.toString` calls the objects of `prototype`.
pub(crate) fn tag(engine: &mut Engine, prototype: ObjId, name: &str) {
    let attr = Attr {
        writable: false,
        ..Attr::hidden()
    };
    engine
        .heap_mut()
        .define(prototype, "@@toStringTag", Value::str(name), attr);
}

/// A global class over a built-in prototype.
pub(crate) fn constructor(
    engine: &mut Engine,
    name: &str,
    function: NativeFn,
    prototype: Proto,
    methods: &[(&str, NativeFn)],
    statics: &[(&str, NativeFn)],
) -> ObjId {
    install(engine, prototype.id(), methods);
    constructor_over(engine, name, function, prototype.id(), statics)
}

fn constructor_over(
    engine: &mut Engine,
    name: &str,
    function: NativeFn,
    prototype: ObjId,
    statics: &[(&str, NativeFn)],
) -> ObjId {
    let id = engine.heap_mut().alloc_native(name, function);
    constant(engine, id, "prototype", Value::Object(prototype));
    engine
        .heap_mut()
        .set_hidden_property(prototype, "constructor", Value::Object(id));
    install(engine, id, statics);
    engine.set_global_value(name, Value::Object(id));
    id
}

/// A prototype that inherits from `parent`.
fn new_prototype(engine: &mut Engine, parent: ObjId) -> ObjId {
    let id = engine.heap_mut().alloc_plain();
    engine.heap_mut().set_prototype(id, parent);
    id
}

// ----------------------------------------------------------------- functions

fn eval(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    match args.first() {
        Some(Value::Str(source)) => engine.eval_nested(source),
        other => Ok(other.cloned().unwrap_or(Value::Undefined)),
    }
}

/// What the compiler makes of `eval(…)`, once the prelude has built the scope.
fn eval_in(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let source = text_argument(engine, args, 0)?;
    engine.eval_in(&source, argument(args, 1))
}

/// `Function('a', 'b', 'return a + b')`: compiled in the global scope.
fn make_function(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    dynamic_function(engine, args, "function")
}

fn make_generator(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    dynamic_function(engine, args, "function*")
}

fn make_async_generator(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    dynamic_function(engine, args, "async function*")
}

fn dynamic_function(engine: &mut Engine, args: &[Value], keyword: &str) -> Res {
    let mut parts: Vec<String> = args
        .iter()
        .map(|arg| engine.text_of(arg).map(String::from))
        .collect::<Result<_, _>>()?;
    let body = parts.pop().unwrap_or_default();
    let params = parts.join(",");
    let source = format!("({keyword} anonymous({params}\n) {{\n{body}\n}})");
    // `AsyncFunction` is this same object: a body that awaits is made async.
    // shortcut: an `async function` constructor of its own, when one is needed.
    if keyword == "function" && body.contains("await") && crate::parser::parse(&source).is_err() {
        return engine.eval_nested(&format!("(async {}", &source[1..]));
    }
    engine.eval_nested(&source)
}

fn function_text(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    if !is_callable(engine, &this) {
        return fail("TypeError: Function.prototype.toString requires that 'this' be a Function");
    }
    if let Value::Object(id) = &this
        && let Some(Object::Function { proto, .. }) = engine.heap().get(*id)
        && let Some(text) = proto.source.get(proto.span.clone())
        && !text.is_empty()
        && !crate::builtin::is_own_source(&proto.source)
    {
        return Ok(Value::str(text));
    }
    let name = match engine.read(&this, "name")? {
        Value::Str(name) => String::from(&*name),
        _ => String::new(),
    };
    Ok(Value::str(&format!(
        "function {name}() {{ [native code] }}"
    )))
}

// ------------------------------------------------------------------- symbols

/// Symbols the language itself looks for, as `@@name` keys.
const WELL_KNOWN: [&str; 15] = [
    "asyncDispose",
    "asyncIterator",
    "dispose",
    "hasInstance",
    "isConcatSpreadable",
    "iterator",
    "match",
    "matchAll",
    "replace",
    "search",
    "species",
    "split",
    "toPrimitive",
    "toStringTag",
    "unscopables",
];

fn make_symbol(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    if engine.new_target.is_some() {
        return fail("TypeError: Symbol is not a constructor");
    }
    let description = match argument(args, 0) {
        Value::Undefined => None,
        value => Some(engine.text_of(&value)?.into()),
    };
    let key = format!("@@symbol#{}", engine.next_symbol);
    engine.next_symbol += 1;
    let symbol = Object::Symbol {
        key: key.as_str().into(),
        description,
    };
    let id = engine.heap_mut().alloc(symbol);
    // A property only keeps the key: this leads the collector back.
    engine.heap_mut().symbols.insert(key, id);
    Ok(Value::Object(id))
}

fn symbol_for(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let description = text_argument(engine, args, 0)?;
    let mut known = engine.symbol_registry.iter();
    if let Some((_, id)) = known.find(|(key, _)| *key == *description) {
        return Ok(Value::Object(*id));
    }
    let id = engine.heap_mut().alloc(Object::Symbol {
        key: format!("@@symbol:for:{description}").into(),
        description: Some(description.as_str().into()),
    });
    engine.symbol_registry.push((description.into(), id));
    Ok(Value::Object(id))
}

fn symbol_key_for(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let id = match argument(args, 0) {
        Value::Object(id) if matches!(engine.heap().get(id), Some(Object::Symbol { .. })) => id,
        _ => return Err(JsError::new("TypeError: not a Symbol", 0, 0)),
    };
    let mut known = engine.symbol_registry.iter();
    Ok(match known.find(|(_, registered)| *registered == id) {
        Some((description, _)) => Value::str(description),
        None => Value::Undefined,
    })
}

/// The symbol itself, or the one inside an `Object(symbol)`.
fn symbol_of(engine: &Engine, value: &Value) -> Result<ObjId, JsError> {
    if let Value::Object(id) = value {
        let inner = engine.heap().primitive_of(*id);
        let id = match inner {
            Some(Value::Object(inner)) => inner,
            _ => *id,
        };
        if matches!(engine.heap().get(id), Some(Object::Symbol { .. })) {
            return Ok(id);
        }
    }
    fail("TypeError: this is not a symbol")
}

fn symbol_text(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let id = symbol_of(engine, &this)?;
    let Some(Object::Symbol { description, .. }) = engine.heap().get(id) else {
        return Ok(Value::Undefined);
    };
    let text = description.as_deref().unwrap_or("");
    Ok(Value::str(&format!("Symbol({text})")))
}

fn symbol_value(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    symbol_of(engine, &this).map(Value::Object)
}

fn install_symbol(engine: &mut Engine) {
    let id = constructor(
        engine,
        "Symbol",
        make_symbol,
        Proto::Symbol,
        &[("toString", symbol_text), ("valueOf", symbol_value)],
        &[("for", symbol_for), ("keyFor", symbol_key_for)],
    );
    let to_prim = engine
        .heap_mut()
        .alloc_native("[Symbol.toPrimitive]", symbol_value);
    engine.heap_mut().define(
        Proto::Symbol.id(),
        "@@toPrimitive",
        Value::Object(to_prim),
        Attr {
            writable: false,
            enumerable: false,
            configurable: true,
        },
    );
    for name in WELL_KNOWN {
        let symbol = engine.heap_mut().alloc(Object::Symbol {
            key: format!("@@{name}").into(),
            description: Some(format!("Symbol.{name}").into()),
        });
        constant(engine, id, name, Value::Object(symbol));
    }
    tag(engine, Proto::Symbol.id(), "Symbol");
}

// -------------------------------------------------------------------- timers

fn set_timer<const EVERY: bool>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let callback = match argument(args, 0) {
        value if is_callable(engine, &value) => value,
        value => {
            // A text is a script to run.
            let source = engine.text_of(&value)?;
            engine.eval_nested(&format!("(function () {{\n{source}\n}})"))?
        }
    };
    let delay = engine.number_of(&argument(args, 1))?.max(0.0) as u64;
    let rest = args.get(2..).unwrap_or(&[]).to_vec();
    Ok(Value::Number(
        engine.add_timer(callback, rest, delay, EVERY),
    ))
}

fn clear_timer(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    if let Some(Value::Number(id)) = args.first() {
        engine.clear_timer(*id);
    }
    Ok(Value::Undefined)
}

// ------------------------------------------------------------------ promises

fn make_promise(engine: &mut Engine) -> ObjId {
    engine.promise_object(0.0, Value::Undefined)
}

fn promise_state(engine: &Engine, value: &Value) -> Option<(ObjId, f64)> {
    let Value::Object(id) = value else {
        return None;
    };
    match engine.heap().get_property(*id, "$state") {
        Value::Number(state) => Some((*id, state)),
        _ => None,
    }
}

/// The `resolve` and `reject` of promise `id`; only the first call counts.
fn resolvers(engine: &mut Engine, id: ObjId) -> [Value; 2] {
    // Both share one flag, as the promise may stay pending after `resolve`.
    let once = engine.heap_mut().alloc_plain();
    [resolve as NativeFn, reject].map(|function| {
        let heap = engine.heap_mut();
        let resolver = heap.alloc_native("", function);
        let attr = crate::value::Attr {
            writable: false,
            ..crate::value::Attr::hidden()
        };
        heap.define(resolver, "length", Value::Number(1.0), attr);
        heap.set_hidden_property(resolver, "$target", Value::Object(id));
        heap.set_hidden_property(resolver, "$once", Value::Object(once));
        Value::Object(resolver)
    })
}

/// The promise of a resolver that was not used yet.
fn claim(engine: &mut Engine, resolver: &Value) -> Option<ObjId> {
    let Value::Object(resolver) = resolver else {
        return None;
    };
    let heap = engine.heap_mut();
    let (Value::Object(target), Value::Object(once)) = (
        heap.get_property(*resolver, "$target"),
        heap.get_property(*resolver, "$once"),
    ) else {
        return None;
    };
    if heap.get_property(once, "used").truthy() {
        return None;
    }
    heap.set_property(once, "used", Value::Bool(true));
    Some(target)
}

fn resolve(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    if let Some(id) = claim(engine, &this) {
        engine.settle_with_value(id, argument(args, 0));
    }
    Ok(Value::Undefined)
}

fn reject(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    if let Some(id) = claim(engine, &this) {
        engine.settle_promise(id, 2.0, argument(args, 0));
    }
    Ok(Value::Undefined)
}

/// Calls `function` with the resolvers of promise `id`; a throw rejects it.
fn run_executor(engine: &mut Engine, id: ObjId, function: Value, this: Value) {
    let [resolve, reject] = resolvers(engine, id);
    let outcome = engine.call_function(function, this, vec![resolve, reject.clone()]);
    if let Err(error) = outcome
        && claim(engine, &reject).is_some()
    {
        let value = engine.error_object_for(&error);
        engine.settle_promise(id, 2.0, value);
    }
}

/// A callback that turns its argument, an object whose `then` was already
/// read, into a promise.
pub(crate) fn thenable_job(engine: &mut Engine, then: Value) -> Value {
    fn run(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
        let Value::Object(job) = this else {
            return Ok(Value::Undefined);
        };
        let then = engine.heap().get_property(job, "$then");
        let id = make_promise(engine);
        // Never seen by the page: its outcome is taken as it is.
        engine
            .heap_mut()
            .set_hidden_property(id, "$plain", Value::Bool(true));
        run_executor(engine, id, then, argument(args, 0));
        Ok(Value::Object(id))
    }
    let heap = engine.heap_mut();
    let job = heap.alloc_native("", run);
    heap.set_hidden_property(job, "$then", then);
    Value::Object(job)
}

fn promise_constructor(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (Some(_), Value::Object(id)) = (engine.new_target, &this) else {
        return fail("TypeError: Promise constructor cannot be invoked without 'new'");
    };
    let executor = argument(args, 0);
    if !is_callable(engine, &executor) {
        let text = executor.to_js_string(engine.heap());
        return fail(format!(
            "TypeError: Promise resolver {text} is not a function"
        ));
    }
    let heap = engine.heap_mut();
    heap.set_hidden_property(*id, "$state", Value::Number(0.0));
    heap.set_hidden_property(*id, "$value", Value::Undefined);
    run_executor(engine, *id, executor, Value::Undefined);
    Ok(this)
}

/// Remember the callbacks for a promise that is still pending.
fn register(engine: &mut Engine, id: ObjId, callback: Value, child: ObjId, rejected: Value) {
    let entry = vec![callback, Value::Object(child), Value::Bool(false), rejected];
    let entry = make_array(engine, entry);
    let heap = engine.heap_mut();
    if let Value::Object(list) = heap.get_property(id, "$cb")
        && let Some(entries) = heap.array_mut(list)
    {
        entries.push(entry);
        return;
    }
    let list = heap.alloc_array(vec![entry]);
    heap.set_hidden_property(id, "$cb", Value::Object(list));
}

fn promise_then(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let Some((id, state)) = promise_state(engine, &this) else {
        return fail("TypeError: Promise.prototype.then called on a value that is not a promise");
    };
    let species = promise_species(engine, &this)?;
    let child = make_promise(engine);
    // Anything but a function counts as missing.
    let [fulfilled, rejected] = [0, 1].map(|index| match argument(args, index) {
        value if is_callable(engine, &value) => value,
        _ => Value::Undefined,
    });
    let value = engine.heap().get_property(id, "$value");
    if state == 2.0 {
        engine.rejection_handled(id);
    }
    if state == 0.0 {
        register(engine, id, fulfilled, child, rejected);
    } else if state == 2.0 && rejected != Value::Undefined {
        engine.queue_microtask(rejected, value, Some(child), state, true);
    } else {
        engine.queue_microtask(fulfilled, value, Some(child), state, false);
    }
    let Some(species) = species else {
        return Ok(Value::Object(child));
    };
    // Another constructor's promise follows the outcome of `child`.
    let executor = engine.heap_mut().alloc_native("", capability_executor);
    let attr = Attr {
        writable: false,
        ..Attr::hidden()
    };
    let heap = engine.heap_mut();
    heap.define(executor, "length", Value::Number(2.0), attr);
    for name in ["$resolve", "$reject"] {
        heap.set_hidden_property(executor, name, Value::Undefined);
    }
    let made = engine
        .construct(species, vec![Value::Object(executor)])
        .map_err(|unwind| engine.js_error(unwind))?;
    let [resolve, reject] =
        ["$resolve", "$reject"].map(|name| engine.heap().get_property(executor, name));
    if !is_callable(engine, &resolve) || !is_callable(engine, &reject) {
        return fail("TypeError: the promise executor was given no functions");
    }
    let unseen = make_promise(engine);
    register(engine, child, resolve, unseen, reject);
    Ok(made)
}

fn capability_executor(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let Value::Object(own) = this else {
        return fail("TypeError: not a promise executor");
    };
    for (index, name) in ["$resolve", "$reject"].into_iter().enumerate() {
        if engine.heap().get_property(own, name) != Value::Undefined {
            return fail("TypeError: the executor was already called");
        }
        let value = argument(args, index);
        engine.heap_mut().set_hidden_property(own, name, value);
    }
    Ok(Value::Undefined)
}

/// `SpeciesConstructor(promise, %Promise%)`; `None` for %Promise% itself.
fn promise_species(engine: &mut Engine, promise: &Value) -> Result<Option<Value>, JsError> {
    let original = engine.heap().get_property(Proto::Promise.id(), "$Promise");
    let constructor = engine.read_known(promise, crate::known::Known::Constructor)?;
    if constructor == Value::Undefined || constructor == original {
        return Ok(None);
    }
    if !engine.is_object(&constructor) {
        return fail("TypeError: the promise's constructor is not an object");
    }
    let species = engine.read_known(&constructor, crate::known::Known::Species)?;
    Ok((!species.is_nullish() && species != original).then_some(species))
}

fn promise_catch(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let then = engine.read_known(&this, crate::known::Known::Then)?;
    engine.call_function(then, this, vec![Value::Undefined, argument(args, 0)])
}

fn promise_resolve(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let value = argument(args, 0);
    // A promise comes back as it is, rejection included.
    if promise_state(engine, &value).is_some() {
        return Ok(value);
    }
    let id = make_promise(engine);
    engine.settle_with_value(id, value);
    Ok(Value::Object(id))
}

fn promise_reject(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let id = make_promise(engine);
    engine.settle_promise(id, 2.0, argument(args, 0));
    Ok(Value::Object(id))
}

fn queue_microtask(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let callback = callback(engine, args, 0)?;
    engine.queue_microtask(callback, Value::Undefined, None, 1.0, false);
    Ok(Value::Undefined)
}

// -------------------------------------------------------------- URIs, base64

/// What `encodeURI` keeps, and `decodeURI` leaves encoded, besides `#`.
const RESERVED: &str = ";/?:@&=+$,#";

fn push_encoded(out: &mut String, byte: u8) {
    out.push_str(&format!("%{byte:02X}"));
}

fn encode_uri<const COMPONENT: bool>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let mut out = String::new();
    for c in text_argument(engine, args, 0)?.chars() {
        let kept = c.is_ascii_alphanumeric()
            || "-_.!~*'()".contains(c)
            || (!COMPONENT && RESERVED.contains(c));
        if kept {
            out.push(c);
        } else {
            if units::code_of(c) != u32::from(c) {
                return fail("URIError: URI malformed");
            }
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                push_encoded(&mut out, byte);
            }
        }
    }
    Ok(Value::str(&out))
}

/// The byte written as two hexadecimal digits at `at`.
fn hex(bytes: &[u8], at: usize, digits: usize) -> Option<u32> {
    let digits = bytes.get(at..at + digits)?;
    digits
        .iter()
        .try_fold(0, |n, &b| Some(n << 4 | char::from(b).to_digit(16)?))
}

fn decode_uri<const COMPONENT: bool>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    // A string is read where it is; anything else is converted.
    let text = match args.first() {
        Some(Value::Str(text)) => text.clone(),
        _ => text_argument(engine, args, 0)?.into(),
    };
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'%' {
            out.push(bytes[at]);
            at += 1;
            continue;
        }
        let Some(byte) = hex(bytes, at + 1, 2) else {
            return fail("URIError: URI malformed");
        };
        let byte = byte as u8;
        if !COMPONENT && RESERVED.as_bytes().contains(&byte) {
            out.extend_from_slice(&bytes[at..at + 3]);
        } else {
            out.push(byte);
        }
        at += 3;
    }
    match String::from_utf8(out) {
        Ok(text) => Ok(Value::str(&text)),
        Err(_) => fail("URIError: URI malformed"),
    }
}

fn escape(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let mut out = String::new();
    for unit in text_argument(engine, args, 0)?.encode_utf16() {
        match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() || b"@*_+-./".contains(&byte) => {
                out.push(char::from(byte));
            }
            Ok(byte) => push_encoded(&mut out, byte),
            Err(_) => out.push_str(&format!("%u{unit:04X}")),
        }
    }
    Ok(Value::str(&out))
}

fn unescape(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let text = text_argument(engine, args, 0)?;
    let bytes = text.as_bytes();
    let mut units: Vec<u16> = Vec::with_capacity(bytes.len());
    let mut rest = text.char_indices();
    while let Some((at, c)) = rest.next() {
        let found = match (c, bytes.get(at + 1)) {
            ('%', Some(b'u')) => hex(bytes, at + 2, 4).map(|code| (code, 5)),
            ('%', _) => hex(bytes, at + 1, 2).map(|code| (code, 2)),
            _ => None,
        };
        match found {
            Some((code, length)) => {
                units.push(code as u16);
                rest.nth(length - 1);
            }
            None => units.extend_from_slice(c.encode_utf16(&mut [0; 2])),
        }
    }
    Ok(Value::str(&String::from_utf16_lossy(&units)))
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn btoa(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let text = text_argument(engine, args, 0)?;
    let bytes: Result<Vec<u8>, _> = text.chars().map(u8::try_from).collect();
    let Ok(bytes) = bytes else {
        return fail("InvalidCharacterError: The string contains characters outside Latin1");
    };
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 4);
    for chunk in bytes.chunks(3) {
        let part = |index: usize| u32::from(chunk.get(index).copied().unwrap_or(0));
        let bits = part(0) << 16 | part(1) << 8 | part(2);
        for index in 0..4 {
            out.push(if index <= chunk.len() {
                char::from(BASE64[(bits >> (18 - 6 * index)) as usize & 63])
            } else {
                '='
            });
        }
    }
    Ok(Value::str(&out))
}

fn atob(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    const BAD: &str = "InvalidCharacterError: The string to be decoded is not correctly encoded";
    let mut text = String::from(text_argument(engine, args, 0)?);
    text.retain(|c| !matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c'));
    if text.len() % 4 == 0 {
        let end = text.trim_end_matches('=').len();
        if text.len() - end <= 2 {
            text.truncate(end);
        }
    }
    if text.len() % 4 == 1 {
        return fail(BAD);
    }
    let mut out = String::with_capacity(text.len());
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in text.bytes() {
        let Some(value) = BASE64.iter().position(|known| *known == byte) else {
            return fail(BAD);
        };
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(char::from((buffer >> bits) as u8));
        }
    }
    Ok(Value::str(&out))
}

// ------------------------------------------------------------------- console

fn console_log(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let mut line = String::new();
    for (index, value) in args.iter().enumerate() {
        if index > 0 {
            line.push(' ');
        }
        match engine.text_of(value) {
            Ok(text) => line.push_str(&text),
            // Symbols, and objects without a text.
            Err(_) => line.push_str(&value.to_js_string(engine.heap())),
        }
    }
    engine.push_log(line);
    Ok(Value::Undefined)
}

// -------------------------------------------------------------------- errors

const ERRORS: [(&str, NativeFn); 7] = [
    ("Error", make_error::<0>),
    ("TypeError", make_error::<1>),
    ("RangeError", make_error::<2>),
    ("SyntaxError", make_error::<3>),
    ("ReferenceError", make_error::<4>),
    ("EvalError", make_error::<5>),
    ("URIError", make_error::<6>),
];

/// Makes plain object `id` an error.
pub(crate) fn init_error(engine: &mut Engine, id: ObjId, message: Option<&str>) {
    let heap = engine.heap_mut();
    if let Some(message) = message {
        heap.set_hidden_property(id, "message", Value::str(message));
    }
    set_stack(engine, id);
}

fn stack_of(engine: &mut Engine, id: ObjId) -> Value {
    let trace = engine.call_trace();
    Value::str(&(engine.heap().error_text(id) + &trace))
}

fn set_stack(engine: &mut Engine, id: ObjId) {
    let stack = stack_of(engine, id);
    let heap = engine.heap_mut();
    // The mark of an error holds its stack, which `Error.prototype.stack` reads.
    heap.set_hidden_property(id, "$error", stack);
}

fn get_stack(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let Value::Object(id) = this else {
        return fail("TypeError: the stack getter needs an object");
    };
    Ok(match engine.heap().is_error(id) {
        true => engine.heap().get_property(id, "$error"),
        false => Value::Undefined,
    })
}

fn set_error_stack(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let value = argument(args, 0);
    let Value::Object(id) = this else {
        return fail("TypeError: the stack setter needs an object");
    };
    let home = engine.global_value("Error");
    let home = engine.read_known(&home, crate::known::Known::Prototype)?;
    if !matches!(value, Value::Str(_)) || this == home {
        return fail("TypeError: cannot set this stack");
    }
    let own = engine.own_descriptor(id, "stack");
    if own.map_err(|unwind| engine.js_error(unwind))?.is_none() {
        crate::array::create_data(engine, id, "stack", value)?;
    } else {
        let done = engine.set_property(&this, "stack", value);
        if !done.map_err(|unwind| engine.js_error(unwind))? {
            return fail("TypeError: cannot set this stack");
        }
    }
    Ok(Value::Undefined)
}

fn make_error<const N: usize>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let id = match (engine.new_target, &this) {
        (Some(_), Value::Object(id)) => *id,
        _ => match engine.error_object(ERRORS[N].0, "") {
            Value::Object(id) => {
                engine.heap_mut().delete_property(id, "message");
                id
            }
            other => return Ok(other),
        },
    };
    let message = match argument(args, 0) {
        Value::Undefined => None,
        value => Some(engine.text_of(&value)?),
    };
    init_error(engine, id, message.as_deref());
    if let options @ Value::Object(source) = argument(args, 1)
        && engine
            .has(source, "cause")
            .map_err(|unwind| engine.js_error(unwind))?
    {
        let cause = engine.read(&options, "cause")?;
        engine.heap_mut().set_hidden_property(id, "cause", cause);
    }
    Ok(Value::Object(id))
}

fn error_text(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    if !engine.is_object(&this) {
        return fail("TypeError: Error.prototype.toString requires that 'this' be an Object");
    }
    let mut parts = Vec::new();
    for (key, default) in [("name", "Error"), ("message", "")] {
        parts.push(match engine.read(&this, key)? {
            Value::Undefined => String::from(default),
            value => engine.text_of(&value)?.into(),
        });
    }
    parts.retain(|part| !part.is_empty());
    Ok(Value::str(&parts.join(": ")))
}

fn capture_stack(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    if let Some(Value::Object(id)) = args.first() {
        let stack = stack_of(engine, *id);
        engine.heap_mut().set_hidden_property(*id, "stack", stack);
    }
    Ok(Value::Undefined)
}

fn is_error(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    Ok(Value::Bool(match args.first() {
        Some(Value::Object(id)) => engine.heap().is_error(*id),
        _ => false,
    }))
}

fn install_errors(engine: &mut Engine) {
    // The other classes inherit from `Error`.
    let mut base = None;
    for (name, function) in ERRORS {
        let above = base.map_or(Proto::Object.id(), |(_, prototype)| prototype);
        let prototype = new_prototype(engine, above);
        let id = constructor_over(engine, name, function, prototype, &[]);
        let heap = engine.heap_mut();
        heap.set_hidden_property(prototype, "name", Value::str(name));
        heap.set_hidden_property(prototype, "message", Value::str(""));
        match base {
            Some((error, _)) => heap.set_prototype(id, error),
            None => {
                base = Some((id, prototype));
                heap.set_hidden_property(id, "stackTraceLimit", Value::Number(10.0));
                install(engine, prototype, &[("toString", error_text)]);
                let statics: &[(&str, NativeFn)] =
                    &[("captureStackTrace", capture_stack), ("isError", is_error)];
                install(engine, id, statics);
                for (name, function, getter) in [
                    ("get stack", get_stack as NativeFn, true),
                    ("set stack", set_error_stack, false),
                ] {
                    let function = native_object(engine, name, function);
                    engine.heap_mut().define_accessor(
                        prototype,
                        "stack",
                        function,
                        getter,
                        crate::value::Attr::hidden(),
                    );
                }
            }
        }
    }
}

// -------------------------------------------------------------- installation

/// Installs the whole standard library into a fresh [`Engine`].
pub fn install_stdlib(engine: &mut Engine) {
    crate::object::install(engine);
    constructor(
        engine,
        "Function",
        make_function,
        Proto::Function,
        &[("toString", function_text)],
        &[],
    );
    // Not globals: reached only as the `constructor` of such functions.
    for (kind, name, make) in [
        (
            Proto::GeneratorFunction,
            "GeneratorFunction",
            make_generator as NativeFn,
        ),
        (
            Proto::AsyncGeneratorFunction,
            "AsyncGeneratorFunction",
            make_async_generator,
        ),
    ] {
        let attr = Attr {
            writable: false,
            ..Attr::hidden()
        };
        let heap = engine.heap_mut();
        let function = heap.alloc_native(name, make);
        heap.define(
            function,
            "prototype",
            Value::Object(kind.id()),
            Attr {
                configurable: false,
                ..attr
            },
        );
        heap.define(kind.id(), "constructor", Value::Object(function), attr);
    }
    for (proto, value) in [
        (Proto::Number, Value::Number(0.0)),
        (Proto::Boolean, Value::Bool(false)),
        (Proto::String, Value::str("")),
    ] {
        engine
            .heap_mut()
            .set_hidden_property(proto.id(), "$prim", value);
    }
    install_symbol(engine);
    install_errors(engine);
    crate::array::install(engine);
    crate::strings::install(engine);
    crate::number::install(engine);
    crate::collections::install(engine);
    install_binary(engine);
    crate::intl::install(engine);
    crate::temporal::install(engine);
    crate::atomics::install(engine);
    if let Value::Object(reflect) = engine.global_value("Reflect") {
        set_length(engine, reflect, &["apply", "set"], 3);
        set_length(engine, reflect, &["get", "has"], 2);
    }
    set_length(engine, Proto::Number.id(), &["toString"], 1);
    set_length(engine, Proto::Symbol.id(), &["@@toPrimitive"], 1);
    for proto in [Proto::Map, Proto::Set] {
        set_length(engine, proto.id(), &["entries", "values"], 0);
    }
    set_length(engine, Proto::Map.id(), &["keys"], 0);

    use crate::{bigint, date, json};
    let big: &[(&str, NativeFn)] = &[
        ("toLocaleString", bigint::to_locale_string),
        ("toString", bigint::to_string),
        ("valueOf", bigint::value_of),
    ];
    let statics: &[(&str, NativeFn)] =
        &[("asIntN", bigint::as_int_n), ("asUintN", bigint::as_uint_n)];
    constructor(
        engine,
        "BigInt",
        bigint::constructor,
        Proto::BigInt,
        big,
        statics,
    );
    tag(engine, Proto::BigInt.id(), "BigInt");
    constructor(
        engine,
        "Date",
        date::constructor,
        Proto::Date,
        date::METHODS,
        date::STATICS,
    );
    let heap = engine.heap_mut();
    let method = heap.alloc_native("[Symbol.toPrimitive]", date::date_to_primitive);
    let attr = Attr {
        writable: false,
        ..Attr::hidden()
    };
    heap.define(method, "length", Value::Number(1.0), attr);
    heap.define(
        Proto::Date.id(),
        "@@toPrimitive",
        Value::Object(method),
        attr,
    );
    if let Value::Object(date) = engine.global_value("Date") {
        set_length(engine, date, &["parse"], 1);
    }
    constructor(
        engine,
        "Promise",
        promise_constructor,
        Proto::Promise,
        &[("catch", promise_catch), ("then", promise_then)],
        &[("reject", promise_reject), ("resolve", promise_resolve)],
    );
    tag(engine, Proto::Promise.id(), "Promise");
    // Kept apart, to know them after a page replaces the public ones.
    let heap = engine.heap_mut();
    let id = Proto::Promise.id();
    for (kept, name) in [("$then", "then"), ("$Promise", "constructor")] {
        let value = heap.get_property(id, name);
        heap.set_hidden_property(id, kept, value);
    }
    set_length(engine, id, &["then"], 2);
    crate::collections::species(engine, "Promise");

    let id = engine.heap_mut().alloc_plain();
    install(engine, id, json::STATICS);
    tag(engine, id, "JSON");
    engine.set_global_value("JSON", Value::Object(id));

    let console = engine.create_object();
    for name in ["log", "debug", "error", "info", "trace", "warn"] {
        engine.define_method(&console, name, console_log);
    }
    engine.set_global_value("console", console);

    let global = engine.global_object_id();
    let frozen_hidden = Attr {
        writable: false,
        enumerable: false,
        configurable: false,
    };
    for (name, value) in [
        ("NaN", Value::Number(f64::NAN)),
        ("Infinity", Value::Number(f64::INFINITY)),
        ("undefined", Value::Undefined),
    ] {
        engine.heap_mut().define(global, name, value, frozen_hidden);
    }
    let globals: [(&str, NativeFn); 15] = [
        ("atob", atob),
        ("btoa", btoa),
        ("clearInterval", clear_timer),
        ("clearTimeout", clear_timer),
        ("decodeURI", decode_uri::<false>),
        ("decodeURIComponent", decode_uri::<true>),
        ("encodeURI", encode_uri::<false>),
        ("encodeURIComponent", encode_uri::<true>),
        ("escape", escape),
        ("eval", eval),
        ("$iron_eval_in", eval_in),
        ("queueMicrotask", queue_microtask),
        // They wait for the host to call `Engine::run_timers`.
        ("setInterval", set_timer::<true>),
        ("setTimeout", set_timer::<false>),
        ("unescape", unescape),
    ];
    for (name, function) in globals {
        engine.define_native(name, function);
    }
}

/// `ArrayBuffer`, `DataView` and the typed arrays with their prototypes.
fn install_binary(engine: &mut Engine) {
    use crate::typed;
    fn abstract_class(_: &mut Engine, _: Value, _: &[Value]) -> Res {
        fail("TypeError: Abstract class TypedArray not directly constructable")
    }
    let shared = new_prototype(engine, Proto::Object.id());
    // The methods that only read work the same as in arrays.
    for (name, method) in typed::SHARED.into_iter().zip(typed::CHECKED) {
        let heap = engine.heap_mut();
        let original = heap.get_property(Proto::Array.id(), name);
        heap.set_hidden_property(Proto::Array.id(), &format!("$!{name}"), original);
        install(engine, shared, &[(name, method)]);
    }
    install(engine, shared, &typed::METHODS);
    set_length(engine, shared, &["set"], 1);
    for name in ["keys", "values", "entries"] {
        if let Value::Object(method) = engine.heap().get_property(shared, name) {
            let attr = crate::value::Attr {
                writable: false,
                ..crate::value::Attr::hidden()
            };
            engine
                .heap_mut()
                .define(method, "length", Value::Number(0.0), attr);
        }
    }
    let values = engine.heap().get_property(shared, "values");
    let heap = engine.heap_mut();
    heap.set_hidden_property(shared, "@@iterator", values);
    engine.define_getter(&Value::Object(shared), "@@toStringTag", typed::kind_name);
    let getters: [NativeFn; 4] = [
        typed::field::<0, false>,
        typed::field::<1, false>,
        typed::field::<2, false>,
        typed::field::<3, false>,
    ];
    for (name, getter) in typed::FIELDS.into_iter().zip(getters) {
        engine.define_getter(&Value::Object(shared), name, getter);
    }
    // Loops read these without calling their getters.
    for (at, name) in typed::FIELDS.into_iter().take(3).enumerate() {
        if let Some(getter @ Value::Object(id)) = engine.heap().getter(shared, name) {
            engine.heap_mut().typed_getters[at] = id;
            engine.pin(getter);
        }
    }
    let base = engine.heap_mut().alloc_native("TypedArray", abstract_class);
    constant(engine, base, "prototype", Value::Object(shared));
    let heap = engine.heap_mut();
    heap.set_hidden_property(shared, "constructor", Value::Object(base));
    let statics: &[(&str, NativeFn)] = &[
        ("from", crate::array::from::<true>),
        ("of", crate::array::of::<true>),
    ];
    install(engine, base, statics);
    for ((kind, name, _), function) in typed::KINDS.iter().zip(typed::CONSTRUCTORS) {
        let prototype = new_prototype(engine, shared);
        let id = constructor_over(engine, name, function, prototype, &[]);
        engine.heap_mut().set_prototype(id, base);
        for target in [id, prototype] {
            let size = Value::Number(kind.size() as f64);
            constant(engine, target, "BYTES_PER_ELEMENT", size);
        }
    }
    let object = Proto::Object.id();
    let buffer = new_prototype(engine, object);
    install(
        engine,
        buffer,
        &[
            ("slice", typed::buffer_slice),
            ("sliceToImmutable", typed::slice_immutable),
            ("resize", typed::resize),
            ("transfer", typed::transfer::<false>),
            ("transferToFixedLength", typed::transfer::<true>),
            ("transferToImmutable", typed::transfer_immutable),
        ],
    );
    set_length(engine, buffer, &["slice", "sliceToImmutable"], 2);
    set_length(engine, buffer, &["resize"], 1);
    set_length(
        engine,
        buffer,
        &["transfer", "transferToFixedLength", "transferToImmutable"],
        0,
    );
    let object_of_buffer = Value::Object(buffer);
    engine.define_getter(&object_of_buffer, "byteLength", typed::byte_length);
    engine.define_getter(&object_of_buffer, "detached", typed::is_detached);
    engine.define_getter(&object_of_buffer, "immutable", typed::immutable);
    engine.define_getter(&object_of_buffer, "resizable", typed::resizable);
    engine.define_getter(&object_of_buffer, "maxByteLength", typed::max_byte_length);
    tag(engine, buffer, "ArrayBuffer");
    let statics: &[(&str, NativeFn)] = &[("isView", typed::is_view)];
    constructor_over(engine, "ArrayBuffer", typed::array_buffer, buffer, statics);
    let view = new_prototype(engine, object);
    tag(engine, view, "DataView");
    let getters: [NativeFn; 3] = [
        typed::field::<1, true>,
        typed::field::<2, true>,
        typed::field::<3, true>,
    ];
    for (name, getter) in typed::FIELDS.into_iter().skip(1).zip(getters) {
        engine.define_getter(&Value::Object(view), name, getter);
    }
    constructor_over(engine, "DataView", typed::data_view, view, &[]);
    for (kind, get, set) in typed::ACCESSORS {
        if let Some((.., suffix)) = typed::KINDS.iter().find(|known| known.0 == kind) {
            install(
                engine,
                view,
                &[
                    (&format!("get{suffix}"), get),
                    (&format!("set{suffix}"), set),
                ],
            );
        }
    }
}
