//! Tile decoding (specification sections 6.4 and 6.5): block modes, motion
//! vector prediction and residual tokens.

use alloc::vec::Vec;

use crate::Error;
use crate::entropy::*;
use crate::header::{ALT_Q, Header, REF_FRAME, SKIP, Segmentation};
use crate::predict::{self, Picture};
use crate::probs::*;
use crate::tables::*;
use crate::transform;

pub(crate) type Mv = [i32; 2];

const BLOCK_8X8: usize = 3;
const BLOCK_64X64: usize = 12;
const NEARESTMV: u8 = 10;
const NEARMV: u8 = 11;
const ZEROMV: u8 = 12;
const NEWMV: u8 = 13;

/// What is kept of a block, one per 8x8 of the frame.
#[derive(Clone, Copy, Default)]
pub(crate) struct Mi {
    pub size: u8,
    pub skip: bool,
    pub tx: u8,
    pub y_mode: u8,
    pub sub_modes: [u8; 4],
    pub segment: u8,
    /// 0 is intra, -1 is none.
    pub refs: [i8; 2],
    pub filter: u8,
    pub mvs: [[Mv; 4]; 2],
}

/// Read-only data of the frame being decoded.
pub(crate) struct Params<'a> {
    pub h: &'a Header,
    pub c: &'a Compressed,
    pub seg: &'a Segmentation,
    pub probs: &'a Probs,
    /// Last, golden and altref pictures.
    pub refs: [Option<&'a Picture>; 3],
    /// Blocks of the previous frame, when they predict motion vectors.
    pub prev: Option<&'a [Mi]>,
    pub prev_segments: &'a [u8],
    pub mi_rows: usize,
    pub mi_cols: usize,
}

/// What tiles write.
pub(crate) struct Output {
    pub grid: Vec<Mi>,
    pub picture: Picture,
    pub counts: alloc::boxed::Box<Counts>,
    above_nonzero: [Vec<u8>; 3],
    above_partition: Vec<u8>,
    above_seg_pred: Vec<u8>,
}

impl Output {
    pub fn new(picture: Picture, mi_rows: usize, mi_cols: usize) -> Self {
        let aligned = mi_cols.next_multiple_of(8);
        Self {
            grid: alloc::vec![Mi::default(); mi_rows * mi_cols],
            picture,
            counts: Default::default(),
            above_nonzero: core::array::from_fn(|_| alloc::vec![0; aligned * 2]),
            above_partition: alloc::vec![0; aligned],
            above_seg_pred: alloc::vec![0; aligned],
        }
    }
}

struct Tile<'a, 'f> {
    f: &'a Params<'f>,
    out: &'a mut Output,
    d: Bool<'f>,
    col_start: usize,
    col_end: usize,
    left_nonzero: [[u8; 16]; 3],
    left_partition: [u8; 8],
    left_seg_pred: [u8; 8],
    row: usize,
    col: usize,
    b: Mi,
    uv_mode: u8,
    above: Option<Mi>,
    left: Option<Mi>,
    token_cache: [u8; 1024],
    coefs: [i32; 1024],
}

/// Decodes every tile of a frame from `data`.
pub(crate) fn decode<'f>(
    f: &Params<'f>,
    out: &mut Output,
    mut data: &'f [u8],
) -> Result<(), Error> {
    let h = f.h;
    let offset =
        |tile: usize, mis: usize, log2: u32| (((tile * mis.div_ceil(8)) >> log2) * 8).min(mis);
    let (rows, cols) = (1 << h.tile_rows_log2, 1 << h.tile_cols_log2);
    for tile_row in 0..rows {
        for tile_col in 0..cols {
            let tile = if tile_row == rows - 1 && tile_col == cols - 1 {
                data
            } else {
                let (size, rest) = data.split_first_chunk::<4>().ok_or(Error::Truncated)?;
                let size = u32::from_be_bytes(*size) as usize;
                let (tile, rest) = rest.split_at_checked(size).ok_or(Error::Truncated)?;
                data = rest;
                tile
            };
            let mut t = Tile {
                f,
                out: &mut *out,
                d: Bool::new(tile)?,
                col_start: offset(tile_col, f.mi_cols, h.tile_cols_log2),
                col_end: offset(tile_col + 1, f.mi_cols, h.tile_cols_log2),
                left_nonzero: [[0; 16]; 3],
                left_partition: [0; 8],
                left_seg_pred: [0; 8],
                row: 0,
                col: 0,
                b: Mi::default(),
                uv_mode: 0,
                above: None,
                left: None,
                token_cache: [0; 1024],
                coefs: [0; 1024],
            };
            let end = offset(tile_row + 1, f.mi_rows, h.tile_rows_log2);
            for row in (offset(tile_row, f.mi_rows, h.tile_rows_log2)..end).step_by(8) {
                t.left_nonzero = [[0; 16]; 3];
                t.left_partition = [0; 8];
                t.left_seg_pred = [0; 8];
                for col in (t.col_start..t.col_end).step_by(8) {
                    t.partition(row, col, BLOCK_64X64)?;
                }
            }
        }
    }
    Ok(())
}

fn use_hp(mv: Mv) -> bool {
    (mv[0].abs() >> 3) < 8 && (mv[1].abs() >> 3) < 8
}

/// The up to two candidate motion vectors found for a reference frame.
#[derive(Default)]
struct Candidates {
    list: [Mv; 2],
    count: usize,
}

impl Candidates {
    fn add(&mut self, mv: Mv) {
        if self.count < 2 && (self.count == 0 || mv != self.list[0]) {
            self.list[self.count] = mv;
            self.count += 1;
        }
    }

    fn same_frame(&mut self, mi: &Mi, frame: i8) {
        if let Some(j) = (0..2).find(|&j| mi.refs[j] == frame) {
            self.add(mi.mvs[j][3]);
        }
    }

    fn other_frames(&mut self, mi: &Mi, frame: i8, bias: [bool; 4]) {
        let same = mi.mvs[0][3] == mi.mvs[1][3];
        for j in 0..2 {
            let other = mi.refs[j];
            if other > 0 && other != frame && (j == 0 || !same) {
                let mut mv = mi.mvs[j][3];
                if bias[other as usize] != bias[frame as usize] {
                    mv = [-mv[0], -mv[1]];
                }
                self.add(mv);
            }
        }
    }
}

impl Tile<'_, '_> {
    fn partition(&mut self, r: usize, c: usize, size: usize) -> Result<(), Error> {
        let f = self.f;
        if r >= f.mi_rows || c >= f.mi_cols {
            return Ok(());
        }
        let num = usize::from(NUM_8X8_BLOCKS_WIDE_LOOKUP[size]);
        let half = num >> 1;
        let has_rows = r + half < f.mi_rows;
        let has_cols = c + half < f.mi_cols;
        let bsl = usize::from(MI_WIDTH_LOG2_LOOKUP[size]);
        let bit = 1 << (3 - bsl);
        let above = self.out.above_partition[c..c + num]
            .iter()
            .fold(0, |v, &x| v | x);
        let left = self.left_partition[r & 7..(r & 7) + num]
            .iter()
            .fold(0, |v, &x| v | x);
        let ctx = bsl * 4 + usize::from(left & bit != 0) * 2 + usize::from(above & bit != 0);
        let probs = if f.h.intra() {
            &KF_PARTITION_PROBS[ctx]
        } else {
            &f.probs.partition[ctx]
        };
        let partition = if has_rows && has_cols {
            self.d.tree(&PARTITION_TREE, probs)
        } else if has_cols {
            1 + 2 * u8::from(self.d.read(probs[1]))
        } else if has_rows {
            2 + u8::from(self.d.read(probs[2]))
        } else {
            3
        };
        self.out.counts.partition[ctx][usize::from(partition)] += 1;
        let sub = usize::from(SUBSIZE_LOOKUP[usize::from(partition)][size]);
        if sub < BLOCK_8X8 || partition == 0 {
            self.block(r, c, sub)?;
        } else if partition == 1 {
            self.block(r, c, sub)?;
            if has_rows {
                self.block(r + half, c, sub)?;
            }
        } else if partition == 2 {
            self.block(r, c, sub)?;
            if has_cols {
                self.block(r, c + half, sub)?;
            }
        } else {
            for (dr, dc) in [(0, 0), (0, half), (half, 0), (half, half)] {
                self.partition(r + dr, c + dc, sub)?;
            }
        }
        if size == BLOCK_8X8 || partition != 3 {
            self.out.above_partition[c..c + num].fill(15 >> B_WIDTH_LOG2_LOOKUP[sub]);
            self.left_partition[r & 7..(r & 7) + num].fill(15 >> B_HEIGHT_LOG2_LOOKUP[sub]);
        }
        Ok(())
    }

    fn block(&mut self, r: usize, c: usize, size: usize) -> Result<(), Error> {
        let cols = self.f.mi_cols;
        self.row = r;
        self.col = c;
        self.above = (r > 0).then(|| self.out.grid[(r - 1) * cols + c]);
        self.left = (c > self.col_start).then(|| self.out.grid[r * cols + c - 1]);
        self.b = Mi {
            size: size as u8,
            refs: [0, -1],
            ..Mi::default()
        };
        if self.f.h.intra() {
            self.intra_frame_modes();
        } else {
            self.inter_frame_modes()?;
        }
        let coded = self.residual()?;
        if self.b.refs[0] > 0 && size >= BLOCK_8X8 && !coded {
            self.b.skip = true;
        }
        let high = usize::from(NUM_8X8_BLOCKS_HIGH_LOOKUP[size]).min(self.f.mi_rows - r);
        let wide = usize::from(NUM_8X8_BLOCKS_WIDE_LOOKUP[size]).min(cols - c);
        for row in r..r + high {
            self.out.grid[row * cols + c..][..wide].fill(self.b);
        }
        Ok(())
    }

    // ----- Mode information -----

    fn intra_frame_modes(&mut self) {
        if self.f.seg.enabled && self.f.seg.update_map {
            self.b.segment = self.d.tree(&SEGMENT_TREE, &self.f.seg.tree_probs);
        }
        self.read_skip();
        self.read_tx_size(true);
        let size = usize::from(self.b.size);
        let wide = usize::from(NUM_4X4_BLOCKS_WIDE_LOOKUP[size]).min(2);
        let high = usize::from(NUM_4X4_BLOCKS_HIGH_LOOKUP[size]).min(2);
        for idy in (0..2).step_by(high) {
            for idx in (0..2).step_by(wide) {
                let above = if idy > 0 {
                    self.b.sub_modes[idx]
                } else {
                    self.above.map_or(0, |a| a.sub_modes[2 + idx])
                };
                let left = if idx > 0 {
                    self.b.sub_modes[idy * 2]
                } else {
                    self.left.map_or(0, |l| l.sub_modes[1 + idy * 2])
                };
                let probs = &KF_Y_MODE_PROBS[usize::from(above)][usize::from(left)];
                let mode = self.d.tree(&INTRA_MODE_TREE, probs);
                for y in idy..idy + high {
                    self.b.sub_modes[y * 2 + idx..][..wide].fill(mode);
                }
                self.b.y_mode = mode;
            }
        }
        let probs = &KF_UV_MODE_PROBS[usize::from(self.b.y_mode)];
        self.uv_mode = self.d.tree(&INTRA_MODE_TREE, probs);
    }

    fn inter_frame_modes(&mut self) -> Result<(), Error> {
        self.inter_segment_id();
        self.read_skip();
        let inter = self.read_is_inter();
        self.read_tx_size(!self.b.skip || !inter);
        if inter {
            self.inter_block_modes()
        } else {
            self.intra_block_modes();
            Ok(())
        }
    }

    fn inter_segment_id(&mut self) {
        let seg = self.f.seg;
        if !seg.enabled {
            return;
        }
        let size = usize::from(self.b.size);
        let wide = usize::from(NUM_8X8_BLOCKS_WIDE_LOOKUP[size]);
        let high = usize::from(NUM_8X8_BLOCKS_HIGH_LOOKUP[size]);
        let mut predicted = 7;
        for row in self.row..(self.row + high).min(self.f.mi_rows) {
            let cols = self.f.mi_cols;
            let line = &self.f.prev_segments[row * cols..][self.col..(self.col + wide).min(cols)];
            predicted = line.iter().fold(predicted, |a, &b| a.min(b));
        }
        self.b.segment = if !seg.update_map {
            predicted
        } else if !seg.temporal_update {
            self.d.tree(&SEGMENT_TREE, &seg.tree_probs)
        } else {
            let r = self.row & 7;
            let ctx = self.left_seg_pred[r] + self.out.above_seg_pred[self.col];
            let hit = self.d.read(seg.pred_probs[usize::from(ctx.min(2))]);
            let id = if hit {
                predicted
            } else {
                self.d.tree(&SEGMENT_TREE, &seg.tree_probs)
            };
            let end = (self.col + wide).min(self.out.above_seg_pred.len());
            self.out.above_seg_pred[self.col..end].fill(u8::from(hit));
            self.left_seg_pred[r..(r + high).min(8)].fill(u8::from(hit));
            id
        };
    }

    fn read_skip(&mut self) {
        if self.f.seg.feature(self.b.segment, SKIP).is_some() {
            self.b.skip = true;
            return;
        }
        let ctx = usize::from(self.above.is_some_and(|a| a.skip))
            + usize::from(self.left.is_some_and(|l| l.skip));
        self.b.skip = self.d.read(self.f.probs.skip[ctx]);
        self.out.counts.skip[ctx][usize::from(self.b.skip)] += 1;
    }

    fn read_is_inter(&mut self) -> bool {
        if let Some(frame) = self.f.seg.feature(self.b.segment, REF_FRAME) {
            return frame != 0;
        }
        let above = self.above.map(|a| a.refs[0] <= 0);
        let left = self.left.map(|l| l.refs[0] <= 0);
        let ctx = match (above, left) {
            (Some(a), Some(l)) => {
                if a && l {
                    3
                } else {
                    usize::from(a || l)
                }
            }
            (Some(x), None) | (None, Some(x)) => 2 * usize::from(x),
            (None, None) => 0,
        };
        let inter = self.d.read(self.f.probs.is_inter[ctx]);
        self.out.counts.is_inter[ctx][usize::from(inter)] += 1;
        inter
    }

    fn read_tx_size(&mut self, allow_select: bool) {
        let size = usize::from(self.b.size);
        let max = MAX_TXSIZE_LOOKUP[size];
        let mode = self.f.c.tx_mode;
        if !(allow_select && mode == TX_MODE_SELECT && size >= BLOCK_8X8) {
            self.b.tx = max.min(TX_MODE_TO_BIGGEST_TX_SIZE[usize::from(mode)]);
            return;
        }
        let tx_of = |m: Option<Mi>| m.filter(|m| !m.skip).map_or(max, |m| m.tx);
        let mut above = tx_of(self.above);
        let mut left = tx_of(self.left);
        if self.left.is_none() {
            left = above;
        }
        if self.above.is_none() {
            above = left;
        }
        let ctx = usize::from(above + left > max);
        let max = usize::from(max);
        let probs = &self.f.probs.tx[max][ctx];
        self.b.tx = self.d.tree(&TX_SIZE_TREE[max - 1], probs);
        self.out.counts.tx_size[max][ctx][usize::from(self.b.tx)] += 1;
    }

    /// An intra mode of a block in an inter frame.
    fn read_intra_mode(&mut self, ctx: usize) -> u8 {
        let mode = self.d.tree(&INTRA_MODE_TREE, &self.f.probs.y_mode[ctx]);
        self.out.counts.intra_mode[ctx][usize::from(mode)] += 1;
        mode
    }

    fn intra_block_modes(&mut self) {
        let size = usize::from(self.b.size);
        if size >= BLOCK_8X8 {
            let mode = self.read_intra_mode(usize::from(SIZE_GROUP_LOOKUP[size]));
            self.b.y_mode = mode;
            self.b.sub_modes = [mode; 4];
        } else {
            let wide = usize::from(NUM_4X4_BLOCKS_WIDE_LOOKUP[size]);
            let high = usize::from(NUM_4X4_BLOCKS_HIGH_LOOKUP[size]);
            for idy in (0..2).step_by(high) {
                for idx in (0..2).step_by(wide) {
                    let mode = self.read_intra_mode(0);
                    for y in idy..idy + high {
                        self.b.sub_modes[y * 2 + idx..][..wide].fill(mode);
                    }
                    self.b.y_mode = mode;
                }
            }
        }
        let ctx = usize::from(self.b.y_mode);
        self.uv_mode = self.d.tree(&INTRA_MODE_TREE, &self.f.probs.uv_mode[ctx]);
        self.out.counts.uv_mode[ctx][usize::from(self.uv_mode)] += 1;
    }

    fn inter_block_modes(&mut self) -> Result<(), Error> {
        let f = self.f;
        self.read_ref_frames();
        let compound = self.b.refs[1] > 0;
        let lists = 1 + usize::from(compound);
        let mut nearest = [[0; 2]; 2];
        let mut near = [[0; 2]; 2];
        let mut best = [[0; 2]; 2];
        let mut context = 0;
        for j in 0..lists {
            let frame = self.b.refs[j];
            if !(1..=3).contains(&frame) || f.refs[frame as usize - 1].is_none() {
                return Err(Error::Corrupt);
            }
            let (mut list, ctx) = self.find_mv_refs(frame, -1);
            if j == 0 {
                context = ctx;
            }
            for mv in &mut list {
                if !f.h.high_precision || !use_hp(*mv) {
                    for v in mv.iter_mut() {
                        if *v & 1 != 0 {
                            *v -= v.signum();
                        }
                    }
                }
                *mv = self.clamp_mv(*mv, (160 - 4) << 3);
            }
            (nearest[j], near[j], best[j]) = (list[0], list[1], list[0]);
        }
        let size = usize::from(self.b.size);
        let skipped = f.seg.feature(self.b.segment, SKIP).is_some();
        if skipped {
            if size < BLOCK_8X8 {
                return Err(Error::Corrupt);
            }
            self.b.y_mode = ZEROMV;
        } else if size >= BLOCK_8X8 {
            self.b.y_mode = self.read_inter_mode(context);
        }
        self.b.filter = f.h.interp_filter;
        if f.h.interp_filter == 4 {
            let of = |m: Option<Mi>| m.filter(|m| m.refs[0] > 0).map_or(3, |m| m.filter);
            let (left, above) = (of(self.left), of(self.above));
            let ctx = usize::from(if left == above || above == 3 {
                left
            } else if left == 3 {
                above
            } else {
                3
            });
            self.b.filter = self
                .d
                .tree(&INTERP_FILTER_TREE, &f.probs.interp_filter[ctx]);
            self.out.counts.interp_filter[ctx][usize::from(self.b.filter)] += 1;
        }
        if size >= BLOCK_8X8 {
            let mvs = self.assign_mv(lists, nearest, near, best)?;
            for j in 0..lists {
                self.b.mvs[j] = [mvs[j]; 4];
            }
            return Ok(());
        }
        let wide = usize::from(NUM_4X4_BLOCKS_WIDE_LOOKUP[size]);
        let high = usize::from(NUM_4X4_BLOCKS_HIGH_LOOKUP[size]);
        for idy in (0..2).step_by(high) {
            for idx in (0..2).step_by(wide) {
                let block = idy * 2 + idx;
                self.b.y_mode = self.read_inter_mode(context);
                if self.b.y_mode == NEARESTMV || self.b.y_mode == NEARMV {
                    for j in 0..lists {
                        (nearest[j], near[j]) = self.sub8x8_mvs(j, block);
                    }
                }
                let mvs = self.assign_mv(lists, nearest, near, best)?;
                for y in idy..idy + high {
                    for x in idx..idx + wide {
                        for j in 0..lists {
                            self.b.mvs[j][y * 2 + x] = mvs[j];
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn read_inter_mode(&mut self, ctx: usize) -> u8 {
        let mode = self.d.tree(&INTER_MODE_TREE, &self.f.probs.inter_mode[ctx]);
        self.out.counts.inter_mode[ctx][usize::from(mode)] += 1;
        NEARESTMV + mode
    }

    fn sub8x8_mvs(&mut self, list: usize, block: usize) -> (Mv, Mv) {
        let (found, _) = self.find_mv_refs(self.b.refs[list], block as i32);
        let done = &self.b.mvs[list];
        let mut picked = Candidates::default();
        let mut mvs = [[0; 2]; 2];
        let mut n = 0;
        match block {
            0 => {
                mvs = found;
                n = 2;
            }
            1 | 2 => {
                mvs[0] = done[0];
                n = 1;
            }
            _ => {
                picked.add(done[2]);
                picked.add(done[1]);
                picked.add(done[0]);
                mvs = picked.list;
                n += picked.count;
            }
        }
        for mv in found {
            if n < 2 && mv != mvs[0] {
                mvs[n] = mv;
                n += 1;
            }
        }
        if n < 2 {
            mvs[n] = [0; 2];
        }
        (mvs[0], mvs[1])
    }

    fn assign_mv(
        &mut self,
        lists: usize,
        nearest: [Mv; 2],
        near: [Mv; 2],
        best: [Mv; 2],
    ) -> Result<[Mv; 2], Error> {
        let mut mvs = [[0; 2]; 2];
        for i in 0..lists {
            mvs[i] = match self.b.y_mode {
                NEWMV => self.read_mv(best[i])?,
                NEARESTMV => nearest[i],
                NEARMV => near[i],
                _ => [0; 2],
            };
        }
        Ok(mvs)
    }

    fn read_mv(&mut self, best: Mv) -> Result<Mv, Error> {
        let hp = self.f.h.high_precision && use_hp(best);
        let joint = self.d.tree(&MV_JOINT_TREE, &self.f.probs.mv_joint);
        self.out.counts.mv_joint[usize::from(joint)] += 1;
        let mut mv = best;
        if joint >= 2 {
            mv[0] += self.read_mv_component(0, hp);
        }
        if joint & 1 != 0 {
            mv[1] += self.read_mv_component(1, hp);
        }
        if mv.iter().any(|v| v.abs() >= 1 << 14) {
            return Err(Error::Corrupt);
        }
        Ok(mv)
    }

    fn read_mv_component(&mut self, comp: usize, use_hp: bool) -> i32 {
        let p = self.f.probs;
        let d = &mut self.d;
        let counts = &mut self.out.counts;
        let sign = d.read(p.mv_sign[comp]);
        counts.mv_sign[comp][usize::from(sign)] += 1;
        let class = usize::from(d.tree(&MV_CLASS_TREE, &p.mv_class[comp]));
        counts.mv_class[comp][class] += 1;
        let (base, offset, fr, hp);
        if class == 0 {
            let bit = usize::from(d.read(p.mv_class0_bit[comp]));
            counts.mv_class0_bit[comp][bit] += 1;
            fr = usize::from(d.tree(&MV_FR_TREE, &p.mv_class0_fr[comp][bit]));
            counts.mv_class0_fr[comp][bit][fr] += 1;
            hp = !use_hp || d.read(p.mv_class0_hp[comp]);
            counts.mv_class0_hp[comp][usize::from(hp)] += 1;
            (base, offset) = (0, bit as i32);
        } else {
            let mut bits = 0;
            for i in 0..class {
                let bit = d.read(p.mv_bits[comp][i]);
                counts.mv_bits[comp][i][usize::from(bit)] += 1;
                bits |= i32::from(bit) << i;
            }
            fr = usize::from(d.tree(&MV_FR_TREE, &p.mv_fr[comp]));
            counts.mv_fr[comp][fr] += 1;
            hp = !use_hp || d.read(p.mv_hp[comp]);
            counts.mv_hp[comp][usize::from(hp)] += 1;
            (base, offset) = (8 << class, bits);
        }
        let magnitude = base + ((offset << 3) | (fr as i32) << 1 | i32::from(hp)) + 1;
        if sign { -magnitude } else { magnitude }
    }

    fn read_ref_frames(&mut self) {
        let f = self.f;
        if let Some(frame) = f.seg.feature(self.b.segment, REF_FRAME) {
            self.b.refs = [frame.clamp(0, 3) as i8, -1];
            return;
        }
        let compound = match f.c.reference_mode {
            REFERENCE_MODE_SELECT => {
                let ctx = self.comp_mode_context();
                let bit = self.d.read(f.probs.comp_mode[ctx]);
                self.out.counts.comp_mode[ctx][usize::from(bit)] += 1;
                bit
            }
            mode => mode == COMPOUND_REFERENCE,
        };
        if compound {
            let idx = usize::from(f.h.sign_bias[f.c.comp_fixed as usize]);
            let ctx = self.comp_ref_context();
            let bit = usize::from(self.d.read(f.probs.comp_ref[ctx]));
            self.out.counts.comp_ref[ctx][bit] += 1;
            self.b.refs[idx] = f.c.comp_fixed;
            self.b.refs[1 - idx] = f.c.comp_var[bit];
        } else {
            let ctx = self.single_ref_context1();
            let first = self.d.read(f.probs.single_ref[ctx][0]);
            self.out.counts.single_ref[ctx][0][usize::from(first)] += 1;
            let mut frame = 1;
            if first {
                let ctx = self.single_ref_context2();
                let second = self.d.read(f.probs.single_ref[ctx][1]);
                self.out.counts.single_ref[ctx][1][usize::from(second)] += 1;
                frame = 2 + i8::from(second);
            }
            self.b.refs = [frame, -1];
        }
    }

    // ----- Contexts of the reference frame syntax (section 9.3.2) -----

    fn comp_mode_context(&self) -> usize {
        let fixed = self.f.c.comp_fixed;
        let single = |m: &Mi| m.refs[1] <= 0;
        let is_fixed = |m: &Mi| m.refs[0] == fixed;
        let intra = |m: &Mi| m.refs[0] <= 0;
        match (&self.above, &self.left) {
            (Some(a), Some(l)) => match (single(a), single(l)) {
                (true, true) => usize::from(is_fixed(a) ^ is_fixed(l)),
                (true, false) => 2 + usize::from(is_fixed(a) || intra(a)),
                (false, true) => 2 + usize::from(is_fixed(l) || intra(l)),
                (false, false) => 4,
            },
            (Some(x), None) | (None, Some(x)) => {
                if single(x) {
                    usize::from(is_fixed(x))
                } else {
                    3
                }
            }
            (None, None) => 1,
        }
    }

    fn comp_ref_context(&self) -> usize {
        let c = self.f.c;
        let var_idx = 1 - usize::from(self.f.h.sign_bias[c.comp_fixed as usize]);
        let [var0, var1] = c.comp_var;
        let single = |m: &Mi| m.refs[1] <= 0;
        let intra = |m: &Mi| m.refs[0] <= 0;
        // The variable reference of a block.
        let var = |m: &Mi| m.refs[if single(m) { 0 } else { var_idx }];
        match (&self.above, &self.left) {
            (Some(a), Some(l)) => {
                if intra(a) && intra(l) {
                    2
                } else if intra(a) || intra(l) {
                    1 + 2 * usize::from(var(if intra(l) { a } else { l }) != var1)
                } else {
                    let (vrfa, vrfl) = (var(a), var(l));
                    if vrfa == vrfl && var1 == vrfa {
                        0
                    } else if single(l) && single(a) {
                        if (vrfa == c.comp_fixed && vrfl == var0)
                            || (vrfl == c.comp_fixed && vrfa == var0)
                        {
                            4
                        } else if vrfa == vrfl {
                            3
                        } else {
                            1
                        }
                    } else if single(l) || single(a) {
                        let vrfc = if single(l) { vrfa } else { vrfl };
                        let rfs = if single(a) { vrfa } else { vrfl };
                        if vrfc == var1 && rfs != var1 {
                            1
                        } else if rfs == var1 && vrfc != var1 {
                            2
                        } else {
                            4
                        }
                    } else if vrfa == vrfl {
                        4
                    } else {
                        2
                    }
                }
            }
            (Some(x), None) | (None, Some(x)) => {
                if intra(x) {
                    2
                } else if single(x) {
                    3 * usize::from(var(x) != var1)
                } else {
                    4 * usize::from(var(x) != var1)
                }
            }
            (None, None) => 2,
        }
    }

    fn single_ref_context1(&self) -> usize {
        let single = |m: &Mi| m.refs[1] <= 0;
        let intra = |m: &Mi| m.refs[0] <= 0;
        let has_last = |m: &Mi| m.refs[0] == 1 || m.refs[1] == 1;
        let alone = |m: &Mi| {
            if single(m) {
                4 * usize::from(m.refs[0] == 1)
            } else {
                1 + usize::from(has_last(m))
            }
        };
        match (&self.above, &self.left) {
            (Some(a), Some(l)) => match (intra(a), intra(l)) {
                (true, true) => 2,
                (false, true) => alone(a),
                (true, false) => alone(l),
                (false, false) => match (single(a), single(l)) {
                    (true, true) => {
                        2 * usize::from(a.refs[0] == 1) + 2 * usize::from(l.refs[0] == 1)
                    }
                    (false, false) => 1 + usize::from(has_last(a) || has_last(l)),
                    (above_single, _) => {
                        let (one, two) = if above_single { (a, l) } else { (l, a) };
                        if one.refs[0] == 1 {
                            3 + usize::from(has_last(two))
                        } else {
                            usize::from(has_last(two))
                        }
                    }
                },
            },
            (Some(x), None) | (None, Some(x)) => {
                if intra(x) {
                    2
                } else {
                    alone(x)
                }
            }
            (None, None) => 2,
        }
    }

    fn single_ref_context2(&self) -> usize {
        let single = |m: &Mi| m.refs[1] <= 0;
        let intra = |m: &Mi| m.refs[0] <= 0;
        let has_golden = |m: &Mi| m.refs[0] == 2 || m.refs[1] == 2;
        match (&self.above, &self.left) {
            (Some(a), Some(l)) => match (intra(a), intra(l)) {
                (true, true) => 2,
                (false, true) | (true, false) => {
                    let x = if intra(l) { a } else { l };
                    if !single(x) {
                        1 + 2 * usize::from(has_golden(x))
                    } else if x.refs[0] == 1 {
                        3
                    } else {
                        4 * usize::from(x.refs[0] == 2)
                    }
                }
                (false, false) => match (single(a), single(l)) {
                    (true, true) => match (a.refs[0], l.refs[0]) {
                        (1, 1) => 3,
                        (1, other) | (other, 1) => 4 * usize::from(other == 2),
                        (x, y) => 2 * usize::from(x == 2) + 2 * usize::from(y == 2),
                    },
                    (false, false) => {
                        if a.refs == l.refs {
                            3 * usize::from(has_golden(a))
                        } else {
                            2
                        }
                    }
                    (above_single, _) => {
                        let (one, two) = if above_single { (a, l) } else { (l, a) };
                        match one.refs[0] {
                            2 => 3 + usize::from(has_golden(two)),
                            3 => usize::from(has_golden(two)),
                            _ => 1 + 2 * usize::from(has_golden(two)),
                        }
                    }
                },
            },
            (Some(x), None) | (None, Some(x)) => {
                if intra(x) || (x.refs[0] == 1 && single(x)) {
                    2
                } else if single(x) {
                    4 * usize::from(x.refs[0] == 2)
                } else {
                    3 * usize::from(has_golden(x))
                }
            }
            (None, None) => 2,
        }
    }

    // ----- Motion vector prediction (section 6.5) -----

    fn clamp_mv(&self, mv: Mv, border: i32) -> Mv {
        let size = usize::from(self.b.size);
        let high = i32::from(NUM_8X8_BLOCKS_HIGH_LOOKUP[size]);
        let wide = i32::from(NUM_8X8_BLOCKS_WIDE_LOOKUP[size]);
        let (row, col) = (self.row as i32, self.col as i32);
        let (rows, cols) = (self.f.mi_rows as i32, self.f.mi_cols as i32);
        [
            mv[0].clamp(-row * 64 - border, (rows - high - row) * 64 + border),
            mv[1].clamp(-col * 64 - border, (cols - wide - col) * 64 + border),
        ]
    }

    /// The candidates for `frame` and the context of the inter mode.
    fn find_mv_refs(&self, frame: i8, block: i32) -> ([Mv; 2], usize) {
        let f = self.f;
        let search = &MV_REF_BLOCKS[usize::from(self.b.size)];
        let inside = |offset: [i8; 2]| {
            let r = self.row as i32 + i32::from(offset[0]);
            let c = self.col as i32 + i32::from(offset[1]);
            (r >= 0
                && r < f.mi_rows as i32
                && c >= self.col_start as i32
                && c < self.col_end as i32)
                .then(|| &self.out.grid[r as usize * f.mi_cols + c as usize])
        };
        let mut found = Candidates::default();
        let mut different = false;
        let mut counter = 0;
        for &offset in &search[..2] {
            let Some(mi) = inside(offset) else { continue };
            different = true;
            counter += usize::from(MODE_2_COUNTER[usize::from(mi.y_mode)]);
            if let Some(j) = (0..2).find(|&j| mi.refs[j] == frame) {
                let idx = match block {
                    0..=3 => [[1, 2], [1, 3], [3, 2], [3, 3]][block as usize]
                        [usize::from(offset[1] == 0)],
                    _ => 3,
                };
                found.add(mi.mvs[j][idx]);
            }
        }
        for &offset in &search[2..] {
            if let Some(mi) = inside(offset) {
                different = true;
                found.same_frame(mi, frame);
            }
        }
        let prev = f.prev.map(|p| &p[self.row * f.mi_cols + self.col]);
        if let Some(mi) = prev {
            found.same_frame(mi, frame);
        }
        if different {
            for &offset in search {
                if let Some(mi) = inside(offset) {
                    found.other_frames(mi, frame, f.h.sign_bias);
                }
            }
        }
        if let Some(mi) = prev {
            found.other_frames(mi, frame, f.h.sign_bias);
        }
        let list = found.list.map(|mv| self.clamp_mv(mv, 128));
        (
            list,
            usize::from(COUNTER_TO_CONTEXT[counter.min(18)].min(6)),
        )
    }

    // ----- Residual -----

    /// Predicts and reconstructs the block; true if any coefficient was coded.
    fn residual(&mut self) -> Result<bool, Error> {
        let f = self.f;
        let b = self.b;
        let block_size = usize::from(b.size);
        let size = block_size.max(BLOCK_8X8);
        let inter = b.refs[0] > 0;
        let qindex = match f.seg.feature(b.segment, ALT_Q) {
            Some(v) if f.seg.abs => v,
            Some(v) => i32::from(f.h.base_q) + v,
            None => i32::from(f.h.base_q),
        }
        .clamp(0, 255);
        let mut coded = false;
        for plane in 0..3 {
            let sub = usize::from(plane > 0);
            let tx = if plane == 0 {
                b.tx
            } else if block_size < BLOCK_8X8 {
                0
            } else {
                b.tx.min(MAX_TXSIZE_LOOKUP[usize::from(SS_SIZE_LOOKUP[size][1][1]).min(12)])
            };
            let step = 1usize << tx;
            let plane_size = usize::from(SS_SIZE_LOOKUP[size][sub][sub]).min(12);
            let wide = usize::from(NUM_4X4_BLOCKS_WIDE_LOOKUP[plane_size]);
            let high = usize::from(NUM_4X4_BLOCKS_HIGH_LOOKUP[plane_size]);
            let base_x = (self.col * 8) >> sub;
            let base_y = (self.row * 8) >> sub;
            if inter {
                if block_size < BLOCK_8X8 {
                    for y in 0..high {
                        for x in 0..wide {
                            self.predict_inter(
                                plane,
                                base_x + 4 * x,
                                base_y + 4 * y,
                                4,
                                4,
                                y * wide + x,
                            )?;
                        }
                    }
                } else {
                    self.predict_inter(plane, base_x, base_y, wide * 4, high * 4, 0)?;
                }
            }
            let max_x = (f.mi_cols * 8) >> sub;
            let max_y = (f.mi_rows * 8) >> sub;
            let delta = if plane == 0 {
                [f.h.delta_y_dc, 0]
            } else {
                [f.h.delta_uv_dc, f.h.delta_uv_ac]
            };
            let dequant = [
                i32::from(DC_QLOOKUP[(qindex + delta[0]).clamp(0, 255) as usize]),
                i32::from(AC_QLOOKUP[(qindex + delta[1]).clamp(0, 255) as usize]),
            ];
            let mut block = 0;
            for y in (0..high).step_by(step) {
                for x in (0..wide).step_by(step) {
                    let (start_x, start_y) = (base_x + 4 * x, base_y + 4 * y);
                    let mut nonzero = false;
                    if start_x < max_x && start_y < max_y {
                        let mode = if plane > 0 {
                            self.uv_mode
                        } else if block_size >= BLOCK_8X8 {
                            b.y_mode
                        } else {
                            b.sub_modes[block.min(3)]
                        };
                        if !inter {
                            predict::intra(
                                &mut self.out.picture.planes[plane],
                                start_x,
                                start_y,
                                usize::from(tx) + 2,
                                mode,
                                predict::Edges {
                                    left: self.left.is_some() || x > 0,
                                    above: self.above.is_some() || y > 0,
                                    right: x + step < wide,
                                    max_x: max_x - 1,
                                    max_y: max_y - 1,
                                },
                            );
                        }
                        if !b.skip {
                            let kind = if plane > 0 || tx == 3 || f.h.lossless() || inter {
                                0
                            } else {
                                MODE2TXFM_MAP[usize::from(mode)]
                            };
                            let (count, rows) =
                                self.tokens(plane, start_x, start_y, tx, kind, dequant);
                            nonzero = count > 0;
                            coded |= nonzero;
                            if nonzero {
                                let p = &mut self.out.picture.planes[plane];
                                let at = start_y * p.stride + start_x;
                                transform::add(
                                    &mut self.coefs,
                                    rows,
                                    count == 1,
                                    usize::from(tx) + 2,
                                    kind,
                                    f.h.lossless(),
                                    &mut p.data[at..],
                                    p.stride,
                                );
                            }
                        }
                    }
                    let col = start_x >> 2;
                    let row = (start_y >> 2) & 15;
                    self.out.above_nonzero[plane][col..col + step].fill(u8::from(nonzero));
                    self.left_nonzero[plane][row..row + step].fill(u8::from(nonzero));
                    block += 1;
                }
            }
        }
        Ok(coded)
    }

    fn predict_inter(
        &mut self,
        plane: usize,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        block: usize,
    ) -> Result<(), Error> {
        let f = self.f;
        let b = self.b;
        let (frame_w, frame_h) = (f.h.width as i64, f.h.height as i64);
        let sub = usize::from(plane > 0);
        for list in 0..1 + usize::from(b.refs[1] > 0) {
            let reference = usize::try_from(b.refs[list] - 1)
                .ok()
                .and_then(|i| f.refs.get(i).copied().flatten())
                .ok_or(Error::Corrupt)?;
            let (rw, rh) = (reference.width as i64, reference.height as i64);
            if 2 * frame_w < rw || 2 * frame_h < rh || frame_w > 16 * rw || frame_h > 16 * rh {
                return Err(Error::Corrupt);
            }
            let mvs = &b.mvs[list];
            let mv = if plane == 0 || b.size >= BLOCK_8X8 as u8 {
                mvs[block.min(3)]
            } else {
                let average = |i: usize| {
                    let v: i32 = mvs.iter().map(|m| m[i]).sum();
                    (v + 2 * v.signum()) / 4
                };
                [average(0), average(1)]
            };
            // Clamp in 1/16 sample units of this plane.
            let size = usize::from(b.size);
            let bw = i32::from(NUM_8X8_BLOCKS_WIDE_LOOKUP[size]);
            let bh = i32::from(NUM_8X8_BLOCKS_HIGH_LOOKUP[size]);
            let clamp = |v: i32, pos: usize, len: i32, frame: usize| {
                let low = -((pos as i32 * 128) >> sub);
                let high = ((frame as i32 - len - pos as i32) * 128) >> sub;
                let spel = (4 + ((len * 8) >> sub)) << 4;
                ((2 * v) >> sub).clamp(low - spel, high + spel - 16)
            };
            let clamped = [
                clamp(mv[0], self.row, bh, f.mi_rows),
                clamp(mv[1], self.col, bw, f.mi_cols),
            ];
            let scale = |r: i64, cur: i64| (r << 14) / cur;
            let (sx, sy) = (scale(rw, frame_w), scale(rh, frame_h));
            let start = |pos: usize, mv: i32, s: i64| {
                let base = (pos as i64 * s) >> 14;
                let luma = (pos << sub) as i64;
                let frac = ((16 * luma * s) >> 14) & 15;
                (base << 4) + ((i64::from(mv) * s) >> 14) + frac
            };
            let p = &mut self.out.picture.planes[plane];
            let at = y * p.stride + x;
            predict::inter(
                &reference.planes[plane],
                &mut p.data[at..],
                p.stride,
                predict::Motion {
                    x: start(x, clamped[1], sx),
                    y: start(y, clamped[0], sy),
                    step_x: ((16 * sx) >> 14) as usize,
                    step_y: ((16 * sy) >> 14) as usize,
                    filter: usize::from(b.filter.min(3)),
                },
                w,
                h,
                list == 1,
            );
        }
        Ok(())
    }

    /// Reads the coefficients of a transform block into `self.coefs`, already
    /// dequantized. Returns the number of scan positions read and the rows
    /// that hold a value.
    fn tokens(
        &mut self,
        plane: usize,
        start_x: usize,
        start_y: usize,
        tx: u8,
        kind: u8,
        dequant: [i32; 2],
    ) -> (usize, u32) {
        let f = self.f;
        let tx = usize::from(tx);
        let log2 = tx + 2;
        let n = 1usize << log2;
        let scan: &[u16] = match (tx, kind) {
            (0, 1) => &ROW_SCAN_4X4,
            (0, 2) => &COL_SCAN_4X4,
            (0, _) => &DEFAULT_SCAN_4X4,
            (1, 1) => &ROW_SCAN_8X8,
            (1, 2) => &COL_SCAN_8X8,
            (1, _) => &DEFAULT_SCAN_8X8,
            (2, 1) => &ROW_SCAN_16X16,
            (2, 2) => &COL_SCAN_16X16,
            (2, _) => &DEFAULT_SCAN_16X16,
            _ => &DEFAULT_SCAN_32X32,
        };
        let bands: &[u8] = if tx == 0 {
            &COEFBAND_4X4
        } else {
            &COEFBAND_8X8PLUS
        };
        let inter = usize::from(self.b.refs[0] > 0);
        let type_ = usize::from(plane > 0);
        let probs = &f.probs.coef[tx][type_][inter];
        let counts = &mut *self.out.counts;
        let token_counts = &mut counts.token[tx][type_][inter];
        let more_counts = &mut counts.more_coefs[tx][type_][inter];

        let sub = usize::from(plane > 0);
        let limit_x = (2 * f.mi_cols) >> sub;
        let limit_y = (2 * f.mi_rows) >> sub;
        let (x4, y4) = (start_x >> 2, start_y >> 2);
        let step = 1 << tx;
        let above = self.out.above_nonzero[plane][x4..(x4 + step).min(limit_x).max(x4)]
            .iter()
            .any(|&v| v != 0);
        let left = (y4..(y4 + step).min(limit_y)).any(|i| self.left_nonzero[plane][i & 15] != 0);
        let mut ctx = usize::from(above) + usize::from(left);

        let d = &mut self.d;
        let mut check_more = true;
        let mut rows = 0u32;
        let mut c = 0;
        while c < scan.len() {
            let pos = usize::from(scan[c]) & 1023;
            let band = usize::from(bands[c]);
            if c > 0 {
                let (i, j) = (pos >> log2, pos & (n - 1));
                let (a, b) = if i > 0 && j > 0 {
                    let (up, side) = (pos - n, pos - 1);
                    match kind {
                        2 => (up, up),
                        1 => (side, side),
                        _ => (up, side),
                    }
                } else if i > 0 {
                    (pos - n, pos - n)
                } else {
                    (pos.saturating_sub(1), pos.saturating_sub(1))
                };
                ctx = usize::from((1 + self.token_cache[a] + self.token_cache[b]) >> 1).min(5);
            }
            let p = &probs[band][ctx];
            if check_more {
                let more = d.read(p[0]);
                more_counts[band][ctx][usize::from(more)] += 1;
                if !more {
                    break;
                }
            }
            if !d.read(p[1]) {
                token_counts[band][ctx][0] += 1;
                self.token_cache[pos] = 0;
                check_more = false;
                c += 1;
                continue;
            }
            check_more = true;
            let token = if !d.read(p[2]) {
                token_counts[band][ctx][1] += 1;
                1
            } else {
                token_counts[band][ctx][2] += 1;
                read_large_token(d, p[2])
            };
            self.token_cache[pos] = ENERGY_CLASS[token];
            let [cat, extra, base] = EXTRA_BITS[token];
            let mut value = 0;
            for e in 0..usize::from(extra) {
                value = value << 1 | i32::from(d.read(CAT_PROBS[usize::from(cat)][e]));
            }
            value += i32::from(base);
            let mut value = value.wrapping_mul(dequant[usize::from(c > 0)]);
            if tx == 3 {
                value /= 2;
            }
            self.coefs[pos] = if d.flag() { -value } else { value };
            rows |= 1 << (pos >> log2);
            c += 1;
        }
        (c, rows)
    }
}

/// The part of the token tree that uses the Pareto distribution.
fn read_large_token(d: &mut Bool<'_>, prob: u8) -> usize {
    let x = usize::from(prob.max(1) - 1) / 2;
    let p: [u8; 8] = core::array::from_fn(|i| {
        if prob & 1 != 0 {
            PARETO_TABLE[x][i]
        } else {
            ((u16::from(PARETO_TABLE[x][i]) + u16::from(PARETO_TABLE[(x + 1).min(127)][i])) >> 1)
                as u8
        }
    });
    if !d.read(p[0]) {
        if !d.read(p[1]) {
            2
        } else {
            3 + usize::from(d.read(p[2]))
        }
    } else if !d.read(p[3]) {
        5 + usize::from(d.read(p[4]))
    } else if !d.read(p[5]) {
        7 + usize::from(d.read(p[6]))
    } else {
        9 + usize::from(d.read(p[7]))
    }
}
