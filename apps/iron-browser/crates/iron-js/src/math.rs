//! Floating-point maths written from scratch: `core` has no `sqrt`, `exp` or
//! `ln`, and the engine may not depend on `std` or `libm`.
//!
//! The functions work with about 100 bits and round once, so nearly every
//! answer is the closest `f64`; pages compare such numbers digit by digit.

const PI: f64 = core::f64::consts::PI;

/// Largest integer that an `f64` represents exactly.
const EXACT_INTEGER_LIMIT: f64 = 9_007_199_254_740_992.0;

pub fn abs(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else if value < 0.0 {
        -value
    } else {
        value
    }
}

/// Round towards zero.
pub fn trunc(value: f64) -> f64 {
    if value.is_nan() || value.is_infinite() || value == 0.0 || abs(value) >= EXACT_INTEGER_LIMIT {
        return value;
    }
    // 64-bit conversions are calls on 32-bit machines.
    if abs(value) < 2_147_483_648.0 {
        let whole = f64::from(abs(value) as i32);
        return if value < 0.0 { -whole } else { whole };
    }
    if value < 0.0 {
        -(((-value) as i64) as f64)
    } else {
        (value as i64) as f64
    }
}

pub fn floor(value: f64) -> f64 {
    if value.is_nan() || value.is_infinite() || abs(value) >= EXACT_INTEGER_LIMIT {
        return value;
    }
    let truncated = trunc(value);
    if value < 0.0 && truncated != value {
        truncated - 1.0
    } else {
        truncated
    }
}

pub fn ceil(value: f64) -> f64 {
    if value.is_nan() || value.is_infinite() || abs(value) >= EXACT_INTEGER_LIMIT {
        return value;
    }
    let truncated = trunc(value);
    if value > 0.0 && truncated != value {
        truncated + 1.0
    } else {
        truncated
    }
}

/// `Math.round`: halves round towards positive infinity, as the language says.
pub fn round(value: f64) -> f64 {
    if value.is_nan() || value.is_infinite() || value == 0.0 || abs(value) >= EXACT_INTEGER_LIMIT {
        return value;
    }
    let f = floor(value);
    let result = if value - f >= 0.5 { f + 1.0 } else { f };
    if result == 0.0 && value < 0.0 {
        // `-0` in JavaScript.
        -0.0
    } else {
        result
    }
}

/// Correctly rounded square root, as IEEE 754 and ECMAScript require.
///
/// `value = m * 2^e` with an integer `m`; `m` is shifted to about 112 bits so
/// that `e - shift` is even, the integer square root gives 56+ significant
/// bits, and a sticky bit for a non-zero remainder makes the final
/// integer-to-float conversion round exactly once.
#[inline]
pub fn sqrt(value: f64) -> f64 {
    #[cfg(target_feature = "sse2")]
    {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::{_mm_cvtsd_f64, _mm_set_sd, _mm_sqrt_sd};
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::{_mm_cvtsd_f64, _mm_set_sd, _mm_sqrt_sd};
        // SAFETY: the target has the instruction.
        #[allow(unused_unsafe)]
        let root = unsafe {
            let value = _mm_set_sd(value);
            _mm_cvtsd_f64(_mm_sqrt_sd(value, value))
        };
        if root.is_nan() { f64::NAN } else { root }
    }
    #[cfg(not(target_feature = "sse2"))]
    sqrt_by_hand(value)
}

/// [`sqrt`] where the processor has none at hand.
#[cfg(any(test, not(target_feature = "sse2")))]
fn sqrt_by_hand(value: f64) -> f64 {
    if value.is_nan() || value < 0.0 {
        return f64::NAN;
    }
    if value == 0.0 || value.is_infinite() {
        return value;
    }
    let bits = value.to_bits();
    let exponent_field = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let (mantissa, exponent) = if exponent_field == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1u64 << 52), exponent_field - 1075)
    };
    let mut shift = 112 - (64 - mantissa.leading_zeros() as i32);
    if (exponent - shift) % 2 != 0 {
        shift += 1;
    }
    let wide = (mantissa as u128) << shift;
    let root = wide.isqrt();
    let sticky = (wide != root * root) as u128;
    let rounded = ((root << 1) | sticky) as f64;
    rounded * pow2((exponent - shift) / 2 - 1)
}

/// `2^exponent` for integers, without overflow games.
fn pow2(exponent: i32) -> f64 {
    if exponent > 1023 {
        return f64::INFINITY;
    }
    if exponent < -1074 {
        return 0.0;
    }
    // Built from the bit pattern: exact, also for negative and subnormal
    // powers (the old square-and-multiply loop never ended for those).
    if exponent >= -1022 {
        f64::from_bits(((exponent + 1023) as u64) << 52)
    } else {
        f64::from_bits(1u64 << (exponent + 1074))
    }
}

// ---------------------------------------------------------- double-double

/// A sum of two numbers that do not overlap: about 106 bits. The functions
/// below work in it and round once at the end.
#[derive(Clone, Copy)]
struct Wide(f64, f64);

const LN2: Wide = Wide(core::f64::consts::LN_2, 2.3190468138462996e-17);
const LN10: Wide = Wide(core::f64::consts::LN_10, -2.1707562233822494e-16);
/// Half of pi, in four parts.
const HALF_PI: [f64; 4] = [
    core::f64::consts::FRAC_PI_2,
    6.123233995736766e-17,
    -1.4973849048591698e-33,
    5.562271104316826e-50,
];

/// `a + b` exactly.
const fn sum(a: f64, b: f64) -> Wide {
    let total = a + b;
    let part = total - a;
    Wide(total, (a - (total - part)) + (b - part))
}

/// `a * b` exactly (Dekker), for factors below about 1e150.
const fn product(a: f64, b: f64) -> Wide {
    const fn halves(x: f64) -> (f64, f64) {
        let scaled = 134_217_729.0 * x;
        let high = scaled - (scaled - x);
        (high, x - high)
    }
    let ((a1, a2), (b1, b2)) = (halves(a), halves(b));
    let total = a * b;
    Wide(total, ((a1 * b1 - total) + a1 * b2 + a2 * b1) + a2 * b2)
}

impl Wide {
    fn round(self) -> f64 {
        self.0 + self.1
    }

    const fn plus(self, other: Wide) -> Wide {
        let high = sum(self.0, other.0);
        let low = sum(self.1, other.1);
        let high = sum(high.0, high.1 + low.0);
        sum(high.0, high.1 + low.1)
    }

    const fn times(self, other: Wide) -> Wide {
        let high = product(self.0, other.0);
        sum(high.0, high.1 + (self.0 * other.1 + self.1 * other.0))
    }

    const fn scaled(self, factor: f64) -> Wide {
        self.times(Wide(factor, 0.0))
    }

    fn negated(self) -> Wide {
        Wide(-self.0, -self.1)
    }

    const fn over(self, other: Wide) -> Wide {
        let first = self.0 / other.0;
        let rest = self.plus(other.scaled(-first));
        let second = rest.0 / other.0;
        let rest = rest.plus(other.scaled(-second));
        sum(first, second).plus(Wide(rest.0 / other.0, 0.0))
    }

    fn sqrt(self) -> Wide {
        let root = sqrt(self.0);
        if root == 0.0 {
            return Wide(0.0, 0.0);
        }
        let rest = self.plus(product(root, root).negated());
        sum(root, rest.0 / (2.0 * root))
    }
}

/// `1 / n`, for the series below.
const INVERSES: [Wide; 26] = {
    let mut list = [Wide(0.0, 0.0); 26];
    let mut n = 1;
    while n < list.len() {
        list[n] = Wide(1.0, 0.0).over(Wide(n as f64, 0.0));
        n += 1;
    }
    list
};

/// `1 / n!`.
const FACTORIALS: [Wide; 22] = {
    let mut list = [Wide(1.0, 0.0); 22];
    let mut n = 1;
    while n < list.len() {
        list[n] = list[n - 1].over(Wide(n as f64, 0.0));
        n += 1;
    }
    list
};

/// `value * 2^exponent`; two steps, so that tiny results round once.
pub(crate) fn scale(value: f64, exponent: i32) -> f64 {
    let half = exponent / 2;
    value * pow2(half) * pow2(exponent - half)
}

/// `e^x` as a number near 1 and a power of two, for `|x|` below 800.
fn exp_wide(x: Wide) -> (Wide, i32) {
    let k = round(x.0 / LN2.0);
    let r = x
        .plus(product(-k, LN2.0))
        .plus(Wide(-k * LN2.1, -k * 5.707708438416212e-34));
    // 1 + r (1 + r/2 (1 + r/3 (…))): the inner terms need no extra bits.
    let mut inner = 1.0;
    for n in (12..26).rev() {
        inner = 1.0 + inner * r.0 / f64::from(n);
    }
    let mut total = Wide(inner, 0.0);
    for n in (1..12).rev() {
        total = Wide(1.0, 0.0).plus(total.times(r).times(INVERSES[n]));
    }
    (total, k as i32)
}

/// The whole of [`exp_wide`], for small `|x|`.
fn small_exp(x: f64) -> Wide {
    let (value, k) = exp_wide(Wide(x, 0.0));
    Wide(scale(value.0, k), scale(value.1, k))
}

/// The logarithm of a positive finite number.
fn ln_wide(x: Wide) -> Wide {
    // x = m * 2^e with m around 1.
    let (tiny, first) = if x.0 < f64::MIN_POSITIVE {
        (54, x.0 * pow2(54))
    } else {
        (0, x.0)
    };
    let mut e = ((first.to_bits() >> 52) & 0x7ff) as i32 - 1023;
    if scale(first, -e) > core::f64::consts::SQRT_2 {
        e += 1;
    }
    let m = Wide(scale(first, -e), scale(x.1, tiny - e));
    e -= tiny;
    let z = m.plus(Wide(-1.0, 0.0));
    let log = if abs(z.0) < 1.0e-6 {
        let square = z.times(z);
        let low = square.0 * z.0 / 3.0 - square.0 * square.0 / 4.0;
        z.plus(square.scaled(-0.5)).plus(Wide(low, 0.0))
    } else {
        // A first answer from the series of atanh, then one Newton step.
        let ratio = z.0 / (m.0 + 1.0);
        let square = ratio * ratio;
        let mut series = 0.0;
        for n in (0..12).rev() {
            series = series * square + 1.0 / f64::from(2 * n + 1);
        }
        let guess = 2.0 * ratio * series;
        let error = m.times(small_exp(-guess)).plus(Wide(-1.0, 0.0));
        let square = error.0 * error.0 / 2.0;
        Wide(guess, 0.0).plus(error).plus(Wide(-square, 0.0))
    };
    if e == 0 {
        return log;
    }
    LN2.scaled(f64::from(e)).plus(log)
}

/// Half of pi again: 33 bits, 33 more, and the rest. A whole number of up to 20
/// bits times either of the first two is exact.
const STEPS: [f64; 3] = {
    const fn cut(x: f64) -> f64 {
        f64::from_bits(x.to_bits() >> 20 << 20)
    }
    let first = cut(HALF_PI[0]);
    let rest = HALF_PI[0] - first;
    let second = cut(rest + HALF_PI[1]);
    [first, second, (rest - second) + HALF_PI[1]]
};

/// What is left of `x` after whole quarters of a turn, and how many; `None`
/// where that takes more care. Good to about 2^-68 of itself.
#[inline(always)]
fn quarters(x: f64) -> Option<(Wide, i32)> {
    if abs(x) > 1.0e6 {
        return None;
    }
    let turns = x * core::f64::consts::FRAC_2_PI;
    let turns = (turns + 0.5f64.copysign(turns)) as i32;
    if turns == 0 {
        return Some((Wide(x, 0.0), 0));
    }
    let k = f64::from(turns);
    let near = x - k * STEPS[0];
    let left = sum(near, -k * STEPS[1]);
    let low = left.1 - k * STEPS[2];
    let r = sum(left.0, low);
    (abs(r.0) > 1.0e-5).then_some((r, turns))
}

/// Sine of an angle up to an eighth of a turn, with an error below 2^-59.
#[inline(always)]
fn sin_near(r: Wide) -> Wide {
    let square = product(r.0, r.0);
    let square = Wide(square.0, square.1 + 2.0 * r.0 * r.1);
    let z = square.0;
    // r + r z (-1/3! + z/5! - …), with only the first term of it in two parts.
    let f = |n: usize| FACTORIALS[n].0;
    let rest = ((f(17) - z * f(19)) * z - f(15)) * z + f(13);
    let rest = ((rest * z - f(11)) * z + f(9)) * z - f(7);
    let rest = (rest * z + f(5)) * z;
    let first = sum(-FACTORIALS[3].0, rest);
    let first = Wide(first.0, first.1 - FACTORIALS[3].1);
    let high = product(square.0, first.0);
    let low = high.1 + square.0 * first.1 + square.1 * first.0;
    let more = product(r.0, high.0);
    let total = sum(r.0, more.0);
    let low = total.1 + (more.1 + r.1 + r.0 * low + r.1 * high.0);
    Wide(total.0, low)
}

/// The same for the cosine.
#[inline(always)]
fn cos_near(r: Wide) -> Wide {
    let square = product(r.0, r.0);
    let square = Wide(square.0, square.1 + 2.0 * r.0 * r.1);
    let z = square.0;
    // 1 - z/2 + z z (1/4! - z/6! + …)
    let f = |n: usize| FACTORIALS[n].0;
    let rest = ((z * f(20) - f(18)) * z + f(16)) * z - f(14);
    let rest = ((rest * z + f(12)) * z - f(10)) * z + f(8);
    let rest = (rest * z - f(6)) * z;
    let first = sum(FACTORIALS[4].0, rest);
    let first = Wide(first.0, first.1 + FACTORIALS[4].1);
    let inner = product(square.0, first.0);
    let low = inner.1 + square.0 * first.1 + square.1 * first.0;
    let half = sum(-0.5, inner.0);
    let low = half.1 + low;
    let outer = product(square.0, half.0);
    let low = outer.1 + square.0 * low + square.1 * half.0;
    let total = sum(1.0, outer.0);
    Wide(total.0, total.1 + low)
}

/// Sine and cosine with an error below 2^-58 of themselves, for most numbers.
#[inline(always)]
fn sin_cos_near(x: f64) -> Option<(Wide, Wide)> {
    let (r, turns) = quarters(x)?;
    let (sin, cos) = (sin_near(r), cos_near(r));
    Some(match turns & 3 {
        0 => (sin, cos),
        1 => (cos, sin.negated()),
        2 => (sin.negated(), cos.negated()),
        _ => (cos.negated(), sin),
    })
}

impl Wide {
    /// The closest number, if an error of `error` of it changes nothing: the
    /// slow way finds the others.
    #[inline(always)]
    fn settled(self, error: f64) -> Option<f64> {
        let error = self.0 * error;
        let (one, other) = (self.0 + (self.1 + error), self.0 + (self.1 - error));
        (one == other).then_some(one)
    }
}

/// More than [`sin_near`] and [`cos_near`] are ever off: 2^-59.3 was the most
/// seen.
const NEAR: f64 = 2.45e-18;

/// Sine and cosine of a finite number.
fn sin_cos_wide(x: Wide) -> (Wide, Wide) {
    let mut turns = 0i64;
    let mut r = x;
    // A second round is needed only when the first quotient is huge.
    // shortcut: past 2^53 the angle keeps no digits; it needs 1200 bits of pi.
    for _ in 0..3 {
        let k = round(r.0 / HALF_PI[0]);
        if k == 0.0 {
            break;
        }
        turns = turns.wrapping_add(k as i64);
        for part in HALF_PI {
            r = r.plus(product(-k, part));
        }
    }
    let square = r.times(r);
    // 1 - z/(a(a+1)) (1 - z/((a+2)(a+3)) (…))
    let series = |start: i32| {
        let mut inner = 1.0;
        for n in (6..12).rev() {
            let a = start + 2 * n;
            inner = 1.0 - inner * square.0 / f64::from(a * (a + 1));
        }
        let mut total = Wide(inner, 0.0);
        for n in (0..6).rev() {
            let a = (start + 2 * n) as usize;
            let term = total
                .times(square)
                .times(INVERSES[a])
                .times(INVERSES[a + 1]);
            total = Wide(1.0, 0.0).plus(term.negated());
        }
        total
    };
    let (sin, cos) = (series(2).times(r), series(1));
    match turns & 3 {
        0 => (sin, cos),
        1 => (cos, sin.negated()),
        2 => (sin.negated(), cos.negated()),
        _ => (cos.negated(), sin),
    }
}

// -------------------------------------------------------------- functions

/// `e^value`.
pub fn exp(value: f64) -> f64 {
    if value.is_nan() {
        return value;
    }
    if value > 710.0 {
        return f64::INFINITY;
    }
    if value < -746.0 {
        return 0.0;
    }
    let (result, k) = exp_wide(Wide(value, 0.0));
    scale(result.round(), k)
}

pub fn expm1(value: f64) -> f64 {
    if value == 0.0 {
        return value;
    }
    if value.is_nan() || abs(value) < 1.0e-9 {
        return value + value * value / 2.0;
    }
    if value > 40.0 {
        return exp(value);
    }
    if value < -40.0 {
        return -1.0;
    }
    small_exp(value).plus(Wide(-1.0, 0.0)).round()
}

/// `e^x` and `e^-x`, for `|x|` up to 40.
fn both_exps(value: f64) -> (Wide, Wide) {
    let up = small_exp(value);
    (up, Wide(1.0, 0.0).over(up))
}

pub fn sinh(value: f64) -> f64 {
    let size = abs(value);
    if value.is_nan() || size < 1.0e-9 {
        return value;
    }
    if size > 40.0 {
        return (half_exp(size)).copysign(value);
    }
    let (up, down) = both_exps(value);
    up.plus(down.negated()).round() / 2.0
}

pub fn cosh(value: f64) -> f64 {
    let size = abs(value);
    if value.is_nan() || size > 40.0 {
        return half_exp(size);
    }
    let (up, down) = both_exps(value);
    up.plus(down).round() / 2.0
}

/// `e^x / 2`, which may fit where `e^x` does not.
fn half_exp(value: f64) -> f64 {
    if value.is_nan() || value > 711.0 {
        return value * f64::INFINITY;
    }
    let (result, k) = exp_wide(Wide(value, 0.0));
    scale(result.round(), k - 1)
}

pub fn tanh(value: f64) -> f64 {
    let size = abs(value);
    if value.is_nan() || size < 1.0e-9 {
        return value;
    }
    if size > 40.0 {
        return 1.0f64.copysign(value);
    }
    let (up, down) = both_exps(value);
    up.plus(down.negated()).over(up.plus(down)).round()
}

/// The answer of every logarithm at the ends of its domain.
fn ln_edge(value: f64) -> Option<f64> {
    if value.is_nan() || value < 0.0 {
        Some(f64::NAN)
    } else if value == 0.0 {
        Some(f64::NEG_INFINITY)
    } else {
        value.is_infinite().then_some(value)
    }
}

/// Natural logarithm.
pub fn ln(value: f64) -> f64 {
    ln_edge(value).unwrap_or_else(|| ln_wide(Wide(value, 0.0)).round())
}

pub fn log2(value: f64) -> f64 {
    ln_edge(value).unwrap_or_else(|| ln_wide(Wide(value, 0.0)).over(LN2).round())
}

pub fn log10(value: f64) -> f64 {
    ln_edge(value).unwrap_or_else(|| ln_wide(Wide(value, 0.0)).over(LN10).round())
}

pub fn log1p(value: f64) -> f64 {
    if abs(value) < 1.0e-9 {
        return value - value * value / 2.0;
    }
    ln_edge(1.0 + value).unwrap_or_else(|| ln_wide(sum(1.0, value)).round())
}

pub fn asinh(value: f64) -> f64 {
    let size = abs(value);
    if !value.is_finite() || size < 1.0e-9 {
        return value;
    }
    let wide = Wide(size, 0.0);
    let log = if size > 1.0e18 {
        ln_wide(wide).plus(LN2)
    } else {
        ln_wide(wide.plus(product(size, size).plus(Wide(1.0, 0.0)).sqrt()))
    };
    log.round().copysign(value)
}

pub fn acosh(value: f64) -> f64 {
    if value.is_nan() || value < 1.0 {
        return f64::NAN;
    }
    if value > 1.0e18 {
        return ln_edge(value).unwrap_or_else(|| ln_wide(Wide(value, 0.0)).plus(LN2).round());
    }
    let root = product(value, value).plus(Wide(-1.0, 0.0)).sqrt();
    ln_wide(root.plus(Wide(value, 0.0))).round()
}

pub fn atanh(value: f64) -> f64 {
    let size = abs(value);
    if value.is_nan() || size > 1.0 {
        return f64::NAN;
    }
    if size == 1.0 {
        return value * f64::INFINITY;
    }
    if size < 1.0e-9 {
        return value;
    }
    ln_wide(sum(1.0, value).over(sum(1.0, -value))).round() / 2.0
}

/// `base^exponent`, with the special cases the language defines.
pub fn pow(base: f64, exponent: f64) -> f64 {
    if exponent == 0.0 {
        return 1.0;
    }
    if exponent.is_nan() || base.is_nan() {
        return f64::NAN;
    }
    if exponent == 1.0 {
        return base;
    }
    let size = abs(base);
    if exponent.is_infinite() {
        if size == 1.0 {
            return f64::NAN;
        }
        return if (size > 1.0) == (exponent > 0.0) {
            f64::INFINITY
        } else {
            0.0
        };
    }
    if exponent == 2.0 {
        return base * base;
    }
    let integral = trunc(exponent) == exponent;
    let odd = integral && abs(exponent) < EXACT_INTEGER_LIMIT && exponent as i64 & 1 == 1;
    let sign = if odd { 1.0f64.copysign(base) } else { 1.0 };
    if size == 0.0 || size.is_infinite() {
        let huge = (size == 0.0) == (exponent < 0.0);
        return sign * if huge { f64::INFINITY } else { 0.0 };
    }
    if base < 0.0 && !integral {
        return f64::NAN;
    }
    // Small whole powers of whole numbers are exact.
    if integral && exponent > 0.0 && exponent <= 53.0 && trunc(size) == size {
        let mut result = 1.0;
        for _ in 0..exponent as u32 {
            result *= size;
            if result > EXACT_INTEGER_LIMIT {
                break;
            }
        }
        if result <= EXACT_INTEGER_LIMIT {
            return sign * result;
        }
    }
    let log = ln_wide(Wide(size, 0.0));
    let rough = log.0 * exponent;
    if rough > 710.0 {
        return sign * f64::INFINITY;
    }
    if rough < -746.0 {
        return sign * 0.0;
    }
    let (result, k) = exp_wide(log.scaled(exponent));
    sign * scale(result.round(), k)
}

/// `a % b` with the sign of the dividend, exactly.
#[inline(always)]
pub fn modulo(left: f64, right: f64) -> f64 {
    // Small integers, which is what loops and hashes take the remainder of.
    let (x, y) = (left as i32, right as i32);
    if y > 0 && f64::from(x) == left && f64::from(y) == right {
        return f64::from(x % y).copysign(left);
    }
    modulo_any(left, right)
}

/// [`modulo`] of everything else, out of the way of the dispatch loop.
#[inline(never)]
fn modulo_any(left: f64, right: f64) -> f64 {
    if right == 0.0 || right.is_nan() || !left.is_finite() {
        return f64::NAN;
    }
    let (a, b) = (abs(left), abs(right));
    if a < b {
        return left;
    }
    let (whole, divisor) = (a as u32, b as u32);
    if f64::from(whole) == a && f64::from(divisor) == b {
        return f64::from(whole % divisor).copysign(left);
    }
    let parts = |value: f64| {
        let bits = value.to_bits();
        let fraction = bits & ((1 << 52) - 1);
        match (bits >> 52) as i32 {
            0 => (fraction, 1),
            exponent => (fraction | (1 << 52), exponent),
        }
    };
    let ((mut rest, high), (divisor, low)) = (parts(a), parts(b));
    let mut shift = high - low;
    rest %= divisor;
    while shift > 0 && rest != 0 {
        let step = shift.min(11);
        rest = (rest << step) % divisor;
        shift -= step;
    }
    scale(rest as f64, low - 1075).copysign(left)
}

pub fn hypot(left: f64, right: f64) -> f64 {
    let largest = abs(left).max(abs(right));
    if largest == 0.0 {
        return 0.0;
    }
    let a = left / largest;
    let b = right / largest;
    largest * sqrt(a * a + b * b)
}

/// Whether an angle is its own sine: too small, or not a number at all.
fn is_tiny(value: f64) -> bool {
    abs(value) < 1.0e-9
}

pub fn sin(value: f64) -> f64 {
    if !value.is_finite() {
        return f64::NAN;
    }
    if is_tiny(value) {
        return value;
    }
    let near = quarters(value).and_then(|(r, turns)| {
        let near = if turns & 1 == 0 {
            sin_near(r)
        } else {
            cos_near(r)
        };
        let near = near.settled(NEAR)?;
        Some(if turns & 2 == 0 { near } else { -near })
    });
    near.unwrap_or_else(|| sin_cos_wide(Wide(value, 0.0)).0.round())
}

pub fn cos(value: f64) -> f64 {
    if !value.is_finite() {
        return f64::NAN;
    }
    let near = quarters(value).and_then(|(r, turns)| {
        let near = if turns & 1 == 0 {
            cos_near(r)
        } else {
            sin_near(r)
        };
        let near = near.settled(NEAR)?;
        Some(if (turns + 1) & 2 == 0 { near } else { -near })
    });
    near.unwrap_or_else(|| sin_cos_wide(Wide(value, 0.0)).1.round())
}

/// `cos` is never exactly zero for a finite `f64`, so this never divides by
/// zero: `tan(PI / 2)` is a huge finite number, as in other engines.
pub fn tan(value: f64) -> f64 {
    if !value.is_finite() {
        return f64::NAN;
    }
    if is_tiny(value) {
        return value;
    }
    let near = sin_cos_near(value).and_then(|(sin, cos)| sin.over(cos).settled(4.0 * NEAR));
    near.unwrap_or_else(|| {
        let (sin, cos) = sin_cos_wide(Wide(value, 0.0));
        sin.over(cos).round()
    })
}

/// `finish` of the angle of the point (x, y), with `x >= 0`, `y > 0` and sizes
/// near 1.
fn angle(y: Wide, x: Wide, finish: impl Fn(Wide) -> Wide) -> f64 {
    let guess = rough_angle(y.0, x.0);
    let near = sin_cos_near(guess).and_then(|trig| {
        // The guess is good to 50 bits, and the step only as much as `trig`.
        finish(turned(y, x, guess, trig)).settled(16.0 * NEAR)
    });
    near.unwrap_or_else(|| {
        let trig = sin_cos_wide(Wide(guess, 0.0));
        finish(turned(y, x, guess, trig)).round()
    })
}

/// The angle to about 50 bits.
fn rough_angle(y: f64, x: f64) -> f64 {
    // Two half angles, then the series.
    let (small, large) = if y > x { (x, y) } else { (y, x) };
    let mut t = small / large;
    for _ in 0..2 {
        t /= 1.0 + sqrt(1.0 + t * t);
    }
    let square = t * t;
    let mut series = 0.0;
    for n in (0..14).rev() {
        series = 1.0 / f64::from(2 * n + 1) - series * square;
    }
    let guess = 4.0 * t * series;
    if y > x { HALF_PI[0] - guess } else { guess }
}

/// A Newton step from `guess`, whose sine and cosine are given.
fn turned(y: Wide, x: Wide, guess: f64, (sin, cos): (Wide, Wide)) -> Wide {
    let across = y.times(cos).plus(x.times(sin).negated());
    let along = x.times(cos).plus(y.times(sin));
    Wide(guess, 0.0).plus(across.over(along))
}

/// Arc tangent.
pub fn atan(value: f64) -> f64 {
    let size = abs(value);
    if value.is_nan() || size < 1.0e-9 {
        return value;
    }
    if size > 1.0e18 {
        return HALF_PI[0].copysign(value);
    }
    angle(Wide(size, 0.0), Wide(1.0, 0.0), |near| near).copysign(value)
}

/// `Math.atan2(y, x)`, quadrant by quadrant (ECMAScript 21.3.2.9).
pub fn atan2(y: f64, x: f64) -> f64 {
    if y.is_nan() || x.is_nan() {
        return f64::NAN;
    }
    let left = x.is_sign_negative();
    let result = if y == 0.0 {
        if left { PI } else { 0.0 }
    } else if x == 0.0 {
        HALF_PI[0]
    } else if y.is_infinite() && x.is_infinite() {
        if left { 0.75 * PI } else { 0.25 * PI }
    } else {
        let ratio = abs(y) / abs(x);
        if ratio > 1.0e18 {
            HALF_PI[0]
        } else if ratio < 1.0e-18 {
            if left { PI } else { ratio }
        } else {
            // The same power of two for both keeps the products in range.
            let e = ((abs(x).to_bits() >> 52) & 0x7ff) as i32 - 1023;
            let place = [y, x].map(|side| Wide(scale(abs(side), -e), 0.0));
            angle(place[0], place[1], |near| from_side(near, left))
        }
    };
    result.copysign(y)
}

/// An angle, or what it leaves of half a turn.
fn from_side(near: Wide, left: bool) -> Wide {
    if !left {
        return near;
    }
    let half = Wide(2.0 * HALF_PI[0], 2.0 * HALF_PI[1]);
    half.plus(near.negated())
}

/// The other side of a right triangle with hypotenuse 1.
fn other_side(value: f64) -> Wide {
    sum(1.0, -value).times(sum(1.0, value)).sqrt()
}

pub fn asin(value: f64) -> f64 {
    let size = abs(value);
    if value.is_nan() || size > 1.0 {
        return f64::NAN;
    }
    if size < 1.0e-9 {
        return value;
    }
    angle(Wide(size, 0.0), other_side(size), |near| near).copysign(value)
}

pub fn acos(value: f64) -> f64 {
    if value.is_nan() || abs(value) > 1.0 {
        return f64::NAN;
    }
    let side = other_side(value);
    if side.0 == 0.0 {
        return if value > 0.0 { 0.0 } else { PI };
    }
    angle(side, Wide(abs(value), 0.0), |near| {
        from_side(near, value < 0.0)
    })
}

/// Cube root.
pub fn cbrt(value: f64) -> f64 {
    if value == 0.0 || !value.is_finite() {
        return value;
    }
    let third = ln_wide(Wide(abs(value), 0.0)).over(Wide(3.0, 0.0));
    let (result, k) = exp_wide(third);
    scale(result.round(), k).copysign(value)
}

/// Exact IEEE-754 floating-point accumulator for `Math.sumPrecise`.
///
/// Stores the exact mathematical sum of all finite `f64` terms as a two's
/// complement fixed-point integer scaled by `2^-1074` (36 limbs = 2304 bits,
/// covering `2^-1074 .. 2^1023` plus 206 guard bits so billions of `f64::MAX`
/// terms never overflow). Rounds once to nearest-even at [`Self::finish`].
pub struct SumPrecise {
    acc: [u64; 36],
    saw_nan: bool,
    saw_pos_inf: bool,
    saw_neg_inf: bool,
    all_neg_zero: bool,
}

impl SumPrecise {
    pub fn new() -> Self {
        Self {
            acc: [0; 36],
            saw_nan: false,
            saw_pos_inf: false,
            saw_neg_inf: false,
            all_neg_zero: true,
        }
    }

    pub fn push(&mut self, x: f64) {
        if x.is_nan() {
            self.saw_nan = true;
            return;
        }
        if x.is_infinite() {
            if x.is_sign_negative() {
                self.saw_neg_inf = true;
            } else {
                self.saw_pos_inf = true;
            }
            return;
        }
        if x == 0.0 {
            if !x.is_sign_negative() {
                self.all_neg_zero = false;
            }
            return;
        }
        self.all_neg_zero = false;
        let bits = x.to_bits();
        let neg = (bits >> 63) != 0;
        let exp = ((bits >> 52) & 0x7ff) as usize;
        let frac = bits & ((1u64 << 52) - 1);
        let (mant, shift) = if exp == 0 {
            (frac, 0usize)
        } else {
            (frac | (1u64 << 52), exp - 1)
        };
        let w = shift / 64;
        let b = shift % 64;
        let lo = mant << b;
        let hi = if b == 0 { 0 } else { mant >> (64 - b) };
        if !neg {
            let (s0, c0) = self.acc[w].overflowing_add(lo);
            self.acc[w] = s0;
            let (s1, c1) = self.acc[w + 1].overflowing_add(hi);
            let (s1, c2) = s1.overflowing_add(u64::from(c0));
            self.acc[w + 1] = s1;
            let mut carry = c1 || c2;
            let mut i = w + 2;
            while carry && i < self.acc.len() {
                let (s, c) = self.acc[i].overflowing_add(1);
                self.acc[i] = s;
                carry = c;
                i += 1;
            }
        } else {
            let (d0, b0) = self.acc[w].overflowing_sub(lo);
            self.acc[w] = d0;
            let (d1, b1) = self.acc[w + 1].overflowing_sub(hi);
            let (d1, b2) = d1.overflowing_sub(u64::from(b0));
            self.acc[w + 1] = d1;
            let mut borrow = b1 || b2;
            let mut i = w + 2;
            while borrow && i < self.acc.len() {
                let (d, br) = self.acc[i].overflowing_sub(1);
                self.acc[i] = d;
                borrow = br;
                i += 1;
            }
        }
    }

    pub fn finish(&self) -> f64 {
        if self.saw_nan || (self.saw_pos_inf && self.saw_neg_inf) {
            return f64::NAN;
        }
        if self.saw_pos_inf {
            return f64::INFINITY;
        }
        if self.saw_neg_inf {
            return f64::NEG_INFINITY;
        }
        let mut mag = self.acc;
        let neg = (mag[mag.len() - 1] >> 63) != 0;
        if neg {
            let mut carry = true;
            for limb in &mut mag {
                let (v, c) = (!*limb).overflowing_add(u64::from(carry));
                *limb = v;
                carry = c;
            }
        }
        let mut top_limb = mag.len();
        while top_limb > 0 && mag[top_limb - 1] == 0 {
            top_limb -= 1;
        }
        if top_limb == 0 {
            return if self.all_neg_zero { -0.0 } else { 0.0 };
        }
        let lead = mag[top_limb - 1];
        let top_bit = (top_limb - 1) * 64 + (63 - lead.leading_zeros() as usize);
        let sign = u64::from(neg) << 63;

        // Subnormal result: top_bit < 52 => exact in `mag[0]`!
        if top_bit < 52 {
            return f64::from_bits(sign | mag[0]);
        }
        // Extract 53-bit significand with MSB at bit 52 (shift = top_bit - 52).
        let shift = top_bit - 52;
        let sw = shift / 64;
        let sb = shift % 64;
        let mut sig = if sb == 0 {
            mag[sw]
        } else {
            let hi = mag.get(sw + 1).copied().unwrap_or(0);
            (mag[sw] >> sb) | (hi << (64 - sb))
        };
        // Round-to-nearest-even from bit `shift - 1` (round) and bits `< shift - 1` (sticky).
        let (round, sticky) = if shift == 0 {
            (false, false)
        } else {
            let rbit = shift - 1;
            let round = ((mag[rbit / 64] >> (rbit % 64)) & 1) != 0;
            let mut sticky = (mag[rbit / 64] & ((1u64 << (rbit % 64)) - 1)) != 0;
            if !sticky {
                for &limb in &mag[..rbit / 64] {
                    if limb != 0 {
                        sticky = true;
                        break;
                    }
                }
            }
            (round, sticky)
        };
        let mut exp = shift + 1; // biased exponent (1 => 2^-1022)
        if round && (sticky || (sig & 1) != 0) {
            sig += 1;
            if sig == (1u64 << 53) {
                sig >>= 1;
                exp += 1;
            }
        }
        if exp >= 0x7ff {
            return f64::from_bits(sign | (0x7ffu64 << 52));
        }
        f64::from_bits(sign | ((exp as u64) << 52) | (sig & ((1u64 << 52) - 1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        abs(a - b) <= 1.0e-9 * (1.0 + abs(b))
    }

    #[test]
    fn integer_rounding() {
        assert_eq!(trunc(3.7), 3.0);
        assert_eq!(trunc(-3.7), -3.0);
        assert_eq!(floor(-0.5), -1.0);
        assert_eq!(ceil(-0.5), -0.0);
        assert_eq!(round(2.5), 3.0);
        assert_eq!(round(-2.5), -2.0);
        assert_eq!(floor(1.0e30), 1.0e30);
    }

    #[test]
    fn square_roots() {
        assert!(close(sqrt(9.0), 3.0));
        assert!(close(sqrt(2.0), core::f64::consts::SQRT_2));
        assert!(close(sqrt(0.25), 0.5));
        assert!(sqrt(-1.0).is_nan());
    }

    #[test]
    fn inverse_trigonometry_and_roots() {
        use core::f64::consts::{FRAC_PI_2, FRAC_PI_4};
        assert!(close(atan(1.0), FRAC_PI_4));
        assert!(close(atan(-1.0e9), -FRAC_PI_2 + 1.0e-9));
        assert!(close(atan2(1.0, -1.0), 3.0 * FRAC_PI_4));
        assert!(close(atan2(-1.0, -1.0), -3.0 * FRAC_PI_4));
        assert_eq!(atan2(0.0, -0.0), PI);
        assert!(atan2(-0.0, 1.0).is_sign_negative());
        assert!(close(asin(0.5), PI / 6.0));
        assert!(close(acos(0.5), PI / 3.0));
        assert!(asin(2.0).is_nan());
        assert!(close(sin(PI / 6.0), 0.5));
        assert!(close(tan(FRAC_PI_4), 1.0));
        assert!(tan(FRAC_PI_2).is_finite());
        assert_eq!(cbrt(27.0), 3.0);
        assert_eq!(cbrt(-8.0), -2.0);
        assert_eq!(log2(8.0), 3.0);
        assert_eq!(log10(1000.0), 3.0);
        assert!(close(log2(5.0), 2.321_928_094_887_362));
        assert!(close(hypot(3.0, 4.0), 5.0));
    }

    /// Numbers of every size up to `most`, some of them near multiples of pi/4.
    fn sample(most: i32, mut each: impl FnMut(f64)) {
        let mut seed = 0x1234_5678_9abc_def1u64;
        for n in 0..400_000u32 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let part = (seed >> 12) as f64 * pow2(-52);
            let sign = if seed & 1 == 0 { 1.0 } else { -1.0 };
            let size = scale(1.0 + part, (seed >> 2 & 31) as i32 % (most + 28) - 27);
            each(sign * size);
            if n % 16 == 0 && most > 5 {
                let near = f64::from(n / 16) * core::f64::consts::FRAC_PI_4;
                each(sign * near);
                each(near + part * 1.0e-6);
            }
        }
    }

    #[test]
    fn the_quick_way_gives_what_the_long_one_does() {
        let (mut all, mut slow, mut most) = (0, 0, 0.0f64);
        sample(21, |x| {
            let (s, c) = sin_cos_wide(Wide(x, 0.0));
            if !is_tiny(x) {
                assert_eq!(sin(x).to_bits(), s.round().to_bits(), "sin {x:e}");
                assert_eq!(tan(x).to_bits(), s.over(c).round().to_bits(), "tan {x:e}");
            }
            assert_eq!(cos(x).to_bits(), c.round().to_bits(), "cos {x:e}");
            all += 1;
            if let Some((sin, cos)) = sin_cos_near(x) {
                let off = |near: Wide, far: Wide| {
                    let rest = near.plus(far.negated());
                    abs(rest.round() / far.0)
                };
                most = most.max(off(sin, s)).max(off(cos, c));
            }
            let near = quarters(x).and_then(|(r, _)| {
                sin_near(r).settled(NEAR)?;
                cos_near(r).settled(NEAR)
            });
            slow += i32::from(near.is_none());
        });
        assert!(most < NEAR * 0.6, "off by {most:e}");
        // Most have to go the quick way for it to be one.
        assert!(slow * 4 < all, "{slow} of {all}");
        sample(3, |x| {
            let size = abs(x);
            if size > 1.0e-9 {
                let (y, one) = (Wide(size, 0.0), Wide(1.0, 0.0));
                let guess = rough_angle(size, 1.0);
                let long = turned(y, one, guess, sin_cos_wide(Wide(guess, 0.0)));
                let long = long.round().copysign(x);
                assert_eq!(atan(x).to_bits(), long.to_bits(), "atan {x:e}");
            }
        });
    }

    #[test]
    fn square_root_is_correctly_rounded() {
        // `std` is available in tests: compare with the hardware square root.
        let values: [f64; 7] = [
            2.0,
            0.5,
            1.173_611_111_111_111_2,
            1.0e300,
            1.0e-300,
            5.0e-324,
            169.0,
        ];
        for value in values {
            assert_eq!(
                sqrt_by_hand(value).to_bits(),
                value.sqrt().to_bits(),
                "sqrt({value})"
            );
        }
        assert!(sqrt(-1.0).is_nan());
        assert_eq!(sqrt(f64::INFINITY), f64::INFINITY);
    }

    #[test]
    fn exponentials_and_logarithms() {
        assert!(close(exp(0.0), 1.0));
        assert!(close(exp(1.0), core::f64::consts::E));
        assert!(close(ln(1.0), 0.0));
        assert!(close(ln(core::f64::consts::E), 1.0));
        assert!(close(ln(exp(5.0)), 5.0));
        assert_eq!(ln(0.0), f64::NEG_INFINITY);
        assert!(ln(-1.0).is_nan());
    }

    #[test]
    fn powers() {
        assert_eq!(pow(2.0, 10.0), 1024.0);
        assert_eq!(pow(2.0, -2.0), 0.25);
        assert_eq!(pow(-2.0, 3.0), -8.0);
        assert!(pow(-2.0, 0.5).is_nan());
        assert!(close(pow(9.0, 0.5), 3.0));
        assert_eq!(pow(0.0, 0.0), 1.0);
    }

    #[test]
    fn remainders_and_hypotenuses() {
        assert_eq!(modulo(5.0, 3.0), 2.0);
        assert_eq!(modulo(-5.0, 3.0), -2.0);
        assert!(modulo(1.0, 0.0).is_nan());
        assert!(close(hypot(3.0, 4.0), 5.0));
    }

    #[test]
    fn trigonometry() {
        assert!(close(sin(0.0), 0.0));
        assert!(close(sin(PI / 2.0), 1.0));
        assert!(close(cos(0.0), 1.0));
        assert!(close(cos(PI), -1.0));
    }
}
