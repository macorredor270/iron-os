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
}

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
    if avif::is_avif(data) {
        return avif::decode(data);
    }
    if svg::is_svg(data) {
        return svg::sharp(data);
    }
    Err(ImageError::Unsupported)
}
