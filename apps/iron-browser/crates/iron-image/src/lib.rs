//! IRON Browser image decoding, written from scratch (`#![no_std]` +
//! `alloc`): DEFLATE/zlib/gzip decompression shared with HTTP, and image
//! formats decoded to 8-bit RGBA.

#![no_std]

extern crate alloc;

pub mod av1;
pub mod avif;
pub mod canvas;
pub mod gif;
pub use iron_font::inflate;
pub mod jpeg;
mod math;
pub mod png;
pub mod svg;
mod vp8;
mod vp8_tables;
pub mod webp;

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

/// Largest image accepted (pixels): 4096 × 4096.
pub const MAX_PIXELS: usize = 4096 * 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError {
    /// Not a format this decoder reads (or a variant it does not support).
    Unsupported,
    Truncated,
    Corrupt,
    TooLarge,
}

/// A decoded image: 8-bit RGBA, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    /// Pixels per pixel of its natural size: more than 1 for small drawings,
    /// which pages like to enlarge.
    pub density: usize,
    /// A large drawing's source: it is kept small and drawn again when shown
    /// larger.
    pub vector: Option<Rc<Vector>>,
    /// The copy at the size it is shown at, for images that never change.
    pub kept: Option<Rc<Scaled>>,
}

/// Sizes of an image that are kept at once.
const MAX_SIZES: usize = 4;

/// An image at the sizes it is shown at.
#[derive(Debug, Default)]
pub struct Scaled {
    sizes: RefCell<Vec<(Size, Rc<Image>)>>,
}

impl PartialEq for Scaled {
    /// It is only a copy: it does not tell images apart.
    fn eq(&self, _: &Scaled) -> bool {
        true
    }
}

impl Eq for Scaled {}

/// Most pixels of a scaled copy that is kept.
const MAX_KEPT: usize = 1 << 22;

/// Width and height in pixels.
type Size = (usize, usize);

/// An SVG too large to keep drawn at its natural size.
#[derive(Debug, PartialEq, Eq)]
pub struct Vector {
    source: Vec<u8>,
    natural: Size,
    /// The last size asked for and its drawing, which may be smaller.
    last: RefCell<Option<(Size, Rc<Image>)>>,
}

impl Vector {
    /// The drawing at `width`x`height` pixels, remembering the last one.
    pub fn at(&self, width: usize, height: usize) -> Option<Rc<Image>> {
        let mut last = self.last.borrow_mut();
        let size = (width, height);
        if let Some((of, image)) = last.as_ref()
            && *of == size
        {
            return Some(image.clone());
        }
        let image = Rc::new(svg::render(&self.source, Some(size)).ok()?);
        *last = Some((size, image.clone()));
        Some(image)
    }
}

impl Image {
    /// The copy to draw at `width`x`height`, if this image keeps them.
    pub fn scaled(&self, width: usize, height: usize) -> Option<Rc<Image>> {
        let size = (width, height);
        if size == (self.width, self.height) || width.saturating_mul(height) > MAX_KEPT {
            return None;
        }
        let mut sizes = self.kept.as_ref()?.sizes.borrow_mut();
        if let Some((_, made)) = sizes.iter().find(|(of, _)| *of == size) {
            return Some(Rc::clone(made));
        }
        if sizes.len() == MAX_SIZES {
            sizes.remove(0);
        }
        let made = Rc::new(self.resized(size));
        sizes.push((size, Rc::clone(&made)));
        Some(made)
    }

    /// Every pixel the average of those it covers, or between the nearest
    /// ones when enlarged.
    fn resized(&self, (width, height): Size) -> Image {
        /// Which pixels of a line of `from` make each one of `to`, and how
        /// much of 4096 each weighs.
        fn shares(from: usize, to: usize) -> Vec<(usize, Vec<u32>)> {
            let ratio = from as f32 / to as f32;
            (0..to)
                .map(|i| {
                    let middle = (i as f32 + 0.5) * ratio;
                    // A tent half as wide as a pixel of the result at least.
                    let half = (ratio / 2.0).max(0.5);
                    let first = (middle - half).max(0.0) as usize;
                    let last = ((middle + half) as usize).min(from - 1);
                    let own = |k: usize| {
                        let (a, b) = (k as f32, k as f32 + 1.0);
                        (b.min(middle + half) - a.max(middle - half)).max(0.0)
                    };
                    let sum: f32 = (first..=last).map(own).sum();
                    let mut weights: Vec<u32> = (first..=last)
                        .map(|k| (own(k) / sum * 4096.0) as u32)
                        .collect();
                    let missing = 4096 - weights.iter().sum::<u32>().min(4096);
                    let middle = weights.len() / 2;
                    weights[middle] += missing;
                    (first, weights)
                })
                .collect()
        }
        let (across, down) = (shares(self.width, width), shares(self.height, height));
        let mut out = Image::new(width, height);
        // The rows of the source already scaled across, premultiplied.
        let mut rows: BTreeMap<usize, Vec<[u32; 4]>> = BTreeMap::new();
        for (y, (first, weights)) in down.iter().enumerate() {
            rows.retain(|row, _| row >= first);
            let mut line = alloc::vec![[0u32; 4]; width];
            for (k, &weight) in weights.iter().enumerate() {
                let row = rows.entry(first + k).or_insert_with(|| {
                    let at = (first + k) * self.width * 4;
                    let source = self.rgba[at..at + self.width * 4].as_chunks::<4>().0;
                    let one = |(from, weights): &(usize, Vec<u32>)| {
                        let mut sum = [0u32; 4];
                        for (&[r, g, b, a], w) in source[*from..].iter().zip(weights) {
                            let a = u32::from(a);
                            let wa = w * a;
                            sum[0] += u32::from(r) * wa / 255;
                            sum[1] += u32::from(g) * wa / 255;
                            sum[2] += u32::from(b) * wa / 255;
                            sum[3] += wa;
                        }
                        // Four bits more than a byte.
                        sum.map(|v| v >> 8)
                    };
                    across.iter().map(one).collect()
                });
                for (sum, v) in line.iter_mut().zip(row.iter()) {
                    for i in 0..4 {
                        sum[i] += v[i] * weight;
                    }
                }
            }
            let at = y * width * 4;
            let target = out.rgba[at..at + width * 4].as_chunks_mut::<4>().0;
            for (px, sum) in target.iter_mut().zip(line) {
                let a = sum[3];
                if a >= 1 << 15 {
                    let over = |v: u32| (v as u64 * 255 / u64::from(a)).min(255) as u8;
                    let alpha = ((a + (1 << 15)) >> 16).min(255) as u8;
                    *px = [over(sum[0]), over(sum[1]), over(sum[2]), alpha];
                }
            }
        }
        out
    }

    /// Width and height in pixels of the page.
    pub fn natural(&self) -> (usize, usize) {
        if let Some(v) = &self.vector {
            return v.natural;
        }
        let side = |n: usize| ((n + self.density / 2) / self.density).max(1);
        (side(self.width), side(self.height))
    }

    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            rgba: alloc::vec![0; width * height * 4],
            density: 1,
            vector: None,
            kept: None,
        }
    }

    pub fn get(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.width + x) * 4;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }

    pub fn set(&mut self, x: usize, y: usize, px: [u8; 4]) {
        if x < self.width && y < self.height {
            let i = (y * self.width + x) * 4;
            self.rgba[i..i + 4].copy_from_slice(&px);
        }
    }
}

/// Decodes any supported format, recognised by its first bytes.
pub fn decode(data: &[u8]) -> Result<Image, ImageError> {
    let mut image = read(data)?;
    image.kept = Some(Rc::default());
    Ok(image)
}

fn read(data: &[u8]) -> Result<Image, ImageError> {
    if png::is_png(data) {
        return png::decode(data);
    }
    if jpeg::is_jpeg(data) {
        return jpeg::decode(data);
    }
    if gif::is_gif(data) {
        return gif::decode(data);
    }
    if webp::is_webp(data) {
        return webp::decode(data);
    }
    if avif::is_avif(data) {
        return avif::decode(data);
    }
    if svg::is_svg(data) {
        return svg::sharp(data);
    }
    Err(ImageError::Unsupported)
}
