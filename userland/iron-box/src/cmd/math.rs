//! Elementary functions for `awk`: `core` has none without a libm.

const LN2_HI: f64 = 6.931_471_803_691_238e-1;
const LN2_LO: f64 = 1.908_214_929_270_587_7e-10;
const PI_2: f64 = core::f64::consts::FRAC_PI_2;

fn round(x: f64) -> f64 {
    let whole = (x.abs() + 0.5) as i64 as f64;
    if x < 0.0 { -whole } else { whole }
}

/// 2 to the power `k`, by steps so that extreme exponents do not wrap.
fn scale(mut x: f64, mut k: i64) -> f64 {
    let power = |k: i64| f64::from_bits(((k + 1023) as u64) << 52);
    while k > 1000 {
        x *= power(1000);
        k -= 1000;
    }
    while k < -1000 {
        x *= power(-1000);
        k += 1000;
    }
    x * power(k)
}

pub fn sqrt(x: f64) -> f64 {
    if x < 0.0 || x.is_nan() {
        return f64::NAN;
    }
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let mut y = f64::from_bits((x.to_bits() >> 1) + (511 << 52) + (1 << 51));
    for _ in 0..6 {
        y = 0.5 * (y + x / y);
    }
    y
}

pub fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x > 709.8 {
        return f64::INFINITY;
    }
    if x < -745.2 {
        return 0.0;
    }
    let k = round(x / core::f64::consts::LN_2);
    let r = x - k * LN2_HI - k * LN2_LO;
    let mut sum = 1.0;
    for n in (1..=16).rev() {
        sum = 1.0 + sum * r / f64::from(n);
    }
    scale(sum, k as i64)
}

pub fn ln(x: f64) -> f64 {
    if x < 0.0 || x.is_nan() {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if !x.is_finite() {
        return x;
    }
    // Subnormals are brought into range first.
    let (x, shift) = if x < f64::MIN_POSITIVE {
        (x * 18_014_398_509_481_984.0, -54)
    } else {
        (x, 0)
    };
    let mut k = ((x.to_bits() >> 52) & 0x7ff) as i64 - 1023 + shift;
    let mut m = f64::from_bits((x.to_bits() & ((1 << 52) - 1)) | (1023 << 52));
    if m > core::f64::consts::SQRT_2 {
        m *= 0.5;
        k += 1;
    }
    let s = (m - 1.0) / (m + 1.0);
    let square = s * s;
    let mut sum = 0.0;
    for n in (0..14).rev() {
        sum = sum * square + 1.0 / f64::from(2 * n + 1);
    }
    let k = k as f64;
    k * LN2_HI + (2.0 * s * sum + k * LN2_LO)
}

/// Sine and cosine.
pub fn sin_cos(x: f64) -> (f64, f64) {
    if !x.is_finite() {
        return (f64::NAN, f64::NAN);
    }
    let k = round(x / PI_2);
    // pi/2 in three parts keeps the remainder exact for ordinary angles.
    let r = x
        - k * 1.570_796_326_734_125_6
        - k * 6.077_100_506_303_966e-11
        - k * 2.022_266_248_795_950_7e-21;
    let square = r * r;
    let (mut sin, mut cos) = (1.0, 1.0);
    for n in (1..=10).rev() {
        let n = f64::from(n);
        sin = 1.0 - sin * square / ((2.0 * n) * (2.0 * n + 1.0));
        cos = 1.0 - cos * square / ((2.0 * n - 1.0) * (2.0 * n));
    }
    let sin = sin * r;
    match (k as i64).rem_euclid(4) {
        0 => (sin, cos),
        1 => (cos, -sin),
        2 => (-sin, -cos),
        _ => (-cos, sin),
    }
}

fn atan(x: f64) -> f64 {
    if x < 0.0 {
        return -atan(-x);
    }
    if x > 1.0 {
        return PI_2 - atan(1.0 / x);
    }
    // Two halvings leave an angle small enough for a short series.
    let half = |x: f64| x / (1.0 + sqrt(1.0 + x * x));
    let y = half(half(x));
    let square = y * y;
    let mut sum = 0.0;
    for n in (0..14).rev() {
        sum = 1.0 / f64::from(2 * n + 1) - sum * square;
    }
    4.0 * y * sum
}

pub fn atan2(y: f64, x: f64) -> f64 {
    let pi = core::f64::consts::PI;
    if x > 0.0 {
        atan(y / x)
    } else if x < 0.0 {
        atan(y / x) + if y < 0.0 { -pi } else { pi }
    } else if y > 0.0 {
        PI_2
    } else if y < 0.0 {
        -PI_2
    } else {
        0.0
    }
}

pub fn pow(a: f64, b: f64) -> f64 {
    if b % 1.0 == 0.0 && b.abs() <= 1024.0 {
        let mut result = 1.0;
        let (mut base, mut n) = (a, b.abs() as u32);
        while n > 0 {
            if n & 1 == 1 {
                result *= base;
            }
            base *= base;
            n >>= 1;
        }
        return if b < 0.0 { 1.0 / result } else { result };
    }
    exp(b * ln(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_to_the_real_ones() {
        let near = |got: f64, want: f64| {
            assert!(
                (got - want).abs() <= want.abs() * 1e-14 + 1e-15,
                "{got} {want}"
            );
        };
        for i in 1..400 {
            let x = f64::from(i) * 0.37 - 50.0;
            near(exp(x / 4.0), (x / 4.0).exp());
            near(sin_cos(x).0, x.sin());
            near(sin_cos(x).1, x.cos());
            near(atan2(x, 3.0), x.atan2(3.0));
            near(atan2(1.0, -x.abs()), 1f64.atan2(-x.abs()));
            near(sqrt(x.abs()), x.abs().sqrt());
            near(ln(x.abs()), x.abs().ln());
            near(pow(x.abs(), 1.5), x.abs().powf(1.5));
        }
    }
}
