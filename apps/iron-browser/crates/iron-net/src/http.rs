//! HTTP/1.1 client (RFC 9112) over plain TCP or TLS 1.3, with redirects,
//! chunked bodies, cookies and charset conversion to UTF-8.

use crate::cache::{self, HttpCache, Lookup};
use crate::tls::{self, Config, Ticket, TlsError, TlsStream, Transport, readable, run, send};
use crate::url::Url;
use crate::websocket::{self, WebSocket};
use crate::x509::RootStore;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::task::Wake;
use alloc::vec::Vec;
use core::cell::Cell;
use core::future::{Future, poll_fn};
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, Waker};

/// What a platform provides: TCP connections, randomness and the time.
pub trait Platform {
    type Conn: Transport + 'static;
    /// Resolves `host` and opens a TCP connection.
    fn connect(&mut self, host: &str, port: u16) -> Result<Self::Conn, String>;
    /// Like `connect`, but may return before the connection is up
    /// (`Transport::connected`).
    fn connect_start(&mut self, host: &str, port: u16) -> Result<Self::Conn, String> {
        self.connect(host, port)
    }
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

/// A plain or TLS connection.
pub enum Stream<C: Transport> {
    Plain(C),
    Tls(Box<TlsStream<C>>),
}

impl<C: Transport> Stream<C> {
    /// The platform connection underneath, e.g. to poll its descriptor.
    pub fn connection(&self) -> &C {
        match self {
            Stream::Plain(c) => c,
            Stream::Tls(t) => t.transport(),
        }
    }

    async fn read_step(&mut self, buf: &mut [u8], step: bool) -> Result<usize, String> {
        match self {
            Stream::Plain(c) => {
                readable(c, step).await?;
                c.read(buf)
            }
            Stream::Tls(t) => {
                t.step = step;
                t.read_async(buf).await.map_err(|e| e.to_string())
            }
        }
    }
}

impl<C: Transport> Transport for Stream<C> {
    fn ready(&mut self) -> Result<bool, String> {
        match self {
            Stream::Plain(c) => c.ready(),
            Stream::Tls(t) => t.ready().map_err(|e| e.to_string()),
        }
    }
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

/// A WebSocket waiting for the server to accept the upgrade.
pub struct PendingWebSocket<C: Transport> {
    stream: Option<Stream<C>>,
    raw: Vec<u8>,
    key: String,
    url: Url,
    protocols: Vec<String>,
}

impl<C: Transport> PendingWebSocket<C> {
    /// The connection, to poll its descriptor.
    pub fn connection(&self) -> Option<&C> {
        self.stream.as_ref().map(Stream::connection)
    }

    /// The open socket once the answer is in; `None` while it is not.
    pub fn poll(
        &mut self,
        cookies: &mut CookieJar,
    ) -> Result<Option<WebSocket<Stream<C>>>, String> {
        loop {
            if let Some(socket) = self.finish(cookies)? {
                return Ok(Some(socket));
            }
            let ready = match &mut self.stream {
                Some(s) => s.ready()?,
                None => false,
            };
            if !ready {
                return Ok(None);
            }
            self.fill()?;
        }
    }

    fn fill(&mut self) -> Result<(), String> {
        let incomplete = || String::from("respuesta WebSocket incompleta");
        let mut buf = alloc::vec![0u8; 4096];
        let n = self
            .stream
            .as_mut()
            .ok_or_else(incomplete)?
            .read(&mut buf)?;
        if n == 0 || self.raw.len() > 64 * 1024 {
            return Err(incomplete());
        }
        self.raw.extend_from_slice(&buf[..n]);
        Ok(())
    }

    /// Checks the answer if its headers are complete.
    fn finish(&mut self, cookies: &mut CookieJar) -> Result<Option<WebSocket<Stream<C>>>, String> {
        let Some(end) = find(&self.raw, b"\r\n\r\n") else {
            return Ok(None);
        };
        let raw = core::mem::take(&mut self.raw);
        let head = String::from_utf8_lossy(&raw[..end]).into_owned();
        let mut lines = head.split("\r\n");
        let switching = lines.next().is_some_and(|l| l.starts_with("HTTP/1.1 101"));
        let (mut upgraded, mut accepted, mut protocol) = (false, false, None);
        let mut extended = false; // none was offered
        for (name, value) in lines.filter_map(|l| l.split_once(':')) {
            let value = value.trim();
            match name.trim().to_ascii_lowercase().as_str() {
                "upgrade" => upgraded = value.eq_ignore_ascii_case("websocket"),
                "sec-websocket-accept" => accepted = value == websocket::accept_key(&self.key),
                "sec-websocket-protocol" => protocol = Some(value.to_string()),
                "sec-websocket-extensions" => extended = true,
                "set-cookie" => cookies.store(&self.url, value),
                _ => {}
            }
        }
        let offered = protocol
            .as_deref()
            .is_none_or(|p| self.protocols.iter().any(|o| o == p));
        if !(switching && upgraded && accepted && offered && !extended) {
            return Err(String::from("el servidor rechazó el WebSocket"));
        }
        Ok(self
            .stream
            .take()
            .map(|stream| WebSocket::new(stream, raw[end + 4..].to_vec(), protocol)))
    }
}

pub struct Client<P: Platform> {
    pub platform: P,
    pub roots: Rc<RootStore>,
    pub cookies: CookieJar,
    pub cache: HttpCache,
    /// Origin of the top-level page making requests. Cache entries are only
    /// shared within it; while unknown (`None`) the cache is not used.
    pub partition: Option<String>,
    /// Keep-alive connections, oldest first; at most `MAX_IDLE`, and
    /// `MAX_IDLE_PER_HOST` to one server.
    idle: Vec<Idle<P::Conn>>,
    /// Unused TLS tickets by (partition, port, ticket), oldest first.
    tickets: Vec<(String, u16, Ticket)>,
}

/// Idle connections kept, per server and in all: a page draws on several
/// servers, and each dropped connection is another TLS handshake.
const MAX_IDLE_PER_HOST: usize = 6;
const MAX_IDLE: usize = 24;
/// Seconds a `Pending` request may go without progress in each phase, and
/// in all.
const CONNECT_SECONDS: i64 = 30;
const TLS_SECONDS: i64 = 30;
const RESPONSE_SECONDS: i64 = 30;
const BODY_IDLE_SECONDS: i64 = 30;
const TOTAL_SECONDS: i64 = 600;

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Connect,
    Tls,
    /// Sending the request and waiting for the headers.
    Response,
    Body,
}

/// What a request in flight tells its `Pending`.
struct Status {
    phase: Cell<Phase>,
    /// Bumped on every read or partial write.
    progress: Cell<u32>,
    fd: Cell<i32>,
    write: Cell<bool>,
}

impl Status {
    fn advance(&self) {
        // Headers trickling in do not extend their limit.
        if self.phase.get() != Phase::Response {
            self.progress.set(self.progress.get().wrapping_add(1));
        }
    }
}

struct Woken(AtomicBool);
impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Relaxed);
    }
}
const MAX_TICKETS: usize = 16;
/// Servers and NATs drop quiet connections without saying so.
const IDLE_SECONDS: i64 = 30;

struct Idle<C: Transport> {
    https: bool,
    host: String,
    port: u16,
    stream: Stream<C>,
    security: String,
    /// When it was returned to the pool, if the platform has a clock.
    since: Option<i64>,
}

struct Failed {
    /// A TLS ticket that was never offered, to keep.
    ticket: Option<Box<Ticket>>,
    /// `Set-Cookie` values of a response whose body failed.
    cookies: Vec<String>,
    /// Nothing came back: a reused connection may simply have been closed.
    unanswered: bool,
    error: String,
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
            roots: Rc::new(roots),
            cookies: CookieJar::default(),
            cache: HttpCache::default(),
            partition: None,
            idle: Vec::new(),
            tickets: Vec::new(),
        }
    }

    /// Call before loading a page, with its URL; `None` for local pages.
    pub fn set_top_level(&mut self, url: Option<&Url>) {
        self.partition = url.map(Url::origin);
    }

    /// GET (or POST with `body`) following redirects.
    pub fn fetch(&mut self, url: &Url, body: Option<Body>) -> Result<Response, String> {
        let post = body.map(|b| {
            (
                b.method.to_string(),
                b.content_type.to_string(),
                b.data.to_vec(),
                b.headers.to_vec(),
            )
        });
        let mut pending = self.pending(url, post, false);
        loop {
            if let Some(result) = pending.poll(self) {
                return result;
            }
        }
    }

    /// A GET that advances with `Pending::poll`; dropping it closes its
    /// connection. Name resolution and sends still block.
    pub fn start(&mut self, url: &Url) -> Pending<P::Conn> {
        self.pending(url, None, true)
    }

    /// Like `start`, with a method, body and headers (forms, XHR).
    pub fn start_request(&mut self, url: &Url, post: Option<Post>) -> Pending<P::Conn> {
        self.pending(url, post, true)
    }

    fn pending(&mut self, url: &Url, post: Option<Post>, step: bool) -> Pending<P::Conn> {
        let mut p = Pending {
            url: url.clone(),
            post,
            redirects: 0,
            partition: self.partition.clone(),
            cached: None,
            now: None,
            step,
            started: self.platform.now(),
            woken: false,
            hop: None,
            done: None,
        };
        self.begin(&mut p);
        p
    }

    /// Answers `p` from the cache or sends its current request.
    fn begin(&mut self, p: &mut Pending<P::Conn>) {
        p.cached = None;
        let method = p.post.as_ref().map_or("GET", |b| b.0.as_str());
        let mut headers = p.post.as_ref().map(|b| b.3.clone()).unwrap_or_default();
        if let Some(partition) = &p.partition {
            let url = &p.url;
            let key = format!("{}://{}{}", url.scheme, url.authority(), url.path);
            if method != "GET" || cache::bypass(&headers) {
                if !matches!(method, "GET" | "HEAD" | "OPTIONS") {
                    self.cache.remove(partition, &key);
                }
            } else {
                if let Some(c) = self.cookies.header_for(url) {
                    headers.push((String::from("Cookie"), c));
                }
                p.now = self.platform.now();
                let conditional = match self.cache.lookup(partition, &key, &headers, p.now) {
                    Lookup::Fresh(response) => return self.answer(p, response),
                    Lookup::Stale(lines) => lines,
                    Lookup::Miss => String::new(),
                };
                p.cached = Some((key, headers, conditional));
            }
        }
        self.send(p, true, p.step);
    }

    /// A response for the current URL: follows it or finishes.
    fn answer(&mut self, p: &mut Pending<P::Conn>, resp: Response) {
        let location = resp.header("location").map(String::from);
        match (resp.status, location) {
            (301 | 302 | 303 | 307 | 308, Some(loc)) => {
                let Some(next) = p.url.join(&loc) else {
                    p.done = Some(Err(format!("redirección no válida: {loc}")));
                    return;
                };
                if p.redirects >= MAX_REDIRECTS {
                    p.done = Some(Err(String::from("demasiadas redirecciones")));
                    return;
                }
                p.redirects += 1;
                if !matches!(resp.status, 307 | 308) {
                    p.post = None;
                }
                // Another origin's answers must not land in this
                // partition: no cache or tickets for the rest of the chain.
                if next.origin() != p.url.origin() {
                    p.partition = None;
                }
                p.url = next;
                self.begin(p);
            }
            _ => p.done = Some(Ok(resp)),
        }
    }

    /// Starts one request, on an idle connection if `reuse` allows it.
    fn send(&mut self, p: &mut Pending<P::Conn>, reuse: bool, step: bool) {
        // Only requests that are safe to send twice go on a reused connection.
        let now = self.platform.now();
        self.idle
            .retain(|c| now.zip(c.since).is_none_or(|(n, s)| n - s < IDLE_SECONDS));
        let url = &p.url;
        let safe = p
            .post
            .as_ref()
            .is_none_or(|b| matches!(b.0.as_str(), "GET" | "HEAD"));
        let idle = self
            .idle
            .iter()
            .position(|c| c.https == url.is_https() && c.host == url.host && c.port == url.port)
            .filter(|_| reuse && safe)
            .map(|i| self.idle.remove(i));
        let reused = idle.is_some();
        let (link, fd) = match idle {
            Some(conn) => {
                let fd = conn.stream.connection().descriptor();
                (Link::Idle(conn), fd)
            }
            None => {
                let conn = if step {
                    self.platform.connect_start(&url.host, url.port)
                } else {
                    self.platform.connect(&url.host, url.port)
                };
                let conn = match conn {
                    Ok(c) => c,
                    Err(e) => {
                        p.done = Some(Err(e));
                        return;
                    }
                };
                let fd = conn.descriptor();
                let tls = url.is_https().then(|| {
                    let mut random = [0u8; 96];
                    self.platform.random(&mut random);
                    let ticket = self.take_ticket(p.partition.as_deref(), url);
                    (self.roots.clone(), self.platform.now(), random, ticket)
                });
                let target = (url.host.clone(), url.port, url.is_https());
                (Link::New(conn, target, tls), fd)
            }
        };
        let method = p.post.as_ref().map_or("GET", |b| b.0.as_str());
        let extra = p.cached.as_ref().map_or("", |c| c.2.as_str());
        let bytes = self.request_bytes(url, method, p.post.as_ref(), extra);
        let status = Rc::new(Status {
            phase: Cell::new(if reused {
                Phase::Response
            } else {
                Phase::Connect
            }),
            progress: Cell::new(0),
            fd: Cell::new(fd),
            write: Cell::new(false),
        });
        let head = method == "HEAD";
        p.hop = Some(Hop {
            net: Box::pin(network(link, bytes, head, step, status.clone())),
            status,
            seen: (Phase::Connect, 0),
            since: now,
            reused,
        });
    }

    fn request_bytes(
        &mut self,
        url: &Url,
        method: &str,
        post: Option<&Post>,
        extra: &str,
    ) -> Vec<u8> {
        let mut req = format!(
            "{method} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nAccept: text/html,application/xhtml+xml,image/webp,image/svg+xml,text/plain;q=0.9,*/*;q=0.5\r\nAccept-Language: es-ES,es;q=0.9,en;q=0.6\r\nAccept-Encoding: gzip, deflate\r\nConnection: keep-alive\r\n",
            url.path,
            url.authority()
        );
        req.push_str(extra);
        if let Some(c) = self.cookies.header_for(url) {
            req.push_str(&format!("Cookie: {c}\r\n"));
        }
        if let Some((method, ct, data, headers)) = post {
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
            if !ct.is_empty() {
                req.push_str(&format!("Content-Type: {ct}\r\n"));
            }
            if !(data.is_empty() && matches!(method.as_str(), "GET" | "HEAD")) {
                req.push_str(&format!("Content-Length: {}\r\n", data.len()));
            }
        }
        req.push_str("\r\n");
        let mut bytes = req.into_bytes();
        if let Some((_, _, data, _)) = post {
            bytes.extend_from_slice(data);
        }
        bytes
    }

    /// Applies a finished request to the cookie jar, pool and cache.
    fn complete(
        &mut self,
        p: &mut Pending<P::Conn>,
        out: Result<Raw<P::Conn>, Failed>,
        reused: bool,
    ) {
        let mut raw = match out {
            Ok(raw) => raw,
            Err(f) => {
                if let (Some(ticket), Some(partition)) = (f.ticket, &p.partition) {
                    self.tickets.push((partition.clone(), p.url.port, *ticket));
                }
                for v in &f.cookies {
                    self.cookies.store(&p.url, v);
                }
                if reused && f.unanswered {
                    self.send(p, false, p.step);
                } else {
                    p.done = Some(Err(f.error));
                }
                return;
            }
        };
        for (n, v) in &raw.headers {
            if n.eq_ignore_ascii_case("set-cookie") {
                self.cookies.store(&p.url, v);
            }
        }
        self.keep_tickets(p.partition.as_deref(), raw.conn.port, &mut raw.conn.stream);
        if raw.clean {
            let same = |c: &Idle<P::Conn>| {
                c.https == raw.conn.https && c.host == raw.conn.host && c.port == raw.conn.port
            };
            if self.idle.iter().filter(|c| same(c)).count() >= MAX_IDLE_PER_HOST {
                if let Some(oldest) = self.idle.iter().position(same) {
                    self.idle.remove(oldest);
                }
            } else if self.idle.len() >= MAX_IDLE {
                self.idle.remove(0);
            }
            raw.conn.since = self.platform.now();
            let security = raw.conn.security.clone();
            self.idle.push(raw.conn);
            raw.security = security;
        } else {
            raw.security = raw.conn.security.clone();
            if let Stream::Tls(t) = &mut raw.conn.stream {
                t.close();
            }
        }
        let encoding = raw
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case("content-encoding"))
            .map(|(_, v)| v.as_str());
        let body = if raw.body.is_empty() {
            raw.body
        } else {
            match decode_body(encoding, raw.body) {
                Ok(b) => b,
                Err(e) => {
                    p.done = Some(Err(e));
                    return;
                }
            }
        };
        let mut response = Response {
            url: p.url.clone(),
            status: raw.status,
            reason: raw.reason,
            headers: raw.headers,
            body,
            security: raw.security,
        };
        if let (Some(partition), Some((key, headers, conditional))) = (&p.partition, &p.cached) {
            let revalidated = if response.status == 304 && !conditional.is_empty() {
                self.cache
                    .revalidated(partition, key, headers, &response, p.now)
            } else {
                None
            };
            match revalidated {
                Some(cached) => response = cached,
                None => self.cache.store(partition, key, headers, &response, p.now),
            }
        }
        self.answer(p, response);
    }

    /// Opens a `ws://` or `wss://` WebSocket, waiting for the answer.
    pub fn websocket(
        &mut self,
        url: &Url,
        origin: &str,
        protocols: &[&str],
    ) -> Result<WebSocket<Stream<P::Conn>>, String> {
        let mut pending = self.websocket_start(url, origin, protocols)?;
        loop {
            pending.fill()?;
            if let Some(socket) = pending.finish(&mut self.cookies)? {
                return Ok(socket);
            }
        }
    }

    /// Connects and sends the upgrade request; `origin` is the page's
    /// origin. The TCP and TLS handshakes still block (under their timeouts);
    /// waiting for the server's answer is `PendingWebSocket::poll`.
    pub fn websocket_start(
        &mut self,
        url: &Url,
        origin: &str,
        protocols: &[&str],
    ) -> Result<PendingWebSocket<P::Conn>, String> {
        if !matches!(url.scheme.as_str(), "ws" | "wss")
            || origin.contains(['\r', '\n'])
            || protocols
                .iter()
                .any(|p| p.is_empty() || p.contains(['\r', '\n', ',', ' ']))
        {
            return Err(String::from("petición WebSocket no válida"));
        }
        let mut stream = self.open(url)?.stream;
        let mut nonce = [0u8; 16];
        self.platform.random(&mut nonce);
        let key = websocket::base64(&nonce);
        let mut req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {USER_AGENT}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nOrigin: {origin}\r\n",
            url.path,
            url.authority()
        );
        if !protocols.is_empty() {
            req.push_str(&format!(
                "Sec-WebSocket-Protocol: {}\r\n",
                protocols.join(", ")
            ));
        }
        if let Some(c) = self.cookies.header_for(url) {
            req.push_str(&format!("Cookie: {c}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes())?;
        Ok(PendingWebSocket {
            stream: Some(stream),
            raw: Vec::new(),
            key,
            url: url.clone(),
            protocols: protocols.iter().map(|p| p.to_string()).collect(),
        })
    }

    /// One exchange, answered or revalidated by the cache when possible.
    /// A ticket for this host within the current partition, removed.
    fn take_ticket(&mut self, partition: Option<&str>, url: &Url) -> Option<Ticket> {
        let partition = partition?;
        let now = self.platform.now()?;
        let i = self.tickets.iter().rposition(|(p, port, t)| {
            p == partition && *port == url.port && t.usable(&url.host, now)
        })?;
        Some(self.tickets.remove(i).2)
    }

    /// Keeps what `stream` received; nothing while the partition is unknown.
    fn keep_tickets(&mut self, partition: Option<&str>, port: u16, stream: &mut Stream<P::Conn>) {
        let Stream::Tls(t) = stream else {
            return;
        };
        for ticket in t.take_tickets() {
            let Some(partition) = partition else {
                return;
            };
            if self.tickets.len() >= MAX_TICKETS {
                self.tickets.remove(0);
            }
            self.tickets.push((partition.to_string(), port, ticket));
        }
    }

    fn open(&mut self, url: &Url) -> Result<Idle<P::Conn>, String> {
        let conn = self.platform.connect(&url.host, url.port)?;
        let tls = url.is_https().then(|| {
            let mut random = [0u8; 96];
            self.platform.random(&mut random);
            let partition = self.partition.clone();
            let ticket = self.take_ticket(partition.as_deref(), url);
            (self.roots.clone(), self.platform.now(), random, ticket)
        });
        run(secure(
            conn,
            (url.host.clone(), url.port, url.is_https()),
            tls,
            false,
        ))
    }
}

/// What a fresh HTTPS connection needs: roots, time, randomness, ticket.
type Handshake = (Rc<RootStore>, Option<i64>, [u8; 96], Option<Ticket>);
/// Method, content type, body and extra headers of a request.
pub type Post = (String, String, Vec<u8>, Vec<(String, String)>);

/// Wraps a connected socket, running the TLS handshake for HTTPS.
async fn secure<C: Transport>(
    conn: C,
    (host, port, https): (String, u16, bool),
    tls: Option<Handshake>,
    step: bool,
) -> Result<Idle<C>, String> {
    let (stream, security) = match tls {
        Some((roots, now, random, ticket)) => {
            let config = Config { roots: &roots, now };
            let tls = TlsStream::connect_async(conn, &host, &config, &random, ticket, step)
                .await
                .map_err(|e: TlsError| e.to_string())?;
            let desc = tls::describe(&tls.info);
            (Stream::Tls(Box::new(tls)), desc)
        }
        None => (Stream::Plain(conn), String::from("sin cifrar (HTTP)")),
    };
    Ok(Idle {
        https,
        host,
        port,
        stream,
        security,
        since: None,
    })
}

#[allow(clippy::large_enum_variant)] // One at a time, moved once.
enum Link<C: Transport> {
    Idle(Idle<C>),
    New(C, (String, u16, bool), Option<Handshake>),
}

struct Raw<C: Transport> {
    conn: Idle<C>,
    status: u16,
    reason: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// The connection may be reused.
    clean: bool,
    security: String,
}

/// One request and its response. Touches no client state, so that several
/// can be in flight.
async fn network<C: Transport>(
    link: Link<C>,
    bytes: Vec<u8>,
    head_only: bool,
    step: bool,
    flight: Rc<Status>,
) -> Result<Raw<C>, Failed> {
    let failed = |unanswered, error| Failed {
        unanswered,
        ticket: None,
        cookies: Vec::new(),
        error,
    };
    let mut conn = match link {
        Link::Idle(conn) => conn,
        Link::New(mut socket, target, tls) => {
            if step {
                let up = poll_fn(|_| {
                    let up = socket.connected();
                    flight.fd.set(socket.descriptor());
                    flight.write.set(socket.wants_write());
                    match up {
                        Ok(true) => Poll::Ready(Ok(())),
                        Ok(false) => Poll::Pending,
                        Err(e) => Poll::Ready(Err(e)),
                    }
                })
                .await;
                flight.write.set(false);
                if let Err(e) = up {
                    return Err(Failed {
                        ticket: tls.and_then(|t| t.3).map(Box::new),
                        ..failed(false, e)
                    });
                }
            }
            flight.phase.set(Phase::Tls);
            secure(socket, target, tls, step)
                .await
                .map_err(|e| failed(false, e))?
        }
    };
    flight.phase.set(Phase::Response);
    let stream = &mut conn.stream;
    flight.write.set(true);
    match stream {
        Stream::Plain(c) => send(c, &bytes, step, || flight.advance()).await,
        Stream::Tls(t) => t
            .send_async(&bytes, step, || flight.advance())
            .await
            .map_err(|e| e.to_string()),
    }
    .map_err(|e| failed(true, e))?;
    flight.write.set(false);

    let mut raw = Vec::new();
    let mut buf = alloc::vec![0u8; 16384];
    let header_end = loop {
        if let Some(i) = find(&raw, b"\r\n\r\n") {
            break i;
        }
        let n = stream
            .read_step(&mut buf, step)
            .await
            .map_err(|e| failed(raw.is_empty(), e))?;
        if n == 0 {
            return Err(failed(
                raw.is_empty(),
                String::from("respuesta HTTP incompleta"),
            ));
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > 256 * 1024 {
            return Err(failed(
                false,
                String::from("cabeceras HTTP demasiado grandes"),
            ));
        }
    };
    flight.phase.set(Phase::Body);
    let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut sp = status_line.splitn(3, ' ');
    let version = sp.next().unwrap_or("");
    if !version.starts_with("HTTP/1.") {
        return Err(failed(false, format!("respuesta no HTTP: {status_line}")));
    }
    let status: u16 = sp
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| failed(false, String::from("código HTTP inválido")))?;
    let reason = sp.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((n, v)) = line.split_once(':') {
            headers.push((n.trim().to_string(), v.trim().to_string()));
        }
    }
    // Cookies count even if the body then fails.
    let answered = |error| Failed {
        cookies: headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.clone())
            .collect(),
        ..failed(false, error)
    };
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
    let no_body = head_only || status == 204 || status == 304 || (100..200).contains(&status);
    // Reusable only if the body's end is known and nothing follows it.
    let mut clean = version == "HTTP/1.1"
        && !get("connection").is_some_and(|v| v.to_ascii_lowercase().contains("close"));
    let body = if no_body {
        clean &= status >= 200 && rest.is_empty();
        Vec::new()
    } else if chunked {
        let (body, ended) = read_chunked(stream, rest, step, &flight)
            .await
            .map_err(&answered)?;
        clean &= ended;
        body
    } else {
        let want = length.unwrap_or(usize::MAX);
        while rest.len() < want {
            let n = stream.read_step(&mut buf, step).await.map_err(&answered)?;
            if n == 0 {
                if length.is_some() {
                    return Err(answered(String::from("respuesta HTTP incompleta")));
                }
                break;
            }
            flight.advance();
            rest.extend_from_slice(&buf[..n]);
            if rest.len() > MAX_BODY {
                return Err(answered(format!(
                    "página demasiado grande (más de {} MiB)",
                    MAX_BODY >> 20
                )));
            }
        }
        clean &= length == Some(rest.len());
        rest.truncate(want.min(rest.len()));
        rest
    };
    Ok(Raw {
        conn,
        status,
        reason,
        headers,
        body,
        clean,
        security: String::new(),
    })
}

struct Hop<C: Transport> {
    net: Pin<Box<dyn Future<Output = Result<Raw<C>, Failed>>>>,
    status: Rc<Status>,
    /// Last (phase, progress) seen, and since when it has not changed.
    seen: (Phase, u32),
    since: Option<i64>,
    reused: bool,
}

type Headers = Vec<(String, String)>;

/// A request in flight. Dropping it cancels it and closes its connection.
pub struct Pending<C: Transport> {
    url: Url,
    post: Option<Post>,
    redirects: usize,
    partition: Option<String>,
    /// Cache key, request headers and validators of a cacheable request.
    cached: Option<(String, Headers, String)>,
    now: Option<i64>,
    step: bool,
    started: Option<i64>,
    /// The last poll stopped only to let the caller run.
    woken: bool,
    hop: Option<Hop<C>>,
    done: Option<Result<Response, String>>,
}

impl<C: Transport + 'static> Pending<C> {
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The descriptor to wait on; -1 means poll again at once.
    pub fn fd(&self) -> i32 {
        match &self.hop {
            Some(h) if !self.woken => h.status.fd.get(),
            _ => -1,
        }
    }

    /// Wait for writability, not readability.
    pub fn wants_write(&self) -> bool {
        self.hop.as_ref().is_some_and(|h| h.status.write.get())
    }

    /// Still resolving or connecting: poll again soon, whatever `fd` does.
    pub fn connecting(&self) -> bool {
        self.hop
            .as_ref()
            .is_some_and(|h| h.status.phase.get() == Phase::Connect)
    }

    /// Advances without blocking on reads; the result is returned once.
    pub fn poll<P: Platform<Conn = C>>(
        &mut self,
        client: &mut Client<P>,
    ) -> Option<Result<Response, String>> {
        loop {
            if let Some(result) = self.done.take() {
                return Some(result);
            }
            let hop = self.hop.as_mut()?;
            let woken = Arc::new(Woken(AtomicBool::new(false)));
            let waker = Waker::from(woken.clone());
            let mut cx = Context::from_waker(&waker);
            match hop.net.as_mut().poll(&mut cx) {
                Poll::Ready(out) => {
                    let reused = hop.reused;
                    self.hop = None;
                    client.complete(self, out, reused);
                }
                Poll::Pending => {
                    self.woken = woken.0.load(Ordering::Relaxed);
                    let now = client.platform.now();
                    let seen = (hop.status.phase.get(), hop.status.progress.get());
                    if seen != hop.seen {
                        hop.seen = seen;
                        hop.since = now;
                    }
                    let limit = match seen.0 {
                        Phase::Connect => CONNECT_SECONDS,
                        Phase::Tls => TLS_SECONDS,
                        Phase::Response => RESPONSE_SECONDS,
                        Phase::Body => BODY_IDLE_SECONDS,
                    };
                    let over = |start: Option<i64>, limit| {
                        now.zip(start).is_some_and(|(n, s)| n - s >= limit)
                    };
                    if over(hop.since, limit) || over(self.started, TOTAL_SECONDS) {
                        self.hop = None;
                        return Some(Err(String::from("tiempo de espera agotado")));
                    }
                    return None;
                }
            }
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

async fn read_chunked<C: Transport>(
    stream: &mut Stream<C>,
    mut data: Vec<u8>,
    step: bool,
    flight: &Status,
) -> Result<(Vec<u8>, bool), String> {
    let mut body = Vec::new();
    let mut buf = alloc::vec![0u8; 16384];
    let mut pos = 0;
    loop {
        // Ensure a full size line.
        let line_end = loop {
            if let Some(i) = find(&data[pos..], b"\r\n") {
                break pos + i;
            }
            flight.advance();
            let n = stream.read_step(&mut buf, step).await?;
            if n == 0 {
                return Err(String::from("respuesta HTTP incompleta"));
            }
            data.extend_from_slice(&buf[..n]);
        };
        let size_text = core::str::from_utf8(&data[pos..line_end]).unwrap_or("");
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| String::from("chunk HTTP inválido"))?;
        if size == 0 {
            // Consume the trailers up to the blank line.
            loop {
                if let Some(i) = find(&data[line_end..], b"\r\n\r\n") {
                    let ended = line_end + i + 4 == data.len();
                    return Ok((body, ended));
                }
                match stream.read(&mut buf) {
                    Ok(n) if n > 0 && data.len() < 256 * 1024 => data.extend_from_slice(&buf[..n]),
                    _ => return Ok((body, false)),
                }
            }
        }
        let start = line_end + 2;
        while data.len() < start + size + 2 {
            flight.advance();
            let n = stream.read_step(&mut buf, step).await?;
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

/// Requests in flight at once, in all and to one host.
const MAX_ACTIVE: usize = 16;
const MAX_PER_HOST: usize = 6;

/// GETs in parallel, keyed by the caller's ids, within those limits.
pub struct Batch<C: Transport> {
    active: Vec<(u32, Pending<C>, String)>,
    queued: VecDeque<(u32, Url, Option<Post>, Option<String>)>,
    /// Answers nobody has asked for yet.
    done: Vec<(u32, Result<Response, String>)>,
    /// An answer arrived while another was asked for.
    news: core::cell::Cell<bool>,
}

impl<C: Transport> Default for Batch<C> {
    fn default() -> Self {
        Self {
            active: Vec::new(),
            queued: VecDeque::new(),
            done: Vec::new(),
            news: Default::default(),
        }
    }
}

impl<C: Transport + 'static> Batch<C> {
    pub fn start<P: Platform<Conn = C>>(
        &mut self,
        client: &mut Client<P>,
        id: u32,
        url: Url,
        post: Option<Post>,
    ) {
        // It may start later, when the client is on another page's site.
        self.queued
            .push_back((id, url, post, client.partition.clone()));
        self.fill(client);
    }

    /// Starts every queued request that has a free slot, oldest first.
    fn fill<P: Platform<Conn = C>>(&mut self, client: &mut Client<P>) {
        let mut i = 0;
        while i < self.queued.len() && self.active.len() < MAX_ACTIVE {
            let host = &self.queued[i].1.host;
            if self.active.iter().filter(|a| a.2 == *host).count() >= MAX_PER_HOST {
                i += 1;
            } else if let Some((id, url, post, mut partition)) = self.queued.remove(i) {
                core::mem::swap(&mut client.partition, &mut partition);
                let pending = client.start_request(&url, post);
                client.partition = partition;
                self.active.push((id, pending, url.host));
            }
        }
    }

    pub fn poll<P: Platform<Conn = C>>(
        &mut self,
        client: &mut Client<P>,
        id: u32,
    ) -> Option<Result<Response, String>> {
        self.fill(client);
        // Every one moves on: an unread socket would wake the sleeper at once.
        let mut i = 0;
        while i < self.active.len() {
            match self.active[i].1.poll(client) {
                Some(result) => {
                    let (own, ..) = self.active.remove(i);
                    self.done.push((own, result));
                    self.news.set(self.news.get() || own != id);
                }
                None => i += 1,
            }
        }
        self.fill(client);
        let at = self.done.iter().position(|d| d.0 == id)?;
        Some(self.done.remove(at).1)
    }

    /// Whether, once, since the last call an answer came that its owner has
    /// not seen: no socket will wake a sleeper for it.
    pub fn take_news(&self) -> bool {
        self.news.take()
    }

    /// Drops one request, closing its connection if it is in flight.
    pub fn cancel(&mut self, id: u32) {
        self.active.retain(|a| a.0 != id);
        self.queued.retain(|q| q.0 != id);
        self.done.retain(|d| d.0 != id);
    }

    /// Drops everything, closing the connections in flight.
    pub fn clear(&mut self) {
        self.active.clear();
        self.queued.clear();
        self.done.clear();
    }

    pub fn connecting(&self) -> bool {
        self.active.iter().any(|a| a.1.connecting())
    }

    /// (descriptor or -1, wants writability) of each request in flight.
    pub fn waits(&self) -> impl Iterator<Item = (i32, bool)> + '_ {
        self.active.iter().map(|a| (a.1.fd(), a.1.wants_write()))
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
            let status = Status {
                phase: Cell::new(Phase::Body),
                progress: Cell::new(0),
                fd: Cell::new(-1),
                write: Cell::new(false),
            };
            assert!(
                run(read_chunked(
                    &mut Stream::Plain(Closed),
                    data.to_vec(),
                    false,
                    &status
                ))
                .is_err()
            );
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

    /// Answers each request with one response; the connection stays open.
    struct Server(usize, i64);
    impl Platform for Server {
        type Conn = Pipe;
        fn connect(&mut self, _: &str, _: u16) -> Result<Pipe, String> {
            self.0 += 1;
            Ok(Pipe(false))
        }
        fn random(&mut self, _: &mut [u8]) {}
        fn now(&self) -> Option<i64> {
            Some(self.1)
        }
    }
    struct Pipe(bool);
    impl Transport for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            let r = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
            if !core::mem::take(&mut self.0) {
                return Ok(0);
            }
            buf[..r.len()].copy_from_slice(r);
            Ok(r.len())
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), String> {
            self.0 = true;
            Ok(())
        }
    }

    /// Redirects `a.test` to a cacheable page on `b.test`.
    struct Redirect(Vec<u8>);
    struct Site;
    impl Platform for Site {
        type Conn = Redirect;
        fn connect(&mut self, host: &str, _: u16) -> Result<Redirect, String> {
            Ok(Redirect(if host == "a.test" {
                b"HTTP/1.1 302 F\r\nLocation: http://b.test/\r\nContent-Length: 0\r\n\r\n".to_vec()
            } else {
                b"HTTP/1.1 200 OK\r\nCache-Control: max-age=60\r\nContent-Length: 0\r\n\r\n"
                    .to_vec()
            }))
        }
        fn random(&mut self, _: &mut [u8]) {}
        fn now(&self) -> Option<i64> {
            Some(0)
        }
    }
    impl Transport for Redirect {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            let n = self.0.len();
            buf[..n].copy_from_slice(&self.0);
            self.0.clear();
            Ok(n)
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn redirect_to_another_origin_is_not_cached() {
        let mut client = Client::new(Site, RootStore::from_pem(""));
        let url = Url::parse("http://a.test/").unwrap();
        client.set_top_level(Some(&url));
        client.fetch(&url, None).unwrap();
        assert_eq!(client.partition.as_deref(), Some(url.origin().as_str()));
        assert!(matches!(
            client
                .cache
                .lookup(&url.origin(), "http://b.test/", &[], Some(1)),
            Lookup::Miss
        ));
    }

    #[test]
    fn connections_are_reused() {
        let mut client = Client::new(Server(0, 0), RootStore::from_pem(""));
        let url = Url::parse("http://a.test/").unwrap();
        for _ in 0..3 {
            assert_eq!(client.fetch(&url, None).unwrap().body, b"ok");
        }
        assert_eq!(client.platform.0, 1);
        client.platform.1 = IDLE_SECONDS;
        client.fetch(&url, None).unwrap();
        assert_eq!(client.platform.0, 2);
    }

    #[test]
    fn other_servers_do_not_push_a_connection_out() {
        let mut client = Client::new(Server(0, 0), RootStore::from_pem(""));
        for host in ["a", "b", "c", "d", "e", "f", "g", "h", "a"] {
            let url = Url::parse(&format!("http://{host}.test/")).unwrap();
            client.fetch(&url, None).unwrap();
        }
        assert_eq!(client.platform.0, 8);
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

    /// A connection that never has data; counts how often one is closed.
    struct Silent(Rc<Cell<u32>>);
    impl Drop for Silent {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    impl Transport for Silent {
        fn read(&mut self, _: &mut [u8]) -> Result<usize, String> {
            Err(String::from("read would block"))
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn ready(&mut self) -> Result<bool, String> {
            Ok(false)
        }
    }
    struct Quiet(Rc<Cell<u32>>, Rc<Cell<i64>>);
    impl Platform for Quiet {
        type Conn = Silent;
        fn connect(&mut self, _: &str, _: u16) -> Result<Silent, String> {
            Ok(Silent(self.0.clone()))
        }
        fn random(&mut self, _: &mut [u8]) {}
        fn now(&self) -> Option<i64> {
            Some(self.1.get())
        }
    }

    #[test]
    fn pending_waits_then_times_out_or_is_cancelled() {
        let (closed, clock) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let platform = Quiet(closed.clone(), clock.clone());
        let mut client = Client::new(platform, RootStore::default());
        let url = Url::parse("http://a.test/").unwrap();
        let mut pending = client.start(&url);
        assert!(pending.poll(&mut client).is_none());
        clock.set(RESPONSE_SECONDS);
        assert!(pending.poll(&mut client).unwrap().is_err());
        assert_eq!(closed.get(), 1);
        let cancelled = client.start(&url);
        drop(cancelled);
        assert_eq!(closed.get(), 2);
    }
}
