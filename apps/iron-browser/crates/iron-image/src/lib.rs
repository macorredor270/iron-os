//! IRON Browser image decoding, written from scratch (`#![no_std]` +
//! `alloc`): DEFLATE/zlib/gzip decompression shared with HTTP, and image
//! formats decoded to 8-bit RGBA.

#![no_std]

extern crate alloc;

pub mod canvas;
pub mod gif;
pub mod inflate;
pub mod jpeg;
mod math;
pub mod png;
pub mod svg;
mod vp8;
mod vp8_tables;
pub mod webp;

use alloc::vec::Vec;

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
}

impl Image {
    /// Width and height in pixels of the page.
    pub fn natural(&self) -> (usize, usize) {
        let side = |n: usize| ((n + self.density / 2) / self.density).max(1);
        (side(self.width), side(self.height))
    }

    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            rgba: alloc::vec![0; width * height * 4],
            density: 1,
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
    if svg::is_svg(data) {
        return svg::sharp(data);
    }
    Err(ImageError::Unsupported)
}
