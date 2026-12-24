//! BigInt: an `i128` while it fits, limbs beyond that.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::bytecode::Op;
use crate::value::Value;
use crate::{Engine, JsError};

/// 2^20 bits, about 315,000 decimal digits.
const MAX_LIMBS: usize = 1 << 15;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Big {
    Small(i128),
    /// Sign and magnitude, least significant limb first. Never a value that
    /// `Small` can hold, so equal numbers are equal values.
    Large(bool, Vec<u32>),
}

impl From<i128> for Big {
    fn from(number: i128) -> Self {
        Big::Small(number)
    }
}

impl Ord for Big {
    fn cmp(&self, other: &Self) -> Ordering {
        let magnitudes = match (self, other) {
            (Big::Small(a), Big::Small(b)) => return a.cmp(b),
            _ if self.is_negative() != other.is_negative() => {
                return other.is_negative().cmp(&self.is_negative());
            }
            (Big::Small(_), _) => Ordering::Less,
            (_, Big::Small(_)) => Ordering::Greater,
            (Big::Large(_, a), Big::Large(_, b)) => compare(a, b),
        };
        if self.is_negative() {
            magnitudes.reverse()
        } else {
            magnitudes
        }
    }
}

impl PartialOrd for Big {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Big {
    pub fn is_zero(&self) -> bool {
        *self == Big::Small(0)
    }

    fn is_negative(&self) -> bool {
        match self {
            Big::Small(number) => *number < 0,
            Big::Large(negative, _) => *negative,
        }
    }

    fn from_parts(negative: bool, mut limbs: Vec<u32>) -> Self {
        trim(&mut limbs);
        if limbs.len() <= 4 {
            let magnitude = limbs
                .iter()
                .rev()
                .fold(0u128, |sum, limb| sum << 32 | u128::from(*limb));
            if !negative && magnitude <= i128::MAX as u128 {
                return Big::Small(magnitude as i128);
            }
            if negative && magnitude <= i128::MIN.unsigned_abs() {
                return Big::Small((magnitude as i128).wrapping_neg());
            }
        }
        Big::Large(negative, limbs)
    }

    fn magnitude(&self) -> Vec<u32> {
        match self {
            Big::Small(number) => {
                let mut rest = number.unsigned_abs();
                let mut limbs = Vec::new();
                while rest != 0 {
                    limbs.push(rest as u32);
                    rest >>= 32;
                }
                limbs
            }
            Big::Large(_, limbs) => limbs.clone(),
        }
    }

    /// The low `len` limbs in two's complement.
    fn wrapped(&self, len: usize) -> Vec<u32> {
        let mut limbs = self.magnitude();
        limbs.resize(len, 0);
        if self.is_negative() {
            negate(&mut limbs);
        }
        limbs
    }

    /// Two's complement limbs back to a number.
    fn from_wrapped(mut limbs: Vec<u32>) -> Self {
        let negative = limbs.last().is_some_and(|top| top >> 31 != 0);
        if negative {
            negate(&mut limbs);
        }
        Big::from_parts(negative, limbs)
    }

    /// Modulo 2^64, as `BigInt64Array` stores.
    pub fn low_u64(&self) -> u64 {
        match self {
            Big::Small(number) => *number as u64,
            Big::Large(..) => {
                let limbs = self.wrapped(2);
                u64::from(limbs[1]) << 32 | u64::from(limbs[0])
            }
        }
    }

    /// The nearest number, ties to even.
    pub fn to_f64(&self) -> f64 {
        let (negative, limbs) = match self {
            Big::Small(number) => return *number as f64,
            Big::Large(negative, limbs) => (*negative, limbs),
        };
        let size = bit_length(limbs);
        let shift = size - 64;
        let top = shift_right(limbs, shift);
        let mut head = u64::from(top[1]) << 32 | u64::from(top[0]);
        // The dropped bits only matter for whether any is set.
        if shift_left(&top, shift) != *limbs {
            head |= 1;
        }
        let number = if size > 1024 {
            f64::INFINITY
        } else {
            crate::math::scale(head as f64, shift as i32)
        };
        if negative { -number } else { number }
    }

    /// `None` unless `number` is an integer.
    fn from_f64(number: f64) -> Option<Self> {
        if !number.is_finite() || crate::math::trunc(number) != number {
            return None;
        }
        if crate::math::abs(number) < 1e38 {
            return Some(Big::Small(number as i128));
        }
        let bits = number.to_bits();
        let mantissa = bits & ((1 << 52) - 1) | 1 << 52;
        let exponent = (bits >> 52 & 0x7ff) as usize - 1075;
        let limbs = [mantissa as u32, (mantissa >> 32) as u32];
        Some(Big::from_parts(number < 0.0, shift_left(&limbs, exponent)))
    }
}

pub fn value(number: impl Into<Big>) -> Value {
    Value::BigInt(Rc::new(number.into()))
}

fn range_error(message: &str) -> JsError {
    JsError::new(format!("RangeError: {message}"), 0, 0)
}

fn too_large() -> JsError {
    range_error("Maximum BigInt size exceeded")
}

fn syntax_error(text: &str) -> JsError {
    JsError::new(
        format!("SyntaxError: Cannot convert {text} to a BigInt"),
        0,
        0,
    )
}

// ------------------------------------------------- magnitudes, low limb first

fn trim(limbs: &mut Vec<u32>) {
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
}

fn compare(a: &[u32], b: &[u32]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn bit_length(limbs: &[u32]) -> usize {
    limbs
        .last()
        .map_or(0, |top| limbs.len() * 32 - top.leading_zeros() as usize)
}

/// Two's complement negation.
fn negate(limbs: &mut [u32]) {
    let mut carry = true;
    for limb in limbs {
        let (sum, overflow) = (!*limb).overflowing_add(u32::from(carry));
        *limb = sum;
        carry = overflow;
    }
}

fn add(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (long, short) = if a.len() < b.len() { (b, a) } else { (a, b) };
    let mut out = Vec::with_capacity(long.len() + 1);
    let mut carry = 0u64;
    for (index, limb) in long.iter().enumerate() {
        carry += u64::from(*limb) + u64::from(short.get(index).copied().unwrap_or(0));
        out.push(carry as u32);
        carry >>= 32;
    }
    out.push(carry as u32);
    trim(&mut out);
    out
}

/// `a - b`, for `a >= b`.
fn subtract(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut borrow = 0i64;
    let mut out: Vec<u32> = a
        .iter()
        .enumerate()
        .map(|(index, limb)| {
            borrow += i64::from(*limb) - i64::from(b.get(index).copied().unwrap_or(0));
            let limb = borrow as u32;
            borrow >>= 32;
            limb
        })
        .collect();
    trim(&mut out);
    out
}

fn multiply(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = vec![0u32; a.len() + b.len()];
    for (offset, x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (index, y) in b.iter().enumerate() {
            carry += u64::from(*x) * u64::from(*y) + u64::from(out[offset + index]);
            out[offset + index] = carry as u32;
            carry >>= 32;
        }
        out[offset + b.len()] = carry as u32;
    }
    trim(&mut out);
    out
}

/// Divides in place by one limb and returns the remainder.
fn divide_small(limbs: &mut Vec<u32>, divisor: u32) -> u32 {
    let mut rest = 0u64;
    for limb in limbs.iter_mut().rev() {
        let part = rest << 32 | u64::from(*limb);
        *limb = (part / u64::from(divisor)) as u32;
        rest = part % u64::from(divisor);
    }
    trim(limbs);
    rest as u32
}

/// Quotient and remainder (Knuth, volume 2, algorithm D); `b` is not zero.
fn divide(a: &[u32], b: &[u32]) -> (Vec<u32>, Vec<u32>) {
    if compare(a, b) == Ordering::Less {
        return (Vec::new(), a.to_vec());
    }
    if let [divisor] = b {
        let mut quotient = a.to_vec();
        let mut rest = vec![divide_small(&mut quotient, *divisor)];
        trim(&mut rest);
        return (quotient, rest);
    }
    // With the divisor's top bit set, two limbs guess a digit at most 2 high.
    let shift = b[b.len() - 1].leading_zeros() as usize;
    let b = shift_left(b, shift);
    let mut a = shift_left(a, shift);
    a.resize(a.len() + 1, 0);
    let n = b.len();
    let mut quotient = vec![0u32; a.len() - n];
    let (top, second) = (u64::from(b[n - 1]), u64::from(b[n - 2]));
    for j in (0..quotient.len()).rev() {
        let head = u64::from(a[j + n]) << 32 | u64::from(a[j + n - 1]);
        let mut digit = head / top;
        let mut rest = head % top;
        while digit >> 32 != 0 || digit * second > (rest << 32 | u64::from(a[j + n - 2])) {
            digit -= 1;
            rest += top;
            if rest >> 32 != 0 {
                break;
            }
        }
        let (mut borrow, mut carry) = (0i64, 0u64);
        for index in 0..=n {
            carry += digit * u64::from(b.get(index).copied().unwrap_or(0));
            borrow += i64::from(a[j + index]) - i64::from(carry as u32);
            a[j + index] = borrow as u32;
            borrow >>= 32;
            carry >>= 32;
        }
        if borrow < 0 {
            // One too many after all: give one divisor back.
            digit -= 1;
            let mut carry = 0u64;
            for index in 0..=n {
                carry += u64::from(a[j + index]) + u64::from(b.get(index).copied().unwrap_or(0));
                a[j + index] = carry as u32;
                carry >>= 32;
            }
        }
        quotient[j] = digit as u32;
    }
    trim(&mut quotient);
    trim(&mut a);
    (quotient, shift_right(&a, shift))
}

fn shift_left(limbs: &[u32], count: usize) -> Vec<u32> {
    let mut out = vec![0; count / 32];
    let mut carry = 0u64;
    for limb in limbs {
        carry |= u64::from(*limb) << (count % 32);
        out.push(carry as u32);
        carry >>= 32;
    }
    out.push(carry as u32);
    trim(&mut out);
    out
}

fn shift_right(limbs: &[u32], count: usize) -> Vec<u32> {
    let rest = limbs.get(count / 32..).unwrap_or(&[]);
    let mut out: Vec<u32> = (0..rest.len())
        .map(|index| {
            let high = u64::from(rest.get(index + 1).copied().unwrap_or(0));
            ((high << 32 | u64::from(rest[index])) >> (count % 32)) as u32
        })
        .collect();
    trim(&mut out);
    out
}

/// How many digits of `radix` fit in a limb, and `radix` to that power.
fn digits_per_limb(radix: u32) -> (usize, u32) {
    let (mut count, mut power) = (1, radix);
    while let Some(next) = power.checked_mul(radix) {
        power = next;
        count += 1;
    }
    (count, power)
}

/// The text of `BigInt(string)` and of comparisons with strings. `None` if it
/// is not an integer, or one beyond the size limit.
pub fn parse(text: &str) -> Option<Big> {
    let text = text.trim_matches(crate::value::is_space);
    if text.is_empty() {
        return Some(Big::Small(0));
    }
    let prefixed = |p: &str| text.get(..2).is_some_and(|h| h.eq_ignore_ascii_case(p));
    let (radix, negative, digits) = if prefixed("0x") {
        (16, false, &text[2..])
    } else if prefixed("0o") {
        (8, false, &text[2..])
    } else if prefixed("0b") {
        (2, false, &text[2..])
    } else if let Some(digits) = text.strip_prefix('-') {
        (10, true, digits)
    } else {
        (10, false, text.strip_prefix('+').unwrap_or(text))
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    if digits.len() < 30 {
        let number = i128::from_str_radix(digits, radix).ok()?;
        return Some(Big::Small(if negative { -number } else { number }));
    }
    let (count, power) = digits_per_limb(radix);
    let mut limbs: Vec<u32> = Vec::new();
    let mut rest = digits;
    while !rest.is_empty() {
        // The first group takes the odd digits, so that the others are whole.
        let (group, tail) = rest.split_at((rest.len() - 1) % count + 1);
        rest = tail;
        let mut carry = u64::from(u32::from_str_radix(group, radix).ok()?);
        for limb in &mut limbs {
            carry += u64::from(*limb) * u64::from(power);
            *limb = carry as u32;
            carry >>= 32;
        }
        if carry != 0 {
            limbs.push(carry as u32);
        }
        if limbs.len() > MAX_LIMBS {
            return None;
        }
    }
    Some(Big::from_parts(negative, limbs))
}

/// `a << n`, or `a >> -n` rounding down.
fn shift(a: &Big, left: bool, n: &Big) -> Result<Big, JsError> {
    let left = left != n.is_negative();
    let count = match n {
        Big::Small(n) => usize::try_from(n.unsigned_abs()).ok(),
        Big::Large(..) => None,
    };
    if left {
        if a.is_zero() {
            return Ok(Big::Small(0));
        }
        let limbs = a.magnitude();
        let count = count
            .filter(|count| {
                *count <= MAX_LIMBS * 32 && bit_length(&limbs) + count <= MAX_LIMBS * 32
            })
            .ok_or_else(too_large)?;
        return Ok(Big::from_parts(a.is_negative(), shift_left(&limbs, count)));
    }
    if let Big::Small(a) = a {
        return Ok(Big::Small(a >> count.unwrap_or(127).min(127)));
    }
    let limbs = shift_right(&a.magnitude(), count.unwrap_or(usize::MAX));
    if !a.is_negative() {
        return Ok(Big::from_parts(false, limbs));
    }
    // Down, not towards zero, when bits were lost.
    let exact = count.is_some_and(|count| shift_left(&limbs, count) == a.magnitude());
    let limbs = if exact { limbs } else { add(&limbs, &[1]) };
    Ok(Big::from_parts(true, limbs))
}

fn power(a: &Big, b: &Big) -> Result<Big, JsError> {
    match a {
        _ if b.is_negative() => return Err(range_error("Exponent must be positive")),
        _ if b.is_zero() => return Ok(Big::Small(1)),
        Big::Small(0 | 1) => return Ok(a.clone()),
        Big::Small(-1) => {
            return Ok(Big::Small(if b.low_u64() & 1 == 0 { 1 } else { -1 }));
        }
        _ => {}
    }
    let Big::Small(exponent) = *b else {
        return Err(too_large());
    };
    let base = a.magnitude();
    // The result has more bits than this product.
    if exponent.saturating_mul(bit_length(&base) as i128 - 1) >= (MAX_LIMBS * 32) as i128 {
        return Err(too_large());
    }
    let mut result = vec![1];
    for bit in (0..128 - exponent.leading_zeros()).rev() {
        result = multiply(&result, &result);
        if exponent >> bit & 1 != 0 {
            result = multiply(&result, &base);
        }
    }
    Ok(Big::from_parts(
        a.is_negative() && exponent & 1 != 0,
        result,
    ))
}

/// A binary operator on two BigInts.
pub fn binary(op: &Op, a: &Big, b: &Big) -> Result<Big, JsError> {
    match op {
        Op::Div | Op::Mod if b.is_zero() => return Err(range_error("Division by zero")),
        Op::Pow => return power(a, b).and_then(limited),
        Op::Shl => return shift(a, true, b),
        Op::Shr => return shift(a, false, b),
        _ => {}
    }
    if let (Big::Small(a), Big::Small(b)) = (a, b) {
        let result = match op {
            Op::Add => a.checked_add(*b),
            Op::Sub => a.checked_sub(*b),
            Op::Mul => a.checked_mul(*b),
            Op::Div => a.checked_div(*b),
            // MIN % -1 is the one remainder that overflows; it is zero.
            Op::Mod => Some(a.checked_rem(*b).unwrap_or(0)),
            Op::BitAnd => Some(a & b),
            Op::BitOr => Some(a | b),
            Op::BitXor => Some(a ^ b),
            _ => None,
        };
        if let Some(result) = result {
            return Ok(Big::Small(result));
        }
    }
    let (x, y) = (a.magnitude(), b.magnitude());
    let (minus_a, minus_b) = (a.is_negative(), b.is_negative());
    limited(match op {
        Op::Add | Op::Sub => {
            let minus_b = minus_b != (*op == Op::Sub);
            if minus_a == minus_b {
                Big::from_parts(minus_a, add(&x, &y))
            } else if compare(&x, &y) == Ordering::Less {
                Big::from_parts(minus_b, subtract(&y, &x))
            } else {
                Big::from_parts(minus_a, subtract(&x, &y))
            }
        }
        Op::Mul => Big::from_parts(minus_a != minus_b, multiply(&x, &y)),
        Op::Div => Big::from_parts(minus_a != minus_b, divide(&x, &y).0),
        Op::Mod => Big::from_parts(minus_a, divide(&x, &y).1),
        Op::BitAnd | Op::BitOr | Op::BitXor => {
            // One more limb, for the sign.
            let len = x.len().max(y.len()) + 1;
            let mut limbs = a.wrapped(len);
            for (limb, other) in limbs.iter_mut().zip(b.wrapped(len)) {
                match op {
                    Op::BitAnd => *limb &= other,
                    Op::BitOr => *limb |= other,
                    _ => *limb ^= other,
                }
            }
            Big::from_wrapped(limbs)
        }
        _ => {
            return Err(JsError::new(
                "TypeError: BigInts have no unsigned right shift, use >> instead",
                0,
                0,
            ));
        }
    })
}

fn limited(number: Big) -> Result<Big, JsError> {
    match &number {
        Big::Large(_, limbs) if limbs.len() > MAX_LIMBS => Err(too_large()),
        _ => Ok(number),
    }
}

/// Mathematical comparison with a number; `None` for `NaN`.
pub fn compare_number(a: &Big, b: f64) -> Option<Ordering> {
    if b.is_nan() {
        return None;
    }
    let whole = crate::math::trunc(b);
    Some(match Big::from_f64(whole) {
        None => 0.0f64.total_cmp(&b),
        // Equal whole parts leave it to the fraction of `b`.
        Some(big) => a.cmp(&big).then(whole.partial_cmp(&b)?),
    })
}

pub(crate) fn to_big(heap: &crate::value::Heap, input: &Value) -> Result<Big, JsError> {
    match input {
        Value::BigInt(number) => Ok((**number).clone()),
        Value::Bool(flag) => Ok(Big::Small(i128::from(*flag))),
        Value::Number(number) => Big::from_f64(*number).ok_or_else(|| {
            range_error(&format!(
                "The number {} cannot be converted to a BigInt because it is not an integer",
                input.to_js_string(heap)
            ))
        }),
        Value::Str(_) | Value::Object(_) => {
            let text = input.to_js_string(heap);
            parse(&text).ok_or_else(|| syntax_error(&text))
        }
        _ => Err(JsError::new(
            format!(
                "TypeError: Cannot convert {} to a BigInt",
                input.to_js_string(heap)
            ),
            0,
            0,
        )),
    }
}

/// `ToBigInt`: unlike `BigInt()`, it refuses a Number.
pub(crate) fn to_bigint(engine: &mut Engine, input: &Value) -> Result<Big, JsError> {
    let primitive = engine.primitive_of(input)?;
    if let Value::Number(_) | Value::Object(_) = primitive {
        return Err(JsError::new("TypeError: a BigInt is required", 0, 0));
    }
    to_big(engine.heap(), &primitive)
}

fn argument(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

/// `BigInt(x)`.
pub(crate) fn constructor(
    engine: &mut Engine,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if engine.new_target.is_some() {
        return Err(JsError::new("TypeError: BigInt is not a constructor", 0, 0));
    }
    let primitive = engine.primitive_of(&argument(args, 0))?;
    to_big(engine.heap(), &primitive).map(value)
}

/// The low `bits` of `number`, two's complement when `signed`.
fn as_n(bits: f64, number: Big, signed: bool) -> Result<Big, JsError> {
    if !(0.0..=9007199254740991.0).contains(&bits) {
        return Err(range_error(
            "Invalid value: not (convertible to) a safe integer",
        ));
    }
    let bits = bits as usize;
    if bits == 0 {
        return Ok(Big::Small(0));
    }
    // Already in range, sign bit included.
    if bit_length(&number.magnitude()) < bits && (signed || !number.is_negative()) {
        return Ok(number);
    }
    if bits > MAX_LIMBS * 32 {
        return Err(too_large());
    }
    let mut limbs = number.wrapped(bits.div_ceil(32));
    let unused = limbs.len() * 32 - bits;
    if let Some(top) = limbs.last_mut() {
        // Copies of the sign bit, or zeros, above the kept ones.
        *top <<= unused;
        *top = if signed {
            ((*top as i32) >> unused) as u32
        } else {
            *top >> unused
        };
    }
    Ok(if signed {
        Big::from_wrapped(limbs)
    } else {
        Big::from_parts(false, limbs)
    })
}

fn as_n_native(engine: &mut Engine, args: &[Value], signed: bool) -> Result<Value, JsError> {
    let bits = match argument(args, 0) {
        Value::Undefined => 0.0,
        other => crate::math::trunc(engine.number_of(&other)?),
    };
    let bits = if bits.is_nan() { 0.0 } else { bits };
    let number = to_bigint(engine, &argument(args, 1))?;
    as_n(bits, number, signed).map(value)
}

pub(crate) fn as_int_n(e: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    as_n_native(e, args, true)
}

pub(crate) fn as_uint_n(e: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    as_n_native(e, args, false)
}

pub fn to_radix(number: &Big, radix: u32) -> String {
    let mut limbs = number.magnitude();
    let (count, power) = digits_per_limb(radix);
    let mut digits = Vec::new();
    loop {
        let mut group = divide_small(&mut limbs, power);
        for _ in 0..count {
            digits.push(char::from_digit(group % radix, radix).unwrap_or('0'));
            group /= radix;
            if group == 0 && limbs.is_empty() {
                break;
            }
        }
        if limbs.is_empty() {
            break;
        }
    }
    if number.is_negative() {
        digits.push('-');
    }
    digits.into_iter().rev().collect()
}

pub(crate) fn to_string(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let number = to_big(engine.heap(), &this)?;
    let radix = match argument(args, 0) {
        Value::Undefined => 10.0,
        other => other.to_number(engine.heap())?,
    };
    if !(2.0..37.0).contains(&radix) {
        return Err(range_error("radix must be between 2 and 36"));
    }
    Ok(Value::str(&to_radix(&number, radix as u32)))
}

pub(crate) fn to_locale_string(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = value_of(engine, this, &[])?;
    crate::intl::number_to_locale_string(engine, &value, args)
}

pub(crate) fn value_of(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    to_big(engine.heap(), &this).map(value)
}
