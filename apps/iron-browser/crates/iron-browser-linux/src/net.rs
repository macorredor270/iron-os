//! Linux networking for IRON Browser: TCP through `std::net`, randomness
//! from `/dev/urandom`, the system clock and the system root certificates.
//! Everything above TCP (TLS 1.3, HTTP, cookies) is `iron-net`.

use iron_net::dns;
use iron_net::http::{Client, Platform};
use iron_net::tls::Transport;
use iron_net::x509::RootStore;
use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const ROOTS_PATH: &str = "/etc/ssl/certs/ca-certificates.crt";

type Dialed = Result<TcpStream, String>;

pub struct Tcp {
    stream: Option<TcpStream>,
    /// Resolution and connect running on their own thread; the pipe turns
    /// readable when the result is in.
    dialing: Option<(Receiver<Dialed>, UnixStream)>,
}

impl Tcp {
    fn io(&mut self) -> Result<&mut TcpStream, String> {
        self.stream
            .as_mut()
            .ok_or_else(|| String::from("sin conectar"))
    }
}

/// What the offline page says: a socket's own timeout reads as "try again".
fn explain(e: std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            String::from("tiempo de espera agotado")
        }
        _ => e.to_string(),
    }
}

impl std::os::fd::AsRawFd for Tcp {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        match (&self.stream, &self.dialing) {
            (Some(s), _) => s.as_raw_fd(),
            (None, Some((_, wake))) => wake.as_raw_fd(),
            (None, None) => -1,
        }
    }
}

impl Transport for Tcp {
    fn descriptor(&self) -> i32 {
        std::os::fd::AsRawFd::as_raw_fd(self)
    }
    fn connected(&mut self) -> Result<bool, String> {
        let Some((result, _)) = &self.dialing else {
            return Ok(true);
        };
        match result.try_recv() {
            Ok(stream) => {
                self.stream = Some(stream?);
                self.dialing = None;
                Ok(true)
            }
            Err(TryRecvError::Empty) => Ok(false),
            Err(TryRecvError::Disconnected) => Err(String::from("la conexión se abandonó")),
        }
    }
    fn ready(&mut self) -> Result<bool, String> {
        let s = self.io()?;
        s.set_nonblocking(true).map_err(|e| e.to_string())?;
        let peeked = s.peek(&mut [0]);
        s.set_nonblocking(false).map_err(|e| e.to_string())?;
        match peeked {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        self.io()?.read(buf).map_err(explain)
    }
    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        self.io()?.write_all(data).map_err(explain)
    }
    fn write_some(&mut self, data: &[u8]) -> Result<usize, String> {
        let s = self.io()?;
        s.set_nonblocking(true).map_err(|e| e.to_string())?;
        let wrote = s.write(data);
        s.set_nonblocking(false).map_err(|e| e.to_string())?;
        match wrote {
            Ok(0) => Err(String::from("conexión cerrada al enviar")),
            Ok(n) => Ok(n),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(0),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Head start of one address over the next (RFC 8305).
const STAGGER: Duration = Duration::from_millis(250);

/// Resolves `host` and connects to every address, staggered; first one wins.
fn race(host: &str, port: u16) -> Dialed {
    let (v6, v4): (Vec<IpAddr>, Vec<IpAddr>) = (host.trim_matches(['[', ']']), port)
        .to_socket_addrs()
        .map_err(|e| format!("no se encuentra {host}: {e}"))?
        .map(|a| a.ip())
        .partition(IpAddr::is_ipv6);
    let mut addrs = dns::connect_order(&v6, &v4).into_iter();
    let (tx, rx) = mpsc::channel();
    let mut running = 0;
    let mut last = String::from("sin direcciones");
    loop {
        if let Some(ip) = addrs.next() {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let s = TcpStream::connect_timeout(&(ip, port).into(), Duration::from_secs(5));
                let _ = tx.send(s.map_err(|e| format!("{ip}: {e}")));
            });
            running += 1;
        } else if running == 0 {
            return Err(format!("no se puede conectar con {host}: {last}"));
        }
        let wait = if addrs.len() > 0 {
            STAGGER
        } else {
            Duration::from_secs(6)
        };
        match rx.recv_timeout(wait) {
            Ok(Ok(s)) => {
                let _ = s.set_read_timeout(Some(Duration::from_secs(30)));
                let _ = s.set_write_timeout(Some(Duration::from_secs(30)));
                let _ = s.set_nodelay(true);
                return Ok(s);
            }
            Ok(Err(e)) => {
                last = e;
                running -= 1;
            }
            Err(_) => {}
        }
    }
}

pub struct LinuxNet;

impl Platform for LinuxNet {
    type Conn = Tcp;

    fn connect(&mut self, host: &str, port: u16) -> Result<Tcp, String> {
        Ok(Tcp {
            stream: Some(race(host, port)?),
            dialing: None,
        })
    }

    fn connect_start(&mut self, host: &str, port: u16) -> Result<Tcp, String> {
        let (tx, rx) = mpsc::channel();
        let (wake, mut done) = UnixStream::pair().map_err(|e| e.to_string())?;
        let host = String::from(host);
        std::thread::spawn(move || {
            let _ = tx.send(race(&host, port));
            let _ = done.write_all(&[1]);
        });
        Ok(Tcp {
            stream: None,
            dialing: Some((rx, wake)),
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_server_times_out_with_words() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut tcp = Tcp {
            stream: Some(stream),
            dialing: None,
        };
        assert_eq!(tcp.read(&mut [0]).unwrap_err(), "tiempo de espera agotado");
    }

    #[test]
    fn connects_on_its_own_thread() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut tcp = LinuxNet.connect_start("127.0.0.1", port).unwrap();
        while !tcp.connected().unwrap() {
            std::thread::yield_now();
        }
        assert!(tcp.stream.is_some());
    }
}
