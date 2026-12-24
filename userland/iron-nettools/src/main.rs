//! `traer` (also `curl`) and `conectar` (also `ssh`) for IRON OS.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::IpAddr;
use core::sync::atomic::{AtomicBool, Ordering};

use iron_net::dns;
use iron_net::tls::{Config, TlsError, TlsStream, Transport};
use iron_net::url::Url;
use iron_net::x509::RootStore;
use iron_nettools::http::{self, Data, Failure, Opts};
use iron_nettools::ssh::{self, Client, Event};
use iron_nettools::sshfiles::{self, Known, SshArgs};
use iron_rt::sys;

mod instalar;

iron_rt::entry!(main);

#[cfg(target_arch = "x86_64")]
mod nr {
    pub const SOCKET: usize = 41;
    pub const CONNECT: usize = 42;
    pub const GETSOCKOPT: usize = 55;
    pub const SENDTO: usize = 44;
    pub const RECVFROM: usize = 45;
    pub const GETRANDOM: usize = 318;
}
#[cfg(target_arch = "x86")]
mod nr {
    pub const SOCKET: usize = 359;
    pub const CONNECT: usize = 362;
    pub const GETSOCKOPT: usize = 365;
    pub const SENDTO: usize = 369;
    pub const RECVFROM: usize = 371;
    pub const GETRANDOM: usize = 355;
}
#[cfg(target_arch = "aarch64")]
mod nr {
    pub const SOCKET: usize = 198;
    pub const CONNECT: usize = 203;
    pub const GETSOCKOPT: usize = 209;
    pub const SENDTO: usize = 206;
    pub const RECVFROM: usize = 207;
    pub const GETRANDOM: usize = 278;
}

#[cfg(target_arch = "x86_64")]
mod serve {
    pub const BIND: usize = 49;
    pub const LISTEN: usize = 50;
    pub const ACCEPT4: usize = 288;
    pub const SHUTDOWN: usize = 48;
    pub const SETSOCKOPT: usize = 54;
}
#[cfg(target_arch = "x86")]
mod serve {
    pub const BIND: usize = 361;
    pub const LISTEN: usize = 363;
    pub const ACCEPT4: usize = 364;
    pub const SHUTDOWN: usize = 373;
    pub const SETSOCKOPT: usize = 366;
}
#[cfg(target_arch = "aarch64")]
mod serve {
    pub const BIND: usize = 200;
    pub const LISTEN: usize = 201;
    pub const ACCEPT4: usize = 242;
    pub const SHUTDOWN: usize = 210;
    pub const SETSOCKOPT: usize = 208;
}

const EINTR: i64 = 4;
const EINPROGRESS: i64 = 115;

fn main() -> i32 {
    let mut args: Vec<&str> = iron_rt::args().collect();
    let base = |a: &str| String::from(a.rsplit('/').next().unwrap_or(a));
    let mut name = args.first().map(|a| base(a)).unwrap_or_default();
    if name == "iron-nettools" && args.len() > 1 {
        args.remove(0);
        name = base(args[0]);
    }
    let rest = args.get(1..).unwrap_or_default();
    match name.as_str() {
        "traer" | "curl" => traer(rest),
        "conectar" | "ssh" => match conectar(rest) {
            Ok(status) => status,
            Err(e) => {
                iron_rt::eprintln!("conectar: {e}");
                255
            }
        },
        "instalar" | "pkg" => match instalar::run(rest) {
            Ok(()) => 0,
            Err(e) => {
                iron_rt::eprintln!("instalar: {e}");
                1
            }
        },
        _ => {
            iron_rt::eprintln!("uso: iron-nettools traer|conectar|instalar ...");
            2
        }
    }
}

// --- system ---

/// Fills `buf` with kernel randomness; false if there is none.
fn random(buf: &mut [u8]) -> bool {
    let mut done = 0;
    while done < buf.len() {
        // SAFETY: getrandom writes at most the remaining length of `buf`.
        let r = unsafe {
            sys::syscall3(
                nr::GETRANDOM,
                buf[done..].as_mut_ptr() as usize,
                buf.len() - done,
                0,
            )
        };
        if r == -(EINTR as isize) {
            continue;
        }
        if r <= 0 {
            return false;
        }
        done += r as usize;
    }
    true
}

fn millis() -> u64 {
    sys::clock_gettime(1).map_or(0, |t| t.sec as u64 * 1000 + t.nsec as u64 / 1_000_000)
}

fn error_text(e: i64) -> String {
    match sys::strerror(e) {
        "Unknown error" => format!("error del sistema {e}"),
        text => String::from(text),
    }
}

/// Waits for `events` on `fd`; `Ok(false)` on timeout.
fn wait(fd: usize, events: i16, timeout: Option<u64>) -> Result<bool, i64> {
    let end = timeout.map(|t| millis().saturating_add(t));
    loop {
        let mut fds = [sys::PollFd {
            fd: fd as i32,
            events,
            revents: 0,
        }];
        match sys::ppoll(&mut fds, end.map(|e| e.saturating_sub(millis()))) {
            Ok(n) => return Ok(n > 0),
            Err(EINTR) => {}
            Err(e) => return Err(e),
        }
    }
}

fn read_fd(fd: usize, buf: &mut [u8]) -> Result<usize, i64> {
    loop {
        match sys::read(fd, buf) {
            Err(EINTR) => {}
            r => return r,
        }
    }
}

fn write_fd(fd: usize, mut data: &[u8]) -> Result<(), i64> {
    while !data.is_empty() {
        match sys::write(fd, data) {
            Ok(0) => return Err(5),
            Ok(n) => data = &data[n..],
            Err(EINTR) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_all(fd: usize) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match read_fd(fd, &mut chunk).map_err(error_text)? {
            0 => return Ok(data),
            n => data.extend_from_slice(&chunk[..n]),
        }
        if data.len() > 64 << 20 {
            return Err("fichero demasiado grande".to_string());
        }
    }
}

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    let fd = sys::openat(-100, path, sys::O_RDONLY, 0).map_err(error_text)?;
    let data = read_all(fd);
    let _ = sys::close(fd);
    data
}

fn read_text(path: &str) -> String {
    read_file(path)
        .ok()
        .and_then(|d| String::from_utf8(d).ok())
        .unwrap_or_default()
}

// --- network ---

struct Sock {
    fd: usize,
    /// `millis` after which every operation fails.
    deadline: Option<u64>,
    /// Longest a single read or write may make no progress.
    stall: Option<u64>,
}

static TIMED_OUT: AtomicBool = AtomicBool::new(false);

impl Sock {
    fn wait(&self, events: i16) -> Result<(), String> {
        let left = self.deadline.map(|d| d.saturating_sub(millis()));
        let timeout = match (left, self.stall) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match wait(self.fd, events, timeout) {
            Ok(true) => Ok(()),
            Ok(false) => {
                TIMED_OUT.store(true, Ordering::Relaxed);
                Err("tiempo de espera agotado".to_string())
            }
            Err(e) => Err(error_text(e)),
        }
    }
}

impl Drop for Sock {
    fn drop(&mut self) {
        let _ = sys::close(self.fd);
    }
}

impl Transport for Sock {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        self.wait(sys::POLLIN)?;
        read_fd(self.fd, buf).map_err(error_text)
    }
    fn write_all(&mut self, mut data: &[u8]) -> Result<(), String> {
        while !data.is_empty() {
            self.wait(sys::POLLOUT)?;
            match sys::write(self.fd, data) {
                Ok(0) => return Err("conexión cerrada al enviar".to_string()),
                Ok(n) => data = &data[n..],
                Err(EINTR) => {}
                Err(e) => return Err(error_text(e)),
            }
        }
        Ok(())
    }
}

fn sockaddr(ip: IpAddr, port: u16) -> ([u8; 28], usize, usize) {
    let mut a = [0u8; 28];
    a[2..4].copy_from_slice(&port.to_be_bytes());
    match ip {
        IpAddr::V4(ip) => {
            a[0] = 2;
            a[4..8].copy_from_slice(&ip.octets());
            (a, 16, 2)
        }
        IpAddr::V6(ip) => {
            a[0] = 10;
            a[8..24].copy_from_slice(&ip.octets());
            (a, 28, 10)
        }
    }
}

fn socket(domain: usize, kind: usize) -> Result<usize, String> {
    // SAFETY: integer-only syscall.
    let fd = unsafe { sys::syscall3(nr::SOCKET, domain, kind, 0) };
    if fd < 0 {
        Err(error_text(-fd as i64))
    } else {
        Ok(fd as usize)
    }
}

/// Literal address, `/etc/hosts`, then DNS over UDP.
fn resolve(host: &str) -> Result<Vec<IpAddr>, String> {
    let host = host.trim_matches(['[', ']']);
    if let Ok(ip) = host.parse() {
        return Ok(Vec::from([ip]));
    }
    let listed: Vec<IpAddr> = read_text("/etc/hosts")
        .lines()
        .filter_map(|l| {
            let mut words = l.split('#').next()?.split_ascii_whitespace();
            let ip = words.next()?.parse().ok()?;
            words.any(|w| w.eq_ignore_ascii_case(host)).then_some(ip)
        })
        .collect();
    if !listed.is_empty() {
        return Ok(listed);
    }
    if host == "localhost" {
        return Ok(Vec::from([IpAddr::from([127, 0, 0, 1])]));
    }
    let missing = || format!("no se encuentra {host} (DNS)");
    let server = dns::nameserver(&read_text("/etc/resolv.conf")).ok_or("no hay servidor DNS")?;
    let (address, address_len, _) = sockaddr(IpAddr::from(server), 53);
    let sock = Sock {
        fd: socket(2, 2)?,
        deadline: None,
        stall: None,
    };
    for v6 in [false, true] {
        let mut id = [0u8; 2];
        if !random(&mut id) {
            return Err("no hay aleatoriedad del sistema".to_string());
        }
        let id = u16::from_le_bytes(id);
        let query = if v6 {
            dns::query_aaaa(id, host)
        } else {
            dns::query(id, host)
        };
        let query = query.ok_or_else(missing)?;
        'tries: for _ in 0..3 {
            // SAFETY: the query and address buffers are live for the call.
            unsafe {
                sys::syscall6(
                    nr::SENDTO,
                    sock.fd,
                    query.as_ptr() as usize,
                    query.len(),
                    0,
                    address.as_ptr() as usize,
                    address_len,
                )
            };
            while wait(sock.fd, sys::POLLIN, Some(2000)).map_err(error_text)? {
                let mut buf = [0u8; 1500];
                // SAFETY: receives at most `buf.len()` bytes into `buf`.
                let n = unsafe {
                    sys::syscall6(
                        nr::RECVFROM,
                        sock.fd,
                        buf.as_mut_ptr() as usize,
                        buf.len(),
                        0,
                        0,
                        0,
                    )
                };
                if n < 0 {
                    break;
                }
                match dns::parse_addresses(&buf[..n as usize], id) {
                    Err(dns::DnsError::WrongId) => {}
                    Ok(a) if !a.is_empty() => return Ok(a),
                    _ => break 'tries,
                }
            }
        }
    }
    Err(missing())
}

fn listen(host: &str, port: u16) -> Result<Sock, String> {
    let ip = *resolve(host)?.first().ok_or("sin dirección")?;
    let (address, len, domain) = sockaddr(ip, port);
    let sock = Sock {
        fd: socket(domain, 1)?,
        deadline: None,
        stall: None,
    };
    let on = 1u32;
    // SAFETY: SO_REUSEADDR reads one int; `address` is a live sockaddr of `len` bytes.
    let r = unsafe {
        sys::syscall6(
            serve::SETSOCKOPT,
            sock.fd,
            1,
            2,
            (&raw const on) as usize,
            4,
            0,
        );
        match sys::syscall3(serve::BIND, sock.fd, address.as_ptr() as usize, len) {
            0 => sys::syscall3(serve::LISTEN, sock.fd, 8, 0),
            e => e,
        }
    };
    if r < 0 {
        return Err(format!(
            "no se puede escuchar en {host}:{port}: {}",
            sys::strerror(-r as i64)
        ));
    }
    Ok(sock)
}

fn connect(host: &str, port: u16, deadline: Option<u64>) -> Result<Sock, Failure> {
    let addresses = resolve(host).map_err(|e| (6, e))?;
    let mut last = (7, "sin direcciones".to_string());
    for ip in addresses {
        let (address, len, domain) = sockaddr(ip, port);
        let fd = match socket(domain, 1) {
            Ok(fd) => fd,
            Err(e) => {
                last = (7, e);
                continue;
            }
        };
        let sock = Sock {
            fd,
            deadline,
            stall: Some(30_000),
        };
        let _ = sys::fcntl(fd, 4, 0o4000);
        // SAFETY: `address` is a live sockaddr of `len` bytes.
        let mut r =
            unsafe { sys::syscall3(nr::CONNECT, fd, address.as_ptr() as usize, len) } as i64;
        if r == -EINPROGRESS {
            if sock.wait(sys::POLLOUT).is_err() {
                last = (28, "tiempo de conexión agotado".to_string());
                continue;
            }
            let mut error = 0i32;
            let mut size = 4u32;
            // SAFETY: SO_ERROR writes one int and its size.
            unsafe {
                sys::syscall6(
                    nr::GETSOCKOPT,
                    fd,
                    1,
                    4,
                    (&raw mut error) as usize,
                    (&raw mut size) as usize,
                    0,
                )
            };
            r = -(error as i64);
        }
        let _ = sys::fcntl(fd, 4, 0);
        if r == 0 {
            return Ok(sock);
        }
        last = (
            7,
            format!(
                "no se puede conectar a {host}:{port}: {}",
                sys::strerror(-r)
            ),
        );
    }
    Err(last)
}

// --- traer ---

enum Conn {
    Plain(Sock),
    Tls(Box<TlsStream<Sock>>),
}

impl Transport for Conn {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        match self {
            Conn::Plain(s) => s.read(buf),
            Conn::Tls(s) => s.read(buf).map_err(|e| e.to_string()),
        }
    }
    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            Conn::Plain(s) => s.write_all(data),
            Conn::Tls(s) => s.write_all(data).map_err(|e| e.to_string()),
        }
    }
}

const ROOTS_PATH: &str = "/etc/ssl/certs/ca-certificates.crt";

fn open_url(url: &Url, roots: &RootStore, deadline: Option<u64>) -> Result<Conn, Failure> {
    let sock = connect(&url.host, url.port, deadline)?;
    if !url.is_https() {
        return Ok(Conn::Plain(sock));
    }
    let mut seed = [0u8; 96];
    if !random(&mut seed) {
        return Err((35, "no hay aleatoriedad del sistema".to_string()));
    }
    let now = sys::clock_gettime(0)
        .ok()
        .map(|t| t.sec as i64)
        .filter(|t| *t > 0);
    let config = Config { roots, now };
    TlsStream::connect(sock, &url.host, &config, &seed, None)
        .map(|s| Conn::Tls(Box::new(s)))
        .map_err(|e| match e {
            TlsError::Certificate(_) => (60, e.to_string()),
            _ => (35, e.to_string()),
        })
}

struct Output {
    path: Option<String>,
    fd: Option<usize>,
    /// Collects the body instead, up to this many bytes.
    memory: Option<(Vec<u8>, usize)>,
    /// Add to the file instead of replacing it (`-C`).
    append: bool,
}

impl Output {
    fn write(&mut self, data: &[u8]) -> Result<(), Failure> {
        if let Some((body, limit)) = &mut self.memory {
            if data.len() > *limit - body.len() {
                return Err((63, "respuesta demasiado grande".to_string()));
            }
            body.extend_from_slice(data);
            return Ok(());
        }
        let failed = |e| (23, format!("no se puede escribir: {}", sys::strerror(e)));
        let fd = match (self.fd, &self.path) {
            (Some(fd), _) => fd,
            (None, Some(p)) => sys::openat(
                -100,
                p,
                sys::O_WRONLY
                    | sys::O_CREAT
                    | if self.append {
                        sys::O_APPEND
                    } else {
                        sys::O_TRUNC
                    },
                0o644,
            )
            .map_err(failed)?,
            (None, None) => 1,
        };
        self.fd = Some(fd);
        write_fd(fd, data).map_err(failed)
    }
}

fn body_of(o: &Opts) -> Result<Option<Vec<u8>>, Failure> {
    if o.data.is_empty() {
        return Ok(None);
    }
    let mut body = Vec::new();
    for (i, d) in o.data.iter().enumerate() {
        let (value, text) = match d {
            Data::Text(v) => (v, true),
            Data::Binary(v) => (v, false),
        };
        if i > 0 {
            body.push(b'&');
        }
        match value.strip_prefix('@') {
            None => body.extend_from_slice(value.as_bytes()),
            Some(path) => {
                let data = if path == "-" {
                    read_all(0)
                } else {
                    read_file(path)
                };
                let mut data = data.map_err(|e| (26, format!("{path}: {e}")))?;
                if text {
                    data.retain(|b| !matches!(b, b'\r' | b'\n' | 0));
                }
                body.append(&mut data);
            }
        }
    }
    Ok(Some(body))
}

fn fetch(o: &Opts, first: &str, roots: &RootStore) -> Result<(), Failure> {
    let start = http::parse_url(first)?;
    let path = if o.remote_name {
        let file = start
            .path
            .split('?')
            .next()
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("");
        if file.is_empty() || file == "." || file == ".." {
            return Err((23, "la URL no tiene nombre de fichero".to_string()));
        }
        Some(file.to_string())
    } else {
        o.output.clone().filter(|p| p != "-")
    };
    let mut out = Output {
        path,
        fd: None,
        memory: None,
        append: false,
    };
    let result = transfer(o, start, roots, &mut out);
    if let Some(fd) = out.fd.filter(|fd| *fd > 2) {
        let _ = sys::close(fd);
    }
    result
}

fn transfer(o: &Opts, start: Url, roots: &RootStore, out: &mut Output) -> Result<(), Failure> {
    let deadline = o.max_time.filter(|t| *t > 0).map(|t| millis() + t);
    let mut url = start.clone();
    let mut body = body_of(o)?;
    if let Some(file) = &o.upload {
        let data = if file == "-" {
            read_all(0)
        } else {
            read_file(file)
        };
        body = Some(data.map_err(|e| (26, format!("{file}: {e}")))?);
        if url.path.ends_with('/') && file != "-" {
            url.path.push_str(file.rsplit('/').next().unwrap_or(file));
        }
    }
    let offset = match o.resume {
        None => 0,
        Some(Some(n)) => n,
        Some(None) => match &out.path {
            Some(path) => sys::fstatat(-100, path, true).map_or(0, |s| s.size),
            None => return Err((2, "-C - necesita -o u -O".to_string())),
        },
    };
    out.append = offset > 0;
    let mut method = o.method.clone().unwrap_or_else(|| {
        String::from(if o.upload.is_some() {
            "PUT"
        } else if o.head {
            "HEAD"
        } else if body.is_some() {
            "POST"
        } else {
            "GET"
        })
    });
    for _ in 0..=50 {
        let mut request = http::request(
            o,
            &url,
            &method,
            body.as_deref(),
            url.origin() == start.origin(),
        )?;
        if offset > 0 {
            request.truncate(request.len() - 2);
            request.extend_from_slice(format!("Range: bytes={offset}-\r\n\r\n").as_bytes());
        }
        let mut conn = open_url(&url, roots, deadline)?;
        if o.verbose {
            for line in String::from_utf8_lossy(&request).lines() {
                iron_rt::eprintln!("> {line}");
            }
        }
        conn.write_all(&request).map_err(|e| (55, e))?;
        if let Some(body) = &body {
            conn.write_all(body).map_err(|e| (55, e))?;
        }
        let mut response = http::Response::new(&mut conn);
        let head = response.head()?;
        if o.verbose {
            for line in String::from_utf8_lossy(&head.text).lines() {
                iron_rt::eprintln!("< {}", ssh::printable(line.as_bytes()));
            }
        }
        if o.include || o.head {
            out.write(&head.text)?;
        }
        if o.follow
            && matches!(head.status, 301 | 302 | 303 | 307 | 308)
            && let Some(location) = head.header("location")
        {
            let next = url
                .join(location)
                .ok_or((3, "redirección no válida".to_string()))?;
            url = http::parse_url(&format!("{}{}", next.origin(), next.path))?;
            if (head.status == 303 && method != "HEAD")
                || (matches!(head.status, 301 | 302) && method == "POST")
            {
                method = String::from("GET");
                body = None;
            }
            continue;
        }
        if o.fail && head.status >= 400 {
            return Err((22, format!("el servidor respondió {}", head.status)));
        }
        if offset > 0 {
            let range = head.header("content-range").unwrap_or("");
            // Everything was already there.
            if head.status == 416 && range == format!("bytes */{offset}") {
                return Ok(());
            }
            if head.status != 206 || !range.starts_with(&format!("bytes {offset}-")) {
                return Err((
                    33,
                    format!(
                        "el servidor no permite continuar (respondió {})",
                        head.status
                    ),
                ));
            }
        }
        let coding = head
            .header("content-encoding")
            .unwrap_or("")
            .to_ascii_lowercase();
        if method == "HEAD" {
        } else if o.compressed && matches!(coding.as_str(), "gzip" | "deflate") {
            let mut packed = Vec::new();
            response.body(&head, &mut |data| {
                if data.len() > (64 << 20) - packed.len() {
                    return Err((63, "respuesta comprimida demasiado grande".to_string()));
                }
                packed.extend_from_slice(data);
                Ok(())
            })?;
            out.write(&inflate(&coding, &packed)?)?;
        } else if o.compressed && !matches!(coding.as_str(), "" | "identity") {
            return Err((61, format!("codificación no admitida: {coding}")));
        } else {
            response.body(&head, &mut |data| out.write(data))?;
        }
        // An empty body still creates the output file.
        return out.write(&[]);
    }
    Err((47, "demasiadas redirecciones".to_string()))
}

fn inflate(coding: &str, packed: &[u8]) -> Result<Vec<u8>, Failure> {
    use iron_net::inflate::{inflate_gzip, inflate_raw, inflate_zlib};
    const LIMIT: usize = 128 << 20;
    let data = match coding {
        "gzip" => inflate_gzip(packed, LIMIT),
        // Should be zlib; some servers send bare deflate.
        _ => inflate_zlib(packed, LIMIT).or_else(|_| inflate_raw(packed, LIMIT).map(|d| d.0)),
    };
    data.map_err(|_| {
        (
            61,
            "respuesta comprimida dañada o demasiado grande".to_string(),
        )
    })
}

fn traer(args: &[&str]) -> i32 {
    let o = match http::parse_args(args) {
        Ok(o) => o,
        Err((code, message)) => {
            iron_rt::eprintln!("traer: {message}");
            return code;
        }
    };
    let mut roots = if o.insecure {
        RootStore::from_pem("")
    } else {
        RootStore::from_pem(&read_text(ROOTS_PATH))
    };
    roots.accept_any = o.insecure;
    let mut status = 0;
    for url in &o.urls {
        TIMED_OUT.store(false, Ordering::Relaxed);
        if let Err((code, message)) = fetch(&o, url, &roots) {
            status = if TIMED_OUT.load(Ordering::Relaxed) {
                28
            } else {
                code
            };
            if !o.silent || o.show_error {
                iron_rt::eprintln!("traer: ({status}) {message}");
            }
        }
    }
    status
}

// --- conectar ---

static RESIZED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_resize(_: i32) {
    RESIZED.store(true, Ordering::Relaxed);
}

/// Terminal without echo (and, if `raw`, without any processing).
/// Returns the settings to restore.
fn set_terminal(fd: usize, raw: bool) -> Option<sys::Termios> {
    let saved = sys::tcgetattr(fd).ok()?;
    let mut t = sys::tcgetattr(fd).ok()?;
    // ECHO | ICANON | ISIG
    t.lflag &= !(0o10 | 0o2 | 0o1);
    if raw {
        // ECHONL, IEXTEN; input translation and flow control; output processing.
        t.lflag &= !(0o100 | 0o100000);
        t.iflag &= !(0o1 | 0o2 | 0o10 | 0o40 | 0o100 | 0o200 | 0o400 | 0o2000);
        t.oflag &= !0o1;
        t.cflag |= 0o60;
    }
    t.cc[6] = 1;
    t.cc[5] = 0;
    sys::tcsetattr(fd, &t).ok()?;
    Some(saved)
}

fn window_size() -> (u32, u32) {
    let mut size = [0u16; 4];
    match sys::ioctl(0, sys::TIOCGWINSZ, size.as_mut_ptr() as usize) {
        Ok(_) if size[1] > 0 => (size[1] as u32, size[0] as u32),
        _ => (80, 24),
    }
}

/// Asks on the terminal, even when stdin is redirected.
fn prompt(question: &str, secret: bool) -> Result<Vec<u8>, String> {
    let fd = sys::openat(-100, "/dev/tty", sys::O_RDWR, 0)
        .map_err(|_| "no hay terminal para preguntar")?;
    let saved = if secret {
        set_terminal(fd, false)
    } else {
        None
    };
    // Reserved up front so a password is never left behind by a reallocation.
    let mut answer = Vec::with_capacity(1024);
    let result = (|| {
        if secret && saved.is_none() {
            return Err("no se puede ocultar lo escrito".to_string());
        }
        write_fd(fd, question.as_bytes()).map_err(error_text)?;
        loop {
            let mut c = [0u8; 1];
            if read_fd(fd, &mut c).map_err(error_text)? == 0 {
                return Err("entrada cerrada".to_string());
            }
            match c[0] {
                b'\n' | b'\r' => return Ok(()),
                3 => return Err("cancelado".to_string()),
                8 | 127 => {
                    answer.pop();
                }
                c if answer.len() < 1024 => answer.push(c),
                _ => {}
            }
        }
    })();
    if let Some(saved) = saved {
        let _ = sys::tcsetattr(fd, &saved);
        let _ = write_fd(fd, b"\n");
    }
    let _ = sys::close(fd);
    result.map(|()| answer)
}

fn check_host(path: &str, dir: &str, name: &str, blob: &[u8]) -> Result<(), String> {
    let file = match sys::openat(-100, path, sys::O_RDONLY, 0) {
        // Never treat an unreadable list as empty.
        Err(e) if e != sys::ENOENT => return Err(format!("{path}: {}", sys::strerror(e))),
        Err(_) => String::new(),
        Ok(fd) => {
            let data = read_all(fd);
            let _ = sys::close(fd);
            String::from_utf8_lossy(&data?).into_owned()
        }
    };
    let digest: Vec<u8> = <iron_net::sha2::Sha256 as iron_net::sha2::Hash>::digest(blob);
    let fingerprint = sshfiles::base64_encode(&digest);
    let fingerprint = fingerprint.trim_end_matches('=');
    let kind = ssh::Reader(blob)
        .string()
        .map(ssh::printable)
        .unwrap_or_default();
    match sshfiles::check_known(&file, name, blob) {
        Known::Match => Ok(()),
        Known::Changed => Err(format!(
            "¡LA CLAVE DE {name} HA CAMBIADO! Puede que alguien esté interceptando la conexión.\n\
             Recibida: {kind} SHA256:{fingerprint}\nRevisa {path}. Conexión cancelada."
        )),
        Known::Unknown => {
            let question = format!(
                "Servidor desconocido {name}\n{kind} SHA256:{fingerprint}\n¿Confiar y guardar la clave? (si/no) "
            );
            if !matches!(prompt(&question, false)?.as_slice(), b"si" | b"yes") {
                return Err("clave del servidor no aceptada".to_string());
            }
            let _ = sys::mkdirat(-100, dir, 0o700);
            let flags = sys::O_WRONLY | sys::O_CREAT | sys::O_APPEND;
            let fd = sys::openat(-100, path, flags, 0o600).map_err(error_text)?;
            let gap = if file.is_empty() || file.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            let line = format!("{gap}{name} {kind} {}\n", sshfiles::base64_encode(blob));
            let written = write_fd(fd, line.as_bytes()).map_err(error_text);
            let _ = sys::close(fd);
            written
        }
    }
}

fn conectar(args: &[&str]) -> Result<i32, String> {
    let a: SshArgs = sshfiles::parse_ssh_args(args)?;
    let user = a
        .user
        .as_deref()
        .or_else(|| iron_rt::env("USER"))
        .unwrap_or("root");
    let home = iron_rt::env("HOME").unwrap_or("/root");
    let dir = format!("{home}/.ssh");
    let known = format!("{dir}/known_hosts");
    let name = sshfiles::host_entry(&a.host, a.port);
    let listed = read_text(&known);
    let mut sock = connect(&a.host, a.port, None).map_err(|e| e.1)?;
    sock.stall = Some(120_000);
    let mut check = |blob: &[u8]| check_host(&known, &dir, &name, blob);
    let mut client = Client::connect(
        sock,
        random,
        &sshfiles::known_types(&listed, &name),
        &mut check,
    )?;
    // Sessions may stay quiet for as long as they like.
    client.transport().stall = None;
    authenticate(&mut client, &a, user, &dir)?;

    // A forwarded connection that goes away must not kill the client.
    let _ = sys::sigaction(13, 1, 0);
    let mut listeners = Vec::new();
    for f in &a.forwards {
        listeners.push((listen(&f.bind, f.port)?, f));
    }
    if a.no_session {
        return session(&mut client, &listeners, false);
    }

    let tty = sys::tcgetattr(0).is_ok();
    let interactive = tty && a.command.is_empty();
    let (cols, rows) = window_size();
    let term = iron_rt::env("TERM").unwrap_or("xterm");
    client.open_session(interactive.then_some((term, cols, rows)), &a.command)?;
    let saved = if interactive {
        let _ = sys::sigaction(28, on_resize as *const () as usize, 0);
        set_terminal(0, true)
    } else {
        None
    };
    let status = session(&mut client, &listeners, true);
    if let Some(saved) = saved {
        let _ = sys::tcsetattr(0, &saved);
    }
    client.disconnect();
    status
}

/// Reads a private key, asking for its passphrase if it has one.
fn load_key(path: &str, text: &str) -> Result<[u8; 32], String> {
    match sshfiles::parse_private_key(text, None) {
        Err(sshfiles::NEEDS_PASSPHRASE) => {}
        r => return r.map_err(String::from),
    }
    for _ in 0..3 {
        let mut pass = prompt(&format!("Contraseña de la clave {path}: "), true)?;
        let seed = sshfiles::parse_private_key(text, Some(&pass));
        pass.fill(0);
        core::hint::black_box(&pass);
        match seed {
            Err(sshfiles::WRONG_PASSPHRASE) => {
                iron_rt::eprintln!("conectar: {}", sshfiles::WRONG_PASSPHRASE)
            }
            r => return r.map_err(String::from),
        }
    }
    Err(sshfiles::WRONG_PASSPHRASE.to_string())
}

fn authenticate(
    client: &mut Client<Sock>,
    a: &SshArgs,
    user: &str,
    dir: &str,
) -> Result<(), String> {
    let mut banner = |text: &str| iron_rt::eprint!("{text}");
    client.request_auth()?;
    let path = a
        .identity
        .clone()
        .unwrap_or_else(|| format!("{dir}/id_ed25519"));
    match read_file(&path) {
        Ok(mut data) => {
            let seed = load_key(&path, &String::from_utf8_lossy(&data));
            data.fill(0);
            match seed {
                Ok(mut seed) => {
                    let ok = client.auth_key(user, &seed, &mut banner);
                    seed.fill(0);
                    core::hint::black_box(&seed);
                    if ok? {
                        return Ok(());
                    }
                }
                Err(e) => iron_rt::eprintln!("conectar: {path}: {e}"),
            }
        }
        Err(e) if a.identity.is_some() => return Err(format!("{path}: {e}")),
        Err(_) => {}
    }
    let host = &a.host;
    for _ in 0..3 {
        let mut password = prompt(&format!("Contraseña de {user}@{host}: "), true)?;
        let ok = client.auth_password(user, &password, &mut banner);
        password.fill(0);
        core::hint::black_box(&password);
        if ok? {
            return Ok(());
        }
        iron_rt::eprintln!("conectar: acceso denegado");
    }
    Err("no se pudo autenticar".to_string())
}

/// Ends our side of a connection, so the local peer sees end of file.
fn shutdown(fd: usize) {
    // SAFETY: integer-only syscall (SHUT_WR).
    unsafe { sys::syscall2(serve::SHUTDOWN, fd, 1) };
}

/// A local connection being forwarded.
struct Forwarded {
    sock: Sock,
    id: u32,
    reading: bool,
}

fn session(
    client: &mut Client<Sock>,
    listeners: &[(Sock, &sshfiles::Forward)],
    has_session: bool,
) -> Result<i32, String> {
    let mut status = 255;
    let mut input = has_session;
    let mut chunk = [0u8; 16 * 1024];
    let mut connections: Vec<Forwarded> = Vec::new();
    loop {
        if RESIZED.swap(false, Ordering::Relaxed) && has_session {
            let (cols, rows) = window_size();
            client.resize(cols, rows)?;
        }
        let want = |fd: usize, yes: bool| sys::PollFd {
            fd: if yes { fd as i32 } else { -1 },
            events: sys::POLLIN,
            revents: 0,
        };
        let room = client.writable(0).min(chunk.len());
        let mut fds = Vec::from([
            want(client.transport().fd, true),
            want(0, input && room > 0),
        ]);
        fds.extend(
            listeners
                .iter()
                .map(|(l, _)| want(l.fd, connections.len() < 32)),
        );
        let ready: Vec<bool> = connections
            .iter()
            .map(|c| c.reading && client.writable(c.id) > 0)
            .collect();
        fds.extend(
            connections
                .iter()
                .zip(&ready)
                .map(|(c, r)| want(c.sock.fd, *r)),
        );
        match sys::ppoll(&mut fds, client.buffered().then_some(0)) {
            Ok(_) => {}
            Err(EINTR) => continue,
            Err(e) => return Err(error_text(e)),
        }
        if fds[1].revents != 0 {
            match read_fd(0, &mut chunk[..room]) {
                Ok(0) | Err(_) => {
                    input = false;
                    client.eof(0)?;
                }
                Ok(n) => client.send_data(0, &chunk[..n])?,
            }
        }
        let polled = &fds[2 + listeners.len()..];
        for (c, fd) in connections.iter_mut().zip(polled) {
            let room = client.writable(c.id).min(chunk.len());
            if fd.revents == 0 || room == 0 {
                continue;
            }
            match read_fd(c.sock.fd, &mut chunk[..room]) {
                Ok(0) => {
                    c.reading = false;
                    client.eof(c.id)?;
                }
                Err(_) => {
                    c.reading = false;
                    client.close(c.id)?;
                }
                Ok(n) => client.send_data(c.id, &chunk[..n])?,
            }
        }
        for ((listener, f), fd) in listeners.iter().zip(&fds[2..]) {
            if fd.revents == 0 {
                continue;
            }
            // SAFETY: a null address is not written to.
            let new = unsafe { sys::syscall6(serve::ACCEPT4, listener.fd, 0, 0, 0, 0, 0) };
            if new >= 0 {
                let sock = Sock {
                    fd: new as usize,
                    deadline: None,
                    stall: Some(30_000),
                };
                let id = client.open_forward(&f.host, f.host_port)?;
                connections.push(Forwarded {
                    sock,
                    id,
                    reading: true,
                });
            }
        }
        if fds[0].revents != 0 || client.buffered() {
            match client.next_event()? {
                Event::Data(0, d) => write_fd(1, &d).map_err(error_text)?,
                // shortcut: a blocking write, so one stalled local reader
                // holds the others; queue per connection if that bites.
                Event::Data(id, d) => {
                    if let Some(c) = connections.iter_mut().find(|c| c.id == id)
                        && c.sock.write_all(&d).is_err()
                    {
                        client.close(id)?;
                    }
                }
                Event::Stderr(d) => write_fd(2, &d).map_err(error_text)?,
                Event::Exit(code) => status = code as i32,
                Event::Eof(id) => {
                    if let Some(c) = connections.iter().find(|c| c.id == id) {
                        shutdown(c.sock.fd);
                    }
                }
                Event::Closed(0) => return Ok(status),
                Event::Closed(id) => connections.retain(|c| c.id != id),
                Event::Idle => {}
            }
        }
    }
}
