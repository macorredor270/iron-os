//! File tools. Recursive walks never follow symbolic links.

use super::text::opts;
use super::*;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_rt::sys::{O_EXCL, O_RDWR, S_IFCHR, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat};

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

pub fn cp(a: &[&str]) -> i32 {
    let o = opts!(a, "rRafp");
    let recursive = o.has(b'r') || o.has(b'R') || o.has(b'a');
    let Some((&to, sources)) = o.args.split_last().filter(|s| !s.1.is_empty()) else {
        warn(a[0], "uso: cp [-r] origen... destino");
        return 2;
    };
    let into = is_dir(to);
    if sources.len() > 1 && !into {
        warn(a[0], &format!("{to} no es una carpeta"));
        return 1;
    }
    let mut status = 0;
    for &from in sources {
        let target = if into {
            join(to, base_name(from))
        } else {
            String::from(to)
        };
        status |= copy_tree(a[0], from, &target, recursive, !recursive);
    }
    status
}

/// Octal or symbolic (`u+x,go-w`) permissions applied to `old`.
pub fn parse_mode(spec: &str, old: u32, is_dir: bool) -> Option<u32> {
    if let Ok(mode) = u32::from_str_radix(spec, 8) {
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
        if who == 0 {
            who = 0o7777;
        }
        let mut bits = 0;
        for c in clause[at + 1..].chars() {
            bits |= match c {
                'r' => 0o444,
                'w' => 0o222,
                'x' => 0o111,
                'X' if is_dir || mode & 0o111 != 0 => 0o111,
                'X' => 0,
                's' => 0o6000,
                't' => 0o1000,
                _ => return None,
            };
        }
        match clause.as_bytes()[at] {
            b'+' => mode |= bits & who,
            b'-' => mode &= !(bits & who),
            _ => mode = mode & !who | bits & who,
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
    let recursive = a.get(1) == Some(&"-R");
    let rest = &a[1 + usize::from(recursive)..];
    let [spec, files @ ..] = rest else {
        warn(a[0], "uso: chmod [-R] modo archivo...");
        return 2;
    };
    if files.is_empty() || parse_mode(spec, 0, false).is_none() {
        warn(a[0], &format!("modo no válido o faltan archivos: {spec}"));
        return 2;
    }
    let mut status = 0;
    for &file in files {
        // A link named on the command line is followed; links found inside are not.
        let top = match resolve(file) {
            Ok(t) => t,
            Err(e) => {
                status = fail(a[0], file, e);
                continue;
            }
        };
        status |= walk(a[0], &top, recursive, &mut |path, st| {
            if kind(st) == S_IFLNK {
                return Ok(());
            }
            let mode = parse_mode(spec, st.mode, kind(st) == S_IFDIR).ok_or(sys::EINVAL)?;
            sys::fchmodat(AT_FDCWD, path, mode)
        });
    }
    status
}

/// `name` or number looked up in `/etc/passwd` or `/etc/group`.
fn id_of(database: &str, name: &str) -> Option<u32> {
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

enum Test<'a> {
    Name(&'a str, bool),
    Kind(u32),
    Size(u8, u64),
    Empty,
    Print(u8),
    Delete,
    Exec(Vec<&'a str>),
}

pub fn find(a: &[&str]) -> i32 {
    let mut i = 1;
    let mut roots = Vec::new();
    while i < a.len() && !a[i].starts_with('-') && a[i] != "!" {
        roots.push(a[i]);
        i += 1;
    }
    if roots.is_empty() {
        roots.push(".");
    }
    // Groups separated by -o; each term may be negated.
    let mut groups: Vec<Vec<(bool, Test)>> = Vec::from([Vec::new()]);
    let (mut min, mut max, mut negate, mut action) = (0, usize::MAX, false, false);
    while i < a.len() {
        let word = a[i];
        i += 1;
        let value = a.get(i).copied();
        let test = match (word, value) {
            ("!" | "-not", _) => {
                negate = !negate;
                continue;
            }
            ("-a", _) => continue,
            ("-o", _) => {
                groups.push(Vec::new());
                continue;
            }
            ("-maxdepth" | "-mindepth", Some(v)) => {
                i += 1;
                let Ok(n) = v.parse() else {
                    warn(a[0], &format!("número no válido: {v}"));
                    return 2;
                };
                if word == "-maxdepth" {
                    max = n
                } else {
                    min = n
                }
                continue;
            }
            ("-name" | "-iname", Some(v)) => {
                i += 1;
                Test::Name(v, word == "-iname")
            }
            ("-type", Some(v @ ("f" | "d" | "l" | "c"))) => {
                i += 1;
                Test::Kind(match v {
                    "f" => S_IFREG,
                    "d" => S_IFDIR,
                    "l" => S_IFLNK,
                    _ => S_IFCHR,
                })
            }
            ("-size", Some(v)) => {
                i += 1;
                let sign = v
                    .bytes()
                    .next()
                    .filter(|c| b"+-".contains(c))
                    .unwrap_or(b'=');
                let digits = v.trim_start_matches(['+', '-']).trim_end_matches('c');
                let Some(n) = parse_size(digits) else {
                    warn(a[0], &format!("tamaño no válido: {v}"));
                    return 2;
                };
                Test::Size(sign, n)
            }
            ("-empty", _) => Test::Empty,
            ("-print" | "-print0", _) => {
                action = true;
                Test::Print(if word == "-print" { b'\n' } else { 0 })
            }
            ("-delete", _) => {
                action = true;
                Test::Delete
            }
            ("-exec", Some(_)) => {
                let Some(end) = a[i..].iter().position(|&w| w == ";") else {
                    warn(a[0], "-exec necesita terminar en \\;");
                    return 2;
                };
                action = true;
                let command = a[i..i + end].to_vec();
                i += end + 1;
                Test::Exec(command)
            }
            _ => {
                warn(a[0], &format!("expresión no válida: {word}"));
                return 2;
            }
        };
        if let Some(group) = groups.last_mut() {
            group.push((core::mem::take(&mut negate), test));
        }
    }
    let delete = groups.iter().flatten().any(|t| matches!(t.1, Test::Delete));
    let mut out = Out::new();
    let mut status = 0;
    for root in roots {
        let mut stack = Vec::from([(String::from(root), 0usize, false)]);
        while let Some((path, depth, expanded)) = stack.pop() {
            let st = match lstat(&path) {
                Ok(st) => st,
                Err(e) => {
                    status = fail(a[0], &path, e);
                    continue;
                }
            };
            if kind(&st) == S_IFDIR && depth < max && !expanded {
                match list(&path) {
                    Ok(names) => {
                        // With -delete a directory is visited after its contents.
                        if delete {
                            stack.push((path.clone(), depth, true));
                        }
                        for name in names.iter().rev() {
                            stack.push((join(&path, name), depth + 1, false));
                        }
                        if delete {
                            continue;
                        }
                    }
                    Err(e) => status = fail(a[0], &path, e),
                }
            }
            if depth < min {
                continue;
            }
            let mut matched = false;
            for group in &groups {
                matched = group.iter().all(|(negate, test)| {
                    let result = match test {
                        Test::Name(p, false) => glob(p.as_bytes(), base_name(&path).as_bytes()),
                        Test::Name(p, true) => glob(
                            p.to_ascii_lowercase().as_bytes(),
                            base_name(&path).to_ascii_lowercase().as_bytes(),
                        ),
                        Test::Kind(k) => kind(&st) == *k,
                        Test::Size(b'+', n) => st.size > *n,
                        Test::Size(b'-', n) => st.size < *n,
                        Test::Size(_, n) => st.size == *n,
                        Test::Empty if kind(&st) == S_IFDIR => {
                            list(&path).is_ok_and(|l| l.is_empty())
                        }
                        Test::Empty => st.size == 0,
                        Test::Print(end) => {
                            out.put(path.as_bytes());
                            out.put(&[*end]);
                            true
                        }
                        Test::Delete => {
                            let r = sys::unlinkat(AT_FDCWD, &path, kind(&st) == S_IFDIR);
                            if let Err(e) = r {
                                status = fail(a[0], &path, e);
                            }
                            r.is_ok()
                        }
                        Test::Exec(command) => {
                            out.flush();
                            let argv: Vec<String> =
                                command.iter().map(|w| w.replace("{}", &path)).collect();
                            let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
                            super::system::spawn(a[0], &argv) == 0
                        }
                    };
                    result != *negate
                });
                if matched {
                    break;
                }
            }
            if matched && !action {
                out.line(path.as_bytes());
            }
        }
    }
    out.finish(a[0], status)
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
            let size = match self.unit {
                b'h' => human(total),
                b'b' => total.to_string(),
                _ => total.div_ceil(1024).to_string(),
            };
            self.out.line(format!("{size}\t{path}").as_bytes());
        }
        total
    }
}

pub fn du(a: &[&str]) -> i32 {
    let o = opts!(a, "shabkd:");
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
    for root in roots {
        du.measure(root, 0);
    }
    du.out.finish(a[0], du.status)
}

pub fn basename(a: &[&str]) -> i32 {
    let Some(&path) = a.get(1).filter(|_| a.len() <= 3) else {
        warn(a[0], "uso: basename ruta [sufijo]");
        return 2;
    };
    let mut name = base_name(path);
    if let Some(suffix) = a.get(2) {
        name = name
            .strip_suffix(suffix)
            .filter(|n| !n.is_empty())
            .unwrap_or(name);
    }
    let mut out = Out::new();
    out.line(name.as_bytes());
    out.finish(a[0], 0)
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

pub fn realpath(a: &[&str]) -> i32 {
    let o = opts!(a, "");
    if o.args.is_empty() {
        warn(a[0], "falta la ruta");
        return 2;
    }
    let mut out = Out::new();
    let mut status = 0;
    for &path in &o.args {
        match resolve(path) {
            Ok(full) => out.line(full.as_bytes()),
            Err(e) => status = fail(a[0], path, e),
        }
    }
    out.finish(a[0], status)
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
    let o = opts!(a, "d");
    let template = o.args.first().copied().unwrap_or("/tmp/tmp.XXXXXX");
    let prefix = template.trim_end_matches('X');
    let holes = template.len() - prefix.len();
    if holes < 3 {
        warn(a[0], "la plantilla necesita al menos XXX al final");
        return 2;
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
        let made = if o.has(b'd') {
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

/// Describes contents by their first bytes.
pub fn describe(head: &[u8]) -> &'static str {
    let magic: [(&[u8], &str); 10] = [
        (b"\x7fELF", "ELF executable"),
        (b"\x89PNG\r\n", "PNG image"),
        (b"\xff\xd8\xff", "JPEG image"),
        (b"GIF8", "GIF image"),
        (b"\x1f\x8b", "gzip compressed data"),
        (b"PK\x03\x04", "Zip archive"),
        (b"%PDF", "PDF document"),
        (b"#!", "script text"),
        (b"RIFF", "RIFF data"),
        (b"070701", "cpio archive"),
    ];
    if head.is_empty() {
        "empty"
    } else if let Some(m) = magic.iter().find(|m| head.starts_with(m.0)) {
        m.1
    } else if head.get(257..262) == Some(b"ustar") {
        "tar archive"
    } else if !head
        .iter()
        .all(|&c| c >= 32 || b"\t\n\r\x0c\x1b".contains(&c))
    {
        "data"
    } else if head.is_ascii() {
        "ASCII text"
    } else if core::str::from_utf8(head).is_ok() {
        "UTF-8 text"
    } else {
        "data"
    }
}

pub fn file(a: &[&str]) -> i32 {
    let o = opts!(a, "bL");
    if o.args.is_empty() {
        warn(a[0], "falta el archivo");
        return 2;
    }
    let mut out = Out::new();
    let mut status = 0;
    for &path in &o.args {
        let found = if o.has(b'L') { stat(path) } else { lstat(path) };
        let result = found.and_then(|st| {
            Ok(match kind(&st) {
                S_IFDIR => String::from("directory"),
                S_IFLNK => format!("symbolic link to {}", read_link(path)?),
                S_IFCHR => String::from("character special"),
                S_IFREG => {
                    let mut buf = [0u8; 512];
                    let fd = sys::openat(AT_FDCWD, path, O_RDONLY | O_CLOEXEC, 0)?;
                    let n = sys::read(fd, &mut buf);
                    let _ = sys::close(fd);
                    String::from(describe(&buf[..n?]))
                }
                _ => String::from("special file"),
            })
        });
        match result {
            Ok(what) if o.has(b'b') => out.line(what.as_bytes()),
            Ok(what) => out.line(format!("{path}: {what}").as_bytes()),
            Err(e) => status = fail(a[0], path, e),
        }
    }
    out.finish(a[0], status)
}

struct Tree {
    all: bool,
    dirs_only: bool,
    out: Out,
    dirs: u64,
    files: u64,
}

impl Tree {
    fn show(&mut self, path: &str, indent: &str, depth: usize) -> Result<(), i64> {
        let mut names = list(path)?;
        names.retain(|n| {
            (self.all || !n.starts_with('.'))
                && (!self.dirs_only || lstat(&join(path, n)).is_ok_and(|s| kind(&s) == S_IFDIR))
        });
        for (i, name) in names.iter().enumerate() {
            let full = join(path, name);
            let last = i + 1 == names.len();
            let dir = lstat(&full).is_ok_and(|s| kind(&s) == S_IFDIR);
            if dir {
                self.dirs += 1;
            } else {
                self.files += 1;
            }
            let branch = if last { "└" } else { "├" };
            self.out
                .line(format!("{indent}{branch}── {name}").as_bytes());
            if dir && depth > 1 {
                let bar = if last { " " } else { "│" };
                self.show(&full, &format!("{indent}{bar}   "), depth - 1)?;
            }
        }
        Ok(())
    }
}

pub fn tree(a: &[&str]) -> i32 {
    let o = opts!(a, "adL:");
    let limit = match o.get(b'L').map(|n| number(a[0], n)) {
        Some(Ok(n)) => n as usize,
        Some(Err(c)) => return c,
        None => usize::MAX,
    };
    let root = o.args.first().copied().unwrap_or(".");
    let mut tree = Tree {
        all: o.has(b'a'),
        dirs_only: o.has(b'd'),
        out: Out::new(),
        dirs: 0,
        files: 0,
    };
    tree.out.line(root.as_bytes());
    let status = tree
        .show(root, "", limit)
        .map_or_else(|e| fail(a[0], root, e), |()| 0);
    let total = format!("\n{} directories, {} files", tree.dirs, tree.files);
    tree.out.line(total.as_bytes());
    tree.out.finish(a[0], status)
}
