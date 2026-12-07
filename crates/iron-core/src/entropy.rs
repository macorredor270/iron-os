//! Kernel CSPRNG (H10): a ChaCha20 generator with fast key erasure, seeded
//! from a hardware/hypervisor entropy source (virtio-rng). Until a seed of
//! at least 32 bytes has been added, [`fill`] refuses to produce output, so
//! `getrandom` and `/dev/urandom` never hand out predictable bytes.

use crate::sync::SpinLock;

struct State {
    key: [u8; 32],
    counter: u64,
    seeded: usize,
}

static RNG: SpinLock<State> = SpinLock::new(State {
    key: [0; 32],
    counter: 0,
    seeded: 0,
});

fn quarter(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

/// One ChaCha20 block (RFC 8439) with a 64-bit counter and zero nonce.
fn block(key: &[u8; 32], counter: u64) -> [u8; 64] {
    let mut s = [0u32; 16];
    s[..4].copy_from_slice(&[0x61707865, 0x3320646e, 0x79622d32, 0x6b206574]);
    for i in 0..8 {
        s[4 + i] = u32::from_le_bytes([key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]]);
    }
    s[12] = counter as u32;
    s[13] = (counter >> 32) as u32;
    let mut w = s;
    for _ in 0..10 {
        quarter(&mut w, 0, 4, 8, 12);
        quarter(&mut w, 1, 5, 9, 13);
        quarter(&mut w, 2, 6, 10, 14);
        quarter(&mut w, 3, 7, 11, 15);
        quarter(&mut w, 0, 5, 10, 15);
        quarter(&mut w, 1, 6, 11, 12);
        quarter(&mut w, 2, 7, 8, 13);
        quarter(&mut w, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[4 * i..4 * i + 4].copy_from_slice(&w[i].wrapping_add(s[i]).to_le_bytes());
    }
    out
}

/// Mixes `seed` into the key: key = ChaCha20(key ⊕ H(seed)) — the seed is
/// folded 32 bytes at a time, then the key is rekeyed from the stream.
pub fn add_seed(seed: &[u8]) {
    let mut st = RNG.lock();
    for chunk in seed.chunks(32) {
        for (k, b) in st.key.iter_mut().zip(chunk) {
            *k ^= b;
        }
        let counter = st.counter;
        let out = block(&st.key, counter);
        st.counter = st.counter.wrapping_add(1);
        st.key.copy_from_slice(&out[..32]);
    }
    st.seeded += seed.len();
}

pub fn is_seeded() -> bool {
    RNG.lock().seeded >= 32
}

/// Fills `out` with secure random bytes; false (and nothing written) if the
/// generator has not been seeded.
pub fn fill(out: &mut [u8]) -> bool {
    let mut st = RNG.lock();
    if st.seeded < 32 {
        return false;
    }
    for chunk in out.chunks_mut(32) {
        let counter = st.counter;
        let b = block(&st.key, counter);
        st.counter = st.counter.wrapping_add(1);
        // Fast key erasure: the first half rekeys, the second is output.
        st.key.copy_from_slice(&b[..32]);
        chunk.copy_from_slice(&b[32..32 + chunk.len()]);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chacha_block_is_deterministic() {
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        // RFC 8439 §2.3.2 uses nonce 000000090000004a00000000; with our
        // zero nonce we only check determinism and seeding rules here.
        assert_eq!(block(&key, 1), block(&key, 1));
        assert_ne!(block(&key, 1), block(&key, 2));
        // The global generator is not seeded here: other tests (getrandom)
        // rely on it refusing output until a real entropy source exists.
    }
}
