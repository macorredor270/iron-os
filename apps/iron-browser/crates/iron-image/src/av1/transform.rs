//! Inverse transforms. They run on eight rows or columns at a time, which
//! the compiler turns into vector instructions.

use super::tables::COS;

/// Lanes worked on together.
const LANES: usize = 8;
type V = [i32; LANES];

pub const DCT: u8 = 0;
pub const ADST: u8 = 1;
/// ADST with its output reversed.
pub const FLIP: u8 = 2;
pub const IDENTITY: u8 = 3;

/// Vertical and horizontal parts of each two dimensional transform.
pub const KINDS: [(u8, u8); 16] = [
    (DCT, DCT),
    (ADST, DCT),
    (DCT, ADST),
    (ADST, ADST),
    (FLIP, DCT),
    (DCT, FLIP),
    (FLIP, FLIP),
    (ADST, FLIP),
    (FLIP, ADST),
    (IDENTITY, IDENTITY),
    (DCT, IDENTITY),
    (IDENTITY, DCT),
    (ADST, IDENTITY),
    (IDENTITY, ADST),
    (FLIP, IDENTITY),
    (IDENTITY, FLIP),
];

const fn cos(angle: i32) -> i32 {
    let a = (angle & 255) as usize;
    match a {
        0..=64 => COS[a],
        65..=128 => -COS[128 - a],
        129..=192 => -COS[a - 128],
        _ => COS[256 - a],
    }
}

const fn sin(angle: i32) -> i32 {
    cos(angle - 64)
}

const fn brev(bits: u32, x: usize) -> i32 {
    (x.reverse_bits() >> (usize::BITS - bits)) as i32
}

struct Lines<'a> {
    t: &'a mut [V; 64],
    low: i32,
    high: i32,
}

impl Lines<'_> {
    /// Rotation by `angle`, keeping 12 fractional bits.
    #[inline(always)]
    fn rotate(&mut self, a: usize, b: usize, angle: i32) {
        let (c, s) = (cos(angle), sin(angle));
        let (x, y) = (self.t[a], self.t[b]);
        for i in 0..LANES {
            let p = x[i].wrapping_mul(c).wrapping_sub(y[i].wrapping_mul(s));
            let q = x[i].wrapping_mul(s).wrapping_add(y[i].wrapping_mul(c));
            self.t[a][i] = p.wrapping_add(2048) >> 12;
            self.t[b][i] = q.wrapping_add(2048) >> 12;
        }
    }

    /// Rotation whose results change places.
    #[inline(always)]
    fn turn(&mut self, a: usize, b: usize, angle: i32) {
        self.rotate(a, b, angle);
        self.t.swap(a, b);
    }

    /// Sum and difference.
    #[inline(always)]
    fn add(&mut self, a: usize, b: usize) {
        let (x, y) = (self.t[a], self.t[b]);
        for i in 0..LANES {
            self.t[a][i] = (x[i] + y[i]).clamp(self.low, self.high);
            self.t[b][i] = (x[i] - y[i]).clamp(self.low, self.high);
        }
    }

    #[inline(always)]
    fn add_or_swapped(&mut self, a: usize, b: usize, swapped: bool) {
        if swapped {
            self.add(b, a);
        } else {
            self.add(a, b);
        }
    }

    /// Inverse cosine transform of `1 << n` lines.
    fn dct(&mut self, n: u32) {
        let copy = *self.t;
        for i in 0..1 << n {
            self.t[i] = copy[brev(n, i) as usize];
        }
        self.dct4();
        if n >= 3 {
            self.dct8();
        }
        if n >= 4 {
            self.dct16();
        }
        if n >= 5 {
            self.dct32();
        }
        if n >= 6 {
            self.dct64();
        }
    }

    fn dct4(&mut self) {
        self.turn(0, 1, 32);
        self.rotate(2, 3, 48);
        self.add(0, 3);
        self.add(1, 2);
    }

    // Each of these takes the first half, already transformed, and does the
    // second one, in the order of steps of the standard.

    fn dct8(&mut self) {
        self.rotate(4, 7, 56);
        self.rotate(5, 6, 24);
        self.add(4, 5);
        self.add(7, 6);
        self.turn(6, 5, 32);
        self.fold(8);
    }

    fn dct16(&mut self) {
        for i in 0..4 {
            self.rotate(8 + i, 15 - i, 12 + (brev(2, 3 - i) << 4));
        }
        for i in 0..4 {
            self.add_or_swapped(8 + 2 * i, 9 + 2 * i, i & 1 != 0);
        }
        self.turn(14, 9, 48);
        self.turn(13, 10, 112);
        for i in 0..2 {
            for j in 0..2 {
                self.add_or_swapped(8 + 4 * i + j, 11 + 4 * i - j, i != 0);
            }
        }
        for i in 0..2 {
            self.turn(13 - i, 10 + i, 32);
        }
        self.fold(16);
    }

    fn dct32(&mut self) {
        for i in 0..8 {
            self.rotate(16 + i, 31 - i, 6 + (brev(3, 7 - i) << 3));
        }
        for i in 0..8 {
            self.add_or_swapped(16 + 2 * i, 17 + 2 * i, i & 1 != 0);
        }
        for i in 0..2 {
            for j in 0..2 {
                let angle = 24 + ((j as i32) << 6) + ((1 - i as i32) << 5);
                self.turn(30 - 4 * i - j, 17 + 4 * i + j, angle);
            }
        }
        for i in 0..4 {
            for j in 0..2 {
                self.add_or_swapped(16 + 4 * i + j, 19 + 4 * i - j, i & 1 != 0);
            }
        }
        for i in 0..4 {
            self.turn(29 - i, 18 + i, 48 + (i as i32 >> 1) * 64);
        }
        for i in 0..2 {
            for j in 0..4 {
                self.add_or_swapped(16 + i * 8 + j, 23 + i * 8 - j, i != 0);
            }
        }
        for i in 0..4 {
            self.turn(27 - i, 20 + i, 32);
        }
        self.fold(32);
    }

    fn dct64(&mut self) {
        for i in 0..16 {
            self.rotate(32 + i, 63 - i, 63 - 4 * brev(4, i));
        }
        for i in 0..16 {
            self.add_or_swapped(32 + i * 2, 33 + i * 2, i & 1 != 0);
        }
        for i in 0..4 {
            for j in 0..2 {
                let angle = 60 - 16 * brev(2, i) + 64 * j as i32;
                self.turn(62 - i * 4 - j, 33 + i * 4 + j, angle);
            }
        }
        for i in 0..8 {
            for j in 0..2 {
                self.add_or_swapped(32 + i * 4 + j, 35 + i * 4 - j, i & 1 != 0);
            }
        }
        for i in 0..2 {
            for j in 0..4 {
                let angle = 56 - i as i32 * 32 + (j as i32 >> 1) * 64;
                self.turn(61 - i * 8 - j, 34 + i * 8 + j, angle);
            }
        }
        for i in 0..4 {
            for j in 0..4 {
                self.add_or_swapped(32 + 8 * i + j, 39 + 8 * i - j, i & 1 != 0);
            }
        }
        for i in 0..8 {
            self.turn(59 - i, 36 + i, if i < 4 { 48 } else { 112 });
        }
        for i in 0..8 {
            self.add(32 + i, 47 - i);
            self.add(63 - i, 48 + i);
        }
        for i in 0..8 {
            self.turn(55 - i, 40 + i, 32);
        }
        self.fold(64);
    }

    /// Sums and differences of the lines at both ends of the first `n`.
    #[inline(always)]
    fn fold(&mut self, n: usize) {
        for i in 0..n / 2 {
            self.add(i, n - 1 - i);
        }
    }

    #[inline(always)]
    fn sine_in(&mut self, n: u32) {
        let copy = *self.t;
        let size = 1usize << n;
        for i in 0..size {
            self.t[i] = copy[if i & 1 != 0 { i - 1 } else { size - i - 1 }];
        }
    }

    #[inline(always)]
    fn sine_out(&mut self, n: u32) {
        let copy = *self.t;
        for i in 0..1usize << n {
            let gray = i ^ i >> 1;
            // The bits of the Gray code of the index, reversed.
            let from = brev(4, gray) as usize >> (4 - n);
            self.t[i] = copy[from];
            if i & 1 != 0 {
                for v in &mut self.t[i] {
                    *v = -*v;
                }
            }
        }
    }

    fn adst4(&mut self) {
        for i in 0..LANES {
            let [a, b, c, d] = [self.t[0][i], self.t[1][i], self.t[2][i], self.t[3][i]];
            let m = |v: i32, k: i32| v.wrapping_mul(k);
            let s0 = m(a, 1321).wrapping_add(m(c, 3803)).wrapping_add(m(d, 2482));
            let s1 = m(a, 2482).wrapping_sub(m(c, 1321)).wrapping_sub(m(d, 3803));
            let s2 = m(a - c + d, 3344);
            let s3 = m(b, 3344);
            let round = |v: i32| v.wrapping_add(2048) >> 12;
            self.t[0][i] = round(s0.wrapping_add(s3));
            self.t[1][i] = round(s1.wrapping_add(s3));
            self.t[2][i] = round(s2);
            self.t[3][i] = round(s0.wrapping_add(s1).wrapping_sub(s3));
        }
    }

    fn adst8(&mut self) {
        self.sine_in(3);
        for i in 0..4 {
            self.turn(2 * i, 2 * i + 1, 60 - 16 * i as i32);
        }
        for i in 0..4 {
            self.add(i, 4 + i);
        }
        self.turn(4, 5, 48);
        self.turn(7, 6, 16);
        for j in 0..2 {
            for i in 0..2 {
                self.add(4 * j + i, 2 + 4 * j + i);
            }
        }
        self.turn(2, 3, 32);
        self.turn(6, 7, 32);
        self.sine_out(3);
    }

    fn adst16(&mut self) {
        self.sine_in(4);
        for i in 0..8 {
            self.turn(2 * i, 2 * i + 1, 62 - 8 * i as i32);
        }
        for i in 0..8 {
            self.add(i, 8 + i);
        }
        for i in 0..2 {
            self.turn(8 + 2 * i, 9 + 2 * i, 56 - 32 * i as i32);
            self.turn(13 + 2 * i, 12 + 2 * i, 8 + 32 * i as i32);
        }
        for j in 0..2 {
            for i in 0..4 {
                self.add(8 * j + i, 4 + 8 * j + i);
            }
        }
        for j in 0..2 {
            for i in 0..2 {
                self.turn(4 + 8 * j + 3 * i, 5 + 8 * j + i, 48 - 32 * i as i32);
            }
        }
        for j in 0..4 {
            for i in 0..2 {
                self.add(4 * j + i, 2 + 4 * j + i);
            }
        }
        for i in 0..4 {
            self.turn(2 + 4 * i, 3 + 4 * i, 32);
        }
        self.sine_out(4);
    }

    fn identity(&mut self, n: u32) {
        for line in &mut self.t[..1 << n] {
            for v in line {
                *v = match n {
                    2 => v.wrapping_mul(5793).wrapping_add(2048) >> 12,
                    3 => *v * 2,
                    4 => v.wrapping_mul(5793).wrapping_add(1024) >> 11,
                    _ => *v * 4,
                };
            }
        }
    }

    fn run(&mut self, kind: u8, n: u32) {
        match (kind, n) {
            (DCT, _) => self.dct(n),
            (IDENTITY, _) => self.identity(n),
            (_, 2) => self.adst4(),
            (_, 3) => self.adst8(),
            _ => self.adst16(),
        }
    }
}

/// A block of coefficients and what is known about it.
pub struct Block<'a> {
    /// Coefficients by rows, at most 32 across.
    pub coefficients: &'a [i32],
    pub log2_w: u32,
    pub log2_h: u32,
    pub kind: u8,
    /// Rows from the top that may hold something.
    pub rows: usize,
    pub dc_only: bool,
    pub depth: u32,
}

/// Transforms a block back and adds it to the prediction in `out`.
pub fn inverse(b: &Block, out: &mut [u16], stride: usize) {
    let (w, h) = (1usize << b.log2_w, 1usize << b.log2_h);
    let across = w.min(32);
    let (vertical, horizontal) = KINDS[usize::from(b.kind)];
    let shift = ROW_SHIFT[(b.log2_w - 2) as usize][(b.log2_h - 2) as usize];
    let rectangular = b.log2_w.abs_diff(b.log2_h) == 1;
    let limit = |bits: u32| (-(1 << (bits - 1)), (1 << (bits - 1)) - 1);
    let (row_low, row_high) = limit(b.depth + 8);
    let (col_low, col_high) = limit((b.depth + 6).max(16));
    let max = (1i32 << b.depth) - 1;
    let round = |v: i32, s: u32| if s == 0 { v } else { (v + (1 << (s - 1))) >> s };
    let scale = |v: i32| v.wrapping_mul(2896).wrapping_add(2048) >> 12;

    if b.dc_only && b.kind == 0 {
        let mut v = b.coefficients[0];
        if rectangular {
            v = scale(v);
        }
        v = round(scale(v), shift).clamp(col_low, col_high);
        let v = round(scale(v), 4);
        for row in out.chunks_mut(stride).take(h) {
            for p in &mut row[..w] {
                *p = (i32::from(*p) + v).clamp(0, max) as u16;
            }
        }
        return;
    }

    // Rows are kept as columns of eight, ready for the second pass.
    let mut middle = [[[0i32; LANES]; 64]; 64 / LANES];
    let mut t = [[0i32; LANES]; 64];
    for top in (0..b.rows.min(32)).step_by(LANES) {
        let count = LANES.min(h - top);
        for (x, line) in t[..w].iter_mut().enumerate() {
            *line = [0; LANES];
            if x < across {
                for (i, v) in line[..count].iter_mut().enumerate() {
                    *v = b.coefficients[(top + i) * across + x];
                }
            }
        }
        if rectangular {
            for v in t[..w].iter_mut().flatten() {
                *v = scale(*v);
            }
        }
        Lines {
            t: &mut t,
            low: row_low,
            high: row_high,
        }
        .run(horizontal, b.log2_w);
        for x in 0..w {
            let from = &t[if horizontal == FLIP { w - 1 - x } else { x }];
            for i in 0..count {
                middle[x / LANES][top + i][x % LANES] =
                    round(from[i], shift).clamp(col_low, col_high);
            }
        }
    }
    for (group, lines) in middle[..w.div_ceil(LANES)].iter_mut().enumerate() {
        Lines {
            t: lines,
            low: col_low,
            high: col_high,
        }
        .run(vertical, b.log2_h);
        let x = group * LANES;
        let count = LANES.min(w - x);
        for y in 0..h {
            let line = &lines[if vertical == FLIP { h - 1 - y } else { y }];
            for (p, v) in out[y * stride + x..][..count].iter_mut().zip(line) {
                *p = (i32::from(*p) + ((v + 8) >> 4)).clamp(0, max) as u16;
            }
        }
    }
}

/// Bits dropped between the two passes, by width and height.
const ROW_SHIFT: [[u32; 5]; 5] = [
    [0, 0, 1, 0, 0],
    [0, 1, 1, 2, 0],
    [1, 1, 2, 1, 2],
    [0, 2, 1, 2, 1],
    [0, 0, 2, 1, 2],
];

/// The Walsh-Hadamard transform of blocks coded without loss.
pub fn lossless(coefficients: &[i32], out: &mut [u16], stride: usize, depth: u32) {
    fn pass(t: [i32; 4], shift: u32) -> [i32; 4] {
        let [mut a, mut c, mut d, mut b] = t.map(|v| v >> shift);
        a += c;
        d -= b;
        let e = (a - d) >> 1;
        b = e - b;
        c = e - c;
        a -= b;
        d += c;
        [a, b, c, d]
    }
    let mut m = [[0; 4]; 4];
    for (i, row) in m.iter_mut().enumerate() {
        *row = pass(core::array::from_fn(|j| coefficients[i * 4 + j]), 2);
    }
    let max = (1i32 << depth) - 1;
    for x in 0..4 {
        let column = pass(core::array::from_fn(|y| m[y][x]), 0);
        for (y, v) in column.into_iter().enumerate() {
            let p = &mut out[y * stride + x];
            *p = (i32::from(*p) + v).clamp(0, max) as u16;
        }
    }
}
