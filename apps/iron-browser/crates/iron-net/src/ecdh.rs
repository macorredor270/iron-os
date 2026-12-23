//! ECDH on NIST P-256 and P-384 for secret scalars (`ec.rs` only verifies
//! public data and is variable time). Fixed-size Montgomery arithmetic, the
//! complete addition law of Renes, Costello and Batina (algorithm 4, a = -3)
//! and a double-and-add-always ladder: no branch or index depends on a secret.

use crate::ec::Curve;
use alloc::vec::Vec;
use core::hint::black_box;

type Fe<const N: usize> = [u64; N];

/// Little-endian limbs from big-endian bytes of exactly `8 * N` bytes.
fn load<const N: usize>(bytes: &[u8]) -> Fe<N> {
    let mut out = [0; N];
    for (limb, chunk) in out.iter_mut().zip(bytes.rchunks(8)) {
        for &b in chunk {
            *limb = *limb << 8 | b as u64;
        }
    }
    out
}

fn store<const N: usize>(a: &Fe<N>, out: &mut Vec<u8>) {
    for limb in a.iter().rev() {
        out.extend_from_slice(&limb.to_be_bytes());
    }
}

/// `if bit == 1 { a } else { b }` without a branch.
fn select<const N: usize>(bit: u64, a: &Fe<N>, b: &Fe<N>) -> Fe<N> {
    let mask = black_box(0u64.wrapping_sub(bit));
    core::array::from_fn(|i| (a[i] & mask) | (b[i] & !mask))
}

fn sub_raw<const N: usize>(a: &Fe<N>, b: &Fe<N>) -> (Fe<N>, u64) {
    let mut borrow = 0;
    let out = core::array::from_fn(|i| {
        let (d, x) = a[i].overflowing_sub(b[i]);
        let (d, y) = d.overflowing_sub(borrow);
        borrow = (x | y) as u64;
        d
    });
    (out, borrow)
}

fn add_raw<const N: usize>(a: &Fe<N>, b: &Fe<N>) -> (Fe<N>, u64) {
    let mut carry = 0;
    let out = core::array::from_fn(|i| {
        let t = a[i] as u128 + b[i] as u128 + carry as u128;
        carry = (t >> 64) as u64;
        t as u64
    });
    (out, carry)
}

struct Field<const N: usize> {
    p: Fe<N>,
    /// -p^-1 mod 2^64.
    n0: u64,
    /// R^2 mod p.
    r2: Fe<N>,
}

impl<const N: usize> Field<N> {
    fn new(p: Fe<N>) -> Self {
        let mut inv = 1u64;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(p[0].wrapping_mul(inv)));
        }
        let mut f = Self {
            p,
            n0: inv.wrapping_neg(),
            r2: [0; N],
        };
        f.r2[0] = 1;
        for _ in 0..128 * N {
            f.r2 = f.add(&f.r2, &f.r2);
        }
        f
    }

    fn add(&self, a: &Fe<N>, b: &Fe<N>) -> Fe<N> {
        let (sum, carry) = add_raw(a, b);
        let (reduced, borrow) = sub_raw(&sum, &self.p);
        select(carry | (borrow ^ 1), &reduced, &sum)
    }

    fn sub(&self, a: &Fe<N>, b: &Fe<N>) -> Fe<N> {
        let (diff, borrow) = sub_raw(a, b);
        let (fixed, _) = add_raw(&diff, &self.p);
        select(borrow, &fixed, &diff)
    }

    /// Montgomery product a*b/R mod p (CIOS).
    fn mul(&self, a: &Fe<N>, b: &Fe<N>) -> Fe<N> {
        let mut t = [0u64; N];
        let (mut high, mut top);
        high = 0u64;
        for &bi in b {
            let mut c = 0u128;
            for j in 0..N {
                c += t[j] as u128 + a[j] as u128 * bi as u128;
                t[j] = c as u64;
                c >>= 64;
            }
            c += high as u128;
            high = c as u64;
            top = (c >> 64) as u64;
            let m = t[0].wrapping_mul(self.n0);
            let mut c = (t[0] as u128 + m as u128 * self.p[0] as u128) >> 64;
            for j in 1..N {
                c += t[j] as u128 + m as u128 * self.p[j] as u128;
                t[j - 1] = c as u64;
                c >>= 64;
            }
            c += high as u128;
            t[N - 1] = c as u64;
            high = top + (c >> 64) as u64;
        }
        let (reduced, borrow) = sub_raw(&t, &self.p);
        select(high | (borrow ^ 1), &reduced, &t)
    }

    fn enter(&self, a: &Fe<N>) -> Fe<N> {
        self.mul(a, &self.r2)
    }

    fn leave(&self, a: &Fe<N>) -> Fe<N> {
        let mut one = [0; N];
        one[0] = 1;
        self.mul(a, &one)
    }

    /// a^(p-2); the exponent is public.
    fn invert(&self, a: &Fe<N>) -> Fe<N> {
        let mut two = [0; N];
        two[0] = 2;
        let (e, _) = sub_raw(&self.p, &two);
        let mut r = *a;
        // The top bit of both primes is set and is consumed by `r = a`.
        for i in (0..64 * N - 1).rev() {
            r = self.mul(&r, &r);
            if e[i / 64] >> (i % 64) & 1 == 1 {
                r = self.mul(&r, a);
            }
        }
        r
    }
}

#[derive(Clone, Copy)]
struct Point<const N: usize> {
    x: Fe<N>,
    y: Fe<N>,
    z: Fe<N>,
}

/// Complete addition: also doubles and accepts infinity (0:1:0).
fn add<const N: usize>(f: &Field<N>, b: &Fe<N>, p: &Point<N>, q: &Point<N>) -> Point<N> {
    let m = |a: &Fe<N>, b: &Fe<N>| f.mul(a, b);
    let a = |a: &Fe<N>, b: &Fe<N>| f.add(a, b);
    let s = |a: &Fe<N>, b: &Fe<N>| f.sub(a, b);
    let t0 = m(&p.x, &q.x);
    let t1 = m(&p.y, &q.y);
    let t2 = m(&p.z, &q.z);
    let t3 = m(&a(&p.x, &p.y), &a(&q.x, &q.y));
    let t3 = s(&t3, &a(&t0, &t1));
    let t4 = m(&a(&p.y, &p.z), &a(&q.y, &q.z));
    let t4 = s(&t4, &a(&t1, &t2));
    let x3 = m(&a(&p.x, &p.z), &a(&q.x, &q.z));
    let y3 = s(&x3, &a(&t0, &t2));
    let x3 = s(&y3, &m(b, &t2));
    let x3 = a(&x3, &a(&x3, &x3));
    let z3 = s(&t1, &x3);
    let x3 = a(&t1, &x3);
    let y3 = m(b, &y3);
    let t2 = a(&a(&t2, &t2), &t2);
    let y3 = s(&s(&y3, &t2), &t0);
    let y3 = a(&a(&y3, &y3), &y3);
    let t0 = s(&a(&a(&t0, &t0), &t0), &t2);
    let t1 = m(&t4, &y3);
    let t2 = m(&t0, &y3);
    let y3 = a(&m(&x3, &z3), &t2);
    let x3 = s(&m(&t3, &x3), &t1);
    let z3 = a(&m(&t4, &z3), &m(&t3, &t0));
    Point {
        x: x3,
        y: y3,
        z: z3,
    }
}

/// Overwrites a secret so the compiler cannot drop the write.
fn wipe<const N: usize>(a: &mut Fe<N>) {
    // SAFETY: a valid, aligned, exclusive reference.
    unsafe { core::ptr::write_volatile(a, [0; N]) };
}

/// `secret * peer` in affine coordinates, `04 || x || y`. `None` for a
/// scalar outside [1, n) or a peer that is not a finite point on the curve.
fn multiply<const N: usize>(curve: Curve, secret: &[u8], peer: Option<&[u8]>) -> Option<Vec<u8>> {
    let params = curve.params();
    let constant = |s: &str| load::<N>(&crate::unhex(s));
    let f = Field::new(constant(params.p));
    let b = f.enter(&constant(params.b));
    let mut one = [0; N];
    one[0] = 1;
    let one = f.enter(&one);
    let (x, y) = match peer {
        None => (constant(params.gx), constant(params.gy)),
        Some(p) => {
            if p.len() != 1 + 16 * N || p[0] != 4 {
                return None;
            }
            (load(&p[1..1 + 8 * N]), load(&p[1 + 8 * N..]))
        }
    };
    // Public data from here to the ladder.
    if sub_raw(&x, &f.p).1 == 0 || sub_raw(&y, &f.p).1 == 0 {
        return None;
    }
    let (x, y) = (f.enter(&x), f.enter(&y));
    let x3 = f.mul(&f.mul(&x, &x), &x);
    let rhs = f.add(&f.sub(&x3, &f.add(&x, &f.add(&x, &x))), &b);
    if f.mul(&y, &y) != rhs || secret.len() != 8 * N {
        return None;
    }
    let mut k = load::<N>(secret);
    if k == [0; N] || sub_raw(&k, &constant(params.n)).1 == 0 {
        wipe(&mut k);
        return None;
    }
    let base = Point { x, y, z: one };
    let mut r = Point {
        x: [0; N],
        y: one,
        z: [0; N],
    };
    for i in (0..64 * N).rev() {
        r = add(&f, &b, &r, &r);
        let sum = add(&f, &b, &r, &base);
        let bit = k[i / 64] >> (i % 64) & 1;
        r = Point {
            x: select(bit, &sum.x, &r.x),
            y: select(bit, &sum.y, &r.y),
            z: select(bit, &sum.z, &r.z),
        };
    }
    wipe(&mut k);
    let inverse = f.invert(&r.z);
    let mut out = Vec::with_capacity(1 + 16 * N);
    out.push(4);
    store(&f.leave(&f.mul(&r.x, &inverse)), &mut out);
    store(&f.leave(&f.mul(&r.y, &inverse)), &mut out);
    wipe(&mut r.x);
    wipe(&mut r.y);
    wipe(&mut r.z);
    Some(out)
}

fn run(curve: Curve, secret: &[u8], peer: Option<&[u8]>) -> Option<Vec<u8>> {
    match curve {
        Curve::P256 => multiply::<4>(curve, secret, peer),
        Curve::P384 => multiply::<6>(curve, secret, peer),
    }
}

/// The uncompressed public point for `secret`.
pub fn public_key(curve: Curve, secret: &[u8]) -> Option<Vec<u8>> {
    run(curve, secret, None)
}

/// The shared secret: the x coordinate of `secret * peer`.
pub fn shared(curve: Curve, secret: &[u8], peer: &[u8]) -> Option<Vec<u8>> {
    let mut point = run(curve, secret, Some(peer))?;
    let x = point[1..1 + curve.size()].to_vec();
    point.fill(0);
    black_box(&point);
    Some(x)
}

#[cfg(test)]
mod rfc5903;
