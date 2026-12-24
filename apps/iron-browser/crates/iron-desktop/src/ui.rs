//! What the window chrome is drawn with: IRON Sans and rounded boxes.
//! Everything is clipped by the canvas clip the caller has set; glyphs are
//! cached by the canvas.

use crate::config::Theme;
use crate::damage;
use crate::icons::Icon;
use crate::{CELL_H, MONO_PX};
use alloc::borrow::Cow;
use alloc::string::String;
use iron_font::{FontSet, Run};
use iron_layout::{Color, Rect};
use iron_paint::Canvas;

pub const PX: i32 = 16;
/// The spacing scale: every pad and gap is one of these.
pub const GAP_S: i32 = 4;
pub const GAP_M: i32 = 8;
pub const GAP_L: i32 = 16;
/// Radius of small controls; windows and cards take `radio` from the config.
pub const RADIUS_S: i32 = 6;
/// Secondary text: labels under icons.
pub const TEXT_S: i32 = 13;
/// Height of a line in a file or settings list.
pub const LIST_ROW: i32 = 34;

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
    /// A setting that is on or off.
    Switch(bool),
    /// A number with minus and plus buttons.
    Stepper,
    /// The file manager's buttons; the text is its prompt.
    Toolbar,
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

/// A rounded box with a 1 pixel ring of `edge` (pass `fill` for none). Flat
/// parts are plain fills; only the corner pixels are blended.
pub fn round(c: &mut Canvas, rect: Rect, radius: i32, fill: Color, edge: Color) {
    let Rect { x, y, w, h } = rect;
    let r = radius.min(h / 2).min(w / 2).max(0);
    let mut put = |x, y, w, h, color| c.fill_rect(Rect { x, y, w, h }, color);
    put(x, y + r, w, h - 2 * r, fill);
    put(x + r, y, w - 2 * r, r, fill);
    put(x + r, y + h - r, w - 2 * r, r, fill);
    let ring = edge != fill;
    if ring {
        put(x + r, y, w - 2 * r, 1, edge);
        put(x + r, y + h - 1, w - 2 * r, 1, edge);
        put(x, y + r, 1, h - 2 * r, edge);
        put(x + w - 1, y + r, 1, h - 2 * r, edge);
    }
    for dy in 0..r {
        for dx in 0..r {
            let (outer, inner) = damage::coverage(r, 1, dx, dy);
            if outer == 0 {
                continue;
            }
            let mut color = fill;
            if ring {
                let rim = u16::from(outer.saturating_sub(inner));
                color = blend(fill, edge, rim * 16 / u16::from(outer));
            }
            color.a = outer;
            for px in [x + dx, x + w - 1 - dx] {
                for py in [y + dy, y + h - 1 - dy] {
                    put(px, py, 1, 1, color);
                }
            }
        }
    }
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

/// What the pointer and the keyboard are doing to a widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Rest,
    Hover,
    /// The current one: active window, keyboard cursor.
    Selected,
}

/// The quiet 1 pixel outline of floating surfaces.
pub fn edge(theme: &Theme) -> Color {
    blend(theme.surface, theme.text, 3)
}

/// A floating surface: menus, popups and notices.
pub fn card(c: &mut Canvas, rect: Rect, radius: i32, theme: &Theme) {
    round(c, rect, radius, theme.surface, edge(theme));
}

/// The back of a button or list row. Text on it stays [`Theme::text`]; the
/// accent only marks the selected one.
pub fn back(c: &mut Canvas, rect: Rect, radius: i32, theme: &Theme, state: State) {
    let fill = match state {
        State::Rest => return,
        State::Hover => blend(theme.surface, theme.text, 2),
        State::Selected => blend(theme.surface, theme.accent, 3),
    };
    round(c, rect, radius, fill, fill);
}

pub const SWITCH_W: i32 = 36;
pub const SWITCH_H: i32 = 20;

/// An on/off switch.
pub fn switch(c: &mut Canvas, x: i32, y: i32, on: bool, theme: &Theme) {
    let track = Rect {
        x,
        y,
        w: SWITCH_W,
        h: SWITCH_H,
    };
    let fill = if on {
        theme.accent
    } else {
        blend(theme.surface, theme.muted, 8)
    };
    round(c, track, SWITCH_H / 2, fill, fill);
    let knob = Rect {
        x: x + if on { SWITCH_W - SWITCH_H + 2 } else { 2 },
        y: y + 2,
        w: SWITCH_H - 4,
        h: SWITCH_H - 4,
    };
    round(c, knob, knob.w / 2, theme.surface, theme.surface);
}

/// A list row: [`back`] plus an accent mark at the left of the selected one.
pub fn row(c: &mut Canvas, rect: Rect, radius: i32, theme: &Theme, state: State) {
    back(c, rect, radius, theme, state);
    if state == State::Selected {
        let mark = Rect {
            x: rect.x + GAP_S / 2,
            y: rect.y + GAP_M,
            w: 3,
            h: rect.h - 2 * GAP_M,
        };
        round(c, mark, 2, theme.accent, theme.accent);
    }
}

pub fn width_px(text: &str, px: i32) -> i32 {
    iron_font::text_width(text, px, false)
}

/// [`fit`] for another size.
pub fn fit_px(text: &str, max: i32, px: i32) -> Cow<'_, str> {
    if width_px(text, px) <= max {
        return Cow::Borrowed(text);
    }
    let mut out = String::from(text);
    while !out.is_empty() && width_px(&out, px) + width_px("…", px) > max {
        out.pop();
    }
    out.push('…');
    Cow::Owned(out)
}

/// [`text`] in regular weight at another size.
pub fn text_px(c: &mut Canvas, x: i32, y: i32, h: i32, text: &str, color: Color, px: i32) {
    let m = iron_font::line_metrics(px);
    c.draw_sans(
        x,
        y + (h - m.ascent - m.descent) / 2,
        text,
        color,
        px,
        false,
    );
}
