//! AES-128/256 (FIPS 197) and the GCM AEAD (NIST SP 800-38D).
//!
//! x86 and AArch64 CPUs with AES and carry-less multiply instructions use them
//! (see `hw.rs`). The others take the portable path: the S-box is computed at
//! compile time from the field inverse and looked up by secret bytes, so that
//! path can leak through the cache; its GHASH is bit-serial and table-free.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, Ordering};

#[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
mod hw;

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
mod hw {
    pub fn available() -> bool {
        false
    }
    pub unsafe fn sub_word(_: [u8; 4]) -> [u8; 4] {
        unreachable!()
    }
    pub unsafe fn encrypt(_: &[[u8; 16]], _: &mut [[u8; 16]]) {
        unreachable!()
    }
    pub unsafe fn ghash(_: u128, _: &[u8], _: &[u8]) -> u128 {
        unreachable!()
    }
}

/// Whether this CPU has the instructions, asked once.
fn hardware() -> bool {
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        0 => {
            let found = hw::available();
            STATE.store(1 + u8::from(found), Ordering::Relaxed);
            found
        }
        state => state == 2,
    }
}

const fn xtime(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1b)
}

const fn gmul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

const fn make_sbox() -> [u8; 256] {
    let mut sbox = [0u8; 256];
    let mut x = 0usize;
    while x < 256 {
        // Inverse by exponentiation: x^254.
        let mut inv = 1u8;
        let mut i = 0;
        while i < 254 {
            inv = gmul(inv, x as u8);
            i += 1;
        }
        if x == 0 {
            inv = 0;
        }
        let mut s = inv;
        let mut r = inv;
        let mut k = 0;
        while k < 4 {
            r = r.rotate_left(1);
            s ^= r;
            k += 1;
        }
        sbox[x] = s ^ 0x63;
        x += 1;
    }
    sbox
}

static SBOX: [u8; 256] = make_sbox();

static INVERSE: [u8; 256] = {
    let sbox = make_sbox();
    let mut inverse = [0u8; 256];
    let mut x = 0;
    while x < 256 {
        inverse[sbox[x] as usize] = x as u8;
        x += 1;
    }
    inverse
};

#[derive(Clone)]
pub struct Aes {
    round_keys: Vec<[u8; 16]>,
    /// Set only when [`hardware`] is true: the `unsafe` calls rely on it.
    hw: bool,
}

impl Aes {
    /// Key of 16 or 32 bytes.
    pub fn new(key: &[u8]) -> Self {
        Self::with(key, hardware())
    }

    fn with(key: &[u8], hw: bool) -> Self {
        let sub_word = |t: [u8; 4]| {
            if hw {
                // SAFETY: `hw` says the CPU has the instructions.
                unsafe { hw::sub_word(t) }
            } else {
                t.map(|b| SBOX[b as usize])
            }
        };
        let nk = key.len() / 4;
        let rounds = nk + 6;
        let mut w: Vec<[u8; 4]> = key
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect();
        let mut rcon = 1u8;
        for i in nk..4 * (rounds + 1) {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = sub_word([t[1], t[2], t[3], t[0]]);
                t[0] ^= rcon;
                rcon = xtime(rcon);
            } else if nk > 6 && i % nk == 4 {
                t = sub_word(t);
            }
            let prev = w[i - nk];
            w.push([
                prev[0] ^ t[0],
                prev[1] ^ t[1],
                prev[2] ^ t[2],
                prev[3] ^ t[3],
            ]);
        }
        let round_keys = w
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                let mut k = [0u8; 16];
                for (j, word) in c.iter().enumerate() {
                    k[j * 4..j * 4 + 4].copy_from_slice(word);
                }
                k
            })
            .collect();
        Self { round_keys, hw }
    }

    pub fn encrypt_block(&self, block: &mut [u8; 16]) {
        self.encrypt_blocks(core::array::from_mut(block));
    }

    /// The way back of [`Self::encrypt_block`]. Only CBC needs it, so it has
    /// no version with instructions of its own.
    pub fn decrypt_block(&self, block: &mut [u8; 16]) {
        for (round, key) in self.round_keys.iter().enumerate().rev() {
            for (a, b) in block.iter_mut().zip(key) {
                *a ^= b;
            }
            if round == 0 {
                break;
            }
            if round != self.round_keys.len() - 1 {
                for c in 0..4 {
                    let col: [u8; 4] = core::array::from_fn(|r| block[c * 4 + r]);
                    for r in 0..4 {
                        block[c * 4 + r] = gmul(col[r], 14)
                            ^ gmul(col[(r + 1) % 4], 11)
                            ^ gmul(col[(r + 2) % 4], 13)
                            ^ gmul(col[(r + 3) % 4], 9);
                    }
                }
            }
            let s = *block;
            for c in 0..4 {
                for r in 0..4 {
                    block[((c + r) % 4) * 4 + r] = INVERSE[usize::from(s[c * 4 + r])];
                }
            }
        }
    }

    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        if self.hw {
            // SAFETY: `hw` says the CPU has the instructions.
            unsafe { hw::encrypt(&self.round_keys, blocks) }
        } else {
            for block in blocks {
                self.encrypt_portable(block);
            }
        }
    }

    fn encrypt_portable(&self, block: &mut [u8; 16]) {
        let rounds = self.round_keys.len() - 1;
        let add = |s: &mut [u8; 16], k: &[u8; 16]| {
            for (a, b) in s.iter_mut().zip(k) {
                *a ^= b;
            }
        };
        add(block, &self.round_keys[0]);
        for round in 1..=rounds {
            for b in block.iter_mut() {
                *b = SBOX[*b as usize];
            }
            // ShiftRows (column-major state).
            let s = *block;
            for c in 0..4 {
                for r in 0..4 {
                    block[c * 4 + r] = s[((c + r) % 4) * 4 + r];
                }
            }
            if round != rounds {
                for c in 0..4 {
                    let col = [
                        block[c * 4],
                        block[c * 4 + 1],
                        block[c * 4 + 2],
                        block[c * 4 + 3],
                    ];
                    let all = col[0] ^ col[1] ^ col[2] ^ col[3];
                    for r in 0..4 {
                        block[c * 4 + r] = col[r] ^ all ^ xtime(col[r] ^ col[(r + 1) % 4]);
                    }
                }
            }
            add(block, &self.round_keys[round]);
        }
    }
}

fn ghash_mul(x: u128, h: u128) -> u128 {
    let mut z = 0u128;
    let mut v = h;
    for i in 0..128 {
        let bit = (x >> (127 - i)) & 1;
        z ^= v & 0u128.wrapping_sub(bit);
        let lsb = v & 1;
        v >>= 1;
        v ^= 0xe1u128 << 120 & 0u128.wrapping_sub(lsb);
    }
    z
}

fn ghash(h: u128, aad: &[u8], ct: &[u8]) -> u128 {
    let mut y = 0u128;
    for data in [aad, ct] {
        for chunk in data.chunks(16) {
            let mut b = [0u8; 16];
            b[..chunk.len()].copy_from_slice(chunk);
            y = ghash_mul(y ^ u128::from_be_bytes(b), h);
        }
    }
    let lens = ((aad.len() as u128 * 8) << 64) | (ct.len() as u128 * 8);
    ghash_mul(y ^ lens, h)
}

/// The 256-bit carry-less product of two 128-bit values, as (high, low).
#[inline(always)]
fn clmul128(a: u128, b: u128, mul: &impl Fn(u64, u64) -> u128) -> (u128, u128) {
    let (a1, a0) = ((a >> 64) as u64, a as u64);
    let (b1, b0) = ((b >> 64) as u64, b as u64);
    let (hi, lo) = (mul(a1, b1), mul(a0, b0));
    let mid = mul(a0 ^ a1, b0 ^ b1) ^ hi ^ lo;
    (hi ^ (mid >> 64), lo ^ (mid << 64))
}

/// Reduces a product modulo the GCM polynomial, in its reflected bit order
/// (Gueron and Kounavis, "Carry-Less Multiplication and the GCM Mode").
#[inline(always)]
fn reduce((hi, lo): (u128, u128)) -> u128 {
    let (hi, lo) = ((hi << 1) | (lo >> 127), lo << 1);
    let d = lo ^ (lo << 127) ^ (lo << 126) ^ (lo << 121);
    hi ^ d ^ (d >> 1) ^ (d >> 2) ^ (d >> 7)
}

/// GHASH over a carry-less multiplier: four blocks share one reduction.
#[inline(always)]
fn ghash_clmul(h: u128, aad: &[u8], ct: &[u8], mul: impl Fn(u64, u64) -> u128) -> u128 {
    let times = |a, b| reduce(clmul128(a, b, &mul));
    let h2 = times(h, h);
    let h3 = times(h2, h);
    let h4 = times(h3, h);
    let mut y = 0u128;
    for data in [aad, ct] {
        let (blocks, tail) = data.as_chunks::<16>();
        let (fours, ones) = blocks.as_chunks::<4>();
        for four in fours {
            let [a, b, c, d] = four.map(u128::from_be_bytes);
            let mut sum = clmul128(y ^ a, h4, &mul);
            for (x, power) in [(b, h3), (c, h2), (d, h)] {
                let product = clmul128(x, power, &mul);
                sum = (sum.0 ^ product.0, sum.1 ^ product.1);
            }
            y = reduce(sum);
        }
        for &block in ones {
            y = times(y ^ u128::from_be_bytes(block), h);
        }
        if !tail.is_empty() {
            let mut block = [0u8; 16];
            block[..tail.len()].copy_from_slice(tail);
            y = times(y ^ u128::from_be_bytes(block), h);
        }
    }
    let lens = ((aad.len() as u128 * 8) << 64) | (ct.len() as u128 * 8);
    times(y ^ lens, h)
}

pub struct AesGcm {
    aes: Aes,
    h: u128,
}

impl AesGcm {
    pub fn new(key: &[u8]) -> Self {
        Self::with(Aes::new(key))
    }

    fn with(aes: Aes) -> Self {
        let mut h = [0u8; 16];
        aes.encrypt_block(&mut h);
        Self {
            aes,
            h: u128::from_be_bytes(h),
        }
    }

    fn ctr(&self, nonce: &[u8; 12], data: &mut [u8]) {
        let mut blocks = [[0u8; 16]; 8];
        let mut counter = 2u32;
        for part in data.chunks_mut(8 * 16) {
            let used = &mut blocks[..part.len().div_ceil(16)];
            for block in used.iter_mut() {
                block[..12].copy_from_slice(nonce);
                block[12..].copy_from_slice(&counter.to_be_bytes());
                counter = counter.wrapping_add(1);
            }
            self.aes.encrypt_blocks(used);
            for (b, k) in part.iter_mut().zip(used.as_flattened()) {
                *b ^= k;
            }
        }
    }

    fn tag(&self, nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;
        self.aes.encrypt_block(&mut j0);
        let hash = if self.aes.hw {
            // SAFETY: `hw` says the CPU has the instructions.
            unsafe { hw::ghash(self.h, aad, ct) }
        } else {
            ghash(self.h, aad, ct)
        };
        (hash ^ u128::from_be_bytes(j0)).to_be_bytes()
    }

    pub fn seal(&self, nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let mut out = plaintext.to_vec();
        self.ctr(nonce, &mut out);
        let tag = self.tag(nonce, aad, &out);
        out.extend_from_slice(&tag);
        out
    }

    pub fn open(&self, nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        if sealed.len() < 16 {
            return None;
        }
        let (ct, tag) = sealed.split_at(sealed.len() - 16);
        if !crate::ct_eq(&self.tag(nonce, aad, ct), tag) {
            return None;
        }
        let mut out = ct.to_vec();
        self.ctr(nonce, &mut out);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hex, unhex};

    /// The portable path, and the CPU's where it has one.
    fn paths() -> Vec<bool> {
        if hardware() {
            std::vec![false, true]
        } else {
            std::vec![false]
        }
    }

    #[test]
    fn fips197_blocks() {
        for hw in paths() {
            assert_eq!(SBOX[0x00], 0x63);
            assert_eq!(SBOX[0x53], 0xed);
            let mut b: [u8; 16] = unhex("00112233445566778899aabbccddeeff")
                .try_into()
                .unwrap();
            Aes::with(&unhex("000102030405060708090a0b0c0d0e0f"), hw).encrypt_block(&mut b);
            assert_eq!(hex(&b), "69c4e0d86a7b0430d8cdb78070b4c55a");
            let mut b: [u8; 16] = unhex("00112233445566778899aabbccddeeff")
                .try_into()
                .unwrap();
            Aes::with(
                &unhex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"),
                hw,
            )
            .encrypt_block(&mut b);
            assert_eq!(hex(&b), "8ea2b7ca516745bfeafc49904b496089");
        }
    }

    #[test]
    fn gcm_test_case_4() {
        for hw in paths() {
            let gcm = AesGcm::with(Aes::with(&unhex("feffe9928665731c6d6a8f9467308308"), hw));
            let nonce: [u8; 12] = unhex("cafebabefacedbaddecaf888").try_into().unwrap();
            let pt = unhex(
                "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
            );
            let aad = unhex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
            let sealed = gcm.seal(&nonce, &aad, &pt);
            assert_eq!(
                hex(&sealed),
                "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e0915bc94fbc3221a5db94fae95ae7121a47"
            );
            assert_eq!(gcm.open(&nonce, &aad, &sealed).unwrap(), pt);
        }
    }

    /// Lengths around the four- and eight-block steps, both key sizes.
    #[test]
    fn paths_agree() {
        let data: Vec<u8> = (0..700u32).map(|i| (i * 31 + i / 7) as u8).collect();
        let nonce = [9u8; 12];
        for key in [&data[..16], &data[16..48]] {
            for len in [0, 1, 15, 16, 17, 63, 64, 65, 127, 128, 129, 255, 600] {
                let sealed: Vec<_> = paths()
                    .iter()
                    .map(|&hw| {
                        let gcm = AesGcm::with(Aes::with(key, hw));
                        let sealed = gcm.seal(&nonce, &data[..len % 40], &data[..len]);
                        let opened = gcm.open(&nonce, &data[..len % 40], &sealed);
                        assert_eq!(opened.as_deref(), Some(&data[..len]));
                        sealed
                    })
                    .collect();
                assert!(sealed.windows(2).all(|w| w[0] == w[1]), "length {len}");
            }
        }
    }

    /// The shared reduction against the bit-serial product, on any CPU.
    #[test]
    fn reduction_matches_bit_serial() {
        let mul = |a: u64, b: u64| {
            (0..64)
                .filter(|i| b >> i & 1 == 1)
                .fold(0u128, |z, i| z ^ (u128::from(a) << i))
        };
        let mut x = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210u128;
        for _ in 0..200 {
            let y = x.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835) ^ (x >> 61);
            assert_eq!(reduce(clmul128(x, y, &mul)), ghash_mul(x, y));
            x = y;
        }
    }
}
