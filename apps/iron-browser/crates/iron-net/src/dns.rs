//! DNS stub resolver messages (RFC 1035): A-record queries and answers.
//! The transport (one UDP datagram each way) is the platform's.

use alloc::vec::Vec;

/// Builds a recursive query for the IPv4 addresses of `name`.
pub fn query(id: u16, name: &str) -> Option<Vec<u8>> {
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
    q.extend_from_slice(&[0, 1, 0, 1]);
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
            out.push([data[0], data[1], data[2], data[3]]);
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
