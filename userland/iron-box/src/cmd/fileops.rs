//! Tools that change files (`cp`, `mv`, `rm`, `mkdir`, `ln`, `touch`), `stat`,
//! `basename`, `realpath`, `xargs` and `seq`.

use super::files::{
    base_name, copy_tree, dir_name, is_dir, join, kind, list, lstat, parse_mode, read_link,
    resolve, stat as stat_of,
};
use super::ls::mode_string;
use super::system::{environment, exec, exit_code, format_date, name_of, now, parse_date};
use super::*;
use alloc::string::ToString;
use iron_rt::sys::{S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFSOCK, Stat};

const EXDEV: i64 = 18;

fn usage(cmd: &str, text: &str) -> i32 {
    warn(cmd, &format!("uso: {cmd} {text}"));
    1
}

/// `Opts` with exit status 1 for a bad option, as these tools have in GNU.
fn parse<'a>(a: &[&'a str], spec: &str, long: &[(&str, char)]) -> Result<Opts<'a>, i32> {
    Opts::parse_long(a, spec, long).map_err(|_| 1)
}

/// Asks before doing something; anything but a yes is a no.
fn agreed(question: &str) -> bool {
    let _ = sys::write_all(2, format!("{question} ").as_bytes());
    let mut answer = Vec::new();
    let mut byte = [0u8];
    while sys::read(0, &mut byte) == Ok(1) && byte[0] != b'\n' {
        answer.push(byte[0]);
    }
    matches!(answer.first(), Some(b's' | b'S' | b'y' | b'Y'))
}

/// Sources and where each goes: into the last operand when it is a folder.
fn pairs<'a>(cmd: &str, o: &Opts<'a>, follow_target: bool) -> Result<Vec<(&'a str, String)>, i32> {
    let (sources, to) = match (o.get(b't'), o.args.split_last()) {
        (Some(folder), Some(_)) => (&o.args[..], folder),
        (None, Some((to, sources))) if !sources.is_empty() => (sources, *to),
        _ => return Err(usage(cmd, "[opciones] origen... destino")),
    };
    let into = !o.has(b'T')
        && if follow_target {
            is_dir(to)
        } else {
            lstat(to).is_ok_and(|s| kind(&s) == S_IFDIR)
        };
    if !into && (sources.len() > 1 || o.has(b't') || to.ends_with('/')) && !into {
        warn(cmd, &format!("{to}: no es una carpeta"));
        return Err(1);
    }
    Ok(sources
        .iter()
        .map(|&from| {
            let target = if into {
                join(to, base_name(from))
            } else {
                String::from(to)
            };
            (from, target)
        })
        .collect())
}

/// Whether `-i`, `-n` and `-u` let `from` replace `to`.
fn may_replace(cmd: &str, o: &Opts, from: &str, to: &str) -> bool {
    let Ok(old) = stat_of(to) else {
        return true;
    };
    if o.has(b'n') {
        return false;
    }
    if o.has(b'u') && stat_of(from).is_ok_and(|new| new.mtime_sec <= old.mtime_sec) {
        return false;
    }
    !o.has(b'i') || agreed(&format!("{cmd}: ¿reemplazar '{to}'?"))
}

/// Gives a copied tree the dates of the original.
fn keep_dates(from: &str, to: &str) {
    let Ok(st) = lstat(from) else { return };
    if kind(&st) == S_IFLNK {
        return;
    }
    if kind(&st) == S_IFDIR {
        for name in list(from).unwrap_or_default() {
            keep_dates(&join(from, &name), &join(to, &name));
        }
    }
    let _ = sys::fchmodat(AT_FDCWD, to, st.mode & 0o7777);
    let _ = sys::set_mtime(to, st.mtime_sec as i64, st.mtime_nsec as i64);
}

pub fn cp(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[
        ("recursive", 'r'),
        ("archive", 'a'),
        ("force", 'f'),
        ("preserve", 'p'),
        ("verbose", 'v'),
        ("interactive", 'i'),
        ("no-clobber", 'n'),
        ("update", 'u'),
        ("target-directory", 't'),
        ("no-target-directory", 'T'),
        ("dereference", 'L'),
        ("no-dereference", 'P'),
        ("link", 'l'),
        ("symbolic-link", 's'),
    ];
    let o = match parse(a, "rRafpvinut:TLPdHls", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let recursive = o.has(b'r') || o.has(b'R') || o.has(b'a');
    let follow = o.has(b'L') || !(recursive || o.has(b'P') || o.has(b'd'));
    let pairs = match pairs(a[0], &o, true) {
        Ok(p) => p,
        Err(code) => return code,
    };
    let mut out = Out::new();
    let mut status = 0;
    for (from, to) in pairs {
        if !may_replace(a[0], &o, from, &to) {
            continue;
        }
        let code = if o.has(b'l') || o.has(b's') {
            let made = if o.has(b'l') {
                sys::linkat(AT_FDCWD, from, AT_FDCWD, &to)
            } else {
                sys::symlinkat(from, AT_FDCWD, &to)
            };
            made.map_or_else(|e| fail(a[0], &to, e), |()| 0)
        } else {
            copy_tree(a[0], from, &to, recursive, follow)
        };
        status |= code;
        if code == 0 && (o.has(b'p') || o.has(b'a')) {
            keep_dates(from, &to);
        }
        if code == 0 && o.has(b'v') {
            out.line(format!("'{from}' -> '{to}'").as_bytes());
        }
    }
    out.finish(a[0], status)
}

/// Removes `path` and what is below it. Links are removed, never followed.
fn remove(cmd: &str, path: &str, o: &Opts, out: &mut Out) -> i32 {
    let (force, verbose, ask) = (o.has(b'f'), o.has(b'v'), o.has(b'i'));
    let st = match lstat(path) {
        Ok(st) => st,
        Err(sys::ENOENT) if force => return 0,
        Err(e) => return fail(cmd, path, e),
    };
    let folder = kind(&st) == S_IFDIR;
    if folder {
        if !(o.has(b'r') || o.has(b'R')) {
            if !o.has(b'd') {
                return fail(cmd, path, sys::EISDIR);
            }
        } else {
            let names = match list(path) {
                Ok(names) => names,
                Err(e) => return fail(cmd, path, e),
            };
            let mut status = 0;
            for name in names {
                status |= remove(cmd, &join(path, &name), o, out);
            }
            if status != 0 {
                return status;
            }
        }
    }
    if ask && !agreed(&format!("{cmd}: ¿borrar '{path}'?")) {
        return 0;
    }
    match sys::unlinkat(AT_FDCWD, path, folder) {
        Ok(()) => {
            if verbose {
                let what = if folder {
                    "removed directory"
                } else {
                    "removed"
                };
                out.line(format!("{what} '{path}'").as_bytes());
            }
            0
        }
        Err(e) => fail(cmd, path, e),
    }
}

pub fn rm(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[
        ("recursive", 'r'),
        ("force", 'f'),
        ("verbose", 'v'),
        ("dir", 'd'),
        ("interactive", 'i'),
        ("no-preserve-root", 'N'),
        ("preserve-root", 'K'),
    ];
    let o = match parse(a, "rRfvdiINK", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    if o.args.is_empty() {
        return if o.has(b'f') {
            0
        } else {
            usage(a[0], "[-rfvdi] archivo...")
        };
    }
    let mut out = Out::new();
    let mut status = 0;
    for &path in &o.args {
        let name = path.trim_end_matches('/').rsplit('/').next();
        if matches!(name, Some("." | "..")) {
            warn(a[0], &format!("no se borra '.' ni '..': {path}"));
            status = 1;
            continue;
        }
        let recursive = o.has(b'r') || o.has(b'R');
        if recursive && !o.has(b'N') && resolve(path).is_ok_and(|p| p == "/") {
            warn(a[0], "no se borra '/' (usa --no-preserve-root)");
            status = 1;
            continue;
        }
        status |= remove(a[0], path, &o, &mut out);
    }
    out.finish(a[0], status)
}

pub fn mv(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[
        ("force", 'f'),
        ("no-clobber", 'n'),
        ("interactive", 'i'),
        ("verbose", 'v'),
        ("update", 'u'),
        ("target-directory", 't'),
        ("no-target-directory", 'T'),
    ];
    let o = match parse(a, "fnivut:T", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let pairs = match pairs(a[0], &o, true) {
        Ok(p) => p,
        Err(code) => return code,
    };
    let mut out = Out::new();
    let mut status = 0;
    for (from, to) in pairs {
        if !may_replace(a[0], &o, from, &to) {
            continue;
        }
        let code = match sys::renameat(AT_FDCWD, from, AT_FDCWD, &to) {
            Ok(()) => 0,
            // Another disk: copy, and remove only what was copied whole.
            Err(EXDEV) => {
                let mut code = copy_tree(a[0], from, &to, true, false);
                if code == 0 {
                    keep_dates(from, &to);
                    if let Ok(o) = Opts::parse(&["rm", "-r"], "r") {
                        code = remove(a[0], from, &o, &mut out);
                    }
                }
                code
            }
            Err(e) => fail(a[0], from, e),
        };
        status |= code;
        if code == 0 && o.has(b'v') {
            out.line(format!("renamed '{from}' -> '{to}'").as_bytes());
        }
    }
    out.finish(a[0], status)
}

pub fn mkdir(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[("parents", 'p'), ("verbose", 'v'), ("mode", 'm')];
    let o = match parse(a, "pvm:", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    if o.args.is_empty() {
        return usage(a[0], "[-pv] [-m modo] carpeta...");
    }
    let mode = match o.get(b'm').map(|m| parse_mode(m, 0o777, true)) {
        Some(None) => {
            warn(a[0], "modo no válido");
            return 1;
        }
        Some(mode) => mode,
        None => None,
    };
    let mut out = Out::new();
    let mut status = 0;
    for &path in &o.args {
        // With -p every folder on the way, which may exist already.
        let trimmed = path.trim_end_matches('/');
        let whole = if trimmed.is_empty() { path } else { trimmed };
        let steps: Vec<&str> = if o.has(b'p') {
            whole
                .match_indices('/')
                .map(|(i, _)| &whole[..i])
                .filter(|p| !p.is_empty() && !p.ends_with('/'))
                .chain([whole])
                .collect()
        } else {
            Vec::from([whole])
        };
        for step in steps {
            match sys::mkdirat(AT_FDCWD, step, 0o777) {
                Ok(()) => {
                    if let Some(mode) = mode.filter(|_| step == whole)
                        && let Err(e) = sys::fchmodat(AT_FDCWD, step, mode)
                    {
                        status = fail(a[0], step, e);
                    }
                    if o.has(b'v') {
                        out.line(format!("{}: created directory '{step}'", a[0]).as_bytes());
                    }
                }
                Err(sys::EEXIST) if o.has(b'p') && is_dir(step) => {}
                Err(e) => {
                    status = fail(a[0], step, e);
                    break;
                }
            }
        }
    }
    out.finish(a[0], status)
}

pub fn ln(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[
        ("symbolic", 's'),
        ("force", 'f'),
        ("no-dereference", 'n'),
        ("verbose", 'v'),
        ("no-target-directory", 'T'),
        ("target-directory", 't'),
    ];
    let mut o = match parse(a, "sfnvTt:", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    if o.args.len() == 1 && !o.has(b't') {
        o.args.push(".");
    }
    let pairs = match pairs(a[0], &o, !o.has(b'n')) {
        Ok(p) => p,
        Err(code) => return code,
    };
    let mut out = Out::new();
    let mut status = 0;
    for (target, link) in pairs {
        let make = || {
            if o.has(b's') {
                sys::symlinkat(target, AT_FDCWD, &link)
            } else {
                sys::linkat(AT_FDCWD, target, AT_FDCWD, &link)
            }
        };
        let mut made = make();
        if made == Err(sys::EEXIST) && o.has(b'f') {
            made = sys::unlinkat(AT_FDCWD, &link, false).and_then(|()| make());
        }
        match made {
            Ok(()) if o.has(b'v') => {
                let arrow = if o.has(b's') { "->" } else { "=>" };
                out.line(format!("'{link}' {arrow} '{target}'").as_bytes());
            }
            Ok(()) => {}
            Err(e) => status = fail(a[0], &link, e),
        }
    }
    out.finish(a[0], status)
}

/// `[[CC]YY]MMDDhhmm[.ss]`
fn stamp(text: &str) -> Option<i64> {
    let (digits, seconds) = text.split_once('.').unwrap_or((text, "00"));
    if !digits
        .bytes()
        .chain(seconds.bytes())
        .all(|b| b.is_ascii_digit())
        || seconds.len() != 2
    {
        return None;
    }
    let this_year = format_date(now(), "%Y");
    let full = match digits.len() {
        12 => String::from(digits),
        10 if digits < "69" => format!("20{digits}"),
        10 => format!("19{digits}"),
        8 => format!("{this_year}{digits}"),
        _ => return None,
    };
    parse_date(&format!(
        "{}-{}-{} {}:{}:{seconds}",
        &full[..4],
        &full[4..6],
        &full[6..8],
        &full[8..10],
        &full[10..12]
    ))
}

pub fn touch(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[
        ("no-create", 'c'),
        ("date", 'd'),
        ("reference", 'r'),
        ("no-dereference", 'h'),
    ];
    let o = match parse(a, "camhd:t:r:f", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    if o.args.is_empty() {
        return usage(a[0], "[-c] [-d fecha | -t fecha | -r archivo] archivo...");
    }
    let mut when = None;
    if let Some(file) = o.get(b'r') {
        match stat_of(file) {
            Ok(st) => when = Some((st.mtime_sec as i64, st.mtime_nsec as i64)),
            Err(e) => return fail(a[0], file, e),
        }
    }
    let given = o.get(b'd').map(|d| (d, parse_date(d)));
    if let Some((text, parsed)) = given.or(o.get(b't').map(|t| (t, stamp(t)))) {
        let Some(seconds) = parsed else {
            warn(a[0], &format!("fecha no válida: {text}"));
            return 1;
        };
        when = Some((seconds, 0));
    }
    let mut status = 0;
    for &path in &o.args {
        let set = || match when {
            Some((sec, nsec)) => sys::set_mtime(path, sec, nsec),
            None => sys::utimensat(AT_FDCWD, path),
        };
        let done = match set() {
            Err(sys::ENOENT) if o.has(b'c') => Ok(()),
            Err(sys::ENOENT) => {
                let flags = O_WRONLY | O_CREAT | O_CLOEXEC;
                sys::openat(AT_FDCWD, path, flags, 0o666).and_then(|fd| {
                    let _ = sys::close(fd);
                    if when.is_some() { set() } else { Ok(()) }
                })
            }
            other => other,
        };
        if let Err(e) = done {
            status = fail(a[0], path, e);
        }
    }
    status
}

fn kind_name(st: &Stat) -> &'static str {
    match kind(st) {
        S_IFDIR => "directory",
        S_IFLNK => "symbolic link",
        S_IFCHR => "character special file",
        S_IFBLK => "block special file",
        S_IFIFO => "fifo",
        S_IFSOCK => "socket",
        _ if st.size == 0 => "regular empty file",
        _ => "regular file",
    }
}

fn stat_field(c: u8, path: &str, st: &Stat) -> Option<String> {
    let date = || {
        format!(
            "{}.{:09} {}",
            format_date(st.mtime_sec as i64, "%Y-%m-%d %H:%M:%S"),
            st.mtime_nsec,
            format_date(st.mtime_sec as i64, "%z")
        )
    };
    Some(match c {
        b'n' => String::from(path),
        b'N' if kind(st) == S_IFLNK => {
            format!("'{path}' -> '{}'", read_link(path).unwrap_or_default())
        }
        b'N' => format!("'{path}'"),
        b's' => st.size.to_string(),
        b'b' => (st.size.div_ceil(4096) * 8).to_string(),
        b'B' => String::from("512"),
        b'o' => String::from("4096"),
        b'f' => format!("{:x}", st.mode),
        b'a' => format!("{:o}", st.mode & 0o7777),
        b'A' => mode_string(st.mode),
        b'F' => String::from(kind_name(st)),
        b'h' => st.links.to_string(),
        b'i' => st.ino.to_string(),
        b'u' => st.uid.to_string(),
        b'g' => st.gid.to_string(),
        b'U' => name_of("/etc/passwd", st.uid),
        b'G' => name_of("/etc/group", st.gid),
        b'X' | b'Y' | b'Z' => st.mtime_sec.to_string(),
        b'x' | b'y' | b'z' => date(),
        b'W' => String::from("0"),
        b'w' => String::from("-"),
        b'd' | b'D' => String::from("0"),
        b't' => format!("{:x}", st.rdev >> 8),
        b'T' => format!("{:x}", st.rdev & 0xff),
        b'%' => String::from("%"),
        _ => return None,
    })
}

pub fn stat(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[("format", 'c'), ("printf", 'P'), ("dereference", 'L')];
    let o = match parse(a, "c:LP:t", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    if o.args.is_empty() {
        return usage(a[0], "[-L] [-c formato] archivo...");
    }
    // The names of links are quoted by `%N` only when asked for.
    let normal = "  File: @\n  Size: %-10s\tBlocks: %-10b IO Block: %-6o %F\n\
        Inode: %-11i Links: %h\n\
        Access: (%04a/%A)  Uid: (%5u/%8U)   Gid: (%5g/%8G)\nModify: %y";
    let format = o.get(b'P').or(o.get(b'c')).unwrap_or(normal);
    let mut out = Out::new();
    let mut status = 0;
    for &path in &o.args {
        let st = match if o.has(b'L') {
            stat_of(path)
        } else {
            lstat(path)
        } {
            Ok(st) => st,
            Err(e) => {
                status = fail(a[0], path, e);
                continue;
            }
        };
        let f = format.as_bytes();
        let mut line = Vec::new();
        let mut i = 0;
        while i < f.len() {
            let c = f[i];
            i += 1;
            if c == b'@' && core::ptr::eq(format, normal) {
                line.extend_from_slice(path.as_bytes());
                if kind(&st) == S_IFLNK {
                    let target = read_link(path).unwrap_or_default();
                    line.extend_from_slice(format!(" -> {target}").as_bytes());
                }
                continue;
            }
            if c == b'\\' && o.has(b'P') && i < f.len() {
                i += 1;
                line.push(match f[i - 1] {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'0' => 0,
                    other => other,
                });
                continue;
            }
            if c != b'%' {
                line.push(c);
                continue;
            }
            let start = i;
            while i < f.len() && matches!(f[i], b'-' | b'0'..=b'9') {
                i += 1;
            }
            let spec = core::str::from_utf8(&f[start..i]).unwrap_or("");
            let Some(value) = f.get(i).and_then(|&c| stat_field(c, path, &st)) else {
                line.extend_from_slice(&f[start - 1..(i + 1).min(f.len())]);
                i += 1;
                continue;
            };
            i += 1;
            let width: usize = spec.trim_start_matches(['-', '0']).parse().unwrap_or(0);
            let pad = width.min(4096).saturating_sub(value.chars().count());
            let fill = if spec.starts_with('0') { b'0' } else { b' ' };
            if !spec.starts_with('-') {
                line.resize(line.len() + pad, fill);
            }
            line.extend_from_slice(value.as_bytes());
            if spec.starts_with('-') {
                line.resize(line.len() + pad, b' ');
            }
        }
        out.put(&line);
        if !o.has(b'P') {
            out.put(b"\n");
        }
    }
    out.finish(a[0], status)
}

pub fn basename(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[("multiple", 'a'), ("suffix", 's'), ("zero", 'z')];
    let o = match parse(a, "+as:z", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let many = o.has(b'a') || o.has(b's');
    let (names, suffix) = match o.args[..] {
        [] => return usage(a[0], "ruta [sufijo] | -a [-s sufijo] ruta..."),
        _ if many => (&o.args[..], o.get(b's').unwrap_or("")),
        [_] => (&o.args[..], ""),
        [_, suffix] => (&o.args[..1], suffix),
        _ => return usage(a[0], "ruta [sufijo] | -a [-s sufijo] ruta..."),
    };
    let mut out = Out::new();
    for path in names {
        let name = if path.is_empty() { "" } else { base_name(path) };
        let short = name.strip_suffix(suffix).filter(|n| !n.is_empty());
        out.put(short.unwrap_or(name).as_bytes());
        out.put(if o.has(b'z') { b"\0" } else { b"\n" });
    }
    out.finish(a[0], 0)
}

/// The path from folder `base` to `path`, both absolute and resolved.
fn relative(path: &str, base: &str) -> String {
    let parts = |p: &str| -> Vec<String> {
        p.split('/')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    };
    let (path, base) = (parts(path), parts(base));
    let same = path.iter().zip(&base).take_while(|(a, b)| a == b).count();
    let mut out: Vec<&str> = core::iter::repeat_n("..", base.len() - same).collect();
    out.extend(path[same..].iter().map(String::as_str));
    if out.is_empty() {
        String::from(".")
    } else {
        out.join("/")
    }
}

/// `resolve`, letting the end of the path (or with `any`, all of it) not exist.
fn resolve_missing(path: &str, any: bool) -> Result<String, i64> {
    match resolve(path) {
        Err(sys::ENOENT | sys::ENOTDIR) if any || lstat(dir_name(path)).is_ok() => {
            if dir_name(path) == path {
                return Ok(String::from(path));
            }
            let folder = resolve_missing(dir_name(path), any)?;
            Ok(match base_name(path) {
                "." => folder,
                ".." => String::from(dir_name(&folder)),
                name => join(&folder, name),
            })
        }
        other => other,
    }
}

pub fn realpath(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[
        ("canonicalize-existing", 'e'),
        ("canonicalize-missing", 'm'),
        ("quiet", 'q'),
        ("strip", 's'),
        ("no-symlinks", 's'),
        ("relative-to", 'R'),
        ("zero", 'z'),
    ];
    let o = match parse(a, "emqsR:z", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    if o.args.is_empty() {
        return usage(a[0], "[-em] [--relative-to=carpeta] ruta...");
    }
    let base = match o.get(b'R').map(|b| (b, resolve_missing(b, true))) {
        Some((_, Ok(base))) => Some(base),
        Some((b, Err(e))) => return fail(a[0], b, e),
        None => None,
    };
    let mut out = Out::new();
    let mut status = 0;
    for &path in &o.args {
        let found = if o.has(b'e') {
            resolve(path)
        } else {
            resolve_missing(path, o.has(b'm'))
        };
        match found {
            Ok(full) => {
                let shown = base.as_ref().map_or(full.clone(), |b| relative(&full, b));
                out.put(shown.as_bytes());
                out.put(if o.has(b'z') { b"\0" } else { b"\n" });
            }
            Err(_) if o.has(b'q') => status = 1,
            Err(e) => status = fail(a[0], path, e),
        }
    }
    out.finish(a[0], status)
}

// --- xargs -------------------------------------------------------------------

struct Runner<'a> {
    cmd: &'a str,
    base: Vec<&'a str>,
    trace: bool,
    /// How many run at once, and how many are running.
    most: usize,
    running: usize,
    status: i32,
    ran: bool,
}

impl Runner<'_> {
    fn reap(&mut self) {
        if let Ok((_, status)) = sys::waitpid(-1, 0) {
            match exit_code(status) {
                0 => {}
                code @ (126 | 127) => self.status = code,
                255 => self.status = 124,
                _ => self.status = 123,
            }
        }
        self.running -= 1;
    }
    /// Runs the command once; words replace `mark` in it or go at the end.
    fn run(&mut self, words: &[String], mark: Option<&str>) {
        self.ran = true;
        let argv: Vec<String> = match mark {
            Some(mark) => {
                let word = words.first().map_or("", String::as_str);
                self.base.iter().map(|b| b.replace(mark, word)).collect()
            }
            None => {
                let base = self.base.iter().map(|&b| String::from(b));
                base.chain(words.iter().cloned()).collect()
            }
        };
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        if self.trace {
            let _ = sys::write_all(2, format!("{}\n", argv.join(" ")).as_bytes());
        }
        while self.running >= self.most {
            self.reap();
        }
        match sys::fork() {
            Ok(0) => {
                // The list is read from standard input: the command gets none.
                if let Ok(null) = sys::openat(AT_FDCWD, "/dev/null", O_RDONLY, 0) {
                    let _ = sys::dup2(null, 0);
                }
                sys::exit_group(exec(self.cmd, &argv, &environment()))
            }
            Ok(_) => self.running += 1,
            Err(e) => self.status = fail(self.cmd, "fork", e),
        }
    }
}

pub fn xargs(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[
        ("null", '0'),
        ("no-run-if-empty", 'r'),
        ("max-args", 'n'),
        ("max-lines", 'L'),
        ("max-procs", 'P'),
        ("replace", 'I'),
        ("delimiter", 'd'),
        ("verbose", 't'),
        ("arg-file", 'a'),
    ];
    let o = match parse(a, "+0rtn:L:P:I:d:a:s:E:", LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let count = |c: u8, other: usize| match o.get(c).map(|n| number(a[0], n)) {
        Some(Ok(n)) => Ok(n as usize),
        Some(Err(_)) => Err(1),
        None => Ok(other),
    };
    let (Ok(most), Ok(per_line), Ok(parallel)) =
        (count(b'n', usize::MAX), count(b'L', 0), count(b'P', 1))
    else {
        return 1;
    };
    if most == 0 {
        warn(a[0], "-n necesita al menos 1");
        return 1;
    }
    let delimiter = match o.get(b'd') {
        Some("\\n") => Some(b'\n'),
        Some("\\t") => Some(b'\t'),
        Some("\\0") => Some(0),
        Some(d) if d.len() == 1 => Some(d.as_bytes()[0]),
        Some(_) => {
            warn(a[0], "el delimitador es un solo carácter");
            return 1;
        }
        None if o.has(b'0') => Some(0),
        None => None,
    };
    let mark = o.get(b'I');
    let data = match read_all(o.get(b'a').unwrap_or("-")) {
        Ok(data) => data,
        Err(e) => return fail(a[0], o.get(b'a').unwrap_or("stdin"), e),
    };
    // Words, and the line each came from.
    let mut words: Vec<(String, usize)> = Vec::new();
    if let Some(d) = delimiter {
        let data = data.strip_suffix(&[d]).unwrap_or(&data);
        if !data.is_empty() {
            words.extend(
                data.split(|&b| b == d)
                    .map(text)
                    .enumerate()
                    .map(|(i, w)| (w, i)),
            );
        }
    } else {
        // Blanks part words (only line ends with -I); quotes and backslashes keep them.
        let (mut word, mut some, mut quote, mut line) = (Vec::new(), false, 0u8, 0);
        let mut i = 0;
        while i <= data.len() {
            let c = data.get(i).copied();
            i += 1;
            match c {
                Some(c) if quote != 0 => {
                    if c == quote {
                        quote = 0;
                    } else if c == b'\n' {
                        warn(a[0], "comillas sin cerrar");
                        return 1;
                    } else {
                        word.push(c);
                    }
                }
                Some(c @ (b'\'' | b'"')) => (quote, some) = (c, true),
                Some(b'\\') if i < data.len() => {
                    word.push(data[i]);
                    some = true;
                    i += 1;
                }
                Some(c @ (b' ' | b'\t')) if mark.is_some() => {
                    if some {
                        word.push(c);
                    }
                }
                None | Some(b' ' | b'\t' | b'\n') => {
                    if some {
                        words.push((text(&word), line));
                        word.clear();
                        some = false;
                    }
                    line += usize::from(c == Some(b'\n'));
                }
                Some(c) => {
                    word.push(c);
                    some = true;
                }
            }
        }
        if quote != 0 {
            warn(a[0], "comillas sin cerrar");
            return 1;
        }
    }
    let mut runner = Runner {
        cmd: a[0],
        base: if o.args.is_empty() {
            Vec::from(["echo"])
        } else {
            o.args.clone()
        },
        trace: o.has(b't'),
        most: if parallel == 0 { 64 } else { parallel },
        running: 0,
        status: 0,
        ran: false,
    };
    let mut pending: Vec<String> = Vec::new();
    let (mut bytes, mut first) = (0, 0);
    for (word, line) in words {
        if mark.is_some() {
            runner.run(&[word], mark);
            continue;
        }
        // Stay well under the kernel's argument size limit.
        let full = pending.len() >= most
            || bytes + word.len() >= 32 * 1024
            || (per_line > 0 && line >= first + per_line);
        if full && !pending.is_empty() {
            runner.run(&pending, None);
            pending.clear();
            bytes = 0;
        }
        if pending.is_empty() {
            first = line;
        }
        bytes += word.len() + 1;
        pending.push(word);
    }
    if !pending.is_empty() || (!runner.ran && mark.is_none() && !o.has(b'r')) {
        runner.run(&pending, None);
    }
    while runner.running > 0 {
        runner.reap();
    }
    runner.status
}

// --- seq ---------------------------------------------------------------------

/// A decimal number as an integer and its decimals.
fn decimal(text: &str) -> Option<(i128, usize)> {
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (whole, part) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && part.is_empty() || part.len() > 12 {
        return None;
    }
    let joined = format!("{whole}{part}");
    if !joined.bytes().all(|b| b.is_ascii_digit()) || joined.len() > 30 {
        return None;
    }
    let n: i128 = joined.parse().ok()?;
    let n = if text.starts_with('-') { -n } else { n };
    Some((n, part.len()))
}

fn show_decimal(n: i128, places: usize) -> String {
    if places == 0 {
        return n.to_string();
    }
    let unit = 10i128.pow(places as u32);
    let sign = if n < 0 { "-" } else { "" };
    let n = n.abs();
    format!("{sign}{}.{:0places$}", n / unit, n % unit)
}

/// `%g`, `%f` and `%e` of `printf` with flags, width and precision, for `seq -f`.
fn show_format(format: &str, n: i128, places: usize) -> Option<String> {
    let at = format.find('%')?;
    let rest = &format[at + 1..];
    let end = rest.find(['g', 'f', 'e'])?;
    let spec = &rest[..end];
    let flags: String = spec
        .chars()
        .take_while(|c| matches!(c, '-' | '0' | '+' | ' '))
        .collect();
    let (width, precision) = spec[flags.len()..]
        .split_once('.')
        .map_or((&spec[flags.len()..], None), |(w, p)| (w, Some(p)));
    let width: usize = if width.is_empty() {
        0
    } else {
        width.parse().ok()?
    };
    let mut value = if rest.as_bytes()[end] == b'f' {
        let want: usize = precision.map_or(Some(6), |p| p.parse().ok())?;
        let scaled = if want >= places {
            n * 10i128.pow((want - places).min(12) as u32)
        } else {
            let unit = 10i128.pow((places - want) as u32);
            (n + n.signum() * unit / 2) / unit
        };
        show_decimal(scaled, want)
    } else {
        let v = show_decimal(n, places);
        if v.contains('.') {
            String::from(v.trim_end_matches('0').trim_end_matches('.'))
        } else {
            v
        }
    };
    if flags.contains('+') && n >= 0 {
        value.insert(0, '+');
    }
    let pad = width.min(4096).saturating_sub(value.len());
    let value = if flags.contains('-') {
        format!("{value}{}", " ".repeat(pad))
    } else if flags.contains('0') {
        let sign = usize::from(value.starts_with(['-', '+']));
        format!("{}{}{}", &value[..sign], "0".repeat(pad), &value[sign..])
    } else {
        format!("{}{value}", " ".repeat(pad))
    };
    Some(format!("{}{value}{}", &format[..at], &rest[end + 1..]))
}

pub fn seq(a: &[&str]) -> i32 {
    // Negative numbers are operands, so options are parsed by hand.
    let (mut sep, mut format, mut equal) = ("\n", None, false);
    let mut i = 1;
    while let Some(&word) = a.get(i) {
        let value = |i: &mut usize| {
            if word.len() > 2 {
                Some(&word[2..])
            } else {
                *i += 1;
                a.get(*i).copied()
            }
        };
        if word == "-w" || word == "--equal-width" {
            equal = true;
        } else if let Some(s) = word.strip_prefix("--separator=") {
            sep = s;
        } else if let Some(f) = word.strip_prefix("--format=") {
            format = Some(f);
        } else if word.starts_with("-s") {
            sep = value(&mut i).unwrap_or("\n");
        } else if word.starts_with("-f") {
            format = value(&mut i);
        } else {
            if word == "--" {
                i += 1;
            }
            break;
        }
        i += 1;
    }
    let words = a.get(i..).unwrap_or(&[]);
    let mut numbers = Vec::new();
    for word in words {
        match decimal(word) {
            Some(n) => numbers.push(n),
            None => {
                warn(a[0], &format!("número no válido: {word}"));
                return 1;
            }
        }
    }
    let one = (1, 0);
    let [first, step, last] = match numbers[..] {
        [last] => [one, one, last],
        [first, last] => [first, one, last],
        [first, step, last] => [first, step, last],
        _ => return usage(a[0], "[-w] [-s sep] [-f formato] [primero [paso]] último"),
    };
    if step.0 == 0 {
        warn(a[0], "el paso no puede ser 0");
        return 1;
    }
    // Whole numbers of the smallest decimal, so nothing is rounded.
    let places = first.1.max(step.1);
    let fine = places.max(last.1);
    let scale = |(n, p): (i128, usize)| n * 10i128.pow((fine - p) as u32);
    let (mut n, step, last) = (scale(first), scale(step), scale(last));
    let shrink = 10i128.pow((fine - places) as u32);
    let end = (last - n) / step * step + n;
    let width = if equal {
        let len = |n: i128| show_decimal(n / shrink, places).len();
        len(n).max(len(end))
    } else {
        0
    };
    let mut out = Out::new();
    let mut any = false;
    while (step > 0 && n <= last || step < 0 && n >= last) && !out.failed() {
        if any {
            out.put(sep.as_bytes());
        }
        any = true;
        let value = n / shrink;
        let shown = match format {
            Some(f) => match show_format(f, value, places) {
                Some(s) => s,
                None => {
                    warn(a[0], &format!("formato no válido: {f}"));
                    return 1;
                }
            },
            None => {
                let v = show_decimal(value, places);
                let sign = usize::from(v.starts_with('-'));
                let zeros = "0".repeat(width.saturating_sub(v.len()));
                format!("{}{zeros}{}", &v[..sign], &v[sign..])
            }
        };
        out.put(shown.as_bytes());
        n += step;
    }
    if any {
        out.put(b"\n");
    }
    out.finish(a[0], 0)
}
