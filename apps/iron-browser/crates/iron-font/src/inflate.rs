//! DEFLATE decompression (RFC 1951) with the zlib (RFC 1950) and gzip
//! (RFC 1952) wrappers: stored, fixed-Huffman and dynamic-Huffman blocks.
//!
//! Output is capped by the caller (`limit`) so a small, highly compressed
//! input cannot exhaust memory.

use alloc::vec::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InflateError {
    /// The input ended in the middle of the stream.
    Truncated,
    /// Invalid block type, code lengths, distance or header.
    Corrupt,
    /// The output would be larger than the limit.
    TooLarge,
    /// The checksum after the data does not match.
    Checksum,
}

struct Bits<'a> {
    data: &'a [u8],
    /// The next byte not yet counted in `nbits`.
    pos: usize,
    /// The unread bits, lowest first. Above `nbits` there may be a copy of
    /// the bytes from `pos` on, which the next refill ORs in again.
    bit: u64,
    nbits: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit: 0,
            nbits: 0,
        }
    }

    /// Buffers at least 56 bits, or all that is left of the input.
    fn refill(&mut self) {
        if let Some(word) = self.data.get(self.pos..).and_then(<[u8]>::first_chunk) {
            self.bit |= u64::from_le_bytes(*word) << self.nbits;
            self.pos += ((63 - self.nbits) >> 3) as usize;
            self.nbits |= 56;
        } else {
            while self.nbits <= 56 && self.pos < self.data.len() {
                self.bit |= u64::from(self.data[self.pos]) << self.nbits;
                self.pos += 1;
                self.nbits += 8;
            }
        }
    }

    fn consume(&mut self, n: u32) -> Result<(), InflateError> {
        self.nbits = self.nbits.checked_sub(n).ok_or(InflateError::Truncated)?;
        self.bit >>= n;
        Ok(())
    }

    /// The next `n` bits, at most 16.
    fn bits(&mut self, n: u32) -> Result<u32, InflateError> {
        if self.nbits < n {
            self.refill();
        }
        let v = self.bit as u32 & ((1u32 << n) - 1);
        self.consume(n)?;
        Ok(v)
    }

    /// Drops the bits left in the current byte.
    fn align(&mut self) {
        let partial = self.nbits & 7;
        self.bit >>= partial;
        self.nbits -= partial;
    }

    /// Byte offset of the first unread byte (after `align`).
    fn byte_pos(&self) -> usize {
        self.pos - (self.nbits / 8) as usize
    }
}

/// Codes up to this long are decoded with one look in a table.
const FAST: u32 = 10;

/// Canonical Huffman decoding table: counts per length and the symbols in
/// code order, plus a direct table for the short codes.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
    /// Indexed by the next `FAST` bits: `symbol << 4 | length`, or 0 where
    /// the code is longer (or there is none).
    fast: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, InflateError> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        // Over-subscribed code sets are invalid; incomplete ones are allowed
        // (a single distance code is common).
        let mut left = 1i32;
        for &c in &counts[1..] {
            left = left * 2 - c as i32;
            if left < 0 {
                return Err(InflateError::Corrupt);
            }
        }
        let mut offsets = [0u16; 16];
        for i in 1..15 {
            offsets[i + 1] = offsets[i] + counts[i];
        }
        let mut symbols = alloc::vec![0u16; lengths.len()];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offsets[l as usize] as usize] = sym as u16;
                offsets[l as usize] += 1;
            }
        }
        let mut fast = alloc::vec![0u16; 1 << FAST];
        let (mut code, mut index) = (0u32, 0usize);
        for len in 1..=FAST {
            for _ in 0..counts[len as usize] {
                // Codes are sent from their most significant bit.
                let first = (code.reverse_bits() >> (32 - len)) as usize;
                let entry = symbols[index] << 4 | len as u16;
                for slot in fast.iter_mut().skip(first).step_by(1 << len) {
                    *slot = entry;
                }
                code += 1;
                index += 1;
            }
            code <<= 1;
        }
        Ok(Self {
            counts,
            symbols,
            fast,
        })
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, InflateError> {
        if bits.nbits < 15 {
            bits.refill();
        }
        let entry = self.fast[bits.bit as usize & ((1 << FAST) - 1)];
        if entry != 0 {
            bits.consume(u32::from(entry & 15))?;
            return Ok(entry >> 4);
        }
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= bits.bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return Ok(self.symbols[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(InflateError::Corrupt)
    }
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn fixed_tables() -> (Huffman, Huffman) {
    let mut lengths = [0u8; 288];
    for (i, l) in lengths.iter_mut().enumerate() {
        *l = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    (
        Huffman::new(&lengths).expect("fixed literal code"),
        Huffman::new(&[5u8; 30]).expect("fixed distance code"),
    )
}

fn dynamic_tables(bits: &mut Bits<'_>) -> Result<(Huffman, Huffman), InflateError> {
    let hlit = bits.bits(5)? as usize + 257;
    let hdist = bits.bits(5)? as usize + 1;
    let hclen = bits.bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(InflateError::Corrupt);
    }
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut code_lengths = [0u8; 19];
    for &i in &ORDER[..hclen] {
        code_lengths[i] = bits.bits(3)? as u8;
    }
    let code = Huffman::new(&code_lengths)?;
    let mut lengths = alloc::vec![0u8; hlit + hdist];
    let mut i = 0;
    while i < lengths.len() {
        let sym = code.decode(bits)?;
        let (value, repeat) = match sym {
            0..=15 => (sym as u8, 1),
            16 => {
                let prev = *lengths[..i].last().ok_or(InflateError::Corrupt)?;
                (prev, 3 + bits.bits(2)? as usize)
            }
            17 => (0, 3 + bits.bits(3)? as usize),
            18 => (0, 11 + bits.bits(7)? as usize),
            _ => return Err(InflateError::Corrupt),
        };
        if i + repeat > lengths.len() {
            return Err(InflateError::Corrupt);
        }
        lengths[i..i + repeat].fill(value);
        i += repeat;
    }
    if lengths[256] == 0 {
        return Err(InflateError::Corrupt);
    }
    Ok((
        Huffman::new(&lengths[..hlit])?,
        Huffman::new(&lengths[hlit..])?,
    ))
}

/// Decompresses a raw DEFLATE stream; returns the data and the number of
/// input bytes used.
pub fn inflate_raw(data: &[u8], limit: usize) -> Result<(Vec<u8>, usize), InflateError> {
    // Text compresses about four to one; a guess, not a bound.
    let mut out: Vec<u8> = Vec::with_capacity((data.len() * 4).min(limit).min(1 << 22));
    let mut bits = Bits::new(data);
    loop {
        let last = bits.bits(1)? == 1;
        match bits.bits(2)? {
            0 => {
                bits.align();
                let p = bits.byte_pos();
                let header = data.get(p..p + 4).ok_or(InflateError::Truncated)?;
                let len = u16::from_le_bytes([header[0], header[1]]) as usize;
                let nlen = u16::from_le_bytes([header[2], header[3]]) as usize;
                if len != !nlen & 0xffff {
                    return Err(InflateError::Corrupt);
                }
                let body = data
                    .get(p + 4..p + 4 + len)
                    .ok_or(InflateError::Truncated)?;
                if out.len() + len > limit {
                    return Err(InflateError::TooLarge);
                }
                out.extend_from_slice(body);
                bits = Bits::new(data);
                bits.pos = p + 4 + len;
            }
            kind @ (1 | 2) => {
                let (lit, dist) = if kind == 1 {
                    fixed_tables()
                } else {
                    dynamic_tables(&mut bits)?
                };
                loop {
                    let sym = lit.decode(&mut bits)? as usize;
                    if sym < 256 {
                        if out.len() >= limit {
                            return Err(InflateError::TooLarge);
                        }
                        out.push(sym as u8);
                        continue;
                    }
                    if sym == 256 {
                        break;
                    }
                    let i = sym - 257;
                    if i >= 29 {
                        return Err(InflateError::Corrupt);
                    }
                    let len = LENGTH_BASE[i] as usize + bits.bits(LENGTH_EXTRA[i] as u32)? as usize;
                    let d = dist.decode(&mut bits)? as usize;
                    if d >= 30 {
                        return Err(InflateError::Corrupt);
                    }
                    let distance =
                        DIST_BASE[d] as usize + bits.bits(DIST_EXTRA[d] as u32)? as usize;
                    if distance > out.len() {
                        return Err(InflateError::Corrupt);
                    }
                    if out.len() + len > limit {
                        return Err(InflateError::TooLarge);
                    }
                    // A match longer than its distance repeats itself:
                    // each pass doubles what there is to copy.
                    let start = out.len() - distance;
                    let mut left = len;
                    while left > 0 {
                        let run = left.min(out.len() - start);
                        out.extend_from_within(start..start + run);
                        left -= run;
                    }
                }
            }
            _ => return Err(InflateError::Corrupt),
        }
        if last {
            bits.align();
            return Ok((out, bits.byte_pos()));
        }
    }
}

pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

/// `CRC[k][b]`: the CRC of byte `b` followed by `k` zero bytes.
const fn crc_tables() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut k = 0;
        while k < 8 {
            crc = if crc & 1 != 0 {
                0xedb8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
            k += 1;
        }
        t[0][i] = crc;
        i += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut i = 0;
        while i < 256 {
            let prev = t[k - 1][i];
            t[k][i] = (prev >> 8) ^ t[0][(prev & 255) as usize];
            i += 1;
        }
        k += 1;
    }
    t
}

static CRC: [[u32; 256]; 8] = crc_tables();

/// Eight bytes per step ("slicing by 8").
pub fn crc32(data: &[u8]) -> u32 {
    let at = |k: usize, b: u64| CRC[k][(b & 255) as usize];
    let mut crc = 0xffff_ffffu32;
    let (words, tail) = data.as_chunks::<8>();
    for word in words {
        let v = u64::from_le_bytes(*word) ^ u64::from(crc);
        crc = (0..8).fold(0, |c, k| c ^ at(7 - k, v >> (8 * k)));
    }
    for &b in tail {
        crc = (crc >> 8) ^ at(0, u64::from(crc) ^ u64::from(b));
    }
    !crc
}

/// Decompresses a zlib stream (PNG `IDAT`, HTTP `deflate`).
pub fn inflate_zlib(data: &[u8], limit: usize) -> Result<Vec<u8>, InflateError> {
    let header = data.get(..2).ok_or(InflateError::Truncated)?;
    let (cmf, flg) = (header[0], header[1]);
    if cmf & 0x0f != 8 || (u16::from(cmf) << 8 | u16::from(flg)) % 31 != 0 || flg & 0x20 != 0 {
        return Err(InflateError::Corrupt);
    }
    let (out, used) = inflate_raw(&data[2..], limit)?;
    if let Some(sum) = data.get(2 + used..2 + used + 4)
        && u32::from_be_bytes([sum[0], sum[1], sum[2], sum[3]]) != adler32(&out)
    {
        return Err(InflateError::Checksum);
    }
    Ok(out)
}

/// Decompresses a gzip member (HTTP `Content-Encoding: gzip`).
pub fn inflate_gzip(data: &[u8], limit: usize) -> Result<Vec<u8>, InflateError> {
    let h = data.get(..10).ok_or(InflateError::Truncated)?;
    if h[0] != 0x1f || h[1] != 0x8b || h[2] != 8 {
        return Err(InflateError::Corrupt);
    }
    let flags = h[3];
    let mut p = 10;
    if flags & 4 != 0 {
        let x = data.get(p..p + 2).ok_or(InflateError::Truncated)?;
        p += 2 + u16::from_le_bytes([x[0], x[1]]) as usize;
    }
    for flag in [8u8, 16] {
        if flags & flag != 0 {
            let end = data
                .get(p..)
                .and_then(|d| d.iter().position(|&b| b == 0))
                .ok_or(InflateError::Truncated)?;
            p += end + 1;
        }
    }
    if flags & 2 != 0 {
        p += 2;
    }
    let body = data.get(p..).ok_or(InflateError::Truncated)?;
    let (out, used) = inflate_raw(body, limit)?;
    if let Some(t) = body.get(used..used + 8) {
        let crc = u32::from_le_bytes([t[0], t[1], t[2], t[3]]);
        let size = u32::from_le_bytes([t[4], t[5], t[6], t[7]]);
        if crc != crc32(&out) || size != out.len() as u32 {
            return Err(InflateError::Checksum);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Inputs written by `fixtures/make.py` (Python zlib/gzip).
    const HELLO_ZLIB: &[u8] = include_bytes!("../fixtures/hello.zlib");
    const TEXT: &[u8] = include_bytes!("../fixtures/text.txt");
    const TEXT_ZLIB: &[u8] = include_bytes!("../fixtures/text.zlib");
    const TEXT_GZ: &[u8] = include_bytes!("../fixtures/text.gz");

    #[test]
    fn checksums() {
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn stored_blocks() {
        // One final stored block with "abc".
        let raw = [0x01, 3, 0, 0xfc, 0xff, b'a', b'b', b'c'];
        assert_eq!(inflate_raw(&raw, 100).unwrap(), (b"abc".to_vec(), 8));
    }

    #[test]
    fn fixed_huffman_with_back_references() {
        let out = inflate_zlib(HELLO_ZLIB, 100).unwrap();
        assert_eq!(out, b"Hello IRON! Hello IRON!");
        assert_eq!(inflate_zlib(HELLO_ZLIB, 10), Err(InflateError::TooLarge));
        assert_eq!(
            inflate_zlib(&HELLO_ZLIB[..8], 100),
            Err(InflateError::Truncated)
        );
    }

    #[test]
    fn dynamic_huffman_zlib_and_gzip() {
        assert_eq!(inflate_zlib(TEXT_ZLIB, 1 << 20).unwrap(), TEXT);
        assert_eq!(inflate_gzip(TEXT_GZ, 1 << 20).unwrap(), TEXT);
        let mut bad = TEXT_GZ.to_vec();
        let n = bad.len();
        bad[n - 6] ^= 1; // CRC
        assert_eq!(inflate_gzip(&bad, 1 << 20), Err(InflateError::Checksum));
    }

    #[test]
    fn every_cut_of_a_stream_is_an_error() {
        // Up to the four checksum bytes, which `inflate_zlib` may lack.
        for n in 0..TEXT_ZLIB.len() - 4 {
            assert!(
                inflate_zlib(&TEXT_ZLIB[..n], 1 << 20).is_err(),
                "cut at {n}"
            );
        }
    }

    /// The sliced CRC against the bit-by-bit one, at every tail length.
    #[test]
    fn crc_matches_bit_by_bit() {
        let slow = |data: &[u8]| {
            !data.iter().fold(!0u32, |crc, &b| {
                (0..8).fold(crc ^ u32::from(b), |c, _| {
                    (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1))
                })
            })
        };
        for n in 0..40 {
            assert_eq!(crc32(&TEXT[..n]), slow(&TEXT[..n]));
        }
    }

    #[test]
    fn corrupt_input_is_an_error_not_a_panic() {
        let mut seed = 0x1234_5678u32;
        for _ in 0..2000 {
            let mut data = alloc::vec![0u8; 64];
            for b in &mut data {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                *b = (seed >> 16) as u8;
            }
            let _ = inflate_raw(&data, 1 << 16);
            data[0] = 0x78;
            data[1] = 0x9c;
            let _ = inflate_zlib(&data, 1 << 16);
        }
    }
}
