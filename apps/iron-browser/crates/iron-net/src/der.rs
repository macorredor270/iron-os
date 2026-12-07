//! Minimal DER reader (ITU-T X.690) for certificates and signatures.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerError;

pub const SEQUENCE: u8 = 0x30;
pub const SET: u8 = 0x31;
pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const NULL: u8 = 0x05;
pub const OID: u8 = 0x06;
pub const UTC_TIME: u8 = 0x17;
pub const GENERALIZED_TIME: u8 = 0x18;
pub const BOOLEAN: u8 = 0x01;

#[derive(Clone)]
pub struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn peek_tag(&self) -> Option<u8> {
        self.data.first().copied()
    }

    /// Reads one TLV: (tag, contents, whole encoding).
    pub fn any(&mut self) -> Result<(u8, &'a [u8], &'a [u8]), DerError> {
        let d = self.data;
        if d.len() < 2 {
            return Err(DerError);
        }
        let tag = d[0];
        if tag & 0x1f == 0x1f {
            return Err(DerError); // high tag numbers are not used here
        }
        let (len, hdr) = match d[1] {
            l if l < 0x80 => (l as usize, 2),
            0x81..=0x84 => {
                let n = (d[1] & 0x7f) as usize;
                if d.len() < 2 + n {
                    return Err(DerError);
                }
                let mut len = 0usize;
                for &b in &d[2..2 + n] {
                    len = (len << 8) | b as usize;
                }
                (len, 2 + n)
            }
            _ => return Err(DerError),
        };
        if d.len() - hdr < len {
            return Err(DerError);
        }
        self.data = &d[hdr + len..];
        Ok((tag, &d[hdr..hdr + len], &d[..hdr + len]))
    }

    pub fn expect(&mut self, tag: u8) -> Result<&'a [u8], DerError> {
        let (t, body, _) = self.any()?;
        if t == tag { Ok(body) } else { Err(DerError) }
    }

    pub fn sequence(&mut self) -> Result<Reader<'a>, DerError> {
        Ok(Reader::new(self.expect(SEQUENCE)?))
    }

    /// INTEGER contents without the sign-padding zero byte.
    pub fn integer(&mut self) -> Result<&'a [u8], DerError> {
        let mut v = self.expect(INTEGER)?;
        while v.len() > 1 && v[0] == 0 {
            v = &v[1..];
        }
        Ok(v)
    }

    /// BIT STRING contents with no unused bits.
    pub fn bit_string(&mut self) -> Result<&'a [u8], DerError> {
        let v = self.expect(BIT_STRING)?;
        match v.split_first() {
            Some((0, rest)) => Ok(rest),
            _ => Err(DerError),
        }
    }

    /// Optional explicit context tag `[n]`.
    pub fn optional_context(&mut self, n: u8) -> Result<Option<&'a [u8]>, DerError> {
        if self.peek_tag() == Some(0xa0 | n) {
            Ok(Some(self.any()?.1))
        } else {
            Ok(None)
        }
    }
}

/// Seconds since 1970 for a UTCTime/GeneralizedTime `YYMMDDHHMMSSZ` value.
pub fn parse_time(tag: u8, v: &[u8]) -> Result<i64, DerError> {
    let digits = |s: &[u8]| -> Result<i64, DerError> {
        s.iter().try_fold(0i64, |acc, &b| {
            if b.is_ascii_digit() {
                Ok(acc * 10 + (b - b'0') as i64)
            } else {
                Err(DerError)
            }
        })
    };
    let (year, rest) = match tag {
        UTC_TIME if v.len() == 13 => {
            let y = digits(&v[..2])?;
            (if y < 50 { 2000 + y } else { 1900 + y }, &v[2..])
        }
        GENERALIZED_TIME if v.len() == 15 => (digits(&v[..4])?, &v[4..]),
        _ => return Err(DerError),
    };
    if rest[10] != b'Z' {
        return Err(DerError);
    }
    let (mo, d, h, mi, s) = (
        digits(&rest[0..2])?,
        digits(&rest[2..4])?,
        digits(&rest[4..6])?,
        digits(&rest[6..8])?,
        digits(&rest[8..10])?,
    );
    Ok(days_from_civil(year, mo, d) * 86400 + h * 3600 + mi * 60 + s)
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(parse_time(UTC_TIME, b"700101000000Z"), Ok(0));
        assert_eq!(
            parse_time(GENERALIZED_TIME, b"20000301000000Z"),
            Ok(951868800)
        );
        assert_eq!(parse_time(UTC_TIME, b"491231235959Z"), Ok(2524607999));
    }

    #[test]
    fn reader() {
        let data = [0x30, 0x06, 0x02, 0x01, 0x05, 0x02, 0x01, 0x00];
        let mut r = Reader::new(&data);
        let mut seq = r.sequence().unwrap();
        assert_eq!(seq.integer().unwrap(), &[5]);
        assert_eq!(seq.integer().unwrap(), &[0]);
        assert!(seq.is_empty() && r.is_empty());
    }
}
