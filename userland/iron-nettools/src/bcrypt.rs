//! `bcrypt_pbkdf` (OpenBSD), which protects OpenSSH keys, plus SHA-1 for
//! hashed `known_hosts`. Blowfish's tables are the hexadecimal digits of pi,
//! computed here instead of copied.

use alloc::vec;
use alloc::vec::Vec;
use iron_net::sha2::{Hash, Sha512};

const WORDS: usize = 18 + 4 * 256;

/// `acc += sign * mult * atan(1/x)` in fixed point; word 0 is the integer part.
fn atan(acc: &mut [u32], mult: u32, x: u32, negate: bool) {
    fn divide(from: &[u32], to: &mut [u32], by: u32, start: usize) {
        let mut rest = 0u64;
        for i in start..from.len() {
            let value = (rest << 32) | from[i] as u64;
            to[i] = (value / by as u64) as u32;
            rest = value % by as u64;
        }
    }
    let n = acc.len();
    let mut power = vec![0u32; n];
    power[0] = mult;
    let copy = power.clone();
    divide(&copy, &mut power, x, 0);
    let mut term = vec![0u32; n];
    let mut start = 0;
    for k in 0u32.. {
        while start < n && power[start] == 0 {
            start += 1;
        }
        if start == n {
            return;
        }
        divide(&power, &mut term, 2 * k + 1, start);
        let subtract = negate ^ (k & 1 == 1);
        let mut carry = 0u64;
        for i in (0..n).rev() {
            let t = if i >= start { term[i] as u64 } else { 0 };
            if i < start && carry == 0 {
                break;
            }
            if subtract {
                let (v, under) = (acc[i] as u64).overflowing_sub(t + carry);
                acc[i] = v as u32;
                carry = under as u64;
            } else {
                let v = acc[i] as u64 + t + carry;
                acc[i] = v as u32;
                carry = v >> 32;
            }
        }
        // In place: each word is read before it is written.
        let mut rest = 0u64;
        for word in &mut power[start..] {
            let value = (rest << 32) | *word as u64;
            *word = (value / (x * x) as u64) as u32;
            rest = value % (x * x) as u64;
        }
    }
}

/// The first `WORDS` words of the fraction of pi.
fn pi_words() -> Vec<u32> {
    let mut acc = vec![0u32; WORDS + 4];
    atan(&mut acc, 16, 5, false);
    atan(&mut acc, 4, 239, true);
    acc[1..=WORDS].to_vec()
}

#[derive(Clone)]
struct Blowfish(Vec<u32>);

/// Big-endian words of `data`, read cyclically.
fn word(data: &[u8], at: &mut usize) -> u32 {
    let mut w = 0;
    for _ in 0..4 {
        w = (w << 8) | data[*at % data.len()] as u32;
        *at += 1;
    }
    w
}

impl Blowfish {
    fn encipher(&self, mut l: u32, mut r: u32) -> (u32, u32) {
        let s = &self.0[18..];
        for p in &self.0[..16] {
            l ^= p;
            let f = s[(l >> 24) as usize].wrapping_add(s[256 + (l >> 16 & 255) as usize])
                ^ s[512 + (l >> 8 & 255) as usize];
            r ^= f.wrapping_add(s[768 + (l & 255) as usize]);
            core::mem::swap(&mut l, &mut r);
        }
        (r ^ self.0[17], l ^ self.0[16])
    }

    /// The key schedule; an empty `data` is `expand0state`.
    fn expand(&mut self, data: &[u8], key: &[u8]) {
        let mut at = 0;
        for p in &mut self.0[..18] {
            *p ^= word(key, &mut at);
        }
        let (mut l, mut r, mut at) = (0, 0, 0);
        for i in (0..WORDS).step_by(2) {
            if !data.is_empty() {
                l ^= word(data, &mut at);
                r ^= word(data, &mut at);
            }
            (l, r) = self.encipher(l, r);
            self.0[i] = l;
            self.0[i + 1] = r;
        }
    }
}

fn bcrypt_hash(initial: &Blowfish, pass: &[u8], salt: &[u8]) -> [u8; 32] {
    let mut state = initial.clone();
    state.expand(salt, pass);
    for _ in 0..64 {
        state.expand(&[], salt);
        state.expand(&[], pass);
    }
    let text = b"OxychromaticBlowfishSwatDynamite";
    let mut at = 0;
    let mut data = [0u32; 8];
    for w in &mut data {
        *w = word(text, &mut at);
    }
    for _ in 0..64 {
        for pair in data.chunks_mut(2) {
            (pair[0], pair[1]) = state.encipher(pair[0], pair[1]);
        }
    }
    let mut out = [0u8; 32];
    for (chunk, w) in out.chunks_mut(4).zip(data) {
        chunk.copy_from_slice(&w.to_le_bytes());
    }
    state.0.fill(0);
    core::hint::black_box(&state.0);
    out
}

pub fn pbkdf(password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) {
    let initial = Blowfish(pi_words());
    let pass = Sha512::digest(password);
    let stride = out.len().div_ceil(32);
    let amount = out.len().div_ceil(stride.max(1));
    let mut left = out.len();
    let mut count = 1u32;
    while left > 0 {
        let mut counted = salt.to_vec();
        counted.extend_from_slice(&count.to_be_bytes());
        let mut block = bcrypt_hash(&initial, &pass, &Sha512::digest(&counted));
        let mut sum = block;
        for _ in 1..rounds {
            block = bcrypt_hash(&initial, &pass, &Sha512::digest(&block));
            for (a, b) in sum.iter_mut().zip(block) {
                *a ^= b;
            }
        }
        let mut done = 0;
        for (i, byte) in sum.iter().enumerate().take(amount.min(left)) {
            let at = i * stride + (count as usize - 1);
            if at >= out.len() {
                break;
            }
            out[at] = *byte;
            done += 1;
        }
        left -= done;
        count += 1;
    }
}

#[derive(Clone)]
pub struct Sha1 {
    state: [u32; 5],
    block: [u8; 64],
    length: u64,
}

impl Sha1 {
    fn compress(&mut self) {
        let mut w = [0u32; 80];
        for i in 0..80 {
            w[i] = if i < 16 {
                let b = &self.block[4 * i..];
                u32::from_be_bytes([b[0], b[1], b[2], b[3]])
            } else {
                (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1)
            };
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (i, x) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => ((b & c) | (!b & d), 0x5a82_7999),
                1 => (b ^ c ^ d, 0x6ed9_eba1),
                2 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*x);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (s, v) in self.state.iter_mut().zip([a, b, c, d, e]) {
            *s = s.wrapping_add(v);
        }
    }
}

impl Hash for Sha1 {
    const OUTPUT: usize = 20;
    const BLOCK: usize = 64;
    fn new() -> Self {
        Sha1 {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0],
            block: [0; 64],
            length: 0,
        }
    }
    fn update(&mut self, data: &[u8]) {
        for b in data {
            self.block[(self.length % 64) as usize] = *b;
            self.length += 1;
            if self.length.is_multiple_of(64) {
                self.compress();
            }
        }
    }
    fn finish_into(mut self, out: &mut [u8]) {
        let bits = self.length * 8;
        self.update(&[0x80]);
        while self.length % 64 != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        for (chunk, w) in out.chunks_mut(4).zip(self.state) {
            chunk.copy_from_slice(&w.to_be_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iron_net::hex;

    #[test]
    fn tables_and_sha1() {
        let pi = pi_words();
        // The start of P, the start of S0 and the end of S3 of Blowfish.
        assert_eq!(pi[..3], [0x243f6a88, 0x85a308d3, 0x13198a2e]);
        assert_eq!((pi[18], pi[WORDS - 1]), (0xd1310ba6, 0x3ac372e6));
        assert_eq!(
            hex(&Sha1::digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }
}
