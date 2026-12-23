//! Fonts loaded from their files: sfnt (TrueType or CFF outlines, first face
//! of a collection), WOFF and WOFF2, static or variable. The bytes come from
//! the network, so every offset and count is checked.

use crate::raster::Pen;
use crate::truetype::Glyf;
use crate::{Coverage, LineMetrics, cff, kern, var, woff};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::ops::Range;

pub(crate) fn u8_at(d: &[u8], o: usize) -> Option<u8> {
    d.get(o).copied()
}

pub(crate) fn i8_at(d: &[u8], o: usize) -> Option<i8> {
    Some(u8_at(d, o)? as i8)
}

pub(crate) fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    let b = d.get(o..)?.get(..2)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

pub(crate) fn i16_at(d: &[u8], o: usize) -> Option<i16> {
    Some(u16_at(d, o)? as i16)
}

pub(crate) fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    let b = d.get(o..)?.get(..4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// A 32-bit offset into `d`; rejecting those past the end also keeps later
/// additions from overflowing on 32-bit targets.
pub(crate) fn off32(d: &[u8], o: usize) -> Option<usize> {
    let v = u32_at(d, o)? as usize;
    (v <= d.len()).then_some(v)
}

enum Outlines {
    Glyf {
        glyf: Range<usize>,
        loca: Range<usize>,
        long: bool,
    },
    Cff(cff::Cff),
}

/// What `decode` resolves once. Absent tables are empty ranges.
struct Data {
    bytes: Vec<u8>,
    units: u16,
    num_hmetrics: u16,
    hmtx: Range<usize>,
    /// Offset and format of the chosen `cmap` subtable.
    cmap: (usize, u16),
    outlines: Outlines,
    ascender: i16,
    descender: i16,
    line_gap: i16,
    weight: u16,
    axes: Vec<var::Axis>,
    avar: Range<usize>,
    gvar: Range<usize>,
    hvar: Range<usize>,
    kern: kern::Kern,
}

impl Data {
    fn table(&self, range: &Range<usize>) -> &[u8] {
        self.bytes.get(range.clone()).unwrap_or(&[])
    }
}

/// A decoded font; cloning shares the file.
#[derive(Clone)]
pub struct Font {
    data: Rc<Data>,
    /// Normalized variation coordinates; empty at the default instance.
    coords: Rc<[f32]>,
    weight: u16,
}

impl core::fmt::Debug for Font {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Font({:p}, {})", Rc::as_ptr(&self.data), self.weight)
    }
}

impl PartialEq for Font {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.data, &other.data) && self.weight == other.weight
    }
}

impl Eq for Font {}

impl Font {
    /// sfnt TrueType, OpenType/CFF, first face of a TTC, WOFF, WOFF2.
    pub fn decode(bytes: &[u8]) -> Option<Font> {
        let sfnt = match bytes.get(..4)? {
            b"wOFF" => woff::woff1(bytes)?,
            b"wOF2" => woff::woff2(bytes)?,
            _ => bytes.to_vec(),
        };
        let data = parse(sfnt)?;
        Some(Font {
            weight: data.weight,
            data: Rc::new(data),
            coords: Rc::from([]),
        })
    }

    /// The same font at another weight when it has a `wght` axis, otherwise a
    /// clone.
    pub fn at_weight(&self, weight: u16) -> Font {
        let d = &*self.data;
        let Some(wght) = d.axes.iter().position(|a| &a.tag == b"wght") else {
            return self.clone();
        };
        let axis = d.axes[wght];
        let value = f32::from(weight).max(axis.min).min(axis.max);
        let mut coords = alloc::vec![0.0; d.axes.len()];
        coords[wght] = var::normalize(&axis, wght, value, d.table(&d.avar));
        if coords[wght] == 0.0 {
            coords.clear();
        }
        Font {
            data: self.data.clone(),
            coords: coords.into(),
            weight: value as u16,
        }
    }

    pub fn has_weight_axis(&self) -> bool {
        self.data.axes.iter().any(|a| &a.tag == b"wght")
    }

    pub fn has(&self, c: char) -> bool {
        self.glyph(c) != 0
    }

    /// Glyph id of `c`; 0 (the missing glyph) when unmapped.
    fn glyph(&self, c: char) -> u16 {
        let (at, format) = self.data.cmap;
        lookup(&self.data.bytes, at, format, u32::from(c)).unwrap_or(0)
    }

    fn glyf(&self) -> Option<Glyf<'_>> {
        let d = &*self.data;
        match &d.outlines {
            Outlines::Glyf { glyf, loca, long } => Some(Glyf {
                glyf: d.table(glyf),
                loca: d.table(loca),
                long: *long,
                gvar: d.table(&d.gvar),
                coords: &self.coords,
            }),
            Outlines::Cff(_) => None,
        }
    }

    /// Advance in font units.
    fn units_advance(&self, gid: u16) -> f32 {
        let d = &*self.data;
        let index = gid.min(d.num_hmetrics.saturating_sub(1));
        let base = u16_at(d.table(&d.hmtx), usize::from(index) * 4).unwrap_or(d.units / 2);
        let mut advance = f32::from(base);
        if !self.coords.is_empty() {
            let delta = if d.hvar.is_empty() {
                self.glyf().and_then(|g| g.advance_delta(gid))
            } else {
                var::hvar_delta(d.table(&d.hvar), gid, &self.coords)
            };
            advance = (advance + delta.unwrap_or(0.0)).max(0.0);
        }
        advance
    }

    /// Horizontal advance in px, unrounded.
    pub fn advance(&self, c: char, px: f32) -> f32 {
        self.units_advance(self.glyph(c)) * px / f32::from(self.data.units)
    }

    /// Kerning between two characters in px (GPOS pair adjustment, else
    /// `kern`), 0 if none.
    pub fn kerning(&self, a: char, b: char, px: f32) -> f32 {
        let (a, b) = (self.glyph(a), self.glyph(b));
        if a == 0 || b == 0 {
            return 0.0;
        }
        self.data.kern.pair(&self.data.bytes, a, b) as f32 * px / f32::from(self.data.units)
    }

    /// The line box of `line-height: normal`: the line gap is split above and
    /// below, as browsers do.
    pub fn line_metrics(&self, px: i32) -> LineMetrics {
        let d = &*self.data;
        let scale = px.clamp(1, 4096) as f32 / f32::from(d.units);
        let round = |v: i16| crate::math::floor(f32::from(v) * scale + 0.5) as i32;
        let gap = round(d.line_gap).max(0);
        LineMetrics {
            ascent: round(d.ascender) + gap / 2,
            descent: round(d.descender.saturating_neg()) + gap - gap / 2,
        }
    }

    /// Antialiased glyph with the baseline at y = 0; `None` when `c` is not in
    /// the font or has no ink.
    pub fn rasterize(&self, c: char, px: i32) -> Option<Coverage> {
        let gid = self.glyph(c);
        if gid == 0 {
            return None;
        }
        let mut pen = Pen::new(px.clamp(1, 2048) as f32 / f32::from(self.data.units));
        match &self.data.outlines {
            Outlines::Glyf { .. } => self.glyf()?.draw(gid, &mut pen)?,
            Outlines::Cff(cff) => cff.draw(&self.data.bytes, gid, &mut pen)?,
        }
        pen.finish()
    }
}

/// Table directory of the sfnt (or of the first face of a collection).
fn parse(bytes: Vec<u8>) -> Option<Data> {
    let start = if bytes.get(..4)? == b"ttcf" {
        off32(&bytes, 12)?
    } else {
        0
    };
    let version = u32_at(&bytes, start)?;
    if ![
        0x0001_0000,
        u32::from_be_bytes(*b"true"),
        u32::from_be_bytes(*b"OTTO"),
    ]
    .contains(&version)
    {
        return None;
    }
    let count = usize::from(u16_at(&bytes, start + 4)?);
    let find = |tag: &[u8; 4]| -> Range<usize> {
        (0..count)
            .map(|i| start + 12 + i * 16)
            .find(|&r| bytes.get(r..r + 4) == Some(tag))
            .and_then(|r| {
                let at = off32(&bytes, r + 8)?;
                let end = at.checked_add(u32_at(&bytes, r + 12)? as usize)?;
                (end <= bytes.len()).then_some(at..end)
            })
            .unwrap_or(0..0)
    };
    let table = |r: &Range<usize>| &bytes[r.clone()];
    let (head, hhea, os2) = (find(b"head"), find(b"hhea"), find(b"OS/2"));
    let (head, hhea, os2) = (table(&head), table(&hhea), table(&os2));
    let units = u16_at(head, 18).filter(|&u| u != 0)?;
    let cmap_table = find(b"cmap");
    let cmap = find_cmap(&bytes, cmap_table.start, table(&cmap_table))?;

    let (glyf, loca, cff) = (find(b"glyf"), find(b"loca"), find(b"CFF "));
    let outlines = if !glyf.is_empty() && !loca.is_empty() {
        Outlines::Glyf {
            glyf,
            loca,
            long: i16_at(head, 50)? != 0,
        }
    } else {
        Outlines::Cff(cff::Cff::parse(&bytes, cff, units)?)
    };

    let mut ascender = i16_at(hhea, 4)?;
    let mut descender = i16_at(hhea, 6)?;
    let mut line_gap = i16_at(hhea, 8)?;
    let typo = || Some((i16_at(os2, 68)?, i16_at(os2, 70)?, i16_at(os2, 72)?));
    let use_typo = u16_at(os2, 62).is_some_and(|f| f & 0x80 != 0);
    if (use_typo || ascender == 0 && descender == 0)
        && let Some(t) = typo()
    {
        (ascender, descender, line_gap) = t;
    }
    let weight = u16_at(os2, 4).filter(|w| *w != 0).unwrap_or(400);
    let fvar = find(b"fvar");
    let axes = var::axes(table(&fvar));
    let weight = axes
        .iter()
        .find(|a| &a.tag == b"wght")
        .map_or(weight, |a| a.default as u16);
    let num_hmetrics = u16_at(hhea, 34)?;
    let (hmtx, avar, gvar, hvar) = (find(b"hmtx"), find(b"avar"), find(b"gvar"), find(b"HVAR"));
    let kern = kern::Kern::parse(&bytes, find(b"GPOS"), find(b"kern"));
    Some(Data {
        units,
        num_hmetrics,
        hmtx,
        cmap,
        outlines,
        ascender,
        descender,
        line_gap,
        weight,
        axes,
        avar,
        gvar,
        hvar,
        kern,
        bytes,
    })
}

/// The best Unicode subtable: full repertoire first, then the BMP, then the
/// symbol encoding some icon fonts use.
fn find_cmap(bytes: &[u8], cmap: usize, table: &[u8]) -> Option<(usize, u16)> {
    let count = u16_at(table, 2)?;
    let mut best: Option<(u8, usize, u16)> = None;
    for i in 0..usize::from(count) {
        let record = 4 + i * 8;
        let platform = u16_at(table, record)?;
        let encoding = u16_at(table, record + 2)?;
        let at = cmap + off32(bytes, cmap + record + 4)?;
        let format = u16_at(bytes, at)?;
        let rank = match (platform, encoding, format) {
            (3, 10, 12) | (0, _, 12) => 0,
            (3, 1, 4 | 6) | (0, _, 4 | 6) => 1,
            (3, 0, 4) => 2,
            _ => continue,
        };
        if best.is_none_or(|b| rank < b.0) {
            best = Some((rank, at, format));
        }
    }
    best.map(|b| (b.1, b.2))
}

fn lookup(d: &[u8], base: usize, format: u16, code: u32) -> Option<u16> {
    match format {
        4 => {
            let code = u16::try_from(code).ok()?;
            let segments = usize::from(u16_at(d, base + 6)? / 2);
            let end = base + 14;
            let start = end + segments * 2 + 2;
            let delta = start + segments * 2;
            let range = delta + segments * 2;
            // Segments are sorted by their last code.
            let (mut lo, mut hi) = (0, segments);
            while lo < hi {
                let mid = (lo + hi) / 2;
                if u16_at(d, end + mid * 2)? < code {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo >= segments {
                return None;
            }
            let first = u16_at(d, start + lo * 2)?;
            if code < first {
                return None;
            }
            let add = u16_at(d, delta + lo * 2)?;
            let offset = usize::from(u16_at(d, range + lo * 2)?);
            if offset == 0 {
                return Some(code.wrapping_add(add));
            }
            let raw = u16_at(d, range + lo * 2 + offset + 2 * usize::from(code - first))?;
            (raw != 0).then(|| raw.wrapping_add(add))
        }
        6 => {
            let first = u32::from(u16_at(d, base + 6)?);
            let index = code.checked_sub(first)?;
            if index >= u32::from(u16_at(d, base + 8)?) {
                return None;
            }
            u16_at(d, base + 10 + index as usize * 2)
        }
        12 => {
            // Capped to what the file can hold, so the offsets below cannot overflow.
            let groups = (u32_at(d, base + 12)? as usize).min(d.len() / 12);
            let (mut lo, mut hi) = (0, groups);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let at = base + 16 + mid * 12;
                if code < u32_at(d, at)? {
                    hi = mid;
                } else if code > u32_at(d, at + 4)? {
                    lo = mid + 1;
                } else {
                    let gid = u32_at(d, at + 8)?.checked_add(code - u32_at(d, at)?)?;
                    return u16::try_from(gid).ok();
                }
            }
            None
        }
        _ => None,
    }
}
