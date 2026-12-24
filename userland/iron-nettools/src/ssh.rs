//! SSH-2 client (RFC 4251-4254, 5656, 8332, 8709, 8731), with OpenSSH's
//! `chacha20-poly1305@openssh.com` and strict key exchange.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_net::aes::Aes;
use iron_net::chacha::{Poly1305, chacha20_xor};
use iron_net::hmac::Hmac;
use iron_net::rsa::{HashAlg, PublicKey};
use iron_net::sha2::{Hash, Sha256};
use iron_net::tls::Transport;
use iron_net::{ct_eq, ec, ed25519, x25519};

type Result<T> = core::result::Result<T, String>;

/// Largest packet accepted from the server.
const MAX_PACKET: usize = 256 * 1024;
/// Our channel window and largest data packet.
const WINDOW: u32 = 1 << 20;
const CHUNK: u32 = 32 * 1024;
/// Traffic before the client starts a new key exchange.
const REKEY_BYTES: u64 = 1 << 30;
const REKEY_PACKETS: u64 = 1 << 30;

const KEX: &str = "curve25519-sha256,curve25519-sha256@libssh.org";
const HOST_KEYS: [&str; 3] = ["ssh-ed25519", "ecdsa-sha2-nistp256", "rsa-sha2-256"];
const CIPHERS: &str = "chacha20-poly1305@openssh.com,aes128-ctr";
const MACS: &str = "hmac-sha2-256";

/// Bounds-checked reader of SSH wire types.
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.0.len() {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.take(4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn string(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()?;
        self.take(n as usize)
    }
}

fn put(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s);
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn mpint(out: &mut Vec<u8>, n: &[u8]) {
    let start = n.iter().position(|b| *b != 0).unwrap_or(n.len());
    let n = &n[start..];
    let pad = usize::from(n.first().is_some_and(|b| b & 0x80 != 0));
    put_u32(out, (n.len() + pad) as u32);
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(n);
}

fn short() -> String {
    "mensaje SSH incompleto".to_string()
}

/// Server text with control characters removed, safe for a terminal.
pub fn printable(b: &[u8]) -> String {
    String::from_utf8_lossy(b)
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

enum Cipher {
    None,
    /// K_2 (payload) then K_1 (length).
    Chacha([u8; 64]),
    Ctr {
        aes: Aes,
        counter: u128,
        mac: Vec<u8>,
    },
}

impl Cipher {
    fn block(&self) -> usize {
        if matches!(self, Cipher::Ctr { .. }) {
            16
        } else {
            8
        }
    }
}

pub(crate) fn ctr_xor(aes: &Aes, counter: &mut u128, data: &mut [u8]) {
    for chunk in data.chunks_mut(16) {
        let mut block = counter.to_be_bytes();
        aes.encrypt_block(&mut block);
        *counter = counter.wrapping_add(1);
        for (d, k) in chunk.iter_mut().zip(block) {
            *d ^= k;
        }
    }
}

fn chacha_parts(key: &[u8; 64], seq: u32) -> ([u8; 32], [u8; 32], [u8; 12], [u8; 32]) {
    let mut main = [0u8; 32];
    let mut len = [0u8; 32];
    main.copy_from_slice(&key[..32]);
    len.copy_from_slice(&key[32..]);
    let mut nonce = [0u8; 12];
    nonce[8..].copy_from_slice(&seq.to_be_bytes());
    let mut poly = [0u8; 32];
    chacha20_xor(&main, 0, &nonce, &mut poly);
    (main, len, nonce, poly)
}

fn poly_tag(key: &[u8; 32], data: &[u8]) -> [u8; 16] {
    let mut p = Poly1305::new(key);
    p.update(data);
    p.finish()
}

/// Frames and protects `payload`.
fn seal(
    cipher: &mut Cipher,
    seq: u32,
    payload: &[u8],
    random: fn(&mut [u8]) -> bool,
) -> Result<Vec<u8>> {
    let block = cipher.block();
    // chacha20-poly1305 aligns without the length field.
    let skip = if matches!(cipher, Cipher::Chacha(_)) {
        4
    } else {
        0
    };
    let mut pad = block - (5 + payload.len() - skip) % block;
    if pad < 4 {
        pad += block;
    }
    let mut p = Vec::with_capacity(payload.len() + pad + 37);
    put_u32(&mut p, (1 + payload.len() + pad) as u32);
    p.push(pad as u8);
    p.extend_from_slice(payload);
    let at = p.len();
    p.resize(at + pad, 0);
    if !random(&mut p[at..]) {
        return Err("no hay aleatoriedad del sistema".to_string());
    }
    match cipher {
        Cipher::None => {}
        Cipher::Chacha(key) => {
            let (main, len, nonce, poly) = chacha_parts(key, seq);
            chacha20_xor(&len, 0, &nonce, &mut p[..4]);
            chacha20_xor(&main, 1, &nonce, &mut p[4..]);
            let tag = poly_tag(&poly, &p);
            p.extend_from_slice(&tag);
        }
        Cipher::Ctr { aes, counter, mac } => {
            let mut h = Hmac::<Sha256>::new(mac);
            h.update(&seq.to_be_bytes());
            h.update(&p);
            ctr_xor(aes, counter, &mut p);
            p.extend_from_slice(&h.finish());
        }
    }
    Ok(p)
}

/// Takes one whole packet's payload off the front of `buf`, if it is there.
/// `first` caches the decrypted first block of a CTR packet.
fn open(
    cipher: &mut Cipher,
    seq: u32,
    buf: &mut Vec<u8>,
    first: &mut Option<[u8; 16]>,
) -> Result<Option<Vec<u8>>> {
    let bad_len = || "longitud de paquete SSH no válida".to_string();
    let bad_mac = || "paquete SSH alterado (MAC)".to_string();
    let head = if matches!(cipher, Cipher::Ctr { .. }) {
        16
    } else {
        4
    };
    if buf.len() < head {
        return Ok(None);
    }
    let mut len4 = [buf[0], buf[1], buf[2], buf[3]];
    match cipher {
        Cipher::None => {}
        Cipher::Chacha(key) => {
            let (_, len, nonce, _) = chacha_parts(key, seq);
            chacha20_xor(&len, 0, &nonce, &mut len4);
        }
        Cipher::Ctr { aes, counter, .. } => {
            if first.is_none() {
                let mut b = [0u8; 16];
                b.copy_from_slice(&buf[..16]);
                ctr_xor(aes, counter, &mut b);
                *first = Some(b);
            }
            len4.copy_from_slice(&first.unwrap_or_default()[..4]);
        }
    }
    let n = u32::from_be_bytes(len4) as usize;
    let aligned = if matches!(cipher, Cipher::Chacha(_)) {
        n
    } else {
        n.wrapping_add(4)
    };
    if !(5..=MAX_PACKET).contains(&n) || aligned % cipher.block() != 0 {
        return Err(bad_len());
    }
    let tag = match cipher {
        Cipher::None => 0,
        Cipher::Chacha(_) => 16,
        Cipher::Ctr { .. } => 32,
    };
    if buf.len() < 4 + n + tag {
        return Ok(None);
    }
    let mut p: Vec<u8> = buf.drain(..4 + n + tag).collect();
    let mac_bytes = p.split_off(4 + n);
    match cipher {
        Cipher::None => {}
        Cipher::Chacha(key) => {
            let (main, _, nonce, poly) = chacha_parts(key, seq);
            if !ct_eq(&poly_tag(&poly, &p), &mac_bytes) {
                return Err(bad_mac());
            }
            chacha20_xor(&main, 1, &nonce, &mut p[4..]);
        }
        Cipher::Ctr { aes, counter, mac } => {
            ctr_xor(aes, counter, &mut p[16..]);
            p[..16].copy_from_slice(&first.take().ok_or_else(bad_mac)?);
            let mut h = Hmac::<Sha256>::new(mac);
            h.update(&seq.to_be_bytes());
            h.update(&p);
            if !ct_eq(&h.finish(), &mac_bytes) {
                return Err(bad_mac());
            }
        }
    }
    let pad = p[4] as usize;
    if pad < 4 || pad + 1 > n {
        return Err(bad_len());
    }
    p.truncate(4 + n - pad);
    p.drain(..5);
    Ok(Some(p))
}

/// The cipher of one direction; `letters` select IV, key and MAC (RFC 4253 7.2).
fn new_cipher(name: &str, letters: [u8; 3], k: &[u8], h: &[u8], session: &[u8]) -> Cipher {
    let derive = |letter: u8, len: usize| {
        let mut out: Vec<u8> = Vec::new();
        while out.len() < len {
            let mut d = Sha256::new();
            d.update(k);
            d.update(h);
            if out.is_empty() {
                d.update(&[letter]);
                d.update(session);
            } else {
                d.update(&out);
            }
            let mut block = [0u8; 32];
            d.finish_into(&mut block);
            out.extend_from_slice(&block);
        }
        out.truncate(len);
        out
    };
    let [iv, key, mac] = letters;
    if name == "aes128-ctr" {
        let mut counter = [0u8; 16];
        counter.copy_from_slice(&derive(iv, 16));
        Cipher::Ctr {
            aes: Aes::new(&derive(key, 16)),
            counter: u128::from_be_bytes(counter),
            mac: derive(mac, 32),
        }
    } else {
        let mut full = [0u8; 64];
        full.copy_from_slice(&derive(key, 64));
        Cipher::Chacha(full)
    }
}

/// Checks the server's signature of the exchange hash.
fn verify_host(alg: &str, blob: &[u8], sig: &[u8], h: &[u8]) -> Option<bool> {
    let mut key = Reader(blob);
    let mut s = Reader(sig);
    let kind = key.string()?;
    if s.string()? != alg.as_bytes() {
        return Some(false);
    }
    let body = s.string()?;
    Some(match alg {
        "ssh-ed25519" => {
            let public: &[u8; 32] = key.string()?.try_into().ok()?;
            kind == b"ssh-ed25519" && ed25519::verify(public, h, body)
        }
        "ecdsa-sha2-nistp256" => {
            let curve = key.string()?;
            let point = key.string()?;
            let mut rs = Reader(body);
            let strip = |v: &'_ [u8]| v.iter().position(|b| *b != 0).unwrap_or(v.len());
            let r = rs.string()?;
            let s = rs.string()?;
            kind == alg.as_bytes()
                && curve == b"nistp256"
                && ec::verify(
                    ec::Curve::P256,
                    point,
                    &Sha256::digest(h),
                    &r[strip(r)..],
                    &s[strip(s)..],
                )
        }
        "rsa-sha2-256" => {
            let e = key.string()?;
            let n = key.string()?;
            let strip = |v: &[u8]| v[v.iter().position(|b| *b != 0).unwrap_or(v.len())..].to_vec();
            let public = PublicKey {
                n: strip(n),
                e: strip(e),
            };
            kind == b"ssh-rsa"
                && public.n.len() >= 256
                && public.verify_pkcs1(HashAlg::Sha256, h, body)
        }
        _ => false,
    })
}

/// First of ours that the server also lists.
fn choose<'a>(ours: &[&'a str], theirs: &[u8]) -> Result<&'a str> {
    ours.iter()
        .find(|o| theirs.split(|b| *b == b',').any(|t| t == o.as_bytes()))
        .copied()
        .ok_or_else(|| {
            format!(
                "sin algoritmo común con el servidor ({})",
                printable(theirs)
            )
        })
}

/// Decides whether to trust the server key (`known_hosts`).
pub type HostCheck<'a> = &'a mut dyn FnMut(&[u8]) -> Result<()>;

#[derive(Debug)]
pub enum Event {
    /// Channel 0 is the session; the rest are forwarded connections.
    Data(u32, Vec<u8>),
    Stderr(Vec<u8>),
    Exit(u32),
    Eof(u32),
    Closed(u32),
    /// Protocol traffic only.
    Idle,
}

struct Channel {
    id: u32,
    remote_id: u32,
    /// 0 until the server confirms the channel.
    window: u32,
    max: u32,
    consumed: u32,
    open: bool,
    close_sent: bool,
}

pub struct Client<T: Transport> {
    io: T,
    random: fn(&mut [u8]) -> bool,
    buf: Vec<u8>,
    first: Option<[u8; 16]>,
    tx: Cipher,
    rx: Cipher,
    tx_seq: u32,
    rx_seq: u32,
    /// Bytes and packets since the last key exchange.
    bytes: u64,
    packets: u64,
    strict: bool,
    session_id: Vec<u8>,
    version: String,
    host_key: Vec<u8>,
    known_types: Vec<String>,
    /// Messages that arrived while a key exchange we started was pending.
    pending: VecDeque<Vec<u8>>,
    channels: Vec<Channel>,
    next_id: u32,
}

impl<T: Transport> Client<T> {
    /// Version exchange and first key exchange.
    pub fn connect(
        io: T,
        random: fn(&mut [u8]) -> bool,
        known_types: &[&str],
        check: HostCheck<'_>,
    ) -> Result<Self> {
        let mut c = Client {
            io,
            random,
            buf: Vec::new(),
            first: None,
            tx: Cipher::None,
            rx: Cipher::None,
            tx_seq: 0,
            rx_seq: 0,
            bytes: 0,
            packets: 0,
            strict: false,
            session_id: Vec::new(),
            version: String::new(),
            host_key: Vec::new(),
            known_types: known_types.iter().map(|s| s.to_string()).collect(),
            pending: VecDeque::new(),
            channels: Vec::new(),
            next_id: 1,
        };
        c.io.write_all(b"SSH-2.0-IRON_1.0\r\n")?;
        for _ in 0..64 {
            let end = loop {
                if let Some(i) = c.buf.iter().position(|b| *b == b'\n') {
                    break i;
                }
                if c.buf.len() > 8192 {
                    return Err("saludo SSH demasiado largo".to_string());
                }
                c.fill()?;
            };
            let line: Vec<u8> = c.buf.drain(..=end).collect();
            if line.starts_with(b"SSH-") {
                c.version = String::from_utf8(line)
                    .map_err(|_| "saludo SSH no válido".to_string())?
                    .trim_end()
                    .to_string();
                if !c.version.starts_with("SSH-2.0-") && !c.version.starts_with("SSH-1.99-") {
                    return Err("el servidor no habla SSH 2".to_string());
                }
                c.kex(None, Some(check))?;
                return Ok(c);
            }
        }
        Err("el servidor no es SSH".to_string())
    }

    pub fn transport(&mut self) -> &mut T {
        &mut self.io
    }

    /// Whether `next_event` has something without reading the socket.
    pub fn buffered(&self) -> bool {
        !self.buf.is_empty() || !self.pending.is_empty()
    }

    fn fill(&mut self) -> Result<()> {
        let mut chunk = [0u8; 16 * 1024];
        let n = self.io.read(&mut chunk)?;
        if n == 0 {
            return Err("el servidor cerró la conexión".to_string());
        }
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    fn send(&mut self, payload: &[u8]) -> Result<()> {
        let p = seal(&mut self.tx, self.tx_seq, payload, self.random)?;
        self.tx_seq = self.tx_seq.wrapping_add(1);
        self.bytes += p.len() as u64;
        self.packets += 1;
        self.io.write_all(&p)
    }

    /// One packet; `None` when more bytes are needed.
    fn try_packet(&mut self) -> Result<Option<Vec<u8>>> {
        let before = self.buf.len();
        let Some(p) = open(&mut self.rx, self.rx_seq, &mut self.buf, &mut self.first)? else {
            return Ok(None);
        };
        self.rx_seq = self.rx_seq.wrapping_add(1);
        self.bytes += (before - self.buf.len()) as u64;
        self.packets += 1;
        Ok(Some(p))
    }

    fn packet(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some(p) = self.try_packet()? {
                return Ok(p);
            }
            self.fill()?;
        }
    }

    /// The next message that is not transport noise.
    fn message(&mut self) -> Result<Vec<u8>> {
        loop {
            let p = self.packet()?;
            match p.first() {
                Some(1) => return Err(disconnected(&p)),
                Some(2..=4 | 7) => {}
                Some(_) => return Ok(p),
                None => return Err(short()),
            }
        }
    }

    /// A message of the key exchange; strict mode tolerates nothing else.
    fn kex_message(&mut self, kind: u8, initial: bool) -> Result<Vec<u8>> {
        let p = if initial && self.strict {
            self.packet()?
        } else {
            self.message()?
        };
        if p.first() != Some(&kind) {
            return Err("mensaje inesperado durante el intercambio de claves".to_string());
        }
        Ok(p)
    }

    fn kex(&mut self, theirs: Option<Vec<u8>>, mut check: Option<HostCheck<'_>>) -> Result<()> {
        let initial = self.session_id.is_empty();
        let random = self.random;
        let no_random = || "no hay aleatoriedad del sistema".to_string();
        // Known key types first, so a server with several keys shows one we can compare.
        let mut keys = HOST_KEYS;
        keys.sort_by_key(|alg| {
            let kind = if *alg == "rsa-sha2-256" {
                "ssh-rsa"
            } else {
                alg
            };
            !self.known_types.iter().any(|k| k == kind)
        });
        let mut cookie = [0u8; 16];
        if !random(&mut cookie) {
            return Err(no_random());
        }
        let mut ours = Vec::from([20u8]);
        ours.extend_from_slice(&cookie);
        let kex_list = if initial {
            format!("{KEX},kex-strict-c-v00@openssh.com")
        } else {
            KEX.to_string()
        };
        for list in [
            &kex_list,
            &keys.join(","),
            CIPHERS,
            CIPHERS,
            MACS,
            MACS,
            "none",
            "none",
            "",
            "",
        ] {
            put(&mut ours, list.as_bytes());
        }
        ours.extend_from_slice(&[0; 5]);
        self.send(&ours)?;
        let theirs = match theirs {
            Some(t) => t,
            None if initial => {
                let p = self.packet()?;
                if p.first() != Some(&20) {
                    return Err("el servidor no empezó con KEXINIT".to_string());
                }
                p
            }
            None => loop {
                // Data the server sent before seeing our request.
                let p = self.message()?;
                if p.first() == Some(&20) {
                    break p;
                }
                if self.pending.len() > 4096 {
                    return Err("el servidor no renueva las claves".to_string());
                }
                self.pending.push_back(p);
            },
        };
        let mut r = Reader(&theirs);
        r.take(17).ok_or_else(short)?;
        let mut lists = [&[][..]; 10];
        for l in &mut lists {
            *l = r.string().ok_or_else(short)?;
        }
        let guessed = r.u8().ok_or_else(short)? != 0;
        if initial {
            self.strict = lists[0]
                .split(|b| *b == b',')
                .any(|k| k == b"kex-strict-s-v00@openssh.com");
            if self.strict && self.rx_seq != 1 {
                return Err("intercambio de claves estricto violado".to_string());
            }
        }
        let kex_names: Vec<&str> = KEX.split(',').collect();
        let kex_alg = choose(&kex_names, lists[0])?;
        let host_alg = choose(&keys, lists[1])?;
        let cipher_names: Vec<&str> = CIPHERS.split(',').collect();
        let c_cipher = choose(&cipher_names, lists[2])?;
        let s_cipher = choose(&cipher_names, lists[3])?;
        for (cipher, mac) in [(c_cipher, lists[4]), (s_cipher, lists[5])] {
            if cipher == "aes128-ctr" {
                choose(&[MACS], mac)?;
            }
        }
        let first_of = |l: &[u8]| l.split(|b| *b == b',').next().map(<[u8]>::to_vec);
        if guessed
            && (first_of(lists[0]) != Some(kex_alg.into())
                || first_of(lists[1]) != Some(host_alg.into()))
        {
            self.packet()?;
        }

        let mut secret = [0u8; 32];
        if !random(&mut secret) {
            return Err(no_random());
        }
        let public = x25519::public_key(&secret);
        let mut init = Vec::from([30u8]);
        put(&mut init, &public);
        self.send(&init)?;
        let reply = self.kex_message(31, initial)?;
        let mut r = Reader(&reply[1..]);
        let blob = r.string().ok_or_else(short)?;
        let server: [u8; 32] = r
            .string()
            .and_then(|s| s.try_into().ok())
            .ok_or_else(short)?;
        let sig = r.string().ok_or_else(short)?;
        let mut shared = x25519::x25519(&secret, &server);
        secret.fill(0);
        core::hint::black_box(&secret);
        if ct_eq(&shared, &[0; 32]) {
            return Err("clave efímera del servidor no válida".to_string());
        }
        let mut k = Vec::new();
        mpint(&mut k, &shared);
        shared.fill(0);
        let mut t = Vec::new();
        for part in [
            self.version_client(),
            self.version.as_bytes(),
            &ours,
            &theirs,
            blob,
            &public,
            &server,
        ] {
            put(&mut t, part);
        }
        t.extend_from_slice(&k);
        let h = Sha256::digest(&t);
        if verify_host(host_alg, blob, sig, &h) != Some(true) {
            return Err("la firma de la clave del servidor no es válida".to_string());
        }
        match check.as_mut() {
            Some(check) => {
                check(blob)?;
                self.host_key = blob.to_vec();
            }
            None if self.host_key == blob => {}
            None => return Err("la clave del servidor cambió durante la sesión".to_string()),
        }
        if initial {
            self.session_id = h.clone();
        }
        let session = self.session_id.clone();
        let cipher = |name: &str, letters| new_cipher(name, letters, &k, &h, &session);
        let tx = cipher(c_cipher, *b"ACE");
        let rx = cipher(s_cipher, *b"BDF");
        k.fill(0);
        core::hint::black_box(&k);
        self.send(&[21])?;
        self.tx = tx;
        if self.strict {
            self.tx_seq = 0;
        }
        self.kex_message(21, initial)?;
        self.rx = rx;
        if self.strict {
            self.rx_seq = 0;
        }
        self.bytes = 0;
        self.packets = 0;
        Ok(())
    }

    fn version_client(&self) -> &'static [u8] {
        b"SSH-2.0-IRON_1.0"
    }

    /// Asks for the authentication service; call once before `auth_*`.
    pub fn request_auth(&mut self) -> Result<()> {
        let mut m = Vec::from([5u8]);
        put(&mut m, b"ssh-userauth");
        self.send(&m)?;
        match self.message()?.first() {
            Some(6) => Ok(()),
            _ => Err("el servidor rechazó la autenticación".to_string()),
        }
    }

    fn auth_reply(&mut self, banner: &mut dyn FnMut(&str)) -> Result<bool> {
        loop {
            let m = self.message()?;
            match m[0] {
                52 => return Ok(true),
                51 => return Ok(false),
                53 => banner(&printable(Reader(&m[1..]).string().ok_or_else(short)?)),
                60 => return Err("el servidor exige cambiar la contraseña".to_string()),
                _ => return Err("respuesta de autenticación inesperada".to_string()),
            }
        }
    }

    fn userauth(user: &str, method: &[u8]) -> Vec<u8> {
        let mut m = Vec::from([50u8]);
        put(&mut m, user.as_bytes());
        put(&mut m, b"ssh-connection");
        put(&mut m, method);
        m
    }

    pub fn auth_password(
        &mut self,
        user: &str,
        password: &[u8],
        banner: &mut dyn FnMut(&str),
    ) -> Result<bool> {
        let mut m = Vec::with_capacity(user.len() + password.len() + 64);
        m.extend_from_slice(&Self::userauth(user, b"password"));
        m.push(0);
        put(&mut m, password);
        let sent = self.send(&m);
        m.fill(0);
        core::hint::black_box(&m);
        sent?;
        self.auth_reply(banner)
    }

    pub fn auth_key(
        &mut self,
        user: &str,
        seed: &[u8; 32],
        banner: &mut dyn FnMut(&str),
    ) -> Result<bool> {
        let mut blob = Vec::new();
        put(&mut blob, b"ssh-ed25519");
        put(&mut blob, &ed25519::public_key(seed));
        let mut m = Self::userauth(user, b"publickey");
        m.push(1);
        put(&mut m, b"ssh-ed25519");
        put(&mut m, &blob);
        let mut signed = Vec::new();
        put(&mut signed, &self.session_id);
        signed.extend_from_slice(&m);
        let mut sig = Vec::new();
        put(&mut sig, b"ssh-ed25519");
        put(&mut sig, &ed25519::sign(seed, &signed));
        put(&mut m, &sig);
        self.send(&m)?;
        self.auth_reply(banner)
    }

    fn channel_request(&mut self, name: &[u8], want_reply: bool, extra: &[u8]) -> Result<()> {
        let mut m = Vec::from([98u8]);
        put_u32(&mut m, self.channel(0).map_or(0, |c| c.remote_id));
        put(&mut m, name);
        m.push(want_reply as u8);
        m.extend_from_slice(extra);
        self.send(&m)
    }

    fn expect_success(&mut self) -> Result<()> {
        loop {
            let m = self.message()?;
            match m[0] {
                99 => return Ok(()),
                100 => return Err("el servidor rechazó la petición".to_string()),
                20 | 80 | 93 => {
                    self.dispatch(m)?;
                }
                _ => return Err("respuesta de canal inesperada".to_string()),
            }
        }
    }

    /// Opens the session channel; `pty` is (TERM, columns, rows).
    pub fn open_session(&mut self, pty: Option<(&str, u32, u32)>, command: &str) -> Result<()> {
        let mut m = Vec::from([90u8]);
        put(&mut m, b"session");
        for v in [0, WINDOW, CHUNK] {
            put_u32(&mut m, v);
        }
        self.channels.push(Channel::new(0));
        self.send(&m)?;
        while !self.channel(0).is_some_and(|c| c.open) {
            let m = self.message()?;
            if !matches!(m[0], 20 | 80 | 91 | 92) {
                return Err("respuesta de canal inesperada".to_string());
            }
            if let Event::Closed(0) = self.dispatch(m)? {
                return Err("el servidor no abrió la sesión".to_string());
            }
        }
        if let Some((term, cols, rows)) = pty {
            let mut e = Vec::new();
            put(&mut e, term.as_bytes());
            for v in [cols, rows, 0, 0] {
                put_u32(&mut e, v);
            }
            put(&mut e, &[0]);
            self.channel_request(b"pty-req", true, &e)?;
            self.expect_success()?;
        }
        if command.is_empty() {
            self.channel_request(b"shell", true, &[])?;
        } else {
            let mut e = Vec::new();
            put(&mut e, command.as_bytes());
            self.channel_request(b"exec", true, &e)?;
        }
        self.expect_success()
    }

    /// Asks the server to connect to `host:port` for a local connection.
    pub fn open_forward(&mut self, host: &str, port: u16) -> Result<u32> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let mut m = Vec::from([90u8]);
        put(&mut m, b"direct-tcpip");
        for v in [id, WINDOW, CHUNK] {
            put_u32(&mut m, v);
        }
        put(&mut m, host.as_bytes());
        put_u32(&mut m, port.into());
        put(&mut m, b"127.0.0.1");
        put_u32(&mut m, 0);
        self.channels.push(Channel::new(id));
        self.send(&m)?;
        Ok(id)
    }

    fn channel(&mut self, id: u32) -> Option<&mut Channel> {
        self.channels.iter_mut().find(|c| c.id == id)
    }

    /// How many bytes `send_data` takes now.
    pub fn writable(&self, id: u32) -> usize {
        self.channels
            .iter()
            .find(|c| c.id == id && c.open && !c.close_sent)
            .map_or(0, |c| c.window.min(c.max).min(CHUNK) as usize)
    }

    pub fn send_data(&mut self, id: u32, data: &[u8]) -> Result<()> {
        if data.len() > self.writable(id) {
            return Err("el canal no admite tantos datos".to_string());
        }
        let Some(c) = self.channel(id) else {
            return Ok(());
        };
        c.window -= data.len() as u32;
        let mut m = Vec::from([94u8]);
        put_u32(&mut m, c.remote_id);
        put(&mut m, data);
        self.send(&m)
    }

    fn simple(&mut self, kind: u8, id: u32) -> Result<()> {
        let Some(c) = self.channel(id).filter(|c| c.open && !c.close_sent) else {
            return Ok(());
        };
        c.close_sent = kind == 97;
        let mut m = Vec::from([kind]);
        put_u32(&mut m, c.remote_id);
        self.send(&m)
    }

    pub fn eof(&mut self, id: u32) -> Result<()> {
        self.simple(96, id)
    }

    pub fn close(&mut self, id: u32) -> Result<()> {
        self.simple(97, id)
    }

    pub fn resize(&mut self, cols: u32, rows: u32) -> Result<()> {
        let mut e = Vec::new();
        for v in [cols, rows, 0, 0] {
            put_u32(&mut e, v);
        }
        self.channel_request(b"window-change", false, &e)
    }

    pub fn disconnect(&mut self) {
        let mut m = Vec::from([1u8]);
        put_u32(&mut m, 11);
        put(&mut m, b"");
        put(&mut m, b"");
        let _ = self.send(&m);
    }

    /// Handles one message; blocks only if nothing is buffered.
    pub fn next_event(&mut self) -> Result<Event> {
        if self.bytes >= REKEY_BYTES || self.packets >= REKEY_PACKETS {
            self.kex(None, None)?;
        }
        let m = match self.pending.pop_front() {
            Some(m) => m,
            None => match self.try_packet()? {
                Some(p) => p,
                None => {
                    self.fill()?;
                    match self.try_packet()? {
                        Some(p) => p,
                        None => return Ok(Event::Idle),
                    }
                }
            },
        };
        self.dispatch(m)
    }

    fn dispatch(&mut self, m: Vec<u8>) -> Result<Event> {
        let mut r = Reader(m.get(1..).ok_or_else(short)?);
        Ok(match *m.first().ok_or_else(short)? {
            1 => return Err(disconnected(&m)),
            2..=4 | 7 | 99 | 100 => Event::Idle,
            20 => {
                self.kex(Some(m), None)?;
                Event::Idle
            }
            80 => {
                r.string().ok_or_else(short)?;
                if r.u8().ok_or_else(short)? != 0 {
                    self.send(&[82])?;
                }
                Event::Idle
            }
            90 => {
                r.string().ok_or_else(short)?;
                let id = r.u32().ok_or_else(short)?;
                let mut f = Vec::from([92u8]);
                put_u32(&mut f, id);
                put_u32(&mut f, 1);
                put(&mut f, b"");
                put(&mut f, b"");
                self.send(&f)?;
                Event::Idle
            }
            91 => {
                let id = r.u32().ok_or_else(short)?;
                let c = self.channel(id).ok_or_else(short)?;
                c.remote_id = r.u32().ok_or_else(short)?;
                c.window = r.u32().ok_or_else(short)?;
                c.max = r.u32().ok_or_else(short)?;
                c.open = true;
                Event::Idle
            }
            92 => {
                let id = r.u32().ok_or_else(short)?;
                self.channels.retain(|c| c.id != id);
                Event::Closed(id)
            }
            93 => {
                let id = r.u32().ok_or_else(short)?;
                let more = r.u32().ok_or_else(short)?;
                if let Some(c) = self.channel(id) {
                    c.window = c.window.saturating_add(more);
                }
                Event::Idle
            }
            kind @ (94 | 95) => {
                let id = r.u32().ok_or_else(short)?;
                let stderr = kind == 95 && r.u32().ok_or_else(short)? == 1;
                let data = r.string().ok_or_else(short)?.to_vec();
                let Some(c) = self.channel(id) else {
                    return Ok(Event::Idle);
                };
                c.consumed = c.consumed.saturating_add(data.len() as u32);
                let (remote_id, consumed) = (c.remote_id, c.consumed);
                if consumed >= WINDOW / 2 && !c.close_sent {
                    c.consumed = 0;
                    let mut a = Vec::from([93u8]);
                    put_u32(&mut a, remote_id);
                    put_u32(&mut a, consumed);
                    self.send(&a)?;
                }
                if stderr {
                    Event::Stderr(data)
                } else {
                    Event::Data(id, data)
                }
            }
            96 => Event::Eof(r.u32().ok_or_else(short)?),
            97 => {
                let id = r.u32().ok_or_else(short)?;
                self.close(id)?;
                self.channels.retain(|c| c.id != id);
                Event::Closed(id)
            }
            98 => {
                r.u32().ok_or_else(short)?;
                let name = r.string().ok_or_else(short)?;
                let want = r.u8().ok_or_else(short)? != 0;
                match name {
                    b"exit-status" => Event::Exit(r.u32().ok_or_else(short)?),
                    b"exit-signal" => Event::Exit(255),
                    _ => {
                        if want {
                            let mut f = Vec::from([100u8]);
                            put_u32(&mut f, self.channel(0).map_or(0, |c| c.remote_id));
                            self.send(&f)?;
                        }
                        Event::Idle
                    }
                }
            }
            _ => {
                let mut u = Vec::from([3u8]);
                put_u32(&mut u, self.rx_seq.wrapping_sub(1));
                self.send(&u)?;
                Event::Idle
            }
        })
    }
}

impl Channel {
    fn new(id: u32) -> Self {
        Channel {
            id,
            remote_id: 0,
            window: 0,
            max: 0,
            consumed: 0,
            open: false,
            close_sent: false,
        }
    }
}

fn disconnected(m: &[u8]) -> String {
    let mut r = Reader(m.get(5..).unwrap_or_default());
    format!(
        "el servidor desconectó: {}",
        printable(r.string().unwrap_or_default())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zeros(b: &mut [u8]) -> bool {
        b.fill(0);
        true
    }

    fn pair(chacha: bool) -> (Cipher, Cipher) {
        let make = || match chacha {
            true => Cipher::Chacha([7; 64]),
            false => Cipher::Ctr {
                aes: Aes::new(&[1; 16]),
                counter: u128::MAX,
                mac: [2; 32].into(),
            },
        };
        (make(), make())
    }

    #[test]
    fn packets_round_trip_and_reject_damage() {
        for chacha in [true, false] {
            let (mut tx, mut rx) = pair(chacha);
            let mut first = None;
            for seq in 0..3 {
                let wire = seal(&mut tx, seq, b"hola mundo", zeros).unwrap();
                let mut buf = wire[..wire.len() - 1].to_vec();
                assert_eq!(open(&mut rx, seq, &mut buf, &mut first), Ok(None));
                buf.push(wire[wire.len() - 1]);
                assert_eq!(
                    open(&mut rx, seq, &mut buf, &mut first).unwrap().unwrap(),
                    b"hola mundo"
                );
            }
            let mut wire = seal(&mut tx, 3, b"x", zeros).unwrap();
            *wire.last_mut().unwrap() ^= 1;
            assert!(open(&mut rx, 3, &mut wire, &mut first).is_err());
        }
        for bad in [[0xffu8; 16], [0; 16]] {
            assert!(open(&mut Cipher::None, 0, &mut bad.to_vec(), &mut None).is_err());
        }
    }

    #[test]
    fn wire() {
        let mut out = Vec::new();
        mpint(&mut out, &[0, 0, 0x80, 1]);
        assert_eq!(out, [0, 0, 0, 3, 0, 0x80, 1]);
        assert!(Reader(&[0xff; 7]).string().is_none());
        assert_eq!(printable(b"a\x1b[2J\n"), "a[2J\n");
    }

    /// A minimal server: enough of the protocol for password login and one
    /// forwarded connection, which the host's sshd cannot offer without root.
    struct Server {
        input: Vec<u8>,
        output: Vec<u8>,
        rx: Cipher,
        tx: Cipher,
        rx_seq: u32,
        tx_seq: u32,
        version: Vec<u8>,
        client_init: Vec<u8>,
        init: Vec<u8>,
        pending: Option<(Cipher, Cipher)>,
    }

    const SEED: [u8; 32] = [3; 32];

    impl Server {
        fn new() -> Self {
            let mut init = Vec::from([20u8]);
            init.extend_from_slice(&[0; 16]);
            for list in [
                "curve25519-sha256",
                "ssh-ed25519",
                CIPHERS,
                CIPHERS,
                MACS,
                MACS,
                "none",
                "none",
                "",
                "",
            ] {
                put(&mut init, list.as_bytes());
            }
            init.extend_from_slice(&[0; 5]);
            Server {
                input: Vec::new(),
                output: b"SSH-2.0-test\r\n".to_vec(),
                rx: Cipher::None,
                tx: Cipher::None,
                rx_seq: 0,
                tx_seq: 0,
                version: Vec::new(),
                client_init: Vec::new(),
                init,
                pending: None,
            }
        }

        fn reply(&mut self, m: &[u8]) {
            let p = seal(&mut self.tx, self.tx_seq, m, zeros).unwrap();
            self.tx_seq += 1;
            self.output.extend_from_slice(&p);
        }

        fn handle(&mut self, m: &[u8]) {
            let mut r = Reader(&m[1..]);
            match m[0] {
                20 => {
                    self.client_init = m.to_vec();
                    let init = self.init.clone();
                    self.reply(&init);
                }
                30 => {
                    let client = r.string().unwrap();
                    let secret = [9; 32];
                    let public = x25519::public_key(&secret);
                    let mut k = Vec::new();
                    mpint(&mut k, &x25519::x25519(&secret, client.try_into().unwrap()));
                    let mut blob = Vec::new();
                    put(&mut blob, b"ssh-ed25519");
                    put(&mut blob, &ed25519::public_key(&SEED));
                    let mut t = Vec::new();
                    for part in [
                        b"SSH-2.0-IRON_1.0".as_slice(),
                        &self.version,
                        &self.client_init,
                        &self.init,
                        &blob,
                        client,
                        &public,
                    ] {
                        put(&mut t, part);
                    }
                    t.extend_from_slice(&k);
                    let h = Sha256::digest(&t);
                    let mut sig = Vec::new();
                    put(&mut sig, b"ssh-ed25519");
                    put(&mut sig, &ed25519::sign(&SEED, &h));
                    let mut out = Vec::from([31u8]);
                    for part in [&blob[..], &public, &sig] {
                        put(&mut out, part);
                    }
                    self.reply(&out);
                    self.reply(&[21]);
                    let cipher =
                        |letters| new_cipher("chacha20-poly1305@openssh.com", letters, &k, &h, &h);
                    self.pending = Some((cipher(*b"ACE"), cipher(*b"BDF")));
                }
                21 => (self.rx, self.tx) = self.pending.take().unwrap(),
                5 => self.reply(&[6, 0, 0, 0, 0]),
                50 => {
                    for _ in 0..3 {
                        r.string().unwrap();
                    }
                    r.u8().unwrap();
                    let good = r.string() == Some(b"abre");
                    match good {
                        true => self.reply(&[52]),
                        false => self.reply(&[51, 0, 0, 0, 0, 0]),
                    }
                }
                90 => {
                    r.string().unwrap();
                    let id = r.u32().unwrap();
                    let mut out = Vec::from([91u8]);
                    for v in [id, 7, 40, 1 << 15] {
                        put_u32(&mut out, v);
                    }
                    self.reply(&out);
                }
                94 => {
                    r.u32().unwrap();
                    let data = r.string().unwrap();
                    let mut out = Vec::from([94u8]);
                    put_u32(&mut out, 1);
                    put(&mut out, data);
                    self.reply(&out);
                }
                _ => {}
            }
        }
    }

    impl Transport for Server {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
            let n = buf.len().min(self.output.len());
            buf[..n].copy_from_slice(&self.output[..n]);
            self.output.drain(..n);
            Ok(n)
        }
        fn write_all(&mut self, data: &[u8]) -> Result<()> {
            self.input.extend_from_slice(data);
            if self.version.is_empty() {
                let end = self.input.iter().position(|b| *b == b'\n').unwrap();
                self.input.drain(..=end);
                self.version = b"SSH-2.0-test".to_vec();
            }
            while let Some(m) = open(&mut self.rx, self.rx_seq, &mut self.input, &mut None)? {
                self.rx_seq += 1;
                self.handle(&m);
            }
            Ok(())
        }
    }

    #[test]
    fn password_login_and_forward() {
        let mut seen = Vec::new();
        let mut check = |blob: &[u8]| {
            seen = blob.to_vec();
            Ok(())
        };
        let mut c = Client::connect(Server::new(), zeros, &[], &mut check).unwrap();
        assert!(seen.ends_with(&ed25519::public_key(&SEED)));
        c.request_auth().unwrap();
        assert_eq!(c.auth_password("u", b"mala", &mut |_| {}), Ok(false));
        assert_eq!(c.auth_password("u", b"abre", &mut |_| {}), Ok(true));
        let id = c.open_forward("h", 80).unwrap();
        assert_eq!(c.writable(id), 0);
        assert!(matches!(c.next_event(), Ok(Event::Idle)));
        assert_eq!(c.writable(id), 40);
        c.send_data(id, b"ping").unwrap();
        assert!(matches!(c.next_event(), Ok(Event::Data(1, d)) if d == b"ping"));
        assert!(c.send_data(id, &[0; 41]).is_err());

        let mut refuse = |_: &[u8]| Err("cambiada".to_string());
        assert!(Client::connect(Server::new(), zeros, &[], &mut refuse).is_err());
    }
}
