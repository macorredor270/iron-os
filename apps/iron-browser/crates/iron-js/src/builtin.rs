//! What the lazily created built-ins (`Intl`, `Temporal`, `Atomics`) share:
//! a global made on first use, classes with exact `length`s, internal slots
//! and the reading of option bags.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;

use crate::JsError;
use crate::stdlib::{fail, is_callable};
use crate::value::{Attr, ObjId, Proto, Value};
use crate::vm::{Engine, NativeFn};

pub(crate) type Res = Result<Value, JsError>;

/// A built-in method: name, `length`, code.
pub(crate) type Method = (&'static str, u8, NativeFn);

/// A global whose object is made the first time something reads it.
pub(crate) fn lazy_global(engine: &mut Engine, name: &str, get: NativeFn, set: NativeFn) {
    let global = Value::Object(engine.global_object());
    engine.define_getter(&global, name, get);
    if let Value::Object(id) = global
        && let Some(Value::Object(getter)) = engine.heap().getter(id, name)
    {
        remember(engine, "$lazy", getter);
    }
    engine.define_setter(&global, name, set);
}

/// Makes a lazy global that is about to be described or redefined, so that it
/// is seen as the data property it stands for.
pub(crate) fn materialize(engine: &mut Engine, id: ObjId, key: &str) -> Result<(), JsError> {
    let Some(Value::Object(getter)) = engine.heap().getter(id, key) else {
        return Ok(());
    };
    let known = &engine.heap().intrinsics;
    if known.contains(&("$lazy", getter)) {
        let global = Value::Object(id);
        engine.call_function(Value::Object(getter), global, Vec::new())?;
    }
    Ok(())
}

/// Puts `value` where the lazy accessor `name` was.
pub(crate) fn settle(engine: &mut Engine, name: &str, value: Value) -> Value {
    engine.set_global_value(name, value.clone());
    value
}

fn describe(engine: &mut Engine, id: ObjId, name: &str, length: u8) {
    let attr = Attr {
        writable: false,
        ..Attr::hidden()
    };
    let heap = engine.heap_mut();
    heap.define(id, "length", Value::Number(length.into()), attr);
    heap.define(id, "name", Value::str(name), attr);
}

pub(crate) fn function(engine: &mut Engine, name: &str, length: u8, code: NativeFn) -> ObjId {
    let id = engine.heap_mut().alloc_native(name, code);
    describe(engine, id, name, length);
    id
}

pub(crate) fn methods(engine: &mut Engine, target: ObjId, list: &[Method]) {
    for &(name, length, code) in list {
        let id = function(engine, name, length, code);
        engine
            .heap_mut()
            .define(target, name, Value::Object(id), Attr::hidden());
    }
}

pub(crate) fn getter(engine: &mut Engine, target: ObjId, name: &str, code: NativeFn) {
    let shown = match name.strip_prefix("@@") {
        Some(symbol) => format!("get [Symbol.{symbol}]"),
        None => format!("get {name}"),
    };
    let id = function(engine, &shown, 0, code);
    engine
        .heap_mut()
        .define_accessor(target, name, Value::Object(id), true, Attr::hidden());
}

/// A plain object inheriting from `Object.prototype`, as namespaces are.
pub(crate) fn namespace(engine: &mut Engine, tag: &str) -> ObjId {
    let id = engine.heap_mut().alloc_plain();
    crate::stdlib::tag(engine, id, tag);
    id
}

pub(crate) fn hidden(engine: &mut Engine, target: ObjId, name: &str, value: Value) {
    engine
        .heap_mut()
        .define(target, name, value, Attr::hidden());
}

/// A constructor and its prototype, hung from `owner[name]`.
pub(crate) fn class(
    engine: &mut Engine,
    owner: ObjId,
    name: &'static str,
    length: u8,
    code: NativeFn,
    tag: &str,
) -> (ObjId, ObjId) {
    let prototype = namespace(engine, tag);
    let id = function(engine, name, length, code);
    crate::stdlib::constant(engine, id, "prototype", Value::Object(prototype));
    hidden(engine, prototype, "constructor", Value::Object(id));
    hidden(engine, owner, name, Value::Object(id));
    remember(engine, name, prototype);
    (id, prototype)
}

/// Keeps an intrinsic prototype, whatever the page does to the global.
pub(crate) fn remember(engine: &mut Engine, name: &'static str, id: ObjId) {
    engine.pin(Value::Object(id));
    engine.heap_mut().intrinsics.push((name, id));
}

pub(crate) fn intrinsic(engine: &Engine, name: &str) -> Option<ObjId> {
    let list = &engine.heap().intrinsics;
    list.iter()
        .find(|known| known.0 == name)
        .map(|known| known.1)
}

/// A new object of the intrinsic `name` holding `data`.
pub(crate) fn make<T: Any>(engine: &mut Engine, name: &str, data: T) -> Value {
    let prototype = intrinsic(engine, name).unwrap_or(Proto::Object.id());
    let id = engine.heap_mut().alloc_plain();
    engine.heap_mut().set_prototype(id, prototype);
    set_slots(engine, id, data);
    Value::Object(id)
}

pub(crate) fn set_slots<T: Any>(engine: &mut Engine, id: ObjId, data: T) {
    engine.heap_mut().internals.insert(id, Rc::new(data));
}

/// The internal slots of `value`, when it has those of a `T`.
pub(crate) fn slots<T: Any>(engine: &Engine, value: &Value) -> Option<Rc<T>> {
    let Value::Object(id) = value else {
        return None;
    };
    engine.heap().internals.get(id)?.clone().downcast().ok()
}

/// The object a constructor is building; a `TypeError` without `new`.
pub(crate) fn constructing(engine: &Engine, this: &Value, name: &str) -> Result<ObjId, JsError> {
    match (engine.new_target, this) {
        (Some(_), Value::Object(id)) => Ok(*id),
        _ => fail(format!("TypeError: Constructor {name} requires 'new'")),
    }
}

pub(crate) fn is_object(engine: &Engine, value: &Value) -> bool {
    engine.is_object(value)
}

/// `GetOptionsObject`: `undefined` or an object.
pub(crate) fn options(engine: &Engine, value: Value) -> Res {
    match value {
        Value::Undefined => Ok(value),
        value if is_object(engine, &value) => Ok(value),
        _ => fail("TypeError: options must be an object"),
    }
}

pub(crate) fn read(engine: &mut Engine, object: &Value, name: &str) -> Res {
    match object {
        Value::Undefined => Ok(Value::Undefined),
        _ => engine.read(object, name),
    }
}

/// `GetOption` for a string with a closed list of values.
pub(crate) fn choice(
    engine: &mut Engine,
    bag: &Value,
    name: &str,
    allowed: &[&str],
) -> Result<Option<String>, JsError> {
    let value = read(engine, bag, name)?;
    if value == Value::Undefined {
        return Ok(None);
    }
    let text = engine.text_of(&value)?;
    if !allowed.is_empty() && !allowed.contains(&text.as_str()) {
        return fail(format!(
            "RangeError: invalid value {text} for option {name}"
        ));
    }
    Ok(Some(text.into()))
}

pub(crate) fn array(engine: &mut Engine, values: Vec<Value>) -> Value {
    crate::stdlib::make_array(engine, values)
}

/// Calls `value[name](…args)`.
pub(crate) fn invoke(engine: &mut Engine, value: &Value, name: &str, args: Vec<Value>) -> Res {
    let method = engine.read(value, name)?;
    if !is_callable(engine, &method) {
        return fail(format!("TypeError: {name} is not a function"));
    }
    engine.call_function(method, value.clone(), args)
}

const SECTIONS: [&str; 10] = [
    include_str!("prelude/promise.js"),
    include_str!("prelude/set.js"),
    include_str!("prelude/chunks.js"),
    include_str!("prelude/zip.js"),
    include_str!("prelude/resources.js"),
    include_str!("prelude/bytes.js"),
    include_str!("prelude/legacy.js"),
    include_str!("prelude/console.js"),
    include_str!("prelude/collections.js"),
    include_str!("prelude/regexp.js"),
];

/// Whether `source` is the engine's own script: its functions are built-ins.
pub(crate) fn is_own_source(source: &str) -> bool {
    source == include_str!("prelude.js") || SECTIONS.contains(&source)
}

/// What `lazily` in prelude.js asks for: the source of a section by number, or
/// to have a getter that loads one marked like the other lazy ones.
fn section(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    match args.first() {
        Some(Value::Number(index)) => Ok(SECTIONS
            .get(*index as usize)
            .map_or(Value::Undefined, |source| Value::str(source))),
        Some(Value::Object(getter)) => {
            remember(engine, "$lazy", *getter);
            Ok(Value::Undefined)
        }
        _ => Ok(Value::Undefined),
    }
}

pub(crate) fn install_sections(engine: &mut Engine) {
    let id = function(engine, "@@section", 1, section);
    engine.set_global_value("@@section", Value::Object(id));
}
