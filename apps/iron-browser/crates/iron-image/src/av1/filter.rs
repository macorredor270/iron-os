//! Filters run over the whole frame once it is decoded: deblocking, the
//! directional filter, horizontal upscaling and restoration.

use super::block::{Mi, TX_LOG2, chroma_tx};
use super::header::{
    Frame, RESTORE_GUIDED, RESTORE_NONE, RESTORE_WIENER, SEGMENT_FILTER, Sequence,
};
use super::tables::{SGR, UPSCALE};
use super::{Plane, Unit};
use alloc::vec::Vec;

// ---------------------------------------------------------------- Deblocking

struct Limits {
    inner: i32,
    outer: i32,
    variance: i32,
    /// Differences allowed in flat areas.
    flat: i32,
    depth: u32,
}

/// Filter level of an edge from the side of block `mi`.
fn level(h: &Frame, mi: &Mi, delta: Option<&[i8; 4]>, index: usize) -> i32 {
    let delta = delta.map_or(0, |d| {
        i32::from(d[if h.delta_lf_multi { index } else { 0 }])
    });
    let mut v = (h.filter_level[index] + delta).clamp(0, 63);
    if let Some(d) = h.features[usize::from(mi.segment)][SEGMENT_FILTER + index] {
        v = (v + d).clamp(0, 63);
    }
    if let Some(d) = h.filter_delta {
        v = (v + (d << (v >> 5))).clamp(0, 63);
    }
    v
}

pub fn deblock(s: &Sequence, h: &Frame, planes: &mut [Plane], blocks: &[Mi], deltas: &[[i8; 4]]) {
    if h.filter_level[0] == 0 && h.filter_level[1] == 0 {
        return;
    }
    for (p, plane) in planes.iter_mut().enumerate() {
        if p > 0 && h.filter_level[1 + p] == 0 {
            continue;
        }
        let (sx, sy) = if p > 0 { (s.sub_x, s.sub_y) } else { (0, 0) };
        for horizontal in [false, true] {
            let index = if p == 0 {
                usize::from(horizontal)
            } else {
                p + 1
            };
            for row in (0..h.rows).step_by(1 << sy) {
                if row * 4 >= h.height || horizontal && row == 0 {
                    continue;
                }
                for col in (0..h.cols).step_by(1 << sx) {
                    if col * 4 >= h.width || !horizontal && col == 0 {
                        continue;
                    }
                    edge(s, h, plane, blocks, deltas, p, index, horizontal, row, col);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn edge(
    s: &Sequence,
    h: &Frame,
    plane: &mut Plane,
    blocks: &[Mi],
    deltas: &[[i8; 4]],
    p: usize,
    index: usize,
    horizontal: bool,
    row: usize,
    col: usize,
) {
    let (sx, sy) = if p > 0 { (s.sub_x, s.sub_y) } else { (0, 0) };
    let here = (row | sy) * h.cols + (col | sx);
    let before = here - if horizontal { h.cols << sy } else { 1 << sx };
    let (mi, other) = (&blocks[here], &blocks[before]);
    let size = |mi: &Mi| {
        let tx = if p == 0 {
            mi.tx
        } else if h.lossless[usize::from(mi.segment)] {
            0
        } else {
            chroma_tx(mi.size, sx, sy)
        };
        let (w, h) = TX_LOG2[usize::from(tx)];
        u32::from(if horizontal { h } else { w })
    };
    let (x, y) = (col * 4 >> sx, row * 4 >> sy);
    let log2 = size(mi);
    // Every transform edge of an intra block is filtered.
    if if horizontal { y } else { x } & ((1 << log2) - 1) != 0 {
        return;
    }
    let reach = 1usize << log2.min(size(other)).min(if p == 0 { 4 } else { 3 });
    let mut lvl = level(h, mi, deltas.get(here), index);
    if lvl == 0 {
        lvl = level(h, other, deltas.get(before), index);
    }
    if lvl == 0 {
        return;
    }
    let shift = match h.sharpness {
        5.. => 2,
        1.. => 1,
        _ => 0,
    };
    let mut inner = (lvl >> shift).max(1);
    if h.sharpness > 0 {
        inner = inner.min(9 - h.sharpness).max(1);
    }
    let up = s.depth - 8;
    let limits = Limits {
        inner: inner << up,
        outer: (2 * (lvl + 2) + inner) << up,
        variance: (lvl >> 4) << up,
        flat: 1 << up,
        depth: s.depth,
    };
    let at = y * plane.stride + x;
    let (across, along) = if horizontal {
        (plane.stride, 1)
    } else {
        (1, plane.stride)
    };
    for i in 0..4 {
        smooth(
            &mut plane.data,
            at + i * along,
            across,
            reach,
            p > 0,
            &limits,
        );
    }
}

/// Filters the samples on both sides of `at`, `step` apart.
#[inline(always)]
fn smooth(data: &mut [u16], at: usize, step: usize, reach: usize, chroma: bool, l: &Limits) {
    let q = |i: usize| i32::from(data[at + i * step]);
    let p = |i: usize| i32::from(data[at - (i + 1) * step]);
    let far = |a: i32, b: i32, most: i32| (a - b).abs() > most;
    let (p0, p1, q0, q1) = (p(0), p(1), q(0), q(1));
    if far(p1, p0, l.inner)
        || far(q1, q0, l.inner)
        || (p0 - q0).abs() * 2 + (p1 - q1).abs() / 2 > l.outer
    {
        return;
    }
    let mut flat = false;
    if reach >= 8 {
        if far(p(2), p1, l.inner) || far(q(2), q1, l.inner) {
            return;
        }
        flat = !(far(p1, p0, l.flat)
            || far(q1, q0, l.flat)
            || far(p(2), p0, l.flat)
            || far(q(2), q0, l.flat));
        if !chroma {
            if far(p(3), p(2), l.inner) || far(q(3), q(2), l.inner) {
                return;
            }
            flat &= !(far(p(3), p0, l.flat) || far(q(3), q0, l.flat));
        }
    }
    if !flat {
        narrow(data, at, step, [p1, p0, q0, q1], l);
        return;
    }
    let flatter = reach >= 16 && (4..7).all(|i| !far(p(i), p0, l.flat) && !far(q(i), q0, l.flat));
    if flatter {
        wide::<6, 1, 4>(data, at, step);
    } else if chroma {
        wide::<2, 1, 3>(data, at, step);
    } else {
        wide::<3, 0, 3>(data, at, step);
    }
}

fn narrow(data: &mut [u16], at: usize, step: usize, near: [i32; 4], l: &Limits) {
    let middle = 0x80 << (l.depth - 8);
    let top = 1 << (l.depth - 1);
    let limit = |v: i32| v.clamp(-top, top - 1);
    let [p1, p0, q0, q1] = near.map(|v| v - middle);
    let varied = (p1 - p0).abs() > l.variance || (q1 - q0).abs() > l.variance;
    let base = if varied { limit(p1 - q1) } else { 0 };
    let base = limit(base + 3 * (q0 - p0));
    let down = limit(base + 4) >> 3;
    let up = limit(base + 3) >> 3;
    data[at] = (limit(q0 - down) + middle) as u16;
    data[at - step] = (limit(p0 + up) + middle) as u16;
    if !varied {
        let half = (down + 1) >> 1;
        data[at + step] = (limit(q1 - half) + middle) as u16;
        data[at - 2 * step] = (limit(p1 + half) + middle) as u16;
    }
}

/// A low pass filter over `N` samples on each side, the middle `2 * TWICE + 1`
/// ones counting double.
fn wide<const N: usize, const TWICE: usize, const LOG2: u32>(
    data: &mut [u16],
    at: usize,
    step: usize,
) {
    let mut v = [0u32; 14];
    let count = 2 * N + 2;
    let first = at - (N + 1) * step;
    for (i, v) in v[..count].iter_mut().enumerate() {
        *v = u32::from(data[first + i * step]);
    }
    for i in 1..=2 * N {
        let mut sum = 1 << (LOG2 - 1);
        for j in 0..=2 * N {
            let from = (i + j).saturating_sub(N).min(count - 1);
            sum += v[from] << u32::from(j.abs_diff(N) <= TWICE);
        }
        data[first + i * step] = (sum >> LOG2) as u16;
    }
}

// -------------------------------------------------------- Directional filter

const DIRECTIONS: [[(isize, isize); 2]; 8] = [
    [(-1, 1), (-2, 2)],
    [(0, 1), (-1, 2)],
    [(0, 1), (0, 2)],
    [(0, 1), (1, 2)],
    [(1, 1), (2, 2)],
    [(1, 0), (2, 1)],
    [(1, 0), (2, 0)],
    [(1, 0), (2, -1)],
];

/// The filtered planes, or `None` when nothing would change.
pub fn directional(
    s: &Sequence,
    h: &Frame,
    planes: &[Plane],
    blocks: &[Mi],
    chosen: &[i8],
) -> Option<Vec<Plane>> {
    if h.cdef.iter().flatten().all(|&v| v == 0) {
        return None;
    }
    let mut out = planes.to_vec();
    let up = s.depth - 8;
    for row in (0..h.rows).step_by(2) {
        for col in (0..h.cols).step_by(2) {
            let set = chosen[(row >> 4) * h.cols.div_ceil(16) + (col >> 4)];
            let at = row * h.cols + col;
            if set < 0
                || blocks[at].skip
                    && blocks[at + 1].skip
                    && blocks[at + h.cols].skip
                    && blocks[at + h.cols + 1].skip
            {
                continue;
            }
            let [y_main, y_second, uv_main, uv_second] = h.cdef[set as usize];
            if y_main | y_second | uv_main | uv_second == 0 {
                continue;
            }
            let (direction, variance) = direction(&planes[0], col * 4, row * 4, s.depth);
            let mut main = y_main << up;
            if main != 0 {
                let strength = match variance >> 6 {
                    0 => 0,
                    v => v.ilog2().min(12) as i32,
                };
                main = if variance != 0 {
                    (main * (4 + strength) + 8) >> 4
                } else {
                    0
                };
            }
            let filter = Directional {
                main,
                second: y_second << up,
                damping: h.cdef_damping + up as i32,
                direction: if y_main == 0 { 0 } else { direction },
                up,
            };
            filter.run(&planes[0], &mut out[0], col * 4, row * 4, 8, 8);
            if s.mono {
                continue;
            }
            let turned = match (s.sub_x, s.sub_y) {
                (0, 1) => [1, 2, 2, 2, 3, 4, 6, 0][direction],
                (1, 0) => [7, 0, 2, 4, 5, 6, 6, 6][direction],
                _ => direction,
            };
            let filter = Directional {
                main: uv_main << up,
                second: uv_second << up,
                damping: h.cdef_damping + up as i32 - 1,
                direction: if uv_main == 0 { 0 } else { turned },
                up,
            };
            let (x, y) = (col * 4 >> s.sub_x, row * 4 >> s.sub_y);
            for p in 1..3 {
                filter.run(&planes[p], &mut out[p], x, y, 8 >> s.sub_x, 8 >> s.sub_y);
            }
        }
    }
    Some(out)
}

/// The main direction of an 8x8 block and how much it stands out.
fn direction(plane: &Plane, x: usize, y: usize, depth: u32) -> (usize, u32) {
    let mut partial = [[0i32; 15]; 8];
    for i in 0..8 {
        let row = &plane.data[(y + i) * plane.stride + x..][..8];
        for (j, &v) in row.iter().enumerate() {
            let v = i32::from(v >> (depth - 8)) - 128;
            partial[0][i + j] += v;
            partial[1][i + j / 2] += v;
            partial[2][i] += v;
            partial[3][3 + i - j / 2] += v;
            partial[4][7 + i - j] += v;
            partial[5][3 - i / 2 + j] += v;
            partial[6][j] += v;
            partial[7][i / 2 + j] += v;
        }
    }
    let square = |v: i32| (v * v) as u32;
    let mut cost = [0u32; 8];
    for i in [2, 6] {
        cost[i] = partial[i][..8].iter().map(|&v| square(v)).sum::<u32>() * 105;
    }
    for i in [0, 4] {
        let line = &partial[i];
        cost[i] = square(line[7]) * 105;
        for (j, weight) in [840, 420, 280, 210, 168, 140, 120].into_iter().enumerate() {
            cost[i] += (square(line[j]) + square(line[14 - j])) * weight;
        }
    }
    for i in [1, 3, 5, 7] {
        let line = &partial[i];
        cost[i] = line[3..8].iter().map(|&v| square(v)).sum::<u32>() * 105;
        for (j, weight) in [420, 210, 140].into_iter().enumerate() {
            cost[i] += (square(line[j]) + square(line[10 - j])) * weight;
        }
    }
    let mut best = 0;
    for i in 1..8 {
        if cost[i] > cost[best] {
            best = i;
        }
    }
    (best, (cost[best] - cost[best ^ 4]) >> 10)
}

struct Directional {
    main: i32,
    second: i32,
    damping: i32,
    direction: usize,
    up: u32,
}

/// Marks samples outside the picture in a copied block.
const OUTSIDE: u16 = 0x8000;

/// A sample to look at on both sides of each one.
#[derive(Clone, Copy, Default)]
struct Tap {
    offset: isize,
    weight: i16,
    threshold: i16,
    shift: u32,
}

impl Directional {
    fn run(&self, from: &Plane, to: &mut Plane, x: usize, y: usize, w: usize, h: usize) {
        let inside = x >= 2 && y >= 2 && x + w + 2 <= from.width && y + h + 2 <= from.height;
        if inside {
            self.sized::<false>(&from.data, from.stride, y * from.stride + x, to, x, y, w, h);
            return;
        }
        let mut copy = [OUTSIDE; 16 * 12];
        for (i, line) in copy.chunks_exact_mut(16).take(h + 4).enumerate() {
            let Some(row) = (y + i).checked_sub(2).filter(|&r| r < from.height) else {
                continue;
            };
            let first = x.saturating_sub(2);
            let last = (x + w + 2).min(from.width);
            line[first + 2 - x..][..last - first]
                .copy_from_slice(&from.data[row * from.stride + first..][..last - first]);
        }
        self.sized::<true>(&copy, 16, 2 * 16 + 2, to, x, y, w, h);
    }

    #[allow(clippy::too_many_arguments)]
    fn sized<const EDGE: bool>(
        &self,
        data: &[u16],
        stride: usize,
        at: usize,
        to: &mut Plane,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
    ) {
        let shift = |threshold: i32| match threshold {
            0 => 0,
            t => (self.damping - t.ilog2() as i32).max(0) as u32,
        };
        let main_taps = [[4, 2], [3, 3]][(self.main >> self.up & 1) as usize];
        // Samples that cannot count are left out: they would not change the
        // limits of the result either.
        let mut taps = [Tap::default(); 6];
        let mut count = 0;
        for (turn, weights, threshold) in [
            (self.direction, main_taps, self.main),
            ((self.direction + 6) & 7, [2, 1], self.second),
            ((self.direction + 2) & 7, [2, 1], self.second),
        ] {
            if threshold == 0 {
                continue;
            }
            for (k, weight) in weights.into_iter().enumerate() {
                let (dy, dx) = DIRECTIONS[turn][k];
                taps[count] = Tap {
                    offset: dy * stride as isize + dx,
                    weight,
                    threshold: threshold as i16,
                    shift: shift(threshold),
                };
                count += 1;
            }
        }
        let taps = &taps[..count];
        if taps.is_empty() {
            return;
        }
        for i in 0..h {
            let out = &mut to.data[(y + i) * to.stride + x..];
            if w == 8 {
                filter_line::<8, EDGE>(data, at + i * stride, taps, out);
            } else {
                filter_line::<4, EDGE>(data, at + i * stride, taps, out);
            }
        }
    }
}

/// Filters `W` samples at `at`.
#[inline(always)]
fn filter_line<const W: usize, const EDGE: bool>(
    data: &[u16],
    at: usize,
    taps: &[Tap],
    out: &mut [u16],
) {
    let load = |at: usize| -> [i16; W] {
        let line = &data[at..at + W];
        core::array::from_fn(|j| line[j] as i16)
    };
    let here = load(at);
    let (mut sum, mut low, mut high) = ([0i16; W], here, here);
    for tap in taps {
        for offset in [-tap.offset, tap.offset] {
            let mut p = load((at as isize + offset) as usize);
            for j in 0..W {
                if EDGE && p[j] == OUTSIDE as i16 {
                    p[j] = here[j];
                }
                let d = p[j] - here[j];
                let size = d.max(-d);
                let v = size.min((tap.threshold - (size >> tap.shift)).max(0));
                let sign = d >> 15;
                sum[j] += tap.weight * ((v ^ sign) - sign);
                low[j] = low[j].min(p[j]);
                high[j] = high[j].max(p[j]);
            }
        }
    }
    for (j, o) in out[..W].iter_mut().enumerate() {
        let v = here[j] + ((8 + sum[j] + (sum[j] >> 15)) >> 4);
        *o = v.max(low[j]).min(high[j]) as u16;
    }
}

// ----------------------------------------------------------------- Upscaling

/// Stretches a plane to `width` samples across.
pub fn upscale(plane: &Plane, from: usize, width: usize, rows: usize, depth: u32) -> Plane {
    let mut out = Plane::new(width, rows);
    let step = ((from << 14) + width / 2) / width;
    let error = (width * step) as i64 - (from << 14) as i64;
    let start =
        (-(((width - from) << 13) as i64) + width as i64 / 2) / width as i64 + 128 - error / 2;
    let start = (start & 0x3fff) as isize;
    let last = plane.width as isize - 1;
    let max = (1 << depth) - 1;
    for y in 0..rows {
        let source = &plane.data[y * plane.stride..][..plane.width];
        let row = &mut out.data[y * out.stride..][..width];
        for (x, o) in row.iter_mut().enumerate() {
            let at = start + (x * step) as isize - (1 << 14);
            let first = (at >> 14) - 3;
            let taps = &UPSCALE[((at & 0x3fff) >> 8) as usize * 8..][..8];
            let mut sum = 64;
            for (k, &tap) in taps.iter().enumerate() {
                let i = (first + k as isize).clamp(0, last) as usize;
                sum += i32::from(tap) * i32::from(source[i]);
            }
            *o = (sum >> 7).clamp(0, max) as u16;
        }
    }
    out
}

// --------------------------------------------------------------- Restoration

/// Samples needed around those restored.
const PAD: usize = 3;
const SIDE: usize = 64 + 2 * PAD;

/// Restores the planes, reading `before` (not directionally filtered) beyond
/// each band of 64 rows.
pub fn restore(
    s: &Sequence,
    h: &Frame,
    before: &[Plane],
    after: &[Plane],
    units: &[Vec<Unit>; 3],
) -> Vec<Plane> {
    let mut out = after.to_vec();
    let mut source = [[0u16; SIDE]; SIDE];
    for p in 0..after.len() {
        if h.restoration[p] == RESTORE_NONE {
            continue;
        }
        let (sx, sy) = if p > 0 { (s.sub_x, s.sub_y) } else { (0, 0) };
        let size = h.restoration_size[p];
        let width = (h.upscaled + sx) >> sx;
        let height = (h.height + sy) >> sy;
        let across = Frame::units(size, width);
        let down = Frame::units(size, height);
        let mut top = 0;
        while top < height {
            // Bands start eight luma rows early.
            let band = ((top << sy) + 8) / 64;
            let first = (band as isize * 64 - 8) >> sy;
            let last = first + (64 >> sy) - 1;
            let rows = ((last + 1) as usize).min(height) - top;
            let line = (((top << sy) + 8) >> sy) / size;
            let line = line.min(down - 1);
            for left in (0..width).step_by(size.min(64)) {
                let cols = size.min(64).min(width - left);
                let unit = &units[p][line * across + (left / size).min(across - 1)];
                if unit.kind == RESTORE_NONE {
                    continue;
                }
                for (i, line) in source[..rows + 2 * PAD].iter_mut().enumerate() {
                    let y = (top + i) as isize - PAD as isize;
                    let y = y.clamp(0, height as isize - 1);
                    let (plane, y) = if y < first {
                        (&before[p], y.max(first - 2))
                    } else if y > last {
                        (&before[p], y.min(last + 2))
                    } else {
                        (&after[p], y)
                    };
                    let row = &plane.data[y as usize * plane.stride..][..width];
                    if left >= PAD && left + cols + PAD <= width {
                        line[..cols + 2 * PAD]
                            .copy_from_slice(&row[left - PAD..][..cols + 2 * PAD]);
                    } else {
                        for (j, o) in line[..cols + 2 * PAD].iter_mut().enumerate() {
                            *o = row[(left + j).saturating_sub(PAD).min(width - 1)];
                        }
                    }
                }
                let plane = &mut out[p];
                let to = &mut plane.data[top * plane.stride + left..];
                match unit.kind {
                    RESTORE_WIENER => {
                        wiener(unit, &source, to, plane.stride, cols, rows, s.depth);
                    }
                    RESTORE_GUIDED => {
                        guided(unit, &source, to, plane.stride, cols, rows, s.depth);
                    }
                    _ => {}
                }
            }
            top += rows;
        }
    }
    out
}

fn wiener(
    unit: &Unit,
    source: &[[u16; SIDE]; SIDE],
    out: &mut [u16],
    stride: usize,
    w: usize,
    h: usize,
    depth: u32,
) {
    let taps = |c: [i8; 3]| {
        let [a, b, c] = c.map(i32::from);
        [a, b, c, 128 - 2 * (a + b + c), c, b, a]
    };
    let (vertical, horizontal) = (taps(unit.wiener[0]), taps(unit.wiener[1]));
    let first = if depth == 12 { 5 } else { 3 };
    let second = 14 - first;
    let offset = 1i32 << (depth + 7 - first - 1);
    let limit = (1i32 << (depth + 1 + 7 - first)) - 1;
    let mut middle = [[0i32; 64]; SIDE];
    for (row, line) in middle[..h + 6].iter_mut().zip(source) {
        for (x, o) in row[..w].iter_mut().enumerate() {
            let near = &line[x..x + 7];
            let mut sum = 1 << (first - 1);
            for k in 0..7 {
                sum += horizontal[k] * i32::from(near[k]);
            }
            *o = (sum >> first).clamp(-offset, limit - offset);
        }
    }
    let max = (1 << depth) - 1;
    for y in 0..h {
        let row = &mut out[y * stride..][..w];
        for (x, o) in row.iter_mut().enumerate() {
            let mut sum = 1 << (second - 1);
            for k in 0..7 {
                sum += vertical[k] * middle[y + k][x];
            }
            *o = (sum >> second).clamp(0, max) as u16;
        }
    }
}

fn guided(
    unit: &Unit,
    source: &[[u16; SIDE]; SIDE],
    out: &mut [u16],
    stride: usize,
    w: usize,
    h: usize,
    depth: u32,
) {
    let set = &SGR[usize::from(unit.set) * 4..][..4];
    let mut smooth = [[[0i32; 64]; 64]; 2];
    for pass in 0..2 {
        if set[pass * 2] != 0 {
            box_filter(
                source,
                &mut smooth[pass],
                w,
                h,
                usize::from(set[pass * 2]),
                u32::from(set[pass * 2 + 1]),
                depth,
            );
        }
    }
    let [w0, w1] = unit.weights.map(i32::from);
    let w2 = 128 - w0 - w1;
    let max = (1 << depth) - 1;
    for y in 0..h {
        for x in 0..w {
            let u = i32::from(source[y + PAD][x + PAD]) << 4;
            let a = if set[0] != 0 { smooth[0][y][x] } else { u };
            let b = if set[2] != 0 { smooth[1][y][x] } else { u };
            let v = w1 * u + w0 * a + w2 * b;
            out[y * stride + x] = ((v + 1024) >> 11).clamp(0, max) as u16;
        }
    }
}

fn box_filter(
    source: &[[u16; SIDE]; SIDE],
    out: &mut [[i32; 64]; 64],
    w: usize,
    h: usize,
    radius: usize,
    strength: u32,
    depth: u32,
) {
    let side = 2 * radius + 1;
    let n = (side * side) as u32;
    let scale = {
        let e = n * n * strength;
        ((1 << 20) + e / 2) / e
    };
    let inverse = (4096 + n / 2) / n;
    let up = depth - 8;
    let round = |v: u32, bits: u32| {
        if bits == 0 {
            v
        } else {
            (v + (1 << (bits - 1))) >> bits
        }
    };
    let coarse = radius == 2;
    // One more sample on every side; the sums start at `PAD - 1 - radius`.
    let mut a = [[0i32; 66]; 66];
    let mut b = [[0i32; 66]; 66];
    for y in 0..h + 2 {
        if coarse && y & 1 != 0 {
            continue;
        }
        let mut squares = [0u32; SIDE];
        let mut sums = [0u32; SIDE];
        for line in &source[y + 2 - radius..][..side] {
            for x in 0..w + 2 * PAD {
                let v = u32::from(line[x]);
                squares[x] += v * v;
                sums[x] += v;
            }
        }
        for x in 0..w + 2 {
            let near = x + 2 - radius..x + 3 + radius;
            let square: u32 = squares[near.clone()].iter().sum();
            let sum: u32 = sums[near].iter().sum();
            let d = round(sum, up);
            let p = (round(square, 2 * up) * n).saturating_sub(d * d);
            let z = ((u64::from(p) * u64::from(scale) + (1 << 19)) >> 20) as u32;
            let a2 = match z {
                255.. => 256,
                0 => 1,
                _ => ((z << 8) + z / 2) / (z + 1),
            };
            a[y][x] = a2 as i32;
            b[y][x] = round((256 - a2) * sum * inverse, 12) as i32;
        }
    }
    for y in 0..h {
        for x in 0..w {
            let across = |t: &[[i32; 66]; 66], y: usize, middle: i32, sides: i32| {
                t[y][x + 1] * middle + (t[y][x] + t[y][x + 2]) * sides
            };
            let total = |t: &[[i32; 66]; 66]| {
                if !coarse {
                    across(t, y, 4, 3) + across(t, y + 1, 4, 4) + across(t, y + 2, 4, 3)
                } else if y & 1 == 0 {
                    across(t, y, 6, 5) + across(t, y + 2, 6, 5)
                } else {
                    across(t, y + 1, 6, 5)
                }
            };
            let shift = if coarse && y & 1 != 0 { 8 } else { 9 };
            let v = total(&a) * i32::from(source[y + PAD][x + PAD]) + total(&b);
            out[y][x] = (v + (1 << (shift - 1))) >> shift;
        }
    }
}
