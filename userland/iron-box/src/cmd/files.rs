//! File tools. Recursive walks never follow symbolic links.

use super::text::{opts, opts_long};
use super::*;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_rt::sys::{O_EXCL, O_RDWR, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat};

pub fn kind(st: &Stat) -> u32 {
    st.mode & S_IFMT
}
pub fn lstat(path: &str) -> Result<Stat, i64> {
    sys::fstatat(AT_FDCWD, path, false)
}
pub fn stat(path: &str) -> Result<Stat, i64> {
    sys::fstatat(AT_FDCWD, path, true)
}
pub fn is_dir(path: &str) -> bool {
    stat(path).is_ok_and(|s| kind(&s) == S_IFDIR)
}
pub fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}
pub fn base_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit('/').next() {
        Some("") | None => "/",
        Some(name) => name,
    }
}
pub fn dir_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(i) => match trimmed[..i].trim_end_matches('/') {
            "" => "/",
            dir => dir,
        },
        None if path.starts_with('/') => "/",
        None => ".",
    }
}

/// Directory entries without `.` and `..`, sorted.
pub fn list(path: &str) -> Result<Vec<String>, i64> {
    let fd = sys::openat(AT_FDCWD, path, O_RDONLY | sys::O_DIRECTORY | O_CLOEXEC, 0)?;
    let mut names = Vec::new();
    let mut buf = [0u8; 2048];
    let result = loop {
        let n = match sys::getdents64(fd, &mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) => break Err(e),
        };
        let mut at = 0;
        while at + 19 <= n {
            let length = usize::from(u16::from_le_bytes([buf[at + 16], buf[at + 17]]));
            if length < 19 || at + length > n {
                break;
            }
            let raw = &buf[at + 19..at + length];
            let name = raw.split(|&b| b == 0).next().unwrap_or(&[]);
            if name != b"." && name != b".." {
                names.push(text(name));
            }
            at += length;
        }
    };
    let _ = sys::close(fd);
    names.sort();
    result.map(|()| names)
}

pub fn read_link(path: &str) -> Result<String, i64> {
    let mut buf = [0u8; 4096];
    let n = sys::readlinkat(AT_FDCWD, path, &mut buf)?;
    Ok(text(&buf[..n]))
}

/// Absolute path with every link resolved; only the last part may be missing.
pub fn resolve(path: &str) -> Result<String, i64> {
    let mut todo: Vec<String> = path.split('/').rev().map(String::from).collect();
    let mut done = String::new();
    if !path.starts_with('/') {
        let mut buf = [0u8; 4096];
        let n = sys::getcwd(&mut buf)?;
        done = text(buf[..n].split(|&b| b == 0).next().unwrap_or(&[]));
        done.truncate(done.trim_end_matches('/').len());
    }
    let mut links = 0;
    while let Some(part) = todo.pop() {
        match part.as_str() {
            "" | "." => {}
            ".." => done.truncate(done.rfind('/').unwrap_or(0)),
            _ => {
                let next = format!("{done}/{part}");
                match lstat(&next) {
                    Ok(st) if kind(&st) == S_IFLNK => {
                        links += 1;
                        if links > 40 {
                            return Err(sys::ELOOP);
                        }
                        let target = read_link(&next)?;
                        if target.starts_with('/') {
                            done.clear();
                        }
                        todo.extend(target.split('/').rev().map(String::from));
                    }
                    Ok(_) => done = next,
                    Err(sys::ENOENT) if todo.iter().all(|p| p.is_empty()) => done = next,
                    Err(e) => return Err(e),
                }
            }
        }
    }
    if done.is_empty() {
        done.push('/');
    }
    Ok(done)
}

/// Copies an open descriptor until end of file.
fn pump(from: usize, to: usize) -> Result<(), i64> {
    let mut buf = [0u8; 8192];
    loop {
        match sys::read(from, &mut buf)? {
            0 => return Ok(()),
            n => sys::write_all(to, &buf[..n])?,
        }
    }
}

pub fn copy_file(from: &str, to: &str, mode: u32) -> Result<(), i64> {
    let source = sys::openat(AT_FDCWD, from, O_RDONLY | O_CLOEXEC, 0)?;
    let result = create(to, mode).and_then(|target| {
        let r = pump(source, target);
        let _ = sys::close(target);
        r
    });
    let _ = sys::close(source);
    result
}

/// Whether writing to `to` would destroy `from`.
// shortcut: `Stat` has no device number, so equal inode, size and time count
// as the same file; refusing too much is the safe side.
fn same_file(from: &Stat, to: &str) -> bool {
    stat(to).is_ok_and(|t| {
        (t.ino, t.size, t.mtime_sec, t.mtime_nsec)
            == (from.ino, from.size, from.mtime_sec, from.mtime_nsec)
    })
}

pub fn copy_tree(cmd: &str, from: &str, to: &str, recursive: bool, follow: bool) -> i32 {
    let st = match if follow { stat(from) } else { lstat(from) } {
        Ok(st) => st,
        Err(e) => return fail(cmd, from, e),
    };
    let result = match kind(&st) {
        S_IFDIR if !recursive => {
            warn(cmd, &format!("{from}: es una carpeta (usa -r)"));
            return 1;
        }
        S_IFDIR => {
            match (resolve(from), resolve(to)) {
                (Ok(a), Ok(b)) if b == a || b.starts_with(&format!("{a}/")) => {
                    warn(cmd, &format!("{from}: no se copia dentro de sí misma"));
                    return 1;
                }
                _ => {}
            }
            match sys::mkdirat(AT_FDCWD, to, st.mode & 0o7777 | 0o700) {
                Err(e) if !(e == sys::EEXIST && lstat(to).is_ok_and(|s| kind(&s) == S_IFDIR)) => {
                    return fail(cmd, to, e);
                }
                _ => {}
            }
            let names = match list(from) {
                Ok(names) => names,
                Err(e) => return fail(cmd, from, e),
            };
            let mut status = 0;
            for name in names {
                status |= copy_tree(cmd, &join(from, &name), &join(to, &name), true, false);
            }
            return status;
        }
        S_IFLNK => read_link(from).and_then(|target| {
            let _ = sys::unlinkat(AT_FDCWD, to, false);
            sys::symlinkat(&target, AT_FDCWD, to)
        }),
        _ if same_file(&st, to) => {
            warn(cmd, &format!("{from} y {to} son el mismo archivo"));
            return 1;
        }
        // A link at the destination is replaced, never written through.
        _ => {
            if recursive && lstat(to).is_ok_and(|s| kind(&s) == S_IFLNK) {
                let _ = sys::unlinkat(AT_FDCWD, to, false);
            }
            copy_file(from, to, st.mode & 0o7777)
        }
    };
    result.map_or_else(|e| fail(cmd, to, e), |()| 0)
}

/// Octal or symbolic (`u+x,go-w`, `g=u`) permissions applied to `old`.
pub fn parse_mode(spec: &str, old: u32, is_dir: bool) -> Option<u32> {
    if spec.starts_with(|c: char| c.is_ascii_digit()) {
        let mode = u32::from_str_radix(spec, 8).ok()?;
        return (mode <= 0o7777).then_some(mode);
    }
    let mut mode = old & 0o7777;
    for clause in spec.split(',') {
        let at = clause.find(['+', '-', '='])?;
        let mut who = 0;
        for c in clause[..at].chars() {
            who |= match c {
                'u' => 0o4700,
                'g' => 0o2070,
                'o' => 0o1007,
                'a' => 0o7777,
                _ => return None,
            };
        }
        // Without letters the mask of the process decides.
        let allowed = if who == 0 {
            who = 0o7777;
            let mask = sys::umask(0o22);
            sys::umask(mask);
            0o7777 & !mask
        } else {
            0o7777
        };
        let mut rest = &clause[at..];
        while let Some(op) = rest.chars().next() {
            let end = rest[1..]
                .find(['+', '-', '='])
                .map_or(rest.len(), |e| e + 1);
            let mut bits = 0;
            for c in rest[1..end].chars() {
                let copy = |shift: u32| (mode >> shift & 7) * 0o111;
                bits |= match c {
                    'r' => 0o444,
                    'w' => 0o222,
                    'x' => 0o111,
                    'X' if is_dir || mode & 0o111 != 0 => 0o111,
                    'X' => 0,
                    's' => 0o6000,
                    't' => 0o1000,
                    'u' => copy(6),
                    'g' => copy(3),
                    'o' => copy(0),
                    _ => return None,
                };
            }
            let bits = bits & who & allowed;
            match op {
                '+' => mode |= bits,
                '-' => mode &= !bits,
                // A directory keeps its special bits unless they are named.
                _ if is_dir => mode = mode & (!who | 0o7000) | bits,
                _ => mode = mode & !who | bits,
            }
            rest = &rest[end..];
        }
    }
    Some(mode)
}

/// Visits `path` and, when `recursive`, everything below it (not through links).
fn walk(
    cmd: &str,
    path: &str,
    recursive: bool,
    visit: &mut dyn FnMut(&str, &Stat) -> Result<(), i64>,
) -> i32 {
    let st = match lstat(path) {
        Ok(st) => st,
        Err(e) => return fail(cmd, path, e),
    };
    let mut status = visit(path, &st).map_or_else(|e| fail(cmd, path, e), |()| 0);
    if recursive && kind(&st) == S_IFDIR {
        match list(path) {
            Ok(names) => {
                for name in names {
                    status |= walk(cmd, &join(path, &name), true, visit);
                }
            }
            Err(e) => status = fail(cmd, path, e),
        }
    }
    status
}

pub fn chmod(a: &[&str]) -> i32 {
    // Not `Opts`: a mode such as `-w` looks like an option.
    let (mut recursive, mut verbose, mut changes, mut quiet) = (false, false, false, false);
    let (mut spec, mut files, mut reference) = (None, Vec::new(), None);
    for &word in &a[1..] {
        match word {
            "--recursive" => recursive = true,
            "--verbose" => verbose = true,
            "--changes" => changes = true,
            "--silent" | "--quiet" => quiet = true,
            "--" => {}
            _ if word.starts_with("--reference=") => reference = Some(&word[12..]),
            _ if word.len() > 1
                && word.starts_with('-')
                && word[1..].bytes().all(|b| b"Rvcf".contains(&b)) =>
            {
                recursive |= word.contains('R');
                verbose |= word.contains('v');
                changes |= word.contains('c');
                quiet |= word.contains('f');
            }
            _ if spec.is_none() && reference.is_none() => spec = Some(word),
            _ => files.push(word),
        }
    }
    let copied;
    if let Some(path) = reference {
        match stat(path) {
            Ok(st) => {
                copied = format!("{:o}", st.mode & 0o7777);
                spec = Some(&copied);
            }
            Err(e) => return fail(a[0], path, e),
        }
    }
    let Some(spec) = spec else {
        warn(a[0], "uso: chmod [-Rvcf] modo archivo...");
        return 1;
    };
    if files.is_empty() || parse_mode(spec, 0, false).is_none() {
        warn(a[0], &format!("modo no válido o faltan archivos: {spec}"));
        return 1;
    }
    let mut out = Out::new();
    let mut status = 0;
    for file in files {
        // A link named on the command line is followed; links found inside are not.
        if let Err(e) = resolve(file) {
            if !quiet {
                fail(a[0], file, e);
            }
            status = 1;
            continue;
        }
        status |= walk(a[0], file, recursive, &mut |path, st| {
            let followed;
            let st = if kind(st) == S_IFLNK {
                if path != file {
                    return Ok(());
                }
                followed = stat(path)?;
                &followed
            } else {
                st
            };
            let old = st.mode & 0o7777;
            let mode = parse_mode(spec, st.mode, kind(st) == S_IFDIR).ok_or(sys::EINVAL)?;
            sys::fchmodat(AT_FDCWD, path, mode)?;
            let letters = |mode: u32| super::ls::mode_string(S_IFREG | mode)[1..].to_string();
            if mode != old && (verbose || changes) {
                out.line(
                    format!(
                        "mode of '{path}' changed from {old:04o} ({}) to {mode:04o} ({})",
                        letters(old),
                        letters(mode)
                    )
                    .as_bytes(),
                );
            } else if verbose {
                out.line(
                    format!("mode of '{path}' retained as {old:04o} ({})", letters(old)).as_bytes(),
                );
            }
            Ok(())
        });
    }
    out.finish(a[0], status)
}

/// `name` or number looked up in `/etc/passwd` or `/etc/group`.
pub fn id_of(database: &str, name: &str) -> Option<u32> {
    if let Ok(n) = name.parse() {
        return Some(n);
    }
    let data = read_all(database).ok()?;
    text(&data).lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next() == Some(name)).then(|| fields.nth(1)?.parse().ok())?
    })
}

pub fn chown(a: &[&str]) -> i32 {
    let o = opts!(a, "Rh");
    let [owner, files @ ..] = o.args.as_slice() else {
        warn(a[0], "uso: chown [-R] usuario[:grupo] archivo...");
        return 2;
    };
    let (user, group) = owner.split_once(':').unwrap_or((owner, ""));
    let uid = if user.is_empty() {
        Some(u32::MAX)
    } else {
        id_of("/etc/passwd", user)
    };
    let gid = if group.is_empty() {
        Some(u32::MAX)
    } else {
        id_of("/etc/group", group)
    };
    let (Some(uid), Some(gid)) = (uid, gid) else {
        warn(a[0], &format!("usuario o grupo desconocido: {owner}"));
        return 1;
    };
    if files.is_empty() {
        warn(a[0], "faltan archivos");
        return 2;
    }
    let recursive = o.has(b'R');
    let mut status = 0;
    for &file in files {
        status |= walk(a[0], file, recursive, &mut |path, _| {
            sys::fchownat(path, uid, gid, !recursive && !o.has(b'h'))
        });
    }
    status
}

/// Shell wildcard match: `*`, `?` and `[...]`.
pub fn glob(pattern: &[u8], name: &[u8]) -> bool {
    // One backtrack point, so many `*` stay linear.
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if pattern.get(p) == Some(&b'*') {
            p += 1;
            star = Some((p, n));
            continue;
        }
        let width = match pattern.get(p) {
            Some(b'?') => Some(1),
            Some(b'[') => class(&pattern[p..], name[n]),
            Some(&c) => (c == name[n]).then_some(1),
            None => None,
        };
        match (width, star) {
            (Some(w), _) => (p, n) = (p + w, n + 1),
            (None, Some((sp, sn))) => {
                (p, n) = (sp, sn + 1);
                star = Some((sp, sn + 1));
            }
            (None, None) => return false,
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// Length of the `[...]` at the start of `p` if it accepts `c`.
fn class(p: &[u8], c: u8) -> Option<usize> {
    let Some(end) = p.iter().skip(2).position(|&b| b == b']') else {
        return (c == b'[').then_some(1);
    };
    let mut set = &p[1..end + 2];
    let negate = matches!(set.first(), Some(b'!' | b'^'));
    set = &set[usize::from(negate)..];
    let mut found = false;
    while let Some((&low, more)) = set.split_first() {
        if more.len() >= 2 && more[0] == b'-' {
            found |= (low..=more[1]).contains(&c);
            set = &more[2..];
        } else {
            found |= low == c;
            set = more;
        }
    }
    (found != negate).then_some(end + 3)
}

/// `12`, `4K`, `1M`, `2G` (powers of 1024).
pub fn parse_size(text: &str) -> Option<u64> {
    let (digits, factor) = match text.bytes().last()? {
        b'k' | b'K' => (&text[..text.len() - 1], 1 << 10),
        b'M' => (&text[..text.len() - 1], 1 << 20),
        b'G' => (&text[..text.len() - 1], 1 << 30),
        _ => (text, 1),
    };
    digits.parse::<u64>().ok()?.checked_mul(factor)
}

pub fn human(bytes: u64) -> String {
    let mut unit = 0;
    let mut scale = 1;
    while bytes / scale >= 1024 && unit < 4 {
        scale *= 1024;
        unit += 1;
    }
    if unit == 0 {
        return bytes.to_string();
    }
    let tenths = (u128::from(bytes) * 10).div_ceil(u128::from(scale));
    let letter = ["", "K", "M", "G", "T"][unit];
    if tenths < 100 {
        format!("{}.{}{letter}", tenths / 10, tenths % 10)
    } else {
        format!("{}{letter}", bytes.div_ceil(scale))
    }
}

struct Du<'a> {
    cmd: &'a str,
    all: bool,
    unit: u8,
    limit: usize,
    out: Out,
    status: i32,
}

// shortcut: apparent sizes (`Stat` has no block count); hard links count twice.
impl Du<'_> {
    fn size(&self, total: u64) -> String {
        match self.unit {
            b'h' => human(total),
            b'b' => total.to_string(),
            b'm' => total.div_ceil(1 << 20).to_string(),
            _ => total.div_ceil(1024).to_string(),
        }
    }
    fn measure(&mut self, path: &str, depth: usize) -> u64 {
        let st = match lstat(path) {
            Ok(st) => st,
            Err(e) => {
                self.status = fail(self.cmd, path, e);
                return 0;
            }
        };
        let dir = kind(&st) == S_IFDIR;
        let mut total = if dir { 0 } else { st.size };
        if dir {
            match list(path) {
                Ok(names) => {
                    for name in names {
                        total += self.measure(&join(path, &name), depth + 1);
                    }
                }
                Err(e) => self.status = fail(self.cmd, path, e),
            }
        }
        if depth == 0 || (depth <= self.limit && (dir || self.all)) {
            let size = self.size(total);
            self.out.line(format!("{size}\t{path}").as_bytes());
        }
        total
    }
}

pub fn du(a: &[&str]) -> i32 {
    let long = [
        ("summarize", 's'),
        ("human-readable", 'h'),
        ("all", 'a'),
        ("total", 'c'),
        ("max-depth", 'd'),
        ("bytes", 'b'),
    ];
    let o = opts_long!(a, "shabkmcd:x", &long);
    let limit = match o.get(b'd').map(|d| number(a[0], d)) {
        Some(Ok(n)) => n as usize,
        Some(Err(c)) => return c,
        None if o.has(b's') => 0,
        None => usize::MAX,
    };
    let mut du = Du {
        cmd: a[0],
        all: o.has(b'a'),
        unit: if o.has(b'h') {
            b'h'
        } else if o.has(b'b') {
            b'b'
        } else if o.has(b'm') {
            b'm'
        } else {
            b'k'
        },
        limit,
        out: Out::new(),
        status: 0,
    };
    let roots = if o.args.is_empty() {
        Vec::from(["."])
    } else {
        o.args.clone()
    };
    let mut total = 0;
    for root in roots {
        total += du.measure(root, 0);
    }
    if o.has(b'c') {
        let size = du.size(total);
        du.out.line(format!("{size}\ttotal").as_bytes());
    }
    du.out.finish(a[0], du.status)
}

pub fn dirname(a: &[&str]) -> i32 {
    if a.len() < 2 {
        warn(a[0], "falta la ruta");
        return 2;
    }
    let mut out = Out::new();
    for path in &a[1..] {
        out.line(dir_name(path).as_bytes());
    }
    out.finish(a[0], 0)
}

pub fn readlink(a: &[&str]) -> i32 {
    let o = opts!(a, "fn");
    let [path] = o.args.as_slice() else {
        warn(a[0], "uso: readlink [-f] ruta");
        return 2;
    };
    let result = if o.has(b'f') {
        resolve(path)
    } else {
        read_link(path)
    };
    let Ok(target) = result else {
        return 1;
    };
    let mut out = Out::new();
    out.put(target.as_bytes());
    if !o.has(b'n') {
        out.put(b"\n");
    }
    out.finish(a[0], 0)
}

pub fn mktemp(a: &[&str]) -> i32 {
    let long = [
        ("directory", 'd'),
        ("dry-run", 'u'),
        ("tmpdir", 'P'),
        ("suffix", 's'),
        ("quiet", 'q'),
    ];
    let o = opts_long!(a, "duqtPp:s:", &long);
    let env = super::system::environment();
    let base = super::system::lookup_env(&env, "TMPDIR")
        .filter(|v| !v.is_empty())
        .unwrap_or("/tmp");
    let folder = o.get(b'p').or(o.get(b'P').filter(|p| !p.is_empty()));
    let template = match o.args.first() {
        Some(name) => match folder {
            Some(folder) => join(folder, name),
            None if o.has(b't') || o.has(b'P') => join(base, name),
            None => String::from(*name),
        },
        None => join(folder.unwrap_or(base), "tmp.XXXXXXXXXX"),
    };
    let template = template + o.get(b's').unwrap_or("");
    let template = template.as_str();
    // The last run of X is what changes; the rest is a suffix.
    let last = template.rfind('X').map_or(0, |i| i + 1);
    let prefix = template[..last].trim_end_matches('X');
    let (holes, suffix) = (last - prefix.len(), &template[last..]);
    if holes < 3 || suffix.contains('/') {
        warn(a[0], "la plantilla necesita al menos XXX");
        return 1;
    }
    let now = sys::clock_gettime(1).map_or(0, |t| t.sec as u64 ^ (t.nsec as u64) << 20);
    let mut seed = now ^ (sys::getpid() as u64) << 40;
    let letters = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    for _ in 0..100 {
        let mut path = String::from(prefix);
        for _ in 0..holes {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            path.push(letters[(seed >> 33) as usize % letters.len()] as char);
        }
        path.push_str(suffix);
        let made = if o.has(b'u') {
            match lstat(&path) {
                Ok(_) => Err(sys::EEXIST),
                Err(_) => Ok(()),
            }
        } else if o.has(b'd') {
            sys::mkdirat(AT_FDCWD, &path, 0o700)
        } else {
            sys::openat(AT_FDCWD, &path, O_WRONLY | O_CREAT | O_EXCL, 0o600).and_then(sys::close)
        };
        match made {
            Ok(()) => {
                let mut out = Out::new();
                out.line(path.as_bytes());
                return out.finish(a[0], 0);
            }
            Err(sys::EEXIST) => {}
            Err(e) => return fail(a[0], &path, e),
        }
    }
    fail(a[0], template, sys::EEXIST)
}

/// `mkdir -p`.
pub fn make_dirs(path: &str) -> Result<(), i64> {
    let mut so_far = String::new();
    for part in path.split_inclusive('/') {
        so_far.push_str(part);
        match sys::mkdirat(AT_FDCWD, &so_far, 0o755) {
            Err(e) if e != sys::EEXIST && !is_dir(&so_far) => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

pub fn install(a: &[&str]) -> i32 {
    let o = opts!(a, "dDm:");
    let Some(mode) = parse_mode(o.get(b'm').unwrap_or("755"), 0, o.has(b'd')) else {
        warn(a[0], "modo no válido");
        return 2;
    };
    let set = |path: &str| sys::fchmodat(AT_FDCWD, path, mode);
    let mut status = 0;
    if o.has(b'd') {
        for &dir in &o.args {
            if let Err(e) = make_dirs(dir).and_then(|()| set(dir)) {
                status = fail(a[0], dir, e);
            }
        }
        return status;
    }
    let Some((&to, sources)) = o.args.split_last().filter(|s| !s.1.is_empty()) else {
        warn(a[0], "uso: install [-m modo] origen... destino");
        return 2;
    };
    if o.has(b'D')
        && let Err(e) = make_dirs(dir_name(to))
    {
        return fail(a[0], to, e);
    }
    let into = is_dir(to);
    for &from in sources {
        let target = if into {
            join(to, base_name(from))
        } else {
            String::from(to)
        };
        let result = stat(from).and_then(|st| {
            if same_file(&st, &target) {
                return Err(sys::EEXIST);
            }
            copy_file(from, &target, mode)?;
            set(&target)
        });
        if let Err(e) = result {
            status = fail(a[0], &target, e);
        }
    }
    status
}

pub fn split(a: &[&str]) -> i32 {
    let o = opts!(a, "l:b:");
    let bytes = o.get(b'b').is_some();
    let spec = o.get(b'b').or(o.get(b'l')).unwrap_or("1000");
    let Some(size) = parse_size(spec).filter(|&n| n > 0) else {
        warn(a[0], "tamaño no válido");
        return 2;
    };
    let path = o.args.first().copied().unwrap_or("-");
    let prefix = o.args.get(1).copied().unwrap_or("x");
    let mut input = match Input::open(path) {
        Ok(i) => i,
        Err(e) => return fail(a[0], path, e),
    };
    let (mut part, mut used, mut fd) = (0u32, 0u64, None);
    let mut buf = Vec::with_capacity(4096);
    loop {
        let byte = input.byte();
        if let Some(b) = byte {
            let out = match fd {
                Some(f) => f,
                None => {
                    if part >= 26 * 26 {
                        warn(a[0], "demasiados trozos");
                        return 1;
                    }
                    let letter = |n: u32| char::from(b'a' + n as u8);
                    let name = format!("{prefix}{}{}", letter(part / 26), letter(part % 26));
                    match create(&name, 0o666) {
                        Ok(f) => *fd.insert(f),
                        Err(e) => return fail(a[0], &name, e),
                    }
                }
            };
            buf.push(b);
            used += u64::from(bytes || b == b'\n');
            if used < size && buf.len() < 4096 {
                continue;
            }
            if let Err(e) = sys::write_all(out, &buf) {
                return fail(a[0], prefix, e);
            }
            buf.clear();
            if used >= size {
                let _ = sys::close(out);
                (fd, used, part) = (None, 0, part + 1);
            }
        } else {
            break;
        }
    }
    if let Some(f) = fd {
        if let Err(e) = sys::write_all(f, &buf) {
            return fail(a[0], prefix, e);
        }
        let _ = sys::close(f);
    }
    if input.error != 0 {
        fail(a[0], path, input.error)
    } else {
        0
    }
}

pub fn truncate(a: &[&str]) -> i32 {
    let o = opts!(a, "s:c");
    let spec = o.get(b's').unwrap_or("");
    let sign = spec.bytes().next().filter(|c| b"+-".contains(c));
    let Some(size) = parse_size(spec.trim_start_matches(['+', '-'])) else {
        warn(a[0], "uso: truncate -s [+-]tamaño archivo...");
        return 2;
    };
    if o.args.is_empty() {
        warn(a[0], "faltan archivos");
        return 2;
    }
    let mut status = 0;
    for &path in &o.args {
        let flags = O_WRONLY | O_CLOEXEC | if o.has(b'c') { 0 } else { O_CREAT };
        let result = sys::openat(AT_FDCWD, path, flags, 0o666).and_then(|fd| {
            let r = sys::fstat(fd).and_then(|st| {
                let new = match sign {
                    Some(b'+') => st.size.saturating_add(size),
                    Some(_) => st.size.saturating_sub(size),
                    None => size,
                };
                sys::ftruncate(fd, new)
            });
            let _ = sys::close(fd);
            r
        });
        match result {
            Err(sys::ENOENT) if o.has(b'c') => {}
            Err(e) => status = fail(a[0], path, e),
            Ok(()) => {}
        }
    }
    status
}

pub fn dd(a: &[&str]) -> i32 {
    let (mut from, mut to, mut bs, mut count) = (None, None, 512u64, u64::MAX);
    let (mut skip, mut seek, mut notrunc, mut quiet) = (0, 0, false, false);
    if a.len() < 2 {
        warn(
            a[0],
            "uso: dd [if=] [of=] [bs=] [count=] [skip=] [seek=] [conv=notrunc]",
        );
        return 2;
    }
    for &arg in &a[1..] {
        let set = |v, slot: &mut u64| parse_size(v).map(|n| *slot = n).is_some();
        let ok = match arg.split_once('=') {
            Some(("if", v)) => {
                from = Some(v);
                true
            }
            Some(("of", v)) => {
                to = Some(v);
                true
            }
            Some(("bs", v)) => set(v, &mut bs) && (1..=1 << 24).contains(&bs),
            Some(("count", v)) => set(v, &mut count),
            Some(("skip", v)) => set(v, &mut skip),
            Some(("seek", v)) => set(v, &mut seek),
            Some(("conv", "notrunc")) => {
                notrunc = true;
                true
            }
            Some(("status", "none")) => {
                quiet = true;
                true
            }
            _ => false,
        };
        if !ok {
            warn(a[0], &format!("argumento no válido: {arg}"));
            return 2;
        }
    }
    let input = match from {
        Some(p) => match sys::openat(AT_FDCWD, p, O_RDONLY | O_CLOEXEC, 0) {
            Ok(fd) => fd,
            Err(e) => return fail(a[0], p, e),
        },
        None => 0,
    };
    let output = match to {
        Some(p) => {
            let trunc = if notrunc || seek > 0 { 0 } else { O_TRUNC };
            match sys::openat(AT_FDCWD, p, O_RDWR | O_CREAT | O_CLOEXEC | trunc, 0o666) {
                Ok(fd) => fd,
                Err(e) => return fail(a[0], p, e),
            }
        }
        None => 1,
    };
    let mut block = alloc::vec![0u8; bs as usize];
    if seek > 0 {
        let moved = seek
            .checked_mul(bs)
            .and_then(|n| isize::try_from(n).ok())
            .ok_or(sys::EINVAL)
            .and_then(|n| {
                sys::lseek(output, n, 0)?;
                if notrunc || to.is_none() {
                    Ok(())
                } else {
                    sys::ftruncate(output, n as u64)
                }
            });
        if let Err(e) = moved {
            return fail(a[0], "seek", e);
        }
    }
    let (mut records, mut total) = (0u64, 0u64);
    while records < skip.saturating_add(count) {
        let n = match sys::read(input, &mut block) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => return fail(a[0], from.unwrap_or("stdin"), e),
        };
        records += 1;
        if records <= skip {
            continue;
        }
        if let Err(e) = sys::write_all(output, &block[..n]) {
            return fail(a[0], to.unwrap_or("stdout"), e);
        }
        total += n as u64;
    }
    if !quiet {
        let copied = records.saturating_sub(skip);
        warn(a[0], &format!("{copied} bloques, {total} bytes copiados"));
    }
    0
}
