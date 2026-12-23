//! `Number`, `Boolean`, `Math` and the global number functions.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::JsError;
use crate::math;
use crate::stdlib::{argument, constant, constructor, fail, install as add, tag, text_argument};
use crate::value::{ObjId, Proto, Value, is_space, number_to_string, string_to_number};
use crate::vm::{Engine, NativeFn};

type Res = Result<Value, JsError>;

fn this_number(engine: &Engine, this: &Value) -> Result<f64, JsError> {
    let value = match this {
        Value::Object(id) => engine.heap().primitive_of(*id),
        value => Some(value.clone()),
    };
    match value {
        Some(Value::Number(number)) => Ok(number),
        _ => fail("TypeError: this is not a number"),
    }
}

/// The digits argument, `None` when it is missing.
fn count(engine: &mut Engine, args: &[Value], least: f64) -> Result<Option<usize>, JsError> {
    let value = argument(args, 0);
    if value == Value::Undefined {
        return Ok(None);
    }
    let count = engine.number_of(&value)?;
    let count = if count.is_nan() {
        0.0
    } else {
        math::trunc(count)
    };
    if !(least..=100.0).contains(&count) {
        return fail("RangeError: digits argument must be between 0 and 100");
    }
    Ok(Some(count as usize))
}

fn is_odd(value: f64) -> bool {
    value < 9_007_199_254_740_992.0 && value % 2.0 == 1.0
}

/// `value` with `digits` decimals. A tie goes up, where Rust goes to even.
fn fixed(value: f64, digits: usize) -> String {
    let tie = is_odd(value * math::pow(2.0, digits as f64 + 1.0));
    let value = if tie { value.next_up() } else { value };
    format!("{value:.digits$}")
}

/// The digits (`digits` after the first) and the exponent of `value`.
fn scientific(value: f64, digits: Option<usize>) -> (String, i32) {
    let split = |text: String| {
        let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
        let digits = digits.chars().filter(|c| *c != '.').collect::<String>();
        (digits, exponent.parse().unwrap_or(0))
    };
    let shortest = split(format!("{value:e}"));
    let Some(digits) = digits else {
        return shortest;
    };
    // The place of the last digit: ties there go up too.
    let last = shortest.1 - digits as i32;
    let tie = if last > 0 {
        let unit = math::pow(10.0, f64::from(last));
        last <= 22 && value % unit == unit / 2.0
    } else {
        is_odd(value * math::pow(2.0, f64::from(1 - last)))
    };
    let value = if tie { value.next_up() } else { value };
    split(format!("{value:.digits$e}"))
}

fn with_point(digits: &str) -> String {
    match digits.split_at(1) {
        (first, "") => String::from(first),
        (first, rest) => format!("{first}.{rest}"),
    }
}

/// Formats the absolute value and puts the sign back.
fn signed(value: f64, format: impl FnOnce(f64) -> String) -> Res {
    let text = format(math::abs(value));
    Ok(Value::str(&if value < 0.0 {
        format!("-{text}")
    } else {
        text
    }))
}

fn to_fixed(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let value = this_number(engine, &this)?;
    let digits = count(engine, args, 0.0)?.unwrap_or(0);
    if !value.is_finite() || math::abs(value) >= 1e21 {
        return Ok(Value::str(&number_to_string(value)));
    }
    signed(value, |value| fixed(value, digits))
}

fn to_exponential(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let value = this_number(engine, &this)?;
    if !value.is_finite() {
        return Ok(Value::str(&number_to_string(value)));
    }
    let digits = count(engine, args, 0.0)?;
    signed(value, |value| {
        let (digits, exponent) = scientific(value, digits);
        format!("{}e{exponent:+}", with_point(&digits))
    })
}

fn to_precision(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let value = this_number(engine, &this)?;
    if !value.is_finite() || argument(args, 0) == Value::Undefined {
        return Ok(Value::str(&number_to_string(value)));
    }
    let precision = count(engine, args, 1.0)?.unwrap_or(1);
    signed(value, |value| {
        let (digits, exponent) = scientific(value, Some(precision - 1));
        if exponent < -6 || exponent >= precision as i32 {
            return format!("{}e{exponent:+}", with_point(&digits));
        }
        if exponent < 0 {
            return format!("0.{}{digits}", "0".repeat((-exponent - 1) as usize));
        }
        match digits.split_at(exponent as usize + 1) {
            (whole, "") => String::from(whole),
            (whole, part) => format!("{whole}.{part}"),
        }
    })
}

fn digit(value: f64) -> u8 {
    b"0123456789abcdefghijklmnopqrstuvwxyz"[value as usize % 36]
}

/// The shortest digits in `radix` that no other number shares.
fn in_radix(value: f64, radix: f64) -> String {
    let mut whole = math::floor(value);
    let mut part = value - whole;
    let mut gap = (0.5 * (value.next_up() - value)).max(f64::from_bits(1));
    let mut decimals: Vec<f64> = Vec::new();
    while part >= gap {
        part *= radix;
        gap *= radix;
        let next = math::floor(part);
        decimals.push(next);
        part -= next;
        if (part > 0.5 || (part == 0.5 && next % 2.0 == 1.0)) && part + gap > 1.0 {
            // Rounds up, carrying as far as needed.
            loop {
                match decimals.pop() {
                    Some(last) if last + 1.0 < radix => {
                        decimals.push(last + 1.0);
                        break;
                    }
                    Some(_) => {}
                    None => {
                        whole += 1.0;
                        break;
                    }
                }
            }
            break;
        }
    }
    let mut digits = Vec::new();
    // Past 2^53 the low digits are not known.
    while whole >= 9_007_199_254_740_992.0 {
        whole = math::floor(whole / radix);
        digits.push(b'0');
    }
    loop {
        digits.push(digit(whole % radix));
        whole = math::floor(whole / radix);
        if whole < 1.0 {
            break;
        }
    }
    digits.reverse();
    if !decimals.is_empty() {
        digits.push(b'.');
        digits.extend(decimals.into_iter().map(digit));
    }
    digits.into_iter().map(char::from).collect()
}

fn to_string(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let value = this_number(engine, &this)?;
    let radix = match argument(args, 0) {
        Value::Undefined => 10.0,
        radix => math::trunc(engine.number_of(&radix)?),
    };
    if !(2.0..=36.0).contains(&radix) {
        return fail("RangeError: toString() radix must be between 2 and 36");
    }
    if radix == 10.0 || !value.is_finite() {
        return Ok(Value::str(&number_to_string(value)));
    }
    signed(value, |value| in_radix(value, radix))
}

// shortcut: English separators whatever the locale; `Intl` has the others.
fn to_locale_string(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let value = this_number(engine, &this)?;
    if !value.is_finite() {
        return Ok(Value::str(match value {
            value if value.is_nan() => "NaN",
            value if value > 0.0 => "∞",
            _ => "-∞",
        }));
    }
    let (mut least, mut most) = (None, None);
    if let options @ Value::Object(_) = argument(args, 1) {
        for (name, slot) in [
            ("minimumFractionDigits", &mut least),
            ("maximumFractionDigits", &mut most),
        ] {
            let given = engine.read(&options, name)?;
            *slot = count(engine, &[given], 0.0)?;
        }
    }
    let least = least.unwrap_or(0).min(most.unwrap_or(100));
    let most = most.unwrap_or(least.max(3));
    signed(value, |value| {
        let text = fixed(value, most);
        let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
        let mut out = String::new();
        for (index, digit) in whole.chars().enumerate() {
            if index > 0 && (whole.len() - index) % 3 == 0 {
                out.push(',');
            }
            out.push(digit);
        }
        let kept = part.trim_end_matches('0').len().max(least);
        if kept > 0 {
            out.push('.');
            out.push_str(&part[..kept]);
        }
        out
    })
}

fn primitive<const PROTO: u8>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let value = match &this {
        Value::Object(id) => engine.heap().primitive_of(*id),
        _ => Some(this),
    };
    match value {
        Some(value @ Value::Number(_)) if PROTO == Proto::Number as u8 => Ok(value),
        Some(value @ Value::Bool(_)) if PROTO == Proto::Boolean as u8 => Ok(value),
        _ => fail("TypeError: this has another type"),
    }
}

fn boolean_text(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let value = primitive::<{ Proto::Boolean as u8 }>(engine, this, args)?;
    Ok(Value::str(if value.truthy() { "true" } else { "false" }))
}

/// With `new`, an object around the value.
fn wrap(engine: &mut Engine, this: Value, wrapped: bool, value: Value) -> Res {
    if wrapped && let Value::Object(id) = this {
        engine.heap_mut().set_hidden_property(id, "$prim", value);
        return Ok(this);
    }
    Ok(value)
}

fn make_number(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let wrapped = engine.new_target.is_some();
    let number = match args.first() {
        None => 0.0,
        Some(value) => match engine.primitive_of(value)? {
            // The one explicit BigInt to Number conversion.
            Value::BigInt(big) => *big as f64,
            value => engine.number_of(&value)?,
        },
    };
    wrap(engine, this, wrapped, Value::Number(number))
}

fn make_boolean(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let wrapped = engine.new_target.is_some();
    let value = Value::Bool(argument(args, 0).truthy());
    wrap(engine, this, wrapped, value)
}

// ------------------------------------------------------------------- parsing

fn parse_int(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let text = text_argument(engine, args, 0)?;
    let radix = Value::Number(engine.number_of(&argument(args, 1))?).to_int32(engine.heap());
    let text = text.trim_start_matches(is_space);
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, text.strip_prefix('+').unwrap_or(text)),
    };
    let prefixed = digits.strip_prefix("0x").or(digits.strip_prefix("0X"));
    let (radix, digits) = match (radix, prefixed) {
        (0 | 16, Some(rest)) => (16, rest),
        (0, None) => (10, digits),
        (2..=36, _) => (radix as u32, digits),
        _ => return Ok(Value::Number(f64::NAN)),
    };
    let end = digits.find(|c: char| !c.is_digit(radix));
    let digits = &digits[..end.unwrap_or(digits.len())];
    if digits.is_empty() {
        return Ok(Value::Number(f64::NAN));
    }
    let value = if radix == 10 {
        digits.parse().unwrap_or(f64::NAN)
    } else {
        digits.chars().fold(0.0, |value, c| {
            value * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))
        })
    };
    Ok(Value::Number(sign * value))
}

fn parse_float(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let text = text_argument(engine, args, 0)?;
    let text = text.trim_start_matches(is_space);
    let bytes = text.as_bytes();
    let run = |from: usize| {
        let digits = bytes[from..].iter().take_while(|b| b.is_ascii_digit());
        from + digits.count()
    };
    let start = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    if text[start..].starts_with("Infinity") {
        let value = f64::INFINITY;
        return Ok(Value::Number(if bytes[0] == b'-' { -value } else { value }));
    }
    let mut end = run(start);
    let mut digits = end - start;
    if bytes.get(end) == Some(&b'.') {
        let after = run(end + 1);
        digits += after - end - 1;
        end = after;
    }
    if digits == 0 {
        return Ok(Value::Number(f64::NAN));
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let from = end + 1 + usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        if from < bytes.len() && run(from) > from {
            end = run(from);
        }
    }
    Ok(Value::Number(string_to_number(&text[..end])))
}

fn is_nan(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    Ok(Value::Bool(engine.number_of(&argument(args, 0))?.is_nan()))
}

fn is_finite(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let number = engine.number_of(&argument(args, 0))?;
    Ok(Value::Bool(number.is_finite()))
}

/// `Number.isNaN` and company: anything but a number is `false`.
fn check<const WHAT: u8>(_: &mut Engine, _: Value, args: &[Value]) -> Res {
    let Some(Value::Number(value)) = args.first() else {
        return Ok(Value::Bool(false));
    };
    let whole = value.is_finite() && math::trunc(*value) == *value;
    Ok(Value::Bool(match WHAT {
        0 => value.is_nan(),
        1 => value.is_finite(),
        2 => whole,
        _ => whole && math::abs(*value) <= 9_007_199_254_740_991.0,
    }))
}

// ---------------------------------------------------------------------- Math

fn pow(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let base = engine.number_of(&argument(args, 0))?;
    let exponent = engine.number_of(&argument(args, 1))?;
    Ok(Value::Number(math::pow(base, exponent)))
}

fn atan2(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let y = engine.number_of(&argument(args, 0))?;
    let x = engine.number_of(&argument(args, 1))?;
    Ok(Value::Number(math::atan2(y, x)))
}

fn imul(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let left = Value::Number(engine.number_of(&argument(args, 0))?).to_int32(engine.heap());
    let right = Value::Number(engine.number_of(&argument(args, 1))?).to_int32(engine.heap());
    Ok(Value::Number(f64::from(left.wrapping_mul(right))))
}

fn clz32(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let value = Value::Number(engine.number_of(&argument(args, 0))?).to_uint32(engine.heap());
    Ok(Value::Number(f64::from(value.leading_zeros())))
}

/// `Math.max` and `Math.min`; zero is above minus zero.
fn extreme<const MAX: bool>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let mut best = if MAX {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    };
    for value in args {
        let value = engine.number_of(value)?;
        let better = match value.partial_cmp(&best) {
            Some(core::cmp::Ordering::Equal) => value.is_sign_negative() != MAX,
            Some(order) => order.is_gt() == MAX,
            None => value.is_nan(),
        };
        if better {
            best = value;
        }
    }
    Ok(Value::Number(best))
}

/// `Math.hypot(...values)`: any infinity wins over NaN, as the spec says.
fn hypot(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let mut values = Vec::with_capacity(args.len());
    let mut largest = 0.0f64;
    for value in args {
        let value = math::abs(engine.number_of(value)?);
        largest = largest.max(value);
        values.push(value);
    }
    if largest.is_infinite() {
        return Ok(Value::Number(f64::INFINITY));
    }
    if values.iter().any(|value| value.is_nan()) {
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

fn random(engine: &mut Engine, _: Value, _: &[Value]) -> Res {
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

fn sign(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        x
    } else {
        1f64.copysign(x)
    }
}

fn log1p(x: f64) -> f64 {
    if math::abs(x) < 1e-4 {
        return x - x * x / 2.0 + x * x * x / 3.0 - x * x * x * x / 4.0;
    }
    math::ln(1.0 + x)
}

fn expm1(x: f64) -> f64 {
    if math::abs(x) < 1e-4 {
        return x + x * x / 2.0 + x * x * x / 6.0 + x * x * x * x / 24.0;
    }
    math::exp(x) - 1.0
}

fn sinh(x: f64) -> f64 {
    if math::abs(x) < 1e-4 {
        return x + x * x * x / 6.0;
    }
    (math::exp(x) - math::exp(-x)) / 2.0
}

fn tanh(x: f64) -> f64 {
    if math::abs(x) > 20.0 {
        return sign(x);
    }
    let e = expm1(2.0 * x);
    if e == 0.0 { x } else { e / (e + 2.0) }
}

fn asinh(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let size = math::abs(x);
    let value = if size > 1e8 {
        math::ln(size) + core::f64::consts::LN_2
    } else {
        log1p(size + size * size / (1.0 + math::sqrt(size * size + 1.0)))
    };
    value.copysign(x)
}

fn acosh(x: f64) -> f64 {
    if x > 1e8 {
        return math::ln(x) + core::f64::consts::LN_2;
    }
    math::ln(x + math::sqrt(x * x - 1.0))
}

fn atanh(x: f64) -> f64 {
    if x == 0.0 {
        return x;
    }
    0.5 * log1p(2.0 * x / (1.0 - x))
}

/// Rounded to a half-precision float, ties to even.
fn f16round(x: f64) -> f64 {
    let size = math::abs(x);
    if size.is_nan() || size.is_infinite() || size == 0.0 {
        return x;
    }
    let mut exponent = -14;
    while exponent < 16 && size >= math::pow(2.0, f64::from(exponent + 1)) {
        exponent += 1;
    }
    let unit = math::pow(2.0, f64::from(exponent - 10));
    let steps = size / unit;
    let whole = math::floor(steps);
    let up = steps - whole > 0.5 || (steps - whole == 0.5 && whole % 2.0 == 1.0);
    let value = (whole + f64::from(u8::from(up))) * unit;
    let value = if value >= 65536.0 {
        f64::INFINITY
    } else {
        value
    };
    value.copysign(x)
}

/// Natives for functions of one number.
macro_rules! unary {
    ($($name:literal => $function:expr),* $(,)?) => {
        &[$(($name, |engine: &mut Engine, _: Value, args: &[Value]| {
            let function: fn(f64) -> f64 = $function;
            let x = engine.number_of(&argument(args, 0))?;
            Ok(Value::Number(function(x)))
        })),*]
    };
}

const UNARY: &[(&str, NativeFn)] = unary! {
    "abs" => math::abs,
    "acos" => math::acos,
    "acosh" => acosh,
    "asin" => math::asin,
    "asinh" => asinh,
    "atan" => math::atan,
    "atanh" => atanh,
    "cbrt" => math::cbrt,
    "ceil" => math::ceil,
    "cos" => math::cos,
    "cosh" => |x| (math::exp(x) + math::exp(-x)) / 2.0,
    "exp" => math::exp,
    "expm1" => expm1,
    "f16round" => f16round,
    "floor" => math::floor,
    "fround" => |x| f64::from(x as f32),
    "log" => math::ln,
    "log10" => |x| math::log_base(x, 10.0),
    "log1p" => log1p,
    "log2" => |x| math::log_base(x, 2.0),
    "round" => math::round,
    "sign" => sign,
    "sin" => math::sin,
    "sinh" => sinh,
    "sqrt" => math::sqrt,
    "tan" => math::tan,
    "tanh" => tanh,
    "trunc" => math::trunc,
};

const MATH: &[(&str, NativeFn)] = &[
    ("atan2", atan2),
    ("clz32", clz32),
    ("hypot", hypot),
    ("imul", imul),
    ("max", extreme::<true>),
    ("min", extreme::<false>),
    ("pow", pow),
    ("random", random),
];

fn install_math(engine: &mut Engine) {
    use core::f64::consts;
    let id: ObjId = engine.heap_mut().alloc_plain();
    add(engine, id, UNARY);
    add(engine, id, MATH);
    for (name, value) in [
        ("E", consts::E),
        ("LN10", consts::LN_10),
        ("LN2", consts::LN_2),
        ("LOG10E", consts::LOG10_E),
        ("LOG2E", consts::LOG2_E),
        ("PI", consts::PI),
        ("SQRT1_2", consts::FRAC_1_SQRT_2),
        ("SQRT2", consts::SQRT_2),
    ] {
        constant(engine, id, name, Value::Number(value));
    }
    tag(engine, id, "Math");
    engine.set_global_value("Math", Value::Object(id));
}

pub(crate) fn install(engine: &mut Engine) {
    let methods: &[(&str, NativeFn)] = &[
        ("toExponential", to_exponential),
        ("toFixed", to_fixed),
        ("toLocaleString", to_locale_string),
        ("toPrecision", to_precision),
        ("toString", to_string),
        ("valueOf", primitive::<{ Proto::Number as u8 }>),
    ];
    let globals: &[(&str, NativeFn)] = &[("parseFloat", parse_float), ("parseInt", parse_int)];
    let statics: &[(&str, NativeFn)] = &[
        ("isNaN", check::<0>),
        ("isFinite", check::<1>),
        ("isInteger", check::<2>),
        ("isSafeInteger", check::<3>),
    ];
    let number = constructor(
        engine,
        "Number",
        make_number,
        Proto::Number,
        methods,
        statics,
    );
    for (name, value) in [
        ("EPSILON", f64::EPSILON),
        ("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0),
        ("MAX_VALUE", f64::MAX),
        ("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0),
        ("MIN_VALUE", f64::from_bits(1)),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
        ("POSITIVE_INFINITY", f64::INFINITY),
    ] {
        constant(engine, number, name, Value::Number(value));
    }
    add(engine, number, globals);
    // `Number.parseFloat === parseFloat`.
    for (name, _) in globals {
        let function = engine.heap().get_property(number, name);
        engine.set_global_value(name, function);
    }
    engine.define_native("isNaN", is_nan);
    engine.define_native("isFinite", is_finite);
    constructor(
        engine,
        "Boolean",
        make_boolean,
        Proto::Boolean,
        &[
            ("toString", boolean_text),
            ("valueOf", primitive::<{ Proto::Boolean as u8 }>),
        ],
        &[],
    );
    install_math(engine);
}
