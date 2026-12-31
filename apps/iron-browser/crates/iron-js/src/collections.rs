//! `Map`, `Set`, `WeakMap` and `WeakSet`. The set operations (`union` and
//! company) are in `prelude.js`.

use alloc::format;
use alloc::vec;

use crate::JsError;
use crate::stdlib::{argument, callback, constructor, fail, native_object, tag};
use crate::value::{Entries, IterState, Object, Part, Proto, Value};
use crate::vm::{Engine, NativeFn};

type Res = Result<Value, JsError>;

const MAP: u8 = Proto::Map as u8;
const SET: u8 = Proto::Set as u8;
const WEAK_MAP: u8 = Proto::WeakMap as u8;
const WEAK_SET: u8 = Proto::WeakSet as u8;

const fn kind_of(kind: u8) -> (Proto, &'static str) {
    match kind {
        MAP => (Proto::Map, "Map"),
        SET => (Proto::Set, "Set"),
        WEAK_MAP => (Proto::WeakMap, "WeakMap"),
        _ => (Proto::WeakSet, "WeakSet"),
    }
}

fn entries<'a, const KIND: u8>(
    engine: &'a mut Engine,
    this: &Value,
) -> Result<&'a mut Entries, JsError> {
    let (wanted, name) = kind_of(KIND);
    if let Value::Object(id) = this
        && let Some(Object::Collection { entries, kind }) = engine.heap_mut().get_mut(*id)
        && *kind == wanted
    {
        return Ok(entries);
    }
    fail(format!("TypeError: this is not a {name}"))
}

/// Adds an entry; weak collections only take objects and symbols.
fn put<const KIND: u8>(engine: &mut Engine, this: &Value, key: Value, value: Value) -> Res {
    if matches!(KIND, WEAK_MAP | WEAK_SET) && !matches!(key, Value::Object(_)) {
        let name = kind_of(KIND).1;
        return fail(format!("TypeError: Invalid value used in {name}"));
    }
    entries::<KIND>(engine, this)?.set(key, value);
    Ok(this.clone())
}

fn make<const KIND: u8>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let (kind, name) = kind_of(KIND);
    let Some(target) = engine.new_target else {
        return fail(format!("TypeError: Constructor {name} requires 'new'"));
    };
    let pairs = matches!(KIND, MAP | WEAK_MAP);
    let this = Value::Object(engine.heap_mut().alloc(Object::Collection {
        entries: Default::default(),
        kind,
    }));
    let source = argument(args, 0);
    if source.is_nullish() {
        return Ok(this);
    }
    // A class derived from this one may have its own `set` or `add`.
    let prototype = engine.read_known(&Value::Object(target), crate::known::Known::Prototype)?;
    let mut adder = None;
    if prototype != Value::Object(kind.id())
        && let (Value::Object(id), Value::Object(prototype)) = (&this, &prototype)
    {
        engine.heap_mut().set_prototype(*id, *prototype);
        adder = Some(engine.read(&this, if pairs { "set" } else { "add" })?);
    }
    engine.each_value(&source, |engine, item| {
        let args = if pairs {
            if !engine.is_object(&item) {
                return fail("TypeError: Iterator value is not an entry object");
            }
            vec![engine.read(&item, "0")?, engine.read(&item, "1")?]
        } else {
            vec![item]
        };
        match &adder {
            Some(adder) => {
                engine.call_function(adder.clone(), this.clone(), args)?;
            }
            None => {
                let value = argument(&args, usize::from(pairs));
                put::<KIND>(engine, &this, argument(&args, 0), value)?;
            }
        }
        Ok(())
    })?;
    Ok(this)
}

fn get<const KIND: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let found = entries::<KIND>(engine, &this)?.get(&argument(args, 0));
    Ok(found.cloned().unwrap_or(Value::Undefined))
}

fn set<const KIND: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    put::<KIND>(engine, &this, argument(args, 0), argument(args, 1))
}

fn add<const KIND: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let value = argument(args, 0);
    put::<KIND>(engine, &this, value.clone(), value)
}

fn has<const KIND: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let found = entries::<KIND>(engine, &this)?.get(&argument(args, 0));
    Ok(Value::Bool(found.is_some()))
}

fn delete<const KIND: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let removed = entries::<KIND>(engine, &this)?.remove(&argument(args, 0));
    Ok(Value::Bool(removed))
}

fn clear<const KIND: u8>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    entries::<KIND>(engine, &this)?.clear();
    Ok(Value::Undefined)
}

fn size<const KIND: u8>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let size = entries::<KIND>(engine, &this)?.len();
    Ok(Value::Number(size as f64))
}

fn for_each<const KIND: u8>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let function = callback(engine, args, 0)?;
    let mut place = 0;
    engine.calling(&function, &argument(args, 1), |engine, calls| {
        // Entries added on the way are visited too.
        while let Some((after, key, value)) = entries::<KIND>(engine, &this)?.from(place) {
            place = after;
            calls.call(engine, [value, key, this.clone()])?;
        }
        Ok(Value::Undefined)
    })
}

fn iterate<const KIND: u8, const PART: u8>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    entries::<KIND>(engine, &this)?;
    let Value::Object(id) = this else {
        return Ok(Value::Undefined);
    };
    let part = match PART {
        0 => Part::Keys,
        1 => Part::Values,
        _ => Part::Pairs,
    };
    let state = IterState::Entries(id, 0, part);
    Ok(Value::Object(
        engine.heap_mut().alloc(Object::Iterator(state)),
    ))
}

pub(crate) fn install(engine: &mut Engine) {
    let map: &[(&str, NativeFn)] = &[
        ("get", get::<MAP>),
        ("set", set::<MAP>),
        ("has", has::<MAP>),
        ("delete", delete::<MAP>),
        ("clear", clear::<MAP>),
        ("forEach", for_each::<MAP>),
        ("keys", iterate::<MAP, 0>),
        ("values", iterate::<MAP, 1>),
        ("entries", iterate::<MAP, 2>),
    ];
    let set: &[(&str, NativeFn)] = &[
        ("add", add::<SET>),
        ("has", has::<SET>),
        ("delete", delete::<SET>),
        ("clear", clear::<SET>),
        ("forEach", for_each::<SET>),
        ("values", iterate::<SET, 1>),
        ("entries", iterate::<SET, 2>),
    ];
    let weak_map: &[(&str, NativeFn)] = &[
        ("get", get::<WEAK_MAP>),
        ("set", self::set::<WEAK_MAP>),
        ("has", has::<WEAK_MAP>),
        ("delete", delete::<WEAK_MAP>),
    ];
    let weak_set: &[(&str, NativeFn)] = &[
        ("add", add::<WEAK_SET>),
        ("has", has::<WEAK_SET>),
        ("delete", delete::<WEAK_SET>),
    ];
    constructor(engine, "Map", make::<MAP>, Proto::Map, map, &[]);
    constructor(engine, "Set", make::<SET>, Proto::Set, set, &[]);
    constructor(
        engine,
        "WeakMap",
        make::<WEAK_MAP>,
        Proto::WeakMap,
        weak_map,
        &[],
    );
    constructor(
        engine,
        "WeakSet",
        make::<WEAK_SET>,
        Proto::WeakSet,
        weak_set,
        &[],
    );
    for (proto, size, same, names) in [
        (
            Proto::Map,
            size::<MAP> as NativeFn,
            "entries",
            &["@@iterator"][..],
        ),
        (Proto::Set, size::<SET>, "values", &["keys", "@@iterator"]),
    ] {
        let id = Value::Object(proto.id());
        engine.define_getter(&id, "size", size);
        // The same function under two names.
        let function = engine.heap().get_property(proto.id(), same);
        for name in names {
            let heap = engine.heap_mut();
            heap.set_hidden_property(proto.id(), name, function.clone());
        }
    }
    for kind in [MAP, SET, WEAK_MAP, WEAK_SET] {
        let (proto, name) = kind_of(kind);
        tag(engine, proto.id(), name);
    }
    for name in ["Map", "Set"] {
        species(engine, name);
    }
}

/// `Symbol.species`: libraries look for it, the engine does not.
pub(crate) fn species(engine: &mut Engine, name: &str) {
    fn itself(_: &mut Engine, this: Value, _: &[Value]) -> Res {
        Ok(this)
    }
    let class = engine.global_value(name);
    if let Value::Object(id) = class {
        let getter = native_object(engine, "get [Symbol.species]", itself);
        engine.heap_mut().define_accessor(
            id,
            "@@species",
            getter,
            true,
            crate::value::Attr::hidden(),
        );
    }
}
