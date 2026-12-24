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
/// Where packages live. `prefix` and `db` hang from `base`.
pub struct Layout {
    pub base: String,
    pub prefix: &'static str,
    pub db: &'static str,
}

impl Layout {
    /// In memory under `/usr/local`, or on the disk mounted at `/mnt`.
    pub fn new(root: &str, disk: bool) -> Self {
        let (mount, prefix, db) = if disk {
            ("/mnt", "/iron/local", "/iron/paquetes")
        } else {
            ("", "/usr/local", "/var/lib/iron/paquetes")
        };
        Layout {
            base: format!("{root}{mount}"),
            prefix,
            db,
        }
    }
}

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
    /// Makes what is below the directory `path` durable.
    fn sync(&mut self, _path: &str) -> Result<()> {
        Ok(())
    }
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
    pub needs: Vec<String>,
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
            "necesita" => m.needs = parse_needs(value, ' ')?,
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

fn parse_needs(list: &str, separator: char) -> Result<Vec<String>> {
    list.split(separator)
        .filter(|n| !n.is_empty())
        .map(|n| match valid_name(n) {
            true => Ok(n.to_string()),
            false => Err(format!("dependencia no válida: {n:?}")),
        })
        .collect()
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
    pub needs: Vec<String>,
}

#[derive(Debug)]
pub struct Index {
    /// Seconds since 1970 after which the index is refused.
    pub expires: i64,
    pub entries: Vec<Entry>,
}

/// Before this the clock cannot be right (2026-01-01).
const EARLIEST_NOW: i64 = 1_767_225_600;

/// An old but validly signed index must not be replayed for ever.
pub fn check_fresh(index: &Index, now: Option<i64>) -> Result<()> {
    match now {
        Some(now) if now < EARLIEST_NOW => Err("el reloj no está en hora: no se puede comprobar la caducidad del índice (--ignorar-caducidad)".to_string()),
        None => Err("no hay reloj: no se puede comprobar la caducidad del índice (--ignorar-caducidad)".to_string()),
        Some(now) if now > index.expires => Err("el índice está caducado: hay que volver a firmarlo (--ignorar-caducidad)".to_string()),
        Some(_) => Ok(()),
    }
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
pub fn parse_index(text: &[u8], signature: &[u8], keys: &[[u8; 32]]) -> Result<Index> {
    if !keys.iter().any(|k| ed25519::verify(k, text, signature)) {
        return Err("índice sin firma válida de una clave de confianza".to_string());
    }
    let text = core::str::from_utf8(text).map_err(|_| "índice no válido")?;
    let mut expires = None;
    let mut entries = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let bad = || format!("línea no válida en el índice: {line:?}");
        let w: Vec<&str> = line.split(' ').collect();
        match w.as_slice() {
            ["caduca", when] => expires = Some(when.parse().map_err(|_| bad())?),
            [
                "paquete",
                name,
                version,
                arch,
                size,
                sha256,
                file,
                needs @ ..,
            ] if needs.len() <= 1
                && valid_name(name)
                && valid_path(file)
                && !file.contains(['/', '?', '#']) =>
            {
                entries.push(Entry {
                    name: name.to_string(),
                    version: version.to_string(),
                    arch: arch.to_string(),
                    size: size.parse().map_err(|_| bad())?,
                    sha256: sha256.to_string(),
                    file: file.to_string(),
                    needs: parse_needs(needs.first().copied().unwrap_or(""), ',')?,
                });
            }
            _ => return Err(bad()),
        }
    }
    let expires = expires.ok_or("el índice no tiene fecha de caducidad")?;
    Ok(Index { expires, entries })
}

/// What to install for `name`, dependencies first. `best` picks the candidate
/// for a name; installed dependencies are left as they are.
pub fn resolve<'a>(
    name: &str,
    installed: &[Manifest],
    best: &dyn Fn(&str) -> Option<&'a Entry>,
) -> Result<Vec<&'a Entry>> {
    fn visit<'a>(
        name: &str,
        installed: &[Manifest],
        best: &dyn Fn(&str) -> Option<&'a Entry>,
        path: &mut Vec<String>,
        out: &mut Vec<&'a Entry>,
    ) -> Result<()> {
        if path.iter().any(|p| p == name) {
            return Err(format!(
                "dependencias en círculo: {} -> {name}",
                path.join(" -> ")
            ));
        }
        if path.len() > 32 {
            return Err("demasiadas dependencias encadenadas".to_string());
        }
        let wanted = path.is_empty();
        if out.iter().any(|e| e.name == name)
            || (!wanted && installed.iter().any(|m| m.name == name))
        {
            return Ok(());
        }
        let entry = best(name).ok_or_else(|| format!("{name}: no está en los repositorios"))?;
        path.push(name.to_string());
        for need in &entry.needs {
            visit(need, installed, best, path, out)?;
        }
        path.pop();
        out.push(entry);
        Ok(())
    }
    let mut out = Vec::new();
    visit(name, installed, best, &mut Vec::new(), &mut out)?;
    Ok(out)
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

pub fn installed(fs: &mut dyn Fs, at: &Layout) -> Result<Vec<Manifest>> {
    let db = format!("{}{}", at.base, at.db);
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
    if !m.needs.is_empty() {
        s.push_str(&format!("necesita {}\n", m.needs.join(" ")));
    }
    for f in &m.files {
        s.push_str(&format!("fichero {} {:o} {}\n", f.sha256, f.mode, f.path));
    }
    s
}

/// Replaces `path` with `data` through a synced temporary file.
fn write_atomic(fs: &mut dyn Fs, path: &str, data: &[u8]) -> Result<()> {
    let temp = format!("{path}.tmp");
    if fs.kind(&temp)?.is_some() {
        fs.unlink(&temp)?;
    }
    fs.create(&temp, data, 0o644)?;
    fs.rename(&temp, path)?;
    fs.sync(parent(path))
}

fn clear_stage(fs: &mut dyn Fs, stage: &str) -> Result<()> {
    if fs.kind(stage)?.is_some() {
        for name in fs.list(stage)? {
            fs.unlink(&format!("{stage}/{name}"))?;
        }
        fs.rmdir(stage)?;
    }
    Ok(())
}

/// Installs or replaces a package; on any failure the system is left as it
/// was. `db/.pendiente` marks an install that `recover` must finish.
pub fn install(fs: &mut dyn Fs, at: &Layout, m: &Manifest, data: &[&[u8]]) -> Result<()> {
    let prefix = format!("{}{}", at.base, at.prefix);
    let all = installed(fs, at)?;
    let old = all.iter().find(|p| p.name == m.name);
    if let Some(need) = m.needs.iter().find(|n| !all.iter().any(|p| &p.name == *n)) {
        return Err(format!("{} necesita {need}, que no está instalado", m.name));
    }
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
            return Err(format!("{}/{} ya existe", at.prefix, f.path));
        }
    }

    let stage = format!("{prefix}/.instalar-tmp");
    let db = format!("{}{}", at.base, at.db);
    let pending = format!("{db}/.pendiente");
    let mut dirs = Vec::new();
    // (target, backup) pairs moved.
    let mut moved: Vec<(String, Option<String>)> = Vec::new();
    let result = (|| {
        make_dirs(fs, &at.base, at.prefix, &mut dirs)?;
        clear_stage(fs, &stage)?;
        make_dirs(fs, &prefix, ".instalar-tmp", &mut dirs)?;
        for (i, (f, bytes)) in m.files.iter().zip(data).enumerate() {
            fs.create(&format!("{stage}/{i}"), bytes, f.mode)?;
        }
        fs.sync(&stage)?;
        make_dirs(fs, &at.base, at.db, &mut Vec::new())?;
        write_atomic(fs, &pending, text_of(m).as_bytes())?;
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
            fs.rename(&format!("{stage}/{i}"), &target)?;
        }
        fs.sync(&prefix)?;
        fs.rename(&pending, &format!("{db}/{}", m.name))?;
        fs.sync(&db)
    })();

    if result.is_err() {
        for (target, backup) in moved.iter().rev() {
            let _ = fs.unlink(target);
            if let Some(backup) = backup {
                let _ = fs.rename(backup, target);
            }
        }
        let _ = fs.unlink(&pending);
    } else if let Some(old) = old {
        for f in &old.files {
            if !m.files.iter().any(|n| n.path == f.path) {
                delete(fs, &prefix, &f.path);
            }
        }
    }
    let _ = clear_stage(fs, &stage);
    if result.is_err() {
        for dir in dirs.iter().rev() {
            let _ = fs.rmdir(dir);
        }
    }
    let _ = fs.sync(&prefix);
    result
}

/// Finishes or undoes an install that a crash or power cut interrupted.
pub fn recover(fs: &mut dyn Fs, at: &Layout) -> Result<()> {
    let prefix = format!("{}{}", at.base, at.prefix);
    let db = format!("{}{}", at.base, at.db);
    let pending = format!("{db}/.pendiente");
    let stage = format!("{prefix}/.instalar-tmp");
    if fs.kind(&pending)?.is_none() {
        return Ok(());
    }
    // A damaged record cannot say what it was doing: drop it.
    let Ok(m) = parse_manifest(&String::from_utf8_lossy(&fs.read(&pending)?)) else {
        fs.unlink(&pending)?;
        return clear_stage(fs, &stage);
    };
    let old = installed(fs, at)?.into_iter().find(|p| p.name == m.name);
    let mut whole = true;
    for (i, f) in m.files.iter().enumerate() {
        make_dirs(fs, &prefix, parent(&f.path), &mut Vec::new())?;
        let target = format!("{prefix}/{}", f.path);
        let temp = format!("{stage}/{i}");
        if fs.kind(&temp)?.is_some() {
            if fs.kind(&target)?.is_some() {
                fs.unlink(&target)?;
            }
            fs.rename(&temp, &target)?;
        }
        whole &= fs.kind(&target)? == Some(Kind::File)
            && hex(&Sha256::digest(&fs.read(&target)?)) == f.sha256;
    }
    let record = format!("{db}/{}", m.name);
    let stale = old.iter().flat_map(|o| &o.files);
    if whole {
        fs.sync(&prefix)?;
        fs.rename(&pending, &record)?;
        for f in stale.filter(|f| !m.files.iter().any(|n| n.path == f.path)) {
            delete(fs, &prefix, &f.path);
        }
    } else {
        for f in m.files.iter().chain(stale) {
            delete(fs, &prefix, &f.path);
        }
        if fs.kind(&record)?.is_some() {
            fs.unlink(&record)?;
        }
        fs.unlink(&pending)?;
    }
    clear_stage(fs, &stage)?;
    fs.sync(&db)?;
    if whole {
        Ok(())
    } else {
        Err(format!(
            "la instalación de {} quedó a medias: se ha borrado, instálalo otra vez",
            m.name
        ))
    }
}

/// Removes a file and the directories it leaves empty, keeping the prefix.
fn delete(fs: &mut dyn Fs, prefix: &str, path: &str) {
    let _ = fs.unlink(&format!("{prefix}/{path}"));
    let mut dir = parent(path);
    while !dir.is_empty() && fs.rmdir(&format!("{prefix}/{dir}")).is_ok() {
        dir = parent(dir);
    }
}

pub fn remove(fs: &mut dyn Fs, at: &Layout, name: &str) -> Result<()> {
    let all = installed(fs, at)?;
    let m = all
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("{name} no está instalado"))?;
    if let Some(user) = all.iter().find(|p| p.needs.iter().any(|n| n == name)) {
        return Err(format!(
            "no se puede quitar {name}: lo necesita {}",
            user.name
        ));
    }
    let db = format!("{}{}", at.base, at.db);
    // The record goes first: a cut leaves stray files, never a broken package.
    fs.unlink(&format!("{db}/{name}"))?;
    fs.sync(&db)?;
    for f in &m.files {
        delete(fs, &format!("{}{}", at.base, at.prefix), &f.path);
    }
    fs.sync(&at.base)
}

#[cfg(test)]
#[path = "pkg_tests.rs"]
mod tests;
