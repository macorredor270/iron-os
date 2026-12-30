//! IRON Browser painting: platform-independent display list, software
//! rasterizer and image encoders (PPM, PNG). `#![no_std]` + `alloc`.
//!
//! The PNG encoder writes RGB 8-bit images with stored (uncompressed)
//! deflate blocks; CRC-32 and Adler-32 are implemented here.

#![no_std]

extern crate alloc;

mod boxes;
mod effects;
pub mod font;
pub mod logo;
mod shadow;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use iron_dom::NodeId;
use iron_font::FontSet;
pub use iron_image::Image;
use iron_layout::{ADVANCE, ASCENT_PAD, Color, Effects, Gradient, Length, ObjectFit, Rect, Shape};

pub use boxes::{
    build_display_list, build_display_list_with_backgrounds, build_display_list_with_images,
    canvas_background,
};
pub use effects::filter_rgba;

/// Largest canvas accepted by the rasterizer, in pixels.
pub const MAX_PIXELS: usize = 4096 * 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayItem {
    Rect {
        rect: Rect,
        color: Color,
    },
    /// `y` is the top of the line box slot (glyph row 0 starts `ASCENT_PAD` below).
    Text {
        x: i32,
        y: i32,
        text: String,
        color: Color,
        scale: i32,
        bold: bool,
        /// 0: the monospace bitmap font at `scale`; otherwise IRON Sans at
        /// this many pixels, baseline `iron_font::line_metrics(px).ascent`
        /// below `y`.
        px: i32,
        /// The page's own fonts, with their own baseline.
        font: Option<Rc<FontSet>>,
        /// `letter-spacing`, in thousandths of a pixel.
        spacing: i32,
    },
    /// Starts clipping every following item to `rect` until the matching
    /// `ClipEnd` (`overflow: hidden`).
    Clip {
        rect: Rect,
        /// Below 255 the items up to the matching `ClipEnd` are an `opacity`
        /// group, blended as a whole.
        alpha: u8,
        /// Corner radii that everything but text is cut to.
        radius: [i32; 4],
    },
    /// Starts a group that ends at its `ClipEnd` and shows only as far as
    /// `items`, painted over nothing, are opaque (`mask`).
    Mask {
        rect: Rect,
        items: Vec<DisplayItem>,
    },
    /// Ends the innermost `Clip` or `Mask`.
    ClipEnd,
    /// A box with rounded corners (`border-radius`), antialiased: `fill`
    /// inside, a ring of `border` pixels in `border_color` along the edge.
    RoundRect {
        rect: Rect,
        /// Top-left, top-right, bottom-right, bottom-left.
        radius: [i32; 4],
        fill: Color,
        border: i32,
        border_color: Color,
        /// Painted instead of `fill`.
        gradient: Option<Gradient>,
    },
    /// The 1-bit IRON logo with its top-left corner at (`x`, `y`).
    Logo {
        x: i32,
        y: i32,
        color: Color,
    },
    /// A decoded image scaled into `rect` according to `fit`.
    Image {
        rect: Rect,
        image: Rc<Image>,
        fit: ObjectFit,
        position: [Length; 2],
    },
    /// A `box-shadow`, blurred when `blur` is greater than zero.
    Shadow {
        rect: Rect,
        radius: i32,
        blur: i32,
        color: Color,
        /// The box casting it: an outer shadow never paints under it, and
        /// an `inset` one only inside it.
        hole: (Rect, [i32; 4]),
        inset: bool,
    },
    /// A box painted apart to be filtered, clipped, turned or blended.
    Layer {
        /// All it can paint over.
        rect: Rect,
        /// Where `items` paint before any transform.
        source: Rect,
        /// The point transforms turn about.
        origin: (i32, i32),
        /// The border box and its corners.
        area: (Rect, [i32; 4]),
        effect: Rc<Effects>,
        items: Vec<DisplayItem>,
    },
}

/// The decoded image of an `<img>` element, if loaded.
pub type Images<'a> = &'a dyn Fn(NodeId) -> Option<Rc<Image>>;

/// The decoded image of a background `url()`, by its `StyleMap` key.
pub type Backgrounds<'a> = &'a dyn Fn(u32) -> Option<Rc<Image>>;

fn no_images(_: NodeId) -> Option<Rc<Image>> {
    None
}

impl DisplayItem {
    pub fn translate(&mut self, dx: i32, dy: i32) {
        match self {
            DisplayItem::Rect { rect, .. }
            | DisplayItem::Image { rect, .. }
            | DisplayItem::RoundRect { rect, .. } => {
                rect.x += dx;
                rect.y += dy;
            }
            DisplayItem::Text { x, y, .. } | DisplayItem::Logo { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            DisplayItem::Clip { rect, .. } => {
                rect.x += dx;
                rect.y += dy;
            }
            DisplayItem::Shadow { rect, hole, .. } => {
                for r in [rect, &mut hole.0] {
                    r.x += dx;
                    r.y += dy;
                }
            }
            DisplayItem::Mask { rect, items } => {
                rect.x += dx;
                rect.y += dy;
                for item in items {
                    item.translate(dx, dy);
                }
            }
            DisplayItem::Layer {
                rect,
                source,
                origin,
                area,
                items,
                ..
            } => {
                for r in [rect, source, &mut area.0] {
                    r.x += dx;
                    r.y += dy;
                }
                origin.0 += dx;
                origin.1 += dy;
                for item in items {
                    item.translate(dx, dy);
                }
            }
            DisplayItem::ClipEnd => {}
        }
    }
}

/// Lays `color` at alpha `a` (0 to 255) over an RGB pixel.
#[inline]
fn blend_over(pixel: &mut [u8], color: Color, a: u32) {
    match a {
        0 => {}
        255 => pixel.copy_from_slice(&[color.r, color.g, color.b]),
        _ => {
            for (below, v) in pixel.iter_mut().zip([color.r, color.g, color.b]) {
                *below = ((u32::from(v) * a + u32::from(*below) * (255 - a)) / 255) as u8;
            }
        }
    }
}

/// `rect` touches a corner that `round` cuts away.
fn reaches_corners((outer, radius): Round, rect: Rect) -> bool {
    let r = radius.into_iter().max().unwrap_or(0);
    let near = |start: i32, length: i32, at: i32, size: i32| {
        at < start + r || at.saturating_add(size) > start + length - r
    };
    near(outer.x, outer.w, rect.x, rect.w) && near(outer.y, outer.h, rect.y, rect.h)
}

/// How much of pixel (`x`, `y`) lies inside the rounded corners of `rect`.
fn coverage(rect: Rect, radius: [i32; 4], x: i32, y: i32) -> f32 {
    // Most pixels are in the cross between the corners: told without floats.
    let reach = radius.into_iter().fold(0, i32::max);
    let between =
        |at: i32, start: i32, length: i32| at >= start + reach && at < start + length - reach;
    if between(x, rect.x, rect.w) || between(y, rect.y, rect.h) {
        return 1.0;
    }
    let half = (rect.w.min(rect.h) / 2).max(0);
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let (left, top) = (px - rect.x as f32, py - rect.y as f32);
    let (right, bottom) = (rect.w as f32 - left, rect.h as f32 - top);
    let corners = [(left, top), (right, top), (right, bottom), (left, bottom)];
    for (r, (dx, dy)) in radius.into_iter().zip(corners) {
        let r = r.clamp(0, half) as f32;
        if dx < r && dy < r {
            let d = iron_font::math::sqrt((r - dx) * (r - dx) + (r - dy) * (r - dy));
            return (r - d + 0.5).clamp(0.0, 1.0);
        }
    }
    1.0
}

/// The angle from the `up` axis towards `right`, in turns from 0 to 1.
fn turn(right: f32, up: f32) -> f32 {
    let (x, y) = (right.abs(), up.abs());
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    let z = x.min(y) / x.max(y);
    // `atan` over 0..=1, within 0.3 degrees.
    let small = z * (0.125 - (z - 1.0) * (0.0389 + 0.0106 * z));
    let from_up = if x <= y { small } else { 0.25 - small };
    let half = if up >= 0.0 { from_up } else { 0.5 - from_up };
    if right >= 0.0 { half } else { 1.0 - half }
}

/// Color of `g` at pixel (`x`, `y`) of `rect`.
fn gradient_at(g: &Gradient, rect: Rect, x: f32, y: f32) -> Color {
    let (w, h) = (rect.w as f32, rect.h as f32);
    let (x, y) = (x - rect.x as f32, y - rect.y as f32);
    // How far along, and how long the gradient line is in pixels.
    let (at, length) = match g.shape {
        Shape::Conic { from, center } => {
            let resolve = |l: Length, of: i32| l.resolve(of).unwrap_or(0) as f32;
            let (cx, cy) = (resolve(center[0], rect.w), resolve(center[1], rect.h));
            // Turns clockwise from straight up.
            let at = turn(x - cx, cy - y) - (from.rem_euclid(360)) as f32 / 360.0;
            (if at < 0.0 { at + 1.0 } else { at }, 1.0)
        }
        Shape::Linear(dx, dy) => {
            let (dx, dy) = (dx as f32 / 1000.0, dy as f32 / 1000.0);
            // The line spans the box's projection on its direction.
            let length = (w * dx.abs() + h * dy.abs()).max(1.0);
            let at = ((x - w / 2.0) * dx + (y - h / 2.0) * dy) / length + 0.5;
            (at, length)
        }
        Shape::Radial {
            center,
            radii,
            circle,
        } => {
            let resolve = |l: Length, of: i32| l.resolve(of).unwrap_or(0) as f32;
            let (cx, cy) = (resolve(center[0], rect.w), resolve(center[1], rect.h));
            let far = (cx.max(w - cx), cy.max(h - cy));
            let (rx, ry) = match radii {
                Some([a, b]) => (resolve(a, rect.w), resolve(b, rect.h)),
                None if circle => {
                    let corner = iron_font::math::sqrt(far.0 * far.0 + far.1 * far.1);
                    (corner, corner)
                }
                // The ellipse through the corner, as wide as it is far.
                None => {
                    let root = core::f32::consts::SQRT_2;
                    (far.0 * root, far.1 * root)
                }
            };
            let (rx, ry) = match circle {
                true => (rx.min(ry), rx.min(ry)),
                false => (rx, ry),
            };
            let (dx, dy) = ((x - cx) / rx.max(0.5), (y - cy) / ry.max(0.5));
            (iron_font::math::sqrt(dx * dx + dy * dy), rx)
        }
    };
    let mut at = (at.clamp(-100.0, 100.0) * 100_000.0) as i32;
    let resolved = g.stops_along(length as i32);
    let stops = &resolved[..usize::from(g.len)];
    if g.repeating {
        let (first, last) = (stops[0].1, stops[stops.len() - 1].1);
        at = first + (at - first).rem_euclid((last - first).max(1));
    }
    match stops.iter().position(|s| s.1 >= at) {
        Some(0) => stops[0].0,
        None => stops[stops.len() - 1].0,
        Some(n) => mix(stops[n - 1], stops[n], at),
    }
}

fn mix(a: (Color, i32), b: (Color, i32), at: i32) -> Color {
    let span = i64::from(b.1 - a.1).max(1);
    let t = i64::from(at - a.1);
    // Premultiplied: a transparent stop lends no colour to the blend.
    let (wa, wb) = (i64::from(a.0.a) * (span - t), i64::from(b.0.a) * t);
    let channel = |x: u8, y: u8| {
        let sum = i64::from(x) * wa + i64::from(y) * wb;
        (sum / (wa + wb).max(1)) as u8
    };
    Color {
        r: channel(a.0.r, b.0.r),
        g: channel(a.0.g, b.0.g),
        b: channel(a.0.b, b.0.b),
        a: ((wa + wb) / span) as u8,
    }
}

/// Deterministic text dump of a display list.
pub fn dump_display_list(list: &[DisplayItem]) -> String {
    let mut out = String::new();
    for item in list {
        match item {
            DisplayItem::Clip { rect, .. } => out.push_str(&format!(
                "clip x={} y={} w={} h={}\n",
                rect.x, rect.y, rect.w, rect.h
            )),
            DisplayItem::Layer { rect, items, .. } => {
                let Rect { x, y, w, h } = rect;
                out.push_str(&format!("layer x={x} y={y} w={w} h={h}\n"));
                out.push_str(&dump_display_list(items));
            }
            DisplayItem::Mask { rect, .. } => out.push_str(&format!(
                "mask x={} y={} w={} h={}\n",
                rect.x, rect.y, rect.w, rect.h
            )),
            DisplayItem::ClipEnd => out.push_str("clip-end\n"),
            DisplayItem::Rect { rect, color } => out.push_str(&format!(
                "rect x={} y={} w={} h={} {}\n",
                rect.x, rect.y, rect.w, rect.h, color
            )),
            DisplayItem::RoundRect {
                rect,
                radius,
                fill,
                border,
                border_color,
                ..
            } => out.push_str(&format!(
                "round x={} y={} w={} h={} r={} {fill} border={border} {border_color}\n",
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                if radius.iter().all(|r| r == &radius[0]) {
                    format!("{}", radius[0])
                } else {
                    format!("{radius:?}")
                },
            )),
            DisplayItem::Text {
                x,
                y,
                text,
                color,
                scale,
                bold,
                px,
                ..
            } => {
                if *px > 0 {
                    out.push_str(&format!("text x={x} y={y} px={px} {color}"));
                } else {
                    out.push_str(&format!("text x={x} y={y} scale={scale} {color}"));
                }
                out.push_str(if *bold { " bold " } else { " " });
                iron_dom::push_quoted(&mut out, text);
                out.push('\n');
            }
            DisplayItem::Logo { x, y, color } => {
                out.push_str(&format!(
                    "logo x={x} y={y} {}x{} {color}\n",
                    logo::WIDTH,
                    logo::HEIGHT
                ));
            }
            DisplayItem::Image {
                rect, image, fit, ..
            } => out.push_str(&format!(
                "image x={} y={} w={} h={} from {}x{} {fit:?}\n",
                rect.x, rect.y, rect.w, rect.h, image.width, image.height
            )),
            DisplayItem::Shadow {
                rect,
                radius,
                blur,
                color,
                ..
            } => out.push_str(&format!(
                "shadow x={} y={} w={} h={} radius={radius} blur={blur} {color}\n",
                rect.x, rect.y, rect.w, rect.h
            )),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Rasterizer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaintError {
    CanvasTooLarge { width: i32, height: i32 },
}

impl core::fmt::Display for PaintError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::CanvasTooLarge { width, height } => {
                write!(f, "canvas {width}x{height} exceeds {MAX_PIXELS} pixels")
            }
        }
    }
}

/// How opaque `items` are at each pixel of `rect`.
fn silhouette(rect: Rect, items: &[DisplayItem]) -> Vec<u8> {
    let Ok(mut canvas) = Canvas::new(rect.w, rect.h, Color::BLACK) else {
        return alloc::vec![255; rect.w as usize * rect.h as usize];
    };
    canvas.silhouette = true;
    let mut items = items.to_vec();
    for item in &mut items {
        item.translate(-rect.x, -rect.y);
    }
    canvas.paint(&items);
    canvas.pixels.iter().step_by(3).copied().collect()
}

/// Destination rectangle and optional crop for `object-fit` inside `rect`.
fn fitted_image(
    rect: Rect,
    image: &Image,
    fit: ObjectFit,
    position: [Length; 2],
) -> (Rect, Option<Rect>) {
    if rect.w <= 0 || rect.h <= 0 || image.width == 0 || image.height == 0 {
        return (rect, None);
    }
    let (iw, ih) = image.natural();
    let (iw, ih) = (iw as i64, ih as i64);
    let (bw, bh) = (rect.w as i64, rect.h as i64);
    let center = |w: i64, h: i64| Rect {
        x: rect.x + position[0].resolve((bw - w) as i32).unwrap_or(0),
        y: rect.y + position[1].resolve((bh - h) as i32).unwrap_or(0),
        w: w as i32,
        h: h as i32,
    };
    let scale_by_width = || (bw, ih * bw / iw);
    let scale_by_height = || (iw * bh / ih, bh);
    // The box is wider than the image (aspect ratio) when this holds.
    let wide_box = bw * ih > bh * iw;
    match fit {
        ObjectFit::Fill => (rect, None),
        ObjectFit::Contain => {
            let (w, h) = if wide_box {
                scale_by_height()
            } else {
                scale_by_width()
            };
            (center(w, h), None)
        }
        ObjectFit::Cover => {
            let (w, h) = if wide_box {
                scale_by_width()
            } else {
                scale_by_height()
            };
            (center(w, h), Some(rect))
        }
        ObjectFit::None => (center(iw, ih), Some(rect)),
        ObjectFit::ScaleDown => {
            let (w, h) = if wide_box {
                scale_by_height()
            } else {
                scale_by_width()
            };
            if w >= iw {
                (center(iw, ih), Some(rect))
            } else {
                (center(w, h), None)
            }
        }
    }
}

/// A rectangle and the radii of its corners.
type Round = (Rect, [i32; 4]);

/// How much of a group shows over what was there.
#[derive(Debug, Clone)]
enum Veil {
    Opacity(u8),
    /// One byte per pixel of the group.
    Mask(Vec<u8>),
}

/// An RGB framebuffer, 3 bytes per pixel, rows top to bottom.
#[derive(Debug, Clone)]
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
    /// Rasterized IRON Sans glyphs by (character, pixels, bold).
    glyphs: BTreeMap<(char, i32, bool, u32), Option<Rc<iron_font::Coverage>>>,
    /// Current clip rectangle (`overflow: hidden`), intersected with the canvas.
    clip: Option<Rect>,
    /// Rounded corners of the innermost clip that has them.
    // shortcut: rounded clips inside others forget the outer corners.
    round: Option<Round>,
    /// Open clips, so `Clip`/`ClipEnd` work even when each item is painted
    /// with its own `paint` call (the graphical interfaces do that).
    clips: Vec<(Rect, Option<Round>)>,
    /// Open groups: the pixels underneath, to blend with at the end.
    groups: Vec<Option<(Rect, Vec<u8>, Veil)>>,
    /// Everything is painted white: the canvas is a mask.
    silhouette: bool,
    /// How many layers this canvas is inside.
    depth: u8,
}

/// Canvases are equal when their pixels are (the glyph cache does not count).
impl PartialEq for Canvas {
    fn eq(&self, other: &Self) -> bool {
        (self.width, self.height) == (other.width, other.height) && self.pixels == other.pixels
    }
}

impl Eq for Canvas {}

impl Canvas {
    pub fn new(width: i32, height: i32, fill: Color) -> Result<Self, PaintError> {
        let too_large = PaintError::CanvasTooLarge { width, height };
        if width <= 0 || height <= 0 {
            return Err(too_large);
        }
        let (w, h) = (width as usize, height as usize);
        if w.checked_mul(h).is_none_or(|n| n > MAX_PIXELS) {
            return Err(too_large);
        }
        let pixels = [fill.r, fill.g, fill.b].repeat(w * h);
        Ok(Self {
            width: w,
            height: h,
            pixels,
            glyphs: BTreeMap::new(),
            clip: None,
            round: None,
            clips: Vec::new(),
            groups: Vec::new(),
            silhouette: false,
            depth: 0,
        })
    }

    pub fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        let i = (y * self.width + x) * 3;
        [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2]]
    }

    /// Fills `rect` clipped to the canvas. Transparent colours are skipped.
    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        if color.is_transparent() {
            return;
        }
        if self.round.is_some_and(|round| reaches_corners(round, rect)) {
            self.fill_shape(rect, [0; 4], 0, color, None, |_, _| color);
            return;
        }
        let a = u32::from(color.a);
        let mut x0 = rect.x.max(0);
        let mut y0 = rect.y.max(0);
        let mut x1 = (i64::from(rect.x) + i64::from(rect.w)).clamp(0, self.width as i64) as i32;
        let mut y1 = (i64::from(rect.y) + i64::from(rect.h)).clamp(0, self.height as i64) as i32;
        if let Some(clip) = self.clip {
            x0 = x0.max(clip.x);
            y0 = y0.max(clip.y);
            x1 = x1.min(clip.x + clip.w);
            y1 = y1.min(clip.y + clip.h);
        }
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let stride = self.width * 3;
        let (from, to) = (x0 as usize * 3, x1 as usize * 3);
        let rows = &mut self.pixels[y0 as usize * stride..y1 as usize * stride];
        if a == 255 {
            // Build the first row once and copy it over the others.
            let (first, rest) = rows.split_at_mut(stride);
            let first = &mut first[from..to];
            for pixel in first.as_chunks_mut::<3>().0 {
                pixel.copy_from_slice(&[color.r, color.g, color.b]);
            }
            for row in rest.chunks_exact_mut(stride) {
                row[from..to].copy_from_slice(first);
            }
            return;
        }
        for row in rows.chunks_exact_mut(stride) {
            for pixel in row[from..to].as_chunks_mut::<3>().0 {
                for (below, v) in pixel.iter_mut().zip([color.r, color.g, color.b]) {
                    *below = ((u32::from(v) * a + u32::from(*below) * (255 - a)) / 255) as u8;
                }
            }
        }
    }

    pub fn draw_text(&mut self, x: i32, y: i32, text: &str, color: Color, scale: i32, bold: bool) {
        let mut pen = x;
        let top = y + ASCENT_PAD * scale;
        for c in text.chars() {
            if pen >= self.width as i32 {
                break;
            }
            let rows = font::glyph(c);
            for (row, bits) in rows.iter().enumerate() {
                for col in 0..5 {
                    if bits & (0b10000 >> col) != 0 {
                        let px = pen + col * scale;
                        let py = top + row as i32 * scale;
                        let w = if bold { scale + (scale + 1) / 2 } else { scale };
                        self.fill_rect(
                            Rect {
                                x: px,
                                y: py,
                                w,
                                h: scale,
                            },
                            color,
                        );
                    }
                }
            }
            pen += ADVANCE * scale;
        }
    }

    /// Draws `text` in IRON Sans at `px` pixels, antialiased and blended
    /// over what is below, with the line slot's top at `y`.
    pub fn draw_sans(&mut self, x: i32, y: i32, text: &str, color: Color, px: i32, bold: bool) {
        let run = iron_font::Run {
            font: None,
            px,
            bold,
            spacing: 0,
        };
        self.draw_run(x, y, text, color, run);
    }

    /// [`Canvas::draw_sans`] with any font.
    pub fn draw_run(&mut self, x: i32, y: i32, text: &str, color: Color, run: iron_font::Run<'_>) {
        let (px, bold) = (run.px, run.bold);
        let (metrics, id) = match run.font {
            Some(font) => (font.line_metrics(px), font.id),
            None => (iron_font::line_metrics(px), 0),
        };
        let baseline = y + metrics.ascent;
        run.set(text, |c, pen| {
            let left = x + iron_font::math::floor(pen + 0.5) as i32;
            if left - px >= self.width as i32 {
                return;
            }
            let glyph = self
                .glyphs
                .entry((c, px, bold, id))
                .or_insert_with(|| {
                    let ink = match run.font {
                        Some(font) => font.glyph(c, px),
                        None => iron_font::render(c.encode_utf8(&mut [0; 4]), px, bold),
                    };
                    ink.map(Rc::new)
                })
                .clone();
            if let Some(g) = glyph {
                self.blend_mask(left + g.x, baseline + g.y, &g, color);
            }
        });
    }

    fn blend_mask(&mut self, left: i32, top: i32, mask: &iron_font::Coverage, color: Color) {
        let (cw, ch) = (self.width as i32, self.height as i32);
        let opacity = u32::from(color.a);
        for my in 0..mask.height {
            let y = top + my as i32;
            if y < 0 || y >= ch {
                continue;
            }
            for mx in 0..mask.width {
                let x = left + mx as i32;
                if x < 0 || x >= cw {
                    continue;
                }
                if let Some(clip) = self.clip
                    && (x < clip.x || y < clip.y || x >= clip.x + clip.w || y >= clip.y + clip.h)
                {
                    continue;
                }
                let a = u32::from(mask.at(mx, my)) * opacity / 255;
                if a == 0 {
                    continue;
                }
                let i = (y as usize * self.width + x as usize) * 3;
                for (k, v) in [color.r, color.g, color.b].into_iter().enumerate() {
                    let below = u32::from(self.pixels[i + k]);
                    self.pixels[i + k] = ((u32::from(v) * a + below * (255 - a)) / 255) as u8;
                }
            }
        }
    }

    /// Fills a rounded rectangle with antialiased corners: `fill` inside
    /// and a `border`-pixel ring in `border_color`.
    pub fn fill_round_rect(
        &mut self,
        rect: Rect,
        radius: i32,
        fill: Color,
        border: i32,
        border_color: Color,
    ) {
        self.fill_shape(rect, [radius; 4], border, border_color, None, |_, _| fill);
    }

    /// [`Canvas::fill_round_rect`] with the inside color chosen per pixel.
    /// The pixels in `skip` are not visited.
    fn fill_shape(
        &mut self,
        rect: Rect,
        radius: [i32; 4],
        border: i32,
        border_color: Color,
        skip: Option<Rect>,
        fill_at: impl Fn(f32, f32) -> Color,
    ) {
        let (cw, ch) = (self.width as i32, self.height as i32);
        let (mut x0, mut x1) = (rect.x.max(0), (rect.x + rect.w).min(cw));
        let (mut y0, mut y1) = (rect.y.max(0), (rect.y + rect.h).min(ch));
        if let Some(clip) = self.clip {
            x0 = x0.max(clip.x);
            x1 = x1.min(clip.x + clip.w);
            y0 = y0.max(clip.y);
            y1 = y1.min(clip.y + clip.h);
        }
        let round = self.round.filter(|&round| reaches_corners(round, rect));
        let half = (rect.w.min(rect.h) / 2).max(0);
        let corners = radius.map(|r| r.clamp(0, half) as f32);
        let (hw, hh) = (rect.w as f32 / 2.0, rect.h as f32 / 2.0);
        let (cx, cy) = (rect.x as f32 + hw, rect.y as f32 + hh);
        let b = border.max(0) as f32;
        // Signed distance to a rounded box of half size (w, h), radius r.
        let distance = |px: f32, py: f32, w: f32, h: f32, r: f32| {
            let qx = (px - cx).abs() - (w - r);
            let qy = (py - cy).abs() - (h - r);
            let outside =
                iron_font::math::sqrt(qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0));
            outside + qx.max(qy).min(0.0) - r
        };
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // At least this far from the sides (and `border` from the top and
        // bottom) a pixel is wholly inside: no distance to work out.
        let reach = |radii: [i32; 4]| radii.into_iter().fold(0, i32::max);
        let edge = border.max(0);
        let margin = reach(radius).min(half).max(edge);
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let mut whole = (0, 0);
            if y >= rect.y + edge && y < rect.y + rect.h - edge {
                whole = (rect.x + margin, rect.x + rect.w - margin);
                if let Some((r, radii)) = round {
                    let reach = reach(radii);
                    if y < r.y + reach || y >= r.y + r.h - reach {
                        whole = (whole.0.max(r.x + reach), whole.1.min(r.x + r.w - reach));
                    }
                }
            }
            let spans = match skip.filter(|s| s.w > 0 && y >= s.y && y < s.y + s.h) {
                Some(s) => [(x0, x1.min(s.x)), (x0.max(s.x + s.w), x1)],
                None => [(x0, x1), (x1, x1)],
            };
            for (from, to) in spans.into_iter().filter(|(from, to)| from < to) {
                let first = whole.0.clamp(from, to);
                let last = whole.1.clamp(first, to);
                for x in (from..first).chain(last..to) {
                    let px = x as f32 + 0.5;
                    // The radius of the corner in this quadrant.
                    let r = corners[match (px < cx, py < cy) {
                        (true, true) => 0,
                        (false, true) => 1,
                        (false, false) => 2,
                        (true, false) => 3,
                    }];
                    let outer = (0.5 - distance(px, py, hw, hh, r)).clamp(0.0, 1.0);
                    let cut = round.map_or(1.0, |(r, radius)| coverage(r, radius, x, y));
                    if outer * cut <= 0.0 {
                        continue;
                    }
                    let inner = if b > 0.0 {
                        (0.5 - distance(px, py, hw - b, hh - b, (r - b).max(0.0))).clamp(0.0, 1.0)
                    } else {
                        outer
                    };
                    let i = (y as usize * self.width + x as usize) * 3;
                    let fill = fill_at(px, py);
                    for (layer, coverage) in [(border_color, outer - inner), (fill, inner)] {
                        let a = (coverage * cut * f32::from(layer.a) + 0.5) as u32;
                        let layer = if self.silhouette { Color::WHITE } else { layer };
                        blend_over(&mut self.pixels[i..i + 3], layer, a);
                    }
                }
                let row = y as usize * self.width;
                let pixels =
                    &mut self.pixels[(row + first as usize) * 3..(row + last as usize) * 3];
                for (x, pixel) in (first..last).zip(pixels.as_chunks_mut::<3>().0) {
                    let fill = fill_at(x as f32 + 0.5, py);
                    let layer = if self.silhouette { Color::WHITE } else { fill };
                    blend_over(pixel, layer, u32::from(fill.a));
                }
            }
        }
    }

    pub fn draw_logo(&mut self, x: i32, y: i32, color: Color) {
        for ly in 0..logo::HEIGHT {
            for lx in 0..logo::WIDTH {
                if logo::pixel(lx, ly) {
                    self.fill_rect(
                        Rect {
                            x: x + lx as i32,
                            y: y + ly as i32,
                            w: 1,
                            h: 1,
                        },
                        color,
                    );
                }
            }
        }
    }

    /// Draws `image` scaled to `rect` (bilinear), blending its alpha over
    /// what is below; clipped to the canvas.
    pub fn draw_image(&mut self, rect: Rect, image: &Image) {
        self.draw_image_clipped(rect, image, None);
    }

    /// Draws a `box-shadow`.
    pub fn draw_shadow(&mut self, rect: Rect, radius: i32, blur: i32, color: Color) {
        self.shadow(rect, radius, blur, color, None);
    }

    fn shadow(
        &mut self,
        rect: Rect,
        radius: i32,
        blur: i32,
        color: Color,
        hole: Option<(Rect, [i32; 4])>,
    ) {
        if color.a == 0 || rect.w <= 0 || rect.h <= 0 {
            return;
        }
        if blur > 0 {
            return self.blurred(rect, radius, blur, color, hole, false);
        }
        // `color` outside the box that casts the shadow.
        let outside = |x: f32, y: f32| match hole {
            Some((r, radii))
                if (r.x..r.x + r.w).contains(&(x as i32))
                    && (r.y..r.y + r.h).contains(&(y as i32))
                    && coverage(r, radii, x as i32, y as i32) >= 0.5 =>
            {
                Color::TRANSPARENT
            }
            _ => color,
        };
        // The band between the caster's corners shows none of its shadow.
        let under = hole.map(|(r, radii)| {
            let reach = radii.into_iter().fold(0, i32::max);
            Rect {
                y: r.y + reach,
                h: r.h - 2 * reach,
                ..r
            }
        });
        self.fill_shape(rect, [radius.max(0); 4], 0, color, under, outside);
    }

    /// Draws `image` inside `box_rect` honouring `object-fit`.
    pub fn draw_image_fitted(&mut self, box_rect: Rect, image: &Image, fit: ObjectFit) {
        let center = [Length::Percent(50_000); 2];
        self.draw_image_positioned(box_rect, image, fit, center);
    }

    /// [`Canvas::draw_image_fitted`] placed by `object-position`.
    pub fn draw_image_positioned(
        &mut self,
        box_rect: Rect,
        image: &Image,
        fit: ObjectFit,
        position: [Length; 2],
    ) {
        let (dest, clip) = fitted_image(box_rect, image, fit, position);
        self.draw_image_clipped(dest, image, clip);
    }

    fn draw_image_clipped(&mut self, rect: Rect, image: &Image, clip: Option<Rect>) {
        if rect.w <= 0 || rect.h <= 0 || image.width == 0 || image.height == 0 {
            return;
        }
        // A drawing shown larger than it is kept is drawn again at that size.
        let (w, h) = (rect.w as usize, rect.h as usize);
        let redrawn = image
            .vector
            .as_ref()
            .filter(|_| w > image.width || h > image.height)
            .and_then(|v| v.at(w, h));
        let image = redrawn.as_deref().unwrap_or(image);
        let scaled = image.scaled(w, h);
        let image = scaled.as_deref().unwrap_or(image);
        let (cw, ch) = (self.width as i32, self.height as i32);
        let (mut x0, mut x1) = (rect.x.max(0), (rect.x + rect.w).min(cw));
        let (mut y0, mut y1) = (rect.y.max(0), (rect.y + rect.h).min(ch));
        if let Some(clip) = clip {
            x0 = x0.max(clip.x);
            x1 = x1.min(clip.x + clip.w);
            y0 = y0.max(clip.y);
            y1 = y1.min(clip.y + clip.h);
        }
        if let Some(clip) = self.clip {
            x0 = x0.max(clip.x);
            x1 = x1.min(clip.x + clip.w);
            y0 = y0.max(clip.y);
            y1 = y1.min(clip.y + clip.h);
        }
        if (image.width, image.height) == (w, h) {
            return self.draw_pixels(rect, image, (x0, y0, x1, y1));
        }
        let (iw, ih) = (image.width as i64, image.height as i64);
        // Reduced to half or less, a pixel averages several of the image.
        let samples = |from: i64, to: i32| (from / to as i64).clamp(1, 4);
        let (nx, ny) = (samples(iw, rect.w), samples(ih, rect.h));
        for y in y0..y1 {
            // Source position in 1/256 pixels (pixel centres aligned).
            let sy = (((y - rect.y) as i64 * 2 + 1) * ih * 128 / rect.h as i64 - 128)
                .clamp(0, (ih - 1) * 256);
            let (ty, fy) = ((sy >> 8) as usize, (sy & 255) as u32);
            let ty1 = (ty + 1).min(image.height - 1);
            for x in x0..x1 {
                let sx = (((x - rect.x) as i64 * 2 + 1) * iw * 128 / rect.w as i64 - 128)
                    .clamp(0, (iw - 1) * 256);
                let (tx, fx) = ((sx >> 8) as usize, (sx & 255) as u32);
                let tx1 = (tx + 1).min(image.width - 1);
                let (a, b, c, d) = (
                    image.get(tx, ty),
                    image.get(tx1, ty),
                    image.get(tx, ty1),
                    image.get(tx1, ty1),
                );
                let mut px = [0u32; 4];
                if nx > 1 || ny > 1 {
                    let (dx, dy) = ((x - rect.x) as i64, (y - rect.y) as i64);
                    let mut sum = [0u32; 4];
                    for j in 0..ny {
                        let v = (dy * ny + j) * 2 + 1;
                        let v = v * ih / (2 * ny * rect.h as i64);
                        for i in 0..nx {
                            let u = (dx * nx + i) * 2 + 1;
                            let u = u * iw / (2 * nx * rect.w as i64);
                            let [r, g, b, a] = image.get(u as usize, v as usize).map(u32::from);
                            sum[0] += r * a;
                            sum[1] += g * a;
                            sum[2] += b * a;
                            sum[3] += a;
                        }
                    }
                    if sum[3] == 0 {
                        continue;
                    }
                    px = [sum[0] / sum[3], sum[1] / sum[3], sum[2] / sum[3], 0];
                    px[3] = sum[3] / (nx * ny) as u32;
                } else {
                    for k in 0..4 {
                        let top = a[k] as u32 * (256 - fx) + b[k] as u32 * fx;
                        let bottom = c[k] as u32 * (256 - fx) + d[k] as u32 * fx;
                        px[k] = (top * (256 - fy) + bottom * fy) >> 16;
                    }
                }
                if self.silhouette {
                    px[..3].fill(255);
                }
                let alpha = match self.round {
                    Some((r, radius)) => (px[3] as f32 * coverage(r, radius, x, y)) as u32,
                    None => px[3],
                };
                if alpha == 0 {
                    continue;
                }
                let i = (y as usize * self.width + x as usize) * 3;
                for k in 0..3 {
                    let below = self.pixels[i + k] as u32;
                    self.pixels[i + k] = ((px[k] * alpha + below * (255 - alpha)) / 255) as u8;
                }
            }
        }
    }

    /// An image as large as `rect`, pixel by pixel, from `x0, y0` to `x1, y1`.
    fn draw_pixels(&mut self, rect: Rect, image: &Image, (x0, y0, x1, y1): (i32, i32, i32, i32)) {
        if x0 >= x1 {
            return;
        }
        let round = self.round.filter(|&round| reaches_corners(round, rect));
        for y in y0..y1 {
            let row = (y - rect.y) as usize * image.width;
            let from = row + (x0 - rect.x) as usize;
            let source = &image.rgba[from * 4..(from + (x1 - x0) as usize) * 4];
            let to = y as usize * self.width + x0 as usize;
            let target = &mut self.pixels[to * 3..(to + (x1 - x0) as usize) * 3];
            let pixels = target.as_chunks_mut::<3>().0;
            for (x, (out, &[r, g, b, a])) in
                pixels.iter_mut().zip(source.as_chunks::<4>().0).enumerate()
            {
                let color = if self.silhouette {
                    Color::WHITE
                } else {
                    Color { r, g, b, a }
                };
                let alpha = match round {
                    Some((r, radii)) => {
                        (f32::from(a) * coverage(r, radii, x0 + x as i32, y) + 0.5) as u32
                    }
                    None => u32::from(a),
                };
                blend_over(out, color, alpha);
            }
        }
    }

    /// Keeps the visible pixels under a group. Painting then goes to the
    /// canvas as usual and [`Canvas::end_group`] mixes the two, which is the
    /// same as compositing an offscreen layer. `veil` gets the visible part.
    fn begin_group(&mut self, rect: Rect, veil: impl FnOnce(Rect) -> Option<Veil>) {
        let canvas = Rect {
            x: 0,
            y: 0,
            w: self.width as i32,
            h: self.height as i32,
        };
        let mut visible = intersect(canvas, rect);
        if let Some(clip) = self.clip {
            visible = intersect(visible, clip);
        }
        // Nesting is bounded so memory is at most 8 canvases.
        let open = self.groups.iter().flatten().count();
        let room = open < 8 && visible.w > 0 && visible.h > 0;
        let saved = room.then(|| veil(visible)).flatten().map(|veil| {
            let mut under = Vec::with_capacity(visible.w as usize * visible.h as usize * 3);
            for y in visible.y..visible.y + visible.h {
                let from = (y as usize * self.width + visible.x as usize) * 3;
                under.extend_from_slice(&self.pixels[from..from + visible.w as usize * 3]);
            }
            (visible, under, veil)
        });
        self.groups.push(saved);
    }

    fn end_group(&mut self) {
        let Some(Some((rect, under, veil))) = self.groups.pop() else {
            return;
        };
        let width = rect.w as usize;
        for (i, saved) in under.chunks_exact(width * 3).enumerate() {
            let from = ((rect.y as usize + i) * self.width + rect.x as usize) * 3;
            let row = &mut self.pixels[from..from + width * 3];
            for (x, (now, below)) in row
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(saved.as_chunks::<3>().0)
                .enumerate()
            {
                let a = u32::from(match &veil {
                    Veil::Opacity(alpha) => *alpha,
                    Veil::Mask(mask) => mask[i * width + x],
                });
                for (now, &below) in now.iter_mut().zip(below) {
                    *now = ((u32::from(*now) * a + u32::from(below) * (255 - a)) / 255) as u8;
                }
            }
        }
    }

    fn push_clip(&mut self, rect: Rect, round: Option<Round>) {
        let clipped = match self.clip {
            Some(current) => intersect(current, rect),
            None => rect,
        };
        self.round = round.or(self.round);
        self.clips.push((clipped, self.round));
        self.clip = Some(clipped);
    }

    pub fn paint(&mut self, list: &[DisplayItem]) {
        for item in list {
            match item {
                DisplayItem::Clip {
                    rect,
                    alpha,
                    radius,
                } => {
                    let veil = (*alpha < 255).then_some(Veil::Opacity(*alpha));
                    self.begin_group(*rect, |_| veil);
                    self.push_clip(*rect, (*radius != [0; 4]).then_some((*rect, *radius)));
                }
                DisplayItem::Mask { rect, items } => {
                    self.begin_group(*rect, |visible| {
                        Some(Veil::Mask(silhouette(visible, items)))
                    });
                    self.push_clip(*rect, None);
                }
                DisplayItem::ClipEnd => {
                    self.end_group();
                    self.clips.pop();
                    let open = self.clips.last().copied();
                    self.clip = open.map(|(rect, _)| rect);
                    self.round = open.and_then(|(_, round)| round);
                }
                DisplayItem::Rect { rect, color } => self.fill_rect(*rect, *color),
                DisplayItem::Text {
                    x,
                    y,
                    text,
                    color,
                    scale,
                    bold,
                    px,
                    font,
                    spacing,
                } => {
                    if *px > 0 {
                        let run = iron_font::Run {
                            font: font.as_deref(),
                            px: *px,
                            bold: *bold,
                            spacing: *spacing,
                        };
                        self.draw_run(*x, *y, text, *color, run)
                    } else {
                        self.draw_text(*x, *y, text, *color, *scale, *bold)
                    }
                }
                DisplayItem::RoundRect {
                    rect,
                    radius,
                    fill,
                    border,
                    border_color,
                    gradient,
                } => match gradient {
                    Some(g) => {
                        self.fill_shape(*rect, *radius, *border, *border_color, None, |x, y| {
                            gradient_at(g, *rect, x, y)
                        })
                    }
                    None => {
                        self.fill_shape(*rect, *radius, *border, *border_color, None, |_, _| *fill)
                    }
                },
                DisplayItem::Logo { x, y, color } => self.draw_logo(*x, *y, *color),
                DisplayItem::Image {
                    rect,
                    image,
                    fit,
                    position,
                } => self.draw_image_positioned(*rect, image, *fit, *position),
                DisplayItem::Shadow {
                    rect,
                    radius,
                    blur,
                    color,
                    hole,
                    inset: false,
                } => self.shadow(*rect, *radius, *blur, *color, Some(*hole)),
                DisplayItem::Shadow {
                    rect,
                    radius,
                    blur,
                    color,
                    hole,
                    inset: true,
                } => self.inset_shadow(*rect, *radius, *blur, *color, *hole),
                DisplayItem::Layer {
                    source,
                    origin,
                    area,
                    effect,
                    items,
                    ..
                } => self.layer(*source, *origin, *area, effect, items),
            }
        }
    }

    /// FNV-1a 64 over the RGB bytes: a stable fingerprint of the rendering.
    pub fn checksum(&self) -> u64 {
        fnv1a(&self.pixels)
    }

    /// Binary PPM (P6).
    pub fn to_ppm(&self) -> Vec<u8> {
        let header = format!("P6\n{} {}\n255\n", self.width, self.height);
        let mut out = Vec::with_capacity(header.len() + self.pixels.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&self.pixels);
        out
    }

    /// PNG, colour type 2 (RGB), bit depth 8, stored deflate blocks.
    pub fn to_png(&self) -> Vec<u8> {
        let stride = self.width * 3;
        let raw_len = (stride + 1) * self.height;
        let mut raw = Vec::with_capacity(raw_len);
        for row in self.pixels.chunks_exact(stride) {
            raw.push(0); // filter type: None
            raw.extend_from_slice(row);
        }
        let zlib = zlib_stored(&raw);
        drop(raw);
        let mut png = Vec::with_capacity(zlib.len() + 64);
        png.extend_from_slice(&PNG_SIGNATURE);
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&(self.width as u32).to_be_bytes());
        ihdr[4..8].copy_from_slice(&(self.height as u32).to_be_bytes());
        ihdr[8] = 8; // bit depth
        ihdr[9] = 2; // colour type RGB
        png_chunk(&mut png, b"IHDR", &ihdr);
        png_chunk(&mut png, b"IDAT", &zlib);
        png_chunk(&mut png, b"IEND", &[]);
        png
    }
}

/// `rgba` (straight alpha, `width * height * 4` bytes) as a PNG file.
pub fn rgba_png(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * 4 + 1) * height);
    for row in rgba.chunks_exact(width.max(1) * 4) {
        raw.push(0); // filter type: None
        raw.extend_from_slice(row);
    }
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(width as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(height as u32).to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // colour type RGBA
    let mut png = Vec::from(PNG_SIGNATURE);
    png_chunk(&mut png, b"IHDR", &ihdr);
    png_chunk(&mut png, b"IDAT", &zlib_stored(&raw));
    png_chunk(&mut png, b"IEND", &[]);
    png
}

/// Overlap of two rectangles (`w`/`h` are clamped to zero).
fn intersect(a: Rect, b: Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = (a.x + a.w).min(b.x + b.w);
    let bottom = (a.y + a.h).min(b.y + b.h);
    Rect {
        x,
        y,
        w: (right - x).max(0),
        h: (bottom - y).max(0),
    }
}

pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

/// CRC-32 (IEEE 802.3, reflected polynomial 0xEDB88320), as used by PNG.
pub fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
    }
    !crc
}

pub fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in bytes.chunks(5552) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

/// zlib stream (RFC 1950) holding stored deflate blocks (RFC 1951 §3.2.4).
pub fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let blocks = data.len().div_ceil(65_535).max(1);
    let mut out = Vec::with_capacity(data.len() + blocks * 5 + 6);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut chunks = data.chunks(65_535).peekable();
    if data.is_empty() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(chunk) = chunks.next() {
        out.push(u8::from(chunks.peek().is_none()));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Color = Color::rgb(255, 0, 0);

    #[test]
    fn a_fade_to_transparent_keeps_its_colour() {
        let white = Color {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
        let clear = Color {
            r: 0,
            g: 0,
            b: 0,
            a: 0,
        };
        let half = mix((white, 0), (clear, 100), 50);
        assert_eq!((half.r, half.a), (255, 127));
    }

    #[test]
    fn gradients_follow_their_direction() {
        let mut stops = [(Color::TRANSPARENT, 0); 8];
        stops[0] = (RED, 0);
        stops[1] = (Color::WHITE, 100_000);
        let g = Gradient {
            shape: Shape::Linear(-1000, 0),
            stops,
            len: 2,
            repeating: false,
            px: 0,
            offsets: [0; 8],
        };
        let rect = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 4,
        };
        assert!(gradient_at(&g, rect, 99.5, 2.0).g < 8);
        assert!(gradient_at(&g, rect, 0.5, 2.0).g > 247);
    }

    #[test]
    fn row_fill_touches_only_the_rect() {
        let mut c = Canvas::new(4, 3, Color::WHITE).unwrap();
        let rect = Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 5,
        };
        c.fill_rect(rect, RED);
        assert_eq!(c.pixel(1, 2), [255, 0, 0]);
        assert_eq!(c.pixel(3, 2), [255, 255, 255]);
        assert_eq!(c.pixel(1, 0), [255, 255, 255]);
    }

    #[test]
    fn a_group_blends_once_where_its_items_overlap() {
        let mut c = Canvas::new(4, 4, Color::WHITE).unwrap();
        let rect = Rect {
            x: 0,
            y: 0,
            w: 4,
            h: 4,
        };
        c.paint(&[
            DisplayItem::Clip {
                rect,
                alpha: 128,
                radius: [0; 4],
            },
            DisplayItem::Rect { rect, color: RED },
            DisplayItem::Rect { rect, color: RED },
            DisplayItem::ClipEnd,
        ]);
        assert_eq!(c.pixel(1, 1), [255, 127, 127]);
    }

    #[test]
    fn rounded_rectangles_are_antialiased() {
        let mut c = Canvas::new(40, 20, Color::WHITE).unwrap();
        let rect = Rect {
            x: 0,
            y: 0,
            w: 40,
            h: 20,
        };
        c.fill_round_rect(rect, 10, RED, 0, RED);
        let px = |c: &Canvas, x: usize, y: usize| {
            let i = (y * c.width + x) * 3;
            [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]]
        };
        assert_eq!(px(&c, 20, 10), [255, 0, 0]);
        assert_eq!(px(&c, 0, 0), [255, 255, 255], "corner stays outside");
        // The curved edge blends: neither paper nor full ink.
        let edge = (0..10).map(|x| px(&c, x, 2)[1]).find(|&g| g > 0 && g < 255);
        assert!(edge.is_some());
        // With a border the ring has its own colour.
        let blue = Color::rgb(0, 0, 255);
        c.fill_round_rect(rect, 6, Color::WHITE, 2, blue);
        assert_eq!(px(&c, 20, 0), [0, 0, 255]);
        assert_eq!(px(&c, 20, 10), [255, 255, 255]);
    }

    #[test]
    fn sans_text_is_antialiased() {
        let mut c = Canvas::new(80, 30, Color::WHITE).unwrap();
        c.draw_sans(2, 2, "Hola", Color::BLACK, 16, false);
        let greys = c
            .pixels
            .chunks(3)
            .filter(|p| p[0] > 0 && p[0] < 255)
            .count();
        let black = c.pixels.chunks(3).filter(|p| p[0] == 0).count();
        assert!(black > 10 && greys > 10, "{black} black, {greys} grey");
    }

    #[test]
    fn object_fit_letterboxes_and_crops() {
        let mut image = Image::new(4, 2);
        for y in 0..2 {
            for x in 0..4 {
                image.set(x, y, [255, 0, 0, 255]);
            }
        }
        let image = Rc::new(image);
        let px = |c: &Canvas, x: usize, y: usize| {
            let i = (y * c.width + x) * 3;
            [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]]
        };
        // 4x2 into a 4x4 box: fits width, centred with bands above and below.
        let mut c = Canvas::new(4, 4, Color::WHITE).unwrap();
        c.draw_image_fitted(
            Rect {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
            },
            &image,
            ObjectFit::Contain,
        );
        assert_eq!(px(&c, 0, 0), [255, 255, 255]);
        assert_eq!(px(&c, 0, 1), [255, 0, 0]);
        // 4x2 into a 2x4 box with cover: scales up and crops the sides.
        let mut c = Canvas::new(2, 4, Color::WHITE).unwrap();
        c.draw_image_fitted(
            Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 4,
            },
            &image,
            ObjectFit::Cover,
        );
        assert_eq!(px(&c, 0, 0), [255, 0, 0]);
        assert_eq!(px(&c, 1, 3), [255, 0, 0]);
    }

    #[test]
    fn box_shadows_are_painted_where_the_box_is_not() {
        let mut c = Canvas::new(20, 20, Color::WHITE).unwrap();
        c.draw_shadow(
            Rect {
                x: 2,
                y: 2,
                w: 6,
                h: 6,
            },
            2,
            0,
            RED,
        );
        let px = |c: &Canvas, x: usize, y: usize| {
            let i = (y * c.width + x) * 3;
            [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]]
        };
        assert_eq!(px(&c, 4, 4), [255, 0, 0]);
        assert_eq!(px(&c, 0, 0), [255, 255, 255]);
    }

    #[test]
    fn checksums_match_reference_values() {
        // Standard check values for CRC-32 and Adler-32.
        assert_eq!(crc32(&[b"123456789"]), 0xcbf4_3926);
        assert_eq!(crc32(&[b"IEND"]), 0xae42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn zlib_stored_blocks_are_well_formed() {
        let data: Vec<u8> = (0..70_000u32).map(|i| i as u8).collect();
        let z = zlib_stored(&data);
        assert_eq!(&z[..2], &[0x78, 0x01]);
        assert_eq!((u16::from(z[0]) << 8 | u16::from(z[1])) % 31, 0);
        // First block: not final, 65535 bytes.
        assert_eq!(z[2], 0);
        assert_eq!(&z[3..7], &[0xff, 0xff, 0, 0]);
        // Second block: final, 4465 bytes.
        let second = 2 + 5 + 65_535;
        assert_eq!(z[second], 1);
        assert_eq!(u16::from_le_bytes([z[second + 1], z[second + 2]]), 4465);
        assert_eq!(z.len(), 2 + 5 + 65_535 + 5 + 4465 + 4);
        assert_eq!(&z[z.len() - 4..], &adler32(&data).to_be_bytes());
    }

    #[test]
    fn png_has_signature_chunks_and_valid_crcs() {
        let mut c = Canvas::new(3, 2, Color::WHITE).unwrap();
        c.fill_rect(
            Rect {
                x: 1,
                y: 1,
                w: 5,
                h: 5,
            },
            RED,
        );
        let png = c.to_png();
        assert_eq!(&png[..8], &PNG_SIGNATURE);
        let mut pos = 8;
        let mut kinds = Vec::new();
        while pos < png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &png[pos + 4..pos + 8];
            let data = &png[pos + 8..pos + 8 + len];
            let crc = u32::from_be_bytes(png[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            assert_eq!(crc, crc32(&[kind, data]));
            kinds.push(String::from(core::str::from_utf8(kind).unwrap()));
            if kind == b"IHDR" {
                assert_eq!(data, &[0, 0, 0, 3, 0, 0, 0, 2, 8, 2, 0, 0, 0]);
            }
            if kind == b"IDAT" {
                // Raw scanlines: filter byte + 3 RGB pixels.
                let raw = &data[7..data.len() - 4];
                assert_eq!(
                    raw,
                    &[
                        0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0, 255, 255, 255, 255, 0,
                        0, 255, 0, 0
                    ]
                );
            }
            pos += 12 + len;
        }
        assert_eq!(kinds, ["IHDR", "IDAT", "IEND"]);
    }

    #[test]
    fn rasterizes_rects_text_and_logo_with_clipping() {
        let mut c = Canvas::new(40, 20, Color::WHITE).unwrap();
        c.fill_rect(
            Rect {
                x: -5,
                y: -5,
                w: 10,
                h: 10,
            },
            RED,
        );
        assert_eq!(c.pixel(4, 4), [255, 0, 0]);
        assert_eq!(c.pixel(5, 5), [255, 255, 255]);
        c.fill_rect(
            Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            Color::TRANSPARENT,
        );
        assert_eq!(c.pixel(0, 0), [255, 0, 0]);
        // 'T' at scale 1: top row is five pixels wide at y = ASCENT_PAD.
        c.draw_text(10, 0, "T", Color::BLACK, 1, false);
        for x in 10..15 {
            assert_eq!(c.pixel(x, 1), [0, 0, 0]);
        }
        assert_eq!(c.pixel(15, 1), [255, 255, 255]);
        c.draw_text(30, 10, "WWWW", Color::BLACK, 1, false); // clipped, no panic
        let mut big = Canvas::new(120, 30, Color::BLACK).unwrap();
        big.draw_logo(0, 0, Color::WHITE);
        let lit = big.pixels.chunks(3).filter(|p| p[0] == 255).count();
        assert!(lit > 500, "logo pixels: {lit}");
        assert_eq!(
            Canvas::new(0, 1, RED),
            Err(PaintError::CanvasTooLarge {
                width: 0,
                height: 1
            })
        );
        assert!(Canvas::new(5000, 5000, RED).is_err());
    }

    #[test]
    fn ppm_header() {
        let c = Canvas::new(2, 1, Color::rgb(1, 2, 3)).unwrap();
        assert_eq!(c.to_ppm(), b"P6\n2 1\n255\n\x01\x02\x03\x01\x02\x03");
    }

    #[test]
    fn clips_hide_pixels_outside_the_region() {
        let mut c = Canvas::new(20, 20, Color::WHITE).unwrap();
        c.paint(&[
            DisplayItem::Clip {
                rect: Rect {
                    x: 5,
                    y: 5,
                    w: 5,
                    h: 5,
                },
                alpha: 255,
                radius: [0; 4],
            },
            DisplayItem::Rect {
                rect: Rect {
                    x: 0,
                    y: 0,
                    w: 20,
                    h: 20,
                },
                color: Color::BLACK,
            },
            DisplayItem::ClipEnd,
        ]);
        assert_eq!(c.pixel(0, 0), [255, 255, 255]);
        assert_eq!(c.pixel(4, 4), [255, 255, 255]);
        assert_eq!(c.pixel(6, 6), [0, 0, 0]);
        assert_eq!(c.pixel(10, 10), [255, 255, 255]);
    }

    #[test]
    fn a_clip_survives_separate_paint_calls() {
        let mut c = Canvas::new(20, 20, Color::WHITE).unwrap();
        c.paint(&[DisplayItem::Clip {
            rect: Rect {
                x: 5,
                y: 5,
                w: 5,
                h: 5,
            },
            alpha: 255,
            radius: [0; 4],
        }]);
        c.paint(&[DisplayItem::Rect {
            rect: Rect {
                x: 0,
                y: 0,
                w: 20,
                h: 20,
            },
            color: Color::BLACK,
        }]);
        c.paint(&[DisplayItem::ClipEnd]);
        assert_eq!(c.pixel(0, 0), [255, 255, 255]);
        assert_eq!(c.pixel(6, 6), [0, 0, 0]);
    }

    #[test]
    fn nested_clips_intersect() {
        let mut c = Canvas::new(20, 20, Color::WHITE).unwrap();
        let clip = |x, y, w, h| DisplayItem::Clip {
            rect: Rect { x, y, w, h },
            alpha: 255,
            radius: [0; 4],
        };
        c.paint(&[
            clip(0, 0, 10, 10),
            clip(5, 5, 10, 10),
            DisplayItem::Rect {
                rect: Rect {
                    x: 0,
                    y: 0,
                    w: 20,
                    h: 20,
                },
                color: Color::BLACK,
            },
            DisplayItem::ClipEnd,
            DisplayItem::ClipEnd,
        ]);
        assert_eq!(c.pixel(2, 2), [255, 255, 255]);
        assert_eq!(c.pixel(7, 7), [0, 0, 0]);
        assert_eq!(c.pixel(12, 12), [255, 255, 255]);
    }
}

#[cfg(test)]
mod corner_tests {
    use super::*;

    #[test]
    fn a_float_is_painted_over_the_backgrounds_that_follow_it() {
        let html = "<body><div class=f></div><div class=b></div></body>";
        let css = "html, body, div { display: block; margin: 0 } \
             .f { float: left; width: 20px; height: 20px; background: #f00 } \
             .b { height: 20px; background: #00f }";
        let doc = iron_html::parse(html).unwrap();
        let styles = iron_css::cascade(&doc, &iron_css::parse_stylesheet(css), &[]);
        let page = iron_layout::layout(&doc, &styles, 40, 20);
        let mut canvas = Canvas::new(40, 20, Color::WHITE).unwrap();
        canvas.paint(&build_display_list(&page));
        assert_eq!(canvas.pixel(5, 5), [255, 0, 0]);
        assert_eq!(canvas.pixel(30, 5), [0, 0, 255]);
    }

    #[test]
    fn radius_and_object_position_reach_the_display_list() {
        let rect = Rect {
            x: 0,
            y: 0,
            w: 20,
            h: 20,
        };
        assert_eq!(coverage(rect, [8, 0, 0, 0], 0, 0), 0.0);
        assert_eq!(coverage(rect, [8, 0, 0, 0], 19, 0), 1.0);
        assert_eq!(coverage(rect, [8; 4], 10, 10), 1.0);
    }

    #[test]
    fn background_images_are_cut_to_rounded_corners() {
        let red = Rc::new(Image {
            width: 1,
            height: 1,
            rgba: alloc::vec![255, 0, 0, 255],
            density: 1,
            vector: None,
            kept: None,
        });
        let rect = Rect {
            x: 0,
            y: 0,
            w: 20,
            h: 20,
        };
        let mut canvas = Canvas::new(20, 20, Color::TRANSPARENT).unwrap();
        canvas.paint(&[
            DisplayItem::Clip {
                rect,
                alpha: 255,
                radius: [8; 4],
            },
            DisplayItem::Image {
                rect,
                image: red,
                fit: ObjectFit::Fill,
                position: [Length::Px(0); 2],
            },
            DisplayItem::ClipEnd,
        ]);
        assert_ne!(canvas.pixel(0, 0), canvas.pixel(10, 10));
    }

    #[test]
    fn object_position_moves_a_contained_image() {
        let red = Image {
            width: 1,
            height: 1,
            rgba: alloc::vec![255, 0, 0, 255],
            density: 1,
            vector: None,
            kept: None,
        };
        let rect = Rect {
            x: 0,
            y: 0,
            w: 20,
            h: 10,
        };
        let mut canvas = Canvas::new(20, 10, Color::TRANSPARENT).unwrap();
        let right = [Length::Percent(100_000), Length::Percent(50_000)];
        canvas.draw_image_positioned(rect, &red, ObjectFit::Contain, right);
        assert_eq!(canvas.pixel(19, 5), [255, 0, 0]);
        assert_ne!(canvas.pixel(0, 5), [255, 0, 0]);
    }

    #[test]
    fn reducing_to_half_or_less_averages() {
        let mut image = iron_image::Image::new(8, 8);
        for y in 0..8 {
            for x in 0..8 {
                let v = if (x + y) % 2 == 0 { 0 } else { 255 };
                image.set(x, y, [v, v, v, 255]);
            }
        }
        for side in [4, 2] {
            let mut c = Canvas::new(side, side, Color::WHITE).unwrap();
            let rect = Rect {
                x: 0,
                y: 0,
                w: side,
                h: side,
            };
            c.draw_image(rect, &image);
            let grey = c.pixel(1, 1)[0];
            assert!((126..=129).contains(&grey), "{side}: {grey}");
        }
    }

    #[test]
    fn isolation_and_translate_hold_negative_children() {
        for property in ["isolation:isolate", "translate:0px", "rotate:0deg"] {
            let html = format!(
                "<div style={property};background:#0000ff>\
                 <p style=position:absolute;z-index:-1;width:9px;height:9px;background:#ff0000></p>\
                 x</div>"
            );
            let doc = iron_html::parse(&html).unwrap();
            let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
            let styles = iron_css::cascade(&doc, &ua, &[]);
            let list = build_display_list(&iron_layout::layout(&doc, &styles, 100, 50));
            let at = |want: Color| {
                let found = |i: &DisplayItem| matches!(i, DisplayItem::Rect { color, .. } if *color == want);
                list.iter().position(found)
            };
            assert!(
                at(Color::rgb(255, 0, 0)) > at(Color::rgb(0, 0, 255)),
                "{property}"
            );
        }
    }

    #[test]
    fn the_body_background_that_fills_the_canvas_is_not_painted_again() {
        let html = "<body style=background:#0000ff>\
                    <p style=position:absolute;z-index:-1;width:9px;height:9px;background:#ff0000></p>x";
        let doc = iron_html::parse(html).unwrap();
        let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
        let styles = iron_css::cascade(&doc, &ua, &[]);
        let list = build_display_list(&iron_layout::layout(&doc, &styles, 100, 50));
        let blue = list.iter().filter(
            |i| matches!(i, DisplayItem::Rect { color, .. } if *color == Color::rgb(0, 0, 255)),
        );
        assert_eq!(blue.count(), 1);
    }

    #[test]
    fn an_outline_is_a_ring_outside_the_box() {
        let html = "<body style=margin:0><div style='margin:5px;width:9px;height:9px;\
                    outline:2px solid #ff0000'></div></body>";
        let doc = iron_html::parse(html).unwrap();
        let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
        let styles = iron_css::cascade(&doc, &ua, &[]);
        let list = build_display_list(&iron_layout::layout(&doc, &styles, 100, 50));
        assert!(list.iter().any(
            |i| matches!(i, DisplayItem::RoundRect { rect, border: 2, .. } if (rect.x, rect.w) == (3, 13))
        ));
    }

    #[test]
    fn a_negative_z_index_goes_under_a_background_outside_its_context() {
        let html = "<body style=margin:0><div style=position:relative;background:#0000ff>\
                    <p style=position:absolute;z-index:-1;width:9px;height:9px;background:#ff0000></p>\
                    x</div></body>";
        let doc = iron_html::parse(html).unwrap();
        let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
        let styles = iron_css::cascade(&doc, &ua, &[]);
        let list = build_display_list(&iron_layout::layout(&doc, &styles, 100, 50));
        let at = |want: Color| {
            let found =
                |i: &DisplayItem| matches!(i, DisplayItem::Rect { color, .. } if *color == want);
            list.iter().position(found)
        };
        assert!(at(Color::rgb(255, 0, 0)) < at(Color::rgb(0, 0, 255)));
    }

    #[test]
    fn equal_z_indexes_paint_in_tree_order_relative_or_absolute() {
        // A backdrop before the content it lies under, as a `::before` and as
        // an element.
        let css = "body{margin:0}div{position:relative;display:flex;height:9px}\
                   .p::before{content:'';position:absolute;inset:0;z-index:1;background:#ff0000}\
                   b,i{position:absolute;inset:0;z-index:1;background:#ff0000}i{background:#00ff00}\
                   p{position:relative;z-index:1;margin:0;width:9px;background:#0000ff}";
        let html = "<body><div class=p><p></p></div><div><b></b><p></p><i></i></div></body>";
        let doc = iron_html::parse(html).unwrap();
        let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
        let styles = iron_css::cascade(&doc, &ua, &[iron_css::parse_stylesheet(css)]);
        let list = build_display_list(&iron_layout::layout(&doc, &styles, 100, 50));
        let order: alloc::vec::Vec<_> = list
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect { color, .. } if *color != Color::rgb(255, 255, 255) => {
                    Some((color.r, color.g, color.b))
                }
                _ => None,
            })
            .collect();
        let (red, green, blue) = ((255, 0, 0), (0, 255, 0), (0, 0, 255));
        assert_eq!(order, [red, blue, red, blue, green]);
    }

    #[test]
    fn stacking_contexts_paint_in_the_standard_order() {
        // Each box has a colour whose blue is its place in the painting order.
        let css = "body{margin:0}div{width:9px;height:9px}\
            .a{position:absolute}.r{position:relative}";
        let order = |html: &str| {
            let doc = iron_html::parse(html).unwrap();
            let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
            let styles = iron_css::cascade(&doc, &ua, &[iron_css::parse_stylesheet(css)]);
            let list = build_display_list(&iron_layout::layout(&doc, &styles, 100, 50));
            fn blues(list: &[DisplayItem], out: &mut alloc::vec::Vec<u8>) {
                for item in list {
                    match item {
                        DisplayItem::Rect { color, .. } if color.r == 1 => out.push(color.b),
                        DisplayItem::Layer { items, .. } => blues(items, out),
                        _ => {}
                    }
                }
            }
            let mut out = alloc::vec::Vec::new();
            blues(&list, &mut out);
            out
        };
        let c = |n: u8, style: &str| {
            alloc::format!("<div style='background:#0100{n:02x};{style}'></div>")
        };
        // Negative, blocks, floats, positioned in tree order, positive.
        let html = [
            c(6, "position:relative;z-index:2"),
            c(4, "position:relative;z-index:0"),
            c(5, "position:absolute"),
            c(3, "float:left"),
            c(2, ""),
            c(1, "position:relative;z-index:-1"),
        ];
        assert_eq!(order(&html.concat()), [1, 2, 3, 4, 5, 6]);
        // Tree order holds between an absolute box and a relative one nested
        // deeper, whichever is written first.
        let one = c(1, "position:absolute");
        let two = c(2, "position:relative");
        assert_eq!(
            order(&alloc::format!("{one}<section>{two}</section>")),
            [1, 2]
        );
        let one = c(1, "position:relative");
        let two = c(2, "position:absolute");
        assert_eq!(
            order(&alloc::format!("<section>{one}</section>{two}")),
            [1, 2]
        );
        // What opens a context keeps a high `z-index` inside; the rest does not.
        for opens in [
            "opacity:0.5",
            "transform:translate(0px)",
            "filter:blur(0px)",
            "isolation:isolate",
            "will-change:transform",
            "position:fixed",
            "position:relative;z-index:0",
            "",
        ] {
            let inside = c(1, "position:relative;z-index:9");
            let after = c(2, "position:relative;z-index:1");
            let html = alloc::format!("<section style='{opens}'>{inside}</section>{after}");
            let want = if opens.is_empty() { [2, 1] } else { [1, 2] };
            let got = order(&html);
            assert_eq!(got, want, "{opens}");
        }
    }

    #[test]
    fn rgba_png_keeps_alpha() {
        let png = rgba_png(2, 1, &[1, 2, 3, 4, 5, 6, 7, 8]);
        let back = iron_image::decode(&png).map(|i| i.rgba);
        assert_eq!(back, Ok(alloc::vec![1, 2, 3, 4, 5, 6, 7, 8]));
    }
}
