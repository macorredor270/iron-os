//! HTTP/1.1 client (RFC 9112) over plain TCP or TLS 1.3, with redirects,
//! chunked bodies, cookies and charset conversion to UTF-8.

use crate::tls::{self, Config, TlsError, TlsStream, Transport};
use crate::url::Url;
use crate::x509::RootStore;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// What a platform provides: TCP connections, randomness and the time.
pub trait Platform {
    type Conn: Transport;
    /// Resolves `host` and opens a TCP connection.
    fn connect(&mut self, host: &str, port: u16) -> Result<Self::Conn, String>;
    fn random(&mut self, buf: &mut [u8]);
    /// Seconds since 1970, if the platform has a real-time clock.
    fn now(&self) -> Option<i64>;
}

/// Chrome-compatible on purpose: sites such as Google only send their real
/// page (and not the no-JavaScript fallback) to browsers they recognise.
/// IRON still identifies itself at the end for servers that care.
pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 IRON-Browser/0.1";
/// Largest body accepted.
pub const MAX_BODY: usize = 4 << 20;
/// Largest body after decompression (gzip / deflate).
pub const MAX_DECODED: usize = 16 << 20;

/// Undoes `Content-Encoding: gzip | deflate` (other codings are refused
/// in `Accept-Encoding`, so the body is returned as it came).
pub fn decode_body(encoding: Option<&str>, body: Vec<u8>) -> Result<Vec<u8>, String> {
    use iron_image::inflate::{InflateError, inflate_gzip, inflate_raw, inflate_zlib};
    let coding = encoding.unwrap_or("").trim().to_ascii_lowercase();
    let result = match coding.as_str() {
        "gzip" | "x-gzip" => inflate_gzip(&body, MAX_DECODED),
        // "deflate" should be zlib; some servers send raw DEFLATE.
        "deflate" => inflate_zlib(&body, MAX_DECODED)
            .or_else(|_| inflate_raw(&body, MAX_DECODED).map(|(d, _)| d)),
        _ => return Ok(body),
    };
    result.map_err(|e| match e {
        InflateError::TooLarge => {
            format!("página demasiado grande (más de {} MiB)", MAX_DECODED >> 20)
        }
        _ => String::from("la respuesta comprimida está dañada"),
    })
}
const MAX_REDIRECTS: usize = 10;

#[derive(Clone, Debug)]
pub struct Response {
    pub url: Url,
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Security summary ("TLS 1.3 · …") or "sin cifrar".
    pub security: String,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn content_type(&self) -> String {
        self.header("content-type")
            .unwrap_or("text/html")
            .to_ascii_lowercase()
    }

    /// Body as UTF-8 text (ISO-8859-1/Windows-1252 converted).
    pub fn text(&self) -> String {
        let ct = self.content_type();
        let latin1 =
            ct.contains("iso-8859-1") || ct.contains("windows-1252") || ct.contains("latin1");
        if latin1 || core::str::from_utf8(&self.body).is_err() && !ct.contains("utf-8") {
            self.body.iter().map(|&b| b as char).collect()
        } else {
            String::from_utf8_lossy(&self.body).into_owned()
        }
    }
}

struct Cookie {
    domain: String,
    host_only: bool,
    path: String,
    name: String,
    value: String,
    secure: bool,
    http_only: bool,
}

/// Whether a cookie `Domain` is too broad to share between sites.
// shortcut: not the Public Suffix List. It covers bare TLDs, IPv4 addresses and
// "com.xx"-style suffixes, but not e.g. github.io; embed the list if that matters.
fn public_suffix(d: &str) -> bool {
    let Some((second, tld)) = d.split_once('.') else {
        return true;
    };
    d.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || (tld.len() == 2
            && matches!(
                second,
                "com" | "net" | "org" | "co" | "edu" | "gov" | "ac" | "or" | "ne"
            ))
}

#[derive(Default)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
}

impl CookieJar {
    pub fn store(&mut self, url: &Url, header: &str) {
        let mut parts = header.split(';');
        let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else {
            return;
        };
        let mut cookie = Cookie {
            domain: url.host.clone(),
            host_only: true,
            path: String::from("/"),
            name: name.trim().to_string(),
            value: value.trim().to_string(),
            secure: false,
            http_only: false,
        };
        let mut expired = false;
        for attr in parts {
            let (k, v) = attr.split_once('=').unwrap_or((attr, ""));
            match k.trim().to_ascii_lowercase().as_str() {
                "domain" => {
                    let d = v.trim().trim_start_matches('.').to_ascii_lowercase();
                    // Only the host itself or a parent domain of it.
                    let parent = url.host.ends_with(&format!(".{d}"));
                    if (parent || url.host == d) && !public_suffix(&d) {
                        cookie.domain = d;
                        cookie.host_only = false;
                    } else if url.host != d {
                        return;
                    }
                }
                "path" if v.starts_with('/') => cookie.path = v.trim().to_string(),
                "secure" => cookie.secure = true,
                "httponly" => cookie.http_only = true,
                "max-age" => expired |= v.trim().starts_with('-') || v.trim() == "0",
                _ => {}
            }
        }
        self.cookies.retain(|c| {
            !(c.name == cookie.name && c.domain == cookie.domain && c.path == cookie.path)
        });
        if !expired {
            self.cookies.push(cookie);
        }
    }

    pub fn header_for(&self, url: &Url) -> Option<String> {
        self.header_filtered(url, false)
    }

    /// Cookie header for `document.cookie`: `HttpOnly` cookies are hidden.
    pub fn header_for_js(&self, url: &Url) -> Option<String> {
        self.header_filtered(url, true)
    }

    fn header_filtered(&self, url: &Url, js: bool) -> Option<String> {
        let path = url.path.split('?').next().unwrap_or("/");
        let list: Vec<String> = self
            .cookies
            .iter()
            .filter(|c| {
                if js && c.http_only {
                    return false;
                }
                let domain_ok = if c.host_only {
                    url.host == c.domain
                } else {
                    url.host == c.domain || url.host.ends_with(&format!(".{}", c.domain))
                };
                domain_ok && path.starts_with(&c.path) && (!c.secure || url.is_https())
            })
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        (!list.is_empty()).then(|| list.join("; "))
    }

    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }
}

enum Stream<C: Transport> {
    Plain(C),
    Tls(Box<TlsStream<C>>),
}

impl<C: Transport> Stream<C> {
    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            Stream::Plain(c) => c.write_all(data),
            Stream::Tls(t) => t.write_all(data).map_err(|e| e.to_string()),
        }
    }
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        match self {
            Stream::Plain(c) => c.read(buf),
            Stream::Tls(t) => t.read(buf).map_err(|e| e.to_string()),
        }
    }
}

pub struct Client<P: Platform> {
    pub platform: P,
    pub roots: RootStore,
    pub cookies: CookieJar,
}

/// A request body for POST forms.
pub struct Body<'a> {
    /// HTTP method (`POST`, `PUT`, `PATCH`, `DELETE`…).
    pub method: &'a str,
    pub content_type: &'a str,
    pub data: &'a [u8],
    /// Extra request headers from `fetch`/XHR. `Host`, `Content-Length`,
    /// `Content-Type`, `Cookie` and `Connection` are set by the client.
    pub headers: &'a [(String, String)],
}

impl<P: Platform> Client<P> {
    pub fn new(platform: P, roots: RootStore) -> Self {
        Self {
            platform,
            roots,
            cookies: CookieJar::default(),
        }
    }

    /// GET (or POST with `body`) following redirects.
    pub fn fetch(&mut self, url: &Url, body: Option<Body>) -> Result<Response, String> {
        let mut url = url.clone();
        let mut post = body.map(|b| {
            (
                b.method.to_string(),
                b.content_type.to_string(),
                b.data.to_vec(),
                b.headers.to_vec(),
            )
        });
        for _ in 0..=MAX_REDIRECTS {
            let resp = self.request(
                &url,
                post.as_ref()
                    .map(|(m, t, d, h)| (m.as_str(), t.as_str(), d.as_slice(), h.as_slice())),
            )?;
            let location = resp.header("location").map(String::from);
            match (resp.status, location) {
                (301 | 302 | 303 | 307 | 308, Some(loc)) => {
                    let next = url
                        .join(&loc)
                        .ok_or_else(|| format!("redirección no válida: {loc}"))?;
                    if !matches!(resp.status, 307 | 308) {
                        post = None;
                    }
                    url = next;
                }
                _ => return Ok(resp),
            }
        }
        Err(String::from("demasiadas redirecciones"))
    }

    fn request(
        &mut self,
        url: &Url,
        body: Option<(&str, &str, &[u8], &[(String, String)])>,
    ) -> Result<Response, String> {
        let conn = self.platform.connect(&url.host, url.port)?;
        let (mut stream, security) = if url.is_https() {
            let mut random = [0u8; 96];
            self.platform.random(&mut random);
            let config = Config {
                roots: &self.roots,
                now: self.platform.now(),
            };
            let tls = TlsStream::connect(conn, &url.host, &config, &random)
                .map_err(|e: TlsError| e.to_string())?;
            let desc = tls::describe(&tls.info);
            (Stream::Tls(Box::new(tls)), desc)
        } else {
            (Stream::Plain(conn), String::from("sin cifrar (HTTP)"))
        };
        let method = body.map(|(m, ..)| m).unwrap_or("GET");
        let mut req = format!(
            "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: text/html,application/xhtml+xml,image/webp,image/svg+xml,text/plain;q=0.9,*/*;q=0.5\r\nAccept-Language: es-ES,es;q=0.9,en;q=0.6\r\nAccept-Encoding: gzip, deflate\r\nConnection: close\r\n",
            url.path,
            url.authority()
        );
        if let Some(c) = self.cookies.header_for(url) {
            req.push_str(&format!("Cookie: {c}\r\n"));
        }
        if let Some((_, ct, data, headers)) = body {
            for (name, value) in headers {
                let lower = name.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "host" | "content-length" | "content-type" | "cookie" | "connection"
                ) || name.contains(['\r', '\n'])
                    || value.contains(['\r', '\n'])
                {
                    continue;
                }
                req.push_str(&format!("{name}: {value}\r\n"));
            }
            req.push_str(&format!(
                "Content-Type: {ct}\r\nContent-Length: {}\r\n",
                data.len()
            ));
        }
        req.push_str("\r\n");
        let mut bytes = req.into_bytes();
        if let Some((_, _, data, _)) = body {
            bytes.extend_from_slice(data);
        }
        stream.write_all(&bytes)?;

        let mut raw = Vec::new();
        let mut buf = [0u8; 16384];
        let header_end = loop {
            if let Some(i) = find(&raw, b"\r\n\r\n") {
                break i;
            }
            let n = stream.read(&mut buf)?;
            if n == 0 {
                return Err(String::from("respuesta HTTP incompleta"));
            }
            raw.extend_from_slice(&buf[..n]);
            if raw.len() > 256 * 1024 {
                return Err(String::from("cabeceras HTTP demasiado grandes"));
            }
        };
        let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let mut sp = status_line.splitn(3, ' ');
        let version = sp.next().unwrap_or("");
        if !version.starts_with("HTTP/1.") {
            return Err(format!("respuesta no HTTP: {status_line}"));
        }
        let status: u16 = sp
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or("código HTTP inválido")?;
        let reason = sp.next().unwrap_or("").to_string();
        let mut headers = Vec::new();
        for line in lines {
            if let Some((n, v)) = line.split_once(':') {
                headers.push((n.trim().to_string(), v.trim().to_string()));
            }
        }
        for (n, v) in &headers {
            if n.eq_ignore_ascii_case("set-cookie") {
                self.cookies.store(url, v);
            }
        }
        let mut rest = raw[header_end + 4..].to_vec();
        let get = |name: &str| {
            headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
        };
        let chunked =
            get("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
        let length: Option<usize> = get("content-length").and_then(|v| v.parse().ok());
        let no_body =
            method == "HEAD" || status == 204 || status == 304 || (100..200).contains(&status);
        let body = if no_body {
            Vec::new()
        } else if chunked {
            read_chunked(&mut stream, rest)?
        } else {
            let want = length.unwrap_or(usize::MAX);
            while rest.len() < want {
                let n = stream.read(&mut buf)?;
                if n == 0 {
                    if length.is_some() {
                        return Err(String::from("respuesta HTTP incompleta"));
                    }
                    break;
                }
                rest.extend_from_slice(&buf[..n]);
                if rest.len() > MAX_BODY {
                    return Err(format!(
                        "página demasiado grande (más de {} MiB)",
                        MAX_BODY >> 20
                    ));
                }
            }
            rest.truncate(want.min(rest.len()));
            rest
        };
        if let Stream::Tls(t) = &mut stream {
            t.close();
        }
        let body = decode_body(get("content-encoding").as_deref(), body)?;
        Ok(Response {
            url: url.clone(),
            status,
            reason,
            headers,
            body,
            security,
        })
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn read_chunked<C: Transport>(
    stream: &mut Stream<C>,
    mut data: Vec<u8>,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let mut buf = [0u8; 16384];
    let mut pos = 0;
    loop {
        // Ensure a full size line.
        let line_end = loop {
            if let Some(i) = find(&data[pos..], b"\r\n") {
                break pos + i;
            }
            let n = stream.read(&mut buf)?;
            if n == 0 {
                return Err(String::from("respuesta HTTP incompleta"));
            }
            data.extend_from_slice(&buf[..n]);
        };
        let size_text = core::str::from_utf8(&data[pos..line_end]).unwrap_or("");
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| String::from("chunk HTTP inválido"))?;
        if size == 0 {
            return Ok(body);
        }
        let start = line_end + 2;
        while data.len() < start + size + 2 {
            let n = stream.read(&mut buf)?;
            if n == 0 {
                return Err(String::from("respuesta HTTP incompleta"));
            }
            data.extend_from_slice(&buf[..n]);
        }
        body.extend_from_slice(&data[start..start + size]);
        if body.len() > MAX_BODY {
            return Err(format!(
                "página demasiado grande (más de {} MiB)",
                MAX_BODY >> 20
            ));
        }
        pos = start + size + 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_only_cookies_are_hidden_from_javascript() {
        let url = Url::parse("http://iron.test/a/b").unwrap();
        let mut jar = CookieJar::default();
        jar.store(&url, "sid=1; HttpOnly; Path=/");
        jar.store(&url, "theme=dark; Path=/");
        let all = jar.header_for(&url).unwrap();
        assert!(all.contains("sid=1"));
        assert!(all.contains("theme=dark"));
        assert_eq!(jar.header_for_js(&url).unwrap(), "theme=dark");
    }

    #[test]
    fn compressed_bodies() {
        let text = b"<p>hola</p>".to_vec();
        assert_eq!(decode_body(None, text.clone()).unwrap(), text);
        // "hola" as a raw DEFLATE stored block, then as zlib.
        let raw = alloc::vec![1, 4, 0, 0xfb, 0xff, b'h', b'o', b'l', b'a'];
        assert_eq!(decode_body(Some("deflate"), raw).unwrap(), b"hola");
        let mut zlib = alloc::vec![0x78, 0x01, 1, 4, 0, 0xfb, 0xff, b'h', b'o', b'l', b'a'];
        zlib.extend_from_slice(&iron_image::inflate::adler32(b"hola").to_be_bytes());
        assert_eq!(decode_body(Some("Deflate"), zlib).unwrap(), b"hola");
        assert!(decode_body(Some("gzip"), b"not gzip".to_vec()).is_err());
    }

    struct Closed;
    impl Transport for Closed {
        fn read(&mut self, _: &mut [u8]) -> Result<usize, String> {
            Ok(0)
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn truncated_chunked_body_is_an_error() {
        for data in [&b"5\r\nho"[..], b"2\r\nho\r\n"] {
            assert!(read_chunked(&mut Stream::Plain(Closed), data.to_vec()).is_err());
        }
    }

    #[test]
    fn cookie_public_suffix() {
        let mut jar = CookieJar::default();
        let u = Url::parse("https://www.shop.co.uk/").unwrap();
        jar.store(&u, "A=1; Domain=co.uk");
        jar.store(&u, "B=1; Domain=uk");
        assert_eq!(jar.len(), 0);
        jar.store(&u, "C=1; Domain=shop.co.uk");
        assert_eq!(jar.len(), 1);
    }

    #[test]
    fn cookies() {
        let mut jar = CookieJar::default();
        let u = Url::parse("https://www.google.com/search?q=1").unwrap();
        jar.store(&u, "SOCS=abc; Domain=.google.com; Path=/; Secure");
        jar.store(&u, "NID=1; path=/");
        jar.store(&u, "EVIL=1; Domain=example.com");
        assert_eq!(jar.len(), 2);
        assert_eq!(jar.header_for(&u).unwrap(), "SOCS=abc; NID=1");
        let consent = Url::parse("https://consent.google.com/save").unwrap();
        assert_eq!(jar.header_for(&consent).unwrap(), "SOCS=abc");
        assert!(
            jar.header_for(&Url::parse("http://www.google.com/").unwrap())
                .unwrap()
                == "NID=1"
        );
        jar.store(&u, "NID=gone; Max-Age=0");
        assert_eq!(jar.header_for(&u).unwrap(), "SOCS=abc");
    }
}
