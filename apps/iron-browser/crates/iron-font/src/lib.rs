//! Fonts for IRON Browser (`#![no_std]` + `alloc`): [`Font`] reads the font
//! files pages bring; the rest of this module is IRON Sans, the browser's own
//! proportional typeface, designed for this project.
//!
//! Every glyph is a set of strokes (lines and elliptical arcs) on a
//! 1000-unit em, baseline at 0 and y pointing up (see [`glyphs`]). A pixel's
//! coverage comes from its distance to the nearest stroke centre line, which
//! gives a monoline sans with round ends, smooth at any size, and a real
//! bold (a thicker stroke) instead of a smeared regular.

#![no_std]

extern crate alloc;

mod book;
pub mod brotli;
mod cff;
mod glyphs;
mod kern;
pub mod math;
pub use glyphs::strokes;
pub mod inflate;
mod raster;
mod symbols;
mod truetype;
mod var;
mod webfont;
mod woff;

use alloc::vec::Vec;
pub use book::{Face as FontFace, FontBook, FontSet, Run};
pub use webfont::Font;

/// Units per em in the glyph data.
pub const UNITS: f32 = 1000.0;
/// Stroke widths, in font units.
const REGULAR_STROKE: f32 = 88.0;
const BOLD_STROKE: f32 = 138.0;
/// Extra advance per glyph in bold, so heavier strokes do not touch.
const BOLD_EXTRA: f32 = 36.0;

/// Vertical metrics of one line of text at `px` pixels (CSS `line-height:
/// normal`, about 1.2 em).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineMetrics {
    /// From the top of the line box to the baseline.
    pub ascent: i32,
    /// From the baseline to the bottom of the line box.
    pub descent: i32,
}

pub fn line_metrics(px: i32) -> LineMetrics {
    let px = px.max(1);
    LineMetrics {
        ascent: (px * 93 + 50) / 100,
        descent: (px * 27 + 50) / 100,
    }
}

/// Advance width of `c` in font units.
pub fn advance(c: char, bold: bool) -> f32 {
    let Some(base) = glyphs::advance(c) else {
        return 0.0;
    };
    if bold { base + BOLD_EXTRA } else { base }
}

/// Advance of every character in the fixed-width face.
pub(crate) const MONO_ADVANCE: f32 = 600.0;

/// How `c` sits in a fixed-width cell: squeezed if it is wide, else centred.
fn cell(c: char) -> (f32, f32) {
    let own = advance(c, false);
    let squeeze = (MONO_ADVANCE / own).min(1.0);
    (squeeze, (MONO_ADVANCE - own * squeeze) / 2.0)
}

/// Bars that let the narrow letters fill their cell.
fn slabs(c: char) -> &'static [[f32; 4]] {
    match c {
        'i' | 'í' | 'ı' => &[[120.0, 0.0, 500.0, 0.0], [150.0, 520.0, 300.0, 520.0]],
        'l' => &[[120.0, 0.0, 500.0, 0.0], [150.0, 740.0, 300.0, 740.0]],
        'I' | 'Í' => &[[130.0, 0.0, 470.0, 0.0], [130.0, 700.0, 470.0, 700.0]],
        '1' => &[[140.0, 0.0, 510.0, 0.0]],
        _ => &[],
    }
}

/// The built-in typeface as lines to stroke: emits the segments of `c` in font
/// units (baseline at 0, y up) and returns its advance.
pub fn lines(c: char, bold: bool, mono: bool, emit: &mut dyn FnMut(f32, f32, f32, f32)) -> f32 {
    let (squeeze, left) = if mono { cell(c) } else { (1.0, 0.0) };
    glyphs::strokes(c, &mut |x0, y0, x1, y1| {
        emit(left + x0 * squeeze, y0, left + x1 * squeeze, y1);
    });
    if mono {
        for &[x0, y0, x1, y1] in slabs(c) {
            emit(x0, y0, x1, y1);
        }
        MONO_ADVANCE
    } else {
        advance(c, bold)
    }
}

/// How wide [`lines`] is drawn, in font units.
pub fn line_width(bold: bool) -> f32 {
    if bold { BOLD_STROKE } else { REGULAR_STROKE }
}

/// Width of `text` set at `px` pixels, rounded up to whole pixels.
pub fn text_width(text: &str, px: i32, bold: bool) -> i32 {
    let units: f32 = text.chars().map(|c| advance(c, bold)).sum();
    math::ceil(units * px as f32 / UNITS) as i32
}

/// Antialiased coverage of a run of text, as an alpha mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    /// Left edge of the mask, relative to the pen start.
    pub x: i32,
    /// Top edge of the mask, relative to the baseline (negative is above).
    pub y: i32,
    pub width: usize,
    pub height: usize,
    /// `width * height` alpha values, row by row (0 = empty, 255 = ink).
    pub alpha: Vec<u8>,
}

impl Coverage {
    pub fn at(&self, x: usize, y: usize) -> u8 {
        self.alpha[y * self.width + x]
    }
}

/// One stroke segment in pixels (y down, baseline at 0).
#[derive(Clone, Copy)]
struct Segment {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

/// Rasterizes `text` at `px` pixels with the pen starting at x = 0 on the
/// baseline. Returns `None` for text with no ink (spaces only).
pub fn render(text: &str, px: i32, bold: bool) -> Option<Coverage> {
    draw(text, px, bold, false)
}

/// [`render`], in the fixed-width face if `mono`.
pub(crate) fn draw(text: &str, px: i32, bold: bool, mono: bool) -> Option<Coverage> {
    let scale = px.max(1) as f32 / UNITS;
    let stroke = if bold { BOLD_STROKE } else { REGULAR_STROKE };
    // Keep small text readable: at least ~1.1 px of stroke.
    let half = (stroke * scale / 2.0).max(0.55);
    let mut glyph_segments: Vec<(Vec<Segment>, [f32; 4])> = Vec::new();
    let mut pen = 0.0f32;
    for c in text.chars() {
        let mut segments = Vec::new();
        let (squeeze, left) = if mono { cell(c) } else { (1.0, 0.0) };
        let mut stroke = |x0, y0: f32, x1, y1: f32| {
            segments.push(Segment {
                x0: pen + x0 * scale,
                y0: -y0 * scale,
                x1: pen + x1 * scale,
                y1: -y1 * scale,
            });
        };
        glyphs::strokes(c, &mut |x0, y0, x1, y1| {
            stroke(left + x0 * squeeze, y0, left + x1 * squeeze, y1);
        });
        if mono {
            for &[x0, y0, x1, y1] in slabs(c) {
                stroke(x0, y0, x1, y1);
            }
        }
        if !segments.is_empty() {
            let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
            for s in &segments {
                b[0] = b[0].min(s.x0.min(s.x1));
                b[1] = b[1].min(s.y0.min(s.y1));
                b[2] = b[2].max(s.x0.max(s.x1));
                b[3] = b[3].max(s.y0.max(s.y1));
            }
            glyph_segments.push((segments, b));
        }
        pen += scale * if mono { MONO_ADVANCE } else { advance(c, bold) };
    }
    if glyph_segments.is_empty() {
        return None;
    }
    let pad = half + 1.0;
    let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for (_, b) in &glyph_segments {
        bounds[0] = bounds[0].min(b[0]);
        bounds[1] = bounds[1].min(b[1]);
        bounds[2] = bounds[2].max(b[2]);
        bounds[3] = bounds[3].max(b[3]);
    }
    let left = math::floor(bounds[0] - pad) as i32;
    let top = math::floor(bounds[1] - pad) as i32;
    let right = math::ceil(bounds[2] + pad) as i32;
    let bottom = math::ceil(bounds[3] + pad) as i32;
    let width = (right - left).max(1) as usize;
    let height = (bottom - top).max(1) as usize;
    let mut alpha = alloc::vec![0u8; width * height];
    for (segments, b) in &glyph_segments {
        let gx0 = (math::floor(b[0] - pad) as i32 - left).max(0) as usize;
        let gy0 = (math::floor(b[1] - pad) as i32 - top).max(0) as usize;
        let gx1 = ((math::ceil(b[2] + pad) as i32 - left) as usize).min(width);
        let gy1 = ((math::ceil(b[3] + pad) as i32 - top) as usize).min(height);
        for py in gy0..gy1 {
            let cy = (top + py as i32) as f32 + 0.5;
            for px_ in gx0..gx1 {
                let cx = (left + px_ as i32) as f32 + 0.5;
                let mut best = f32::MAX;
                for s in segments {
                    let d = distance_squared(cx, cy, s);
                    if d < best {
                        best = d;
                    }
                }
                let coverage = half + 0.5 - math::sqrt(best);
                if coverage > 0.0 {
                    let value = (coverage.min(1.0) * 255.0 + 0.5) as u8;
                    let slot = &mut alpha[py * width + px_];
                    if value > *slot {
                        *slot = value;
                    }
                }
            }
        }
    }
    Some(Coverage {
        x: left,
        y: top,
        width,
        height,
        alpha,
    })
}

fn distance_squared(x: f32, y: f32, s: &Segment) -> f32 {
    let (dx, dy) = (s.x1 - s.x0, s.y1 - s.y0);
    let length = dx * dx + dy * dy;
    let t = if length <= f32::EPSILON {
        0.0
    } else {
        (((x - s.x0) * dx + (y - s.y0) * dy) / length).clamp(0.0, 1.0)
    };
    let (ex, ey) = (s.x0 + t * dx - x, s.y0 + t * dy - y);
    ex * ex + ey * ey
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_glyph_tables_are_sorted_for_the_search() {
        use symbols::{ACCENTED, ALIASES, SCRIPTS, SYMBOLS};
        assert!(SYMBOLS.is_sorted_by(|a, b| a.0 < b.0));
        assert!(ALIASES.is_sorted_by(|a, b| a.0 < b.0));
        assert!(SCRIPTS.is_sorted_by(|a, b| a.0 < b.0));
        assert!(ACCENTED.is_sorted_by(|a, b| a.0 < b.0));
    }

    #[test]
    fn proportional_widths() {
        // `i` is narrow, `m` and `W` are wide; sizes scale linearly.
        assert!(text_width("i", 16, false) < text_width("m", 16, false));
        assert!(text_width("W", 16, false) > text_width("I", 16, false));
        assert_eq!(text_width("", 16, false), 0);
        let small = text_width("Google", 13, false);
        let large = text_width("Google", 26, false);
        assert!((small * 2 - large).abs() <= 2, "{small} vs {large}");
        assert!(text_width("ab", 16, true) > text_width("ab", 16, false));
    }

    #[test]
    fn every_printable_character_has_ink() {
        for c in ('!'..='~').chain("áéíóúñÁÉÍÓÚÑüÜçÇ¿¡€©°·•–—…".chars())
        {
            let coverage = render(&alloc::format!("{c}"), 24, false)
                .unwrap_or_else(|| panic!("no ink for {c:?}"));
            assert!(coverage.alpha.iter().any(|&a| a > 200), "{c:?} too faint");
        }
        assert!(render("   ", 24, false).is_none());
    }

    #[test]
    fn glyphs_sit_on_the_baseline() {
        // `x` rests on the baseline: ink at row y = -1 and none far below.
        let c = render("x", 40, false).unwrap();
        let row = |y: i32| (y - c.y) as usize;
        assert!((0..c.width).any(|x| c.at(x, row(-1)) > 128));
        assert!(c.y + c.height as i32 <= 4);
        // `p` descends below it.
        let p = render("p", 40, false).unwrap();
        assert!(p.y + p.height as i32 > 6);
        // Capitals reach about 0.7 em above the baseline.
        let h = render("H", 100, false).unwrap();
        assert!((-76..=-66).contains(&h.y), "H top at {}", h.y);
    }

    #[test]
    fn accents_are_composed_above_the_letter() {
        let plain = render("e", 40, false).unwrap();
        let acute = render("é", 40, false).unwrap();
        assert!(acute.y < plain.y, "accent must add ink above the x-height");
        assert_eq!(text_width("é", 40, false), text_width("e", 40, false));
    }

    #[test]
    fn line_metrics_are_about_one_point_two_em() {
        let m = line_metrics(16);
        assert_eq!(m.ascent + m.descent, 19);
        assert!(m.ascent > m.descent);
    }
}
