//! Ed25519 (RFC 8032). Secret scalars go through fixed-sequence ladders and
//! masked reductions; only public data takes variable-time paths.

use crate::sha2::{Hash, Sha512};
use crate::x25519::{Fe, add, carry, cswap, invert, load, mul, square, store, sub};

const ZERO: Fe = [0; 5];
const ONE: Fe = [1, 0, 0, 0, 0];
/// The group order, little-endian limbs.
const L: [u64; 4] = [
    0x5812631a5cf5d3ed,
    0x14def9dea2f79cd6,
    0,
    0x1000000000000000,
];

/// Extended coordinates (X:Y:Z:T).
#[derive(Clone, Copy)]
struct Point([Fe; 4]);

fn small(n: u64) -> Fe {
    [n, 0, 0, 0, 0]
}

fn d() -> Fe {
    mul(sub(ZERO, small(121665)), invert(small(121666)))
}

fn equal(a: Fe, b: Fe) -> bool {
    store(a) == store(b)
}

/// `z^e` for a public exponent with bits `top..=0` all one except `zeros`.
fn pow_public(z: Fe, top: u32, zeros: &[u32]) -> Fe {
    let mut r = z;
    for bit in (0..top).rev() {
        r = square(r);
        if !zeros.contains(&bit) {
            r = mul(r, z);
        }
    }
    r
}

/// The unified addition of RFC 8032 §5.1.4; complete, so it also doubles.
fn point_add(p: &Point, q: &Point, d: Fe) -> Point {
    let [x1, y1, z1, t1] = p.0;
    let [x2, y2, z2, t2] = q.0;
    let a = mul(sub(y1, x1), sub(y2, x2));
    let b = mul(carry(add(y1, x1)), carry(add(y2, x2)));
    let c = mul(mul(t1, carry(add(d, d))), t2);
    let zz = mul(z1, z2);
    let dd = carry(add(zz, zz));
    let e = sub(b, a);
    let f = sub(dd, c);
    let g = carry(add(dd, c));
    let h = carry(add(b, a));
    Point([mul(e, f), mul(g, h), mul(f, g), mul(e, h)])
}

fn scalar_mul(scalar: &[u8; 32], p: &Point) -> Point {
    let d = d();
    let mut r0 = Point([ZERO, ONE, ONE, ZERO]);
    let mut r1 = *p;
    for i in (0..256).rev() {
        let bit = ((scalar[i / 8] >> (i % 8)) & 1) as u64;
        for k in 0..4 {
            cswap(&mut r0.0[k], &mut r1.0[k], bit);
        }
        r1 = point_add(&r0, &r1, d);
        r0 = point_add(&r0, &r0, d);
        for k in 0..4 {
            cswap(&mut r0.0[k], &mut r1.0[k], bit);
        }
    }
    r0
}

fn encode(p: &Point) -> [u8; 32] {
    let zi = invert(p.0[2]);
    let x = store(mul(p.0[0], zi));
    let mut out = store(mul(p.0[1], zi));
    out[31] |= (x[0] & 1) << 7;
    out
}

/// RFC 8032 §5.1.3; rejects non-canonical and off-curve encodings.
fn decode(s: &[u8; 32]) -> Option<Point> {
    let sign = s[31] >> 7;
    let mut yb = *s;
    yb[31] &= 0x7f;
    let y = load(&yb);
    if store(y) != yb {
        return None;
    }
    let yy = square(y);
    let u = sub(yy, ONE);
    let v = carry(add(mul(d(), yy), ONE));
    let v3 = mul(square(v), v);
    let uv7 = mul(u, mul(square(v3), v));
    // (p - 5) / 8 = 2^252 - 3
    let mut x = mul(mul(u, v3), pow_public(uv7, 251, &[1]));
    let check = mul(v, square(x));
    if !equal(check, u) {
        if !equal(check, sub(ZERO, u)) {
            return None;
        }
        // sqrt(-1) = 2^((p - 1) / 4), exponent 2^253 - 5
        x = mul(x, pow_public(small(2), 252, &[2]));
    }
    let xb = store(x);
    if xb == [0; 32] && sign == 1 {
        return None;
    }
    if xb[0] & 1 != sign {
        x = sub(ZERO, x);
    }
    Some(Point([x, y, ONE, mul(x, y)]))
}

fn base() -> Point {
    let mut enc = store(mul(small(4), invert(small(5))));
    enc[31] &= 0x7f;
    decode(&enc).expect("base point")
}

fn limbs(b: &[u8]) -> [u64; 4] {
    let mut out = [0u64; 4];
    for (i, byte) in b.iter().take(32).enumerate() {
        out[i / 8] |= (*byte as u64) << (8 * (i % 8));
    }
    out
}

/// `wide mod L`, one bit at a time with a masked subtraction.
fn reduce(wide: &[u64; 8]) -> [u8; 32] {
    let mut r = [0u64; 4];
    for i in (0..512).rev() {
        let mut bit = (wide[i / 64] >> (i % 64)) & 1;
        for limb in &mut r {
            let next = *limb >> 63;
            *limb = (*limb << 1) | bit;
            bit = next;
        }
        let mut t = [0u64; 4];
        let mut borrow = false;
        for k in 0..4 {
            let (a, b1) = r[k].overflowing_sub(L[k]);
            let (a, b2) = a.overflowing_sub(borrow as u64);
            t[k] = a;
            borrow = b1 | b2;
        }
        let keep = 0u64.wrapping_sub(borrow as u64);
        for k in 0..4 {
            r[k] = (r[k] & keep) | (t[k] & !keep);
        }
    }
    let mut out = [0u8; 32];
    for k in 0..4 {
        out[8 * k..8 * k + 8].copy_from_slice(&r[k].to_le_bytes());
    }
    out
}

fn reduce_hash(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha512::new();
    for p in parts {
        h.update(p);
    }
    let mut out = [0u8; 64];
    h.finish_into(&mut out);
    let mut wide = [0u64; 8];
    wide[..4].copy_from_slice(&limbs(&out[..32]));
    wide[4..].copy_from_slice(&limbs(&out[32..]));
    reduce(&wide)
}

/// `(a * b + c) mod L`.
fn mul_add(a: &[u8; 32], b: &[u8; 32], c: &[u8; 32]) -> [u8; 32] {
    let (a, b, c) = (limbs(a), limbs(b), limbs(c));
    let mut w = [0u64; 8];
    for i in 0..4 {
        let mut hi = 0u128;
        for j in 0..4 {
            let v = a[i] as u128 * b[j] as u128 + w[i + j] as u128 + hi;
            w[i + j] = v as u64;
            hi = v >> 64;
        }
        w[i + 4] = hi as u64;
    }
    let mut over = 0u128;
    for i in 0..8 {
        let v = w[i] as u128 + c.get(i).copied().unwrap_or(0) as u128 + over;
        w[i] = v as u64;
        over = v >> 64;
    }
    reduce(&w)
}

fn expand(seed: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let h = Sha512::digest(seed);
    let mut a = [0u8; 32];
    let mut prefix = [0u8; 32];
    a.copy_from_slice(&h[..32]);
    prefix.copy_from_slice(&h[32..]);
    a[0] &= 248;
    a[31] &= 127;
    a[31] |= 64;
    (a, prefix)
}

pub fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    encode(&scalar_mul(&expand(seed).0, &base()))
}

pub fn sign(seed: &[u8; 32], message: &[u8]) -> [u8; 64] {
    let (mut a, mut prefix) = expand(seed);
    let b = base();
    let public = encode(&scalar_mul(&a, &b));
    let mut r = reduce_hash(&[&prefix, message]);
    let big_r = encode(&scalar_mul(&r, &b));
    let k = reduce_hash(&[&big_r, &public, message]);
    let s = mul_add(&k, &a, &r);
    let mut out = [0u8; 64];
    out[..32].copy_from_slice(&big_r);
    out[32..].copy_from_slice(&s);
    a.fill(0);
    prefix.fill(0);
    r.fill(0);
    core::hint::black_box((&a, &prefix, &r));
    out
}

pub fn verify(public: &[u8; 32], message: &[u8], signature: &[u8]) -> bool {
    let Ok(sig) = <&[u8; 64]>::try_from(signature) else {
        return false;
    };
    let mut big_r = [0u8; 32];
    let mut s = [0u8; 32];
    big_r.copy_from_slice(&sig[..32]);
    s.copy_from_slice(&sig[32..]);
    // S must be below L.
    let mut wide = [0u64; 8];
    wide[..4].copy_from_slice(&limbs(&s));
    if reduce(&wide) != s {
        return false;
    }
    let Some(a) = decode(public) else {
        return false;
    };
    let neg = Point([sub(ZERO, a.0[0]), a.0[1], a.0[2], sub(ZERO, a.0[3])]);
    let k = reduce_hash(&[&big_r, public, message]);
    let check = point_add(&scalar_mul(&s, &base()), &scalar_mul(&k, &neg), d());
    encode(&check) == big_r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unhex;

    // RFC 8032 §7.1, tests 1 to 3.
    #[test]
    fn rfc8032() {
        for (seed, public, msg, sig) in [
            (
                "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
                "",
                "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
            ),
            (
                "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
                "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
                "72",
                "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
            ),
            (
                "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
                "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
                "af82",
                "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
            ),
        ] {
            let seed: [u8; 32] = unhex(seed).try_into().unwrap();
            let public: [u8; 32] = unhex(public).try_into().unwrap();
            let (msg, sig) = (unhex(msg), unhex(sig));
            assert_eq!(public_key(&seed), public);
            assert_eq!(sign(&seed, &msg)[..], sig[..]);
            assert!(verify(&public, &msg, &sig));
            let mut bad = sig.clone();
            bad[0] ^= 1;
            assert!(!verify(&public, &msg, &bad));
            assert!(!verify(&public, b"other", &sig));
        }
    }
}
