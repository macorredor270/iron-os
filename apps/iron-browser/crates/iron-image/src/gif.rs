//! GIF decoding (GIF87a/GIF89a): LZW, global and local colour tables,
//! transparency and interlacing. Only the first frame is decoded.

use alloc::vec::Vec;

use crate::{Image, ImageError, MAX_PIXELS};

pub fn is_gif(data: &[u8]) -> bool {
    data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")
}

fn le16(b: &[u8], i: usize) -> Result<usize, ImageError> {
    let s = b.get(i..i + 2).ok_or(ImageError::Truncated)?;
    Ok(u16::from_le_bytes([s[0], s[1]]) as usize)
}

/// Concatenates the data sub-blocks starting at `p`; returns them and the
/// position after the terminator.
fn sub_blocks(data: &[u8], mut p: usize) -> Result<(Vec<u8>, usize), ImageError> {
    let mut out = Vec::new();
    loop {
        let n = *data.get(p).ok_or(ImageError::Truncated)? as usize;
        p += 1;
        if n == 0 {
            return Ok((out, p));
        }
        out.extend_from_slice(data.get(p..p + n).ok_or(ImageError::Truncated)?);
        p += n;
    }
}

/// LZW decoding of the image data into `count` colour indices (missing
/// ones stay 0, as browsers do with short streams).
fn lzw(data: &[u8], min_size: u8, count: usize) -> Result<Vec<u8>, ImageError> {
    if !(1..=11).contains(&min_size) {
        return Err(ImageError::Corrupt);
    }
    let clear = 1usize << min_size;
    let end = clear + 1;
    // Each code: (prefix code, last byte, length).
    let mut prefix: Vec<u16> = Vec::with_capacity(4096);
    let mut suffix: Vec<u8> = Vec::with_capacity(4096);
    let mut length: Vec<u16> = Vec::with_capacity(4096);
    let reset = |prefix: &mut Vec<u16>, suffix: &mut Vec<u8>, length: &mut Vec<u16>| {
        prefix.clear();
        suffix.clear();
        length.clear();
        for i in 0..clear + 2 {
            prefix.push(u16::MAX);
            suffix.push(i as u8);
            length.push(1);
        }
    };
    reset(&mut prefix, &mut suffix, &mut length);
    let mut size = min_size as u32 + 1;
    let mut out = Vec::with_capacity(count);
    let (mut acc, mut nbits, mut pos) = (0u32, 0u32, 0usize);
    let mut prev: Option<usize> = None;
    let mut buf = Vec::new();
    while out.len() < count {
        while nbits < size {
            let Some(&b) = data.get(pos) else {
                out.resize(count, 0);
                return Ok(out);
            };
            pos += 1;
            acc |= (b as u32) << nbits;
            nbits += 8;
        }
        let code = (acc & ((1 << size) - 1)) as usize;
        acc >>= size;
        nbits -= size;
        if code == clear {
            reset(&mut prefix, &mut suffix, &mut length);
            size = min_size as u32 + 1;
            prev = None;
            continue;
        }
        if code == end {
            break;
        }
        let first = |c: usize, prefix: &[u16], suffix: &[u8]| {
            let mut c = c;
            while prefix[c] != u16::MAX {
                c = prefix[c] as usize;
            }
            suffix[c]
        };
        let entry = if code < prefix.len() {
            code
        } else if code == prefix.len() && prev.is_some() {
            usize::MAX // KwKwK: previous string + its first byte
        } else {
            return Err(ImageError::Corrupt);
        };
        if let Some(p) = prev {
            if prefix.len() < 4096 {
                let k = if entry == usize::MAX {
                    first(p, &prefix, &suffix)
                } else {
                    first(entry, &prefix, &suffix)
                };
                prefix.push(p as u16);
                suffix.push(k);
                length.push(length[p] + 1);
                if prefix.len() == 1 << size && size < 12 {
                    size += 1;
                }
            }
        }
        let code = if entry == usize::MAX {
            prefix.len() - 1
        } else {
            entry
        };
        // Write the string of `code` (built backwards).
        buf.clear();
        let mut c = code;
        loop {
            buf.push(suffix[c]);
            if prefix[c] == u16::MAX {
                break;
            }
            c = prefix[c] as usize;
        }
        out.extend(buf.iter().rev());
        prev = Some(code);
    }
    out.resize(count, 0);
    Ok(out)
}

pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    if !is_gif(data) || data.len() < 13 {
        return Err(ImageError::Unsupported);
    }
    let (sw, sh) = (le16(data, 6)?, le16(data, 8)?);
    if sw == 0 || sh == 0 || sw.saturating_mul(sh) > MAX_PIXELS {
        return Err(ImageError::TooLarge);
    }
    let flags = data[10];
    let mut p = 13;
    let mut global: &[u8] = &[];
    if flags & 0x80 != 0 {
        let n = 3 << ((flags & 7) + 1);
        global = data.get(p..p + n).ok_or(ImageError::Truncated)?;
        p += n;
    }
    let mut transparent: Option<u8> = None;
    loop {
        match *data.get(p).ok_or(ImageError::Truncated)? {
            0x21 => {
                let label = *data.get(p + 1).ok_or(ImageError::Truncated)?;
                let (body, next) = sub_blocks(data, p + 2)?;
                // Graphic control extension: transparency of the next image.
                if label == 0xf9 && body.len() >= 4 && body[0] & 1 != 0 {
                    transparent = Some(body[3]);
                }
                p = next;
            }
            0x2c => {
                let (x0, y0) = (le16(data, p + 1)?, le16(data, p + 3)?);
                let (w, h) = (le16(data, p + 5)?, le16(data, p + 7)?);
                let f = *data.get(p + 9).ok_or(ImageError::Truncated)?;
                p += 10;
                let mut table = global;
                if f & 0x80 != 0 {
                    let n = 3 << ((f & 7) + 1);
                    table = data.get(p..p + n).ok_or(ImageError::Truncated)?;
                    p += n;
                }
                let min = *data.get(p).ok_or(ImageError::Truncated)?;
                let (lzw_data, _) = sub_blocks(data, p + 1)?;
                if w.saturating_mul(h) > MAX_PIXELS {
                    return Err(ImageError::TooLarge);
                }
                let indices = lzw(&lzw_data, min, w * h)?;
                // Interlaced rows come in four passes.
                let order: Vec<usize> = if f & 0x40 != 0 {
                    [(0, 8), (4, 8), (2, 4), (1, 2)]
                        .iter()
                        .flat_map(|&(s, step)| (s..h).step_by(step))
                        .collect()
                } else {
                    (0..h).collect()
                };
                let mut image = Image::new(sw, sh);
                for (i, &y) in order.iter().enumerate() {
                    for x in 0..w {
                        let k = indices[i * w + x];
                        if Some(k) == transparent {
                            continue;
                        }
                        let c = table
                            .get(k as usize * 3..k as usize * 3 + 3)
                            .unwrap_or(&[0, 0, 0]);
                        image.set(x0 + x, y0 + y, [c[0], c[1], c[2], 255]);
                    }
                }
                return Ok(image);
            }
            _ => return Err(ImageError::Corrupt),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Written by `fixtures/make.py`.
    const STRIPES: &[u8] = include_bytes!("../fixtures/stripes.gif");
    const INTERLACED: &[u8] = include_bytes!("../fixtures/interlaced.gif");

    #[test]
    fn lzw_with_table_growth_and_transparency() {
        let img = decode(STRIPES).unwrap();
        assert_eq!((img.width, img.height), (40, 30));
        // Colour index = (x / 3 + y) % 5; index 4 is transparent.
        let colours = [[0, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255]];
        for y in 0..30 {
            for x in 0..40 {
                let k = (x / 3 + y) % 5;
                let want = if k == 4 {
                    [0, 0, 0, 0]
                } else {
                    let c = colours[k];
                    [c[0], c[1], c[2], 255]
                };
                assert_eq!(img.get(x, y), want, "({x}, {y})");
            }
        }
    }

    #[test]
    fn interlaced_rows() {
        let img = decode(INTERLACED).unwrap();
        for y in 0..9 {
            let v = (y * 28) as u8;
            assert_eq!(img.get(2, y), [v, v, v, 255], "row {y}");
        }
    }

    #[test]
    fn damaged_files_are_errors_or_partial() {
        for n in 0..STRIPES.len() {
            let _ = decode(&STRIPES[..n]);
        }
        assert!(decode(b"GIF89a").is_err());
    }
}
