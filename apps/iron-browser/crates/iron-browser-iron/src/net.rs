//! IRON OS networking for the browser: TCP and UDP sockets of the IRON
//! kernel (H10), DNS over UDP to the `/etc/resolv.conf` server and kernel
//! entropy from `getrandom`. TLS, HTTP and DNS messages are `iron-net`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_net::dns;
use iron_net::http::{Client, Platform};
use iron_net::tls::Transport;
use iron_net::x509::RootStore;
use iron_rt::sys;

#[cfg(target_arch = "x86_64")]
mod nr {
    pub const SOCKET: usize = 41;
    pub const CONNECT: usize = 42;
    pub const SENDTO: usize = 44;
    pub const RECVFROM: usize = 45;
    pub const GETRANDOM: usize = 318;
    pub const CLOCK_GETTIME: usize = 228;
}
#[cfg(target_arch = "x86")]
mod nr {
    pub const SOCKET: usize = 359;
    pub const CONNECT: usize = 362;
    pub const SENDTO: usize = 369;
    pub const RECVFROM: usize = 371;
    pub const GETRANDOM: usize = 355;
    pub const CLOCK_GETTIME: usize = 403; // clock_gettime64
}
#[cfg(target_arch = "aarch64")]
mod nr {
    pub const SOCKET: usize = 198;
    pub const CONNECT: usize = 203;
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

fn sockaddr(ip: [u8; 4], port: u16) -> [u8; 16] {
    let mut a = [0u8; 16];
    a[0..2].copy_from_slice(&2u16.to_le_bytes());
    a[2..4].copy_from_slice(&port.to_be_bytes());
    a[4..8].copy_from_slice(&ip);
    a
}

/// A connected kernel TCP socket.
pub struct Sock(usize);

impl Drop for Sock {
    fn drop(&mut self) {
        let _ = sys::close(self.0);
    }
}

impl Transport for Sock {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        sys::read(self.0, buf).map_err(|e| String::from(sys::strerror(e)))
    }
    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        sys::write_all(self.0, data).map_err(|e| String::from(sys::strerror(e)))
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

/// Resolves `host` to an IPv4 address with one UDP query (3 tries).
pub fn resolve(host: &str) -> Result<[u8; 4], String> {
    if let Some(ip) = dns::parse_ipv4(host) {
        return Ok(ip);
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
    let q = dns::query(id, host).ok_or_else(|| format!("nombre no válido: {host}"))?;
    let addr = sockaddr(server, 53);
    for _ in 0..3 {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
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
        let mut fds = [sys::PollFd {
            fd: guard.0 as i32,
            events: sys::POLLIN,
            revents: 0,
        }];
        if sys::ppoll(&mut fds, Some(2000)).unwrap_or(0) == 0 {
            continue;
        }
        let mut buf = [0u8; 1500];
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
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
        return match dns::parse_answer(&buf[..n], id) {
            Ok(ips) => Ok(ips[0]),
            Err(dns::DnsError::NotFound) => Err(format!("no se encuentra {host} (DNS)")),
            Err(e) => Err(format!("respuesta DNS no válida para {host}: {e:?}")),
        };
    }
    Err(format!(
        "el servidor DNS no responde ({}.{}.{}.{})",
        server[0], server[1], server[2], server[3]
    ))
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

pub struct IronNet;

impl Platform for IronNet {
    type Conn = Sock;

    fn connect(&mut self, host: &str, port: u16) -> Result<Sock, String> {
        let ip = resolve(host)?;
        // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
        // integers.
        let fd = check(unsafe { sys::syscall3(nr::SOCKET, 2, 1, 0) })
            .map_err(|e| format!("socket: {e}"))?;
        let sock = Sock(fd);
        let addr = sockaddr(ip, port);
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe { sys::syscall3(nr::CONNECT, sock.0, addr.as_ptr() as usize, 16) }).map_err(
            |e| {
                format!(
                    "no se puede conectar con {host} ({}.{}.{}.{}:{port}): {e}",
                    ip[0], ip[1], ip[2], ip[3]
                )
            },
        )?;
        Ok(sock)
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
    Client::new(IronNet, RootStore::from_pem(&pem))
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
