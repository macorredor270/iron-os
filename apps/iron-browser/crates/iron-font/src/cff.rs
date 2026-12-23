//! CFF (version 1) outlines: the dictionaries and the Type 2 charstrings,
//! with subroutines and CID fonts. Hints are skipped.

use crate::raster::Pen;
use crate::webfont::{u8_at, u16_at, u32_at};
use alloc::vec::Vec;
use core::ops::Range;

const MAX_STACK: usize = 513;
const MAX_CALLS: u8 = 10;
/// Operators one glyph may run; subroutines can otherwise repeat forever.
const MAX_STEPS: u32 = 200_000;

type Matrix = [f32; 4];

/// An INDEX: `count` objects with `count + 1` offsets before them.
#[derive(Clone, Copy, Default)]
struct Index {
    offsets: usize,
    width: usize,
    count: usize,
}

impl Index {
    /// Returns the index and where the bytes after it start.
    fn parse(d: &[u8], at: usize) -> Option<(Self, usize)> {
        let count = usize::from(u16_at(d, at)?);
        if count == 0 {
            return Some((Self::default(), at + 2));
        }
        let width = usize::from(u8_at(d, at + 2)?);
        if !(1..=4).contains(&width) {
            return None;
        }
        let index = Self {
            offsets: at + 3,
            width,
            count,
        };
        let end = index.position(d, count)?;
        Some((index, end))
    }

    /// Absolute position of object `i` (offsets count from 1).
    fn position(&self, d: &[u8], i: usize) -> Option<usize> {
        let mut v = 0usize;
        for k in 0..self.width {
            v = v << 8 | usize::from(u8_at(d, self.offsets + i * self.width + k)?);
        }
        let data = self.offsets + (self.count + 1) * self.width;
        (v >= 1 && v <= d.len()).then(|| data + v - 1)
    }

    fn get<'a>(&self, d: &'a [u8], i: usize) -> Option<&'a [u8]> {
        if i >= self.count {
            return None;
        }
        d.get(self.position(d, i)?..self.position(d, i + 1)?)
    }
}

/// Walks a DICT, giving each operator (two-byte ones as `1200 + second`) its
/// operands.
fn dict(d: &[u8], mut op: impl FnMut(u16, &[f32])) -> Option<()> {
    let mut args = Vec::new();
    let mut at = 0;
    while at < d.len() {
        let b = d[at];
        at += 1;
        let v = match b {
            0..=21 => {
                let code = if b == 12 {
                    at += 1;
                    1200 + u16::from(u8_at(d, at - 1)?)
                } else {
                    u16::from(b)
                };
                op(code, &args);
                args.clear();
                continue;
            }
            28 => {
                at += 2;
                f32::from(u16_at(d, at - 2)? as i16)
            }
            29 => {
                at += 4;
                u32_at(d, at - 4)? as i32 as f32
            }
            30 => real(d, &mut at)?,
            32..=246 => f32::from(b) - 139.0,
            247..=254 => {
                at += 1;
                pair(b, u8_at(d, at - 1)?)
            }
            _ => return None,
        };
        if args.len() >= 48 {
            return None;
        }
        args.push(v);
    }
    Some(())
}

/// The two-byte integers shared by DICTs and charstrings.
fn pair(b0: u8, b1: u8) -> f32 {
    if b0 < 251 {
        f32::from(b0 - 247) * 256.0 + f32::from(b1) + 108.0
    } else {
        -f32::from(b0 - 251) * 256.0 - f32::from(b1) - 108.0
    }
}

/// A packed decimal number.
fn real(d: &[u8], at: &mut usize) -> Option<f32> {
    let mut text = alloc::string::String::new();
    loop {
        let byte = u8_at(d, *at)?;
        *at += 1;
        for nibble in [byte >> 4, byte & 15] {
            match nibble {
                0..=9 => text.push(char::from(b'0' + nibble)),
                10 => text.push('.'),
                11 => text.push('E'),
                12 => text.push_str("E-"),
                14 => text.push('-'),
                15 => return text.parse().ok(),
                _ => return None,
            }
        }
        if text.len() > 64 {
            return None;
        }
    }
}

/// What a font DICT and its Private DICT contribute to drawing.
#[derive(Default)]
struct Sub {
    subrs: Index,
    matrix: Option<Matrix>,
}

pub(crate) struct Cff {
    table: Range<usize>,
    charstrings: Index,
    globals: Index,
    fonts: Vec<Sub>,
    /// Offset of FDSelect in CID fonts.
    select: Option<usize>,
    /// Charstring units to font units.
    scale: Vec<Matrix>,
}

fn private(d: &[u8], size: f32, offset: f32) -> Index {
    let start = offset as usize;
    let mut local = 0;
    if let Some(body) = d.get(start..start.saturating_add(size as usize)) {
        let _ = dict(body, |op, args| {
            if op == 19 {
                local = args.first().map_or(0, |&v| v as usize);
            }
        });
    }
    if local == 0 {
        return Index::default();
    }
    Index::parse(d, start.saturating_add(local).min(d.len())).map_or_else(Index::default, |i| i.0)
}

/// A font DICT: its matrix, its subroutines, and the offsets only the top one
/// carries (CharStrings, FDArray, FDSelect).
fn font_dict(d: &[u8], body: &[u8]) -> Option<(Sub, [usize; 3])> {
    let mut sub = Sub::default();
    let mut offsets = [0; 3];
    let mut private_at = None;
    let mut kind = 2.0;
    dict(body, |op, args| {
        let first = args.first().copied().unwrap_or(0.0);
        match op {
            17 => offsets[0] = first as usize,
            18 if args.len() >= 2 => private_at = Some((args[0], args[1])),
            1206 => kind = first,
            1207 if args.len() >= 4 => sub.matrix = Some([args[0], args[1], args[2], args[3]]),
            1236 => offsets[1] = first as usize,
            1237 => offsets[2] = first as usize,
            _ => {}
        }
    })?;
    if kind != 2.0 {
        return None;
    }
    if let Some((size, offset)) = private_at {
        sub.subrs = private(d, size, offset);
    }
    Some((sub, offsets))
}

impl Cff {
    pub fn parse(bytes: &[u8], table: Range<usize>, units: u16) -> Option<Self> {
        let d = bytes.get(table.clone())?;
        if u8_at(d, 0)? != 1 {
            return None;
        }
        let (_names, at) = Index::parse(d, usize::from(u8_at(d, 2)?))?;
        let (tops, at) = Index::parse(d, at)?;
        let (_, at) = Index::parse(d, at)?;
        let (globals, _) = Index::parse(d, at)?;
        let (top, [charstrings, array, select]) = font_dict(d, tops.get(d, 0)?)?;
        let (charstrings, _) = Index::parse(d, charstrings)?;
        let top_matrix = top.matrix;
        let (fonts, select) = if array == 0 {
            (alloc::vec![top], None)
        } else {
            let (index, _) = Index::parse(d, array)?;
            let fonts = (0..index.count.min(256))
                .map(|i| Some(font_dict(d, index.get(d, i)?)?.0))
                .collect::<Option<Vec<_>>>()?;
            (fonts, Some(select).filter(|&s| s != 0))
        };
        let em = f32::from(units);
        let scale = fonts
            .iter()
            .map(|f| {
                let own = if array == 0 { None } else { f.matrix };
                let m = match (top_matrix, own) {
                    (Some(a), Some(b)) => [
                        a[0] * b[0] + a[2] * b[1],
                        a[1] * b[0] + a[3] * b[1],
                        a[0] * b[2] + a[2] * b[3],
                        a[1] * b[2] + a[3] * b[3],
                    ],
                    (Some(m), None) | (None, Some(m)) => m,
                    (None, None) => [0.001, 0.0, 0.0, 0.001],
                };
                m.map(|v| v * em)
            })
            .collect();
        Some(Self {
            table,
            charstrings,
            globals,
            fonts,
            select,
            scale,
        })
    }

    /// Which font DICT a glyph of a CID font uses.
    fn font_of(&self, d: &[u8], gid: u16) -> Option<usize> {
        let Some(at) = self.select else {
            return Some(0);
        };
        match u8_at(d, at)? {
            0 => u8_at(d, at + 1 + usize::from(gid)).map(usize::from),
            3 => {
                let (mut lo, mut hi) = (0, usize::from(u16_at(d, at + 1)?));
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let range = at + 3 + mid * 3;
                    if gid < u16_at(d, range)? {
                        hi = mid;
                    } else if gid >= u16_at(d, range + 3)? {
                        lo = mid + 1;
                    } else {
                        return u8_at(d, range + 2).map(usize::from);
                    }
                }
                None
            }
            _ => None,
        }
    }

    pub fn draw(&self, bytes: &[u8], gid: u16, pen: &mut Pen) -> Option<()> {
        let d = bytes.get(self.table.clone())?;
        let font = self.font_of(d, gid)?;
        let mut run = Run {
            d,
            globals: self.globals,
            locals: self.fonts.get(font)?.subrs,
            matrix: *self.scale.get(font)?,
            pen,
            stack: Vec::new(),
            x: 0.0,
            y: 0.0,
            stems: 0,
            steps: MAX_STEPS,
            done: false,
        };
        run.call(self.charstrings.get(d, usize::from(gid))?, 0)
    }
}

/// The state of one charstring being executed.
struct Run<'a, 'p> {
    d: &'a [u8],
    globals: Index,
    locals: Index,
    matrix: Matrix,
    pen: &'p mut Pen,
    stack: Vec<f32>,
    x: f32,
    y: f32,
    stems: usize,
    steps: u32,
    done: bool,
}

impl Run<'_, '_> {
    fn map(&self, x: f32, y: f32) -> (f32, f32) {
        let m = self.matrix;
        (m[0] * x + m[2] * y, m[1] * x + m[3] * y)
    }

    fn move_by(&mut self, dx: f32, dy: f32) {
        (self.x, self.y) = (self.x + dx, self.y + dy);
        let p = self.map(self.x, self.y);
        self.pen.move_to(p.0, p.1);
    }

    fn line_by(&mut self, dx: f32, dy: f32) {
        (self.x, self.y) = (self.x + dx, self.y + dy);
        let p = self.map(self.x, self.y);
        self.pen.line_to(p.0, p.1);
    }

    fn curve_by(&mut self, v: [f32; 6]) {
        let (ax, ay) = (self.x + v[0], self.y + v[1]);
        let (bx, by) = (ax + v[2], ay + v[3]);
        (self.x, self.y) = (bx + v[4], by + v[5]);
        let (a, b, c) = (self.map(ax, ay), self.map(bx, by), self.map(self.x, self.y));
        self.pen.curve_to(a, b, c);
    }

    fn call(&mut self, code: &[u8], depth: u8) -> Option<()> {
        let mut at = 0;
        while at < code.len() && !self.done {
            let b = code[at];
            at += 1;
            let number = match b {
                28 => {
                    at += 2;
                    Some(f32::from(u16_at(code, at - 2)? as i16))
                }
                32..=246 => Some(f32::from(b) - 139.0),
                247..=254 => {
                    at += 1;
                    Some(pair(b, u8_at(code, at - 1)?))
                }
                255 => {
                    at += 4;
                    Some(u32_at(code, at - 4)? as i32 as f32 / 65536.0)
                }
                _ => None,
            };
            if let Some(v) = number {
                if self.stack.len() >= MAX_STACK {
                    return None;
                }
                self.stack.push(v);
                continue;
            }
            self.steps = self.steps.checked_sub(1)?;
            match b {
                // callsubr, callgsubr
                10 | 29 => {
                    let index = if b == 10 { self.locals } else { self.globals };
                    let bias = match index.count {
                        0..1240 => 107,
                        1240..33900 => 1131,
                        _ => 32768,
                    };
                    let i = self.stack.pop()? as i32 + bias;
                    if depth >= MAX_CALLS {
                        return None;
                    }
                    let body = index.get(self.d, usize::try_from(i).ok()?)?;
                    self.call(body, depth + 1)?;
                    continue;
                }
                11 => return Some(()),
                // Hints: only their count matters, to size the masks.
                1 | 3 | 18 | 23 => self.stems += self.stack.len() / 2,
                19 | 20 => {
                    self.stems += self.stack.len() / 2;
                    at += self.stems.div_ceil(8);
                }
                14 => self.done = true,
                12 => {
                    let second = u8_at(code, at)?;
                    at += 1;
                    self.flex(second);
                }
                _ => self.path(b),
            }
            self.stack.clear();
        }
        Some(())
    }

    /// The path operators. A leading width operand is left unread.
    fn path(&mut self, op: u8) {
        let s = core::mem::take(&mut self.stack);
        let n = s.len();
        let six = |i: usize| [s[i], s[i + 1], s[i + 2], s[i + 3], s[i + 4], s[i + 5]];
        match op {
            21 if n >= 2 => self.move_by(s[n - 2], s[n - 1]),
            22 if n >= 1 => self.move_by(s[n - 1], 0.0),
            4 if n >= 1 => self.move_by(0.0, s[n - 1]),
            5 => s
                .as_chunks::<2>()
                .0
                .iter()
                .for_each(|p| self.line_by(p[0], p[1])),
            6 | 7 => {
                for (i, &v) in s.iter().enumerate() {
                    if (i % 2 == 0) == (op == 6) {
                        self.line_by(v, 0.0);
                    } else {
                        self.line_by(0.0, v);
                    }
                }
            }
            8 => (0..n / 6).for_each(|i| self.curve_by(six(i * 6))),
            24 if n >= 8 => {
                let curves = (n - 2) / 6;
                (0..curves).for_each(|i| self.curve_by(six(i * 6)));
                self.line_by(s[curves * 6], s[curves * 6 + 1]);
            }
            25 if n >= 6 => {
                let lines = (n - 6) / 2;
                (0..lines).for_each(|i| self.line_by(s[i * 2], s[i * 2 + 1]));
                self.curve_by(six(lines * 2));
            }
            // vvcurveto, hhcurveto
            26 | 27 => {
                let mut i = n % 4;
                let mut off = if i == 1 { s[0] } else { 0.0 };
                while i + 4 <= n {
                    let [a, b, c, d] = [s[i], s[i + 1], s[i + 2], s[i + 3]];
                    self.curve_by(if op == 26 {
                        [off, a, b, c, 0.0, d]
                    } else {
                        [a, off, b, c, d, 0.0]
                    });
                    off = 0.0;
                    i += 4;
                }
            }
            // vhcurveto, hvcurveto: the start tangent alternates.
            30 | 31 => {
                let mut horizontal = op == 31;
                let mut i = 0;
                while i + 4 <= n {
                    let [a, b, c, d] = [s[i], s[i + 1], s[i + 2], s[i + 3]];
                    let e = if n - i == 5 { s[i + 4] } else { 0.0 };
                    self.curve_by(if horizontal {
                        [a, 0.0, b, c, e, d]
                    } else {
                        [0.0, a, b, c, d, e]
                    });
                    horizontal = !horizontal;
                    i += 4;
                }
            }
            _ => {}
        }
    }

    /// The flex operators, drawn as their two curves.
    fn flex(&mut self, op: u8) {
        let s = core::mem::take(&mut self.stack);
        let (first, second) = match (op, s.len()) {
            (35, 12..) => (
                [s[0], s[1], s[2], s[3], s[4], s[5]],
                [s[6], s[7], s[8], s[9], s[10], s[11]],
            ),
            (34, 7..) => (
                [s[0], 0.0, s[1], s[2], s[3], 0.0],
                [s[4], 0.0, s[5], -s[2], s[6], 0.0],
            ),
            (36, 9..) => (
                [s[0], s[1], s[2], s[3], s[4], 0.0],
                [s[5], 0.0, s[6], s[7], s[8], -(s[1] + s[3] + s[7])],
            ),
            (37, 11..) => {
                let dx = s[0] + s[2] + s[4] + s[6] + s[8];
                let dy = s[1] + s[3] + s[5] + s[7] + s[9];
                let (x, y) = if dx.abs() > dy.abs() {
                    (s[10], -dy)
                } else {
                    (-dx, s[10])
                };
                (
                    [s[0], s[1], s[2], s[3], s[4], s[5]],
                    [s[6], s[7], s[8], s[9], x, y],
                )
            }
            _ => return,
        };
        self.curve_by(first);
        self.curve_by(second);
    }
}
