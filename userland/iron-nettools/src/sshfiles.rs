//! `conectar` arguments, `known_hosts` and OpenSSH private key files.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_net::aes::Aes;
use iron_net::ed25519;
use iron_net::hmac::Hmac;
use iron_net::x509::base64_decode;

use crate::bcrypt::{self, Sha1};
use crate::ssh::{Reader, ctr_xor};

#[derive(Debug, Default, PartialEq)]
pub struct SshArgs {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub identity: Option<String>,
    /// Remote command; empty asks for a shell.
    pub command: String,
    pub forwards: Vec<Forward>,
    /// `-N`: only forward.
    pub no_session: bool,
}

/// `-L [bind:]port:host:hostport`.
#[derive(Debug, PartialEq)]
pub struct Forward {
    pub bind: String,
    pub port: u16,
    pub host: String,
    pub host_port: u16,
}

fn parse_forward(text: &str) -> Option<Forward> {
    let mut parts: Vec<&str> = text.rsplitn(4, ':').collect();
    parts.reverse();
    let (bind, rest) = match parts.len() {
        4 => (parts[0], &parts[1..]),
        3 => ("127.0.0.1", &parts[..]),
        _ => return None,
    };
    let port = |p: &str| p.parse().ok().filter(|p| *p != 0);
    (!rest[1].is_empty()).then_some(Forward {
        bind: bind.to_string(),
        port: port(rest[0])?,
        host: rest[1].to_string(),
        host_port: port(rest[2])?,
    })
}

pub const SSH_USAGE: &str = "uso: conectar [-p puerto] [-i clave] [-l usuario] [-L puerto:host:puerto] [-N] [usuario@]host [orden...]";

pub fn parse_ssh_args(args: &[&str]) -> Result<SshArgs, String> {
    let mut out = SshArgs {
        port: 22,
        ..SshArgs::default()
    };
    let mut it = args.iter();
    while let Some(&a) = it.next() {
        if !out.host.is_empty() {
            if !out.command.is_empty() {
                out.command.push(' ');
            }
            out.command.push_str(a);
            continue;
        }
        let Some(flag) = a.strip_prefix('-') else {
            let (user, host) = match a.rsplit_once('@') {
                Some((u, h)) => (Some(u), h),
                None => (None, a),
            };
            if host.is_empty() || user == Some("") {
                return Err(SSH_USAGE.to_string());
            }
            out.host = host.to_string();
            if let Some(u) = user {
                out.user = Some(u.to_string());
            }
            continue;
        };
        let mut chars = flag.chars();
        let name = chars.next().ok_or(SSH_USAGE)?;
        let inline = chars.as_str();
        if name == 'N' && inline.is_empty() {
            out.no_session = true;
            continue;
        }
        let value = if inline.is_empty() {
            *it.next().ok_or(SSH_USAGE)?
        } else {
            inline
        };
        match name {
            'p' => {
                out.port = value
                    .parse()
                    .ok()
                    .filter(|p| *p != 0)
                    .ok_or("puerto no válido")?
            }
            'i' => out.identity = Some(value.to_string()),
            'l' => out.user = Some(value.to_string()),
            'L' => out
                .forwards
                .push(parse_forward(value).ok_or("-L: se espera puerto:host:puerto")?),
            _ => return Err(format!("opción desconocida -{name}\n{SSH_USAGE}")),
        }
    }
    if out.host.is_empty() {
        return Err(SSH_USAGE.to_string());
    }
    Ok(out)
}

/// The name a server has in `known_hosts`.
pub fn host_entry(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_string()
    } else {
        format!("[{host}]:{port}")
    }
}

#[derive(Debug, PartialEq)]
pub enum Known {
    Match,
    /// No key recorded for this host: ask.
    Unknown,
    /// A different (or revoked) key is recorded: never connect.
    Changed,
}

/// Key types recorded for `name`, to prefer them in the negotiation.
pub fn known_types<'a>(file: &'a str, name: &str) -> Vec<&'a str> {
    entries(file, name).map(|(_, kind, _)| kind).collect()
}

/// (marker, type, key blob) of each line naming `name`.
// shortcut: wildcard host names are not matched; add them if files written by
// hand need to be reused.
fn entries<'a>(file: &'a str, name: &str) -> impl Iterator<Item = (&'a str, &'a str, Vec<u8>)> {
    file.lines().filter_map(move |line| {
        let mut words = line.split_ascii_whitespace();
        let mut first = words.next()?;
        let mut marker = "";
        if first.starts_with('@') {
            marker = first;
            first = words.next()?;
        }
        if first.starts_with('#') || !names(first, name) {
            return None;
        }
        let kind = words.next()?;
        Some((marker, kind, base64_decode(words.next()?)?))
    })
}

/// Whether the first field of a line names `name`, in clear or hashed.
fn names(field: &str, name: &str) -> bool {
    let Some(hashed) = field.strip_prefix("|1|") else {
        return field.split(',').any(|h| h.eq_ignore_ascii_case(name));
    };
    let Some((salt, hash)) = hashed.split_once('|') else {
        return false;
    };
    match (base64_decode(salt), base64_decode(hash)) {
        (Some(salt), Some(hash)) => {
            Hmac::<Sha1>::mac(&salt, name.to_ascii_lowercase().as_bytes()) == hash
        }
        _ => false,
    }
}

pub fn check_known(file: &str, name: &str, blob: &[u8]) -> Known {
    let mut result = Known::Unknown;
    for (marker, _, key) in entries(file, name) {
        match (marker, key == blob) {
            ("@revoked", true) => return Known::Changed,
            ("", true) => result = Known::Match,
            ("", false) if result == Known::Unknown => result = Known::Changed,
            _ => {}
        }
    }
    result
}

pub fn base64_encode(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            s.push(if i <= c.len() {
                A[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    s
}

pub const WRONG_PASSPHRASE: &str = "contraseña de la clave incorrecta";
pub const NEEDS_PASSPHRASE: &str = "la clave está cifrada";

/// The seed of an `openssh-key-v1` Ed25519 key.
pub fn parse_private_key(text: &str, passphrase: Option<&[u8]>) -> Result<[u8; 32], &'static str> {
    const BAD: &str = "fichero de clave dañado";
    let body = text
        .split_once("-----BEGIN OPENSSH PRIVATE KEY-----")
        .and_then(|(_, r)| r.split_once("-----END OPENSSH PRIVATE KEY-----"))
        .ok_or("no es una clave privada OpenSSH")?
        .0;
    let mut data = base64_decode(body).ok_or(BAD)?;
    let mut plain = Vec::new();
    let seed = (|| {
        let rest = data.strip_prefix(b"openssh-key-v1\0").ok_or(BAD)?;
        let mut r = Reader(rest);
        let cipher = r.string().ok_or(BAD)?;
        let kdf = r.string().ok_or(BAD)?;
        let options = r.string().ok_or(BAD)?;
        if r.u32().ok_or(BAD)? != 1 {
            return Err(BAD);
        }
        r.string().ok_or(BAD)?;
        plain = r.string().ok_or(BAD)?.to_vec();
        let encrypted = cipher != b"none";
        if encrypted {
            let key_len = match cipher {
                b"aes256-ctr" => 32,
                b"aes128-ctr" => 16,
                _ => return Err("cifrado de clave no admitido"),
            };
            let password = passphrase.ok_or(NEEDS_PASSPHRASE)?;
            let mut o = Reader(options);
            let salt = o.string().filter(|s| !s.is_empty()).ok_or(BAD)?;
            let rounds = o.u32().filter(|r| (1..=1024).contains(r)).ok_or(BAD)?;
            if kdf != b"bcrypt" {
                return Err(BAD);
            }
            let mut key = [0u8; 48];
            let key = &mut key[..key_len + 16];
            bcrypt::pbkdf(password, salt, rounds, key);
            let mut iv = [0u8; 16];
            iv.copy_from_slice(&key[key_len..]);
            ctr_xor(
                &Aes::new(&key[..key_len]),
                &mut u128::from_be_bytes(iv),
                &mut plain,
            );
            key.fill(0);
            core::hint::black_box(&key);
        }
        let mut p = Reader(&plain);
        if p.u32().ok_or(BAD)? != p.u32().ok_or(BAD)? {
            return Err(if encrypted { WRONG_PASSPHRASE } else { BAD });
        }
        if p.string().ok_or(BAD)? != b"ssh-ed25519" {
            return Err("solo se admiten claves ed25519");
        }
        let public = p.string().ok_or(BAD)?;
        let secret = p.string().ok_or(BAD)?;
        let seed: [u8; 32] = secret
            .get(..32)
            .and_then(|s| s.try_into().ok())
            .ok_or(BAD)?;
        if ed25519::public_key(&seed)[..] != *public {
            return Err(BAD);
        }
        Ok(seed)
    })();
    data.fill(0);
    plain.fill(0);
    core::hint::black_box((&data, &plain));
    seed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let a = parse_ssh_args(&["-p2222", "-i", "k", "ana@h", "ls", "-l"]).unwrap();
        assert_eq!(
            (a.port, a.command.as_str(), a.host.as_str()),
            (2222, "ls -l", "h")
        );
        assert_eq!(
            (a.user.as_deref(), a.identity.as_deref()),
            (Some("ana"), Some("k"))
        );
        for bad in [
            &[][..],
            &["-p"],
            &["-p", "0", "h"],
            &["-z", "1", "h"],
            &["-", "h"],
            &["@h"],
            &["u@"],
        ] {
            assert!(parse_ssh_args(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn known_hosts() {
        let file = format!(
            "# c\n[h]:2222,other ssh-ed25519 {}\nbroken\nh ssh-ed25519 !!\n",
            base64_encode(b"key1")
        );
        assert_eq!(
            check_known(&file, &host_entry("h", 2222), b"key1"),
            Known::Match
        );
        assert_eq!(check_known(&file, "[h]:2222", b"key2"), Known::Changed);
        assert_eq!(check_known(&file, "h", b"key1"), Known::Unknown);
        let revoked = format!("@revoked h t {}", base64_encode(b"k"));
        assert_eq!(check_known(&revoked, "h", b"k"), Known::Changed);
    }

    #[test]
    fn bad_keys() {
        for text in [
            "",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----",
        ] {
            assert!(parse_private_key(text, None).is_err());
        }
    }

    #[test]
    fn hashed_hosts_and_forwards() {
        let salt = [7u8; 20];
        let hash = Hmac::<Sha1>::mac(&salt, b"[h]:2222");
        let file = format!(
            "|1|{}|{} ssh-ed25519 {}\n",
            base64_encode(&salt),
            base64_encode(&hash),
            base64_encode(b"k")
        );
        assert_eq!(check_known(&file, "[h]:2222", b"k"), Known::Match);
        assert_eq!(check_known(&file, "[h]:2222", b"j"), Known::Changed);
        assert_eq!(check_known(&file, "h", b"k"), Known::Unknown);
        let a = parse_ssh_args(&["-N", "-L", "8080:db:80", "-L0.0.0.0:1:x:2", "h"]).unwrap();
        assert!(a.no_session);
        assert_eq!(
            (a.forwards[0].bind.as_str(), a.forwards[0].port),
            ("127.0.0.1", 8080)
        );
        assert_eq!(
            (a.forwards[1].bind.as_str(), a.forwards[1].host_port),
            ("0.0.0.0", 2)
        );
        for bad in ["80", "0:h:1", "1::2", "1:h:x"] {
            assert!(parse_ssh_args(&["-L", bad, "h"]).is_err(), "{bad}");
        }
    }

    /// Against a key protected by the host's own `ssh-keygen`.
    #[test]
    fn protected_key() {
        let dir = std::env::temp_dir().join(format!("iron-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("k");
        let made = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "secreta", "-a", "4", "-f"])
            .arg(&path)
            .status();
        if made.is_ok_and(|s| s.success()) {
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(parse_private_key(&text, None), Err(NEEDS_PASSPHRASE));
            assert_eq!(
                parse_private_key(&text, Some(b"mal")),
                Err(WRONG_PASSPHRASE)
            );
            let seed = parse_private_key(&text, Some(b"secreta")).unwrap();
            let public = std::fs::read_to_string(dir.join("k.pub")).unwrap();
            let blob = base64_decode(public.split(' ').nth(1).unwrap()).unwrap();
            assert!(blob.ends_with(&ed25519::public_key(&seed)));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
