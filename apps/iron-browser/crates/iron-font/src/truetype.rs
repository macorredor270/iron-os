//! `glyf`/`loca` outlines: simple and composite glyphs, moved by `gvar` when
//! the font is set away from its default instance.

use crate::raster::Pen;
use crate::var;
use crate::webfont::{i8_at, i16_at, u8_at, u16_at, u32_at};
use alloc::vec::Vec;

/// Bounds composite glyphs, which can otherwise fan out exponentially.
const MAX_DEPTH: u8 = 8;
const MAX_COMPONENTS: u32 = 4096;

/// `[a, b, c, d, e, f]`: x' = a x + c y + e, y' = b x + d y + f.
type Matrix = [f32; 6];
pub(crate) const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

pub(crate) struct Glyf<'a> {
    pub glyf: &'a [u8],
    pub loca: &'a [u8],
    pub long: bool,
    pub gvar: &'a [u8],
    pub coords: &'a [f32],
}

struct Component {
    gid: u16,
    matrix: Matrix,
}

fn components(glyph: &[u8]) -> Option<Vec<Component>> {
    let mut at = 10;
    let mut out = Vec::new();
    loop {
        let flags = u16_at(glyph, at)?;
        let gid = u16_at(glyph, at + 2)?;
        at += 4;
        let (dx, dy) = if flags & 1 != 0 {
            at += 4;
            (
                f32::from(i16_at(glyph, at - 4)?),
                f32::from(i16_at(glyph, at - 2)?),
            )
        } else {
            at += 2;
            (
                f32::from(i8_at(glyph, at - 2)?),
                f32::from(i8_at(glyph, at - 1)?),
            )
        };
        // Offsets given as point numbers to match are not supported.
        let xy = flags & 2 != 0;
        let mut matrix = IDENTITY;
        if xy {
            (matrix[4], matrix[5]) = (dx, dy);
        }
        let scale = |o: usize| Some(f32::from(i16_at(glyph, o)?) / 16384.0);
        if flags & 8 != 0 {
            matrix[0] = scale(at)?;
            matrix[3] = matrix[0];
            at += 2;
        } else if flags & 0x40 != 0 {
            matrix[0] = scale(at)?;
            matrix[3] = scale(at + 2)?;
            at += 4;
        } else if flags & 0x80 != 0 {
            for (i, slot) in matrix.iter_mut().take(4).enumerate() {
                *slot = scale(at + 2 * i)?;
            }
            at += 8;
        }
        out.push(Component { gid, matrix });
        if flags & 0x20 == 0 {
            return Some(out);
        }
    }
}

fn then(m: Matrix, inner: Matrix) -> Matrix {
    [
        m[0] * inner[0] + m[2] * inner[1],
        m[1] * inner[0] + m[3] * inner[1],
        m[0] * inner[2] + m[2] * inner[3],
        m[1] * inner[2] + m[3] * inner[3],
        m[0] * inner[4] + m[2] * inner[5] + m[4],
        m[1] * inner[4] + m[3] * inner[5] + m[5],
    ]
}

struct Simple {
    points: Vec<(f32, f32)>,
    on: Vec<bool>,
    /// Index of the last point of each contour.
    ends: Vec<usize>,
}

fn simple(glyph: &[u8], contours: usize) -> Option<Simple> {
    let mut ends: Vec<usize> = Vec::with_capacity(contours);
    for i in 0..contours {
        let end = usize::from(u16_at(glyph, 10 + i * 2)?);
        if ends.last().is_some_and(|&last| end <= last) {
            return None;
        }
        ends.push(end);
    }
    let count = ends.last()? + 1;
    let instructions = 10 + contours * 2;
    let mut at = instructions + 2 + usize::from(u16_at(glyph, instructions)?);
    let mut flags = Vec::with_capacity(count);
    while flags.len() < count {
        let flag = u8_at(glyph, at)?;
        at += 1;
        flags.push(flag);
        if flag & 8 != 0 {
            let repeat = usize::from(u8_at(glyph, at)?).min(count - flags.len());
            at += 1;
            flags.resize(flags.len() + repeat, flag);
        }
    }
    let mut points = alloc::vec![(0.0, 0.0); count];
    for axis in 0..2 {
        let (short, same) = (2u8 << axis, 16u8 << axis);
        let mut v = 0i32;
        for (point, &flag) in points.iter_mut().zip(&flags) {
            if flag & short != 0 {
                let d = i32::from(u8_at(glyph, at)?);
                at += 1;
                v += if flag & same != 0 { d } else { -d };
            } else if flag & same == 0 {
                v += i32::from(i16_at(glyph, at)?);
                at += 2;
            }
            if axis == 0 {
                point.0 = v as f32;
            } else {
                point.1 = v as f32;
            }
        }
    }
    let on = flags.iter().map(|f| f & 1 != 0).collect();
    Some(Simple { points, on, ends })
}

impl Glyf<'_> {
    fn glyph(&self, gid: u16) -> Option<&[u8]> {
        let gid = usize::from(gid);
        let (a, b) = if self.long {
            (
                u32_at(self.loca, gid * 4)? as usize,
                u32_at(self.loca, gid * 4 + 4)? as usize,
            )
        } else {
            (
                usize::from(u16_at(self.loca, gid * 2)?) * 2,
                usize::from(u16_at(self.loca, gid * 2 + 2)?) * 2,
            )
        };
        self.glyf.get(a..b.max(a))
    }

    pub fn draw(&self, gid: u16, pen: &mut Pen) -> Option<()> {
        let mut budget = MAX_COMPONENTS;
        self.walk(gid, IDENTITY, 0, &mut budget, pen)
    }

    fn walk(
        &self,
        gid: u16,
        matrix: Matrix,
        depth: u8,
        budget: &mut u32,
        pen: &mut Pen,
    ) -> Option<()> {
        *budget = budget.checked_sub(1)?;
        let glyph = self.glyph(gid)?;
        if glyph.is_empty() {
            return Some(());
        }
        let count = i16_at(glyph, 0)?;
        if count >= 0 {
            if count > 0 {
                let mut s = simple(glyph, count as usize)?;
                if !self.coords.is_empty() {
                    let mut all = s.points.clone();
                    all.extend([(0.0, 0.0); 4]);
                    if let Some(deltas) =
                        var::gvar_deltas(self.gvar, gid, self.coords, &all, &s.ends)
                    {
                        for (p, d) in s.points.iter_mut().zip(deltas) {
                            (p.0, p.1) = (p.0 + d.0, p.1 + d.1);
                        }
                    }
                }
                emit(&s, matrix, pen);
            }
            return Some(());
        }
        if depth >= MAX_DEPTH {
            return None;
        }
        let parts = components(glyph)?;
        // A composite varies by moving its components, one point each.
        let deltas = if self.coords.is_empty() {
            None
        } else {
            let all = alloc::vec![(0.0, 0.0); parts.len() + 4];
            var::gvar_deltas(self.gvar, gid, self.coords, &all, &[])
        };
        for (i, mut part) in parts.into_iter().enumerate() {
            if let Some(d) = deltas.as_ref().and_then(|d| d.get(i)) {
                part.matrix[4] += d.0;
                part.matrix[5] += d.1;
            }
            // One broken component must not blank the whole glyph.
            let _ = self.walk(part.gid, then(matrix, part.matrix), depth + 1, budget, pen);
        }
        Some(())
    }

    /// Change of the advance width from the phantom points, for variable
    /// fonts that come without `HVAR`.
    pub fn advance_delta(&self, gid: u16) -> Option<f32> {
        let glyph = self.glyph(gid)?;
        let (points, ends) = match i16_at(glyph, 0) {
            Some(n) if n > 0 => {
                let s = simple(glyph, n as usize)?;
                (s.points, s.ends)
            }
            Some(n) if n < 0 => (
                alloc::vec![(0.0, 0.0); components(glyph)?.len()],
                Vec::new(),
            ),
            _ => (Vec::new(), Vec::new()),
        };
        let n = points.len();
        let mut all = points;
        all.extend([(0.0, 0.0); 4]);
        let deltas = var::gvar_deltas(self.gvar, gid, self.coords, &all, &ends)?;
        Some(deltas.get(n + 1)?.0 - deltas.get(n)?.0)
    }
}

/// Feeds the quadratic contours to the pen; two off-curve points in a row
/// imply an on-curve point halfway.
fn emit(s: &Simple, m: Matrix, pen: &mut Pen) {
    let at = |i: usize| {
        let (x, y) = s.points[i];
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    };
    let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    let mut from = 0;
    for &end in &s.ends {
        let n = end + 1 - from;
        let (start, skip) = match (from..=end).find(|&i| s.on[i]) {
            Some(i) => (at(i), i - from + 1),
            None => (mid(at(from), at(end)), 0),
        };
        pen.move_to(start.0, start.1);
        let mut control = None;
        for k in 0..n {
            let i = from + (skip + k) % n;
            let p = at(i);
            match (control, s.on[i]) {
                (None, true) => pen.line_to(p.0, p.1),
                (None, false) => control = Some(p),
                (Some(c), true) => {
                    pen.quad_to(c, p);
                    control = None;
                }
                (Some(c), false) => {
                    pen.quad_to(c, mid(c, p));
                    control = Some(p);
                }
            }
        }
        if let Some(c) = control {
            pen.quad_to(c, start);
        }
        pen.close();
        from = end + 1;
    }
}
