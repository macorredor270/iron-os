//! Small LZ77 for snapshot records of up to 64 KiB.
//!
//! Token `t < 0x80`: `t + 1` literal bytes follow. Otherwise a match of
//! `(t & 0x7f) + 4` bytes, followed by its distance (u16, little endian).

use alloc::vec;
use alloc::vec::Vec;

const MIN_MATCH: usize = 4;
const MAX_MATCH: usize = 0x7f + MIN_MATCH;

fn literals(out: &mut Vec<u8>, data: &[u8]) {
    for run in data.chunks(0x80) {
        out.push(run.len() as u8 - 1);
        out.extend_from_slice(run);
    }
}

pub fn compress(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 128 + 1);
    // Last position (+1) of each 4-byte hash.
    let mut seen = vec![0u32; 4096];
    let (mut at, mut start) = (0, 0);
    while at + MIN_MATCH <= data.len() {
        let word = u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let slot = &mut seen[(word.wrapping_mul(0x9e37_79b1) >> 20) as usize];
        let previous = core::mem::replace(slot, at as u32 + 1) as usize;
        let mut length = 0;
        if previous > 0 && at - (previous - 1) <= u16::MAX as usize {
            let from = previous - 1;
            while length < MAX_MATCH
                && at + length < data.len()
                && data[from + length] == data[at + length]
            {
                length += 1;
            }
        }
        if length < MIN_MATCH {
            at += 1;
            continue;
        }
        literals(&mut out, &data[start..at]);
        out.push(0x80 | (length - MIN_MATCH) as u8);
        out.extend_from_slice(&((at - (previous - 1)) as u16).to_le_bytes());
        at += length;
        start = at;
    }
    literals(&mut out, &data[start..]);
    out
}

/// Fills `out` exactly; false if `packed` is not valid for that length.
pub fn decompress(packed: &[u8], out: &mut [u8]) -> bool {
    let (mut from, mut to) = (0, 0);
    while from < packed.len() {
        let token = packed[from] as usize;
        from += 1;
        if token < 0x80 {
            let length = token + 1;
            if from + length > packed.len() || to + length > out.len() {
                return false;
            }
            out[to..to + length].copy_from_slice(&packed[from..from + length]);
            from += length;
            to += length;
        } else {
            let length = (token & 0x7f) + MIN_MATCH;
            if from + 2 > packed.len() {
                return false;
            }
            let distance = u16::from_le_bytes([packed[from], packed[from + 1]]) as usize;
            from += 2;
            if distance == 0 || distance > to || to + length > out.len() {
                return false;
            }
            // Byte by byte: a match may overlap its own output.
            for index in to..to + length {
                out[index] = out[index - distance];
            }
            to += length;
        }
    }
    to == out.len()
}

// Host check: rustc --edition 2024 --test guardian/src/lz.rs
#[cfg(test)]
extern crate alloc;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rejects_truncation() {
        let mut mixed = vec![7u8; 1000];
        mixed.extend((0..3000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8));
        mixed.extend_from_slice(b"abcabcabcabcabcabc");
        for data in [&b""[..], b"abc", &mixed, &[0; 65536]] {
            let packed = compress(data);
            let mut out = vec![0; data.len()];
            assert!(decompress(&packed, &mut out));
            assert_eq!(out, data);
            if !data.is_empty() {
                assert!(!decompress(&packed[..packed.len() - 1], &mut out));
            }
        }
    }
}
