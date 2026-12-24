//! `instalar` (also `pkg`): repositories, downloads and the real filesystem.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use iron_net::x509::RootStore;
use iron_nettools::http::{self, Opts};
use iron_nettools::pkg::{self, Entry, Fs, Kind, Layout};
use iron_rt::sys;

use super::{Output, ROOTS_PATH, read_all, read_file, read_text, transfer, write_fd};

#[cfg(target_arch = "x86_64")]
const FSYNC: usize = 74;
#[cfg(target_arch = "x86")]
const FSYNC: usize = 118;
#[cfg(target_arch = "aarch64")]
const FSYNC: usize = 82;

fn fsync(path: &str, fd: usize) -> Result<()> {
    // SAFETY: integer-only syscall.
    let r = unsafe { sys::syscall1(FSYNC, fd) };
    at(path, if r < 0 { Err(-r as i64) } else { Ok(()) })
}

/// Whether a writable disk is mounted at `/mnt` (the kernel reports ext2).
fn disk_mounted() -> bool {
    #[cfg(target_arch = "x86")]
    const STATFS: usize = 99;
    #[cfg(target_arch = "x86_64")]
    const STATFS: usize = 137;
    #[cfg(target_arch = "aarch64")]
    const STATFS: usize = 43;
    let mut out = [0usize; 32];
    // SAFETY: `struct statfs` is at most 120 bytes; the path is NUL-terminated.
    let r = unsafe { sys::syscall2(STATFS, c"/mnt".as_ptr() as usize, out.as_mut_ptr() as usize) };
    r == 0 && out[0] == 0xef53
}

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
        at(path, sys::fchmodat(-100, path, mode))?;
        self.sync(path)
    }
    fn sync(&mut self, path: &str) -> Result<()> {
        let fd = at(path, sys::openat(-100, path, sys::O_RDONLY, 0))?;
        let synced = fsync(path, fd);
        let _ = sys::close(fd);
        synced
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
        append: false,
    };
    transfer(&o, url, &roots, &mut out).map_err(|e| format!("{source}: {}", e.1))?;
    Ok(out.memory.unwrap_or_default().0)
}

/// Where packages, keys and the repository list live.
struct Place {
    layout: Layout,
    disk: bool,
    root: String,
}

impl Place {
    fn new(root: String) -> Self {
        let disk = root.is_empty() && disk_mounted();
        Place {
            layout: Layout::new(&root, disk),
            disk,
            root,
        }
    }

    /// Configuration directory: on the disk when there is one.
    fn conf(&self) -> String {
        match self.disk {
            true => "/mnt/iron".to_string(),
            false => format!("{}/etc/iron", self.root),
        }
    }

    fn key_dirs(&self) -> Vec<String> {
        let mut dirs = Vec::from([format!("{}/etc/iron/claves", self.root)]);
        if self.disk {
            dirs.push("/mnt/iron/claves".to_string());
        }
        dirs
    }

    /// Keys the user put in `/etc` would vanish at reboot: keep a copy.
    fn keep_keys(&self) -> Result<()> {
        if !self.disk {
            return Ok(());
        }
        let from = "/etc/iron/claves";
        for name in Disk.list(from).unwrap_or_default() {
            for dir in ["/mnt/iron", "/mnt/iron/claves"] {
                let _ = sys::mkdirat(-100, dir, 0o755);
            }
            let data = Disk.read(&format!("{from}/{name}"))?;
            replace(&format!("/mnt/iron/claves/{name}"), &data)?;
        }
        Ok(())
    }
}

/// Temporary file, fsync, rename.
fn replace(path: &str, data: &[u8]) -> Result<()> {
    let temp = format!("{path}.tmp");
    let _ = Disk.unlink(&temp);
    Disk.create(&temp, data, 0o644)?;
    Disk.rename(&temp, path)?;
    Disk.sync(path)
}

fn repos(at: &Place) -> Vec<String> {
    read_text(&format!("{}/repos", at.conf()))
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

fn add_repo(at: &Place, source: &str) -> Result<()> {
    if !(source.starts_with("https://") || source.starts_with('/'))
        || source.contains(char::is_whitespace)
    {
        return Err("el repositorio debe ser https:// o un directorio absoluto".to_string());
    }
    let mut list = repos(at);
    let source = source.trim_end_matches('/');
    if !list.iter().any(|r| r == source) {
        list.push(source.to_string());
    }
    for dir in [format!("{}/etc", at.root), at.conf()] {
        let _ = sys::mkdirat(-100, &dir, 0o755);
    }
    replace(
        &format!("{}/repos", at.conf()),
        format!("{}\n", list.join("\n")).as_bytes(),
    )
}

fn now() -> Option<i64> {
    sys::clock_gettime(0).ok().map(|t| t.sec as i64)
}

/// Every entry for this machine in the signed indexes, with its repository.
fn available(at: &Place, stale_too: bool) -> Result<Vec<(String, Entry)>> {
    let keys: Vec<[u8; 32]> = at
        .key_dirs()
        .iter()
        .flat_map(|dir| {
            let names = Disk.list(dir).unwrap_or_default();
            names.into_iter().map(move |n| format!("{dir}/{n}"))
        })
        .filter_map(|path| pkg::parse_public_key(&read_text(&path)))
        .collect();
    if keys.is_empty() {
        return Err("no hay claves de confianza en /etc/iron/claves/".to_string());
    }
    let repos = repos(at);
    if repos.is_empty() {
        return Err("no hay repositorios (instalar --repo add ...)".to_string());
    }
    let mut all = Vec::new();
    for repo in repos {
        let text = get(&format!("{repo}/indice"), 1 << 20)?;
        let signature = get(&format!("{repo}/indice.firma"), 64)?;
        let index =
            pkg::parse_index(&text, &signature, &keys).map_err(|e| format!("{repo}: {e}"))?;
        if !stale_too {
            pkg::check_fresh(&index, now()).map_err(|e| format!("{repo}: {e}"))?;
        }
        all.extend(
            index
                .entries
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
fn install(at: &Place, packed: &[u8], entry: Option<&Entry>) -> Result<()> {
    let tar = pkg::unpack(packed)?;
    let (m, data) = pkg::parse_package(&tar, ARCH)?;
    if entry.is_some_and(|e| e.name != m.name || e.version != m.version || e.needs != m.needs) {
        return Err("el paquete no es el que anuncia el índice".to_string());
    }
    at.keep_keys()?;
    pkg::install(&mut Disk, &at.layout, &m, &data)?;
    iron_rt::println!("instalado {} {}", m.name, m.version);
    for f in m.files.iter().filter(|f| f.path.starts_with("bin/")) {
        iron_rt::println!("  {}{}/{}", at.layout.base, at.layout.prefix, f.path);
    }
    if !at.disk {
        iron_rt::println!("sin disco montado: lo instalado se pierde al reiniciar");
    }
    Ok(())
}

/// Installs `name` and, first, what it needs.
fn install_named(at: &Place, all: &[(String, Entry)], name: &str) -> Result<()> {
    let installed = pkg::installed(&mut Disk, &at.layout)?;
    let best = |n: &str| newest(all, n).map(|(_, e)| e);
    for e in pkg::resolve(name, &installed, &best)? {
        let (repo, _) = newest(all, &e.name).ok_or("índice incoherente")?;
        let data = get(&format!("{repo}/{}", e.file), e.size.min(pkg::MAX_PACKED))?;
        pkg::check_download(e, &data)?;
        install(at, &data, Some(e))?;
    }
    Ok(())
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
    let stale = args.contains(&"--ignorar-caducidad");
    args.retain(|a| !matches!(*a, "--sin-firma" | "--ignorar-caducidad"));
    let at = Place::new(root);
    pkg::recover(&mut Disk, &at.layout)?;
    match args.as_slice() {
        ["--lista"] => {
            for m in pkg::installed(&mut Disk, &at.layout)? {
                iron_rt::println!("{} {} - {}", m.name, m.version, m.description);
            }
            Ok(())
        }
        ["--quitar", name] => pkg::remove(&mut Disk, &at.layout, name),
        ["--repo", "list"] => {
            for r in repos(&at) {
                iron_rt::println!("{r}");
            }
            Ok(())
        }
        ["--repo", "add", source] => {
            at.keep_keys()?;
            add_repo(&at, source)
        }
        ["--buscar", text] => {
            for (repo, e) in available(&at, stale)?
                .iter()
                .filter(|(_, e)| e.name.contains(text))
            {
                iron_rt::println!("{} {} ({repo})", e.name, e.version);
            }
            Ok(())
        }
        ["--actualizar"] => {
            let all = available(&at, stale)?;
            for m in pkg::installed(&mut Disk, &at.layout)? {
                if newest(&all, &m.name).is_some_and(|f| pkg::newer(&f.1.version, &m.version)) {
                    install_named(&at, &all, &m.name)?;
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
            install(&at, &data, None)
        }
        [name] if pkg::valid_name(name) => {
            let all = available(&at, stale)?;
            install_named(&at, &all, name)
        }
        _ => Err(USAGE.to_string()),
    }
}
