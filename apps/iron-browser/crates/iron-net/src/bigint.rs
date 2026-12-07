//! Unsigned big integers for public-key verification (RSA, ECDSA).
//!
//! Numbers are little-endian `u32` limbs. Modular arithmetic uses
//! Montgomery multiplication (CIOS); only public values are processed, so
//! the code is not constant-time.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

pub type Limbs = Vec<u32>;

pub fn from_be(bytes: &[u8], limbs: usize) -> Limbs {
    let mut out = vec![0u32; limbs.max(bytes.len().div_ceil(4))];
    for (i, b) in bytes.iter().rev().enumerate() {
        out[i / 4] |= (*b as u32) << (8 * (i % 4));
    }
    out
}

pub fn to_be(a: &[u32], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for i in 0..len {
        let limb = a.get(i / 4).copied().unwrap_or(0);
        out[len - 1 - i] = (limb >> (8 * (i % 4))) as u8;
    }
    out
}

pub fn is_zero(a: &[u32]) -> bool {
    a.iter().all(|&x| x == 0)
}

pub fn cmp(a: &[u32], b: &[u32]) -> Ordering {
    let n = a.len().max(b.len());
    for i in (0..n).rev() {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x.cmp(&y);
        }
    }
    Ordering::Equal
}

/// a -= b (a >= b, b no longer than a); returns the borrow.
fn sub_in_place(a: &mut [u32], b: &[u32]) -> u32 {
    let mut borrow = 0i64;
    for i in 0..a.len() {
        let v = a[i] as i64 - b.get(i).copied().unwrap_or(0) as i64 - borrow;
        a[i] = v as u32;
        borrow = (v < 0) as i64;
    }
    borrow as u32
}

/// a += b; returns the carry.
fn add_in_place(a: &mut [u32], b: &[u32]) -> u32 {
    let mut carry = 0u64;
    for i in 0..a.len() {
        let v = a[i] as u64 + b.get(i).copied().unwrap_or(0) as u64 + carry;
        a[i] = v as u32;
        carry = v >> 32;
    }
    carry as u32
}

pub fn bits(a: &[u32]) -> usize {
    for i in (0..a.len()).rev() {
        if a[i] != 0 {
            return i * 32 + 32 - a[i].leading_zeros() as usize;
        }
    }
    0
}

fn bit(a: &[u32], i: usize) -> bool {
    a.get(i / 32).is_some_and(|w| (w >> (i % 32)) & 1 == 1)
}

/// `x mod m` by shift-and-subtract (used once per modulus and for inputs).
pub fn reduce(x: &[u32], m: &[u32]) -> Limbs {
    let k = m.len();
    let mut r = vec![0u32; k + 1];
    for i in (0..bits(x)).rev() {
        // r = 2r + bit
        let mut carry = bit(x, i) as u32;
        for limb in r.iter_mut() {
            let next = *limb >> 31;
            *limb = (*limb << 1) | carry;
            carry = next;
        }
        if cmp(&r, m) != Ordering::Less {
            sub_in_place(&mut r, m);
        }
    }
    r.truncate(k);
    r
}

/// An odd modulus prepared for Montgomery arithmetic (R = 2^(32k)).
#[derive(Clone)]
pub struct Modulus {
    pub n: Limbs,
    n0inv: u32,
    r2: Limbs,
}

impl Modulus {
    pub fn new(n: Limbs) -> Self {
        let mut n = n;
        while n.len() > 1 && *n.last().unwrap() == 0 {
            n.pop();
        }
        // -n^-1 mod 2^32 by Newton iteration.
        let mut inv = 1u32;
        for _ in 0..5 {
            inv = inv.wrapping_mul(2u32.wrapping_sub(n[0].wrapping_mul(inv)));
        }
        let k = n.len();
        let mut r2_in = vec![0u32; 2 * k + 1];
        r2_in[2 * k] = 1;
        let r2 = reduce(&r2_in, &n);
        Self {
            n,
            n0inv: inv.wrapping_neg(),
            r2,
        }
    }

    pub fn len(&self) -> usize {
        self.n.len()
    }

    /// a * b / R mod n (inputs < n, `len()` limbs).
    pub fn mul(&self, a: &[u32], b: &[u32]) -> Limbs {
        let k = self.n.len();
        let mut t = vec![0u32; k + 2];
        for i in 0..k {
            let ai = a[i] as u64;
            let mut c = 0u64;
            for j in 0..k {
                let v = t[j] as u64 + ai * b[j] as u64 + c;
                t[j] = v as u32;
                c = v >> 32;
            }
            let v = t[k] as u64 + c;
            t[k] = v as u32;
            t[k + 1] = (v >> 32) as u32;
            let m = t[0].wrapping_mul(self.n0inv) as u64;
            let mut c = (t[0] as u64 + m * self.n[0] as u64) >> 32;
            for j in 1..k {
                let v = t[j] as u64 + m * self.n[j] as u64 + c;
                t[j - 1] = v as u32;
                c = v >> 32;
            }
            let v = t[k] as u64 + c;
            t[k - 1] = v as u32;
            let v2 = t[k + 1] as u64 + (v >> 32);
            t[k] = v2 as u32;
            t[k + 1] = 0;
        }
        let mut r: Limbs = t[..k + 1].to_vec();
        if cmp(&r, &self.n) != Ordering::Less {
            sub_in_place(&mut r, &self.n);
        }
        r.truncate(k);
        r
    }

    pub fn to_mont(&self, a: &[u32]) -> Limbs {
        let a = if cmp(a, &self.n) == Ordering::Less && a.len() <= self.len() {
            let mut v = a.to_vec();
            v.resize(self.len(), 0);
            v
        } else {
            reduce(a, &self.n)
        };
        self.mul(&a, &self.r2)
    }

    pub fn from_mont(&self, a: &[u32]) -> Limbs {
        let mut one = vec![0u32; self.len()];
        one[0] = 1;
        self.mul(a, &one)
    }

    pub fn add(&self, a: &[u32], b: &[u32]) -> Limbs {
        let mut r = a.to_vec();
        r.push(0);
        add_in_place(&mut r, b);
        if cmp(&r, &self.n) != Ordering::Less {
            sub_in_place(&mut r, &self.n);
        }
        r.truncate(self.len());
        r
    }

    pub fn sub(&self, a: &[u32], b: &[u32]) -> Limbs {
        let mut r = a.to_vec();
        if sub_in_place(&mut r, b) != 0 {
            add_in_place(&mut r, &self.n);
        }
        r
    }

    /// base^exp mod n for a plain (non-Montgomery) base; plain result.
    pub fn pow(&self, base: &[u32], exp: &[u32]) -> Limbs {
        let b = self.to_mont(base);
        let mut acc = self.to_mont(&[1]);
        for i in (0..bits(exp)).rev() {
            acc = self.mul(&acc, &acc);
            if bit(exp, i) {
                acc = self.mul(&acc, &b);
            }
        }
        self.from_mont(&acc)
    }

    /// Montgomery-domain inverse for a prime modulus (Fermat).
    pub fn inv_mont(&self, a: &[u32]) -> Limbs {
        let mut e = self.n.clone();
        sub_in_place(&mut e, &[2]);
        let mut acc = self.to_mont(&[1]);
        for i in (0..bits(&e)).rev() {
            acc = self.mul(&acc, &acc);
            if bit(&e, i) {
                acc = self.mul(&acc, a);
            }
        }
        acc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modular_arithmetic() {
        let m = Modulus::new(vec![1_000_000_007]);
        assert_eq!(m.pow(&[2], &[10]), vec![1024]);
        assert_eq!(m.pow(&[3], &[1_000_000_006]), vec![1]); // Fermat
        let a = m.to_mont(&[123_456]);
        let inv = m.from_mont(&m.inv_mont(&a));
        assert_eq!((inv[0] as u64 * 123_456) % 1_000_000_007, 1);
        // Multi-limb: (2^64 + 3)^2 mod (2^89 - 1).
        let p = Modulus::new(vec![u32::MAX, u32::MAX, (1 << 25) - 1]);
        let x = vec![3, 0, 1];
        let sq = p.pow(&x, &[2]);
        // (2^64+3)^2 = 2^128 + 6*2^64 + 9; 2^128 = 2^39 (mod 2^89-1).
        let expected = vec![9, 1 << 7, 6];
        assert_eq!(sq, expected);
        assert_eq!(to_be(&from_be(&[1, 2, 3, 4, 5], 0), 5), vec![1, 2, 3, 4, 5]);
    }
}
