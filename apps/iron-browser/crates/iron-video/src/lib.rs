//! VP9 (profile 0, 8-bit 4:2:0) video decoder, written from the VP9 bitstream
//! specification, with YUV to RGBA conversion.

#![no_std]
#![forbid(unsafe_code)]
// Loops follow the indices of the specification.
#![allow(clippy::needless_range_loop)]

extern crate alloc;

mod entropy;
mod header;
mod loopfilter;
mod predict;
mod probs;
#[allow(clippy::type_complexity)]
mod tables;
#[cfg(test)]
mod tests;
mod tile;
mod transform;

use alloc::sync::Arc;
use alloc::vec::Vec;

use header::Header;
use predict::{Picture, Plane};
use probs::Probs;

/// Largest frame accepted, in luma pixels.
pub const MAX_PIXELS: usize = 4096 * 2304;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// A profile or coding tool this decoder does not read.
    Unsupported,
    Truncated,
    Corrupt,
    TooLarge,
}

/// A decoded picture: 8-bit 4:2:0 planes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub y_stride: usize,
    pub uv_stride: usize,
    color: header::Color,
}

/// Decoding state carried between packets.
#[derive(Default)]
pub struct Decoder {
    refs: [Option<Arc<Picture>>; 8],
    state: header::State,
    contexts: [Probs; 4],
    /// Blocks of the last decoded frame, for motion vector prediction.
    previous: Vec<tile::Mi>,
    /// Width, height and `show_frame` of the last decoded frame.
    last: Option<(usize, usize, bool)>,
    last_key: bool,
    segments: Vec<u8>,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes one packet (a frame or a superframe) into the frames to show.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<Frame>, Error> {
        let mut shown = Vec::new();
        for data in superframe(packet)? {
            if let Some(picture) = self.frame(data)? {
                shown.push(Frame::from(&*picture));
            }
        }
        Ok(shown)
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Decodes one frame and returns its picture if it is to be shown.
    fn frame(&mut self, data: &[u8]) -> Result<Option<Arc<Picture>>, Error> {
        let infos =
            core::array::from_fn(|i| self.refs[i].as_ref().map(|p| (p.width, p.height, p.color)));
        let h = header::parse(data, &infos, &mut self.state)?;
        if let Some(slot) = h.show_existing {
            return self.refs[slot].clone().map(Some).ok_or(Error::Corrupt);
        }
        // A frame that fails must not predict the next one.
        let last = self.last.take();
        let picture = Arc::new(self.coded_frame(&h, data, last)?);
        for (i, slot) in self.refs.iter_mut().enumerate() {
            if h.refresh & (1 << i) != 0 {
                *slot = Some(picture.clone());
            }
        }
        self.last = Some((h.width, h.height, h.show));
        self.last_key = h.key;
        Ok(h.show.then_some(picture))
    }

    fn coded_frame(
        &mut self,
        h: &Header,
        data: &[u8],
        last: Option<(usize, usize, bool)>,
    ) -> Result<Picture, Error> {
        if h.compressed_size == 0 {
            return Err(Error::Corrupt);
        }
        let (compressed, tiles) = data
            .get(h.size..)
            .and_then(|d| d.split_at_checked(h.compressed_size))
            .ok_or(Error::Truncated)?;
        let independent = h.intra() || h.error_resilient;
        if h.key || h.error_resilient || h.reset_context == 3 {
            self.contexts = Default::default();
        } else if h.reset_context == 2 {
            self.contexts[h.context_idx & 3] = Default::default();
        }
        let idx = if independent { 0 } else { h.context_idx & 3 };
        let mut probs = self.contexts[idx].clone();
        let c = probs::compressed_header(compressed, h, &mut probs)?;

        let (mi_rows, mi_cols) = (h.height.div_ceil(8), h.width.div_ceil(8));
        let same_size = last.is_some_and(|(w, height, _)| (w, height) == (h.width, h.height));
        if !same_size || independent || self.segments.len() != mi_rows * mi_cols {
            self.segments.clear();
            self.segments.resize(mi_rows * mi_cols, 0);
        }
        let use_previous = same_size
            && last.is_some_and(|(_, _, show)| show)
            && !independent
            && self.previous.len() == mi_rows * mi_cols;
        let refs = h.ref_idx.map(|i| {
            if h.intra() {
                None
            } else {
                self.refs[i & 7].as_deref()
            }
        });
        let params = tile::Params {
            h,
            c: &c,
            seg: &self.state.segmentation,
            probs: &probs,
            refs,
            prev: use_previous.then_some(&self.previous[..]),
            prev_segments: &self.segments,
            mi_rows,
            mi_cols,
        };
        let picture = Picture::new(h.width, h.height, self.state.color);
        let mut out = tile::Output::new(picture, mi_rows, mi_cols);
        tile::decode(&params, &mut out, tiles)?;
        if self.state.loop_filter.level > 0 {
            loopfilter::apply(
                &mut out.picture,
                &out.grid,
                mi_rows,
                mi_cols,
                &self.state.loop_filter,
                &self.state.segmentation,
            );
        }

        if !h.error_resilient && !h.parallel {
            let mut adapted = self.contexts[idx].clone();
            if h.intra() {
                adapted.tx = probs.tx;
                adapted.skip = probs.skip;
            }
            let factor = if !h.intra() && self.last_key {
                128
            } else {
                112
            };
            probs::adapt_coefs(&mut adapted, &out.counts, factor);
            if !h.intra() {
                probs::adapt_noncoefs(&mut adapted, &out.counts, h, c.tx_mode);
            }
            probs = adapted;
        }
        if h.refresh_context {
            self.contexts[idx] = probs;
        }
        if self.state.segmentation.enabled && self.state.segmentation.update_map {
            self.segments.clear();
            self.segments.extend(out.grid.iter().map(|mi| mi.segment));
        }
        self.previous = out.grid;
        Ok(out.picture)
    }
}

impl From<&Picture> for Frame {
    /// Copies the visible part of a picture.
    fn from(picture: &Picture) -> Self {
        let crop = |p: &Plane| {
            let mut out = Vec::with_capacity(p.width * p.height);
            for row in p.data.chunks(p.stride).take(p.height) {
                out.extend_from_slice(&row[..p.width]);
            }
            out
        };
        let [y, u, v] = &picture.planes;
        Self {
            width: picture.width,
            height: picture.height,
            y: crop(y),
            u: crop(u),
            v: crop(v),
            y_stride: y.width,
            uv_stride: u.width,
            color: picture.color,
        }
    }
}

/// Splits a packet by its superframe index, if it ends with one.
fn superframe(packet: &[u8]) -> Result<Vec<&[u8]>, Error> {
    let &marker = packet.last().ok_or(Error::Truncated)?;
    let bytes = usize::from((marker >> 3) & 3) + 1;
    let count = usize::from(marker & 7) + 1;
    let index = 2 + bytes * count;
    let start = match packet.len().checked_sub(index) {
        Some(start) if marker & 0xe0 == 0xc0 && packet[start] == marker => start,
        _ => return Ok(alloc::vec![packet]),
    };
    let mut rest = &packet[..start];
    packet[start + 1..packet.len() - 1]
        .chunks_exact(bytes)
        .map(|size| {
            let size = size.iter().rev().fold(0, |v, &b| v << 8 | usize::from(b));
            if size == 0 {
                return Err(Error::Corrupt);
            }
            let (frame, tail) = rest.split_at_checked(size).ok_or(Error::Truncated)?;
            rest = tail;
            Ok(frame)
        })
        .collect()
}

impl Frame {
    /// Writes `width * height` RGBA pixels, using the stream's matrix and range.
    /// A frame whose planes are too short for its size yields an empty buffer.
    pub fn to_rgba(&self, out: &mut Vec<u8>) {
        out.clear();
        let (w, h) = (self.width, self.height);
        let fits = |len: usize, stride: usize, w: usize, h: usize| {
            w <= stride
                && h.checked_sub(1)
                    .and_then(|r| r.checked_mul(stride)?.checked_add(w))
                    .is_some_and(|n| n <= len)
        };
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        if w.checked_mul(h).is_none_or(|n| n > MAX_PIXELS)
            || !fits(self.y.len(), self.y_stride, w, h)
            || !fits(self.u.len(), self.uv_stride, cw, ch)
            || !fits(self.v.len(), self.uv_stride, cw, ch)
        {
            return;
        }
        let [y_off, y_mul, rv, gu, gv, bu] = self.color.coefficients();
        out.resize(w * h * 4, 255);
        for (row, line) in out.chunks_exact_mut(w * 4).enumerate() {
            let y = &self.y[row * self.y_stride..][..w];
            let u = &self.u[row / 2 * self.uv_stride..][..cw];
            let v = &self.v[row / 2 * self.uv_stride..][..cw];
            for (x, (px, &y)) in line.as_chunks_mut::<4>().0.iter_mut().zip(y).enumerate() {
                let y = (i32::from(y) - y_off) * y_mul + (1 << 15);
                let u = i32::from(u[x / 2]) - 128;
                let v = i32::from(v[x / 2]) - 128;
                let clip = |c: i32| (c >> 16).clamp(0, 255) as u8;
                px[0] = clip(y + rv * v);
                px[1] = clip(y - gu * u - gv * v);
                px[2] = clip(y + bu * u);
            }
        }
    }
}
