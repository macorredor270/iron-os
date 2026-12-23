//! Graphical browser (B2/B7), shared by the Linux X11 window and the IRON OS
//! framebuffer: the monochrome IRON chrome (logo, back button, address
//! field), the laid-out page painted by `iron-paint`, a status bar, a mouse
//! pointer, clickable links and form controls, wheel and keyboard scrolling.
//!
//! Front ends only translate their events into [`Event`]s and copy the
//! [`Canvas`] returned by [`Gui::frame`] to the screen.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_dom::NodeId;
use iron_layout::{Color, Layout, Rect};
use iron_paint::{Canvas, DisplayItem};

use crate::browser::{Browser, Key, Loader, classify_input};
use crate::{CHROME_HEIGHT, View};

/// Height of the status bar at the bottom, in pixels.
pub const STATUS_HEIGHT: i32 = 28;
const BACK_W: i32 = 36;
const LOGO_X: i32 = 12 + BACK_W;
const WHEEL_STEP: i32 = 60;
/// Text sizes of the address field and the status bar, in pixels.
const ADDRESS_PX: i32 = 15;
const STATUS_PX: i32 = 15;

const BLACK: Color = Color::rgb(0, 0, 0);
const WHITE: Color = Color::rgb(255, 255, 255);
const DARK: Color = Color::rgb(24, 24, 24);
const GREY: Color = Color::rgb(150, 150, 150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Key(Key),
    /// Pointer moved to (x, y) in window pixels.
    Move(i32, i32),
    /// Primary button pressed at (x, y).
    Click(i32, i32),
    /// Wheel: positive scrolls down, in notches.
    Wheel(i32),
    Resize(i32, i32),
}

/// What the pointer is over (front ends may pick a cursor shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hover {
    Nothing,
    Link,
    Address,
    Back,
}

struct LinkArea {
    rect: Rect,
    href: String,
    node: NodeId,
}

pub struct Gui {
    pub browser: Browser,
    width: i32,
    height: i32,
    scroll: i32,
    mouse: (i32, i32),
    /// Generation, page and edited text the layout was made for.
    laid_out: Option<(u64, u64, Option<String>)>,
    layout: Option<Layout>,
    /// The presented document the layout was made from.
    dom: iron_dom::Document,
    /// `layout` with fixed and sticky boxes moved to `viewed`, if it has any.
    view: Option<Layout>,
    viewed: Option<i32>,
    /// The styles of `layout`, for the addresses of its backgrounds.
    styles: Option<iron_css::StyleMap>,
    /// Sizes of the boxes that `@container` asks for.
    containers: BTreeMap<usize, (i32, i32)>,
    /// Selected page text: start and end points in document coordinates.
    selection: Option<((i32, i32), (i32, i32))>,
    items: Vec<DisplayItem>,
    background: Color,
    links: Vec<LinkArea>,
    /// Draw the pointer into the frame (framebuffers have no cursor).
    pub draw_pointer: bool,
}

/// Turns the pixel size of a window into a text grid for the text renderer
/// that the browser keeps (status, link list, history).
fn grid(width: i32, height: i32) -> (usize, usize) {
    ((width / 12).max(20) as usize, (height / 20).max(5) as usize)
}

/// Pixels of page in a window `height` high.
fn view_height(height: i32) -> i32 {
    (height - CHROME_HEIGHT - STATUS_HEIGHT).max(1)
}

impl Gui {
    pub fn new(width: i32, height: i32, start: &str, loader: &mut dyn Loader) -> Self {
        let (cols, rows) = grid(width, height);
        let (width, height) = (width.clamp(200, 4096), height.clamp(150, 4096));
        let view = View {
            width,
            height: view_height(height),
            scroll: 0,
        };
        let browser = Browser::with_view(cols, rows, view, start, loader, true);
        let mut gui = Gui {
            browser,
            width,
            height,
            scroll: 0,
            mouse: (-100, -100),
            laid_out: None,
            layout: None,
            dom: iron_dom::Document::default(),
            view: None,
            viewed: None,
            styles: None,
            containers: BTreeMap::new(),
            selection: None,
            items: Vec::new(),
            background: WHITE,
            links: Vec::new(),
            draw_pointer: false,
        };
        gui.relayout();
        gui
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    fn view_height(&self) -> i32 {
        view_height(self.height)
    }

    fn doc_height(&self) -> i32 {
        self.layout.as_ref().map_or(0, |l| l.height)
    }

    fn max_scroll(&self) -> i32 {
        (self.doc_height() - self.view_height()).max(0)
    }

    /// Lays the document out again when it or the width changed.
    fn relayout(&mut self) {
        let editing = self.browser.editing.as_ref().map(|e| e.value.clone());
        let key = (self.browser.generation, self.browser.loads, editing);
        if self.laid_out.as_ref() == Some(&key)
            && self
                .layout
                .as_ref()
                .is_some_and(|l| l.viewport.0 == self.width)
        {
            self.obey_scroll();
            self.sync_view();
            return;
        }
        if self
            .laid_out
            .as_ref()
            .is_some_and(|(_, page, _)| *page != key.1)
        {
            self.scroll = 0;
        }
        let dom = self.browser.presented_graphical();
        let ua = iron_css::parse_stylesheet(iron_css::USER_AGENT_CSS);
        let author = iron_css::parse_stylesheet(&iron_css::collect_author_css(&dom));
        // The toolbar has the logo; the one in block characters is for text mode.
        let own = iron_css::parse_stylesheet("#iron-text-logo { display: none }");
        let browser = &self.browser;
        let sizes = |id| {
            browser
                .image(id)
                .map(|i| i.natural())
                .map(|(w, h)| (w as i32, h as i32))
        };
        let view = (self.width, self.view_height());
        let (styles, layout) = crate::lay_out(
            &dom,
            &ua,
            &[author, own],
            view,
            &sizes,
            &browser.fonts(),
            &mut self.containers,
            None,
        );
        self.background = iron_paint::canvas_background(&layout);
        self.layout = Some(layout);
        self.styles = Some(styles);
        self.selection = None;
        self.dom = dom;
        self.laid_out = Some(key);
        self.scroll = self.scroll.min(self.max_scroll());
        self.obey_scroll();
        self.viewed = None;
        self.sync_view();
    }

    /// Scrolls to where the page asked for.
    fn obey_scroll(&mut self) {
        if let Some(top) = self.browser.scroll_to.take() {
            self.scroll = top.clamp(0, self.max_scroll());
        }
    }

    /// The layout as it looks at the current scroll.
    fn view(&self) -> Option<&Layout> {
        self.view.as_ref().or(self.layout.as_ref())
    }

    /// Rebuilds what is painted and hit-tested: after a layout, and on every
    /// scroll change when boxes follow the scroll.
    fn sync_view(&mut self) {
        let follows = self.layout.as_ref().is_some_and(Layout::follows_scroll);
        if self.viewed.is_some_and(|at| !follows || at == self.scroll) {
            return;
        }
        self.viewed = Some(self.scroll);
        self.view = match &self.layout {
            Some(layout) if follows => Some(layout.scrolled(self.scroll)),
            _ => None,
        };
        let Some(view) = self.view.as_ref().or(self.layout.as_ref()) else {
            return;
        };
        let browser = &self.browser;
        let styles = &self.styles;
        self.items = iron_paint::build_display_list_with_backgrounds(
            view,
            &|id| browser.image(id),
            &|key| {
                let (_, url) = styles.as_ref()?.image_urls().find(|(own, _)| *own == key)?;
                browser.background(url)
            },
        );
        let dom = &self.dom;
        // A control answers over its whole box, not only over its text.
        let controls = view.box_areas().into_iter().filter(|&(node, _)| {
            dom.element(node)
                .and_then(|e| e.attr("href"))
                .is_some_and(|href| href.starts_with(crate::forms::SCHEME))
        });
        self.links = view
            .link_areas()
            .into_iter()
            .chain(controls)
            .filter_map(|(node, rect)| {
                let href = String::from(dom.element(node)?.attr("href")?);
                Some(LinkArea { rect, href, node })
            })
            .collect();
    }

    /// The topmost element under a point of the window.
    fn node_at(&self, x: i32, y: i32) -> Option<NodeId> {
        if y < CHROME_HEIGHT || y >= self.height - STATUS_HEIGHT {
            return None;
        }
        let dy = y - CHROME_HEIGHT + self.scroll;
        let areas = self.view()?.box_areas();
        areas
            .into_iter()
            .find(|(_, rect)| contains(*rect, x, dy))
            .map(|(node, _)| node)
    }

    fn scroll_by(&mut self, dy: i32) {
        self.scroll = (self.scroll + dy).clamp(0, self.max_scroll());
    }

    fn link_at(&self, x: i32, y: i32) -> Option<&LinkArea> {
        if y < CHROME_HEIGHT || y >= self.height - STATUS_HEIGHT {
            return None;
        }
        let dy = y - CHROME_HEIGHT + self.scroll;
        self.links.iter().find(|l| contains(l.rect, x, dy))
    }

    fn address_rect(&self) -> Rect {
        let x = LOGO_X + iron_paint::logo::WIDTH as i32 + 16;
        Rect {
            x,
            y: 8,
            w: (self.width - x - 12).max(0),
            h: CHROME_HEIGHT - 16,
        }
    }

    pub fn hover(&self) -> Hover {
        let (x, y) = self.mouse;
        if contains(
            Rect {
                x: 6,
                y: 8,
                w: BACK_W - 4,
                h: CHROME_HEIGHT - 16,
            },
            x,
            y,
        ) {
            Hover::Back
        } else if contains(self.address_rect(), x, y) {
            Hover::Address
        } else if self.link_at(x, y).is_some() {
            Hover::Link
        } else {
            Hover::Nothing
        }
    }

    /// Handles one event. Returns `false` when the user quits.
    pub fn handle(&mut self, event: Event, loader: &mut dyn Loader) -> bool {
        match event {
            Event::Resize(w, h) => {
                self.width = w.clamp(200, 4096);
                self.height = h.clamp(150, 4096);
                self.laid_out = None;
            }
            Event::Move(x, y) => self.mouse = (x, y),
            Event::Wheel(n) => self.scroll_by(n * WHEEL_STEP),
            Event::Click(x, y) => {
                self.mouse = (x, y);
                match self.hover() {
                    Hover::Back => {
                        self.browser.input = None;
                        self.browser.editing = None;
                        self.browser.back(loader);
                    }
                    Hover::Address => {
                        self.browser.editing = None;
                        self.browser.input = Some(String::new());
                    }
                    Hover::Link => {
                        if let Some((node, href)) =
                            self.link_at(x, y).map(|l| (l.node, l.href.clone()))
                        {
                            self.browser.input = None;
                            // Clicking elsewhere ends a text edit (kept).
                            if self.browser.editing.is_some() {
                                self.browser.handle(Key::Tab, loader);
                            }
                            self.browser.click_link(Some(node), &href, loader);
                        }
                    }
                    Hover::Nothing => {
                        self.browser.input = None;
                        let node = self.node_at(x, y);
                        if self.browser.editing.is_some() {
                            self.browser.handle(Key::Tab, loader);
                        }
                        if let Some(node) = node {
                            self.browser.click_node(node, loader);
                        }
                    }
                }
            }
            Event::Key(key) => {
                if self.browser.input.is_some() || self.browser.editing.is_some() {
                    self.browser.handle(key, loader);
                } else {
                    let page = self.view_height() - 40;
                    match key {
                        Key::Char('q') | Key::Interrupt => return false,
                        Key::Down | Key::Char('j') => self.scroll_by(40),
                        Key::Up | Key::Char('k') => self.scroll_by(-40),
                        Key::PageDown | Key::Char(' ') => self.scroll_by(page),
                        Key::PageUp | Key::Char('u') => self.scroll_by(-page),
                        Key::Home => self.scroll = 0,
                        Key::End => self.scroll = self.max_scroll(),
                        Key::Char('g') | Key::Char('/') => self.browser.input = Some(String::new()),
                        Key::Backspace | Key::Char('b') => self.browser.back(loader),
                        Key::Char('r') => self.browser.reload(loader),
                        Key::Char('h') => {
                            self.browser
                                .open(classify_input(crate::browser::HOME), loader, true)
                        }
                        _ => {}
                    }
                }
            }
        }
        self.relayout();
        // The page hears where its window is, and may answer with changes.
        let view = View {
            width: self.width,
            height: self.view_height(),
            scroll: self.scroll,
        };
        self.browser.set_view(view, loader);
        self.relayout();
        true
    }

    /// Selects page text between two window points and returns it.
    pub fn select(&mut self, from: (i32, i32), to: (i32, i32)) -> String {
        let doc = |(x, y): (i32, i32)| (x, y - CHROME_HEIGHT + self.scroll);
        self.selection = Some((doc(from), doc(to)));
        let mut text = String::new();
        let mut last = None;
        for ((run, width), x, y, _) in self.selected() {
            match last {
                Some((line, _)) if line != y => text.push('\n'),
                Some((_, end)) if x > end + 2 && !text.ends_with(' ') => text.push(' '),
                _ => {}
            }
            last = Some((y, x + width));
            text.push_str(&run);
        }
        text
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// The selected part of each line of text: (text, width), x, y, height.
    fn selected(&self) -> Vec<((String, i32), i32, i32, i32)> {
        let mut out = Vec::new();
        let Some((mut start, mut end)) = self.selection else {
            return out;
        };
        if (end.1, end.0) < (start.1, start.0) {
            core::mem::swap(&mut start, &mut end);
        }
        for item in &self.items {
            let DisplayItem::Text {
                x,
                y,
                text,
                scale,
                bold,
                px,
                font,
                spacing,
                ..
            } = item
            else {
                continue;
            };
            let (y, height) = (*y, item_span(item).1);
            if y + height <= start.1 || y > end.1 {
                continue;
            }
            let (mut at, mut left, mut run) = (*x, None, (String::new(), 0));
            let set = iron_font::Run {
                font: font.as_deref(),
                px: *px,
                bold: *bold,
                spacing: *spacing,
            };
            // Where each character ends.
            let mut ends = Vec::new();
            if *px > 0 {
                let end = set.set(text, |_, pen| ends.push(pen as i32));
                ends.push(end as i32);
                ends.remove(0);
            }
            for (i, c) in text.chars().enumerate() {
                let width = match ends.get(i) {
                    Some(end) => x + end - at,
                    None => 8 * scale,
                };
                let middle = at + width / 2;
                // Only the first and last selected lines are cut.
                if (y > start.1 || middle >= start.0) && (y + height <= end.1 || middle <= end.0) {
                    left.get_or_insert(at);
                    run.0.push(c);
                    run.1 += width;
                }
                at += width;
            }
            if let Some(left) = left {
                out.push((run, left, y, height));
            }
        }
        // Reading order; the list is in paint order.
        out.sort_by_key(|&(_, x, y, _)| (y, x));
        out
    }

    /// Text of the status bar.
    pub fn status(&self) -> String {
        if let Some(e) = &self.browser.editing {
            return format!("Escribe: {}_   (Intro envía · Esc cancela)", e.value);
        }
        if self.browser.input.is_some() {
            return String::from(
                "Escribe una dirección o búsqueda (!d DuckDuckGo, !g Google, !w Wikipedia) e Intro",
            );
        }
        if let Some(link) = self.link_at(self.mouse.0, self.mouse.1) {
            return link.href.clone();
        }
        if self.browser.message.is_empty() {
            String::from("Clic: abrir · rueda: desplazar · barra: dirección · < atrás · q: salir")
        } else {
            self.browser.message.clone()
        }
    }

    /// Paints the whole window.
    pub fn frame(&mut self) -> Canvas {
        self.relayout();
        let mut canvas = Canvas::new(self.width, self.height, self.background)
            .unwrap_or_else(|_| Canvas::new(1, 1, WHITE).unwrap());
        self.frame_into(&mut canvas);
        canvas
    }

    /// Paints into a canvas of the window's size that the caller keeps, and
    /// with it the glyph cache.
    pub fn frame_into(&mut self, canvas: &mut Canvas) {
        self.relayout();
        let (w, h) = (self.width, self.height);
        canvas.fill_rect(Rect { x: 0, y: 0, w, h }, self.background);
        // Page, translated by the scroll and clipped to the viewport.
        let top = CHROME_HEIGHT - self.scroll;
        let bottom = h - STATUS_HEIGHT;
        for item in &self.items {
            let (iy, ih) = item_span(item);
            // Clip markers are painted even when their rectangle is out of
            // view: the items below them still need the clip.
            let marker = matches!(
                item,
                DisplayItem::Clip { .. } | DisplayItem::Mask { .. } | DisplayItem::ClipEnd
            );
            if !marker && (iy + ih + top < CHROME_HEIGHT || iy + top > bottom) {
                continue;
            }
            let mut item = item.clone();
            item.translate(0, top);
            canvas.paint(core::slice::from_ref(&item));
        }
        // shortcut: the selection is underlined; shade it once the canvas blends.
        for ((_, width), x, y, height) in self.selected() {
            let bar = Rect {
                x,
                y: y + top + height - 2,
                w: width,
                h: 2,
            };
            if bar.y >= CHROME_HEIGHT && bar.y < bottom {
                canvas.fill_rect(bar, GREY);
            }
        }
        // Hovered link: underline bar in black/white inverse.
        if let Some(link) = self.link_at(self.mouse.0, self.mouse.1) {
            let r = link.rect;
            canvas.fill_rect(
                Rect {
                    x: r.x,
                    y: r.y + top + r.h - 2,
                    w: r.w,
                    h: 2,
                },
                BLACK,
            );
        }
        // Chrome.
        let address = match &self.browser.input {
            Some(typed) => format!("{typed}_"),
            None => self.browser.url.clone(),
        };
        let mut chrome = crate::chrome_items(w, &address);
        for item in chrome.iter_mut() {
            if let DisplayItem::Logo { x, .. } = item {
                *x = LOGO_X;
            }
        }
        // chrome_items places the field after the default logo position:
        // repaint it after the back button.
        canvas.paint(&chrome[..1]);
        canvas.fill_rect(
            Rect {
                x: 6,
                y: 8,
                w: BACK_W - 4,
                h: CHROME_HEIGHT - 16,
            },
            WHITE,
        );
        canvas.fill_rect(
            Rect {
                x: 7,
                y: 9,
                w: BACK_W - 6,
                h: CHROME_HEIGHT - 18,
            },
            if self.hover() == Hover::Back {
                GREY
            } else {
                DARK
            },
        );
        let arrow = iron_font::text_width("<", 18, true);
        canvas.draw_sans(
            6 + (BACK_W - 4 - arrow) / 2,
            8 + (CHROME_HEIGHT - 16 - line_height(18)) / 2,
            "<",
            WHITE,
            18,
            true,
        );
        canvas.draw_logo(
            LOGO_X,
            (CHROME_HEIGHT - iron_paint::logo::HEIGHT as i32) / 2,
            WHITE,
        );
        let field = self.address_rect();
        if field.w > 24 {
            canvas.fill_rect(field, WHITE);
            let inner = Rect {
                x: field.x + 1,
                y: field.y + 1,
                w: field.w - 2,
                h: field.h - 2,
            };
            canvas.fill_rect(
                inner,
                if self.browser.input.is_some() {
                    BLACK
                } else {
                    DARK
                },
            );
            // Keep the end of a long address visible (where the caret is).
            let mut shown = address.as_str();
            while iron_font::text_width(shown, ADDRESS_PX, false) > field.w - 20 {
                let mut chars = shown.chars();
                if chars.next().is_none() {
                    break;
                }
                shown = chars.as_str();
            }
            canvas.draw_sans(
                field.x + 10,
                field.y + (field.h - line_height(ADDRESS_PX)) / 2,
                shown,
                WHITE,
                ADDRESS_PX,
                false,
            );
        }
        canvas.fill_rect(
            Rect {
                x: 0,
                y: CHROME_HEIGHT - 1,
                w,
                h: 1,
            },
            WHITE,
        );
        // Status bar and scroll position.
        let sy = h - STATUS_HEIGHT;
        canvas.fill_rect(
            Rect {
                x: 0,
                y: sy,
                w,
                h: STATUS_HEIGHT,
            },
            BLACK,
        );
        canvas.fill_rect(
            Rect {
                x: 0,
                y: sy,
                w,
                h: 1,
            },
            WHITE,
        );
        let status = self.status();
        let mut shown = String::new();
        for c in status.chars() {
            shown.push(c);
            if iron_font::text_width(&shown, STATUS_PX, false) > w - 16 {
                shown.pop();
                break;
            }
        }
        canvas.draw_sans(
            8,
            sy + (STATUS_HEIGHT - line_height(STATUS_PX)) / 2,
            &shown,
            WHITE,
            STATUS_PX,
            false,
        );
        if self.max_scroll() > 0 {
            let view = self.view_height();
            let thumb = (view * view / self.doc_height().max(1)).max(16);
            let y = CHROME_HEIGHT + (view - thumb) * self.scroll / self.max_scroll();
            canvas.fill_rect(
                Rect {
                    x: w - 5,
                    y,
                    w: 4,
                    h: thumb,
                },
                GREY,
            );
        }
        if self.draw_pointer {
            draw_pointer(
                canvas,
                self.mouse.0,
                self.mouse.1,
                self.hover() == Hover::Link,
            );
        }
    }
}

fn line_height(px: i32) -> i32 {
    let m = iron_font::line_metrics(px);
    m.ascent + m.descent
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

fn item_span(item: &DisplayItem) -> (i32, i32) {
    match item {
        DisplayItem::Rect { rect, .. }
        | DisplayItem::RoundRect { rect, .. }
        | DisplayItem::Shadow { rect, .. }
        | DisplayItem::Layer { rect, .. } => (rect.y, rect.h),
        DisplayItem::Text { y, scale, px, .. } => (
            *y,
            if *px > 0 {
                line_height(*px)
            } else {
                iron_layout::LINE * scale
            },
        ),
        DisplayItem::Logo { y, .. } => (*y, iron_paint::logo::HEIGHT as i32),
        DisplayItem::Image { rect, .. } => (rect.y, rect.h),
        DisplayItem::Clip { rect, .. } | DisplayItem::Mask { rect, .. } => (rect.y, rect.h),
        DisplayItem::ClipEnd => (0, 0),
    }
}

/// A monochrome arrow (or hand-like arrow over links) with a black outline.
pub fn draw_pointer(canvas: &mut Canvas, x: i32, y: i32, link: bool) {
    const ARROW: [&str; 16] = [
        "X...........",
        "XX..........",
        "XWX.........",
        "XWWX........",
        "XWWWX.......",
        "XWWWWX......",
        "XWWWWWX.....",
        "XWWWWWWX....",
        "XWWWWWWWX...",
        "XWWWWWWWWX..",
        "XWWWWWXXXXX.",
        "XWWXWWX.....",
        "XWX.XWWX....",
        "XX..XWWX....",
        "X....XWWX...",
        ".....XXX....",
    ];
    for (dy, row) in ARROW.iter().enumerate() {
        for (dx, c) in row.bytes().enumerate() {
            let color = match (c, link) {
                (b'X', false) => BLACK,
                (b'W', false) => WHITE,
                (b'X', true) => WHITE,
                (b'W', true) => BLACK,
                _ => continue,
            };
            canvas.fill_rect(
                Rect {
                    x: x + dx as i32,
                    y: y + dy as i32,
                    w: 1,
                    h: 1,
                },
                color,
            );
        }
    }
}

/// Copies a canvas to a 32-bit XRGB buffer (`stride` pixels per row).
pub fn to_xrgb(canvas: &Canvas, out: &mut [u32], stride: usize) {
    for y in 0..canvas.height {
        let row = &canvas.pixels[y * canvas.width * 3..(y + 1) * canvas.width * 3];
        let Some(dst) = out.get_mut(y * stride..y * stride + canvas.width) else {
            break;
        };
        for (d, px) in dst.iter_mut().zip(row.as_chunks::<3>().0) {
            *d = (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::Fetched;

    struct Pages;

    impl Loader for Pages {
        fn load(&mut self, path: &str) -> Result<Vec<u8>, String> {
            match path {
                "/a.html" => Ok(b"<h1>A</h1><p><a href=\"b.html\">ir a B</a></p>".to_vec()),
                "/b.html" => Ok(b"<h1>Pagina B</h1>".to_vec()),
                _ => Err(String::from("no existe")),
            }
        }
        fn fetch(&mut self, _: &str, _: Option<&crate::browser::Post>) -> Result<Fetched, String> {
            Err(String::from("sin red"))
        }
    }

    #[test]
    fn click_follows_link_and_back_returns() {
        let mut gui = Gui::new(640, 400, "/a.html", &mut Pages);
        assert!(gui.browser.url.ends_with("/a.html"));
        let link = gui.links.first().map(|l| l.rect).expect("one link");
        let (x, y) = (link.x + 2, link.y + CHROME_HEIGHT + 2);
        gui.handle(Event::Move(x, y), &mut Pages);
        assert_eq!(gui.hover(), Hover::Link);
        assert_eq!(gui.status(), "b.html");
        let frame = gui.frame();
        assert_eq!((frame.width, frame.height), (640, 400));
        assert_eq!(frame.pixel(0, 0), [0, 0, 0]);
        gui.handle(Event::Click(x, y), &mut Pages);
        assert!(gui.browser.url.ends_with("/b.html"), "{}", gui.browser.url);
        gui.handle(Event::Click(10, 20), &mut Pages);
        assert!(gui.browser.url.ends_with("/a.html"));
        // Address field: click, type, Enter.
        gui.handle(Event::Click(300, 20), &mut Pages);
        assert!(gui.browser.input.is_some());
        for c in "/b.html".chars() {
            gui.handle(Event::Key(Key::Char(c)), &mut Pages);
        }
        gui.handle(Event::Key(Key::Enter), &mut Pages);
        assert!(gui.browser.url.ends_with("/b.html"));
        assert!(!gui.handle(Event::Key(Key::Char('q')), &mut Pages));
    }

    #[test]
    fn wheel_scrolls_long_pages_within_bounds() {
        struct Long;
        impl Loader for Long {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                let mut s = String::new();
                for i in 0..200 {
                    s.push_str(&format!("<p>linea {i}</p>"));
                }
                Ok(s.into_bytes())
            }
        }
        let mut gui = Gui::new(400, 300, "/largo.html", &mut Long);
        gui.handle(Event::Wheel(3), &mut Long);
        assert_eq!(gui.scroll, 3 * WHEEL_STEP);
        gui.handle(Event::Key(Key::End), &mut Long);
        assert_eq!(gui.scroll, gui.max_scroll());
        gui.handle(Event::Wheel(-1000), &mut Long);
        assert_eq!(gui.scroll, 0);
        gui.draw_pointer = true;
        gui.handle(Event::Move(50, 100), &mut Long);
        let frame = gui.frame();
        assert_eq!(frame.pixel(50, 100), [0, 0, 0]);
    }

    #[test]
    fn a_fixed_element_is_clicked_where_it_is_after_scrolling() {
        struct Fixed;
        impl Loader for Fixed {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Ok(
                    b"<div style='position:fixed;top:0;left:0;width:300px;height:100px' \
                    onclick=\"location.href='/next'\">go</div>\
                    <div style='height:3000px'>tall</div>"
                        .to_vec(),
                )
            }
        }
        let mut gui = Gui::new(800, 600, "https://example.test/", &mut Fixed);
        gui.handle(Event::Key(Key::End), &mut Fixed);
        assert!(gui.scroll > 0);
        gui.handle(Event::Click(20, CHROME_HEIGHT + 20), &mut Fixed);
        assert_eq!(gui.browser.url, "https://example.test/next");
    }
}
