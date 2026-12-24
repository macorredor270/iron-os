//! Fixed-width SIMD. A `v128` is a low half in the frame's slot and a high
//! half at the same index of a second stack, so scalar slots stay 64 bits.

use crate::code::{load, store};
use crate::{Trap, ValType, float};

/// How the validator types the instruction `0xFD n`.
#[derive(Clone, Copy)]
pub(crate) enum Shape {
    /// Access width in bytes.
    Load(u32),
    Store,
    LoadLane(u32),
    StoreLane(u32),
    Const,
    Shuffle,
    Splat(ValType),
    /// Scalar type and number of lanes.
    Extract(ValType, u8),
    Replace(ValType, u8),
    Unary,
    Binary,
    Ternary,
    Shift,
    /// `v128 -> i32`.
    Test,
}

pub(crate) fn shape(n: u32) -> Option<Shape> {
    use Shape::*;
    use ValType::{F32, F64, I32, I64};
    Some(match n {
        0 => Load(16),
        1..=6 => Load(8),
        7..=10 => Load(1 << (n - 7)),
        11 => Store,
        12 => Const,
        13 => Shuffle,
        15..=17 => Splat(I32),
        18 => Splat(I64),
        19 => Splat(F32),
        20 => Splat(F64),
        21 | 22 => Extract(I32, 16),
        23 => Replace(I32, 16),
        24 | 25 => Extract(I32, 8),
        26 => Replace(I32, 8),
        27 => Extract(I32, 4),
        28 => Replace(I32, 4),
        29 => Extract(I64, 2),
        30 => Replace(I64, 2),
        31 => Extract(F32, 4),
        32 => Replace(F32, 4),
        33 => Extract(F64, 2),
        34 => Replace(F64, 2),
        82 => Ternary,
        83 | 99 | 100 | 131 | 132 | 163 | 164 | 195 | 196 => Test,
        84..=87 => LoadLane(1 << (n - 84)),
        88..=91 => StoreLane(1 << (n - 88)),
        92 => Load(4),
        93 => Load(8),
        107..=109 | 139..=141 | 171..=173 | 203..=205 => Shift,
        77
        | 94..=98
        | 103..=106
        | 116
        | 117
        | 122
        | 124..=129
        | 135..=138
        | 148
        | 160
        | 161
        | 167..=170
        | 192
        | 193
        | 199..=202
        | 224
        | 225
        | 227
        | 236
        | 237
        | 239
        | 248..=255 => Unary,
        154
        | 162
        | 165
        | 166
        | 175
        | 176
        | 178..=180
        | 187
        | 194
        | 197
        | 198
        | 207
        | 208
        | 210..=212
        | 226
        | 238 => return None,
        14 | 35..=247 => Binary,
        _ => return None,
    })
}

/// A lane type: `N` lanes fill the vector.
trait Lane: Copy {
    const BITS: u32;
    const N: u32 = 128 / Self::BITS;
    fn get(v: u128, i: u32) -> Self;
    fn put(self, i: u32) -> u128;
}
macro_rules! lane {
    ($($t:ty => $u:ty),*) => {$(
        impl Lane for $t {
            const BITS: u32 = <$u>::BITS;
            #[inline]
            fn get(v: u128, i: u32) -> Self { (v >> (i * Self::BITS)) as $u as $t }
            #[inline]
            fn put(self, i: u32) -> u128 { u128::from(self as $u) << (i * Self::BITS) }
        }
    )*};
}
lane!(i8 => u8, u8 => u8, i16 => u16, u16 => u16, i32 => u32, u32 => u32, i64 => u64, u64 => u64);
impl Lane for f32 {
    const BITS: u32 = 32;
    fn get(v: u128, i: u32) -> f32 {
        f32::from_bits(u32::get(v, i))
    }
    fn put(self, i: u32) -> u128 {
        self.to_bits().put(i)
    }
}
impl Lane for f64 {
    const BITS: u32 = 64;
    fn get(v: u128, i: u32) -> f64 {
        f64::from_bits(u64::get(v, i))
    }
    fn put(self, i: u32) -> u128 {
        self.to_bits().put(i)
    }
}

/// Builds a vector lane by lane.
fn make<T: Lane>(f: impl Fn(u32) -> T) -> u128 {
    (0..T::N).fold(0, |v, i| v | f(i).put(i))
}
fn map<T: Lane>(a: u128, f: impl Fn(T) -> T) -> u128 {
    make(|i| f(T::get(a, i)))
}
fn zip<T: Lane>(a: u128, b: u128, f: impl Fn(T, T) -> T) -> u128 {
    make(|i| f(T::get(a, i), T::get(b, i)))
}
/// Lane comparison: all ones or all zeros, in the unsigned type of that width.
fn cmp<T: Lane, M: Lane + Default + core::ops::Not<Output = M>>(
    a: u128,
    b: u128,
    f: impl Fn(T, T) -> bool,
) -> u128 {
    make(|i| {
        if f(T::get(a, i), T::get(b, i)) {
            !M::default()
        } else {
            M::default()
        }
    })
}
fn all<T: Lane + Default + PartialEq>(a: u128) -> u64 {
    u64::from((0..T::N).all(|i| T::get(a, i) != T::default()))
}
fn bitmask<T: Lane>(a: u128) -> u64 {
    (0..T::N).fold(0, |m, i| {
        m | ((a >> (i * T::BITS + T::BITS - 1)) as u64 & 1) << i
    })
}
/// `N`-lane result from the low or high half of narrower source lanes.
fn extend<S: Lane, D: Lane + From<S>>(a: u128, high: bool) -> u128 {
    let from = if high { D::N } else { 0 };
    make(|i| D::from(S::get(a, from + i)))
}
fn extmul<S: Lane, D: Lane + From<S> + core::ops::Mul<Output = D>>(
    a: u128,
    b: u128,
    high: bool,
) -> u128 {
    let from = if high { D::N } else { 0 };
    make(|i| D::from(S::get(a, from + i)) * D::from(S::get(b, from + i)))
}
fn extadd<S: Lane, D: Lane + From<S> + core::ops::Add<Output = D>>(a: u128) -> u128 {
    make(|i| D::from(S::get(a, 2 * i)) + D::from(S::get(a, 2 * i + 1)))
}
/// Both operands, each lane saturated into the narrower type.
fn narrow<S: Lane, D: Lane>(a: u128, b: u128, f: impl Fn(S) -> D) -> u128 {
    make(|i| {
        f(if i < S::N {
            S::get(a, i)
        } else {
            S::get(b, i - S::N)
        })
    })
}

fn f32s(a: u128, f: impl Fn(f64) -> f64) -> u128 {
    map(a, |x: f32| f(f64::from(x)) as f32)
}

/// Runs the instruction `n`; see the compiler for the meaning of `d`, `a`, `b`.
/// `mask` is the immediate of `i8x16.shuffle`.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn run(
    n: u8,
    d: u32,
    a: u32,
    b: u32,
    r: &mut [u64],
    h: &mut [u64],
    mem: &mut [u8],
    mask: u128,
) -> Result<(), Trap> {
    let (d, ai, bi) = (d as usize, a as usize, b as usize);
    macro_rules! v {
        ($s:expr) => {
            u128::from(r[$s]) | u128::from(h[$s]) << 64
        };
    }
    macro_rules! set {
        ($v:expr) => {{
            let v: u128 = $v;
            r[d] = v as u64;
            h[d] = (v >> 64) as u64;
        }};
    }
    // `x` and `y` are the vectors in the two source slots, evaluated on use.
    macro_rules! x {
        () => {
            v!(ai)
        };
    }
    macro_rules! y {
        () => {
            v!(bi)
        };
    }
    macro_rules! bytes {
        ($off:expr, $addr:expr) => {
            load(mem, $addr, $off)?
        };
    }
    match n {
        // Loads: `a` address, `b` offset.
        0 => set!(u128::from_le_bytes(bytes!(b, r[ai]))),
        1..=6 => {
            let half = u128::from(u64::from_le_bytes(bytes!(b, r[ai])));
            set!(match n {
                1 => extend::<i8, i16>(half, false),
                2 => extend::<u8, u16>(half, false),
                3 => extend::<i16, i32>(half, false),
                4 => extend::<u16, u32>(half, false),
                5 => extend::<i32, i64>(half, false),
                _ => extend::<u32, u64>(half, false),
            })
        }
        7 => {
            let [x] = bytes!(b, r[ai]);
            set!(make(|_| x))
        }
        8 => {
            let x = u16::from_le_bytes(bytes!(b, r[ai]));
            set!(make(|_| x))
        }
        9 => {
            let x = u32::from_le_bytes(bytes!(b, r[ai]));
            set!(make(|_| x))
        }
        10 => {
            let x = u64::from_le_bytes(bytes!(b, r[ai]));
            set!(make(|_| x))
        }
        92 => set!(u32::from_le_bytes(bytes!(b, r[ai])).into()),
        93 => set!(u64::from_le_bytes(bytes!(b, r[ai])).into()),
        // Store: `d` address, `a` value, `b` offset.
        11 => store(mem, r[d], b, (x!()).to_le_bytes())?,
        // Lanes: address in `d`, vector in `d + 1`, `a` offset, `b` lane.
        84..=87 => {
            let width = 1u32 << (n - 84);
            let raw = match width {
                1 => u64::from(u8::from_le_bytes(bytes!(a, r[d]))),
                2 => u64::from(u16::from_le_bytes(bytes!(a, r[d]))),
                4 => u64::from(u32::from_le_bytes(bytes!(a, r[d]))),
                _ => u64::from_le_bytes(bytes!(a, r[d])),
            };
            let shift = b * width * 8;
            let ones = u128::MAX >> (128 - width * 8);
            set!((v!(d + 1) & !(ones << shift)) | u128::from(raw) << shift)
        }
        88..=91 => {
            let width = 1u32 << (n - 88);
            let lane = ((v!(d + 1)) >> (b * width * 8)) as u64;
            match width {
                1 => store(mem, r[d], a, (lane as u8).to_le_bytes())?,
                2 => store(mem, r[d], a, (lane as u16).to_le_bytes())?,
                4 => store(mem, r[d], a, (lane as u32).to_le_bytes())?,
                _ => store(mem, r[d], a, lane.to_le_bytes())?,
            }
        }
        13 => {
            let (x, y) = (x!(), y!());
            set!(make(|i| {
                let from = u32::from(u8::get(mask, i));
                if from < 16 {
                    u8::get(x, from)
                } else {
                    u8::get(y, from - 16)
                }
            }))
        }
        14 => {
            let (x, y) = (x!(), y!());
            set!(make(|i| {
                let from = u32::from(u8::get(y, i));
                if from < 16 { u8::get(x, from) } else { 0 }
            }))
        }
        15 => set!(make(|_| r[ai] as u8)),
        16 => set!(make(|_| r[ai] as u16)),
        17 | 19 => set!(make(|_| r[ai] as u32)),
        18 | 20 => set!(make(|_| r[ai])),
        // Extract: `b` lane.
        21 => r[d] = u64::from(i32::from(i8::get(x!(), b)) as u32),
        22 => r[d] = u64::from(u8::get(x!(), b)),
        24 => r[d] = u64::from(i32::from(i16::get(x!(), b)) as u32),
        25 => r[d] = u64::from(u16::get(x!(), b)),
        27 | 31 => r[d] = u64::from(u32::get(x!(), b)),
        29 | 33 => r[d] = u64::get(x!(), b),
        // Replace: vector in `d`, scalar in `a`, `b` lane.
        23 | 26 | 28 | 30 | 32 | 34 => {
            let width = match n {
                23 => 8,
                26 => 16,
                28 | 32 => 32,
                _ => 64,
            };
            let ones = u128::MAX >> (128 - width);
            let shift = b * width;
            set!((v!(d) & !(ones << shift)) | (u128::from(r[ai]) & ones) << shift)
        }

        35 => set!(cmp::<u8, u8>(x!(), y!(), |a, b| a == b)),
        36 => set!(cmp::<u8, u8>(x!(), y!(), |a, b| a != b)),
        37 => set!(cmp::<i8, u8>(x!(), y!(), |a, b| a < b)),
        38 => set!(cmp::<u8, u8>(x!(), y!(), |a, b| a < b)),
        39 => set!(cmp::<i8, u8>(x!(), y!(), |a, b| a > b)),
        40 => set!(cmp::<u8, u8>(x!(), y!(), |a, b| a > b)),
        41 => set!(cmp::<i8, u8>(x!(), y!(), |a, b| a <= b)),
        42 => set!(cmp::<u8, u8>(x!(), y!(), |a, b| a <= b)),
        43 => set!(cmp::<i8, u8>(x!(), y!(), |a, b| a >= b)),
        44 => set!(cmp::<u8, u8>(x!(), y!(), |a, b| a >= b)),
        45 => set!(cmp::<u16, u16>(x!(), y!(), |a, b| a == b)),
        46 => set!(cmp::<u16, u16>(x!(), y!(), |a, b| a != b)),
        47 => set!(cmp::<i16, u16>(x!(), y!(), |a, b| a < b)),
        48 => set!(cmp::<u16, u16>(x!(), y!(), |a, b| a < b)),
        49 => set!(cmp::<i16, u16>(x!(), y!(), |a, b| a > b)),
        50 => set!(cmp::<u16, u16>(x!(), y!(), |a, b| a > b)),
        51 => set!(cmp::<i16, u16>(x!(), y!(), |a, b| a <= b)),
        52 => set!(cmp::<u16, u16>(x!(), y!(), |a, b| a <= b)),
        53 => set!(cmp::<i16, u16>(x!(), y!(), |a, b| a >= b)),
        54 => set!(cmp::<u16, u16>(x!(), y!(), |a, b| a >= b)),
        55 => set!(cmp::<u32, u32>(x!(), y!(), |a, b| a == b)),
        56 => set!(cmp::<u32, u32>(x!(), y!(), |a, b| a != b)),
        57 => set!(cmp::<i32, u32>(x!(), y!(), |a, b| a < b)),
        58 => set!(cmp::<u32, u32>(x!(), y!(), |a, b| a < b)),
        59 => set!(cmp::<i32, u32>(x!(), y!(), |a, b| a > b)),
        60 => set!(cmp::<u32, u32>(x!(), y!(), |a, b| a > b)),
        61 => set!(cmp::<i32, u32>(x!(), y!(), |a, b| a <= b)),
        62 => set!(cmp::<u32, u32>(x!(), y!(), |a, b| a <= b)),
        63 => set!(cmp::<i32, u32>(x!(), y!(), |a, b| a >= b)),
        64 => set!(cmp::<u32, u32>(x!(), y!(), |a, b| a >= b)),
        65 => set!(cmp::<f32, u32>(x!(), y!(), |a, b| a == b)),
        66 => set!(cmp::<f32, u32>(x!(), y!(), |a, b| a != b)),
        67 => set!(cmp::<f32, u32>(x!(), y!(), |a, b| a < b)),
        68 => set!(cmp::<f32, u32>(x!(), y!(), |a, b| a > b)),
        69 => set!(cmp::<f32, u32>(x!(), y!(), |a, b| a <= b)),
        70 => set!(cmp::<f32, u32>(x!(), y!(), |a, b| a >= b)),
        71 => set!(cmp::<f64, u64>(x!(), y!(), |a, b| a == b)),
        72 => set!(cmp::<f64, u64>(x!(), y!(), |a, b| a != b)),
        73 => set!(cmp::<f64, u64>(x!(), y!(), |a, b| a < b)),
        74 => set!(cmp::<f64, u64>(x!(), y!(), |a, b| a > b)),
        75 => set!(cmp::<f64, u64>(x!(), y!(), |a, b| a <= b)),
        76 => set!(cmp::<f64, u64>(x!(), y!(), |a, b| a >= b)),

        77 => set!(!x!()),
        78 => set!(x!() & y!()),
        79 => set!(x!() & !y!()),
        80 => set!(x!() | y!()),
        81 => set!(x!() ^ y!()),
        // Bitselect: first operand in `d`, then `a`, mask in `b`.
        82 => {
            let m = y!();
            set!((v!(d) & m) | (x!() & !m))
        }
        83 => r[d] = u64::from(x!() != 0),
        94 => set!(make(|i| if i < 2 { f64::get(x!(), i) as f32 } else { 0.0 })),
        95 => set!(make(|i| f64::from(f32::get(x!(), i)))),

        96 => set!(map(x!(), i8::wrapping_abs)),
        97 => set!(map(x!(), i8::wrapping_neg)),
        98 => set!(map(x!(), |v: u8| v.count_ones() as u8)),
        99 => r[d] = all::<u8>(x!()),
        100 => r[d] = bitmask::<u8>(x!()),
        101 => set!(narrow(x!(), y!(), |v: i16| v.clamp(-128, 127) as i8)),
        102 => set!(narrow(x!(), y!(), |v: i16| v.clamp(0, 255) as u8)),
        103 => set!(f32s(x!(), float::ceil)),
        104 => set!(f32s(x!(), float::floor)),
        105 => set!(f32s(x!(), float::trunc)),
        106 => set!(f32s(x!(), float::nearest)),
        107 => set!(map(x!(), |v: u8| v.wrapping_shl(r[bi] as u32))),
        108 => set!(map(x!(), |v: i8| v.wrapping_shr(r[bi] as u32))),
        109 => set!(map(x!(), |v: u8| v.wrapping_shr(r[bi] as u32))),
        110 => set!(zip(x!(), y!(), u8::wrapping_add)),
        111 => set!(zip(x!(), y!(), i8::saturating_add)),
        112 => set!(zip(x!(), y!(), u8::saturating_add)),
        113 => set!(zip(x!(), y!(), u8::wrapping_sub)),
        114 => set!(zip(x!(), y!(), i8::saturating_sub)),
        115 => set!(zip(x!(), y!(), u8::saturating_sub)),
        116 => set!(map(x!(), float::ceil)),
        117 => set!(map(x!(), float::floor)),
        118 => set!(zip(x!(), y!(), i8::min)),
        119 => set!(zip(x!(), y!(), u8::min)),
        120 => set!(zip(x!(), y!(), i8::max)),
        121 => set!(zip(x!(), y!(), u8::max)),
        122 => set!(map(x!(), float::trunc)),
        123 => set!(zip(x!(), y!(), |a: u8, b: u8| {
            ((u16::from(a) + u16::from(b) + 1) >> 1) as u8
        })),
        124 => set!(extadd::<i8, i16>(x!())),
        125 => set!(extadd::<u8, u16>(x!())),
        126 => set!(extadd::<i16, i32>(x!())),
        127 => set!(extadd::<u16, u32>(x!())),

        128 => set!(map(x!(), i16::wrapping_abs)),
        129 => set!(map(x!(), i16::wrapping_neg)),
        130 => set!(zip(x!(), y!(), |a: i16, b: i16| {
            ((i32::from(a) * i32::from(b) + 0x4000) >> 15).clamp(-32768, 32767) as i16
        })),
        131 => r[d] = all::<u16>(x!()),
        132 => r[d] = bitmask::<u16>(x!()),
        133 => set!(narrow(x!(), y!(), |v: i32| v.clamp(-32768, 32767) as i16)),
        134 => set!(narrow(x!(), y!(), |v: i32| v.clamp(0, 65535) as u16)),
        135 => set!(extend::<i8, i16>(x!(), false)),
        136 => set!(extend::<i8, i16>(x!(), true)),
        137 => set!(extend::<u8, u16>(x!(), false)),
        138 => set!(extend::<u8, u16>(x!(), true)),
        139 => set!(map(x!(), |v: u16| v.wrapping_shl(r[bi] as u32))),
        140 => set!(map(x!(), |v: i16| v.wrapping_shr(r[bi] as u32))),
        141 => set!(map(x!(), |v: u16| v.wrapping_shr(r[bi] as u32))),
        142 => set!(zip(x!(), y!(), u16::wrapping_add)),
        143 => set!(zip(x!(), y!(), i16::saturating_add)),
        144 => set!(zip(x!(), y!(), u16::saturating_add)),
        145 => set!(zip(x!(), y!(), u16::wrapping_sub)),
        146 => set!(zip(x!(), y!(), i16::saturating_sub)),
        147 => set!(zip(x!(), y!(), u16::saturating_sub)),
        148 => set!(map(x!(), float::nearest)),
        149 => set!(zip(x!(), y!(), u16::wrapping_mul)),
        150 => set!(zip(x!(), y!(), i16::min)),
        151 => set!(zip(x!(), y!(), u16::min)),
        152 => set!(zip(x!(), y!(), i16::max)),
        153 => set!(zip(x!(), y!(), u16::max)),
        155 => set!(zip(x!(), y!(), |a: u16, b: u16| {
            ((u32::from(a) + u32::from(b) + 1) >> 1) as u16
        })),
        156 => set!(extmul::<i8, i16>(x!(), y!(), false)),
        157 => set!(extmul::<i8, i16>(x!(), y!(), true)),
        158 => set!(extmul::<u8, u16>(x!(), y!(), false)),
        159 => set!(extmul::<u8, u16>(x!(), y!(), true)),

        160 => set!(map(x!(), i32::wrapping_abs)),
        161 => set!(map(x!(), i32::wrapping_neg)),
        163 => r[d] = all::<u32>(x!()),
        164 => r[d] = bitmask::<u32>(x!()),
        167 => set!(extend::<i16, i32>(x!(), false)),
        168 => set!(extend::<i16, i32>(x!(), true)),
        169 => set!(extend::<u16, u32>(x!(), false)),
        170 => set!(extend::<u16, u32>(x!(), true)),
        171 => set!(map(x!(), |v: u32| v.wrapping_shl(r[bi] as u32))),
        172 => set!(map(x!(), |v: i32| v.wrapping_shr(r[bi] as u32))),
        173 => set!(map(x!(), |v: u32| v.wrapping_shr(r[bi] as u32))),
        174 => set!(zip(x!(), y!(), u32::wrapping_add)),
        177 => set!(zip(x!(), y!(), u32::wrapping_sub)),
        181 => set!(zip(x!(), y!(), u32::wrapping_mul)),
        182 => set!(zip(x!(), y!(), i32::min)),
        183 => set!(zip(x!(), y!(), u32::min)),
        184 => set!(zip(x!(), y!(), i32::max)),
        185 => set!(zip(x!(), y!(), u32::max)),
        186 => {
            let (x, y) = (x!(), y!());
            let mul = |i| i32::from(i16::get(x, i)) * i32::from(i16::get(y, i));
            set!(make(|i| mul(2 * i).wrapping_add(mul(2 * i + 1))))
        }
        188 => set!(extmul::<i16, i32>(x!(), y!(), false)),
        189 => set!(extmul::<i16, i32>(x!(), y!(), true)),
        190 => set!(extmul::<u16, u32>(x!(), y!(), false)),
        191 => set!(extmul::<u16, u32>(x!(), y!(), true)),

        192 => set!(map(x!(), i64::wrapping_abs)),
        193 => set!(map(x!(), i64::wrapping_neg)),
        195 => r[d] = all::<u64>(x!()),
        196 => r[d] = bitmask::<u64>(x!()),
        199 => set!(extend::<i32, i64>(x!(), false)),
        200 => set!(extend::<i32, i64>(x!(), true)),
        201 => set!(extend::<u32, u64>(x!(), false)),
        202 => set!(extend::<u32, u64>(x!(), true)),
        203 => set!(map(x!(), |v: u64| v.wrapping_shl(r[bi] as u32))),
        204 => set!(map(x!(), |v: i64| v.wrapping_shr(r[bi] as u32))),
        205 => set!(map(x!(), |v: u64| v.wrapping_shr(r[bi] as u32))),
        206 => set!(zip(x!(), y!(), u64::wrapping_add)),
        209 => set!(zip(x!(), y!(), u64::wrapping_sub)),
        213 => set!(zip(x!(), y!(), u64::wrapping_mul)),
        214 => set!(cmp::<u64, u64>(x!(), y!(), |a, b| a == b)),
        215 => set!(cmp::<u64, u64>(x!(), y!(), |a, b| a != b)),
        216 => set!(cmp::<i64, u64>(x!(), y!(), |a, b| a < b)),
        217 => set!(cmp::<i64, u64>(x!(), y!(), |a, b| a > b)),
        218 => set!(cmp::<i64, u64>(x!(), y!(), |a, b| a <= b)),
        219 => set!(cmp::<i64, u64>(x!(), y!(), |a, b| a >= b)),
        220 => set!(extmul::<i32, i64>(x!(), y!(), false)),
        221 => set!(extmul::<i32, i64>(x!(), y!(), true)),
        222 => set!(extmul::<u32, u64>(x!(), y!(), false)),
        223 => set!(extmul::<u32, u64>(x!(), y!(), true)),

        224 => set!(map(x!(), |v: u32| v & 0x7fff_ffff)),
        225 => set!(map(x!(), |v: u32| v ^ 0x8000_0000)),
        227 => set!(f32s(x!(), float::sqrt)),
        228 => set!(zip(x!(), y!(), |a: f32, b: f32| a + b)),
        229 => set!(zip(x!(), y!(), |a: f32, b: f32| a - b)),
        230 => set!(zip(x!(), y!(), |a: f32, b: f32| a * b)),
        231 => set!(zip(x!(), y!(), |a: f32, b: f32| a / b)),
        232 => set!(zip(x!(), y!(), float::min32)),
        233 => set!(zip(x!(), y!(), float::max32)),
        234 => set!(zip(x!(), y!(), |a: f32, b: f32| if b < a { b } else { a })),
        235 => set!(zip(x!(), y!(), |a: f32, b: f32| if a < b { b } else { a })),
        236 => set!(map(x!(), |v: u64| v & (u64::MAX >> 1))),
        237 => set!(map(x!(), |v: u64| v ^ (1 << 63))),
        239 => set!(map(x!(), float::sqrt)),
        240 => set!(zip(x!(), y!(), |a: f64, b: f64| a + b)),
        241 => set!(zip(x!(), y!(), |a: f64, b: f64| a - b)),
        242 => set!(zip(x!(), y!(), |a: f64, b: f64| a * b)),
        243 => set!(zip(x!(), y!(), |a: f64, b: f64| a / b)),
        244 => set!(zip(x!(), y!(), float::min64)),
        245 => set!(zip(x!(), y!(), float::max64)),
        246 => set!(zip(x!(), y!(), |a: f64, b: f64| if b < a { b } else { a })),
        247 => set!(zip(x!(), y!(), |a: f64, b: f64| if a < b { b } else { a })),
        248 => set!(make(|i| f32::get(x!(), i) as i32)),
        249 => set!(make(|i| f32::get(x!(), i) as u32)),
        250 => set!(make(|i| i32::get(x!(), i) as f32)),
        251 => set!(make(|i| u32::get(x!(), i) as f32)),
        252 => set!(make(|i| if i < 2 { f64::get(x!(), i) as i32 } else { 0 })),
        253 => set!(make(|i| if i < 2 { f64::get(x!(), i) as u32 } else { 0 })),
        254 => set!(make(|i| f64::from(i32::get(x!(), i)))),
        255 => set!(make(|i| f64::from(u32::get(x!(), i)))),
        _ => unreachable!("the validator accepts only the instructions above"),
    }
    Ok(())
}
