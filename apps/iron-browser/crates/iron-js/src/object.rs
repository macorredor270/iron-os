//! `Object`, and what every object inherits. The statics that proxies can
//! intercept are in [`crate::proxy`].

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::JsError;
use crate::proxy::names_of;
use crate::stdlib::{argument, constructor, fail, make_array};
use crate::value::{Attr, ObjId, Object, Proto, Value, strict_equals};
use crate::vm::{Engine, NativeFn};

type Res = Result<Value, JsError>;

/// The object a value acts as: itself, or a wrapper around a primitive.
pub(crate) fn to_object(engine: &mut Engine, value: &Value) -> Result<ObjId, JsError> {
    let prototype = match value {
        // A symbol lives in the heap but is a primitive: it gets a wrapper.
        Value::Object(id) if matches!(engine.heap().get(*id), Some(Object::Symbol { .. })) => {
            Proto::Symbol
        }
        Value::Object(id) => return Ok(*id),
        Value::Undefined | Value::Null | Value::Tdz => {
            return fail("TypeError: Cannot convert undefined or null to object");
        }
        Value::Bool(_) => Proto::Boolean,
        Value::Number(_) => Proto::Number,
        Value::BigInt(_) => Proto::BigInt,
        Value::Str(_) => Proto::String,
    };
    let heap = engine.heap_mut();
    let id = heap.alloc_plain();
    heap.set_prototype(id, prototype.id());
    heap.set_hidden_property(id, "$prim", value.clone());
    Ok(id)
}

fn make(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    if let Some(target) = engine.new_target
        && engine.heap().get_property(target, "prototype") != Value::Object(Proto::Object.id())
    {
        // `super()` in a class that extends `Object`.
        return Ok(this);
    }
    let value = argument(args, 0);
    if value.is_nullish() {
        return Ok(engine.create_object());
    }
    to_object(engine, &value).map(Value::Object)
}

// -------------------------------------------------------------------- statics

fn own_names(engine: &mut Engine, value: &Value) -> Result<Vec<String>, JsError> {
    names_of(engine, value, false).map_err(|unwind| engine.js_error(unwind))
}

fn values(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let source = argument(args, 0);
    let mut out = Vec::new();
    for name in own_names(engine, &source)? {
        out.push(engine.read(&source, &name)?);
    }
    Ok(make_array(engine, out))
}

fn entries(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let source = argument(args, 0);
    let mut out = Vec::new();
    for name in own_names(engine, &source)? {
        let value = engine.read(&source, &name)?;
        out.push(make_array(engine, vec![Value::str(&name), value]));
    }
    Ok(make_array(engine, out))
}

fn assign(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let target = Value::Object(to_object(engine, &argument(args, 0))?);
    for source in args.iter().skip(1).filter(|source| !source.is_nullish()) {
        let mut keys = own_names(engine, source)?;
        if let Value::Object(id) = source {
            keys.extend(engine.heap().own_symbols(*id, false));
        }
        for key in keys {
            let value = engine.read(source, &key)?;
            write(engine, &target, &key, value)?;
        }
    }
    Ok(target)
}

/// An assignment that fails out loud, as in strict code.
pub(crate) fn write(
    engine: &mut Engine,
    object: &Value,
    key: &str,
    value: Value,
) -> Result<(), JsError> {
    match engine.set_property(object, key, value) {
        Ok(true) => Ok(()),
        Ok(false) => fail(format!(
            "TypeError: Cannot assign to read only property '{key}'"
        )),
        Err(unwind) => Err(engine.js_error(unwind)),
    }
}

/// `===`, except that `NaN` is itself and the two zeros differ.
fn is(_: &mut Engine, _: Value, args: &[Value]) -> Res {
    let (left, right) = (argument(args, 0), argument(args, 1));
    Ok(Value::Bool(match (&left, &right) {
        (Value::Number(a), Value::Number(b)) => {
            a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
        }
        _ => strict_equals(&left, &right),
    }))
}

fn from_entries(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let id = engine.heap_mut().alloc_plain();
    engine.each_value(&argument(args, 0), |engine, pair| {
        if !engine.is_object(&pair) {
            return fail("TypeError: Iterator value is not an entry object");
        }
        let key = engine.read(&pair, "0")?;
        let value = engine.read(&pair, "1")?;
        let key = key_of(engine, &key)?;
        engine.heap_mut().define(id, &key, value, Attr::data());
        Ok(())
    })?;
    Ok(Value::Object(id))
}

fn key_of(engine: &mut Engine, value: &Value) -> Result<String, JsError> {
    engine
        .key_of(value)
        .map_err(|unwind| engine.js_error(unwind))
}

/// The attributes of an own property, if there is one.
fn own(engine: &mut Engine, value: &Value, key: &Value) -> Result<Option<Attr>, JsError> {
    let key = key_of(engine, key)?;
    let id = to_object(engine, value)?;
    if engine.proxy(id).is_none() && key != "prototype" {
        return Ok(engine.heap().attributes(id, &key));
    }
    let found = engine
        .own_descriptor(id, &key)
        .map_err(|unwind| engine.js_error(unwind))?;
    Ok(found.map(|desc| Attr {
        writable: desc.writable == Some(true),
        enumerable: desc.enumerable == Some(true),
        configurable: desc.configurable == Some(true),
    }))
}

fn has_own(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let found = own(engine, &argument(args, 0), &argument(args, 1))?;
    Ok(Value::Bool(found.is_some()))
}

// ------------------------------------------------------------------ prototype

fn has_own_property(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let found = own(engine, &this, &argument(args, 0))?;
    Ok(Value::Bool(found.is_some()))
}

fn property_is_enumerable(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let found = own(engine, &this, &argument(args, 0))?;
    Ok(Value::Bool(found.is_some_and(|attr| attr.enumerable)))
}

fn is_prototype_of(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let mut current = argument(args, 0);
    if !matches!(current, Value::Object(id) if !matches!(engine.heap().get(id), Some(Object::Symbol { .. })))
    {
        return Ok(Value::Bool(false));
    }
    let this = Value::Object(to_object(engine, &this)?);
    // The same cap as the prototype chain itself.
    for _ in 0..1000 {
        let Value::Object(id) = current else {
            break;
        };
        current = engine
            .prototype_of(id)
            .map_err(|unwind| engine.js_error(unwind))?;
        if current == this {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn to_string(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let tag = match &this {
        Value::Undefined | Value::Tdz => return Ok(Value::str("[object Undefined]")),
        Value::Null => return Ok(Value::str("[object Null]")),
        _ => engine.read_known(&this, crate::known::Known::ToStringTag)?,
    };
    if let Value::Str(tag) = tag {
        return Ok(Value::str(&format!("[object {tag}]")));
    }
    let id = to_object(engine, &this)?;
    let heap = engine.heap();
    let class = match heap.get(id) {
        _ if this.typeof_str(heap) == "function" => "Function",
        Some(Object::Array(_)) if heap.is_arguments(id) => "Arguments",
        Some(Object::Array(_)) => "Array",
        Some(Object::Date { .. }) => "Date",
        Some(Object::RegExp { .. }) => "RegExp",
        Some(Object::Proxy { .. }) if heap.is_array_or_proxy(id) => "Array",
        _ if heap.is_error(id) => "Error",
        _ => match heap.primitive_of(id) {
            Some(Value::Str(_)) => "String",
            Some(Value::Number(_)) => "Number",
            Some(Value::Bool(_)) => "Boolean",
            _ => "Object",
        },
    };
    Ok(Value::str(&format!("[object {class}]")))
}

fn to_locale_string(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let method = engine.read_known(&this, crate::known::Known::ToString)?;
    engine.call_function(method, this, Vec::new())
}

fn value_of(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    to_object(engine, &this).map(Value::Object)
}

fn get_proto(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let id = to_object(engine, &this)?;
    engine
        .prototype_of(id)
        .map_err(|unwind| engine.js_error(unwind))
}

fn set_proto(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    if matches!(this, Value::Undefined | Value::Null | Value::Tdz) {
        return fail("TypeError: Cannot convert undefined or null to object");
    }
    let prototype = argument(args, 0);
    let valid_proto = match prototype {
        Value::Null => true,
        Value::Object(p) => !matches!(engine.heap().get(p), Some(Object::Symbol { .. })),
        _ => false,
    };
    if !valid_proto {
        return Ok(Value::Undefined);
    }
    if let Value::Object(id) = this
        && !matches!(engine.heap().get(id), Some(Object::Symbol { .. }))
    {
        let done = engine.set_prototype_of(id, prototype);
        if !done.map_err(|unwind| engine.js_error(unwind))? {
            return fail("TypeError: Cannot set the prototype of this object");
        }
    }
    Ok(Value::Undefined)
}

/// `__defineGetter__` and `__defineSetter__`.
fn define_accessor<const GETTER: bool>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let id = to_object(engine, &this)?;
    let function = crate::stdlib::callback(engine, args, 1)?;
    let key = key_of(engine, &argument(args, 0))?;
    // The ordinary [[DefineOwnProperty]], so that proxies and fixed properties answer.
    let attributes = engine.heap_mut().alloc_plain();
    let name = if GETTER { "get" } else { "set" };
    let heap = engine.heap_mut();
    heap.set_property(attributes, name, function);
    for flag in ["enumerable", "configurable"] {
        heap.set_property(attributes, flag, Value::Bool(true));
    }
    let done = engine.define(id, &key, attributes);
    if !done.map_err(|unwind| engine.js_error(unwind))? {
        return fail(format!("TypeError: cannot redefine `{key}`"));
    }
    Ok(Value::Undefined)
}

/// `__lookupGetter__` and `__lookupSetter__`.
fn lookup_accessor<const GETTER: bool>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let mut id = to_object(engine, &this)?;
    let key = key_of(engine, &argument(args, 0))?;
    loop {
        // An endless chain needs a trap per link, and calls are counted.
        let own = engine.own_descriptor(id, &key);
        if let Some(found) = own.map_err(|unwind| engine.js_error(unwind))? {
            let accessor = if GETTER { found.get } else { found.set };
            return Ok(accessor.unwrap_or(Value::Undefined));
        }
        let next = engine.prototype_of(id);
        match next.map_err(|unwind| engine.js_error(unwind))? {
            Value::Object(next) => id = next,
            _ => return Ok(Value::Undefined),
        }
    }
}

const METHODS: &[(&str, NativeFn)] = &[
    ("hasOwnProperty", has_own_property),
    ("isPrototypeOf", is_prototype_of),
    ("propertyIsEnumerable", property_is_enumerable),
    ("toString", to_string),
    ("toLocaleString", to_locale_string),
    ("valueOf", value_of),
    ("__defineGetter__", define_accessor::<true>),
    ("__defineSetter__", define_accessor::<false>),
    ("__lookupGetter__", lookup_accessor::<true>),
    ("__lookupSetter__", lookup_accessor::<false>),
];

const STATICS: &[(&str, NativeFn)] = &[
    ("assign", assign),
    ("entries", entries),
    ("fromEntries", from_entries),
    ("hasOwn", has_own),
    ("is", is),
    ("values", values),
];

pub(crate) fn install(engine: &mut Engine) {
    let object = constructor(engine, "Object", make, Proto::Object, METHODS, STATICS);
    crate::proxy::install(engine, &Value::Object(object));
    let heap = engine.heap_mut();
    for (function, getter) in [(get_proto as NativeFn, true), (set_proto, false)] {
        let label = if getter {
            "get __proto__"
        } else {
            "set __proto__"
        };
        let native = Value::Object(heap.alloc_native(label, function));
        heap.define_accessor(
            Proto::Object.id(),
            "__proto__",
            native,
            getter,
            Attr::hidden(),
        );
    }
}
