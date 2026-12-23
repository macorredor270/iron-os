//! ECDSA signature verification on NIST P-256 and P-384 (FIPS 186-4),
//! Jacobian coordinates with a = -3.

use crate::bigint::{self, Limbs, Modulus};
use alloc::vec::Vec;
use core::cmp::Ordering;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Curve {
    P256,
    P384,
}

pub(crate) struct Params {
    pub p: &'static str,
    pub b: &'static str,
    pub n: &'static str,
    pub gx: &'static str,
    pub gy: &'static str,
}

const P256: Params = Params {
    p: "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff",
    b: "5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b",
    n: "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551",
    gx: "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
    gy: "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
};

const P384: Params = Params {
    p: "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff",
    b: "b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef",
    n: "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973",
    gx: "aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7",
    gy: "3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
};

fn hexnum(s: &str) -> Limbs {
    bigint::from_be(&crate::unhex(s), 0)
}

impl Curve {
    pub fn size(self) -> usize {
        match self {
            Curve::P256 => 32,
            Curve::P384 => 48,
        }
    }
    pub(crate) fn params(self) -> &'static Params {
        match self {
            Curve::P256 => &P256,
            Curve::P384 => &P384,
        }
    }
}

/// Field and group context for one curve (values in Montgomery form).
struct Ctx {
    f: Modulus,
    b: Limbs,
    three: Limbs,
}

/// Jacobian point (X, Y, Z); Z = 0 is the point at infinity.
#[derive(Clone)]
struct Point {
    x: Limbs,
    y: Limbs,
    z: Limbs,
}

impl Ctx {
    fn new(curve: Curve) -> Self {
        let pr = curve.params();
        let f = Modulus::new(hexnum(pr.p));
        let b = f.to_mont(&hexnum(pr.b));
        let three = f.to_mont(&[3]);
        Self { f, b, three }
    }

    fn infinity(&self) -> Point {
        let zero = alloc::vec![0u32; self.f.len()];
        Point {
            x: self.f.to_mont(&[1]),
            y: self.f.to_mont(&[1]),
            z: zero,
        }
    }

    fn affine(&self, x: &[u32], y: &[u32]) -> Point {
        Point {
            x: self.f.to_mont(x),
            y: self.f.to_mont(y),
            z: self.f.to_mont(&[1]),
        }
    }

    fn on_curve(&self, x: &[u32], y: &[u32]) -> bool {
        if bigint::cmp(x, &self.f.n) != Ordering::Less
            || bigint::cmp(y, &self.f.n) != Ordering::Less
        {
            return false;
        }
        let f = &self.f;
        let (xm, ym) = (f.to_mont(x), f.to_mont(y));
        let y2 = f.mul(&ym, &ym);
        let x3 = f.mul(&f.mul(&xm, &xm), &xm);
        let rhs = f.add(&f.sub(&x3, &f.mul(&self.three, &xm)), &self.b);
        y2 == rhs
    }

    fn double(&self, p: &Point) -> Point {
        let f = &self.f;
        if bigint::is_zero(&p.z) || bigint::is_zero(&p.y) {
            return self.infinity();
        }
        // dbl-2001-b
        let delta = f.mul(&p.z, &p.z);
        let gamma = f.mul(&p.y, &p.y);
        let beta = f.mul(&p.x, &gamma);
        let alpha = f.mul(
            &self.three,
            &f.mul(&f.sub(&p.x, &delta), &f.add(&p.x, &delta)),
        );
        let beta4 = f.add(&f.add(&beta, &beta), &f.add(&beta, &beta));
        let x3 = f.sub(&f.mul(&alpha, &alpha), &f.add(&beta4, &beta4));
        let yz = f.add(&p.y, &p.z);
        let z3 = f.sub(&f.sub(&f.mul(&yz, &yz), &gamma), &delta);
        let g2 = f.mul(&gamma, &gamma);
        let g8 = {
            let g2x2 = f.add(&g2, &g2);
            let g2x4 = f.add(&g2x2, &g2x2);
            f.add(&g2x4, &g2x4)
        };
        let y3 = f.sub(&f.mul(&alpha, &f.sub(&beta4, &x3)), &g8);
        Point {
            x: x3,
            y: y3,
            z: z3,
        }
    }

    fn add(&self, p: &Point, q: &Point) -> Point {
        let f = &self.f;
        if bigint::is_zero(&p.z) {
            return q.clone();
        }
        if bigint::is_zero(&q.z) {
            return p.clone();
        }
        let z1z1 = f.mul(&p.z, &p.z);
        let z2z2 = f.mul(&q.z, &q.z);
        let u1 = f.mul(&p.x, &z2z2);
        let u2 = f.mul(&q.x, &z1z1);
        let s1 = f.mul(&p.y, &f.mul(&q.z, &z2z2));
        let s2 = f.mul(&q.y, &f.mul(&p.z, &z1z1));
        if u1 == u2 {
            return if s1 == s2 {
                self.double(p)
            } else {
                self.infinity()
            };
        }
        let h = f.sub(&u2, &u1);
        let r = f.sub(&s2, &s1);
        let hh = f.mul(&h, &h);
        let hhh = f.mul(&h, &hh);
        let v = f.mul(&u1, &hh);
        let x3 = f.sub(&f.sub(&f.mul(&r, &r), &hhh), &f.add(&v, &v));
        let y3 = f.sub(&f.mul(&r, &f.sub(&v, &x3)), &f.mul(&s1, &hhh));
        let z3 = f.mul(&h, &f.mul(&p.z, &q.z));
        Point {
            x: x3,
            y: y3,
            z: z3,
        }
    }

    /// u1*G + u2*Q (Shamir's trick).
    fn mul2(&self, u1: &[u32], g: &Point, u2: &[u32], q: &Point) -> Point {
        let gq = self.add(g, q);
        let mut acc = self.infinity();
        let n = bigint::bits(u1).max(bigint::bits(u2));
        for i in (0..n).rev() {
            acc = self.double(&acc);
            let b1 = u1.get(i / 32).is_some_and(|w| (w >> (i % 32)) & 1 == 1);
            let b2 = u2.get(i / 32).is_some_and(|w| (w >> (i % 32)) & 1 == 1);
            match (b1, b2) {
                (true, true) => acc = self.add(&acc, &gq),
                (true, false) => acc = self.add(&acc, g),
                (false, true) => acc = self.add(&acc, q),
                (false, false) => {}
            }
        }
        acc
    }

    /// Affine x coordinate (plain form), None for infinity.
    fn x_affine(&self, p: &Point) -> Option<Limbs> {
        if bigint::is_zero(&p.z) {
            return None;
        }
        let zi = self.f.inv_mont(&p.z);
        Some(self.f.from_mont(&self.f.mul(&p.x, &self.f.mul(&zi, &zi))))
    }
}

/// Parses an uncompressed SEC1 point `04 || X || Y`.
pub fn parse_point(curve: Curve, data: &[u8]) -> Option<(Limbs, Limbs)> {
    let n = curve.size();
    if data.len() != 1 + 2 * n || data[0] != 4 {
        return None;
    }
    Some((
        bigint::from_be(&data[1..1 + n], 0),
        bigint::from_be(&data[1 + n..], 0),
    ))
}

/// Verifies an ECDSA signature given (r, s) as big-endian integers and the
/// message hash.
pub fn verify(curve: Curve, public: &[u8], hash: &[u8], r: &[u8], s: &[u8]) -> bool {
    let Some((qx, qy)) = parse_point(curve, public) else {
        return false;
    };
    let ctx = Ctx::new(curve);
    if !ctx.on_curve(&qx, &qy) {
        return false;
    }
    let pr = curve.params();
    let nmod = Modulus::new(hexnum(pr.n));
    let k = nmod.len();
    let (r, s) = (bigint::from_be(r, k), bigint::from_be(s, k));
    for v in [&r, &s] {
        if bigint::is_zero(v) || bigint::cmp(v, &nmod.n) != Ordering::Less {
            return false;
        }
    }
    // Leftmost bits of the hash, as many as the order has.
    let nbits = bigint::bits(&nmod.n);
    let mut e = bigint::from_be(hash, k);
    if hash.len() * 8 > nbits {
        let shift = hash.len() * 8 - nbits;
        e = bigint::from_be(&hash[..nbits.div_ceil(8)], k);
        if !shift.is_multiple_of(8) {
            let extra = 8 - shift % 8;
            let mut carry = 0u32;
            for limb in e.iter_mut().rev() {
                let next = *limb << (32 - extra);
                *limb = (*limb >> extra) | carry;
                carry = next;
            }
        }
    }
    let e = bigint::reduce(&e, &nmod.n);
    let w = nmod.inv_mont(&nmod.to_mont(&s));
    let u1 = nmod.from_mont(&nmod.mul(&nmod.to_mont(&e), &w));
    let u2 = nmod.from_mont(&nmod.mul(&nmod.to_mont(&r), &w));
    let g = ctx.affine(&hexnum(pr.gx), &hexnum(pr.gy));
    let q = ctx.affine(&qx, &qy);
    let Some(x) = ctx.x_affine(&ctx.mul2(&u1, &g, &u2, &q)) else {
        return false;
    };
    bigint::reduce(&x, &nmod.n) == r
}

/// Splits a DER `Ecdsa-Sig-Value` (SEQUENCE of two INTEGERs) into (r, s).
pub fn split_der_signature(sig: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut outer = crate::der::Reader::new(sig);
    let mut seq = outer.sequence().ok()?;
    let r = seq.integer().ok()?;
    let s = seq.integer().ok()?;
    Some((r.to_vec(), s.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generators_are_on_their_curves_with_order_n() {
        for curve in [Curve::P256, Curve::P384] {
            let pr = curve.params();
            let ctx = Ctx::new(curve);
            let (gx, gy) = (hexnum(pr.gx), hexnum(pr.gy));
            assert!(ctx.on_curve(&gx, &gy), "{curve:?}");
            let g = ctx.affine(&gx, &gy);
            // (n-1)*G = -G: same x as G.
            let mut nm1 = hexnum(pr.n);
            nm1[0] -= 1;
            let zero = alloc::vec![0u32; 1];
            let p = ctx.mul2(&nm1, &g, &zero, &g);
            assert_eq!(
                ctx.x_affine(&p).unwrap(),
                ctx.f.from_mont(&g.x),
                "{curve:?}"
            );
        }
    }
}
