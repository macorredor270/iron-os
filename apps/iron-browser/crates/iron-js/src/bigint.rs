//! BigInt, held in an `i128`.
//!
//! shortcut: results outside ±2^127 throw `RangeError` (so does a `u64 * u64`
//! near the top), upgrade to limbs when a page needs cryptography-sized ones.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::bytecode::Op;
use crate::value::Value;
use crate::{Engine, JsError};

pub fn value(number: i128) -> Value {
    Value::BigInt(Rc::new(number))
}

fn range_error(message: &str) -> JsError {
    JsError::new(format!("RangeError: {message}"), 0, 0)
}

fn syntax_error(text: &str) -> JsError {
    JsError::new(
        format!("SyntaxError: cannot convert {text} to a BigInt"),
        0,
        0,
    )
}

/// The text of `BigInt(string)` and of comparisons with strings.
pub fn parse(text: &str) -> Option<i128> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0);
    }
    let prefixed = |p: &str| text.get(..2).filter(|h| h.eq_ignore_ascii_case(p));
    let radix = if prefixed("0x").is_some() {
        16
    } else if prefixed("0o").is_some() {
        8
    } else if prefixed("0b").is_some() {
        2
    } else {
        return text.parse().ok();
    };
    let digits = &text[2..];
    if digits.starts_with(['+', '-']) {
        return None;
    }
    i128::from_str_radix(digits, radix).ok()
}

fn shift(a: i128, n: i128) -> Option<i128> {
    if n <= 0 {
        return Some(a >> n.unsigned_abs().min(127) as u32);
    }
    if a == 0 {
        return Some(0);
    }
    let n = u32::try_from(n).ok().filter(|n| *n < 128)?;
    let shifted = a << n;
    (shifted >> n == a).then_some(shifted)
}

/// A binary operator on two BigInts.
pub fn binary(op: &Op, a: i128, b: i128) -> Result<i128, JsError> {
    let result = match op {
        Op::Add => a.checked_add(b),
        Op::Sub => a.checked_sub(b),
        Op::Mul => a.checked_mul(b),
        Op::Div | Op::Mod if b == 0 => return Err(range_error("division by zero")),
        Op::Div => a.checked_div(b),
        // MIN % -1 is the one remainder that overflows; it is zero.
        Op::Mod => Some(a.checked_rem(b).unwrap_or(0)),
        Op::Pow if b < 0 => return Err(range_error("exponent must not be negative")),
        Op::Pow => match a {
            0 => Some(i128::from(b == 0)),
            1 => Some(1),
            -1 => Some(if b & 1 == 0 { 1 } else { -1 }),
            _ => u32::try_from(b).ok().and_then(|b| a.checked_pow(b)),
        },
        Op::BitAnd => Some(a & b),
        Op::BitOr => Some(a | b),
        Op::BitXor => Some(a ^ b),
        Op::Shl => shift(a, b),
        Op::Shr => shift(a, b.checked_neg().unwrap_or(i128::MAX)),
        _ => {
            return Err(JsError::new("TypeError: BigInts have no >>>", 0, 0));
        }
    };
    result.ok_or_else(|| range_error("BigInt too large"))
}

/// Mathematical comparison with a number; `None` for `NaN`.
pub fn compare_number(a: i128, b: f64) -> Option<Ordering> {
    const LIMIT: f64 = 170141183460469231731687303715884105728.0;
    if b.is_nan() {
        None
    } else if b >= LIMIT {
        Some(Ordering::Less)
    } else if b < -LIMIT {
        Some(Ordering::Greater)
    } else {
        let whole = crate::math::trunc(b);
        Some(a.cmp(&(whole as i128)).then(if b > whole {
            Ordering::Less
        } else if b < whole {
            Ordering::Greater
        } else {
            Ordering::Equal
        }))
    }
}

fn to_big(engine: &Engine, input: &Value) -> Result<i128, JsError> {
    match input {
        Value::BigInt(number) => Ok(**number),
        Value::Bool(flag) => Ok(i128::from(*flag)),
        Value::Number(number) => {
            if !number.is_finite() || crate::math::trunc(*number) != *number {
                return Err(range_error("only integers convert to BigInt"));
            }
            if compare_number(i128::MAX, *number) == Some(Ordering::Less)
                || compare_number(i128::MIN, *number) == Some(Ordering::Greater)
            {
                return Err(range_error("BigInt too large"));
            }
            Ok(*number as i128)
        }
        Value::Str(_) | Value::Object(_) => {
            let text = input.to_js_string(engine.heap());
            parse(&text).ok_or_else(|| {
                // Well-formed but beyond 128 bits is a size error, not a typo.
                let digits = text.trim().trim_start_matches(['+', '-']);
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                    range_error("BigInt too large")
                } else {
                    syntax_error(&text)
                }
            })
        }
        _ => Err(JsError::new("TypeError: cannot convert to a BigInt", 0, 0)),
    }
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
    to_big(engine, &argument(args, 0)).map(value)
}

/// The low `bits` of `number`, two's complement when `signed`.
fn as_n(bits: f64, number: i128, signed: bool) -> Result<i128, JsError> {
    if !(0.0..=9007199254740991.0).contains(&bits) {
        return Err(range_error("invalid width"));
    }
    let bits = bits as u64;
    Ok(match bits {
        0 => 0,
        1..128 if signed => {
            let unused = 128 - bits as u32;
            (number << unused) >> unused
        }
        1..128 => (number as u128 & ((1u128 << bits) - 1)) as i128,
        _ if signed || number >= 0 => number,
        _ => return Err(range_error("BigInt too large")),
    })
}

fn as_n_native(engine: &mut Engine, args: &[Value], signed: bool) -> Result<Value, JsError> {
    let bits = match argument(args, 0) {
        Value::Undefined => 0.0,
        other => other.to_number(engine.heap())?,
    };
    let number = to_big(engine, &argument(args, 1))?;
    as_n(bits, number, signed).map(value)
}

pub(crate) fn as_int_n(e: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    as_n_native(e, args, true)
}

pub(crate) fn as_uint_n(e: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    as_n_native(e, args, false)
}

pub fn to_radix(number: i128, radix: u32) -> String {
    let mut rest = number.unsigned_abs();
    let mut digits = Vec::new();
    loop {
        let digit = (rest % u128::from(radix)) as u32;
        digits.push(char::from_digit(digit, radix).unwrap_or('0'));
        rest /= u128::from(radix);
        if rest == 0 {
            break;
        }
    }
    if number < 0 {
        digits.push('-');
    }
    digits.into_iter().rev().collect()
}

pub(crate) fn to_string(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let number = to_big(engine, &this)?;
    let radix = match argument(args, 0) {
        Value::Undefined => 10.0,
        other => other.to_number(engine.heap())?,
    };
    if !(2.0..37.0).contains(&radix) {
        return Err(range_error("radix must be between 2 and 36"));
    }
    Ok(Value::str(&to_radix(number, radix as u32)))
}

pub(crate) fn value_of(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    to_big(engine, &this).map(value)
}
