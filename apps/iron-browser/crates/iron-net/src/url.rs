//! URLs (the subset of WHATWG URL needed by the browser): parsing,
//! relative resolution and form encoding.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    /// Path plus query, always starting with '/'.
    pub path: String,
    pub fragment: Option<String>,
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    }
}

impl Url {
    /// Parses an absolute http(s) URL.
    pub fn parse(input: &str) -> Option<Url> {
        let input = input.trim();
        let (scheme, rest) = input.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        let port = default_port(&scheme)?;
        let (rest, fragment) = match rest.split_once('#') {
            Some((r, f)) => (r, Some(f.to_string())),
            None => (rest, None),
        };
        let split = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(split);
        let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
                (h, p.parse().ok()?)
            }
            _ => (authority, port),
        };
        // An IPv6 literal keeps its brackets, as the Host header needs them.
        let valid = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            Some(v6) => v6.parse::<core::net::Ipv6Addr>().is_ok(),
            None => host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
        };
        if host.is_empty() || !valid {
            return None;
        }
        let path = if path.starts_with('?') {
            format!("/{path}")
        } else if path.is_empty() {
            "/".to_string()
        } else {
            path.to_string()
        };
        Some(Url {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
            path: encode_path(&path),
            fragment,
        })
    }

    pub fn is_https(&self) -> bool {
        matches!(self.scheme.as_str(), "https" | "wss")
    }

    /// `host[:port]` as sent in the Host header.
    pub fn authority(&self) -> String {
        if Some(self.port) == default_port(&self.scheme) {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    pub fn origin(&self) -> String {
        format!("{}://{}", self.scheme, self.authority())
    }

    /// Resolves `href` (absolute, scheme-relative, absolute-path, query or
    /// relative path) against this URL.
    pub fn join(&self, href: &str) -> Option<Url> {
        let href = href.trim();
        if href.contains("://") {
            return Url::parse(href);
        }
        if let Some(rest) = href.strip_prefix("//") {
            return Url::parse(&format!("{}://{rest}", self.scheme));
        }
        if let Some(frag) = href.strip_prefix('#') {
            let mut u = self.clone();
            u.fragment = Some(frag.to_string());
            return Some(u);
        }
        let base_path = self.path.split('?').next().unwrap_or("/");
        let combined = if href.starts_with('/') {
            href.to_string()
        } else if href.starts_with('?') {
            format!("{base_path}{href}")
        } else if href.is_empty() {
            self.path.clone()
        } else {
            let dir = &base_path[..base_path.rfind('/').map_or(0, |i| i + 1)];
            format!("{dir}{href}")
        };
        Url::parse(&format!("{}{}", self.origin(), normalize_dots(&combined)))
    }
}

impl core::fmt::Display for Url {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{}{}", self.origin(), self.path)?;
        if let Some(frag) = &self.fragment {
            write!(f, "#{frag}")?;
        }
        Ok(())
    }
}

/// Removes `.` and `..` segments from the path part.
fn normalize_dots(path_query: &str) -> String {
    let (path, query) = match path_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path_query, None),
    };
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    for (i, seg) in segments.iter().enumerate() {
        match *seg {
            "." => {
                if i == segments.len() - 1 {
                    out.push("");
                }
            }
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
                if i == segments.len() - 1 {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    let mut s = out.join("/");
    if !s.starts_with('/') {
        s.insert(0, '/');
    }
    if let Some(q) = query {
        s.push('?');
        s.push_str(q);
    }
    s
}

/// Percent-encodes bytes that may not appear raw in a request line.
fn encode_path(path: &str) -> String {
    let mut s = String::with_capacity(path.len());
    for b in path.bytes() {
        if b > 0x20 && b < 0x7f && b != b'"' && b != b'<' && b != b'>' && b != b'`' {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// `application/x-www-form-urlencoded` encoding of one name or value.
pub fn form_encode(value: &str) -> String {
    let mut s = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                s.push(b as char)
            }
            b' ' => s.push('+'),
            _ => s.push_str(&format!("%{b:02X}")),
        }
    }
    s
}

/// Encodes name/value pairs as a form body or query string.
pub fn form_data(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(n, v)| format!("{}={}", form_encode(n), form_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Decodes `%XX` escapes (and `+` as space when `plus` is set).
pub fn percent_decode(s: &str, plus: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hex = core::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' if plus => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_literal_hosts() {
        let u = Url::parse("http://[::1]:3000/a").unwrap();
        assert_eq!((u.host.as_str(), u.port), ("[::1]", 3000));
        assert_eq!(Url::parse("http://[fe80::1]/").unwrap().port, 80);
        assert!(Url::parse("http://[zz]/").is_none());
        assert!(Url::parse("http://::1/").is_none());
    }

    #[test]
    fn parse_and_join() {
        let u = Url::parse("HTTPS://Example.com:8443/a/b/c.html?x=1#top").unwrap();
        assert_eq!(
            (u.host.as_str(), u.port, u.path.as_str()),
            ("example.com", 8443, "/a/b/c.html?x=1")
        );
        assert_eq!(u.fragment.as_deref(), Some("top"));
        assert_eq!(
            u.join("d.html").unwrap().to_string(),
            "https://example.com:8443/a/b/d.html"
        );
        assert_eq!(
            u.join("../e").unwrap().to_string(),
            "https://example.com:8443/a/e"
        );
        assert_eq!(u.join("/root?q=2").unwrap().path, "/root?q=2");
        assert_eq!(u.join("?q=3").unwrap().path, "/a/b/c.html?q=3");
        assert_eq!(
            u.join("//other.org/x").unwrap().to_string(),
            "https://other.org/x"
        );
        assert_eq!(u.join("http://h.net").unwrap().to_string(), "http://h.net/");
        assert_eq!(Url::parse("http://h.net?q=1").unwrap().path, "/?q=1");
        assert_eq!(Url::parse("http://h.net/a b").unwrap().path, "/a%20b");
        assert!(Url::parse("ftp://h.net/").is_none());
        assert_eq!(
            form_data(&[("q".into(), "rust lenguaje ñ&".into())]),
            "q=rust+lenguaje+%C3%B1%26"
        );
        assert_eq!(percent_decode("a%20b+c%C3%B1", true), "a b cñ");
    }
}
