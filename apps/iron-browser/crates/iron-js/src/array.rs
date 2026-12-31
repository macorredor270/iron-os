//! `Array`. Every method reads the receiver through [`length_of`] and
//! [`item`], and changes it through [`resize`], so all work on array-likes.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

use crate::JsError;
use crate::calls::Calls;
use crate::known::Known;
use crate::object::write;
use crate::stdlib::{argument, constructor, fail, is_callable, list_of, make_array};
use crate::units::Text;
use crate::value::{
    IterState, ObjId, Object, Part, Proto, Slot, Value, same_value_zero, strict_equals,
};
use crate::vm::{Engine, NativeFn};

type Res = Result<Value, JsError>;

/// What pages may build before it counts as running away.
const MAX_LENGTH: usize = 50_000_000;

fn is_array(engine: &Engine, value: &Value) -> bool {
    matches!(value, Value::Object(id)
        if matches!(engine.heap().get(*id), Some(Object::Array(_))))
}

/// ToObject of the receiver: a primitive gets its wrapper.
fn boxed(engine: &mut Engine, this: &Value) -> Res {
    Ok(Value::Object(crate::object::to_object(engine, this)?))
}

/// Changes the elements of `this`; an array-like gets them written back.
fn resize<T>(
    engine: &mut Engine,
    this: &Value,
    change: impl FnOnce(&mut Vec<Value>) -> T,
) -> Result<T, JsError> {
    if let Value::Object(id) = this
        && is_array(engine, this)
    {
        if engine.heap().is_frozen_array(*id) || !engine.heap().is_writable(*id, "length") {
            return fail("TypeError: Cannot change a frozen array");
        }
        if let Some(items) = engine.heap_mut().array_mut(*id) {
            return Ok(change(items));
        }
    }
    let before = list_of(engine, this)?;
    let mut items = before.clone();
    let result = change(&mut items);
    for (index, value) in items.iter().enumerate() {
        if before.get(index) != Some(value) {
            write(engine, this, &format!("{index}"), value.clone())?;
        }
    }
    if let Value::Object(id) = this {
        for index in items.len()..before.len() {
            let done = engine.delete(*id, &format!("{index}"));
            if !done.map_err(|unwind| engine.js_error(unwind))? {
                return fail(format!("TypeError: cannot delete element {index}"));
            }
        }
    }
    write(engine, this, "length", Value::Number(items.len() as f64))?;
    Ok(result)
}

/// The longest array-like there is: 2^53 - 1. Its indices are `u64`, so that a
/// 32-bit build reaches them too.
const LONGEST: u64 = (1 << 53) - 1;

/// The element of a stored array at an index of an array-like.
fn stored<T>(items: &[T], index: u64) -> Option<&T> {
    items.get(usize::try_from(index).ok()?)
}

/// [`long_length`] for those that build something of that size.
pub(crate) fn length_of(engine: &mut Engine, this: &Value) -> Result<usize, JsError> {
    let length = long_length(engine, this)?;
    if length > MAX_LENGTH as u64 {
        return fail("RangeError: Invalid array length");
    }
    Ok(length as usize)
}

/// `LengthOfArrayLike`, for those that only visit indices one by one.
fn long_length(engine: &mut Engine, this: &Value) -> Result<u64, JsError> {
    if let Some(own) = engine.typed_this.take()
        && *this == Value::Object(own)
        && let Some(Object::Typed(view)) = engine.heap().get(own)
    {
        return Ok(view.measure()[0] as u64);
    }
    if let Value::Object(id) = this
        && let Some(Object::Array(items)) = engine.heap().get(*id)
    {
        return Ok(items.len() as u64);
    }
    let length = engine.read_known(this, Known::Length)?;
    let length = engine.number_of(&length)?;
    // NaN and negative numbers cast to 0.
    Ok((length as u64).min(LONGEST))
}

/// A loop over a long array-like has to end at the step limit.
fn step(engine: &mut Engine) -> Result<(), JsError> {
    engine.count().map_err(|unwind| engine.js_error(unwind))
}

/// An element that is in an array now, when nothing else can be in its place.
fn present(engine: &Engine, this: &Value, index: u64) -> Option<Value> {
    let Value::Object(id) = this else {
        return None;
    };
    match engine.heap().get(*id)? {
        Object::Array(_) => {
            let index = usize::try_from(index).ok()?;
            engine.heap().element(*id, index).cloned()
        }
        Object::Typed(view) if view.kind != crate::typed::Kind::View => {
            let index = usize::try_from(index).ok()?;
            (index < view.measure()[0]).then(|| view.get(index))?
        }
        _ => None,
    }
}

/// How far a search from `start` gets over the elements themselves: to one
/// that is `wanted` (true), or to where it has to look further (false).
fn scan(engine: &Engine, this: &Value, start: u64, wanted: impl Fn(&Value) -> bool) -> (u64, bool) {
    let Value::Object(id) = this else {
        return (start, false);
    };
    let (Some(Object::Array(items)), Ok(from)) = (engine.heap().get(*id), usize::try_from(start))
    else {
        return (start, false);
    };
    if engine.heap().is_mapped(*id) || from > items.len() {
        return (start, false);
    }
    let stop = |value: &Value| matches!(value, Value::Tdz) || wanted(value);
    match items[from..].iter().position(stop) {
        Some(at) => (start + at as u64, items[from + at] != Value::Tdz),
        None => (items.len() as u64, false),
    }
}

/// Reads one element now: a callback may have changed the array.
fn item(engine: &mut Engine, this: &Value, index: u64) -> Res {
    if let Some(value) = present(engine, this, index) {
        return Ok(value);
    }
    step(engine)?;
    engine.read(this, &format!("{index}"))
}

/// Whether there is no element at `index`, here or up the prototypes: what
/// most methods skip.
fn is_hole(
    engine: &mut Engine,
    this: &Value,
    index: u64,
    bare: &mut Option<bool>,
    every: bool,
) -> Result<bool, JsError> {
    let Value::Object(id) = this else {
        return Ok(false);
    };
    // A typed array's own methods visit every index, detached or not.
    if every && matches!(engine.heap().get(*id), Some(Object::Typed(_))) {
        return Ok(false);
    }
    if let Some(Object::Array(items)) = engine.heap().get(*id)
        && stored(items, index).is_some_and(|value| *value != Value::Tdz)
    {
        return Ok(false);
    }
    // A hole of an array with nothing else needs no lookup of its own.
    if let Some(Object::Array(items)) = engine.heap().get(*id)
        && index < items.len() as u64
        && !engine.heap().has_extras(*id)
        && *bare.get_or_insert_with(|| engine.heap().bare_prototypes(*id))
    {
        return Ok(true);
    }
    step(engine)?;
    match engine.has(*id, &format!("{index}")) {
        Ok(found) => Ok(!found),
        Err(unwind) => Err(engine.js_error(unwind)),
    }
}

/// Whether methods of this array make plain ones, as nothing was touched: no
/// own `constructor`, and the two built-in properties.
fn makes_arrays(engine: &mut Engine, id: ObjId) -> bool {
    let (array, getter) = engine.array_species;
    let heap = engine.heap();
    heap.is_array(id)
        && !heap.has_extras(id)
        && heap.prototype(id) == Some(Proto::Array.id())
        && matches!(engine.known_slot(Proto::Array.id(), Known::Constructor),
            Some(Slot::Data(Value::Object(id))) if id == array)
        && matches!(engine.known_slot(array, Known::Species),
            Some(Slot::Accessor(Some(Value::Object(id)))) if id == getter)
}

/// ArraySpeciesCreate: what to build instead of a plain array, if the page asked.
fn species(engine: &mut Engine, this: &Value) -> Result<Option<Value>, JsError> {
    let &Value::Object(id) = this else {
        return Ok(None);
    };
    let (array, _) = engine.array_species;
    if !engine.heap().is_array_or_proxy(id) || makes_arrays(engine, id) {
        return Ok(None);
    }
    let mut chosen = engine.read_known(this, Known::Constructor)?;
    if engine.is_object(&chosen) {
        chosen = engine.read_known(&chosen, Known::Species)?;
        if chosen == Value::Null {
            return Ok(None);
        }
    }
    let plain = chosen == Value::Undefined || chosen == Value::Object(array);
    Ok((!plain).then_some(chosen))
}

/// CreateDataProperty: false when the object refuses.
pub(crate) fn try_create_data(
    engine: &mut Engine,
    id: ObjId,
    key: &str,
    value: Value,
) -> Result<bool, JsError> {
    let attributes = engine.heap_mut().alloc_plain();
    let heap = engine.heap_mut();
    heap.set_property(attributes, "value", value);
    for name in ["writable", "enumerable", "configurable"] {
        heap.set_property(attributes, name, Value::Bool(true));
    }
    let done = engine.define(id, key, attributes);
    done.map_err(|unwind| engine.js_error(unwind))
}

/// CreateDataPropertyOrThrow.
pub(crate) fn create_data(
    engine: &mut Engine,
    id: ObjId,
    key: &str,
    value: Value,
) -> Result<(), JsError> {
    if !try_create_data(engine, id, key, value)? {
        return fail(format!("TypeError: cannot define property {key}"));
    }
    Ok(())
}

/// The array a method returns, holes left out of one the page builds.
fn built(
    engine: &mut Engine,
    species: Option<Value>,
    length: usize,
    values: Vec<Value>,
    set_length: bool,
) -> Res {
    let Some(species) = species else {
        return Ok(make_array(engine, values));
    };
    let made = match engine.construct(species, vec![Value::Number(length as f64)]) {
        Ok(made) => made,
        Err(unwind) => return Err(engine.js_error(unwind)),
    };
    let count = values.len();
    for (index, value) in values.into_iter().enumerate() {
        if value == Value::Tdz {
            continue;
        }
        let Value::Object(id) = made else {
            return fail("TypeError: the species did not build an object");
        };
        create_data(engine, id, &format!("{index}"), value)?;
    }
    if set_length {
        write(engine, &made, "length", Value::Number(count as f64))?;
    }
    Ok(made)
}

/// Like [`list_of`], with the holes of an array.
fn raw_list(engine: &mut Engine, value: &Value) -> Result<Vec<Value>, JsError> {
    if let Value::Object(id) = value
        && let Some(Object::Array(items)) = engine.heap().get(*id)
        && !engine.heap().has_extras(*id)
    {
        return Ok(items.clone());
    }
    list_of(engine, value)
}

/// A whole-number argument, truncated; infinities stay at the ends.
pub(crate) fn integer(
    engine: &mut Engine,
    args: &[Value],
    index: usize,
    default: f64,
) -> Result<f64, JsError> {
    match args.get(index) {
        None | Some(Value::Undefined) => Ok(default),
        Some(value) => {
            let number = engine.number_of(value)?;
            Ok(if number.is_nan() {
                0.0
            } else {
                crate::math::trunc(number)
            })
        }
    }
}

/// A position that may count from the end.
pub(crate) fn position(
    engine: &mut Engine,
    args: &[Value],
    index: usize,
    length: usize,
    default: usize,
) -> Result<usize, JsError> {
    let at = long_position(engine, args, index, length as u64, default as u64)?;
    Ok(at as usize)
}

/// [`position`] in an array-like.
fn long_position(
    engine: &mut Engine,
    args: &[Value],
    index: usize,
    length: u64,
    default: u64,
) -> Result<u64, JsError> {
    let at = integer(engine, args, index, default as f64)?;
    let at = if at < 0.0 { at + length as f64 } else { at };
    Ok(at.clamp(0.0, length as f64) as u64)
}

fn callback(engine: &Engine, args: &[Value]) -> Res {
    crate::stdlib::callback(engine, args, 0)
}

/// Calls `callback(item, index, array)` for each index until `step` says stop,
/// holes only with `holes`.
fn walk(
    engine: &mut Engine,
    this: &Value,
    args: &[Value],
    backwards: bool,
    holes: bool,
    most: u64,
    mut step: impl FnMut(&Engine, u64, &Value, Value) -> bool,
) -> Result<(), JsError> {
    let this = &boxed(engine, this)?;
    // Set by the typed array method this is running for.
    let every = engine.typed_this.is_some();
    let length = long_length(engine, this)?;
    if length > most {
        return fail("RangeError: Invalid array length");
    }
    let function = callback(engine, args)?;
    let receiver = argument(args, 1);
    let mut bare = None;
    engine.calling(&function, &receiver, |engine, calls| {
        for count in 0..length {
            let index = if backwards { length - 1 - count } else { count };
            let value = match present(engine, this, index) {
                Some(value) => value,
                None if !holes && is_hole(engine, this, index, &mut bare, every)? => continue,
                None => item(engine, this, index)?,
            };
            // The callback may give a prototype an index.
            bare = None;
            let passed = [value.clone(), Value::Number(index as f64), this.clone()];
            let result = calls.call(engine, passed)?;
            if !step(engine, index, &value, result) {
                break;
            }
        }
        Ok(())
    })
}

// ------------------------------------------------------------------- resizing

/// A plain array, which `push` and `pop` may change in place.
fn is_plain(engine: &mut Engine, this: &Value) -> bool {
    matches!(this, Value::Object(id)
        if engine.heap_mut().dense(*id).is_some() && engine.heap().bare_prototypes(*id))
}

fn push(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    if let Value::Object(id) = this
        && is_plain(engine, &this)
        && let Some(items) = engine.heap_mut().dense(id)
    {
        items.extend_from_slice(args);
        return Ok(Value::Number(items.len() as f64));
    }
    let this = boxed(engine, &this)?;
    if !is_plain(engine, &this) {
        let length = long_length(engine, &this)?;
        let Some(total) = length
            .checked_add(args.len() as u64)
            .filter(|n| *n <= LONGEST)
        else {
            return fail("TypeError: the array would be too long");
        };
        for (offset, value) in args.iter().enumerate() {
            write(
                engine,
                &this,
                &format!("{}", length + offset as u64),
                value.clone(),
            )?;
        }
        write(engine, &this, "length", Value::Number(total as f64))?;
        return Ok(Value::Number(total as f64));
    }
    let length = resize(engine, &this, |items| {
        items.extend_from_slice(args);
        items.len()
    })?;
    Ok(Value::Number(length as f64))
}

fn pop(engine: &mut Engine, this: Value, _args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    if let Value::Object(id) = this
        && !is_plain(engine, &this)
    {
        let Some(last) = long_length(engine, &this)?.checked_sub(1) else {
            write(engine, &this, "length", Value::Number(0.0))?;
            return Ok(Value::Undefined);
        };
        let key = format!("{last}");
        let value = engine.read(&this, &key)?;
        let done = engine.delete(id, &key);
        if !done.map_err(|unwind| engine.js_error(unwind))? {
            return fail(format!("TypeError: cannot delete element {key}"));
        }
        write(engine, &this, "length", Value::Number(last as f64))?;
        return Ok(value);
    }
    Ok(resize(engine, &this, Vec::pop)?.map_or(Value::Undefined, |value| value.filled()))
}

fn delete_or_throw(engine: &mut Engine, object: &Value, index: u64) -> Result<(), JsError> {
    let Value::Object(id) = object else {
        return Ok(());
    };
    let done = engine.delete(*id, &format!("{index}"));
    if !done.map_err(|unwind| engine.js_error(unwind))? {
        return fail(format!("TypeError: cannot delete element {index}"));
    }
    Ok(())
}

fn exists(engine: &mut Engine, object: &Value, index: u64) -> Result<bool, JsError> {
    step(engine)?;
    let Value::Object(id) = object else {
        return Ok(false);
    };
    let has = engine.has(*id, &format!("{index}"));
    has.map_err(|unwind| engine.js_error(unwind))
}

/// Copies one element, or deletes where a hole goes.
fn move_element(engine: &mut Engine, object: &Value, from: u64, to: u64) -> Result<(), JsError> {
    if exists(engine, object, from)? {
        let value = engine.read(object, &format!("{from}"))?;
        write(engine, object, &format!("{to}"), value)
    } else {
        delete_or_throw(engine, object, to)
    }
}

/// The moving part of `shift`, `unshift` and `splice`, element by element:
/// `count` elements at `start` give way to `new`.
fn replace_each(
    engine: &mut Engine,
    object: &Value,
    length: u64,
    start: u64,
    count: u64,
    new: &[Value],
) -> Result<u64, JsError> {
    let added = new.len() as u64;
    let Some(total) = (length - count)
        .checked_add(added)
        .filter(|total| *total <= LONGEST)
    else {
        return fail("TypeError: the array would be too long");
    };
    let tail = length - start - count;
    let down = added < count;
    if added != count {
        for moved in 0..tail {
            let moved = if down { moved } else { tail - 1 - moved };
            move_element(engine, object, start + count + moved, start + added + moved)?;
        }
    }
    for index in (total..length).rev() {
        step(engine)?;
        delete_or_throw(engine, object, index)?;
    }
    for (offset, value) in new.iter().enumerate() {
        write(
            engine,
            object,
            &format!("{}", start + offset as u64),
            value.clone(),
        )?;
    }
    write(engine, object, "length", Value::Number(total as f64))?;
    Ok(total)
}

fn shift(engine: &mut Engine, this: Value, _args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    if !is_plain(engine, &this) {
        let length = long_length(engine, &this)?;
        if length == 0 {
            write(engine, &this, "length", Value::Number(0.0))?;
            return Ok(Value::Undefined);
        }
        let first = engine.read(&this, "0")?;
        replace_each(engine, &this, length, 0, 1, &[])?;
        return Ok(first);
    }
    resize(engine, &this, |items| {
        if items.is_empty() {
            Value::Undefined
        } else {
            items.remove(0).filled()
        }
    })
}

fn unshift(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    if !is_plain(engine, &this) {
        let length = long_length(engine, &this)?;
        let total = replace_each(engine, &this, length, 0, 0, args)?;
        return Ok(Value::Number(total as f64));
    }
    let length = resize(engine, &this, |items| {
        items.splice(0..0, args.iter().cloned());
        items.len()
    })?;
    Ok(Value::Number(length as f64))
}

/// The range and the new items of `splice(start, count, …items)`.
fn cut<'a>(
    engine: &mut Engine,
    args: &'a [Value],
    length: u64,
) -> Result<(core::ops::Range<u64>, &'a [Value]), JsError> {
    let start = long_position(engine, args, 0, length, 0)?;
    let count = match args.len() {
        0 => 0,
        1 => length - start,
        _ => integer(engine, args, 1, 0.0)?.clamp(0.0, (length - start) as f64) as u64,
    };
    Ok((start..start + count, args.get(2..).unwrap_or(&[])))
}

fn splice(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    let length = long_length(engine, &this)?;
    let (range, new) = cut(engine, args, length)?;
    let species = species(engine, &this)?;
    if !is_plain(engine, &this) {
        let count = range.end - range.start;
        let made = match species {
            Some(species) => engine
                .construct(species, vec![Value::Number(count as f64)])
                .map_err(|unwind| engine.js_error(unwind))?,
            None if count > MAX_LENGTH as u64 => return fail("RangeError: Invalid array length"),
            None => make_array(engine, vec![Value::Tdz; count as usize]),
        };
        let (Value::Object(from), Value::Object(into)) = (&this, &made) else {
            return fail("TypeError: the species did not build an object");
        };
        let (from, into) = (*from, *into);
        for offset in 0..count {
            step(engine)?;
            let key = format!("{}", range.start + offset);
            let has = engine.has(from, &key);
            if has.map_err(|unwind| engine.js_error(unwind))? {
                let value = engine.read(&this, &key)?;
                create_data(engine, into, &format!("{offset}"), value)?;
            }
        }
        write(engine, &made, "length", Value::Number(count as f64))?;
        replace_each(engine, &this, length, range.start, count, new)?;
        return Ok(made);
    }
    let removed: Vec<Value> = resize(engine, &this, |items| {
        // Converting the arguments may have run page code that shrank it.
        let length = items.len() as u64;
        let range = range.start.min(length) as usize..range.end.min(length) as usize;
        items.splice(range, new.iter().cloned()).collect()
    })?;
    let count = removed.len();
    built(engine, species, count, removed, true)
}

fn reverse(engine: &mut Engine, this: Value, _args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    if !is_plain(engine, &this) {
        let length = long_length(engine, &this)?;
        for lower in 0..length / 2 {
            let upper = length - 1 - lower;
            let mut read = |index| -> Result<Option<Value>, JsError> {
                Ok(if exists(engine, &this, index)? {
                    Some(engine.read(&this, &format!("{index}"))?)
                } else {
                    None
                })
            };
            let (low, high) = (read(lower)?, read(upper)?);
            for (index, value, other) in [(lower, high.clone(), &low), (upper, low.clone(), &high)]
            {
                match value {
                    Some(value) => write(engine, &this, &format!("{index}"), value)?,
                    None if other.is_some() => delete_or_throw(engine, &this, index)?,
                    None => {}
                }
            }
        }
        return Ok(this);
    }
    resize(engine, &this, |items| items.reverse())?;
    Ok(this)
}

fn fill(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    let length = long_length(engine, &this)?;
    let start = long_position(engine, args, 1, length, 0)?;
    let end = long_position(engine, args, 2, length, length)?;
    let value = argument(args, 0);
    if !is_plain(engine, &this) {
        for index in start..end {
            step(engine)?;
            write(engine, &this, &format!("{index}"), value.clone())?;
        }
        return Ok(this);
    }
    resize(engine, &this, |items| {
        // A plain array: every position is within its `usize` length.
        if let Some(items) = items.get_mut(start as usize..end.max(start) as usize) {
            items.fill(value);
        }
    })?;
    Ok(this)
}

fn copy_within(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    let length = long_length(engine, &this)?;
    let target = long_position(engine, args, 0, length, 0)?;
    let start = long_position(engine, args, 1, length, 0)?;
    let end = long_position(engine, args, 2, length, length)?;
    if !is_plain(engine, &this) {
        let count = end.saturating_sub(start).min(length - target);
        // Backwards when the target overlaps the source from above.
        let backwards = start < target && target < start + count;
        for offset in 0..count {
            let offset = if backwards {
                count - 1 - offset
            } else {
                offset
            };
            move_element(engine, &this, start + offset, target + offset)?;
        }
        return Ok(this);
    }
    resize(engine, &this, |items| {
        let part = items.get(start as usize..end.max(start) as usize);
        let copied = part.unwrap_or(&[]).to_vec();
        for (slot, value) in items.iter_mut().skip(target as usize).zip(copied) {
            *slot = value;
        }
    })?;
    Ok(this)
}

/// A stable merge sort: the comparison may run page code, so it cannot be a
/// `sort_by` closure. `undefined` always goes last.
fn sorted(engine: &mut Engine, values: Vec<Value>, args: &[Value]) -> Result<Vec<Value>, JsError> {
    let comparator = argument(args, 0);
    let total = values.len();
    let mut values: Vec<Value> = values
        .into_iter()
        .filter(|value| !matches!(value, Value::Undefined))
        .collect();
    if matches!(comparator, Value::Undefined) {
        let mut keyed = Vec::with_capacity(values.len());
        for value in values {
            keyed.push((engine.text_of(&value)?, value));
        }
        // Bytes are in the order of the units, but for pairs.
        let plain = keyed.iter().all(|(key, _)| key.plain().is_some());
        if plain {
            keyed.sort_by(|(left, _), (right, _)| left.cmp(right));
        } else {
            keyed.sort_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
        }
        values = keyed.into_iter().map(|(_, value)| value).collect();
    } else {
        callback(engine, args)?;
        values = engine.calling(&comparator, &Value::Undefined, |engine, calls| {
            merged_by(engine, calls, values)
        })?;
    }
    values.resize(total, Value::Undefined);
    Ok(values)
}

fn merged_by(
    engine: &mut Engine,
    calls: &mut Calls,
    mut values: Vec<Value>,
) -> Result<Vec<Value>, JsError> {
    let mut after = |left: &Value, right: &Value| {
        let order = calls.call(engine, [left.clone(), right.clone()])?;
        Ok::<bool, JsError>(engine.number_of(&order)? > 0.0)
    };
    let mut merged = Vec::with_capacity(values.len());
    let mut width = 1;
    while width < values.len() {
        for pair in values.chunks(width * 2) {
            let (mut left, mut right) = pair.split_at(width.min(pair.len()));
            // Already in order, as lists often are for the most part.
            if let (true, Some(last), Some(first)) = (width > 1, left.last(), right.first())
                && !after(last, first)?
            {
                merged.extend_from_slice(pair);
                continue;
            }
            while let ([first, left_rest @ ..], [second, right_rest @ ..]) = (left, right) {
                if after(first, second)? {
                    merged.push(second.clone());
                    right = right_rest;
                } else {
                    merged.push(first.clone());
                    left = left_rest;
                }
            }
            merged.extend_from_slice(left);
            merged.extend_from_slice(right);
        }
        core::mem::swap(&mut values, &mut merged);
        merged.clear();
        width *= 2;
    }
    Ok(values)
}

fn sort(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    // A comparator that is no function is refused before anything is read.
    if argument(args, 0) != Value::Undefined {
        callback(engine, args)?;
    }
    // A full plain array is taken and put back as it is; anything else is read
    // and written one element at a time, and `length` is never touched.
    let plain = |engine: &Engine| match this {
        Value::Object(id) if !engine.heap().has_extras(id) => match engine.heap().get(id) {
            Some(Object::Array(items)) if !items.contains(&Value::Tdz) => Some(items.clone()),
            _ => None,
        },
        _ => None,
    };
    let length = length_of(engine, &this)?;
    let taken = plain(engine);
    let whole = taken.is_some();
    let values = match taken {
        Some(values) => values,
        None => {
            let mut values = Vec::new();
            for index in 0..length as u64 {
                if !is_hole(engine, &this, index, &mut None, false)? {
                    values.push(item(engine, &this, index)?);
                }
            }
            values
        }
    };
    let values = sorted(engine, values, args)?;
    // The comparator may have changed the array.
    if whole
        && let Value::Object(id) = this
        && plain(engine).is_some_and(|now| now.len() == values.len())
        && !engine.heap().is_frozen_array(id)
        && let Some(items) = engine.heap_mut().array_mut(id)
    {
        *items = values;
        return Ok(this);
    }
    let count = values.len();
    for (index, value) in values.into_iter().enumerate() {
        write(engine, &this, &format!("{index}"), value)?;
    }
    if let Value::Object(id) = this {
        for index in count..length {
            let done = engine.delete(id, &format!("{index}"));
            if !done.map_err(|unwind| engine.js_error(unwind))? {
                return fail(format!("TypeError: cannot delete element {index}"));
            }
        }
    }
    Ok(this)
}

// -------------------------------------------------------------------- copying

fn to_sorted(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let values = list_of(engine, &this)?;
    let values = sorted(engine, values, args)?;
    Ok(make_array(engine, values))
}

fn to_reversed(engine: &mut Engine, this: Value, _args: &[Value]) -> Res {
    let mut values = list_of(engine, &this)?;
    values.reverse();
    Ok(make_array(engine, values))
}

fn to_spliced(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let mut values = list_of(engine, &this)?;
    let (range, items) = cut(engine, args, values.len() as u64)?;
    let range = range.start as usize..range.end as usize;
    values.splice(range, items.iter().cloned());
    Ok(make_array(engine, values))
}

fn with(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let length = length_of(engine, &this)?;
    let at = integer(engine, args, 0, 0.0)?;
    let at = if at < 0.0 { at + length as f64 } else { at };
    if !(0.0..length as f64).contains(&at) {
        return fail("RangeError: Invalid index");
    }
    // The replaced element is never read.
    let mut values = Vec::new();
    for index in 0..length {
        values.push(if index == at as usize {
            argument(args, 1)
        } else {
            item(engine, &this, index as u64)?
        });
    }
    Ok(make_array(engine, values))
}

fn slice(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    // Numbers run nothing on the way: only what is wanted is copied.
    if let Value::Object(id) = this
        && !engine.heap().has_extras(id)
        && args
            .iter()
            .take(2)
            .all(|arg| matches!(arg, Value::Number(_) | Value::Undefined))
        && makes_arrays(engine, id)
        && let Some(Object::Array(items)) = engine.heap().get(id)
    {
        let length = items.len();
        let start = position(engine, args, 0, length, 0)?;
        let end = position(engine, args, 1, length, length)?;
        let part = match engine.heap().get(id) {
            Some(Object::Array(items)) => items.get(start..end).unwrap_or(&[]).to_vec(),
            _ => Vec::new(),
        };
        return Ok(make_array(engine, part));
    }
    let values = raw_list(engine, &this)?;
    let start = position(engine, args, 0, values.len(), 0)?;
    let end = position(engine, args, 1, values.len(), values.len())?;
    let part = values.get(start..end.max(start)).unwrap_or(&[]).to_vec();
    let species = species(engine, &this)?;
    built(engine, species, part.len(), part, true)
}

/// Whether `concat` adds the elements of a value instead of the value.
fn spreads(engine: &mut Engine, value: &Value) -> Result<bool, JsError> {
    if !engine.is_object(value) {
        return Ok(false);
    }
    Ok(match engine.read_known(value, Known::Spreadable)? {
        Value::Undefined => {
            matches!(value, Value::Object(id) if engine.heap().is_array_or_proxy(*id))
        }
        chosen => chosen.truthy(),
    })
}

fn concat(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    let species = species(engine, &this)?;
    let mut values = Vec::new();
    for value in core::iter::once(&this).chain(args) {
        if !spreads(engine, value)? {
            values.push(value.clone());
        } else if let Value::Object(id) = value
            && let Some(Object::Array(items)) = engine.heap().get(*id)
            && !engine.heap().has_extras(*id)
            && engine.heap().bare_prototypes(*id)
        {
            values.extend_from_slice(items);
        } else {
            let length = long_length(engine, value)?;
            if length > LONGEST - values.len() as u64 {
                return fail("TypeError: the array would be too long");
            }
            // One by one: a getter may throw long before the end.
            for index in 0..length {
                if values.len() >= MAX_LENGTH {
                    return fail("RangeError: Invalid array length");
                }
                values.push(if exists(engine, value, index)? {
                    engine.read(value, &format!("{index}"))?
                } else {
                    Value::Tdz
                });
            }
        }
    }
    built(engine, species, 0, values, true)
}

fn flatten(
    engine: &mut Engine,
    value: &Value,
    depth: f64,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    if out.len() > MAX_LENGTH {
        return fail("RangeError: Invalid array length");
    }
    if depth >= 1.0
        && let Value::Object(id) = value
        && engine.heap().is_array_or_proxy(*id)
    {
        for value in raw_list(engine, value)? {
            if value != Value::Tdz {
                flatten(engine, &value, depth - 1.0, out)?;
            }
        }
    } else {
        out.push(value.clone());
    }
    Ok(())
}

fn flat(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    // An array that contains itself never ends; no real data nests this much.
    let depth = integer(engine, args, 0, 1.0)?.min(1_000.0);
    let species = species(engine, &this)?;
    let mut out = Vec::new();
    for value in raw_list(engine, &this)? {
        if value == Value::Tdz {
            continue;
        }
        flatten(engine, &value, depth, &mut out)?;
    }
    built(engine, species, 0, out, false)
}

fn flat_map(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let species = species(engine, &this)?;
    let mut mapped = Vec::new();
    walk(
        engine,
        &this,
        args,
        false,
        false,
        MAX_LENGTH as u64,
        |_, _, _, result| {
            mapped.push(result);
            true
        },
    )?;
    let mut out = Vec::new();
    for value in mapped {
        flatten(engine, &value, 1.0, &mut out)?;
    }
    built(engine, species, 0, out, false)
}

fn map(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let length = length_of(engine, &this)?;
    let species = species(engine, &this)?;
    let mut out = vec![Value::Tdz; length];
    walk(
        engine,
        &this,
        args,
        false,
        false,
        MAX_LENGTH as u64,
        |_, index, _, result| {
            if let Some(slot) = out.get_mut(index as usize) {
                *slot = result;
            }
            true
        },
    )?;
    built(engine, species, length, out, false)
}

fn filter(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let species = species(engine, &this)?;
    let mut out = Vec::new();
    walk(
        engine,
        &this,
        args,
        false,
        false,
        MAX_LENGTH as u64,
        |_, _, value, result| {
            if result.truthy() {
                out.push(value.clone());
            }
            true
        },
    )?;
    built(engine, species, 0, out, false)
}

// -------------------------------------------------------------------- reading

fn for_each(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    walk(engine, &this, args, false, false, LONGEST, |_, _, _, _| {
        true
    })?;
    Ok(Value::Undefined)
}

fn some(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let mut found = false;
    walk(
        engine,
        &this,
        args,
        false,
        false,
        LONGEST,
        |_, _, _, result| {
            found = result.truthy();
            !found
        },
    )?;
    Ok(Value::Bool(found))
}

fn every(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let mut all = true;
    walk(
        engine,
        &this,
        args,
        false,
        false,
        LONGEST,
        |_, _, _, result| {
            all = result.truthy();
            all
        },
    )?;
    Ok(Value::Bool(all))
}

fn search(
    engine: &mut Engine,
    this: &Value,
    args: &[Value],
    backwards: bool,
) -> Result<Option<(u64, Value)>, JsError> {
    let mut found = None;
    walk(
        engine,
        this,
        args,
        backwards,
        true,
        LONGEST,
        |_, index, value, result| {
            if result.truthy() {
                found = Some((index, value.clone()));
            }
            found.is_none()
        },
    )?;
    Ok(found)
}

/// `find` and `findLast` give the element; the `…Index` pair, its place.
fn find<const LAST: bool, const INDEX: bool>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Res {
    Ok(match search(engine, &this, args, LAST)? {
        Some((index, _)) if INDEX => Value::Number(index as f64),
        Some((_, value)) => value,
        None if INDEX => Value::Number(-1.0),
        None => Value::Undefined,
    })
}

fn reduce<const RIGHT: bool>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let this = boxed(engine, &this)?;
    // Set by the typed array method this is running for.
    let every = engine.typed_this.is_some();
    let length = long_length(engine, &this)?;
    let function = callback(engine, args)?;
    let mut bare = None;
    let place = |count: u64| if RIGHT { length - 1 - count } else { count };
    let mut order = (0..length).map(place);
    let mut total = match args.get(1) {
        Some(value) => value.clone(),
        None => loop {
            let Some(index) = order.next() else {
                return fail("TypeError: Reduce of empty array with no initial value");
            };
            if !is_hole(engine, &this, index, &mut bare, every)? {
                break item(engine, &this, index)?;
            }
        },
    };
    engine.calling(&function, &Value::Undefined, |engine, calls| {
        for index in order {
            let value = match present(engine, &this, index) {
                Some(value) => value,
                None if is_hole(engine, &this, index, &mut bare, every)? => continue,
                None => item(engine, &this, index)?,
            };
            bare = None;
            let passed = [total, value, Value::Number(index as f64), this.clone()];
            total = calls.call(engine, passed)?;
        }
        Ok(total)
    })
}

fn index_of(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    // Set by the typed array method this is running for.
    let every = engine.typed_this.is_some();
    let length = long_length(engine, &this)?;
    if length == 0 {
        return Ok(Value::Number(-1.0));
    }
    let start = long_position(engine, args, 1, length, 0)?;
    let needle = argument(args, 0);
    let (start, found) = scan(engine, &this, start, |value| strict_equals(value, &needle));
    if found {
        return Ok(Value::Number(start as f64));
    }
    let mut bare = None;
    for index in start..length {
        let value = match present(engine, &this, index) {
            Some(value) => value,
            None if is_hole(engine, &this, index, &mut bare, every)? => continue,
            None => item(engine, &this, index)?,
        };
        if strict_equals(&value, &needle) {
            return Ok(Value::Number(index as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

fn last_index_of(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    // Set by the typed array method this is running for.
    let every = engine.typed_this.is_some();
    let length = long_length(engine, &this)?;
    if length == 0 {
        return Ok(Value::Number(-1.0));
    }
    let last = match args.len() {
        0 | 1 => length as f64 - 1.0,
        _ => integer(engine, args, 1, 0.0)?,
    };
    let end = if last < 0.0 && args.len() > 1 {
        last + length as f64 + 1.0
    } else {
        last + 1.0
    };
    let end = end.clamp(0.0, length as f64) as u64;
    let needle = argument(args, 0);
    let mut bare = None;
    for index in (0..end).rev() {
        if !is_hole(engine, &this, index, &mut bare, every)?
            && strict_equals(&item(engine, &this, index)?, &needle)
        {
            return Ok(Value::Number(index as f64));
        }
    }
    Ok(Value::Number(-1.0))
}

fn includes(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let length = long_length(engine, &this)?;
    if length == 0 {
        return Ok(Value::Bool(false));
    }
    let start = long_position(engine, args, 1, length, 0)?;
    let needle = argument(args, 0);
    let (start, found) = scan(engine, &this, start, |value| {
        same_value_zero(value, &needle)
    });
    if found {
        return Ok(Value::Bool(true));
    }
    for index in start..length {
        if same_value_zero(&item(engine, &this, index)?, &needle) {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn at(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let length = long_length(engine, &this)? as f64;
    let index = integer(engine, args, 0, 0.0)?;
    let index = if index < 0.0 { index + length } else { index };
    if (0.0..length).contains(&index) {
        item(engine, &this, index as u64)
    } else {
        Ok(Value::Undefined)
    }
}

/// The text between `separator`s; an array inside itself adds nothing.
fn joined(engine: &mut Engine, this: &Value, separator: &str) -> Res {
    if let Value::Object(id) = this {
        if engine.joining.contains(id) {
            return Ok(Value::str(""));
        }
        engine.joining.push(*id);
    }
    let text = join_items(engine, this, separator);
    if matches!(this, Value::Object(_)) {
        engine.joining.pop();
    }
    text.map(|text| Value::str(&text))
}

fn join_items(engine: &mut Engine, this: &Value, separator: &str) -> Result<String, JsError> {
    let mut text = String::new();
    for index in 0..length_of(engine, this)? {
        if index > 0 {
            text.push_str(separator);
        }
        let value = item(engine, this, index as u64)?;
        match value {
            // `text_of` would copy a string only to have it copied again.
            Value::Str(part) => text.push_str(&part),
            value if !value.is_nullish() => text.push_str(&engine.text_of(&value)?),
            _ => {}
        }
    }
    Ok(text)
}

fn join(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let separator = match argument(args, 0) {
        Value::Undefined => Text::from(","),
        value => engine.text_of(&value)?,
    };
    joined(engine, &this, &separator)
}

/// Each element says itself, with the same locales and options.
fn to_locale_string(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let length = length_of(engine, &this)?;
    let mut out = String::new();
    for index in 0..length {
        if index > 0 {
            out.push(',');
        }
        let element = engine.read(&this, &format!("{index}"))?;
        if !element.is_nullish() {
            let text = crate::builtin::invoke(engine, &element, "toLocaleString", args.to_vec())?;
            out.push_str(&engine.text_of(&text)?);
        }
        if out.len() > 1 << 24 || index > 1 << 22 {
            return fail("RangeError: Invalid string length");
        }
    }
    Ok(Value::str(&out))
}

fn to_string(engine: &mut Engine, this: Value, _args: &[Value]) -> Res {
    let array = boxed(engine, &this)?;
    let join = engine.read(&array, "join")?;
    if crate::stdlib::is_callable(engine, &join) {
        return engine.call_function(join, array, Vec::new());
    }
    let prototype = Value::Object(Proto::Object.id());
    let plain = engine.read_known(&prototype, Known::ToString)?;
    engine.call_function(plain, array, Vec::new())
}

fn keys(engine: &mut Engine, this: Value, _args: &[Value]) -> Res {
    walker(engine, this, Part::Keys)
}

fn values(engine: &mut Engine, this: Value, _args: &[Value]) -> Res {
    walker(engine, this, Part::Values)
}

fn entries(engine: &mut Engine, this: Value, _args: &[Value]) -> Res {
    walker(engine, this, Part::Pairs)
}

/// Live, as the standard's: each step reads `length` and the element anew.
fn walker(engine: &mut Engine, this: Value, part: Part) -> Res {
    let Value::Object(id) = boxed(engine, &this)? else {
        return fail("TypeError: not an object");
    };
    let state = Object::Iterator(IterState::Array(id, 0, part));
    Ok(Value::Object(engine.heap_mut().alloc(state)))
}

// ------------------------------------------------------------------- statics

fn make(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let [Value::Number(length)] = args else {
        return Ok(make_array(engine, args.to_vec()));
    };
    if *length < 0.0 || *length > MAX_LENGTH as f64 || crate::math::trunc(*length) != *length {
        return fail("RangeError: Invalid array length");
    }
    Ok(make_array(engine, vec![Value::Tdz; *length as usize]))
}

fn array_check(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let value = argument(args, 0);
    let found = matches!(value, Value::Object(id) if engine.heap().is_array_or_proxy(id));
    Ok(Value::Bool(found))
}

/// `items` as an object of class `this`, when it is not plain `Array`.
fn made<const TYPED: bool>(engine: &mut Engine, class: Value, items: Vec<Value>) -> Res {
    let array = make_array(engine, items);
    if class == engine.global_value("Array") || !engine.is_constructor(&class) {
        return Ok(array);
    }
    let args = if TYPED {
        vec![array.clone()]
    } else {
        Vec::new()
    };
    let result = engine
        .construct(class, args)
        .map_err(|unwind| engine.js_error(unwind))?;
    if !TYPED {
        let items = list_of(engine, &array)?;
        for (index, value) in items.iter().enumerate() {
            write(engine, &result, &format!("{index}"), value.clone())?;
        }
        write(engine, &result, "length", Value::Number(items.len() as f64))?;
    }
    Ok(result)
}

/// `Array.from` and the one of typed arrays.
pub(crate) fn from<const TYPED: bool>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let source = argument(args, 0);
    let function = match argument(args, 1) {
        Value::Undefined => None,
        value if is_callable(engine, &value) => Some(value),
        _ => return callback(engine, &[argument(args, 1)]),
    };
    let mut items = if engine.read_known(&source, Known::Iterator)?.is_nullish() {
        list_of(engine, &source)?
    } else {
        engine.iterate_values(&source)?
    };
    if let Some(function) = function {
        engine.calling(&function, &argument(args, 2), |engine, calls| {
            for (index, item) in items.iter_mut().enumerate() {
                *item = calls.call(engine, [item.clone(), Value::Number(index as f64)])?;
            }
            Ok::<(), JsError>(())
        })?;
    }
    made::<TYPED>(engine, this, items)
}

pub(crate) fn of<const TYPED: bool>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    made::<TYPED>(engine, this, args.to_vec())
}

pub(crate) fn install(engine: &mut Engine) {
    let statics: &[(&str, NativeFn)] = &[
        ("from", from::<false>),
        ("isArray", array_check),
        ("of", of::<false>),
    ];
    constructor(engine, "Array", make, Proto::Array, METHODS, statics);
    let id = Proto::Array.id();
    let values = engine.heap().get_property(id, "values");
    engine
        .heap_mut()
        .set_hidden_property(id, "@@iterator", values);
    // Their names would give them the one argument of `Object.entries`.
    for name in ["keys", "values", "entries"] {
        if let Value::Object(method) = engine.heap().get_property(id, name) {
            let attr = crate::value::Attr {
                writable: false,
                ..crate::value::Attr::hidden()
            };
            engine
                .heap_mut()
                .define(method, "length", Value::Number(0.0), attr);
        }
    }
    if let Value::Object(slice) = engine.heap().get_property(id, "slice") {
        engine.array_slice = slice;
        engine.pin(Value::Object(slice));
    }
    crate::collections::species(engine, "Array");
    if let Value::Object(array) = engine.global_value("Array")
        && let Some(Value::Object(getter)) = engine.heap().getter(array, "@@species")
    {
        engine.array_species = (array, getter);
        // Pinned, so their ids are never given to anything else.
        engine.pin(Value::Object(array));
        engine.pin(Value::Object(getter));
    }
}

const METHODS: &[(&str, NativeFn)] = &[
    ("keys", keys),
    ("values", values),
    ("entries", entries),
    ("push", push),
    ("pop", pop),
    ("shift", shift),
    ("unshift", unshift),
    ("join", join),
    ("slice", slice),
    ("indexOf", index_of),
    ("lastIndexOf", last_index_of),
    ("includes", includes),
    ("reverse", reverse),
    ("concat", concat),
    ("map", map),
    ("filter", filter),
    ("forEach", for_each),
    ("reduce", reduce::<false>),
    ("reduceRight", reduce::<true>),
    ("sort", sort),
    ("splice", splice),
    ("find", find::<false, false>),
    ("findIndex", find::<false, true>),
    ("findLast", find::<true, false>),
    ("findLastIndex", find::<true, true>),
    ("some", some),
    ("every", every),
    ("at", at),
    ("fill", fill),
    ("copyWithin", copy_within),
    ("flat", flat),
    ("flatMap", flat_map),
    ("toReversed", to_reversed),
    ("toSorted", to_sorted),
    ("toSpliced", to_spliced),
    ("with", with),
    ("toString", to_string),
    ("toLocaleString", to_locale_string),
];
