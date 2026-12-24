//! Inverse transforms (specification section 8.7). Each 1D transform works on
//! eight rows or columns at once so that the compiler can vectorise it.
//! Arithmetic wraps: only invalid streams can reach the limits.

use crate::tables::COS64_LOOKUP;

const LANES: usize = 8;
type Lane = [i32; LANES];
type Block = [Lane; 32];

#[inline(always)]
fn zip(a: Lane, b: Lane, f: impl Fn(i32, i32) -> i32) -> Lane {
    core::array::from_fn(|i| f(a[i], b[i]))
}

fn round(v: i32) -> i32 {
    v.wrapping_add(1 << 13) >> 14
}

fn cos64(angle: i32) -> i32 {
    let a = (angle & 127) as usize;
    match a {
        0..=32 => COS64_LOOKUP[a],
        33..=64 => -COS64_LOOKUP[64 - a],
        65..=96 => -COS64_LOOKUP[a - 64],
        _ => COS64_LOOKUP[128 - a],
    }
}

/// The rotation of `B` and `SB`, before rounding.
#[inline(always)]
fn rotate(a: Lane, b: Lane, angle: i32) -> (Lane, Lane) {
    let (cos, sin) = (cos64(angle), cos64(angle - 32));
    (
        zip(a, b, |a, b| {
            a.wrapping_mul(cos).wrapping_sub(b.wrapping_mul(sin))
        }),
        zip(a, b, |a, b| {
            a.wrapping_mul(sin).wrapping_add(b.wrapping_mul(cos))
        }),
    )
}

#[inline(always)]
fn butterfly(t: &mut Block, a: usize, b: usize, angle: i32, flip: bool) {
    let (x, y) = rotate(t[a], t[b], angle);
    let (x, y) = (x.map(round), y.map(round));
    (t[a], t[b]) = if flip { (y, x) } else { (x, y) };
}

#[inline(always)]
fn hadamard(t: &mut Block, a: usize, b: usize, flip: bool) {
    let (a, b) = if flip { (b, a) } else { (a, b) };
    let (x, y) = (t[a], t[b]);
    t[a] = zip(x, y, i32::wrapping_add);
    t[b] = zip(x, y, i32::wrapping_sub);
}

#[inline(always)]
fn dct(t: &mut Block, log2: usize) {
    let copy = *t;
    for i in 0..1 << log2 {
        t[i] = copy[i.reverse_bits() >> (usize::BITS as usize - log2)];
    }
    butterfly(t, 0, 1, 16, true);
    for n in 2..=log2 {
        let (n0, n1) = (1usize << n, 1usize << (n - 1));
        let n2 = n1 >> 1;
        let n3 = n2 >> 1;
        for i in 0..n2 {
            let brev = (n1 + i).reverse_bits() >> (usize::BITS - 5);
            butterfly(t, n1 + i, n0 - 1 - i, 32 - brev as i32, false);
        }
        if n >= 3 {
            for i in 0..n3 {
                for j in 0..2 {
                    hadamard(t, n1 + 4 * i + 2 * j, n1 + 1 + 4 * i + 2 * j, j == 1);
                }
            }
        }
        if n == 5 {
            for i in 0..2 {
                for j in 0..2 {
                    let angle = 28 - 16 * i as i32 + 56 * j as i32;
                    butterfly(
                        t,
                        n0 + 3 - n - n2 * j - 4 * i,
                        n1 + n - 4 + n2 * j + 4 * i,
                        angle,
                        true,
                    );
                }
            }
            for i in 0..2 {
                for j in 0..4 {
                    hadamard(t, n1 + n3 * j + i, n1 + n2 + n3 * j - 5 - i, j & 1 == 1);
                }
            }
        }
        if n >= 4 {
            for i in 0..=usize::from(n == 5) {
                for j in 0..2 {
                    let angle = 24 + 48 * j as i32;
                    butterfly(
                        t,
                        n0 + 2 - n - i - n2 * j,
                        n1 + n - 3 + i + n2 * j,
                        angle,
                        true,
                    );
                }
            }
            for i in 0..=2 * n - 7 {
                for j in 0..2 {
                    hadamard(t, n1 + n2 * j + i, n1 + n2 - 1 + n2 * j - i, j & 1 == 1);
                }
            }
        }
        if n >= 3 {
            for i in 0..n3 {
                butterfly(t, n0 - n3 - 1 - i, n1 + n3 + i, 16, true);
            }
        }
        for i in 0..n1 {
            hadamard(t, i, n0 - 1 - i, false);
        }
    }
}

fn adst4(t: &mut Block) {
    for l in 0..LANES {
        let x = [t[0][l], t[1][l], t[2][l], t[3][l]];
        let m = |a: i32, b: i32| a.wrapping_mul(b);
        let s0 = m(5283, x[0])
            .wrapping_add(m(15212, x[2]))
            .wrapping_add(m(9929, x[3]));
        let s1 = m(9929, x[0])
            .wrapping_sub(m(5283, x[2]))
            .wrapping_sub(m(15212, x[3]));
        let s2 = m(13377, x[0].wrapping_sub(x[2]).wrapping_add(x[3]));
        let s3 = m(13377, x[1]);
        t[0][l] = round(s0.wrapping_add(s3));
        t[1][l] = round(s1.wrapping_add(s3));
        t[2][l] = round(s2);
        t[3][l] = round(s0.wrapping_add(s1).wrapping_sub(s3));
    }
}

/// `SB` with the flip, and `SH`, over the high precision array.
#[inline(always)]
fn sb(t: &Block, s: &mut Block, a: usize, b: usize, angle: i32) {
    let (x, y) = rotate(t[a], t[b], angle);
    (s[a], s[b]) = (y, x);
}

#[inline(always)]
fn sh(t: &mut Block, s: &Block, a: usize, b: usize) {
    t[a] = zip(s[a], s[b], |x, y| round(x.wrapping_add(y)));
    t[b] = zip(s[a], s[b], |x, y| round(x.wrapping_sub(y)));
}

#[inline(always)]
fn adst_input(t: &mut Block, n0: usize) {
    let copy = *t;
    for i in 0..n0 / 2 {
        t[2 * i] = copy[n0 - 1 - 2 * i];
        t[2 * i + 1] = copy[2 * i];
    }
}

fn adst8(t: &mut Block) {
    let mut s = [[0; LANES]; 32];
    adst_input(t, 8);
    for i in 0..4 {
        sb(t, &mut s, 2 * i, 2 * i + 1, 30 - 8 * i as i32);
    }
    for i in 0..4 {
        sh(t, &s, i, 4 + i);
    }
    for i in 0..2 {
        sb(t, &mut s, 4 + 3 * i, 5 + i, 24 - 16 * i as i32);
    }
    for i in 0..2 {
        sh(t, &s, 4 + i, 6 + i);
    }
    for i in 0..2 {
        hadamard(t, i, 2 + i, false);
    }
    for i in 0..2 {
        butterfly(t, 2 + 4 * i, 3 + 4 * i, 16, true);
    }
    let copy = *t;
    for i in 0..8 {
        let (a, b, c) = (i >> 2, (i >> 1) & 1, i & 1);
        t[i] = copy[4 * (c ^ b) + 2 * (b ^ a) + a];
    }
    for i in 0..4 {
        t[1 + 2 * i] = t[1 + 2 * i].map(i32::wrapping_neg);
    }
}

fn adst16(t: &mut Block) {
    let mut s = [[0; LANES]; 32];
    adst_input(t, 16);
    for i in 0..8 {
        sb(t, &mut s, 2 * i, 2 * i + 1, 31 - 4 * i as i32);
    }
    for i in 0..8 {
        sh(t, &s, i, 8 + i);
    }
    for i in 0..4 {
        sb(t, &mut s, 8 + 2 * i, 9 + 2 * i, 28 - 16 * i as i32);
    }
    for i in 0..4 {
        sh(t, &s, 8 + i, 12 + i);
    }
    for i in 0..4 {
        hadamard(t, i, 4 + i, false);
    }
    for i in 0..2 {
        for j in 0..2 {
            sb(
                t,
                &mut s,
                4 + 8 * i + 3 * j,
                5 + 8 * i + j,
                24 - 16 * j as i32,
            );
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            sh(t, &s, 4 + 8 * j + i, 6 + 8 * j + i);
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            hadamard(t, 8 * j + i, 2 + 8 * j + i, false);
        }
    }
    for i in 0..2 {
        for j in 0..2 {
            let angle = 48 + 64 * (i ^ j) as i32;
            butterfly(t, 2 + 4 * j + 8 * i, 3 + 4 * j + 8 * i, angle, false);
        }
    }
    let copy = *t;
    for i in 0..16 {
        let (a, b, c, d) = (i >> 3, (i >> 2) & 1, (i >> 1) & 1, i & 1);
        t[i] = copy[8 * (d ^ c) + 4 * (c ^ b) + 2 * (b ^ a) + a];
    }
    for i in 0..2 {
        for j in 0..2 {
            let k = 1 + 12 * j + 2 * i;
            t[k] = t[k].map(i32::wrapping_neg);
        }
    }
}

fn walsh_hadamard(t: &mut Block, shift: u32) {
    for l in 0..LANES {
        let mut a = t[0][l] >> shift;
        let mut c = t[1][l] >> shift;
        let mut d = t[2][l] >> shift;
        let mut b = t[3][l] >> shift;
        a = a.wrapping_add(c);
        d = d.wrapping_sub(b);
        let e = a.wrapping_sub(d) >> 1;
        b = e.wrapping_sub(b);
        c = e.wrapping_sub(c);
        a = a.wrapping_sub(b);
        d = d.wrapping_add(c);
        (t[0][l], t[1][l], t[2][l], t[3][l]) = (a, b, c, d);
    }
}

fn transform(t: &mut Block, log2: usize, adst: bool) {
    match (adst, log2) {
        (false, 2) => dct(t, 2),
        (false, 3) => dct(t, 3),
        (false, 4) => dct(t, 4),
        (false, _) => dct(t, 5),
        (true, 2) => adst4(t),
        (true, 3) => adst8(t),
        (true, _) => adst16(t),
    }
}

fn add_clipped(dst: &mut u8, v: i32) {
    *dst = i32::from(*dst).saturating_add(v).clamp(0, 255) as u8;
}

/// Inverse transforms `coefs`, adds the result to `dst` and clears `coefs`.
/// `rows` has a bit per row holding a value; `dc_only` means only the first
/// coefficient was read; `kind` is the transform type.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add(
    coefs: &mut [i32; 1024],
    rows: u32,
    dc_only: bool,
    log2: usize,
    kind: u8,
    lossless: bool,
    dst: &mut [u8],
    stride: usize,
) {
    let n = 1usize << log2;
    let shift = if lossless {
        0
    } else {
        (log2 + 2).min(6) as u32
    };
    let rounding = (1i32 << shift) >> 1;
    if dc_only && kind == 0 && !lossless {
        let v = round(round(coefs[0].wrapping_mul(cos64(16))).wrapping_mul(cos64(16)));
        let v = v.wrapping_add(rounding) >> shift;
        coefs[0] = 0;
        for row in dst.chunks_mut(stride).take(n) {
            row[..n].iter_mut().for_each(|p| add_clipped(p, v));
        }
        return;
    }
    // Columns are transformed first in the tables' naming: the row pass uses
    // the ADST for DCT_ADST (2) and ADST_ADST (3).
    let (row_adst, col_adst) = (kind & 2 != 0, kind & 1 != 0);
    let lanes = n.min(LANES);
    for first in (0..n).step_by(lanes) {
        // Every transform maps zero to zero.
        if (rows >> first) & ((1 << lanes) - 1) == 0 {
            continue;
        }
        let mut t = [[0; LANES]; 32];
        for (j, lane) in t[..n].iter_mut().enumerate() {
            for (l, v) in lane[..lanes].iter_mut().enumerate() {
                *v = coefs[(first + l) * n + j];
            }
        }
        if lossless {
            walsh_hadamard(&mut t, 2);
        } else {
            transform(&mut t, log2, row_adst);
        }
        for (j, lane) in t[..n].iter().enumerate() {
            for (l, &v) in lane[..lanes].iter().enumerate() {
                coefs[(first + l) * n + j] = v;
            }
        }
    }
    for first in (0..n).step_by(lanes) {
        let mut t = [[0; LANES]; 32];
        for (i, lane) in t[..n].iter_mut().enumerate() {
            lane[..lanes].copy_from_slice(&coefs[i * n + first..][..lanes]);
        }
        if lossless {
            walsh_hadamard(&mut t, 0);
        } else {
            transform(&mut t, log2, col_adst);
        }
        for (lane, row) in t[..n].iter().zip(dst.chunks_mut(stride)) {
            for (p, &v) in row[first..first + lanes].iter_mut().zip(lane) {
                add_clipped(p, v.wrapping_add(rounding) >> shift);
            }
        }
    }
    coefs[..n * n].fill(0);
}
