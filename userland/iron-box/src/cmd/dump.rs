//! `od`, `hexdump`, `nl`, `cal`, `tree` and `file`.

use super::files::{glob, human, join, kind, list, lstat, read_link, stat};
use super::system::{civil, days_from_civil, english, local_offset, month_name, now};
use super::text::{opts, opts_long};
use super::*;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_rt::sys::{S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFREG, S_IFSOCK};

/// One output line per format of `od -t`.
#[derive(Clone, Copy)]
struct Format {
    kind: u8,
    size: usize,
    /// `z`: the letters at the end of the line.
    letters: bool,
}

fn formats(spec: &str) -> Option<Vec<Format>> {
    let mut out = Vec::new();
    let b = spec.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let kind = b[i];
        i += 1;
        let mut size = if matches!(kind, b'a' | b'c') { 1 } else { 4 };
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i > start {
            size = spec[start..i].parse().ok()?;
        } else if let Some(letter) = b.get(i) {
            let named = match letter {
                b'C' => 1,
                b'S' => 2,
                b'I' => 4,
                b'L' => 8,
                _ => 0,
            };
            if named != 0 {
                size = named;
                i += 1;
            }
        }
        if !matches!(kind, b'a' | b'c' | b'd' | b'o' | b'u' | b'x')
            || !matches!(size, 1 | 2 | 4 | 8)
        {
            return None;
        }
        let letters = b.get(i) == Some(&b'z');
        i += usize::from(letters);
        out.push(Format {
            kind,
            size,
            letters,
        });
    }
    (!out.is_empty()).then_some(out)
}

impl Format {
    /// Width of one item without the blank before it.
    fn width(self) -> usize {
        let place = self.size.trailing_zeros() as usize;
        match self.kind {
            b'a' | b'c' => 3,
            b'x' => self.size * 2,
            b'o' => [3, 6, 11, 22][place],
            b'd' => [4, 6, 11, 20][place],
            _ => [3, 5, 10, 20][place],
        }
    }
    fn show(self, bytes: &[u8]) -> String {
        let mut raw = [0u8; 8];
        raw[..bytes.len()].copy_from_slice(bytes);
        let n = u64::from_le_bytes(raw);
        let w = self.width();
        match self.kind {
            b'x' => format!("{n:0w$x}"),
            b'o' => format!("{n:0w$o}"),
            b'u' => format!("{n:>w$}"),
            b'd' => {
                let shift = 64 - self.size * 8;
                format!("{:>w$}", ((n << shift) as i64) >> shift)
            }
            kind => {
                let c = bytes[0];
                let name = match c {
                    b'\n' if kind == b'c' => "\\n".into(),
                    b'\t' if kind == b'c' => "\\t".into(),
                    b'\r' if kind == b'c' => "\\r".into(),
                    0 if kind == b'c' => "\\0".into(),
                    7 if kind == b'c' => "\\a".into(),
                    8 if kind == b'c' => "\\b".into(),
                    11 if kind == b'c' => "\\v".into(),
                    12 if kind == b'c' => "\\f".into(),
                    33..=126 => String::from(c as char),
                    b' ' if kind == b'c' => " ".into(),
                    _ if kind == b'c' => format!("{c:03o}"),
                    _ => {
                        const NAMES: [&str; 33] = [
                            "nul", "soh", "stx", "etx", "eot", "enq", "ack", "bel", "bs", "ht",
                            "nl", "vt", "ff", "cr", "so", "si", "dle", "dc1", "dc2", "dc3", "dc4",
                            "nak", "syn", "etb", "can", "em", "sub", "esc", "fs", "gs", "rs", "us",
                            "sp",
                        ];
                        let c = c & 0x7f;
                        match NAMES.get(usize::from(c)) {
                            Some(name) => (*name).into(),
                            None if c == 127 => "del".into(),
                            None => String::from(c as char),
                        }
                    }
                };
                format!("{name:>3}")
            }
        }
    }
}

/// `N`, `0xN`, `0N`, with `b` (512), `k` or `m`.
fn count(text: &str) -> Option<u64> {
    let (digits, unit) = match text.bytes().last()? {
        b'b' if !text.starts_with("0x") => (&text[..text.len() - 1], 512),
        b'k' | b'K' => (&text[..text.len() - 1], 1024),
        b'm' | b'M' => (&text[..text.len() - 1], 1 << 20),
        _ => (text, 1),
    };
    let n = if let Some(hex) = digits.strip_prefix("0x") {
        u64::from_str_radix(hex, 16)
    } else if digits.len() > 1 && digits.starts_with('0') {
        u64::from_str_radix(digits, 8)
    } else {
        digits.parse()
    };
    n.ok()?.checked_mul(unit)
}

struct Blocks {
    size: usize,
    skip: u64,
    most: u64,
    /// Show repeated lines instead of `*`.
    all: bool,
}

/// Calls `body` with the offset and bytes of each line, all inputs joined.
fn blocks(
    cmd: &str,
    files: &[&str],
    how: &Blocks,
    out: &mut Out,
    mut body: impl FnMut(u64, &[u8], &mut Out),
) -> (u64, i32) {
    let mut block: Vec<u8> = Vec::with_capacity(how.size);
    let mut last: Vec<u8> = Vec::new();
    let (mut starred, mut passed, mut offset) = (false, 0u64, how.skip);
    let end = how.skip.saturating_add(how.most);
    let mut emit = |block: &[u8], offset: u64, out: &mut Out, full: bool| {
        if !how.all && full && block == last {
            if !starred {
                out.line(b"*");
                starred = true;
            }
            return;
        }
        starred = false;
        last.clear();
        last.extend_from_slice(block);
        body(offset, block, out);
    };
    let status = each_input(cmd, files, |_, input| {
        while passed < end && !out.failed() {
            let Some(b) = input.byte() else { break };
            passed += 1;
            if passed <= how.skip {
                continue;
            }
            block.push(b);
            if block.len() == how.size {
                emit(&block, offset, out, true);
                offset += how.size as u64;
                block.clear();
            }
        }
    });
    if !block.is_empty() {
        emit(&block, offset, out, false);
        offset += block.len() as u64;
    }
    (offset, status)
}

pub fn od(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[
        ("format", 't'),
        ("address-radix", 'A'),
        ("skip-bytes", 'j'),
        ("read-bytes", 'N'),
        ("width", 'w'),
        ("output-duplicates", 'v'),
    ];
    let o = match Opts::parse_long(a, "abcdosxilt:A:j:N:w:v", LONG) {
        Ok(o) => o,
        Err(_) => return 1,
    };
    let mut wanted = Vec::new();
    for spec in o.all(b't') {
        match formats(spec) {
            Some(list) => wanted.extend(list),
            None => {
                warn(a[0], &format!("tipo no válido: {spec}"));
                return 1;
            }
        }
    }
    for (flag, kind, size) in [
        (b'a', b'a', 1),
        (b'b', b'o', 1),
        (b'c', b'c', 1),
        (b'd', b'u', 2),
        (b'o', b'o', 2),
        (b's', b'd', 2),
        (b'x', b'x', 2),
        (b'i', b'd', 4),
        (b'l', b'd', 8),
    ] {
        if o.has(flag) {
            wanted.push(Format {
                kind,
                size,
                letters: false,
            });
        }
    }
    if wanted.is_empty() {
        wanted.push(Format {
            kind: b'o',
            size: 2,
            letters: false,
        });
    }
    let number = |flag: u8, other: u64| match o.get(flag).map(count) {
        Some(Some(n)) => Ok(n),
        Some(None) => Err(1),
        None => Ok(other),
    };
    let (Ok(skip), Ok(most), Ok(width)) =
        (number(b'j', 0), number(b'N', u64::MAX), number(b'w', 16))
    else {
        warn(a[0], "número no válido");
        return 1;
    };
    let how = Blocks {
        size: width.clamp(1, 4096) as usize,
        skip,
        most,
        all: o.has(b'v'),
    };
    let radix = o.get(b'A').unwrap_or("o");
    let address = |n: u64| match radix {
        "n" => String::new(),
        "x" => format!("{n:06x}"),
        "d" => format!("{n:07}"),
        _ => format!("{n:07o}"),
    };
    // With several formats every byte takes the widest one's room.
    let room = |f: &Format| (f.width() + 1).div_ceil(f.size);
    let widest = wanted.iter().map(room).max().unwrap_or(1);
    let single = wanted.len() == 1;
    let mut out = Out::new();
    let (end, status) = blocks(a[0], &o.args, &how, &mut out, |at, block, out| {
        for (i, f) in wanted.iter().enumerate() {
            let head = address(at);
            let mut line = if i == 0 { head } else { " ".repeat(head.len()) };
            let cell = if single {
                f.width() + 1
            } else {
                widest * f.size
            };
            for item in block.chunks(f.size) {
                line.push_str(&format!("{:>cell$}", f.show(item)));
            }
            if f.letters {
                let missing = (how.size - block.len()) / f.size * cell;
                line.push_str(&" ".repeat(missing));
                let shown = |&c: &u8| {
                    if (32..127).contains(&c) {
                        c as char
                    } else {
                        '.'
                    }
                };
                line.push_str(&format!(
                    "  >{}<",
                    block.iter().map(shown).collect::<String>()
                ));
            }
            out.line(line.as_bytes());
        }
    });
    if radix != "n" {
        out.line(address(end).as_bytes());
    }
    out.finish(a[0], status)
}

pub fn hexdump(a: &[&str]) -> i32 {
    let o = opts!(a, "Cbcdoxvn:s:");
    let canonical = o.has(b'C') || super::files::base_name(a[0]) == "hd";
    let number = |flag: u8, other: u64| o.get(flag).map_or(Some(other), count);
    let (Some(most), Some(skip)) = (number(b'n', u64::MAX), number(b's', 0)) else {
        warn(a[0], "número no válido");
        return 1;
    };
    let how = Blocks {
        size: 16,
        skip,
        most,
        all: o.has(b'v'),
    };
    let mut out = Out::new();
    let (end, status) = blocks(a[0], &o.args, &how, &mut out, |at, block, out| {
        if !canonical {
            let mut line = format!("{at:07x}");
            let (size, cell) = match () {
                () if o.has(b'b') || o.has(b'c') => (1, 4),
                () if o.has(b'd') || o.has(b'o') || o.has(b'x') => (2, 8),
                () => (2, 5),
            };
            for i in 0..16 / size {
                let shown = block.get(i * size..).filter(|b| !b.is_empty()).map(|b| {
                    let n = u16::from_le_bytes([
                        b[0],
                        if size == 2 {
                            *b.get(1).unwrap_or(&0)
                        } else {
                            0
                        },
                    ]);
                    if o.has(b'b') {
                        format!("{n:03o}")
                    } else if o.has(b'c') {
                        Format {
                            kind: b'c',
                            size: 1,
                            letters: false,
                        }
                        .show(&b[..1])
                    } else if o.has(b'd') {
                        format!("{n:05}")
                    } else if o.has(b'o') {
                        format!("{n:06o}")
                    } else {
                        format!("{n:04x}")
                    }
                });
                line.push_str(&format!("{:>cell$}", shown.unwrap_or_default()));
            }
            return out.line(line.as_bytes());
        }
        let mut line = format!("{at:08x} ");
        for i in 0..16 {
            if i == 8 {
                line.push(' ');
            }
            match block.get(i) {
                Some(c) => line += &format!(" {c:02x}"),
                None => line += "   ",
            }
        }
        line += "  |";
        line.extend(block.iter().map(|&c| {
            if (32..127).contains(&c) {
                c as char
            } else {
                '.'
            }
        }));
        line.push('|');
        out.line(line.as_bytes());
    });
    if end > 0 {
        let last = if canonical {
            format!("{end:08x}")
        } else {
            format!("{end:07x}")
        };
        out.line(last.as_bytes());
    }
    out.finish(a[0], status)
}

pub fn nl(a: &[&str]) -> i32 {
    let o = match Opts::parse(a, "b:w:s:n:v:i:h:f:pl:") {
        Ok(o) => o,
        Err(_) => return 1,
    };
    let number = |c: u8, other: i64| o.get(c).map_or(Some(other), |n| n.parse().ok());
    let (Some(width), Some(first), Some(step)) =
        (number(b'w', 6), number(b'v', 1), number(b'i', 1))
    else {
        warn(a[0], "número no válido");
        return 1;
    };
    let width = width.clamp(1, 1000) as usize;
    let separator = o.get(b's').unwrap_or("\t");
    let style = o.get(b'b').unwrap_or("t");
    let regex = match style.strip_prefix('p') {
        Some(p) => match super::regex::Regex::new(p.as_bytes(), false, false) {
            Some(re) => Some(re),
            None => {
                warn(a[0], "patrón no válido");
                return 1;
            }
        },
        None => None,
    };
    let mut n = first;
    let mut out = Out::new();
    let status = each_input(a[0], &o.args, |_, input| {
        let mut line = Vec::new();
        while input.line(&mut line) && !out.failed() {
            let numbered = match (&regex, style) {
                (Some(re), _) => re.find(&line, 0).is_some(),
                (_, "a") => true,
                (_, "n") => false,
                _ => !line.is_empty(),
            };
            if numbered {
                let shown = match o.get(b'n') {
                    Some("ln") => format!("{n:<width$}"),
                    Some("rz") => format!("{n:0>width$}"),
                    _ => format!("{n:>width$}"),
                };
                out.put(shown.as_bytes());
                out.put(separator.as_bytes());
                n += step;
            } else {
                out.put(" ".repeat(width + separator.len()).as_bytes());
            }
            out.line(&line);
        }
    });
    out.finish(a[0], status)
}

// --- cal ---------------------------------------------------------------------

/// Title, weekday names and six weeks, each 20 columns wide.
fn month_lines(year: i64, month: u32, monday: bool, with_year: bool, today: i64) -> Vec<String> {
    let first = days_from_civil(year, month, 1);
    let next = days_from_civil(
        year + i64::from(month == 12),
        if month == 12 { 1 } else { month + 1 },
        1,
    );
    let title = if with_year {
        format!("{} {year}", month_name(month))
    } else {
        String::from(month_name(month))
    };
    let names = match (english(), monday) {
        (true, false) => "Su Mo Tu We Th Fr Sa",
        (true, true) => "Mo Tu We Th Fr Sa Su",
        (false, false) => "do lu ma mi ju vi sá",
        (false, true) => "lu ma mi ju vi sá do",
    };
    let room = 20usize.saturating_sub(title.chars().count());
    // An odd blank goes to the left.
    let left = room.div_ceil(2);
    let mut lines = Vec::from([
        format!("{}{title}{}", " ".repeat(left), " ".repeat(room - left)),
        String::from(names),
    ]);
    // 1 January 1970 was a Thursday.
    let start = (first + if monday { 3 } else { 4 }).rem_euclid(7);
    for week in 0..6 {
        let mut cells = Vec::new();
        for weekday in 0..7 {
            let day = week * 7 + weekday - start;
            cells.push(if day < 0 || day >= next - first {
                String::from("  ")
            } else if first + day == today {
                format!("\x1b[7m{:>2}\x1b[0m", day + 1)
            } else {
                format!("{:>2}", day + 1)
            });
        }
        lines.push(cells.join(" "));
    }
    lines
}

pub fn cal(a: &[&str]) -> i32 {
    let o = match Opts::parse(a, "13yms") {
        Ok(o) => o,
        Err(_) => return 1,
    };
    let days = (now() + local_offset(now())).div_euclid(86400);
    let (this_year, this_month, _) = civil(days);
    let numbers: Option<Vec<i64>> = o.args.iter().map(|s| s.parse().ok()).collect();
    let (year, month) = match numbers.as_deref() {
        Some([]) => (this_year, (!o.has(b'y')).then_some(this_month)),
        Some(&[y]) if (1..=9999).contains(&y) => (y, None),
        Some(&[m, y]) if (1..=12).contains(&m) && (1..=9999).contains(&y) => (y, Some(m as u32)),
        _ => {
            warn(a[0], "uso: cal [-3my] [[mes] año]");
            return 1;
        }
    };
    let monday = o.has(b'm') || (!english() && !o.has(b's'));
    // Today stands out only where colours are seen.
    let today = if sys::is_tty(1) { days } else { i64::MIN };
    let mut out = Out::new();
    let row = |months: &[(i64, u32)], gap: &str, with_year: bool, out: &mut Out| {
        let pages: Vec<Vec<String>> = months
            .iter()
            .map(|&(y, m)| month_lines(y, m, monday, with_year, today))
            .collect();
        for i in 0..8 {
            let parts: Vec<&str> = pages.iter().map(|p| p[i].as_str()).collect();
            let line = parts.join(gap);
            out.line(line.as_bytes());
        }
    };
    match month {
        Some(m) if o.has(b'3') => {
            let before = if m == 1 {
                (year - 1, 12)
            } else {
                (year, m - 1)
            };
            let after = if m == 12 {
                (year + 1, 1)
            } else {
                (year, m + 1)
            };
            row(&[before, (year, m), after], "  ", true, &mut out);
        }
        Some(m) => row(&[(year, m)], "", true, &mut out),
        None => {
            let title = year.to_string();
            let left = (66 - title.len()).div_ceil(2);
            let right = 66 - title.len() - left;
            out.line(format!("{}{title}{}", " ".repeat(left), " ".repeat(right)).as_bytes());
            out.line(b"");
            for quarter in 0..4 {
                let months: Vec<(i64, u32)> = (1..=3).map(|m| (year, quarter * 3 + m)).collect();
                row(&months, "   ", false, &mut out);
            }
        }
    }
    out.finish(a[0], 0)
}

// --- tree --------------------------------------------------------------------

struct Tree<'a> {
    all: bool,
    dirs_only: bool,
    full: bool,
    dirs_first: bool,
    sizes: Option<bool>,
    ignore: Vec<&'a str>,
    only: Vec<&'a str>,
    ascii: bool,
    colour: bool,
    out: Out,
    dirs: u64,
    files: u64,
}

impl Tree<'_> {
    fn show(&mut self, path: &str, indent: &str, depth: usize) -> Result<(), i64> {
        let is_dir = |full: &str| lstat(full).is_ok_and(|s| kind(&s) == S_IFDIR);
        let mut names = list(path)?;
        names.retain(|n| {
            let matched = |patterns: &[&str]| {
                patterns
                    .iter()
                    .flat_map(|p| p.split('|'))
                    .any(|p| glob(p.as_bytes(), n.as_bytes()))
            };
            let dir = is_dir(&join(path, n));
            (self.all || !n.starts_with('.'))
                && (dir || !self.dirs_only)
                && !matched(&self.ignore)
                && (dir || self.only.is_empty() || matched(&self.only))
        });
        if self.dirs_first {
            names.sort_by_key(|n| !is_dir(&join(path, n)));
        }
        for (i, name) in names.iter().enumerate() {
            let full = join(path, name);
            let last = i + 1 == names.len();
            let st = lstat(&full);
            let dir = st.as_ref().is_ok_and(|s| kind(s) == S_IFDIR);
            if dir {
                self.dirs += 1;
            } else {
                self.files += 1;
            }
            let (branch, bar) = match (self.ascii, last) {
                (true, true) => ("`-- ", "    "),
                (true, false) => ("|-- ", "|   "),
                (false, true) => ("└── ", "    "),
                (false, false) => ("├── ", "│   "),
            };
            let mut line = format!("{indent}{branch}");
            if let (Some(readable), Ok(st)) = (self.sizes, &st) {
                let size = if readable {
                    format!("{:>4}", human(st.size))
                } else {
                    format!("{:>11}", st.size)
                };
                line += &format!("[{size}]  ");
            }
            let shown = if self.full { &full } else { name };
            let executable = st.as_ref().is_ok_and(|s| s.mode & 0o111 != 0);
            let link = st.as_ref().is_ok_and(|s| kind(s) == S_IFLNK);
            line += &match () {
                () if !self.colour => shown.clone(),
                () if dir => format!("\x1b[1;34m{shown}\x1b[0m"),
                () if link => format!("\x1b[1;36m{shown}\x1b[0m"),
                () if executable => format!("\x1b[1;32m{shown}\x1b[0m"),
                () => shown.clone(),
            };
            if link && let Ok(target) = read_link(&full) {
                line += &format!(" -> {target}");
            }
            self.out.line(line.as_bytes());
            if dir && depth > 1 {
                self.show(&full, &format!("{indent}{bar}"), depth - 1)?;
            }
        }
        Ok(())
    }
}

pub fn tree(a: &[&str]) -> i32 {
    const LONG: &[(&str, char)] = &[("dirsfirst", 'D'), ("noreport", 'R'), ("charset", 'c')];
    let o = opts_long!(a, "adfshCnL:I:P:DRc:F", LONG);
    let limit = match o.get(b'L').map(|n| number(a[0], n)) {
        Some(Ok(n)) => n as usize,
        Some(Err(c)) => return c,
        None => usize::MAX,
    };
    let roots = if o.args.is_empty() {
        Vec::from(["."])
    } else {
        o.args.clone()
    };
    let mut tree = Tree {
        all: o.has(b'a'),
        dirs_only: o.has(b'd'),
        full: o.has(b'f'),
        dirs_first: o.has(b'D'),
        sizes: (o.has(b's') || o.has(b'h')).then_some(o.has(b'h')),
        ignore: o.all(b'I').collect(),
        only: o.all(b'P').collect(),
        ascii: english(),
        colour: (sys::is_tty(1) || o.has(b'C')) && !o.has(b'n'),
        out: Out::new(),
        dirs: 0,
        files: 0,
    };
    let mut status = 0;
    for root in roots {
        tree.out.line(root.as_bytes());
        tree.dirs += 1;
        if let Err(e) = tree.show(root, "", limit) {
            status = fail(a[0], root, e);
        }
    }
    if !o.has(b'R') {
        let (d, f) = (tree.dirs, tree.files);
        let many =
            |n: u64, one: &str, more: &str| format!("{n} {}", if n == 1 { one } else { more });
        let mut total = format!("\n{}", many(d, "directory", "directories"));
        if !tree.dirs_only {
            total += &format!(", {}", many(f, "file", "files"));
        }
        tree.out.line(total.as_bytes());
    }
    tree.out.finish(a[0], status)
}

// --- file --------------------------------------------------------------------

fn elf(head: &[u8]) -> String {
    let bits = if head.get(4) == Some(&2) { 64 } else { 32 };
    let little = head.get(5) != Some(&2);
    let half = |at: usize| match head.get(at..at + 2) {
        Some(b) if little => u16::from_le_bytes([b[0], b[1]]),
        Some(b) => u16::from_be_bytes([b[0], b[1]]),
        None => 0,
    };
    let kind = match half(16) {
        1 => "relocatable",
        2 => "executable",
        3 => "shared object",
        4 => "core file",
        _ => "file",
    };
    let machine = match half(18) {
        3 => "Intel i386",
        8 => "MIPS",
        40 => "ARM",
        62 => "x86-64",
        183 => "ARM aarch64",
        243 => "RISC-V",
        _ => "unknown machine",
    };
    let order = if little { "LSB" } else { "MSB" };
    // The interpreter's path sits near the start of a dynamic program.
    let dynamic = head
        .windows(4)
        .any(|w| w == b"ld-l" || w == b"ld-m" || w == b"ld.s");
    let linked = match half(16) {
        1 | 4 => "",
        _ if dynamic => ", dynamically linked",
        _ => ", statically linked",
    };
    format!("ELF {bits}-bit {order} {kind}, {machine}, version 1 (SYSV){linked}")
}

/// Describes contents by their first bytes; `whole` when those are all.
pub fn describe(head: &[u8], whole: bool) -> String {
    if head.is_empty() {
        return "empty".into();
    }
    if head.starts_with(b"\x7fELF") {
        return elf(head);
    }
    if head.starts_with(b"\x89PNG\r\n") && head.len() >= 24 {
        let n =
            |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        return format!("PNG image data, {} x {}", n(16), n(20));
    }
    let magic: [(&[u8], &str); 19] = [
        (b"\xff\xd8\xff", "JPEG image data"),
        (b"GIF8", "GIF image data"),
        (b"\x1f\x8b", "gzip compressed data"),
        (b"BZh", "bzip2 compressed data"),
        (b"\xfd7zXZ\0", "XZ compressed data"),
        (b"\x28\xb5\x2f\xfd", "Zstandard compressed data"),
        (b"7z\xbc\xaf\x27\x1c", "7-zip archive data"),
        (b"PK\x03\x04", "Zip archive data"),
        (b"%PDF", "PDF document"),
        (b"\0asm", "WebAssembly (wasm) binary module"),
        (b"wOF2", "Web Open Font Format (Version 2)"),
        (b"wOFF", "Web Open Font Format"),
        (b"OggS", "Ogg data"),
        (b"ID3", "Audio file with ID3 tag"),
        (b"fLaC", "FLAC audio bitstream data"),
        (b"\x1a\x45\xdf\xa3", "Matroska data"),
        (b"BM", "PC bitmap"),
        (b"SQLite format 3\0", "SQLite 3.x database"),
        (b"070701", "ASCII cpio archive (SVR4 with no CRC)"),
    ];
    if let Some(m) = magic.iter().find(|m| head.starts_with(m.0)) {
        return m.1.into();
    }
    if head.starts_with(b"RIFF") && head.len() >= 12 {
        let form = text(&head[8..12]);
        let what = match form.trim() {
            "WEBP" => "Web/P image",
            "WAVE" => "WAVE audio",
            other => other,
        };
        return format!("RIFF (little-endian) data, {what}");
    }
    if head.get(4..8) == Some(b"ftyp") {
        return match head.get(8..12) {
            Some(b"avif") => "ISO Media, AVIF Image".into(),
            _ => "ISO Media".into(),
        };
    }
    if head.get(257..262) == Some(b"ustar") {
        return "POSIX tar archive".into();
    }
    if !head
        .iter()
        .all(|&c| c >= 32 || b"\t\n\r\x0c\x1b\x08\x07".contains(&c))
    {
        return "data".into();
    }
    let ascii = head.is_ascii();
    // The last letter may have been cut in two.
    let unicode = match core::str::from_utf8(head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none() && !whole,
    };
    let encoding = match (ascii, unicode) {
        (true, _) => "ASCII text",
        (_, true) => "Unicode text, UTF-8 text",
        _ => "ISO-8859 text",
    };
    let first = text(head.split(|c| *c == b'\n').next().unwrap_or(&[]));
    let start = text(&head[..head.len().min(256)])
        .trim_start()
        .to_lowercase();
    let mut out = if let Some(line) = first.strip_prefix("#!") {
        let mut words = line.split_whitespace();
        let mut program = words.next().unwrap_or("");
        if super::files::base_name(program) == "env" {
            program = words.next().unwrap_or("env");
        }
        let name = match super::files::base_name(program) {
            "sh" => "POSIX shell".into(),
            "bash" => "Bourne-Again shell".into(),
            name if name.starts_with("python") => "Python".into(),
            "node" => "Node.js".into(),
            "perl" => "Perl".into(),
            _ => format!("a {}", line.trim()),
        };
        format!("{name} script, {encoding} executable")
    } else if start.starts_with("<!doctype html") || start.starts_with("<html") {
        format!("HTML document, {encoding}")
    } else if start.starts_with("<svg") {
        "SVG Scalable Vector Graphics image".into()
    } else if start.starts_with("<?xml") {
        format!("XML 1.0 document, {encoding}")
    } else {
        encoding.into()
    };
    if !head.contains(&b'\n') {
        out += ", with no line terminators";
    } else if head.windows(2).any(|w| w == b"\r\n") {
        out += ", with CRLF line terminators";
    }
    out
}

pub fn file(a: &[&str]) -> i32 {
    let o = opts_long!(a, "bLhi", &[("brief", 'b'), ("dereference", 'L')]);
    if o.args.is_empty() {
        warn(a[0], "falta el archivo");
        return 1;
    }
    let widest = o.args.iter().map(|p| p.chars().count()).max().unwrap_or(0);
    let mut out = Out::new();
    for &path in &o.args {
        let found = if o.has(b'L') { stat(path) } else { lstat(path) };
        let result = found.and_then(|st| {
            Ok(match kind(&st) {
                S_IFDIR => String::from("directory"),
                S_IFLNK => {
                    let broken = if stat(path).is_err() { "broken " } else { "" };
                    format!("{broken}symbolic link to {}", read_link(path)?)
                }
                S_IFCHR => format!("character special ({}/{})", st.rdev >> 8, st.rdev & 0xff),
                S_IFBLK => format!("block special ({}/{})", st.rdev >> 8, st.rdev & 0xff),
                S_IFIFO => String::from("fifo (named pipe)"),
                S_IFSOCK => String::from("socket"),
                S_IFREG => {
                    let mut buf = [0u8; 2048];
                    let fd = sys::openat(AT_FDCWD, path, O_RDONLY | O_CLOEXEC, 0)?;
                    let n = sys::read(fd, &mut buf);
                    let _ = sys::close(fd);
                    let n = n?;
                    describe(&buf[..n], n as u64 >= st.size)
                }
                _ => String::from("special file"),
            })
        });
        let what =
            result.unwrap_or_else(|e| format!("cannot open `{path}' ({})", sys::strerror(e)));
        if o.has(b'b') {
            out.line(what.as_bytes());
        } else {
            let pad = " ".repeat(widest - path.chars().count() + 1);
            out.line(format!("{path}:{pad}{what}").as_bytes());
        }
    }
    out.finish(a[0], 0)
}
