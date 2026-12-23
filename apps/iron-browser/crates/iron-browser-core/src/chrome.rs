//! The bar on top of the page: back, reload and home buttons and the address
//! field. It is built from the same display items as the page.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use iron_css::{Length, ObjectFit};
use iron_layout::{Color, Rect};
use iron_paint::DisplayItem;

use crate::gui::Hover;

/// Height of the bar, in pixels.
pub const CHROME_HEIGHT: i32 = 44;

// The desktop's default palette.
pub const SURFACE: Color = Color::rgb(0x17, 0x1a, 0x21);
const FIELD: Color = Color::rgb(0x26, 0x2a, 0x34);
const FIELD_HOVER: Color = Color::rgb(0x2e, 0x33, 0x3f);
pub const EDGE: Color = Color::rgb(0x2a, 0x2f, 0x3a);
pub const ACCENT: Color = Color::rgb(0xff, 0x7a, 0x1a);
pub const TEXT: Color = Color::rgb(0xe6, 0xe8, 0xec);
const MUTED: Color = Color::rgb(0x8b, 0x90, 0x9a);

const BUTTON: i32 = 32;
const TOP: i32 = (CHROME_HEIGHT - BUTTON) / 2;
const ICON: i32 = 18;
const ADDRESS_PX: i32 = 15;

const BACK: &str = "M15 4.5 L7.5 12 L15 19.5";
const RELOAD: &str = "M18.4 8 A7.5 7.5 0 1 0 19.5 12 M19.5 3.5 V8.6 H14.4";
const HOME: &str = "M3.5 11.5 L12 4 L20.5 11.5 M6 10 V20 H18 V10";
const SEARCH: &str = "M10.5 4 A6.5 6.5 0 1 0 10.5 17 A6.5 6.5 0 1 0 10.5 4 M15.3 15.3 L20.5 20.5";
const PADLOCK: &str = "M5.5 11 H18.5 V20 H5.5 Z M8.5 11 V7.5 A3.5 3.5 0 0 1 15.5 7.5 V11";
const WARNING: &str = "M12 4 L21 20 H3 Z M12 10 V15 M12 16.5 V18.3";

/// What the bar shows.
#[derive(Debug, Clone, Copy)]
pub struct Bar<'a> {
    /// The address of the page, or what is being typed.
    pub address: &'a str,
    pub typing: bool,
    pub can_go_back: bool,
    pub hover: Hover,
}

/// The box of each button, with what the pointer is over there.
pub const BUTTONS: [(Hover, Rect); 3] = [
    (Hover::Back, button(0)),
    (Hover::Reload, button(1)),
    (Hover::Home, button(2)),
];

const fn button(i: i32) -> Rect {
    Rect {
        x: 8 + i * (BUTTON + 4),
        y: TOP,
        w: BUTTON,
        h: BUTTON,
    }
}

/// The address field of a bar `width` pixels wide.
pub fn address_rect(width: i32) -> Rect {
    let x = button(3).x + 4;
    Rect {
        x,
        y: TOP,
        w: (width - x - 12).max(0),
        h: BUTTON,
    }
}

fn icon(path: &str, x: i32, y: i32, color: Color) -> Option<DisplayItem> {
    let svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='{ICON}' height='{ICON}' viewBox='0 0 24 24'>\
         <path d='{path}' fill='none' stroke='#{:02x}{:02x}{:02x}' stroke-width='2'/></svg>",
        color.r, color.g, color.b
    );
    let image = iron_image::svg::render(svg.as_bytes(), None).ok()?;
    Some(DisplayItem::Image {
        rect: Rect {
            x,
            y,
            w: ICON,
            h: ICON,
        },
        image: Rc::new(image),
        fit: ObjectFit::Fill,
        position: [Length::Percent(50_000); 2],
    })
}

fn round(rect: Rect, radius: i32, fill: Color, border: i32, border_color: Color) -> DisplayItem {
    DisplayItem::RoundRect {
        rect,
        radius: [radius; 4],
        fill,
        border,
        border_color,
        gradient: None,
    }
}

fn text(x: i32, text: String, color: Color) -> DisplayItem {
    let m = iron_font::line_metrics(ADDRESS_PX);
    DisplayItem::Text {
        x,
        y: (CHROME_HEIGHT - m.ascent - m.descent) / 2,
        text,
        color,
        scale: 1,
        bold: false,
        px: ADDRESS_PX,
        font: None,
        spacing: 0,
    }
}

fn width(text: &str) -> i32 {
    iron_font::text_width(text, ADDRESS_PX, false)
}

/// The start of `text` that fits in `room` pixels, with an ellipsis if cut.
pub(crate) fn fit(text: &str, room: i32) -> String {
    if width(text) <= room {
        return String::from(text);
    }
    let mut out = String::new();
    for c in text.chars() {
        out.push(c);
        out.push('…');
        let fits = width(&out) <= room;
        out.pop();
        if !fits {
            out.pop();
            break;
        }
    }
    out.push('…');
    out
}

/// Display items for the bar of `width` pixels.
pub fn chrome_items(bar_width: i32, bar: &Bar<'_>) -> Vec<DisplayItem> {
    let line = |y, h, color| DisplayItem::Rect {
        rect: Rect {
            x: 0,
            y,
            w: bar_width,
            h,
        },
        color,
    };
    let mut items = Vec::from([
        line(0, CHROME_HEIGHT, SURFACE),
        line(CHROME_HEIGHT - 1, 1, EDGE),
    ]);
    for ((hover, rect), path) in BUTTONS.into_iter().zip([BACK, RELOAD, HOME]) {
        let enabled = hover != Hover::Back || bar.can_go_back;
        if enabled && bar.hover == hover {
            items.push(round(rect, BUTTON / 2, FIELD_HOVER, 0, FIELD_HOVER));
        }
        let color = if enabled {
            TEXT
        } else {
            Color::rgb(0x4a, 0x4f, 0x5a)
        };
        let inset = (BUTTON - ICON) / 2;
        items.extend(icon(path, rect.x + inset, rect.y + inset, color));
    }

    let field = address_rect(bar_width);
    if field.w < 64 {
        return items;
    }
    let (fill, border) = match (bar.typing, bar.hover) {
        (true, _) => (SURFACE, 2),
        (_, Hover::Address) => (FIELD_HOVER, 0),
        _ => (FIELD, 0),
    };
    items.push(round(field, BUTTON / 2, fill, border, ACCENT));

    let (scheme, rest) = bar.address.split_once("://").unwrap_or(("", bar.address));
    let web = !bar.typing && matches!(scheme, "http" | "https");
    let (path, color) = match scheme {
        "https" if web => (PADLOCK, MUTED),
        "http" if web => (WARNING, ACCENT),
        _ => (SEARCH, MUTED),
    };
    let at = field.y + (BUTTON - ICON) / 2;
    items.extend(icon(path, field.x + 11, at, color));

    let x = field.x + 38;
    let room = field.x + field.w - 16 - x;
    let mut caret = x;
    if bar.address.is_empty() || (!bar.typing && bar.address == crate::browser::HOME) {
        let hint = "Busca o escribe una dirección";
        items.push(text(x + 3, fit(hint, room - 3), MUTED));
    } else if bar.typing {
        // The end stays in sight: that is where the caret is.
        let mut shown = bar.address;
        while width(shown) > room - 4 {
            let mut chars = shown.chars();
            chars.next();
            shown = chars.as_str();
        }
        items.push(text(x, String::from(shown), TEXT));
        caret += width(shown) + 1;
    } else {
        // The site stands out; `https://` says nothing the padlock does not.
        let shown = fit(if web { rest } else { bar.address }, room);
        let host = if web {
            shown.find(['/', '?', '#']).unwrap_or(shown.len())
        } else {
            shown.len()
        };
        let (host, tail) = shown.split_at(host);
        let tail_x = x + width(host);
        items.push(text(x, String::from(host), TEXT));
        if !matches!(tail, "" | "/") {
            items.push(text(tail_x, String::from(tail), MUTED));
        }
    }
    if bar.typing {
        items.push(DisplayItem::Rect {
            rect: Rect {
                x: caret,
                y: TOP + 7,
                w: 2,
                h: BUTTON - 14,
            },
            color: ACCENT,
        });
    }
    items
}
