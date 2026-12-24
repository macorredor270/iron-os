//! IRON Browser networking, written from scratch: hashes, HMAC/HKDF,
//! X25519, AES-GCM, ChaCha20-Poly1305 and (in later modules) TLS 1.3,
//! HTTP/1.1 and URLs. `no_std` + `alloc`: the same code serves the Linux
//! adapter and IRON OS; the transport (a TCP connection) is supplied by
//! each platform.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod aes;
pub mod bigint;
pub mod cache;
pub mod chacha;
pub mod der;
pub mod dns;
pub mod ec;
pub mod ecdh;
pub mod ed25519;
pub mod hmac;
pub mod http;
pub use iron_image::inflate;
pub mod rsa;
pub mod sha2;
pub mod tls;
pub mod url;
pub mod websocket;
pub mod x25519;
pub mod x509;

use alloc::string::String;
use alloc::vec::Vec;

/// Constant-time comparison of equal-length byte strings.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Lower-case hexadecimal.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 15) as usize] as char);
    }
    s
}

/// Parses hexadecimal (ignores whitespace); panics on bad input (tests only).
pub fn unhex(s: &str) -> Vec<u8> {
    let digits: Vec<u8> = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .map(|b| (b as char).to_digit(16).expect("hex digit") as u8)
        .collect();
    digits.chunks(2).map(|p| (p[0] << 4) | p[1]).collect()
}
