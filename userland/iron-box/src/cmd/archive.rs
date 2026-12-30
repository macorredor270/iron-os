//! Checksums, comparison, gzip and tar.

use super::files::{
    base_name, dir_name, glob, join as path_join, kind, lstat, make_dirs, read_link,
};
use super::ls::mode_string;
use super::system::format_date;
use super::text::{opts, opts_long};
use super::*;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use iron_rt::sys::{O_EXCL, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};

/// A block hash with 64-byte blocks (MD5 and SHA-256).
struct Hasher {
    sha: bool,
    state: [u32; 8],
    block: [u8; 64],
    used: usize,
    total: u64,
}

impl Hasher {
    fn new(sha: bool) -> Self {
        let state = if sha {
            [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ]
        } else {
            [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0, 0, 0, 0]
        };
        Hasher {
            sha,
            state,
            block: [0; 64],
            used: 0,
            total: 0,
        }
    }
    fn update(&mut self, data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        for &b in data {
            self.block[self.used] = b;
            self.used += 1;
            if self.used == 64 {
                if self.sha {
                    sha256_block(&mut self.state, &self.block);
                } else {
                    md5_block(&mut self.state, &self.block);
                }
                self.used = 0;
            }
        }
    }
    fn finish(mut self) -> String {
        let bits = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.used != 56 {
            self.update(&[0]);
        }
        self.update(&if self.sha {
            bits.to_be_bytes()
        } else {
            bits.to_le_bytes()
        });
        let words = if self.sha { 8 } else { 4 };
        self.state[..words]
            .iter()
            .map(|&w| format!("{:08x}", if self.sha { w } else { w.swap_bytes() }))
            .collect()
    }
}

fn sha256_block(state: &mut [u32; 8], block: &[u8; 64]) {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut w = [0u32; 64];
    for i in 0..64 {
        w[i] = if i < 16 {
            u32::from_be_bytes(core::array::from_fn(|j| block[i * 4 + j]))
        } else {
            let (a, b) = (w[i - 15], w[i - 2]);
            let s0 = a.rotate_right(7) ^ a.rotate_right(18) ^ (a >> 3);
            let s1 = b.rotate_right(17) ^ b.rotate_right(19) ^ (b >> 10);
            w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1)
        };
    }
    let mut v = *state;
    for i in 0..64 {
        let [a, b, c, d, e, f, g, h] = v;
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add((e & f) ^ (!e & g))
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
        v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
    }
    for (s, x) in state.iter_mut().zip(v) {
        *s = s.wrapping_add(x);
    }
}

fn md5_block(state: &mut [u32; 8], block: &[u8; 64]) {
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    const SHIFT: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    let [mut a, mut b, mut c, mut d] = [state[0], state[1], state[2], state[3]];
    for i in 0..64 {
        let (f, g) = match i / 16 {
            0 => ((b & c) | (!b & d), i),
            1 => ((d & b) | (!d & c), 5 * i + 1),
            2 => (b ^ c ^ d, 3 * i + 5),
            _ => (c ^ (b | !d), 7 * i),
        };
        let word = u32::from_le_bytes(core::array::from_fn(|j| block[g % 16 * 4 + j]));
        let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(word);
        (a, d, c) = (d, c, b);
        b = b.wrapping_add(sum.rotate_left(SHIFT[i / 16][i % 4]));
    }
    for (s, x) in state.iter_mut().zip([a, b, c, d]) {
        *s = s.wrapping_add(x);
    }
}

pub fn digest(sha: bool, path: &str) -> Result<String, i64> {
    let mut input = Input::open(path)?;
    let mut hash = Hasher::new(sha);
    while let Some(chunk) = input.chunk() {
        hash.update(chunk);
    }
    match input.error {
        0 => Ok(hash.finish()),
        e => Err(e),
    }
}

fn checksum(a: &[&str], sha: bool) -> i32 {
    let o = opts!(a, "c");
    let mut out = Out::new();
    let mut status = 0;
    if o.has(b'c') {
        let lists = if o.args.is_empty() {
            vec!["-"]
        } else {
            o.args.clone()
        };
        status |= each_input(a[0], &lists, |_, input| {
            let mut line = Vec::new();
            while input.line(&mut line) {
                let line = text(&line);
                let Some((want, name)) = line.split_once(' ') else {
                    warn(a[0], "línea de suma no válida");
                    status = 1;
                    continue;
                };
                let name = name.trim_start_matches([' ', '*']);
                let ok = digest(sha, name).is_ok_and(|d| d.eq_ignore_ascii_case(want));
                status |= i32::from(!ok);
                let verdict = if ok { "OK" } else { "FAILED" };
                out.line(format!("{name}: {verdict}").as_bytes());
            }
        });
    } else {
        let files = if o.args.is_empty() {
            vec!["-"]
        } else {
            o.args.clone()
        };
        for path in files {
            match digest(sha, path) {
                Ok(d) => out.line(format!("{d}  {path}").as_bytes()),
                Err(e) => status = fail(a[0], path, e),
            }
        }
    }
    out.finish(a[0], status)
}

pub fn sha256sum(a: &[&str]) -> i32 {
    checksum(a, true)
}
pub fn md5sum(a: &[&str]) -> i32 {
    checksum(a, false)
}

/// Line edits turning `a` into `b`: (start_a, end_a, start_b, end_b) hunks.
// shortcut: quadratic table on the differing middle, refused above 16M cells;
// use Myers' algorithm if large rewrites must be compared.
pub fn hunks(a: &[Vec<u8>], b: &[Vec<u8>]) -> Option<Vec<(usize, usize, usize, usize)>> {
    let head = a.iter().zip(b).take_while(|p| p.0 == p.1).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|p| p.0 == p.1)
        .count();
    let (x, y) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let width = y.len() + 1;
    let cells = (x.len() + 1).checked_mul(width).filter(|&n| n <= 1 << 24)?;
    let mut common = vec![0u32; cells];
    for i in (0..x.len()).rev() {
        for j in (0..y.len()).rev() {
            common[i * width + j] = if x[i] == y[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }
    let mut result: Vec<(usize, usize, usize, usize)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < x.len() || j < y.len() {
        if i < x.len() && j < y.len() && x[i] == y[j] {
            (i, j) = (i + 1, j + 1);
            continue;
        }
        let (si, sj) = (i, j);
        let down = j == y.len()
            || (i < x.len() && common[(i + 1) * width + j] >= common[i * width + j + 1]);
        if down {
            i += 1;
        } else {
            j += 1;
        }
        match result.last_mut() {
            Some(h) if h.1 == head + si && h.3 == head + sj => (h.1, h.3) = (head + i, head + j),
            _ => result.push((head + si, head + i, head + sj, head + j)),
        }
    }
    Some(result)
}

struct Diff<'a> {
    cmd: &'a str,
    /// The command with its options, for the header of each pair.
    title: String,
    options: Opts<'a>,
    context: usize,
    colour: bool,
    out: Out,
}

impl Diff<'_> {
    /// A line as it is compared.
    fn key(&self, line: &[u8]) -> Vec<u8> {
        let o = &self.options;
        let mut key: Vec<u8> = if o.has(b'w') {
            line.iter()
                .copied()
                .filter(|c| !c.is_ascii_whitespace())
                .collect()
        } else if o.has(b'b') {
            let words = line.split(|c| c.is_ascii_whitespace());
            let mut key = Vec::new();
            for (i, word) in words.enumerate() {
                if i > 0 && !key.ends_with(b" ") {
                    key.push(b' ');
                }
                key.extend_from_slice(word);
            }
            while key.ends_with(b" ") {
                key.pop();
            }
            key
        } else {
            line.to_vec()
        };
        if o.has(b'i') {
            key.make_ascii_lowercase();
        }
        key
    }

    fn put(&mut self, mark: &str, line: &[u8]) {
        let colour = match mark.as_bytes().first() {
            Some(b'-' | b'<') if self.colour => "\x1b[31m",
            Some(b'+' | b'>') if self.colour => "\x1b[32m",
            _ => "",
        };
        self.out.put(colour.as_bytes());
        self.out.put(mark.as_bytes());
        let whole = line.strip_suffix(b"\n");
        self.out.put(whole.unwrap_or(line));
        if !colour.is_empty() {
            self.out.put(b"\x1b[0m");
        }
        self.out.put(b"\n");
        if whole.is_none() {
            self.out.put(b"\\ No newline at end of file\n");
        }
    }

    /// Compares two files; `title` goes before their differences.
    fn files(&mut self, left: &str, right: &str, title: &str) -> i32 {
        let missing = |path: &str| self.options.has(b'N') && lstat(path).is_err();
        let (no_left, no_right) = (missing(left), missing(right));
        let read = |path: &str, none: bool| -> Result<Vec<u8>, i32> {
            if none {
                return Ok(Vec::new());
            }
            read_all(path).map_err(|e| {
                fail(self.cmd, path, e);
                2
            })
        };
        let (x, y) = match (read(left, no_left), read(right, no_right)) {
            (Ok(x), Ok(y)) => (x, y),
            _ => return 2,
        };
        if x == y {
            if self.options.has(b's') {
                self.out
                    .line(format!("Files {left} and {right} are identical").as_bytes());
            }
            return 0;
        }
        let binary = |data: &[u8]| data.iter().take(4096).any(|&b| b == 0);
        if !self.options.has(b'a') && (binary(&x) || binary(&y)) {
            self.out
                .line(format!("Binary files {left} and {right} differ").as_bytes());
            return 1;
        }
        let split = |data: &[u8]| -> Vec<Vec<u8>> {
            data.split_inclusive(|&c| c == b'\n')
                .map(<[u8]>::to_vec)
                .collect()
        };
        let (x, y) = (split(&x), split(&y));
        let keys =
            |lines: &[Vec<u8>]| -> Vec<Vec<u8>> { lines.iter().map(|l| self.key(l)).collect() };
        let Some(mut changes) = hunks(&keys(&x), &keys(&y)) else {
            warn(self.cmd, "diferencia demasiado grande");
            return 2;
        };
        if self.options.has(b'B') {
            changes.retain(|&(s, e, t, u)| {
                x[s..e]
                    .iter()
                    .chain(&y[t..u])
                    .any(|l| l.as_slice() != b"\n")
            });
        }
        if self.options.has(b'y') {
            self.side_by_side(&x, &y, &changes);
            return i32::from(!changes.is_empty());
        }
        if changes.is_empty() {
            return 0;
        }
        if self.options.has(b'q') {
            self.out
                .line(format!("Files {left} and {right} differ").as_bytes());
            return 1;
        }
        if !title.is_empty() {
            self.out.line(title.as_bytes());
        }
        if self.options.has(b'u') || self.options.has(b'U') {
            self.unified(left, right, &x, &y, &changes);
        } else {
            self.normal(&x, &y, &changes);
        }
        1
    }

    fn unified(
        &mut self,
        left: &str,
        right: &str,
        x: &[Vec<u8>],
        y: &[Vec<u8>],
        changes: &[(usize, usize, usize, usize)],
    ) {
        for (mark, path) in [("---", left), ("+++", right)] {
            let label = self.options.all(b'l').nth(usize::from(mark == "+++"));
            let line = match (label, lstat(path)) {
                (Some(label), _) => format!("{mark} {label}"),
                (None, Ok(st)) => format!(
                    "{mark} {path}\t{}.{:09} {}",
                    format_date(st.mtime_sec as i64, "%Y-%m-%d %H:%M:%S"),
                    st.mtime_nsec,
                    format_date(st.mtime_sec as i64, "%z")
                ),
                (None, Err(_)) => format!("{mark} {path}\t1970-01-01 00:00:00.000000000 +0000"),
            };
            self.out.line(line.as_bytes());
        }
        let context = self.context;
        let mut at = 0;
        while at < changes.len() {
            // Hunks closer than twice the context are printed together.
            let mut end = at + 1;
            while end < changes.len() && changes[end].0 - changes[end - 1].1 <= 2 * context {
                end += 1;
            }
            let (first, last) = (changes[at], changes[end - 1]);
            let before = first.0.min(context);
            let after = (x.len() - last.1).min(context);
            let range = |start: usize, stop: usize| match stop - start {
                1 => format!("{}", start + 1),
                0 => format!("{start},0"),
                count => format!("{},{count}", start + 1),
            };
            let header = format!(
                "@@ -{} +{} @@",
                range(first.0 - before, last.1 + after),
                range(first.2 - before, last.3 + after)
            );
            if self.colour {
                self.out.line(format!("\x1b[36m{header}\x1b[0m").as_bytes());
            } else {
                self.out.line(header.as_bytes());
            }
            let mut i = first.0 - before;
            for &(s, e, t, u) in &changes[at..end] {
                x[i..s].iter().for_each(|l| self.put(" ", l));
                x[s..e].iter().for_each(|l| self.put("-", l));
                y[t..u].iter().for_each(|l| self.put("+", l));
                i = e;
            }
            x[i..last.1 + after].iter().for_each(|l| self.put(" ", l));
            at = end;
        }
    }

    fn normal(&mut self, x: &[Vec<u8>], y: &[Vec<u8>], changes: &[(usize, usize, usize, usize)]) {
        let range = |s: usize, e: usize| {
            if e > s + 1 {
                format!("{},{e}", s + 1)
            } else if e == s {
                format!("{s}")
            } else {
                format!("{e}")
            }
        };
        for &(s, e, t, u) in changes {
            let kind = if s == e {
                'a'
            } else if t == u {
                'd'
            } else {
                'c'
            };
            self.out
                .line(format!("{}{kind}{}", range(s, e), range(t, u)).as_bytes());
            x[s..e].iter().for_each(|l| self.put("< ", l));
            if kind == 'c' {
                self.out.line(b"---");
            }
            y[t..u].iter().for_each(|l| self.put("> ", l));
        }
    }

    /// `-y`: both files in columns, with GNU's 130 columns by default.
    fn side_by_side(
        &mut self,
        x: &[Vec<u8>],
        y: &[Vec<u8>],
        changes: &[(usize, usize, usize, usize)],
    ) {
        let total: usize = self
            .options
            .get(b'W')
            .and_then(|w| w.parse().ok())
            .unwrap_or(130)
            .clamp(8, 4096);
        let right = (total + 8 + 3) / 16 * 8;
        let half = right.saturating_sub(3).min(total - right.min(total));
        let gutter = (half + right).saturating_sub(1) / 2;
        // Moves with tabs where they fit, as GNU does.
        let advance = |out: &mut Out, mut from: usize, to: usize| {
            while from < to {
                let tab = from + 8 - from % 8;
                if tab <= to {
                    out.put(b"\t");
                    from = tab;
                } else {
                    out.put(b" ");
                    from += 1;
                }
            }
        };
        let column = |out: &mut Out, line: &[u8]| -> usize {
            let shown = text(line.strip_suffix(b"\n").unwrap_or(line));
            let mut width = 0;
            for c in shown.chars() {
                let next = if c == '\t' {
                    width + 8 - width % 8
                } else {
                    width + 1
                };
                if next > half {
                    break;
                }
                out.put(c.encode_utf8(&mut [0; 4]).as_bytes());
                width = next;
            }
            width
        };
        let hide = self.options.has(b'S');
        let row = |a: Option<&Vec<u8>>, b: Option<&Vec<u8>>, mark: u8, out: &mut Out| {
            let mut at = a.map_or(0, |line| column(out, line));
            if mark != b' ' {
                advance(out, at, gutter);
                out.put(&[mark]);
                at = gutter + 1;
            }
            if let Some(line) = b
                && line.as_slice() != b"\n"
            {
                advance(out, at, right);
                column(out, line);
            }
            out.put(b"\n");
        };
        let (mut i, mut j) = (0, 0);
        let whole = [(x.len(), x.len(), y.len(), y.len())];
        for &(s, e, t, u) in changes.iter().chain(&whole) {
            while i < s && j < t {
                if !hide {
                    row(Some(&x[i]), Some(&y[j]), b' ', &mut self.out);
                }
                (i, j) = (i + 1, j + 1);
            }
            while i < e || j < u {
                let (a, b) = ((i < e).then(|| &x[i]), (j < u).then(|| &y[j]));
                let mark = match (a, b) {
                    (Some(_), Some(_)) => b'|',
                    (Some(_), None) => b'<',
                    _ => b'>',
                };
                row(a, b, mark, &mut self.out);
                i += usize::from(a.is_some());
                j += usize::from(b.is_some());
            }
        }
    }

    fn folders(&mut self, left: &str, right: &str) -> i32 {
        let (x, y) = match (super::files::list(left), super::files::list(right)) {
            (Ok(x), Ok(y)) => (x, y),
            (Err(e), _) => return fail(self.cmd, left, e).max(2),
            (_, Err(e)) => return fail(self.cmd, right, e).max(2),
        };
        let mut names: Vec<&String> = x.iter().chain(&y).collect();
        names.sort();
        names.dedup();
        names.retain(|n| {
            !self
                .options
                .all(b'x')
                .any(|p| glob(p.as_bytes(), n.as_bytes()))
        });
        let mut status = 0;
        for name in names {
            let (a, b) = (path_join(left, name), path_join(right, name));
            let folder = |path: &str| super::files::is_dir(path);
            let absent = if !y.contains(name) {
                Some(left)
            } else if !x.contains(name) {
                Some(right)
            } else {
                None
            };
            if let Some(only) = absent
                && !self.options.has(b'N')
            {
                self.out.line(format!("Only in {only}: {name}").as_bytes());
                status = status.max(1);
            } else if folder(&a) && folder(&b) {
                if self.options.has(b'r') {
                    status = status.max(self.folders(&a, &b));
                } else {
                    let line = format!("Common subdirectories: {a} and {b}");
                    self.out.line(line.as_bytes());
                }
            } else if folder(&a) != folder(&b) {
                let what = |p: &str| {
                    if folder(p) {
                        "directory"
                    } else {
                        "regular file"
                    }
                };
                let line = format!(
                    "File {a} is a {} while file {b} is a {}",
                    what(&a),
                    what(&b)
                );
                self.out.line(line.as_bytes());
                status = status.max(1);
            } else {
                let title = self.title.clone();
                status = status.max(self.files(&a, &b, &format!("{title} {a} {b}")));
            }
        }
        status
    }
}

pub fn diff(a: &[&str]) -> i32 {
    let long = [
        ("unified", 'U'),
        ("brief", 'q'),
        ("recursive", 'r'),
        ("new-file", 'N'),
        ("ignore-case", 'i'),
        ("ignore-all-space", 'w'),
        ("ignore-space-change", 'b'),
        ("ignore-blank-lines", 'B'),
        ("side-by-side", 'y'),
        ("suppress-common-lines", 'S'),
        ("width", 'W'),
        ("text", 'a'),
        ("exclude", 'x'),
        ("report-identical-files", 's'),
        ("label", 'l'),
        ("color", 'c'),
    ];
    // `--unified` and `--color` may come without a value.
    let argv: Vec<&str> = a
        .iter()
        .map(|&word| match word {
            "--unified" => "-u",
            "--color" => "--color=auto",
            word => word,
        })
        .collect();
    let options = opts_long!(&argv, "uqrNiwbByaSsU:W:x:l:c:", &long);
    let &[left, right] = options.args.as_slice() else {
        warn(a[0], "uso: diff [-uqrNiwbBy] archivo1 archivo2");
        return 2;
    };
    let context = match options.get(b'U').map(|n| number(a[0], n)) {
        Some(Ok(n)) => n as usize,
        Some(Err(code)) => return code,
        None => 3,
    };
    let colour = match options.get(b'c') {
        Some("always") => true,
        Some("auto") => sys::is_tty(1),
        _ => false,
    };
    let flags = a[1..].iter().filter(|w| w.len() > 1 && w.starts_with('-'));
    let title = core::iter::once(&"diff").chain(flags).copied();
    let mut diff = Diff {
        cmd: a[0],
        title: title.collect::<Vec<_>>().join(" "),
        options,
        context,
        colour,
        out: Out::new(),
    };
    let folder = |path: &str| path != "-" && super::files::is_dir(path);
    let status = match (folder(left), folder(right)) {
        (true, true) => diff.folders(left, right),
        // A folder and a file: the file of that name inside.
        (true, false) => diff.files(&path_join(left, base_name(right)), right, ""),
        (false, true) => diff.files(left, &path_join(right, base_name(left)), ""),
        _ => diff.files(left, right, ""),
    };
    diff.out.finish(a[0], status)
}

/// Inner join of two inputs sorted on the join field.
pub fn join(a: &[&str]) -> i32 {
    let o = opts!(a, "t:1:2:");
    let [left, right] = o.args.as_slice() else {
        warn(a[0], "uso: join [-t c] [-1 n] [-2 n] archivo1 archivo2");
        return 2;
    };
    let sep = o.get(b't').and_then(|s| s.bytes().next());
    let field = |c| match o.get(c).map_or(Ok(1), |v| number(a[0], v)) {
        Ok(n) if n > 0 => Ok(n as usize - 1),
        _ => Err(2),
    };
    let (Ok(first), Ok(second)) = (field(b'1'), field(b'2')) else {
        return 2;
    };
    type Row = (Vec<u8>, Vec<Vec<u8>>);
    let rows = |path: &str, key: usize| -> Result<Vec<Row>, i64> {
        let data = read_all(path)?;
        let data = data.strip_suffix(b"\n").unwrap_or(&data);
        if data.is_empty() {
            return Ok(Vec::new());
        }
        Ok(data
            .split(|&c| c == b'\n')
            .map(|line| {
                let mut fields: Vec<Vec<u8>> = match sep {
                    Some(s) => line.split(|&c| c == s).map(<[u8]>::to_vec).collect(),
                    None => line
                        .split(u8::is_ascii_whitespace)
                        .filter(|f| !f.is_empty())
                        .map(<[u8]>::to_vec)
                        .collect(),
                };
                let k = if key < fields.len() {
                    fields.remove(key)
                } else {
                    Vec::new()
                };
                (k, fields)
            })
            .collect())
    };
    let x = match rows(left, first) {
        Ok(r) => r,
        Err(e) => return fail(a[0], left, e),
    };
    let y = match rows(right, second) {
        Ok(r) => r,
        Err(e) => return fail(a[0], right, e),
    };
    let mut out = Out::new();
    let mut start = 0;
    for (key, fields) in &x {
        while start < y.len() && y[start].0 < *key {
            start += 1;
        }
        for (_, other) in y[start..].iter().take_while(|r| r.0 == *key) {
            let mut row = vec![key.clone()];
            row.extend(fields.iter().chain(other).cloned());
            out.line(&row.join(&sep.unwrap_or(b' ')));
        }
    }
    out.finish(a[0], 0)
}

type Sink<'a> = dyn FnMut(&[u8]) -> Result<(), &'static str> + 'a;

fn crc32(mut crc: u32, data: &[u8]) -> u32 {
    crc = !crc;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = crc >> 1 ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
fn length_extra(code: usize) -> u32 {
    if code < 8 || code == 28 {
        0
    } else {
        code as u32 / 4 - 1
    }
}
fn dist_extra(code: usize) -> u32 {
    if code < 4 { 0 } else { code as u32 / 2 - 1 }
}

/// Canonical Huffman decoding table: codes per length and sorted symbols.
struct Huffman {
    count: [u16; 16],
    symbol: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Huffman {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[usize::from(l)] += 1;
        }
        count[0] = 0;
        let mut symbol = Vec::new();
        for length in 1..16 {
            symbol.extend(
                (0..lengths.len())
                    .filter(|&s| lengths[s] == length)
                    .map(|s| s as u16),
            );
        }
        Huffman { count, symbol }
    }
}

struct Inflate<'a, 'b> {
    input: &'a mut Input,
    bits: u32,
    held: u32,
    window: Vec<u8>,
    at: usize,
    total: u64,
    crc: u32,
    sink: &'a mut Sink<'b>,
}

const BAD: &str = "datos comprimidos no válidos";

impl Inflate<'_, '_> {
    fn bit(&mut self) -> Result<u32, &'static str> {
        if self.held == 0 {
            self.bits = self.input.byte().ok_or("fin inesperado")?.into();
            self.held = 8;
        }
        let b = self.bits & 1;
        self.bits >>= 1;
        self.held -= 1;
        Ok(b)
    }
    fn take(&mut self, n: u32) -> Result<u32, &'static str> {
        let mut value = 0;
        for i in 0..n {
            value |= self.bit()? << i;
        }
        Ok(value)
    }
    fn decode(&mut self, table: &Huffman) -> Result<usize, &'static str> {
        let (mut code, mut first, mut index) = (0u32, 0u32, 0u32);
        for length in 1..16 {
            code |= self.bit()?;
            let count = u32::from(table.count[length]);
            if code < first + count {
                let at = (index + code - first) as usize;
                return table.symbol.get(at).map(|&s| s.into()).ok_or(BAD);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(BAD)
    }
    fn flush(&mut self) -> Result<(), &'static str> {
        let piece = &self.window[..self.at];
        self.crc = crc32(self.crc, piece);
        (self.sink)(piece)?;
        self.at = 0;
        Ok(())
    }
    fn emit(&mut self, byte: u8) -> Result<(), &'static str> {
        self.window[self.at] = byte;
        self.at += 1;
        self.total += 1;
        if self.at == self.window.len() {
            self.flush()?;
        }
        Ok(())
    }
    fn codes(&mut self, literals: &Huffman, distances: &Huffman) -> Result<(), &'static str> {
        loop {
            let symbol = self.decode(literals)?;
            match symbol {
                0..=255 => self.emit(symbol as u8)?,
                256 => return Ok(()),
                _ => {
                    let code = symbol - 257;
                    let base = *LENGTH_BASE.get(code).ok_or(BAD)?;
                    let length = u32::from(base) + self.take(length_extra(code))?;
                    let code = self.decode(distances)?;
                    let base = *DIST_BASE.get(code).ok_or(BAD)?;
                    let distance = usize::from(base) + self.take(dist_extra(code))? as usize;
                    if distance as u64 > self.total {
                        return Err(BAD);
                    }
                    for _ in 0..length {
                        let size = self.window.len();
                        self.emit(self.window[(self.at + size - distance) % size])?;
                    }
                }
            }
        }
    }
    fn stored(&mut self) -> Result<(), &'static str> {
        self.held = 0;
        let length = self.take(16)?;
        if self.take(16)? != length ^ 0xffff {
            return Err(BAD);
        }
        for _ in 0..length {
            let b = self.take(8)? as u8;
            self.emit(b)?;
        }
        Ok(())
    }
    fn dynamic(&mut self) -> Result<(), &'static str> {
        let literals = self.take(5)? as usize + 257;
        let distances = self.take(5)? as usize + 1;
        let codes = self.take(4)? as usize + 4;
        let order = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];
        let mut lengths = [0u8; 19];
        for &i in order.iter().take(codes) {
            lengths[i] = self.take(3)? as u8;
        }
        let table = Huffman::new(&lengths);
        let mut all = Vec::new();
        while all.len() < literals + distances {
            let symbol = self.decode(&table)?;
            let (value, times) = match symbol {
                0..=15 => (symbol as u8, 1),
                16 => (*all.last().ok_or(BAD)?, 3 + self.take(2)?),
                17 => (0, 3 + self.take(3)?),
                _ => (0, 11 + self.take(7)?),
            };
            all.extend((0..times).map(|_| value));
        }
        if all.len() != literals + distances {
            return Err(BAD);
        }
        let (l, d) = all.split_at(literals);
        self.codes(&Huffman::new(l), &Huffman::new(d))
    }
    fn fixed(&mut self) -> Result<(), &'static str> {
        let lengths: Vec<u8> = (0..288)
            .map(|s| match s {
                0..=143 => 8,
                144..=255 => 9,
                256..=279 => 7,
                _ => 8,
            })
            .collect();
        self.codes(&Huffman::new(&lengths), &Huffman::new(&[5; 30]))
    }
    fn member(&mut self) -> Result<(), &'static str> {
        loop {
            let last = self.take(1)?;
            match self.take(2)? {
                0 => self.stored()?,
                1 => self.fixed()?,
                2 => self.dynamic()?,
                _ => return Err(BAD),
            }
            if last == 1 {
                return self.flush();
            }
        }
    }
}

/// Decompresses every gzip member of `input` into `sink`.
pub fn gunzip_to(input: &mut Input, sink: &mut Sink<'_>) -> Result<(), &'static str> {
    let mut first = true;
    loop {
        let Some(magic) = input.byte() else {
            return if first { Err("archivo vacío") } else { Ok(()) };
        };
        let mut byte = || input.byte().ok_or("fin inesperado");
        if magic != 0x1f || byte()? != 0x8b || byte()? != 8 {
            return Err("no es un archivo gzip");
        }
        let flags = byte()?;
        for _ in 0..6 {
            byte()?;
        }
        if flags & 4 != 0 {
            let extra = u16::from_le_bytes([byte()?, byte()?]);
            for _ in 0..extra {
                byte()?;
            }
        }
        for flag in [8, 16] {
            if flags & flag != 0 {
                while byte()? != 0 {}
            }
        }
        if flags & 2 != 0 {
            byte()?;
            byte()?;
        }
        let mut state = Inflate {
            input: &mut *input,
            bits: 0,
            held: 0,
            window: vec![0; 32768],
            at: 0,
            total: 0,
            crc: 0,
            sink: &mut *sink,
        };
        state.member()?;
        let (crc, total) = (state.crc, state.total as u32);
        let mut trailer = [0u8; 8];
        for slot in &mut trailer {
            *slot = input.byte().ok_or("fin inesperado")?;
        }
        let word = |i| u32::from_le_bytes(core::array::from_fn(|j| trailer[i + j]));
        if word(0) != crc || word(4) != total {
            return Err("suma de comprobación incorrecta");
        }
        first = false;
    }
}

/// Streaming gzip writer: one fixed-Huffman block per 32 KiB, LZ77 inside it.
pub struct Gzip<'a, 'b> {
    pending: Vec<u8>,
    out: Vec<u8>,
    bits: u32,
    held: u32,
    crc: u32,
    total: u32,
    sink: &'a mut Sink<'b>,
}

impl<'a, 'b> Gzip<'a, 'b> {
    pub fn new(sink: &'a mut Sink<'b>) -> Self {
        Gzip {
            pending: Vec::new(),
            out: vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3],
            bits: 0,
            held: 0,
            crc: 0,
            total: 0,
            sink,
        }
    }
    fn put(&mut self, value: u32, count: u32) {
        self.bits |= value << self.held;
        self.held += count;
        while self.held >= 8 {
            self.out.push(self.bits as u8);
            self.bits >>= 8;
            self.held -= 8;
        }
    }
    /// Huffman codes go most significant bit first.
    fn code(&mut self, code: u32, length: u32) {
        self.put(code.reverse_bits() >> (32 - length), length);
    }
    fn literal(&mut self, s: u32) {
        match s {
            0..=143 => self.code(0x30 + s, 8),
            144..=255 => self.code(0x190 + s - 144, 9),
            256..=279 => self.code(s - 256, 7),
            _ => self.code(0xc0 + s - 280, 8),
        }
    }
    fn block(&mut self, data: &[u8], last: bool) -> Result<(), &'static str> {
        self.put(u32::from(last), 1);
        self.put(1, 2);
        let mut seen = vec![usize::MAX; 1 << 13];
        let mut i = 0;
        while i < data.len() {
            let mut length = 0;
            let mut distance = 0;
            if i + 3 <= data.len() {
                let key = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], 0]);
                let slot = (key.wrapping_mul(0x9E37_79B1) >> 19) as usize;
                let previous = seen[slot];
                seen[slot] = i;
                if previous < i {
                    length = data[previous..]
                        .iter()
                        .zip(&data[i..])
                        .take(258)
                        .take_while(|p| p.0 == p.1)
                        .count();
                    distance = i - previous;
                }
            }
            if length < 3 {
                self.literal(data[i].into());
                i += 1;
                continue;
            }
            let l = LENGTH_BASE.iter().rposition(|&b| usize::from(b) <= length);
            let d = DIST_BASE.iter().rposition(|&b| usize::from(b) <= distance);
            let (l, d) = (l.unwrap_or(0), d.unwrap_or(0));
            self.literal(257 + l as u32);
            self.put(
                (length - usize::from(LENGTH_BASE[l])) as u32,
                length_extra(l),
            );
            self.code(d as u32, 5);
            self.put((distance - usize::from(DIST_BASE[d])) as u32, dist_extra(d));
            i += length;
        }
        self.literal(256);
        (self.sink)(&self.out)?;
        self.out.clear();
        Ok(())
    }
    pub fn write(&mut self, data: &[u8]) -> Result<(), &'static str> {
        self.crc = crc32(self.crc, data);
        self.total = self.total.wrapping_add(data.len() as u32);
        self.pending.extend_from_slice(data);
        while self.pending.len() > 32768 {
            let rest = self.pending.split_off(32768);
            let block = core::mem::replace(&mut self.pending, rest);
            self.block(&block, false)?;
        }
        Ok(())
    }
    pub fn finish(mut self) -> Result<(), &'static str> {
        let block = core::mem::take(&mut self.pending);
        self.block(&block, true)?;
        self.put(0, 7);
        let trailer = [self.crc.to_le_bytes(), self.total.to_le_bytes()].concat();
        self.out.extend_from_slice(&trailer);
        (self.sink)(&self.out)
    }
}

fn to_fd(fd: usize) -> impl FnMut(&[u8]) -> Result<(), &'static str> {
    move |data| sys::write_all(fd, data).map_err(sys::strerror)
}

fn gzip_stream(input: &mut Input, fd: usize, decompress: bool) -> Result<(), &'static str> {
    let mut sink = to_fd(fd);
    if decompress {
        gunzip_to(input, &mut sink)?;
    } else {
        let mut gzip = Gzip::new(&mut sink);
        while let Some(chunk) = input.chunk() {
            gzip.write(chunk)?;
        }
        if input.error == 0 {
            gzip.finish()?;
        }
    }
    match input.error {
        0 => Ok(()),
        e => Err(sys::strerror(e)),
    }
}

pub fn gzip(a: &[&str]) -> i32 {
    let long = [
        ("decompress", 'd'),
        ("stdout", 'c'),
        ("keep", 'k'),
        ("force", 'f'),
        ("test", 't'),
        ("fast", '1'),
        ("best", '9'),
    ];
    // One level of compression: the digits are accepted and change nothing.
    let o = opts_long!(a, "dckftvqnN123456789", &long);
    let name = base_name(a[0]);
    let zcat = matches!(name, "zcat" | "vercomprimido");
    let decompress = zcat || o.has(b'd') || matches!(name, "gunzip" | "descomprimir");
    let to_stdout = zcat || o.has(b'c') || o.args.is_empty();
    let files = if o.args.is_empty() {
        vec!["-"]
    } else {
        o.args.clone()
    };
    let mut status = 0;
    for path in files {
        let mut input = match Input::open(path) {
            Ok(i) => i,
            Err(e) => {
                status = fail(a[0], path, e);
                continue;
            }
        };
        if o.has(b't') {
            if let Err(m) = gunzip_to(&mut input, &mut |_| Ok(())) {
                warn(a[0], &format!("{path}: {m}"));
                status = 1;
            }
            continue;
        }
        if to_stdout || path == "-" {
            if let Err(m) = gzip_stream(&mut input, 1, decompress) {
                warn(a[0], &format!("{path}: {m}"));
                status = 1;
            }
            continue;
        }
        let target = if !decompress {
            format!("{path}.gz")
        } else if let Some(stem) = path.strip_suffix(".tgz") {
            format!("{stem}.tar")
        } else if let Some(stem) = path.strip_suffix(".gz") {
            String::from(stem)
        } else {
            warn(a[0], &format!("{path}: no termina en .gz"));
            status = 1;
            continue;
        };
        if o.has(b'f') {
            let _ = sys::unlinkat(AT_FDCWD, &target, false);
        }
        let flags = O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC;
        let fd = match sys::openat(AT_FDCWD, &target, flags, 0o644) {
            Ok(fd) => fd,
            Err(e) => {
                status = fail(a[0], &target, e);
                continue;
            }
        };
        let result = gzip_stream(&mut input, fd, decompress);
        let _ = sys::close(fd);
        if let Ok(st) = lstat(path) {
            let _ = sys::fchmodat(AT_FDCWD, &target, st.mode & 0o7777);
            let _ = sys::set_mtime(&target, st.mtime_sec as i64, st.mtime_nsec as i64);
        }
        match result {
            // The original goes only once the new file is complete.
            Ok(()) if !o.has(b'k') => {
                if let Err(e) = sys::unlinkat(AT_FDCWD, path, false) {
                    status = fail(a[0], path, e);
                }
            }
            Ok(()) => {}
            Err(m) => {
                let _ = sys::unlinkat(AT_FDCWD, &target, false);
                warn(a[0], &format!("{path}: {m}"));
                status = 1;
            }
        }
    }
    status
}

/// A ustar header; `None` when the name or size does not fit.
pub fn tar_header(
    name: &str,
    mode: u32,
    size: u64,
    mtime: u64,
    kind: u8,
    link: &str,
) -> Option<[u8; 512]> {
    let mut h = [0u8; 512];
    let (prefix, short) = if name.len() <= 100 {
        ("", name)
    } else {
        name.match_indices('/')
            .map(|(i, _)| (&name[..i], &name[i + 1..]))
            .find(|(p, s)| p.len() <= 155 && s.len() <= 100 && !s.is_empty())?
    };
    if size >= 1 << 33 || link.len() > 100 {
        return None;
    }
    let mut field = |at: usize, value: &[u8]| h[at..at + value.len()].copy_from_slice(value);
    field(0, short.as_bytes());
    field(100, format!("{:07o}", mode & 0o7777).as_bytes());
    field(108, b"0000000");
    field(116, b"0000000");
    field(124, format!("{size:011o}").as_bytes());
    field(136, format!("{:011o}", mtime.min((1 << 33) - 1)).as_bytes());
    field(148, b"        ");
    field(156, &[kind]);
    field(157, link.as_bytes());
    field(257, b"ustar\x0000");
    field(345, prefix.as_bytes());
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    Some(h)
}

/// Adds the owner's numbers and names to a header.
fn owners(h: &mut [u8; 512], uid: u32, gid: u32) {
    h[108..115].copy_from_slice(format!("{:07o}", uid & 0o777_7777).as_bytes());
    h[116..123].copy_from_slice(format!("{:07o}", gid & 0o777_7777).as_bytes());
    for (at, file, id) in [(265, "/etc/passwd", uid), (297, "/etc/group", gid)] {
        let name = super::system::name_of(file, id);
        let name = &name.as_bytes()[..name.len().min(31)];
        h[at..at + name.len()].copy_from_slice(name);
    }
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
}

/// Where the end blocks of an archive start, to add members there.
fn archive_end(fd: usize) -> Result<usize, &'static str> {
    let mut at = 0usize;
    loop {
        sys::lseek(fd, at as isize, 0).map_err(sys::strerror)?;
        let mut h = [0u8; 512];
        let n = sys::read(fd, &mut h).map_err(sys::strerror)?;
        if n < 512 || h.iter().all(|&b| b == 0) {
            return Ok(at);
        }
        if h.starts_with(&[0x1f, 0x8b]) {
            return Err("no se puede añadir a un archivo comprimido");
        }
        let digits = text(h[124..136].split(|&b| b == 0).next().unwrap_or(&[]));
        let size = usize::from_str_radix(digits.trim(), 8).map_err(|_| "cabecera no válida")?;
        at += 512 + size.next_multiple_of(512);
    }
}

/// A member name that stays inside the destination: relative and without `..`.
pub fn safe_name(name: &str) -> Option<String> {
    if name.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = name
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    (!parts.contains(&"..")).then(|| parts.join("/"))
}

#[derive(Default)]
struct Untar {
    extract: bool,
    /// `-O`: contents go to standard output.
    print: bool,
    verbose: bool,
    strip: usize,
    keep_old: bool,
    exclude: Vec<String>,
    /// Dates to set: of the open file, and of folders once they are full.
    date: Option<(String, i64)>,
    folders: Vec<(String, i64)>,
    root: String,
    only: Vec<String>,
    header: Vec<u8>,
    remaining: u64,
    padding: u64,
    fd: Option<usize>,
    long: Option<(u8, Vec<u8>)>,
    long_name: Option<String>,
    long_link: Option<String>,
    ended: bool,
    status: i32,
}

impl Untar {
    /// No directory on the way to `name` may be a symbolic link.
    fn target(&self, name: &str) -> Result<String, &'static str> {
        let mut path = self.root.clone();
        let mut parts = name.split('/').peekable();
        while let Some(part) = parts.next() {
            path = path_join(&path, part);
            if parts.peek().is_some() && lstat(&path).is_ok_and(|s| s.mode & S_IFMT == S_IFLNK) {
                return Err("la ruta pasa por un enlace simbólico");
            }
        }
        Ok(path)
    }
    fn create(&mut self, name: &str, mode: u32, kind: u8, link: &str) -> Result<(), &'static str> {
        let path = self.target(name)?;
        let parent = dir_name(&path);
        make_dirs(parent).map_err(sys::strerror)?;
        match kind {
            b'5' => match sys::mkdirat(AT_FDCWD, &path, mode | 0o700) {
                Err(sys::EEXIST) if lstat(&path).is_ok_and(|s| s.mode & S_IFMT == S_IFDIR) => {
                    Ok(())
                }
                other => other.map_err(sys::strerror),
            },
            b'2' => {
                let _ = sys::unlinkat(AT_FDCWD, &path, false);
                sys::symlinkat(link, AT_FDCWD, &path).map_err(sys::strerror)
            }
            b'1' => {
                let from = safe_name(link).ok_or("enlace fuera del destino, rechazado")?;
                let from = self.target(&from)?;
                let _ = sys::unlinkat(AT_FDCWD, &path, false);
                sys::linkat(AT_FDCWD, &from, AT_FDCWD, &path).map_err(sys::strerror)
            }
            b'0' | 0 | b'7' => {
                if self.keep_old && lstat(&path).is_ok() {
                    return Err("ya existe");
                }
                // Replace, never write through what is already there.
                let _ = sys::unlinkat(AT_FDCWD, &path, false);
                let flags = O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC;
                let fd = sys::openat(AT_FDCWD, &path, flags, mode).map_err(sys::strerror)?;
                self.fd = Some(fd);
                Ok(())
            }
            _ => Err("tipo de entrada no admitido"),
        }
    }
    fn entry(&mut self) -> Result<(), &'static str> {
        let h = core::mem::take(&mut self.header);
        if h.iter().all(|&b| b == 0) {
            self.ended = true;
            return Ok(());
        }
        let cstr = |range: core::ops::Range<usize>| {
            text(h[range].split(|&b| b == 0).next().unwrap_or(&[]))
        };
        let octal = |range: core::ops::Range<usize>| {
            u64::from_str_radix(cstr(range).trim(), 8).map_err(|_| "cabecera no válida")
        };
        let sum: u32 = (0..512)
            .map(|i| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u32::from(h[i])
                }
            })
            .sum();
        if u64::from(sum) != octal(148..156)? {
            return Err("suma de cabecera incorrecta");
        }
        // Sizes above 8 GiB are binary, marked by the first bit.
        let size = if h[124] & 0x80 != 0 {
            h[125..136].iter().fold(0u64, |n, &b| n << 8 | u64::from(b))
        } else {
            octal(124..136)?
        };
        let kind = h[156];
        self.remaining = size;
        self.padding = (512 - size % 512) % 512;
        // GNU long name (`L`) and long link (`K`) records.
        if matches!(kind, b'L' | b'K') {
            if size > 65536 {
                return Err("nombre demasiado largo");
            }
            self.long = Some((kind, Vec::new()));
            return Ok(());
        }
        if matches!(kind, b'x' | b'g') {
            return Ok(());
        }
        let name = self.long_name.take().unwrap_or_else(|| {
            let prefix = if &h[257..263] == b"ustar\0" {
                cstr(345..500)
            } else {
                String::new()
            };
            let name = cstr(0..100);
            if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            }
        });
        let link = self.long_link.take().unwrap_or_else(|| cstr(157..257));
        let mode = octal(100..108)? as u32;
        let mtime = octal(136..148)? as i64;
        let wanted = self.only.is_empty()
            || self.only.iter().any(|o| {
                name.strip_prefix(o.trim_end_matches('/'))
                    .is_some_and(|r| r.is_empty() || r.starts_with('/'))
                    || glob(o.as_bytes(), name.as_bytes())
            });
        if !wanted || excluded(&self.exclude, &name) {
            return Ok(());
        }
        if !self.extract || self.verbose {
            let line = if !self.extract && self.verbose {
                let (letter, arrow) = match kind {
                    b'5' => ('d', String::new()),
                    b'2' => ('l', format!(" -> {link}")),
                    b'1' => ('h', format!(" link to {link}")),
                    _ => ('-', String::new()),
                };
                let owner = |range: core::ops::Range<usize>, number: core::ops::Range<usize>| {
                    let name = cstr(range);
                    if name.is_empty() {
                        octal(number).unwrap_or(0).to_string()
                    } else {
                        name
                    }
                };
                let who = format!(
                    "{}/{}",
                    owner(265..297, 108..116),
                    owner(297..329, 116..124)
                );
                let width = 19usize.saturating_sub(who.len() + 1).max(1);
                format!(
                    "{letter}{} {who} {size:>width$} {} {name}{arrow}\n",
                    &mode_string(S_IFREG | mode)[1..],
                    format_date(mtime, "%Y-%m-%d %H:%M"),
                )
            } else {
                format!("{name}\n")
            };
            // With `-O` standard output is for the contents.
            let fd = if self.print { 2 } else { 1 };
            sys::write_all(fd, line.as_bytes()).map_err(sys::strerror)?;
        }
        if !self.extract {
            return Ok(());
        }
        if self.print {
            self.fd = matches!(kind, b'0' | 0 | b'7').then_some(1);
            return Ok(());
        }
        let name = match self.strip {
            0 => name,
            n => {
                let mut parts = name.trim_start_matches("./").splitn(n + 1, '/');
                match parts.nth(n) {
                    Some(rest) if !rest.is_empty() => String::from(rest),
                    _ => return Ok(()),
                }
            }
        };
        if let Some(path) = safe_name(&name).and_then(|n| self.target(&n).ok()) {
            match kind {
                b'0' | 0 | b'7' => self.date = Some((path, mtime)),
                b'5' => self.folders.push((path, mtime)),
                _ => {}
            }
        }
        let result = match safe_name(&name) {
            Some(safe) if safe.is_empty() => Ok(()),
            Some(safe) => self.create(&safe, mode & 0o777, kind, &link),
            None => Err("ruta absoluta o con '..', rechazada"),
        };
        if let Err(m) = result {
            warn("tar", &format!("{name}: {m}"));
            self.status = 1;
        }
        Ok(())
    }
    fn close(&mut self) {
        if let Some(fd) = self.fd.take()
            && fd > 2
        {
            let _ = sys::close(fd);
            if let Some((path, mtime)) = self.date.take() {
                let _ = sys::set_mtime(&path, mtime, 0);
            }
        }
    }
    fn feed(&mut self, mut data: &[u8]) -> Result<(), &'static str> {
        while !data.is_empty() && !self.ended {
            if self.remaining > 0 {
                let n = (data.len() as u64).min(self.remaining) as usize;
                if let Some((_, buf)) = &mut self.long {
                    buf.extend_from_slice(&data[..n]);
                } else if let Some(fd) = self.fd {
                    sys::write_all(fd, &data[..n]).map_err(sys::strerror)?;
                }
                data = &data[n..];
                self.remaining -= n as u64;
            } else if self.padding > 0 {
                let n = (data.len() as u64).min(self.padding) as usize;
                data = &data[n..];
                self.padding -= n as u64;
            } else {
                let n = data.len().min(512 - self.header.len());
                self.header.extend_from_slice(&data[..n]);
                data = &data[n..];
                if self.header.len() == 512 {
                    self.entry()?;
                }
            }
            if self.remaining == 0 {
                self.close();
                if let Some((kind, buf)) = self.long.take() {
                    let value = text(buf.split(|&b| b == 0).next().unwrap_or(&[]));
                    if kind == b'L' {
                        self.long_name = Some(value);
                    } else {
                        self.long_link = Some(value);
                    }
                }
            }
        }
        Ok(())
    }
}

/// `--exclude`: a pattern for the whole name or for its end.
fn excluded(patterns: &[String], name: &str) -> bool {
    let name = name.trim_end_matches('/');
    patterns.iter().any(|p| {
        let p = p.trim_end_matches('/').as_bytes();
        glob(p, name.as_bytes())
            || name
                .match_indices('/')
                .any(|(i, _)| glob(p, name[i + 1..].as_bytes()) || glob(p, name[..i].as_bytes()))
    })
}

struct Pack<'a> {
    exclude: Vec<String>,
    /// Where `-v` writes the names.
    report: usize,
    verbose: bool,
    root: &'a str,
    skip: Option<u64>,
    status: i32,
}

impl Pack<'_> {
    fn add(&mut self, name: &str, sink: &mut Sink<'_>) -> Result<(), &'static str> {
        if excluded(&self.exclude, name) {
            return Ok(());
        }
        let path = if name.starts_with('/') || self.root.is_empty() {
            String::from(name)
        } else {
            path_join(self.root, name)
        };
        let report = |status: &mut i32, m: &str| {
            warn("tar", &format!("{path}: {m}"));
            *status = 1;
        };
        let st = match lstat(&path) {
            Ok(st) => st,
            Err(e) => {
                report(&mut self.status, sys::strerror(e));
                return Ok(());
            }
        };
        // Stored names are relative.
        let stored = name.trim_start_matches('/');
        let (kind_byte, size, link) = match kind(&st) {
            S_IFDIR => (b'5', 0, String::new()),
            S_IFLNK => (b'2', 0, read_link(&path).map_err(sys::strerror)?),
            S_IFREG if Some(st.ino) == self.skip => return Ok(()),
            S_IFREG => (b'0', st.size, String::new()),
            _ => {
                report(&mut self.status, "tipo no admitido");
                return Ok(());
            }
        };
        let slash = if kind_byte == b'5' { "/" } else { "" };
        let stored = format!("{}{slash}", stored.trim_end_matches('/'));
        // Names that do not fit go before, as GNU does.
        let mut short = stored.as_str();
        if stored.len() > 100 && tar_header(&stored, 0, 0, 0, b'0', "").is_none() {
            let long = tar_header("././@LongLink", 0o644, stored.len() as u64 + 1, 0, b'L', "");
            sink(&long.ok_or("nombre demasiado largo")?)?;
            let mut block = Vec::from(stored.as_bytes());
            block.resize((block.len() + 1).next_multiple_of(512), 0);
            sink(&block)?;
            short = "largo";
        }
        let Some(mut header) = tar_header(short, st.mode, size, st.mtime_sec, kind_byte, &link)
        else {
            report(&mut self.status, "nombre o tamaño demasiado grande");
            return Ok(());
        };
        owners(&mut header, st.uid, st.gid);
        let fd = if kind_byte == b'0' {
            match sys::openat(AT_FDCWD, &path, O_RDONLY | O_CLOEXEC, 0) {
                Ok(fd) => Some(fd),
                Err(e) => {
                    report(&mut self.status, sys::strerror(e));
                    return Ok(());
                }
            }
        } else {
            None
        };
        if self.verbose {
            let _ = sys::write_all(self.report, format!("{stored}\n").as_bytes());
        }
        sink(&header)?;
        if let Some(fd) = fd {
            // Exactly `size` bytes, even if the file changes meanwhile.
            let mut left = size;
            let mut buf = [0u8; 4096];
            while left > 0 {
                let want = left.min(4096) as usize;
                let n = sys::read(fd, &mut buf[..want]).map_err(sys::strerror)?;
                if n == 0 {
                    report(&mut self.status, "se acortó al leerlo");
                    buf.fill(0);
                    sink(&buf[..want])?;
                    left -= want as u64;
                } else {
                    sink(&buf[..n])?;
                    left -= n as u64;
                }
            }
            let _ = sys::close(fd);
            sink(&[0u8; 512][..((512 - size % 512) % 512) as usize])?;
        }
        if kind_byte == b'5' {
            match super::files::list(&path) {
                Ok(names) => {
                    for child in names {
                        self.add(&path_join(name, &child), sink)?;
                    }
                }
                Err(e) => report(&mut self.status, sys::strerror(e)),
            }
        }
        Ok(())
    }
}

pub fn tar(a: &[&str]) -> i32 {
    // Accept the historic `tar czf x.tar.gz dir` form.
    let mut argv = a.to_vec();
    let bundled;
    if let Some(first) = a.get(1).filter(|f| !f.starts_with('-')) {
        bundled = format!("-{first}");
        argv[1] = &bundled;
    }
    let long = [
        ("create", 'c'),
        ("list", 't'),
        ("extract", 'x'),
        ("get", 'x'),
        ("append", 'r'),
        ("verbose", 'v'),
        ("gzip", 'z'),
        ("file", 'f'),
        ("directory", 'C'),
        ("to-stdout", 'O'),
        ("exclude", 'E'),
        ("strip-components", 'S'),
        ("files-from", 'T'),
        ("exclude-from", 'X'),
        ("auto-compress", 'a'),
        ("keep-old-files", 'k'),
        ("preserve-permissions", 'p'),
        ("no-same-owner", 'o'),
        ("same-owner", 'o'),
        ("numeric-owner", 'n'),
        ("owner", 'u'),
        ("group", 'g'),
        ("sort", 'q'),
        ("mtime", 'M'),
        ("totals", 'l'),
        ("wildcards", 'W'),
        ("no-recursion", 'R'),
    ];
    // Extraction finds out by itself whether the archive is compressed.
    let o = opts_long!(&argv, "ctxrvzf:C:OE:S:T:X:akponu:g:q:M:lWR", &long);
    let append = o.has(b'r');
    let (create_mode, list, extract) = (o.has(b'c') || append, o.has(b't'), o.has(b'x'));
    let mut exclude: Vec<String> = o.all(b'E').map(String::from).collect();
    let mut names: Vec<String> = o.args.iter().copied().map(String::from).collect();
    for (flag, into) in [(b'X', &mut exclude), (b'T', &mut names)] {
        for path in o.all(flag) {
            match read_all(path) {
                Ok(data) => {
                    let data = text(&data);
                    into.extend(data.lines().filter(|l| !l.is_empty()).map(String::from));
                }
                Err(e) => return fail(a[0], path, e).max(2),
            }
        }
    }
    let strip = match o.get(b'S').map(|n| number(a[0], n)) {
        Some(Ok(n)) => n as usize,
        Some(Err(code)) => return code,
        None => 0,
    };
    if usize::from(create_mode) + usize::from(list) + usize::from(extract) != 1 {
        warn(
            a[0],
            "uso: tar -c|-r|-t|-x [-vz] [-f archivo] [-C carpeta] [ruta...]",
        );
        return 2;
    }
    let file = o.get(b'f').unwrap_or("-");
    let root = o.get(b'C').unwrap_or("");
    let result = if create_mode {
        if names.is_empty() {
            warn(a[0], "no hay nada que empaquetar");
            return 2;
        }
        if file == "-" && sys::is_tty(1) {
            warn(a[0], "no escribo un archivo tar en la terminal");
            return 2;
        }
        let fd = match file {
            "-" => 1,
            path => {
                let opened = if append {
                    sys::openat(AT_FDCWD, path, sys::O_RDWR | O_CREAT | O_CLOEXEC, 0o644)
                } else {
                    super::create(path, 0o644)
                };
                match opened {
                    Ok(fd) => fd,
                    Err(e) => return fail(a[0], path, e).max(2),
                }
            }
        };
        if append {
            let end = archive_end(fd)
                .and_then(|at| sys::lseek(fd, at as isize, 0).map_err(sys::strerror));
            if let Err(m) = end {
                warn(a[0], &format!("{file}: {m}"));
                return 2;
            }
        }
        let compress =
            o.has(b'z') || (o.has(b'a') && (file.ends_with(".gz") || file.ends_with(".tgz")));
        let mut pack = Pack {
            exclude,
            report: if fd == 1 { 2 } else { 1 },
            verbose: o.has(b'v'),
            root,
            skip: sys::fstat(fd).ok().map(|s| s.ino),
            status: 0,
        };
        let mut sink = to_fd(fd);
        let all = |pack: &mut Pack, sink: &mut Sink<'_>| {
            for name in &names {
                pack.add(name, sink)?;
            }
            // Two empty blocks end the archive.
            sink(&[0u8; 1024])
        };
        let result = if compress {
            let mut gzip = Gzip::new(&mut sink);
            all(&mut pack, &mut |data| gzip.write(data)).and_then(|()| gzip.finish())
        } else {
            all(&mut pack, &mut sink)
        };
        if fd > 2 {
            let _ = sys::close(fd);
        }
        result.map(|()| pack.status)
    } else {
        let mut input = match Input::open(file) {
            Ok(i) => i,
            Err(e) => return fail(a[0], file, e).max(2),
        };
        let mut untar = Untar {
            extract,
            verbose: o.has(b'v'),
            root: String::from(if root.is_empty() { "." } else { root }),
            only: names,
            print: o.has(b'O'),
            strip,
            keep_old: o.has(b'k'),
            exclude,
            ..Untar::default()
        };
        let result = if input.peek().starts_with(&[0x1f, 0x8b]) {
            gunzip_to(&mut input, &mut |data| untar.feed(data))
        } else {
            let mut result = Ok(());
            while result.is_ok()
                && let Some(chunk) = input.chunk()
            {
                result = untar.feed(chunk);
            }
            result
        };
        untar.close();
        // Filling a folder changed its date.
        for (path, mtime) in untar.folders.iter().rev() {
            let _ = sys::set_mtime(path, *mtime, 0);
        }
        result.and_then(|()| {
            if input.error != 0 {
                Err(sys::strerror(input.error))
            } else if untar.remaining > 0 || !untar.header.is_empty() {
                Err("archivo truncado")
            } else {
                Ok(untar.status)
            }
        })
    };
    result.unwrap_or_else(|m| {
        warn(a[0], m);
        2
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors_names_and_hunks() {
        for (sha, want) in [
            (false, "900150983cd24fb0d6963f7d28e17f72"),
            (
                true,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
        ] {
            let mut hash = Hasher::new(sha);
            hash.update(b"abc");
            assert_eq!(hash.finish(), want);
        }
        assert_eq!(crc32(0, b"123456789"), 0xcbf4_3926);
        assert_eq!(safe_name("./a//b").as_deref(), Some("a/b"));
        assert_eq!(safe_name("/etc/passwd"), None);
        assert_eq!(safe_name("a/../../b"), None);
        let lines = |s: &str| {
            s.split_whitespace()
                .map(|w| w.into())
                .collect::<Vec<Vec<u8>>>()
        };
        assert_eq!(
            hunks(&lines("a b c"), &lines("a x c d")),
            Some(vec![(1, 2, 1, 2), (3, 3, 3, 4)])
        );
    }
}
