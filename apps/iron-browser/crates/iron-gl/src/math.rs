//! The `f32` functions `core` lacks. Precision is that of GLSL `mediump` or
//! better.

pub fn floor(x: f32) -> f32 {
    // Above 2^23 every float is already whole (this also passes NaN through).
    if !(x.abs() < 8_388_608.0) {
        return x;
    }
    let t = x as i32 as f32;
    if t > x { t - 1.0 } else { t }
}

pub fn ceil(x: f32) -> f32 {
    -floor(-x)
}

pub fn trunc(x: f32) -> f32 {
    if x < 0.0 { ceil(x) } else { floor(x) }
}

pub fn sqrt(x: f32) -> f32 {
    if !(x > 0.0) || x == f32::INFINITY {
        return if x < 0.0 { f32::NAN } else { x };
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1fbd_1df5);
    y = 0.5 * (y + x / y);
    y = 0.5 * (y + x / y);
    0.5 * (y + x / y)
}

pub fn exp2(x: f32) -> f32 {
    if x >= 128.0 {
        return f32::INFINITY;
    }
    if !(x > -126.0) {
        return if x.is_nan() { x } else { 0.0 };
    }
    let whole = floor(x + 0.5);
    let f = (x - whole) * core::f32::consts::LN_2;
    let p = 1.0
        + f * (1.0
            + f * (0.5 + f * (1.0 / 6.0 + f * (1.0 / 24.0 + f * (1.0 / 120.0 + f / 720.0)))));
    p * f32::from_bits(((whole as i32 + 127) as u32) << 23)
}

pub fn log2(x: f32) -> f32 {
    if !(x > 0.0) || x == f32::INFINITY {
        return if x == 0.0 {
            f32::NEG_INFINITY
        } else if x > 0.0 {
            x
        } else {
            f32::NAN
        };
    }
    let bits = x.to_bits();
    let mut e = (bits >> 23) as i32 - 127;
    let mut m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    if m > core::f32::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let ln = 2.0 * t * (1.0 + t2 * (1.0 / 3.0 + t2 * (0.2 + t2 * (1.0 / 7.0 + t2 / 9.0))));
    e as f32 + ln * core::f32::consts::LOG2_E
}

pub fn pow(x: f32, y: f32) -> f32 {
    if x == 0.0 {
        return if y == 0.0 { 1.0 } else { 0.0 };
    }
    exp2(y * log2(x))
}

pub fn sin(x: f32) -> f32 {
    use core::f64::consts::PI;
    if !x.is_finite() {
        return f32::NAN;
    }
    // Reduced in f64 so that large angles (running time) stay smooth.
    let x = f64::from(x);
    let turns = x / (2.0 * PI);
    let mut r = (x - (turns + if turns < 0.0 { -0.5 } else { 0.5 }) as i64 as f64 * 2.0 * PI) as f32;
    let half = core::f32::consts::FRAC_PI_2;
    if r > half {
        r = core::f32::consts::PI - r;
    } else if r < -half {
        r = -core::f32::consts::PI - r;
    }
    let r2 = r * r;
    r * (1.0
        + r2 * (-1.0 / 6.0
            + r2 * (1.0 / 120.0
                + r2 * (-1.0 / 5040.0 + r2 * (1.0 / 362_880.0 - r2 / 39_916_800.0)))))
}

pub fn cos(x: f32) -> f32 {
    sin((f64::from(x) + core::f64::consts::FRAC_PI_2) as f32)
}

pub fn atan(x: f32) -> f32 {
    let a = x.abs();
    let (mut z, mut base) = if a > 1.0 {
        (-1.0 / a, core::f32::consts::FRAC_PI_2)
    } else {
        (a, 0.0)
    };
    // tan(pi/8)
    if z.abs() > 0.414_213_56 {
        let k = if z > 0.0 { 1.0 } else { -1.0 };
        z = (z - k) / (1.0 + k * z);
        base += k * core::f32::consts::FRAC_PI_4;
    }
    let z2 = z * z;
    let p = z
        * (1.0
            + z2 * (-1.0 / 3.0
                + z2 * (0.2 + z2 * (-1.0 / 7.0 + z2 * (1.0 / 9.0 - z2 / 11.0)))));
    let r = base + p;
    if x < 0.0 { -r } else { r }
}

pub fn atan2(y: f32, x: f32) -> f32 {
    use core::f32::consts::{FRAC_PI_2, PI};
    if x > 0.0 {
        atan(y / x)
    } else if x < 0.0 {
        atan(y / x) + if y < 0.0 { -PI } else { PI }
    } else if y > 0.0 {
        FRAC_PI_2
    } else if y < 0.0 {
        -FRAC_PI_2
    } else {
        0.0
    }
}

pub fn asin(x: f32) -> f32 {
    atan2(x, sqrt((1.0 - x * x).max(0.0)))
}

pub fn acos(x: f32) -> f32 {
    atan2(sqrt((1.0 - x * x).max(0.0)), x)
}
