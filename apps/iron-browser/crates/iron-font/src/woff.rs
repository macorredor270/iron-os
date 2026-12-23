//! WOFF 1 (zlib per table) and WOFF2 (one Brotli stream, transformed
//! `glyf`/`loca`/`hmtx`) unwrapped back into a plain sfnt.

use crate::brotli;
use crate::webfont::{i16_at, u16_at, u32_at};
use alloc::vec;
use alloc::vec::Vec;

/// Cap on everything a compressed font expands to.
const LIMIT: usize = 16 << 20;
const MAX_TABLES: usize = 512;

type Table = ([u8; 4], Vec<u8>);

fn build(flavor: u32, tables: Vec<Table>) -> Option<Vec<u8>> {
    let head = 12 + tables.len() * 16;
    let total: usize = head + tables.iter().map(|t| t.1.len() + 3).sum::<usize>();
    if total > LIMIT + head {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    out.extend(flavor.to_be_bytes());
    out.extend((tables.len() as u16).to_be_bytes());
    out.extend([0; 6]);
    let mut at = head;
    for (tag, data) in &tables {
        out.extend(tag);
        out.extend([0; 4]);
        out.extend((at as u32).to_be_bytes());
        out.extend((data.len() as u32).to_be_bytes());
        at += data.len().next_multiple_of(4);
    }
    for (_, data) in tables {
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    Some(out)
}

pub(crate) fn woff1(data: &[u8]) -> Option<Vec<u8>> {
    let count = usize::from(u16_at(data, 12)?);
    if count > MAX_TABLES {
        return None;
    }
    let mut tables = Vec::with_capacity(count);
    let mut total = 0;
    for i in 0..count {
        let at = 44 + i * 20;
        let tag = u32_at(data, at)?.to_be_bytes();
        let offset = u32_at(data, at + 4)? as usize;
        let packed = u32_at(data, at + 8)? as usize;
        let size = u32_at(data, at + 12)? as usize;
        total += size.min(LIMIT + 1);
        if total > LIMIT {
            return None;
        }
        let raw = data.get(offset..offset.checked_add(packed)?)?;
        let body = if packed < size {
            iron_image::inflate::inflate_zlib(raw, size).ok()?
        } else {
            raw.to_vec()
        };
        if body.len() != size {
            return None;
        }
        tables.push((tag, body));
    }
    build(u32_at(data, 4)?, tables)
}

/// The tags WOFF2 abbreviates, in the order of its index.
const KNOWN: &[u8] = b"cmapheadhheahmtxmaxpnameOS/2postcvt fpgmglyflocaprepCFF VORGEBDT\
EBLCgasphdmxkernLTSHPCLTVDMXvheavmtxBASEGDEFGPOSGSUBEBSCJSTFMATHCBDTCBLCCOLRCPALSVG sbix\
acntavarbdatblocbslncvarfdscfeatfmtxfvargvarhstyjustlcarmortmorxopbdproptrakZapfSilfGlat\
GlocFeatSill";

/// Sequential reader over one stream of a WOFF2 file.
struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let out = self.data.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(out)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        u16_at(self.take(2)?, 0)
    }

    fn u32(&mut self) -> Option<u32> {
        u32_at(self.take(4)?, 0)
    }

    /// The `255UInt16` of the WOFF2 specification.
    fn short(&mut self) -> Option<u16> {
        match self.u8()? {
            253 => self.u16(),
            255 => Some(253 + u16::from(self.u8()?)),
            254 => Some(506 + u16::from(self.u8()?)),
            code => Some(u16::from(code)),
        }
    }

    /// `UIntBase128`.
    fn base128(&mut self) -> Option<u32> {
        let mut v = 0u32;
        for i in 0..5 {
            let b = self.u8()?;
            if (i == 0 && b == 0x80) || v >> 25 != 0 {
                return None;
            }
            v = v << 7 | u32::from(b & 0x7f);
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
}

struct Entry {
    tag: [u8; 4],
    transformed: bool,
    /// Bytes this table takes in the decompressed stream.
    size: usize,
}

pub(crate) fn woff2(data: &[u8]) -> Option<Vec<u8>> {
    let mut c = Cursor::new(data.get(4..)?);
    let mut flavor = c.u32()?;
    c.u32()?;
    let count = usize::from(c.u16()?);
    c.take(6)?;
    let packed = c.u32()? as usize;
    c.take(24)?;
    if count > MAX_TABLES {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    let mut total = 0;
    for _ in 0..count {
        let flags = c.u8()?;
        let tag = if flags & 63 == 63 {
            c.u32()?.to_be_bytes()
        } else {
            let i = usize::from(flags & 63) * 4;
            KNOWN.get(i..i + 4)?.try_into().ok()?
        };
        let version = flags >> 6;
        let outline = &tag == b"glyf" || &tag == b"loca";
        // For `glyf`/`loca` version 0 is the transform and 3 is none; for
        // the others 0 is none.
        let transformed = if outline { version != 3 } else { version != 0 };
        if transformed && !(outline && version == 0 || &tag == b"hmtx" && version == 1) {
            return None;
        }
        let mut size = c.base128()? as usize;
        if transformed {
            size = c.base128()? as usize;
        }
        total += size.min(LIMIT + 1);
        if total > LIMIT {
            return None;
        }
        entries.push(Entry {
            tag,
            transformed,
            size,
        });
    }
    // A collection lists which tables each face uses; only the first is read.
    let mut wanted: Vec<usize> = (0..count).collect();
    if flavor == u32::from_be_bytes(*b"ttcf") {
        c.u32()?;
        let fonts = c.short()?;
        for font in 0..fonts {
            let n = usize::from(c.short()?);
            let version = c.u32()?;
            let mut indices = Vec::new();
            for _ in 0..n {
                indices.push(usize::from(c.short()?));
            }
            if font == 0 {
                (flavor, wanted) = (version, indices);
            }
        }
    }
    let stream = brotli::decompress(c.take(packed)?, total)?;
    let mut streams = Cursor::new(&stream);
    let mut raw = Vec::with_capacity(count);
    for e in &entries {
        raw.push(streams.take(e.size)?);
    }
    let find = |tag: &[u8; 4]| {
        wanted
            .iter()
            .copied()
            .find(|&i| entries.get(i).is_some_and(|e| &e.tag == tag))
    };
    let mut glyphs = None;
    if let Some(i) = find(b"glyf")
        && entries[i].transformed
    {
        glyphs = Some(glyf(raw[i])?);
    }
    let mut tables = Vec::with_capacity(wanted.len());
    for &i in &wanted {
        let e = entries.get(i)?;
        let mut body = if !e.transformed {
            raw[i].to_vec()
        } else if &e.tag == b"glyf" {
            core::mem::take(&mut glyphs.as_mut()?.0)
        } else if &e.tag == b"loca" {
            core::mem::take(&mut glyphs.as_mut()?.1)
        } else {
            let metrics = u16_at(raw[find(b"hhea")?], 34)?;
            hmtx(raw[i], usize::from(metrics))?
        };
        // The rebuilt `loca` is always the long format.
        if &e.tag == b"head" && glyphs.is_some() {
            body.get_mut(50..52)?.copy_from_slice(&[0, 1]);
        }
        tables.push((e.tag, body));
    }
    build(flavor, tables)
}

/// Only advances are read from `hmtx`, so the side bearings stay zero.
fn hmtx(data: &[u8], metrics: usize) -> Option<Vec<u8>> {
    let advances = data.get(1..1 + metrics * 2)?;
    let mut out = vec![0; metrics * 4];
    for (slot, advance) in out.chunks_mut(4).zip(advances.chunks(2)) {
        slot[..2].copy_from_slice(advance);
    }
    Some(out)
}

/// One point of the triplet encoding: the movement.
fn triplet(index: u8, c: &mut Cursor<'_>) -> Option<(i32, i32)> {
    let sign = |bit: u8, v: i32| if bit & 1 != 0 { v } else { -v };
    let i = i32::from(index);
    Some(match index {
        0..10 => (0, sign(index, ((i & 14) << 7) + i32::from(c.u8()?))),
        10..20 => (sign(index, (((i - 10) & 14) << 7) + i32::from(c.u8()?)), 0),
        20..84 => {
            let (b0, b1) = (i - 20, i32::from(c.u8()?));
            (
                sign(index, 1 + (b0 & 0x30) + (b1 >> 4)),
                sign(index >> 1, 1 + ((b0 & 0x0c) << 2) + (b1 & 0x0f)),
            )
        }
        84..120 => {
            let b0 = i - 84;
            let x = 1 + ((b0 / 12) << 8) + i32::from(c.u8()?);
            let y = 1 + (((b0 % 12) >> 2) << 8) + i32::from(c.u8()?);
            (sign(index, x), sign(index >> 1, y))
        }
        120..124 => {
            let b = c.take(3)?;
            let [a, m, z] = [b[0], b[1], b[2]].map(i32::from);
            (
                sign(index, (a << 4) + (m >> 4)),
                sign(index >> 1, ((m & 0x0f) << 8) + z),
            )
        }
        _ => {
            let b = c.take(4)?;
            (
                sign(index, i32::from(u16_at(b, 0)?)),
                sign(index >> 1, i32::from(u16_at(b, 2)?)),
            )
        }
    })
}

/// Rebuilds `glyf` and a long `loca` from the transformed table. Hinting
/// instructions and bounding boxes are dropped: the rasterizer reads neither.
fn glyf(data: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut head = Cursor::new(data);
    head.u32()?;
    let glyphs = usize::from(head.u16()?);
    head.u16()?;
    let mut sizes = [0usize; 7];
    for size in &mut sizes {
        *size = head.u32()? as usize;
    }
    let mut streams: Vec<Cursor<'_>> = Vec::with_capacity(7);
    for size in sizes {
        streams.push(Cursor::new(head.take(size)?));
    }
    let [contours, counts, flags, coords, composites, _boxes, _code] = &mut streams[..] else {
        return None;
    };
    let mut out = Vec::new();
    let mut loca = Vec::with_capacity((glyphs + 1) * 4);
    for _ in 0..glyphs {
        loca.extend((out.len() as u32).to_be_bytes());
        let n = i16_at(contours.take(2)?, 0)?;
        if n == 0 {
            continue;
        }
        out.extend(n.to_be_bytes());
        out.extend([0; 8]);
        if n > 0 {
            let mut end = 0usize;
            for _ in 0..n {
                end += usize::from(counts.short()?);
                out.extend((u16::try_from(end.checked_sub(1)?).ok()?).to_be_bytes());
            }
            out.extend([0, 0]);
            let marks = flags.take(end)?;
            out.extend(marks.iter().map(|f| u8::from(f & 0x80 == 0)));
            let mut ys = Vec::with_capacity(end * 2);
            for &f in marks {
                let (dx, dy) = triplet(f & 0x7f, coords)?;
                out.extend((dx as i16).to_be_bytes());
                ys.extend((dy as i16).to_be_bytes());
            }
            out.extend(ys);
            // Instruction length, in the glyph stream.
            coords.short()?;
        } else {
            let mut instructions = false;
            loop {
                let start = composites.at;
                let f = composites.u16()?;
                let args = if f & 1 != 0 { 4 } else { 2 };
                let scale = if f & 8 != 0 {
                    2
                } else if f & 0x40 != 0 {
                    4
                } else if f & 0x80 != 0 {
                    8
                } else {
                    0
                };
                composites.take(2 + args + scale)?;
                out.extend(composites.data.get(start..composites.at)?);
                instructions |= f & 0x100 != 0;
                if f & 0x20 == 0 {
                    break;
                }
            }
            if instructions {
                coords.short()?;
            }
        }
        out.resize(out.len().next_multiple_of(4), 0);
        if out.len() > LIMIT {
            return None;
        }
    }
    loca.extend((out.len() as u32).to_be_bytes());
    Some((out, loca))
}
