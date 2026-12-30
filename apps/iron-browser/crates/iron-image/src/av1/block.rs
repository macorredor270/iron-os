//! Decoding of the blocks of a tile: modes, coefficients and samples.

mod copy;

use super::entropy::Symbols;
use super::header::{
    Frame, RESTORE_GUIDED, RESTORE_NONE, RESTORE_SWITCHABLE, RESTORE_WIENER, SEGMENT_SKIP, Sequence,
};
use super::predict::{self, CFL, CORNER, DC, EDGE, Edges, Intra, is_directional};
use super::tables::{self as t, AC_Q, DC_Q, QM_SQUARE, QM_TALL, SGR};
use super::transform::{self, IDENTITY, KINDS};
use super::{Decoder, Plane, Unit};
use crate::ImageError;
use alloc::boxed::Box;
use alloc::vec::Vec;

/// What later blocks and filters need to know of each 4x4 cell.
#[derive(Clone, Copy, Default)]
pub struct Mi {
    pub size: u8,
    pub tx: u8,
    pub skip: bool,
    /// Decoded already.
    pub done: bool,
    /// Copied from another part of the picture.
    pub copied: bool,
    pub segment: u8,
    pub mode: u8,
    pub uv_mode: u8,
    /// Colours of the palettes of luma and chroma.
    pub palette: [u8; 2],
}

/// Logarithms of the width and height of each block size, in cells.
const BLOCK_LOG2: [(u8, u8); 22] = [
    (0, 0),
    (0, 1),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, 1),
    (2, 2),
    (2, 3),
    (3, 2),
    (3, 3),
    (3, 4),
    (4, 3),
    (4, 4),
    (4, 5),
    (5, 4),
    (5, 5),
    (0, 2),
    (2, 0),
    (1, 3),
    (3, 1),
    (2, 4),
    (4, 2),
];

/// Logarithms of the width and height of each transform size, in samples.
pub const TX_LOG2: [(u8, u8); 19] = [
    (2, 2),
    (3, 3),
    (4, 4),
    (5, 5),
    (6, 6),
    (2, 3),
    (3, 2),
    (3, 4),
    (4, 3),
    (4, 5),
    (5, 4),
    (5, 6),
    (6, 5),
    (2, 4),
    (4, 2),
    (3, 5),
    (5, 3),
    (4, 6),
    (6, 4),
];

const fn index_of<const N: usize>(list: &[(u8, u8); N], w: u8, h: u8) -> u8 {
    let mut i = 0;
    while i < N {
        if list[i].0 == w && list[i].1 == h {
            return i as u8;
        }
        i += 1;
    }
    0
}

/// Sizes by the logarithms of width and height.
const TX_BY_SIDES: [[u8; 7]; 7] = {
    let mut all = [[0; 7]; 7];
    let mut w = 0;
    while w < 7 {
        let mut h = 0;
        while h < 7 {
            all[w][h] = index_of(&TX_LOG2, w as u8, h as u8);
            h += 1;
        }
        w += 1;
    }
    all
};

const fn block_of(w: u8, h: u8) -> u8 {
    index_of(&BLOCK_LOG2, w, h)
}

/// The size of the transforms of colour planes in a block.
pub fn chroma_tx(size: u8, sub_x: usize, sub_y: usize) -> u8 {
    let (w, h) = BLOCK_LOG2[usize::from(size)];
    let side = |n: u8, sub: usize| usize::from(n + 2 - sub as u8).clamp(2, 5);
    TX_BY_SIDES[side(w, sub_x)][side(h, sub_y)]
}

const BLOCK_8X8: u8 = 3;
/// Transform kinds by symbol, for the larger and the smaller set.
const TX_SET1: [u8; 7] = [9, 0, 10, 11, 3, 1, 2];
const TX_SET2: [u8; 5] = [9, 0, 3, 1, 2];
/// Transform kind of colour planes by prediction mode.
const MODE_TX: [u8; 14] = [0, 1, 2, 0, 3, 1, 2, 2, 1, 3, 1, 2, 3, 0];

const PARTITION_NONE: usize = 0;
const PARTITION_HORZ: usize = 1;
const PARTITION_VERT: usize = 2;
const PARTITION_SPLIT: usize = 3;
const PARTITION_HORZ_A: usize = 4;
const PARTITION_HORZ_B: usize = 5;
const PARTITION_VERT_A: usize = 6;
const PARTITION_VERT_B: usize = 7;
const PARTITION_HORZ_4: usize = 8;
const PARTITION_VERT_4: usize = 9;

/// Levels and first coefficient signs along an edge, per plane.
type Context = [Vec<(u8, u8)>; 3];

/// Order in which coefficients come, for transforms of every size.
struct Scans([[Vec<u16>; 4]; 4]);

impl Scans {
    fn new() -> Self {
        Self(core::array::from_fn(|w| {
            core::array::from_fn(|h| {
                if w.abs_diff(h) > 2 {
                    return Vec::new();
                }
                let (cols, rows) = (4usize << w, 4usize << h);
                let mut list = Vec::with_capacity(cols * rows);
                for d in 0..cols + rows - 1 {
                    // Diagonals alternate in square blocks only.
                    let down = w < h || w == h && d & 1 != 0;
                    let first = d.saturating_sub(rows - 1);
                    let last = d.min(cols - 1);
                    for i in first..=last {
                        let x = if down { last - (i - first) } else { i };
                        list.push(((d - x) * cols + x) as u16);
                    }
                }
                list
            })
        }))
    }
}

/// The block being decoded.
#[derive(Clone, Copy, Default)]
struct Block {
    row: usize,
    col: usize,
    size: u8,
    /// Sides in cells.
    w4: usize,
    h4: usize,
    chroma: bool,
    above: bool,
    left: bool,
    chroma_above: bool,
    chroma_left: bool,
    skip: bool,
    segment: u8,
    lossless: bool,
    mode: u8,
    uv_mode: u8,
    /// Angle steps of luma and chroma.
    angle: [i32; 2],
    filter: Option<u8>,
    /// Where the block is copied from.
    copied: Option<copy::Vector>,
    cfl: [i32; 2],
    tx: u8,
    /// Colours in the palettes of luma and chroma.
    palette: [usize; 2],
    /// Extent of the luma already decoded in this block.
    luma: (usize, usize),
    /// Quantisers of each plane.
    quantisers: [[i32; 2]; 3],
}

pub struct Tile<'a> {
    s: &'a Sequence,
    h: &'a Frame,
    planes: &'a mut [Plane],
    blocks: &'a mut [Mi],
    deltas: &'a mut [[i8; 4]],
    /// Displacement of each copied cell.
    vectors: &'a mut [(i32, i32)],
    directions: &'a mut [i8],
    units: &'a mut [Vec<Unit>; 3],
    symbols: Symbols<'a>,
    rows: core::ops::Range<usize>,
    cols: core::ops::Range<usize>,
    above: Context,
    left: Context,
    above_colours: Vec<[[u16; 8]; 2]>,
    left_colours: [[[u16; 8]; 2]; 32],
    colours: [[u16; 8]; 3],
    /// Palette index of each sample, for luma and chroma, 64 to a row.
    maps: Box<[[u8; 4096]; 2]>,
    /// Cells already decoded around and in the superblock.
    decoded: [[[bool; 34]; 34]; 3],
    quantiser: i32,
    read_deltas: bool,
    filter_delta: [i8; 4],
    guided: [[i32; 2]; 3],
    wiener: [[[i32; 3]; 2]; 3],
    scans: Scans,
    coefficients: Box<[i32; 1024]>,
    levels: Box<[u8; 36 * 37]>,
    /// Transform kinds of the cells of a copied block.
    kinds: [[u8; 32]; 32],
}

impl<'a> Tile<'a> {
    pub fn new(d: &'a mut Decoder, data: &'a [u8], row: usize, col: usize) -> Self {
        let h = &d.frame;
        let context = |n: usize| core::array::from_fn(|_| alloc::vec![(0, 0); n + 32]);
        Self {
            s: &d.sequence,
            h,
            planes: &mut d.planes,
            blocks: &mut d.blocks,
            deltas: &mut d.deltas,
            vectors: &mut d.vectors,
            directions: &mut d.directions,
            units: &mut d.units,
            symbols: Symbols::new(data, d.probabilities.clone(), h.adapt),
            rows: h.row_starts[row]..h.row_starts[row + 1],
            cols: h.col_starts[col]..h.col_starts[col + 1],
            above: context(h.cols),
            left: context(32),
            above_colours: alloc::vec![[[0; 8]; 2]; if h.screen_content { h.cols } else { 0 }],
            left_colours: [[[0; 8]; 2]; 32],
            colours: [[0; 8]; 3],
            maps: Box::new([[0; 4096]; 2]),
            decoded: [[[false; 34]; 34]; 3],
            quantiser: h.base_q,
            read_deltas: false,
            filter_delta: [0; 4],
            guided: [[-32, 31]; 3],
            wiener: [[[3, -7, 15]; 2]; 3],
            scans: Scans::new(),
            coefficients: Box::new([0; 1024]),
            levels: Box::new([0; 36 * 37]),
            kinds: [[0; 32]; 32],
        }
    }

    fn sub(&self, plane: usize) -> (usize, usize) {
        if plane > 0 {
            (self.s.sub_x, self.s.sub_y)
        } else {
            (0, 0)
        }
    }

    fn cell(&self, row: usize, col: usize) -> &Mi {
        &self.blocks[row * self.h.cols + col]
    }

    pub fn decode(mut self) -> Result<(), ImageError> {
        let (size, log2) = if self.s.sb128 {
            (block_of(5, 5), 5)
        } else {
            (block_of(4, 4), 4)
        };
        for row in self.rows.clone().step_by(1 << log2) {
            for plane in &mut self.left {
                plane.fill((0, 0));
            }
            for col in self.cols.clone().step_by(1 << log2) {
                self.read_deltas = self.h.delta_q_scale.is_some();
                self.clear_decoded(row, col, 1 << log2);
                self.restoration(row, col, 1 << log2);
                self.partition(row, col, size, log2)?;
            }
        }
        Ok(())
    }

    fn clear_decoded(&mut self, row: usize, col: usize, side: usize) {
        for p in 0..self.planes.len() {
            let (sx, sy) = self.sub(p);
            let (w, h) = ((self.cols.end - col) >> sx, (self.rows.end - row) >> sy);
            let map = &mut self.decoded[p];
            for line in map.iter_mut() {
                line.fill(false);
            }
            for (x, cell) in map[0][..=(side >> sx) + 1].iter_mut().enumerate() {
                *cell = x <= w;
            }
            for (y, line) in map[1..=(side >> sy) + 1].iter_mut().enumerate() {
                line[0] = y < h;
            }
            map[(side >> sy) + 1][0] = false;
        }
    }

    // ----------------------------------------------------------- Restoration

    fn restoration(&mut self, row: usize, col: usize, side: usize) {
        for p in 0..self.planes.len() {
            if self.h.restoration[p] == RESTORE_NONE {
                continue;
            }
            let (sx, sy) = self.sub(p);
            let size = self.h.restoration_size[p];
            let rows = Frame::units(size, (self.h.height + sy) >> sy);
            let cols = Frame::units(size, (self.h.upscaled + sx) >> sx);
            let (mut times, mut over) = (4 >> sx, size);
            if self.h.upscaled != self.h.width {
                times *= self.h.superres_denominator;
                over *= 8;
            }
            let down = |r: usize| (r * (4 >> sy)).div_ceil(size);
            let across = |c: usize| (c * times).div_ceil(over);
            for r in down(row)..down(row + side).min(rows) {
                for c in across(col)..across(col + side).min(cols) {
                    let unit = self.unit(p);
                    self.units[p][r * cols + c] = unit;
                }
            }
        }
    }

    fn unit(&mut self, p: usize) -> Unit {
        let kind = match self.h.restoration[p] {
            RESTORE_WIENER if self.symbols.flag(t::WIENER) => RESTORE_WIENER,
            RESTORE_GUIDED if self.symbols.flag(t::SGRPROJ) => RESTORE_GUIDED,
            RESTORE_SWITCHABLE => self.symbols.symbol(t::RESTORATION, 3) as u8,
            _ => RESTORE_NONE,
        };
        let mut unit = Unit {
            kind,
            ..Unit::default()
        };
        if kind == RESTORE_WIENER {
            const RANGE: [(i32, i32, u32); 3] = [(-5, 10, 1), (-23, 8, 2), (-17, 46, 3)];
            for pass in 0..2 {
                for (i, (low, high, k)) in RANGE.into_iter().enumerate() {
                    if p > 0 && i == 0 {
                        continue;
                    }
                    let v = self.near(low, high, k, self.wiener[p][pass][i]);
                    self.wiener[p][pass][i] = v;
                    unit.wiener[pass][i] = v as i8;
                }
            }
        } else if kind == RESTORE_GUIDED {
            unit.set = self.symbols.literal(4) as u8;
            for i in 0..2 {
                let (low, high) = [(-96, 31), (-32, 95)][i];
                let v = if SGR[usize::from(unit.set) * 4 + i * 2] != 0 {
                    self.near(low, high, 4, self.guided[p][i])
                } else if i == 1 {
                    (128 - self.guided[p][0]).clamp(low, high)
                } else {
                    0
                };
                self.guided[p][i] = v;
                unit.weights[i] = v as i8;
            }
        }
        unit
    }

    /// A value from `low` to `high`, coded by how far it is from `last`.
    fn near(&mut self, low: i32, high: i32, k: u32, last: i32) -> i32 {
        let count = (high - low + 1) as u32;
        let last = (last - low) as u32;
        let mut done = 0;
        let mut i = 0;
        let v = loop {
            let bits = if i > 0 { k + i - 1 } else { k };
            if count <= done + (3 << bits) {
                break self.symbols.uniform(count - done) + done;
            }
            if !self.symbols.bit() {
                break self.symbols.literal(bits) + done;
            }
            i += 1;
            done += 1 << bits;
        };
        let around = |r: u32, v: u32| {
            if v > 2 * r {
                v
            } else if v & 1 != 0 {
                r - v.div_ceil(2)
            } else {
                r + v / 2
            }
        };
        let v = if last * 2 <= count {
            around(last, v)
        } else {
            count - 1 - around(count - 1 - last, v)
        };
        v as i32 + low
    }

    // ------------------------------------------------------------- Partition

    fn partition(
        &mut self,
        row: usize,
        col: usize,
        size: u8,
        log2: usize,
    ) -> Result<(), ImageError> {
        if row >= self.h.rows || col >= self.h.cols {
            return Ok(());
        }
        let half = (1 << log2) >> 1;
        let quarter = half >> 1;
        let has_rows = row + half < self.h.rows;
        let has_cols = col + half < self.h.cols;
        let kind = if log2 == 0 {
            PARTITION_NONE
        } else {
            let above = row > self.rows.start
                && usize::from(BLOCK_LOG2[usize::from(self.cell(row - 1, col).size)].0) < log2;
            let left = col > self.cols.start
                && usize::from(BLOCK_LOG2[usize::from(self.cell(row, col - 1).size)].1) < log2;
            let context = usize::from(left) * 2 + usize::from(above);
            let (table, count) = [
                (t::PART8, 4),
                (t::PART16, 10),
                (t::PART32, 10),
                (t::PART64, 10),
                (t::PART128, 8),
            ][log2 - 1];
            let table = table + context * (count + 1);
            if has_rows && has_cols {
                self.symbols.symbol(table, count)
            } else if has_rows || has_cols {
                let one =
                    |s: &Symbols, i: usize| s.probability(table + i - 1) - s.probability(table + i);
                let list = if has_cols {
                    [
                        PARTITION_VERT,
                        PARTITION_SPLIT,
                        PARTITION_HORZ_A,
                        PARTITION_VERT_A,
                        PARTITION_VERT_B,
                        PARTITION_VERT_4,
                    ]
                } else {
                    [
                        PARTITION_HORZ,
                        PARTITION_SPLIT,
                        PARTITION_HORZ_A,
                        PARTITION_HORZ_B,
                        PARTITION_VERT_A,
                        PARTITION_HORZ_4,
                    ]
                };
                let sum = list
                    .into_iter()
                    .filter(|&i| i < count)
                    .map(|i| one(&self.symbols, i))
                    .sum();
                match (self.symbols.chance(sum), has_cols) {
                    (true, _) => PARTITION_SPLIT,
                    (_, true) => PARTITION_HORZ,
                    _ => PARTITION_VERT,
                }
            } else {
                PARTITION_SPLIT
            }
        };
        let n = log2 as u8;
        let less = n.saturating_sub(1);
        let (wide, tall, split) = (block_of(n, less), block_of(less, n), block_of(less, less));
        let (below, right) = (row + half, col + half);
        match kind {
            PARTITION_NONE => self.block(row, col, size)?,
            PARTITION_HORZ => {
                self.block(row, col, wide)?;
                if has_rows {
                    self.block(below, col, wide)?;
                }
            }
            PARTITION_VERT => {
                self.block(row, col, tall)?;
                if has_cols {
                    self.block(row, right, tall)?;
                }
            }
            PARTITION_SPLIT => {
                for (r, c) in [(row, col), (row, right), (below, col), (below, right)] {
                    self.partition(r, c, split, log2 - 1)?;
                }
            }
            PARTITION_HORZ_A => {
                self.block(row, col, split)?;
                self.block(row, right, split)?;
                self.block(below, col, wide)?;
            }
            PARTITION_HORZ_B => {
                self.block(row, col, wide)?;
                self.block(below, col, split)?;
                self.block(below, right, split)?;
            }
            PARTITION_VERT_A => {
                self.block(row, col, split)?;
                self.block(below, col, split)?;
                self.block(row, right, tall)?;
            }
            PARTITION_VERT_B => {
                self.block(row, col, tall)?;
                self.block(row, right, split)?;
                self.block(below, right, split)?;
            }
            PARTITION_HORZ_4 => {
                for r in (row..self.h.rows).step_by(quarter).take(4) {
                    self.block(r, col, block_of(n, n - 2))?;
                }
            }
            _ => {
                for c in (col..self.h.cols).step_by(quarter).take(4) {
                    self.block(row, c, block_of(n - 2, n))?;
                }
            }
        }
        Ok(())
    }

    // ----------------------------------------------------------------- Modes

    fn block(&mut self, row: usize, col: usize, size: u8) -> Result<(), ImageError> {
        let (w, h) = BLOCK_LOG2[usize::from(size)];
        let (w4, h4) = (1usize << w, 1usize << h);
        let (sx, sy) = (self.s.sub_x, self.s.sub_y);
        let mut b = Block {
            row,
            col,
            size,
            w4,
            h4,
            above: row > self.rows.start,
            left: col > self.cols.start,
            ..Block::default()
        };
        b.chroma = !self.s.mono
            && !(h4 == 1 && sy == 1 && row & 1 == 0)
            && !(w4 == 1 && sx == 1 && col & 1 == 0);
        if b.chroma {
            b.chroma_above = row > self.rows.start + usize::from(sy == 1 && h4 == 1);
            b.chroma_left = col > self.cols.start + usize::from(sx == 1 && w4 == 1);
        }
        self.modes(&mut b)?;
        self.palette_maps(&b);
        self.transform_size(&mut b);
        if b.skip {
            for p in 0..if b.chroma { 3 } else { 1 } {
                let (sx, sy) = self.sub(p);
                self.above[p][col >> sx..(col + w4) >> sx].fill((0, 0));
                let top = row & 31;
                self.left[p][top >> sy..(top + h4) >> sy].fill((0, 0));
            }
        }
        let mi = Mi {
            size,
            tx: b.tx,
            skip: b.skip,
            done: true,
            copied: b.copied.is_some(),
            segment: b.segment,
            mode: b.mode,
            uv_mode: b.uv_mode,
            palette: b.palette.map(|n| n as u8),
        };
        let right = (col + w4).min(self.h.cols);
        for r in row..(row + h4).min(self.h.rows) {
            self.blocks[r * self.h.cols + col..r * self.h.cols + right].fill(mi);
            if !self.deltas.is_empty() {
                self.deltas[r * self.h.cols + col..r * self.h.cols + right].fill(self.filter_delta);
            }
        }
        if self.h.screen_content {
            let colours = [self.colours[0], self.colours[1]];
            self.above_colours[col..right].fill(colours);
            let top = row & 31;
            self.left_colours[top..(top + h4).min(32)].fill(colours);
        }
        if let Some(from) = b.copied {
            for r in row..(row + h4).min(self.h.rows) {
                self.vectors[r * self.h.cols + col..r * self.h.cols + right].fill(from);
            }
            if self.h.tx_select && size > 0 && !b.skip && !b.lossless {
                let (w, h) = TX_LOG2[usize::from(b.tx)];
                for r in (row..row + h4).step_by(1 << (h - 2)) {
                    for c in (col..col + w4).step_by(1 << (w - 2)) {
                        self.split(&b, r, c, b.tx, 0);
                    }
                }
            }
            self.copy(&b, from);
        }
        self.residual(&mut b);
        Ok(())
    }

    fn modes(&mut self, b: &mut Block) -> Result<(), ImageError> {
        let h = self.h;
        if h.segment_before_skip {
            self.segment(b);
        }
        let forced =
            h.segment_before_skip && h.features[usize::from(b.segment)][SEGMENT_SKIP].is_some();
        let above = b.above.then(|| *self.cell(b.row - 1, b.col));
        let left = b.left.then(|| *self.cell(b.row, b.col - 1));
        let count = |f: &dyn Fn(&Mi) -> bool| {
            usize::from(above.as_ref().is_some_and(f)) + usize::from(left.as_ref().is_some_and(f))
        };
        b.skip = forced || self.symbols.flag(t::SKIP + 3 * count(&|m| m.skip));
        if !h.segment_before_skip {
            self.segment(b);
        }
        b.lossless = h.lossless[usize::from(b.segment)];
        self.read_direction(b);
        self.read_block_deltas(b);
        if h.intrabc && self.symbols.flag(t::INTRABC) {
            b.copied = Some(self.vector(b));
            return Ok(());
        }
        let context = |m: Option<Mi>| {
            [0, 1, 2, 3, 4, 4, 4, 4, 3, 0, 1, 2, 0][m.map_or(0, |m| usize::from(m.mode))]
        };
        let table = t::Y_MODE + (context(above) * 5 + context(left)) * 14;
        b.mode = self.symbols.symbol(table, 13) as u8;
        b.angle[0] = self.angle(b, b.mode);
        let sides = b.w4.max(b.h4);
        if b.chroma {
            let (sx, sy) = (self.s.sub_x, self.s.sub_y);
            let cfl = if b.lossless {
                b.w4 >> sx <= 1 && b.h4 >> sy <= 1
            } else {
                sides <= 8
            };
            let mode = usize::from(b.mode);
            b.uv_mode = if cfl {
                self.symbols.symbol(t::UV_MODE_CFL + mode * 15, 14)
            } else {
                self.symbols.symbol(t::UV_MODE + mode * 14, 13)
            } as u8;
            if b.uv_mode == CFL {
                let signs = self.symbols.symbol(t::CFL_SIGN, 8) + 1;
                let (u, v) = (signs / 3, signs % 3);
                for (i, (own, other)) in [(u, v), (v, u)].into_iter().enumerate() {
                    if own > 0 {
                        let table = t::CFL_ALPHA + ((own - 1) * 3 + other) * 17;
                        let size = self.symbols.symbol(table, 16) as i32 + 1;
                        b.cfl[i] = if own == 1 { -size } else { size };
                    }
                }
            }
            b.angle[1] = self.angle(b, b.uv_mode);
        }
        if h.screen_content && b.size >= BLOCK_8X8 && sides <= 16 {
            let with = count(&|m| m.palette[0] > 0);
            self.palettes(b, with);
        }
        if self.s.filter_intra
            && b.mode == DC
            && b.palette[0] == 0
            && sides <= 8
            && self.symbols.flag(t::FILTER_INTRA + usize::from(b.size) * 3)
        {
            b.filter = Some(self.symbols.symbol(t::FILTER_MODE, 5) as u8);
        }
        Ok(())
    }

    fn angle(&mut self, b: &Block, mode: u8) -> i32 {
        if b.size >= BLOCK_8X8 && is_directional(mode) {
            self.symbols.symbol(t::ANGLE + usize::from(mode - 1) * 8, 7) as i32 - 3
        } else {
            0
        }
    }

    fn segment(&mut self, b: &mut Block) {
        if !self.h.segmentation {
            return;
        }
        let at = |on: bool, r: usize, c: usize| on.then(|| self.cell(r, c).segment);
        let above = at(b.above, b.row.wrapping_sub(1), b.col);
        let left = at(b.left, b.row, b.col.wrapping_sub(1));
        let corner = at(
            b.above && b.left,
            b.row.wrapping_sub(1),
            b.col.wrapping_sub(1),
        );
        let guess = match (above, left) {
            (None, None) => 0,
            (None, Some(v)) | (Some(v), None) => v,
            (Some(a), Some(_)) if corner == above => a,
            (_, Some(l)) => l,
        };
        if b.skip {
            b.segment = guess;
            return;
        }
        let context = match corner {
            None => 0,
            _ if corner == above && corner == left => 2,
            _ if corner == above || corner == left || above == left => 1,
            _ => 0,
        };
        let v = self.symbols.symbol(t::SEGMENT + context * 9, 8) as i32;
        // Values alternate around the guess while there is room on both
        // sides of it.
        let (guess, count) = (i32::from(guess), self.h.last_segment as i32 + 1);
        let around = if v & 1 != 0 {
            guess + ((v + 1) >> 1)
        } else {
            guess - (v >> 1)
        };
        let v = if guess == 0 {
            v
        } else if guess >= count - 1 {
            count - v - 1
        } else if 2 * guess < count {
            if v <= 2 * guess { around } else { v }
        } else if v <= 2 * (count - guess - 1) {
            around
        } else {
            count - (v + 1)
        };
        b.segment = v.clamp(0, 7) as u8;
    }

    fn read_direction(&mut self, b: &Block) {
        if b.skip || !self.s.cdef || self.h.intrabc || self.h.lossless.iter().all(|&l| l) {
            return;
        }
        let stride = self.h.cols.div_ceil(16);
        let (row, col) = (b.row >> 4, b.col >> 4);
        if self.directions[row * stride + col] >= 0 {
            return;
        }
        let v = self.symbols.literal(self.h.cdef_bits) as i8;
        for r in row..row + b.h4.div_ceil(16) {
            for c in col..(col + b.w4.div_ceil(16)).min(stride) {
                if let Some(cell) = self.directions.get_mut(r * stride + c) {
                    *cell = v;
                }
            }
        }
    }

    fn read_block_deltas(&mut self, b: &Block) {
        let whole = if self.s.sb128 { 15 } else { 12 };
        let read = self.read_deltas && !(b.size == whole && b.skip);
        self.read_deltas = false;
        let (true, Some(scale)) = (read, self.h.delta_q_scale) else {
            return;
        };
        let v = self.delta(t::DELTA_Q);
        if v != 0 {
            self.quantiser = (self.quantiser + (v << scale)).clamp(1, 255);
        }
        if let Some(scale) = self.h.delta_lf_scale {
            let count = match (self.h.delta_lf_multi, self.s.mono) {
                (false, _) => 1,
                (true, true) => 2,
                (true, false) => 4,
            };
            for i in 0..count {
                let v = self.delta(if self.h.delta_lf_multi {
                    t::DELTA_LF_MULTI + i * 5
                } else {
                    t::DELTA_LF
                });
                let sum = i32::from(self.filter_delta[i]) + (v << scale);
                self.filter_delta[i] = sum.clamp(-63, 63) as i8;
            }
        }
    }

    fn delta(&mut self, table: usize) -> i32 {
        let mut v = self.symbols.symbol(table, 4) as u32;
        if v == 3 {
            let bits = self.symbols.literal(3) + 1;
            v = self.symbols.literal(bits) + (1 << bits) + 1;
        }
        if v != 0 && self.symbols.bit() {
            -(v as i32)
        } else {
            v as i32
        }
    }

    fn transform_size(&mut self, b: &mut Block) {
        let (w, h) = BLOCK_LOG2[usize::from(b.size)];
        let (mut w, mut h) = (usize::from(w + 2).min(6), usize::from(h + 2).min(6));
        if b.lossless {
            (w, h) = (2, 2);
        } else if self.h.tx_select && b.size > 0 && b.copied.is_none() {
            let above = b.above && {
                let mi = self.cell(b.row - 1, b.col);
                let log2 = if mi.copied {
                    BLOCK_LOG2[usize::from(mi.size)].0 + 2
                } else {
                    TX_LOG2[usize::from(mi.tx)].0
                };
                usize::from(log2) >= w
            };
            let left = b.left && {
                let mi = self.cell(b.row, b.col - 1);
                let log2 = if mi.copied {
                    BLOCK_LOG2[usize::from(mi.size)].1 + 2
                } else {
                    TX_LOG2[usize::from(mi.tx)].1
                };
                usize::from(log2) >= h
            };
            let context = usize::from(above) + usize::from(left);
            const DEPTH: [u8; 22] = [
                0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 4, 4, 4, 2, 2, 3, 3, 4, 4,
            ];
            let halvings = match DEPTH[usize::from(b.size)] {
                4 => self.symbols.symbol(t::TX64 + context * 4, 3),
                3 => self.symbols.symbol(t::TX32 + context * 4, 3),
                2 => self.symbols.symbol(t::TX16 + context * 4, 3),
                _ => self.symbols.symbol(t::TX8 + context * 3, 2),
            };
            for _ in 0..halvings {
                let most = w.max(h);
                w -= usize::from(w == most && w > 2);
                h -= usize::from(h == most && h > 2);
            }
        }
        b.tx = TX_BY_SIDES[w][h];
    }

    // -------------------------------------------------------------- Palettes

    fn palettes(&mut self, b: &mut Block, with: usize) {
        let (w, h) = BLOCK_LOG2[usize::from(b.size)];
        let size = usize::from(w + h) - 2;
        let depth = self.s.depth;
        let max = (1i32 << depth) - 1;
        if b.mode == DC && self.symbols.flag(t::PAL_Y_MODE + (size * 3 + with) * 3) {
            let n = self.symbols.symbol(t::PAL_Y_SIZE + size * 8, 7) + 2;
            b.palette[0] = n;
            self.colours[0] = self.palette(b, 0, n);
        }
        if b.chroma
            && b.uv_mode == DC
            && self
                .symbols
                .flag(t::PAL_UV_MODE + usize::from(b.palette[0] > 0) * 3)
        {
            let n = self.symbols.symbol(t::PAL_UV_SIZE + size * 8, 7) + 2;
            b.palette[1] = n;
            self.colours[1] = self.palette(b, 1, n);
            let mut list = [0u16; 8];
            if self.symbols.bit() {
                let bits = depth - 4 + self.symbols.literal(2);
                list[0] = self.symbols.literal(depth) as u16;
                for i in 1..n {
                    let mut d = self.symbols.literal(bits) as i32;
                    if d != 0 && self.symbols.bit() {
                        d = -d;
                    }
                    list[i] = ((i32::from(list[i - 1]) + d) & max) as u16;
                }
            } else {
                for v in &mut list[..n] {
                    *v = self.symbols.literal(depth) as u16;
                }
            }
            self.colours[2] = list;
        }
    }

    /// Reads the sorted colours of luma or of the first colour plane, which
    /// may come from the neighbours.
    fn palette(&mut self, b: &Block, plane: usize, n: usize) -> [u16; 8] {
        let depth = self.s.depth;
        let max = (1u32 << depth) - 1;
        let mut near = [0u16; 16];
        let mut count = 0;
        if b.above && b.row & 15 != 0 {
            count = usize::from(self.cell(b.row - 1, b.col).palette[plane]);
            near[..count].copy_from_slice(&self.above_colours[b.col][plane][..count]);
        }
        if b.left {
            let more = usize::from(self.cell(b.row, b.col - 1).palette[plane]);
            let from = &self.left_colours[b.row & 31][plane][..more];
            near[count..count + more].copy_from_slice(from);
            count += more;
        }
        near[..count].sort_unstable();
        let mut list = [0u16; 8];
        let mut i = 0;
        for j in 0..count {
            if i == n {
                break;
            }
            if (j == 0 || near[j] != near[j - 1]) && self.symbols.bit() {
                list[i] = near[j];
                i += 1;
            }
        }
        if i < n {
            list[i] = self.symbols.literal(depth) as u16;
            i += 1;
        }
        if i < n {
            let mut bits = depth - 3 + self.symbols.literal(2);
            // Luma colours never repeat.
            let step = u32::from(plane == 0);
            while i < n {
                let v = u32::from(list[i - 1]) + self.symbols.literal(bits) + step;
                let v = v.min(max);
                list[i] = v as u16;
                let range = max + 1 - v - step;
                bits = bits.min(if range < 2 {
                    0
                } else {
                    32 - (range - 1).leading_zeros()
                });
                i += 1;
            }
        }
        list[..n].sort_unstable();
        list
    }

    fn palette_maps(&mut self, b: &Block) {
        for plane in 0..2 {
            let n = b.palette[plane];
            if n == 0 {
                continue;
            }
            let (sx, sy) = self.sub(plane);
            // Colour of thin blocks covers the cell before them too.
            let side = |cells: usize, seen: usize, sub: usize| {
                let more = if cells * 4 >> sub < 4 { 2 } else { 0 };
                (
                    (cells * 4 >> sub) + more,
                    (cells.min(seen) * 4 >> sub) + more,
                )
            };
            let (w, seen_w) = side(b.w4, self.h.cols - b.col, sx);
            let (h, seen_h) = side(b.h4, self.h.rows - b.row, sy);
            let table = [t::PAL_Y_COLOR, t::PAL_UV_COLOR][plane];
            // Tables for each palette size follow each other.
            let table = table + (2..n).map(|n| 5 * (n + 1)).sum::<usize>();
            let map = &mut self.maps[plane];
            map[0] = self.symbols.uniform(n as u32) as u8;
            for d in 1..seen_w + seen_h - 1 {
                for x in (d.saturating_sub(seen_h - 1)..=d.min(seen_w - 1)).rev() {
                    let at = (d - x) * 64 + x;
                    let (order, context) = colour_order(map, at, x > 0, d > x);
                    let i = self.symbols.symbol(table + context * (n + 1), n);
                    map[at] = order[i];
                }
            }
            for y in 0..seen_h {
                let last = map[y * 64 + seen_w - 1];
                map[y * 64 + seen_w..y * 64 + w].fill(last);
            }
            for y in seen_h..h {
                map.copy_within((seen_h - 1) * 64..(seen_h - 1) * 64 + w, y * 64);
            }
        }
    }

    // -------------------------------------------------------------- Residual

    fn residual(&mut self, b: &mut Block) {
        if !b.skip {
            let q = self
                .h
                .quantiser_index(usize::from(b.segment), Some(self.quantiser));
            let row = (self.s.depth as usize - 8) / 2 * 256;
            for (p, out) in b.quantisers.iter_mut().enumerate() {
                let at = |d: i32| row + (q + d).clamp(0, 255) as usize;
                *out = [
                    i32::from(DC_Q[at(self.h.delta_q[p][0])]),
                    i32::from(AC_Q[at(self.h.delta_q[p][1])]),
                ];
            }
        }
        let planes = if b.chroma { 3 } else { 1 };
        for down in (0..b.h4).step_by(16) {
            for across in (0..b.w4).step_by(16) {
                for p in 0..planes {
                    let (sx, sy) = self.sub(p);
                    let tx = if p == 0 || b.lossless {
                        b.tx
                    } else {
                        chroma_tx(b.size, sx, sy)
                    };
                    let (w, h) = TX_LOG2[usize::from(tx)];
                    let (w, h) = (1usize << (w - 2), 1usize << (h - 2));
                    let cols = (b.w4.min(16) >> sx).max(1);
                    let rows = (b.h4.min(16) >> sy).max(1);
                    if p == 0 && b.copied.is_some() && !b.lossless {
                        self.tree(b, across, down, cols, rows);
                        continue;
                    }
                    for y in (0..rows).step_by(h) {
                        for x in (0..cols).step_by(w) {
                            self.transform_block(b, p, tx, x + (across >> sx), y + (down >> sy));
                        }
                    }
                }
            }
        }
    }

    /// Predicts and completes the transform block `x4`, `y4` cells into the
    /// block.
    fn transform_block(&mut self, b: &mut Block, p: usize, tx: u8, x4: usize, y4: usize) {
        let (sx, sy) = self.sub(p);
        let col4 = (b.col >> sx) + x4;
        let row4 = (b.row >> sy) + y4;
        let (x, y) = (col4 * 4, row4 * 4);
        if x >= self.planes[p].width || y >= self.planes[p].height {
            return;
        }
        let (log2_w, log2_h) = TX_LOG2[usize::from(tx)];
        let (w, h) = (1usize << log2_w, 1usize << log2_h);
        let mask = if self.s.sb128 { 31 } else { 15 };
        let across = ((col4 << sx) & mask) >> sx;
        let down = ((row4 << sy) & mask) >> sy;
        let stride = self.planes[p].stride;
        let at = y * stride + x;
        if b.copied.is_some() {
            // Already in place.
        } else if b.palette[p.min(1)] > 0 {
            let colours = &self.colours[p];
            let map = &self.maps[p.min(1)];
            for i in 0..h {
                let from = &map[(y4 * 4 + i) * 64 + x4 * 4..][..w];
                let to = &mut self.planes[p].data[at + i * stride..][..w];
                for (o, &c) in to.iter_mut().zip(from) {
                    *o = colours[usize::from(c)];
                }
            }
        } else {
            let mode = if p == 0 { b.mode } else { b.uv_mode };
            let above = y4 > 0 || if p == 0 { b.above } else { b.chroma_above };
            let left = x4 > 0 || if p == 0 { b.left } else { b.chroma_left };
            let map = &self.decoded[p];
            let far = (
                map[down][across + (w >> 2) + 1],
                map[down + (h >> 2) + 1][across],
            );
            let plane = &self.planes[p];
            let mut edges = edges(plane, x, y, w, h, (above, left), far, self.s.depth);
            let intra = Intra {
                mode: if mode == CFL { DC } else { mode },
                angle_delta: b.angle[p.min(1)],
                filter: b.filter.filter(|_| p == 0),
                edge_filter: (self.s.edge_filter && is_directional(mode))
                    .then(|| self.smooth_neighbour(b, p)),
                visible: (plane.width - x, plane.height - y),
                depth: self.s.depth,
            };
            let out = &mut self.planes[p].data[at..];
            predict::intra(&intra, &mut edges, out, stride, w, h);
            if p > 0 && mode == CFL {
                self.from_luma(b, p, x, y, w, h);
            }
        }
        if p == 0 {
            b.luma = (x + w, y + h);
        }
        if !b.skip {
            self.coefficients(b, p, tx, col4, row4);
        }
        for line in &mut self.decoded[p][down + 1..][..h >> 2] {
            line[across + 1..][..w >> 2].fill(true);
        }
    }

    /// Whether the block above or to the left has a smooth mode.
    fn smooth_neighbour(&self, b: &Block, p: usize) -> bool {
        let smooth = |m: u8| (predict::SMOOTH_BOTH..=predict::SMOOTH_H).contains(&m);
        if p == 0 {
            return b.above && smooth(self.cell(b.row - 1, b.col).mode)
                || b.left && smooth(self.cell(b.row, b.col - 1).mode);
        }
        // The cell that carries the colour of its pair is the odd one.
        let (sx, sy) = self.sub(p);
        b.chroma_above && {
            let row = b.row - 1 - (sy & b.row);
            let col = b.col | sx;
            smooth(self.cell(row, col).uv_mode)
        } || b.chroma_left && {
            let col = b.col - 1 - (sx & b.col);
            let row = b.row | sy;
            smooth(self.cell(row, col).uv_mode)
        }
    }

    /// Adds the detail of luma to a flat prediction.
    fn from_luma(&mut self, b: &Block, p: usize, x: usize, y: usize, w: usize, h: usize) {
        let (sx, sy) = self.sub(p);
        let (luma, rest) = self.planes.split_at_mut(1);
        let (luma, plane) = (&luma[0], &mut rest[p - 1]);
        let mut detail = [[0i32; 32]; 32];
        let mut sum = 0;
        for (i, line) in detail[..h].iter_mut().enumerate() {
            let row = ((y + i) << sy).min(b.luma.1 - (1 << sy));
            for (j, o) in line[..w].iter_mut().enumerate() {
                let col = ((x + j) << sx).min(b.luma.0 - (1 << sx));
                let mut v = 0;
                for r in 0..=sy {
                    for c in 0..=sx {
                        v += i32::from(luma.data[(row + r) * luma.stride + col + c]);
                    }
                }
                *o = v << (3 - sx - sy);
                sum += *o;
            }
        }
        let mean = (sum + (w * h / 2) as i32) / (w * h) as i32;
        let max = (1 << self.s.depth) - 1;
        for (i, line) in detail[..h].iter().enumerate() {
            let row = &mut plane.data[(y + i) * plane.stride + x..][..w];
            for (o, v) in row.iter_mut().zip(line) {
                let v = b.cfl[p - 1] * (v - mean);
                let v = if v < 0 {
                    -((32 - v) >> 6)
                } else {
                    (v + 32) >> 6
                };
                *o = (i32::from(*o) + v).clamp(0, max) as u16;
            }
        }
    }

    // ---------------------------------------------------------- Coefficients

    fn coefficients(&mut self, b: &Block, p: usize, tx: u8, x4: usize, y4: usize) {
        let (log2_w, log2_h) = TX_LOG2[usize::from(tx)];
        let (w4, h4) = (1usize << (log2_w - 2), 1usize << (log2_h - 2));
        let (sx, sy) = self.sub(p);
        let kind = usize::from(p > 0);
        let (small, large) = (log2_w.min(log2_h) - 2, log2_w.max(log2_h) - 2);
        let class = usize::from((small + large + 1) >> 1);
        // Only cells within the picture count.
        let across = w4.min((self.h.cols >> sx) - x4);
        let down = h4.min((self.h.rows >> sy) - y4);
        let left4 = y4 & (31 >> sy);
        let above = &self.above[p][x4..x4 + across];
        let left = &self.left[p][left4..left4 + down];
        let context = if p == 0 {
            let most = |c: &[(u8, u8)]| c.iter().map(|c| c.0).max().unwrap_or(0);
            let (a, l) = (most(above), most(left));
            if b.w4 == w4 && b.h4 == h4 {
                0
            } else if a == 0 && l == 0 {
                1
            } else if a == 0 || l == 0 {
                2 + usize::from(a.max(l) > 3)
            } else if a.max(l) <= 3 {
                4
            } else if a.min(l) <= 3 {
                5
            } else {
                6
            }
        } else {
            let any = |c: &[(u8, u8)]| usize::from(c.iter().any(|&c| c != (0, 0)));
            let cells = (b.w4 >> sx).max(1) * (b.h4 >> sy).max(1);
            7 + any(above) + any(left) + if cells > w4 * h4 { 3 } else { 0 }
        };
        let sign_sum: i32 = above
            .iter()
            .chain(left)
            .map(|c| [0, -1, 1][usize::from(c.1)])
            .sum();
        let mut edge = (0, 0);
        if !self.symbols.flag(t::TXB_SKIP + (class * 13 + context) * 3) {
            let tx_kind = match (p, b.copied) {
                (0, None) => self.transform_kind(b, small, large),
                (_, None) => self.chroma_kind(b, small, large),
                (0, _) => self.copied_kind(b, small, large),
                _ => {
                    // The kind of the luma the colour lies on.
                    let row = (y4 << sy).saturating_sub(b.row);
                    let col = (x4 << sx).saturating_sub(b.col);
                    let kind = self.kinds[row][col];
                    if b.lossless || !self.allowed(kind, small, large) {
                        0
                    } else {
                        kind
                    }
                }
            };
            if p == 0 && b.copied.is_some() {
                self.keep_kind(b, tx_kind, x4, y4, w4, h4);
            }
            edge = self.levels(b, p, kind, class, tx, tx_kind, sign_sum, x4, y4);
        } else if p == 0 && b.copied.is_some() {
            self.keep_kind(b, 0, x4, y4, w4, h4);
        }
        self.above[p][x4..x4 + w4].fill(edge);
        self.left[p][left4..left4 + h4].fill(edge);
    }

    /// Whether a transform may have only cosines (0), or which set its kind
    /// comes from.
    fn transform_set(&self, small: u8, large: u8) -> u8 {
        match (small, large) {
            (_, 3..) => 0,
            (2.., _) => 2,
            _ if self.h.reduced_tx => 2,
            _ => 1,
        }
    }

    fn transform_kind(&mut self, b: &Block, small: u8, large: u8) -> u8 {
        let set = self.transform_set(small, large);
        if set == 0 || self.h.quantiser_index(usize::from(b.segment), None) == 0 {
            return 0;
        }
        let mode = match b.filter {
            Some(i) => [0, 1, 2, 6, 0][usize::from(i)],
            None => usize::from(b.mode),
        };
        let row = usize::from(small) * 13 + mode;
        if set == 1 {
            TX_SET1[self.symbols.symbol(t::INTRA_TX1 + row * 8, 7)]
        } else {
            TX_SET2[self.symbols.symbol(t::INTRA_TX2 + row * 6, 5)]
        }
    }

    fn chroma_kind(&self, b: &Block, small: u8, large: u8) -> u8 {
        let kind = MODE_TX[usize::from(b.uv_mode)];
        if b.lossless || self.transform_set(small, large) == 0 {
            0
        } else {
            kind
        }
    }

    /// Reads the coefficients of a block and adds what they stand for.
    /// Returns what the next blocks need to know of them.
    #[allow(clippy::too_many_arguments)]
    fn levels(
        &mut self,
        b: &Block,
        p: usize,
        kind: usize,
        class: usize,
        tx: u8,
        tx_kind: u8,
        sign_sum: i32,
        x4: usize,
        y4: usize,
    ) -> (u8, u8) {
        let (log2_w, log2_h) = TX_LOG2[usize::from(tx)];
        let (cut_w, cut_h) = (usize::from(log2_w.min(5)), usize::from(log2_h.min(5)));
        let (w, h) = (1usize << cut_w, 1usize << cut_h);
        // Lines along which coefficients are alike: 1 across, 2 down.
        let lines = match KINDS[usize::from(tx_kind)] {
            (IDENTITY, IDENTITY) => 0,
            (IDENTITY, _) => 1,
            (_, IDENTITY) => 2,
            _ => 0,
        };
        let s = &mut self.symbols;
        let one = usize::from(lines != 0);
        let place = 1 + match cut_w + cut_h - 4 {
            0 => s.symbol(t::EOB16 + (kind * 2 + one) * 6, 5),
            1 => s.symbol(t::EOB32 + (kind * 2 + one) * 7, 6),
            2 => s.symbol(t::EOB64 + (kind * 2 + one) * 8, 7),
            3 => s.symbol(t::EOB128 + (kind * 2 + one) * 9, 8),
            4 => s.symbol(t::EOB256 + (kind * 2 + one) * 10, 9),
            5 => s.symbol(t::EOB512 + kind * 11, 10),
            _ => s.symbol(t::EOB1024 + kind * 12, 11),
        };
        let mut count = place;
        if place >= 3 {
            count = (1 << (place - 2)) + 1;
            if s.flag(t::EOB_EXTRA + ((class * 2 + kind) * 9 + place - 3) * 3) {
                count += 1 << (place - 3);
            }
            count += s.literal(place as u32 - 3) as usize;
        }

        let stride = w + 4;
        let levels = &mut self.levels[..stride * (h + 4)];
        levels.fill(0);
        let scan = &self.scans.0[cut_w - 2][cut_h - 2];
        let position = |i: usize| match lines {
            0 => usize::from(scan[i]),
            1 => (i & (h - 1)) * w + (i >> cut_h),
            _ => i,
        };
        let base = t::BASE + (class * 2 + kind) * 42 * 5;
        let more = t::BR + (class.min(3) * 2 + kind) * 21 * 5;
        let mut bottom = 0;
        for i in (0..count).rev() {
            let pos = position(i);
            let (row, col) = (pos >> cut_w, pos & (w - 1));
            bottom = bottom.max(row);
            let at = row * stride + col;
            let near = &levels[at..];
            let mut level = if i + 1 == count {
                let context = if i == 0 {
                    0
                } else if i <= w * h / 8 {
                    1
                } else if i <= w * h / 4 {
                    2
                } else {
                    3
                };
                s.read::<3>(t::BASE_EOB + ((class * 2 + kind) * 4 + context) * 4) + 1
            } else {
                let low = |i: usize| usize::from(near[i].min(3));
                let sum = low(1) + low(stride);
                let sum = sum
                    + match lines {
                        0 => low(stride + 1) + low(2) + low(2 * stride),
                        1 => low(2) + low(3) + low(4),
                        _ => low(2 * stride) + low(3 * stride) + low(4 * stride),
                    };
                let context = ((sum + 1) >> 1).min(4);
                let context = match lines {
                    0 if pos == 0 => 0,
                    0 => context + base_offset(log2_w, log2_h, row, col),
                    1 => context + 26 + 5 * col.min(2),
                    _ => context + 26 + 5 * row.min(2),
                };
                s.read::<4>(base + context * 5)
            };
            if level > 2 {
                let of = |i: usize| usize::from(near[i]);
                let sum = of(1)
                    + of(stride)
                    + match lines {
                        0 => of(stride + 1),
                        1 => of(2),
                        _ => of(2 * stride),
                    };
                let context = ((sum + 1) >> 1).min(6);
                let first = match lines {
                    0 => row < 2 && col < 2,
                    1 => col == 0,
                    _ => row == 0,
                };
                let context = match (pos, first) {
                    (0, _) => context,
                    (_, true) => context + 7,
                    _ => context + 14,
                };
                for _ in 0..4 {
                    let v = s.read::<4>(more + context * 5);
                    level += v;
                    if v < 3 {
                        break;
                    }
                }
            }
            levels[at] = level as u8;
        }

        let [dc_q, ac_q] = b.quantisers[p];
        let matrix = self
            .h
            .matrices
            .filter(|m| m[p] < 15 && tx_kind < 9 && !b.lossless)
            .map(|m| usize::from(m[p]) * 2 + kind);
        let shift = match log2_w + log2_h {
            _ if log2_w.max(log2_h) == 6 && log2_w.min(log2_h) >= 5 => 2,
            9.. => 1,
            _ => 0,
        };
        let limit = 1i32 << (7 + self.s.depth);
        let mut total = 0u32;
        let mut first = 0;
        for i in 0..count {
            let pos = position(i);
            let (row, col) = (pos >> cut_w, pos & (w - 1));
            let mut level = u32::from(levels[row * stride + col]);
            if level == 0 {
                continue;
            }
            let negative = if i == 0 {
                let context = match sign_sum {
                    0 => 0,
                    ..0 => 1,
                    _ => 2,
                };
                s.flag(t::DC_SIGN + (kind * 3 + context) * 3)
            } else {
                s.bit()
            };
            if level > 14 {
                let mut length = 0;
                while length < 32 && !s.bit() {
                    length += 1;
                }
                let v = (1u64 << length.min(31)) | u64::from(s.literal(length.min(31)));
                level = (v + 14) as u32 & 0xfffff;
            }
            if pos == 0 {
                first = if negative { 1 } else { 2 };
            }
            total = total.saturating_add(level);
            let mut q = if pos == 0 { dc_q } else { ac_q };
            if let Some(m) = matrix {
                q = (q * matrix_entry(m, cut_w, cut_h, row, col) + 16) >> 5;
            }
            let v = ((u64::from(level) * q as u64) & 0xffffff) as i32 >> shift;
            self.coefficients[pos] = if negative { -v } else { v }.clamp(-limit, limit - 1);
        }

        let plane = &mut self.planes[p];
        let out = &mut plane.data[y4 * 4 * plane.stride + x4 * 4..];
        if b.lossless {
            transform::lossless(&self.coefficients[..16], out, plane.stride, self.s.depth);
        } else {
            let block = transform::Block {
                coefficients: &self.coefficients[..w * h],
                log2_w: u32::from(log2_w),
                log2_h: u32::from(log2_h),
                kind: tx_kind,
                rows: bottom + 1,
                dc_only: count == 1,
                depth: self.s.depth,
            };
            transform::inverse(&block, out, plane.stride);
        }
        self.coefficients[..w * (bottom + 1)].fill(0);
        (total.min(63) as u8, first)
    }
}

/// Where contexts of a coefficient start, from its place.
fn base_offset(log2_w: u8, log2_h: u8, row: usize, col: usize) -> usize {
    match log2_w.cmp(&log2_h) {
        core::cmp::Ordering::Equal => match row + col {
            0..=1 => 1,
            2..=3 => 6,
            _ => 21,
        },
        core::cmp::Ordering::Less => match (row, row + col) {
            (0..=1, _) => 11,
            (_, 0..=3) => 6,
            _ => 21,
        },
        core::cmp::Ordering::Greater => match (col, row + col) {
            (0..=1, _) => 16,
            (_, 0..=3) => 6,
            _ => 21,
        },
    }
}

/// An entry of a quantiser matrix. Only two of each level are kept: the
/// others take some of their entries.
fn matrix_entry(m: usize, log2_w: usize, log2_h: usize, row: usize, col: usize) -> i32 {
    let entry = if log2_w == log2_h {
        let step = 5 - log2_w;
        let from = [0, 0, 1, 3][step];
        let (r, c) = ((row << step) + from, (col << step) + from);
        let (r, c) = (r.max(c), r.min(c));
        QM_SQUARE[m * 528 + r * (r + 1) / 2 + c]
    } else {
        let (short, long, x, y) = if log2_w < log2_h {
            (log2_w, log2_h, col, row)
        } else {
            (log2_h, log2_w, row, col)
        };
        let x = (x << (4 - short)) + usize::from(short == 2);
        let y = (y << (5 - long)) + usize::from(long == 3);
        QM_TALL[m * 512 + y * 16 + x]
    };
    i32::from(entry)
}

/// Orders the palette by how likely each colour is next to its neighbours,
/// and tells how alike they are.
fn colour_order(map: &[u8], at: usize, left: bool, above: bool) -> ([u8; 8], usize) {
    let mut scores = [0u8; 8];
    if left {
        scores[usize::from(map[at - 1])] += 2;
    }
    if above {
        scores[usize::from(map[at - 64])] += 2;
        if left {
            scores[usize::from(map[at - 65])] += 1;
        }
    }
    let mut order = [0, 1, 2, 3, 4, 5, 6, 7];
    let mut hash = 0;
    for (i, times) in [1, 2, 2].into_iter().enumerate() {
        let mut best = i;
        for j in i + 1..8 {
            if scores[j] > scores[best] {
                best = j;
            }
        }
        scores[i..=best].rotate_right(1);
        order[i..=best].rotate_right(1);
        hash += usize::from(scores[i]) * times;
    }
    (order, [0, 0, 0, 0, 0, 4, 3, 2, 1][hash.min(8)])
}

/// Gathers the samples around a block.
#[allow(clippy::too_many_arguments)]
fn edges(
    plane: &Plane,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    (above, left): (bool, bool),
    (right, below): (bool, bool),
    depth: u32,
) -> Edges {
    let mut e = Edges {
        above: [0; EDGE],
        left: [0; EDGE],
        have_above: above,
        have_left: left,
    };
    let middle = 1u16 << (depth - 1);
    let (stride, data) = (plane.stride, &plane.data);
    let at = y * stride + x;
    let first = CORNER + 1;
    let up = &mut e.above[first..first + w + h];
    if above {
        let seen = (if right { 2 * w } else { w })
            .min(plane.width - x)
            .min(w + h);
        let row = &data[at - stride..][..seen];
        up[..seen].copy_from_slice(row);
        up[seen..].fill(row[seen - 1]);
    } else {
        up.fill(if left { data[at - 1] } else { middle - 1 });
    }
    let side = &mut e.left[first..first + w + h];
    if left {
        let seen = (if below { 2 * h } else { h })
            .min(plane.height - y)
            .min(w + h);
        for (i, o) in side[..seen].iter_mut().enumerate() {
            *o = data[at - 1 + i * stride];
        }
        let last = side[seen - 1];
        side[seen..].fill(last);
    } else {
        side.fill(if above { data[at - stride] } else { middle + 1 });
    }
    let corner = match (above, left) {
        (true, true) => data[at - stride - 1],
        (true, false) => data[at - stride],
        (false, true) => data[at - 1],
        _ => middle,
    };
    e.above[CORNER] = corner;
    e.left[CORNER] = corner;
    e
}
