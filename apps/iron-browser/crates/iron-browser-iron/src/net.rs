//! IRON OS networking for the browser: TCP and UDP sockets of the IRON
//! kernel (H10), DNS over UDP to the `/etc/resolv.conf` server and kernel
//! entropy from `getrandom`. TLS, HTTP and DNS messages are `iron-net`.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use iron_net::dns;
use iron_net::http::{Client, Platform};
use iron_net::tls::Transport;
use iron_net::x509::RootStore;
use iron_rt::sys;

#[cfg(target_arch = "x86_64")]
mod nr {
    pub const SOCKET: usize = 41;
    pub const CONNECT: usize = 42;
    pub const GETSOCKOPT: usize = 55;
    pub const SENDTO: usize = 44;
    pub const RECVFROM: usize = 45;
    pub const GETRANDOM: usize = 318;
    pub const CLOCK_GETTIME: usize = 228;
}
#[cfg(target_arch = "x86")]
mod nr {
    pub const SOCKET: usize = 359;
    pub const CONNECT: usize = 362;
    pub const GETSOCKOPT: usize = 365;
    pub const SENDTO: usize = 369;
    pub const RECVFROM: usize = 371;
    pub const GETRANDOM: usize = 355;
    pub const CLOCK_GETTIME: usize = 403; // clock_gettime64
}
#[cfg(target_arch = "aarch64")]
mod nr {
    pub const SOCKET: usize = 198;
    pub const CONNECT: usize = 203;
    pub const GETSOCKOPT: usize = 209;
    pub const SENDTO: usize = 206;
    pub const RECVFROM: usize = 207;
    pub const GETRANDOM: usize = 278;
    pub const CLOCK_GETTIME: usize = 113;
}

pub const ROOTS_PATH: &str = "/etc/ssl/certs/ca-certificates.crt";

fn check(r: isize) -> Result<usize, String> {
    if r < 0 {
        Err(String::from(sys::strerror(-r as i64)))
    } else {
        Ok(r as usize)
    }
}

/// `sockaddr_in` or `sockaddr_in6` and its length.
fn sockaddr(ip: IpAddr, port: u16) -> ([u8; 28], usize) {
    let mut a = [0u8; 28];
    a[2..4].copy_from_slice(&port.to_be_bytes());
    match ip {
        IpAddr::V4(ip) => {
            a[0] = 2;
            a[4..8].copy_from_slice(&ip.octets());
            (a, 16)
        }
        IpAddr::V6(ip) => {
            a[0] = 10;
            a[8..24].copy_from_slice(&ip.octets());
            (a, 28)
        }
    }
}

const NONBLOCK: usize = 0o4000;
/// Longest a send may make no progress.
const SEND_STALL_MS: u64 = 30_000;

/// A connected kernel TCP socket.
pub struct Sock(usize, Option<Box<Dial>>);

impl Drop for Sock {
    fn drop(&mut self) {
        let _ = sys::close(self.0);
    }
}

impl Sock {
    /// The descriptor, for `ppoll`.
    pub fn fd(&self) -> usize {
        self.0
    }
}

impl Transport for Sock {
    fn connected(&mut self) -> Result<bool, String> {
        let Some(dialing) = &mut self.1 else {
            return Ok(true);
        };
        let Some(mut won) = dialing.step()? else {
            return Ok(false);
        };
        core::mem::swap(&mut self.0, &mut won.0);
        self.1 = None;
        Ok(true)
    }
    fn descriptor(&self) -> i32 {
        self.1.as_ref().map_or(self.0 as i32, |d| d.descriptor())
    }
    fn wants_write(&self) -> bool {
        self.1.as_ref().is_some_and(|d| !d.attempts.is_empty())
    }
    fn write_some(&mut self, data: &[u8]) -> Result<usize, String> {
        const F_SETFL: usize = 4;
        const EAGAIN: i64 = 11;
        let text = |e| String::from(sys::strerror(e));
        sys::fcntl(self.0, F_SETFL, NONBLOCK).map_err(text)?;
        let wrote = sys::write(self.0, data);
        sys::fcntl(self.0, F_SETFL, 0).map_err(text)?;
        match wrote {
            Ok(0) => Err(String::from("conexión cerrada al enviar")),
            Ok(n) => Ok(n),
            Err(EAGAIN) => Ok(0),
            Err(e) => Err(text(e)),
        }
    }
    fn ready(&mut self) -> Result<bool, String> {
        let mut fds = [sys::PollFd {
            fd: self.0 as i32,
            events: sys::POLLIN,
            revents: 0,
        }];
        match sys::ppoll(&mut fds, Some(0)) {
            Ok(n) => Ok(n > 0),
            Err(e) => Err(String::from(sys::strerror(e))),
        }
    }
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        sys::read(self.0, buf).map_err(|e| String::from(sys::strerror(e)))
    }
    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        // Non-blocking while sending, so a peer that stops reading cannot
        // hang the browser.
        const F_SETFL: usize = 4;
        const EAGAIN: i64 = 11;
        let text = |e| String::from(sys::strerror(e));
        sys::fcntl(self.0, F_SETFL, NONBLOCK).map_err(text)?;
        let mut rest = data;
        let result = loop {
            if rest.is_empty() {
                break Ok(());
            }
            let mut fds = [sys::PollFd {
                fd: self.0 as i32,
                events: sys::POLLOUT,
                revents: 0,
            }];
            match sys::ppoll(&mut fds, Some(SEND_STALL_MS)) {
                Ok(0) => break Err(String::from("tiempo de envío agotado")),
                Err(e) => break Err(text(e)),
                Ok(_) => {}
            }
            match sys::write(self.0, rest) {
                Ok(0) => break Err(String::from("conexión cerrada al enviar")),
                Ok(n) => rest = &rest[n..],
                Err(EAGAIN) => {}
                Err(e) => break Err(text(e)),
            }
        };
        sys::fcntl(self.0, F_SETFL, 0).map_err(text)?;
        result
    }
}

/// True when the kernel has a seeded CSPRNG.
pub fn random_available() -> bool {
    let mut b = [0u8; 1];
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    unsafe { sys::syscall3(nr::GETRANDOM, b.as_mut_ptr() as usize, 1, 0) == 1 }
}

fn read_text(path: &str) -> Option<String> {
    let fd = sys::openat(sys::AT_FDCWD, path, sys::O_RDONLY, 0).ok()?;
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = sys::read(fd, &mut chunk) {
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    let _ = sys::close(fd);
    String::from_utf8(data).ok()
}

/// Resolves `host`: one A and one AAAA query sent together (3 tries). Once
/// the A answer is in, AAAA gets only a short extra wait.
/// Names looked up over DNS are cached for their TTL.
pub fn resolve(cache: &mut dns::Cache, host: &str) -> Result<Vec<IpAddr>, String> {
    match start_lookup(cache, host) {
        Started::Done(result) => result,
        Started::Wait(mut lookup) => loop {
            if let Some(result) = lookup.step(cache, true) {
                break result;
            }
        },
    }
}

enum Started {
    Done(Result<Vec<IpAddr>, String>),
    Wait(Box<Lookup>),
}

/// A DNS question in flight: A and AAAA together, three rounds.
struct Lookup {
    host: String,
    sock: Sock,
    server: [u8; 4],
    queries: [(u16, Vec<u8>); 2],
    /// Answers for A and AAAA, as they arrive.
    answers: [Option<Result<Vec<IpAddr>, dns::DnsError>>; 2],
    ttl: u32,
    round: u32,
    /// When the current round ends, in `millis`.
    until: u64,
    now: Option<i64>,
}

fn start_lookup(cache: &mut dns::Cache, host: &str) -> Started {
    if let Some(ip) = dns::parse_ipv4(host) {
        return Started::Done(Ok(Vec::from([IpAddr::from(ip)])));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<Ipv6Addr>() {
        return Started::Done(Ok(Vec::from([IpAddr::V6(ip)])));
    }
    if host == "localhost" {
        return Started::Done(Ok(Vec::from([
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ])));
    }
    let missing = || format!("no se encuentra {host} (DNS)");
    let now = wall_clock();
    if let Some(addrs) = now.and_then(|n| cache.get(host, n)) {
        return Started::Done(if addrs.is_empty() {
            Err(missing())
        } else {
            Ok(addrs.to_vec())
        });
    }
    match Lookup::new(host, now) {
        Ok(lookup) => Started::Wait(Box::new(lookup)),
        Err(e) => Started::Done(Err(e)),
    }
}

impl Lookup {
    fn new(host: &str, now: Option<i64>) -> Result<Self, String> {
        let server = read_text("/etc/resolv.conf")
            .and_then(|t| dns::nameserver(&t))
            .ok_or_else(|| String::from("no hay servidor DNS (/etc/resolv.conf)"))?;
        // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
        // integers.
        let fd = check(unsafe { sys::syscall3(nr::SOCKET, 2, 2, 0) })?;
        let sock = Sock(fd, None);
        let mut id_bytes = [0u8; 2];
        random_fill(&mut id_bytes);
        let id = u16::from_le_bytes(id_bytes);
        let id6 = id.wrapping_add(1);
        let invalid = || format!("nombre no válido: {host}");
        let queries = [
            (id, dns::query(id, host).ok_or_else(invalid)?),
            (id6, dns::query_aaaa(id6, host).ok_or_else(invalid)?),
        ];
        let lookup = Self {
            host: host.to_string(),
            sock,
            server,
            queries,
            answers: [None, None],
            ttl: u32::MAX,
            round: 1,
            until: millis() + 2000,
            now,
        };
        lookup.send()?;
        Ok(lookup)
    }

    fn send(&self) -> Result<(), String> {
        let addr = sockaddr(IpAddr::from(self.server), 53).0;
        for (i, (_, q)) in self.queries.iter().enumerate() {
            if self.answers[i].is_some() {
                continue;
            }
            // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments
            // refer to live buffers sized as the syscall expects.
            check(unsafe {
                sys::syscall6(
                    nr::SENDTO,
                    self.sock.0,
                    q.as_ptr() as usize,
                    q.len(),
                    0,
                    addr.as_ptr() as usize,
                    16,
                )
            })?;
        }
        Ok(())
    }

    /// Takes at most one datagram, waiting for it only if `block`.
    fn step(&mut self, cache: &mut dns::Cache, block: bool) -> Option<Result<Vec<IpAddr>, String>> {
        let mut fds = [sys::PollFd {
            fd: self.sock.0 as i32,
            events: sys::POLLIN,
            revents: 0,
        }];
        let wait = if block {
            self.until.saturating_sub(millis())
        } else {
            0
        };
        if sys::ppoll(&mut fds, Some(wait)).unwrap_or(0) > 0 {
            let mut buf = [0u8; 1500];
            // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments
            // refer to live buffers sized as the syscall expects.
            let n = check(unsafe {
                sys::syscall6(
                    nr::RECVFROM,
                    self.sock.0,
                    buf.as_mut_ptr() as usize,
                    buf.len(),
                    0,
                    0,
                    0,
                )
            });
            let n = match n {
                Ok(n) => n,
                Err(e) => return Some(Err(e)),
            };
            for (i, (id, _)) in self.queries.iter().enumerate() {
                match dns::parse_addresses(&buf[..n], *id) {
                    Err(dns::DnsError::WrongId) => {}
                    r => {
                        if r.is_ok() {
                            self.ttl = self.ttl.min(dns::min_ttl(&buf[..n]).unwrap_or(0));
                        }
                        self.answers[i] = Some(r);
                    }
                }
            }
            if self.answers.iter().all(Option::is_some) {
                return Some(self.finish(cache));
            }
            // Once the A answer is in, AAAA gets only a short extra wait.
            if matches!(self.answers[0], Some(Ok(_))) {
                self.until = self.until.min(millis() + 200);
            }
        }
        if millis() < self.until {
            return None;
        }
        // Any address is enough.
        if self.round >= 3 || self.answers.iter().any(|a| matches!(a, Some(Ok(_)))) {
            return Some(self.finish(cache));
        }
        self.round += 1;
        self.until = millis() + 2000;
        self.send().err().map(Err)
    }

    fn finish(&mut self, cache: &mut dns::Cache) -> Result<Vec<IpAddr>, String> {
        let [a, aaaa] = core::mem::take(&mut self.answers);
        let (host, now, ttl, server) = (self.host.as_str(), self.now, self.ttl, self.server);
        let missing = || format!("no se encuentra {host} (DNS)");
        let v6 = match &aaaa {
            Some(Ok(v)) => v.as_slice(),
            _ => &[],
        };
        let v4 = match &a {
            Some(Ok(v)) => v.as_slice(),
            _ => &[],
        };
        let order = dns::connect_order(v6, v4);
        if !order.is_empty() {
            if let Some(n) = now {
                // A missing answer means a short life, so it is asked again soon.
                let both = a.is_some() && aaaa.is_some();
                let ttl = if both {
                    ttl
                } else {
                    ttl.min(dns::NEGATIVE_TTL)
                };
                cache.put(host, &order, ttl, n);
            }
            return Ok(order);
        }
        match a {
            Some(Err(dns::DnsError::NotFound)) => {
                if let (Some(n), Some(Err(dns::DnsError::NotFound))) = (now, &aaaa) {
                    cache.put(host, &[], dns::NEGATIVE_TTL, n);
                }
                Err(missing())
            }
            Some(Err(e)) => Err(format!("respuesta DNS no válida para {host}: {e:?}")),
            _ => Err(format!(
                "el servidor DNS no responde ({}.{}.{}.{})",
                server[0], server[1], server[2], server[3]
            )),
        }
    }
}

/// Longest wait for one address before trying the next.
const CONNECT_MS: u64 = 5000;

/// Opens a non-blocking socket and begins its connect.
fn dial(ip: IpAddr, port: u16) -> Result<Sock, String> {
    const EINPROGRESS: isize = 115;
    let (addr, len) = sockaddr(ip, port);
    let family = if ip.is_ipv6() { 10 } else { 2 };
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    let fd = check(unsafe { sys::syscall3(nr::SOCKET, family, 1 | NONBLOCK, 0) })?;
    let sock = Sock(fd, None);
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
    // to live buffers sized as the syscall expects.
    let r = unsafe { sys::syscall3(nr::CONNECT, sock.0, addr.as_ptr() as usize, len) };
    if r != -EINPROGRESS {
        check(r)?;
    }
    Ok(sock)
}

/// Waits up to `ms` for a connect begun by `dial`; `false` while in progress.
fn finish(sock: &Sock, ms: u64) -> Result<bool, String> {
    let mut fds = [sys::PollFd {
        fd: sock.0 as i32,
        events: sys::POLLOUT,
        revents: 0,
    }];
    if sys::ppoll(&mut fds, Some(ms)).unwrap_or(0) == 0 {
        return Ok(false);
    }
    let (mut error, mut size) = (0i32, 4u32);
    // SAFETY: SOL_SOCKET/SO_ERROR writes one int; both pointers are live locals.
    check(unsafe {
        sys::syscall6(
            nr::GETSOCKOPT,
            sock.0,
            1,
            4,
            &mut error as *mut i32 as usize,
            &mut size as *mut u32 as usize,
            0,
        )
    })?;
    check(-(error as isize))?;
    // F_SETFL: back to blocking reads and writes.
    sys::fcntl(sock.0, 4, 0).map_err(|e| String::from(sys::strerror(e)))?;
    Ok(true)
}

/// Milliseconds of CLOCK_MONOTONIC.
fn millis() -> u64 {
    let mut ts = [0i64; 2];
    // SAFETY: raw Linux syscall with the ABI number for this arch; the pointer refers to a
    // live 64-bit timespec.
    unsafe { sys::syscall2(nr::CLOCK_GETTIME, 1, ts.as_mut_ptr() as usize) };
    ts[0] as u64 * 1000 + ts[1] as u64 / 1_000_000
}

/// Head start of one address over the next (RFC 8305).
const STAGGER_MS: u64 = 250;

/// Name resolution and connect in progress: every address, staggered.
struct Dial {
    host: String,
    port: u16,
    cache: Rc<RefCell<dns::Cache>>,
    lookup: Option<Box<Lookup>>,
    addrs: Vec<IpAddr>,
    next: usize,
    /// Sockets connecting, and when each began.
    attempts: Vec<(Sock, u64)>,
    error: String,
}

impl Dial {
    fn new(host: &str, port: u16, cache: Rc<RefCell<dns::Cache>>) -> Result<Self, String> {
        let started = start_lookup(&mut cache.borrow_mut(), host);
        let (addrs, lookup) = match started {
            Started::Done(addrs) => (addrs?, None),
            Started::Wait(lookup) => (Vec::new(), Some(lookup)),
        };
        Ok(Self {
            host: host.to_string(),
            port,
            cache,
            lookup,
            addrs,
            next: 0,
            attempts: Vec::new(),
            error: String::from("sin direcciones"),
        })
    }

    fn step(&mut self) -> Result<Option<Sock>, String> {
        if let Some(lookup) = &mut self.lookup {
            let Some(addrs) = lookup.step(&mut self.cache.borrow_mut(), false) else {
                return Ok(None);
            };
            self.addrs = addrs?;
            self.lookup = None;
        }
        let now = millis();
        if let Some(&ip) = self.addrs.get(self.next)
            && self.attempts.last().is_none_or(|a| now - a.1 >= STAGGER_MS)
        {
            self.next += 1;
            match dial(ip, self.port) {
                Ok(sock) => self.attempts.push((sock, now)),
                Err(e) => self.error = format!("{ip}: {e}"),
            }
        }
        let mut i = 0;
        while i < self.attempts.len() {
            match finish(&self.attempts[i].0, 0) {
                Ok(true) => return Ok(Some(self.attempts.remove(i).0)),
                Ok(false) if now - self.attempts[i].1 < CONNECT_MS => i += 1,
                result => {
                    self.error = result
                        .err()
                        .unwrap_or_else(|| String::from("tiempo de espera agotado"));
                    self.attempts.remove(i);
                }
            }
        }
        if self.attempts.is_empty() && self.next >= self.addrs.len() {
            return Err(format!(
                "no se puede conectar con {} (puerto {}): {}",
                self.host, self.port, self.error
            ));
        }
        Ok(None)
    }

    fn descriptor(&self) -> i32 {
        let attempt = self.attempts.last().map(|a| a.0.0 as i32);
        let lookup = self.lookup.as_ref().map(|l| l.sock.0 as i32);
        attempt.or(lookup).unwrap_or(-1)
    }
}

fn random_fill(buf: &mut [u8]) -> bool {
    let mut done = 0;
    while done < buf.len() {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        let r = unsafe {
            sys::syscall3(
                nr::GETRANDOM,
                buf[done..].as_mut_ptr() as usize,
                buf.len() - done,
                0,
            )
        };
        if r <= 0 {
            return false;
        }
        done += r as usize;
    }
    true
}

#[derive(Default)]
pub struct IronNet {
    dns: Rc<RefCell<dns::Cache>>,
}

impl Platform for IronNet {
    type Conn = Sock;

    fn connect(&mut self, host: &str, port: u16) -> Result<Sock, String> {
        let mut sock = self.connect_start(host, port)?;
        while !sock.connected()? {
            let _ = sys::ppoll(&mut [], Some(20));
        }
        Ok(sock)
    }

    fn connect_start(&mut self, host: &str, port: u16) -> Result<Sock, String> {
        let dialing = Dial::new(host, port, self.dns.clone())?;
        Ok(Sock(usize::MAX, Some(Box::new(dialing))))
    }

    fn random(&mut self, buf: &mut [u8]) {
        // `fetch` checks `random_available` first; a failure here would
        // mean the generator disappeared, which cannot happen.
        assert!(random_fill(buf), "getrandom failed");
    }

    fn now(&self) -> Option<i64> {
        wall_clock()
    }
}

/// Unix seconds from CLOCK_REALTIME (the kernel reads the hardware RTC at
/// boot); None when the kernel has no wall clock.
pub fn wall_clock() -> Option<i64> {
    let mut ts = [0i64; 2]; // 64-bit timespec on every target used here
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    let r = unsafe { sys::syscall2(nr::CLOCK_GETTIME, 0, ts.as_mut_ptr() as usize) };
    (r == 0 && ts[0] > 0).then_some(ts[0])
}

pub fn client() -> Client<IronNet> {
    let pem = read_text(ROOTS_PATH).unwrap_or_default();
    Client::new(IronNet::default(), RootStore::from_pem(&pem))
}

/// Short reason why networking cannot work, if any.
pub fn unavailable() -> Option<String> {
    if read_text("/etc/resolv.conf").is_none() {
        return Some(String::from(
            "IRON OS no tiene red: arranca QEMU con una tarjeta virtio-net \
             (por ejemplo -netdev user,id=n0 -device virtio-net-pci,disable-modern=on,netdev=n0)",
        ));
    }
    if !random_available() {
        return Some(String::from(
            "falta entropía segura para TLS: añade un dispositivo virtio-rng a QEMU \
             (-device virtio-rng-pci,disable-modern=on)",
        ));
    }
    None
}

pub fn describe_security(s: &str) -> String {
    if s.starts_with("TLS") && wall_clock().is_none() {
        format!(
            "{s} · fechas del certificado sin comprobar (IRON OS no tiene reloj de tiempo real)"
        )
    } else {
        s.to_string()
    }
}
