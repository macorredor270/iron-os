//! Floating-point functions missing from `core` (no libm): square root,
//! sine/cosine and atan2, accurate enough for rasterizing vector images.

use core::f64::consts::PI;

/// Largest integer ≤ `x` (values beyond ±2⁵² are already integers).
pub fn floor(x: f64) -> f64 {
    if !x.is_finite() || x.abs() >= 4_503_599_627_370_496.0 {
        return x;
    }
    let t = x as i64 as f64;
    if t > x { t - 1.0 } else { t }
}

pub fn ceil(x: f64) -> f64 {
    -floor(-x)
}

/// Nearest integer, halves away from zero.
pub fn round(x: f64) -> f64 {
    if x < 0.0 {
        -floor(-x + 0.5)
    } else {
        floor(x + 0.5)
    }
}

pub fn sqrt(x: f64) -> f64 {
    if x <= 0.0 || x.is_nan() {
        return 0.0;
    }
    // Newton's method from an exponent-halving first guess.
    let mut r = f64::from_bits((x.to_bits() >> 1) + (1023u64 << 51));
    for _ in 0..6 {
        r = 0.5 * (r + x / r);
    }
    r
}

/// `x` reduced to [-π, π].
fn reduce(x: f64) -> f64 {
    let tau = 2.0 * PI;
    let mut x = x % tau;
    if x > PI {
        x -= tau;
    } else if x < -PI {
        x += tau;
    }
    x
}

pub fn sin(x: f64) -> f64 {
    let x = reduce(x);
    let x2 = x * x;
    let (mut term, mut sum) = (x, x);
    for n in 1..14 {
        term *= -x2 / ((2 * n) * (2 * n + 1)) as f64;
        sum += term;
    }
    sum
}

pub fn cos(x: f64) -> f64 {
    sin(x + PI / 2.0)
}

pub fn atan2(y: f64, x: f64) -> f64 {
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    // atan on [0, 1] by series after halving the angle twice.
    let atan = |t: f64| -> f64 {
        // atan(t) = 2 atan(t / (1 + sqrt(1 + t²))), twice: |t| ≤ 0.2.
        let mut t = t;
        let mut k = 1.0;
        for _ in 0..2 {
            t /= 1.0 + sqrt(1.0 + t * t);
            k *= 2.0;
        }
        let t2 = t * t;
        let (mut term, mut sum) = (t, t);
        for n in 1..12 {
            term *= -t2;
            sum += term / (2 * n + 1) as f64;
        }
        k * sum
    };
    let (ax, ay) = (x.abs(), y.abs());
    let base = if ay <= ax {
        atan(ay / ax)
    } else {
        PI / 2.0 - atan(ax / ay)
    };
    let a = if x < 0.0 { PI - base } else { base };
    if y < 0.0 { -a } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_match_known_values() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(sqrt(2.0), core::f64::consts::SQRT_2));
        assert!(close(sqrt(1e6), 1000.0));
        assert!(close(sin(PI / 6.0), 0.5));
        assert!(close(cos(PI / 3.0), 0.5));
        assert!(close(cos(10.0), -0.839_071_529_076_452_4));
        assert!(close(atan2(1.0, 1.0), PI / 4.0));
        assert!(close(atan2(1.0, -1.0), 3.0 * PI / 4.0));
        assert!(close(atan2(-2.0, -0.5), -1.815_774_989_921_761));
        assert_eq!(
            (floor(-1.5), ceil(-1.5), round(-1.5), round(2.5)),
            (-2.0, -1.0, -2.0, 3.0)
        );
        assert_eq!((floor(3.0), ceil(3.2), round(0.49)), (3.0, 4.0, 0.0));
    }
}
