//! DNS stub resolver messages (RFC 1035, 3596): A and AAAA queries and answers.
//! The transport (one UDP datagram each way) is the platform's.

use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Builds a recursive query for the IPv4 addresses of `name`.
pub fn query(id: u16, name: &str) -> Option<Vec<u8>> {
    build(id, name, 1)
}

/// The same for the IPv6 (AAAA) addresses.
pub fn query_aaaa(id: u16, name: &str) -> Option<Vec<u8>> {
    build(id, name, 28)
}

fn build(id: u16, name: &str, kind: u8) -> Option<Vec<u8>> {
    let mut q = Vec::with_capacity(18 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&[0, kind, 0, 1]);
    Some(q)
}

/// Skips a (possibly compressed) name starting at `pos`.
fn skip_name(m: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *m.get(pos)? as usize;
        if len == 0 {
            return Some(pos + 1);
        }
        if len & 0xc0 == 0xc0 {
            return Some(pos + 2);
        }
        pos += 1 + len;
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DnsError {
    Malformed,
    WrongId,
    NotFound,
    ServerFailure(u8),
}

/// IPv4 addresses in the answer section of a response to query `id`.
pub fn parse_answer(m: &[u8], id: u16) -> Result<Vec<[u8; 4]>, DnsError> {
    let v4: Vec<[u8; 4]> = parse_addresses(m, id)?
        .into_iter()
        .filter_map(|a| match a {
            IpAddr::V4(a) => Some(a.octets()),
            IpAddr::V6(_) => None,
        })
        .collect();
    if v4.is_empty() {
        Err(DnsError::NotFound)
    } else {
        Ok(v4)
    }
}

/// Order in which to try connecting: IPv6 first, alternating families so one
/// broken family costs a single failed attempt before the other is tried.
pub fn connect_order(v6: &[IpAddr], v4: &[IpAddr]) -> Vec<IpAddr> {
    (0..v6.len().max(v4.len()))
        .flat_map(|i| [v6.get(i), v4.get(i)])
        .flatten()
        .copied()
        .collect()
}

/// Tries each address until one connects; the last error if none does.
pub fn first_connected<T>(
    addrs: &[IpAddr],
    mut connect: impl FnMut(IpAddr) -> Result<T, String>,
) -> Result<T, String> {
    let mut last = String::from("sin direcciones");
    for &addr in addrs {
        match connect(addr) {
            Ok(c) => return Ok(c),
            Err(e) => last = alloc::format!("{addr}: {e}"),
        }
    }
    Err(last)
}

/// Smallest TTL among the answer records of a well-formed response.
pub fn min_ttl(m: &[u8]) -> Option<u32> {
    let count = |at: usize| Some(u16::from_be_bytes([*m.get(at)?, *m.get(at + 1)?]));
    let mut pos = 12;
    for _ in 0..count(4)? {
        pos = skip_name(m, pos)? + 4;
    }
    let mut ttl: Option<u32> = None;
    for _ in 0..count(6)? {
        pos = skip_name(m, pos)?;
        let h = m.get(pos..pos + 10)?;
        let t = u32::from_be_bytes([h[4], h[5], h[6], h[7]]);
        ttl = Some(ttl.map_or(t, |x| x.min(t)));
        pos += 10 + u16::from_be_bytes([h[8], h[9]]) as usize;
    }
    ttl
}

const CACHE_ENTRIES: usize = 64;
/// TTLs are honoured up to this; "no such name" is remembered briefly.
const CACHE_MAX_TTL: u32 = 300;
pub const NEGATIVE_TTL: u32 = 10;

/// Resolved names; an empty address list records that there is none.
#[derive(Default)]
pub struct Cache {
    /// (name, addresses, expiry), oldest first.
    entries: Vec<(String, Vec<IpAddr>, i64)>,
}

impl Cache {
    pub fn get(&mut self, host: &str, now: i64) -> Option<&[IpAddr]> {
        self.entries.retain(|e| e.2 > now);
        self.entries
            .iter()
            .find(|e| e.0.eq_ignore_ascii_case(host))
            .map(|e| e.1.as_slice())
    }

    pub fn put(&mut self, host: &str, addrs: &[IpAddr], ttl: u32, now: i64) {
        self.entries.retain(|e| !e.0.eq_ignore_ascii_case(host));
        if ttl == 0 {
            return;
        }
        if self.entries.len() >= CACHE_ENTRIES {
            self.entries.remove(0);
        }
        let expiry = now.saturating_add(ttl.min(CACHE_MAX_TTL) as i64);
        self.entries
            .push((String::from(host), addrs.to_vec(), expiry));
    }
}

/// A and AAAA addresses in the answer section of a response to query `id`.
pub fn parse_addresses(m: &[u8], id: u16) -> Result<Vec<IpAddr>, DnsError> {
    if m.len() < 12 {
        return Err(DnsError::Malformed);
    }
    if u16::from_be_bytes([m[0], m[1]]) != id || m[2] & 0x80 == 0 {
        return Err(DnsError::WrongId);
    }
    match m[3] & 0x0f {
        0 => {}
        3 => return Err(DnsError::NotFound),
        rc => return Err(DnsError::ServerFailure(rc)),
    }
    let qd = u16::from_be_bytes([m[4], m[5]]) as usize;
    let an = u16::from_be_bytes([m[6], m[7]]) as usize;
    let mut pos = 12;
    for _ in 0..qd {
        pos = skip_name(m, pos).ok_or(DnsError::Malformed)? + 4;
    }
    let mut out = Vec::new();
    for _ in 0..an {
        pos = skip_name(m, pos).ok_or(DnsError::Malformed)?;
        let h = m.get(pos..pos + 10).ok_or(DnsError::Malformed)?;
        let (kind, class) = (
            u16::from_be_bytes([h[0], h[1]]),
            u16::from_be_bytes([h[2], h[3]]),
        );
        let len = u16::from_be_bytes([h[8], h[9]]) as usize;
        let data = m.get(pos + 10..pos + 10 + len).ok_or(DnsError::Malformed)?;
        if kind == 1 && class == 1 && len == 4 {
            out.push(IpAddr::V4(Ipv4Addr::new(
                data[0], data[1], data[2], data[3],
            )));
        } else if kind == 28
            && class == 1
            && let Ok(a) = <[u8; 16]>::try_from(data)
        {
            out.push(IpAddr::V6(Ipv6Addr::from(a)));
        }
        pos += 10 + len;
    }
    if out.is_empty() {
        Err(DnsError::NotFound)
    } else {
        Ok(out)
    }
}

/// Parses `a.b.c.d`.
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = s.split('.');
    for b in out.iter_mut() {
        *b = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// First `nameserver` of a resolv.conf.
pub fn nameserver(resolv_conf: &str) -> Option<[u8; 4]> {
    resolv_conf
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .find_map(|v| parse_ipv4(v.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aaaa_answer_and_order() {
        let mut r = query_aaaa(7, "a.test").unwrap();
        r[2] = 0x81;
        r[7] = 1;
        r.extend_from_slice(&[0xc0, 12, 0, 28, 0, 1, 0, 0, 0, 60, 0, 16]);
        r.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        let v6 = parse_addresses(&r, 7).unwrap();
        assert_eq!(v6, [IpAddr::V6(Ipv6Addr::LOCALHOST)]);
        assert_eq!(parse_answer(&r, 7), Err(DnsError::NotFound));
        let v4 = [IpAddr::V4(Ipv4Addr::LOCALHOST); 2];
        assert_eq!(connect_order(&v6, &v4), [v6[0], v4[0], v4[1]]);
    }

    #[test]
    fn falls_back_to_the_next_address() {
        let addrs = [
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
        ];
        let only_v4 = |a: IpAddr| {
            if a.is_ipv4() {
                Ok(a)
            } else {
                Err(String::from("no"))
            }
        };
        assert_eq!(first_connected(&addrs, only_v4), Ok(addrs[1]));
        assert!(first_connected(&addrs[..1], only_v4).is_err());
    }

    #[test]
    fn cache_honours_ttl_and_bound() {
        let mut c = Cache::default();
        let a = [IpAddr::V4(Ipv4Addr::LOCALHOST)];
        c.put("a.test", &a, 30, 0);
        assert_eq!(c.get("A.TEST", 29), Some(&a[..]));
        assert_eq!(c.get("a.test", 30), None);
        for i in 0..=CACHE_ENTRIES {
            c.put(&alloc::format!("h{i}"), &[], 1000, 0);
        }
        assert_eq!(c.get("h0", 0), None);
        assert_eq!(c.get("h1", 0), Some(&[][..]));
        assert_eq!(c.get("h1", CACHE_MAX_TTL as i64), None);
    }

    #[test]
    fn query_and_answer() {
        let q = query(0x1234, "www.example.com").unwrap();
        assert_eq!(&q[12..17], b"\x03www\x07");
        // Response: the question echoed, a CNAME then an A record using
        // compression pointers.
        let mut r = q.clone();
        r[2] = 0x81;
        r[3] = 0x80;
        r[7] = 2; // two answers
        r.extend_from_slice(&[0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 60, 0, 2, 0xc0, 16]);
        r.extend_from_slice(&[0xc0, 16, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 93, 184, 216, 34]);
        assert_eq!(
            parse_answer(&r, 0x1234),
            Ok(alloc::vec![[93, 184, 216, 34]])
        );
        assert_eq!(parse_answer(&r, 0x9999), Err(DnsError::WrongId));
        r[3] = 0x83;
        assert_eq!(parse_answer(&r, 0x1234), Err(DnsError::NotFound));
        assert_eq!(
            nameserver("# x\nnameserver 10.0.2.3\n"),
            Some([10, 0, 2, 3])
        );
        assert_eq!(parse_ipv4("1.2.3"), None);
    }
}
