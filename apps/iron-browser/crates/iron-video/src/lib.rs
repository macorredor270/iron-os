//! VP9 (profile 0, 8-bit 4:2:0): superframe index and uncompressed frame
//! header of the VP9 bitstream specification, and YUV to RGBA conversion.
//! Tile data is not decoded: coded frames yield `Error::Unsupported`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod header;
#[cfg(test)]
mod tests;

use alloc::vec::Vec;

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

#[derive(Default)]
pub struct Decoder {
    refs: [Option<header::Reference>; 8],
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes one packet (a frame or a superframe) into the frames to show.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<Frame>, Error> {
        for data in superframe(packet)? {
            let h = header::parse(data, &self.refs)?;
            for (i, slot) in self.refs.iter_mut().enumerate() {
                if h.refresh & (1 << i) != 0 {
                    *slot = Some(h.reference);
                }
            }
        }
        Err(Error::Unsupported)
    }

    pub fn reset(&mut self) {
        *self = Self::new();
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
