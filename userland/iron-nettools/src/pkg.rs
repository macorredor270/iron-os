//! `instalar`: package and index formats, checks and the install transaction.
//! The filesystem is a trait so hostile cases are tested on the host.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_net::sha2::{Hash, Sha256};
use iron_net::x509::base64_decode;
use iron_net::{ed25519, hex};

use iron_net::inflate::inflate_gzip;

type Result<T> = core::result::Result<T, String>;

/// Largest package file and largest content once decompressed.
pub const MAX_PACKED: usize = 64 << 20;
pub const MAX_UNPACKED: usize = 192 << 20;
pub const PREFIX: &str = "/usr/local";
const DB: &str = "/var/lib/iron/paquetes";

#[derive(Debug, PartialEq)]
pub enum Kind {
    File,
    Dir,
    Other,
}

/// Paths are absolute; `kind` must not follow symlinks.
pub trait Fs {
    fn kind(&mut self, path: &str) -> Result<Option<Kind>>;
    fn read(&mut self, path: &str) -> Result<Vec<u8>>;
    /// Fails if `path` exists.
    fn create(&mut self, path: &str, data: &[u8], mode: u32) -> Result<()>;
    fn mkdir(&mut self, path: &str) -> Result<()>;
    fn rename(&mut self, from: &str, to: &str) -> Result<()>;
    fn unlink(&mut self, path: &str) -> Result<()>;
    /// Removes an empty directory.
    fn rmdir(&mut self, path: &str) -> Result<()>;
    fn list(&mut self, path: &str) -> Result<Vec<String>>;
}

#[derive(Debug, Clone)]
pub struct File {
    pub sha256: String,
    pub mode: u32,
    pub path: String,
}

#[derive(Debug, Clone, Default)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub arch: String,
    pub description: String,
    pub files: Vec<File>,
}

pub fn valid_name(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && !s.starts_with(['.', '-'])
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+._-".contains(&b))
}

/// A relative path that cannot leave the directory it is joined to.
fn valid_path(p: &str) -> bool {
    p.len() <= 512
        && !p.chars().any(char::is_control)
        && p.split('/')
            .all(|c| !matches!(c, "" | "." | "..") && c.len() <= 255)
}

pub fn parse_manifest(text: &str) -> Result<Manifest> {
    let mut m = Manifest::default();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let bad = || format!("línea no válida en PAQUETE: {line:?}");
        let (key, value) = line.split_once(' ').ok_or_else(bad)?;
        match key {
            "nombre" => m.name = value.to_string(),
            "version" => m.version = value.to_string(),
            "arch" => m.arch = value.to_string(),
            "descripcion" => m.description = value.to_string(),
            "fichero" => {
                let mut words = value.splitn(3, ' ');
                let sha256 = words.next().ok_or_else(bad)?.to_string();
                let mode = words.next().and_then(|w| u32::from_str_radix(w, 8).ok());
                let mode = mode.ok_or_else(bad)?;
                let path = words.next().ok_or_else(bad)?.to_string();
                if mode & !0o777 != 0 {
                    return Err(format!("permisos no admitidos (setuid): {path}"));
                }
                if !valid_path(&path) || path == "PAQUETE" {
                    return Err(format!("ruta no admitida: {path}"));
                }
                if m.files.iter().any(|f| f.path == path) {
                    return Err(format!("ruta repetida: {path}"));
                }
                m.files.push(File { sha256, mode, path });
            }
            _ => return Err(bad()),
        }
        if m.files.len() > 20_000 {
            return Err("demasiados ficheros".to_string());
        }
    }
    if !valid_name(&m.name) || m.version.is_empty() || m.arch.is_empty() {
        return Err("PAQUETE sin nombre, versión o arquitectura válidos".to_string());
    }
    Ok(m)
}

fn field(b: &[u8]) -> &[u8] {
    b.split(|c| *c == 0).next().unwrap_or_default()
}

fn octal(b: &[u8]) -> Option<usize> {
    let s = core::str::from_utf8(field(b)).ok()?.trim();
    usize::from_str_radix(s, 8).ok()
}

/// Regular members of a ustar archive; links, devices and directories are refused.
fn untar(tar: &[u8]) -> Result<Vec<(String, &[u8])>> {
    let bad = || "archivo tar dañado".to_string();
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let h = tar.get(at..at + 512).ok_or_else(bad)?;
        if h.iter().all(|b| *b == 0) {
            return Ok(out);
        }
        let sum: usize = h
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    *b as usize
                }
            })
            .sum();
        if &h[257..262] != b"ustar" || octal(&h[148..156]) != Some(sum) {
            return Err(bad());
        }
        let text = |b| core::str::from_utf8(field(b)).map_err(|_| bad());
        let (dir, base) = (text(&h[345..500])?, text(&h[..100])?);
        let name = if dir.is_empty() {
            base.to_string()
        } else {
            format!("{dir}/{base}")
        };
        if !matches!(h[156], 0 | b'0') {
            return Err(format!(
                "tipo de fichero no admitido (enlace o especial): {name}"
            ));
        }
        let size = octal(&h[124..136])
            .filter(|s| *s <= MAX_UNPACKED)
            .ok_or_else(bad)?;
        at += 512;
        let data = tar.get(at..at + size).ok_or_else(bad)?;
        at += size.div_ceil(512) * 512;
        out.push((name, data));
    }
}

pub fn unpack(packed: &[u8]) -> Result<Vec<u8>> {
    inflate_gzip(packed, MAX_UNPACKED)
        .map_err(|_| "paquete dañado, cortado o demasiado grande".to_string())
}

/// Manifest and file contents, every hash checked.
pub fn parse_package<'a>(tar: &'a [u8], arch: &str) -> Result<(Manifest, Vec<&'a [u8]>)> {
    let members = untar(tar)?;
    let (first, rest) = members.split_first().ok_or("paquete vacío")?;
    if first.0 != "PAQUETE" {
        return Err("el primer fichero no es PAQUETE".to_string());
    }
    let text = core::str::from_utf8(first.1).map_err(|_| "PAQUETE no es texto")?;
    let m = parse_manifest(text)?;
    if m.arch != arch && m.arch != "any" {
        return Err(format!(
            "el paquete es para {}, este sistema es {arch}",
            m.arch
        ));
    }
    if rest.len() != m.files.len() {
        return Err("el contenido no coincide con la lista de PAQUETE".to_string());
    }
    let mut data = Vec::new();
    for f in &m.files {
        let (_, bytes) = rest
            .iter()
            .find(|(n, _)| *n == f.path)
            .ok_or_else(|| format!("falta {}", f.path))?;
        if hex(&Sha256::digest(bytes)) != f.sha256 {
            return Err(format!("suma sha256 incorrecta: {}", f.path));
        }
        data.push(*bytes);
    }
    Ok((m, data))
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub version: String,
    pub arch: String,
    pub size: usize,
    pub sha256: String,
    pub file: String,
}

/// The raw key of a PEM `PUBLIC KEY` holding Ed25519.
pub fn parse_public_key(pem: &str) -> Option<[u8; 32]> {
    let body = pem
        .split_once("-----BEGIN PUBLIC KEY-----")?
        .1
        .split_once("-----END PUBLIC KEY-----")?
        .0;
    let der = base64_decode(body)?;
    let key = der.strip_prefix(&[0x30, 0x2a, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 3, 0x21, 0][..])?;
    key.try_into().ok()
}

/// Checks the signature before reading a single line.
pub fn parse_index(text: &[u8], signature: &[u8], keys: &[[u8; 32]]) -> Result<Vec<Entry>> {
    if !keys.iter().any(|k| ed25519::verify(k, text, signature)) {
        return Err("índice sin firma válida de una clave de confianza".to_string());
    }
    let text = core::str::from_utf8(text).map_err(|_| "índice no válido")?;
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|line| {
            let w: Vec<&str> = line.split(' ').collect();
            match w.as_slice() {
                ["paquete", name, version, arch, size, sha256, file]
                    if valid_name(name) && valid_path(file) && !file.contains(['/', '?', '#']) =>
                {
                    Ok(Entry {
                        name: name.to_string(),
                        version: version.to_string(),
                        arch: arch.to_string(),
                        size: size.parse().map_err(|_| "tamaño no válido")?,
                        sha256: sha256.to_string(),
                        file: file.to_string(),
                    })
                }
                _ => Err(format!("línea no válida en el índice: {line:?}")),
            }
        })
        .collect()
}

pub fn check_download(e: &Entry, data: &[u8]) -> Result<()> {
    if data.len() != e.size || hex(&Sha256::digest(data)) != e.sha256 {
        return Err(format!(
            "{}: tamaño o suma distintos de los del índice",
            e.file
        ));
    }
    Ok(())
}

/// Compares versions with digit runs taken as numbers.
pub fn newer(a: &str, b: &str) -> bool {
    fn parts(v: &str) -> impl Iterator<Item = (u64, &str)> {
        v.split(['.', '-', '_', '+', ':']).map(|p| {
            let end = p.find(|c: char| !c.is_ascii_digit()).unwrap_or(p.len());
            (p[..end].parse().unwrap_or(0), &p[end..])
        })
    }
    parts(a).gt(parts(b))
}

pub fn installed(fs: &mut dyn Fs, root: &str) -> Result<Vec<Manifest>> {
    let db = format!("{root}{DB}");
    if fs.kind(&db)?.is_none() {
        return Ok(Vec::new());
    }
    let mut names = fs.list(&db)?;
    names.sort();
    names
        .iter()
        .filter(|n| valid_name(n))
        .map(|n| {
            let data = fs.read(&format!("{db}/{n}"))?;
            parse_manifest(&String::from_utf8_lossy(&data))
        })
        .collect()
}

/// `mkdir -p`; refuses a symlink or file in the way below `base`.
fn make_dirs(fs: &mut dyn Fs, base: &str, dir: &str, made: &mut Vec<String>) -> Result<()> {
    let mut path = base.to_string();
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        path.push('/');
        path.push_str(part);
        match fs.kind(&path)? {
            Some(Kind::Dir) => {}
            None => {
                fs.mkdir(&path)?;
                made.push(path.clone());
            }
            Some(_) => return Err(format!("{path} no es un directorio")),
        }
    }
    Ok(())
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(p, _)| p)
}

fn text_of(m: &Manifest) -> String {
    let mut s = format!(
        "nombre {}\nversion {}\narch {}\ndescripcion {}\n",
        m.name, m.version, m.arch, m.description
    );
    for f in &m.files {
        s.push_str(&format!("fichero {} {:o} {}\n", f.sha256, f.mode, f.path));
    }
    s
}

/// Installs or replaces a package; on any failure the system is left as it was.
pub fn install(fs: &mut dyn Fs, root: &str, m: &Manifest, data: &[&[u8]]) -> Result<()> {
    let prefix = format!("{root}{PREFIX}");
    let all = installed(fs, root)?;
    let old = all.iter().find(|p| p.name == m.name);
    for f in &m.files {
        if let Some(other) = all
            .iter()
            .find(|p| p.name != m.name && p.files.iter().any(|o| o.path == f.path))
        {
            return Err(format!("{} pertenece al paquete {}", f.path, other.name));
        }
        let ours = old.is_some_and(|p| p.files.iter().any(|o| o.path == f.path));
        let kind = fs.kind(&format!("{prefix}/{}", f.path))?;
        if kind.is_some() && (!ours || kind == Some(Kind::Dir)) {
            return Err(format!("{PREFIX}/{} ya existe", f.path));
        }
    }

    let stage = format!("{prefix}/.instalar-tmp");
    let db = format!("{root}{DB}");
    let mut dirs = Vec::new();
    // Files put in the staging directory, and (target, backup) pairs moved.
    let mut temps = Vec::new();
    let mut moved: Vec<(String, Option<String>)> = Vec::new();
    let result = (|| {
        make_dirs(fs, root, PREFIX, &mut dirs)?;
        // Leftovers of an interrupted run would block `create`.
        if fs.kind(&stage)?.is_some() {
            for name in fs.list(&stage)? {
                fs.unlink(&format!("{stage}/{name}"))?;
            }
        }
        make_dirs(fs, &prefix, ".instalar-tmp", &mut dirs)?;
        for (i, (f, bytes)) in m.files.iter().zip(data).enumerate() {
            let temp = format!("{stage}/{i}");
            temps.push(temp.clone());
            fs.create(&temp, bytes, f.mode)?;
        }
        for (i, f) in m.files.iter().enumerate() {
            make_dirs(fs, &prefix, parent(&f.path), &mut dirs)?;
            let target = format!("{prefix}/{}", f.path);
            let backup = match fs.kind(&target)? {
                Some(_) => {
                    let backup = format!("{stage}/old{i}");
                    fs.rename(&target, &backup)?;
                    Some(backup)
                }
                None => None,
            };
            moved.push((target.clone(), backup));
            fs.rename(&temps[i], &target)?;
        }
        make_dirs(fs, root, DB, &mut Vec::new())?;
        let new = format!("{db}/.nuevo");
        if fs.kind(&new)?.is_some() {
            fs.unlink(&new)?;
        }
        fs.create(&new, text_of(m).as_bytes(), 0o644)?;
        fs.rename(&new, &format!("{db}/{}", m.name))
    })();

    if result.is_err() {
        for (target, backup) in moved.iter().rev() {
            let _ = fs.unlink(target);
            if let Some(backup) = backup {
                let _ = fs.rename(backup, target);
            }
        }
    } else {
        for (_, backup) in &moved {
            if let Some(backup) = backup {
                let _ = fs.unlink(backup);
            }
        }
        if let Some(old) = old {
            for f in &old.files {
                if !m.files.iter().any(|n| n.path == f.path) {
                    delete(fs, &prefix, &f.path);
                }
            }
        }
    }
    for temp in &temps {
        let _ = fs.unlink(temp);
    }
    let _ = fs.rmdir(&stage);
    if result.is_err() {
        for dir in dirs.iter().rev() {
            let _ = fs.rmdir(dir);
        }
    }
    result
}

/// Removes a file and the directories it leaves empty, keeping the prefix.
fn delete(fs: &mut dyn Fs, prefix: &str, path: &str) {
    let _ = fs.unlink(&format!("{prefix}/{path}"));
    let mut dir = parent(path);
    while !dir.is_empty() && fs.rmdir(&format!("{prefix}/{dir}")).is_ok() {
        dir = parent(dir);
    }
}

pub fn remove(fs: &mut dyn Fs, root: &str, name: &str) -> Result<()> {
    let all = installed(fs, root)?;
    let m = all
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("{name} no está instalado"))?;
    for f in &m.files {
        delete(fs, &format!("{root}{PREFIX}"), &f.path);
    }
    fs.unlink(&format!("{root}{DB}/{name}"))
}

#[cfg(test)]
#[path = "pkg_tests.rs"]
mod tests;
