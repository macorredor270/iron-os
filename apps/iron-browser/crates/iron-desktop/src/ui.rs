//! What the window chrome is drawn with: IRON Sans and rounded boxes.
//! Everything is clipped by the canvas clip the caller has set; glyphs are
//! cached by the canvas.

use crate::icons::Icon;
use crate::{CELL_H, MONO_PX};
use alloc::borrow::Cow;
use alloc::string::String;
use iron_font::{FontSet, Run};
use iron_layout::{Color, Rect};
use iron_paint::{Canvas, DisplayItem};

pub const PX: i32 = 16;
/// Height of a line in a file or settings list.
pub const LIST_ROW: i32 = 28;

/// One line of a file or settings list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    /// Second column (settings).
    pub value: String,
    pub mark: Mark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Where the list is.
    Title,
    /// What the keys do.
    Help,
    /// Name of a group of rows.
    Heading,
    Row(Option<&'static Icon>),
    /// A row whose value is a colour.
    Swatch(Color),
}

impl Line {
    pub fn new(text: impl Into<String>, mark: Mark) -> Self {
        Line {
            text: text.into(),
            value: String::new(),
            mark,
        }
    }
}

pub fn width(text: &str, bold: bool) -> i32 {
    iron_font::text_width(text, PX, bold)
}

/// `text` cut with an ellipsis to at most `max` pixels.
pub fn fit(text: &str, max: i32, bold: bool) -> Cow<'_, str> {
    if width(text, bold) <= max {
        return Cow::Borrowed(text);
    }
    let room = (max - width("…", bold)) as f32;
    let mut used = 0.0;
    let scale = PX as f32 / iron_font::UNITS;
    let mut out: String = text
        .chars()
        .take_while(|&c| {
            used += iron_font::advance(c, bold) * scale;
            used <= room
        })
        .collect();
    out.push('…');
    Cow::Owned(out)
}

/// `text` from `x`, centred vertically in the `h` pixels from `y`.
pub fn text(c: &mut Canvas, x: i32, y: i32, h: i32, text: &str, color: Color, bold: bool) {
    let m = iron_font::line_metrics(PX);
    let top = y + (h - m.ascent - m.descent) / 2;
    c.draw_sans(x, top, text, color, PX, bold);
}

/// Terminal text: one [`CELL_W`] cell per character, centred in the
/// [`CELL_H`] pixels from `y`.
pub fn mono(c: &mut Canvas, x: i32, y: i32, text: &str, color: Color) {
    let m = iron_font::line_metrics(MONO_PX);
    let run = Run {
        font: Some(&FontSet::MONO),
        px: MONO_PX,
        bold: false,
        spacing: 0,
    };
    c.draw_run(x, y + (CELL_H - m.ascent - m.descent) / 2, text, color, run);
}

/// A rounded box with a 1 pixel ring of `edge` (pass `fill` for none).
pub fn round(c: &mut Canvas, rect: Rect, radius: i32, fill: Color, edge: Color) {
    c.paint(&[DisplayItem::RoundRect {
        rect,
        radius: [radius.min(rect.h / 2).min(rect.w / 2); 4],
        fill,
        border: i32::from(edge != fill),
        border_color: edge,
        gradient: None,
    }]);
}

/// `a` moved `part`/16 of the way to `b`.
pub fn blend(a: Color, b: Color, part: u16) -> Color {
    let mix = |x: u8, y: u8| ((u16::from(x) * (16 - part) + u16::from(y) * part) / 16) as u8;
    Color {
        r: mix(a.r, b.r),
        g: mix(a.g, b.g),
        b: mix(a.b, b.b),
        ..a
    }
}
