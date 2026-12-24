//! The uncompressed frame header (specification section 6.2) and the state it
//! carries from one frame to the next.

use crate::tables::LITERAL_TO_TYPE;
use crate::{Error, MAX_PIXELS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Color {
    pub space: u8,
    pub full_range: bool,
}

impl Default for Color {
    fn default() -> Self {
        Self {
            space: 1,
            full_range: false,
        }
    }
}

impl Color {
    /// Luma offset, luma gain, and the R/V, G/U, G/V, B/U gains in 16.16.
    pub fn coefficients(self) -> [i32; 6] {
        // BT.709, SMPTE-240, BT.2020; everything else is treated as BT.601.
        let full: [i32; 4] = match self.space {
            2 => [103206, 12276, 30679, 121609],
            4 => [103285, 14851, 31236, 119668],
            5 => [96639, 10784, 37444, 123299],
            _ => [91881, 22554, 46802, 116130],
        };
        if self.full_range {
            let [rv, gu, gv, bu] = full;
            [0, 65536, rv, gu, gv, bu]
        } else {
            let [rv, gu, gv, bu] = full.map(|c| (c * 255 + 112) / 224);
            [16, 76309, rv, gu, gv, bu]
        }
    }
}

/// Segmentation features.
pub(crate) const ALT_Q: usize = 0;
pub(crate) const ALT_LF: usize = 1;
pub(crate) const REF_FRAME: usize = 2;
pub(crate) const SKIP: usize = 3;

#[derive(Clone, Default)]
pub(crate) struct Segmentation {
    pub enabled: bool,
    pub update_map: bool,
    pub temporal_update: bool,
    pub tree_probs: [u8; 7],
    pub pred_probs: [u8; 3],
    pub abs: bool,
    pub features: [[Option<i16>; 4]; 8],
}

impl Segmentation {
    pub fn feature(&self, segment: u8, feature: usize) -> Option<i32> {
        if !self.enabled {
            return None;
        }
        self.features[usize::from(segment & 7)][feature].map(i32::from)
    }
}

#[derive(Clone, Default)]
pub(crate) struct LoopFilter {
    pub level: u8,
    pub sharpness: u8,
    pub delta_enabled: bool,
    pub ref_deltas: [i8; 4],
    pub mode_deltas: [i8; 2],
}

/// Header fields that persist across frames.
#[derive(Default)]
pub(crate) struct State {
    pub loop_filter: LoopFilter,
    pub segmentation: Segmentation,
    pub sign_bias: [bool; 4],
    pub color: Color,
}

#[derive(Default)]
pub(crate) struct Header {
    pub show_existing: Option<usize>,
    pub key: bool,
    pub show: bool,
    pub error_resilient: bool,
    pub intra_only: bool,
    pub reset_context: u8,
    pub width: usize,
    pub height: usize,
    /// Slots this frame overwrites, one bit each.
    pub refresh: u8,
    pub ref_idx: [usize; 3],
    /// Indexed by reference frame: intra, last, golden, altref.
    pub sign_bias: [bool; 4],
    pub high_precision: bool,
    /// 0 to 3, or 4 when each block chooses.
    pub interp_filter: u8,
    pub refresh_context: bool,
    pub parallel: bool,
    pub context_idx: usize,
    pub base_q: u8,
    pub delta_y_dc: i32,
    pub delta_uv_dc: i32,
    pub delta_uv_ac: i32,
    pub tile_cols_log2: u32,
    pub tile_rows_log2: u32,
    pub compressed_size: usize,
    /// Bytes of the uncompressed header.
    pub size: usize,
}

impl Header {
    pub fn intra(&self) -> bool {
        self.key || self.intra_only
    }

    pub fn lossless(&self) -> bool {
        self.base_q == 0 && self.delta_y_dc == 0 && self.delta_uv_dc == 0 && self.delta_uv_ac == 0
    }

    pub fn resets_state(&self) -> bool {
        self.intra() || self.error_resilient
    }
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn read(&mut self, n: u32) -> Result<u32, Error> {
        let mut v = 0;
        for _ in 0..n {
            let byte = self.data.get(self.pos / 8).ok_or(Error::Truncated)?;
            v = v << 1 | u32::from(byte >> (7 - self.pos % 8) & 1);
            self.pos += 1;
        }
        Ok(v)
    }

    fn flag(&mut self) -> Result<bool, Error> {
        Ok(self.read(1)? != 0)
    }

    /// Magnitude then sign.
    fn signed(&mut self, n: u32) -> Result<i32, Error> {
        let v = self.read(n)? as i32;
        Ok(if self.flag()? { -v } else { v })
    }

    fn optional_signed(&mut self, n: u32) -> Result<Option<i32>, Error> {
        Ok(if self.flag()? {
            Some(self.signed(n)?)
        } else {
            None
        })
    }

    fn prob(&mut self) -> Result<u8, Error> {
        Ok(if self.flag()? {
            self.read(8)? as u8
        } else {
            255
        })
    }
}

fn size(b: &mut Bits<'_>) -> Result<(usize, usize), Error> {
    Ok((b.read(16)? as usize + 1, b.read(16)? as usize + 1))
}

fn sync_code(b: &mut Bits<'_>) -> Result<(), Error> {
    if b.read(24)? != 0x49_83_42 {
        return Err(Error::Corrupt);
    }
    Ok(())
}

/// `refs` holds the size and colour of each filled reference slot.
pub(crate) fn parse(
    data: &[u8],
    refs: &[Option<(usize, usize, Color)>; 8],
    state: &mut State,
) -> Result<Header, Error> {
    let b = &mut Bits { data, pos: 0 };
    let mut h = Header::default();
    if b.read(2)? != 2 {
        return Err(Error::Corrupt);
    }
    if b.read(2)? != 0 {
        return Err(Error::Unsupported); // profiles 1 to 3
    }
    if b.flag()? {
        h.show_existing = Some(b.read(3)? as usize);
        return Ok(h);
    }
    h.key = !b.flag()?;
    h.show = b.flag()?;
    h.error_resilient = b.flag()?;
    h.refresh = 0xff;
    if h.key {
        sync_code(b)?;
        let space = b.read(3)? as u8;
        if space == 7 {
            return Err(Error::Unsupported); // RGB needs profile 1
        }
        state.color = Color {
            space,
            full_range: b.flag()?,
        };
        (h.width, h.height) = size(b)?;
    } else {
        h.intra_only = !h.show && b.flag()?;
        if !h.error_resilient {
            h.reset_context = b.read(2)? as u8;
        }
        if h.intra_only {
            sync_code(b)?;
            state.color = Color::default();
            h.refresh = b.read(8)? as u8;
            (h.width, h.height) = size(b)?;
        } else {
            h.refresh = b.read(8)? as u8;
            let mut used = [None; 3];
            for (i, slot) in used.iter_mut().enumerate() {
                h.ref_idx[i] = b.read(3)? as usize;
                *slot = refs[h.ref_idx[i]];
                state.sign_bias[i + 1] = b.flag()?;
            }
            let mut found = None;
            for slot in used {
                if b.flag()? {
                    found = Some(slot.ok_or(Error::Corrupt)?);
                    break;
                }
            }
            state.color = used[0].ok_or(Error::Corrupt)?.2;
            (h.width, h.height) = match found {
                Some((w, height, _)) => (w, height),
                None => size(b)?,
            };
        }
    }
    if h.width.saturating_mul(h.height) > MAX_PIXELS {
        return Err(Error::TooLarge);
    }
    if b.flag()? {
        b.read(32)?; // render size
    }
    if !h.intra() {
        h.high_precision = b.flag()?;
        h.interp_filter = if b.flag()? {
            4
        } else {
            LITERAL_TO_TYPE[b.read(2)? as usize]
        };
    }
    if h.error_resilient {
        h.parallel = true;
    } else {
        h.refresh_context = b.flag()?;
        h.parallel = b.flag()?;
    }
    h.context_idx = b.read(2)? as usize;

    let lf = &mut state.loop_filter;
    let seg = &mut state.segmentation;
    if h.resets_state() {
        seg.features = Default::default();
        seg.abs = false;
        lf.delta_enabled = true;
        lf.ref_deltas = [1, 0, -1, -1];
        lf.mode_deltas = [0, 0];
        state.sign_bias = [false; 4];
    }
    h.sign_bias = state.sign_bias;

    lf.level = b.read(6)? as u8;
    lf.sharpness = b.read(3)? as u8;
    lf.delta_enabled = b.flag()?;
    if lf.delta_enabled && b.flag()? {
        for d in lf.ref_deltas.iter_mut().chain(&mut lf.mode_deltas) {
            if let Some(v) = b.optional_signed(6)? {
                *d = v as i8;
            }
        }
    }

    h.base_q = b.read(8)? as u8;
    h.delta_y_dc = b.optional_signed(4)?.unwrap_or(0);
    h.delta_uv_dc = b.optional_signed(4)?.unwrap_or(0);
    h.delta_uv_ac = b.optional_signed(4)?.unwrap_or(0);

    seg.enabled = b.flag()?;
    seg.update_map = false;
    seg.temporal_update = false;
    if seg.enabled {
        seg.update_map = b.flag()?;
        if seg.update_map {
            for p in &mut seg.tree_probs {
                *p = b.prob()?;
            }
            seg.temporal_update = b.flag()?;
            for p in &mut seg.pred_probs {
                *p = if seg.temporal_update { b.prob()? } else { 255 };
            }
        }
        if b.flag()? {
            seg.abs = b.flag()?;
            for segment in &mut seg.features {
                for (j, feature) in segment.iter_mut().enumerate() {
                    *feature = None;
                    if b.flag()? {
                        let v = b.read([8, 6, 2, 0][j])? as i16;
                        let negative = j < 2 && b.flag()?;
                        *feature = Some(if negative { -v } else { v });
                    }
                }
            }
        }
    }

    // Tiles, in 64x64 superblock columns.
    let columns = h.width.div_ceil(64);
    while (64 << h.tile_cols_log2) < columns {
        h.tile_cols_log2 += 1;
    }
    let mut max = 0;
    while columns >> (max + 1) >= 4 {
        max += 1;
    }
    while h.tile_cols_log2 < max && b.flag()? {
        h.tile_cols_log2 += 1;
    }
    h.tile_rows_log2 = b.read(1)?;
    if h.tile_rows_log2 != 0 {
        h.tile_rows_log2 += b.read(1)?;
    }

    h.compressed_size = b.read(16)? as usize;
    h.size = b.pos.div_ceil(8);
    if h.compressed_size == 0 {
        return Err(Error::Corrupt);
    }
    Ok(h)
}
