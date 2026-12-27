//! `ArrayBuffer`, the typed arrays and `DataView`, over shared bytes.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::value::{ObjId, Object, Value};
use crate::{Engine, JsError};

pub type Bytes = Rc<RefCell<Vec<u8>>>;

/// shortcut: a flat cap per buffer and per page (never given back when a
/// buffer is collected), upgrade when a page streams more than this.
pub(crate) const MAX_BUFFER: usize = 16 << 20;
pub(crate) const MAX_TOTAL: usize = 128 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    U8,
    U8Clamped,
    I8,
    U16,
    I16,
    U32,
    I32,
    F16,
    F32,
    F64,
    I64,
    U64,
    /// A `DataView`: a window of bytes with no element type.
    View,
}

pub const KINDS: [(Kind, &str, &str); 12] = [
    (Kind::U8, "Uint8Array", "Uint8"),
    (Kind::U8Clamped, "Uint8ClampedArray", "Uint8Clamped"),
    (Kind::I8, "Int8Array", "Int8"),
    (Kind::U16, "Uint16Array", "Uint16"),
    (Kind::I16, "Int16Array", "Int16"),
    (Kind::U32, "Uint32Array", "Uint32"),
    (Kind::I32, "Int32Array", "Int32"),
    (Kind::F16, "Float16Array", "Float16"),
    (Kind::F32, "Float32Array", "Float32"),
    (Kind::F64, "Float64Array", "Float64"),
    (Kind::I64, "BigInt64Array", "BigInt64"),
    (Kind::U64, "BigUint64Array", "BigUint64"),
];

/// A half-precision float from its bits.
fn half(bits: u16) -> f64 {
    let sign = u64::from(bits & 0x8000) << 48;
    let exponent = u64::from(bits >> 10 & 0x1f);
    let fraction = u64::from(bits & 0x3ff);
    let size = match exponent {
        0 => fraction as f64 / 16_777_216.0,
        0x1f => f64::from_bits(0x7ff0_0000_0000_0000 | fraction << 42),
        _ => f64::from_bits((exponent + 1008) << 52 | fraction << 42),
    };
    f64::from_bits(size.to_bits() | sign)
}

fn half_bits(number: f64) -> u16 {
    let rounded = crate::number::f16round(number);
    let sign = (rounded.to_bits() >> 48) as u16 & 0x8000;
    let size = crate::math::abs(rounded);
    sign | if size.is_nan() {
        0x7e00
    } else if size.is_infinite() {
        0x7c00
    } else if size < 1.0 / 16384.0 {
        (size * 16_777_216.0) as u16
    } else {
        let bits = size.to_bits();
        (((bits >> 52) - 1008) << 10 | bits >> 42 & 0x3ff) as u16
    }
}

impl Kind {
    pub fn size(self) -> usize {
        match self {
            Kind::U8 | Kind::U8Clamped | Kind::I8 | Kind::View => 1,
            Kind::U16 | Kind::I16 | Kind::F16 => 2,
            Kind::U32 | Kind::I32 | Kind::F32 => 4,
            Kind::F64 | Kind::I64 | Kind::U64 => 8,
        }
    }

    /// The value in `size()` little-endian bytes.
    fn decode(self, raw: [u8; 8]) -> Value {
        let two = [raw[0], raw[1]];
        let four = [raw[0], raw[1], raw[2], raw[3]];
        Value::Number(match self {
            Kind::U8 | Kind::U8Clamped | Kind::View => f64::from(raw[0]),
            Kind::I8 => f64::from(raw[0] as i8),
            Kind::U16 => f64::from(u16::from_le_bytes(two)),
            Kind::I16 => f64::from(i16::from_le_bytes(two)),
            Kind::U32 => f64::from(u32::from_le_bytes(four)),
            Kind::I32 => f64::from(i32::from_le_bytes(four)),
            Kind::F16 => half(u16::from_le_bytes(two)),
            Kind::F32 => f64::from(f32::from_le_bytes(four)),
            Kind::F64 => f64::from_le_bytes(raw),
            Kind::I64 => return crate::bigint::value(i128::from(i64::from_le_bytes(raw))),
            Kind::U64 => return crate::bigint::value(i128::from(u64::from_le_bytes(raw))),
        })
    }

    pub(crate) fn encode(
        self,
        value: &Value,
        heap: &crate::value::Heap,
    ) -> Result<[u8; 8], JsError> {
        let mut raw = [0; 8];
        if matches!(self, Kind::I64 | Kind::U64) {
            // ToBigInt: unlike `BigInt()`, it refuses a Number.
            if let Value::Number(_) = value {
                return Err(JsError::new("TypeError: a BigInt is required", 0, 0));
            }
            let big = crate::bigint::to_big(heap, value)?;
            return Ok(big.low_u64().to_le_bytes());
        }
        let number = value.to_number(heap)?;
        match self {
            Kind::F16 => raw[..2].copy_from_slice(&half_bits(number).to_le_bytes()),
            Kind::F32 => raw[..4].copy_from_slice(&(number as f32).to_le_bytes()),
            Kind::F64 => raw = number.to_le_bytes(),
            Kind::U8Clamped => {
                // Round half to even; `NaN` casts to zero.
                let clamped = number.clamp(0.0, 255.0);
                let low = crate::math::trunc(clamped);
                let up = clamped - low > 0.5 || (clamped - low == 0.5 && low % 2.0 != 0.0);
                raw[0] = low as u8 + u8::from(up);
            }
            _ => {
                // The integer kinds wrap modulo their width.
                let wrapped = if number.is_finite() {
                    (crate::math::trunc(number) % 4294967296.0) as i64
                } else {
                    0
                };
                raw = wrapped.to_le_bytes();
            }
        }
        Ok(raw)
    }
}

#[derive(Debug, Clone)]
pub struct Typed {
    pub data: Bytes,
    pub kind: Kind,
    /// In bytes.
    pub offset: usize,
    /// In elements.
    pub len: usize,
    /// The length asked for; `None` follows a resizable buffer.
    pub fixed: Option<usize>,
    pub buffer: ObjId,
    pub proto: ObjId,
    pub immutable: bool,
}

impl Typed {
    /// `length`, `byteLength` and `byteOffset`: zeros once the bytes are gone,
    /// as a detached buffer has none left.
    pub(crate) fn measure(&self) -> [usize; 3] {
        if out_of_bounds(self) {
            return [0; 3];
        }
        [self.len, self.len * self.kind.size(), self.offset]
    }

    pub fn get(&self, index: usize) -> Option<Value> {
        if index >= self.len {
            return None;
        }
        let size = self.kind.size();
        let start = self.offset + index * size;
        let data = self.data.borrow();
        let mut raw = [0; 8];
        raw[..size].copy_from_slice(data.get(start..start + size)?);
        Some(self.kind.decode(raw))
    }

    /// Writes outside the array are dropped, as the language does.
    pub fn set(
        &self,
        index: usize,
        value: &Value,
        heap: &crate::value::Heap,
    ) -> Result<(), JsError> {
        let raw = self.kind.encode(value, heap)?;
        if self.immutable {
            return Err(type_error("ArrayBuffer is immutable"));
        }
        let size = self.kind.size();
        if index < self.len {
            let start = self.offset + index * size;
            if let Some(slot) = self.data.borrow_mut().get_mut(start..start + size) {
                slot.copy_from_slice(&raw[..size]);
            }
        }
        Ok(())
    }

    pub fn values(&self) -> Vec<Value> {
        (0..self.len).filter_map(|i| self.get(i)).collect()
    }
}

fn type_error(message: &str) -> JsError {
    JsError::new(format!("TypeError: {message}"), 0, 0)
}

fn range_error(message: &str) -> JsError {
    JsError::new(format!("RangeError: {message}"), 0, 0)
}

fn argument(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

/// A non-negative integer argument (`ToIndex`).
pub(crate) fn index_of(engine: &mut Engine, value: &Value) -> Result<usize, JsError> {
    if matches!(value, Value::Undefined) {
        return Ok(0);
    }
    let number = engine.number_of(value)?;
    let number = if number.is_nan() {
        0.0
    } else {
        crate::math::trunc(number)
    };
    if !(0.0..=4294967295.0).contains(&number) {
        return Err(range_error("invalid index"));
    }
    Ok(number as usize)
}

/// A `slice` bound: negative counts from the end, always within `0..=len`.
pub(crate) fn bound(
    engine: &mut Engine,
    value: &Value,
    len: usize,
    default: usize,
) -> Result<usize, JsError> {
    if matches!(value, Value::Undefined) {
        return Ok(default);
    }
    let number = engine.number_of(value)?;
    if number.is_nan() {
        return Ok(0);
    }
    let number = crate::math::trunc(number);
    let number = if number < 0.0 {
        (len as f64 + number).max(0.0)
    } else {
        number.min(len as f64)
    };
    Ok(number as usize)
}

/// `value` as the element type takes it: `ToNumber` or `ToBigInt`.
pub(crate) fn element(engine: &mut Engine, kind: Kind, value: &Value) -> Result<Value, JsError> {
    if matches!(kind, Kind::I64 | Kind::U64) {
        let big = crate::bigint::to_bigint(engine, value)?;
        return Ok(Value::BigInt(Rc::new(big)));
    }
    Ok(Value::Number(engine.number_of(value)?))
}

/// Whether a resizable buffer shrank from under the view.
fn out_of_bounds(view: &Typed) -> bool {
    let total = view.data.borrow().len();
    let fixed = view.fixed.map_or(0, |len| len * view.kind.size());
    view.offset.saturating_add(fixed) > total
}

pub(crate) fn typed(engine: &Engine, this: &Value) -> Result<Typed, JsError> {
    match this {
        Value::Object(id) => match engine.heap().get(*id) {
            Some(Object::Typed(typed)) => Ok((**typed).clone()),
            _ => Err(type_error("not a typed array or DataView")),
        },
        _ => Err(type_error("not a typed array or DataView")),
    }
}

/// [`typed`] for the methods, which refuse a detached buffer.
pub(crate) fn attached_view(engine: &Engine, this: &Value) -> Result<Typed, JsError> {
    let view = live(engine, this)?;
    if view.kind == Kind::View {
        return Err(type_error("a DataView is not a typed array"));
    }
    Ok(view)
}

fn live(engine: &Engine, this: &Value) -> Result<Typed, JsError> {
    let view = typed(engine, this)?;
    attached(engine, view.buffer)?;
    if out_of_bounds(&view) {
        return Err(type_error("the view is out of bounds"));
    }
    Ok(view)
}

fn prototype(engine: &mut Engine, name: &str) -> Result<ObjId, JsError> {
    if let Value::Object(constructor) = engine.global_value(name)
        && let Value::Object(prototype) = engine.heap().get_property(constructor, "prototype")
    {
        return Ok(prototype);
    }
    Err(type_error("missing prototype"))
}

pub(crate) fn new_buffer(engine: &mut Engine, bytes: Vec<u8>) -> Result<(ObjId, Bytes), JsError> {
    let total = engine.heap().buffer_bytes.saturating_add(bytes.len());
    if bytes.len() > MAX_BUFFER || total > MAX_TOTAL {
        return Err(range_error("array buffer too large"));
    }
    engine.heap_mut().buffer_bytes = total;
    let proto = prototype(engine, "ArrayBuffer")?;
    let data = Rc::new(RefCell::new(bytes));
    let id = engine.heap_mut().alloc(Object::Buffer {
        data: data.clone(),
        proto,
    });
    Ok((id, data))
}

pub(crate) fn zeros(len: usize) -> Result<Vec<u8>, JsError> {
    if len > MAX_BUFFER {
        return Err(range_error("array buffer too large"));
    }
    Ok(alloc::vec![0; len])
}

fn alloc_view(
    engine: &mut Engine,
    kind: Kind,
    buffer: ObjId,
    data: Bytes,
    offset: usize,
    len: usize,
) -> Result<Value, JsError> {
    let name = KINDS
        .iter()
        .find(|k| k.0 == kind)
        .map_or("DataView", |k| k.1);
    let proto = prototype(engine, name)?;
    let immutable = is_immutable(engine, buffer);
    let id = engine
        .heap_mut()
        .alloc(Object::Typed(alloc::boxed::Box::new(Typed {
            data,
            kind,
            offset,
            len,
            fixed: Some(len),
            buffer,
            proto,
            immutable,
        })));
    Ok(Value::Object(id))
}

/// A new array of `kind` holding `values`.
pub(crate) fn from_values(
    engine: &mut Engine,
    kind: Kind,
    values: &[Value],
) -> Result<Value, JsError> {
    let bytes = zeros(values.len().saturating_mul(kind.size()))?;
    let (buffer, data) = new_buffer(engine, bytes)?;
    let array = alloc_view(engine, kind, buffer, data, 0, values.len())?;
    let view = typed(engine, &array)?;
    for (index, value) in values.iter().enumerate() {
        let value = element(engine, kind, value)?;
        view.set(index, &value, engine.heap())?;
    }
    Ok(array)
}

/// The buffer argument of a view: its bytes, and the window asked for.
fn window(
    engine: &mut Engine,
    buffer: ObjId,
    data: Bytes,
    kind: Kind,
    args: &[Value],
) -> Result<Value, JsError> {
    let offset = index_of(engine, &argument(args, 1))?;
    attached(engine, buffer)?;
    let total = data.borrow().len();
    let tracking =
        matches!(argument(args, 2), Value::Undefined) && max_of(engine, buffer).is_some();
    let rest = total
        .checked_sub(offset)
        .filter(|_| offset % kind.size() == 0)
        .ok_or_else(|| range_error("invalid byte offset"))?;
    let len = match argument(args, 2) {
        Value::Undefined if tracking || rest % kind.size() == 0 => rest / kind.size(),
        Value::Undefined => return Err(range_error("invalid buffer length")),
        value => index_of(engine, &value)?,
    };
    if len.checked_mul(kind.size()).is_none_or(|n| n > rest) {
        return Err(range_error("invalid length"));
    }
    let made = alloc_view(engine, kind, buffer, data, offset, len)?;
    if tracking
        && let Value::Object(id) = made
        && let Some(Object::Typed(view)) = engine.heap_mut().get_mut(id)
    {
        view.fixed = None;
    }
    Ok(made)
}

fn construct(engine: &mut Engine, kind: Kind, args: &[Value]) -> Result<Value, JsError> {
    if engine.new_target.is_none() {
        return Err(type_error("a typed array constructor needs new"));
    }
    let source = argument(args, 0);
    let Value::Object(id) = source else {
        let len = index_of(engine, &source)?;
        let bytes = zeros(len.saturating_mul(kind.size()))?;
        let (buffer, data) = new_buffer(engine, bytes)?;
        return alloc_view(engine, kind, buffer, data, 0, len);
    };
    match engine.heap().get(id) {
        Some(Object::Buffer { data, .. }) => {
            let data = data.clone();
            window(engine, id, data, kind, args)
        }
        Some(Object::Array(_) | Object::Typed(_)) => {
            let values = engine.heap().array_elements(id).unwrap_or_default();
            from_values(engine, kind, &values)
        }
        _ => {
            let values = if matches!(
                engine.heap().get_property(id, "@@iterator"),
                Value::Undefined
            ) {
                crate::stdlib::list_of(engine, &source)?
            } else {
                engine.iterate_values(&source)?
            };
            from_values(engine, kind, &values)
        }
    }
}

macro_rules! constructors {
    ($($name:ident $kind:ident),*) => {
        $(fn $name(e: &mut Engine, _: Value, a: &[Value]) -> Result<Value, JsError> {
            construct(e, Kind::$kind, a)
        })*
        pub(crate) const CONSTRUCTORS: [crate::vm::NativeFn; 12] = [$($name),*];
    };
}
// In the order of `KINDS`.
constructors!(c0 U8, c1 U8Clamped, c2 I8, c3 U16, c4 I16, c5 U32, c6 I32, c7 F16, c8 F32,
    c9 F64, c10 I64, c11 U64);

pub(crate) fn array_buffer(e: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    if e.new_target.is_none() {
        return Err(type_error("ArrayBuffer needs new"));
    }
    let len = index_of(e, &argument(args, 0))?;
    let max = match argument(args, 1) {
        Value::Object(options) => match e.read(&Value::Object(options), "maxByteLength")? {
            Value::Undefined => None,
            max => Some(index_of(e, &max)?),
        },
        _ => None,
    };
    if max.is_some_and(|max| len > max || max > MAX_BUFFER) {
        return Err(range_error("invalid maxByteLength"));
    }
    let bytes = zeros(len)?;
    let (id, _) = new_buffer(e, bytes)?;
    if let Some(max) = max {
        set_max(e, id, max);
    }
    Ok(Value::Object(id))
}

fn set_max(e: &mut Engine, buffer: ObjId, max: usize) {
    e.heap_mut()
        .set_hidden_property(buffer, "$max", Value::Number(max as f64));
}

/// The `maxByteLength` of a resizable buffer.
pub(crate) fn max_of(e: &Engine, buffer: ObjId) -> Option<usize> {
    match e.heap().get_property(buffer, "$max") {
        Value::Number(max) => Some(max as usize),
        _ => None,
    }
}

pub(crate) fn is_shared(e: &Engine, buffer: ObjId) -> bool {
    e.heap().get_property(buffer, "$shared") != Value::Undefined
}

pub(crate) fn is_immutable(e: &Engine, buffer: ObjId) -> bool {
    e.heap().get_property(buffer, "$immutable") != Value::Undefined
}

fn detached(e: &Engine, buffer: ObjId) -> bool {
    e.heap().get_property(buffer, "$detached") != Value::Undefined
}

fn attached(e: &Engine, buffer: ObjId) -> Result<(), JsError> {
    if detached(e, buffer) {
        return Err(type_error("the ArrayBuffer is detached"));
    }
    Ok(())
}

fn buffer_of(e: &Engine, this: &Value) -> Result<(ObjId, Bytes), JsError> {
    if let Value::Object(id) = this
        && let Some(Object::Buffer { data, .. }) = e.heap().get(*id)
        && !is_shared(e, *id)
    {
        return Ok((*id, data.clone()));
    }
    Err(type_error("not an ArrayBuffer"))
}

/// Gives the views of `buffer` the length its new size leaves them.
// shortcut: walks the whole heap, as resizing and detaching are rare.
pub(crate) fn refit(e: &mut Engine, buffer: ObjId) {
    for slot in e.heap_mut().objects.iter_mut() {
        if let Some(Object::Typed(view)) = slot
            && view.buffer == buffer
        {
            let total = view.data.borrow().len();
            let size = view.kind.size();
            view.len = match (total.checked_sub(view.offset), view.fixed) {
                (Some(rest), Some(len)) if len * size <= rest => len,
                (Some(rest), None) => rest / size,
                _ => 0,
            };
        }
    }
}

pub(crate) fn resize(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let (id, data) = buffer_of(e, &this)?;
    if is_immutable(e, id) {
        return Err(type_error("cannot resize an immutable ArrayBuffer"));
    }
    let max = max_of(e, id).ok_or_else(|| type_error("the ArrayBuffer is not resizable"))?;
    let len = index_of(e, &argument(args, 0))?;
    attached(e, id)?;
    if len > max {
        return Err(range_error("larger than maxByteLength"));
    }
    let old = data.borrow().len();
    let total = e
        .heap()
        .buffer_bytes
        .saturating_add(len.saturating_sub(old));
    if total > MAX_TOTAL {
        return Err(range_error("array buffer too large"));
    }
    e.heap_mut().buffer_bytes = total;
    data.borrow_mut().resize(len, 0);
    refit(e, id);
    Ok(Value::Undefined)
}

/// `transfer`, and with `FIXED` `transferToFixedLength`.
pub(crate) fn transfer<const FIXED: bool>(
    e: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (id, data) = buffer_of(e, &this)?;
    let len = match argument(args, 0) {
        Value::Undefined => data.borrow().len(),
        value => index_of(e, &value)?,
    };
    attached(e, id)?;
    if is_immutable(e, id) {
        return Err(type_error("cannot transfer an immutable ArrayBuffer"));
    }
    let max = max_of(e, id).filter(|_| !FIXED);
    if max.is_some_and(|max| len > max) {
        return Err(range_error("larger than maxByteLength"));
    }
    if e.heap().get_property(id, "$wasm") != Value::Undefined {
        return Err(type_error("cannot transfer a WebAssembly memory"));
    }
    let mut bytes = zeros(len)?;
    let kept = len.min(data.borrow().len());
    bytes[..kept].copy_from_slice(&data.borrow()[..kept]);
    let (made, _) = new_buffer(e, bytes)?;
    if let Some(max) = max {
        set_max(e, made, max);
    }
    *data.borrow_mut() = Vec::new();
    e.heap_mut()
        .set_hidden_property(id, "$detached", Value::Bool(true));
    refit(e, id);
    Ok(Value::Object(made))
}

pub(crate) fn transfer_immutable(
    e: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (id, data) = buffer_of(e, &this)?;
    let len = match argument(args, 0) {
        Value::Undefined => data.borrow().len(),
        value => index_of(e, &value)?,
    };
    attached(e, id)?;
    if is_immutable(e, id) {
        return Err(type_error("cannot transfer an immutable ArrayBuffer"));
    }
    if e.heap().get_property(id, "$wasm") != Value::Undefined {
        return Err(type_error("cannot transfer a WebAssembly memory"));
    }
    let mut bytes = zeros(len)?;
    let kept = len.min(data.borrow().len());
    bytes[..kept].copy_from_slice(&data.borrow()[..kept]);
    let (made, _) = new_buffer(e, bytes)?;
    e.heap_mut()
        .set_hidden_property(made, "$immutable", Value::Bool(true));
    *data.borrow_mut() = Vec::new();
    e.heap_mut()
        .set_hidden_property(id, "$detached", Value::Bool(true));
    refit(e, id);
    Ok(Value::Object(made))
}

pub(crate) fn byte_length(e: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let (id, data) = buffer_of(e, &this)?;
    let len = if detached(e, id) {
        0
    } else {
        data.borrow().len()
    };
    Ok(Value::Number(len as f64))
}

pub(crate) fn immutable(e: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let (id, _) = buffer_of(e, &this)?;
    Ok(Value::Bool(is_immutable(e, id)))
}

pub(crate) fn is_detached(e: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let (id, _) = buffer_of(e, &this)?;
    Ok(Value::Bool(detached(e, id)))
}

pub(crate) fn resizable(e: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let (id, _) = buffer_of(e, &this)?;
    Ok(Value::Bool(max_of(e, id).is_some()))
}

pub(crate) fn max_byte_length(e: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let (id, data) = buffer_of(e, &this)?;
    let max = max_of(e, id).unwrap_or_else(|| data.borrow().len());
    let max = if detached(e, id) { 0 } else { max };
    Ok(Value::Number(max as f64))
}

pub(crate) fn is_view(e: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Bool(typed(e, &argument(args, 0)).is_ok()))
}

pub(crate) fn buffer_slice(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let (id, data) = buffer_of(e, &this)?;
    attached(e, id)?;
    let len = data.borrow().len();
    let start = bound(e, &argument(args, 0), len, 0)?;
    let end = bound(e, &argument(args, 1), len, len)?;
    let new_len = end.saturating_sub(start);

    // SpeciesConstructor(this, %ArrayBuffer%)
    let constructor = e.read(&this, "constructor")?;
    let chosen = match constructor {
        Value::Undefined => None,
        _ if e.is_object(&constructor) => match e.read(&constructor, "@@species")? {
            Value::Undefined | Value::Null => None,
            species => Some(species),
        },
        _ => return Err(type_error("constructor is not an object")),
    };
    let built_in = e.global_value("ArrayBuffer");
    if let Some(species) = chosen.filter(|s| s != &built_in) {
        let made = match e.construct(species, alloc::vec![Value::Number(new_len as f64)]) {
            Ok(v) => v,
            Err(unwind) => return Err(e.js_error(unwind)),
        };
        let (new_id, new_data) = buffer_of(e, &made)?;
        if is_immutable(e, new_id) {
            return Err(type_error("species returned an immutable ArrayBuffer"));
        }
        attached(e, new_id)?;
        if new_id == id {
            return Err(type_error("species returned the same ArrayBuffer"));
        }
        if new_data.borrow().len() < new_len {
            return Err(type_error("species returned a smaller ArrayBuffer"));
        }
        attached(e, id)?;
        let actual_end = (start + new_len).min(data.borrow().len());
        let count = actual_end.saturating_sub(start);
        if count > 0 {
            let src = data.borrow()[start..start + count].to_vec();
            new_data.borrow_mut()[..count].copy_from_slice(&src);
        }
        return Ok(made);
    }

    attached(e, id)?;
    let actual_end = (start + new_len).min(data.borrow().len());
    let mut copy = zeros(new_len)?;
    let count = actual_end.saturating_sub(start);
    if count > 0 {
        copy[..count].copy_from_slice(&data.borrow()[start..start + count]);
    }
    new_buffer(e, copy).map(|(id, _)| Value::Object(id))
}

pub(crate) fn slice_immutable(
    e: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (id, data) = buffer_of(e, &this)?;
    attached(e, id)?;
    let len = data.borrow().len();
    let start = bound(e, &argument(args, 0), len, 0)?;
    let end = bound(e, &argument(args, 1), len, len)?;
    attached(e, id)?;
    let end = end.min(data.borrow().len());
    let copy = data.borrow()[start.min(end)..end].to_vec();
    let (made, _) = new_buffer(e, copy)?;
    e.heap_mut()
        .set_hidden_property(made, "$immutable", Value::Bool(true));
    Ok(Value::Object(made))
}

pub(crate) fn data_view(e: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    if e.new_target.is_none() {
        return Err(type_error("DataView needs new"));
    }
    let Value::Object(id) = argument(args, 0) else {
        return Err(type_error("DataView needs an ArrayBuffer"));
    };
    let Some(Object::Buffer { data, .. }) = e.heap().get(id) else {
        return Err(type_error("DataView needs an ArrayBuffer"));
    };
    let data = data.clone();
    window(e, id, data, Kind::View, args)
}

/// The `DataView` receiver and the byte asked for, before anything else runs.
fn view_at(e: &mut Engine, this: &Value, offset: &Value) -> Result<(Typed, usize), JsError> {
    let view = typed(e, this)?;
    if view.kind != Kind::View {
        return Err(type_error("not a DataView"));
    }
    let at = index_of(e, offset)?;
    Ok((view, at))
}

/// The bytes an access of `size` covers, if all inside the view.
fn view_range(
    e: &Engine,
    this: &Value,
    at: usize,
    size: usize,
) -> Result<core::ops::Range<usize>, JsError> {
    // Read again: the conversions may have resized the buffer.
    let view = live(e, this)?;
    if at.checked_add(size).is_none_or(|end| end > view.len) {
        return Err(range_error("offset is outside the DataView"));
    }
    Ok(view.offset + at..view.offset + at + size)
}

fn view_get(e: &mut Engine, this: Value, args: &[Value], kind: Kind) -> Result<Value, JsError> {
    let (view, at) = view_at(e, &this, &argument(args, 0))?;
    let range = view_range(e, &this, at, kind.size())?;
    let mut raw = [0; 8];
    raw[..kind.size()].copy_from_slice(&view.data.borrow()[range]);
    if !argument(args, 1).truthy() {
        raw[..kind.size()].reverse();
    }
    Ok(kind.decode(raw))
}

fn view_set(e: &mut Engine, this: Value, args: &[Value], kind: Kind) -> Result<Value, JsError> {
    let view = typed(e, &this)?;
    if view.kind != Kind::View {
        return Err(type_error("not a DataView"));
    }
    if view.immutable {
        return Err(type_error("ArrayBuffer is immutable"));
    }
    let at = index_of(e, &argument(args, 0))?;
    let value = element(e, kind, &argument(args, 1))?;
    let range = view_range(e, &this, at, kind.size())?;
    let mut raw = kind.encode(&value, e.heap())?;
    if !argument(args, 2).truthy() {
        raw[..kind.size()].reverse();
    }
    view.data.borrow_mut()[range].copy_from_slice(&raw[..kind.size()]);
    Ok(Value::Undefined)
}

macro_rules! accessors {
    ($($get:ident $set:ident $kind:ident),*) => {
        $(
            fn $get(e: &mut Engine, t: Value, a: &[Value]) -> Result<Value, JsError> {
                view_get(e, t, a, Kind::$kind)
            }
            fn $set(e: &mut Engine, t: Value, a: &[Value]) -> Result<Value, JsError> {
                view_set(e, t, a, Kind::$kind)
            }
        )*
        /// Getter and setter per element type, named after `KINDS`.
        pub(crate) const ACCESSORS: [(Kind, crate::vm::NativeFn, crate::vm::NativeFn); 11] =
            [$((Kind::$kind, $get, $set)),*];
    };
}
accessors!(g0 s0 U8, g2 s2 I8, g3 s3 U16, g4 s4 I16, g5 s5 U32, g6 s6 I32, g7 s7 F32,
    g8 s8 F64, g9 s9 I64, g10 s10 U64, g11 s11 F16);

/// `set(array, offset)`.
fn set(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let target = typed(e, &this)?;
    if target.kind == Kind::View {
        return Err(type_error("not a typed array"));
    }
    let offset = index_of(e, &argument(args, 1))?;
    let target = attached_view(e, &this)?;
    let source = argument(args, 0);
    let fits = |count: usize| {
        offset
            .checked_add(count)
            .is_some_and(|end| end <= target.len)
    };
    if let Ok(from) = typed(e, &source)
        && from.kind != Kind::View
    {
        // Read first: source and target may share bytes.
        let values = attached_view(e, &source)?.values();
        if !fits(values.len()) {
            return Err(range_error("source does not fit"));
        }
        for (index, value) in values.iter().enumerate() {
            let value = element(e, target.kind, value)?;
            attached_view(e, &this)?.set(offset + index, &value, e.heap())?;
        }
        return Ok(Value::Undefined);
    }
    if matches!(source, Value::Undefined | Value::Null) {
        return Err(type_error("cannot convert to object"));
    }
    let count = crate::array::length_of(e, &source)?;
    if !fits(count) {
        return Err(range_error("source does not fit"));
    }
    // Each one is read, converted and written before the next.
    for index in 0..count {
        let value = e.read(&source, &alloc::format!("{index}"))?;
        let value = element(e, target.kind, &value)?;
        if let Ok(view) = attached_view(e, &this) {
            view.set(offset + index, &value, e.heap())?;
        }
    }
    Ok(Value::Undefined)
}

fn copy_within(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let view = attached_view(e, &this)?;
    if view.immutable {
        return Err(type_error("ArrayBuffer is immutable"));
    }
    let len = view.len;
    let target = bound(e, &argument(args, 0), len, 0)?;
    let start = bound(e, &argument(args, 1), len, 0)?;
    let end = bound(e, &argument(args, 2), len, len)?;
    let mut count = end.saturating_sub(start).min(len - target);
    if count > 0 {
        // The arguments may have shrunk the buffer under us.
        let view = attached_view(e, &this)?;
        count = count.min(view.len.saturating_sub(start.max(target)));
        let size = view.kind.size();
        let from = view.offset + start * size;
        let to = view.offset + target * size;
        view.data
            .borrow_mut()
            .copy_within(from..from + count * size, to);
    }
    Ok(this)
}

fn subarray(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let view = typed(e, &this)?;
    let start = bound(e, &argument(args, 0), view.len, 0)?;
    let end = bound(e, &argument(args, 1), view.len, view.len)?;
    let offset = view.offset + start * view.kind.size();
    let len = end.saturating_sub(start);
    if let Some(species) = species(e, &this)? {
        let args = alloc::vec![
            Value::Object(view.buffer),
            Value::Number(offset as f64),
            Value::Number(len as f64),
        ];
        return construct_species(e, species, args, 0);
    }
    alloc_view(e, view.kind, view.buffer, view.data, offset, len)
}

/// The constructor the page asked for, when it is not the built-in one.
fn species(e: &mut Engine, this: &Value) -> Result<Option<Value>, JsError> {
    let kind = typed(e, this)?.kind;
    let constructor = e.read(this, "constructor")?;
    let chosen = match constructor {
        Value::Undefined => return Ok(None),
        _ if e.is_object(&constructor) => e.read(&constructor, "@@species")?,
        _ => return Err(type_error("constructor is not an object")),
    };
    let own = KINDS.iter().find(|known| known.0 == kind);
    let built_in = own.map(|known| e.global_value(known.1));
    Ok(match chosen {
        Value::Undefined | Value::Null => None,
        chosen if Some(&chosen) == built_in.as_ref() => None,
        chosen => Some(chosen),
    })
}

fn construct_species(
    e: &mut Engine,
    species: Value,
    args: Vec<Value>,
    least: usize,
) -> Result<Value, JsError> {
    let made = match e.construct(species, args) {
        Ok(made) => made,
        Err(unwind) => return Err(e.js_error(unwind)),
    };
    if attached_view(e, &made)?.len < least {
        return Err(type_error("the new typed array is too short"));
    }
    Ok(made)
}

/// The result of `slice`, `map` and `filter`.
fn species_from(e: &mut Engine, this: &Value, values: &[Value]) -> Result<Value, JsError> {
    let Some(species) = species(e, this)? else {
        return from_values(e, typed(e, this)?.kind, values);
    };
    let length = alloc::vec![Value::Number(values.len() as f64)];
    let made = construct_species(e, species, length, values.len())?;
    let view = typed(e, &made)?;
    for (index, value) in values.iter().enumerate() {
        view.set(index, value, e.heap())?;
    }
    Ok(made)
}

fn slice(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let view = attached_view(e, &this)?;
    let start = bound(e, &argument(args, 0), view.len, 0)?;
    let end = bound(e, &argument(args, 1), view.len, view.len)?;
    let Some(species) = species(e, &this)? else {
        let values: Vec<Value> = (start..end).filter_map(|i| view.get(i)).collect();
        return from_values(e, view.kind, &values);
    };
    let count = end.saturating_sub(start);
    let length = alloc::vec![Value::Number(count as f64)];
    let made = construct_species(e, species, length, count)?;
    if count > 0 {
        // The constructor ran page code: the source is looked at again.
        let view = attached_view(e, &this)?;
        let into = typed(e, &made)?;
        for (at, index) in (start..end.min(view.len)).enumerate() {
            if let Some(value) = view.get(index) {
                into.set(at, &value, e.heap())?;
            }
        }
    }
    Ok(made)
}

fn fill(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let view = attached_view(e, &this)?;
    if view.immutable {
        return Err(type_error("ArrayBuffer is immutable"));
    }
    let start = bound(e, &argument(args, 1), view.len, 0)?;
    let end = bound(e, &argument(args, 2), view.len, view.len)?;
    let value = argument(args, 0);
    let value = element(e, view.kind, &value)?;
    let view = attached_view(e, &this)?;
    for index in start..end.min(view.len) {
        view.set(index, &value, e.heap())?;
    }
    Ok(this)
}

fn reverse(e: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let view = attached_view(e, &this)?;
    if view.immutable {
        return Err(type_error("ArrayBuffer is immutable"));
    }
    for (index, value) in view.values().iter().rev().enumerate() {
        view.set(index, value, e.heap())?;
    }
    Ok(this)
}

fn sort(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let view = attached_view(e, &this)?;
    if view.immutable {
        return Err(type_error("ArrayBuffer is immutable"));
    }
    let mut values = view.values();
    let compare = argument(args, 0);
    if compare != Value::Undefined && !crate::stdlib::is_callable(e, &compare) {
        return Err(type_error("the comparator must be a function"));
    }
    if matches!(compare, Value::Object(_)) {
        // shortcut: insertion sort, so that the callback may fail; quadratic.
        for i in 1..values.len() {
            let mut j = i;
            while j > 0 {
                let pair = alloc::vec![values[j - 1].clone(), values[j].clone()];
                let order = e.call_function(compare.clone(), Value::Undefined, pair)?;
                if order.to_number(e.heap())? <= 0.0 || order.to_number(e.heap())?.is_nan() {
                    break;
                }
                values.swap(j - 1, j);
                j -= 1;
            }
        }
    } else {
        values.sort_by(|a, b| match (a, b) {
            (Value::BigInt(a), Value::BigInt(b)) => a.cmp(b),
            (Value::Number(a), Value::Number(b)) => a.total_cmp(b),
            _ => core::cmp::Ordering::Equal,
        });
    }
    for (index, value) in values.iter().enumerate() {
        view.set(index, value, e.heap())?;
    }
    Ok(this)
}

fn map(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let view = attached_view(e, &this)?;
    let callback = crate::stdlib::callback(e, args, 0)?;
    let mut out = Vec::new();
    for index in 0..view.len {
        let value = current(e, &this, index)?;
        let call = alloc::vec![value, Value::Number(index as f64), this.clone()];
        out.push(e.call_function(callback.clone(), argument(args, 1), call)?);
    }
    species_from(e, &this, &out)
}

/// An element as it is now: a callback may write, resize or detach.
fn current(e: &Engine, this: &Value, index: usize) -> Result<Value, JsError> {
    let view = typed(e, this)?;
    let value = (!out_of_bounds(&view)).then(|| view.get(index)).flatten();
    Ok(value.unwrap_or(Value::Undefined))
}

fn filter(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let view = attached_view(e, &this)?;
    let callback = crate::stdlib::callback(e, args, 0)?;
    let mut out = Vec::new();
    for index in 0..view.len {
        let value = current(e, &this, index)?;
        let call = alloc::vec![value.clone(), Value::Number(index as f64), this.clone()];
        if e.call_function(callback.clone(), argument(args, 1), call)?
            .truthy()
        {
            out.push(value);
        }
    }
    species_from(e, &this, &out)
}

/// The getter behind `Object.prototype.toString.call(new Uint8Array())`.
pub(crate) fn kind_name(e: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let kind = typed(e, &this).map(|view| view.kind);
    let known = KINDS.iter().find(|known| kind == Ok(known.0));
    Ok(known.map_or(Value::Undefined, |known| Value::str(known.1)))
}

pub(crate) const FIELDS: [&str; 4] = ["length", "byteLength", "byteOffset", "buffer"];

/// The getters of `%TypedArray%.prototype` and, with `VIEW`, of `DataView`'s.
pub(crate) fn field<const F: usize, const VIEW: bool>(
    e: &mut Engine,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let view = typed(e, &this)?;
    if (view.kind == Kind::View) != VIEW {
        return Err(type_error("not a view of the right kind"));
    }
    if F == 3 {
        return Ok(Value::Object(view.buffer));
    }
    Ok(Value::Number(view.measure()[F] as f64))
}

/// `[[DefineOwnProperty]]` for a key that reads as a number: it names an
/// element or nothing. `None` for every other key and object.
pub(crate) fn define_element(
    e: &mut Engine,
    id: ObjId,
    key: &str,
    allowed: bool,
    value: Option<&Value>,
) -> Result<Option<bool>, JsError> {
    let Some(Object::Typed(view)) = e.heap().get(id) else {
        return Ok(None);
    };
    let kind = view.kind;
    if kind == Kind::View || !canonical(e, key)? {
        return Ok(None);
    }
    let target = Value::Object(id);
    let inside = |e: &Engine| {
        let view = attached_view(e, &target).ok()?;
        let index = crate::value::array_index(key).filter(|index| *index < view.len)?;
        Some((view, index))
    };
    if inside(e).is_none() || !allowed {
        return Ok(Some(false));
    }
    if let Some(value) = value {
        let value = element(e, kind, value)?;
        // The conversion ran page code: look again.
        if let Some((view, index)) = inside(e) {
            view.set(index, &value, e.heap())?;
        }
    }
    Ok(Some(true))
}

/// `[[HasProperty]]` for a key that reads as a number: the prototypes are not
/// asked. `None` for every other key and object.
/// `[[Get]]` for a canonical numeric index on a typed array; `None` for ordinary lookup.
pub(crate) fn get_element(e: &Engine, id: ObjId, key: &str) -> Result<Option<Value>, JsError> {
    let Some(Object::Typed(view)) = e.heap().get(id) else {
        return Ok(None);
    };
    if view.kind == Kind::View || !canonical(e, key)? {
        return Ok(None);
    }
    let value = attached_view(e, &Value::Object(id))
        .ok()
        .and_then(|view| crate::value::array_index(key).and_then(|i| view.get(i)))
        .unwrap_or(Value::Undefined);
    Ok(Some(value))
}

pub(crate) fn has_element(e: &Engine, id: ObjId, key: &str) -> Result<Option<bool>, JsError> {
    let Some(Object::Typed(view)) = e.heap().get(id) else {
        return Ok(None);
    };
    if view.kind == Kind::View || !canonical(e, key)? {
        return Ok(None);
    }
    Ok(Some(attached_view(e, &Value::Object(id)).is_ok_and(
        |view| crate::value::array_index(key).is_some_and(|i| i < view.len),
    )))
}

/// Whether `key` is a number as written: the keys a typed array keeps to itself.
fn canonical(e: &Engine, key: &str) -> Result<bool, JsError> {
    if !matches!(
        key.as_bytes().first(),
        Some(b'0'..=b'9' | b'-' | b'I' | b'N')
    ) {
        return Ok(false);
    }
    let number = Value::str(key).to_number(e.heap())?;
    Ok(key == "-0" || Value::Number(number).to_js_string(e.heap()) == key)
}

/// [[Set]] on or through a typed array; `None` for the ordinary way.
pub(crate) fn set_element(
    e: &mut Engine,
    id: ObjId,
    key: &str,
    value: &Value,
    receiver: &Value,
) -> Result<Option<bool>, JsError> {
    if !matches!(
        key.as_bytes().first(),
        Some(b'0'..=b'9' | b'-' | b'I' | b'N')
    ) {
        return Ok(None);
    }
    // Most objects have no typed array in their chain: that is looked at first.
    let found = e
        .heap()
        .chain(id)
        .find_map(|owner| match e.heap().get(owner) {
            Some(Object::Typed(view)) if view.kind != Kind::View => Some((owner, view.kind)),
            _ => None,
        });
    let Some((owner, kind)) = found else {
        return Ok(None);
    };
    if crate::value::array_index(key).is_none() && !canonical(e, key)? {
        return Ok(None);
    }
    // An object before the typed array may have the key for itself.
    let shadowed = e.heap().find(id, key).is_some_and(|(at, _)| at != owner);
    if shadowed {
        return Ok(None);
    }
    let index = crate::value::array_index(key);
    let inside = |e: &Engine| {
        let view = attached_view(e, &Value::Object(owner)).ok()?;
        let index = index.filter(|index| *index < view.len)?;
        Some((view, index))
    };
    if *receiver == Value::Object(owner) {
        let value = element(e, kind, value)?;
        // The conversion ran page code: look again.
        if let Some((view, index)) = inside(e) {
            view.set(index, &value, e.heap())?;
        }
        return Ok(Some(true));
    }
    if inside(e).is_none() {
        return Ok(Some(true));
    }
    match receiver {
        Value::Object(own) => define_element(e, *own, key, true, Some(value)),
        _ => Ok(None),
    }
}

/// A fresh array of the same kind with the same elements.
fn duplicate(e: &mut Engine, view: &Typed) -> Result<Value, JsError> {
    let size = view.kind.size();
    let bytes = view.data.borrow()[view.offset..view.offset + view.len * size].to_vec();
    let (buffer, data) = new_buffer(e, bytes)?;
    alloc_view(e, view.kind, buffer, data, 0, view.len)
}

fn to_reversed(e: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let view = attached_view(e, &this)?;
    let made = duplicate(e, &view)?;
    reverse(e, made, &[])
}

fn to_sorted(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let compare = argument(args, 0);
    if compare != Value::Undefined && !crate::stdlib::is_callable(e, &compare) {
        return Err(type_error("the comparator must be a function"));
    }
    let view = attached_view(e, &this)?;
    let made = duplicate(e, &view)?;
    sort(e, made, args)
}

fn with(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let view = attached_view(e, &this)?;
    let relative = e.number_of(&argument(args, 0))?;
    let relative = if relative.is_nan() {
        0.0
    } else {
        crate::math::trunc(relative)
    };
    let index = if relative < 0.0 {
        relative + view.len as f64
    } else {
        relative
    };
    let value = element(e, view.kind, &argument(args, 1))?;
    // The conversions ran page code: look at the array again.
    let now = attached_view(e, &this).map(|view| view.len).unwrap_or(0);
    if !(index >= 0.0 && index < now.min(view.len) as f64) {
        return Err(range_error("index is out of range"));
    }
    let view = attached_view(e, &this)?;
    let made = duplicate(e, &view)?;
    attached_view(e, &made)?.set(index as usize, &value, e.heap())?;
    Ok(made)
}

pub(crate) const METHODS: [(&str, crate::vm::NativeFn); 12] = [
    ("toReversed", to_reversed),
    ("toSorted", to_sorted),
    ("with", with),
    ("set", set),
    ("copyWithin", copy_within),
    ("subarray", subarray),
    ("slice", slice),
    ("fill", fill),
    ("reverse", reverse),
    ("sort", sort),
    ("map", map),
    ("filter", filter),
];

/// The array method `SHARED[M]`, on typed arrays only.
fn shared<const M: usize>(e: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if attached_view(e, &this)?.kind == Kind::View {
        return Err(type_error("not a typed array"));
    }
    // The original, kept apart because a page may replace the one in `Array`.
    // Called directly, so that what a callback throws passes through untouched.
    let kept = alloc::format!("$!{}", SHARED[M]);
    if let Value::Object(id) = e
        .heap()
        .get_property(crate::value::Proto::Array.id(), &kept)
        && let Some(Object::Native { function, .. }) = e.heap().get(id)
    {
        let function = *function;
        // Its first `length_of` answers with the length the array really has.
        if let Value::Object(own) = this {
            e.typed_this = Some(own);
        }
        return function(e, this, args);
    }
    Err(type_error("missing array method"))
}

macro_rules! shared {
    ($($index:literal)*) => { [$(shared::<$index>),*] };
}

pub(crate) const CHECKED: [crate::vm::NativeFn; 19] =
    shared!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18);

/// The array methods that only read, which typed arrays share.
pub(crate) const SHARED: [&str; 19] = [
    "join",
    "indexOf",
    "lastIndexOf",
    "includes",
    "forEach",
    "reduce",
    "reduceRight",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "toLocaleString",
    "some",
    "every",
    "at",
    "keys",
    "values",
    "entries",
    "toString",
];

/// Display form: the elements joined, like an array.
pub(crate) fn to_text(view: &Typed, heap: &crate::value::Heap) -> String {
    let parts: Vec<String> = view.values().iter().map(|v| v.to_js_string(heap)).collect();
    parts.join(&','.to_string())
}
