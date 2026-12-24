//! `conectar` arguments, `known_hosts` and OpenSSH private key files.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_net::ed25519;
use iron_net::x509::base64_decode;

use crate::ssh::Reader;

#[derive(Debug, Default, PartialEq)]
pub struct SshArgs {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub identity: Option<String>,
    /// Remote command; empty asks for a shell.
    pub command: String,
}

pub const SSH_USAGE: &str =
    "uso: conectar [-p puerto] [-i clave] [-l usuario] [usuario@]host [orden...]";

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
// shortcut: hashed and wildcard host names are not matched; add HMAC-SHA1
// matching if files from other systems need to be reused.
fn entries<'a>(file: &'a str, name: &str) -> impl Iterator<Item = (&'a str, &'a str, Vec<u8>)> {
    file.lines().filter_map(move |line| {
        let mut words = line.split_ascii_whitespace();
        let mut first = words.next()?;
        let mut marker = "";
        if first.starts_with('@') {
            marker = first;
            first = words.next()?;
        }
        if first.starts_with('#') || !first.split(',').any(|h| h.eq_ignore_ascii_case(name)) {
            return None;
        }
        let kind = words.next()?;
        Some((marker, kind, base64_decode(words.next()?)?))
    })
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

/// The seed of an unencrypted `openssh-key-v1` Ed25519 key.
pub fn parse_private_key(text: &str) -> Result<[u8; 32], &'static str> {
    const BAD: &str = "fichero de clave dañado";
    let body = text
        .split_once("-----BEGIN OPENSSH PRIVATE KEY-----")
        .and_then(|(_, r)| r.split_once("-----END OPENSSH PRIVATE KEY-----"))
        .ok_or("no es una clave privada OpenSSH")?
        .0;
    let mut data = base64_decode(body).ok_or(BAD)?;
    let seed = (|| {
        let rest = data.strip_prefix(b"openssh-key-v1\0").ok_or(BAD)?;
        let mut r = Reader(rest);
        if r.string().ok_or(BAD)? != b"none" || r.string().ok_or(BAD)? != b"none" {
            return Err("la clave está cifrada con contraseña (no admitido)");
        }
        r.string().ok_or(BAD)?;
        if r.u32().ok_or(BAD)? != 1 {
            return Err(BAD);
        }
        r.string().ok_or(BAD)?;
        let mut p = Reader(r.string().ok_or(BAD)?);
        if p.u32().ok_or(BAD)? != p.u32().ok_or(BAD)? {
            return Err(BAD);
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
    core::hint::black_box(&data);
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
            assert!(parse_private_key(text).is_err());
        }
    }
}
