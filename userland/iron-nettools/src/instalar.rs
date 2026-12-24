//! `instalar` (also `pkg`): repositories, downloads and the real filesystem.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use iron_net::x509::RootStore;
use iron_nettools::http::{self, Opts};
use iron_nettools::pkg::{self, Entry, Fs, Kind};
use iron_rt::sys;

use super::{Output, ROOTS_PATH, error_text, read_all, read_file, read_text, transfer, write_fd};

type Result<T> = core::result::Result<T, String>;

const USAGE: &str = "uso: instalar <nombre|fichero.tar.gz --sin-firma> | --quitar <nombre> | --lista | --buscar <texto> | --actualizar | --repo add <https://...|/directorio> | --repo list";

const ARCH: &str = if cfg!(target_arch = "x86_64") {
    "x86_64"
} else if cfg!(target_arch = "x86") {
    "i686"
} else {
    "aarch64"
};

struct Disk;

fn at<T>(path: &str, r: core::result::Result<T, i64>) -> Result<T> {
    r.map_err(|e| format!("{path}: {}", sys::strerror(e)))
}

impl Fs for Disk {
    fn kind(&mut self, path: &str) -> Result<Option<Kind>> {
        match sys::fstatat(-100, path, false) {
            Err(sys::ENOENT) => Ok(None),
            r => Ok(Some(match at(path, r)?.mode & 0o170_000 {
                0o040_000 => Kind::Dir,
                0o100_000 => Kind::File,
                _ => Kind::Other,
            })),
        }
    }
    fn read(&mut self, path: &str) -> Result<Vec<u8>> {
        read_file(path).map_err(|e| format!("{path}: {e}"))
    }
    fn create(&mut self, path: &str, data: &[u8], mode: u32) -> Result<()> {
        let flags = sys::O_WRONLY | sys::O_CREAT | sys::O_EXCL;
        let fd = at(path, sys::openat(-100, path, flags, mode))?;
        let written = write_fd(fd, data);
        let _ = sys::close(fd);
        at(path, written)?;
        // Not the umask's choice.
        at(path, sys::fchmodat(-100, path, mode))
    }
    fn mkdir(&mut self, path: &str) -> Result<()> {
        at(path, sys::mkdirat(-100, path, 0o755))
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        at(to, sys::renameat(-100, from, -100, to))
    }
    fn unlink(&mut self, path: &str) -> Result<()> {
        at(path, sys::unlinkat(-100, path, false))
    }
    fn rmdir(&mut self, path: &str) -> Result<()> {
        at(path, sys::unlinkat(-100, path, true))
    }
    fn list(&mut self, path: &str) -> Result<Vec<String>> {
        let fd = at(
            path,
            sys::openat(-100, path, sys::O_RDONLY | sys::O_DIRECTORY, 0),
        )?;
        let mut names = Vec::new();
        let mut buf = [0u8; 4096];
        let result = loop {
            let n = match sys::getdents64(fd, &mut buf) {
                Ok(0) => break Ok(()),
                Ok(n) => n,
                Err(e) => break Err(e),
            };
            // linux_dirent64: reclen at 16, NUL-terminated name at 19.
            let mut rest = &buf[..n];
            while rest.len() > 19 {
                let len = u16::from_ne_bytes([rest[16], rest[17]]) as usize;
                if len < 19 || len > rest.len() {
                    break;
                }
                let name = rest[19..len].split(|c| *c == 0).next().unwrap_or_default();
                if let Ok(name) = core::str::from_utf8(name)
                    && name != "."
                    && name != ".."
                {
                    names.push(name.to_string());
                }
                rest = &rest[len..];
            }
        };
        let _ = sys::close(fd);
        at(path, result)?;
        Ok(names)
    }
}

/// A file from an https URL or a local path, at most `limit` bytes.
fn get(source: &str, limit: usize) -> Result<Vec<u8>> {
    if !source.starts_with("https://") {
        let data = read_file(source).map_err(|e| format!("{source}: {e}"))?;
        if data.len() > limit {
            return Err(format!("{source}: demasiado grande"));
        }
        return Ok(data);
    }
    let o = Opts {
        follow: true,
        fail: true,
        ..Opts::default()
    };
    let roots = RootStore::from_pem(&read_text(ROOTS_PATH));
    let url = http::parse_url(source).map_err(|e| e.1)?;
    let mut out = Output {
        path: None,
        fd: None,
        memory: Some((Vec::new(), limit)),
    };
    transfer(&o, url, &roots, &mut out).map_err(|e| format!("{source}: {}", e.1))?;
    Ok(out.memory.unwrap_or_default().0)
}

fn repos(root: &str) -> Vec<String> {
    read_text(&format!("{root}/etc/iron/repos"))
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

fn add_repo(root: &str, source: &str) -> Result<()> {
    if !(source.starts_with("https://") || source.starts_with('/'))
        || source.contains(char::is_whitespace)
    {
        return Err("el repositorio debe ser https:// o un directorio absoluto".to_string());
    }
    let mut list = repos(root);
    let source = source.trim_end_matches('/');
    if !list.iter().any(|r| r == source) {
        list.push(source.to_string());
    }
    for dir in ["/etc", "/etc/iron"] {
        let _ = sys::mkdirat(-100, &format!("{root}{dir}"), 0o755);
    }
    let path = format!("{root}/etc/iron/repos");
    let flags = sys::O_WRONLY | sys::O_CREAT | sys::O_TRUNC;
    let fd = sys::openat(-100, &path, flags, 0o644).map_err(error_text)?;
    let written = write_fd(fd, format!("{}\n", list.join("\n")).as_bytes());
    let _ = sys::close(fd);
    written.map_err(error_text)
}

/// Every entry for this machine in the signed indexes, with its repository.
fn available(root: &str) -> Result<Vec<(String, Entry)>> {
    let dir = format!("{root}/etc/iron/claves");
    let keys: Vec<[u8; 32]> = Disk
        .list(&dir)
        .unwrap_or_default()
        .iter()
        .filter_map(|n| pkg::parse_public_key(&read_text(&format!("{dir}/{n}"))))
        .collect();
    if keys.is_empty() {
        return Err("no hay claves de confianza en /etc/iron/claves/".to_string());
    }
    let repos = repos(root);
    if repos.is_empty() {
        return Err("no hay repositorios (instalar --repo add ...)".to_string());
    }
    let mut all = Vec::new();
    for repo in repos {
        let index = get(&format!("{repo}/indice"), 1 << 20)?;
        let signature = get(&format!("{repo}/indice.firma"), 64)?;
        let entries =
            pkg::parse_index(&index, &signature, &keys).map_err(|e| format!("{repo}: {e}"))?;
        all.extend(
            entries
                .into_iter()
                .filter(|e| e.arch == ARCH || e.arch == "any")
                .map(|e| (repo.clone(), e)),
        );
    }
    Ok(all)
}

fn newest<'a>(all: &'a [(String, Entry)], name: &str) -> Option<&'a (String, Entry)> {
    all.iter().filter(|(_, e)| e.name == name).reduce(|a, b| {
        if pkg::newer(&b.1.version, &a.1.version) {
            b
        } else {
            a
        }
    })
}

/// Unpacks, checks against the index entry if there is one, and installs.
fn install(root: &str, packed: &[u8], entry: Option<&Entry>) -> Result<()> {
    let tar = pkg::unpack(packed)?;
    let (m, data) = pkg::parse_package(&tar, ARCH)?;
    if entry.is_some_and(|e| e.name != m.name || e.version != m.version) {
        return Err("el paquete no es el que anuncia el índice".to_string());
    }
    pkg::install(&mut Disk, root, &m, &data)?;
    iron_rt::println!("instalado {} {}", m.name, m.version);
    for f in m.files.iter().filter(|f| f.path.starts_with("bin/")) {
        iron_rt::println!("  {}/{}", pkg::PREFIX, f.path);
    }
    Ok(())
}

fn from_repo(root: &str, found: &(String, Entry)) -> Result<()> {
    let (repo, e) = found;
    let data = get(&format!("{repo}/{}", e.file), e.size.min(pkg::MAX_PACKED))?;
    pkg::check_download(e, &data)?;
    install(root, &data, Some(e))
}

pub fn run(args: &[&str]) -> Result<()> {
    let mut args = args.to_vec();
    // Another system root, for tests and for preparing images.
    let mut root = String::new();
    if let Some(i) = args.iter().position(|a| *a == "--raiz") {
        let dir = args.get(i + 1).ok_or(USAGE)?;
        root = dir.trim_end_matches('/').to_string();
        args.drain(i..i + 2);
    }
    let unsigned = args.contains(&"--sin-firma");
    args.retain(|a| *a != "--sin-firma");
    match args.as_slice() {
        ["--lista"] => {
            for m in pkg::installed(&mut Disk, &root)? {
                iron_rt::println!("{} {} - {}", m.name, m.version, m.description);
            }
            Ok(())
        }
        ["--quitar", name] => pkg::remove(&mut Disk, &root, name),
        ["--repo", "list"] => {
            for r in repos(&root) {
                iron_rt::println!("{r}");
            }
            Ok(())
        }
        ["--repo", "add", source] => add_repo(&root, source),
        ["--buscar", text] => {
            for (repo, e) in available(&root)?
                .iter()
                .filter(|(_, e)| e.name.contains(text))
            {
                iron_rt::println!("{} {} ({repo})", e.name, e.version);
            }
            Ok(())
        }
        ["--actualizar"] => {
            let all = available(&root)?;
            for m in pkg::installed(&mut Disk, &root)? {
                if let Some(found) = newest(&all, &m.name)
                    && pkg::newer(&found.1.version, &m.version)
                {
                    from_repo(&root, found)?;
                }
            }
            Ok(())
        }
        [file] if file.contains('/') || file.ends_with(".tar.gz") => {
            if !unsigned {
                return Err(
                    "un fichero suelto no tiene firma: añade --sin-firma si te fías".to_string(),
                );
            }
            let data = if *file == "-" {
                read_all(0)?
            } else {
                get(file, pkg::MAX_PACKED)?
            };
            install(&root, &data, None)
        }
        [name] if pkg::valid_name(name) => {
            let all = available(&root)?;
            let found =
                newest(&all, name).ok_or_else(|| format!("{name}: no está en los repositorios"))?;
            from_repo(&root, found)
        }
        _ => Err(USAGE.to_string()),
    }
}
