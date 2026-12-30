//! `ls`, with the options and output of the GNU one.

use super::files::{human, join, kind, list, lstat, read_link, stat};
use super::live::window;
use super::system::{format_date, name_of, now};
use super::*;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cmp::Ordering;
use iron_rt::sys::{S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, Stat};

const S_IFBLK: u32 = 0o060_000;
const S_IFSOCK: u32 = 0o140_000;
const HELP: &str = "uso: ls [-1aACdFghilmnopQrRsStUvxX] [--color[=cuándo]] [--time-style=ESTILO]
               [--group-directories-first] [ruta...]
  -a todo (-A sin . ni ..)   -l detallado        -h tamaños legibles
  -t por fecha  -S por tamaño  -r al revés        -R subcarpetas
  -d la carpeta misma        -F marca el tipo    -1 uno por línea
";

pub fn mode_string(mode: u32) -> String {
    let mut s = String::with_capacity(10);
    s.push(match mode & S_IFMT {
        S_IFDIR => 'd',
        S_IFLNK => 'l',
        S_IFCHR => 'c',
        S_IFBLK => 'b',
        S_IFIFO => 'p',
        S_IFSOCK => 's',
        _ => '-',
    });
    for (shift, special, letter) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(match (mode & special != 0, bits & 1 != 0) {
            (true, true) => letter,
            (true, false) => letter.to_ascii_uppercase(),
            (false, true) => 'x',
            (false, false) => '-',
        });
    }
    s
}

/// Numbers inside names compare by value: `a2` before `a10`.
pub fn version_order(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let run = |s: &[u8], at: &mut usize| {
                let start = *at;
                while *at < s.len() && s[*at].is_ascii_digit() {
                    *at += 1;
                }
                let zeros = s[start..*at].iter().take_while(|&&c| c == b'0').count();
                start + zeros..*at
            };
            let (x, y) = (&a[run(a, &mut i)], &b[run(b, &mut j)]);
            match x.len().cmp(&y.len()).then_with(|| x.cmp(y)) {
                Ordering::Equal => {}
                other => return other,
            }
        } else {
            match a[i].cmp(&b[j]) {
                Ordering::Equal => (i, j) = (i + 1, j + 1),
                other => return other,
            }
        }
    }
    (a.len() - i).cmp(&(b.len() - j)).then_with(|| a.cmp(b))
}

#[derive(Default)]
struct Options {
    hidden: u8, // 1: -A, 2: -a
    long: bool,
    format: u8, // b'1', b'C', b'x', b'm'
    human: bool,
    classify: bool,
    slash: bool,
    recursive: bool,
    itself: bool,
    reverse: bool,
    order: u8, // 0 name, b't', b'S', b'X', b'v', b'U'
    blocks: bool,
    inode: bool,
    numeric: bool,
    no_owner: bool,
    no_group: bool,
    dirs_first: bool,
    quote_names: bool,
    color: bool,
    time_style: Option<String>,
}

struct Entry {
    name: String,
    path: String,
    st: Stat,
}

struct Ls {
    o: Options,
    tty: bool,
    width: usize,
    now: i64,
    users: BTreeMap<u32, String>,
    groups: BTreeMap<u32, String>,
    out: Out,
    status: i32,
}

fn parse<'a>(a: &[&'a str], o: &mut Options, tty: bool) -> Result<Vec<&'a str>, i32> {
    let mut paths = Vec::new();
    let mut color = "auto";
    let mut done = false;
    for &arg in &a[1..] {
        if done || arg.len() < 2 || !arg.starts_with('-') {
            paths.push(arg);
        } else if arg == "--" {
            done = true;
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = long.split_once('=').unwrap_or((long, ""));
            match name {
                "all" => o.hidden = 2,
                "almost-all" => o.hidden = 1,
                "human-readable" => o.human = true,
                "classify" => o.classify = true,
                "recursive" => o.recursive = true,
                "directory" => o.itself = true,
                "reverse" => o.reverse = true,
                "size" => o.blocks = true,
                "inode" => o.inode = true,
                "no-group" => o.no_group = true,
                "numeric-uid-gid" => (o.long, o.numeric) = (true, true),
                "color" | "colour" => color = if value.is_empty() { "always" } else { value },
                "group-directories-first" => o.dirs_first = true,
                "time-style" => o.time_style = Some(value.to_string()),
                "sort" => {
                    o.order = match value {
                        "none" => b'U',
                        "size" => b'S',
                        "time" => b't',
                        "version" => b'v',
                        "extension" => b'X',
                        _ => 0,
                    }
                }
                _ => {
                    warn("ls", &format!("opción no reconocida: '{arg}'"));
                    return Err(2);
                }
            }
        } else {
            for c in arg[1..].chars() {
                match c {
                    'a' => o.hidden = 2,
                    'A' => o.hidden = 1,
                    'l' => o.long = true,
                    '1' | 'C' | 'x' | 'm' => o.format = c as u8,
                    'h' => o.human = true,
                    'F' => o.classify = true,
                    'p' => o.slash = true,
                    'R' => o.recursive = true,
                    'd' => o.itself = true,
                    'r' => o.reverse = true,
                    't' | 'S' | 'X' | 'v' | 'U' => o.order = c as u8,
                    'f' => (o.order, o.hidden, color) = (b'U', 2, "never"),
                    's' => o.blocks = true,
                    'i' => o.inode = true,
                    'n' => (o.long, o.numeric) = (true, true),
                    'g' => (o.long, o.no_owner) = (true, true),
                    'o' => (o.long, o.no_group) = (true, true),
                    'G' => o.no_group = true,
                    'Q' => o.quote_names = true,
                    _ => {
                        warn("ls", &format!("opción no válida -- '{c}'"));
                        return Err(2);
                    }
                }
            }
        }
    }
    o.color = match color {
        "always" | "yes" | "force" => true,
        "never" | "no" | "none" => false,
        _ => tty,
    };
    Ok(paths)
}

fn extension(name: &str) -> &str {
    name.rfind('.').map_or("", |at| &name[at..])
}

/// How many columns `text` takes on screen.
fn width_of(text: &str) -> usize {
    text.chars()
        .map(|c| match c as u32 {
            0x0300..=0x036f | 0x200b..=0x200f | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f => 0,
            0x1100..=0x115f
            | 0x2e80..=0x303e
            | 0x3040..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe30..=0xfe6f
            | 0xff00..=0xff60
            | 0x1f300..=0x1faff
            | 0x20000..=0x3fffd => 2,
            _ => 1,
        })
        .sum()
}

/// Kilobytes used. `Stat` carries no block count: whole 4 KiB blocks.
fn blocks(st: &Stat) -> u64 {
    match kind(st) {
        S_IFREG | S_IFDIR => st.size.div_ceil(4096) * 4,
        _ => 0,
    }
}

impl Ls {
    fn sort(&self, entries: &mut [Entry]) {
        let o = &self.o;
        if o.order != b'U' {
            entries.sort_by(|a, b| {
                let first = match o.order {
                    b't' => {
                        (b.st.mtime_sec, b.st.mtime_nsec).cmp(&(a.st.mtime_sec, a.st.mtime_nsec))
                    }
                    b'S' => b.st.size.cmp(&a.st.size),
                    b'X' => extension(&a.name).cmp(extension(&b.name)),
                    b'v' => version_order(a.name.as_bytes(), b.name.as_bytes()),
                    _ => Ordering::Equal,
                };
                first.then_with(|| a.name.cmp(&b.name))
            });
            if o.reverse {
                entries.reverse();
            }
        }
        if o.dirs_first {
            entries.sort_by_key(|e| !stat(&e.path).is_ok_and(|s| kind(&s) == S_IFDIR));
        }
    }

    /// The name as printed, and how many columns it takes.
    fn label(&self, e: &Entry) -> (String, usize) {
        let o = &self.o;
        let mut name = e.name.clone();
        if self.tty && name.chars().any(char::is_control) {
            name = name
                .chars()
                .map(|c| if c.is_control() { '?' } else { c })
                .collect();
        }
        if o.quote_names {
            name = format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""));
        } else if self.tty && name.contains([' ', '\'', '"', '$', '&', ';', '(', ')', '*', '|']) {
            name = format!("'{}'", name.replace('\'', "'\\''"));
        }
        let mode = e.st.mode;
        let mark = match mode & S_IFMT {
            S_IFDIR if o.classify || o.slash => "/",
            S_IFLNK if o.classify && !o.long => "@",
            S_IFIFO if o.classify => "|",
            S_IFSOCK if o.classify => "=",
            S_IFREG if o.classify && mode & 0o111 != 0 => "*",
            _ => "",
        };
        let width = width_of(&name) + mark.len();
        let color = match mode & S_IFMT {
            _ if !o.color => "",
            S_IFDIR => "\x1b[1;94m",
            S_IFLNK => "\x1b[1;96m",
            S_IFCHR | S_IFBLK => "\x1b[1;93m",
            S_IFREG if mode & 0o111 != 0 => "\x1b[1;92m",
            _ => "",
        };
        if color.is_empty() {
            name.push_str(mark);
        } else {
            name = format!("{color}{name}\x1b[0m{mark}");
        }
        (name, width)
    }

    fn size(&self, bytes: u64) -> String {
        if self.o.human {
            human(bytes)
        } else {
            bytes.to_string()
        }
    }

    fn prefix(&self, st: &Stat, inode_width: usize, block_width: usize) -> String {
        let mut text = String::new();
        if self.o.inode {
            text = format!("{:>inode_width$} ", st.ino);
        }
        if self.o.blocks {
            let used = if self.o.human {
                human(blocks(st) * 1024)
            } else {
                blocks(st).to_string()
            };
            text.push_str(&format!("{used:>block_width$} "));
        }
        text
    }

    fn owner(&mut self, id: u32, group: bool) -> String {
        if self.o.numeric {
            return id.to_string();
        }
        let (cache, database) = if group {
            (&mut self.groups, "/etc/group")
        } else {
            (&mut self.users, "/etc/passwd")
        };
        cache
            .entry(id)
            .or_insert_with(|| name_of(database, id))
            .clone()
    }

    fn date(&self, seconds: i64) -> String {
        match self.o.time_style.as_deref() {
            Some(style) if style.starts_with('+') => format_date(seconds, &style[1..]),
            Some("long-iso") => format_date(seconds, "%Y-%m-%d %H:%M"),
            Some("iso") => format_date(seconds, "%m-%d %H:%M"),
            Some("full-iso") => format_date(seconds, "%Y-%m-%d %H:%M:%S.000000000 +0000"),
            // Older than six months, or in the future: the year, not the time.
            _ if seconds > self.now || self.now - seconds > 15_778_476 => {
                format_date(seconds, "%b %e  %Y")
            }
            _ => format_date(seconds, "%b %e %H:%M"),
        }
    }

    fn print(&mut self, entries: &[Entry]) {
        let widest = |f: &dyn Fn(&Entry) -> usize| entries.iter().map(f).max().unwrap_or(0);
        let inode_width = widest(&|e| e.st.ino.to_string().len());
        let block_width = widest(&|e| {
            if self.o.human {
                human(blocks(&e.st) * 1024).len()
            } else {
                blocks(&e.st).to_string().len()
            }
        });
        if self.o.long {
            return self.print_long(entries, inode_width, block_width);
        }
        let cells: Vec<(String, usize)> = entries
            .iter()
            .map(|e| {
                let prefix = self.prefix(&e.st, inode_width, block_width);
                let (name, width) = self.label(e);
                (format!("{prefix}{name}"), width + prefix.len())
            })
            .collect();
        match self.o.format {
            b'1' => {
                for (cell, _) in &cells {
                    self.out.line(cell.as_bytes());
                }
            }
            b'm' => {
                let mut used = 0;
                for (i, (cell, width)) in cells.iter().enumerate() {
                    if i > 0 {
                        let fits = used + width + 3 <= self.width;
                        self.out.put(if fits { b", " } else { b",\n" });
                        used = if fits { used + 2 } else { 0 };
                    }
                    self.out.put(cell.as_bytes());
                    used += width;
                }
                if !cells.is_empty() {
                    self.out.put(b"\n");
                }
            }
            format => self.columns(&cells, format == b'x'),
        }
    }

    /// The fewest rows whose columns, two spaces apart, fit the terminal.
    fn columns(&mut self, cells: &[(String, usize)], across: bool) {
        let n = cells.len();
        if n == 0 {
            return;
        }
        let total: usize = cells.iter().map(|c| c.1 + 2).sum();
        let mut rows = (total / (self.width + 2)).clamp(1, n);
        let (rows, widths) = loop {
            let cols = n.div_ceil(rows);
            let mut widths = alloc::vec![0; cols];
            for (i, cell) in cells.iter().enumerate() {
                let col = if across { i % cols } else { i / rows };
                widths[col] = widths[col].max(cell.1);
            }
            let line = widths.iter().sum::<usize>() + 2 * (cols - 1);
            if line <= self.width || rows >= n {
                break (rows, widths);
            }
            rows += 1;
        };
        let cols = widths.len();
        for row in 0..rows {
            let index = |col: usize| {
                if across {
                    row * cols + col
                } else {
                    col * rows + row
                }
            };
            for (col, &width) in widths.iter().enumerate() {
                let Some(cell) = cells.get(index(col)) else {
                    break;
                };
                self.out.put(cell.0.as_bytes());
                if col + 1 < cols && index(col + 1) < n {
                    for _ in cell.1..width + 2 {
                        self.out.put(b" ");
                    }
                }
            }
            self.out.put(b"\n");
        }
    }

    fn print_long(&mut self, entries: &[Entry], inode_width: usize, block_width: usize) {
        let rows: Vec<[String; 4]> = entries
            .iter()
            .map(|e| {
                let st = e.st;
                let size = if matches!(kind(&st), S_IFCHR | S_IFBLK) {
                    format!("{}, {}", st.rdev >> 8 & 0xfff, st.rdev & 0xff)
                } else {
                    self.size(st.size)
                };
                [
                    st.links.to_string(),
                    self.owner(st.uid, false),
                    self.owner(st.gid, true),
                    size,
                ]
            })
            .collect();
        let mut wide = [0; 4];
        for row in &rows {
            for (width, field) in wide.iter_mut().zip(row) {
                *width = (*width).max(field.len());
            }
        }
        for (e, [links, user, group, size]) in entries.iter().zip(&rows) {
            let mut line = self.prefix(&e.st, inode_width, block_width);
            let mode = mode_string(e.st.mode);
            line.push_str(&format!("{mode} {links:>0$}", wide[0]));
            if !self.o.no_owner {
                line.push_str(&format!(" {user:<0$}", wide[1]));
            }
            if !self.o.no_group {
                line.push_str(&format!(" {group:<0$}", wide[2]));
            }
            let date = self.date(e.st.mtime_sec as i64);
            let (name, _) = self.label(e);
            line.push_str(&format!(" {size:>0$} {date} {name}", wide[3]));
            if kind(&e.st) == S_IFLNK
                && let Ok(target) = read_link(&e.path)
            {
                line.push_str(&format!(" -> {target}"));
            }
            self.out.line(line.as_bytes());
        }
    }

    fn directory(&mut self, path: &str, header: bool) {
        let names = match list(path) {
            Ok(names) => names,
            Err(e) => {
                self.out.flush();
                fail("ls", &format!("no se puede abrir '{path}'"), e);
                self.status = self.status.max(1);
                return;
            }
        };
        let dots = (self.o.hidden == 2).then(|| [".".to_string(), "..".to_string()]);
        let mut entries: Vec<Entry> = dots
            .into_iter()
            .flatten()
            .chain(names)
            .filter(|n| self.o.hidden > 0 || !n.starts_with('.'))
            .filter_map(|name| {
                let full = join(path, &name);
                let st = lstat(&full).ok()?;
                Some(Entry {
                    name,
                    path: full,
                    st,
                })
            })
            .collect();
        self.sort(&mut entries);
        if header {
            self.out.line(format!("{path}:").as_bytes());
        }
        if self.o.long || self.o.blocks {
            let total: u64 = entries.iter().map(|e| blocks(&e.st)).sum();
            let total = if self.o.human {
                human(total * 1024)
            } else {
                total.to_string()
            };
            self.out.line(format!("total {total}").as_bytes());
        }
        self.print(&entries);
        if self.o.recursive {
            for e in entries {
                if kind(&e.st) == S_IFDIR && e.name != "." && e.name != ".." {
                    self.out.put(b"\n");
                    self.directory(&e.path, true);
                }
            }
        }
    }
}

pub fn ls(a: &[&str]) -> i32 {
    if a.get(1) == Some(&"--help") {
        let mut out = Out::new();
        out.put(HELP.as_bytes());
        return out.finish(a[0], 0);
    }
    let tty = sys::is_tty(1);
    let mut o = Options::default();
    let mut paths = match parse(a, &mut o, tty) {
        Ok(paths) => paths,
        Err(code) => return code,
    };
    if paths.is_empty() {
        paths.push(".");
    }
    if o.format == 0 {
        o.format = if tty { b'C' } else { b'1' };
    }
    let many = paths.len() > 1;
    let mut ls = Ls {
        o,
        tty,
        width: if tty { window(1).1 } else { 80 },
        now: now(),
        users: BTreeMap::new(),
        groups: BTreeMap::new(),
        out: Out::new(),
        status: 0,
    };
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    for path in paths {
        // A link named here is followed to its directory, except where the
        // link itself is what was asked about.
        let follow = !(ls.o.long || ls.o.classify || ls.o.itself) || path.ends_with('/');
        let found = if follow {
            stat(path).or_else(|_| lstat(path))
        } else {
            lstat(path)
        };
        match found {
            Ok(st) => {
                let entry = Entry {
                    name: path.to_string(),
                    path: path.to_string(),
                    st,
                };
                if kind(&st) == S_IFDIR && !ls.o.itself {
                    dirs.push(entry);
                } else {
                    files.push(entry);
                }
            }
            Err(e) => {
                fail("ls", &format!("no se puede acceder a '{path}'"), e);
                ls.status = 2;
            }
        }
    }
    ls.sort(&mut files);
    ls.sort(&mut dirs);
    ls.print(&files);
    for (i, dir) in dirs.iter().enumerate() {
        if i > 0 || !files.is_empty() {
            ls.out.put(b"\n");
        }
        ls.directory(&dir.path, many || ls.o.recursive);
    }
    let status = ls.status;
    ls.out.finish(a[0], status)
}
