//! `grep` and `find`.

use super::files::{base_name, glob, join, kind, list, lstat, parse_mode, read_link, stat};
use super::ls::mode_string;
use super::regex::Regex;
use super::system::{environment, exec, exit_code, format_date, name_of, now, spawn};
use super::*;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::ToString;
use iron_rt::sys::{S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFREG, S_IFSOCK, Stat};

// --- grep --------------------------------------------------------------------

/// What a line must hold, and how.
struct Pattern<'a> {
    fixed: Vec<&'a [u8]>,
    compiled: Vec<Regex>,
    icase: bool,
    word: bool,
    whole: bool,
}

impl Pattern<'_> {
    fn next(&self, line: &[u8], from: usize) -> Option<(usize, usize)> {
        let fixed = self.fixed.iter().filter_map(|p| {
            let n = p.len();
            (from..=line.len().checked_sub(n)?)
                .find(|&i| {
                    let part = &line[i..i + n];
                    part == *p || (self.icase && part.eq_ignore_ascii_case(p))
                })
                .map(|i| (i, i + n))
        });
        let compiled = self.compiled.iter().filter_map(|r| r.find(line, from)?[0]);
        fixed
            .chain(compiled)
            .min_by_key(|m| (m.0, usize::MAX - m.1))
    }

    /// The matches of a line: all of them, or just the first.
    fn hits(&self, line: &[u8], all: bool) -> Vec<(usize, usize)> {
        let word = |c: Option<&u8>| c.is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_');
        let mut hits = Vec::new();
        let mut at = 0;
        while at <= line.len() {
            let Some((s, e)) = self.next(line, at) else {
                break;
            };
            let good = (!self.whole || (s == 0 && e == line.len()))
                && (!self.word || (!word(line[..s].last()) && !word(line.get(e))));
            if good {
                hits.push((s, e));
                if !all {
                    break;
                }
            }
            // A rejected match may hide another that starts inside it.
            at = if good && e > s { e } else { s + 1 };
        }
        hits
    }
}

/// Files to search: the arguments, and with `-r` what is below them.
fn searched(cmd: &str, o: &Opts, status: &mut i32) -> Vec<String> {
    let recursive = o.has(b'r') || o.has(b'R');
    let mut roots: Vec<String> = o.args.iter().map(|&s| String::from(s)).collect();
    let bare = roots.is_empty() && recursive;
    if roots.is_empty() {
        roots.push(String::from(if recursive { "." } else { "-" }));
    }
    if !recursive {
        return roots;
    }
    let chosen = |name: &str| {
        let any = |c| o.all(c).any(|p| glob(p.as_bytes(), name.as_bytes()));
        (!o.has(b'N') || any(b'N')) && !any(b'X')
    };
    let mut files = Vec::new();
    let mut stack: Vec<(String, bool)> = roots.into_iter().rev().map(|r| (r, true)).collect();
    while let Some((path, top)) = stack.pop() {
        if path == "-" {
            files.push(path);
            continue;
        }
        // Links are followed only when named, or with -R.
        let st = if top || o.has(b'R') {
            stat(&path)
        } else {
            lstat(&path)
        };
        match st {
            Err(e) => {
                if !o.has(b's') {
                    fail(cmd, &path, e);
                }
                *status = 2;
            }
            Ok(st) if kind(&st) == S_IFDIR => {
                let name = base_name(&path);
                if !top && o.all(b'D').any(|p| glob(p.as_bytes(), name.as_bytes())) {
                    continue;
                }
                match list(&path) {
                    Ok(names) => stack.extend(names.iter().rev().map(|n| {
                        let below = if bare && path == "." {
                            n.clone()
                        } else {
                            join(&path, n)
                        };
                        (below, false)
                    })),
                    Err(e) => {
                        fail(cmd, &path, e);
                        *status = 2;
                    }
                }
            }
            Ok(st) if top || kind(&st) == S_IFREG => {
                if chosen(base_name(&path)) {
                    files.push(path);
                }
            }
            Ok(_) => {}
        }
    }
    files
}

pub fn grep(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[
        ("ignore-case", 'i'),
        ("invert-match", 'v'),
        ("line-number", 'n'),
        ("count", 'c'),
        ("files-with-matches", 'l'),
        ("files-without-match", 'L'),
        ("only-matching", 'o'),
        ("quiet", 'q'),
        ("silent", 'q'),
        ("line-regexp", 'x'),
        ("word-regexp", 'w'),
        ("extended-regexp", 'E'),
        ("fixed-strings", 'F'),
        ("perl-regexp", 'P'),
        ("with-filename", 'H'),
        ("no-filename", 'h'),
        ("no-messages", 's'),
        ("recursive", 'r'),
        ("dereference-recursive", 'R'),
        ("text", 'a'),
        ("byte-offset", 'b'),
        ("null-data", 'z'),
        ("null", 'Z'),
        ("regexp", 'e'),
        ("file", 'f'),
        ("max-count", 'm'),
        ("after-context", 'A'),
        ("before-context", 'B'),
        ("context", 'C'),
        ("include", 'N'),
        ("exclude", 'X'),
        ("exclude-dir", 'D'),
        ("color", 'k'),
        ("colour", 'k'),
        ("line-buffered", 'u'),
    ];
    let spec = "ivncloqxwEFGPHhsrRLIabzZukye:f:m:A:B:C:N:X:D:";
    let mut o = match Opts::parse_long(a, spec, LONG) {
        Ok(o) => o,
        Err(code) => return code,
    };
    // Patterns come from -e, -f or the first operand; each line is one.
    let mut texts: Vec<String> = o.all(b'e').map(String::from).collect();
    for path in o.all(b'f') {
        match read_all(path) {
            Ok(data) => texts.push(text(data.strip_suffix(b"\n").unwrap_or(&data))),
            Err(e) => {
                fail(a[0], path, e);
                return 2;
            }
        }
    }
    if !o.has(b'e') && !o.has(b'f') {
        if o.args.is_empty() {
            warn(a[0], "falta el patrón");
            return 2;
        }
        texts.push(String::from(o.args.remove(0)));
    }
    let lines: Vec<&str> = texts.iter().flat_map(|t| t.split('\n')).collect();
    let mut pattern = Pattern {
        fixed: Vec::new(),
        compiled: Vec::new(),
        icase: o.has(b'i') || o.has(b'y'),
        word: o.has(b'w'),
        whole: o.has(b'x'),
    };
    if o.has(b'F') {
        pattern.fixed = lines.iter().map(|l| l.as_bytes()).collect();
    } else {
        for p in lines {
            match Regex::new(p.as_bytes(), o.has(b'E') || o.has(b'P'), pattern.icase) {
                Some(r) => pattern.compiled.push(r),
                None => {
                    warn(a[0], &format!("patrón no válido: {p}"));
                    return 2;
                }
            }
        }
    }
    let count = |c: u8, other: u64| match o.get(c) {
        Some(n) => number(a[0], n),
        None => Ok(other),
    };
    let (around, limit) = match (count(b'C', 0), count(b'm', u64::MAX)) {
        (Ok(c), Ok(m)) => (c, m),
        _ => return 2,
    };
    let (Ok(before), Ok(after)) = (count(b'B', around), count(b'A', around)) else {
        return 2;
    };
    let context = before + after > 0 || o.has(b'C');
    let mut status = 0;
    let files = searched(a[0], &o, &mut status);
    let recursive = o.has(b'r') || o.has(b'R');
    let names = (o.has(b'H') || files.len() > 1 || recursive) && !o.has(b'h');
    let color = match o.get(b'k') {
        Some("always") => true,
        Some("" | "auto") => sys::is_tty(1),
        _ => false,
    };
    let paint = |code: &str, s: &str| {
        if color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            String::from(s)
        }
    };
    let only = o.has(b'o') && !o.has(b'v');
    let silent = o.has(b'q') || o.has(b'l') || o.has(b'L') || o.has(b'c');
    let end = if o.has(b'z') { 0 } else { b'\n' };
    let mut out = Out::new();
    let (mut any, mut parted) = (false, false);
    for path in &files {
        let mut input = match Input::open(path) {
            Ok(input) => input,
            Err(e) => {
                if !o.has(b's') {
                    fail(a[0], path, e);
                }
                status = 2;
                continue;
            }
        };
        let shown = if path == "-" {
            "(entrada estándar)"
        } else {
            path
        };
        let binary = !o.has(b'a') && !o.has(b'z') && input.peek().contains(&0);
        if binary && o.has(b'I') {
            continue;
        }
        let head = |sep: char, line: u64, at: usize, out: &mut Out| {
            if names {
                out.put(paint("35", shown).as_bytes());
                if o.has(b'Z') {
                    out.put(b"\0");
                } else {
                    out.put(paint("36", &sep.to_string()).as_bytes());
                }
            }
            for (on, n) in [(o.has(b'n'), line), (o.has(b'b'), at as u64)] {
                if on {
                    out.put(paint("32", &n.to_string()).as_bytes());
                    out.put(paint("36", &sep.to_string()).as_bytes());
                }
            }
        };
        let (mut line, mut n, mut found) = (Vec::new(), 0u64, 0u64);
        let (mut offset, mut printed, mut trailing) = (0usize, 0u64, 0u64);
        let mut earlier: VecDeque<(u64, usize, Vec<u8>)> = VecDeque::new();
        while (found < limit || trailing > 0) && input.until(end, &mut line) && !out.failed() {
            n += 1;
            let start = offset;
            offset += line.len() + 1;
            let hits = if found < limit {
                pattern.hits(&line, o.has(b'o') || color)
            } else {
                Vec::new()
            };
            let selected = found < limit && hits.is_empty() == o.has(b'v');
            if !selected {
                if trailing > 0 {
                    trailing -= 1;
                    if !only {
                        head('-', n, start, &mut out);
                        out.put(&line);
                        out.put(&[end]);
                    }
                    printed = n;
                } else if before > 0 && !silent {
                    if earlier.len() as u64 == before {
                        earlier.pop_front();
                    }
                    earlier.push_back((n, start, line.clone()));
                }
                continue;
            }
            found += 1;
            any = true;
            if silent {
                if !o.has(b'c') || o.has(b'q') {
                    break;
                }
                continue;
            }
            if binary {
                out.flush();
                warn(a[0], &format!("{shown}: el archivo binario coincide"));
                break;
            }
            let first = earlier.front().map_or(n, |e| e.0);
            if context && parted && (printed == 0 || first > printed + 1) {
                out.line(paint("36", "--").as_bytes());
            }
            parted = true;
            for (n, at, text) in earlier.drain(..) {
                if !only {
                    head('-', n, at, &mut out);
                    out.put(&text);
                    out.put(&[end]);
                }
            }
            if only {
                for &(s, e) in hits.iter().filter(|h| h.1 > h.0) {
                    head(':', n, start + s, &mut out);
                    out.put(paint("1;31", &text(&line[s..e])).as_bytes());
                    out.put(&[end]);
                }
            } else {
                head(':', n, start, &mut out);
                let mut at = 0;
                for &(s, e) in hits.iter().filter(|h| color && h.1 > h.0) {
                    out.put(&line[at..s]);
                    out.put(paint("1;31", &text(&line[s..e])).as_bytes());
                    at = e;
                }
                out.put(&line[at..]);
                out.put(&[end]);
            }
            printed = n;
            trailing = after;
        }
        if input.error != 0 {
            if !o.has(b's') {
                fail(a[0], path, input.error);
            }
            status = 2;
        }
        if o.has(b'q') {
            if any {
                break;
            }
        } else if (o.has(b'l') && found > 0) || (o.has(b'L') && found == 0) {
            out.put(paint("35", shown).as_bytes());
            out.put(if o.has(b'Z') { b"\0" } else { b"\n" });
            any |= o.has(b'L');
        } else if o.has(b'c') && !o.has(b'l') && !o.has(b'L') {
            if names {
                out.put(format!("{shown}:").as_bytes());
            }
            out.line(found.to_string().as_bytes());
        }
    }
    let code = if status != 0 && !(o.has(b'q') && any) {
        2
    } else {
        i32::from(!any)
    };
    out.finish(a[0], code)
}

// --- find --------------------------------------------------------------------

/// A number that must be more (`+n`), less (`-n`) or equal.
#[derive(Clone, Copy)]
struct Count(u8, u64);

impl Count {
    fn parse(text: &str) -> Option<Count> {
        let sign = match text.as_bytes().first()? {
            c @ (b'+' | b'-') => *c,
            _ => b'=',
        };
        let digits = text.trim_start_matches(['+', '-']);
        Some(Count(sign, digits.parse().ok()?))
    }
    fn holds(self, n: u64) -> bool {
        match self.0 {
            b'+' => n > self.1,
            b'-' => n < self.1,
            _ => n == self.1,
        }
    }
}

enum Expr<'a> {
    All(Vec<Expr<'a>>),
    Any(Vec<Expr<'a>>),
    Not(Box<Expr<'a>>),
    Always(bool),
    Name(&'a str, bool),
    Path(&'a str, bool),
    Regex(Regex),
    Type(Vec<u32>),
    Size(Count, u64),
    Empty,
    /// Bits, and whether all (`-`), any (`/`) or exactly these.
    Perm(u32, u8),
    Owner(u32, bool),
    /// Age in units of so many seconds.
    Age(Count, u64),
    Newer(u64, u64),
    Links(Count),
    Inode(u64),
    Print(u8),
    Printf(&'a str),
    Ls,
    Delete,
    Prune,
    Quit,
    /// Command, whether in the file's folder, and where `+` keeps its files.
    Exec(Vec<&'a str>, bool, Option<usize>),
}

struct Parser<'a> {
    cmd: &'a str,
    words: &'a [&'a str],
    at: usize,
    min: usize,
    max: usize,
    depth_first: bool,
    acts: bool,
    batches: usize,
}

impl<'a> Parser<'a> {
    fn bad<T>(&self, what: &str) -> Result<T, i32> {
        warn(self.cmd, &format!("expresión no válida: {what}"));
        Err(1)
    }
    fn any(&mut self) -> Result<Expr<'a>, i32> {
        let mut list = Vec::from([self.all()?]);
        while matches!(self.words.get(self.at), Some(&"-o" | &"-or")) {
            self.at += 1;
            list.push(self.all()?);
        }
        Ok(if list.len() == 1 {
            list.remove(0)
        } else {
            Expr::Any(list)
        })
    }
    fn all(&mut self) -> Result<Expr<'a>, i32> {
        let mut list = Vec::new();
        while let Some(&word) = self.words.get(self.at) {
            match word {
                "-o" | "-or" | ")" => break,
                "-a" | "-and" => self.at += 1,
                _ => list.push(self.one()?),
            }
        }
        if list.is_empty() {
            return self.bad(
                self.words
                    .get(self.at)
                    .copied()
                    .unwrap_or("falta un término"),
            );
        }
        Ok(Expr::All(list))
    }
    fn one(&mut self) -> Result<Expr<'a>, i32> {
        let word = self.words[self.at];
        self.at += 1;
        match word {
            "!" | "-not" => {
                if self.at == self.words.len() {
                    return self.bad(word);
                }
                return Ok(Expr::Not(Box::new(self.one()?)));
            }
            "(" => {
                let inner = self.any()?;
                if self.words.get(self.at) != Some(&")") {
                    return self.bad("falta )");
                }
                self.at += 1;
                return Ok(inner);
            }
            "-true" => return Ok(Expr::Always(true)),
            "-false" => return Ok(Expr::Always(false)),
            "-empty" => return Ok(Expr::Empty),
            "-prune" => return Ok(Expr::Prune),
            "-depth" => {
                self.depth_first = true;
                return Ok(Expr::Always(true));
            }
            "-xdev" | "-mount" | "-noleaf" | "-follow" => return Ok(Expr::Always(true)),
            "-print" | "-print0" | "-delete" | "-ls" | "-quit" => {
                self.acts |= word != "-quit";
                return Ok(match word {
                    "-print" => Expr::Print(b'\n'),
                    "-print0" => Expr::Print(0),
                    "-ls" => Expr::Ls,
                    "-quit" => Expr::Quit,
                    _ => {
                        self.depth_first = true;
                        Expr::Delete
                    }
                });
            }
            "-exec" | "-execdir" => {
                let rest = &self.words[self.at..];
                let end = (0..rest.len())
                    .find(|&i| rest[i] == ";" || (rest[i] == "+" && i > 0 && rest[i - 1] == "{}"));
                let Some(end) = end.filter(|&e| e > 0) else {
                    warn(
                        self.cmd,
                        &format!("{word} necesita terminar en \\; o en {{}} +"),
                    );
                    return Err(1);
                };
                self.at += end + 1;
                self.acts = true;
                let many = rest[end] == "+";
                let command = rest[..end - usize::from(many)].to_vec();
                let batch = many.then(|| {
                    self.batches += 1;
                    self.batches - 1
                });
                return Ok(Expr::Exec(command, word == "-execdir", batch));
            }
            _ => {}
        }
        let Some(&value) = self.words.get(self.at) else {
            return self.bad(word);
        };
        self.at += 1;
        let made = match word {
            "-maxdepth" | "-mindepth" => value.parse().ok().map(|n| {
                *(if word == "-maxdepth" {
                    &mut self.max
                } else {
                    &mut self.min
                }) = n;
                Expr::Always(true)
            }),
            "-name" => Some(Expr::Name(value, false)),
            "-iname" => Some(Expr::Name(value, true)),
            "-path" | "-wholename" => Some(Expr::Path(value, false)),
            "-ipath" | "-iwholename" => Some(Expr::Path(value, true)),
            "-regextype" => Some(Expr::Always(true)),
            "-regex" | "-iregex" => {
                Regex::new(value.as_bytes(), false, word == "-iregex").map(Expr::Regex)
            }
            "-type" | "-xtype" => value
                .split(',')
                .map(|t| match t {
                    "f" => Some(S_IFREG),
                    "d" => Some(S_IFDIR),
                    "l" => Some(S_IFLNK),
                    "c" => Some(S_IFCHR),
                    "b" => Some(S_IFBLK),
                    "p" => Some(S_IFIFO),
                    "s" => Some(S_IFSOCK),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .map(Expr::Type),
            "-size" => {
                let (number, unit) = match value.as_bytes().last() {
                    Some(b'c') => (&value[..value.len() - 1], 1),
                    Some(b'w') => (&value[..value.len() - 1], 2),
                    Some(b'b') => (&value[..value.len() - 1], 512),
                    Some(b'k') => (&value[..value.len() - 1], 1 << 10),
                    Some(b'M') => (&value[..value.len() - 1], 1 << 20),
                    Some(b'G') => (&value[..value.len() - 1], 1 << 30),
                    _ => (value, 512),
                };
                Count::parse(number).map(|n| Expr::Size(n, unit))
            }
            "-perm" => {
                let (how, mode) = match value.as_bytes().first() {
                    Some(&c @ (b'-' | b'/')) => (c, &value[1..]),
                    _ => (b'=', value),
                };
                parse_mode(mode, 0, false).map(|m| Expr::Perm(m, how))
            }
            "-user" | "-uid" | "-group" | "-gid" => {
                let group = matches!(word, "-group" | "-gid");
                let database = if group { "/etc/group" } else { "/etc/passwd" };
                let id = super::files::id_of(database, value).or_else(|| value.parse().ok());
                let Some(id) = id else {
                    warn(self.cmd, &format!("{value}: nombre desconocido"));
                    return Err(1);
                };
                Some(Expr::Owner(id, group))
            }
            "-mtime" | "-ctime" | "-atime" => Count::parse(value).map(|c| Expr::Age(c, 86400)),
            "-mmin" | "-cmin" | "-amin" => Count::parse(value).map(|c| Expr::Age(c, 60)),
            "-newer" | "-samefile" => match stat(value) {
                Ok(st) if word == "-newer" => Some(Expr::Newer(st.mtime_sec, st.mtime_nsec)),
                Ok(st) => Some(Expr::Inode(st.ino)),
                Err(e) => return Err(fail(self.cmd, value, e)),
            },
            "-links" => Count::parse(value).map(Expr::Links),
            "-inum" => value.parse().ok().map(Expr::Inode),
            "-printf" => {
                self.acts = true;
                Some(Expr::Printf(value))
            }
            _ => {
                return self.bad(word);
            }
        };
        match made {
            Some(expr) => Ok(expr),
            None => self.bad(&format!("{word} {value}")),
        }
    }
}

struct Finder<'a> {
    cmd: &'a str,
    root: &'a str,
    now: u64,
    out: Out,
    status: i32,
    pruned: bool,
    quit: bool,
    batches: Vec<Vec<String>>,
}

impl Finder<'_> {
    fn check(&mut self, e: &Expr, path: &str, depth: usize, st: &Stat) -> bool {
        match e {
            Expr::All(list) => list.iter().all(|e| self.check(e, path, depth, st)),
            Expr::Any(list) => list.iter().any(|e| self.check(e, path, depth, st)),
            Expr::Not(e) => !self.check(e, path, depth, st),
            Expr::Always(b) => *b,
            Expr::Name(p, icase) | Expr::Path(p, icase) => {
                let subject = if matches!(e, Expr::Name(..)) {
                    base_name(path)
                } else {
                    path
                };
                if *icase {
                    glob(
                        p.to_ascii_lowercase().as_bytes(),
                        subject.to_ascii_lowercase().as_bytes(),
                    )
                } else {
                    glob(p.as_bytes(), subject.as_bytes())
                }
            }
            Expr::Regex(r) => r
                .find(path.as_bytes(), 0)
                .is_some_and(|c| c[0] == Some((0, path.len()))),
            Expr::Type(kinds) => kinds.contains(&kind(st)),
            Expr::Size(n, unit) => n.holds(st.size.div_ceil(*unit)),
            Expr::Empty if kind(st) == S_IFDIR => list(path).is_ok_and(|l| l.is_empty()),
            Expr::Empty => kind(st) == S_IFREG && st.size == 0,
            Expr::Perm(m, how) => {
                let mode = st.mode & 0o7777;
                match how {
                    b'-' => mode & m == *m,
                    b'/' => *m == 0 || mode & m != 0,
                    _ => mode == *m,
                }
            }
            Expr::Owner(id, group) => *id == if *group { st.gid } else { st.uid },
            Expr::Age(n, unit) => n.holds(self.now.saturating_sub(st.mtime_sec) / unit),
            Expr::Newer(sec, nsec) => (st.mtime_sec, st.mtime_nsec) > (*sec, *nsec),
            Expr::Links(n) => n.holds(st.links.into()),
            Expr::Inode(ino) => st.ino == *ino,
            Expr::Print(end) => {
                self.out.put(path.as_bytes());
                self.out.put(&[*end]);
                true
            }
            Expr::Printf(format) => {
                let line = self.printf(format, path, depth, st);
                self.out.put(&line);
                true
            }
            Expr::Ls => {
                let date = format_date(st.mtime_sec as i64, "%b %e %H:%M");
                let user = name_of("/etc/passwd", st.uid);
                let group = name_of("/etc/group", st.gid);
                let link = match read_link(path) {
                    Ok(to) if kind(st) == S_IFLNK => format!(" -> {to}"),
                    _ => String::new(),
                };
                self.out.line(
                    format!(
                        "{:>9} {:>6} {} {:>3} {user:<8} {group:<8} {:>8} {date} {path}{link}",
                        st.ino,
                        st.size.div_ceil(4096) * 4,
                        mode_string(st.mode),
                        st.links,
                        st.size
                    )
                    .as_bytes(),
                );
                true
            }
            Expr::Delete => {
                if path == "." {
                    return true;
                }
                match sys::unlinkat(AT_FDCWD, path, kind(st) == S_IFDIR) {
                    Ok(()) => true,
                    Err(e) => {
                        self.status = fail(self.cmd, path, e);
                        false
                    }
                }
            }
            Expr::Prune => {
                self.pruned = true;
                true
            }
            Expr::Quit => {
                self.quit = true;
                true
            }
            Expr::Exec(_, _, Some(batch)) => {
                self.batches[*batch].push(String::from(path));
                true
            }
            Expr::Exec(command, dir, None) => {
                self.out.flush();
                let here = format!("./{}", base_name(path));
                let name = if *dir { here.as_str() } else { path };
                let argv: Vec<String> = command.iter().map(|w| w.replace("{}", name)).collect();
                let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
                if !*dir {
                    return spawn(self.cmd, &argv) == 0;
                }
                match sys::fork() {
                    Ok(0) => {
                        let ok = sys::chdir(super::files::dir_name(path)).is_ok();
                        sys::exit_group(if ok {
                            exec(self.cmd, &argv, &environment())
                        } else {
                            126
                        })
                    }
                    Ok(pid) => sys::waitpid(pid, 0).is_ok_and(|(_, s)| exit_code(s) == 0),
                    Err(e) => {
                        self.status = fail(self.cmd, "fork", e);
                        false
                    }
                }
            }
        }
    }

    fn printf(&self, format: &str, path: &str, depth: usize, st: &Stat) -> Vec<u8> {
        let f = format.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < f.len() {
            let c = f[i];
            i += 1;
            let next = f.get(i).copied();
            match (c, next) {
                (b'\\', Some(e)) => {
                    i += 1;
                    out.push(match e {
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        b'0' => 0,
                        other => other,
                    });
                }
                (b'%', Some(_)) => {
                    let mut width = String::new();
                    while let Some(&d @ (b'-' | b'0'..=b'9' | b'.')) = f.get(i) {
                        width.push(char::from(d));
                        i += 1;
                    }
                    let kind_of = f.get(i).copied().unwrap_or(b'%');
                    i += 1;
                    let below = path
                        .strip_prefix(self.root)
                        .map_or("", |p| p.trim_start_matches('/'));
                    let value = match kind_of {
                        b'p' => String::from(path),
                        b'f' => String::from(base_name(path)),
                        b'h' => match path.rfind('/') {
                            Some(0) => String::from("/"),
                            Some(at) => String::from(&path[..at]),
                            None => String::from("."),
                        },
                        b'P' => String::from(below),
                        b'H' => String::from(self.root),
                        b's' => st.size.to_string(),
                        b'k' => (st.size.div_ceil(4096) * 4).to_string(),
                        b'b' => (st.size.div_ceil(4096) * 8).to_string(),
                        b'd' => depth.to_string(),
                        b'm' => format!("{:o}", st.mode & 0o7777),
                        b'M' => mode_string(st.mode),
                        b'n' => st.links.to_string(),
                        b'i' => st.ino.to_string(),
                        b'u' => name_of("/etc/passwd", st.uid),
                        b'g' => name_of("/etc/group", st.gid),
                        b'U' => st.uid.to_string(),
                        b'G' => st.gid.to_string(),
                        b'l' if kind(st) == S_IFLNK => read_link(path).unwrap_or_default(),
                        b'l' => String::new(),
                        b'y' => String::from(match kind(st) {
                            S_IFDIR => "d",
                            S_IFLNK => "l",
                            S_IFCHR => "c",
                            S_IFBLK => "b",
                            S_IFIFO => "p",
                            S_IFSOCK => "s",
                            _ => "f",
                        }),
                        b't' => format_date(st.mtime_sec as i64, "%a %b %e %H:%M:%S %Y"),
                        b'T' | b'A' | b'C' => {
                            let what = f.get(i).copied().unwrap_or(b'@');
                            i += 1;
                            if what == b'@' {
                                format!("{}.{:09}0", st.mtime_sec, st.mtime_nsec)
                            } else {
                                format_date(st.mtime_sec as i64, &format!("%{}", what as char))
                            }
                        }
                        b'%' => String::from("%"),
                        other => format!("%{}", other as char),
                    };
                    let left = width.starts_with('-');
                    let pad = width
                        .trim_start_matches('-')
                        .split('.')
                        .next()
                        .and_then(|w| w.parse::<usize>().ok())
                        .unwrap_or(0)
                        .min(4096)
                        .saturating_sub(value.chars().count());
                    if !left {
                        out.resize(out.len() + pad, b' ');
                    }
                    out.extend_from_slice(value.as_bytes());
                    if left {
                        out.resize(out.len() + pad, b' ');
                    }
                }
                _ => out.push(c),
            }
        }
        out
    }
}

/// Runs what `-exec ... {} +` gathered, in pieces the kernel accepts.
fn run_batches(e: &Expr, finder: &mut Finder) {
    match e {
        Expr::All(list) | Expr::Any(list) => list.iter().for_each(|e| run_batches(e, finder)),
        Expr::Not(e) => run_batches(e, finder),
        Expr::Exec(command, _, Some(batch)) => {
            let files = core::mem::take(&mut finder.batches[*batch]);
            finder.out.flush();
            let mut at = 0;
            while at < files.len() {
                let (mut end, mut bytes) = (at, 0);
                while end < files.len() && (end == at || bytes + files[end].len() < 32 * 1024) {
                    bytes += files[end].len() + 1;
                    end += 1;
                }
                let mut argv = command.clone();
                argv.extend(files[at..end].iter().map(String::as_str));
                if spawn(finder.cmd, &argv) != 0 {
                    finder.status = 1;
                }
                at = end;
            }
        }
        _ => {}
    }
}

pub fn find(a: &[&str]) -> i32 {
    let mut i = 1;
    let mut follow = false;
    while let Some(&("-L" | "-H" | "-P")) = a.get(i) {
        follow = a[i] == "-L";
        i += 1;
    }
    let mut roots = Vec::new();
    while i < a.len() && !a[i].starts_with('-') && !matches!(a[i], "!" | "(") {
        roots.push(a[i]);
        i += 1;
    }
    if roots.is_empty() {
        roots.push(".");
    }
    let mut parser = Parser {
        cmd: a[0],
        words: &a[i..],
        at: 0,
        min: 0,
        max: usize::MAX,
        depth_first: false,
        acts: false,
        batches: 0,
    };
    let expr = if parser.words.is_empty() {
        Expr::Always(true)
    } else {
        match parser.any() {
            Ok(expr) if parser.at == parser.words.len() => expr,
            Ok(_) => {
                let word = parser.words[parser.at];
                return parser.bad::<()>(word).unwrap_err();
            }
            Err(code) => return code,
        }
    };
    let (min, max, depth_first, acts) = (parser.min, parser.max, parser.depth_first, parser.acts);
    let mut finder = Finder {
        cmd: a[0],
        root: "",
        now: now().max(0) as u64,
        out: Out::new(),
        status: 0,
        pruned: false,
        quit: false,
        batches: (0..parser.batches).map(|_| Vec::new()).collect(),
    };
    for root in roots {
        finder.root = root;
        // `true` marks a folder whose contents were already visited.
        let mut stack = Vec::from([(String::from(root), 0usize, false)]);
        while let Some((path, depth, after)) = stack.pop() {
            if finder.quit || finder.out.failed() {
                break;
            }
            let st = match if follow { stat(&path) } else { lstat(&path) } {
                Ok(st) => st,
                Err(_) if follow && lstat(&path).is_ok() => match lstat(&path) {
                    Ok(st) => st,
                    Err(_) => continue,
                },
                Err(e) => {
                    finder.status = fail(a[0], &path, e);
                    continue;
                }
            };
            let folder = kind(&st) == S_IFDIR && depth < max;
            let visit = |finder: &mut Finder| {
                finder.pruned = false;
                if depth >= min && finder.check(&expr, &path, depth, &st) && !acts {
                    finder.out.line(path.as_bytes());
                }
            };
            if after || !depth_first || !folder {
                visit(&mut finder);
            }
            if after || !folder || (!depth_first && finder.pruned) {
                continue;
            }
            if depth_first {
                stack.push((path.clone(), depth, true));
            }
            match list(&path) {
                Ok(names) => stack.extend(
                    names
                        .iter()
                        .rev()
                        .map(|name| (join(&path, name), depth + 1, false)),
                ),
                Err(e) => finder.status = fail(a[0], &path, e),
            }
        }
    }
    run_batches(&expr, &mut finder);
    let status = finder.status;
    finder.out.finish(a[0], status)
}
