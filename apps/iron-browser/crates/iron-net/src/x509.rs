//! X.509 certificates (RFC 5280): parsing, signature checks, host names and
//! chain building up to a set of trust anchors.

use crate::der::{self, DerError, Reader};
use crate::ec::{self, Curve};
use crate::rsa::{HashAlg, PublicKey};
use crate::tls::{run, yield_now};
use alloc::string::String;
use alloc::vec::Vec;

const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_RSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const OID_RSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
const OID_RSA_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d];
const OID_EC_PUBLIC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_ECDSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
const OID_ECDSA_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04];
const OID_SAN: &[u8] = &[0x55, 0x1d, 0x11];
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const OID_CN: &[u8] = &[0x55, 0x04, 0x03];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigAlg {
    RsaPkcs1(HashAlg),
    Ecdsa(HashAlg),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Rsa { n: Vec<u8>, e: Vec<u8> },
    Ec { curve: Curve, point: Vec<u8> },
}

#[derive(Clone, Debug)]
pub struct Certificate {
    pub der: Vec<u8>,
    tbs: (usize, usize),
    pub issuer: Vec<u8>,
    pub subject: Vec<u8>,
    pub not_before: i64,
    pub not_after: i64,
    pub key: Option<Key>,
    pub sig_alg: Option<SigAlg>,
    pub signature: Vec<u8>,
    pub is_ca: bool,
    /// pathLenConstraint: how many intermediates may sit below this CA.
    pub path_len: Option<usize>,
    pub dns_names: Vec<String>,
    /// iPAddress SANs: 4 or 16 raw bytes.
    pub ip_addresses: Vec<Vec<u8>>,
    pub common_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertError {
    Malformed,
    UnsupportedAlgorithm,
    BadSignature,
    Expired,
    NotYetValid,
    UnknownIssuer,
    NotACa,
    NameMismatch,
    ChainTooLong,
}

impl core::fmt::Display for CertError {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.write_str(match self {
            CertError::Malformed => "certificado mal formado",
            CertError::UnsupportedAlgorithm => "algoritmo de firma no soportado",
            CertError::BadSignature => "firma del certificado incorrecta",
            CertError::Expired => "certificado caducado",
            CertError::NotYetValid => "certificado aún no válido",
            CertError::UnknownIssuer => {
                "emisor desconocido (no está en las autoridades de confianza)"
            }
            CertError::NotACa => "un intermedio no es autoridad de certificación",
            CertError::NameMismatch => "el certificado no es para este dominio",
            CertError::ChainTooLong => "cadena de certificados demasiado larga",
        })
    }
}

impl From<DerError> for CertError {
    fn from(_: DerError) -> Self {
        CertError::Malformed
    }
}

fn sig_alg(oid: &[u8]) -> Option<SigAlg> {
    Some(match oid {
        OID_RSA_SHA256 => SigAlg::RsaPkcs1(HashAlg::Sha256),
        OID_RSA_SHA384 => SigAlg::RsaPkcs1(HashAlg::Sha384),
        OID_RSA_SHA512 => SigAlg::RsaPkcs1(HashAlg::Sha512),
        OID_ECDSA_SHA256 => SigAlg::Ecdsa(HashAlg::Sha256),
        OID_ECDSA_SHA384 => SigAlg::Ecdsa(HashAlg::Sha384),
        OID_ECDSA_SHA512 => SigAlg::Ecdsa(HashAlg::Sha512),
        _ => return None,
    })
}

/// Parses a `SubjectPublicKeyInfo`.
pub fn parse_spki(spki: &[u8]) -> Result<Option<Key>, DerError> {
    let mut r = Reader::new(spki).sequence()?;
    let mut alg = r.sequence()?;
    let oid = alg.expect(der::OID)?;
    let key = r.bit_string()?;
    Ok(match oid {
        OID_RSA => PublicKey::from_der(key).map(|k| Key::Rsa { n: k.n, e: k.e }),
        OID_EC_PUBLIC => {
            let curve = match alg.expect(der::OID)? {
                OID_P256 => Curve::P256,
                OID_P384 => Curve::P384,
                _ => return Ok(None),
            };
            Some(Key::Ec {
                curve,
                point: key.to_vec(),
            })
        }
        _ => None,
    })
}

fn common_name(name: &[u8]) -> Option<String> {
    let mut r = Reader::new(name);
    while !r.is_empty() {
        let rdn = r.expect(der::SET).ok()?;
        let mut set = Reader::new(rdn);
        while !set.is_empty() {
            let mut atv = set.sequence().ok()?;
            if atv.expect(der::OID).ok()? == OID_CN {
                let (_, v, _) = atv.any().ok()?;
                return core::str::from_utf8(v).ok().map(String::from);
            }
        }
    }
    None
}

impl Certificate {
    pub fn parse(data: &[u8]) -> Result<Self, CertError> {
        let mut outer = Reader::new(data);
        let (_, cert_body, whole) = outer.any()?;
        let mut cert = Reader::new(cert_body);
        let (tag, tbs_body, tbs_whole) = cert.any()?;
        if tag != der::SEQUENCE {
            return Err(CertError::Malformed);
        }
        let tbs_start = tbs_whole.as_ptr() as usize - whole.as_ptr() as usize;
        let mut alg = cert.sequence()?;
        let sig_alg = sig_alg(alg.expect(der::OID)?);
        let signature = cert.bit_string()?.to_vec();

        let mut tbs = Reader::new(tbs_body);
        tbs.optional_context(0)?; // version
        tbs.integer()?; // serial
        tbs.sequence()?; // signature algorithm (repeated)
        let (_, issuer, _) = tbs.any()?;
        let mut validity = tbs.sequence()?;
        let (t1, v1, _) = validity.any()?;
        let (t2, v2, _) = validity.any()?;
        let (_, subject, _) = tbs.any()?;
        let (_, _, spki) = tbs.any()?;
        let key = parse_spki(spki)?;
        let mut is_ca = false;
        let mut path_len = None;
        let mut may_sign_certs = true;
        let mut dns_names = Vec::new();
        let mut ip_addresses = Vec::new();
        while !tbs.is_empty() {
            let (tag, body, _) = tbs.any()?;
            if tag != 0xa3 {
                continue; // issuer/subject unique IDs
            }
            let mut exts = Reader::new(body).sequence()?;
            while !exts.is_empty() {
                let mut ext = exts.sequence()?;
                let oid = ext.expect(der::OID)?;
                if ext.peek_tag() == Some(der::BOOLEAN) {
                    ext.any()?;
                }
                let value = ext.expect(der::OCTET_STRING)?;
                match oid {
                    OID_BASIC_CONSTRAINTS => {
                        let mut bc = Reader::new(value).sequence()?;
                        if bc.peek_tag() == Some(der::BOOLEAN) {
                            is_ca = bc.expect(der::BOOLEAN)? == [0xff];
                        }
                        if bc.peek_tag() == Some(der::INTEGER) {
                            let n = bc.expect(der::INTEGER)?;
                            path_len = Some(n.iter().fold(0usize, |a, &b| {
                                a.saturating_mul(256).saturating_add(b as usize)
                            }));
                        }
                    }
                    OID_KEY_USAGE => {
                        // BIT STRING: unused-bit count, then keyCertSign is bit 5.
                        let bits = Reader::new(value).expect(der::BIT_STRING)?;
                        may_sign_certs = bits.get(1).is_some_and(|b| b & 0x04 != 0);
                    }
                    OID_SAN => {
                        let mut names = Reader::new(value).sequence()?;
                        while !names.is_empty() {
                            let (tag, v, _) = names.any()?;
                            if tag == 0x82
                                && let Ok(s) = core::str::from_utf8(v)
                            {
                                dns_names.push(s.to_ascii_lowercase());
                            }
                            if tag == 0x87 && matches!(v.len(), 4 | 16) {
                                ip_addresses.push(v.to_vec());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(Self {
            der: whole.to_vec(),
            tbs: (tbs_start, tbs_whole.len()),
            issuer: issuer.to_vec(),
            common_name: common_name(subject),
            subject: subject.to_vec(),
            not_before: der::parse_time(t1, v1)?,
            not_after: der::parse_time(t2, v2)?,
            key,
            sig_alg,
            signature,
            is_ca: is_ca && may_sign_certs,
            path_len,
            dns_names,
            ip_addresses,
        })
    }

    /// Whether this CA may sit above `below` intermediate certificates.
    fn may_issue(&self, below: usize) -> bool {
        self.is_ca && self.path_len.is_none_or(|max| below <= max)
    }

    pub fn tbs(&self) -> &[u8] {
        &self.der[self.tbs.0..self.tbs.0 + self.tbs.1]
    }

    /// Checks that `issuer_key` signed this certificate.
    pub fn verify_signed_by(&self, issuer_key: &Key) -> Result<(), CertError> {
        let alg = self.sig_alg.ok_or(CertError::UnsupportedAlgorithm)?;
        let ok = verify_signature(issuer_key, alg, self.tbs(), &self.signature)?;
        if ok {
            Ok(())
        } else {
            Err(CertError::BadSignature)
        }
    }

    /// Host name check against the DNS names (one-label `*.` wildcards).
    pub fn matches_host(&self, host: &str) -> bool {
        // An IP literal only matches an identical iPAddress SAN.
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<core::net::IpAddr>() {
            let bytes = match ip {
                core::net::IpAddr::V4(a) => a.octets().to_vec(),
                core::net::IpAddr::V6(a) => a.octets().to_vec(),
            };
            return self.ip_addresses.contains(&bytes);
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let check = |pattern: &str| {
            if let Some(suffix) = pattern.strip_prefix("*.") {
                host.split_once('.')
                    .is_some_and(|(label, rest)| !label.is_empty() && rest == suffix)
            } else {
                pattern == host
            }
        };
        if self.dns_names.is_empty() {
            return self
                .common_name
                .as_deref()
                .is_some_and(|cn| check(&cn.to_ascii_lowercase()));
        }
        self.dns_names.iter().any(|n| check(n))
    }
}

/// Verifies a signature over `message` made with `key` and `alg`.
pub fn verify_signature(
    key: &Key,
    alg: SigAlg,
    message: &[u8],
    sig: &[u8],
) -> Result<bool, CertError> {
    Ok(match (key, alg) {
        (Key::Rsa { n, e }, SigAlg::RsaPkcs1(h)) => PublicKey {
            n: n.clone(),
            e: e.clone(),
        }
        .verify_pkcs1(h, message, sig),
        (Key::Ec { curve, point }, SigAlg::Ecdsa(h)) => {
            let (r, s) = ec::split_der_signature(sig).ok_or(CertError::Malformed)?;
            ec::verify(*curve, point, &h.digest(message), &r, &s)
        }
        _ => return Err(CertError::UnsupportedAlgorithm),
    })
}

/// Trust anchors (root certificates).
#[derive(Default)]
pub struct RootStore {
    /// Skips chain and name checks (`curl -k`); the handshake signature is still verified.
    pub accept_any: bool,
    pub roots: Vec<Certificate>,
}

impl RootStore {
    /// Loads every certificate of a PEM bundle; unparseable ones are skipped.
    pub fn from_pem(pem: &str) -> Self {
        let mut roots = Vec::new();
        let mut rest = pem;
        while let Some(start) = rest.find("-----BEGIN CERTIFICATE-----") {
            let body = &rest[start + 27..];
            let Some(end) = body.find("-----END CERTIFICATE-----") else {
                break;
            };
            if let Some(der) = base64_decode(&body[..end])
                && let Ok(cert) = Certificate::parse(&der)
            {
                roots.push(cert);
            }
            rest = &body[end..];
        }
        Self {
            roots,
            accept_any: false,
        }
    }

    pub fn len(&self) -> usize {
        self.roots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }
}

/// Validates `chain` (leaf first, as sent by the server) for `host` at time
/// `now` (seconds since 1970; `None` skips the dates check).
pub fn verify_chain(
    chain: &[Certificate],
    host: &str,
    roots: &RootStore,
    now: Option<i64>,
) -> Result<(), CertError> {
    run(verify_chain_steps(chain, host, roots, now, false))
}

/// `verify_chain`, yielding before each signature when `step`.
pub(crate) async fn verify_chain_steps(
    chain: &[Certificate],
    host: &str,
    roots: &RootStore,
    now: Option<i64>,
    step: bool,
) -> Result<(), CertError> {
    let leaf = chain.first().ok_or(CertError::Malformed)?;
    if !leaf.matches_host(host) {
        return Err(CertError::NameMismatch);
    }
    let mut current = leaf;
    for depth in 0..8 {
        if let Some(now) = now {
            if now < current.not_before {
                return Err(CertError::NotYetValid);
            }
            if now > current.not_after {
                return Err(CertError::Expired);
            }
        }
        // shortcut: self-issued intermediates count against pathLen, and name
        // constraints are not enforced; revisit if a real chain fails or uses them.
        if depth > 0 && !current.may_issue(depth - 1) {
            return Err(CertError::NotACa);
        }
        // A trust anchor that issued the current certificate ends the chain.
        let mut last_error = CertError::UnknownIssuer;
        for root in roots.roots.iter().filter(|r| r.subject == current.issuer) {
            yield_now(step).await;
            match root.key.as_ref().map(|k| current.verify_signed_by(k)) {
                Some(Ok(())) => return Ok(()),
                Some(Err(e)) => last_error = e,
                None => {}
            }
        }
        // Otherwise climb through an intermediate sent by the server.
        let next = chain[1..]
            .iter()
            .find(|c| c.subject == current.issuer && !core::ptr::eq(*c, current));
        let Some(next) = next else {
            return Err(last_error);
        };
        let key = next.key.as_ref().ok_or(CertError::UnsupportedAlgorithm)?;
        yield_now(step).await;
        current.verify_signed_by(key)?;
        current = next;
    }
    Err(CertError::ChainTooLong)
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut n = 0;
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        n += 1;
        if n == 4 {
            out.extend_from_slice(&[(acc >> 16) as u8, (acc >> 8) as u8, acc as u8]);
            acc = 0;
            n = 0;
        }
    }
    match n {
        2 => out.push((acc >> 4) as u8),
        3 => out.extend_from_slice(&[(acc >> 10) as u8, (acc >> 2) as u8]),
        _ => {}
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every self-signed root of the system bundle must verify its own
    /// signature: exercises RSA PKCS #1 and ECDSA P-256/P-384 on real data.
    #[test]
    fn system_roots_verify_themselves() {
        let Ok(pem) = std::fs::read_to_string("/etc/ssl/certs/ca-certificates.crt") else {
            std::eprintln!("skipped: no system CA bundle");
            return;
        };
        let store = RootStore::from_pem(&pem);
        assert!(store.len() > 50, "{}", store.len());
        let (mut rsa, mut ecdsa, mut skipped) = (0, 0, 0);
        for root in store.roots.iter().filter(|r| r.subject == r.issuer) {
            let (Some(key), Some(alg)) = (&root.key, root.sig_alg) else {
                skipped += 1;
                continue;
            };
            assert_eq!(root.verify_signed_by(key), Ok(()), "{:?}", root.common_name);
            match alg {
                SigAlg::RsaPkcs1(_) => rsa += 1,
                SigAlg::Ecdsa(_) => ecdsa += 1,
            }
        }
        std::eprintln!("roots: {} rsa, {} ecdsa, {} skipped", rsa, ecdsa, skipped);
        assert!(rsa > 20 && ecdsa > 5);
    }

    fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut v = alloc::vec![tag, 0x82, (body.len() >> 8) as u8, body.len() as u8];
        v.extend_from_slice(body);
        v
    }

    /// Unsigned certificate carrying only the given extensions.
    fn with_extensions(exts: &[(&[u8], Vec<u8>)]) -> Certificate {
        let seq = |parts: &[Vec<u8>]| tlv(der::SEQUENCE, &parts.concat());
        let time = tlv(der::UTC_TIME, b"260101000000Z");
        let list: Vec<Vec<u8>> = exts
            .iter()
            .map(|(oid, val)| seq(&[tlv(der::OID, oid), tlv(der::OCTET_STRING, val)]))
            .collect();
        let alg = seq(&[tlv(der::OID, &[0x2a])]);
        let tbs = seq(&[
            tlv(der::INTEGER, &[1]),
            alg.clone(),
            seq(&[]),
            seq(&[time.clone(), time]),
            seq(&[]),
            seq(&[alg.clone(), tlv(der::BIT_STRING, &[0, 0])]),
            tlv(0xa3, &seq(&list)),
        ]);
        let cert = seq(&[tbs, alg, tlv(der::BIT_STRING, &[0, 0])]);
        Certificate::parse(&cert).unwrap()
    }

    #[test]
    fn ca_constraints() {
        let bc = tlv(
            der::SEQUENCE,
            &[tlv(der::BOOLEAN, &[0xff]), tlv(der::INTEGER, &[0])].concat(),
        );
        let ca = with_extensions(&[(OID_BASIC_CONSTRAINTS, bc.clone())]);
        assert!(ca.may_issue(0));
        assert!(!ca.may_issue(1));
        // digitalSignature only: cA is set but keyCertSign is not.
        let ku = tlv(der::BIT_STRING, &[7, 0x80]);
        let no_sign = with_extensions(&[(OID_KEY_USAGE, ku), (OID_BASIC_CONSTRAINTS, bc)]);
        assert!(!no_sign.may_issue(0));
        assert!(!with_extensions(&[]).may_issue(0));
    }

    #[test]
    fn host_names() {
        let mut c = Certificate {
            der: Vec::new(),
            tbs: (0, 0),
            issuer: Vec::new(),
            subject: Vec::new(),
            not_before: 0,
            not_after: 0,
            key: None,
            sig_alg: None,
            signature: Vec::new(),
            is_ca: false,
            path_len: None,
            ip_addresses: alloc::vec![alloc::vec![10, 0, 0, 1]],
            dns_names: alloc::vec![String::from("*.example.com"), String::from("example.com")],
            common_name: None,
        };
        assert!(c.matches_host("www.example.com"));
        assert!(c.matches_host("EXAMPLE.com."));
        assert!(!c.matches_host("a.b.example.com"));
        assert!(!c.matches_host("example.org"));
        assert!(c.matches_host("10.0.0.1"));
        assert!(!c.matches_host("10.0.0.2"));
        assert!(!c.matches_host("[::1]"));
        c.dns_names.clear();
        c.common_name = Some(String::from("example.org"));
        assert!(c.matches_host("example.org"));
    }
}
