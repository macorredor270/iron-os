//! X25519 Diffie-Hellman (RFC 7748): Montgomery ladder over GF(2^255 - 19)
//! with five 51-bit limbs and constant-time conditional swaps.

pub(crate) type Fe = [u64; 5];
const MASK: u64 = (1 << 51) - 1;

pub(crate) fn load(b: &[u8; 32]) -> Fe {
    let mut x = [0u64; 4];
    for (i, w) in x.iter_mut().enumerate() {
        let mut c = [0u8; 8];
        c.copy_from_slice(&b[i * 8..i * 8 + 8]);
        *w = u64::from_le_bytes(c);
    }
    [
        x[0] & MASK,
        ((x[0] >> 51) | (x[1] << 13)) & MASK,
        ((x[1] >> 38) | (x[2] << 26)) & MASK,
        ((x[2] >> 25) | (x[3] << 39)) & MASK,
        (x[3] >> 12) & MASK,
    ]
}

pub(crate) fn carry(mut a: Fe) -> Fe {
    for _ in 0..2 {
        for i in 0..4 {
            a[i + 1] += a[i] >> 51;
            a[i] &= MASK;
        }
        a[0] += 19 * (a[4] >> 51);
        a[4] &= MASK;
    }
    a
}

pub(crate) fn store(a: Fe) -> [u8; 32] {
    let mut a = carry(a);
    // Final reduction: subtract p if a >= p.
    let mut q = (a[0] + 19) >> 51;
    for limb in a.iter().skip(1) {
        q = (limb + q) >> 51;
    }
    a[0] += 19 * q;
    for i in 0..4 {
        a[i + 1] += a[i] >> 51;
        a[i] &= MASK;
    }
    a[4] &= MASK;
    let w = [
        a[0] | (a[1] << 51),
        (a[1] >> 13) | (a[2] << 38),
        (a[2] >> 26) | (a[3] << 25),
        (a[3] >> 39) | (a[4] << 12),
    ];
    let mut out = [0u8; 32];
    for (i, v) in w.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    out
}

pub(crate) fn add(a: Fe, b: Fe) -> Fe {
    [
        a[0] + b[0],
        a[1] + b[1],
        a[2] + b[2],
        a[3] + b[3],
        a[4] + b[4],
    ]
}

pub(crate) fn sub(a: Fe, b: Fe) -> Fe {
    // Add 2p so limbs stay positive.
    carry([
        a[0] + 0xfffffffffffda - b[0],
        a[1] + 0xffffffffffffe - b[1],
        a[2] + 0xffffffffffffe - b[2],
        a[3] + 0xffffffffffffe - b[3],
        a[4] + 0xffffffffffffe - b[4],
    ])
}

pub(crate) fn mul(a: Fe, b: Fe) -> Fe {
    let m = |x: u64, y: u64| (x as u128) * (y as u128);
    let b19 = [b[0], b[1] * 19, b[2] * 19, b[3] * 19, b[4] * 19];
    let r0 = m(a[0], b[0]) + m(a[1], b19[4]) + m(a[2], b19[3]) + m(a[3], b19[2]) + m(a[4], b19[1]);
    let r1 = m(a[0], b[1]) + m(a[1], b[0]) + m(a[2], b19[4]) + m(a[3], b19[3]) + m(a[4], b19[2]);
    let r2 = m(a[0], b[2]) + m(a[1], b[1]) + m(a[2], b[0]) + m(a[3], b19[4]) + m(a[4], b19[3]);
    let r3 = m(a[0], b[3]) + m(a[1], b[2]) + m(a[2], b[1]) + m(a[3], b[0]) + m(a[4], b19[4]);
    let r4 = m(a[0], b[4]) + m(a[1], b[3]) + m(a[2], b[2]) + m(a[3], b[1]) + m(a[4], b[0]);
    let mut r = [r0, r1, r2, r3, r4];
    let mut out = [0u64; 5];
    for i in 0..4 {
        r[i + 1] += r[i] >> 51;
        out[i] = (r[i] as u64) & MASK;
    }
    out[4] = (r[4] as u64) & MASK;
    let v = out[0] as u128 + 19 * (r[4] >> 51);
    out[0] = (v as u64) & MASK;
    out[1] += (v >> 51) as u64;
    carry(out)
}

pub(crate) fn square(a: Fe) -> Fe {
    mul(a, a)
}

fn mul_small(a: Fe, k: u64) -> Fe {
    let mut out = [0u64; 5];
    let mut c: u128 = 0;
    for i in 0..5 {
        let v = (a[i] as u128) * (k as u128) + c;
        out[i] = (v as u64) & MASK;
        c = v >> 51;
    }
    out[0] += 19 * (c as u64);
    carry(out)
}

pub(crate) fn invert(z: Fe) -> Fe {
    // z^(p-2) with p - 2 = 2^255 - 21.
    let pow2k = |mut x: Fe, k: u32| {
        for _ in 0..k {
            x = square(x);
        }
        x
    };
    let z2 = square(z);
    let z9 = mul(pow2k(z2, 2), z);
    let z11 = mul(z9, z2);
    let z2_5_0 = mul(square(z11), z9);
    let z2_10_0 = mul(pow2k(z2_5_0, 5), z2_5_0);
    let z2_20_0 = mul(pow2k(z2_10_0, 10), z2_10_0);
    let z2_40_0 = mul(pow2k(z2_20_0, 20), z2_20_0);
    let z2_50_0 = mul(pow2k(z2_40_0, 10), z2_10_0);
    let z2_100_0 = mul(pow2k(z2_50_0, 50), z2_50_0);
    let z2_200_0 = mul(pow2k(z2_100_0, 100), z2_100_0);
    let z2_250_0 = mul(pow2k(z2_200_0, 50), z2_50_0);
    mul(pow2k(z2_250_0, 5), z11)
}

pub(crate) fn cswap(a: &mut Fe, b: &mut Fe, swap: u64) {
    let mask = 0u64.wrapping_sub(swap);
    for i in 0..5 {
        let t = mask & (a[i] ^ b[i]);
        a[i] ^= t;
        b[i] ^= t;
    }
}

/// Scalar multiplication `k * u` (both 32 little-endian bytes).
pub fn x25519(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;
    let mut u = *u;
    u[31] &= 127;
    let x1 = load(&u);
    let (mut x2, mut z2, mut x3, mut z3) = ([1, 0, 0, 0, 0], [0u64; 5], x1, [1, 0, 0, 0, 0]);
    let mut swap = 0u64;
    for t in (0..255).rev() {
        let bit = ((k[t / 8] >> (t % 8)) & 1) as u64;
        swap ^= bit;
        cswap(&mut x2, &mut x3, swap);
        cswap(&mut z2, &mut z3, swap);
        swap = bit;
        let a = carry(add(x2, z2));
        let aa = square(a);
        let b = sub(x2, z2);
        let bb = square(b);
        let e = sub(aa, bb);
        let c = carry(add(x3, z3));
        let d = sub(x3, z3);
        let da = mul(d, a);
        let cb = mul(c, b);
        x3 = square(carry(add(da, cb)));
        z3 = mul(x1, square(sub(da, cb)));
        x2 = mul(aa, bb);
        z2 = mul(e, carry(add(aa, mul_small(e, 121665))));
    }
    cswap(&mut x2, &mut x3, swap);
    cswap(&mut z2, &mut z3, swap);
    store(mul(x2, invert(z2)))
}

/// Public key for a private scalar (`k * 9`).
pub fn public_key(scalar: &[u8; 32]) -> [u8; 32] {
    let mut base = [0u8; 32];
    base[0] = 9;
    x25519(scalar, &base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hex, unhex};

    fn arr(s: &str) -> [u8; 32] {
        unhex(s).try_into().unwrap()
    }

    #[test]
    fn rfc7748_vectors() {
        let k = arr("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4");
        let u = arr("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c");
        assert_eq!(
            hex(&x25519(&k, &u)),
            "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"
        );
        // Diffie-Hellman example of section 6.1.
        let a = arr("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let b = arr("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        assert_eq!(
            hex(&public_key(&a)),
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
        );
        assert_eq!(
            hex(&public_key(&b)),
            "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"
        );
        let shared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";
        assert_eq!(hex(&x25519(&a, &public_key(&b))), shared);
        assert_eq!(hex(&x25519(&b, &public_key(&a))), shared);
    }

    #[test]
    fn rfc7748_iterated_1000() {
        let mut k = [0u8; 32];
        k[0] = 9;
        let mut u = k;
        for _ in 0..1000 {
            let r = x25519(&k, &u);
            u = k;
            k = r;
        }
        assert_eq!(
            hex(&k),
            "684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51"
        );
    }
}
