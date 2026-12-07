//! Linux networking for IRON Browser: TCP through `std::net`, randomness
//! from `/dev/urandom`, the system clock and the system root certificates.
//! Everything above TCP (TLS 1.3, HTTP, cookies) is `iron-net`.

use iron_net::http::{Client, Platform};
use iron_net::tls::Transport;
use iron_net::x509::RootStore;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const ROOTS_PATH: &str = "/etc/ssl/certs/ca-certificates.crt";

pub struct Tcp(TcpStream);

impl Transport for Tcp {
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
        let addrs: Vec<_> = (host, port)
            .to_socket_addrs()
            .map_err(|e| format!("no se encuentra {host}: {e}"))?
            .collect();
        let mut last = String::from("sin direcciones");
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
                Ok(s) => {
                    let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
                    let _ = s.set_nodelay(true);
                    return Ok(Tcp(s));
                }
                Err(e) => last = format!("{addr}: {e}"),
            }
        }
        Err(format!("no se puede conectar con {host}: {last}"))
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
