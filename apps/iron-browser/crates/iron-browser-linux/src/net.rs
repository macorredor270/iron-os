//! Linux networking for IRON Browser: TCP through `std::net`, randomness
//! from `/dev/urandom`, the system clock and the system root certificates.
//! Everything above TCP (TLS 1.3, HTTP, cookies) is `iron-net`.

use iron_net::dns;
use iron_net::http::{Client, Platform};
use iron_net::tls::Transport;
use iron_net::x509::RootStore;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const ROOTS_PATH: &str = "/etc/ssl/certs/ca-certificates.crt";

pub struct Tcp(TcpStream);

impl std::os::fd::AsRawFd for Tcp {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.0.as_raw_fd()
    }
}

impl Transport for Tcp {
    fn descriptor(&self) -> i32 {
        std::os::fd::AsRawFd::as_raw_fd(&self.0)
    }
    fn ready(&mut self) -> Result<bool, String> {
        self.0.set_nonblocking(true).map_err(|e| e.to_string())?;
        let peeked = self.0.peek(&mut [0]);
        self.0.set_nonblocking(false).map_err(|e| e.to_string())?;
        match peeked {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        self.0.read(buf).map_err(|e| e.to_string())
    }
    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.write_all(data).map_err(|e| e.to_string())
    }
}

pub struct LinuxNet;

impl Platform for LinuxNet {
    type Conn = Tcp;

    fn connect(&mut self, host: &str, port: u16) -> Result<Tcp, String> {
        let (v6, v4): (Vec<IpAddr>, Vec<IpAddr>) = (host.trim_matches(['[', ']']), port)
            .to_socket_addrs()
            .map_err(|e| format!("no se encuentra {host}: {e}"))?
            .map(|a| a.ip())
            .partition(IpAddr::is_ipv6);
        dns::first_connected(&dns::connect_order(&v6, &v4), |ip| {
            let s = TcpStream::connect_timeout(&(ip, port).into(), Duration::from_secs(5))
                .map_err(|e| e.to_string())?;
            let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
            let _ = s.set_nodelay(true);
            Ok(Tcp(s))
        })
        .map_err(|e| format!("no se puede conectar con {host}: {e}"))
    }

    fn random(&mut self, buf: &mut [u8]) {
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(buf))
            .expect("/dev/urandom");
    }

    fn now(&self) -> Option<i64> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs() as i64)
    }
}

pub fn client() -> Client<LinuxNet> {
    let pem = std::fs::read_to_string(ROOTS_PATH).unwrap_or_default();
    Client::new(LinuxNet, RootStore::from_pem(&pem))
}
