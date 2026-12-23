//! IRON OS networking for the browser: TCP and UDP sockets of the IRON
//! kernel (H10), DNS over UDP to the `/etc/resolv.conf` server and kernel
//! entropy from `getrandom`. TLS, HTTP and DNS messages are `iron-net`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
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
pub struct Sock(usize);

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
        finish(self, 0)
    }
    fn descriptor(&self) -> i32 {
        self.0 as i32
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
    if let Some(ip) = dns::parse_ipv4(host) {
        return Ok(Vec::from([IpAddr::from(ip)]));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<Ipv6Addr>() {
        return Ok(Vec::from([IpAddr::V6(ip)]));
    }
    if host == "localhost" {
        return Ok(Vec::from([
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ]));
    }
    let missing = || format!("no se encuentra {host} (DNS)");
    let now = wall_clock();
    if let Some(addrs) = now.and_then(|n| cache.get(host, n)) {
        return if addrs.is_empty() {
            Err(missing())
        } else {
            Ok(addrs.to_vec())
        };
    }
    let server = read_text("/etc/resolv.conf")
        .and_then(|t| dns::nameserver(&t))
        .ok_or_else(|| String::from("no hay servidor DNS (/etc/resolv.conf)"))?;
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    let fd = check(unsafe { sys::syscall3(nr::SOCKET, 2, 2, 0) })?;
    let guard = Sock(fd);
    let mut id_bytes = [0u8; 2];
    random_fill(&mut id_bytes);
    let id = u16::from_le_bytes(id_bytes);
    let id6 = id.wrapping_add(1);
    let invalid = || format!("nombre no válido: {host}");
    let queries = [
        (id, dns::query(id, host).ok_or_else(invalid)?),
        (id6, dns::query_aaaa(id6, host).ok_or_else(invalid)?),
    ];
    let addr = sockaddr(IpAddr::from(server), 53).0;
    // Answers for A and AAAA, as they arrive.
    let mut answers: [Option<Result<Vec<IpAddr>, dns::DnsError>>; 2] = [None, None];
    let mut ttl = u32::MAX;
    for _ in 0..3 {
        for (i, (_, q)) in queries.iter().enumerate() {
            if answers[i].is_some() {
                continue;
            }
            // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments
            // refer to live buffers sized as the syscall expects.
            check(unsafe {
                sys::syscall6(
                    nr::SENDTO,
                    guard.0,
                    q.as_ptr() as usize,
                    q.len(),
                    0,
                    addr.as_ptr() as usize,
                    16,
                )
            })?;
        }
        while answers.iter().any(Option::is_none) {
            let mut fds = [sys::PollFd {
                fd: guard.0 as i32,
                events: sys::POLLIN,
                revents: 0,
            }];
            let has_a = matches!(answers[0], Some(Ok(_)));
            let wait = if has_a { 200 } else { 2000 };
            if sys::ppoll(&mut fds, Some(wait)).unwrap_or(0) == 0 {
                break;
            }
            let mut buf = [0u8; 1500];
            // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments
            // refer to live buffers sized as the syscall expects.
            let n = check(unsafe {
                sys::syscall6(
                    nr::RECVFROM,
                    guard.0,
                    buf.as_mut_ptr() as usize,
                    buf.len(),
                    0,
                    0,
                    0,
                )
            })?;
            for (i, (id, _)) in queries.iter().enumerate() {
                match dns::parse_addresses(&buf[..n], *id) {
                    Err(dns::DnsError::WrongId) => {}
                    r => {
                        if r.is_ok() {
                            ttl = ttl.min(dns::min_ttl(&buf[..n]).unwrap_or(0));
                        }
                        answers[i] = Some(r);
                    }
                }
            }
        }
        // Any address is enough; otherwise wait for both verdicts.
        if answers.iter().any(|a| matches!(a, Some(Ok(_)))) || answers.iter().all(Option::is_some) {
            break;
        }
    }
    let [a, aaaa] = answers;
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

/// Longest wait for one address before trying the next.
const CONNECT_MS: u64 = 5000;

/// Opens a TCP connection to `ip`, giving up after `CONNECT_MS`.
/// Opens a non-blocking socket and begins its connect.
fn dial(ip: IpAddr, port: u16) -> Result<Sock, String> {
    const EINPROGRESS: isize = 115;
    let (addr, len) = sockaddr(ip, port);
    let family = if ip.is_ipv6() { 10 } else { 2 };
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    let fd = check(unsafe { sys::syscall3(nr::SOCKET, family, 1 | NONBLOCK, 0) })?;
    let sock = Sock(fd);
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

fn open(ip: IpAddr, port: u16) -> Result<Sock, String> {
    let sock = dial(ip, port)?;
    if !finish(&sock, CONNECT_MS)? {
        return Err(String::from("tiempo de espera agotado"));
    }
    Ok(sock)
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
    dns: dns::Cache,
}

impl Platform for IronNet {
    type Conn = Sock;

    fn connect(&mut self, host: &str, port: u16) -> Result<Sock, String> {
        let addrs = resolve(&mut self.dns, host)?;
        dns::first_connected(&addrs, |ip| open(ip, port))
            .map_err(|e| format!("no se puede conectar con {host} (puerto {port}): {e}"))
    }

    fn connect_start(&mut self, host: &str, port: u16) -> Result<Sock, String> {
        // Only the first address; `Client` falls back to `connect` if it fails.
        let addrs = resolve(&mut self.dns, host)?;
        let first = addrs.first().ok_or("sin direcciones")?;
        dial(*first, port)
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
