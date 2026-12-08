//! Lossy WebP: a VP8 key-frame decoder following RFC 6386 (boolean entropy
//! decoder, intra prediction, dequantization, inverse DCT and WHT, normal
//! and simple loop filters) with fancy chroma upsampling to RGBA.

use alloc::vec::Vec;

use crate::vp8_tables::{
    AC_QLOOKUP, COEFF_UPDATE_PROBS, DC_QLOOKUP, DEFAULT_COEFF_PROBS, KF_BMODE_PROBS,
};
use crate::{Image, ImageError, MAX_PIXELS};

// ---------------------------------------------------------------------------
// Boolean decoder (RFC 6386 section 7)
// ---------------------------------------------------------------------------

struct Bool<'a> {
    data: &'a [u8],
    pos: usize,
    value: u32,
    range: u32,
    bits: u32,
}

impl<'a> Bool<'a> {
    fn new(data: &'a [u8]) -> Self {
        let byte = |i: usize| data.get(i).copied().unwrap_or(0) as u32;
        Self {
            data,
            pos: 2,
            value: byte(0) << 8 | byte(1),
            range: 255,
            bits: 0,
        }
    }

    fn read(&mut self, prob: u8) -> bool {
        let split = 1 + (((self.range - 1) * prob as u32) >> 8);
        let big = split << 8;
        let bit = if self.value >= big {
            self.range -= split;
            self.value -= big;
            true
        } else {
            self.range = split;
            false
        };
        while self.range < 128 {
            self.value <<= 1;
            self.range <<= 1;
            self.bits += 1;
            if self.bits == 8 {
                self.bits = 0;
                self.value |= self.data.get(self.pos).copied().unwrap_or(0) as u32;
                self.pos += 1;
            }
        }
        bit
    }

    fn flag(&mut self) -> bool {
        self.read(128)
    }

    fn literal(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | self.flag() as u32)
    }

    fn signed(&mut self, n: u32) -> i32 {
        let v = self.literal(n) as i32;
        if self.flag() { -v } else { v }
    }

    /// Reads a value with a coding tree (leaves are non-positive).
    fn tree(&mut self, tree: &[i8], probs: &[u8]) -> u8 {
        let mut i = 0i8;
        loop {
            i = tree[i as usize + self.read(probs[i as usize >> 1]) as usize];
            if i <= 0 {
                return (-i) as u8;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Modes and trees
// ---------------------------------------------------------------------------

const DC_PRED: u8 = 0;
const V_PRED: u8 = 1;
const H_PRED: u8 = 2;
const TM_PRED: u8 = 3;
const B_PRED: u8 = 4;

const B_DC: u8 = 0;
const B_TM: u8 = 1;
const B_VE: u8 = 2;
const B_HE: u8 = 3;
const B_LD: u8 = 4;
const B_RD: u8 = 5;
const B_VR: u8 = 6;
const B_VL: u8 = 7;
const B_HD: u8 = 8;
const B_HU: u8 = 9;

const KF_YMODE_TREE: [i8; 8] = [
    -(B_PRED as i8),
    2,
    4,
    6,
    -(DC_PRED as i8),
    -(V_PRED as i8),
    -(H_PRED as i8),
    -(TM_PRED as i8),
];
const KF_YMODE_PROBS: [u8; 4] = [145, 156, 163, 128];
const UV_MODE_TREE: [i8; 6] = [
    -(DC_PRED as i8),
    2,
    -(V_PRED as i8),
    4,
    -(H_PRED as i8),
    -(TM_PRED as i8),
];
const KF_UV_MODE_PROBS: [u8; 3] = [142, 114, 183];
const BMODE_TREE: [i8; 18] = [
    -(B_DC as i8),
    2,
    -(B_TM as i8),
    4,
    -(B_VE as i8),
    6,
    8,
    12,
    -(B_HE as i8),
    10,
    -(B_RD as i8),
    -(B_VR as i8),
    -(B_LD as i8),
    14,
    -(B_VL as i8),
    16,
    -(B_HD as i8),
    -(B_HU as i8),
];
const SEGMENT_TREE: [i8; 6] = [2, 4, 0, -1, -2, -3];

const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
const BANDS: [usize; 16] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7];
const PCAT: [&[u8]; 4] = [
    &[173, 148, 140],
    &[176, 155, 140, 135],
    &[180, 157, 141, 134, 130],
    &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129],
];
const PCAT_BASE: [i32; 4] = [11, 19, 35, 67];

type Probs = [[[[u8; 11]; 3]; 8]; 4];

/// Reads one block's tokens into `out` (dequantized, natural order) and
/// returns the index after the last token read.
fn coefficients(
    d: &mut Bool<'_>,
    probs: &[[[u8; 11]; 3]; 8],
    ctx: usize,
    dq: [i32; 2],
    first: usize,
    out: &mut [i32; 16],
) -> usize {
    let mut n = first;
    let mut p = &probs[BANDS[n]][ctx];
    while n < 16 {
        if !d.read(p[0]) {
            return n;
        }
        while !d.read(p[1]) {
            n += 1;
            if n == 16 {
                return 16;
            }
            p = &probs[BANDS[n]][0];
        }
        let (v, next) = if !d.read(p[2]) {
            (1, 1)
        } else {
            let v = if !d.read(p[3]) {
                if !d.read(p[4]) {
                    2
                } else {
                    3 + d.read(p[5]) as i32
                }
            } else if !d.read(p[6]) {
                if !d.read(p[7]) {
                    5 + d.read(159) as i32
                } else {
                    7 + 2 * d.read(165) as i32 + d.read(145) as i32
                }
            } else {
                let b1 = d.read(p[8]) as usize;
                let cat = 2 * b1 + d.read(p[9 + b1]) as usize;
                PCAT_BASE[cat] + PCAT[cat].iter().fold(0, |v, &pr| 2 * v + d.read(pr) as i32)
            };
            (v, 2)
        };
        let v = if d.flag() { -v } else { v };
        out[ZIGZAG[n]] = v * dq[(n > 0) as usize];
        n += 1;
        if n < 16 {
            p = &probs[BANDS[n]][next];
        }
    }
    16
}

// ---------------------------------------------------------------------------
// Transforms
// ---------------------------------------------------------------------------

fn inverse_wht(input: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    for i in 0..4 {
        let a1 = input[i] + input[12 + i];
        let b1 = input[4 + i] + input[8 + i];
        let c1 = input[4 + i] - input[8 + i];
        let d1 = input[i] - input[12 + i];
        t[i] = a1 + b1;
        t[4 + i] = c1 + d1;
        t[8 + i] = a1 - b1;
        t[12 + i] = d1 - c1;
    }
    let mut out = [0i32; 16];
    for r in 0..4 {
        let ip = &t[r * 4..r * 4 + 4];
        let a1 = ip[0] + ip[3];
        let b1 = ip[1] + ip[2];
        let c1 = ip[1] - ip[2];
        let d1 = ip[0] - ip[3];
        out[r * 4] = (a1 + b1 + 3) >> 3;
        out[r * 4 + 1] = (c1 + d1 + 3) >> 3;
        out[r * 4 + 2] = (a1 - b1 + 3) >> 3;
        out[r * 4 + 3] = (d1 - c1 + 3) >> 3;
    }
    out
}

fn mul1(a: i32) -> i32 {
    ((a as i64 * 20091) >> 16) as i32 + a
}

fn mul2(a: i32) -> i32 {
    ((a as i64 * 35468) >> 16) as i32
}

/// Inverse DCT of `c` added to the 4×4 block at `i` of `plane`.
fn idct_add(c: &[i32; 16], plane: &mut [u8], i: usize, stride: usize) {
    if c.iter().all(|&v| v == 0) {
        return;
    }
    let mut t = [0i32; 16];
    for col in 0..4 {
        let a = c[col] + c[8 + col];
        let b = c[col] - c[8 + col];
        let cc = mul2(c[4 + col]) - mul1(c[12 + col]);
        let d = mul1(c[4 + col]) + mul2(c[12 + col]);
        t[col] = a + d;
        t[4 + col] = b + cc;
        t[8 + col] = b - cc;
        t[12 + col] = a - d;
    }
    for r in 0..4 {
        let ip = &t[r * 4..r * 4 + 4];
        let a = ip[0] + ip[2];
        let b = ip[0] - ip[2];
        let cc = mul2(ip[1]) - mul1(ip[3]);
        let d = mul1(ip[1]) + mul2(ip[3]);
        let row = [
            (a + d + 4) >> 3,
            (b + cc + 4) >> 3,
            (b - cc + 4) >> 3,
            (a - d + 4) >> 3,
        ];
        for (x, v) in row.into_iter().enumerate() {
            let px = &mut plane[i + r * stride + x];
            *px = (*px as i32 + v).clamp(0, 255) as u8;
        }
    }
}

// ---------------------------------------------------------------------------
// Prediction
// ---------------------------------------------------------------------------

/// 16×16 luma or 8×8 chroma prediction of the macroblock at (mbx, mby).
fn predict_block(plane: &mut [u8], stride: usize, n: usize, mbx: usize, mby: usize, mode: u8) {
    let (x0, y0) = (mbx * n, mby * n);
    let top: Vec<i32> = (0..n)
        .map(|i| {
            if mby > 0 {
                plane[(y0 - 1) * stride + x0 + i] as i32
            } else {
                127
            }
        })
        .collect();
    let left: Vec<i32> = (0..n)
        .map(|i| {
            if mbx > 0 {
                plane[(y0 + i) * stride + x0 - 1] as i32
            } else {
                129
            }
        })
        .collect();
    let tl = if mby == 0 {
        127
    } else if mbx == 0 {
        129
    } else {
        plane[(y0 - 1) * stride + x0 - 1] as i32
    };
    let shift = if n == 16 { 4 } else { 3 };
    let dc = match (mbx > 0, mby > 0) {
        (true, true) => {
            (top.iter().sum::<i32>() + left.iter().sum::<i32>() + n as i32) >> (shift + 1)
        }
        (false, true) => (top.iter().sum::<i32>() + (n as i32 >> 1)) >> shift,
        (true, false) => (left.iter().sum::<i32>() + (n as i32 >> 1)) >> shift,
        (false, false) => 128,
    };
    for y in 0..n {
        for x in 0..n {
            let v = match mode {
                V_PRED => top[x],
                H_PRED => left[y],
                TM_PRED => (left[y] + top[x] - tl).clamp(0, 255),
                _ => dc,
            };
            plane[(y0 + y) * stride + x0 + x] = v as u8;
        }
    }
}

fn avg3(x: i32, y: i32, z: i32) -> i32 {
    (x + 2 * y + z + 2) >> 2
}

fn avg2(x: i32, y: i32) -> i32 {
    (x + y + 1) >> 1
}

/// 4×4 subblock prediction (RFC 6386 section 12.3). `a` is the above row
/// with the top-left pixel first: a[0] = P, a[1..9] = A[0..8].
fn predict_sub(mode: u8, a: &[i32; 9], l: &[i32; 4]) -> [[i32; 4]; 4] {
    let p = a[0];
    let at = |i: usize| a[i + 1];
    let e = [l[3], l[2], l[1], l[0], p, at(0), at(1), at(2), at(3)];
    let mut b = [[0i32; 4]; 4];
    match mode {
        B_DC => {
            let v = ((0..4).map(|i| at(i) + l[i]).sum::<i32>() + 4) >> 3;
            b = [[v; 4]; 4];
        }
        B_TM => {
            for (r, row) in b.iter_mut().enumerate() {
                for (c, v) in row.iter_mut().enumerate() {
                    *v = (l[r] + at(c) - p).clamp(0, 255);
                }
            }
        }
        B_VE => {
            for c in 0..4 {
                let v = avg3(a[c], a[c + 1], a[c + 2]);
                for row in b.iter_mut() {
                    row[c] = v;
                }
            }
        }
        B_HE => {
            let v = [
                avg3(p, l[0], l[1]),
                avg3(l[0], l[1], l[2]),
                avg3(l[1], l[2], l[3]),
                avg3(l[2], l[3], l[3]),
            ];
            for (r, row) in b.iter_mut().enumerate() {
                *row = [v[r]; 4];
            }
        }
        B_LD => {
            for r in 0..4 {
                for c in 0..4 {
                    let i = r + c;
                    b[r][c] = if i == 6 {
                        avg3(at(6), at(7), at(7))
                    } else {
                        avg3(at(i), at(i + 1), at(i + 2))
                    };
                }
            }
        }
        B_RD => {
            for r in 0..4 {
                for c in 0..4 {
                    let i = 4 + c - r;
                    b[r][c] = avg3(e[i - 1], e[i], e[i + 1]);
                }
            }
        }
        B_VR => {
            let e3 = |i: usize| avg3(e[i - 1], e[i], e[i + 1]);
            let e2 = |i: usize| avg2(e[i], e[i + 1]);
            b[3][0] = e3(2);
            b[2][0] = e3(3);
            b[3][1] = e3(4);
            b[1][0] = e3(4);
            b[2][1] = e2(4);
            b[0][0] = e2(4);
            b[3][2] = e3(5);
            b[1][1] = e3(5);
            b[2][2] = e2(5);
            b[0][1] = e2(5);
            b[3][3] = e3(6);
            b[1][2] = e3(6);
            b[2][3] = e2(6);
            b[0][2] = e2(6);
            b[1][3] = e3(7);
            b[0][3] = e2(7);
        }
        B_VL => {
            let a3 = |i: usize| avg3(at(i - 1), at(i), at(i + 1));
            let a2 = |i: usize| avg2(at(i), at(i + 1));
            b[0][0] = a2(0);
            b[1][0] = a3(1);
            b[2][0] = a2(1);
            b[0][1] = a2(1);
            b[1][1] = a3(2);
            b[3][0] = a3(2);
            b[2][1] = a2(2);
            b[0][2] = a2(2);
            b[3][1] = a3(3);
            b[1][2] = a3(3);
            b[2][2] = a2(3);
            b[0][3] = a2(3);
            b[3][2] = a3(4);
            b[1][3] = a3(4);
            b[2][3] = a3(5);
            b[3][3] = a3(6);
        }
        B_HD => {
            let e3 = |i: usize| avg3(e[i - 1], e[i], e[i + 1]);
            let e2 = |i: usize| avg2(e[i], e[i + 1]);
            b[3][0] = e2(0);
            b[3][1] = e3(1);
            b[2][0] = e2(1);
            b[3][2] = e2(1);
            b[2][1] = e3(2);
            b[3][3] = e3(2);
            b[2][2] = e2(2);
            b[1][0] = e2(2);
            b[2][3] = e3(3);
            b[1][1] = e3(3);
            b[1][2] = e2(3);
            b[0][0] = e2(3);
            b[1][3] = e3(4);
            b[0][1] = e3(4);
            b[0][2] = e3(5);
            b[0][3] = e3(6);
        }
        _ => {
            // B_HU
            b[0][0] = avg2(l[0], l[1]);
            b[0][1] = avg3(l[0], l[1], l[2]);
            b[0][2] = avg2(l[1], l[2]);
            b[1][0] = b[0][2];
            b[0][3] = avg3(l[1], l[2], l[3]);
            b[1][1] = b[0][3];
            b[1][2] = avg2(l[2], l[3]);
            b[2][0] = b[1][2];
            b[1][3] = avg3(l[2], l[3], l[3]);
            b[2][1] = b[1][3];
            for (r, c) in [(2, 2), (2, 3), (3, 0), (3, 1), (3, 2), (3, 3)] {
                b[r][c] = l[3];
            }
        }
    }
    b
}

// ---------------------------------------------------------------------------
// Loop filter (RFC 6386 section 15)
// ---------------------------------------------------------------------------

fn c8(v: i32) -> i32 {
    v.clamp(-128, 127)
}

fn get(p: &[u8], i: usize) -> i32 {
    p[i] as i32 - 128
}

fn put(p: &mut [u8], i: usize, v: i32) {
    p[i] = (c8(v) + 128) as u8;
}

/// Filters across the edge before pixel `i` (pixels `i - k*step` are on the
/// other side).
struct Edge {
    step: usize,
}

impl Edge {
    fn px(&self, p: &[u8], i: usize, k: isize) -> i32 {
        get(p, (i as isize + k * self.step as isize) as usize)
    }

    fn idx(&self, i: usize, k: isize) -> usize {
        (i as isize + k * self.step as isize) as usize
    }

    fn edge_ok(&self, p: &[u8], i: usize, e: i32) -> bool {
        let (p1, p0, q0, q1) = (
            self.px(p, i, -2),
            self.px(p, i, -1),
            self.px(p, i, 0),
            self.px(p, i, 1),
        );
        (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 <= e
    }

    fn normal_ok(&self, p: &[u8], i: usize, e: i32, il: i32) -> bool {
        let v: [i32; 8] = core::array::from_fn(|k| self.px(p, i, k as isize - 4));
        self.edge_ok(p, i, e)
            && (v[0] - v[1]).abs() <= il
            && (v[1] - v[2]).abs() <= il
            && (v[2] - v[3]).abs() <= il
            && (v[7] - v[6]).abs() <= il
            && (v[6] - v[5]).abs() <= il
            && (v[5] - v[4]).abs() <= il
    }

    fn hev(&self, p: &[u8], i: usize, t: i32) -> bool {
        (self.px(p, i, -2) - self.px(p, i, -1)).abs() > t
            || (self.px(p, i, 1) - self.px(p, i, 0)).abs() > t
    }

    /// common_adjust: returns the value subtracted from q0.
    fn adjust(&self, p: &mut [u8], i: usize, outer: bool) -> i32 {
        let (p1, p0, q0, q1) = (
            self.px(p, i, -2),
            self.px(p, i, -1),
            self.px(p, i, 0),
            self.px(p, i, 1),
        );
        let a = c8(if outer { c8(p1 - q1) } else { 0 } + 3 * (q0 - p0));
        let b = c8(a + 3) >> 3;
        let a = c8(a + 4) >> 3;
        put(p, i, q0 - a);
        put(p, self.idx(i, -1), p0 + b);
        a
    }

    fn simple(&self, p: &mut [u8], i: usize, e: i32) {
        if self.edge_ok(p, i, e) {
            self.adjust(p, i, true);
        }
    }

    fn inner(&self, p: &mut [u8], i: usize, e: i32, il: i32, hev: i32) {
        if self.normal_ok(p, i, e, il) {
            let hv = self.hev(p, i, hev);
            let (p1, q1) = (self.px(p, i, -2), self.px(p, i, 1));
            let a = (self.adjust(p, i, hv) + 1) >> 1;
            if !hv {
                put(p, self.idx(i, 1), q1 - a);
                put(p, self.idx(i, -2), p1 + a);
            }
        }
    }

    fn mb(&self, p: &mut [u8], i: usize, e: i32, il: i32, hev: i32) {
        if !self.normal_ok(p, i, e, il) {
            return;
        }
        if self.hev(p, i, hev) {
            self.adjust(p, i, true);
            return;
        }
        let v: [i32; 6] = core::array::from_fn(|k| self.px(p, i, k as isize - 3));
        let (p2, p1, p0, q0, q1, q2) = (v[0], v[1], v[2], v[3], v[4], v[5]);
        let w = c8(c8(p1 - q1) + 3 * (q0 - p0));
        let a = c8((27 * w + 63) >> 7);
        put(p, i, q0 - a);
        put(p, self.idx(i, -1), p0 + a);
        let a = c8((18 * w + 63) >> 7);
        put(p, self.idx(i, 1), q1 - a);
        put(p, self.idx(i, -2), p1 + a);
        let a = c8((9 * w + 63) >> 7);
        put(p, self.idx(i, 2), q2 - a);
        put(p, self.idx(i, -3), p2 + a);
    }
}

#[derive(Clone, Copy)]
struct Filter {
    level: i32,
    interior: i32,
    hev: i32,
    inner: bool,
}

/// Filters one plane's macroblock at (x0, y0) of size `n`.
fn filter_mb(
    plane: &mut [u8],
    stride: usize,
    n: usize,
    x0: usize,
    y0: usize,
    f: Filter,
    simple: bool,
) {
    let mbe = (f.level + 2) * 2 + f.interior;
    let sube = f.level * 2 + f.interior;
    let across = Edge { step: 1 };
    let down = Edge { step: stride };
    let inner: &[usize] = if n == 16 { &[4, 8, 12] } else { &[4] };
    if x0 > 0 {
        for y in 0..n {
            let i = (y0 + y) * stride + x0;
            if simple {
                across.simple(plane, i, mbe)
            } else {
                across.mb(plane, i, mbe, f.interior, f.hev)
            }
        }
    }
    if f.inner {
        for &dx in inner {
            for y in 0..n {
                let i = (y0 + y) * stride + x0 + dx;
                if simple {
                    across.simple(plane, i, sube)
                } else {
                    across.inner(plane, i, sube, f.interior, f.hev)
                }
            }
        }
    }
    if y0 > 0 {
        for x in 0..n {
            let i = y0 * stride + x0 + x;
            if simple {
                down.simple(plane, i, mbe)
            } else {
                down.mb(plane, i, mbe, f.interior, f.hev)
            }
        }
    }
    if f.inner {
        for &dy in inner {
            for x in 0..n {
                let i = (y0 + dy) * stride + x0 + x;
                if simple {
                    down.simple(plane, i, sube)
                } else {
                    down.inner(plane, i, sube, f.interior, f.hev)
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Colour conversion
// ---------------------------------------------------------------------------

fn clip8(v: i32) -> u8 {
    if v & !((256 << 6) - 1) == 0 {
        (v >> 6) as u8
    } else if v < 0 {
        0
    } else {
        255
    }
}

fn mult_hi(v: i32, c: i32) -> i32 {
    (v * c) >> 8
}

fn yuv_to_rgb(y: i32, u: i32, v: i32) -> [u8; 3] {
    let yy = mult_hi(y, 19077);
    [
        clip8(yy + mult_hi(v, 26149) - 14234),
        clip8(yy - mult_hi(u, 6419) - mult_hi(v, 13320) + 8708),
        clip8(yy + mult_hi(u, 33050) - 17685),
    ]
}

/// One output row of chroma, upsampled from the nearer (`near`) and the
/// farther (`far`) chroma row, as libwebp's "fancy" upsampler does.
fn upsample_line(near: &[u8], far: &[u8], len: usize, out: &mut [i32]) {
    let n = |i: usize| near[i] as i32;
    let f = |i: usize| far[i] as i32;
    out[0] = (3 * n(0) + f(0) + 2) >> 2;
    let last = (len - 1) >> 1;
    for j in 1..=last {
        let (tl, t, l, uv) = (n(j - 1), n(j), f(j - 1), f(j));
        let avg = tl + t + l + uv + 8;
        let d12 = (avg + 2 * (t + l)) >> 3;
        let d03 = (avg + 2 * (tl + uv)) >> 3;
        out[2 * j - 1] = (d12 + tl) >> 1;
        out[2 * j] = (d03 + t) >> 1;
    }
    if len & 1 == 0 {
        out[len - 1] = (3 * n(last) + f(last) + 2) >> 2;
    }
}

// ---------------------------------------------------------------------------
// Frame
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Context {
    y: [bool; 4],
    u: [bool; 2],
    v: [bool; 2],
    y2: bool,
}

pub fn decode(data: &[u8], alpha: Option<&[u8]>) -> Result<Image, ImageError> {
    if data.len() < 10 {
        return Err(ImageError::Truncated);
    }
    let tag = data[0] as usize | (data[1] as usize) << 8 | (data[2] as usize) << 16;
    if tag & 1 != 0 {
        return Err(ImageError::Unsupported); // not a key frame
    }
    let first_size = tag >> 5;
    if data[3..6] != [0x9d, 0x01, 0x2a] {
        return Err(ImageError::Corrupt);
    }
    let w = (u16::from_le_bytes([data[6], data[7]]) & 0x3fff) as usize;
    let h = (u16::from_le_bytes([data[8], data[9]]) & 0x3fff) as usize;
    if w == 0 || h == 0 {
        return Err(ImageError::Corrupt);
    }
    if w * h > MAX_PIXELS {
        return Err(ImageError::TooLarge);
    }
    let rest = &data[10..];
    if first_size > rest.len() {
        return Err(ImageError::Truncated);
    }
    let mut d = Bool::new(&rest[..first_size]);
    let _colour_space = d.flag();
    let _clamping = d.flag();

    // Segmentation.
    let segmented = d.flag();
    let (mut update_map, mut seg_abs) = (false, false);
    let (mut seg_q, mut seg_lf, mut seg_probs) = ([0i32; 4], [0i32; 4], [255u8; 3]);
    if segmented {
        update_map = d.flag();
        if d.flag() {
            seg_abs = d.flag();
            for q in seg_q.iter_mut() {
                *q = if d.flag() { d.signed(7) } else { 0 };
            }
            for l in seg_lf.iter_mut() {
                *l = if d.flag() { d.signed(6) } else { 0 };
            }
        }
        if update_map {
            for p in seg_probs.iter_mut() {
                *p = if d.flag() { d.literal(8) as u8 } else { 255 };
            }
        }
    }

    // Loop filter.
    let simple = d.flag();
    let base_level = d.literal(6) as i32;
    let sharpness = d.literal(3) as i32;
    let (mut ref_delta, mut mode_delta) = ([0i32; 4], [0i32; 4]);
    let lf_adjust = d.flag();
    if lf_adjust && d.flag() {
        for v in ref_delta.iter_mut().chain(mode_delta.iter_mut()) {
            if d.flag() {
                *v = d.signed(6);
            }
        }
    }

    // Partitions.
    let parts = 1usize << d.literal(2);
    let sizes = &rest[first_size..];
    let table = 3 * (parts - 1);
    if sizes.len() < table {
        return Err(ImageError::Truncated);
    }
    let mut partitions = Vec::with_capacity(parts);
    let mut at = table;
    for p in 0..parts {
        let size = if p + 1 < parts {
            let s = &sizes[3 * p..];
            s[0] as usize | (s[1] as usize) << 8 | (s[2] as usize) << 16
        } else {
            sizes.len().saturating_sub(at)
        };
        let start = at.min(sizes.len());
        let end = (at + size).min(sizes.len());
        partitions.push(Bool::new(&sizes[start..end]));
        at += size;
    }

    // Quantizers.
    let base_q = d.literal(7) as i32;
    let mut delta = || if d.flag() { d.signed(4) } else { 0 };
    let (y1dc, y2dc, y2ac, uvdc, uvac) = (delta(), delta(), delta(), delta(), delta());
    let q = |i: i32| i.clamp(0, 127) as usize;
    let dequant: [[[i32; 2]; 3]; 4] = core::array::from_fn(|s| {
        let qi = if !segmented {
            base_q
        } else if seg_abs {
            seg_q[s]
        } else {
            base_q + seg_q[s]
        };
        [
            [DC_QLOOKUP[q(qi + y1dc)] as i32, AC_QLOOKUP[q(qi)] as i32],
            [
                DC_QLOOKUP[q(qi + y2dc)] as i32 * 2,
                (AC_QLOOKUP[q(qi + y2ac)] as i32 * 155 / 100).max(8),
            ],
            [
                (DC_QLOOKUP[q(qi + uvdc)] as i32).min(132),
                AC_QLOOKUP[q(qi + uvac)] as i32,
            ],
        ]
    });
    let _refresh = d.flag();

    let mut probs: Probs = DEFAULT_COEFF_PROBS;
    for (i, plane) in probs.iter_mut().enumerate() {
        for (j, band) in plane.iter_mut().enumerate() {
            for (k, ctx) in band.iter_mut().enumerate() {
                for (l, p) in ctx.iter_mut().enumerate() {
                    if d.read(COEFF_UPDATE_PROBS[i][j][k][l]) {
                        *p = d.literal(8) as u8;
                    }
                }
            }
        }
    }
    let skip_prob = if d.flag() {
        Some(d.literal(8) as u8)
    } else {
        None
    };

    // Filter strength per segment and per "is B_PRED".
    let filters: [[Filter; 2]; 4] = core::array::from_fn(|s| {
        core::array::from_fn(|i4| {
            let mut level = if !segmented {
                base_level
            } else if seg_abs {
                seg_lf[s]
            } else {
                base_level + seg_lf[s]
            };
            level = level.clamp(0, 63);
            if lf_adjust {
                level += ref_delta[0];
                if i4 == 1 {
                    level += mode_delta[0];
                }
                level = level.clamp(0, 63);
            }
            let mut interior = level;
            if sharpness > 0 {
                interior >>= if sharpness > 4 { 2 } else { 1 };
                interior = interior.min(9 - sharpness);
            }
            Filter {
                level,
                interior: interior.max(1),
                hev: if level >= 40 {
                    2
                } else if level >= 15 {
                    1
                } else {
                    0
                },
                inner: i4 == 1,
            }
        })
    });

    // Macroblocks.
    let (mbw, mbh) = (w.div_ceil(16), h.div_ceil(16));
    let (ys, us) = (mbw * 16, mbw * 8);
    let mut yp = alloc::vec![0u8; ys * mbh * 16];
    let mut up = alloc::vec![0u8; us * mbh * 8];
    let mut vp = alloc::vec![0u8; us * mbh * 8];
    let mut mb_filters = alloc::vec![filters[0][0]; mbw * mbh];
    let mut intra_top = alloc::vec![B_DC; mbw * 4];
    let mut above = alloc::vec![Context::default(); mbw];
    for mby in 0..mbh {
        let mut intra_left = [B_DC; 4];
        let mut left = Context::default();
        let tokens = &mut partitions[mby & (parts - 1)];
        for mbx in 0..mbw {
            let segment = if update_map {
                d.tree(&SEGMENT_TREE, &seg_probs) as usize
            } else {
                0
            };
            let skip = skip_prob.is_some_and(|p| d.read(p));
            let ymode = d.tree(&KF_YMODE_TREE, &KF_YMODE_PROBS);
            let mut bmodes = [B_DC; 16];
            if ymode == B_PRED {
                for by in 0..4 {
                    for bx in 0..4 {
                        let (a, l) = (intra_top[mbx * 4 + bx], intra_left[by]);
                        let m = d.tree(&BMODE_TREE, &KF_BMODE_PROBS[a as usize][l as usize]);
                        intra_top[mbx * 4 + bx] = m;
                        intra_left[by] = m;
                        bmodes[by * 4 + bx] = m;
                    }
                }
            } else {
                let m = match ymode {
                    V_PRED => B_VE,
                    H_PRED => B_HE,
                    TM_PRED => B_TM,
                    _ => B_DC,
                };
                intra_top[mbx * 4..mbx * 4 + 4].fill(m);
                intra_left = [m; 4];
            }
            let uvmode = d.tree(&UV_MODE_TREE, &KF_UV_MODE_PROBS);

            // Residuals.
            let dq = &dequant[segment];
            let mut coeffs = [[0i32; 16]; 24];
            let mut nonzero = false;
            let a = &mut above[mbx];
            if !skip {
                let (kind, first) = if ymode != B_PRED {
                    let mut y2 = [0i32; 16];
                    let ctx = a.y2 as usize + left.y2 as usize;
                    let n = coefficients(tokens, &probs[1], ctx, dq[1], 0, &mut y2);
                    a.y2 = n > 0;
                    left.y2 = n > 0;
                    for (i, dc) in inverse_wht(&y2).into_iter().enumerate() {
                        coeffs[i][0] = dc;
                    }
                    (0, 1)
                } else {
                    (3, 0)
                };
                for by in 0..4 {
                    for bx in 0..4 {
                        let ctx = a.y[bx] as usize + left.y[by] as usize;
                        let blk = &mut coeffs[by * 4 + bx];
                        let n = coefficients(tokens, &probs[kind], ctx, dq[0], first, blk);
                        a.y[bx] = n > first;
                        left.y[by] = n > first;
                        nonzero |= n > 1 || blk[0] != 0;
                    }
                }
                for (plane, base) in [(0, 16), (1, 20)] {
                    for by in 0..2 {
                        for bx in 0..2 {
                            let (ta, tl) = if plane == 0 {
                                (&mut a.u, &mut left.u)
                            } else {
                                (&mut a.v, &mut left.v)
                            };
                            let ctx = ta[bx] as usize + tl[by] as usize;
                            let n = coefficients(
                                tokens,
                                &probs[2],
                                ctx,
                                dq[2],
                                0,
                                &mut coeffs[base + by * 2 + bx],
                            );
                            ta[bx] = n > 0;
                            tl[by] = n > 0;
                            nonzero |= n > 0;
                        }
                    }
                }
            } else {
                a.y = [false; 4];
                a.u = [false; 2];
                a.v = [false; 2];
                left.y = [false; 4];
                left.u = [false; 2];
                left.v = [false; 2];
                if ymode != B_PRED {
                    a.y2 = false;
                    left.y2 = false;
                }
            }
            let mut f = filters[segment][(ymode == B_PRED) as usize];
            f.inner |= nonzero;
            mb_filters[mby * mbw + mbx] = f;

            // Reconstruction.
            let (x0, y0) = (mbx * 16, mby * 16);
            if ymode == B_PRED {
                for by in 0..4 {
                    for bx in 0..4 {
                        let (px, py) = (x0 + bx * 4, y0 + by * 4);
                        let mut above_row = [0i32; 9];
                        above_row[0] = if py == 0 {
                            127
                        } else if px == 0 {
                            129
                        } else {
                            yp[(py - 1) * ys + px - 1] as i32
                        };
                        for i in 0..4 {
                            above_row[1 + i] = if py == 0 {
                                127
                            } else {
                                yp[(py - 1) * ys + px + i] as i32
                            };
                        }
                        // Above-right: from the macroblock row above for the
                        // right column, else from inside this macroblock.
                        for i in 0..4 {
                            above_row[5 + i] = if bx == 3 || by == 0 {
                                if mby == 0 {
                                    127
                                } else if bx == 3 && mbx == mbw - 1 {
                                    yp[(y0 - 1) * ys + x0 + 15] as i32
                                } else {
                                    yp[(y0 - 1) * ys + px + 4 + i] as i32
                                }
                            } else {
                                yp[(py - 1) * ys + px + 4 + i] as i32
                            };
                        }
                        let left_col: [i32; 4] = core::array::from_fn(|i| {
                            if px == 0 {
                                129
                            } else {
                                yp[(py + i) * ys + px - 1] as i32
                            }
                        });
                        let pred = predict_sub(bmodes[by * 4 + bx], &above_row, &left_col);
                        for (r, row) in pred.iter().enumerate() {
                            for (c, &v) in row.iter().enumerate() {
                                yp[(py + r) * ys + px + c] = v as u8;
                            }
                        }
                        idct_add(&coeffs[by * 4 + bx], &mut yp, py * ys + px, ys);
                    }
                }
            } else {
                predict_block(&mut yp, ys, 16, mbx, mby, ymode);
                for b in 0..16 {
                    let (px, py) = (x0 + (b & 3) * 4, y0 + (b >> 2) * 4);
                    idct_add(&coeffs[b], &mut yp, py * ys + px, ys);
                }
            }
            for (plane, base) in [(&mut up, 16), (&mut vp, 20)] {
                predict_block(plane, us, 8, mbx, mby, uvmode);
                for b in 0..4 {
                    let (px, py) = (mbx * 8 + (b & 1) * 4, mby * 8 + (b >> 1) * 4);
                    idct_add(&coeffs[base + b], plane, py * us + px, us);
                }
            }
        }
    }

    // Loop filter over the whole frame, in macroblock order.
    if base_level > 0 {
        for mby in 0..mbh {
            for mbx in 0..mbw {
                let f = mb_filters[mby * mbw + mbx];
                if f.level == 0 {
                    continue;
                }
                filter_mb(&mut yp, ys, 16, mbx * 16, mby * 16, f, simple);
                if !simple {
                    filter_mb(&mut up, us, 8, mbx * 8, mby * 8, f, false);
                    filter_mb(&mut vp, us, 8, mbx * 8, mby * 8, f, false);
                }
            }
        }
    }

    // YUV to RGBA.
    let uh = h.div_ceil(2);
    let mut img = Image::new(w, h);
    let (mut urow, mut vrow) = (alloc::vec![0i32; w], alloc::vec![0i32; w]);
    for y in 0..h {
        let (near, far) = if y == 0 {
            (0, 0)
        } else if y & 1 == 1 {
            ((y - 1) / 2, y.div_ceil(2).min(uh - 1))
        } else {
            (y / 2, y / 2 - 1)
        };
        upsample_line(&up[near * us..], &up[far * us..], w, &mut urow);
        upsample_line(&vp[near * us..], &vp[far * us..], w, &mut vrow);
        for x in 0..w {
            let rgb = yuv_to_rgb(yp[y * ys + x] as i32, urow[x], vrow[x]);
            let i = (y * w + x) * 4;
            img.rgba[i..i + 3].copy_from_slice(&rgb);
            img.rgba[i + 3] = 255;
        }
    }
    if let Some(a) = alpha.and_then(|a| crate::webp::decode_alpha(a, w, h).ok()) {
        for (px, a) in img.rgba.as_chunks_mut::<4>().0.iter_mut().zip(a) {
            px[3] = a;
        }
    }
    Ok(img)
}
