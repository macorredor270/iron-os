//! RSA signature verification: PKCS #1 v1.5 and PSS (RFC 8017).

use crate::bigint::{self, Modulus};
use crate::sha2::{Hash, Sha256, Sha384, Sha512};
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HashAlg {
    Sha256,
    Sha384,
    Sha512,
}

impl HashAlg {
    pub fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            HashAlg::Sha256 => Sha256::digest(data),
            HashAlg::Sha384 => Sha384::digest(data),
            HashAlg::Sha512 => Sha512::digest(data),
        }
    }

    fn digest_info_prefix(self) -> &'static [u8] {
        match self {
            HashAlg::Sha256 => &[
                0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x01, 0x05, 0x00, 0x04, 0x20,
            ],
            HashAlg::Sha384 => &[
                0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x02, 0x05, 0x00, 0x04, 0x30,
            ],
            HashAlg::Sha512 => &[
                0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
                0x03, 0x05, 0x00, 0x04, 0x40,
            ],
        }
    }
}

pub struct PublicKey {
    pub n: Vec<u8>,
    pub e: Vec<u8>,
}

impl PublicKey {
    /// Parses a PKCS #1 `RSAPublicKey` (SEQUENCE { n, e }).
    pub fn from_der(der: &[u8]) -> Option<Self> {
        let mut r = crate::der::Reader::new(der);
        let mut seq = r.sequence().ok()?;
        let n = seq.integer().ok()?.to_vec();
        let e = seq.integer().ok()?.to_vec();
        Some(Self { n, e })
    }

    /// s^e mod n as a big-endian block of the modulus length.
    fn public_op(&self, sig: &[u8]) -> Option<Vec<u8>> {
        let k = self.n.len();
        if sig.len() != k || !(128..=1024).contains(&k) {
            return None;
        }
        let nlimbs = bigint::from_be(&self.n, 0);
        let s = bigint::from_be(sig, nlimbs.len());
        if bigint::cmp(&s, &nlimbs) != core::cmp::Ordering::Less {
            return None;
        }
        let m = Modulus::new(nlimbs);
        Some(bigint::to_be(&m.pow(&s, &bigint::from_be(&self.e, 0)), k))
    }

    pub fn verify_pkcs1(&self, alg: HashAlg, message: &[u8], sig: &[u8]) -> bool {
        let Some(em) = self.public_op(sig) else {
            return false;
        };
        let prefix = alg.digest_info_prefix();
        let digest = alg.digest(message);
        let t_len = prefix.len() + digest.len();
        if em.len() < t_len + 11 {
            return false;
        }
        let ps_end = em.len() - t_len - 1;
        em[0] == 0
            && em[1] == 1
            && em[2..ps_end].iter().all(|&b| b == 0xff)
            && em[ps_end] == 0
            && &em[ps_end + 1..ps_end + 1 + prefix.len()] == prefix
            && em[ps_end + 1 + prefix.len()..] == digest[..]
    }

    /// RSASSA-PSS with MGF1 on the same hash and salt length = hash length.
    pub fn verify_pss(&self, alg: HashAlg, message: &[u8], sig: &[u8]) -> bool {
        let Some(em_full) = self.public_op(sig) else {
            return false;
        };
        let mod_bits = bigint::bits(&bigint::from_be(&self.n, 0));
        let em_bits = mod_bits - 1;
        let em_len = em_bits.div_ceil(8);
        let em = &em_full[em_full.len() - em_len..];
        if em_full.len() > em_len && em_full[0] != 0 {
            return false;
        }
        let m_hash = alg.digest(message);
        let h_len = m_hash.len();
        let s_len = h_len;
        if em_len < h_len + s_len + 2 || em[em_len - 1] != 0xbc {
            return false;
        }
        let (masked_db, rest) = em.split_at(em_len - h_len - 1);
        let h = &rest[..h_len];
        let unused = 8 * em_len - em_bits;
        if unused > 0 && masked_db[0] >> (8 - unused) != 0 {
            return false;
        }
        let mask = mgf1(alg, h, masked_db.len());
        let mut db: Vec<u8> = masked_db.iter().zip(&mask).map(|(a, b)| a ^ b).collect();
        if unused > 0 {
            db[0] &= 0xff >> unused;
        }
        let ps_len = em_len - h_len - s_len - 2;
        if db[..ps_len].iter().any(|&b| b != 0) || db[ps_len] != 1 {
            return false;
        }
        let salt = &db[ps_len + 1..];
        let mut m_prime = Vec::with_capacity(8 + h_len + s_len);
        m_prime.extend_from_slice(&[0u8; 8]);
        m_prime.extend_from_slice(&m_hash);
        m_prime.extend_from_slice(salt);
        alg.digest(&m_prime) == h
    }
}

fn mgf1(alg: HashAlg, seed: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 64);
    let mut counter = 0u32;
    while out.len() < len {
        let mut input = seed.to_vec();
        input.extend_from_slice(&counter.to_be_bytes());
        out.extend_from_slice(&alg.digest(&input));
        counter += 1;
    }
    out.truncate(len);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unhex;

    // Vector generated with `openssl dgst -sha256 -sigopt rsa_padding_mode:pss
    // -sigopt rsa_pss_saltlen:32` over the message below (2048-bit key).
    const N: &str = "c62b02593b9504c27cc72525c0639a01798dc451e699455081bca7a5aa8a31e10febf796a13ddca9c38a69a9174254edeb7b2f70ebfce632a9ef012c62cf013203804160c15e3922949e33d33d10f0c7c66910e85256f2830828dcb64c8994b00e8e90841e2f72cb8a9ac31c2e615e7375a76f8490ac0aa22c107d41e0a7204d10a921956cc013cb70b8ef9a489a7299b4f8c49108404cdb0556539f570ab3f2fbf4d4aa4cac0a38f813a36d2f24cf794b26bbd80bf30ce3ad13c00ee76a8a2aef732b01fb6c00f81e3ed9603c697dd15a0544eb50b9a14ccb767089002066e1c415dbde9c5f56b0ecab2690114640f178eb76ccb2f02f5d06eb8ee39c159bbb";
    const SIG: &str = "8813ae7b49fb6b506894b207ea53c0b56b1ff8fdb3020bd093c2622f50be836349a5b4978c1b1a267aec77cfdbb21d801a43342798d7998fd968aaa9840b697bf3cabb9c75a72e8dbc003965d3abe6a9c2c3223dbdfdd20e129ad841ef2883466b13f1a3166f306ee6866ce81057533ce4f00445e9ab971fe82c8984032b90123a30729907e325af0bffc6f699e34d3ef5aa3de333610f7fd566b05032f4d594a11cdefd16f1a86130d65a53283bb018daeedc79d80cbf44ea8f80f66081040a3af3fb823dd04fce8ef13a37d0d3a6d8d76cf042a93795bc326a9a24a924331fad0b8a666c149958161cd4b06a7964d106d4f299d435a2e6fe2facb47f59ed94";

    #[test]
    fn pss_sha256() {
        let key = PublicKey {
            n: unhex(N),
            e: alloc::vec![1, 0, 1],
        };
        let sig = unhex(SIG);
        assert!(key.verify_pss(HashAlg::Sha256, b"IRON PSS test", &sig));
        assert!(!key.verify_pss(HashAlg::Sha256, b"IRON PSS tesT", &sig));
        assert!(!key.verify_pkcs1(HashAlg::Sha256, b"IRON PSS test", &sig));
    }
}
