//! The page as last painted: a new frame moves it with the scroll and paints
//! again only where the display list differs.

use alloc::rc::Rc;
use alloc::vec::Vec;
use iron_layout::{Color, Rect};
use iron_paint::{Canvas, DisplayItem};

use crate::gui::{item_span, scale};

/// Rectangles painted apart in one frame; beyond it the nearest are joined.
const MAX_PARTS: usize = 6;

pub(crate) struct Painted {
    canvas: Canvas,
    items: Rc<Vec<DisplayItem>>,
    scroll: i32,
    zoom: i32,
    background: Color,
}

fn same(a: &DisplayItem, b: &DisplayItem) -> bool {
    use DisplayItem::{Image, Layer, Mask, Text};
    match (a, b) {
        (
            Image {
                rect,
                image,
                fit,
                position,
            },
            Image {
                rect: r,
                image: i,
                fit: f,
                position: p,
            },
        ) => Rc::ptr_eq(image, i) && (rect, fit, position) == (r, f, p),
        (
            Text {
                x,
                y,
                text,
                color,
                scale,
                bold,
                px,
                font,
                spacing,
            },
            Text {
                x: x2,
                y: y2,
                text: text2,
                color: color2,
                scale: scale2,
                bold: bold2,
                px: px2,
                font: font2,
                spacing: spacing2,
            },
        ) => {
            (x, y, scale, bold, px, spacing, color)
                == (x2, y2, scale2, bold2, px2, spacing2, color2)
                && match (font, font2) {
                    (Some(a), Some(b)) => Rc::ptr_eq(a, b) || a.id == b.id,
                    (None, None) => true,
                    _ => false,
                }
                && text == text2
        }
        (Mask { rect, items }, Mask { rect: r, items: i }) => rect == r && all_same(items, i),
        (
            Layer {
                rect,
                source,
                origin,
                area,
                effect,
                items,
            },
            Layer {
                rect: rect2,
                source: source2,
                origin: origin2,
                area: area2,
                effect: effect2,
                items: items2,
            },
        ) => {
            (rect, source, origin, area) == (rect2, source2, origin2, area2)
                && effect == effect2
                && all_same(items, items2)
        }
        _ => a == b,
    }
}

fn all_same(a: &[DisplayItem], b: &[DisplayItem]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
}

fn join(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}

fn meet(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let right = a.x.saturating_add(a.w).min(b.x.saturating_add(b.w));
    let bottom = a.y.saturating_add(a.h).min(b.y.saturating_add(b.h));
    Rect {
        x,
        y,
        w: (right - x).max(0),
        h: (bottom - y).max(0),
    }
}

fn area(r: Rect) -> i64 {
    i64::from(r.w.max(0)) * i64::from(r.h.max(0))
}

/// Adds `rect` to the parts to paint, which stay apart from each other.
fn add(parts: &mut Vec<Rect>, mut rect: Rect) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    // What is joined may touch another one.
    while let Some(i) = parts.iter().position(|p| {
        area(meet(*p, rect)) > 0 || area(join(*p, rect)) <= area(*p) + area(rect) + 4096
    }) {
        rect = join(parts.swap_remove(i), rect);
    }
    parts.push(rect);
    if parts.len() > MAX_PARTS {
        let last = parts.pop().unwrap_or(rect);
        let grown = |p: &Rect| area(join(*p, last)) - area(*p);
        if let Some(i) = (0..parts.len()).min_by_key(|&i| grown(&parts[i])) {
            let joined = join(parts.swap_remove(i), last);
            add(parts, joined);
        }
    }
}

/// Everything `item` can paint over, on the document, `width` wide.
fn reach(item: &DisplayItem, width: i32) -> Rect {
    let (y, h) = item_span(item);
    let spread = |rect: Rect, by: i32| Rect {
        x: rect.x.saturating_sub(by),
        y: rect.y.saturating_sub(by),
        w: rect.w.saturating_add(2 * by),
        h: rect.h.saturating_add(2 * by),
    };
    match item {
        DisplayItem::Rect { rect, .. }
        | DisplayItem::RoundRect { rect, .. }
        | DisplayItem::Image { rect, .. }
        | DisplayItem::Clip { rect, .. }
        | DisplayItem::Mask { rect, .. } => spread(*rect, 1),
        DisplayItem::Shadow {
            rect, blur, hole, ..
        } => join(spread(*rect, 2 * blur + 2), hole.0),
        DisplayItem::Layer { rect, source, .. } => spread(join(*rect, *source), 1),
        DisplayItem::Text {
            x, text, px, font, ..
        } if *px > 0 => {
            // Accents and swashes leave the line and the advance.
            let long: i32 = if font.is_none() && text.len() < 200 {
                crate::gui::widths(item).iter().sum()
            } else {
                width - x
            };
            Rect {
                x: x - px,
                y: y - px / 2,
                w: long + 2 * px,
                h: h + px,
            }
        }
        DisplayItem::Text { .. } | DisplayItem::Logo { .. } => Rect {
            x: 0,
            y,
            w: width,
            h,
        },
        DisplayItem::ClipEnd => Rect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        },
    }
}

/// Whether what is behind the box changes how it looks beyond its pixels.
fn backdrop(item: &DisplayItem) -> Option<Rect> {
    match item {
        DisplayItem::Layer { rect, effect, .. } if !effect.backdrop.is_empty() => Some(*rect),
        DisplayItem::Layer { items, .. } => items.iter().find_map(backdrop),
        _ => None,
    }
}

impl Painted {
    /// The page `width`x`height` pixels large at `scroll`, brought up to date
    /// from `old`.
    pub(crate) fn update(
        old: Option<Painted>,
        items: &Rc<Vec<DisplayItem>>,
        (width, height): (i32, i32),
        (scroll, zoom): (i32, i32),
        background: Color,
    ) -> Option<Painted> {
        let whole = Rect {
            x: 0,
            y: 0,
            w: width,
            h: height,
        };
        let mut parts = Vec::new();
        let mut page = match old {
            Some(old)
                if (old.canvas.width, old.canvas.height) == (width as usize, height as usize) =>
            {
                old
            }
            _ => {
                parts.push(whole);
                Painted {
                    canvas: Canvas::new(width, height, background).ok()?,
                    items: Rc::clone(items),
                    scroll,
                    zoom,
                    background,
                }
            }
        };
        // shortcut: a zoomed page rounds each scroll its own way.
        let moved = page.scroll != scroll;
        if page.zoom != zoom || page.background != background || (moved && zoom != 100) {
            parts = alloc::vec![whole];
        }
        if parts.is_empty() {
            page.shift(scroll - page.scroll, &mut parts);
            page.compare(items, (scroll, zoom), whole, &mut parts);
        }
        // Blurring what is behind needs all of it.
        for rect in items.iter().filter_map(backdrop) {
            let rect = meet(on_window(rect, scroll, zoom), whole);
            if parts.iter().any(|p| area(meet(*p, rect)) > 0) {
                add(&mut parts, rect);
            }
        }
        if parts.iter().map(|p| area(*p)).sum::<i64>() * 10 > area(whole) * 9 {
            parts = alloc::vec![whole];
        }
        page.items = Rc::clone(items);
        (page.scroll, page.zoom, page.background) = (scroll, zoom, background);
        for part in parts {
            page.paint(part);
        }
        Some(page)
    }

    /// Moves what stays in view `by` pixels up and notes what comes in.
    fn shift(&mut self, by: i32, parts: &mut Vec<Rect>) {
        let (w, h) = (self.canvas.width as i32, self.canvas.height as i32);
        if by == 0 {
            return;
        }
        let gone = by.checked_abs().unwrap_or(h).min(h);
        let bytes = gone as usize * self.canvas.width * 3;
        let pixels = &mut self.canvas.pixels;
        let y = if by > 0 {
            pixels.copy_within(bytes.., 0);
            h - gone
        } else {
            let end = pixels.len() - bytes;
            pixels.copy_within(..end, bytes);
            0
        };
        parts.push(Rect {
            x: 0,
            y,
            w,
            h: gone,
        });
    }

    /// Notes where the items of the last frame and `new` differ.
    fn compare(
        &self,
        new: &Rc<Vec<DisplayItem>>,
        (scroll, zoom): (i32, i32),
        whole: Rect,
        parts: &mut Vec<Rect>,
    ) {
        if Rc::ptr_eq(new, &self.items) {
            return;
        }
        let page = whole.w * 100 / zoom.max(1) + 1;
        let mut note = |item: &DisplayItem| {
            let rect = meet(on_window(reach(item, page), scroll, zoom), whole);
            add(parts, rect);
        };
        let (a, b) = (&self.items[..], &new[..]);
        if a.len() == b.len() {
            for (a, b) in a.iter().zip(b).filter(|(a, b)| !same(a, b)) {
                note(a);
                note(b);
            }
            return;
        }
        let start = a.iter().zip(b).take_while(|(a, b)| same(a, b)).count();
        let rest = a[start..].iter().rev().zip(b[start..].iter().rev());
        let end = rest.take_while(|(a, b)| same(a, b)).count();
        a[start..a.len() - end].iter().for_each(&mut note);
        b[start..b.len() - end].iter().for_each(&mut note);
        // An unpaired clip reaches all it holds.
        let marks = |list: &[DisplayItem]| {
            list.iter()
                .map(|i| match i {
                    DisplayItem::Clip { .. } | DisplayItem::Mask { .. } => 1,
                    DisplayItem::ClipEnd => -1,
                    _ => 0,
                })
                .sum::<i32>()
        };
        if marks(&a[start..a.len() - end]) != 0 || marks(&b[start..b.len() - end]) != 0 {
            add(parts, whole);
        }
    }

    /// Paints again the pixels of `part`.
    fn paint(&mut self, part: Rect) {
        let canvas = &mut self.canvas;
        let clip = DisplayItem::Clip {
            rect: part,
            alpha: 255,
            radius: [0; 4],
        };
        canvas.paint(core::slice::from_ref(&clip));
        canvas.fill_rect(part, self.background);
        let (scroll, zoom) = (self.scroll, self.zoom);
        // The rows of the document that show in it, and some more: rounding.
        let (top, bottom) = (
            part.y * 100 / zoom + scroll - 2,
            (part.y + part.h) * 100 / zoom + scroll + 2,
        );
        for item in self.items.iter() {
            let (iy, ih) = item_span(item);
            // Clip markers are painted even when their rectangle is out of
            // view: the items below them still need the clip.
            let marker = matches!(
                item,
                DisplayItem::Clip { .. } | DisplayItem::Mask { .. } | DisplayItem::ClipEnd
            );
            let more = match item {
                DisplayItem::Text { px, .. } => px / 2,
                DisplayItem::Shadow { blur, .. } => 2 * blur + 2,
                _ => 0,
            };
            if !marker && (iy + ih + more < top || iy - more > bottom) {
                continue;
            }
            let mut item = item.clone();
            item.translate(0, -scroll);
            if zoom != 100 {
                scale(&mut item, zoom);
            }
            canvas.paint(core::slice::from_ref(&item));
        }
        canvas.paint(&[DisplayItem::ClipEnd]);
    }

    /// Copies the page into `out`, `top` rows below its upper edge.
    pub(crate) fn show(&self, out: &mut Canvas, top: usize) {
        let from = &self.canvas;
        if from.width == out.width {
            let at = (top * out.width * 3).min(out.pixels.len());
            let len = from.pixels.len().min(out.pixels.len() - at);
            out.pixels[at..at + len].copy_from_slice(&from.pixels[..len]);
        }
    }
}

/// A rectangle of the document on the page canvas.
fn on_window(r: Rect, scroll: i32, zoom: i32) -> Rect {
    if zoom == 100 {
        return Rect {
            y: r.y.saturating_sub(scroll),
            ..r
        };
    }
    let z = |v: i32| (i64::from(v) * i64::from(zoom) / 100) as i32;
    Rect {
        x: z(r.x) - 1,
        y: z(r.y.saturating_sub(scroll)) - 1,
        w: z(r.w) + 3,
        h: z(r.h) + 3,
    }
}
