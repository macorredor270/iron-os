//! TLS 1.3 client (RFC 8446), written from scratch, with TLS 1.2 (`v12`) for
//! the servers that need it.
//!
//! Key exchange X25519, P-256 and P-384; cipher suites TLS_AES_128_GCM_SHA256,
//! TLS_AES_256_GCM_SHA384 and TLS_CHACHA20_POLY1305_SHA256; server
//! authentication with X.509 chains (RSA PKCS #1/PSS, ECDSA P-256/P-384)
//! against a root store. No 0-RTT and no client certificates.

use crate::aes::AesGcm;
use crate::chacha;
use crate::ec::Curve;
use crate::ecdh;
use crate::hmac::{self, Hmac};
use crate::rsa::{HashAlg, PublicKey};
use crate::sha2::{Sha256, Sha384};
use crate::x509::{self, CertError, Certificate, Key, RootStore};
use crate::x25519;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::future::{Future, poll_fn};
use core::pin::pin;
use core::task::{Context, Poll, Waker};

mod v12;

/// A byte stream (a TCP connection), supplied by the platform.
pub trait Transport {
    /// Reads at least one byte; `Ok(0)` is end of stream.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String>;
    fn write_all(&mut self, data: &[u8]) -> Result<(), String>;
    /// Whether `read` would return at once. Transports that cannot tell say
    /// yes, and then block.
    fn ready(&mut self) -> Result<bool, String> {
        Ok(true)
    }
    /// Writes what fits without blocking; 0 if nothing does now.
    fn write_some(&mut self, data: &[u8]) -> Result<usize, String> {
        self.write_all(data)?;
        Ok(data.len())
    }
    /// While connecting: poll `descriptor` for writability, not data.
    fn wants_write(&self) -> bool {
        false
    }
    /// Whether a connection begun with `Platform::connect_start` is up.
    fn connected(&mut self) -> Result<bool, String> {
        Ok(true)
    }
    /// The descriptor to poll, or -1.
    fn descriptor(&self) -> i32 {
        -1
    }
}

/// Waits for data: with `step` the future is pending until `io` has some,
/// otherwise the read that follows blocks under the socket's own timeout.
pub(crate) async fn readable<T: Transport>(io: &mut T, step: bool) -> Result<(), String> {
    poll_fn(|_| match if step { io.ready() } else { Ok(true) } {
        Ok(true) => Poll::Ready(Ok(())),
        Ok(false) => Poll::Pending,
        Err(e) => Poll::Ready(Err(e)),
    })
    .await
}

/// Writes `data`; with `step`, pending while the socket takes no more.
/// `wrote` is told about every partial write.
pub(crate) async fn send<T: Transport>(
    io: &mut T,
    data: &[u8],
    step: bool,
    mut wrote: impl FnMut(),
) -> Result<(), String> {
    if !step {
        return io.write_all(data);
    }
    let mut rest = data;
    poll_fn(|_| {
        while !rest.is_empty() {
            match io.write_some(rest) {
                Ok(0) => return Poll::Pending,
                Ok(n) => {
                    rest = &rest[n..];
                    wrote();
                }
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
        Poll::Ready(Ok(()))
    })
    .await
}

/// With `step`, hands control back once before long computations.
pub(crate) async fn yield_now(step: bool) {
    let mut yielded = !step;
    poll_fn(|cx| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await
}

/// Runs a future whose reads block, so it never stays pending.
pub(crate) fn run<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsError {
    Io(String),
    Protocol(&'static str),
    Alert(u8),
    Certificate(CertError),
    Unsupported(&'static str),
}

impl core::fmt::Display for TlsError {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            TlsError::Io(e) => write!(f, "error de conexión: {e}"),
            TlsError::Protocol(e) => write!(f, "TLS: {e}"),
            TlsError::Alert(code) => write!(
                f,
                "TLS: el servidor envió la alerta {code} ({})",
                alert_name(*code)
            ),
            TlsError::Certificate(e) => write!(f, "certificado no válido: {e}"),
            TlsError::Unsupported(e) => write!(f, "TLS no soportado: {e}"),
        }
    }
}

fn alert_name(code: u8) -> &'static str {
    match code {
        0 => "close_notify",
        10 => "unexpected_message",
        20 => "bad_record_mac",
        40 => "handshake_failure",
        42 => "bad_certificate",
        47 => "illegal_parameter",
        50 => "decode_error",
        51 => "decrypt_error",
        70 => "protocol_version",
        80 => "internal_error",
        109 => "missing_extension",
        110 => "unsupported_extension",
        112 => "unrecognized_name",
        120 => "no_application_protocol",
        _ => "otra",
    }
}

const CONTENT_CCS: u8 = 20;
const CONTENT_ALERT: u8 = 21;
const CONTENT_HANDSHAKE: u8 = 22;
const CONTENT_APPDATA: u8 = 23;

const HS_CLIENT_HELLO: u8 = 1;
const HS_SERVER_HELLO: u8 = 2;
const HS_NEW_SESSION_TICKET: u8 = 4;
const HS_ENCRYPTED_EXTENSIONS: u8 = 8;
const HS_CERTIFICATE: u8 = 11;
const HS_CERTIFICATE_REQUEST: u8 = 13;
const HS_CERTIFICATE_VERIFY: u8 = 15;
const HS_FINISHED: u8 = 20;
const HS_KEY_UPDATE: u8 = 24;

const HRR_RANDOM: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91,
    0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suite {
    Aes128Gcm,
    Aes256Gcm,
    ChaCha20Poly1305,
}

impl Suite {
    fn from_id(id: u16) -> Option<Self> {
        Some(match id {
            0x1301 => Suite::Aes128Gcm,
            0x1302 => Suite::Aes256Gcm,
            0x1303 => Suite::ChaCha20Poly1305,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Suite::Aes128Gcm => "TLS_AES_128_GCM_SHA256",
            Suite::Aes256Gcm => "TLS_AES_256_GCM_SHA384",
            Suite::ChaCha20Poly1305 => "TLS_CHACHA20_POLY1305_SHA256",
        }
    }
    fn hash(self) -> HashAlg {
        if self == Suite::Aes256Gcm {
            HashAlg::Sha384
        } else {
            HashAlg::Sha256
        }
    }
    fn key_len(self) -> usize {
        if self == Suite::Aes128Gcm { 16 } else { 32 }
    }
}

// --- Key schedule helpers dispatched on the suite hash ---------------------

fn hlen(h: HashAlg) -> usize {
    match h {
        HashAlg::Sha256 => 32,
        HashAlg::Sha384 => 48,
        HashAlg::Sha512 => 64,
    }
}

fn extract(h: HashAlg, salt: &[u8], ikm: &[u8]) -> Vec<u8> {
    match h {
        HashAlg::Sha384 => hmac::hkdf_extract::<Sha384>(salt, ikm),
        _ => hmac::hkdf_extract::<Sha256>(salt, ikm),
    }
}

/// A private scalar, erased on every way out of the handshake.
struct Secret([u8; 32]);

impl Drop for Secret {
    fn drop(&mut self) {
        // SAFETY: a valid, aligned, exclusive reference.
        unsafe { core::ptr::write_volatile(&mut self.0, [0; 32]) };
    }
}

fn expand_label(h: HashAlg, secret: &[u8], label: &str, ctx: &[u8], len: usize) -> Vec<u8> {
    match h {
        HashAlg::Sha384 => hmac::hkdf_expand_label::<Sha384>(secret, label, ctx, len),
        _ => hmac::hkdf_expand_label::<Sha256>(secret, label, ctx, len),
    }
}

fn mac(h: HashAlg, key: &[u8], data: &[u8]) -> Vec<u8> {
    match h {
        HashAlg::Sha384 => Hmac::<Sha384>::mac(key, data),
        _ => Hmac::<Sha256>::mac(key, data),
    }
}

fn derive_secret(h: HashAlg, secret: &[u8], label: &str, transcript: &[u8]) -> Vec<u8> {
    expand_label(h, secret, label, &h.digest(transcript), hlen(h))
}

enum Aead {
    Gcm(AesGcm),
    ChaCha([u8; 32]),
}

/// One direction of record protection.
struct Protection {
    aead: Aead,
    iv: [u8; 12],
    seq: u64,
    suite: Suite,
    secret: Vec<u8>,
    v12: bool,
}

impl Protection {
    fn new(suite: Suite, secret: &[u8]) -> Self {
        let h = suite.hash();
        let key = expand_label(h, secret, "key", &[], suite.key_len());
        let iv: [u8; 12] = expand_label(h, secret, "iv", &[], 12).try_into().unwrap();
        let aead = match suite {
            Suite::ChaCha20Poly1305 => Aead::ChaCha(key.try_into().unwrap()),
            _ => Aead::Gcm(AesGcm::new(&key)),
        };
        Self {
            aead,
            iv,
            seq: 0,
            suite,
            secret: secret.to_vec(),
            v12: false,
        }
    }

    fn next_nonce(&mut self) -> [u8; 12] {
        let mut nonce = self.iv;
        for (n, s) in nonce[4..].iter_mut().zip(self.seq.to_be_bytes()) {
            *n ^= s;
        }
        self.seq += 1;
        nonce
    }

    fn seal(&mut self, content_type: u8, data: &[u8]) -> Vec<u8> {
        if self.v12 {
            return self.v12_seal(content_type, data);
        }
        let mut inner = data.to_vec();
        inner.push(content_type);
        let len = (inner.len() + 16) as u16;
        let header = [CONTENT_APPDATA, 3, 3, (len >> 8) as u8, len as u8];
        let nonce = self.next_nonce();
        let body = match &self.aead {
            Aead::Gcm(g) => g.seal(&nonce, &header, &inner),
            Aead::ChaCha(k) => chacha::seal(k, &nonce, &header, &inner),
        };
        let mut rec = header.to_vec();
        rec.extend_from_slice(&body);
        rec
    }

    fn open(&mut self, header: &[u8], body: &[u8]) -> Result<(u8, Vec<u8>), TlsError> {
        if self.v12 {
            return Ok((header[0], self.v12_open(header[0], body)?));
        }
        if header[0] != CONTENT_APPDATA {
            return Err(TlsError::Protocol("registro sin cifrar tras el handshake"));
        }
        let nonce = self.next_nonce();
        let plain = match &self.aead {
            Aead::Gcm(g) => g.open(&nonce, header, body),
            Aead::ChaCha(k) => chacha::open(k, &nonce, header, body),
        }
        .ok_or(TlsError::Protocol(
            "registro cifrado no auténtico (bad_record_mac)",
        ))?;
        let end = plain
            .iter()
            .rposition(|&b| b != 0)
            .ok_or(TlsError::Protocol("registro sin tipo"))?;
        Ok((plain[end], plain[..end].to_vec()))
    }

    fn update(&mut self) {
        let h = self.suite.hash();
        let next = expand_label(h, &self.secret, "traffic upd", &[], hlen(h));
        *self = Protection::new(self.suite, &next);
    }
}

/// Settings for one connection.
pub struct Config<'a> {
    pub roots: &'a RootStore,
    /// Seconds since 1970 for certificate dates; `None` skips that check.
    pub now: Option<i64>,
}

/// What the handshake established, for display.
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub suite: Suite,
    /// TLS 1.2 instead of 1.3.
    pub v12: bool,
    pub alpn: Option<String>,
    pub subject: Option<String>,
    pub issuer_chain: Vec<String>,
}

/// Longest a ticket is kept, whatever the server allows.
const TICKET_MAX_SECONDS: i64 = 7200;
const EXT_PRE_SHARED_KEY: usize = 41;
const EXT_COOKIE: u16 = 44;

/// A resumption ticket (RFC 8446 §4.6.1). Memory only, and used once: it is
/// moved into the handshake that offers it.
pub struct Ticket {
    host: String,
    identity: Vec<u8>,
    psk: Vec<u8>,
    suite: Suite,
    age_add: u32,
    received: i64,
    lifetime: i64,
    /// Earliest expiry in the certificate chain validated originally.
    not_after: i64,
    subject: Option<String>,
    issuer_chain: Vec<String>,
}

impl Ticket {
    pub fn usable(&self, host: &str, now: i64) -> bool {
        self.host == host
            && now >= self.received
            && now - self.received < self.lifetime
            && now <= self.not_after
    }
}

pub struct TlsStream<T: Transport> {
    /// Reads wait as futures instead of blocking.
    pub(crate) step: bool,
    io: T,
    raw: Vec<u8>,
    read_prot: Option<Protection>,
    write_prot: Option<Protection>,
    /// TLS 1.2: protects what follows the server's ChangeCipherSpec.
    next_read: Option<Protection>,
    plain: Vec<u8>,
    plain_pos: usize,
    hs_buf: Vec<u8>,
    closed: bool,
    pub info: SessionInfo,
    host: String,
    /// Wall clock at the handshake; tickets are only kept if there is one.
    now: Option<i64>,
    not_after: i64,
    resumption_secret: Vec<u8>,
    tickets: Vec<Ticket>,
    /// The server accepted the ticket offered.
    pub resumed: bool,
}

fn put_u16(v: &mut Vec<u8>, x: usize) {
    v.extend_from_slice(&(x as u16).to_be_bytes());
}

fn put_u24(v: &mut Vec<u8>, x: usize) {
    v.extend_from_slice(&[(x >> 16) as u8, (x >> 8) as u8, x as u8]);
}

fn ext(out: &mut Vec<u8>, kind: u16, body: &[u8]) {
    put_u16(out, kind as usize);
    put_u16(out, body.len());
    out.extend_from_slice(body);
}

/// Bytes of cipher suites offered.
const SUITES_LEN: usize = 6 + v12::SUITES.len();

/// Builds the ClientHello handshake message.
/// `cookie` is the body of the extension a HelloRetryRequest asked to echo.
fn client_hello(
    host: &str,
    random: &[u8; 32],
    session_id: &[u8; 32],
    (group, public): (u16, &[u8]),
    cookie: Option<&[u8]>,
) -> Vec<u8> {
    let mut body = vec![3, 3];
    body.extend_from_slice(random);
    body.push(32);
    body.extend_from_slice(session_id);
    body.extend_from_slice(&[0, SUITES_LEN as u8, 0x13, 0x01, 0x13, 0x03, 0x13, 0x02]);
    body.extend_from_slice(&v12::SUITES);
    body.extend_from_slice(&[1, 0]);
    let mut exts = Vec::new();
    if host
        .trim_matches(['[', ']'])
        .parse::<core::net::IpAddr>()
        .is_err()
    {
        let mut sni = Vec::new();
        put_u16(&mut sni, host.len() + 3);
        sni.push(0);
        put_u16(&mut sni, host.len());
        sni.extend_from_slice(host.as_bytes());
        ext(&mut exts, 0, &sni);
    }
    // x25519, secp256r1, secp384r1; a share for the first only.
    ext(&mut exts, 10, &[0, 6, 0x00, 0x1d, 0x00, 0x17, 0x00, 0x18]);
    let sigs: [u16; 8] = [
        0x0403, 0x0503, 0x0804, 0x0805, 0x0806, 0x0401, 0x0501, 0x0601,
    ];
    let mut s = Vec::new();
    put_u16(&mut s, sigs.len() * 2);
    for v in sigs {
        put_u16(&mut s, v as usize);
    }
    ext(&mut exts, 13, &s);
    ext(&mut exts, 16, b"\x00\x09\x08http/1.1");
    ext(&mut exts, 43, &[4, 3, 4, 3, 3]);
    // For TLS 1.2: uncompressed points, extended master secret and no
    // renegotiation.
    ext(&mut exts, 11, &[1, 0]);
    ext(&mut exts, 23, &[]);
    ext(&mut exts, 0xff01, &[0]);
    let mut ks = Vec::new();
    put_u16(&mut ks, public.len() + 4);
    put_u16(&mut ks, group as usize);
    put_u16(&mut ks, public.len());
    ks.extend_from_slice(public);
    ext(&mut exts, 51, &ks);
    ext(&mut exts, 45, &[1, 1]);
    if let Some(cookie) = cookie {
        ext(&mut exts, EXT_COOKIE, cookie);
    }
    put_u16(&mut body, exts.len());
    body.extend_from_slice(&exts);
    let mut msg = vec![HS_CLIENT_HELLO];
    put_u24(&mut msg, body.len());
    msg.extend_from_slice(&body);
    msg
}

/// Appends `pre_shared_key`, which must be last, with its binder.
/// `before` is the transcript preceding this hello (after a retry request).
fn offer_psk(hello: &mut Vec<u8>, t: &Ticket, now: i64, before: &[u8]) {
    let h = t.suite.hash();
    let age = ((now - t.received).max(0) as u32)
        .wrapping_mul(1000)
        .wrapping_add(t.age_add);
    let mut body = Vec::new();
    put_u16(&mut body, t.identity.len() + 6);
    put_u16(&mut body, t.identity.len());
    body.extend_from_slice(&t.identity);
    body.extend_from_slice(&age.to_be_bytes());
    put_u16(&mut body, hlen(h) + 1);
    body.push(hlen(h) as u8);
    body.resize(body.len() + hlen(h), 0);
    // Extensions length sits after the fixed fields (see `client_hello`).
    let at = 4 + 2 + 32 + 33 + 2 + SUITES_LEN + 2;
    let exts = u16::from_be_bytes([hello[at], hello[at + 1]]) as usize + body.len() + 4;
    hello[at..at + 2].copy_from_slice(&(exts as u16).to_be_bytes());
    ext(hello, EXT_PRE_SHARED_KEY as u16, &body);
    let len = (hello.len() - 4) as u32;
    hello[1..4].copy_from_slice(&len.to_be_bytes()[1..]);
    // The binder covers the hello up to the binder list.
    let cut = hello.len() - hlen(h) - 3;
    let early = extract(h, &[], &t.psk);
    let key = derive_secret(h, &early, "res binder", &[]);
    let finished = expand_label(h, &key, "finished", &[], hlen(h));
    let covered = [before, &hello[..cut]].concat();
    let binder = mac(h, &finished, &h.digest(&covered));
    let start = hello.len() - binder.len();
    hello[start..].copy_from_slice(&binder);
}

/// The synthetic message that replaces the first ClientHello in the
/// transcript after a retry request (RFC 8446 §4.4.1).
fn message_hash(h: HashAlg, hello: &[u8]) -> Vec<u8> {
    let mut m = vec![254, 0, 0, hlen(h) as u8];
    m.extend_from_slice(&h.digest(hello));
    m
}

/// Suite, requested group and cookie extension.
type Retry = (u16, Option<u16>, Option<Vec<u8>>);

/// A HelloRetryRequest may only name an offered group whose share was not
/// sent (not x25519), and must change something.
fn parse_hrr(msg: &[u8]) -> Result<Retry, TlsError> {
    let mut c = Cursor { d: &msg[4..] };
    let version = c.u16()?;
    c.take(32)?;
    c.vec8()?;
    let suite = c.u16()? as u16;
    c.u8()?;
    let mut exts = Cursor { d: c.vec16()? };
    let (mut tls13, mut group, mut cookie) = (false, None, None);
    while !exts.d.is_empty() {
        let kind = exts.u16()?;
        let body = exts.vec16()?;
        match kind {
            43 => tls13 = body == [3, 4],
            44 if body.len() > 2 && cookie.is_none() => cookie = Some(body.to_vec()),
            51 => {
                group = Some(match body {
                    [0, id @ (0x17 | 0x18)] => *id as u16,
                    [0, 0x1d] => return Err(TlsError::Protocol("grupo ya enviado")),
                    _ => return Err(TlsError::Protocol("grupo no ofrecido")),
                });
            }
            _ => return Err(TlsError::Protocol("HelloRetryRequest no válido")),
        }
    }
    if !tls13 || version != 0x0303 || (group.is_none() && cookie.is_none()) {
        return Err(TlsError::Protocol("HelloRetryRequest no válido"));
    }
    Ok((suite, group, cookie))
}

/// Whether a ServerHello's extensions, which 1.2 may leave out altogether,
/// carry `supported_versions`.
fn chose_tls13(exts: &[u8]) -> Result<bool, TlsError> {
    if exts.is_empty() {
        return Ok(false);
    }
    let mut exts = Cursor {
        d: Cursor { d: exts }.vec16()?,
    };
    while !exts.d.is_empty() {
        let kind = exts.u16()?;
        exts.vec16()?;
        if kind == 43 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Bounds-checked reader over handshake bytes.
struct Cursor<'a> {
    d: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], TlsError> {
        if self.d.len() < n {
            return Err(TlsError::Protocol("mensaje truncado"));
        }
        let (a, b) = self.d.split_at(n);
        self.d = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, TlsError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<usize, TlsError> {
        let b = self.take(2)?;
        Ok(((b[0] as usize) << 8) | b[1] as usize)
    }
    fn u24(&mut self) -> Result<usize, TlsError> {
        let b = self.take(3)?;
        Ok(((b[0] as usize) << 16) | ((b[1] as usize) << 8) | b[2] as usize)
    }
    fn vec8(&mut self) -> Result<&'a [u8], TlsError> {
        let n = self.u8()? as usize;
        self.take(n)
    }
    fn vec16(&mut self) -> Result<&'a [u8], TlsError> {
        let n = self.u16()?;
        self.take(n)
    }
    fn vec24(&mut self) -> Result<&'a [u8], TlsError> {
        let n = self.u24()?;
        self.take(n)
    }
}

impl<T: Transport> TlsStream<T> {
    fn new(io: T) -> Self {
        Self {
            step: false,
            io,
            raw: Vec::new(),
            read_prot: None,
            write_prot: None,
            next_read: None,
            plain: Vec::new(),
            plain_pos: 0,
            hs_buf: Vec::new(),
            closed: false,
            info: SessionInfo {
                suite: Suite::Aes128Gcm,
                v12: false,
                alpn: None,
                subject: None,
                issuer_chain: Vec::new(),
            },
            host: String::new(),
            now: None,
            not_after: i64::MAX,
            resumption_secret: Vec::new(),
            tickets: Vec::new(),
            resumed: false,
        }
    }

    /// Tickets received since the last call.
    pub fn take_tickets(&mut self) -> Vec<Ticket> {
        core::mem::take(&mut self.tickets)
    }

    fn new_ticket(&mut self, body: &[u8]) -> Result<(), TlsError> {
        let mut c = Cursor { d: body };
        let word = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        let lifetime = word(c.take(4)?) as i64;
        let age_add = word(c.take(4)?);
        let nonce = c.vec8()?;
        let identity = c.vec16()?;
        let Some(now) = self.now else {
            return Ok(());
        };
        if lifetime == 0 || identity.is_empty() || identity.len() > 4096 {
            return Ok(());
        }
        let h = self.info.suite.hash();
        if self.tickets.len() >= 2 {
            self.tickets.remove(0);
        }
        self.tickets.push(Ticket {
            host: self.host.clone(),
            identity: identity.to_vec(),
            psk: expand_label(h, &self.resumption_secret, "resumption", nonce, hlen(h)),
            suite: self.info.suite,
            age_add,
            received: now,
            lifetime: lifetime.min(TICKET_MAX_SECONDS),
            not_after: self.not_after,
            subject: self.info.subject.clone(),
            issuer_chain: self.info.issuer_chain.clone(),
        });
        Ok(())
    }

    /// Handshake over `io` for `host`, resuming with `ticket` (PSK with
    /// ECDHE, no early data) if the server accepts it, in full otherwise.
    /// `random` supplies 64 fresh random bytes and 32 for the key.
    pub fn connect(
        io: T,
        host: &str,
        config: &Config<'_>,
        random: &[u8; 96],
        ticket: Option<Ticket>,
    ) -> Result<Self, TlsError> {
        run(Self::connect_async(io, host, config, random, ticket, false))
    }

    /// The handshake as resumable steps (see `readable`).
    pub(crate) async fn connect_async(
        io: T,
        host: &str,
        config: &Config<'_>,
        random: &[u8; 96],
        ticket: Option<Ticket>,
        step: bool,
    ) -> Result<Self, TlsError> {
        let mut s = Self::new(io);
        s.step = step;
        s.host = String::from(host);
        s.now = config.now;
        let mut ticket = ticket.filter(|t| config.now.is_some_and(|n| t.usable(host, n)));
        let client_random: [u8; 32] = random[..32].try_into().unwrap();
        let session_id: [u8; 32] = random[32..64].try_into().unwrap();
        let secret = Secret(random[64..96].try_into().unwrap());
        let public = x25519::public_key(&secret.0);
        let mut share = (0x001d, public.to_vec());
        // Set if a retry asks for a NIST curve.
        let mut nist: Option<(Curve, Vec<u8>)> = None;
        let mut hello = client_hello(host, &client_random, &session_id, (share.0, &share.1), None);
        if let Some(t) = &ticket {
            offer_psk(&mut hello, t, config.now.unwrap_or(t.received), &[]);
        }
        let mut transcript = hello.clone();
        let mut rec = vec![CONTENT_HANDSHAKE, 3, 1];
        put_u16(&mut rec, hello.len());
        rec.extend_from_slice(&hello);
        send(&mut s.io, &rec, step, || {})
            .await
            .map_err(TlsError::Io)?;

        // ServerHello, possibly after one HelloRetryRequest.
        let mut sh = s.next_handshake().await?;
        let mut retry_suite = None;
        if sh[0] == HS_SERVER_HELLO && sh.get(6..38) == Some(&HRR_RANDOM[..]) {
            let (id, group, cookie) = parse_hrr(&sh)?;
            let h = Suite::from_id(id)
                .ok_or(TlsError::Protocol("suite no ofrecida"))?
                .hash();
            retry_suite = Some(id);
            transcript = message_hash(h, &hello);
            transcript.extend_from_slice(&sh);
            if let Some(group) = group {
                let curve = if group == 0x17 {
                    Curve::P256
                } else {
                    Curve::P384
                };
                // Its own scalar, derived from the handshake's secret bytes.
                let scalar =
                    expand_label(HashAlg::Sha256, &secret.0, "nist share", &[], curve.size());
                yield_now(step).await;
                let public = ecdh::public_key(curve, &scalar)
                    .ok_or(TlsError::Protocol("escalar ECDHE fuera de rango"))?;
                share = (group, public);
                nist = Some((curve, scalar));
            }
            let mut second = client_hello(
                host,
                &client_random,
                &session_id,
                (share.0, &share.1),
                cookie.as_deref(),
            );
            ticket = ticket.filter(|t| hlen(t.suite.hash()) == hlen(h));
            if let Some(t) = &ticket {
                offer_psk(
                    &mut second,
                    t,
                    config.now.unwrap_or(t.received),
                    &transcript,
                );
            }
            let mut rec = vec![CONTENT_HANDSHAKE, 3, 3];
            put_u16(&mut rec, second.len());
            rec.extend_from_slice(&second);
            send(&mut s.io, &rec, step, || {})
                .await
                .map_err(TlsError::Io)?;
            transcript.extend_from_slice(&second);
            sh = s.next_handshake().await?;
        }
        if sh[0] != HS_SERVER_HELLO {
            return Err(TlsError::Protocol("se esperaba ServerHello"));
        }
        let mut c = Cursor { d: &sh[4..] };
        let version = c.u16()?;
        let random = c.take(32)?;
        if random == HRR_RANDOM {
            return Err(TlsError::Protocol("segundo HelloRetryRequest"));
        }
        c.vec8()?;
        let suite = Suite::from_id(c.u16()? as u16);
        c.u8()?;
        if version == 0x0303 && retry_suite.is_none() && !chose_tls13(c.d)? {
            transcript.extend_from_slice(&sh);
            s.finish_v12(config, &client_random, &secret, &sh, transcript)
                .await?;
            return Ok(s);
        }
        let suite = suite.ok_or(TlsError::Protocol("suite no ofrecida"))?;
        if retry_suite.is_some_and(|id| Suite::from_id(id) != Some(suite)) {
            return Err(TlsError::Protocol("suite cambiada tras el reintento"));
        }
        let mut exts = Cursor { d: c.vec16()? };
        let (mut tls13, mut server_key, mut resumed) = (false, None, false);
        while !exts.d.is_empty() {
            let kind = exts.u16()?;
            let mut body = Cursor { d: exts.vec16()? };
            match kind {
                43 => tls13 = body.u16()? == 0x0304,
                EXT_PRE_SHARED_KEY => {
                    if ticket.is_none() || body.u16()? != 0 {
                        return Err(TlsError::Protocol("PSK no ofrecida"));
                    }
                    resumed = true;
                }
                51 => {
                    if body.u16()? != share.0 as usize {
                        return Err(TlsError::Protocol("grupo de claves inesperado"));
                    }
                    server_key = Some(body.vec16()?.to_vec());
                }
                _ => {}
            }
        }
        if !tls13 || version != 0x0303 {
            return Err(TlsError::Unsupported("el servidor no habla TLS 1.2 ni 1.3"));
        }
        let server_key = server_key.ok_or(TlsError::Protocol("falta key_share"))?;
        // Key exchange and signatures are long: let the caller run first.
        yield_now(step).await;
        let shared = match nist.take() {
            Some((curve, mut scalar)) => {
                let shared = ecdh::shared(curve, &scalar, &server_key);
                scalar.fill(0);
                core::hint::black_box(&scalar);
                shared.ok_or(TlsError::Protocol("clave ECDHE inválida"))?
            }
            None => {
                let key: [u8; 32] = server_key
                    .try_into()
                    .map_err(|_| TlsError::Protocol("clave X25519 inválida"))?;
                let shared = x25519::x25519(&secret.0, &key);
                if shared.iter().all(|&b| b == 0) {
                    return Err(TlsError::Protocol("clave X25519 inválida"));
                }
                shared.to_vec()
            }
        };
        transcript.extend_from_slice(&sh);
        s.info.suite = suite;

        let h = suite.hash();
        let zeros = vec![0u8; hlen(h)];
        let psk = match &ticket {
            Some(t) if resumed => {
                if t.suite.hash() != h {
                    return Err(TlsError::Protocol("suite incompatible con la PSK"));
                }
                s.info.subject = t.subject.clone();
                s.info.issuer_chain = t.issuer_chain.clone();
                s.not_after = t.not_after;
                s.resumed = true;
                t.psk.clone()
            }
            _ => zeros.clone(),
        };
        let early = extract(h, &[], &psk);
        let derived = derive_secret(h, &early, "derived", &[]);
        let hs_secret = extract(h, &derived, &shared);
        let c_hs = derive_secret(h, &hs_secret, "c hs traffic", &transcript);
        let s_hs = derive_secret(h, &hs_secret, "s hs traffic", &transcript);
        s.read_prot = Some(Protection::new(suite, &s_hs));

        // Encrypted handshake: EncryptedExtensions, Certificate,
        // CertificateVerify, Finished.
        let mut certs: Vec<Certificate> = Vec::new();
        loop {
            let msg = s.next_handshake().await?;
            match msg[0] {
                HS_ENCRYPTED_EXTENSIONS => {
                    let mut c = Cursor { d: &msg[4..] };
                    let mut exts = Cursor { d: c.vec16()? };
                    while !exts.d.is_empty() {
                        let kind = exts.u16()?;
                        let mut body = Cursor { d: exts.vec16()? };
                        if kind == 16 {
                            let mut list = Cursor { d: body.vec16()? };
                            s.info.alpn = core::str::from_utf8(list.vec8()?).ok().map(String::from);
                        }
                    }
                }
                HS_CERTIFICATE_REQUEST => {
                    return Err(TlsError::Unsupported(
                        "el servidor pide certificado de cliente",
                    ));
                }
                HS_CERTIFICATE | HS_CERTIFICATE_VERIFY if resumed => {
                    return Err(TlsError::Protocol("certificado en una sesión reanudada"));
                }
                HS_CERTIFICATE => {
                    let mut c = Cursor { d: &msg[4..] };
                    c.vec8()?;
                    let mut list = Cursor { d: c.vec24()? };
                    while !list.d.is_empty() {
                        let der = list.vec24()?;
                        list.vec16()?;
                        certs.push(Certificate::parse(der).map_err(TlsError::Certificate)?);
                    }
                    s.accept_chain(&certs, config).await?;
                }
                HS_CERTIFICATE_VERIFY => {
                    let leaf = certs
                        .first()
                        .ok_or(TlsError::Protocol("CertificateVerify sin certificado"))?;
                    let mut c = Cursor { d: &msg[4..] };
                    let scheme = c.u16()?;
                    let sig = c.vec16()?;
                    let mut signed = vec![0x20u8; 64];
                    signed.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
                    signed.extend_from_slice(&h.digest(&transcript));
                    yield_now(step).await;
                    if !verify_cert_verify(leaf.key.as_ref(), scheme as u16, &signed, sig) {
                        return Err(TlsError::Certificate(CertError::BadSignature));
                    }
                }
                HS_FINISHED => {
                    if certs.is_empty() && !resumed {
                        return Err(TlsError::Protocol(
                            "Finished sin autenticación del servidor",
                        ));
                    }
                    let fk = expand_label(h, &s_hs, "finished", &[], hlen(h));
                    let expected = mac(h, &fk, &h.digest(&transcript));
                    if !crate::ct_eq(&expected, &msg[4..]) {
                        return Err(TlsError::Protocol("Finished del servidor incorrecto"));
                    }
                    transcript.extend_from_slice(&msg);
                    break;
                }
                _ => return Err(TlsError::Protocol("mensaje de handshake inesperado")),
            }
            transcript.extend_from_slice(&msg);
        }

        let derived2 = derive_secret(h, &hs_secret, "derived", &[]);
        let master = extract(h, &derived2, &zeros);
        let c_ap = derive_secret(h, &master, "c ap traffic", &transcript);
        let s_ap = derive_secret(h, &master, "s ap traffic", &transcript);

        // Client Finished (after a compatibility ChangeCipherSpec).
        let fk = expand_label(h, &c_hs, "finished", &[], hlen(h));
        let verify = mac(h, &fk, &h.digest(&transcript));
        let mut fin = vec![HS_FINISHED];
        put_u24(&mut fin, verify.len());
        fin.extend_from_slice(&verify);
        transcript.extend_from_slice(&fin);
        s.resumption_secret = derive_secret(h, &master, "res master", &transcript);
        let mut out = vec![CONTENT_CCS, 3, 3, 0, 1, 1];
        let mut hs_write = Protection::new(suite, &c_hs);
        out.extend_from_slice(&hs_write.seal(CONTENT_HANDSHAKE, &fin));
        send(&mut s.io, &out, step, || {})
            .await
            .map_err(TlsError::Io)?;
        s.read_prot = Some(Protection::new(suite, &s_ap));
        s.write_prot = Some(Protection::new(suite, &c_ap));
        Ok(s)
    }

    /// Verifies the server's chain and notes who it is.
    async fn accept_chain(
        &mut self,
        certs: &[Certificate],
        config: &Config<'_>,
    ) -> Result<(), TlsError> {
        if !config.roots.accept_any {
            x509::verify_chain_steps(certs, &self.host, config.roots, config.now, self.step)
                .await
                .map_err(TlsError::Certificate)?;
        }
        self.not_after = certs.iter().map(|c| c.not_after).min().unwrap_or(0);
        self.info.subject = certs[0]
            .common_name
            .clone()
            .or_else(|| certs[0].dns_names.first().cloned());
        self.info.issuer_chain = certs[1..]
            .iter()
            .filter_map(|c| c.common_name.clone())
            .collect();
        Ok(())
    }

    /// Reads one record: (content type, plaintext).
    async fn read_record(&mut self) -> Result<(u8, Vec<u8>), TlsError> {
        loop {
            if self.raw.len() >= 5 {
                let len = ((self.raw[3] as usize) << 8) | self.raw[4] as usize;
                if len > 16384 + 256 {
                    return Err(TlsError::Protocol("registro demasiado grande"));
                }
                if self.raw.len() >= 5 + len {
                    let rec: Vec<u8> = self.raw.drain(..5 + len).collect();
                    let (header, body) = rec.split_at(5);
                    let kind = header[0];
                    if kind == CONTENT_CCS {
                        if let Some(next) = self.next_read.take() {
                            // No message may straddle the change of keys.
                            if !self.hs_buf.is_empty() {
                                return Err(TlsError::Protocol("ChangeCipherSpec inesperado"));
                            }
                            self.read_prot = Some(next);
                        }
                        continue;
                    }
                    return match &mut self.read_prot {
                        Some(p) => p.open(header, body),
                        None => Ok((kind, body.to_vec())),
                    };
                }
            }
            let mut buf = alloc::vec![0u8; 8192];
            readable(&mut self.io, self.step)
                .await
                .map_err(TlsError::Io)?;
            let n = self.io.read(&mut buf).map_err(TlsError::Io)?;
            if n == 0 {
                return Err(TlsError::Io("el servidor cerró la conexión".to_string()));
            }
            self.raw.extend_from_slice(&buf[..n]);
        }
    }

    /// Next complete handshake message (type, u24 length, body).
    async fn next_handshake(&mut self) -> Result<Vec<u8>, TlsError> {
        loop {
            if self.hs_buf.len() >= 4 {
                let len = ((self.hs_buf[1] as usize) << 16)
                    | ((self.hs_buf[2] as usize) << 8)
                    | self.hs_buf[3] as usize;
                if len > 1 << 17 {
                    return Err(TlsError::Protocol("mensaje de handshake demasiado grande"));
                }
                if self.hs_buf.len() >= 4 + len {
                    return Ok(self.hs_buf.drain(..4 + len).collect());
                }
            }
            let (kind, data) = self.read_record().await?;
            match kind {
                CONTENT_HANDSHAKE => self.hs_buf.extend_from_slice(&data),
                CONTENT_ALERT => return Err(TlsError::Alert(data.get(1).copied().unwrap_or(0))),
                _ => {
                    return Err(TlsError::Protocol(
                        "registro inesperado durante el handshake",
                    ));
                }
            }
        }
    }

    /// The underlying connection, e.g. to poll its descriptor.
    pub fn transport(&self) -> &T {
        &self.io
    }

    /// Whether a whole record is already buffered.
    fn record_buffered(&self) -> bool {
        self.raw.len() >= 5
            && self.raw.len() >= 5 + (((self.raw[3] as usize) << 8) | self.raw[4] as usize)
    }

    /// Whether `read` would return at once: takes what the socket has and
    /// processes whole records until there is application data.
    pub fn ready(&mut self) -> Result<bool, TlsError> {
        self.step = false; // only whole records are processed below
        loop {
            if self.closed || self.plain_pos < self.plain.len() {
                return Ok(true);
            }
            if self.record_buffered() {
                run(self.process_record())?;
                continue;
            }
            if !self.io.ready().map_err(TlsError::Io)? {
                return Ok(false);
            }
            let mut buf = alloc::vec![0u8; 8192];
            let n = self.io.read(&mut buf).map_err(TlsError::Io)?;
            if n == 0 {
                return Err(TlsError::Io("el servidor cerró la conexión".to_string()));
            }
            self.raw.extend_from_slice(&buf[..n]);
        }
    }

    /// Reads decrypted application data; `Ok(0)` only at close_notify. A bare
    /// TCP close is an error: it may be an attacker truncating the data.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, TlsError> {
        self.step = false;
        run(self.read_async(buf))
    }

    pub(crate) async fn read_async(&mut self, buf: &mut [u8]) -> Result<usize, TlsError> {
        while self.plain_pos >= self.plain.len() {
            if self.closed {
                return Ok(0);
            }
            self.process_record().await?;
        }
        let n = buf.len().min(self.plain.len() - self.plain_pos);
        buf[..n].copy_from_slice(&self.plain[self.plain_pos..self.plain_pos + n]);
        self.plain_pos += n;
        Ok(n)
    }

    /// Reads and handles one record after the handshake.
    async fn process_record(&mut self) -> Result<(), TlsError> {
        let (kind, data) = self.read_record().await?;
        match kind {
            CONTENT_APPDATA => {
                self.plain = data;
                self.plain_pos = 0;
            }
            CONTENT_ALERT => {
                self.closed = true;
                if data.get(1) == Some(&0) {
                    return Ok(());
                }
                return Err(TlsError::Alert(data.get(1).copied().unwrap_or(0)));
            }
            CONTENT_HANDSHAKE => {
                self.hs_buf.extend_from_slice(&data);
                while self.hs_buf.len() >= 4 {
                    let len = ((self.hs_buf[1] as usize) << 16)
                        | ((self.hs_buf[2] as usize) << 8)
                        | self.hs_buf[3] as usize;
                    if len > 1 << 17 {
                        return Err(TlsError::Protocol("mensaje de handshake demasiado grande"));
                    }
                    if self.hs_buf.len() < 4 + len {
                        break;
                    }
                    let msg: Vec<u8> = self.hs_buf.drain(..4 + len).collect();
                    match msg[0] {
                        kind if self.info.v12 => Self::v12_message(kind)?,
                        HS_NEW_SESSION_TICKET => self.new_ticket(&msg[4..])?,
                        HS_KEY_UPDATE => {
                            if let Some(p) = &mut self.read_prot {
                                p.update();
                            }
                            if msg.get(4) == Some(&1) {
                                let rec = self
                                    .write_prot
                                    .as_mut()
                                    .unwrap()
                                    .seal(CONTENT_HANDSHAKE, &[HS_KEY_UPDATE, 0, 0, 1, 0]);
                                self.io.write_all(&rec).map_err(TlsError::Io)?;
                                self.write_prot.as_mut().unwrap().update();
                            }
                        }
                        _ => return Err(TlsError::Protocol("mensaje de handshake inesperado")),
                    }
                }
            }
            _ => return Err(TlsError::Protocol("registro inesperado")),
        }
        Ok(())
    }

    pub fn write_all(&mut self, data: &[u8]) -> Result<(), TlsError> {
        let out = self.seal_all(data)?;
        self.io.write_all(&out).map_err(TlsError::Io)
    }

    /// `write_all` as resumable steps.
    pub(crate) async fn send_async(
        &mut self,
        data: &[u8],
        step: bool,
        wrote: impl FnMut(),
    ) -> Result<(), TlsError> {
        let out = self.seal_all(data)?;
        send(&mut self.io, &out, step, wrote)
            .await
            .map_err(TlsError::Io)
    }

    fn seal_all(&mut self, data: &[u8]) -> Result<Vec<u8>, TlsError> {
        let prot = self
            .write_prot
            .as_mut()
            .ok_or(TlsError::Protocol("sin handshake"))?;
        let mut out = Vec::new();
        for chunk in data.chunks(16384) {
            out.extend_from_slice(&prot.seal(CONTENT_APPDATA, chunk));
        }
        Ok(out)
    }

    /// Sends close_notify.
    pub fn close(&mut self) {
        if let Some(p) = &mut self.write_prot {
            let rec = p.seal(CONTENT_ALERT, &[1, 0]);
            let _ = self.io.write_all(&rec);
        }
    }
}

fn verify_cert_verify(key: Option<&Key>, scheme: u16, signed: &[u8], sig: &[u8]) -> bool {
    use crate::ec::{self, Curve};
    match (key, scheme) {
        (
            Some(Key::Ec {
                curve: Curve::P256,
                point,
            }),
            0x0403,
        )
        | (
            Some(Key::Ec {
                curve: Curve::P384,
                point,
            }),
            0x0503,
        ) => {
            let (curve, h) = if scheme == 0x0403 {
                (Curve::P256, HashAlg::Sha256)
            } else {
                (Curve::P384, HashAlg::Sha384)
            };
            ec::split_der_signature(sig)
                .is_some_and(|(r, s)| ec::verify(curve, point, &h.digest(signed), &r, &s))
        }
        (Some(Key::Rsa { n, e }), 0x0804..=0x0806) => {
            let h = match scheme {
                0x0804 => HashAlg::Sha256,
                0x0805 => HashAlg::Sha384,
                _ => HashAlg::Sha512,
            };
            PublicKey {
                n: n.clone(),
                e: e.clone(),
            }
            .verify_pss(h, signed, sig)
        }
        _ => false,
    }
}

/// Human-readable summary of an established session.
pub fn describe(info: &SessionInfo) -> String {
    let mut s = if info.v12 {
        let suite = info.suite.name().replacen("TLS_", "TLS_ECDHE_", 1);
        format!("TLS 1.2 · {suite}")
    } else {
        format!("TLS 1.3 · {} · X25519", info.suite.name())
    };
    if let Some(subject) = &info.subject {
        s.push_str(&format!(" · certificado de {subject}"));
    }
    if let Some(ca) = info.issuer_chain.first() {
        s.push_str(&format!(" emitido por {ca}"));
    }
    s
}

#[cfg(test)]
mod rfc8448;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{hex, unhex};

    /// RFC 8448 §3 (simple 1-RTT handshake): key schedule from the X25519
    /// shared secret and the ClientHello/ServerHello transcript hash.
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
    fn eof_without_close_notify_is_an_error() {
        let mut t = TlsStream::new(Closed);
        assert!(matches!(t.read(&mut [0; 8]), Err(TlsError::Io(_))));
    }

    #[test]
    fn psk_offer_keeps_lengths_consistent() {
        let t = Ticket {
            host: String::from("a.test"),
            identity: vec![7; 20],
            psk: vec![1; 32],
            suite: Suite::Aes128Gcm,
            age_add: 5,
            received: 100,
            lifetime: 60,
            not_after: 1000,
            subject: None,
            issuer_chain: Vec::new(),
        };
        assert!(t.usable("a.test", 159));
        assert!(!t.usable("a.test", 160));
        assert!(!t.usable("b.test", 101));
        let mut hello = client_hello("a.test", &[0; 32], &[0; 32], (0x001d, &[0; 32]), None);
        offer_psk(&mut hello, &t, 101, &[]);
        let len = u32::from_be_bytes([0, hello[1], hello[2], hello[3]]) as usize;
        assert_eq!(len, hello.len() - 4);
        let at = 93;
        let exts = u16::from_be_bytes([hello[at], hello[at + 1]]) as usize;
        assert_eq!(at + 2 + exts, hello.len());
    }

    #[test]
    fn rfc8448_handshake_secrets() {
        let h = HashAlg::Sha256;
        let shared = unhex("8bd4054fb55b9d63fdfbacf9f04b9f0d35e6d63f537563efd46272900f89492d");
        let zeros = [0u8; 32];
        let early = extract(h, &[], &zeros);
        assert_eq!(
            hex(&early),
            "33ad0a1c607ec03b09e6cd9893680ce210adf300aa1f2660e1b22e10f170f92a"
        );
        let derived = derive_secret(h, &early, "derived", &[]);
        assert_eq!(
            hex(&derived),
            "6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba"
        );
        let hs = extract(h, &derived, &shared);
        assert_eq!(
            hex(&hs),
            "1dc826e93606aa6fdc0aadc12f741b01046aa6b99f691ed221a9f0ca043fbeac"
        );
    }

    /// The widely published SHA-256 vector for the TLS 1.2 PRF.
    #[test]
    fn v12_prf() {
        let out = v12::prf(
            HashAlg::Sha256,
            &unhex("9bbe436ba940f017b17652849a71db35"),
            "test label",
            &unhex("a0ba9f936cda311827a6f796ffd5198c"),
            32,
        );
        assert_eq!(
            hex(&out),
            "e3f229ba727be17b8d122620557cd453c2aab21d07c3d495329b52d4e61edb5a"
        );
    }

    /// Hands out its chunks one at a time; not ready once they run out.
    struct Trickle(alloc::vec::Vec<alloc::vec::Vec<u8>>);
    impl Transport for Trickle {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            let chunk = self.0.remove(0);
            buf[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn ready(&mut self) -> Result<bool, String> {
            Ok(!self.0.is_empty())
        }
    }

    #[test]
    fn partial_record_stays_pending_until_complete() {
        let io = Trickle(alloc::vec![alloc::vec![22, 3, 3, 0]]);
        let mut tls = TlsStream::new(io);
        tls.step = true;
        let mut cx = Context::from_waker(Waker::noop());
        {
            let mut record = pin!(tls.read_record());
            assert!(record.as_mut().poll(&mut cx).is_pending());
        }
        tls.io.0.push(alloc::vec![2, 9, 8]);
        let record = pin!(tls.read_record()).poll(&mut cx);
        assert!(matches!(record, Poll::Ready(Ok((22, body))) if body == [9, 8]));
    }

    /// Takes three bytes at a time, and nothing every other call.
    struct Narrow(alloc::vec::Vec<u8>, bool);
    impl Transport for Narrow {
        fn read(&mut self, _: &mut [u8]) -> Result<usize, String> {
            Ok(0)
        }
        fn write_all(&mut self, _: &[u8]) -> Result<(), String> {
            unreachable!("a stepping send never blocks")
        }
        fn write_some(&mut self, data: &[u8]) -> Result<usize, String> {
            self.1 = !self.1;
            let n = if self.1 { data.len().min(3) } else { 0 };
            self.0.extend_from_slice(&data[..n]);
            Ok(n)
        }
    }

    #[test]
    fn partial_writes_are_kept_across_polls() {
        let mut io = Narrow(alloc::vec::Vec::new(), false);
        let mut cx = Context::from_waker(Waker::noop());
        let mut wrote = 0;
        {
            let mut sending = pin!(send(&mut io, b"abcdefgh", true, || wrote += 1));
            assert!(sending.as_mut().poll(&mut cx).is_pending());
            assert!(sending.as_mut().poll(&mut cx).is_pending());
            assert!(sending.as_mut().poll(&mut cx).is_ready());
        }
        assert_eq!((io.0.as_slice(), wrote), (&b"abcdefgh"[..], 3));
    }
}
