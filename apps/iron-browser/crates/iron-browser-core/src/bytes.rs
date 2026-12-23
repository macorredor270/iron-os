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
    let out = match algorithm.as_str() {
        "SHA-1" if operation == "digest" => Some(iron_net::websocket::sha1(&a).to_vec()),
        "SHA-256" => hashed::<Sha256>(&operation, &a, &b, &c, n),
        "SHA-384" => hashed::<Sha384>(&operation, &a, &b, &c, n),
        "SHA-512" => hashed::<Sha512>(&operation, &a, &b, &c, n),
        "AES-GCM" => gcm(&operation, &a, &b, &c, engine, args),
        "AES-CTR" => ctr(&a, &b, &c, n),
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
}
