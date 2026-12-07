//! PNG decoding (all colour types and bit depths, palette and `tRNS`
//! transparency, Adam7 interlacing) to RGBA.

use alloc::vec::Vec;

use crate::inflate::{crc32, inflate_zlib};
use crate::{Image, ImageError, MAX_PIXELS};

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

pub fn is_png(data: &[u8]) -> bool {
    data.starts_with(&SIGNATURE)
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

struct Header {
    width: usize,
    height: usize,
    depth: u8,
    color: u8,
    interlaced: bool,
}

impl Header {
    fn channels(&self) -> usize {
        match self.color {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        }
    }

    /// Bits per pixel.
    fn bpp(&self) -> usize {
        self.channels() * self.depth as usize
    }

    fn row_bytes(&self, width: usize) -> usize {
        (width * self.bpp()).div_ceil(8)
    }
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i16 + b as i16 - c as i16;
    let (pa, pb, pc) = (
        (p - a as i16).abs(),
        (p - b as i16).abs(),
        (p - c as i16).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Undoes the row filters of one (sub)image in place; returns the rows
/// without their filter bytes.
fn unfilter(data: &[u8], row: usize, rows: usize, bpp: usize) -> Result<Vec<u8>, ImageError> {
    let step = bpp.div_ceil(8).max(1);
    let mut out = alloc::vec![0u8; row * rows];
    for y in 0..rows {
        let src = data
            .get(y * (row + 1)..(y + 1) * (row + 1))
            .ok_or(ImageError::Truncated)?;
        let filter = src[0];
        let (done, cur) = out.split_at_mut(y * row);
        let prev = if y > 0 {
            &done[(y - 1) * row..]
        } else {
            &[][..]
        };
        let cur = &mut cur[..row];
        for x in 0..row {
            let raw = src[1 + x];
            let a = if x >= step { cur[x - step] } else { 0 };
            let b = if y > 0 { prev[x] } else { 0 };
            let c = if y > 0 && x >= step {
                prev[x - step]
            } else {
                0
            };
            cur[x] = match filter {
                0 => raw,
                1 => raw.wrapping_add(a),
                2 => raw.wrapping_add(b),
                3 => raw.wrapping_add(((a as u16 + b as u16) / 2) as u8),
                4 => raw.wrapping_add(paeth(a, b, c)),
                _ => return Err(ImageError::Corrupt),
            };
        }
    }
    Ok(out)
}

/// The `i`-th sample of a row at `depth` bits, scaled to 8 bits (16-bit
/// samples keep their high byte).
fn sample(row: &[u8], i: usize, depth: u8) -> u8 {
    match depth {
        8 => row[i],
        16 => row[i * 2],
        d => {
            let per = 8 / d as usize;
            let byte = row[i / per];
            let shift = 8 - d as usize * (i % per + 1);
            let v = (byte >> shift) & ((1u8 << d) - 1);
            match d {
                1 => v * 255,
                2 => v * 85,
                _ => v * 17,
            }
        }
    }
}

/// Raw sample value (palette index or grey level before scaling).
fn raw_sample(row: &[u8], i: usize, depth: u8) -> u16 {
    match depth {
        8 => row[i] as u16,
        16 => u16::from_be_bytes([row[i * 2], row[i * 2 + 1]]),
        d => {
            let per = 8 / d as usize;
            let shift = 8 - d as usize * (i % per + 1);
            ((row[i / per] >> shift) & ((1u8 << d) - 1)) as u16
        }
    }
}

struct Colours<'a> {
    h: &'a Header,
    palette: &'a [u8],
    /// Alpha per palette entry, or the transparent grey / RGB value.
    trns: &'a [u8],
}

impl Colours<'_> {
    fn pixel(&self, row: &[u8], x: usize) -> [u8; 4] {
        let d = self.h.depth;
        match self.h.color {
            0 => {
                let g = sample(row, x, d);
                let transparent = self.trns.len() >= 2
                    && raw_sample(row, x, d) == u16::from_be_bytes([self.trns[0], self.trns[1]]);
                [g, g, g, if transparent { 0 } else { 255 }]
            }
            2 => {
                let (r, g, b) = (
                    sample(row, x * 3, d),
                    sample(row, x * 3 + 1, d),
                    sample(row, x * 3 + 2, d),
                );
                let transparent = self.trns.len() >= 6
                    && (0..3).all(|c| {
                        raw_sample(row, x * 3 + c, d)
                            == u16::from_be_bytes([self.trns[c * 2], self.trns[c * 2 + 1]])
                    });
                [r, g, b, if transparent { 0 } else { 255 }]
            }
            3 => {
                let i = raw_sample(row, x, d) as usize;
                let p = self.palette.get(i * 3..i * 3 + 3).unwrap_or(&[0, 0, 0]);
                [p[0], p[1], p[2], self.trns.get(i).copied().unwrap_or(255)]
            }
            4 => {
                let g = sample(row, x * 2, d);
                [g, g, g, sample(row, x * 2 + 1, d)]
            }
            _ => [
                sample(row, x * 4, d),
                sample(row, x * 4 + 1, d),
                sample(row, x * 4 + 2, d),
                sample(row, x * 4 + 3, d),
            ],
        }
    }
}

/// Adam7 passes: (x start, y start, x step, y step).
const ADAM7: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    if !is_png(data) {
        return Err(ImageError::Unsupported);
    }
    let mut p = 8;
    let mut header = None;
    let mut palette: &[u8] = &[];
    let mut trns: &[u8] = &[];
    let mut idat = Vec::new();
    while p + 12 <= data.len() {
        let len = be32(&data[p..]) as usize;
        let kind = &data[p + 4..p + 8];
        let body = data.get(p + 8..p + 8 + len).ok_or(ImageError::Truncated)?;
        let crc = data
            .get(p + 8 + len..p + 12 + len)
            .ok_or(ImageError::Truncated)?;
        // Critical chunks must be intact; damaged ancillary ones are skipped.
        let intact = crc32(&data[p + 4..p + 8 + len]) == be32(crc);
        match kind {
            b"IHDR" if intact && len >= 13 => {
                let (w, h) = (be32(body) as usize, be32(&body[4..]) as usize);
                let h_ = Header {
                    width: w,
                    height: h,
                    depth: body[8],
                    color: body[9],
                    interlaced: body[12] == 1,
                };
                let ok_depth = match h_.color {
                    0 => matches!(h_.depth, 1 | 2 | 4 | 8 | 16),
                    3 => matches!(h_.depth, 1 | 2 | 4 | 8),
                    2 | 4 | 6 => matches!(h_.depth, 8 | 16),
                    _ => false,
                };
                if !ok_depth || body[10] != 0 || body[11] != 0 || body[12] > 1 {
                    return Err(ImageError::Unsupported);
                }
                if w == 0 || h == 0 || w.saturating_mul(h) > MAX_PIXELS {
                    return Err(ImageError::TooLarge);
                }
                header = Some(h_);
            }
            b"PLTE" if intact => palette = body,
            b"tRNS" if intact => trns = body,
            b"IDAT" => {
                if !intact {
                    return Err(ImageError::Corrupt);
                }
                idat.extend_from_slice(body);
            }
            b"IEND" => break,
            _ if kind[0] & 0x20 == 0 && !intact => return Err(ImageError::Corrupt),
            _ => {}
        }
        p += 12 + len;
    }
    let h = header.ok_or(ImageError::Corrupt)?;
    if h.color == 3 && palette.is_empty() {
        return Err(ImageError::Corrupt);
    }
    let bpp = h.bpp();
    let passes: Vec<(usize, usize, usize, usize, usize, usize)> = if h.interlaced {
        ADAM7
            .iter()
            .map(|&(x0, y0, dx, dy)| {
                let pw = (h.width + dx - 1 - x0) / dx;
                let ph = (h.height + dy - 1 - y0) / dy;
                (
                    x0,
                    y0,
                    dx,
                    dy,
                    if x0 < h.width { pw } else { 0 },
                    if y0 < h.height { ph } else { 0 },
                )
            })
            .collect()
    } else {
        alloc::vec![(0, 0, 1, 1, h.width, h.height)]
    };
    let expected: usize = passes
        .iter()
        .filter(|p| p.4 > 0 && p.5 > 0)
        .map(|p| (h.row_bytes(p.4) + 1) * p.5)
        .sum();
    let raw = inflate_zlib(&idat, expected).map_err(|_| ImageError::Corrupt)?;
    let colours = Colours {
        h: &h,
        palette,
        trns,
    };
    let mut image = Image::new(h.width, h.height);
    let mut offset = 0;
    for (x0, y0, dx, dy, pw, ph) in passes {
        if pw == 0 || ph == 0 {
            continue;
        }
        let row = h.row_bytes(pw);
        let size = (row + 1) * ph;
        let rows = unfilter(
            raw.get(offset..offset + size)
                .ok_or(ImageError::Truncated)?,
            row,
            ph,
            bpp,
        )?;
        offset += size;
        for y in 0..ph {
            let r = &rows[y * row..(y + 1) * row];
            for x in 0..pw {
                image.set(x0 + x * dx, y0 + y * dy, colours.pixel(r, x));
            }
        }
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Written by `fixtures/make.py`.
    const RGB: &[u8] = include_bytes!("../fixtures/rgb.png");
    const PALETTE: &[u8] = include_bytes!("../fixtures/palette4.png");
    const GREY_ALPHA_16: &[u8] = include_bytes!("../fixtures/grey-alpha16.png");
    const INTERLACED: &[u8] = include_bytes!("../fixtures/interlaced.png");

    /// The test pattern of make.py: red grows with x, green with y.
    fn pattern(x: usize, y: usize) -> [u8; 3] {
        [
            (x * 255 / 9) as u8,
            (y * 255 / 6) as u8,
            ((x + y) % 2 * 255) as u8,
        ]
    }

    #[test]
    fn truecolour_with_every_filter() {
        let img = decode(RGB).unwrap();
        assert_eq!((img.width, img.height), (10, 7));
        for y in 0..7 {
            for x in 0..10 {
                let [r, g, b] = pattern(x, y);
                assert_eq!(img.get(x, y), [r, g, b, 255], "({x}, {y})");
            }
        }
    }

    #[test]
    fn palette_with_transparency() {
        let img = decode(PALETTE).unwrap();
        assert_eq!((img.width, img.height), (5, 3));
        assert_eq!(img.get(0, 0), [255, 0, 0, 255]);
        assert_eq!(img.get(1, 0), [0, 255, 0, 255]);
        assert_eq!(img.get(2, 0), [0, 0, 255, 128]);
        assert_eq!(img.get(3, 0), [0, 0, 0, 0]);
        assert_eq!(img.get(4, 2), [255, 0, 0, 255]);
    }

    #[test]
    fn sixteen_bit_grey_and_alpha() {
        let img = decode(GREY_ALPHA_16).unwrap();
        assert_eq!(img.get(0, 0), [0, 0, 0, 255]);
        assert_eq!(img.get(3, 1), [0xab, 0xab, 0xab, 0x80]);
    }

    #[test]
    fn adam7_interlacing() {
        let img = decode(INTERLACED).unwrap();
        assert_eq!((img.width, img.height), (10, 7));
        for y in 0..7 {
            for x in 0..10 {
                let [r, g, b] = pattern(x, y);
                assert_eq!(img.get(x, y), [r, g, b, 255], "({x}, {y})");
            }
        }
    }

    #[test]
    fn damaged_files_are_errors() {
        assert!(decode(&RGB[..RGB.len() / 2]).is_err());
        let mut bad = RGB.to_vec();
        let n = bad.len();
        bad[n - 20] ^= 0x55;
        assert!(decode(&bad).is_err());
        assert!(decode(b"not a png").is_err());
    }
}
