//! The TLS 1.2 handshake (RFC 5246), for servers without 1.3.
//!
//! Only ephemeral ECDH (RFC 8422) with AEAD ciphers (RFC 5288, 7905), signed
//! by a verified certificate. No renegotiation and no resumption.

use super::*;

const HS_HELLO_REQUEST: u8 = 0;
const HS_SERVER_KEY_EXCHANGE: u8 = 12;
const HS_SERVER_HELLO_DONE: u8 = 14;
const HS_CLIENT_KEY_EXCHANGE: u8 = 16;

/// ECDSA and RSA with AES-128-GCM, ChaCha20-Poly1305 and AES-256-GCM.
pub(super) const SUITES: [u8; 12] = [
    0xc0, 0x2b, 0xc0, 0x2f, 0xcc, 0xa9, 0xcc, 0xa8, 0xc0, 0x2c, 0xc0, 0x30,
];

fn suite(id: u16) -> Option<Suite> {
    Some(match id {
        0xc02b | 0xc02f => Suite::Aes128Gcm,
        0xc02c | 0xc030 => Suite::Aes256Gcm,
        0xcca8 | 0xcca9 => Suite::ChaCha20Poly1305,
        _ => return None,
    })
}

/// `PRF(secret, label, seed)` (RFC 5246 §5).
pub(super) fn prf(h: HashAlg, secret: &[u8], label: &str, seed: &[u8], len: usize) -> Vec<u8> {
    let seed = [label.as_bytes(), seed].concat();
    let mut a = seed.clone();
    let mut out = Vec::new();
    while out.len() < len {
        a = mac(h, secret, &a);
        out.extend_from_slice(&mac(h, secret, &[&a[..], &seed].concat()));
    }
    out.truncate(len);
    out
}

fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut msg = vec![kind];
    put_u24(&mut msg, body.len());
    msg.extend_from_slice(body);
    msg
}

fn record(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut rec = vec![kind, 3, 3];
    put_u16(&mut rec, body.len());
    rec.extend_from_slice(body);
    rec
}

/// Unlike 1.3, PKCS #1 signatures are allowed and an ECDSA scheme names only
/// the hash, not the curve.
fn verify_params(key: Option<&Key>, scheme: u16, signed: &[u8], sig: &[u8]) -> bool {
    let h = match scheme >> 8 {
        4 => HashAlg::Sha256,
        5 => HashAlg::Sha384,
        6 => HashAlg::Sha512,
        _ => return verify_cert_verify(key, scheme, signed, sig),
    };
    match (key, scheme & 0xff) {
        (Some(Key::Ec { curve, point }), 3) => crate::ec::split_der_signature(sig)
            .is_some_and(|(r, s)| crate::ec::verify(*curve, point, &h.digest(signed), &r, &s)),
        (Some(Key::Rsa { n, e }), 1) => PublicKey {
            n: n.clone(),
            e: e.clone(),
        }
        .verify_pkcs1(h, signed, sig),
        _ => false,
    }
}

/// Our public value and the shared secret for the server's.
fn exchange(
    group: usize,
    secret: &[u8; 32],
    server: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), TlsError> {
    const INVALID: TlsError = TlsError::Protocol("clave ECDHE inválida");
    let curve = match group {
        0x1d => {
            let shared = x25519::x25519(secret, server.try_into().map_err(|_| INVALID)?);
            if shared.iter().all(|&b| b == 0) {
                return Err(INVALID);
            }
            return Ok((x25519::public_key(secret).to_vec(), shared.to_vec()));
        }
        0x17 => Curve::P256,
        0x18 => Curve::P384,
        _ => return Err(TlsError::Protocol("grupo no ofrecido")),
    };
    let mut scalar = expand_label(HashAlg::Sha256, secret, "nist share", &[], curve.size());
    let keys = ecdh::public_key(curve, &scalar).zip(ecdh::shared(curve, &scalar, server));
    scalar.fill(0);
    core::hint::black_box(&scalar);
    keys.ok_or(INVALID)
}

impl Protection {
    fn v12(suite: Suite, key: &[u8], iv: &[u8]) -> Self {
        let mut full = [0; 12];
        full[..iv.len()].copy_from_slice(iv);
        Self {
            aead: match suite {
                Suite::ChaCha20Poly1305 => Aead::ChaCha(key.try_into().unwrap()),
                _ => Aead::Gcm(AesGcm::new(key)),
            },
            iv: full,
            seq: 0,
            suite,
            secret: Vec::new(),
            v12: true,
        }
    }

    /// The data authenticated with a record of `len` plaintext bytes.
    fn v12_aad(&self, kind: u8, len: usize) -> Vec<u8> {
        let mut aad = self.seq.to_be_bytes().to_vec();
        aad.extend_from_slice(&[kind, 3, 3]);
        put_u16(&mut aad, len);
        aad
    }

    pub(super) fn v12_seal(&mut self, kind: u8, data: &[u8]) -> Vec<u8> {
        let aad = self.v12_aad(kind, data.len());
        let explicit = self.seq.to_be_bytes();
        // With a zero tail in `iv`, the nonce ends in the sequence number.
        let nonce = self.next_nonce();
        record(
            kind,
            &match &self.aead {
                Aead::Gcm(g) => [&explicit[..], &g.seal(&nonce, &aad, data)].concat(),
                Aead::ChaCha(k) => chacha::seal(k, &nonce, &aad, data),
            },
        )
    }

    pub(super) fn v12_open(&mut self, kind: u8, body: &[u8]) -> Result<Vec<u8>, TlsError> {
        let explicit = if matches!(self.aead, Aead::Gcm(_)) {
            8
        } else {
            0
        };
        let len = body
            .len()
            .checked_sub(explicit + 16)
            .ok_or(TlsError::Protocol("registro truncado"))?;
        let aad = self.v12_aad(kind, len);
        let mut nonce = self.next_nonce();
        let (prefix, sealed) = body.split_at(explicit);
        nonce[12 - explicit..].copy_from_slice(prefix);
        match &self.aead {
            Aead::Gcm(g) => g.open(&nonce, &aad, sealed),
            Aead::ChaCha(k) => chacha::open(k, &nonce, &aad, sealed),
        }
        .ok_or(TlsError::Protocol(
            "registro cifrado no auténtico (bad_record_mac)",
        ))
    }
}

impl<T: Transport> TlsStream<T> {
    /// Continues after a ServerHello that chose TLS 1.2. `transcript` ends
    /// with it.
    pub(super) async fn finish_v12(
        &mut self,
        config: &Config<'_>,
        client_random: &[u8; 32],
        secret: &Secret,
        hello: &[u8],
        mut transcript: Vec<u8>,
    ) -> Result<(), TlsError> {
        let step = self.step;
        let mut c = Cursor { d: &hello[4..] };
        c.u16()?;
        let server_random = c.take(32)?;
        // A server that knows 1.3 marks its random when it answers with less:
        // someone removed 1.3 from our hello (RFC 8446 §4.1.3).
        if server_random[24..31] == *b"DOWNGRD" && server_random[31] <= 1 {
            return Err(TlsError::Protocol("degradación de versión detectada"));
        }
        c.vec8()?;
        let suite = suite(c.u16()? as u16).ok_or(TlsError::Protocol("suite no ofrecida"))?;
        if c.u8()? != 0 {
            return Err(TlsError::Protocol("compresión no ofrecida"));
        }
        let mut extended = false;
        if !c.d.is_empty() {
            let mut exts = Cursor { d: c.vec16()? };
            while !exts.d.is_empty() {
                let kind = exts.u16()?;
                let mut body = Cursor { d: exts.vec16()? };
                match kind {
                    16 => {
                        let mut list = Cursor { d: body.vec16()? };
                        self.info.alpn = core::str::from_utf8(list.vec8()?).ok().map(String::from);
                    }
                    23 => extended = true,
                    _ => {}
                }
            }
        }
        self.info.suite = suite;
        self.info.v12 = true;

        let mut certs: Vec<Certificate> = Vec::new();
        let mut keys = None;
        let mut wants_certificate = false;
        loop {
            let msg = self.next_handshake().await?;
            let mut c = Cursor { d: &msg[4..] };
            match msg[0] {
                HS_CERTIFICATE if certs.is_empty() => {
                    let mut list = Cursor { d: c.vec24()? };
                    while !list.d.is_empty() {
                        let der = list.vec24()?;
                        certs.push(Certificate::parse(der).map_err(TlsError::Certificate)?);
                    }
                    self.accept_chain(&certs, config).await?;
                }
                HS_SERVER_KEY_EXCHANGE if keys.is_none() => {
                    let leaf = certs
                        .first()
                        .ok_or(TlsError::Protocol("clave del servidor sin certificado"))?;
                    if c.u8()? != 3 {
                        return Err(TlsError::Protocol("curva sin nombre"));
                    }
                    let group = c.u16()?;
                    let point = c.vec8()?;
                    let params = &msg[4..msg.len() - c.d.len()];
                    let scheme = c.u16()? as u16;
                    let sig = c.vec16()?;
                    yield_now(step).await;
                    let signed = [&client_random[..], server_random, params].concat();
                    if !verify_params(leaf.key.as_ref(), scheme, &signed, sig) {
                        return Err(TlsError::Certificate(CertError::BadSignature));
                    }
                    yield_now(step).await;
                    keys = Some(exchange(group, &secret.0, point)?);
                }
                HS_CERTIFICATE_REQUEST => wants_certificate = true,
                HS_SERVER_HELLO_DONE => {
                    transcript.extend_from_slice(&msg);
                    break;
                }
                _ => return Err(TlsError::Protocol("mensaje de handshake inesperado")),
            }
            transcript.extend_from_slice(&msg);
        }
        let (public, shared) =
            keys.ok_or(TlsError::Protocol("el servidor no envió su clave ECDHE"))?;

        let mut out = Vec::new();
        if wants_certificate {
            // We have none; the server decides whether to go on.
            let empty = message(HS_CERTIFICATE, &[0, 0, 0]);
            transcript.extend_from_slice(&empty);
            out.extend_from_slice(&record(CONTENT_HANDSHAKE, &empty));
        }
        let mut body = vec![public.len() as u8];
        body.extend_from_slice(&public);
        let key_exchange = message(HS_CLIENT_KEY_EXCHANGE, &body);
        transcript.extend_from_slice(&key_exchange);
        out.extend_from_slice(&record(CONTENT_HANDSHAKE, &key_exchange));

        let h = suite.hash();
        let master = if extended {
            let seen = h.digest(&transcript);
            prf(h, &shared, "extended master secret", &seen, 48)
        } else {
            let randoms = [&client_random[..], server_random].concat();
            prf(h, &shared, "master secret", &randoms, 48)
        };
        let key_len = suite.key_len();
        let iv_len = if suite == Suite::ChaCha20Poly1305 {
            12
        } else {
            4
        };
        let randoms = [server_random, &client_random[..]].concat();
        let block = prf(
            h,
            &master,
            "key expansion",
            &randoms,
            2 * (key_len + iv_len),
        );
        let (client_key, rest) = block.split_at(key_len);
        let (server_key, ivs) = rest.split_at(key_len);
        let (client_iv, server_iv) = ivs.split_at(iv_len);

        let done = prf(h, &master, "client finished", &h.digest(&transcript), 12);
        let finished = message(HS_FINISHED, &done);
        transcript.extend_from_slice(&finished);
        out.extend_from_slice(&record(CONTENT_CCS, &[1]));
        let mut write = Protection::v12(suite, client_key, client_iv);
        out.extend_from_slice(&write.v12_seal(CONTENT_HANDSHAKE, &finished));
        self.write_prot = Some(write);
        // In force from the server's ChangeCipherSpec on.
        self.next_read = Some(Protection::v12(suite, server_key, server_iv));
        send(&mut self.io, &out, step, || {})
            .await
            .map_err(TlsError::Io)?;

        let msg = self.next_handshake().await?;
        let expected = prf(h, &master, "server finished", &h.digest(&transcript), 12);
        if msg[0] != HS_FINISHED || self.read_prot.is_none() || !crate::ct_eq(&expected, &msg[4..])
        {
            return Err(TlsError::Protocol("Finished del servidor incorrecto"));
        }
        Ok(())
    }

    /// Handshake messages after the handshake: only a request to renegotiate,
    /// which a client may ignore.
    pub(super) fn v12_message(kind: u8) -> Result<(), TlsError> {
        if kind == HS_HELLO_REQUEST {
            return Ok(());
        }
        Err(TlsError::Protocol("mensaje de handshake inesperado"))
    }
}
