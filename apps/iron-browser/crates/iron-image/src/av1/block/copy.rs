//! Blocks copied from another part of the picture, which screenshots use
//! for repeated text and icons.

use super::{BLOCK_LOG2, Block, TX_BY_SIDES, TX_LOG2, Tile, index_of};
use crate::av1::tables as t;

/// Rows and columns of a displacement, in samples.
pub(super) type Vector = (i32, i32);

/// Transform kinds by symbol, for sets of 16, 12 and 2.
const SET16: [u8; 16] = [9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 4, 5, 3, 6, 7, 8];
const SET12: [u8; 12] = [9, 10, 11, 0, 1, 2, 4, 5, 3, 6, 7, 8];
const SET2: [u8; 2] = [9, 0];

/// Displacements of the neighbours, the most used first.
#[derive(Default)]
struct Candidates {
    list: [(Vector, usize); 8],
    count: usize,
}

impl Candidates {
    fn add(&mut self, vector: Vector, weight: usize) {
        for (v, w) in &mut self.list[..self.count] {
            if *v == vector {
                *w += weight;
                return;
            }
        }
        if let Some(free) = self.list.get_mut(self.count) {
            *free = (vector, weight);
            self.count += 1;
        }
    }
}

impl Tile<'_> {
    /// The displacement of a copied neighbour, if it is one.
    fn neighbour(&self, row: usize, col: usize) -> Option<Vector> {
        self.cell(row, col)
            .copied
            .then(|| self.vectors[row * self.h.cols + col])
    }

    fn inside(&self, row: isize, col: isize) -> Option<(usize, usize)> {
        let (row, col) = (usize::try_from(row).ok()?, usize::try_from(col).ok()?);
        (self.rows.contains(&row) && self.cols.contains(&col)).then_some((row, col))
    }

    /// Looks along the row `away` cells above, or the column to the left.
    fn scan(&self, b: &Block, found: &mut Candidates, away: isize, down: bool) {
        let (row, col) = (b.row as isize, b.col as isize);
        let (side, limit) = if down {
            (b.h4, self.h.rows - b.row)
        } else {
            (b.w4, self.h.cols - b.col)
        };
        let end = side.min(limit).min(16);
        let mut away = -away;
        let mut along = 0;
        let mut least = if side >= 16 { 4 } else { 1 };
        if away < -1 {
            let (own, other) = if down { (col, row) } else { (row, col) };
            away += own & 1;
            along = 1 - (other & 1);
            least = least.max(2);
        }
        let mut i = 0;
        while i < end {
            let at = along + i as isize;
            let place = if down {
                self.inside(row + at, col + away)
            } else {
                self.inside(row + away, col + at)
            };
            let Some((r, c)) = place else {
                break;
            };
            let (w, h) = BLOCK_LOG2[usize::from(self.cell(r, c).size)];
            let length = side.min(1 << if down { h } else { w }).max(least);
            if let Some(v) = self.neighbour(r, c) {
                found.add(v, length * 2);
            }
            i += length;
        }
    }

    fn point(&self, b: &Block, found: &mut Candidates, right: isize) {
        let place = self.inside(b.row as isize - 1, b.col as isize + right);
        if let Some((r, c)) = place
            && self.cell(r, c).done
            && let Some(v) = self.neighbour(r, c)
        {
            found.add(v, 4);
        }
    }

    /// Reads where to copy a block from.
    pub(super) fn vector(&mut self, b: &Block) -> Vector {
        let mut found = Candidates::default();
        self.scan(b, &mut found, 1, false);
        self.scan(b, &mut found, 1, true);
        if b.w4.max(b.h4) <= 16 {
            self.point(b, &mut found, b.w4 as isize);
        }
        let nearest = found.count;
        self.point(b, &mut found, -1);
        self.scan(b, &mut found, 3, false);
        self.scan(b, &mut found, 3, true);
        if b.h4 > 1 {
            self.scan(b, &mut found, 5, false);
        }
        if b.w4 > 1 {
            self.scan(b, &mut found, 5, true);
        }
        let count = found.count;
        found.list[..nearest].sort_by_key(|c| core::cmp::Reverse(c.1));
        found.list[nearest..count].sort_by_key(|c| core::cmp::Reverse(c.1));
        let clamp = |v: i32, at: usize, side: usize, whole: usize| {
            let (at, side, whole) = (at as i32 * 4, side as i32 * 4, whole as i32 * 4);
            v.clamp(-at - 16 - side, whole - at + 16)
        };
        let mut guess = (0, 0);
        for &(v, _) in &found.list[..count.min(2)] {
            if guess == (0, 0) {
                guess = (
                    clamp(v.0, b.row, b.h4, self.h.rows),
                    clamp(v.1, b.col, b.w4, self.h.cols),
                );
            }
        }
        if guess == (0, 0) {
            let side = if self.s.sb128 { 32 } else { 16 };
            guess = if b.row < self.rows.start + side {
                (0, -(side as i32 * 4 + 256))
            } else {
                (-(side as i32 * 4), 0)
            };
        }
        let joint = self.symbols.symbol(t::MV_JOINT, 4);
        if joint >= 2 {
            guess.0 += self.component(0);
        }
        if joint & 1 != 0 {
            guess.1 += self.component(1);
        }
        guess
    }

    fn component(&mut self, which: usize) -> i32 {
        let negative = self.symbols.flag(t::MV_SIGN + which * 3);
        let class = self.symbols.symbol(t::MV_CLASS + which * 12, 11);
        let size = if class == 0 {
            i32::from(self.symbols.flag(t::MV_CLASS0 + which * 3)) + 1
        } else {
            let mut v = 0;
            for i in 0..class {
                let bit = self.symbols.flag(t::MV_BIT + (which * 10 + i) * 3);
                v |= i32::from(bit) << i;
            }
            (1 << class) + v + 1
        };
        if negative { -size } else { size }
    }

    /// Copies the block from `from` rows and columns away. Halved colour may
    /// fall between samples, which are averaged.
    pub(super) fn copy(&mut self, b: &Block, from: Vector) {
        for p in 0..if b.chroma { 3 } else { 1 } {
            let (sx, sy) = self.sub(p);
            let (w, h) = ((b.w4 * 4 >> sx).max(4), (b.h4 * 4 >> sy).max(4));
            let (x, y) = ((b.col >> sx) * 4, (b.row >> sy) * 4);
            let (dx, dy) = ((from.1 >> sx) as isize, (from.0 >> sy) as isize);
            let half_x = usize::from(sx == 1 && from.1 & 1 != 0);
            let half_y = usize::from(sy == 1 && from.0 & 1 != 0);
            let plane = &mut self.planes[p];
            let stride = plane.stride;
            let place = |v: usize, d: isize, side: usize| {
                (v as isize + d).clamp(0, side as isize - 1) as usize
            };
            let mut lines = [[0u16; 129]; 129];
            for (i, line) in lines[..h + half_y].iter_mut().enumerate() {
                let row = place(y + i, dy, plane.height) * stride;
                for (j, o) in line[..w + half_x].iter_mut().enumerate() {
                    *o = plane.data[row + place(x + j, dx, plane.width)];
                }
            }
            let halves = (half_x + half_y) as u32;
            for i in 0..h {
                let out = &mut plane.data[(y + i) * stride + x..][..w];
                if halves == 0 {
                    out.copy_from_slice(&lines[i][..w]);
                    continue;
                }
                for (j, o) in out.iter_mut().enumerate() {
                    let mut sum = 0;
                    for line in &lines[i..=i + half_y] {
                        for &v in &line[j..=j + half_x] {
                            sum += u32::from(v);
                        }
                    }
                    *o = ((sum + (1 << (halves - 1))) >> halves) as u16;
                }
            }
        }
    }

    /// Reads how a copied block divides into transforms.
    pub(super) fn split(&mut self, b: &Block, row: usize, col: usize, tx: u8, depth: usize) {
        if row >= self.h.rows || col >= self.h.cols {
            return;
        }
        let (w, h) = TX_LOG2[usize::from(tx)];
        let (w4, h4) = (1usize << (w - 2), 1usize << (h - 2));
        let divided = tx != 0 && depth < 2 && {
            let above = self.width_above(b, row, col) < w;
            let left = self.height_left(b, row, col) < h;
            let (bw, bh) = BLOCK_LOG2[usize::from(b.size)];
            let most = usize::from((bw.max(bh) + 2).min(6));
            let context = usize::from(usize::from(w.max(h)) != most) * 3
                + (6 - most) * 6
                + usize::from(above)
                + usize::from(left);
            self.symbols.flag(t::TX_SPLIT + context * 3)
        };
        if divided {
            let (nw, nh) = (w - u8::from(w >= h), h - u8::from(h >= w));
            let smaller = TX_BY_SIDES[usize::from(nw)][usize::from(nh)];
            for i in (0..h4).step_by(1 << (nh - 2)) {
                for j in (0..w4).step_by(1 << (nw - 2)) {
                    self.split(b, row + i, col + j, smaller, depth + 1);
                }
            }
        } else {
            let right = (col + w4).min(self.h.cols);
            for r in row..(row + h4).min(self.h.rows) {
                for mi in &mut self.blocks[r * self.h.cols + col..r * self.h.cols + right] {
                    mi.tx = tx;
                }
            }
        }
    }

    /// Logarithm of the width of the transform above a cell.
    pub(super) fn width_above(&self, b: &Block, row: usize, col: usize) -> u8 {
        if row == b.row && !b.above {
            return 6;
        }
        let mi = self.cell(row - 1, col);
        if row == b.row && mi.skip && mi.copied {
            return BLOCK_LOG2[usize::from(mi.size)].0 + 2;
        }
        TX_LOG2[usize::from(mi.tx)].0
    }

    pub(super) fn height_left(&self, b: &Block, row: usize, col: usize) -> u8 {
        if col == b.col && !b.left {
            return 6;
        }
        let mi = self.cell(row, col - 1);
        if col == b.col && mi.skip && mi.copied {
            return BLOCK_LOG2[usize::from(mi.size)].1 + 2;
        }
        TX_LOG2[usize::from(mi.tx)].1
    }

    /// Completes `w` by `h` cells of luma with the transforms chosen.
    pub(super) fn tree(&mut self, b: &mut Block, x4: usize, y4: usize, w: usize, h: usize) {
        if b.row + y4 >= self.h.rows || b.col + x4 >= self.h.cols {
            return;
        }
        let tx = self.cell(b.row + y4, b.col + x4).tx;
        let (tw, th) = TX_LOG2[usize::from(tx)];
        if w <= 1 << (tw - 2) && h <= 1 << (th - 2) {
            let size = index_of(&TX_LOG2, w.ilog2() as u8 + 2, h.ilog2() as u8 + 2);
            self.transform_block(b, 0, size, x4, y4);
            return;
        }
        let (nw, nh) = (
            if w >= h { w / 2 } else { w },
            if h >= w { h / 2 } else { h },
        );
        for y in (0..h).step_by(nh) {
            for x in (0..w).step_by(nw) {
                self.tree(b, x4 + x, y4 + y, nw, nh);
            }
        }
    }

    /// The kind of a luma transform, by the logarithms of its shorter and
    /// longer side less two.
    pub(super) fn copied_kind(&mut self, b: &Block, small: u8, large: u8) -> u8 {
        if large > 3 || self.h.quantiser_index(usize::from(b.segment), None) == 0 {
            return 0;
        }
        let small = usize::from(small);
        if self.h.reduced_tx || large == 3 {
            SET2[self.symbols.symbol(t::INTER_TX3 + small * 3, 2)]
        } else if small == 2 {
            SET12[self.symbols.symbol(t::INTER_TX2, 12)]
        } else {
            SET16[self.symbols.symbol(t::INTER_TX1 + small * 17, 16)]
        }
    }

    /// Notes the kind of a luma transform for the colour over it.
    pub(super) fn keep_kind(
        &mut self,
        b: &Block,
        kind: u8,
        x4: usize,
        y4: usize,
        w4: usize,
        h4: usize,
    ) {
        for line in &mut self.kinds[y4 - b.row..][..h4] {
            line[x4 - b.col..][..w4].fill(kind);
        }
    }

    /// Whether colour of a copied block may use the kind of its luma.
    pub(super) fn allowed(&self, kind: u8, small: u8, large: u8) -> bool {
        if large > 3 {
            kind == 0
        } else if self.h.reduced_tx || large == 3 {
            kind == 0 || kind == 9
        } else {
            small < 2 || kind < 12
        }
    }
}
