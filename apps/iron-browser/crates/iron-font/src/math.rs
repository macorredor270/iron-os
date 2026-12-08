//! The few float functions the rasterizer needs; `core` has none of them.

pub const PI: f32 = core::f32::consts::PI;

pub fn floor(x: f32) -> f32 {
    let t = x as i32 as f32;
    if t > x { t - 1.0 } else { t }
}

pub fn ceil(x: f32) -> f32 {
    let t = x as i32 as f32;
    if t < x { t + 1.0 } else { t }
}

/// Square root: bit-level first guess, then three Newton steps (relative
/// error well below what an 8-bit alpha can show).
pub fn sqrt(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut y = f32::from_bits((x.to_bits() >> 1) + 0x1fbd_1df5);
    for _ in 0..3 {
        y = 0.5 * (y + x / y);
    }
    y
}

/// Sine for any angle in radians (range reduction, then a Taylor series).
pub fn sin(x: f32) -> f32 {
    let turns = floor(x / (2.0 * PI) + 0.5);
    let x = x - turns * 2.0 * PI;
    let x2 = x * x;
    x * (1.0
        - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0 * (1.0 - x2 / 110.0)))))
}

pub fn cos(x: f32) -> f32 {
    sin(x + PI / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_are_accurate() {
        for &v in &[0.0001f32, 0.5, 2.0, 9.0, 1234.5] {
            assert!((sqrt(v) * sqrt(v) - v).abs() <= v * 1e-5);
        }
        for i in -20..=20 {
            let a = i as f32 * 0.4;
            let (s, c) = (sin(a), cos(a));
            assert!((s * s + c * c - 1.0).abs() < 1e-4, "{a}");
        }
        assert!((sin(PI / 6.0) - 0.5).abs() < 1e-5);
        assert_eq!(floor(-0.5), -1.0);
        assert_eq!(ceil(0.25), 1.0);
    }
}
