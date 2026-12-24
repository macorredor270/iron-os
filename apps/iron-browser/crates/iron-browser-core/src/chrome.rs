//! The bar on top of the page: back, reload and home buttons and the address
//! field. It is built from the same display items as the page.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use iron_css::{Length, ObjectFit};
use iron_image::Image;
use iron_layout::{Color, Rect};
use iron_paint::DisplayItem;

use crate::gui::Hover;

/// Height of the bar, in pixels.
pub const CHROME_HEIGHT: i32 = 44;

/// Height of the tab strip above the bar.
pub const TABS_HEIGHT: i32 = 36;
const TAB_MIN: i32 = 112;
const TAB_MAX: i32 = 224;
const ROW: i32 = 32;
const SMALL: i32 = 13;

/// The colours of the interface.
pub struct Theme {
    pub strip: Color,
    pub surface: Color,
    pub field: Color,
    pub hover: Color,
    pub press: Color,
    pub edge: Color,
    pub text: Color,
    pub muted: Color,
    pub disabled: Color,
}

const DARK: Theme = Theme {
    strip: Color::rgb(0x0f, 0x11, 0x15),
    surface: Color::rgb(0x18, 0x1b, 0x21),
    field: Color::rgb(0x23, 0x27, 0x2f),
    hover: Color::rgb(0x2c, 0x31, 0x3b),
    press: Color::rgb(0x36, 0x3c, 0x48),
    edge: Color::rgb(0x2b, 0x30, 0x3a),
    text: Color::rgb(0xe6, 0xe8, 0xec),
    muted: Color::rgb(0x9a, 0xa0, 0xab),
    disabled: Color::rgb(0x55, 0x5b, 0x66),
};

const LIGHT: Theme = Theme {
    strip: Color::rgb(0xe3, 0xe5, 0xe9),
    surface: Color::rgb(0xf8, 0xf9, 0xfb),
    field: Color::rgb(0xea, 0xec, 0xf0),
    hover: Color::rgb(0xdd, 0xe0, 0xe6),
    press: Color::rgb(0xcf, 0xd3, 0xda),
    edge: Color::rgb(0xd2, 0xd6, 0xdd),
    text: Color::rgb(0x1b, 0x1e, 0x25),
    muted: Color::rgb(0x52, 0x58, 0x63),
    disabled: Color::rgb(0xa8, 0xad, 0xb6),
};

pub fn theme(light: bool) -> &'static Theme {
    if light { &LIGHT } else { &DARK }
}

pub const ACCENT: Color = Color::rgb(0xff, 0x7a, 0x1a);

const BUTTON: i32 = 32;
const TOP: i32 = (CHROME_HEIGHT - BUTTON) / 2;
const ICON: i32 = 18;
const ADDRESS_PX: i32 = 15;

const BACK: &str = "M15 4.5 L7.5 12 L15 19.5";
const RELOAD: &str = "M18.4 8 A7.5 7.5 0 1 0 19.5 12 M19.5 3.5 V8.6 H14.4";
const HOME: &str = "M3.5 11.5 L12 4 L20.5 11.5 M6 10 V20 H18 V10";
const SEARCH: &str = "M10.5 4 A6.5 6.5 0 1 0 10.5 17 A6.5 6.5 0 1 0 10.5 4 M15.3 15.3 L20.5 20.5";
const BOLT: &str = "M13.5 3 L6 13.5 H11 L10 21 L18 10.5 H13 Z";
const STAR: &str =
    "M12 4 L14.4 9.2 L20 9.9 L15.9 13.8 L17 19.4 L12 16.6 L7 19.4 L8.1 13.8 L4 9.9 L9.6 9.2 Z";
const MORE: &str = "M5 12 H6.5 M11.3 12 H12.8 M17.6 12 H19";
const PLUS: &str = "M12 5 V19 M5 12 H19";
const CROSS: &str = "M7 7 L17 17 M17 7 L7 17";
const FORWARD: &str = "M9 4.5 L16.5 12 L9 19.5";
const UP: &str = "M5 15 L12 8 L19 15";
const DOWN: &str = "M5 9 L12 16 L19 9";
const PADLOCK: &str = "M5.5 11 H18.5 V20 H5.5 Z M8.5 11 V7.5 A3.5 3.5 0 0 1 15.5 7.5 V11";
const WARNING: &str = "M12 4 L21 20 H3 Z M12 10 V15 M12 16.5 V18.3";

/// What the bar shows.
#[derive(Debug, Clone, Copy)]
pub struct Bar<'a> {
    /// The address of the page, or what is being typed.
    pub address: &'a str,
    pub typing: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub hover: Hover,
    pub light: bool,
    /// The whole address is selected: typing replaces it.
    pub selected: bool,
    /// The bookmark and menu buttons, and whether the page is bookmarked.
    pub star: Option<bool>,
    /// While loading, the step of the moving mark.
    pub loading: Option<u32>,
}

/// What a tab of the strip shows.
pub struct Label<'a> {
    pub title: &'a str,
    pub url: &'a str,
    pub icon: Option<Rc<Image>>,
    /// While loading, the step of the moving mark.
    pub loading: Option<u32>,
}

/// The box of each button, with what the pointer is over there.
pub const BUTTONS: [(Hover, Rect); 4] = [
    (Hover::Back, button(0)),
    (Hover::Forward, button(1)),
    (Hover::Reload, button(2)),
    (Hover::Home, button(3)),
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
    let x = button(4).x + 4;
    Rect {
        x,
        y: TOP,
        w: (width - x - 12).max(0),
        h: BUTTON,
    }
}

/// The bookmark and menu buttons at the right of the bar.
pub fn tool_rects(width: i32) -> [(Hover, Rect); 2] {
    let at = |x| Rect {
        x,
        y: TOP,
        w: BUTTON,
        h: BUTTON,
    };
    [
        (Hover::Star, at(width - 2 * BUTTON - 12)),
        (Hover::Menu, at(width - BUTTON - 8)),
    ]
}

/// The address field of the bar of a window with tools.
pub fn field_rect(width: i32) -> Rect {
    address_rect(width - 2 * BUTTON - 8)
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

fn label(x: i32, row: Rect, text: String, color: Color, px: i32) -> DisplayItem {
    let m = iron_font::line_metrics(px);
    DisplayItem::Text {
        x,
        y: row.y + (row.h - m.ascent - m.descent) / 2,
        text,
        color,
        scale: 1,
        bold: false,
        px,
        font: None,
        spacing: 0,
    }
}

fn text(x: i32, shown: String, color: Color) -> DisplayItem {
    let bar = Rect {
        x: 0,
        y: 0,
        w: 0,
        h: CHROME_HEIGHT,
    };
    label(x, bar, shown, color, ADDRESS_PX)
}

fn fill(rect: Rect, color: Color) -> DisplayItem {
    DisplayItem::Rect { rect, color }
}

fn width(text: &str) -> i32 {
    iron_font::text_width(text, ADDRESS_PX, false)
}

/// The start of `text` that fits in `room` pixels, with an ellipsis if cut.
pub(crate) fn fit(text: &str, room: i32) -> String {
    fit_at(text, room, ADDRESS_PX)
}

fn fit_at(text: &str, room: i32, px: i32) -> String {
    let width = |text: &str| iron_font::text_width(text, px, false);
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
    let t = theme(bar.light);
    let line = |y, h, color| {
        let rect = Rect {
            x: 0,
            y,
            w: bar_width,
            h,
        };
        fill(rect, color)
    };
    let mut items = Vec::from([
        line(0, CHROME_HEIGHT, t.surface),
        line(CHROME_HEIGHT - 1, 1, t.edge),
    ]);
    for ((hover, rect), path) in BUTTONS.into_iter().zip([
        BACK,
        FORWARD,
        if bar.loading.is_some() { CROSS } else { RELOAD },
        HOME,
    ]) {
        let enabled = match hover {
            Hover::Back => bar.can_go_back,
            Hover::Forward => bar.can_go_forward,
            _ => true,
        };
        if enabled && bar.hover == hover {
            items.push(round(rect, 8, t.hover, 0, t.hover));
        }
        let color = if enabled { t.text } else { t.disabled };
        let inset = (BUTTON - ICON) / 2;
        items.extend(icon(path, rect.x + inset, rect.y + inset, color));
    }

    if let Some(phase) = bar.loading {
        // A piece that crosses the window, again and again.
        let w = bar_width / 4;
        let x = (phase as i64 * 24 % (bar_width + w).max(1) as i64) as i32 - w;
        items.push(fill(
            Rect {
                x: x.max(0),
                y: CHROME_HEIGHT - 2,
                w: (x + w).min(bar_width) - x.max(0),
                h: 2,
            },
            ACCENT,
        ));
    }
    let field = match bar.star {
        Some(marked) => {
            for ((hover, rect), path) in tool_rects(bar_width).into_iter().zip([STAR, MORE]) {
                if bar.hover == hover {
                    items.push(round(rect, 8, t.hover, 0, t.hover));
                }
                let on = marked && hover == Hover::Star;
                let color = if on { ACCENT } else { t.text };
                items.extend(icon(path, rect.x + 7, rect.y + 7, color));
            }
            field_rect(bar_width)
        }
        None => address_rect(bar_width),
    };
    if field.w < 64 {
        return items;
    }
    let (inside, border, ring) = match (bar.typing, bar.hover) {
        (true, _) => (t.field, 1, ACCENT),
        (_, Hover::Address) => (t.hover, 1, t.edge),
        _ => (t.field, 1, t.edge),
    };
    items.push(round(field, BUTTON / 2, inside, border, ring));

    let (scheme, rest) = bar.address.split_once("://").unwrap_or(("", bar.address));
    let web = !bar.typing && matches!(scheme, "http" | "https");
    let (path, color) = match scheme {
        "https" if web => (PADLOCK, t.muted),
        "http" if web => (WARNING, ACCENT),
        "iron" if !bar.typing && bar.address != crate::browser::HOME => (BOLT, ACCENT),
        _ => (SEARCH, t.muted),
    };
    let at = field.y + (BUTTON - ICON) / 2;
    items.extend(icon(path, field.x + 13, at, color));

    let x = field.x + 40;
    let room = field.x + field.w - 16 - x;
    let mut caret = x;
    if bar.address.is_empty() || (!bar.typing && bar.address == crate::browser::HOME) {
        let hint = "Busca o escribe una dirección";
        items.push(text(x + 3, fit(hint, room - 3), t.muted));
    } else if bar.typing {
        // The end stays in sight: that is where the caret is.
        let mut shown = bar.address;
        while width(shown) > room - 4 {
            let mut chars = shown.chars();
            chars.next();
            shown = chars.as_str();
        }
        if bar.selected {
            let mark = Rect {
                x,
                y: TOP + 6,
                w: width(shown),
                h: BUTTON - 12,
            };
            let shade = Color { a: 90, ..ACCENT };
            items.push(fill(mark, shade));
        }
        items.push(text(x, String::from(shown), t.text));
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
        items.push(text(x, String::from(host), t.text));
        if !matches!(tail, "" | "/") {
            items.push(text(tail_x, String::from(tail), t.muted));
        }
    }
    if bar.typing && !bar.selected {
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

/// Boxes of a window's interface and what is in each, the topmost last.
pub type Zones = Vec<(Hover, Rect)>;

/// Width of each tab, the first one in sight and how many fit.
fn tab_slots(width: i32, count: usize, active: usize) -> (i32, usize, usize) {
    let room = width - BUTTON - 16;
    if count as i32 * TAB_MIN <= room {
        return ((room / count.max(1) as i32).min(TAB_MAX), 0, count);
    }
    // Room for the two arrows that reach the others.
    let room = room - 2 * BUTTON;
    let fit = (room / TAB_MIN).max(1) as usize;
    let first = (active + 1).saturating_sub(fit);
    (room / fit as i32, first, fit)
}

/// The tab strip of `tabs`, each with its title and address.
pub fn tab_strip(
    width: i32,
    tabs: &[Label<'_>],
    active: usize,
    hover: Hover,
    light: bool,
    zones: &mut Zones,
) -> Vec<DisplayItem> {
    let t = theme(light);
    let strip = Rect {
        x: 0,
        y: 0,
        w: width,
        h: TABS_HEIGHT,
    };
    let mut items = Vec::from([fill(strip, t.strip)]);
    let (each, first, fit_count) = tab_slots(width, tabs.len(), active);
    let square = |x| Rect {
        x,
        y: 4,
        w: ROW - 4,
        h: ROW - 4,
    };
    let button = |items: &mut Vec<DisplayItem>, zones: &mut Zones, what, rect: Rect, path| {
        if hover == what {
            items.push(round(rect, 8, t.hover, 0, t.hover));
        }
        items.extend(icon(path, rect.x + 5, rect.y + 5, t.muted));
        zones.push((what, rect));
    };
    let overflow = fit_count < tabs.len();
    let mut x = 4;
    if overflow {
        button(&mut items, zones, Hover::PrevTab, square(x), BACK);
        x += BUTTON;
    }
    for (i, tab) in tabs.iter().enumerate().skip(first).take(fit_count) {
        let rect = Rect {
            x,
            y: 4,
            w: each - 4,
            h: TABS_HEIGHT - 4,
        };
        let on = i == active;
        let lit =
            |n: usize| n == active || matches!(hover, Hover::Tab(m) | Hover::Close(m) if m == n);
        if on {
            // One shape with the bar below.
            let mut shape = round(rect, 10, t.surface, 0, t.surface);
            if let DisplayItem::RoundRect { radius, .. } = &mut shape {
                *radius = [10, 10, 0, 0];
            }
            items.push(shape);
        } else if lit(i) {
            let pill = Rect {
                h: rect.h - 4,
                ..rect
            };
            items.push(round(pill, 8, t.hover, 0, t.hover));
        } else if i + 1 < tabs.len() && !lit(i + 1) {
            let split = Rect {
                x: rect.x + rect.w + 1,
                y: rect.y + 8,
                w: 1,
                h: rect.h - 16,
            };
            items.push(fill(split, t.edge));
        }
        zones.push((Hover::Tab(i), rect));
        let (title, url) = (tab.title, tab.url);
        // The first letter of the site stands for its picture.
        let site = url.split_once("://").map_or(url, |(_, rest)| rest);
        let site = site.strip_prefix("www.").unwrap_or(site);
        let dot = Rect {
            x: rect.x + 8,
            y: rect.y + 8,
            w: 16,
            h: 16,
        };
        if let Some(phase) = tab.loading {
            // A dot that goes round a ring.
            let none = Color { a: 0, ..ACCENT };
            items.push(round(dot, 8, none, 1, t.press));
            const AT: [(i32, i32); 8] = [
                (6, 0),
                (10, 2),
                (12, 6),
                (10, 10),
                (6, 12),
                (2, 10),
                (0, 6),
                (2, 2),
            ];
            let (x, y) = AT[phase as usize % AT.len()];
            let spot = Rect {
                x: dot.x + x,
                y: dot.y + y,
                w: 4,
                h: 4,
            };
            items.push(round(spot, 2, ACCENT, 0, ACCENT));
        } else if let Some(image) = &tab.icon {
            items.push(DisplayItem::Image {
                rect: dot,
                image: image.clone(),
                fit: ObjectFit::Fill,
                position: [Length::Percent(50_000); 2],
            });
        } else if url.starts_with("iron:") {
            items.extend(icon(BOLT, dot.x - 1, dot.y - 1, ACCENT));
        } else {
            items.push(round(dot, 4, t.press, 0, t.press));
            let letter = site
                .chars()
                .find(|c| c.is_alphanumeric())
                .map_or('·', |c| c.to_ascii_uppercase());
            let letter = String::from(letter);
            let at = dot.x + (16 - iron_font::text_width(&letter, 11, false)) / 2;
            items.push(label(at, dot, letter, t.text, 11));
        }
        let closable = on || each >= 148;
        let room = rect.w - 32 - if closable { ROW - 4 } else { 8 };
        let name = if title.is_empty() || tab.loading.is_some() {
            site
        } else {
            title
        };
        let color = if on { t.text } else { t.muted };
        items.push(label(
            rect.x + 32,
            rect,
            fit_at(name, room, SMALL),
            color,
            SMALL,
        ));
        if closable {
            let close = square(rect.x + rect.w - ROW + 2);
            let close = Rect { y: 6, ..close };
            button(&mut items, zones, Hover::Close(i), close, CROSS);
        }
        x += each;
    }
    if overflow {
        button(&mut items, zones, Hover::NextTab, square(x), FORWARD);
        x += BUTTON;
    }
    button(&mut items, zones, Hover::NewTab, square(x + 2), PLUS);
    items
}

/// A floating panel of rows (text, detail): menus, suggestions and notes.
pub fn popup(
    rect: Rect,
    rows: &[(String, String)],
    chosen: Option<usize>,
    light: bool,
    zones: &mut Zones,
) -> Vec<DisplayItem> {
    let t = theme(light);
    let rect = Rect {
        h: rows.len() as i32 * ROW + 8,
        ..rect
    };
    let mut items = Vec::from([round(rect, 10, t.surface, 1, t.edge)]);
    zones.push((Hover::Panel, rect));
    for (i, (main, detail)) in rows.iter().enumerate() {
        let row = Rect {
            x: rect.x + 4,
            y: rect.y + 4 + i as i32 * ROW,
            w: rect.w - 8,
            h: ROW,
        };
        if chosen == Some(i) {
            items.push(round(row, 8, t.hover, 0, t.hover));
        }
        zones.push((Hover::Item(i), row));
        // Short details (key names) sit at the right; addresses follow the text.
        let detail_w = iron_font::text_width(detail, SMALL, false);
        let short = detail_w <= row.w * 2 / 5;
        let room = row.w - 24 - if short { detail_w + 8 } else { row.w / 2 };
        let main = fit_at(main, room, SMALL);
        let after = row.x + 20 + iron_font::text_width(&main, SMALL, false);
        items.push(label(row.x + 12, row, main, t.text, SMALL));
        let (at, shown) = if short {
            (row.x + row.w - 12 - detail_w, detail.clone())
        } else {
            (after, fit_at(detail, row.x + row.w - 12 - after, SMALL))
        };
        items.push(label(at, row, shown, t.muted, SMALL));
    }
    items
}

/// The find bar, at the top right of the page: `at` of `count` matches.
pub fn find_bar(
    (width, top): (i32, i32),
    query: &str,
    (at, count): (usize, usize),
    hover: Hover,
    light: bool,
    zones: &mut Zones,
) -> Vec<DisplayItem> {
    let t = theme(light);
    let rect = Rect {
        x: (width - 368).max(8),
        y: top + 8,
        w: 352.min(width - 16),
        h: 44,
    };
    let mut items = Vec::from([round(rect, 10, t.surface, 1, t.edge)]);
    zones.push((Hover::Panel, rect));
    let field = Rect {
        x: rect.x + 6,
        y: rect.y + 6,
        w: rect.w - 12 - 3 * BUTTON,
        h: BUTTON,
    };
    items.push(round(field, 8, t.field, 2, ACCENT));
    let number = if count == 0 {
        String::from("0/0")
    } else {
        format!("{}/{count}", at + 1)
    };
    let number_w = iron_font::text_width(&number, SMALL, false);
    let shown = fit_at(query, field.w - number_w - 32, SMALL);
    let caret = field.x + 10 + iron_font::text_width(&shown, SMALL, false);
    if query.is_empty() {
        let hint = String::from("Buscar en la página");
        items.push(label(field.x + 14, field, hint, t.muted, SMALL));
    } else {
        items.push(label(field.x + 10, field, shown, t.text, SMALL));
    }
    let bar = Rect {
        x: caret + 1,
        y: field.y + 8,
        w: 2,
        h: field.h - 16,
    };
    items.push(fill(bar, ACCENT));
    let number_x = field.x + field.w - number_w - 10;
    items.push(label(number_x, field, number, t.muted, SMALL));
    let buttons = [
        (Hover::FindPrev, UP),
        (Hover::FindNext, DOWN),
        (Hover::FindClose, CROSS),
    ];
    for (i, (what, path)) in buttons.into_iter().enumerate() {
        let b = Rect {
            x: field.x + field.w + i as i32 * BUTTON,
            y: field.y,
            w: BUTTON,
            h: BUTTON,
        };
        if hover == what {
            items.push(round(b, 8, t.hover, 0, t.hover));
        }
        items.extend(icon(path, b.x + 7, b.y + 7, t.text));
        zones.push((what, b));
    }
    items
}
