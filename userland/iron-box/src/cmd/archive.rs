//! Checksums, comparison, gzip and tar.

use super::files::{base_name, dir_name, join as path_join, kind, lstat, make_dirs, read_link};
use super::text::opts;
use super::*;
use alloc::format;
use alloc::string::String;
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

pub fn diff(a: &[&str]) -> i32 {
    let o = opts!(a, "uq");
    let [left, right] = o.args.as_slice() else {
        warn(a[0], "uso: diff [-u] [-q] archivo1 archivo2");
        return 2;
    };
    let lines = |path: &str| -> Result<Vec<Vec<u8>>, i32> {
        let data = read_all(path).map_err(|e| {
            fail(a[0], path, e);
            2
        })?;
        Ok(data
            .split_inclusive(|&c| c == b'\n')
            .map(<[u8]>::to_vec)
            .collect())
    };
    let (x, y) = match (lines(left), lines(right)) {
        (Ok(x), Ok(y)) => (x, y),
        _ => return 2,
    };
    let Some(changes) = hunks(&x, &y) else {
        warn(a[0], "diferencia demasiado grande");
        return 2;
    };
    let mut out = Out::new();
    let put = |out: &mut Out, mark: &str, line: &[u8]| {
        out.put(mark.as_bytes());
        out.put(line);
        if !line.ends_with(b"\n") {
            out.put(b"\n\\ No newline at end of file\n");
        }
    };
    if o.has(b'q') && !changes.is_empty() {
        out.line(format!("Files {left} and {right} differ").as_bytes());
    } else if o.has(b'u') && !changes.is_empty() {
        out.line(format!("--- {left}\n+++ {right}").as_bytes());
        let mut at = 0;
        while at < changes.len() {
            // Hunks closer than twice the context are printed together.
            let mut end = at + 1;
            while end < changes.len() && changes[end].0 - changes[end - 1].1 <= 6 {
                end += 1;
            }
            let (first, last) = (changes[at], changes[end - 1]);
            let before = first.0.min(3);
            let after = (x.len() - last.1).min(3);
            let range = |start: usize, stop: usize| {
                let count = stop - start;
                format!("{},{count}", if count == 0 { start } else { start + 1 })
            };
            let header = format!(
                "@@ -{} +{} @@",
                range(first.0 - before, last.1 + after),
                range(first.2 - before, last.3 + after)
            );
            out.line(header.as_bytes());
            let mut i = first.0 - before;
            for &(s, e, t, u) in &changes[at..end] {
                x[i..s].iter().for_each(|l| put(&mut out, " ", l));
                x[s..e].iter().for_each(|l| put(&mut out, "-", l));
                y[t..u].iter().for_each(|l| put(&mut out, "+", l));
                i = e;
            }
            x[i..last.1 + after]
                .iter()
                .for_each(|l| put(&mut out, " ", l));
            at = end;
        }
    } else {
        let range = |s: usize, e: usize| {
            if e > s + 1 {
                format!("{},{e}", s + 1)
            } else if e == s {
                format!("{s}")
            } else {
                format!("{e}")
            }
        };
        for &(s, e, t, u) in &changes {
            let kind = if s == e {
                'a'
            } else if t == u {
                'd'
            } else {
                'c'
            };
            out.line(format!("{}{kind}{}", range(s, e), range(t, u)).as_bytes());
            x[s..e].iter().for_each(|l| put(&mut out, "< ", l));
            if kind == 'c' {
                out.line(b"---");
            }
            y[t..u].iter().for_each(|l| put(&mut out, "> ", l));
        }
    }
    out.finish(a[0], i32::from(!changes.is_empty()))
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
    let o = opts!(a, "dckf");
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
        if to_stdout || path == "-" {
            if let Err(m) = gzip_stream(&mut input, 1, decompress) {
                warn(a[0], &format!("{path}: {m}"));
                status = 1;
            }
            continue;
        }
        let target = if !decompress {
            format!("{path}.gz")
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
    verbose: bool,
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
            b'0' | 0 | b'7' => {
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
        let size = octal(124..136)?;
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
        let wanted = self.only.is_empty()
            || self.only.iter().any(|o| {
                name.strip_prefix(o.trim_end_matches('/'))
                    .is_some_and(|r| r.is_empty() || r.starts_with('/'))
            });
        if !wanted {
            return Ok(());
        }
        if !self.extract || self.verbose {
            let line = format!("{name}\n");
            sys::write_all(1, line.as_bytes()).map_err(sys::strerror)?;
        }
        if !self.extract {
            return Ok(());
        }
        let result = match safe_name(&name) {
            Some(safe) if safe.is_empty() => Ok(()),
            Some(safe) => self.create(&safe, octal(100..108)? as u32 & 0o777, kind, &link),
            None => Err("ruta absoluta o con '..', rechazada"),
        };
        if let Err(m) = result {
            warn("tar", &format!("{name}: {m}"));
            self.status = 1;
        }
        Ok(())
    }
    fn close(&mut self) {
        if let Some(fd) = self.fd.take() {
            let _ = sys::close(fd);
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

struct Pack<'a> {
    verbose: bool,
    root: &'a str,
    skip: Option<u64>,
    status: i32,
}

impl Pack<'_> {
    fn add(&mut self, name: &str, sink: &mut Sink<'_>) -> Result<(), &'static str> {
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
        let Some(header) = tar_header(&stored, st.mode, size, st.mtime_sec, kind_byte, &link)
        else {
            report(&mut self.status, "nombre o tamaño demasiado grande");
            return Ok(());
        };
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
            warn("tar", &stored);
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
    let o = opts!(&argv, "ctxvzf:C:");
    let (create_mode, list, extract) = (o.has(b'c'), o.has(b't'), o.has(b'x'));
    if usize::from(create_mode) + usize::from(list) + usize::from(extract) != 1 {
        warn(
            a[0],
            "uso: tar -c|-t|-x [-vz] [-f archivo] [-C carpeta] [ruta...]",
        );
        return 2;
    }
    let file = o.get(b'f').unwrap_or("-");
    let root = o.get(b'C').unwrap_or("");
    let result = if create_mode {
        if o.args.is_empty() {
            warn(a[0], "no hay nada que empaquetar");
            return 2;
        }
        if file == "-" && sys::is_tty(1) {
            warn(a[0], "no escribo un archivo tar en la terminal");
            return 2;
        }
        let fd = match file {
            "-" => 1,
            path => match super::create(path, 0o644) {
                Ok(fd) => fd,
                Err(e) => return fail(a[0], path, e),
            },
        };
        let mut pack = Pack {
            verbose: o.has(b'v'),
            root,
            skip: sys::fstat(fd).ok().map(|s| s.ino),
            status: 0,
        };
        let mut sink = to_fd(fd);
        let all = |pack: &mut Pack, sink: &mut Sink<'_>| {
            for name in &o.args {
                pack.add(name, sink)?;
            }
            // Two empty blocks end the archive.
            sink(&[0u8; 1024])
        };
        let result = if o.has(b'z') {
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
            Err(e) => return fail(a[0], file, e),
        };
        let mut untar = Untar {
            extract,
            verbose: o.has(b'v'),
            root: String::from(if root.is_empty() { "." } else { root }),
            only: o.args.iter().map(|&s| String::from(s)).collect(),
            ..Untar::default()
        };
        let result = if o.has(b'z') {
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
