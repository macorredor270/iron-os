//! Prediction of blocks from the samples around them.

use super::tables::{DERIVATIVE, FILTER_TAPS, SMOOTH};

pub const DC: u8 = 0;
pub const VERTICAL: u8 = 1;
const D67: u8 = 8;
pub const SMOOTH_BOTH: u8 = 9;
const SMOOTH_V: u8 = 10;
pub const SMOOTH_H: u8 = 11;
pub const CFL: u8 = 13;

pub fn is_directional(mode: u8) -> bool {
    (VERTICAL..=D67).contains(&mode)
}

const ANGLES: [i32; 9] = [0, 90, 180, 45, 135, 113, 157, 203, 67];

/// Where the corner sample sits in an edge; the rest follow it.
pub const CORNER: usize = 16;
/// Room for two 64 sample sides, doubled only for short ones.
pub const EDGE: usize = CORNER + 1 + 128 + 16;

/// The samples above and to the left of a block, both with the corner.
pub struct Edges {
    pub above: [u16; EDGE],
    pub left: [u16; EDGE],
    pub have_above: bool,
    pub have_left: bool,
}

/// How to predict a block.
pub struct Intra {
    pub mode: u8,
    /// Steps of three degrees added to the angle of the mode.
    pub angle_delta: i32,
    /// Recursive filter to use instead of the mode.
    pub filter: Option<u8>,
    /// Whether edges are filtered, and whether a neighbour is smooth.
    pub edge_filter: Option<bool>,
    /// Samples across and down that lie within the frame.
    pub visible: (usize, usize),
    pub depth: u32,
}

/// Predicts `w` by `h` samples into `out`.
pub fn intra(p: &Intra, e: &mut Edges, out: &mut [u16], stride: usize, w: usize, h: usize) {
    if let Some(kind) = p.filter {
        recursive(kind, e, out, stride, w, h, p.depth);
    } else if is_directional(p.mode) {
        directional(p, e, out, stride, w, h);
    } else {
        let above = &e.above[CORNER + 1..][..w];
        let left = &e.left[CORNER + 1..][..h];
        let rows = out.chunks_mut(stride).take(h);
        match p.mode {
            DC => {
                let sum = |s: &[u16]| s.iter().map(|&v| u32::from(v)).sum::<u32>();
                let v = match (e.have_above, e.have_left) {
                    (true, true) => {
                        let n = (w + h) as u32;
                        (sum(above) + sum(left) + n / 2) / n
                    }
                    (true, false) => (sum(above) + w as u32 / 2) / w as u32,
                    (false, true) => (sum(left) + h as u32 / 2) / h as u32,
                    _ => 1 << (p.depth - 1),
                };
                for row in rows {
                    row[..w].fill(v as u16);
                }
            }
            SMOOTH_BOTH | SMOOTH_V | SMOOTH_H => {
                let (across, down) = (&SMOOTH[w - 4..][..w], &SMOOTH[h - 4..][..h]);
                let (right, bottom) = (u32::from(above[w - 1]), u32::from(left[h - 1]));
                for ((row, &wy), &l) in rows.zip(down).zip(left) {
                    let (wy, l) = (u32::from(wy), u32::from(l));
                    for ((o, &wx), &a) in row.iter_mut().zip(across).zip(above) {
                        let (wx, a) = (u32::from(wx), u32::from(a));
                        let v = wy * a + (256 - wy) * bottom;
                        let u = wx * l + (256 - wx) * right;
                        *o = match p.mode {
                            SMOOTH_V => (v + 128) >> 8,
                            SMOOTH_H => (u + 128) >> 8,
                            _ => (u + v + 256) >> 9,
                        } as u16;
                    }
                }
            }
            _ => {
                let corner = i32::from(e.above[CORNER]);
                for (row, &l) in rows.zip(left) {
                    for (o, &a) in row.iter_mut().zip(above) {
                        let from_left = (i32::from(a) - corner).abs();
                        let from_top = (i32::from(l) - corner).abs();
                        let from_corner = (i32::from(a) + i32::from(l) - 2 * corner).abs();
                        *o = if from_left <= from_top && from_left <= from_corner {
                            l
                        } else if from_top <= from_corner {
                            a
                        } else {
                            corner as u16
                        };
                    }
                }
            }
        }
    }
}

fn recursive(kind: u8, e: &Edges, out: &mut [u16], stride: usize, w: usize, h: usize, depth: u32) {
    let taps = &FILTER_TAPS[usize::from(kind) * 56..][..56];
    let max = (1 << depth) - 1;
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(4) {
            let mut near = [0i32; 7];
            for (i, v) in near[..5].iter_mut().enumerate() {
                *v = i32::from(if y == 0 {
                    e.above[CORNER + x + i]
                } else if x == 0 && i == 0 {
                    e.left[CORNER + y]
                } else {
                    out[(y - 1) * stride + x + i - 1]
                });
            }
            for i in 0..2 {
                near[5 + i] = i32::from(if x == 0 {
                    e.left[CORNER + 1 + y + i]
                } else {
                    out[(y + i) * stride + x - 1]
                });
            }
            for (i, taps) in taps.chunks_exact(7).enumerate() {
                let sum: i32 = taps.iter().zip(near).map(|(&t, v)| i32::from(t) * v).sum();
                let v = if sum < 0 {
                    -((-sum + 8) >> 4)
                } else {
                    (sum + 8) >> 4
                };
                out[(y + i / 4) * stride + x + i % 4] = v.clamp(0, max) as u16;
            }
        }
    }
}

fn directional(p: &Intra, e: &mut Edges, out: &mut [u16], stride: usize, w: usize, h: usize) {
    let angle = ANGLES[usize::from(p.mode)] + p.angle_delta * 3;
    let (mut up_above, mut up_left) = (0, 0);
    if let Some(smooth) = p.edge_filter
        && angle != 90
        && angle != 180
    {
        if angle > 90 && angle < 180 && w + h >= 24 {
            let corner = u32::from(e.left[CORNER + 1]) * 5
                + u32::from(e.above[CORNER]) * 6
                + u32::from(e.above[CORNER + 1]) * 5;
            let corner = ((corner + 8) >> 4) as u16;
            e.above[CORNER] = corner;
            e.left[CORNER] = corner;
        }
        let beyond = if angle < 90 { h } else { 0 };
        if e.have_above {
            let size = w.min(p.visible.0) + beyond + 1;
            soften(&mut e.above, size, strength(w + h, smooth, angle - 90));
        }
        if doubles(w + h, smooth, angle - 90) {
            up_above = 1;
            double(&mut e.above, w + beyond, p.depth);
        }
        let beyond = if angle > 180 { w } else { 0 };
        if e.have_left {
            let size = h.min(p.visible.1) + beyond + 1;
            soften(&mut e.left, size, strength(w + h, smooth, angle - 180));
        }
        if doubles(w + h, smooth, angle - 180) {
            up_left = 1;
            double(&mut e.left, h + beyond, p.depth);
        }
    }
    let above = &e.above;
    let left = &e.left;
    let step = |a: i32| i32::from(DERIVATIVE[a as usize]);
    let mix = |edge: &[u16; EDGE], base: i32, shift: i32| {
        let i = (base + CORNER as i32 + 1) as usize;
        let (a, b) = (i32::from(edge[i]), i32::from(edge[i + 1]));
        ((a * (32 - shift) + b * shift + 16) >> 5) as u16
    };
    if angle < 90 {
        let dx = step(angle);
        let last = ((w + h - 1) << up_above) as i32;
        for (i, row) in out.chunks_mut(stride).take(h).enumerate() {
            let at = (i as i32 + 1) * dx;
            let shift = ((at << up_above) >> 1) & 31;
            let start = at >> (6 - up_above);
            for (j, o) in row[..w].iter_mut().enumerate() {
                let base = start + ((j as i32) << up_above);
                *o = if base < last {
                    mix(above, base, shift)
                } else {
                    above[CORNER + 1 + last as usize]
                };
            }
        }
    } else if angle > 90 && angle < 180 {
        let (dx, dy) = (step(180 - angle), step(angle - 90));
        for (i, row) in out.chunks_mut(stride).take(h).enumerate() {
            for (j, o) in row[..w].iter_mut().enumerate() {
                let at = ((j as i32) << 6) - (i as i32 + 1) * dx;
                let base = at >> (6 - up_above);
                *o = if base >= -(1 << up_above) {
                    mix(above, base, ((at << up_above) >> 1) & 31)
                } else {
                    let at = ((i as i32) << 6) - (j as i32 + 1) * dy;
                    mix(left, at >> (6 - up_left), ((at << up_left) >> 1) & 31)
                };
            }
        }
    } else if angle > 180 {
        let dy = step(270 - angle);
        for (i, row) in out.chunks_mut(stride).take(h).enumerate() {
            for (j, o) in row[..w].iter_mut().enumerate() {
                let at = (j as i32 + 1) * dy;
                let base = (at >> (6 - up_left)) + ((i as i32) << up_left);
                *o = mix(left, base, ((at << up_left) >> 1) & 31);
            }
        }
    } else if angle == 90 {
        for row in out.chunks_mut(stride).take(h) {
            row[..w].copy_from_slice(&above[CORNER + 1..][..w]);
        }
    } else {
        for (row, &l) in out.chunks_mut(stride).take(h).zip(&left[CORNER + 1..]) {
            row[..w].fill(l);
        }
    }
}

/// How strongly to filter an edge, from the sides of the block and the
/// angle to the edge.
fn strength(sides: usize, smooth: bool, delta: i32) -> usize {
    let d = delta.abs();
    let pick = |steps: [i32; 3]| {
        // The angles from which each strength applies.
        (0..3).rev().find(|&i| d >= steps[i]).map_or(0, |i| i + 1)
    };
    const NO: i32 = i32::MAX;
    match (smooth, sides) {
        (false, 0..=8) => pick([56, NO, NO]),
        (false, 9..=16) => pick([40, NO, NO]),
        (false, 17..=24) => pick([8, 16, 32]),
        (false, 25..=32) => pick([0, 4, 32]),
        (true, 0..=8) => pick([40, 64, NO]),
        (true, 9..=16) => pick([20, 48, NO]),
        (true, 17..=24) => pick([NO, NO, 4]),
        _ => 3,
    }
}

fn doubles(sides: usize, smooth: bool, delta: i32) -> bool {
    let d = delta.abs();
    d > 0 && d < 40 && sides <= if smooth { 8 } else { 16 }
}

/// Filters `size` samples of an edge, which starts at the corner.
fn soften(edge: &mut [u16; EDGE], size: usize, strength: usize) {
    if strength == 0 {
        return;
    }
    let taps = [[0, 4, 8, 4, 0], [0, 5, 6, 5, 0], [2, 4, 4, 4, 2]][strength - 1];
    let copy = *edge;
    for i in 1..size {
        let mut sum = 8;
        for (j, tap) in taps.into_iter().enumerate() {
            let k = (i + j).saturating_sub(2).min(size - 1);
            sum += tap * u32::from(copy[CORNER + k]);
        }
        edge[CORNER + i] = (sum >> 4) as u16;
    }
}

/// Puts a sample between each two of the edge. The result starts one before
/// the corner.
fn double(edge: &mut [u16; EDGE], size: usize, depth: u32) {
    let mut from = [0i32; 64];
    from[0] = i32::from(edge[CORNER]);
    for i in 0..=size {
        from[i + 1] = i32::from(edge[CORNER + i]);
    }
    from[size + 2] = from[size + 1];
    let max = (1 << depth) - 1;
    edge[CORNER - 1] = from[0] as u16;
    for i in 0..size {
        let v = 9 * (from[i + 1] + from[i + 2]) - from[i] - from[i + 3];
        edge[CORNER + 2 * i] = ((v + 8) >> 4).clamp(0, max) as u16;
        edge[CORNER + 2 * i + 1] = from[i + 2] as u16;
    }
}
