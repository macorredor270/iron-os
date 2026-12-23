//! Outline flattening and antialiasing by exact area coverage: every edge adds
//! the signed area it sweeps in each cell, and a running sum per row gives the
//! non-zero winding coverage of each pixel.

use crate::Coverage;
use crate::math::{ceil, floor, sqrt};
use alloc::vec;
use alloc::vec::Vec;

/// Bounds the work a hostile outline can ask for.
const MAX_EDGES: usize = 50_000;
const MAX_SIDE: f32 = 4096.0;
/// Largest distance, in pixels, between a curve and its chords.
const TOLERANCE: f32 = 0.1;

type Point = (f32, f32);

/// Receives an outline in font units (y up) and keeps it as pixel edges.
pub(crate) struct Pen {
    edges: Vec<[f32; 4]>,
    scale: f32,
    start: Point,
    cur: Point,
    failed: bool,
}

fn mix(a: Point, b: Point, t: f32) -> Point {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
}

fn bend(a: Point, b: Point, c: Point) -> f32 {
    let (x, y) = (a.0 - 2.0 * b.0 + c.0, a.1 - 2.0 * b.1 + c.1);
    sqrt(x * x + y * y)
}

impl Pen {
    pub fn new(scale: f32) -> Self {
        Self {
            edges: Vec::new(),
            scale,
            start: (0.0, 0.0),
            cur: (0.0, 0.0),
            failed: false,
        }
    }

    fn map(&self, x: f32, y: f32) -> Point {
        (x * self.scale, -y * self.scale)
    }

    fn edge(&mut self, to: Point) {
        if self.edges.len() >= MAX_EDGES || !to.0.is_finite() || !to.1.is_finite() {
            self.failed = true;
        } else if to.1 != self.cur.1 || to.0 != self.cur.0 {
            self.edges.push([self.cur.0, self.cur.1, to.0, to.1]);
        }
        self.cur = to;
    }

    pub fn close(&mut self) {
        self.edge(self.start);
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.start = self.map(x, y);
        self.cur = self.start;
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        self.edge(p);
    }

    pub fn quad_to(&mut self, c: Point, p: Point) {
        let (a, b, d) = (self.cur, self.map(c.0, c.1), self.map(p.0, p.1));
        let n = (ceil(sqrt(bend(a, b, d) / (4.0 * TOLERANCE))) as usize).clamp(1, 64);
        for i in 1..=n {
            let t = i as f32 / n as f32;
            self.edge(mix(mix(a, b, t), mix(b, d, t), t));
        }
    }

    pub fn curve_to(&mut self, c1: Point, c2: Point, p: Point) {
        let a = self.cur;
        let (b, c, d) = (
            self.map(c1.0, c1.1),
            self.map(c2.0, c2.1),
            self.map(p.0, p.1),
        );
        let m = bend(a, b, c).max(bend(b, c, d));
        let n = (ceil(sqrt(0.75 * m / TOLERANCE)) as usize).clamp(1, 64);
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let (ab, bc, cd) = (mix(a, b, t), mix(b, c, t), mix(c, d, t));
            self.edge(mix(mix(ab, bc, t), mix(bc, cd, t), t));
        }
    }

    pub fn finish(mut self) -> Option<Coverage> {
        self.close();
        if self.failed || self.edges.is_empty() {
            return None;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for e in &self.edges {
            x0 = x0.min(e[0]).min(e[2]);
            x1 = x1.max(e[0]).max(e[2]);
            y0 = y0.min(e[1]).min(e[3]);
            y1 = y1.max(e[1]).max(e[3]);
        }
        if x0.min(y0) < -1e6 || x1.max(y1) > 1e6 {
            return None;
        }
        let (left, top) = (floor(x0), floor(y0));
        let (w, h) = (ceil(x1) - left, ceil(y1) - top);
        if w < 1.0 || h < 1.0 || w > MAX_SIDE || h > MAX_SIDE {
            return None;
        }
        let (width, height) = (w as usize, h as usize);
        // Two spare cells per row take the carry of edges on the right border.
        let stride = width + 2;
        let mut area = vec![0.0f32; stride * height];
        for e in &self.edges {
            let from = (e[0] - left, e[1] - top);
            let to = (e[2] - left, e[3] - top);
            add_edge(&mut area, stride, w, h, from, to);
        }
        let mut alpha = Vec::with_capacity(width * height);
        for row in area.chunks(stride) {
            let mut sum = 0.0f32;
            for &v in &row[..width] {
                sum += v;
                alpha.push((sum.abs().min(1.0) * 255.0 + 0.5) as u8);
            }
        }
        Some(Coverage {
            x: left as i32,
            y: top as i32,
            width,
            height,
            alpha,
        })
    }
}

fn add_edge(area: &mut [f32], stride: usize, w: f32, h: f32, a: Point, b: Point) {
    if a.1 == b.1 {
        return;
    }
    let (dir, a, b) = if a.1 < b.1 { (1.0, a, b) } else { (-1.0, b, a) };
    let dxdy = (b.0 - a.0) / (b.1 - a.1);
    let mut x = a.0;
    let first = a.1.max(0.0) as usize;
    let last = ceil(b.1.min(h)) as usize;
    for row in first..last {
        let dy = ((row + 1) as f32).min(b.1) - (row as f32).max(a.1);
        let next = x + dxdy * dy;
        let d = dy * dir;
        let (lo, hi) = if x < next { (x, next) } else { (next, x) };
        let (lo, hi) = (lo.clamp(0.0, w), hi.clamp(0.0, w));
        let cells = &mut area[row * stride..(row + 1) * stride];
        let lo_floor = floor(lo);
        let (i0, i1) = (lo_floor as usize, ceil(hi) as usize);
        if i1 <= i0 + 1 {
            let mid = 0.5 * (lo + hi) - lo_floor;
            cells[i0] += d - d * mid;
            cells[i0 + 1] += d * mid;
        } else {
            let s = 1.0 / (hi - lo);
            let f0 = lo - lo_floor;
            let a0 = 0.5 * s * (1.0 - f0) * (1.0 - f0);
            let f1 = hi - ceil(hi) + 1.0;
            let am = 0.5 * s * f1 * f1;
            cells[i0] += d * a0;
            if i1 == i0 + 2 {
                cells[i0 + 1] += d * (1.0 - a0 - am);
            } else {
                let a1 = s * (1.5 - f0);
                cells[i0 + 1] += d * (a1 - a0);
                for cell in &mut cells[i0 + 2..i1 - 1] {
                    *cell += d * s;
                }
                let a2 = a1 + (i1 - i0 - 3) as f32 * s;
                cells[i1 - 1] += d * (1.0 - a2 - am);
            }
            cells[i1] += d * am;
        }
        x = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_covered_pixels_and_winding() {
        let mut pen = Pen::new(1.0);
        // Two overlapping squares of the same direction stay solid.
        for _ in 0..2 {
            pen.move_to(0.5, 0.0);
            pen.line_to(0.5, 2.0);
            pen.line_to(3.0, 2.0);
            pen.line_to(3.0, 0.0);
        }
        let c = pen.finish().unwrap();
        assert_eq!((c.x, c.y, c.width, c.height), (0, -2, 3, 2));
        assert_eq!(c.alpha, [255, 255, 255, 255, 255, 255]);
        let mut pen = Pen::new(1.0);
        pen.move_to(0.0, 0.0);
        pen.line_to(2.0, 2.0);
        pen.line_to(2.0, 0.0);
        assert_eq!(pen.finish().unwrap().alpha, [0, 128, 128, 255]);
    }
}
