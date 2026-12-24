//! Texture storage, pixel formats and sampling.

use alloc::vec::Vec;

use crate::math;
use crate::vm::{LANES, Reg, Textures};

pub const ALPHA: u32 = 0x1906;
pub const RGB: u32 = 0x1907;
pub const RGBA: u32 = 0x1908;
pub const LUMINANCE: u32 = 0x1909;
pub const LUMINANCE_ALPHA: u32 = 0x190A;
pub const UNSIGNED_BYTE: u32 = 0x1401;
pub const FLOAT: u32 = 0x1406;
pub const RGB565: u32 = 0x8363;
pub const RGBA4444: u32 = 0x8033;
pub const RGBA5551: u32 = 0x8034;

pub const NEAREST: u32 = 0x2600;
pub const LINEAR: u32 = 0x2601;
pub const REPEAT: u32 = 0x2901;
pub const CLAMP_TO_EDGE: u32 = 0x812F;
pub const MIRRORED_REPEAT: u32 = 0x8370;

/// Bytes per pixel as the page gives them, if the pair is legal.
pub fn pixel_size(format: u32, ty: u32) -> Option<usize> {
    let channels = match format {
        ALPHA | LUMINANCE => 1,
        LUMINANCE_ALPHA => 2,
        RGB => 3,
        RGBA => 4,
        _ => return None,
    };
    match ty {
        UNSIGNED_BYTE => Some(channels),
        FLOAT => Some(channels * 4),
        RGB565 if format == RGB => Some(2),
        RGBA4444 | RGBA5551 if format == RGBA => Some(2),
        _ => None,
    }
}

/// Texels as RGBA: bytes, or floats for `OES_texture_float`.
#[derive(Clone)]
pub enum Texels {
    Bytes(Vec<u8>),
    Floats(Vec<f32>),
}

impl Texels {
    pub fn bytes_len(&self) -> usize {
        match self {
            Texels::Bytes(v) => v.len(),
            Texels::Floats(v) => v.len() * 4,
        }
    }

    pub fn set(&mut self, at: usize, c: [f32; 4]) {
        match self {
            Texels::Bytes(v) => {
                if let Some(p) = v.get_mut(at * 4..at * 4 + 4) {
                    for (p, c) in p.iter_mut().zip(c) {
                        *p = byte(c);
                    }
                }
            }
            Texels::Floats(v) => {
                if let Some(p) = v.get_mut(at * 4..at * 4 + 4) {
                    p.copy_from_slice(&c);
                }
            }
        }
    }

    #[inline]
    pub fn get(&self, at: usize) -> [f32; 4] {
        const K: f32 = 1.0 / 255.0;
        match self {
            Texels::Bytes(v) => v.get(at * 4..at * 4 + 4).map_or([0.0, 0.0, 0.0, 1.0], |p| {
                [p[0], p[1], p[2], p[3]].map(|c| f32::from(c) * K)
            }),
            Texels::Floats(v) => v
                .get(at * 4..at * 4 + 4)
                .map_or([0.0, 0.0, 0.0, 1.0], |p| [p[0], p[1], p[2], p[3]]),
        }
    }
}

pub fn byte(c: f32) -> u8 {
    // `as` saturates, and turns NaN into 0.
    (c * 255.0 + 0.5) as u8
}

/// One pixel in the page's layout, as RGBA.
pub fn unpack(p: &[u8], format: u32, ty: u32) -> [f32; 4] {
    let word = || u16::from_le_bytes([p[0], p[1]]);
    let bits = |v: u16, shift: u16, n: u16| {
        let max = (1u16 << n) - 1;
        f32::from((v >> shift) & max) / f32::from(max)
    };
    match ty {
        RGB565 => {
            let v = word();
            [bits(v, 11, 5), bits(v, 5, 6), bits(v, 0, 5), 1.0]
        }
        RGBA4444 => {
            let v = word();
            [bits(v, 12, 4), bits(v, 8, 4), bits(v, 4, 4), bits(v, 0, 4)]
        }
        RGBA5551 => {
            let v = word();
            [bits(v, 11, 5), bits(v, 6, 5), bits(v, 1, 5), bits(v, 0, 1)]
        }
        _ => {
            let c = |i: usize| {
                if ty == FLOAT {
                    let mut raw = [0; 4];
                    raw.copy_from_slice(&p[i * 4..i * 4 + 4]);
                    f32::from_le_bytes(raw)
                } else {
                    f32::from(p[i]) / 255.0
                }
            };
            match format {
                ALPHA => [0.0, 0.0, 0.0, c(0)],
                LUMINANCE => [c(0), c(0), c(0), 1.0],
                LUMINANCE_ALPHA => [c(0), c(0), c(0), c(1)],
                RGB => [c(0), c(1), c(2), 1.0],
                _ => [c(0), c(1), c(2), c(3)],
            }
        }
    }
}

/// An RGBA8 picture in the page's layout, tightly packed.
pub fn pack(rgba: &[u8], format: u32, ty: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for p in rgba.as_chunks::<4>().0 {
        let &[r, g, b, a] = p;
        let n = |c: u8, bits: u16| u16::from(c) >> (8 - bits);
        match ty {
            RGB565 => out.extend((n(r, 5) << 11 | n(g, 6) << 5 | n(b, 5)).to_le_bytes()),
            RGBA4444 => {
                out.extend((n(r, 4) << 12 | n(g, 4) << 8 | n(b, 4) << 4 | n(a, 4)).to_le_bytes());
            }
            RGBA5551 => {
                out.extend((n(r, 5) << 11 | n(g, 5) << 6 | n(b, 5) << 1 | n(a, 1)).to_le_bytes());
            }
            _ => {
                let channels: &[u8] = match format {
                    ALPHA => &[a],
                    LUMINANCE => &[r],
                    LUMINANCE_ALPHA => &[r, a],
                    RGB => &[r, g, b],
                    _ => &[r, g, b, a],
                };
                for &c in channels {
                    if ty == FLOAT {
                        out.extend((f32::from(c) / 255.0).to_le_bytes());
                    } else {
                        out.push(c);
                    }
                }
            }
        }
    }
    out
}

pub struct Level {
    pub width: usize,
    pub height: usize,
    pub format: u32,
    pub ty: u32,
    pub data: Texels,
}

pub struct Texture {
    /// `TEXTURE_2D` or `TEXTURE_CUBE_MAP`; 0 until first bound.
    pub target: u32,
    /// One face, or six; each a mipmap chain.
    pub faces: [Vec<Option<Level>>; 6],
    pub min: u32,
    pub mag: u32,
    pub wrap_s: u32,
    pub wrap_t: u32,
}

impl Default for Texture {
    fn default() -> Texture {
        Texture {
            target: 0,
            faces: Default::default(),
            min: 0x2702,
            mag: LINEAR,
            wrap_s: REPEAT,
            wrap_t: REPEAT,
        }
    }
}

impl Texture {
    pub fn face_count(&self) -> usize {
        if self.target == 0x8513 { 6 } else { 1 }
    }

    pub fn level(&self, face: usize, level: usize) -> Option<&Level> {
        self.faces.get(face)?.get(level)?.as_ref()
    }

    /// How many levels sampling may use; `None` if the texture is incomplete
    /// (it then reads as opaque black).
    fn levels(&self) -> Option<usize> {
        let base = self.level(0, 0)?;
        let (w, h) = (base.width, base.height);
        if w == 0 || h == 0 {
            return None;
        }
        let mipmapped = !matches!(self.min, NEAREST | LINEAR);
        let pot = w.is_power_of_two() && h.is_power_of_two();
        if !pot && (mipmapped || self.wrap_s != CLAMP_TO_EDGE || self.wrap_t != CLAMP_TO_EDGE) {
            return None;
        }
        // Without `OES_texture_float_linear`, floats are not filtered.
        if base.ty == FLOAT && (self.mag != NEAREST || !matches!(self.min, NEAREST | 0x2700)) {
            return None;
        }
        let count = if mipmapped {
            w.max(h).ilog2() as usize + 1
        } else {
            1
        };
        for face in 0..self.face_count() {
            for i in 0..count {
                let l = self.level(face, i)?;
                if l.width != (w >> i).max(1)
                    || l.height != (h >> i).max(1)
                    || l.format != base.format
                    || l.ty != base.ty
                    || (self.face_count() == 6 && w != h)
                {
                    return None;
                }
            }
        }
        Some(count)
    }
}

fn wrap(i: i32, size: i32, mode: u32) -> usize {
    (match mode {
        CLAMP_TO_EDGE => i.clamp(0, size - 1),
        MIRRORED_REPEAT => {
            let m = i.rem_euclid(2 * size);
            if m < size { m } else { 2 * size - 1 - m }
        }
        _ => i.rem_euclid(size),
    }) as usize
}

fn filtered(level: &Level, s: f32, t: f32, linear: bool, ws: u32, wt: u32) -> [f32; 4] {
    let (w, h) = (level.width as i32, level.height as i32);
    // Huge or NaN coordinates stay in range of the integer arithmetic.
    let clean = |v: f32| if v.abs() < 1e7 { v } else { 0.0 };
    let (u, v) = (clean(s * w as f32), clean(t * h as f32));
    let at = |x: i32, y: i32| {
        level
            .data
            .get(wrap(y, h, wt) * level.width + wrap(x, w, ws))
    };
    if !linear {
        return at(math::floor(u) as i32, math::floor(v) as i32);
    }
    let (u, v) = (u - 0.5, v - 0.5);
    let (x, y) = (math::floor(u), math::floor(v));
    let (a, b) = (u - x, v - y);
    let (x, y) = (x as i32, y as i32);
    let (p00, p10, p01, p11) = (at(x, y), at(x + 1, y), at(x, y + 1), at(x + 1, y + 1));
    let mut out = [0.0; 4];
    for k in 0..4 {
        let low = p00[k] + (p10[k] - p00[k]) * a;
        let high = p01[k] + (p11[k] - p01[k]) * a;
        out[k] = low + (high - low) * b;
    }
    out
}

/// The face a direction hits, and where on it.
fn cube_face(d: [f32; 3], face: usize) -> (f32, f32) {
    let [x, y, z] = d;
    let (sc, tc, ma) = match face {
        0 => (-z, -y, x),
        1 => (z, -y, x),
        2 => (x, z, y),
        3 => (x, -z, y),
        4 => (x, -y, z),
        _ => (-x, -y, z),
    };
    let ma = ma.abs().max(1e-30);
    (0.5 * (sc / ma + 1.0), 0.5 * (tc / ma + 1.0))
}

fn major_face(d: [f32; 3]) -> usize {
    let [x, y, z] = d;
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    if ax >= ay && ax >= az {
        usize::from(x < 0.0)
    } else if ay >= az {
        2 + usize::from(y < 0.0)
    } else {
        4 + usize::from(z < 0.0)
    }
}

/// The textures bound to the units of one draw call.
pub struct Units<'a> {
    pub flat: [Option<(&'a Texture, usize)>; 32],
    pub cube: [Option<(&'a Texture, usize)>; 32],
}

/// A texture and its usable level count, unless incomplete.
pub fn usable(t: Option<&Texture>) -> Option<(&Texture, usize)> {
    t.and_then(|t| t.levels().map(|n| (t, n)))
}

impl Textures for Units<'_> {
    fn sample(
        &self,
        unit: usize,
        cube: bool,
        coords: &[Reg; 3],
        lod: &Reg,
        explicit: bool,
        out: &mut [Reg; 4],
    ) {
        let set = if cube { &self.cube } else { &self.flat };
        let Some(&Some((texture, levels))) = set.get(unit) else {
            *out = [[0.0; LANES], [0.0; LANES], [0.0; LANES], [1.0; LANES]];
            return;
        };
        let base = texture.level(0, 0);
        let (w, h) = base.map_or((1.0, 1.0), |l| (l.width as f32, l.height as f32));
        for quad in [0, 4] {
            let dir = |i: usize| [coords[0][i], coords[1][i], coords[2][i]];
            let face = if cube { major_face(dir(quad)) } else { 0 };
            let mut st = [(0.0, 0.0); 4];
            for i in 0..4 {
                st[i] = if cube {
                    cube_face(dir(quad + i), face)
                } else {
                    (coords[0][quad + i], coords[1][quad + i])
                };
            }
            // How many texels one pixel step covers.
            let mut derived = 0.0;
            if !explicit {
                let length = |a: (f32, f32), b: (f32, f32)| {
                    let (x, y) = ((a.0 - b.0) * w, (a.1 - b.1) * h);
                    x * x + y * y
                };
                let rho = length(st[1], st[0]).max(length(st[2], st[0]));
                derived = 0.5 * math::log2(rho);
            }
            for i in 0..4 {
                let lane = quad + i;
                let face = if cube && explicit {
                    major_face(dir(lane))
                } else {
                    face
                };
                let (s, t) = if cube {
                    cube_face(dir(lane), face)
                } else {
                    st[i]
                };
                let lambda = if explicit {
                    lod[lane]
                } else {
                    derived + lod[lane]
                };
                let (ws, wt) = if cube {
                    (CLAMP_TO_EDGE, CLAMP_TO_EDGE)
                } else {
                    (texture.wrap_s, texture.wrap_t)
                };
                let from = |level: usize, linear: bool| {
                    texture
                        .level(face, level)
                        .map_or([0.0, 0.0, 0.0, 1.0], |l| filtered(l, s, t, linear, ws, wt))
                };
                // NaN compares false: it magnifies.
                let c = if lambda > 0.0 {
                    let min = texture.min;
                    let linear = matches!(min, LINEAR | 0x2701 | 0x2703);
                    let top = (levels - 1) as f32;
                    match min {
                        0x2700 | 0x2701 => from((lambda + 0.5).min(top) as usize, linear),
                        0x2702 | 0x2703 => {
                            let l = lambda.min(top);
                            let low = l as usize;
                            let (a, b) = (
                                from(low, linear),
                                from((low + 1).min(levels - 1), linear),
                            );
                            let f = l - low as f32;
                            core::array::from_fn(|k| a[k] + (b[k] - a[k]) * f)
                        }
                        _ => from(0, linear),
                    }
                } else {
                    from(0, texture.mag == LINEAR)
                };
                for k in 0..4 {
                    out[k][lane] = c[k];
                }
            }
        }
    }
}
