//! AV1 still pictures, written from the published standard: everything a
//! frame may use that does not refer to other frames.

mod block;
mod entropy;
mod filter;
mod grain;
mod header;
mod predict;
mod tables;
mod transform;

use crate::{ImageError, MAX_PIXELS};
use alloc::vec::Vec;
use block::{Mi, Tile};
use entropy::Bits;
use header::{Frame, RESTORE_NONE, Sequence};

/// Samples of one component, 16 bits each whatever their depth.
#[derive(Clone)]
pub struct Plane {
    pub data: Vec<u16>,
    pub stride: usize,
    /// Size of the part that belongs to the picture's blocks.
    pub width: usize,
    pub height: usize,
}

impl Plane {
    fn new(width: usize, height: usize) -> Self {
        // Blocks may stick out of the picture.
        let stride = width.next_multiple_of(64) + 64;
        Self {
            data: alloc::vec![0; stride * (height.next_multiple_of(64) + 64)],
            stride,
            width,
            height,
        }
    }
}

/// How one unit of the restoration filter works.
#[derive(Clone, Copy, Default)]
struct Unit {
    kind: u8,
    wiener: [[i8; 3]; 2],
    set: u8,
    weights: [i8; 2],
}

/// A decoded picture, still in the colour space of the stream.
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// One plane, or luma and two of colour.
    pub planes: Vec<Plane>,
    pub depth: u32,
    pub sub_x: usize,
    pub sub_y: usize,
    pub primaries: u32,
    pub transfer: u32,
    pub matrix: u32,
    pub full_range: bool,
}

/// Decodes the last picture shown of a stream of open bitstream units.
pub fn decode(data: &[u8]) -> Result<Picture, ImageError> {
    let mut sequence: Option<Sequence> = None;
    let mut current: Option<Decoder> = None;
    let mut picture = None;
    let mut rest = data;
    while !rest.is_empty() {
        let mut b = Bits::new(rest);
        b.f(1);
        let kind = b.f(4);
        let extended = b.bit();
        let sized = b.bit();
        b.f(1);
        let mut layers = (0, 0);
        if extended {
            layers = (b.f(3), b.f(2));
            b.f(3);
        }
        let mut length = usize::MAX;
        if sized {
            length = 0;
            for i in 0..8 {
                let v = b.f(8) as usize;
                length |= (v & 0x7f) << (i * 7);
                if v & 0x80 == 0 {
                    break;
                }
            }
        }
        let start = b.bytes();
        let body = rest.get(start..).ok_or(ImageError::Truncated)?;
        let body = &body[..length.min(body.len())];
        rest = &rest[start + body.len()..];
        match kind {
            1 => sequence = Some(Sequence::parse(body)?),
            // Frame header, frame, tile group.
            3 | 6 | 4 => {
                let s = sequence.as_ref().ok_or(ImageError::Corrupt)?;
                let mut tiles = body;
                if kind != 4 && current.is_none() {
                    let mut b = Bits::new(body);
                    match Frame::parse(s, &mut b, layers) {
                        Ok(Some(h)) => current = Some(Decoder::new(s, h)?),
                        Ok(None) => continue,
                        // What follows the first picture needs it: an
                        // animation shows how it starts.
                        Err(_) if picture.is_some() => break,
                        Err(e) => return Err(e),
                    }
                    b.align();
                    tiles = body.get(b.bytes()..).ok_or(ImageError::Truncated)?;
                }
                if kind == 3 {
                    continue;
                }
                let d = current.as_mut().ok_or(ImageError::Corrupt)?;
                if d.tiles(tiles)?
                    && let Some(d) = current.take()
                    && d.frame.shown
                {
                    picture = Some(d.finish());
                }
            }
            _ => {}
        }
    }
    picture.ok_or(ImageError::Truncated)
}

struct Decoder {
    sequence: Sequence,
    frame: Frame,
    planes: Vec<Plane>,
    blocks: Vec<Mi>,
    /// Filter level changes of each block, when there are any.
    deltas: Vec<[i8; 4]>,
    /// Displacement of the cells copied from elsewhere.
    vectors: Vec<(i32, i32)>,
    /// Directional filter chosen for each 64x64 block.
    directions: Vec<i8>,
    units: [Vec<Unit>; 3],
    probabilities: Vec<u16>,
    next_tile: usize,
}

impl Decoder {
    fn new(s: &Sequence, h: Frame) -> Result<Self, ImageError> {
        if h.upscaled * h.height > MAX_PIXELS || h.upscaled > 1 << 15 || h.height > 1 << 15 {
            return Err(ImageError::TooLarge);
        }
        let planes = (0..s.planes())
            .map(|p| {
                let (sx, sy) = if p > 0 { (s.sub_x, s.sub_y) } else { (0, 0) };
                Plane::new(h.cols * 4 >> sx, h.rows * 4 >> sy)
            })
            .collect();
        let units = core::array::from_fn(|p| {
            if p >= s.planes() || h.restoration[p] == RESTORE_NONE {
                return Vec::new();
            }
            let (sx, sy) = if p > 0 { (s.sub_x, s.sub_y) } else { (0, 0) };
            let size = h.restoration_size[p];
            let count = Frame::units(size, (h.upscaled + sx) >> sx)
                * Frame::units(size, (h.height + sy) >> sy);
            alloc::vec![Unit::default(); count]
        });
        let cells = h.cols * h.rows;
        Ok(Self {
            sequence: s.clone(),
            planes,
            blocks: alloc::vec![Mi::default(); cells],
            deltas: alloc::vec![[0; 4]; if h.delta_lf_scale.is_some() { cells } else { 0 }],
            vectors: alloc::vec![(0, 0); if h.intrabc { cells } else { 0 }],
            directions: alloc::vec![-1; h.cols.div_ceil(16) * h.rows.div_ceil(16)],
            units,
            probabilities: entropy::probabilities(h.base_q as u8),
            next_tile: 0,
            frame: h,
        })
    }

    /// Decodes a group of tiles; true once the frame is complete.
    fn tiles(&mut self, data: &[u8]) -> Result<bool, ImageError> {
        let columns = self.frame.col_starts.len() - 1;
        let count = columns * (self.frame.row_starts.len() - 1);
        let mut b = Bits::new(data);
        let mut last = count - 1;
        if count > 1 && b.bit() {
            if b.f(self.frame.tile_bits) as usize != self.next_tile {
                return Err(ImageError::Corrupt);
            }
            last = b.f(self.frame.tile_bits) as usize;
        }
        b.align();
        let mut data = data.get(b.bytes()..).ok_or(ImageError::Truncated)?;
        if last >= count || last < self.next_tile {
            return Err(ImageError::Corrupt);
        }
        for tile in self.next_tile..=last {
            let mut size = data.len();
            if tile != last {
                let n = self.frame.tile_size_bytes;
                let field = data.get(..n).ok_or(ImageError::Truncated)?;
                size = field.iter().rev().fold(0, |v, &b| v << 8 | usize::from(b)) + 1;
                data = &data[n..];
            }
            let body = data.get(..size).ok_or(ImageError::Truncated)?;
            data = &data[size..];
            Tile::new(self, body, tile / columns, tile % columns).decode()?;
        }
        self.next_tile = last + 1;
        Ok(self.next_tile == count)
    }

    /// Runs the filters over the decoded blocks.
    fn finish(mut self) -> Picture {
        let (s, h) = (&self.sequence, &self.frame);
        filter::deblock(s, h, &mut self.planes, &self.blocks, &self.deltas);
        let filtered = filter::directional(s, h, &self.planes, &self.blocks, &self.directions);
        let restored = h.restoration != [RESTORE_NONE; 3];
        let upscale = |planes: &[Plane]| -> Vec<Plane> {
            let one = |(p, plane): (usize, &Plane)| {
                let (sx, sy) = if p > 0 { (s.sub_x, s.sub_y) } else { (0, 0) };
                let from = (h.width + sx) >> sx;
                let to = (h.upscaled + sx) >> sx;
                filter::upscale(plane, from, to, (h.height + sy) >> sy, s.depth)
            };
            planes.iter().enumerate().map(one).collect()
        };
        let mut after = filtered;
        if h.upscaled != h.width {
            after = Some(upscale(after.as_ref().unwrap_or(&self.planes)));
            if restored {
                self.planes = upscale(&self.planes);
            }
        }
        if restored {
            let from = after.as_ref().unwrap_or(&self.planes);
            after = Some(filter::restore(s, h, &self.planes, from, &self.units));
        }
        let mut picture = Picture {
            width: h.upscaled,
            height: h.height,
            planes: after.unwrap_or(self.planes),
            depth: s.depth,
            sub_x: s.sub_x,
            sub_y: s.sub_y,
            primaries: s.primaries,
            transfer: s.transfer,
            matrix: s.matrix,
            full_range: s.full_range,
        };
        if let Some(g) = &h.grain {
            g.apply(&mut picture);
        }
        picture
    }
}
