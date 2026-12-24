//! Intra and inter prediction (specification section 8.5).

use alloc::vec::Vec;

use crate::header::Color;
use crate::tables::SUBPEL_FILTERS;

/// A plane whose buffer is padded beyond the visible `width` x `height`.
pub(crate) struct Plane {
    pub data: Vec<u8>,
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

pub(crate) struct Picture {
    pub planes: [Plane; 3],
    pub width: usize,
    pub height: usize,
    pub color: Color,
}

impl Picture {
    pub fn new(width: usize, height: usize, color: Color) -> Self {
        // Whole superblocks, so that any block can be written.
        let (w, h) = (width.next_multiple_of(64), height.next_multiple_of(64));
        let plane = |sub: usize| Plane {
            data: alloc::vec![0; (w >> sub) * (h >> sub)],
            stride: w >> sub,
            width: (width + sub) >> sub,
            height: (height + sub) >> sub,
        };
        Self {
            planes: [plane(0), plane(1), plane(1)],
            width,
            height,
            color,
        }
    }
}

/// Which neighbours of a transform block exist.
pub(crate) struct Edges {
    pub left: bool,
    pub above: bool,
    pub right: bool,
    pub max_x: usize,
    pub max_y: usize,
}

pub(crate) fn intra(p: &mut Plane, x: usize, y: usize, log2: usize, mode: u8, e: Edges) {
    let size = 1usize << log2;
    let stride = p.stride;
    // `above[0]` is the sample above and to the left.
    let mut above = [127u8; 65];
    let mut left = [129u8; 32];
    if e.above {
        let line = &p.data[(y - 1) * stride..][..=e.max_x];
        let real = if e.right && size == 4 { 8 } else { size };
        for i in 0..2 * size {
            above[i + 1] = line[(x + i.min(real - 1)).min(e.max_x)];
        }
        above[0] = if e.left {
            line[(x - 1).min(e.max_x)]
        } else {
            129
        };
    }
    if e.left {
        for (i, v) in left[..size].iter_mut().enumerate() {
            *v = p.data[(y + i).min(e.max_y) * stride + x - 1];
        }
    }
    let corner = above[0];
    let top = &above[1..];
    let two = |a: u8, b: u8| ((u16::from(a) + u16::from(b) + 1) >> 1) as u8;
    let three =
        |a: u8, b: u8, c: u8| ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8;
    // `top` with the corner at index -1.
    let a = |i: isize| above[(i + 1) as usize];
    let mut pred = [0u8; 1024];
    let pred = &mut pred[..size * size];
    match mode {
        1 => pred
            .chunks_mut(size)
            .for_each(|r| r.copy_from_slice(&top[..size])),
        2 => pred.chunks_mut(size).zip(left).for_each(|(r, l)| r.fill(l)),
        3 => {
            for (i, row) in pred.chunks_mut(size).enumerate() {
                for (j, v) in row.iter_mut().enumerate() {
                    *v = if i + j + 2 < size * 2 {
                        three(top[i + j], top[i + j + 1], top[i + j + 2])
                    } else {
                        top[2 * size - 1]
                    };
                }
            }
        }
        4 => {
            for i in 0..size {
                for j in 0..size {
                    pred[i * size + j] = if i == 0 && j > 0 {
                        three(a(j as isize - 2), a(j as isize - 1), a(j as isize))
                    } else if i == 0 {
                        three(left[0], corner, top[0])
                    } else if j > 0 {
                        pred[(i - 1) * size + j - 1]
                    } else if i == 1 {
                        three(corner, left[0], left[1])
                    } else {
                        three(left[i - 2], left[i - 1], left[i])
                    };
                }
            }
        }
        5 => {
            for i in 0..size {
                for j in 0..size {
                    let k = j as isize;
                    pred[i * size + j] = if i == 0 {
                        two(a(k - 1), a(k))
                    } else if i == 1 && j == 0 {
                        three(left[0], corner, top[0])
                    } else if i == 1 {
                        three(a(k - 2), a(k - 1), a(k))
                    } else if j > 0 {
                        pred[(i - 2) * size + j - 1]
                    } else if i == 2 {
                        three(corner, left[0], left[1])
                    } else {
                        three(left[i - 3], left[i - 2], left[i - 1])
                    };
                }
            }
        }
        6 => {
            for i in 0..size {
                for j in 0..size {
                    let k = j as isize;
                    pred[i * size + j] = match (i, j) {
                        (0, 0) => two(left[0], corner),
                        (_, 0) => two(left[i - 1], left[i]),
                        (0, 1) => three(left[0], corner, top[0]),
                        (1, 1) => three(corner, left[0], left[1]),
                        (_, 1) => three(left[i - 2], left[i - 1], left[i]),
                        (0, _) => three(a(k - 3), a(k - 2), a(k - 1)),
                        _ => pred[(i - 1) * size + j - 2],
                    };
                }
            }
        }
        7 => {
            pred[(size - 1) * size..].fill(left[size - 1]);
            for i in 0..size - 1 {
                pred[i * size] = two(left[i], left[i + 1]);
                let next = left[(i + 2).min(size - 1)];
                pred[i * size + 1] = three(left[i], left[i + 1], next);
            }
            for i in (0..size - 1).rev() {
                for j in 2..size {
                    pred[i * size + j] = pred[(i + 1) * size + j - 2];
                }
            }
        }
        8 => {
            for (i, row) in pred.chunks_mut(size).enumerate() {
                for (j, v) in row.iter_mut().enumerate() {
                    let k = i / 2 + j;
                    *v = if i & 1 != 0 {
                        three(top[k], top[k + 1], top[k + 2])
                    } else {
                        two(top[k], top[k + 1])
                    };
                }
            }
        }
        9 => {
            for (row, &l) in pred.chunks_mut(size).zip(&left) {
                for (v, &t) in row.iter_mut().zip(top) {
                    let sum = i16::from(t) + i16::from(l) - i16::from(corner);
                    *v = sum.clamp(0, 255) as u8;
                }
            }
        }
        _ => {
            let sum = |v: &[u8]| v[..size].iter().map(|&v| u32::from(v)).sum::<u32>();
            let half = size as u32 / 2;
            let dc = match (e.left, e.above) {
                (true, true) => (sum(&left) + sum(top) + size as u32) >> (log2 + 1),
                (true, false) => (sum(&left) + half) >> log2,
                (false, true) => (sum(top) + half) >> log2,
                (false, false) => 128,
            };
            pred.fill(dc as u8);
        }
    }
    for (row, line) in pred
        .chunks(size)
        .zip(p.data[y * stride + x..].chunks_mut(stride))
    {
        line[..size].copy_from_slice(row);
    }
}

/// Where a block is read from, in 1/16 sample units of the reference.
pub(crate) struct Motion {
    pub x: i64,
    pub y: i64,
    pub step_x: usize,
    pub step_y: usize,
    pub filter: usize,
}

/// Longest run of reference samples a block needs: 64 samples at a step of two
/// plus the filter taps.
const SPAN: usize = 136;

fn clip(sum: i32) -> u8 {
    ((sum + 64) >> 7).clamp(0, 255) as u8
}

/// One filter pass: `out[c]` mixes `src[c + t * step]`.
#[inline(always)]
fn convolve(out: &mut [u8], src: &[u8], step: usize, taps: &[i16; 8]) {
    let w = out.len();
    let mut sum = [0i32; 64];
    let sum = &mut sum[..w];
    for (t, &f) in taps.iter().enumerate() {
        for (s, &v) in sum.iter_mut().zip(&src[t * step..][..w]) {
            *s += i32::from(f) * i32::from(v);
        }
    }
    for (o, &s) in out.iter_mut().zip(sum.iter()) {
        *o = clip(s);
    }
}

/// Predicts a `w` x `h` block (at most 64 x 64) into `dst`, or averages it
/// with what `dst` already holds.
pub(crate) fn inter(
    reference: &Plane,
    dst: &mut [u8],
    stride: usize,
    m: Motion,
    w: usize,
    h: usize,
    average: bool,
) {
    let (w, h) = (w.min(64), h.min(64));
    let (step_x, step_y) = (m.step_x.min(32), m.step_y.min(32));
    let (frac_x, frac_y) = ((m.x & 15) as usize, (m.y & 15) as usize);
    let span_w = (((w - 1) * step_x + frac_x) >> 4) + 8;
    let span_h = (((h - 1) * step_y + frac_y) >> 4) + 8;
    let (left, top) = ((m.x >> 4) - 3, (m.y >> 4) - 3);
    let last_x = reference.width as i64 - 1;
    let last_y = reference.height as i64 - 1;

    // Borders repeat the nearest sample: copy the region when it sticks out.
    let mut copy;
    let inside = left >= 0
        && top >= 0
        && left + span_w as i64 - 1 <= last_x
        && top + span_h as i64 - 1 <= last_y;
    let (src, src_stride): (&[u8], usize) = if inside {
        let at = top as usize * reference.stride + left as usize;
        (&reference.data[at..], reference.stride)
    } else {
        copy = [0u8; SPAN * SPAN];
        for (r, row) in copy.chunks_mut(SPAN).take(span_h).enumerate() {
            let y = (top + r as i64).clamp(0, last_y) as usize;
            let line = &reference.data[y * reference.stride..];
            for (c, v) in row[..span_w].iter_mut().enumerate() {
                *v = line[(left + c as i64).clamp(0, last_x) as usize];
            }
        }
        (&copy, SPAN)
    };

    let mut pred = [0u8; 64 * 64];
    let filters = &SUBPEL_FILTERS[m.filter];
    let mut mid = [0u8; 64 * SPAN];
    if step_x == 16 && step_y == 16 {
        // The rows the vertical pass needs, or only the block's own.
        let (skip, rows) = if frac_y == 0 { (3, h) } else { (0, h + 7) };
        for (r, out) in mid.chunks_mut(64).take(rows).enumerate() {
            let line = &src[(r + skip) * src_stride..];
            if frac_x == 0 {
                out[..w].copy_from_slice(&line[3..3 + w]);
            } else {
                convolve(&mut out[..w], line, 1, &filters[frac_x]);
            }
        }
        for (r, out) in pred.chunks_mut(64).take(h).enumerate() {
            if frac_y == 0 {
                out[..w].copy_from_slice(&mid[r * 64..][..w]);
            } else {
                convolve(&mut out[..w], &mid[r * 64..], 64, &filters[frac_y]);
            }
        }
    } else {
        let tap = |pos: usize, at: &dyn Fn(usize) -> u8| {
            let f = &filters[pos & 15];
            clip(
                (0..8)
                    .map(|t| i32::from(f[t]) * i32::from(at((pos >> 4) + t)))
                    .sum(),
            )
        };
        for (r, out) in mid.chunks_mut(64).take(span_h).enumerate() {
            let line = &src[r * src_stride..];
            for (c, v) in out[..w].iter_mut().enumerate() {
                *v = tap(frac_x + step_x * c, &|i| line[i]);
            }
        }
        for (r, out) in pred.chunks_mut(64).take(h).enumerate() {
            for (c, v) in out[..w].iter_mut().enumerate() {
                *v = tap(frac_y + step_y * r, &|i| mid[i * 64 + c]);
            }
        }
    }
    for (row, line) in pred.chunks(64).take(h).zip(dst.chunks_mut(stride)) {
        if average {
            for (d, &s) in line[..w].iter_mut().zip(row) {
                *d = ((u16::from(*d) + u16::from(s) + 1) >> 1) as u8;
            }
        } else {
            line[..w].copy_from_slice(&row[..w]);
        }
    }
}
