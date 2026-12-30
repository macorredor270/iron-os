//! The byte work of `web_more.js` done in Rust: the hashes and ciphers of
//! `iron-net` behind `crypto.subtle`, and unpacking for `DecompressionStream`.
//! Bytes cross as strings of one character per byte.

use crate::page_dom::text_arg;
use crate::scripts::latin1_bytes;
use alloc::string::String;
use alloc::vec::Vec;
use iron_js::{Engine, JsError, Value};
use iron_net::aes::{Aes, AesGcm};
use iron_net::hmac::{Hmac, hkdf_expand, hkdf_extract};
use iron_net::sha2::{Hash, Sha256, Sha384, Sha512};

/// What one derivation may ask of the machine.
const MAX_ROUNDS: usize = 5_000_000;
const MAX_INFLATED: usize = 32 << 20;

/// `bytes(operation, algorithm, a, b, c, n)`: the resulting bytes, or null
/// when the operation does not exist, its input is wrong or a tag does not match.
pub(crate) fn bytes(engine: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    let operation = text_arg(engine, args, 0);
    let algorithm = text_arg(engine, args, 1);
    let [a, b, c] = [2, 3, 4].map(|at| latin1_bytes(&text_arg(engine, args, at)));
    let n = match args.get(5) {
        Some(Value::Number(n)) => *n as usize,
        _ => 0,
    };
    if operation == "deflate" {
        return Ok(Value::str(
            &compress(&algorithm, &a)
                .into_iter()
                .map(char::from)
                .collect::<String>(),
        ));
    }
    let out = match algorithm.as_str() {
        "SHA-1" if operation == "digest" => Some(iron_net::websocket::sha1(&a).to_vec()),
        "SHA-256" => hashed::<Sha256>(&operation, &a, &b, &c, n),
        "SHA-384" => hashed::<Sha384>(&operation, &a, &b, &c, n),
        "SHA-512" => hashed::<Sha512>(&operation, &a, &b, &c, n),
        "AES-GCM" => gcm(&operation, &a, &b, &c, engine, args),
        "AES-CTR" => ctr(&a, &b, &c, n),
        "AES-CBC" => cbc(operation == "open", &a, &b, &c),
        "gzip" => iron_image::inflate::inflate_gzip(&a, MAX_INFLATED).ok(),
        "deflate" => iron_image::inflate::inflate_zlib(&a, MAX_INFLATED).ok(),
        "deflate-raw" => iron_image::inflate::inflate_raw(&a, MAX_INFLATED)
            .ok()
            .map(|(data, _)| data),
        _ => None,
    };
    Ok(out.map_or(Value::Null, |out| {
        Value::str(&out.into_iter().map(char::from).collect::<String>())
    }))
}

/// RFC 1951 to 1952: one block with the fixed code, matches found through the
/// last place each three bytes were seen.
fn compress(format: &str, data: &[u8]) -> Vec<u8> {
    struct Bits(Vec<u8>, u32, u32);
    impl Bits {
        /// Lowest bit first.
        fn put(&mut self, value: u32, count: u32) {
            self.1 |= value << self.2;
            self.2 += count;
            while self.2 >= 8 {
                self.0.push(self.1 as u8);
                self.1 >>= 8;
                self.2 -= 8;
            }
        }
        /// Huffman codes go highest bit first.
        fn code(&mut self, code: u32, count: u32) {
            self.put(code.reverse_bits() >> (32 - count), count);
        }
        /// A literal, the end or a length, in the fixed code.
        fn symbol(&mut self, s: u32) {
            match s {
                0..=143 => self.code(0x30 + s, 8),
                144..=255 => self.code(0x190 + s - 144, 9),
                256..=279 => self.code(s - 256, 7),
                _ => self.code(0xc0 + s - 280, 8),
            }
        }
        /// A length or distance: its group, then the rest of the bits.
        fn group(value: u32, per: u32) -> (u32, u32, u32) {
            if value < per * 2 {
                return (value, 0, 0);
            }
            let extra = value.ilog2() - per.ilog2();
            let group = per * extra + (value >> extra);
            (group, value & ((1 << extra) - 1), extra)
        }
    }
    let mut out = Bits(Vec::new(), 0, 0);
    match format {
        "gzip" => out.0.extend([31, 139, 8, 0, 0, 0, 0, 0, 0, 255]),
        "deflate" => out.0.extend([0x78, 0x9c]),
        _ => {}
    }
    // The last block, fixed code.
    out.put(3, 3);
    let mut seen = alloc::vec![usize::MAX; 1 << 15];
    let mut at = 0;
    while at < data.len() {
        let mut length = 0;
        let mut distance = 0;
        if at + 3 <= data.len() {
            let key = u32::from_le_bytes([data[at], data[at + 1], data[at + 2], 0]);
            let slot = (key.wrapping_mul(2_654_435_761) >> 17) as usize;
            let last = core::mem::replace(&mut seen[slot], at);
            if last < at && at - last <= 32768 {
                let most = (data.len() - at).min(258);
                length = (0..most)
                    .take_while(|&i| data[last + i] == data[at + i])
                    .count();
                distance = at - last;
            }
        }
        if length < 3 {
            out.symbol(u32::from(data[at]));
            at += 1;
            continue;
        }
        if length == 258 {
            out.symbol(285);
        } else {
            let (group, rest, extra) = Bits::group(length as u32 - 3, 4);
            out.symbol(257 + group);
            out.put(rest, extra);
        }
        let (group, rest, extra) = Bits::group(distance as u32 - 1, 2);
        out.code(group, 5);
        out.put(rest, extra);
        at += length;
    }
    out.symbol(256);
    out.put(0, 7);
    match format {
        "gzip" => {
            out.0.extend(iron_font::inflate::crc32(data).to_le_bytes());
            out.0.extend((data.len() as u32).to_le_bytes());
        }
        "deflate" => out
            .0
            .extend(iron_font::inflate::adler32(data).to_be_bytes()),
        _ => {}
    }
    out.0
}

fn hashed<H: Hash>(operation: &str, a: &[u8], b: &[u8], c: &[u8], n: usize) -> Option<Vec<u8>> {
    match operation {
        "digest" => Some(H::digest(a)),
        "hmac" => Some(Hmac::<H>::mac(a, b)),
        // Its counter is one byte.
        "hkdf" if n <= 255 * H::OUTPUT => Some(hkdf_expand::<H>(&hkdf_extract::<H>(b, a), c, n)),
        "pbkdf2" => pbkdf2::<H>(a, b, c, n),
        _ => None,
    }
}

/// RFC 8018, with the rounds as the text of `rounds`.
fn pbkdf2<H: Hash>(password: &[u8], salt: &[u8], rounds: &[u8], len: usize) -> Option<Vec<u8>> {
    let rounds: usize = core::str::from_utf8(rounds).ok()?.parse().ok()?;
    let blocks = len.div_ceil(H::OUTPUT);
    if rounds == 0 || rounds.checked_mul(blocks)? > MAX_ROUNDS {
        return None;
    }
    let keyed = Hmac::<H>::new(password);
    let mut out = Vec::with_capacity(blocks * H::OUTPUT);
    for block in 1..=blocks as u32 {
        let mut mac = keyed.clone();
        mac.update(salt);
        mac.update(&block.to_be_bytes());
        let mut last = mac.finish();
        let mut sum = last.clone();
        for _ in 1..rounds {
            let mut mac = keyed.clone();
            mac.update(&last);
            last = mac.finish();
            sum.iter_mut().zip(&last).for_each(|(s, l)| *s ^= l);
        }
        out.extend(sum);
    }
    out.truncate(len);
    Some(out)
}

fn gcm(
    operation: &str,
    key: &[u8],
    nonce: &[u8],
    data: &[u8],
    engine: &Engine,
    args: &[Value],
) -> Option<Vec<u8>> {
    if !matches!(key.len(), 16 | 32) {
        return None;
    }
    let nonce: &[u8; 12] = nonce.try_into().ok()?;
    let aad = latin1_bytes(&text_arg(engine, args, 5));
    let cipher = AesGcm::new(key);
    match operation {
        "seal" => Some(cipher.seal(nonce, &aad, data)),
        "open" => cipher.open(nonce, &aad, data),
        _ => None,
    }
}

/// `bits` of the counter block count; the rest is the nonce.
fn cbc(open: bool, key: &[u8], start: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if !matches!(key.len(), 16 | 32) || open && (data.is_empty() || data.len() % 16 != 0) {
        return None;
    }
    let cipher = Aes::new(key);
    let mut before: [u8; 16] = start.try_into().ok()?;
    let mut out = data.to_vec();
    if !open {
        let pad = 16 - data.len() % 16;
        out.resize(data.len() + pad, pad as u8);
    }
    for block in out.as_chunks_mut::<16>().0 {
        let given = *block;
        if open {
            cipher.decrypt_block(block);
        }
        block.iter_mut().zip(before).for_each(|(b, k)| *b ^= k);
        if !open {
            cipher.encrypt_block(block);
        }
        before = if open { given } else { *block };
    }
    if open {
        let pad = usize::from(*out.last()?);
        let start = out.len().checked_sub(pad)?;
        if !(1..=16).contains(&pad) || out[start..].iter().any(|&b| usize::from(b) != pad) {
            return None;
        }
        out.truncate(start);
    }
    Some(out)
}

fn ctr(key: &[u8], counter: &[u8], data: &[u8], bits: usize) -> Option<Vec<u8>> {
    if !matches!(key.len(), 16 | 32) || !(1..=128).contains(&bits) {
        return None;
    }
    let start = u128::from_be_bytes(counter.try_into().ok()?);
    let mask = u128::MAX >> (128 - bits);
    let cipher = Aes::new(key);
    let mut out = data.to_vec();
    for (i, chunk) in out.chunks_mut(16).enumerate() {
        let count = (start & mask).wrapping_add(i as u128) & mask;
        let mut block = (start & !mask | count).to_be_bytes();
        cipher.encrypt_block(&mut block);
        chunk.iter_mut().zip(block).for_each(|(b, k)| *b ^= k);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iron_image::inflate::{inflate_gzip, inflate_raw, inflate_zlib};
    use iron_net::{hex, unhex};

    #[test]
    fn pbkdf2_matches_rfc_7914() {
        let key = pbkdf2::<Sha256>(b"passwd", b"salt", b"1", 64).unwrap();
        assert!(hex(&key).starts_with("55ac046e56e3089fec1691c22544b605"));
        assert!(pbkdf2::<Sha256>(b"p", b"s", b"0", 32).is_none());
    }

    #[test]
    fn ctr_matches_nist_sp_800_38a() {
        let key = unhex("2b7e151628aed2a6abf7158809cf4f3c");
        let counter = unhex("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff");
        let out = ctr(
            &key,
            &counter,
            &unhex("6bc1bee22e409f96e93d7e117393172a"),
            128,
        )
        .unwrap();
        assert_eq!(hex(&out), "874d6191b620e3261bef6864990db6ce");
    }

    #[test]
    fn cbc_matches_nist_sp_800_38a_and_comes_back() {
        let key = unhex("2b7e151628aed2a6abf7158809cf4f3c");
        let start = unhex("000102030405060708090a0b0c0d0e0f");
        let data = unhex("6bc1bee22e409f96e93d7e117393172a");
        let out = cbc(false, &key, &start, &data).unwrap();
        assert_eq!(hex(&out[..16]), "7649abac8119b246cee98e9b12e9197d");
        assert_eq!(cbc(true, &key, &start, &out).unwrap(), data);
        assert!(cbc(true, &key, &start, &data).is_none());
        let key = [7; 32];
        for n in 0..40 {
            let data = alloc::vec![n as u8; n];
            let out = cbc(false, &key, &start, &data).unwrap();
            assert_eq!(cbc(true, &key, &start, &out).unwrap(), data);
        }
    }

    #[test]
    fn what_is_compressed_unpacks_to_itself() {
        let mut data: Vec<u8> = (0..70_000u32)
            .map(|i| (i.wrapping_mul(i) % 251) as u8)
            .collect();
        data.extend([7; 1000]);
        for input in [&data[..], b"", b"a", b"abcabcabcabc"] {
            assert_eq!(
                inflate_gzip(&compress("gzip", input), 1 << 20).unwrap(),
                input
            );
            assert_eq!(
                inflate_zlib(&compress("deflate", input), 1 << 20).unwrap(),
                input
            );
            let raw = inflate_raw(&compress("deflate-raw", input), 1 << 20).unwrap();
            assert_eq!(raw.0, input);
        }
        assert!(compress("gzip", &data).len() < data.len() / 2);
    }
}
