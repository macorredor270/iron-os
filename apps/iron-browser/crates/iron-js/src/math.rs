//! Floating-point maths written from scratch: `core` has no `sqrt`, `exp` or
//! `ln`, and the engine may not depend on `std` or `libm`.
//!
//! Accuracy target is a few units in the last place, which is what a browser
//! needs to lay out a page and run ordinary scripts. It is not a correctly
//! rounded library and does not claim to be.

const LN2: f64 = 0.693_147_180_559_945_3;
const SQRT2: f64 = 1.414_213_562_373_095_1;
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

/// Square root by Newton iteration.
pub fn sqrt(value: f64) -> f64 {
    if value.is_nan() || value < 0.0 {
        return f64::NAN;
    }
    if value == 0.0 || value.is_infinite() {
        return value;
    }
    let mut guess = if value >= 1.0 { value } else { 1.0 };
    for _ in 0..64 {
        let next = 0.5 * (guess + value / guess);
        if abs(next - guess) <= 1.0e-15 * guess {
            return next;
        }
        guess = next;
    }
    guess
}

/// `2^exponent` for integers, without overflow games.
fn pow2(exponent: i32) -> f64 {
    if exponent > 1023 {
        return f64::INFINITY;
    }
    if exponent < -1074 {
        return 0.0;
    }
    let mut result = 1.0f64;
    let mut remaining = exponent;
    let mut factor = 2.0f64;
    while remaining != 0 {
        if remaining & 1 == 1 {
            result *= factor;
        }
        factor *= factor;
        remaining >>= 1;
    }
    result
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

pub fn tan(value: f64) -> f64 {
    let cosine = cos(value);
    if cosine == 0.0 {
        return f64::NAN;
    }
    sin(value) / cosine
}

pub fn sqrt2() -> f64 {
    SQRT2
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
        assert!(close(sqrt(2.0), SQRT2));
        assert!(close(sqrt(0.25), 0.5));
        assert!(sqrt(-1.0).is_nan());
    }

    #[test]
    fn exponentials_and_logarithms() {
        assert!(close(exp(0.0), 1.0));
        assert!(close(exp(1.0), 2.718_281_828_459_045));
        assert!(close(ln(1.0), 0.0));
        assert!(close(ln(2.718_281_828_459_045), 1.0));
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
