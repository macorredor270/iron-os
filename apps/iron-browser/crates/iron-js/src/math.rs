//! Floating-point maths written from scratch: `core` has no `sqrt`, `exp` or
//! `ln`, and the engine may not depend on `std` or `libm`.
//!
//! Accuracy target is a few units in the last place, which is what a browser
//! needs to lay out a page and run ordinary scripts. It is not a correctly
//! rounded library and does not claim to be.

const LN2: f64 = core::f64::consts::LN_2;
const PI: f64 = core::f64::consts::PI;

/// Largest integer that an `f64` represents exactly.
const EXACT_INTEGER_LIMIT: f64 = 9_007_199_254_740_992.0;

pub fn abs(value: f64) -> f64 {
    if value < 0.0 { -value } else { value }
}

/// Round towards zero.
pub fn trunc(value: f64) -> f64 {
    if value.is_nan() || value.is_infinite() || abs(value) >= EXACT_INTEGER_LIMIT {
        return value;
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
    if value.is_nan() || value.is_infinite() || abs(value) >= EXACT_INTEGER_LIMIT {
        return value;
    }
    let result = floor(value + 0.5);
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
pub fn sqrt(value: f64) -> f64 {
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

/// `e^value`.
pub fn exp(value: f64) -> f64 {
    if value.is_nan() {
        return f64::NAN;
    }
    if value == f64::INFINITY {
        return f64::INFINITY;
    }
    if value == f64::NEG_INFINITY {
        return 0.0;
    }
    if value > 709.0 {
        return f64::INFINITY;
    }
    if value < -745.0 {
        return 0.0;
    }
    let scaled = value / LN2;
    let k = round(scaled);
    let remainder = value - k * LN2;
    // Taylor series for the small remainder.
    let mut term = 1.0f64;
    let mut sum = 1.0f64;
    for n in 1..24 {
        term *= remainder / n as f64;
        sum += term;
    }
    sum * pow2(k as i32)
}

/// Natural logarithm.
pub fn ln(value: f64) -> f64 {
    if value.is_nan() || value < 0.0 {
        return f64::NAN;
    }
    if value == 0.0 {
        return f64::NEG_INFINITY;
    }
    if value == f64::INFINITY {
        return f64::INFINITY;
    }
    let mut mantissa = value;
    let mut exponent = 0i32;
    while mantissa >= 2.0 {
        mantissa *= 0.5;
        exponent += 1;
    }
    while mantissa < 1.0 {
        mantissa *= 2.0;
        exponent -= 1;
    }
    // ln(m) = 2 * atanh((m - 1) / (m + 1))
    let z = (mantissa - 1.0) / (mantissa + 1.0);
    let z2 = z * z;
    let mut term = z;
    let mut sum = z;
    for n in 1..20 {
        term *= z2;
        sum += term / (2 * n + 1) as f64;
    }
    2.0 * sum + exponent as f64 * LN2
}

/// `base^exponent`, with the special cases the language defines.
pub fn pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() {
        return f64::NAN;
    }
    if exponent == 0.0 {
        return 1.0;
    }
    if base.is_nan() {
        return f64::NAN;
    }
    if exponent == 1.0 {
        return base;
    }
    if exponent == f64::INFINITY {
        let magnitude = abs(base);
        return if magnitude > 1.0 {
            f64::INFINITY
        } else if magnitude < 1.0 {
            0.0
        } else {
            f64::NAN
        };
    }
    if exponent == f64::NEG_INFINITY {
        let magnitude = abs(base);
        return if magnitude > 1.0 {
            0.0
        } else if magnitude < 1.0 {
            f64::INFINITY
        } else {
            f64::NAN
        };
    }
    if base == 0.0 {
        return if exponent > 0.0 { 0.0 } else { f64::INFINITY };
    }
    let integral_exponent = trunc(exponent) == exponent && abs(exponent) <= 1024.0;
    if integral_exponent {
        let mut result = 1.0f64;
        let mut factor = base;
        let mut remaining = abs(exponent) as i64;
        while remaining > 0 {
            if remaining & 1 == 1 {
                result *= factor;
            }
            factor *= factor;
            remaining >>= 1;
        }
        return if exponent < 0.0 { 1.0 / result } else { result };
    }
    if base < 0.0 {
        return f64::NAN;
    }
    exp(exponent * ln(base))
}

/// `a % b` with the sign of the dividend.
pub fn modulo(left: f64, right: f64) -> f64 {
    if right == 0.0 || left.is_nan() || right.is_nan() || left.is_infinite() {
        return f64::NAN;
    }
    if right.is_infinite() {
        return left;
    }
    left - trunc(left / right) * right
}

pub fn hypot(left: f64, right: f64) -> f64 {
    let largest = if abs(left) > abs(right) {
        abs(left)
    } else {
        abs(right)
    };
    if largest == 0.0 {
        return 0.0;
    }
    let a = left / largest;
    let b = right / largest;
    largest * sqrt(a * a + b * b)
}

pub fn sin(value: f64) -> f64 {
    if value.is_nan() || value.is_infinite() {
        return f64::NAN;
    }
    let turns = round(value / (2.0 * PI));
    let x = value - turns * 2.0 * PI;
    let mut term = x;
    let mut sum = x;
    let mut n = 1;
    while n < 18 {
        term *= -x * x / (((2 * n) * (2 * n + 1)) as f64);
        sum += term;
        n += 1;
    }
    sum
}

pub fn cos(value: f64) -> f64 {
    sin(value + PI / 2.0)
}

/// `cos` is never exactly zero for a finite `f64`, so this never divides by
/// zero: `tan(PI / 2)` is a huge finite number, as in other engines.
pub fn tan(value: f64) -> f64 {
    sin(value) / cos(value)
}

/// Arc tangent: reflection to [0, 1], two half-angle reductions to
/// |x| <= tan(PI / 16), then the alternating Taylor series.
pub fn atan(value: f64) -> f64 {
    if value.is_nan() {
        return f64::NAN;
    }
    if value < 0.0 {
        return -atan(-value);
    }
    if value > 1.0 {
        return PI / 2.0 - atan(1.0 / value);
    }
    let mut x = value;
    for _ in 0..2 {
        x /= 1.0 + sqrt(1.0 + x * x);
    }
    let square = x * x;
    let mut power = x;
    let mut sum = x;
    let mut n = 1;
    while n < 30 {
        power *= -square;
        sum += power / (2 * n + 1) as f64;
        n += 1;
    }
    4.0 * sum
}

/// `Math.atan2(y, x)`, quadrant by quadrant (ECMAScript 21.3.2.9).
pub fn atan2(y: f64, x: f64) -> f64 {
    if y.is_nan() || x.is_nan() {
        return f64::NAN;
    }
    let sign = if y.is_sign_negative() { -1.0 } else { 1.0 };
    if y == 0.0 {
        return if x > 0.0 || (x == 0.0 && x.is_sign_positive()) {
            y
        } else {
            sign * PI
        };
    }
    if x == 0.0 {
        return sign * PI / 2.0;
    }
    if y.is_infinite() {
        return sign
            * if x.is_infinite() {
                if x > 0.0 { PI / 4.0 } else { 3.0 * PI / 4.0 }
            } else {
                PI / 2.0
            };
    }
    if x.is_infinite() {
        return if x > 0.0 { sign * 0.0 } else { sign * PI };
    }
    let angle = atan(y / x);
    if x > 0.0 { angle } else { angle + sign * PI }
}

pub fn asin(value: f64) -> f64 {
    if !(-1.0..=1.0).contains(&value) {
        return f64::NAN;
    }
    atan2(value, sqrt(1.0 - value * value))
}

pub fn acos(value: f64) -> f64 {
    if !(-1.0..=1.0).contains(&value) {
        return f64::NAN;
    }
    atan2(sqrt(1.0 - value * value), value)
}

/// Cube root, exact sign, refined with one Newton step.
pub fn cbrt(value: f64) -> f64 {
    if value == 0.0 || value.is_nan() || value.is_infinite() {
        return value;
    }
    let a = abs(value);
    let mut root = pow(a, 1.0 / 3.0);
    root -= (root * root * root - a) / (3.0 * root * root);
    if value < 0.0 { -root } else { root }
}

/// Logarithm in `base`, snapped to the integer when `base^n` is exact
/// (`log2(8)` is 3, not 2.9999999999999996).
pub fn log_base(value: f64, base: f64) -> f64 {
    let result = ln(value) / ln(base);
    let nearest = round(result);
    if result.is_finite() && abs(result - nearest) < 1.0e-9 && pow(base, nearest) == value {
        nearest
    } else {
        result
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
        assert_eq!(log_base(8.0, 2.0), 3.0);
        assert_eq!(log_base(1000.0, 10.0), 3.0);
        assert!(close(log_base(5.0, 2.0), 2.321_928_094_887_362));
        assert!(close(hypot(3.0, 4.0), 5.0));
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
                sqrt(value).to_bits(),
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
