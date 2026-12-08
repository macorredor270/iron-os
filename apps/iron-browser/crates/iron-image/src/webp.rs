//! WebP decoder: the RIFF container (simple and extended `VP8X` files,
//! first frame of an animation), lossless `VP8L` images (RFC 9649) and
//! lossy `VP8` images (see `vp8.rs`) with an optional `ALPH` alpha plane.

use alloc::vec::Vec;

use crate::{Image, ImageError, MAX_PIXELS};

pub fn is_webp(data: &[u8]) -> bool {
    data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP"
}

fn le24(b: &[u8]) -> usize {
    b[0] as usize | (b[1] as usize) << 8 | (b[2] as usize) << 16
}

/// Chunks of a RIFF body: (fourcc, payload).
fn chunks(mut data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    while data.len() >= 8 {
        let id = [data[0], data[1], data[2], data[3]];
        let size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let body = &data[8..];
        let size = size.min(body.len());
        out.push((id, &body[..size]));
        let next = (size + (size & 1)).min(body.len());
        data = &body[next..];
    }
    out
}

pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    if !is_webp(data) {
        return Err(ImageError::Unsupported);
    }
    let size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let body = &data[12..data.len().min(8 + size.max(4))];
    let list = chunks(body);
    let Some(&(first, payload)) = list.first() else {
        return Err(ImageError::Truncated);
    };
    match &first {
        b"VP8 " => crate::vp8::decode(payload, None),
        b"VP8L" => decode_vp8l(payload),
        b"VP8X" => {
            if payload.len() < 10 {
                return Err(ImageError::Truncated);
            }
            let (cw, ch) = (le24(&payload[4..]) + 1, le24(&payload[7..]) + 1);
            if cw.saturating_mul(ch) > MAX_PIXELS {
                return Err(ImageError::TooLarge);
            }
            // An animation: draw its first frame on the canvas.
            if let Some(&(_, frame)) = list.iter().find(|(id, _)| id == b"ANMF") {
                if frame.len() < 16 {
                    return Err(ImageError::Truncated);
                }
                let (fx, fy) = (le24(&frame[0..]) * 2, le24(&frame[3..]) * 2);
                let img = frame_image(&chunks(&frame[16..]))?;
                let mut canvas = Image::new(cw, ch);
                for y in 0..img.height.min(ch.saturating_sub(fy)) {
                    for x in 0..img.width.min(cw.saturating_sub(fx)) {
                        canvas.set(fx + x, fy + y, img.get(x, y));
                    }
                }
                return Ok(canvas);
            }
            frame_image(&list[1..])
        }
        _ => Err(ImageError::Unsupported),
    }
}

/// The image of a still frame: `VP8L`, or `VP8` with an optional `ALPH`.
fn frame_image(list: &[([u8; 4], &[u8])]) -> Result<Image, ImageError> {
    let alpha = list.iter().find(|(id, _)| id == b"ALPH").map(|c| c.1);
    for &(id, payload) in list {
        match &id {
            b"VP8L" => return decode_vp8l(payload),
            b"VP8 " => return crate::vp8::decode(payload, alpha),
            _ => {}
        }
    }
    Err(ImageError::Truncated)
}

// ---------------------------------------------------------------------------
// Bit reader (least significant bit first)
// ---------------------------------------------------------------------------

pub(crate) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            n: 0,
        }
    }

    fn fill(&mut self) {
        while self.n <= 56 && self.pos < self.data.len() {
            self.buf |= (self.data[self.pos] as u64) << self.n;
            self.pos += 1;
            self.n += 8;
        }
    }

    fn read(&mut self, n: u32) -> Result<u32, ImageError> {
        if n == 0 {
            return Ok(0);
        }
        if self.n < n {
            self.fill();
            if self.n < n {
                return Err(ImageError::Truncated);
            }
        }
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.n -= n;
        Ok(v)
    }

    fn flag(&mut self) -> Result<bool, ImageError> {
        Ok(self.read(1)? == 1)
    }
}

// ---------------------------------------------------------------------------
// Prefix (Huffman) codes
// ---------------------------------------------------------------------------

const FAST: u32 = 8;

struct Code {
    /// Fast table indexed by the next FAST bits: (symbol, length); length 0
    /// sends the decoder to the slow path.
    fast: Vec<(u16, u8)>,
    counts: [u16; 16],
    symbols: Vec<u16>,
    /// A code with a single symbol takes no bits.
    single: Option<u16>,
}

impl Code {
    fn new(lengths: &[u8]) -> Result<Code, ImageError> {
        let used: Vec<usize> = (0..lengths.len()).filter(|&i| lengths[i] != 0).collect();
        match used.len() {
            0 => return Err(ImageError::Corrupt),
            1 => {
                return Ok(Code {
                    fast: Vec::new(),
                    counts: [0; 16],
                    symbols: Vec::new(),
                    single: Some(used[0] as u16),
                });
            }
            _ => {}
        }
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut left = 1i32;
        for &c in &counts[1..] {
            left = left * 2 - c as i32;
            if left < 0 {
                return Err(ImageError::Corrupt);
            }
        }
        let mut offsets = [0u16; 16];
        for i in 1..15 {
            offsets[i + 1] = offsets[i] + counts[i];
        }
        let mut symbols = alloc::vec![0u16; used.len()];
        for &sym in &used {
            let l = lengths[sym] as usize;
            symbols[offsets[l] as usize] = sym as u16;
            offsets[l] += 1;
        }
        // Canonical codes, then the fast table by bit-reversed code.
        let mut fast = alloc::vec![(0u16, 0u8); 1 << FAST];
        let mut code = 0u32;
        let mut k = 0usize;
        for len in 1..16u32 {
            for _ in 0..counts[len as usize] {
                if len <= FAST {
                    let rev = code.reverse_bits() >> (32 - len);
                    let mut fill = rev;
                    while fill < (1 << FAST) {
                        fast[fill as usize] = (symbols[k], len as u8);
                        fill += 1 << len;
                    }
                }
                code += 1;
                k += 1;
            }
            code <<= 1;
        }
        Ok(Code {
            fast,
            counts,
            symbols,
            single: None,
        })
    }

    fn decode(&self, b: &mut Bits<'_>) -> Result<u16, ImageError> {
        if let Some(s) = self.single {
            return Ok(s);
        }
        if b.n < FAST {
            b.fill();
        }
        let (sym, len) = self.fast[(b.buf & ((1 << FAST) - 1)) as usize];
        if len != 0 && (len as u32) <= b.n {
            b.buf >>= len;
            b.n -= len as u32;
            return Ok(sym);
        }
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.read(1)? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return Ok(self.symbols[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(ImageError::Corrupt)
    }
}

const CODE_LENGTH_ORDER: [usize; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

fn read_code(b: &mut Bits<'_>, size: usize) -> Result<Code, ImageError> {
    let mut lengths = alloc::vec![0u8; size];
    if b.flag()? {
        // Simple code: one or two symbols.
        let two = b.flag()?;
        let wide = b.flag()?;
        let s0 = b.read(if wide { 8 } else { 1 })? as usize;
        *lengths.get_mut(s0).ok_or(ImageError::Corrupt)? = 1;
        if two {
            let s1 = b.read(8)? as usize;
            *lengths.get_mut(s1).ok_or(ImageError::Corrupt)? = 1;
        }
        return Code::new(&lengths);
    }
    let mut cl = [0u8; 19];
    for &i in CODE_LENGTH_ORDER.iter().take(4 + b.read(4)? as usize) {
        cl[i] = b.read(3)? as u8;
    }
    let cl = Code::new(&cl)?;
    let mut max = if b.flag()? {
        let nbits = 2 + 2 * b.read(3)?;
        2 + b.read(nbits)? as usize
    } else {
        size
    };
    if max > size {
        return Err(ImageError::Corrupt);
    }
    let (mut sym, mut prev) = (0usize, 8u8);
    while sym < size {
        if max == 0 {
            break;
        }
        max -= 1;
        let c = cl.decode(b)?;
        let (value, repeat) = match c {
            0..=15 => {
                lengths[sym] = c as u8;
                sym += 1;
                if c != 0 {
                    prev = c as u8;
                }
                continue;
            }
            16 => (prev, 3 + b.read(2)? as usize),
            17 => (0, 3 + b.read(3)? as usize),
            _ => (0, 11 + b.read(7)? as usize),
        };
        if sym + repeat > size {
            return Err(ImageError::Corrupt);
        }
        lengths[sym..sym + repeat].fill(value);
        sym += repeat;
    }
    Code::new(&lengths)
}

// ---------------------------------------------------------------------------
// Entropy-coded images
// ---------------------------------------------------------------------------

fn div_up(a: usize, bits: u32) -> usize {
    (a + (1 << bits) - 1) >> bits
}

/// Distance codes 1..=120 map to nearby (dx, dy) offsets.
const PLANE: [(i8, i8); 120] = [
    (0, 1),
    (1, 0),
    (1, 1),
    (-1, 1),
    (0, 2),
    (2, 0),
    (1, 2),
    (-1, 2),
    (2, 1),
    (-2, 1),
    (2, 2),
    (-2, 2),
    (0, 3),
    (3, 0),
    (1, 3),
    (-1, 3),
    (3, 1),
    (-3, 1),
    (2, 3),
    (-2, 3),
    (3, 2),
    (-3, 2),
    (0, 4),
    (4, 0),
    (1, 4),
    (-1, 4),
    (4, 1),
    (-4, 1),
    (3, 3),
    (-3, 3),
    (2, 4),
    (-2, 4),
    (4, 2),
    (-4, 2),
    (0, 5),
    (3, 4),
    (-3, 4),
    (4, 3),
    (-4, 3),
    (5, 0),
    (1, 5),
    (-1, 5),
    (5, 1),
    (-5, 1),
    (2, 5),
    (-2, 5),
    (5, 2),
    (-5, 2),
    (4, 4),
    (-4, 4),
    (3, 5),
    (-3, 5),
    (5, 3),
    (-5, 3),
    (0, 6),
    (6, 0),
    (1, 6),
    (-1, 6),
    (6, 1),
    (-6, 1),
    (2, 6),
    (-2, 6),
    (6, 2),
    (-6, 2),
    (4, 5),
    (-4, 5),
    (5, 4),
    (-5, 4),
    (3, 6),
    (-3, 6),
    (6, 3),
    (-6, 3),
    (0, 7),
    (7, 0),
    (1, 7),
    (-1, 7),
    (5, 5),
    (-5, 5),
    (7, 1),
    (-7, 1),
    (4, 6),
    (-4, 6),
    (6, 4),
    (-6, 4),
    (2, 7),
    (-2, 7),
    (7, 2),
    (-7, 2),
    (3, 7),
    (-3, 7),
    (7, 3),
    (-7, 3),
    (5, 6),
    (-5, 6),
    (6, 5),
    (-6, 5),
    (8, 0),
    (4, 7),
    (-4, 7),
    (7, 4),
    (-7, 4),
    (8, 1),
    (8, 2),
    (6, 6),
    (-6, 6),
    (8, 3),
    (5, 7),
    (-5, 7),
    (7, 5),
    (-7, 5),
    (8, 4),
    (6, 7),
    (-6, 7),
    (7, 6),
    (-7, 6),
    (8, 5),
    (7, 7),
    (-7, 7),
    (8, 6),
    (8, 7),
];

fn prefix_value(b: &mut Bits<'_>, code: u16) -> Result<usize, ImageError> {
    let code = code as u32;
    if code < 4 {
        return Ok(code as usize + 1);
    }
    let extra = (code - 2) >> 1;
    let offset = (2 + (code & 1)) << extra;
    Ok((offset + b.read(extra)?) as usize + 1)
}

fn decode_image(b: &mut Bits<'_>, w: usize, h: usize, main: bool) -> Result<Vec<u32>, ImageError> {
    let total = w
        .checked_mul(h)
        .filter(|&t| t <= MAX_PIXELS)
        .ok_or(ImageError::TooLarge)?;
    let cache_bits = if b.flag()? {
        let c = b.read(4)?;
        if !(1..=11).contains(&c) {
            return Err(ImageError::Corrupt);
        }
        c
    } else {
        0
    };
    let (meta_bits, meta_w, meta) = if main && b.flag()? {
        let bits = b.read(3)? + 2;
        let (mw, mh) = (div_up(w, bits), div_up(h, bits));
        let img = decode_image(b, mw, mh, false)?;
        (bits, mw, img)
    } else {
        (0, 0, Vec::new())
    };
    let groups_n = meta
        .iter()
        .map(|p| ((p >> 8) & 0xffff) as usize + 1)
        .max()
        .unwrap_or(1);
    if groups_n > total.max(1) {
        return Err(ImageError::Corrupt);
    }
    let cache_size = if cache_bits > 0 {
        1usize << cache_bits
    } else {
        0
    };
    let mut groups = Vec::with_capacity(groups_n);
    for _ in 0..groups_n {
        groups.push([
            read_code(b, 256 + 24 + cache_size)?,
            read_code(b, 256)?,
            read_code(b, 256)?,
            read_code(b, 256)?,
            read_code(b, 40)?,
        ]);
    }
    let mut out = alloc::vec![0u32; total];
    let mut cache = alloc::vec![0u32; cache_size];
    let (mut i, mut cached) = (0usize, 0usize);
    while i < total {
        let g = if meta.is_empty() {
            &groups[0]
        } else {
            let (x, y) = (i % w, i / w);
            &groups[((meta[(y >> meta_bits) * meta_w + (x >> meta_bits)] >> 8) & 0xffff) as usize]
        };
        let s = g[0].decode(b)?;
        if s < 256 {
            let r = g[1].decode(b)? as u32;
            let bl = g[2].decode(b)? as u32;
            let a = g[3].decode(b)? as u32;
            out[i] = a << 24 | r << 16 | (s as u32) << 8 | bl;
            i += 1;
        } else if s < 280 {
            let len = prefix_value(b, s - 256)?;
            let dsym = g[4].decode(b)?;
            let dcode = prefix_value(b, dsym)?;
            let dist = if dcode > 120 {
                dcode - 120
            } else {
                let (dx, dy) = PLANE[dcode - 1];
                (dx as isize + dy as isize * w as isize).max(1) as usize
            };
            if dist > i || len > total - i {
                return Err(ImageError::Corrupt);
            }
            for k in i..i + len {
                out[k] = out[k - dist];
            }
            i += len;
        } else {
            out[i] = *cache.get((s - 280) as usize).ok_or(ImageError::Corrupt)?;
            i += 1;
        }
        if cache_size > 0 {
            while cached < i {
                let p = out[cached];
                cache[(0x1e35_a7bd_u32.wrapping_mul(p) >> (32 - cache_bits)) as usize] = p;
                cached += 1;
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Transforms
// ---------------------------------------------------------------------------

enum Transform {
    Predictor {
        bits: u32,
        width: usize,
        data: Vec<u32>,
    },
    Color {
        bits: u32,
        width: usize,
        data: Vec<u32>,
    },
    SubtractGreen,
    Index {
        table: Vec<u32>,
        bits: u32,
        width: usize,
    },
}

/// Per-channel operations on packed ARGB.
fn add(a: u32, b: u32) -> u32 {
    let lo = (a & 0x00ff_00ff).wrapping_add(b & 0x00ff_00ff) & 0x00ff_00ff;
    let hi = (a & 0xff00_ff00).wrapping_add(b & 0xff00_ff00) & 0xff00_ff00;
    lo | hi
}

fn ch(p: u32, s: u32) -> i32 {
    ((p >> s) & 0xff) as i32
}

fn per_channel(f: impl Fn(u32) -> u32) -> u32 {
    f(24) << 24 | f(16) << 16 | f(8) << 8 | f(0)
}

fn average2(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefe_fefe) >> 1) + (a & b)
}

fn select(l: u32, t: u32, tl: u32) -> u32 {
    let (mut pl, mut pt) = (0, 0);
    for s in [24, 16, 8, 0] {
        let p = ch(l, s) + ch(t, s) - ch(tl, s);
        pl += (p - ch(l, s)).abs();
        pt += (p - ch(t, s)).abs();
    }
    if pl < pt { l } else { t }
}

fn clamp_add_subtract_full(a: u32, b: u32, c: u32) -> u32 {
    per_channel(|s| (ch(a, s) + ch(b, s) - ch(c, s)).clamp(0, 255) as u32)
}

fn clamp_add_subtract_half(a: u32, b: u32) -> u32 {
    per_channel(|s| {
        let (x, y) = (ch(a, s), ch(b, s));
        (x + (x - y) / 2).clamp(0, 255) as u32
    })
}

fn predict(mode: u32, l: u32, t: u32, tl: u32, tr: u32) -> u32 {
    match mode {
        1 => l,
        2 => t,
        3 => tr,
        4 => tl,
        5 => average2(average2(l, tr), t),
        6 => average2(l, tl),
        7 => average2(l, t),
        8 => average2(tl, t),
        9 => average2(t, tr),
        10 => average2(average2(l, tl), average2(t, tr)),
        11 => select(l, t, tl),
        12 => clamp_add_subtract_full(l, t, tl),
        13 => clamp_add_subtract_half(average2(l, t), tl),
        _ => 0xff00_0000,
    }
}

fn color_delta(t: u32, c: u32) -> i32 {
    ((t as u8 as i8 as i32) * (c as u8 as i8 as i32)) >> 5
}

fn apply(t: &Transform, data: Vec<u32>, h: usize) -> Vec<u32> {
    match t {
        Transform::Predictor {
            bits,
            width,
            data: modes,
        } => {
            let (w, bw) = (*width, div_up(*width, *bits));
            let mut d = data;
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    let pred = if y == 0 {
                        if x == 0 { 0xff00_0000 } else { d[i - 1] }
                    } else if x == 0 {
                        d[i - w]
                    } else {
                        let mode = (modes[(y >> bits) * bw + (x >> bits)] >> 8) & 0xf;
                        predict(mode, d[i - 1], d[i - w], d[i - w - 1], d[i - w + 1])
                    };
                    d[i] = add(d[i], pred);
                }
            }
            d
        }
        Transform::Color {
            bits,
            width,
            data: elems,
        } => {
            let (w, bw) = (*width, div_up(*width, *bits));
            let mut d = data;
            for y in 0..h {
                for x in 0..w {
                    let e = elems[(y >> bits) * bw + (x >> bits)];
                    let (g2r, g2b, r2b) = (e & 0xff, (e >> 8) & 0xff, (e >> 16) & 0xff);
                    let p = d[y * w + x];
                    let g = (p >> 8) & 0xff;
                    let r = ((p >> 16) as i32 + color_delta(g2r, g)) as u32 & 0xff;
                    let b = (p as i32 + color_delta(g2b, g) + color_delta(r2b, r)) as u32 & 0xff;
                    d[y * w + x] = (p & 0xff00_ff00) | r << 16 | b;
                }
            }
            d
        }
        Transform::SubtractGreen => data
            .into_iter()
            .map(|p| {
                let g = (p >> 8) & 0xff;
                (p & 0xff00_ff00) | (((p >> 16) + g) & 0xff) << 16 | ((p + g) & 0xff)
            })
            .collect(),
        Transform::Index { table, bits, width } => {
            let packed_w = div_up(*width, *bits);
            let per = 1usize << bits;
            let bpp = 8 >> bits;
            let mask = (1u32 << bpp) - 1;
            let mut out = alloc::vec![0u32; width * h];
            for y in 0..h {
                for x in 0..*width {
                    let p = (data[y * packed_w + (x >> bits)] >> 8) & 0xff;
                    let idx = (p >> ((x & (per - 1)) * bpp)) & mask;
                    out[y * width + x] = table.get(idx as usize).copied().unwrap_or(0);
                }
            }
            out
        }
    }
}

/// Decodes a VP8L bitstream body (after its 5-byte header, or an `ALPH`
/// payload) into ARGB pixels.
pub(crate) fn decode_argb(
    data: &[u8],
    w: usize,
    h: usize,
    header: bool,
) -> Result<Vec<u32>, ImageError> {
    let mut b = Bits::new(data);
    if header {
        b.read(32)?;
    }
    let mut transforms = Vec::new();
    let mut seen = 0u32;
    let mut xsize = w;
    while b.flag()? {
        let kind = b.read(2)?;
        if seen & (1 << kind) != 0 {
            return Err(ImageError::Corrupt);
        }
        seen |= 1 << kind;
        match kind {
            0 | 1 => {
                let bits = b.read(3)? + 2;
                let data = decode_image(&mut b, div_up(xsize, bits), div_up(h, bits), false)?;
                transforms.push(if kind == 0 {
                    Transform::Predictor {
                        bits,
                        width: xsize,
                        data,
                    }
                } else {
                    Transform::Color {
                        bits,
                        width: xsize,
                        data,
                    }
                });
            }
            2 => transforms.push(Transform::SubtractGreen),
            _ => {
                let n = b.read(8)? as usize + 1;
                let mut table = decode_image(&mut b, n, 1, false)?;
                for i in 1..n {
                    table[i] = add(table[i], table[i - 1]);
                }
                let bits = match n {
                    0..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                transforms.push(Transform::Index {
                    table,
                    bits,
                    width: xsize,
                });
                xsize = div_up(xsize, bits);
            }
        }
    }
    let mut data = decode_image(&mut b, xsize, h, true)?;
    for t in transforms.iter().rev() {
        data = apply(t, data, h);
    }
    Ok(data)
}

fn decode_vp8l(data: &[u8]) -> Result<Image, ImageError> {
    if data.len() < 5 || data[0] != 0x2f {
        return Err(ImageError::Corrupt);
    }
    let mut b = Bits::new(&data[1..]);
    let w = b.read(14)? as usize + 1;
    let h = b.read(14)? as usize + 1;
    let _alpha = b.read(1)?;
    if b.read(3)? != 0 {
        return Err(ImageError::Unsupported);
    }
    if w * h > MAX_PIXELS {
        return Err(ImageError::TooLarge);
    }
    let argb = decode_argb(&data[1..], w, h, true)?;
    let mut img = Image::new(w, h);
    for (px, p) in img.rgba.as_chunks_mut::<4>().0.iter_mut().zip(argb) {
        px.copy_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8]);
    }
    Ok(img)
}

/// The alpha plane of an `ALPH` chunk for a `w`×`h` lossy image.
pub(crate) fn decode_alpha(data: &[u8], w: usize, h: usize) -> Result<Vec<u8>, ImageError> {
    let (&head, body) = data.split_first().ok_or(ImageError::Truncated)?;
    let mut a = match head & 3 {
        0 => {
            if body.len() < w * h {
                return Err(ImageError::Truncated);
            }
            body[..w * h].to_vec()
        }
        1 => decode_argb(body, w, h, false)?
            .into_iter()
            .map(|p| (p >> 8) as u8)
            .collect(),
        _ => return Err(ImageError::Unsupported),
    };
    let filter = (head >> 2) & 3;
    if filter != 0 {
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let pred =
                    match (x, y) {
                        (0, 0) => 0,
                        (_, 0) => a[i - 1],
                        (0, _) => a[i - w],
                        _ => match filter {
                            1 => a[i - 1],
                            2 => a[i - w],
                            _ => (a[i - 1] as i32 + a[i - w] as i32 - a[i - w - 1] as i32)
                                .clamp(0, 255) as u8,
                        },
                    };
                a[i] = a[i].wrapping_add(pred);
            }
        }
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (mean, worst) channel difference against libwebp's decoding.
    fn compare(webp: &[u8], reference: &[u8]) -> (f64, u8) {
        let img = decode(webp).unwrap();
        assert_eq!((img.width, img.height), (61, 45));
        assert_eq!(img.rgba.len(), reference.len());
        let diffs: Vec<u8> = img
            .rgba
            .iter()
            .zip(reference)
            .map(|(a, b)| a.abs_diff(*b))
            .collect();
        let sum: u64 = diffs.iter().map(|&d| d as u64).sum();
        (
            sum as f64 / diffs.len() as f64,
            diffs.iter().copied().max().unwrap(),
        )
    }

    #[test]
    fn lossless_images_match_exactly() {
        for (webp, reference) in [
            (
                &include_bytes!("../fixtures/lossless.webp")[..],
                &include_bytes!("../fixtures/lossless.rgba")[..],
            ),
            (
                include_bytes!("../fixtures/lossless-alpha.webp"),
                include_bytes!("../fixtures/lossless-alpha.rgba"),
            ),
            (
                include_bytes!("../fixtures/lossless-palette.webp"),
                include_bytes!("../fixtures/lossless-palette.rgba"),
            ),
        ] {
            assert_eq!(compare(webp, reference), (0.0, 0));
        }
    }

    #[test]
    fn lossy_images_match_libwebp() {
        for (name, webp, reference) in [
            (
                "lossy",
                &include_bytes!("../fixtures/lossy.webp")[..],
                &include_bytes!("../fixtures/lossy.rgba")[..],
            ),
            (
                "alpha",
                include_bytes!("../fixtures/lossy-alpha.webp"),
                include_bytes!("../fixtures/lossy-alpha.rgba"),
            ),
            (
                "segments",
                include_bytes!("../fixtures/lossy-segments.webp"),
                include_bytes!("../fixtures/lossy-segments.rgba"),
            ),
            (
                "simple",
                include_bytes!("../fixtures/lossy-simple.webp"),
                include_bytes!("../fixtures/lossy-simple.rgba"),
            ),
        ] {
            let (mean, worst) = compare(webp, reference);
            assert!(
                mean < 0.01 && worst <= 1,
                "{name}: mean {mean}, worst {worst}"
            );
        }
    }

    #[test]
    fn hostile_input_does_not_panic() {
        let good = include_bytes!("../fixtures/lossy.webp");
        let lossless = include_bytes!("../fixtures/lossless-palette.webp");
        for src in [&good[..], &lossless[..]] {
            for cut in [12, 20, 30, 40, src.len() / 2, src.len() - 1] {
                let _ = decode(&src[..cut]);
            }
            let mut bad = src.to_vec();
            for i in (20..bad.len()).step_by(7) {
                bad[i] ^= 0x5a;
            }
            let _ = decode(&bad);
        }
        assert!(decode(b"RIFF\x04\0\0\0WEBP").is_err());
    }
}
