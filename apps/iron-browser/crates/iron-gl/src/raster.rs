//! Clipping, set-up, binning into tiles and per-fragment operations.

use alloc::vec::Vec;

use crate::math;
use crate::texture::byte;
use crate::vm::{self, LANES, Op, Reg, Stack, Textures};

const TILE: usize = 64;
/// Sub-pixel precision of the edge functions.
const SUB: i64 = 256;
/// Triangles set up before they are rasterised.
const BATCH: usize = 4096;

#[derive(Clone, Copy)]
pub struct Stencil {
    pub func: u32,
    pub reference: i32,
    pub value_mask: u32,
    pub write_mask: u32,
    pub fail: u32,
    pub depth_fail: u32,
    pub pass: u32,
}

impl Default for Stencil {
    fn default() -> Stencil {
        Stencil {
            func: 0x0207,
            reference: 0,
            value_mask: u32::MAX,
            write_mask: u32::MAX,
            fail: 0x1E00,
            depth_fail: 0x1E00,
            pass: 0x1E00,
        }
    }
}

/// The fixed-function state a draw reads.
#[derive(Clone)]
pub struct State {
    pub viewport: [i32; 4],
    pub scissor: [i32; 4],
    pub scissor_test: bool,
    pub depth_test: bool,
    pub depth_mask: bool,
    pub depth_func: u32,
    pub depth_range: [f32; 2],
    pub stencil_test: bool,
    /// Front, back.
    pub stencil: [Stencil; 2],
    pub blend: bool,
    pub blend_color: [f32; 4],
    pub equation: [u32; 2],
    /// Source and destination of RGB, then of alpha.
    pub factors: [u32; 4],
    pub color_mask: [bool; 4],
    pub cull: bool,
    pub cull_face: u32,
    pub front_face: u32,
    pub offset_fill: bool,
    pub offset: [f32; 2],
    pub line_width: f32,
}

impl Default for State {
    fn default() -> State {
        State {
            viewport: [0; 4],
            scissor: [0; 4],
            scissor_test: false,
            depth_test: false,
            depth_mask: true,
            depth_func: 0x0201,
            depth_range: [0.0, 1.0],
            stencil_test: false,
            stencil: [Stencil::default(); 2],
            blend: false,
            blend_color: [0.0; 4],
            equation: [0x8006; 2],
            factors: [1, 0, 1, 0],
            color_mask: [true; 4],
            cull: false,
            cull_face: 0x0405,
            front_face: 0x0901,
            offset_fill: false,
            offset: [0.0; 2],
            line_width: 1.0,
        }
    }
}

/// What is drawn on. Rows go from the bottom up, as GL counts them.
#[derive(Default)]
pub struct Target {
    pub width: usize,
    pub height: usize,
    pub color: Option<Vec<u8>>,
    pub depth: Option<Vec<f32>>,
    pub stencil: Option<Vec<u8>>,
    pub has_alpha: bool,
}

impl Target {
    /// The rectangle drawing is limited to: `x0, y0, x1, y1`.
    pub fn bounds(&self, state: &State) -> [i32; 4] {
        let mut b = [0, 0, self.width as i32, self.height as i32];
        if state.scissor_test {
            let [x, y, w, h] = state.scissor;
            b = [
                b[0].max(x),
                b[1].max(y),
                b[2].min(x.saturating_add(w)),
                b[3].min(y.saturating_add(h)),
            ];
        }
        b
    }
}

fn compare(func: u32, a: f32, b: f32) -> bool {
    match func {
        0x0200 => false,
        0x0201 => a < b,
        0x0202 => a == b,
        0x0203 => a <= b,
        0x0204 => a > b,
        0x0205 => a != b,
        0x0206 => a >= b,
        _ => true,
    }
}

fn stencil_op(op: u32, value: u8, reference: u8) -> u8 {
    match op {
        0 => 0,
        0x1E01 => reference,
        0x1E02 => value.saturating_add(1),
        0x1E03 => value.saturating_sub(1),
        0x150A => !value,
        0x8507 => value.wrapping_add(1),
        0x8508 => value.wrapping_sub(1),
        _ => value,
    }
}

/// The state of one fragment shader and the memory it runs in.
pub struct Fragments<'a> {
    pub code: &'a [Op],
    pub regs: Vec<Reg>,
    pub stack: Stack,
    pub textures: &'a dyn Textures,
    pub output: usize,
    pub frag_coord: usize,
    pub front_facing: usize,
    pub point_coord: usize,
    /// Fragment register of each interpolated component.
    pub inputs: Vec<usize>,
    pub discards: bool,
}

/// A vertex after the shader: clip position, point size, varyings.
pub const HEADER: usize = 5;

struct Triangle {
    /// Edge functions at the origin, and their steps per pixel.
    edge: [[i64; 3]; 3],
    inverse_area: f32,
    /// Window depth and `1/w` of each vertex.
    z: [f32; 3],
    w: [f32; 3],
    /// Each varying over `w`, three per component.
    values: usize,
    front: bool,
    /// Centre and size of a point.
    point: Option<[f32; 3]>,
    /// Pixels covered, `x0, y0, x1, y1`.
    bounds: [i32; 4],
}

pub struct Raster<'a, 'b> {
    pub state: &'a State,
    pub target: &'a mut Target,
    pub fragments: Fragments<'b>,
    /// Instructions the frame may still spend.
    pub budget: &'a mut u64,
    triangles: Vec<Triangle>,
    values: Vec<f32>,
    bins: Vec<Vec<u32>>,
    stride: usize,
}

impl<'a, 'b> Raster<'a, 'b> {
    pub fn new(
        state: &'a State,
        target: &'a mut Target,
        fragments: Fragments<'b>,
        budget: &'a mut u64,
    ) -> Raster<'a, 'b> {
        let columns = target.width.div_ceil(TILE);
        let rows = target.height.div_ceil(TILE);
        Raster {
            bins: (0..columns * rows).map(|_| Vec::new()).collect(),
            stride: HEADER + fragments.inputs.len(),
            state,
            target,
            fragments,
            budget,
            triangles: Vec::new(),
            values: Vec::new(),
        }
    }

    /// How far `v` is inside clip plane `plane`.
    fn distance(v: &[f32], plane: usize) -> f32 {
        let w = v[3];
        match plane {
            0 => w - 1e-6,
            1 => w + v[0],
            2 => w - v[0],
            3 => w + v[1],
            4 => w - v[1],
            5 => w + v[2],
            _ => w - v[2],
        }
    }

    /// Window coordinates and depth of a vertex with `w > 0`.
    fn window(&self, v: &[f32]) -> [f32; 3] {
        let [x, y, w, h] = self.state.viewport.map(|v| v as f32);
        let [near, far] = self.state.depth_range;
        let k = 1.0 / v[3];
        [
            x + (v[0] * k + 1.0) * 0.5 * w,
            y + (v[1] * k + 1.0) * 0.5 * h,
            near + (v[2] * k + 1.0) * 0.5 * (far - near),
        ]
    }

    pub fn triangle(&mut self, a: &[f32], b: &[f32], c: &[f32]) {
        let corners = [a, b, c];
        if corners
            .iter()
            .any(|v| !v[..4].iter().all(|x| x.is_finite()))
        {
            return;
        }
        let mut outside = 0u8;
        for plane in 0..7 {
            let out = corners
                .iter()
                .filter(|v| Self::distance(v, plane) < 0.0)
                .count();
            if out == 3 {
                return;
            }
            outside |= u8::from(out > 0) << plane;
        }
        if outside == 0 {
            self.set_up([a, b, c], None, None);
            return;
        }
        // Sutherland-Hodgman against the planes that cut it.
        let stride = self.stride;
        let mut polygon: Vec<f32> = corners.concat();
        for plane in 0..7 {
            if outside & (1 << plane) == 0 {
                continue;
            }
            let n = polygon.len() / stride;
            let mut next = Vec::with_capacity(polygon.len() + stride);
            for i in 0..n {
                let p = &polygon[i * stride..(i + 1) * stride];
                let q = &polygon[(i + 1) % n * stride..((i + 1) % n + 1) * stride];
                let (dp, dq) = (Self::distance(p, plane), Self::distance(q, plane));
                if dp >= 0.0 {
                    next.extend_from_slice(p);
                }
                if (dp >= 0.0) != (dq >= 0.0) {
                    let t = dp / (dp - dq);
                    next.extend(p.iter().zip(q).map(|(p, q)| p + (q - p) * t));
                }
            }
            polygon = next;
            if polygon.len() < 3 * stride {
                return;
            }
        }
        let vertices: Vec<&[f32]> = polygon.chunks_exact(stride).collect();
        for i in 1..vertices.len() - 1 {
            self.set_up([vertices[0], vertices[i], vertices[i + 1]], None, None);
        }
    }

    pub fn point(&mut self, v: &[f32]) {
        if !v[..4].iter().all(|x| x.is_finite()) || (0..7).any(|p| Self::distance(v, p) < 0.0) {
            return;
        }
        let size = if v[4] >= 1.0 { v[4].min(1024.0) } else { 1.0 };
        let [x, y, z] = self.window(v);
        let h = size * 0.5;
        let corners = [
            [x - h, y - h],
            [x + h, y - h],
            [x + h, y + h],
            [x - h, y + h],
        ]
        .map(|[x, y]| [x, y, z]);
        let point = Some([x, y, size]);
        self.set_up([v, v, v], Some([corners[0], corners[1], corners[2]]), point);
        self.set_up([v, v, v], Some([corners[0], corners[2], corners[3]]), point);
    }

    /// A line is the parallelogram `width` pixels across its minor axis.
    pub fn line(&mut self, a: &[f32], b: &[f32]) {
        if [a, b].iter().any(|v| !v[..4].iter().all(|x| x.is_finite())) {
            return;
        }
        let (mut from, mut to) = (0.0f32, 1.0f32);
        for plane in 0..7 {
            let (da, db) = (Self::distance(a, plane), Self::distance(b, plane));
            if da < 0.0 && db < 0.0 {
                return;
            }
            if da < 0.0 {
                from = from.max(da / (da - db));
            } else if db < 0.0 {
                to = to.min(da / (da - db));
            }
        }
        if from >= to {
            return;
        }
        let at = |t: f32| -> Vec<f32> { a.iter().zip(b).map(|(a, b)| a + (b - a) * t).collect() };
        let (a, b) = (at(from), at(to));
        let (p, q) = (self.window(&a), self.window(&b));
        let half = self.state.line_width.clamp(1.0, 32.0) * 0.5;
        let (dx, dy) = if (q[0] - p[0]).abs() >= (q[1] - p[1]).abs() {
            (0.0, half)
        } else {
            (half, 0.0)
        };
        let side = |v: [f32; 3], k: f32| [v[0] + dx * k, v[1] + dy * k, v[2]];
        let (p0, p1, q0, q1) = (side(p, -1.0), side(p, 1.0), side(q, -1.0), side(q, 1.0));
        let line = Some([0.0; 3]);
        self.set_up([&a, &b, &b], Some([p0, q0, q1]), line);
        self.set_up([&a, &b, &a], Some([p0, q1, p1]), line);
    }

    /// `screen` overrides the window positions (points and lines, which are
    /// never culled); `point` is then set.
    fn set_up(&mut self, v: [&[f32]; 3], screen: Option<[[f32; 3]; 3]>, point: Option<[f32; 3]>) {
        let flat = screen.is_some();
        let screen = screen.unwrap_or_else(|| v.map(|v| self.window(v)));
        let fix = |f: f32| math::floor(f * SUB as f32 + 0.5) as i64;
        // Far outside any framebuffer: clipping keeps real vertices close.
        if screen
            .iter()
            .any(|p| !(p[0].abs() < 1e6 && p[1].abs() < 1e6))
        {
            return;
        }
        let mut p = screen.map(|p| [fix(p[0]), fix(p[1])]);
        let area =
            (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[1][1] - p[0][1]) * (p[2][0] - p[0][0]);
        if area == 0 {
            return;
        }
        let state = self.state;
        let front = flat || (area > 0) == (state.front_face == 0x0901);
        if !flat && state.cull {
            let culled = match state.cull_face {
                0x0404 => front,
                0x0405 => !front,
                _ => true,
            };
            if culled {
                return;
            }
        }
        let mut order = [0, 1, 2];
        if area < 0 {
            order = [0, 2, 1];
        }
        p = order.map(|i| p[i]);
        let area = area.abs();
        let mut edge = [[0i64; 3]; 3];
        for i in 0..3 {
            // The edge opposite vertex `i`, so it is that vertex's weight.
            let (a, b) = (p[(i + 1) % 3], p[(i + 2) % 3]);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let top_left = dy < 0 || (dy == 0 && dx < 0);
            // Value at pixel (0, 0)'s centre.
            let at = dx * (SUB / 2 - a[1]) - dy * (SUB / 2 - a[0]) - i64::from(!top_left);
            edge[i] = [at, -dy * SUB, dx * SUB];
        }
        let target = self.target.bounds(state);
        let low = |k: usize| (p[0][k].min(p[1][k]).min(p[2][k]).div_euclid(SUB)) as i32;
        let high = |k: usize| (p[0][k].max(p[1][k]).max(p[2][k]).div_euclid(SUB)) as i32 + 1;
        let bounds = [
            low(0).max(target[0]),
            low(1).max(target[1]),
            high(0).min(target[2]),
            high(1).min(target[3]),
        ];
        if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
            return;
        }
        let mut z = order.map(|i| screen[i][2]);
        let inverse_area = 1.0 / area as f32;
        if state.offset_fill && !flat {
            let dz = |axis: usize| {
                (0..3)
                    .map(|i| edge[i][axis] as f32 * inverse_area * z[i])
                    .sum::<f32>()
                    .abs()
            };
            let offset = state.offset[0] * dz(1).max(dz(2)) + state.offset[1] / 16_777_216.0;
            z = z.map(|z| (z + offset).clamp(0.0, 1.0));
        }
        let w = order.map(|i| 1.0 / v[i][3]);
        let values = self.values.len();
        for k in HEADER..self.stride {
            for (j, &i) in order.iter().enumerate() {
                self.values.push(v[i][k] * w[j]);
            }
        }
        let id = self.triangles.len() as u32;
        let columns = self.target.width.div_ceil(TILE);
        for ty in bounds[1] as usize / TILE..=(bounds[3] - 1) as usize / TILE {
            for tx in bounds[0] as usize / TILE..=(bounds[2] - 1) as usize / TILE {
                if let Some(bin) = self.bins.get_mut(ty * columns + tx) {
                    bin.push(id);
                }
            }
        }
        self.triangles.push(Triangle {
            edge,
            inverse_area,
            z,
            w,
            values,
            front,
            point: point.filter(|p| p[2] > 0.0),
            bounds,
        });
        if self.triangles.len() >= BATCH {
            self.flush();
        }
    }

    /// Rasterises what is binned, one tile after another.
    pub fn flush(&mut self) {
        let columns = self.target.width.div_ceil(TILE);
        let triangles = core::mem::take(&mut self.triangles);
        for tile in 0..self.bins.len() {
            let mut bin = core::mem::take(&mut self.bins[tile]);
            let (x, y) = (
                (tile % columns * TILE) as i32,
                (tile / columns * TILE) as i32,
            );
            for &id in &bin {
                let t = &triangles[id as usize];
                let area = [
                    t.bounds[0].max(x),
                    t.bounds[1].max(y),
                    t.bounds[2].min(x + TILE as i32),
                    t.bounds[3].min(y + TILE as i32),
                ];
                self.cover(t, area);
            }
            bin.clear();
            self.bins[tile] = bin;
        }
        self.triangles = triangles;
        self.triangles.clear();
        self.values.clear();
    }

    /// Walks the 4x2 blocks of `area` and shades those the triangle touches.
    fn cover(&mut self, t: &Triangle, area: [i32; 4]) {
        const DX: [i32; LANES] = [0, 1, 0, 1, 2, 3, 2, 3];
        const DY: [i32; LANES] = [0, 0, 1, 1, 0, 0, 1, 1];
        for by in ((area[1] & !1)..area[3]).step_by(2) {
            for bx in ((area[0] & !3)..area[2]).step_by(4) {
                if *self.budget == 0 {
                    return;
                }
                let mut mask = 0u8;
                let mut weights = [[0.0f32; LANES]; 3];
                for i in 0..LANES {
                    let (x, y) = (bx + DX[i], by + DY[i]);
                    let mut inside = x >= area[0] && y >= area[1] && x < area[2] && y < area[3];
                    for (e, edge) in t.edge.iter().enumerate() {
                        let v = edge[0] + edge[1] * i64::from(x) + edge[2] * i64::from(y);
                        inside &= v >= 0;
                        weights[e][i] = v as f32 * t.inverse_area;
                    }
                    mask |= u8::from(inside) << i;
                }
                if mask != 0 {
                    self.block(t, bx, by, mask, &weights);
                }
            }
        }
    }

    fn block(&mut self, t: &Triangle, bx: i32, by: i32, mut mask: u8, b: &[[f32; LANES]; 3]) {
        const DX: [usize; LANES] = [0, 1, 0, 1, 2, 3, 2, 3];
        const DY: [usize; LANES] = [0, 0, 1, 1, 0, 0, 1, 1];
        let mut at = [0usize; LANES];
        let mut z = [0.0f32; LANES];
        for i in 0..LANES {
            // Lanes outside the target are not in the mask.
            at[i] = (by.max(0) as usize + DY[i]) * self.target.width + bx.max(0) as usize + DX[i];
            z[i] = (b[0][i] * t.z[0] + b[1][i] * t.z[1] + b[2][i] * t.z[2]).clamp(0.0, 1.0);
        }
        let late = self.fragments.discards;
        if !late {
            mask = self.depth_stencil(t.front, &at, &z, mask);
            if mask == 0 {
                return;
            }
        }
        *self.budget = self
            .budget
            .saturating_sub(self.fragments.code.len() as u64 + 16);
        if self.target.color.is_none() && !late {
            return;
        }
        let f = &mut self.fragments;
        let r = &mut f.regs;
        let mut inverse_w = [0.0; LANES];
        let mut w = [0.0; LANES];
        for i in 0..LANES {
            inverse_w[i] = b[0][i] * t.w[0] + b[1][i] * t.w[1] + b[2][i] * t.w[2];
            w[i] = 1.0 / inverse_w[i];
        }
        let values = &self.values[t.values..t.values + f.inputs.len() * 3];
        for (&reg, v) in f.inputs.iter().zip(values.as_chunks::<3>().0) {
            let out = &mut r[reg];
            for i in 0..LANES {
                out[i] = (b[0][i] * v[0] + b[1][i] * v[1] + b[2][i] * v[2]) * w[i];
            }
        }
        for i in 0..LANES {
            let (x, y) = (
                bx as f32 + DX[i] as f32 + 0.5,
                by as f32 + DY[i] as f32 + 0.5,
            );
            r[f.frag_coord][i] = x;
            r[f.frag_coord + 1][i] = y;
            r[f.frag_coord + 2][i] = z[i];
            r[f.frag_coord + 3][i] = inverse_w[i];
            r[f.front_facing][i] = f32::from(u8::from(t.front));
            if let Some([cx, cy, size]) = t.point {
                r[f.point_coord][i] = (x - cx) / size + 0.5;
                r[f.point_coord + 1][i] = 0.5 - (y - cy) / size;
            }
        }
        let Some(kept) = vm::run(f.code, r, &mut f.stack, mask, f.textures, self.budget) else {
            return;
        };
        mask &= kept;
        if late {
            mask = self.depth_stencil(t.front, &at, &z, mask);
        }
        if mask != 0 {
            self.write(&at, mask);
        }
    }

    /// The stencil and depth tests, with their writes. Returns who passed.
    fn depth_stencil(
        &mut self,
        front: bool,
        at: &[usize; LANES],
        z: &[f32; LANES],
        mask: u8,
    ) -> u8 {
        let state = self.state;
        let mut stencil = self.target.stencil.as_mut().filter(|_| state.stencil_test);
        let mut depth = self.target.depth.as_mut().filter(|_| state.depth_test);
        if stencil.is_none() && depth.is_none() {
            return mask;
        }
        let face = state.stencil[usize::from(!front)];
        let mut passed = 0;
        for i in 0..LANES {
            if mask & (1 << i) == 0 {
                continue;
            }
            let reference = face.reference.clamp(0, 255) as u8;
            let held = stencil.as_ref().and_then(|s| s.get(at[i]).copied());
            let stencil_pass = held.is_none_or(|v| {
                let m = face.value_mask as u8;
                compare(face.func, f32::from(reference & m), f32::from(v & m))
            });
            let old = depth.as_ref().and_then(|d| d.get(at[i]).copied());
            let depth_pass = old.is_none_or(|d| compare(state.depth_func, z[i], d));
            if let (Some(s), Some(v)) = (stencil.as_mut(), held) {
                let op = if !stencil_pass {
                    face.fail
                } else if !depth_pass {
                    face.depth_fail
                } else {
                    face.pass
                };
                let w = face.write_mask as u8;
                s[at[i]] = (v & !w) | (stencil_op(op, v, reference) & w);
            }
            if stencil_pass && depth_pass {
                passed |= 1 << i;
                if state.depth_mask
                    && let Some(d) = depth.as_mut().and_then(|d| d.get_mut(at[i]))
                {
                    *d = z[i];
                }
            }
        }
        passed
    }

    fn write(&mut self, at: &[usize; LANES], mask: u8) {
        let state = self.state;
        let output = self.fragments.output;
        let has_alpha = self.target.has_alpha;
        let Some(color) = self.target.color.as_mut() else {
            return;
        };
        let out: [Reg; 4] = core::array::from_fn(|k| self.fragments.regs[output + k]);
        let opaque = !state.blend && state.color_mask == [true; 4] && has_alpha;
        for i in 0..LANES {
            if mask & (1 << i) == 0 {
                continue;
            }
            let Some(pixel) = color.get_mut(at[i] * 4..at[i] * 4 + 4) else {
                continue;
            };
            let mut c = [out[0][i], out[1][i], out[2][i], out[3][i]];
            if opaque {
                pixel.copy_from_slice(&c.map(byte));
                continue;
            }
            if state.blend {
                let mut dst =
                    [pixel[0], pixel[1], pixel[2], pixel[3]].map(|v| f32::from(v) / 255.0);
                if !has_alpha {
                    dst[3] = 1.0;
                }
                c = blend(state, c.map(|v| v.clamp(0.0, 1.0)), dst);
            }
            for k in 0..4 {
                if state.color_mask[k] && (k < 3 || has_alpha) {
                    pixel[k] = byte(c[k]);
                }
            }
        }
    }
}

fn factor(code: u32, k: usize, src: [f32; 4], dst: [f32; 4], constant: [f32; 4]) -> f32 {
    match code {
        0 => 0.0,
        0x0300 => src[k],
        0x0301 => 1.0 - src[k],
        0x0302 => src[3],
        0x0303 => 1.0 - src[3],
        0x0304 => dst[3],
        0x0305 => 1.0 - dst[3],
        0x0306 => dst[k],
        0x0307 => 1.0 - dst[k],
        0x0308 if k < 3 => src[3].min(1.0 - dst[3]),
        0x8001 => constant[k],
        0x8002 => 1.0 - constant[k],
        0x8003 => constant[3],
        0x8004 => 1.0 - constant[3],
        _ => 1.0,
    }
}

fn blend(state: &State, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    core::array::from_fn(|k| {
        let part = usize::from(k == 3);
        let s = src[k] * factor(state.factors[part * 2], k, src, dst, state.blend_color);
        let d = dst[k] * factor(state.factors[part * 2 + 1], k, src, dst, state.blend_color);
        match state.equation[part] {
            0x800A => s - d,
            0x800B => d - s,
            0x8007 => src[k].min(dst[k]),
            0x8008 => src[k].max(dst[k]),
            _ => s + d,
        }
    })
}
