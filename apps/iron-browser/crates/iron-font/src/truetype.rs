//! TrueType (sfnt) support: table directory, `cmap`, `glyf`/`loca`, `hmtx`
//! and a supersampled scanline rasterizer. `#![no_std]` + `alloc`, no
//! external crates.
//!
//! Only the parts a browser needs are read: character mapping, advances,
//! vertical metrics and glyph outlines (simple and composite). CFF/OTF
//! outlines are not supported yet.

use crate::{Coverage, LineMetrics};
use alloc::vec;
use alloc::vec::Vec;

/// One parsed TrueType face borrowing its file bytes.
#[derive(Debug, Clone)]
pub struct Face<'a> {
    data: &'a [u8],
    cmap: usize,
    cmap_format: u16,
    glyf: usize,
    glyf_len: usize,
    loca: usize,
    loca_len: usize,
    hmtx: usize,
    num_glyphs: u16,
    num_hmetrics: u16,
    units: u16,
    long_loca: bool,
    ascender: i16,
    descender: i16,
}

#[derive(Debug, Clone, Copy)]
struct Point {
    x: f32,
    y: f32,
    on: bool,
}

#[derive(Debug, Clone, Copy)]
struct Edge {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

fn tag(name: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*name)
}

fn u8_at(d: &[u8], o: usize) -> Option<u8> {
    d.get(o).copied()
}

fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(o)?, *d.get(o + 1)?]))
}

fn i16_at(d: &[u8], o: usize) -> Option<i16> {
    Some(i16::from_be_bytes([*d.get(o)?, *d.get(o + 1)?]))
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *d.get(o)?,
        *d.get(o + 1)?,
        *d.get(o + 2)?,
        *d.get(o + 3)?,
    ]))
}

impl<'a> Face<'a> {
    /// Parses the required tables of a TrueType (`0x00010000` / `true`)
    /// font. Returns `None` for unsupported or malformed files.
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        let version = u32_at(data, 0)?;
        if version != 0x0001_0000 && version != tag(b"true") {
            return None;
        }
        let count = u16_at(data, 4)? as usize;
        let mut cmap = None;
        let mut glyf = None;
        let mut loca = None;
        let mut hmtx = None;
        let mut head = None;
        let mut hhea = None;
        let mut maxp = None;
        for i in 0..count {
            let record = 12 + i * 16;
            let name = u32_at(data, record)?;
            let offset = u32_at(data, record + 8)? as usize;
            let len = u32_at(data, record + 12)? as usize;
            match name {
                t if t == tag(b"cmap") => cmap = Some((offset, len)),
                t if t == tag(b"glyf") => glyf = Some((offset, len)),
                t if t == tag(b"loca") => loca = Some((offset, len)),
                t if t == tag(b"hmtx") => hmtx = Some((offset, len)),
                t if t == tag(b"head") => head = Some(offset),
                t if t == tag(b"hhea") => hhea = Some(offset),
                t if t == tag(b"maxp") => maxp = Some(offset),
                _ => {}
            }
        }
        let (cmap, _) = cmap?;
        let (glyf, glyf_len) = glyf?;
        let (loca, loca_len) = loca?;
        let (hmtx, hmtx_len) = hmtx?;
        let head = head?;
        let hhea = hhea?;
        let maxp = maxp?;
        if glyf + glyf_len > data.len()
            || loca + loca_len > data.len()
            || hmtx + hmtx_len > data.len()
        {
            return None;
        }
        let units = u16_at(data, head + 18)?;
        if units == 0 {
            return None;
        }
        let long_loca = i16_at(data, head + 50)? != 0;
        let ascender = i16_at(data, hhea + 4)?;
        let descender = i16_at(data, hhea + 6)?;
        let num_hmetrics = u16_at(data, hhea + 34)?;
        let num_glyphs = u16_at(data, maxp + 4)?;
        let (cmap_off, cmap_format) = find_cmap(data, cmap)?;
        Some(Self {
            data,
            cmap: cmap_off,
            cmap_format,
            glyf,
            glyf_len,
            loca,
            loca_len,
            hmtx,
            num_glyphs,
            num_hmetrics,
            units,
            long_loca,
            ascender,
            descender,
        })
    }

    /// Em size in font units.
    pub fn units_per_em(&self) -> u16 {
        self.units
    }

    /// Glyph count.
    pub fn num_glyphs(&self) -> u16 {
        self.num_glyphs
    }

    /// Glyph id for `c`, or `None` when the font has no mapping.
    pub fn glyph_index(&self, c: char) -> Option<u16> {
        let code = c as u32;
        match self.cmap_format {
            4 => self.cmap4(code),
            12 => self.cmap12(code),
            _ => None,
        }
    }

    fn cmap4(&self, code: u32) -> Option<u16> {
        let d = self.data;
        if code > 0xffff {
            return None;
        }
        let code = code as u16;
        let base = self.cmap;
        let seg_count = (u16_at(d, base + 6)? / 2) as usize;
        let end = base + 14;
        let start = end + seg_count * 2 + 2;
        let delta = start + seg_count * 2;
        let range = delta + seg_count * 2;
        for i in 0..seg_count {
            let last = u16_at(d, end + i * 2)?;
            if code > last {
                continue;
            }
            let first = u16_at(d, start + i * 2)?;
            if code < first {
                return None;
            }
            let dlt = u16_at(d, delta + i * 2)? as i32;
            let ro = u16_at(d, range + i * 2)? as usize;
            let gid = if ro == 0 {
                (code as i32 + dlt) as u16
            } else {
                let at = range + i * 2 + ro + 2 * (code - first) as usize;
                let raw = u16_at(d, at)?;
                if raw == 0 {
                    return None;
                }
                (raw as i32 + dlt) as u16
            };
            return (gid != 0).then_some(gid);
        }
        None
    }

    fn cmap12(&self, code: u32) -> Option<u16> {
        let base = self.cmap;
        let groups = u32_at(self.data, base + 12)? as usize;
        let first = base + 16;
        let (mut lo, mut hi) = (0usize, groups);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let at = first + mid * 12;
            let start = u32_at(self.data, at)?;
            let end = u32_at(self.data, at + 4)?;
            if code < start {
                hi = mid;
            } else if code > end {
                lo = mid + 1;
            } else {
                let gid = u32_at(self.data, at + 8)?.checked_add(code - start)?;
                return u16::try_from(gid).ok().filter(|g| *g != 0);
            }
        }
        None
    }

    /// Advance of one character in font units.
    pub fn advance(&self, c: char) -> f32 {
        match self.glyph_index(c) {
            Some(gid) => self.advance_gid(gid) as f32,
            None => self.units as f32 / 2.0,
        }
    }

    fn advance_gid(&self, gid: u16) -> u16 {
        if self.num_hmetrics == 0 {
            return self.units / 2;
        }
        let index = gid.min(self.num_hmetrics - 1) as usize;
        u16_at(self.data, self.hmtx + index * 4).unwrap_or(self.units / 2)
    }

    /// Pixel width of `text` at `px`, rounded up.
    pub fn text_width(&self, text: &str, px: i32) -> i32 {
        let units: f32 = text.chars().map(|c| self.advance(c)).sum();
        crate::math::ceil(units * px.max(1) as f32 / self.units as f32) as i32
    }

    /// Vertical metrics at `px`, matching the CSS line box.
    pub fn line_metrics(&self, px: i32) -> LineMetrics {
        let px = px.max(1) as i64;
        let units = self.units as i64;
        let ascent = i64::from(self.ascender) * px;
        let descent = -i64::from(self.descender) * px;
        LineMetrics {
            ascent: ((ascent + units / 2) / units) as i32,
            descent: ((descent + units / 2) / units) as i32,
        }
    }

    /// Antialiased mask of one character at `px`, baseline at y = 0.
    pub fn rasterize(&self, c: char, px: i32) -> Option<Coverage> {
        let gid = self.glyph_index(c)?;
        let contours = self.contours(gid, 0)?;
        if contours.is_empty() {
            return None;
        }
        let scale = px.max(1) as f32 / self.units as f32;
        let edges = flatten(&contours, scale);
        if edges.is_empty() {
            return None;
        }
        fill(&edges)
    }

    fn glyph_range(&self, gid: u16) -> Option<(usize, usize)> {
        if gid >= self.num_glyphs {
            return None;
        }
        let gid = gid as usize;
        let (a, b) = if self.long_loca {
            let need = (gid + 2) * 4;
            if need > self.loca_len {
                return None;
            }
            (
                u32_at(self.data, self.loca + gid * 4)? as usize,
                u32_at(self.data, self.loca + (gid + 1) * 4)? as usize,
            )
        } else {
            let need = (gid + 2) * 2;
            if need > self.loca_len {
                return None;
            }
            (
                u16_at(self.data, self.loca + gid * 2)? as usize * 2,
                u16_at(self.data, self.loca + (gid + 1) * 2)? as usize * 2,
            )
        };
        if b <= a || a >= self.glyf_len {
            return None;
        }
        let b = b.min(self.glyf_len);
        Some((self.glyf + a, self.glyf + b))
    }

    fn contours(&self, gid: u16, depth: u8) -> Option<Vec<Vec<Point>>> {
        if depth > 8 {
            return None;
        }
        let (start, end) = self.glyph_range(gid)?;
        let glyph = self.data.get(start..end)?;
        let count = i16_at(glyph, 0)?;
        if count == 0 {
            return Some(Vec::new());
        }
        if count > 0 {
            return simple_glyph(glyph, count as usize);
        }
        composite_glyph(self, glyph, depth)
    }
}

fn find_cmap(data: &[u8], cmap: usize) -> Option<(usize, u16)> {
    let count = u16_at(data, cmap + 2)? as usize;
    let mut fallback = None;
    for i in 0..count {
        let record = cmap + 4 + i * 8;
        let platform = u16_at(data, record)?;
        let encoding = u16_at(data, record + 2)?;
        let offset = u32_at(data, record + 4)? as usize;
        let at = cmap + offset;
        let format = u16_at(data, at)?;
        let wide = (platform == 3 && encoding == 10)
            || (platform == 0 && (encoding == 4 || encoding == 6));
        let basic = (platform == 3 && encoding == 1) || (platform == 0 && encoding == 3);
        if wide && format == 12 {
            return Some((at, 12));
        }
        if basic && format == 4 && fallback.is_none() {
            fallback = Some((at, 4));
        }
    }
    fallback
}

fn simple_glyph(glyph: &[u8], contours: usize) -> Option<Vec<Vec<Point>>> {
    let ends_end = 10 + contours * 2;
    let mut ends = Vec::with_capacity(contours);
    for i in 0..contours {
        ends.push(u16_at(glyph, 10 + i * 2)? as usize);
    }
    let points = *ends.last()? + 1;
    let instructions = u16_at(glyph, ends_end)? as usize;
    let mut at = ends_end + 2 + instructions;
    let mut flags = Vec::with_capacity(points);
    while flags.len() < points {
        let flag = u8_at(glyph, at)?;
        at += 1;
        flags.push(flag);
        if flag & 8 != 0 {
            let repeat = u8_at(glyph, at)?;
            at += 1;
            for _ in 0..repeat {
                if flags.len() >= points {
                    break;
                }
                flags.push(flag);
            }
        }
    }
    let mut xs = Vec::with_capacity(points);
    let mut x = 0i32;
    for &flag in &flags {
        if flag & 2 != 0 {
            let d = i32::from(u8_at(glyph, at)?);
            at += 1;
            x += if flag & 16 != 0 { d } else { -d };
        } else if flag & 16 == 0 {
            x += i32::from(i16_at(glyph, at)?);
            at += 2;
        }
        xs.push(x);
    }
    let mut ys = Vec::with_capacity(points);
    let mut y = 0i32;
    for &flag in &flags {
        if flag & 4 != 0 {
            let d = i32::from(u8_at(glyph, at)?);
            at += 1;
            y += if flag & 32 != 0 { d } else { -d };
        } else if flag & 32 == 0 {
            y += i32::from(i16_at(glyph, at)?);
            at += 2;
        }
        ys.push(y);
    }
    let mut out = Vec::with_capacity(contours);
    let mut from = 0usize;
    for end in ends {
        if end < from || end >= points {
            return None;
        }
        let mut contour = Vec::with_capacity(end + 1 - from);
        for i in from..=end {
            contour.push(Point {
                x: xs[i] as f32,
                y: ys[i] as f32,
                on: flags[i] & 1 != 0,
            });
        }
        out.push(contour);
        from = end + 1;
    }
    Some(out)
}

fn composite_glyph(face: &Face<'_>, glyph: &[u8], depth: u8) -> Option<Vec<Vec<Point>>> {
    let mut at = 10usize;
    let mut out = Vec::new();
    loop {
        let flags = u16_at(glyph, at)?;
        let gid = u16_at(glyph, at + 2)?;
        at += 4;
        let words = flags & 1 != 0;
        let xy = flags & 2 != 0;
        let (dx, dy) = if words {
            let a = i16_at(glyph, at)? as f32;
            let b = i16_at(glyph, at + 2)? as f32;
            at += 4;
            (a, b)
        } else {
            let a = f32::from(i8_at(glyph, at)?);
            let b = f32::from(i8_at(glyph, at + 1)?);
            at += 2;
            (a, b)
        };
        let (dx, dy) = if xy { (dx, dy) } else { (0.0, 0.0) };
        let mut a = 1.0f32;
        let mut b = 0.0f32;
        let mut c = 0.0f32;
        let mut d = 1.0f32;
        if flags & 8 != 0 {
            let s = f2dot14(glyph, at)?;
            at += 2;
            a = s;
            d = s;
        } else if flags & 0x40 != 0 {
            a = f2dot14(glyph, at)?;
            d = f2dot14(glyph, at + 2)?;
            at += 4;
        } else if flags & 0x80 != 0 {
            a = f2dot14(glyph, at)?;
            b = f2dot14(glyph, at + 2)?;
            c = f2dot14(glyph, at + 4)?;
            d = f2dot14(glyph, at + 6)?;
            at += 8;
        }
        if let Some(child) = face.contours(gid, depth + 1) {
            for contour in child {
                out.push(
                    contour
                        .into_iter()
                        .map(|p| Point {
                            x: a * p.x + c * p.y + dx,
                            y: b * p.x + d * p.y + dy,
                            on: p.on,
                        })
                        .collect(),
                );
            }
        }
        if flags & 0x20 == 0 {
            break;
        }
    }
    Some(out)
}

fn i8_at(d: &[u8], o: usize) -> Option<i8> {
    Some(*d.get(o)? as i8)
}

fn f2dot14(d: &[u8], o: usize) -> Option<f32> {
    Some(i16_at(d, o)? as f32 / 16384.0)
}

fn flatten(contours: &[Vec<Point>], scale: f32) -> Vec<Edge> {
    let mut edges = Vec::new();
    for contour in contours {
        let mut pts: Vec<Point> = Vec::with_capacity(contour.len() * 2);
        let n = contour.len();
        for i in 0..n {
            let p = contour[i];
            pts.push(scaled(p, scale));
            let q = contour[(i + 1) % n];
            if !p.on && !q.on {
                pts.push(scaled(
                    Point {
                        x: (p.x + q.x) / 2.0,
                        y: (p.y + q.y) / 2.0,
                        on: true,
                    },
                    scale,
                ));
            }
        }
        let Some(start) = pts.iter().position(|p| p.on) else {
            continue;
        };
        let m = pts.len();
        let mut cur = pts[start];
        let mut consumed = 0usize;
        let mut i = 1usize;
        while consumed + 1 < m {
            let p = pts[(start + i) % m];
            if p.on {
                edges.push(Edge {
                    x0: cur.x,
                    y0: cur.y,
                    x1: p.x,
                    y1: p.y,
                });
                cur = p;
                i += 1;
                consumed += 1;
            } else {
                let next = pts[(start + i + 1) % m];
                quad(cur, p, next, &mut edges);
                cur = next;
                i += 2;
                consumed += 2;
            }
        }
        let first = pts[start];
        if cur.x != first.x || cur.y != first.y {
            edges.push(Edge {
                x0: cur.x,
                y0: cur.y,
                x1: first.x,
                y1: first.y,
            });
        }
    }
    edges
}

fn scaled(p: Point, scale: f32) -> Point {
    Point {
        x: p.x * scale,
        y: -p.y * scale,
        on: p.on,
    }
}

fn quad(p0: Point, p1: Point, p2: Point, out: &mut Vec<Edge>) {
    let length = distance(p0, p1) + distance(p1, p2);
    let steps = (crate::math::ceil(length / 0.4) as usize).clamp(1, 32);
    let mut prev = p0;
    for step in 1..=steps {
        let t = step as f32 / steps as f32;
        let one = 1.0 - t;
        let x = one * one * p0.x + 2.0 * one * t * p1.x + t * t * p2.x;
        let y = one * one * p0.y + 2.0 * one * t * p1.y + t * t * p2.y;
        out.push(Edge {
            x0: prev.x,
            y0: prev.y,
            x1: x,
            y1: y,
        });
        prev = Point { x, y, on: true };
    }
}

fn distance(a: Point, b: Point) -> f32 {
    let dx = if a.x > b.x { a.x - b.x } else { b.x - a.x };
    let dy = if a.y > b.y { a.y - b.y } else { b.y - a.y };
    dx + dy
}

fn floor(x: f32) -> i32 {
    let i = x as i32;
    if x < i as f32 { i - 1 } else { i }
}

fn fill(edges: &[Edge]) -> Option<Coverage> {
    let (mut min_x, mut max_x) = (edges[0].x0, edges[0].x0);
    let (mut min_y, mut max_y) = (edges[0].y0, edges[0].y0);
    for e in edges {
        for x in [e.x0, e.x1] {
            if x < min_x {
                min_x = x;
            }
            if x > max_x {
                max_x = x;
            }
        }
        for y in [e.y0, e.y1] {
            if y < min_y {
                min_y = y;
            }
            if y > max_y {
                max_y = y;
            }
        }
    }
    let left = floor(min_x);
    let top = floor(min_y);
    let width = (crate::math::ceil(max_x) as i32 - left).max(0) as usize;
    let height = (crate::math::ceil(max_y) as i32 - top).max(0) as usize;
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return None;
    }
    let mut alpha = vec![0u8; width * height];
    for py in 0..height {
        for px in 0..width {
            let mut inside = 0u32;
            for sy in 0..4 {
                let y = top as f32 + py as f32 + (sy as f32 + 0.5) / 4.0;
                for sx in 0..4 {
                    let x = left as f32 + px as f32 + (sx as f32 + 0.5) / 4.0;
                    if winding(edges, x, y) != 0 {
                        inside += 1;
                    }
                }
            }
            alpha[py * width + px] = (inside * 255 / 16) as u8;
        }
    }
    Some(Coverage {
        x: left,
        y: top,
        width,
        height,
        alpha,
    })
}

fn winding(edges: &[Edge], x: f32, y: f32) -> i32 {
    let mut w = 0;
    for e in edges {
        if (e.y0 <= y && y < e.y1) || (e.y1 <= y && y < e.y0) {
            let t = (y - e.y0) / (e.y1 - e.y0);
            let cross = e.x0 + t * (e.x1 - e.x0);
            if cross > x {
                w += if e.y1 > e.y0 { 1 } else { -1 };
            }
        }
    }
    w
}
