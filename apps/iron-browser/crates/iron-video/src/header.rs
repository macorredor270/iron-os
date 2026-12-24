//! The uncompressed frame header (VP9 bitstream specification, section 6.2).

use crate::{Error, MAX_PIXELS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Color {
    pub space: u8,
    pub full_range: bool,
}

impl Color {
    /// Luma offset, luma gain, and the R/V, G/U, G/V, B/U gains in 16.16.
    pub fn coefficients(self) -> [i32; 6] {
        // BT.709, SMPTE-240, BT.2020; everything else is treated as BT.601.
        let full: [i32; 4] = match self.space {
            2 => [103206, 12276, 30679, 121609],
            4 => [103285, 14851, 31236, 119668],
            5 => [96639, 10784, 37444, 123299],
            _ => [91881, 22554, 46802, 116130],
        };
        if self.full_range {
            let [rv, gu, gv, bu] = full;
            [0, 65536, rv, gu, gv, bu]
        } else {
            let [rv, gu, gv, bu] = full.map(|c| (c * 255 + 112) / 224);
            [16, 76309, rv, gu, gv, bu]
        }
    }
}

/// What later headers need from a reference slot.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Reference {
    pub width: usize,
    pub height: usize,
    pub color: Color,
}

#[derive(Debug)]
pub(crate) struct Header {
    /// Slots this frame overwrites, one bit each.
    pub refresh: u8,
    pub reference: Reference,
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn read(&mut self, n: u32) -> Result<u32, Error> {
        let mut v = 0;
        for _ in 0..n {
            let byte = self.data.get(self.pos / 8).ok_or(Error::Truncated)?;
            v = v << 1 | u32::from(byte >> (7 - self.pos % 8) & 1);
            self.pos += 1;
        }
        Ok(v)
    }

    fn flag(&mut self) -> Result<bool, Error> {
        Ok(self.read(1)? != 0)
    }

    /// Skips `n` bits only when the flag before them is set.
    fn optional(&mut self, n: u32) -> Result<(), Error> {
        if self.flag()? {
            self.read(n)?;
        }
        Ok(())
    }
}

fn size(b: &mut Bits<'_>) -> Result<(usize, usize), Error> {
    Ok((b.read(16)? as usize + 1, b.read(16)? as usize + 1))
}

fn sync_code(b: &mut Bits<'_>) -> Result<(), Error> {
    if b.read(24)? != 0x49_83_42 {
        return Err(Error::Corrupt);
    }
    Ok(())
}

pub(crate) fn parse(data: &[u8], refs: &[Option<Reference>; 8]) -> Result<Header, Error> {
    let b = &mut Bits { data, pos: 0 };
    if b.read(2)? != 2 {
        return Err(Error::Corrupt);
    }
    if b.read(2)? != 0 {
        return Err(Error::Unsupported); // profiles 1 to 3
    }
    if b.flag()? {
        // show_existing_frame: no pictures are kept, so there is none to show.
        refs[b.read(3)? as usize].ok_or(Error::Corrupt)?;
        return Err(Error::Unsupported);
    }
    let key = !b.flag()?;
    let show = b.flag()?;
    let error_resilient = b.flag()?;
    let intra_only = !key && !show && b.flag()?;
    if !key && !error_resilient {
        b.read(2)?; // reset_frame_context
    }
    let mut color = Color {
        space: 1,
        full_range: false,
    };
    let mut refresh = 0xff;
    let (width, height) = if key || intra_only {
        sync_code(b)?;
        if key {
            color.space = b.read(3)? as u8;
            if color.space == 7 {
                return Err(Error::Unsupported); // RGB needs profile 1
            }
            color.full_range = b.flag()?;
        } else {
            refresh = b.read(8)? as u8;
        }
        size(b)?
    } else {
        refresh = b.read(8)? as u8;
        let mut used = [None; 3];
        for slot in &mut used {
            *slot = refs[b.read(3)? as usize];
            b.read(1)?; // sign bias
        }
        let mut found = None;
        for slot in used {
            if b.flag()? {
                found = Some(slot.ok_or(Error::Corrupt)?);
                break;
            }
        }
        color = used[0].ok_or(Error::Corrupt)?.color;
        match found {
            Some(r) => (r.width, r.height),
            None => size(b)?,
        }
    };
    if width * height > MAX_PIXELS {
        return Err(Error::TooLarge);
    }
    b.optional(32)?; // render size
    if !key && !intra_only {
        b.read(1)?; // high precision motion vectors
        if !b.flag()? {
            b.read(2)?; // fixed interpolation filter
        }
    }
    if !error_resilient {
        b.read(2)?; // refresh_frame_context, parallel decoding
    }
    b.read(2)?; // frame_context_idx

    // Loop filter.
    b.read(9)?;
    if b.flag()? && b.flag()? {
        for _ in 0..6 {
            b.optional(7)?;
        }
    }
    // Quantizer.
    b.read(8)?;
    for _ in 0..3 {
        b.optional(5)?;
    }
    // Segmentation.
    if b.flag()? {
        if b.flag()? {
            for _ in 0..7 {
                b.optional(8)?;
            }
            if b.flag()? {
                for _ in 0..3 {
                    b.optional(8)?;
                }
            }
        }
        if b.flag()? {
            b.read(1)?; // absolute or delta
            for _ in 0..8 {
                // Value plus sign bits of each feature.
                for bits in [9, 7, 2, 0] {
                    b.optional(bits)?;
                }
            }
        }
    }
    // Tiles, in 64x64 superblock columns.
    let columns = width.div_ceil(64);
    let mut log2 = 0;
    while (64 << log2) < columns {
        log2 += 1;
    }
    let mut max = 0;
    while columns >> (max + 1) >= 4 {
        max += 1;
    }
    while log2 < max && b.flag()? {
        log2 += 1;
    }
    b.optional(1)?; // tile rows

    let compressed = b.read(16)? as usize;
    if compressed == 0 {
        return Err(Error::Corrupt);
    }
    if b.pos.div_ceil(8) + compressed > data.len() {
        return Err(Error::Truncated);
    }
    Ok(Header {
        refresh,
        reference: Reference {
            width,
            height,
            color,
        },
    })
}
