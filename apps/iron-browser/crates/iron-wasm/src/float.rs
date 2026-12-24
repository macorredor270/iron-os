//! The float operations `core` lacks, with WebAssembly semantics.

pub(crate) fn trunc(x: f64) -> f64 {
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
    if x.is_nan() {
        x + x // quiets a signalling NaN
    } else if exp >= 52 {
        x
    } else if exp < 0 {
        f64::from_bits(bits & (1 << 63))
    } else {
        f64::from_bits(bits & !((1u64 << (52 - exp)) - 1))
    }
}

pub(crate) fn floor(x: f64) -> f64 {
    let t = trunc(x);
    if t > x { t - 1.0 } else { t }
}

pub(crate) fn ceil(x: f64) -> f64 {
    let t = trunc(x);
    // `-0.5` must give `-0.0`, which `-1.0 + 1.0` would not.
    if t < x { (t + 1.0).copysign(x) } else { t }
}

pub(crate) fn nearest(x: f64) -> f64 {
    let t = trunc(x);
    let d = (x - t).abs();
    if d > 0.5 || (d == 0.5 && trunc(t / 2.0) * 2.0 != t) {
        (t + 1.0f64.copysign(x)).copysign(x)
    } else {
        t
    }
}

/// Correctly rounded square root. Also exact for `f32` after demotion, since
/// `f64` has more than twice its precision.
pub(crate) fn sqrt(x: f64) -> f64 {
    if x.is_nan() {
        return x + x;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 || x.is_infinite() {
        return x;
    }
    let bits = x.to_bits();
    let mut exp = (bits >> 52) as i32;
    let mut mant = bits & ((1 << 52) - 1);
    if exp == 0 {
        let shift = mant.leading_zeros() as i32 - 11;
        mant <<= shift;
        exp = 1 - shift;
    } else {
        mant |= 1 << 52;
    }
    // x = mant * 2^e with e even after adjustment.
    let mut e = exp - 1075;
    if e & 1 != 0 {
        mant <<= 1;
        e -= 1;
    }
    let n = u128::from(mant) << 54;
    let root = n.isqrt() as u64; // 54 bits: one guard bit
    let inexact = u128::from(root) * u128::from(root) != n;
    let mut q = root >> 1;
    if root & 1 != 0 && (inexact || q & 1 != 0) {
        q += 1;
    }
    let e = (e - 54) / 2 + 1;
    // `q` has its implicit bit set, so adding it carries into the exponent.
    f64::from_bits((((e + 1074) as u64) << 52) + q)
}

macro_rules! min_max {
    ($min:ident, $max:ident, $t:ty) => {
        pub(crate) fn $min(a: $t, b: $t) -> $t {
            if a.is_nan() || b.is_nan() {
                a + b
            } else if a == b {
                <$t>::from_bits(a.to_bits() | b.to_bits()) // -0 wins
            } else if a < b {
                a
            } else {
                b
            }
        }
        pub(crate) fn $max(a: $t, b: $t) -> $t {
            if a.is_nan() || b.is_nan() {
                a + b
            } else if a == b {
                <$t>::from_bits(a.to_bits() & b.to_bits()) // +0 wins
            } else if a > b {
                a
            } else {
                b
            }
        }
    };
}
min_max!(min32, max32, f32);
min_max!(min64, max64, f64);
