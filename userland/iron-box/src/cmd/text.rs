//! Text tools.

use super::regex::{Caps, Regex};
use super::*;
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

macro_rules! opts {
    ($a:expr, $spec:expr) => {
        match Opts::parse($a, $spec) {
            Ok(o) => o,
            Err(code) => return code,
        }
    };
}
pub(super) use opts;

fn head_tail(a: &[&str], tail: bool) -> i32 {
    // Historic `-5` form.
    let mut argv: Vec<&str> = a.to_vec();
    if let Some(n) = argv.get(1).and_then(|s| s.strip_prefix('-'))
        && n.parse::<u64>().is_ok()
    {
        argv[1] = n;
        argv.insert(1, "-n");
    }
    let long = [
        ("lines", 'n'),
        ("bytes", 'c'),
        ("quiet", 'q'),
        ("silent", 'q'),
        ("verbose", 'v'),
        ("follow", 'f'),
    ];
    let spec = if tail { "n:c:qvfF" } else { "n:c:qv" };
    let o = match Opts::parse_long(&argv, spec, &long) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let bytes = o.get(b'c').is_some();
    let text = o.get(b'c').or(o.get(b'n')).unwrap_or("10");
    // tail +N starts at line N; head -N stops N short of the end.
    let from = tail && text.starts_with('+');
    let short = !tail && text.starts_with('-');
    let digits = text.trim_start_matches(['+', '-']);
    let Some(count) = super::files::parse_size(digits) else {
        warn(a[0], &format!("número no válido: {text}"));
        return 1;
    };
    let mut out = Out::new();
    let headers = (o.args.len() > 1 || o.has(b'v')) && !o.has(b'q');
    let mut shown = false;
    let status = each_input(a[0], &o.args, |path, input| {
        if headers {
            let name = if path == "-" { "standard input" } else { path };
            let gap = if shown { "\n" } else { "" };
            out.put(format!("{gap}==> {name} <==\n").as_bytes());
        }
        shown = true;
        let mut piece = Vec::new();
        let mut seen = 0u64;
        let mut ring: VecDeque<Vec<u8>> = VecDeque::new();
        loop {
            if !tail && !short && seen >= count {
                break;
            }
            piece.clear();
            if bytes {
                let Some(b) = input.byte() else { break };
                piece.push(b);
            } else {
                while let Some(b) = input.byte() {
                    piece.push(b);
                    if b == b'\n' {
                        break;
                    }
                }
                if piece.is_empty() {
                    break;
                }
            }
            seen += 1;
            if short {
                ring.push_back(piece.clone());
                if ring.len() as u64 > count
                    && let Some(oldest) = ring.pop_front()
                {
                    out.put(&oldest);
                }
            } else if !tail || (from && seen >= count) {
                out.put(&piece);
            } else if !from && count > 0 {
                if ring.len() as u64 == count {
                    ring.pop_front();
                }
                ring.push_back(piece.clone());
            }
            if out.failed() {
                break;
            }
        }
        if !short {
            for piece in ring {
                out.put(&piece);
            }
        }
    });
    if (o.has(b'f') || o.has(b'F')) && !out.failed() {
        out.flush();
        follow(a[0], &o.args, headers, &mut out);
    }
    out.finish(a[0], status)
}

/// `tail -f`: prints what is appended to the files until interrupted.
fn follow(cmd: &str, files: &[&str], headers: bool, out: &mut Out) {
    let mut seen: Vec<(&str, u64)> = files
        .iter()
        .filter(|&&f| f != "-")
        .filter_map(|&f| Some((f, super::files::stat(f).ok()?.size)))
        .collect();
    let mut last = seen.last().map_or("", |f| f.0);
    while !seen.is_empty() && !out.failed() {
        for (path, at) in &mut seen {
            let Ok(st) = super::files::stat(path) else {
                continue;
            };
            if st.size < *at {
                warn(cmd, &format!("{path}: el archivo se ha recortado"));
                *at = 0;
            }
            if st.size == *at {
                continue;
            }
            let Ok(data) = read_all(path) else {
                continue;
            };
            if headers && last != *path {
                out.put(format!("\n==> {path} <==\n").as_bytes());
                last = path;
            }
            out.put(data.get(*at as usize..).unwrap_or_default());
            *at = data.len() as u64;
            out.flush();
        }
        if super::system::pause(200).is_err() {
            break;
        }
    }
}

pub fn cat(a: &[&str]) -> i32 {
    let long = [
        ("number", 'n'),
        ("number-nonblank", 'b'),
        ("squeeze-blank", 's'),
        ("show-ends", 'E'),
        ("show-tabs", 'T'),
        ("show-nonprinting", 'v'),
        ("show-all", 'A'),
    ];
    let o = match Opts::parse_long(a, "nbsETvAetu", &long) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let all = o.has(b'A');
    let ends = all || o.has(b'E') || o.has(b'e');
    let tabs = all || o.has(b'T') || o.has(b't');
    let visible = all || o.has(b'v') || o.has(b'e') || o.has(b't');
    let (numbered, nonblank, squeeze) = (o.has(b'n'), o.has(b'b'), o.has(b's'));
    let plain = !(ends || tabs || visible || numbered || nonblank || squeeze);
    let mut out = Out::new();
    let (mut line, mut at_start, mut blanks) = (0u64, true, 0u32);
    let status = each_input(a[0], &o.args, |_, input| {
        while let Some(chunk) = input.chunk() {
            if plain {
                // As it arrives: a terminal or a pipe sees each piece at once.
                out.put(chunk);
                out.flush();
            } else {
                for &b in chunk {
                    if at_start {
                        blanks = if b == b'\n' { blanks + 1 } else { 0 };
                        if squeeze && blanks > 1 {
                            continue;
                        }
                        if (numbered && !nonblank) || (nonblank && b != b'\n') {
                            line += 1;
                            out.put(format!("{line:>6}\t").as_bytes());
                        }
                    }
                    at_start = b == b'\n';
                    match b {
                        b'\n' => out.put(if ends { b"$\n" } else { b"\n" }),
                        b'\t' if tabs => out.put(b"^I"),
                        b'\t' => out.put(b"\t"),
                        _ if visible => {
                            let low = b & 0x7f;
                            if b >= 128 {
                                out.put(b"M-");
                            }
                            match low {
                                127 => out.put(b"^?"),
                                0..32 => out.put(&[b'^', low + 64]),
                                _ => out.put(&[low]),
                            }
                        }
                        _ => out.put(&[b]),
                    }
                }
                out.flush();
            }
            if out.failed() {
                break;
            }
        }
    });
    out.finish(a[0], status)
}
pub fn head(a: &[&str]) -> i32 {
    head_tail(a, false)
}
pub fn tail(a: &[&str]) -> i32 {
    head_tail(a, true)
}

pub fn wc(a: &[&str]) -> i32 {
    let long = [
        ("lines", 'l'),
        ("words", 'w'),
        ("bytes", 'c'),
        ("chars", 'm'),
        ("max-line-length", 'L'),
    ];
    let o = match Opts::parse_long(a, "lwcmL", &long) {
        Ok(o) => o,
        Err(code) => return code,
    };
    // Lines, words, characters, bytes, longest line.
    let pick = (*b"lwmcL").map(|c| o.has(c));
    let pick = if pick == [false; 5] {
        [true, true, false, true, false]
    } else {
        pick
    };
    let mut out = Out::new();
    let mut total = [0u64; 5];
    // Columns as wide as the biggest size, like GNU; a lone count is bare.
    let lone = o.args.len() < 2 && pick.iter().filter(|&&p| p).count() == 1;
    let width = if lone {
        0
    } else {
        let sizes = o.args.iter().try_fold(0u64, |sum, &f| {
            let st = super::files::stat(f).ok()?;
            (super::files::kind(&st) == sys::S_IFREG).then(|| sum + st.size)
        });
        match sizes {
            Some(sum) if !o.args.is_empty() => sum.to_string().len(),
            _ => 7,
        }
    };
    let row = |out: &mut Out, n: [u64; 5], name: &str| {
        let cols: Vec<String> = (0..5)
            .filter(|&i| pick[i])
            .map(|i| format!("{:>width$}", n[i]))
            .collect();
        let sep = if name == "-" { "" } else { " " };
        let name = if name == "-" { "" } else { name };
        out.line(format!("{}{sep}{name}", cols.join(" ")).as_bytes());
    };
    let status = each_input(a[0], &o.args, |path, input| {
        let mut n = [0u64; 5];
        let mut inside = false;
        let mut column = 0u64;
        while let Some(chunk) = input.chunk() {
            for &b in chunk {
                column = match b {
                    b'\n' => 0,
                    b'\t' => column + 8 - column % 8,
                    _ => column + u64::from(b & 0xc0 != 0x80),
                };
                n[4] = n[4].max(column);
                n[0] += u64::from(b == b'\n');
                let space = b.is_ascii_whitespace() || b == 11;
                n[1] += u64::from(!space && !inside);
                inside = !space;
                n[2] += u64::from(b & 0xc0 != 0x80);
                n[3] += 1;
            }
        }
        for i in 0..4 {
            total[i] += n[i];
        }
        total[4] = total[4].max(n[4]);
        row(&mut out, n, path);
    });
    if o.args.len() > 1 {
        row(&mut out, total, "total");
    }
    out.finish(a[0], status)
}

/// All lines of all inputs, for the tools that need them at once.
fn all_lines(cmd: &str, files: &[&str]) -> (Vec<Vec<u8>>, i32) {
    let mut lines = Vec::new();
    let status = each_input(cmd, files, |_, input| {
        let mut line = Vec::new();
        while input.line(&mut line) {
            lines.push(line.clone());
        }
    });
    (lines, status)
}

#[derive(Clone, Default)]
pub struct SortSpec {
    pub numeric: bool,
    pub fold: bool,
    pub blank: bool,
    pub reverse: bool,
    /// `h` (human sizes), `V` (versions), `M` (month names) or 0.
    pub order: u8,
    /// First and last field of `-k`, from 1.
    pub key: Option<(usize, usize)>,
    pub sep: Option<u8>,
}

fn leading_number(s: &[u8]) -> f64 {
    let s = s.trim_ascii_start();
    let end = s
        .iter()
        .enumerate()
        .take_while(|&(i, &c)| c.is_ascii_digit() || c == b'.' || (i == 0 && c == b'-'))
        .count();
    text(&s[..end]).parse().unwrap_or(0.0)
}

impl SortSpec {
    fn key_of<'a>(&self, line: &'a [u8]) -> &'a [u8] {
        let Some((first, last)) = self.key else {
            return line;
        };
        // Byte ranges of the fields.
        let mut fields = Vec::new();
        let mut start = 0;
        let mut i = 0;
        while i <= line.len() {
            let boundary = i == line.len()
                || match self.sep {
                    Some(s) => line[i] == s,
                    None => {
                        i > 0 && line[i].is_ascii_whitespace() && !line[i - 1].is_ascii_whitespace()
                    }
                };
            if boundary {
                fields.push((start, i));
                start = i + usize::from(self.sep.is_some());
            }
            i += 1;
        }
        match fields.get(first - 1) {
            Some(&(s, _)) => {
                let e = fields[(last.min(fields.len()).max(first)) - 1].1;
                &line[s..e]
            }
            None => b"",
        }
    }
    pub fn compare(&self, a: &[u8], b: &[u8]) -> Ordering {
        let (mut x, mut y) = (self.key_of(a), self.key_of(b));
        if self.blank || (self.key.is_some() && self.sep.is_none()) {
            (x, y) = (x.trim_ascii_start(), y.trim_ascii_start());
        }
        let order = if self.order == b'V' {
            super::ls::version_order(x, y)
        } else if self.order == b'h' {
            // By suffix first, then by number, as GNU does.
            let magnitude = |s: &[u8]| {
                let s = s.trim_ascii_start();
                let suffix = s
                    .iter()
                    .find(|c| !(c.is_ascii_digit() || **c == b'.' || **c == b'-'));
                let rank = suffix
                    .and_then(|c| b"KMGTPE".iter().position(|u| u == &c.to_ascii_uppercase()));
                let number = leading_number(s);
                let sign = if number < 0.0 {
                    -1
                } else {
                    i32::from(number > 0.0)
                };
                (sign * (1 + rank.map_or(0, |r| r as i32 + 1)), number)
            };
            let (p, q) = (magnitude(x), magnitude(y));
            p.0.cmp(&q.0).then_with(|| p.1.total_cmp(&q.1))
        } else if self.order == b'M' {
            let month = |s: &[u8]| {
                let head = s
                    .trim_ascii_start()
                    .get(..3)
                    .map(<[u8]>::to_ascii_uppercase);
                let names = "JAN FEB MAR APR MAY JUN JUL AUG SEP OCT NOV DEC";
                head.and_then(|h| names.split(' ').position(|m| m.as_bytes() == h))
                    .map_or(0, |i| i + 1)
            };
            month(x).cmp(&month(y))
        } else if self.numeric {
            leading_number(x).total_cmp(&leading_number(y))
        } else if self.fold {
            x.to_ascii_uppercase().cmp(&y.to_ascii_uppercase())
        } else {
            x.cmp(y)
        };
        if self.reverse { order.reverse() } else { order }
    }
}

/// `-k F[.C][opts][,F[.C][opts]]`; a key with its own options ignores the
/// global ones.
fn sort_key(global: &SortSpec, text: &str) -> Option<SortSpec> {
    let mut key = global.clone();
    let flags: String = text.chars().filter(char::is_ascii_alphabetic).collect();
    if !flags.is_empty() {
        key = SortSpec {
            sep: global.sep,
            ..SortSpec::default()
        };
        for c in flags.chars() {
            match c {
                'n' | 'g' => key.numeric = true,
                'f' => key.fold = true,
                'b' => key.blank = true,
                'r' => key.reverse = true,
                'h' | 'V' | 'M' => key.order = c as u8,
                _ => return None,
            }
        }
    }
    // shortcut: character positions (`F.C`) are accepted and ignored.
    let mut parts = text.split(',').map(|p| {
        p.trim_end_matches(|c: char| c.is_alphabetic())
            .split('.')
            .next()?
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
    });
    let first = parts.next()??;
    let last = parts.next().unwrap_or(Some(usize::MAX))?;
    key.key = Some((first, last));
    Some(key)
}

pub fn sort(a: &[&str]) -> i32 {
    let long = [
        ("numeric-sort", 'n'),
        ("reverse", 'r'),
        ("unique", 'u'),
        ("ignore-case", 'f'),
        ("ignore-leading-blanks", 'b'),
        ("key", 'k'),
        ("field-separator", 't'),
        ("output", 'o'),
        ("human-numeric-sort", 'h'),
        ("version-sort", 'V'),
        ("month-sort", 'M'),
        ("check", 'c'),
        ("stable", 's'),
    ];
    let o = match Opts::parse_long(a, "nrufbk:t:o:hVMcCsg", &long) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let global = SortSpec {
        numeric: o.has(b'n') || o.has(b'g'),
        fold: o.has(b'f'),
        blank: o.has(b'b'),
        reverse: o.has(b'r'),
        order: (*b"hVM").into_iter().find(|&c| o.has(c)).unwrap_or(0),
        sep: o.get(b't').and_then(|s| s.bytes().next()),
        key: None,
    };
    let mut keys = Vec::new();
    for text in o.all(b'k') {
        let Some(key) = sort_key(&global, text) else {
            warn(a[0], &format!("clave -k no válida: {text}"));
            return 2;
        };
        keys.push(key);
    }
    if keys.is_empty() {
        keys.push(global.clone());
    }
    let (mut lines, status) = all_lines(a[0], &o.args);
    let unique = o.has(b'u');
    let by_keys = |x: &[u8], y: &[u8]| {
        keys.iter()
            .map(|k| k.compare(x, y))
            .find(|r| r.is_ne())
            .unwrap_or(Ordering::Equal)
    };
    // Lines equal by their keys are ordered whole, unless `-s` or `-u`.
    let whole = |x: &[u8], y: &[u8]| {
        by_keys(x, y).then_with(|| {
            let r = if unique || o.has(b's') {
                Ordering::Equal
            } else {
                x.cmp(y)
            };
            if global.reverse { r.reverse() } else { r }
        })
    };
    if o.has(b'c') || o.has(b'C') {
        let bad = lines.windows(2).position(|w| {
            let r = whole(&w[0], &w[1]);
            r.is_gt() || (unique && r.is_eq())
        });
        let Some(at) = bad else { return status };
        if o.has(b'c') {
            let name = o.args.first().copied().unwrap_or("-");
            let line = String::from_utf8_lossy(&lines[at + 1]);
            warn(a[0], &format!("{name}:{}: desorden: {line}", at + 2));
        }
        return 1;
    }
    lines.sort_by(|x, y| whole(x, y));
    if unique {
        lines.dedup_by(|x, y| by_keys(x, y).is_eq());
    }
    let mut out = Out::new();
    // `-o` is opened only after reading, so it may be one of the inputs.
    if let Some(path) = o.get(b'o') {
        let mut data = lines.join(&b'\n');
        data.push(b'\n');
        let result = create(path, 0o666).and_then(|fd| {
            let r = sys::write_all(fd, &data);
            let _ = sys::close(fd);
            r
        });
        return result.map_or_else(|e| fail(a[0], path, e), |()| status);
    }
    for line in &lines {
        out.line(line);
    }
    out.finish(a[0], status)
}

pub fn uniq(a: &[&str]) -> i32 {
    let long = [
        ("count", 'c'),
        ("repeated", 'd'),
        ("unique", 'u'),
        ("ignore-case", 'i'),
        ("skip-fields", 'f'),
        ("skip-chars", 's'),
        ("check-chars", 'w'),
    ];
    let o = match Opts::parse_long(a, "cduif:s:w:", &long) {
        Ok(o) => o,
        Err(code) => return code,
    };
    if o.args.len() > 1 {
        warn(a[0], "solo admite un archivo de entrada");
        return 2;
    }
    let value = |c| o.get(c).and_then(|v: &str| v.parse::<usize>().ok());
    let (fields, skip) = (value(b'f').unwrap_or(0), value(b's').unwrap_or(0));
    let width = value(b'w').unwrap_or(usize::MAX);
    // The part of a line that is compared.
    let part = |line: &[u8]| {
        let mut rest = line;
        for _ in 0..fields {
            rest = rest.trim_ascii_start();
            let end = rest
                .iter()
                .position(u8::is_ascii_whitespace)
                .unwrap_or(rest.len());
            rest = &rest[end..];
        }
        rest.iter()
            .skip(skip)
            .take(width)
            .copied()
            .collect::<Vec<u8>>()
    };
    let same = |a: &[u8], b: &[u8]| {
        let (a, b) = (part(a), part(b));
        a == b || (o.has(b'i') && a.eq_ignore_ascii_case(&b))
    };
    let mut out = Out::new();
    let status = each_input(a[0], &o.args, |_, input| {
        let mut previous: Option<(Vec<u8>, u64)> = None;
        let mut line = Vec::new();
        loop {
            let more = input.line(&mut line);
            if let Some((prev, count)) = &mut previous {
                if more && same(prev, &line) {
                    *count += 1;
                    continue;
                }
                let show = if o.has(b'd') {
                    *count > 1
                } else {
                    !o.has(b'u') || *count == 1
                };
                if show {
                    if o.has(b'c') {
                        out.put(format!("{count:>7} ").as_bytes());
                    }
                    out.line(prev);
                }
            }
            if !more {
                break;
            }
            previous = Some((line.clone(), 1));
        }
    });
    out.finish(a[0], status)
}

/// `1,3-5,7-` as inclusive ranges.
pub fn ranges(list: &str) -> Option<Vec<(usize, usize)>> {
    list.split(',')
        .map(|item| {
            let (lo, hi) = match item.split_once('-') {
                Some(("", h)) => (1, h.parse().ok()?),
                Some((l, "")) => (l.parse().ok()?, usize::MAX),
                Some((l, h)) => (l.parse().ok()?, h.parse().ok()?),
                None => {
                    let n = item.parse().ok()?;
                    (n, n)
                }
            };
            (lo >= 1 && hi >= lo).then_some((lo, hi))
        })
        .collect()
}

pub fn cut(a: &[&str]) -> i32 {
    let long = [
        ("delimiter", 'd'),
        ("fields", 'f'),
        ("characters", 'c'),
        ("bytes", 'b'),
        ("only-delimited", 's'),
        ("output-delimiter", 'o'),
        ("complement", 'x'),
    ];
    let o = match Opts::parse_long(a, "d:f:c:b:so:x", &long) {
        Ok(o) => o,
        Err(code) => return code,
    };
    let by_field = o.get(b'f');
    let Some(list) = by_field.or(o.get(b'c')).or(o.get(b'b')).and_then(ranges) else {
        warn(a[0], "hace falta una lista válida con -f, -c o -b");
        return 2;
    };
    let delim = o.get(b'd').and_then(|d| d.bytes().next()).unwrap_or(b'\t');
    let wanted = |n: usize| list.iter().any(|&(l, h)| n >= l && n <= h) != o.has(b'x');
    let between = o.get(b'o').map(str::as_bytes);
    let mut out = Out::new();
    let status = each_input(a[0], &o.args, |_, input| {
        let mut line = Vec::new();
        while input.line(&mut line) && !out.failed() {
            if by_field.is_none() {
                let picked: Vec<u8> = (1..)
                    .zip(&line)
                    .filter(|p| wanted(p.0))
                    .map(|p| *p.1)
                    .collect();
                out.line(&picked);
            } else if !line.contains(&delim) {
                if !o.has(b's') {
                    out.line(&line);
                }
            } else {
                let picked: Vec<&[u8]> = (1..)
                    .zip(line.split(|&c| c == delim))
                    .filter(|p| wanted(p.0))
                    .map(|p| p.1)
                    .collect();
                out.line(&picked.join(between.unwrap_or(&[delim])));
            }
        }
    });
    out.finish(a[0], status)
}

fn escape(c: u8) -> u8 {
    match c {
        b'n' => b'\n',
        b't' => b'\t',
        b'r' => b'\r',
        b'0' => 0,
        other => other,
    }
}

/// Expands a `tr` set: ranges, escapes and `[:class:]`.
pub fn tr_set(set: &str) -> Vec<u8> {
    let s = set.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    type Class = (&'static str, fn(&u8) -> bool);
    let classes: [Class; 5] = [
        ("[:upper:]", u8::is_ascii_uppercase),
        ("[:lower:]", u8::is_ascii_lowercase),
        ("[:digit:]", u8::is_ascii_digit),
        ("[:alpha:]", u8::is_ascii_alphabetic),
        ("[:space:]", u8::is_ascii_whitespace),
    ];
    'next: while i < s.len() {
        for (name, test) in classes {
            if s[i..].starts_with(name.as_bytes()) {
                out.extend((0..=255u8).filter(test));
                i += name.len();
                continue 'next;
            }
        }
        let mut c = s[i];
        if c == b'\\' && i + 1 < s.len() {
            i += 1;
            c = escape(s[i]);
        }
        if s.get(i + 1) == Some(&b'-') && i + 2 < s.len() {
            out.extend(c..=s[i + 2]);
            i += 3;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

pub fn tr(a: &[&str]) -> i32 {
    let o = opts!(a, "dsc");
    let delete = o.has(b'd');
    let squeeze = o.has(b's');
    let need = if delete == squeeze { 2 } else { 1 };
    if o.args.len() < need || o.args.len() > 2 {
        warn(a[0], "número de conjuntos no válido");
        return 2;
    }
    let mut first = tr_set(o.args[0]);
    if o.has(b'c') {
        first = (0..=255u8).filter(|b| !first.contains(b)).collect();
    }
    let second = o.args.get(1).map(|s| tr_set(s));
    let mut map: Vec<u8> = (0..=255).collect();
    if !delete
        && let Some(to) = &second
        && let Some(&last) = to.last()
    {
        for (i, &from) in first.iter().enumerate() {
            map[usize::from(from)] = *to.get(i).unwrap_or(&last);
        }
    }
    let squeezed: &[u8] = if delete {
        second.as_deref().unwrap_or(&[])
    } else {
        second.as_deref().unwrap_or(&first)
    };
    let mut out = Out::new();
    let mut last = None;
    let status = each_input(a[0], &[], |_, input| {
        while let Some(c) = input.byte() {
            if delete && first.contains(&c) {
                continue;
            }
            let c = map[usize::from(c)];
            if squeeze && last == Some(c) && squeezed.contains(&c) {
                continue;
            }
            last = Some(c);
            out.put(&[c]);
            if out.failed() {
                break;
            }
        }
    });
    out.finish(a[0], status)
}

pub fn grep(a: &[&str]) -> i32 {
    let o = opts!(a, "ivncloqxwEFHhse:m:");
    let mut patterns: Vec<&str> = o.all(b'e').collect();
    let mut files = o.args.clone();
    if patterns.is_empty() {
        if files.is_empty() {
            warn(a[0], "falta el patrón");
            return 2;
        }
        patterns.push(files.remove(0));
    }
    let fixed = o.has(b'F');
    let mut compiled = Vec::new();
    if !fixed {
        for p in &patterns {
            match Regex::new(p.as_bytes(), o.has(b'E'), o.has(b'i')) {
                Some(r) => compiled.push(r),
                None => {
                    warn(a[0], &format!("patrón no válido: {p}"));
                    return 2;
                }
            }
        }
    }
    let word = |c: Option<&u8>| c.is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_');
    let next = |line: &[u8], from: usize| -> Option<(usize, usize)> {
        let found: Box<dyn Iterator<Item = (usize, usize)>> = if fixed {
            Box::new(patterns.iter().filter_map(|p| {
                let n = p.len();
                (from..=line.len().checked_sub(n)?)
                    .find(|&i| {
                        let part = &line[i..i + n];
                        part == p.as_bytes()
                            || (o.has(b'i') && part.eq_ignore_ascii_case(p.as_bytes()))
                    })
                    .map(|i| (i, i + n))
            }))
        } else {
            Box::new(compiled.iter().filter_map(|r| r.find(line, from)?[0]))
        };
        found.min_by_key(|m| (m.0, usize::MAX - m.1))
    };
    let accept = |line: &[u8], (s, e): (usize, usize)| {
        (!o.has(b'x') || (s == 0 && e == line.len()))
            && (!o.has(b'w') || (!word(line[..s].last()) && !word(line.get(e))))
    };
    let limit = match o.get(b'm').map(|m| number(a[0], m)) {
        Some(Ok(n)) => n,
        Some(Err(c)) => return c,
        None => u64::MAX,
    };
    let names = o.has(b'H') || (files.len() > 1 && !o.has(b'h'));
    let mut out = Out::new();
    let mut any = false;
    let status = each_input(a[0], &files, |path, input| {
        let prefix = if names {
            format!("{path}:")
        } else {
            String::new()
        };
        let (mut line, mut number, mut count) = (Vec::new(), 0u64, 0u64);
        while count < limit && input.line(&mut line) && !out.failed() {
            number += 1;
            let mut hits = Vec::new();
            let mut at = 0;
            while at <= line.len() {
                let Some(m) = next(&line, at) else { break };
                if accept(&line, m) {
                    hits.push(m);
                    if !o.has(b'o') {
                        break;
                    }
                }
                at = if m.1 > m.0 { m.1 } else { m.1 + 1 };
            }
            if hits.is_empty() != o.has(b'v') {
                continue;
            }
            count += 1;
            any = true;
            if o.has(b'q') || o.has(b'l') {
                break;
            }
            if o.has(b'c') {
                continue;
            }
            let mut head = prefix.clone();
            if o.has(b'n') {
                head += &format!("{number}:");
            }
            if o.has(b'o') {
                for (s, e) in hits.into_iter().filter(|h| h.1 > h.0) {
                    out.put(head.as_bytes());
                    out.line(&line[s..e]);
                }
            } else {
                out.put(head.as_bytes());
                out.line(&line);
            }
        }
        if o.has(b'l') && count > 0 {
            out.line(path.as_bytes());
        } else if o.has(b'c') && !o.has(b'q') {
            out.line(format!("{prefix}{count}").as_bytes());
        }
    });
    let code = if status != 0 && !(o.has(b'q') && any) {
        2
    } else {
        i32::from(!any)
    };
    out.finish(a[0], code)
}

pub enum Address {
    Line(u64),
    Last,
    Match(Regex),
}

pub enum Action {
    /// Replacement, global, nth match, print.
    Substitute(Regex, Vec<u8>, bool, usize, bool),
    Print,
    Delete,
    Quit,
}

pub struct SedCommand {
    start: Option<Address>,
    end: Option<Address>,
    negate: bool,
    action: Action,
    active: bool,
}

/// Reads up to the delimiter; `\<delim>` becomes the delimiter itself.
fn sed_part(s: &[u8], i: &mut usize, delim: u8) -> Option<Vec<u8>> {
    let mut part = Vec::new();
    loop {
        let c = *s.get(*i)?;
        *i += 1;
        if c == delim {
            return Some(part);
        }
        if c == b'\\' {
            let n = *s.get(*i)?;
            *i += 1;
            if n != delim {
                part.push(c);
            }
            part.push(n);
        } else {
            part.push(c);
        }
    }
}

pub fn sed_parse(script: &str, ere: bool) -> Option<Vec<SedCommand>> {
    let s = script.as_bytes();
    let mut i = 0;
    let mut commands = Vec::new();
    let skip = |i: &mut usize| {
        while s.get(*i).is_some_and(|&c| c == b' ' || c == b'\t') {
            *i += 1;
        }
    };
    let address = |i: &mut usize| -> Option<Option<Address>> {
        Some(match s.get(*i) {
            Some(b'0'..=b'9') => {
                let mut n = 0u64;
                while let Some(d @ b'0'..=b'9') = s.get(*i) {
                    n = n.saturating_mul(10).saturating_add((d - b'0').into());
                    *i += 1;
                }
                Some(Address::Line(n))
            }
            Some(b'$') => {
                *i += 1;
                Some(Address::Last)
            }
            Some(b'/') => {
                *i += 1;
                let pattern = sed_part(s, i, b'/')?;
                Some(Address::Match(Regex::new(&pattern, ere, false)?))
            }
            _ => None,
        })
    };
    loop {
        while s.get(i).is_some_and(|c| b" \t\n;".contains(c)) {
            i += 1;
        }
        if i >= s.len() {
            return Some(commands);
        }
        let start = address(&mut i)?;
        let mut end = None;
        if start.is_some() && s.get(i) == Some(&b',') {
            i += 1;
            end = Some(address(&mut i)??);
        }
        skip(&mut i);
        let negate = s.get(i) == Some(&b'!');
        i += usize::from(negate);
        skip(&mut i);
        let name = *s.get(i)?;
        i += 1;
        let action = match name {
            b'p' => Action::Print,
            b'd' => Action::Delete,
            b'q' => Action::Quit,
            b's' => {
                let delim = *s.get(i)?;
                i += 1;
                let pattern = sed_part(s, &mut i, delim)?;
                let replacement = sed_part(s, &mut i, delim)?;
                let (mut global, mut nth, mut print, mut icase) = (false, 0usize, false, false);
                while let Some(&f) = s.get(i) {
                    match f {
                        b'g' => global = true,
                        b'p' => print = true,
                        b'i' | b'I' => icase = true,
                        b'0'..=b'9' => nth = nth * 10 + usize::from(f - b'0'),
                        _ => break,
                    }
                    i += 1;
                }
                let regex = Regex::new(&pattern, ere, icase)?;
                Action::Substitute(regex, replacement, global, nth.max(1), print)
            }
            _ => return None,
        };
        skip(&mut i);
        if s.get(i).is_some_and(|c| !b"\n;".contains(c)) {
            return None;
        }
        commands.push(SedCommand {
            start,
            end,
            negate,
            action,
            active: false,
        });
    }
}

fn expand_replacement(to: &[u8], line: &[u8], caps: &Caps, out: &mut Vec<u8>) {
    let group = |n: usize, out: &mut Vec<u8>| {
        if let Some((s, e)) = caps[n] {
            out.extend_from_slice(&line[s..e]);
        }
    };
    let mut bytes = to.iter();
    while let Some(&c) = bytes.next() {
        match c {
            b'&' => group(0, out),
            b'\\' => match bytes.next() {
                Some(&d @ b'0'..=b'9') => group((d - b'0').into(), out),
                Some(&other) => out.push(escape(other)),
                None => out.push(b'\\'),
            },
            _ => out.push(c),
        }
    }
}

fn substitute(line: &[u8], re: &Regex, to: &[u8], global: bool, nth: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut copied, mut at, mut seen, mut done) = (0, 0, 0, false);
    let mut previous_end = None;
    while at <= line.len() {
        let Some(caps) = re.find(line, at) else { break };
        let (s, e) = caps[0]?;
        // An empty match right after the previous one does not count.
        if !(s == e && previous_end == Some(s)) {
            previous_end = Some(e);
            seen += 1;
            if seen >= nth {
                out.extend_from_slice(&line[copied..s]);
                expand_replacement(to, line, &caps, &mut out);
                copied = e;
                done = true;
                if !global {
                    break;
                }
            }
        }
        at = if e > s { e } else { e + 1 };
    }
    out.extend_from_slice(&line[copied..]);
    done.then_some(out)
}

/// Applies the script to one line. Returns (deleted, quit); `p` output goes to `printed`.
pub fn sed_line(
    commands: &mut [SedCommand],
    line: &mut Vec<u8>,
    number: u64,
    last: bool,
    printed: &mut Vec<u8>,
) -> (bool, bool) {
    for c in commands {
        let hit = |a: &Address, line: &[u8]| match a {
            Address::Line(n) => *n == number,
            Address::Last => last,
            Address::Match(r) => r.find(line, 0).is_some(),
        };
        let selected = match (&c.start, &c.end) {
            (None, _) => true,
            (Some(s), None) => hit(s, line),
            (Some(s), Some(e)) => {
                if c.active {
                    c.active = match e {
                        Address::Line(n) => number < *n,
                        _ => !hit(e, line),
                    };
                    true
                } else if hit(s, line) {
                    c.active = !matches!(e, Address::Line(n) if *n <= number);
                    true
                } else {
                    false
                }
            }
        };
        if selected == c.negate {
            continue;
        }
        let mut print = |line: &[u8]| {
            printed.extend_from_slice(line);
            printed.push(b'\n');
        };
        match &c.action {
            Action::Print => print(line),
            Action::Delete => return (true, false),
            Action::Quit => return (false, true),
            Action::Substitute(re, to, global, nth, p) => {
                if let Some(new) = substitute(line, re, to, *global, *nth) {
                    *line = new;
                    if *p {
                        print(line);
                    }
                }
            }
        }
    }
    (false, false)
}

pub fn sed(a: &[&str]) -> i32 {
    let o = opts!(a, "nErie:");
    let in_place = o.has(b'i');
    let mut scripts: Vec<&str> = o.all(b'e').collect();
    let mut files = o.args.clone();
    if scripts.is_empty() {
        if files.is_empty() {
            warn(a[0], "falta el guion");
            return 2;
        }
        scripts.push(files.remove(0));
    }
    let script = scripts.join("\n");
    let ere = o.has(b'E') || o.has(b'r');
    if sed_parse(&script, ere).is_none() {
        warn(a[0], &format!("guion no válido: {script}"));
        return 2;
    }
    if in_place && files.is_empty() {
        warn(a[0], "-i necesita archivos");
        return 2;
    }
    let quiet = o.has(b'n');
    // Without -i all files are one stream; with -i each is its own.
    let groups: Vec<Vec<&str>> = if in_place {
        files.iter().map(|f| vec![*f]).collect()
    } else {
        vec![files]
    };
    let mut status = 0;
    for group in groups {
        let mut commands = sed_parse(&script, ere).unwrap_or_default();
        let mut result = Vec::new();
        let mut out = Out::new();
        let mut held: Option<Vec<u8>> = None;
        let mut number = 0;
        let mut quit = false;
        let mut step = |line: &mut Vec<u8>, number: u64, last: bool, out: &mut Out| {
            let mut printed = Vec::new();
            let (deleted, quit) = sed_line(&mut commands, line, number, last, &mut printed);
            if !deleted && !quiet {
                printed.extend_from_slice(line);
                printed.push(b'\n');
            }
            if in_place {
                result.extend_from_slice(&printed);
            } else {
                out.put(&printed);
            }
            quit
        };
        let code = each_input(a[0], &group, |_, input| {
            let mut line = Vec::new();
            // One line of look-ahead, so `$` is known.
            while !quit && input.line(&mut line) && !out.failed() {
                if let Some(mut previous) = held.replace(line.clone()) {
                    number += 1;
                    quit = step(&mut previous, number, false, &mut out);
                }
            }
        });
        if !quit && let Some(mut previous) = held.take() {
            step(&mut previous, number + 1, true, &mut out);
        }
        status |= out.finish(a[0], code);
        if in_place && code == 0 {
            // Write beside the file and rename, so a failure keeps the original.
            let path = group[0];
            let tmp = format!("{path}.sed{}", sys::getpid());
            let written = sys::fstatat(AT_FDCWD, path, true).and_then(|st| {
                let fd = create(&tmp, st.mode & 0o7777)?;
                let r = sys::write_all(fd, &result);
                let _ = sys::close(fd);
                r?;
                sys::renameat(AT_FDCWD, &tmp, AT_FDCWD, path)
            });
            if let Err(e) = written {
                let _ = sys::unlinkat(AT_FDCWD, &tmp, false);
                status = fail(a[0], path, e);
            }
        }
    }
    status
}

pub fn tee(a: &[&str]) -> i32 {
    let o = opts!(a, "a");
    let mut status = 0;
    let mut fds = vec![1usize];
    for path in &o.args {
        let flags = O_WRONLY | O_CREAT | if o.has(b'a') { sys::O_APPEND } else { O_TRUNC };
        match sys::openat(AT_FDCWD, path, flags, 0o666) {
            Ok(fd) => fds.push(fd),
            Err(e) => status = fail(a[0], path, e),
        }
    }
    status |= each_input(a[0], &[], |_, input| {
        while let Some(chunk) = input.chunk() {
            fds.retain(|&fd| match sys::write_all(fd, chunk) {
                Ok(()) => true,
                Err(e) => {
                    status = fail(a[0], "escritura", e);
                    false
                }
            });
        }
    });
    status
}

/// Runs `change` on every line.
fn map_lines(cmd: &str, files: &[&str], mut change: impl FnMut(&[u8], &mut Out)) -> i32 {
    let mut out = Out::new();
    let status = each_input(cmd, files, |_, input| {
        let mut line = Vec::new();
        while input.line(&mut line) && !out.failed() {
            change(&line, &mut out);
        }
    });
    out.finish(cmd, status)
}

pub fn nl(a: &[&str]) -> i32 {
    let o = opts!(a, "b:");
    let all = o.get(b'b') == Some("a");
    let mut n = 0u64;
    map_lines(a[0], &o.args, |line, out| {
        if all || !line.is_empty() {
            n += 1;
            out.put(format!("{n:>6}\t").as_bytes());
        } else {
            out.put(b"       ");
        }
        out.line(line);
    })
}

pub fn rev(a: &[&str]) -> i32 {
    let o = opts!(a, "");
    map_lines(a[0], &o.args, |line, out| {
        let reversed: String = String::from_utf8_lossy(line).chars().rev().collect();
        out.line(reversed.as_bytes());
    })
}

pub fn fold(a: &[&str]) -> i32 {
    let o = opts!(a, "w:s");
    let width = match number(a[0], o.get(b'w').unwrap_or("80")) {
        Ok(0) => return 2,
        Ok(n) => n as usize,
        Err(c) => return c,
    };
    map_lines(a[0], &o.args, |mut line, out| {
        while line.len() > width {
            let space = o
                .has(b's')
                .then(|| line[..width].iter().rposition(|&c| c == b' '))
                .flatten();
            let cut = space.map_or(width, |p| p + 1);
            out.line(&line[..cut]);
            line = &line[cut..];
        }
        out.line(line);
    })
}

pub fn expand(a: &[&str]) -> i32 {
    let o = opts!(a, "t:");
    let stop = match number(a[0], o.get(b't').unwrap_or("8")) {
        Ok(0) => return 2,
        Ok(n) => n as usize,
        Err(c) => return c,
    };
    map_lines(a[0], &o.args, |line, out| {
        let mut column = 0;
        for &c in line {
            if c == b'\t' {
                let spaces = stop - column % stop;
                for _ in 0..spaces {
                    out.put(b" ");
                }
                column += spaces;
            } else {
                out.put(&[c]);
                column += usize::from(c & 0xc0 != 0x80);
            }
        }
        out.put(b"\n");
    })
}

pub fn paste(a: &[&str]) -> i32 {
    let o = opts!(a, "d:s");
    let delim = o.get(b'd').and_then(|d| d.bytes().next()).unwrap_or(b'\t');
    let files: Vec<&str> = if o.args.is_empty() {
        vec!["-"]
    } else {
        o.args.clone()
    };
    let mut inputs: Vec<Input> = Vec::new();
    for path in &files {
        match Input::open(path) {
            Ok(i) => inputs.push(i),
            Err(e) => return fail(a[0], path, e),
        }
    }
    let mut out = Out::new();
    let mut line = Vec::new();
    if o.has(b's') {
        for input in &mut inputs {
            let mut first = true;
            while input.line(&mut line) {
                if !first {
                    out.put(&[delim]);
                }
                first = false;
                out.put(&line);
            }
            out.put(b"\n");
        }
    } else {
        while !out.failed() {
            let mut row = Vec::new();
            let mut any = false;
            for (i, input) in inputs.iter_mut().enumerate() {
                if i > 0 {
                    row.push(delim);
                }
                if input.line(&mut line) {
                    any = true;
                    row.extend_from_slice(&line);
                }
            }
            if !any {
                break;
            }
            out.line(&row);
        }
    }
    let status = i32::from(inputs.iter().any(|i| i.error != 0));
    out.finish(a[0], status)
}

fn two_inputs(cmd: &str, files: &[&str]) -> Result<(Input, Input), i32> {
    let [x, y] = files else {
        warn(cmd, "hacen falta dos archivos");
        return Err(2);
    };
    let open = |p: &str| {
        Input::open(p).map_err(|e| {
            fail(cmd, p, e);
            2
        })
    };
    Ok((open(x)?, open(y)?))
}

pub fn comm(a: &[&str]) -> i32 {
    let o = opts!(a, "123");
    let (mut x, mut y) = match two_inputs(a[0], &o.args) {
        Ok(p) => p,
        Err(c) => return c,
    };
    let mut out = Out::new();
    let mut emit = |column: u8, line: &[u8]| {
        if o.has(b'0' + column) {
            return;
        }
        for before in 1..column {
            if !o.has(b'0' + before) {
                out.put(b"\t");
            }
        }
        out.line(line);
    };
    let (mut l, mut r) = (Vec::new(), Vec::new());
    let (mut hl, mut hr) = (x.line(&mut l), y.line(&mut r));
    while hl || hr {
        let order = match (hl, hr) {
            (true, true) => l.cmp(&r),
            (true, false) => Ordering::Less,
            _ => Ordering::Greater,
        };
        match order {
            Ordering::Less => emit(1, &l),
            Ordering::Greater => emit(2, &r),
            Ordering::Equal => emit(3, &l),
        }
        if order.is_le() {
            hl = x.line(&mut l);
        }
        if order.is_ge() {
            hr = y.line(&mut r);
        }
    }
    out.finish(a[0], i32::from(x.error != 0 || y.error != 0))
}

pub fn cmp(a: &[&str]) -> i32 {
    let o = opts!(a, "sl");
    let (mut x, mut y) = match two_inputs(a[0], &o.args) {
        Ok(p) => p,
        Err(c) => return c,
    };
    let mut out = Out::new();
    let (mut byte, mut line, mut status) = (1u64, 1u64, 0);
    loop {
        let (l, r) = (x.byte(), y.byte());
        if x.error != 0 || y.error != 0 {
            return fail(a[0], "lectura", x.error.min(y.error).abs()).max(2);
        }
        match (l, r) {
            (None, None) => break,
            (Some(l), Some(r)) if l == r => line += u64::from(l == b'\n'),
            (Some(l), Some(r)) => {
                status = 1;
                if o.has(b'l') {
                    out.line(format!("{byte} {l:o} {r:o}").as_bytes());
                } else {
                    if !o.has(b's') {
                        let m = format!(
                            "{} {} differ: byte {byte}, line {line}",
                            o.args[0], o.args[1]
                        );
                        out.line(m.as_bytes());
                    }
                    break;
                }
            }
            (l, _) => {
                if !o.has(b's') {
                    warn(
                        a[0],
                        &format!("EOF en {}", o.args[usize::from(l.is_some())]),
                    );
                }
                status = 1;
                break;
            }
        }
        byte += 1;
    }
    out.finish(a[0], status)
}

pub fn seq(a: &[&str]) -> i32 {
    // Negative numbers are operands, so options are parsed by hand.
    let mut args = &a[1..];
    let mut sep = "\n";
    if args.first() == Some(&"-s") && args.len() > 1 {
        sep = args[1];
        args = &args[2..];
    }
    let mut n = [1i64; 3];
    let mut parsed = Vec::new();
    for s in args {
        match s.parse::<i64>() {
            Ok(v) => parsed.push(v),
            Err(_) => {
                warn(a[0], &format!("solo enteros: {s}"));
                return 2;
            }
        }
    }
    match parsed[..] {
        [last] => n[2] = last,
        [first, last] => (n[0], n[2]) = (first, last),
        [first, step, last] if step != 0 => n = [first, step, last],
        _ => {
            warn(a[0], "uso: seq [-s sep] [primero [paso]] último");
            return 2;
        }
    }
    let [mut i, step, last] = n;
    let mut out = Out::new();
    let mut any = false;
    while (step > 0 && i <= last || step < 0 && i >= last) && !out.failed() {
        if any {
            out.put(sep.as_bytes());
        }
        any = true;
        out.put(i.to_string().as_bytes());
        match i.checked_add(step) {
            Some(next) => i = next,
            None => break,
        }
    }
    if any {
        out.put(b"\n");
    }
    out.finish(a[0], 0)
}

/// One pass over the format. Returns how many arguments it used, or `None`
/// after `\c`.
pub fn format_once(
    format: &str,
    args: &[&str],
    out: &mut Vec<u8>,
    bad: &mut bool,
) -> Option<usize> {
    let f = format.as_bytes();
    let (mut i, mut used) = (0, 0);
    while i < f.len() {
        let c = f[i];
        i += 1;
        if c == b'\\' && i < f.len() {
            if f[i] == b'c' {
                return None;
            }
            out.push(escape(f[i]));
            i += 1;
            continue;
        }
        if c != b'%' {
            out.push(c);
            continue;
        }
        if f.get(i) == Some(&b'%') {
            out.push(b'%');
            i += 1;
            continue;
        }
        let (mut left, mut zero, mut width, mut precision) = (false, false, 0usize, None);
        while let Some(&flag @ (b'-' | b'0')) = f.get(i) {
            left |= flag == b'-';
            zero |= flag == b'0';
            i += 1;
        }
        while let Some(d @ b'0'..=b'9') = f.get(i) {
            width = (width * 10 + usize::from(d - b'0')).min(4096);
            i += 1;
        }
        if f.get(i) == Some(&b'.') {
            i += 1;
            let mut p = 0;
            while let Some(d @ b'0'..=b'9') = f.get(i) {
                p = (p * 10 + usize::from(d - b'0')).min(4096);
                i += 1;
            }
            precision = Some(p);
        }
        let kind = f.get(i).copied().unwrap_or(0);
        i += 1;
        let arg = args.get(used).copied();
        used += usize::from(arg.is_some());
        let mut int = || {
            let s = arg.unwrap_or("0");
            s.parse::<i64>().unwrap_or_else(|_| {
                *bad = true;
                0
            })
        };
        let value = match kind {
            b's' => {
                let s = arg.unwrap_or("");
                s.chars().take(precision.unwrap_or(usize::MAX)).collect()
            }
            b'c' => arg
                .and_then(|s| s.chars().next())
                .map(String::from)
                .unwrap_or_default(),
            b'd' | b'i' => int().to_string(),
            b'u' => (int() as u64).to_string(),
            b'x' => format!("{:x}", int()),
            b'X' => format!("{:X}", int()),
            b'o' => format!("{:o}", int()),
            _ => {
                *bad = true;
                String::new()
            }
        };
        let pad = width.saturating_sub(value.chars().count());
        if left {
            out.extend_from_slice(value.as_bytes());
            out.resize(out.len() + pad, b' ');
        } else {
            let zero = zero && kind != b's';
            let sign = usize::from(zero && value.starts_with('-'));
            out.extend_from_slice(&value.as_bytes()[..sign]);
            out.resize(out.len() + pad, if zero { b'0' } else { b' ' });
            out.extend_from_slice(&value.as_bytes()[sign..]);
        }
    }
    Some(used)
}

pub fn printf(a: &[&str]) -> i32 {
    let Some(&format) = a.get(1) else {
        warn(a[0], "falta el formato");
        return 2;
    };
    let mut args = &a[2..];
    let mut out = Out::new();
    let mut bad = false;
    loop {
        let mut piece = Vec::new();
        let used = format_once(format, args, &mut piece, &mut bad);
        out.put(&piece);
        match used {
            Some(n) if n > 0 && n < args.len() => args = &args[n..],
            _ => break,
        }
    }
    if bad {
        warn(a[0], "formato o número no válido");
    }
    out.finish(a[0], i32::from(bad))
}

pub fn yes(a: &[&str]) -> i32 {
    let text = if a.len() > 1 {
        a[1..].join(" ")
    } else {
        String::from("y")
    };
    let mut out = Out::new();
    while !out.failed() {
        out.line(text.as_bytes());
    }
    // A closed pipe is the normal way for `yes` to end.
    i32::from(out.error.get() != sys::EPIPE)
}

pub fn tac(a: &[&str]) -> i32 {
    let o = opts!(a, "");
    let (lines, status) = all_lines(a[0], &o.args);
    let mut out = Out::new();
    for line in lines.iter().rev() {
        out.line(line);
    }
    out.finish(a[0], status)
}

/// Feeds fixed-size blocks of the concatenated inputs to `body`.
fn blocks(
    cmd: &str,
    files: &[&str],
    size: usize,
    out: &mut Out,
    mut body: impl FnMut(usize, &[u8], &mut Out),
) -> (usize, i32) {
    let mut block = Vec::with_capacity(size);
    let mut offset = 0;
    let status = each_input(cmd, files, |_, input| {
        while let Some(b) = input.byte() {
            block.push(b);
            if block.len() == size {
                body(offset, &block, out);
                offset += size;
                block.clear();
                if out.failed() {
                    break;
                }
            }
        }
    });
    if !block.is_empty() {
        body(offset, &block, out);
        offset += block.len();
    }
    (offset, status)
}

pub fn od(a: &[&str]) -> i32 {
    let o = opts!(a, "xcbA:");
    let mut out = Out::new();
    let address = |n: usize| {
        if o.get(b'A') == Some("n") {
            String::new()
        } else {
            format!("{n:07o}")
        }
    };
    let (end, status) = blocks(a[0], &o.args, 16, &mut out, |at, block, out| {
        let mut line = address(at);
        if o.has(b'x') {
            for p in block.chunks(2) {
                line += &format!(
                    " {:04x}",
                    u16::from_le_bytes([p[0], *p.get(1).unwrap_or(&0)])
                );
            }
        } else if o.has(b'c') {
            for &c in block {
                line += &match c {
                    b'\n' => String::from("  \\n"),
                    b'\t' => String::from("  \\t"),
                    0 => String::from("  \\0"),
                    32..=126 => format!("   {}", c as char),
                    _ => format!(" {c:03o}"),
                };
            }
        } else if o.has(b'b') {
            for c in block {
                line += &format!(" {c:03o}");
            }
        } else {
            for p in block.chunks(2) {
                line += &format!(
                    " {:06o}",
                    u16::from_le_bytes([p[0], *p.get(1).unwrap_or(&0)])
                );
            }
        }
        out.line(line.as_bytes());
    });
    if o.get(b'A') != Some("n") {
        out.line(address(end).as_bytes());
    }
    out.finish(a[0], status)
}

pub fn hexdump(a: &[&str]) -> i32 {
    let o = opts!(a, "Cv");
    let mut out = Out::new();
    let (end, status) = blocks(a[0], &o.args, 16, &mut out, |at, block, out| {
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
    out.line(format!("{end:08x}").as_bytes());
    out.finish(a[0], status)
}

pub fn strings(a: &[&str]) -> i32 {
    let o = opts!(a, "n:");
    let min = match number(a[0], o.get(b'n').unwrap_or("4")) {
        Ok(n) => n as usize,
        Err(c) => return c,
    };
    let mut out = Out::new();
    let status = each_input(a[0], &o.args, |_, input| {
        let mut run = Vec::new();
        loop {
            let b = input.byte();
            match b {
                Some(c @ (b'\t' | 32..=126)) => run.push(c),
                _ => {
                    if run.len() >= min && !run.is_empty() {
                        out.line(&run);
                    }
                    run.clear();
                }
            }
            if b.is_none() || out.failed() {
                break;
            }
        }
    });
    out.finish(a[0], status)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_group(group: &[u8]) -> [u8; 4] {
    let mut n = 0u32;
    for i in 0..3 {
        n = n << 8 | u32::from(*group.get(i).unwrap_or(&0));
    }
    core::array::from_fn(|i| {
        if i <= group.len() {
            B64[(n >> (18 - 6 * i) & 63) as usize]
        } else {
            b'='
        }
    })
}

pub fn base64(a: &[&str]) -> i32 {
    let o = opts!(a, "diw:");
    let mut out = Out::new();
    let status;
    if o.has(b'd') {
        let (mut n, mut bits, mut bad) = (0u32, 0, false);
        status = each_input(a[0], &o.args, |_, input| {
            while let Some(c) = input.byte() {
                if c == b'=' || c.is_ascii_whitespace() {
                    continue;
                }
                let Some(v) = B64.iter().position(|&x| x == c) else {
                    bad |= !o.has(b'i');
                    continue;
                };
                n = n << 6 | v as u32;
                bits += 6;
                if bits >= 8 {
                    bits -= 8;
                    out.put(&[(n >> bits) as u8]);
                }
            }
        });
        if bad {
            warn(a[0], "entrada no válida");
            return out.finish(a[0], 1);
        }
    } else {
        let wrap = match number(a[0], o.get(b'w').unwrap_or("76")) {
            Ok(n) => n as usize,
            Err(c) => return c,
        };
        let mut column = 0;
        let mut put = |text: [u8; 4], out: &mut Out| {
            for c in text {
                out.put(&[c]);
                column += 1;
                if column == wrap {
                    out.put(b"\n");
                    column = 0;
                }
            }
        };
        (_, status) = blocks(a[0], &o.args, 3, &mut out, |_, block, out| {
            put(base64_group(block), out)
        });
        if wrap != 0 && column != 0 {
            out.put(b"\n");
        }
    }
    out.finish(a[0], status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grep_regex() {
        for (pattern, ere, line, want) in [
            ("a.c", false, "xabc", Some((1, 4))),
            ("^ab*$", false, "abbb", Some((0, 4))),
            ("a+", false, "a+", Some((0, 2))),
            ("(ab|cd)+x", true, "zabcdx", Some((1, 6))),
            (r"\(a\)\1", false, "baa", Some((1, 3))),
            ("[[:digit:]]{2,}", true, "a1 234", Some((3, 6))),
        ] {
            let re = Regex::new(pattern.as_bytes(), ere, false).unwrap();
            let got = re.find(line.as_bytes(), 0).and_then(|c| c[0]);
            assert_eq!(got, want, "{pattern}");
        }
        assert!(Regex::new(b"(a", true, false).is_none());
    }

    #[test]
    fn sed_scripts() {
        for (script, want) in [
            ("s/o/0/g", "0ne\ntw0\n"),
            ("2d", "one\n"),
            ("/tw/!d", "two\n"),
            ("1,/two/s/\\(.\\)/<\\1&>/", "<oo>ne\n<tt>wo\n"),
            ("$p;1q", "one\n"),
        ] {
            let mut commands = sed_parse(script, false).unwrap();
            let mut got = Vec::new();
            for (n, line) in ["one", "two"].iter().enumerate() {
                let mut line = line.as_bytes().to_vec();
                let (deleted, quit) =
                    sed_line(&mut commands, &mut line, n as u64 + 1, n == 1, &mut got);
                if !deleted {
                    got.extend_from_slice(&line);
                    got.push(b'\n');
                }
                if quit {
                    break;
                }
            }
            assert_eq!(text(&got), want, "{script}");
        }
        assert!(sed_parse("s/a/b", false).is_none());
    }

    #[test]
    fn sort_cut_tr_printf_base64() {
        let spec = SortSpec {
            numeric: true,
            key: Some((2, 2)),
            sep: Some(b':'),
            ..Default::default()
        };
        assert_eq!(spec.compare(b"a:9", b"b:10"), Ordering::Less);
        assert_eq!(ranges("2,4-"), Some(vec![(2, 2), (4, usize::MAX)]));
        assert_eq!(ranges("0"), None);
        assert_eq!(tr_set("a-c\\n"), b"abc\n");
        let (mut out, mut bad) = (Vec::new(), false);
        format_once("%-3s|%03d\\n", &["a", "-5"], &mut out, &mut bad);
        assert_eq!((text(&out).as_str(), bad), ("a  |-05\n", false));
        assert_eq!(&base64_group(b"ab"), b"YWI=");
    }
}
