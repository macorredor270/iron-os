//! Sequence and frame headers.

use super::entropy::Bits;
use super::grain::Grain;
use crate::ImageError;
use alloc::vec::Vec;

/// What holds for every frame of the stream.
#[derive(Clone, Default)]
pub struct Sequence {
    pub reduced: bool,
    timing: Option<Timing>,
    /// Which operating points carry decoder model data.
    points: Vec<(u32, bool)>,
    width_bits: u32,
    height_bits: u32,
    width: usize,
    height: usize,
    frame_id_bits: Option<u32>,
    pub sb128: bool,
    pub filter_intra: bool,
    pub edge_filter: bool,
    screen_content: Option<bool>,
    integer_mv: Option<bool>,
    order_hint_bits: u32,
    superres: bool,
    pub cdef: bool,
    pub restoration: bool,
    pub depth: u32,
    pub mono: bool,
    pub primaries: u32,
    pub transfer: u32,
    pub matrix: u32,
    pub full_range: bool,
    pub sub_x: usize,
    pub sub_y: usize,
    separate_uv_delta: bool,
    film_grain: bool,
}

#[derive(Clone, Default)]
struct Timing {
    equal_interval: bool,
    model: bool,
    delay_bits: u32,
    removal_bits: u32,
    presentation_bits: u32,
}

impl Sequence {
    pub fn parse(data: &[u8]) -> Result<Self, ImageError> {
        let mut b = Bits::new(data);
        let mut s = Self::default();
        let profile = b.f(3);
        b.f(1);
        s.reduced = b.bit();
        if s.reduced {
            b.f(5);
        } else {
            if b.bit() {
                let mut t = Timing::default();
                b.f(32);
                b.f(32);
                t.equal_interval = b.bit();
                if t.equal_interval {
                    let zeros = (0..32).take_while(|_| !b.bit()).count() as u32;
                    if zeros < 32 {
                        b.f(zeros);
                    }
                }
                t.model = b.bit();
                if t.model {
                    t.delay_bits = b.f(5) + 1;
                    b.f(32);
                    t.removal_bits = b.f(5) + 1;
                    t.presentation_bits = b.f(5) + 1;
                }
                s.timing = Some(t);
            }
            let model = s.timing.clone().filter(|t| t.model);
            let delay = b.bit();
            for _ in 0..=b.f(5) {
                let idc = b.f(12);
                if b.f(5) > 7 {
                    b.f(1);
                }
                let mut has_model = false;
                if let Some(t) = &model {
                    has_model = b.bit();
                    if has_model {
                        b.f(t.delay_bits);
                        b.f(t.delay_bits);
                        b.f(1);
                    }
                }
                if delay && b.bit() {
                    b.f(4);
                }
                s.points.push((idc, has_model));
            }
        }
        s.width_bits = b.f(4) + 1;
        s.height_bits = b.f(4) + 1;
        s.width = b.f(s.width_bits) as usize + 1;
        s.height = b.f(s.height_bits) as usize + 1;
        if !s.reduced && b.bit() {
            let delta = b.f(4) + 2;
            s.frame_id_bits = Some(b.f(3) + delta + 1);
        }
        s.sb128 = b.bit();
        s.filter_intra = b.bit();
        s.edge_filter = b.bit();
        if !s.reduced {
            b.f(4);
            let order_hint = b.bit();
            if order_hint {
                b.f(2);
            }
            s.screen_content = if b.bit() { None } else { Some(b.bit()) };
            if s.screen_content != Some(false) && !b.bit() {
                s.integer_mv = Some(b.bit());
            }
            if order_hint {
                s.order_hint_bits = b.f(3) + 1;
            }
        }
        s.superres = b.bit();
        s.cdef = b.bit();
        s.restoration = b.bit();
        s.colour(&mut b, profile);
        s.film_grain = b.bit();
        if b.overrun() {
            return Err(ImageError::Truncated);
        }
        Ok(s)
    }

    fn colour(&mut self, b: &mut Bits, profile: u32) {
        self.depth = match (b.bit(), profile) {
            (false, _) => 8,
            (true, 2) if b.bit() => 12,
            _ => 10,
        };
        self.mono = profile != 1 && b.bit();
        (self.primaries, self.transfer, self.matrix) = if b.bit() {
            (b.f(8), b.f(8), b.f(8))
        } else {
            (2, 2, 2)
        };
        if self.mono {
            self.full_range = b.bit();
            (self.sub_x, self.sub_y) = (1, 1);
            return;
        }
        if (self.primaries, self.transfer, self.matrix) == (1, 13, 0) {
            self.full_range = true;
        } else {
            self.full_range = b.bit();
            (self.sub_x, self.sub_y) = match profile {
                0 => (1, 1),
                1 => (0, 0),
                _ if self.depth == 12 => {
                    let x = b.bit();
                    (usize::from(x), usize::from(x && b.bit()))
                }
                _ => (1, 0),
            };
            if self.sub_x == 1 && self.sub_y == 1 {
                b.f(2);
            }
        }
        self.separate_uv_delta = b.bit();
    }

    pub fn planes(&self) -> usize {
        if self.mono { 1 } else { 3 }
    }
}

/// Features of a segment, in the order of the stream.
pub const SEGMENT_Q: usize = 0;
pub const SEGMENT_FILTER: usize = 1;
const SEGMENT_REF: usize = 5;
pub const SEGMENT_SKIP: usize = 6;

pub const RESTORE_NONE: u8 = 0;
pub const RESTORE_WIENER: u8 = 1;
pub const RESTORE_GUIDED: u8 = 2;
pub const RESTORE_SWITCHABLE: u8 = 3;

/// The header of a frame that needs no other frame.
#[derive(Clone, Default)]
pub struct Frame {
    pub shown: bool,
    pub adapt: bool,
    pub screen_content: bool,
    pub intrabc: bool,
    /// Size as coded, before upscaling.
    pub width: usize,
    pub height: usize,
    pub upscaled: usize,
    pub superres_denominator: usize,
    /// Size in units of 4 samples, rounded up to 8 samples.
    pub cols: usize,
    pub rows: usize,
    pub col_starts: Vec<usize>,
    pub row_starts: Vec<usize>,
    pub tile_bits: u32,
    pub tile_size_bytes: usize,
    pub base_q: i32,
    /// First coefficient and rest, for each plane.
    pub delta_q: [[i32; 2]; 3],
    /// Quantiser matrix level of each plane.
    pub matrices: Option<[u8; 3]>,
    pub segmentation: bool,
    pub features: [[Option<i32>; 8]; 8],
    pub segment_before_skip: bool,
    pub last_segment: usize,
    pub delta_q_scale: Option<u32>,
    pub delta_lf_scale: Option<u32>,
    pub delta_lf_multi: bool,
    pub lossless: [bool; 8],
    pub all_lossless: bool,
    pub filter_level: [i32; 4],
    pub sharpness: i32,
    /// What intra blocks add to the level, when enabled.
    pub filter_delta: Option<i32>,
    pub cdef_damping: i32,
    pub cdef_bits: u32,
    /// Main and secondary strengths of luma, then of chroma.
    pub cdef: [[i32; 4]; 8],
    pub restoration: [u8; 3],
    pub restoration_size: [usize; 3],
    pub grain: Option<Grain>,
    pub tx_select: bool,
    pub reduced_tx: bool,
}

/// The least `k` such that `size << k` reaches `target`.
fn log2_up(size: usize, target: usize) -> u32 {
    (0..).find(|&k| size << k >= target).unwrap_or(0)
}

impl Frame {
    /// Parses a header; `None` for a repeated frame.
    pub fn parse(
        s: &Sequence,
        b: &mut Bits,
        layers: (u32, u32),
    ) -> Result<Option<Self>, ImageError> {
        let mut h = Self::default();
        let mut key = true;
        let mut resilient = true;
        let mut showable = false;
        h.shown = true;
        let presentation = s
            .timing
            .as_ref()
            .filter(|t| t.model && !t.equal_interval)
            .map(|t| t.presentation_bits);
        if !s.reduced {
            if b.bit() {
                return Ok(None);
            }
            let kind = b.f(2);
            if kind != 0 && kind != 2 {
                return Err(ImageError::Unsupported);
            }
            key = kind == 0;
            h.shown = b.bit();
            if h.shown {
                if let Some(n) = presentation {
                    b.f(n);
                }
            } else {
                showable = b.bit();
            }
            resilient = key && h.shown || b.bit();
        }
        h.adapt = !b.bit();
        h.screen_content = s.screen_content.unwrap_or_else(|| b.bit());
        if h.screen_content && s.integer_mv.is_none() {
            b.f(1);
        }
        if let Some(n) = s.frame_id_bits {
            b.f(n);
        }
        let resized = !s.reduced && b.bit();
        b.f(s.order_hint_bits);
        if let Some(t) = s.timing.as_ref().filter(|t| t.model)
            && b.bit()
        {
            for &(idc, model) in &s.points {
                let here = idc == 0 || idc >> layers.0 & 1 != 0 && idc >> (layers.1 + 8) & 1 != 0;
                if model && here {
                    b.f(t.removal_bits);
                }
            }
        }
        let refresh = if key && h.shown { 255 } else { b.f(8) };
        if refresh != 255 && resilient && s.order_hint_bits > 0 {
            for _ in 0..8 {
                b.f(s.order_hint_bits);
            }
        }
        h.size(s, b, resized);
        if h.screen_content && h.upscaled == h.width {
            h.intrabc = b.bit();
        }
        if !(s.reduced || !h.adapt) {
            b.f(1);
        }
        h.tiles(s, b);
        h.quantisers(s, b);
        h.segments(b);
        h.deltas(b);
        h.lossless = core::array::from_fn(|i| {
            h.quantiser_index(i, None) == 0 && h.delta_q.iter().flatten().all(|&d| d == 0)
        });
        let lossless = h.lossless.iter().all(|&l| l);
        h.all_lossless = lossless && h.width == h.upscaled;
        h.deblocking(s, b, lossless);
        h.direction_filter(s, b, lossless);
        h.restoring(s, b);
        h.tx_select = !lossless && b.bit();
        h.reduced_tx = b.bit();
        if s.film_grain && (h.shown || showable) {
            h.grain = Grain::parse(s, b);
        }
        if b.overrun() {
            return Err(ImageError::Truncated);
        }
        Ok(Some(h))
    }

    fn size(&mut self, s: &Sequence, b: &mut Bits, resized: bool) {
        (self.width, self.height) = if resized {
            let w = b.f(s.width_bits) as usize + 1;
            (w, b.f(s.height_bits) as usize + 1)
        } else {
            (s.width, s.height)
        };
        self.upscaled = self.width;
        self.superres_denominator = 8;
        if s.superres && b.bit() {
            let d = b.f(3) as usize + 9;
            self.superres_denominator = d;
            self.width = (self.upscaled * 8 + d / 2) / d;
        }
        self.cols = 2 * self.width.div_ceil(8);
        self.rows = 2 * self.height.div_ceil(8);
        if b.bit() {
            b.f(32);
        }
    }

    fn tiles(&mut self, s: &Sequence, b: &mut Bits) {
        let shift = if s.sb128 { 5 } else { 4 };
        let cols = self.cols.div_ceil(1 << shift);
        let rows = self.rows.div_ceil(1 << shift);
        let max_width = 4096usize >> (shift + 2);
        let max_area = (4096usize * 2304) >> (2 * (shift + 2));
        let min_cols = log2_up(max_width, cols);
        let min_tiles = min_cols.max(log2_up(max_area, rows * cols));
        let col_bits;
        let row_bits;
        let starts = |count: usize, step: usize| (0..count).step_by(step).map(|i| i << shift);
        if b.bit() {
            let mut grow = |from: u32, to: u32| {
                let mut n = from;
                while n < to && b.bit() {
                    n += 1;
                }
                n
            };
            col_bits = grow(min_cols, log2_up(1, cols.min(64)));
            row_bits = grow(min_tiles.saturating_sub(col_bits), log2_up(1, rows.min(64)));
            self.col_starts = starts(cols, cols.div_ceil(1 << col_bits)).collect();
            self.row_starts = starts(rows, rows.div_ceil(1 << row_bits)).collect();
        } else {
            let mut widest = 1;
            let mut split = |total: usize, most: usize, widest: &mut usize| {
                let mut list = Vec::new();
                let mut at = 0;
                while at < total {
                    list.push(at << shift);
                    let size = b.ns((total - at).min(most) as u32) as usize + 1;
                    *widest = size.max(*widest);
                    at += size;
                }
                list
            };
            self.col_starts = split(cols, max_width, &mut widest);
            let area = if min_tiles > 0 {
                (rows * cols) >> (min_tiles + 1)
            } else {
                rows * cols
            };
            let most = (area / widest).max(1);
            self.row_starts = split(rows, most, &mut widest);
            col_bits = log2_up(1, self.col_starts.len());
            row_bits = log2_up(1, self.row_starts.len());
        }
        self.col_starts.push(self.cols);
        self.row_starts.push(self.rows);
        self.tile_bits = col_bits + row_bits;
        if self.tile_bits > 0 {
            b.f(self.tile_bits);
            self.tile_size_bytes = b.f(2) as usize + 1;
        }
    }

    fn quantisers(&mut self, s: &Sequence, b: &mut Bits) {
        let delta = |b: &mut Bits| if b.bit() { b.su(7) } else { 0 };
        self.base_q = b.f(8) as i32;
        self.delta_q[0][0] = delta(b);
        if !s.mono {
            let differ = s.separate_uv_delta && b.bit();
            self.delta_q[1] = [delta(b), delta(b)];
            self.delta_q[2] = if differ {
                [delta(b), delta(b)]
            } else {
                self.delta_q[1]
            };
        }
        if b.bit() {
            let y = b.f(4) as u8;
            let u = b.f(4) as u8;
            let v = if s.separate_uv_delta { b.f(4) as u8 } else { u };
            self.matrices = Some([y, u, v]);
        }
    }

    fn segments(&mut self, b: &mut Bits) {
        self.segmentation = b.bit();
        if !self.segmentation {
            return;
        }
        const BITS: [u32; 8] = [8, 6, 6, 6, 6, 3, 0, 0];
        const MOST: [i32; 8] = [255, 63, 63, 63, 63, 7, 0, 0];
        for i in 0..8 {
            for j in 0..8 {
                if !b.bit() {
                    continue;
                }
                self.last_segment = i;
                self.segment_before_skip |= j >= SEGMENT_REF;
                self.features[i][j] = Some(if j < SEGMENT_REF {
                    b.su(BITS[j] + 1).clamp(-MOST[j], MOST[j])
                } else {
                    (b.f(BITS[j]) as i32).min(MOST[j])
                });
            }
        }
    }

    /// The quantiser index of a segment, given the one of the block when
    /// blocks carry their own.
    pub fn quantiser_index(&self, segment: usize, block: Option<i32>) -> i32 {
        let base = block
            .filter(|_| self.delta_q_scale.is_some())
            .unwrap_or(self.base_q);
        match self.features[segment][SEGMENT_Q] {
            Some(d) => (base + d).clamp(0, 255),
            None => base,
        }
    }

    fn deltas(&mut self, b: &mut Bits) {
        if self.base_q > 0 && b.bit() {
            self.delta_q_scale = Some(b.f(2));
            if !self.intrabc && b.bit() {
                self.delta_lf_scale = Some(b.f(2));
                self.delta_lf_multi = b.bit();
            }
        }
    }

    fn deblocking(&mut self, s: &Sequence, b: &mut Bits, lossless: bool) {
        self.filter_delta = Some(1);
        if lossless || self.intrabc {
            return;
        }
        self.filter_level[0] = b.f(6) as i32;
        self.filter_level[1] = b.f(6) as i32;
        if !s.mono && (self.filter_level[0] != 0 || self.filter_level[1] != 0) {
            self.filter_level[2] = b.f(6) as i32;
            self.filter_level[3] = b.f(6) as i32;
        }
        self.sharpness = b.f(3) as i32;
        let mut intra = 1;
        let enabled = b.bit();
        if enabled && b.bit() {
            for i in 0..10 {
                if b.bit() {
                    let v = b.su(7);
                    if i == 0 {
                        intra = v;
                    }
                }
            }
        }
        self.filter_delta = enabled.then_some(intra);
    }

    fn direction_filter(&mut self, s: &Sequence, b: &mut Bits, lossless: bool) {
        self.cdef_damping = 3;
        if lossless || self.intrabc || !s.cdef {
            return;
        }
        self.cdef_damping = b.f(2) as i32 + 3;
        self.cdef_bits = b.f(2);
        for i in 0..1 << self.cdef_bits {
            for plane in 0..s.planes().min(2) {
                self.cdef[i][plane * 2] = b.f(4) as i32;
                let v = b.f(2) as i32;
                self.cdef[i][plane * 2 + 1] = if v == 3 { 4 } else { v };
            }
        }
    }

    fn restoring(&mut self, s: &Sequence, b: &mut Bits) {
        if self.all_lossless || self.intrabc || !s.restoration {
            return;
        }
        for p in 0..s.planes() {
            self.restoration[p] = [
                RESTORE_NONE,
                RESTORE_SWITCHABLE,
                RESTORE_WIENER,
                RESTORE_GUIDED,
            ][b.f(2) as usize];
        }
        if self.restoration == [RESTORE_NONE; 3] {
            return;
        }
        let mut shift = b.f(1);
        if s.sb128 {
            shift += 1;
        } else if shift == 1 {
            shift += b.f(1);
        }
        let luma = 64 << shift;
        let chroma = self.restoration[1] != RESTORE_NONE || self.restoration[2] != RESTORE_NONE;
        let less = s.sub_x == 1 && s.sub_y == 1 && chroma && b.bit();
        let uv = luma >> usize::from(less);
        self.restoration_size = [luma, uv, uv];
    }

    /// Restoration units across `size` samples.
    pub fn units(unit: usize, size: usize) -> usize {
        ((size + (unit >> 1)) / unit).max(1)
    }
}
