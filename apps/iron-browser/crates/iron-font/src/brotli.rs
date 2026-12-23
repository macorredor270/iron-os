//! Brotli decompression (RFC 7932), written for WOFF2.
//!
//! The format's 120 KiB static dictionary is not included: a stream that
//! refers to it is reported as [`Error::Dictionary`].

use alloc::vec;
use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Malformed, truncated, or larger than the limit.
    Corrupt,
    /// Needs the static dictionary.
    Dictionary,
}

/// Decompresses a whole stream, or `None` when it cannot be done within
/// `limit` bytes of output.
pub fn decompress(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    try_decompress(data, limit).ok()
}

/// Like [`decompress`], telling why it failed.
pub fn try_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    let mut bits = Bits { data, pos: 0 };
    let window = window_bits(&mut bits)?;
    let max_back = (1usize << window) - 16;
    let mut out = Vec::new();
    // Last four distances, most recent first.
    let mut ring = [4usize, 11, 15, 16];
    loop {
        let last = bits.read(1)? == 1;
        if last && bits.read(1)? == 1 {
            return Ok(out);
        }
        let nibbles = bits.read(2)?;
        if nibbles == 3 {
            // A metadata block: skipped.
            if bits.read(1)? != 0 {
                return Err(Error::Corrupt);
            }
            let bytes = bits.read(2)?;
            let skip = if bytes == 0 {
                0
            } else {
                bits.read(bytes * 8)? as usize + 1
            };
            bits.align();
            bits.take(skip)?;
        } else {
            let length = bits.read((nibbles + 4) * 4)? as usize + 1;
            if length > limit - out.len() {
                return Err(Error::Corrupt);
            }
            if !last && bits.read(1)? == 1 {
                bits.align();
                out.extend_from_slice(bits.take(length)?);
            } else {
                block(&mut bits, &mut out, length, max_back, &mut ring)?;
            }
        }
        if last {
            return Ok(out);
        }
    }
}

struct Bits<'a> {
    data: &'a [u8],
    /// Position in bits.
    pos: usize,
}

impl<'a> Bits<'a> {
    fn read(&mut self, n: u32) -> Result<u32, Error> {
        let mut v = 0;
        for i in 0..n {
            let byte = self.data.get(self.pos >> 3).ok_or(Error::Corrupt)?;
            v |= u32::from((byte >> (self.pos & 7)) & 1) << i;
            self.pos += 1;
        }
        Ok(v)
    }

    fn align(&mut self) {
        self.pos = self.pos.next_multiple_of(8);
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let at = self.pos >> 3;
        let end = at.checked_add(n).ok_or(Error::Corrupt)?;
        let out = self.data.get(at..end).ok_or(Error::Corrupt)?;
        self.pos = end * 8;
        Ok(out)
    }
}

fn window_bits(bits: &mut Bits<'_>) -> Result<u32, Error> {
    if bits.read(1)? == 0 {
        return Ok(16);
    }
    let n = bits.read(3)?;
    if n != 0 {
        return Ok(17 + n);
    }
    match bits.read(3)? {
        0 => Ok(17),
        1 => Err(Error::Corrupt),
        m => Ok(8 + m),
    }
}

/// A canonical prefix code.
struct Code {
    /// Number of codes of each length.
    count: [u16; 16],
    /// Symbols ordered by code.
    symbols: Vec<u16>,
}

impl Code {
    /// Builds from `(symbol, length)` pairs given in symbol order. A single
    /// symbol takes no bits.
    fn new(lengths: &[(u16, u8)]) -> Self {
        let mut count = [0u16; 16];
        let mut symbols = Vec::new();
        if let [(only, _)] = lengths {
            symbols.push(*only);
        } else {
            for &(_, len) in lengths {
                count[usize::from(len)] += 1;
            }
            for len in 1..16 {
                symbols.extend(lengths.iter().filter(|l| l.1 == len).map(|l| l.0));
            }
        }
        Self { count, symbols }
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<usize, Error> {
        if self.symbols.len() == 1 {
            return Ok(usize::from(self.symbols[0]));
        }
        let (mut code, mut first, mut index) = (0usize, 0usize, 0usize);
        for &count in &self.count[1..] {
            code |= bits.read(1)? as usize;
            let count = usize::from(count);
            if code < first + count {
                return self
                    .symbols
                    .get(index + code - first)
                    .map(|&s| usize::from(s))
                    .ok_or(Error::Corrupt);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(Error::Corrupt)
    }
}

const LENGTH_ORDER: [usize; 18] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// Reads the description of a prefix code over `alphabet` symbols.
fn read_code(bits: &mut Bits<'_>, alphabet: usize) -> Result<Code, Error> {
    let skip = bits.read(2)? as usize;
    if skip == 1 {
        let n = bits.read(2)? as usize + 1;
        let width = usize::BITS - (alphabet - 1).leading_zeros();
        let mut symbols = [0u16; 4];
        for i in 0..n {
            let s = bits.read(width)? as u16;
            if usize::from(s) >= alphabet || symbols[..i].contains(&s) {
                return Err(Error::Corrupt);
            }
            symbols[i] = s;
        }
        let lengths: &[u8] = match n {
            1 => &[0],
            2 => &[1, 1],
            3 => &[1, 2, 2],
            _ if bits.read(1)? == 0 => &[2, 2, 2, 2],
            _ => &[1, 2, 3, 3],
        };
        let mut pairs: Vec<(u16, u8)> = symbols
            .iter()
            .copied()
            .zip(lengths.iter().copied())
            .collect();
        pairs.sort_unstable();
        return Ok(Code::new(&pairs));
    }
    // The code lengths are themselves prefix coded, with a fixed code.
    let mut small = [0u8; 18];
    let (mut space, mut used) = (32i32, 0);
    for &i in &LENGTH_ORDER[skip..] {
        let len = match bits.read(2)? {
            0 => 0,
            1 => 4,
            2 => 3,
            _ if bits.read(1)? == 0 => 2,
            _ if bits.read(1)? == 0 => 1,
            _ => 5,
        };
        small[i] = len;
        if len != 0 {
            space -= 32 >> len;
            used += 1;
            if space <= 0 {
                break;
            }
        }
    }
    if used != 1 && space != 0 {
        return Err(Error::Corrupt);
    }
    let pairs: Vec<(u16, u8)> = (0..18u16).zip(small).filter(|p| p.1 != 0).collect();
    let code = Code::new(&pairs);
    let mut lengths = vec![0u8; alphabet];
    let (mut symbol, mut space) = (0usize, 32768i32);
    let (mut previous, mut repeat, mut repeated) = (8u8, 0usize, 0u8);
    while symbol < alphabet && space > 0 {
        let v = code.decode(bits)? as u8;
        if v < 16 {
            repeat = 0;
            lengths[symbol] = v;
            symbol += 1;
            if v != 0 {
                previous = v;
                space -= 32768 >> v;
            }
            continue;
        }
        // 16 repeats the previous length, 17 repeats zero; consecutive
        // repeats of the same kind multiply up.
        let extra = u32::from(v) - 14;
        let len = if v == 16 { previous } else { 0 };
        if repeated != len {
            (repeat, repeated) = (0, len);
        }
        let old = repeat;
        if repeat > 0 {
            repeat = (repeat - 2) << extra;
        }
        repeat += bits.read(extra)? as usize + 3;
        let delta = repeat - old;
        if delta > alphabet - symbol {
            return Err(Error::Corrupt);
        }
        lengths[symbol..symbol + delta].fill(len);
        symbol += delta;
        if len != 0 {
            space -= (delta as i32) << (15 - len);
        }
    }
    if space != 0 {
        return Err(Error::Corrupt);
    }
    let pairs: Vec<(u16, u8)> = (0..alphabet as u16)
        .zip(lengths)
        .filter(|p| p.1 != 0)
        .collect();
    Ok(Code::new(&pairs))
}

/// A number of block types or prefix trees, 1 to 256.
fn read_count(bits: &mut Bits<'_>) -> Result<usize, Error> {
    if bits.read(1)? == 0 {
        return Ok(1);
    }
    let n = bits.read(3)?;
    Ok((1 << n) + bits.read(n)? as usize + 1)
}

const BLOCK_BASE: [u32; 26] = [
    1, 5, 9, 13, 17, 25, 33, 41, 49, 65, 81, 97, 113, 145, 177, 209, 241, 305, 369, 497, 753, 1265,
    2289, 4337, 8433, 16625,
];
const BLOCK_EXTRA: [u32; 26] = [
    2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 7, 8, 9, 10, 11, 12, 13, 24,
];
const INSERT_BASE: [u32; 24] = [
    0, 1, 2, 3, 4, 5, 6, 8, 10, 14, 18, 26, 34, 50, 66, 98, 130, 194, 322, 578, 1090, 2114, 6210,
    22594,
];
const INSERT_EXTRA: [u32; 24] = [
    0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24,
];
const COPY_BASE: [u32; 24] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 18, 22, 30, 38, 54, 70, 102, 134, 198, 326, 582, 1094, 2118,
];
const COPY_EXTRA: [u32; 24] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24,
];

/// Where one of the three categories (literals, commands, distances) stands
/// in its sequence of blocks.
struct Blocks {
    types: usize,
    codes: Option<(Code, Code)>,
    current: usize,
    previous: usize,
    left: u32,
}

impl Blocks {
    fn read(bits: &mut Bits<'_>) -> Result<Self, Error> {
        let types = read_count(bits)?;
        let mut blocks = Self {
            types,
            codes: None,
            current: 0,
            previous: 1,
            left: u32::MAX,
        };
        if types >= 2 {
            let kind = read_code(bits, types + 2)?;
            let count = read_code(bits, 26)?;
            blocks.left = Self::length(bits, &count)?;
            blocks.codes = Some((kind, count));
        }
        Ok(blocks)
    }

    fn length(bits: &mut Bits<'_>, code: &Code) -> Result<u32, Error> {
        let i = code.decode(bits)?;
        Ok(BLOCK_BASE[i] + bits.read(BLOCK_EXTRA[i])?)
    }

    /// Counts one element, switching block first when this one is used up.
    fn step(&mut self, bits: &mut Bits<'_>) -> Result<(), Error> {
        if self.left == 0 {
            let (kind, count) = self.codes.as_ref().ok_or(Error::Corrupt)?;
            let next = match kind.decode(bits)? {
                0 => self.previous,
                1 => (self.current + 1) % self.types,
                n => n - 2,
            };
            self.left = Self::length(bits, count)?;
            self.previous = self.current;
            self.current = next;
        }
        self.left -= 1;
        Ok(())
    }
}

/// Which prefix tree each (block type, context) pair uses.
fn context_map(bits: &mut Bits<'_>, size: usize, trees: usize) -> Result<Vec<u8>, Error> {
    let mut map = vec![0u8; size];
    if trees < 2 {
        return Ok(map);
    }
    let run = if bits.read(1)? == 1 {
        bits.read(4)? as usize + 1
    } else {
        0
    };
    let code = read_code(bits, trees + run)?;
    let mut i = 0;
    while i < size {
        let s = code.decode(bits)?;
        if s == 0 {
            i += 1;
        } else if s <= run {
            i += (1usize << s) + bits.read(s as u32)? as usize;
            if i > size {
                return Err(Error::Corrupt);
            }
        } else {
            map[i] = (s - run) as u8;
            i += 1;
        }
    }
    if bits.read(1)? == 1 {
        // Undo the move-to-front transform.
        let mut order: [u8; 256] = core::array::from_fn(|i| i as u8);
        for v in &mut map {
            let i = usize::from(*v);
            let value = order[i];
            order.copy_within(..i, 1);
            order[0] = value;
            *v = value;
        }
    }
    Ok(map)
}

/// The UTF-8 context of the last byte (0..128), from RFC 7932 section 7.1.
const UTF8_ASCII: [u8; 128] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    8, 12, 16, 12, 12, 20, 12, 16, 24, 28, 12, 12, 32, 12, 36, 12, 44, 44, 44, 44, 44, 44, 44, 44,
    44, 44, 32, 32, 24, 40, 28, 12, 12, 48, 52, 52, 52, 48, 52, 52, 52, 48, 52, 52, 52, 52, 52, 48,
    52, 52, 52, 52, 52, 48, 52, 52, 52, 52, 52, 24, 12, 28, 12, 12, 12, 56, 60, 60, 60, 56, 60, 60,
    60, 56, 60, 60, 60, 60, 60, 56, 60, 60, 60, 60, 60, 56, 60, 60, 60, 60, 60, 24, 12, 28, 12, 0,
];

fn context(mode: u32, p1: u8, p2: u8) -> usize {
    let signed = |p: u8| match p {
        0 => 0u8,
        1..16 => 1,
        16..64 => 2,
        64..128 => 3,
        128..192 => 4,
        192..240 => 5,
        240..255 => 6,
        255 => 7,
    };
    usize::from(match mode {
        0 => p1 & 63,
        1 => p1 >> 2,
        2 => {
            let first = match p1 {
                0..128 => UTF8_ASCII[usize::from(p1)],
                128..192 => p1 & 1,
                192.. => 2 + (p1 & 1),
            };
            let second = match p2 {
                0..=32 | 127..192 => 0,
                b'0'..=b'9' | b'A'..=b'Z' => 2,
                b'a'..=b'z' => 3,
                192.. => 2,
                _ => 1,
            };
            first | second
        }
        _ => signed(p1) << 3 | signed(p2),
    })
}

/// Decodes one compressed meta-block of `length` bytes.
fn block(
    bits: &mut Bits<'_>,
    out: &mut Vec<u8>,
    length: usize,
    max_back: usize,
    ring: &mut [usize; 4],
) -> Result<(), Error> {
    let mut literals = Blocks::read(bits)?;
    let mut commands = Blocks::read(bits)?;
    let mut distances = Blocks::read(bits)?;
    let postfix = bits.read(2)?;
    let direct = (bits.read(4)? as usize) << postfix;
    let mut modes = Vec::with_capacity(literals.types);
    for _ in 0..literals.types {
        modes.push(bits.read(2)?);
    }
    let literal_trees = read_count(bits)?;
    let literal_map = context_map(bits, 64 * literals.types, literal_trees)?;
    let distance_trees = read_count(bits)?;
    let distance_map = context_map(bits, 4 * distances.types, distance_trees)?;
    let codes = |bits: &mut Bits<'_>, n: usize, alphabet: usize| -> Result<Vec<Code>, Error> {
        (0..n).map(|_| read_code(bits, alphabet)).collect()
    };
    let literal_codes = codes(bits, literal_trees, 256)?;
    let command_codes = codes(bits, commands.types, 704)?;
    let distance_codes = codes(bits, distance_trees, 16 + direct + (48 << postfix))?;
    let end = out.len() + length;
    while out.len() < end {
        commands.step(bits)?;
        let symbol = command_codes[commands.current].decode(bits)?;
        let cell = symbol >> 6;
        let insert_code = [0, 0, 0, 0, 8, 8, 0, 16, 8, 16, 16][cell] + ((symbol >> 3) & 7);
        let copy_code = [0, 8, 0, 8, 0, 8, 16, 0, 16, 8, 16][cell] + (symbol & 7);
        let insert = (INSERT_BASE[insert_code] + bits.read(INSERT_EXTRA[insert_code])?) as usize;
        let copy = (COPY_BASE[copy_code] + bits.read(COPY_EXTRA[copy_code])?) as usize;
        if insert > end - out.len() {
            return Err(Error::Corrupt);
        }
        for _ in 0..insert {
            literals.step(bits)?;
            let n = out.len();
            let p1 = if n > 0 { out[n - 1] } else { 0 };
            let p2 = if n > 1 { out[n - 2] } else { 0 };
            let kind = literals.current;
            let tree = literal_map[64 * kind + context(modes[kind], p1, p2)];
            let code = literal_codes.get(usize::from(tree)).ok_or(Error::Corrupt)?;
            out.push(code.decode(bits)? as u8);
        }
        if out.len() == end {
            break;
        }
        // The first two cells reuse the last distance without coding it.
        let symbol = if cell < 2 {
            0
        } else {
            distances.step(bits)?;
            let tree = distance_map[4 * distances.current + (copy - 2).min(3)];
            let code = distance_codes.get(usize::from(tree));
            code.ok_or(Error::Corrupt)?.decode(bits)?
        };
        let distance = if symbol < 16 {
            let (index, offset): (usize, isize) = match symbol {
                0..4 => (symbol, 0),
                4..10 => (0, [-1, 1, -2, 2, -3, 3][symbol - 4]),
                _ => (1, [-1, 1, -2, 2, -3, 3][symbol - 10]),
            };
            ring[index]
                .checked_add_signed(offset)
                .filter(|&d| d > 0)
                .ok_or(Error::Corrupt)?
        } else if symbol < 16 + direct {
            symbol - 15
        } else {
            let code = symbol - direct - 16;
            let n = 1 + (code >> (postfix + 1)) as u32;
            if n > 24 {
                return Err(Error::Corrupt);
            }
            let base = ((2 + ((code >> postfix) & 1)) << n) - 4;
            ((base + bits.read(n)? as usize) << postfix)
                + (code & ((1 << postfix) - 1))
                + direct
                + 1
        };
        // Farther back than anything written means a dictionary word.
        if distance > out.len().min(max_back) {
            return Err(Error::Dictionary);
        }
        if symbol != 0 {
            *ring = [distance, ring[0], ring[1], ring[2]];
        }
        if copy > end - out.len() {
            return Err(Error::Corrupt);
        }
        let from = out.len() - distance;
        for i in 0..copy {
            out.push(out[from + i]);
        }
    }
    Ok(())
}
