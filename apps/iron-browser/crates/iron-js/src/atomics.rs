//! `SharedArrayBuffer` and `Atomics`, made on first use. There is one agent, so
//! a wait that nobody could ever end is refused rather than hung.

use alloc::format;
use alloc::vec::Vec;

use crate::JsError;
use crate::builtin::*;
use crate::stdlib::{argument, fail, is_callable, list_of};
use crate::typed::{self, Kind, Typed};
use crate::value::{Object, Value};
use crate::vm::Engine;

// -------------------------------------------------------------------- buffers

fn new_shared(engine: &mut Engine, len: usize, max: Option<usize>) -> Result<Value, JsError> {
    let (id, _) = typed::new_buffer(engine, typed::zeros(len)?)?;
    let proto = intrinsic(engine, "SharedArrayBuffer");
    engine.heap_mut().set_prototype(id, proto);
    hidden(engine, id, "$shared", Value::Bool(true));
    if let Some(max) = max {
        hidden(engine, id, "$max", Value::Number(max as f64));
    }
    Ok(Value::Object(id))
}

fn construct(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let Value::Object(object) = this else {
        return fail("TypeError: SharedArrayBuffer needs new");
    };
    constructing(engine, &this, "SharedArrayBuffer")?;
    let len = typed::index_of(engine, &argument(args, 0))?;
    let mut max = None;
    let bag = argument(args, 1);
    if is_object(engine, &bag) {
        let value = engine.read(&bag, "maxByteLength")?;
        if value != Value::Undefined {
            max = Some(typed::index_of(engine, &value)?);
        }
    }
    if max.is_some_and(|max| len > max || max > typed::MAX_BUFFER) {
        return fail("RangeError: invalid maxByteLength");
    }
    let prototype = engine.heap().prototype(object);
    let made = new_shared(engine, len, max)?;
    if let Value::Object(id) = made {
        // A subclass keeps its own prototype.
        engine.heap_mut().set_prototype(id, prototype);
    }
    Ok(made)
}

/// The bytes of a `SharedArrayBuffer` receiver, and its `maxByteLength`.
fn shared(engine: &Engine, this: &Value) -> Result<(typed::Bytes, Option<usize>), JsError> {
    if let Value::Object(id) = this
        && let Some(Object::Buffer { data, .. }) = engine.heap().get(*id)
        && typed::is_shared(engine, *id)
    {
        return Ok((data.clone(), typed::max_of(engine, *id)));
    }
    fail("TypeError: not a SharedArrayBuffer")
}

fn byte_length(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let (data, _) = shared(engine, &this)?;
    let len = data.borrow().len();
    Ok(Value::Number(len as f64))
}

fn max_byte_length(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let (data, max) = shared(engine, &this)?;
    let len = data.borrow().len();
    Ok(Value::Number(max.unwrap_or(len) as f64))
}

fn growable(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let (_, max) = shared(engine, &this)?;
    Ok(Value::Bool(max.is_some()))
}

fn grow(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (data, max) = shared(engine, &this)?;
    let Some(max) = max else {
        return fail("TypeError: the SharedArrayBuffer is not growable");
    };
    let len = typed::index_of(engine, &argument(args, 0))?;
    let old = data.borrow().len();
    if len > max || len < old {
        return fail("RangeError: a shared buffer only grows, up to maxByteLength");
    }
    let total = engine.heap().buffer_bytes.saturating_add(len - old);
    if total > typed::MAX_TOTAL {
        return fail("RangeError: array buffer too large");
    }
    engine.heap_mut().buffer_bytes = total;
    data.borrow_mut().resize(len, 0);
    if let Value::Object(id) = this {
        typed::refit(engine, id);
    }
    Ok(Value::Undefined)
}

fn slice(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (data, _) = shared(engine, &this)?;
    let len = data.borrow().len();
    let start = typed::bound(engine, &argument(args, 0), len, 0)?;
    let end = typed::bound(engine, &argument(args, 1), len, len)?;
    let count = end.saturating_sub(start);
    let constructor = engine.read(&this, "constructor")?;
    let mut species = Value::Undefined;
    if constructor != Value::Undefined {
        if !is_object(engine, &constructor) {
            return fail("TypeError: constructor is not an object");
        }
        species = engine.read(&constructor, "@@species")?;
    }
    let made = match species {
        Value::Undefined | Value::Null => new_shared(engine, count, None)?,
        species => match engine.construct(species, alloc::vec![Value::Number(count as f64)]) {
            Ok(made) => made,
            Err(unwind) => return Err(engine.js_error(unwind)),
        },
    };
    let (target, _) = shared(engine, &made)?;
    if made == this || alloc::rc::Rc::ptr_eq(&target, &data) || target.borrow().len() < count {
        return fail("TypeError: the species gave an unusable buffer");
    }
    target.borrow_mut()[..count].copy_from_slice(&data.borrow()[start..start + count]);
    Ok(made)
}

fn create_buffer(engine: &mut Engine) -> Value {
    let prototype = namespace(engine, "SharedArrayBuffer");
    remember(engine, "SharedArrayBuffer", prototype);
    let id = function(engine, "SharedArrayBuffer", 1, construct);
    crate::stdlib::constant(engine, id, "prototype", Value::Object(prototype));
    hidden(engine, prototype, "constructor", Value::Object(id));
    remember(engine, "SharedArrayBuffer()", id);
    crate::collections::species(engine, "SharedArrayBuffer");
    methods(engine, prototype, &[("grow", 1, grow), ("slice", 2, slice)]);
    getter(engine, prototype, "byteLength", byte_length);
    getter(engine, prototype, "maxByteLength", max_byte_length);
    getter(engine, prototype, "growable", growable);
    Value::Object(id)
}

// -------------------------------------------------------------------- Atomics

/// `ValidateIntegerTypedArray`; `waitable` asks for `Int32` or `BigInt64`.
fn integer_array(engine: &Engine, value: &Value, waitable: bool) -> Result<Typed, JsError> {
    let view = typed::attached_view(engine, value)?;
    let valid = match view.kind {
        Kind::I32 | Kind::I64 => true,
        Kind::F32 | Kind::F64 | Kind::U8Clamped | Kind::View => false,
        _ => !waitable,
    };
    if !valid {
        return fail("TypeError: that kind of array has no atomics");
    }
    Ok(view)
}

fn index_in(engine: &mut Engine, view: &Typed, value: &Value) -> Result<usize, JsError> {
    let index = typed::index_of(engine, value)?;
    if index >= view.len {
        return fail("RangeError: index is out of range");
    }
    Ok(index)
}

/// The element as an integer, whatever the kind.
fn integer_of(value: &Value) -> i128 {
    match value {
        Value::BigInt(big) => i128::from(big.low_u64()),
        Value::Number(number) if number.is_finite() => *number as i128,
        _ => 0,
    }
}

const ADD: u8 = 0;
const AND: u8 = 1;
const EXCHANGE: u8 = 2;
const OR: u8 = 3;
const SUB: u8 = 4;
const XOR: u8 = 5;
const COMPARE: u8 = 6;
const STORE: u8 = 7;

fn modify<const OP: u8>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let target = argument(args, 0);
    let view = integer_array(engine, &target, false)?;
    let index = index_in(engine, &view, &argument(args, 1))?;
    let mut value = typed::element(engine, view.kind, &argument(args, 2))?;
    let mut replacement = Value::Undefined;
    if OP == COMPARE {
        replacement = typed::element(engine, view.kind, &argument(args, 3))?;
    }
    // `store` answers with the integer it was given.
    if OP == STORE
        && let Value::Number(number) = value
    {
        value = Value::Number(crate::math::trunc(number) + 0.0);
        if number.is_nan() {
            value = Value::Number(0.0);
        }
    }
    let view = typed::attached_view(engine, &target)?;
    let Some(old) = view.get(index) else {
        return fail("RangeError: index is out of range");
    };
    let new = match OP {
        STORE | EXCHANGE => Some(value.clone()),
        COMPARE => {
            let expected = view.kind.encode(&value, engine.heap())?;
            let found = view.kind.encode(&old, engine.heap())?;
            (expected[..view.kind.size()] == found[..view.kind.size()]).then_some(replacement)
        }
        _ => {
            let (a, b) = (integer_of(&old), integer_of(&value));
            let result = match OP {
                ADD => a.wrapping_add(b),
                SUB => a.wrapping_sub(b),
                AND => a & b,
                OR => a | b,
                _ => a ^ b,
            };
            Some(match view.kind {
                Kind::I64 | Kind::U64 => crate::bigint::value(result),
                _ => Value::Number(result as f64),
            })
        }
    };
    if let Some(new) = new {
        view.set(index, &new, engine.heap())?;
    }
    Ok(if OP == STORE { value } else { old })
}

fn load(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let target = argument(args, 0);
    let view = integer_array(engine, &target, false)?;
    let index = index_in(engine, &view, &argument(args, 1))?;
    let view = typed::attached_view(engine, &target)?;
    match view.get(index) {
        Some(value) => Ok(value),
        None => fail("RangeError: index is out of range"),
    }
}

fn is_lock_free(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let size = engine.number_of(&argument(args, 0))?;
    Ok(Value::Bool(matches!(
        crate::math::trunc(size),
        1.0 | 2.0 | 4.0 | 8.0
    )))
}

/// The pending `waitAsync`s: buffer, byte and the function that wakes each.
fn waiters(engine: &mut Engine) -> Result<(Value, Vec<Value>), JsError> {
    let atomics = intrinsic(engine, "Atomics").map_or(Value::Undefined, Value::Object);
    let list = engine.read(&atomics, "$waiters")?;
    let entries = if list == Value::Undefined {
        Vec::new()
    } else {
        list_of(engine, &list)?
    };
    Ok((atomics, entries))
}

fn keep(engine: &mut Engine, atomics: &Value, entries: Vec<Value>) {
    let list = array(engine, entries);
    if let Value::Object(id) = atomics {
        hidden(engine, *id, "$waiters", list);
    }
}

/// The buffer and byte a waiter is at.
fn place(view: &Typed, index: usize) -> (Value, Value) {
    let byte = view.offset + index * view.kind.size();
    (Value::Object(view.buffer), Value::Number(byte as f64))
}

fn notify(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let target = argument(args, 0);
    let view = integer_array(engine, &target, true)?;
    let index = index_in(engine, &view, &argument(args, 1))?;
    let count = match argument(args, 2) {
        Value::Undefined => f64::INFINITY,
        value => {
            let count = engine.number_of(&value)?;
            crate::math::trunc(count).max(0.0)
        }
    };
    if !typed::is_shared(engine, view.buffer) {
        return Ok(Value::Number(0.0));
    }
    let (buffer, byte) = place(&view, index);
    let (atomics, entries) = waiters(engine)?;
    let mut woken = 0.0;
    let mut left = Vec::new();
    for entry in entries {
        let parts = list_of(engine, &entry)?;
        let here = parts.first() == Some(&buffer) && parts.get(1) == Some(&byte);
        if here && woken < count {
            woken += 1.0;
            if let Some(wake) = parts.get(2) {
                engine.call_function(
                    wake.clone(),
                    Value::Undefined,
                    alloc::vec![Value::str("ok")],
                )?;
            }
        } else {
            left.push(entry);
        }
    }
    keep(engine, &atomics, left);
    Ok(Value::Number(woken))
}

fn wait<const ASYNC: bool>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let target = argument(args, 0);
    let view = integer_array(engine, &target, true)?;
    if !typed::is_shared(engine, view.buffer) {
        return fail("TypeError: wait needs shared memory");
    }
    let index = index_in(engine, &view, &argument(args, 1))?;
    let value = typed::element(engine, view.kind, &argument(args, 2))?;
    let timeout = match argument(args, 3) {
        Value::Undefined => f64::INFINITY,
        value => engine.number_of(&value)?,
    };
    let timeout = if timeout.is_nan() {
        f64::INFINITY
    } else {
        timeout.max(0.0)
    };
    let expected = view.kind.encode(&value, engine.heap())?;
    let found = view.get(index).unwrap_or(Value::Undefined);
    let found = view.kind.encode(&found, engine.heap())?;
    let outcome = if expected[..view.kind.size()] != found[..view.kind.size()] {
        Some("not-equal")
    } else if timeout == 0.0 {
        Some("timed-out")
    } else {
        None
    };
    if !ASYNC {
        return match outcome {
            Some(outcome) => Ok(Value::str(outcome)),
            None if timeout.is_finite() => Ok(Value::str("timed-out")),
            None => fail("TypeError: this agent cannot wait for ever"),
        };
    }
    let (value, pending) = match outcome {
        Some(outcome) => (Value::str(outcome), false),
        None => {
            let promise = engine.global_value("Promise");
            let parts = invoke(engine, &promise, "withResolvers", Vec::new())?;
            let resolve = engine.read(&parts, "resolve")?;
            let (buffer, byte) = place(&view, index);
            let (atomics, mut entries) = waiters(engine)?;
            if entries.len() >= 1000 {
                return fail("RangeError: too many waiters");
            }
            entries.push(array(engine, alloc::vec![buffer, byte, resolve.clone()]));
            keep(engine, &atomics, entries);
            if timeout.is_finite() {
                let timer = engine.global_value("setTimeout");
                if is_callable(engine, &timer) {
                    let args =
                        alloc::vec![resolve, Value::Number(timeout), Value::str("timed-out")];
                    engine.call_function(timer, Value::Undefined, args)?;
                }
            }
            (engine.read(&parts, "promise")?, true)
        }
    };
    Ok(engine.object(&[("async", Value::Bool(pending)), ("value", value)]))
}

fn pause(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    match argument(args, 0) {
        Value::Undefined => Ok(Value::Undefined),
        Value::Number(n) if crate::math::trunc(n) == n && n >= 0.0 => Ok(Value::Undefined),
        value => {
            let text = value.to_js_string(engine.heap());
            fail(format!("TypeError: invalid iteration number {text}"))
        }
    }
}

fn create_atomics(engine: &mut Engine) -> Value {
    let atomics = namespace(engine, "Atomics");
    remember(engine, "Atomics", atomics);
    methods(
        engine,
        atomics,
        &[
            ("add", 3, modify::<ADD>),
            ("and", 3, modify::<AND>),
            ("compareExchange", 4, modify::<COMPARE>),
            ("exchange", 3, modify::<EXCHANGE>),
            ("isLockFree", 1, is_lock_free),
            ("load", 2, load),
            ("notify", 3, notify),
            ("or", 3, modify::<OR>),
            ("pause", 0, pause),
            ("store", 3, modify::<STORE>),
            ("sub", 3, modify::<SUB>),
            ("wait", 4, wait::<false>),
            ("waitAsync", 4, wait::<true>),
            ("xor", 3, modify::<XOR>),
        ],
    );
    Value::Object(atomics)
}

// -------------------------------------------------------------------- globals

fn get_atomics(engine: &mut Engine, _: Value, _: &[Value]) -> Res {
    let value = match intrinsic(engine, "Atomics") {
        Some(id) => Value::Object(id),
        None => create_atomics(engine),
    };
    Ok(settle(engine, "Atomics", value))
}

fn set_atomics(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    settle(engine, "Atomics", argument(args, 0));
    Ok(Value::Undefined)
}

fn get_shared(engine: &mut Engine, _: Value, _: &[Value]) -> Res {
    let value = match intrinsic(engine, "SharedArrayBuffer()") {
        Some(id) => Value::Object(id),
        None => create_buffer(engine),
    };
    Ok(settle(engine, "SharedArrayBuffer", value))
}

fn set_shared(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    settle(engine, "SharedArrayBuffer", argument(args, 0));
    Ok(Value::Undefined)
}

pub(crate) fn install(engine: &mut Engine) {
    lazy_global(engine, "Atomics", get_atomics, set_atomics);
    lazy_global(engine, "SharedArrayBuffer", get_shared, set_shared);
}
