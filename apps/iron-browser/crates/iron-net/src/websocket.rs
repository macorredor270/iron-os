//! WebSocket client (RFC 6455) over any [`Transport`]. No extensions.
//! [`crate::http::Client::websocket`] performs the handshake; then use
//! `send_text` / `send_binary` / `recv` / `close`, passing the platform for
//! the masking keys. `recv` blocks, `try_recv` does not; both answer pings.

use crate::http::Platform;
use crate::tls::Transport;
use alloc::string::String;
use alloc::vec::Vec;

/// Largest message accepted, fragments included.
pub const MAX_MESSAGE: usize = 4 << 20;
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

const CONTINUATION: u8 = 0;
const TEXT: u8 = 1;
const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

#[derive(Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    /// The peer closed with this code (1005: none given).
    Close(u16),
}

pub struct WebSocket<C: Transport> {
    stream: C,
    /// Bytes received and not yet parsed.
    buf: Vec<u8>,
    /// Opcode and payload of a fragmented message in progress.
    partial: Option<(u8, Vec<u8>)>,
    closed: bool,
    /// Subprotocol the server chose.
    pub protocol: Option<String>,
}

/// SHA-1, for the handshake's accept value and what a page asks of `crypto.subtle`.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in m.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..20 => ((b & c) | (!b & d), 0x5a827999),
                20..40 => (b ^ c ^ d, 0x6ed9eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (s, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0u8; 20];
    for (o, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        o.copy_from_slice(&v.to_be_bytes());
    }
    out
}

pub(crate) fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            s.push(if i <= c.len() {
                T[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    s
}

/// The `Sec-WebSocket-Accept` a server must answer to `key`.
pub(crate) fn accept_key(key: &str) -> String {
    base64(&sha1(alloc::format!("{key}{GUID}").as_bytes()))
}

/// A masked final frame, as every client frame must be.
fn frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut f = Vec::with_capacity(payload.len() + 14);
    f.push(0x80 | opcode);
    match payload.len() {
        n if n < 126 => f.push(0x80 | n as u8),
        n if n <= 0xffff => {
            f.push(0x80 | 126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            f.push(0x80 | 127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

impl<C: Transport> WebSocket<C> {
    /// Wraps an upgraded connection; `buf` holds bytes read past the headers.
    pub(crate) fn new(stream: C, buf: Vec<u8>, protocol: Option<String>) -> Self {
        Self {
            stream,
            buf,
            partial: None,
            closed: false,
            protocol,
        }
    }

    fn write<P: Platform>(&mut self, p: &mut P, opcode: u8, data: &[u8]) -> Result<(), String> {
        if self.closed {
            return Err(String::from("WebSocket cerrado"));
        }
        let mut mask = [0u8; 4];
        p.random(&mut mask);
        let sent = self.stream.write_all(&frame(opcode, data, mask));
        // A frame cut halfway leaves the stream unusable.
        self.closed |= sent.is_err();
        sent
    }

    pub fn send_text<P: Platform>(&mut self, p: &mut P, text: &str) -> Result<(), String> {
        self.write(p, TEXT, text.as_bytes())
    }

    pub fn send_binary<P: Platform>(&mut self, p: &mut P, data: &[u8]) -> Result<(), String> {
        self.write(p, BINARY, data)
    }

    /// Sends a close frame; nothing can be sent afterwards.
    pub fn close<P: Platform>(&mut self, p: &mut P, code: u16) -> Result<(), String> {
        let result = self.write(p, CLOSE, &code.to_be_bytes());
        self.closed = true;
        result
    }

    /// The connection, e.g. to poll its descriptor.
    pub fn transport(&self) -> &C {
        &self.stream
    }

    fn fill(&mut self) -> Result<(), String> {
        let mut chunk = alloc::vec![0u8; 4096];
        let got = self.stream.read(&mut chunk)?;
        if got == 0 {
            return Err(String::from("WebSocket cortado sin cierre"));
        }
        self.buf.extend_from_slice(&chunk[..got]);
        Ok(())
    }

    /// The next complete message, waiting for it. Protocol errors close.
    pub fn recv<P: Platform>(&mut self, p: &mut P) -> Result<Message, String> {
        loop {
            if let Some(m) = self.parse(p)? {
                return Ok(m);
            }
            self.fill()?;
        }
    }

    /// Like `recv`, but `None` instead of waiting. Call until `None`, then
    /// poll the descriptor: nothing is left buffered at that point.
    pub fn try_recv<P: Platform>(&mut self, p: &mut P) -> Result<Option<Message>, String> {
        loop {
            if let Some(m) = self.parse(p)? {
                return Ok(Some(m));
            }
            if !self.stream.ready()? {
                return Ok(None);
            }
            self.fill()?;
        }
    }

    /// Handles buffered frames up to the next complete message.
    fn parse<P: Platform>(&mut self, p: &mut P) -> Result<Option<Message>, String> {
        loop {
            if self.buf.len() < 2 {
                return Ok(None);
            }
            let (first, second) = (self.buf[0], self.buf[1]);
            let (fin, opcode) = (first & 0x80 != 0, first & 0x0f);
            let (header, len) = match second & 0x7f {
                126 => {
                    if self.buf.len() < 4 {
                        return Ok(None);
                    }
                    (4, u16::from_be_bytes([self.buf[2], self.buf[3]]) as u64)
                }
                127 => {
                    if self.buf.len() < 10 {
                        return Ok(None);
                    }
                    let mut b = [0u8; 8];
                    b.copy_from_slice(&self.buf[2..10]);
                    (10, u64::from_be_bytes(b))
                }
                n => (2, n as u64),
            };
            // No extensions, so no reserved bits; servers never mask.
            if first & 0x70 != 0 || second & 0x80 != 0 || (opcode >= 8 && (!fin || len > 125)) {
                return self.fail(p, 1002);
            }
            let held = self.partial.as_ref().map_or(0, |(_, d)| d.len());
            if len > (MAX_MESSAGE - held) as u64 {
                return self.fail(p, 1009);
            }
            let end = header + len as usize;
            if self.buf.len() < end {
                return Ok(None);
            }
            let data: Vec<u8> = self.buf.drain(..end).skip(header).collect();
            let (kind, data) = match opcode {
                PING => {
                    if !self.closed {
                        self.write(p, PONG, &data)?;
                    }
                    continue;
                }
                PONG => continue,
                CLOSE => {
                    let code = match data[..] {
                        [a, b, ..] => u16::from_be_bytes([a, b]),
                        _ => 1005,
                    };
                    if !self.closed {
                        let _ = self.close(p, 1000);
                    }
                    return Ok(Some(Message::Close(code)));
                }
                TEXT | BINARY if self.partial.is_none() => (opcode, data),
                CONTINUATION => match self.partial.take() {
                    Some((kind, mut whole)) => {
                        whole.extend_from_slice(&data);
                        (kind, whole)
                    }
                    None => return self.fail(p, 1002),
                },
                _ => return self.fail(p, 1002),
            };
            if !fin {
                self.partial = Some((kind, data));
            } else if kind == BINARY {
                return Ok(Some(Message::Binary(data)));
            } else {
                match String::from_utf8(data) {
                    Ok(text) => return Ok(Some(Message::Text(text))),
                    Err(_) => return self.fail(p, 1007),
                }
            }
        }
    }

    fn fail<P: Platform>(&mut self, p: &mut P, code: u16) -> Result<Option<Message>, String> {
        if !self.closed {
            let _ = self.close(p, code);
        }
        Err(alloc::format!("error de protocolo WebSocket ({code})"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Vec<u8>, Vec<u8>);
    impl Transport for Fake {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            let n = self.0.len().min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0.drain(..n);
            Ok(n)
        }
        fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
            self.1.extend_from_slice(data);
            Ok(())
        }
    }
    struct Zero;
    impl Platform for Zero {
        type Conn = Fake;
        fn connect(&mut self, _: &str, _: u16) -> Result<Fake, String> {
            Err(String::new())
        }
        fn random(&mut self, buf: &mut [u8]) {
            buf.fill(0);
        }
        fn now(&self) -> Option<i64> {
            None
        }
    }

    #[test]
    fn rfc_accept_key() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn fragments_with_a_ping_between_and_masked_server_frames() {
        let input = alloc::vec![
            0x01, 1, b'h', 0x89, 0, 0x80, 1, b'i', 0x81, 0x80, 0, 0, 0, 0
        ];
        let mut ws = WebSocket::new(Fake(input, Vec::new()), Vec::new(), None);
        assert_eq!(ws.recv(&mut Zero), Ok(Message::Text(String::from("hi"))));
        assert_eq!(ws.stream.1, frame(PONG, b"", [0; 4]));
        assert!(ws.try_recv(&mut Zero).is_err()); // masked server frame
        let mut ws = WebSocket::new(Fake(Vec::new(), Vec::new()), alloc::vec![0x81], None);
        assert!(ws.try_recv(&mut Zero).is_err()); // transport ended
    }
}
