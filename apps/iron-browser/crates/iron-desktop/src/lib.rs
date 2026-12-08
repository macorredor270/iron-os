//! IRON OS desktop (H16 preview): a monochrome screen with the IRON logo, a
//! top bar (launchers, open windows, clock, exit), movable windows with a
//! title bar and close box, the IRON Browser as a window and a text
//! terminal window, all drawn in software with the IRON bitmap font.
//!
//! The crate is platform independent (`#![no_std]` + `alloc`): a host turns
//! keyboard and mouse into [`Input`]s, runs the [`Action`]s the desktop asks
//! for (start a shell for a terminal window, send it a line, exit) and
//! copies the rows reported by [`Desktop::frame`] to the screen.

#![no_std]

extern crate alloc;

pub mod terminal;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::{HOME, Key, Loader};
use iron_browser_core::gui::{self, Event, Gui, Hover};
use iron_layout::{Color, Rect};
use iron_paint::{Canvas, logo};

pub use terminal::Terminal;

/// Height of the top bar.
pub const BAR_H: i32 = 32;
/// Height of a window title bar.
pub const TITLE_H: i32 = 24;
/// Terminal character cell (IRON font at scale 2).
pub const CELL_W: i32 = 12;
pub const CELL_H: i32 = 20;
const TERM_PAD: i32 = 4;
const TEXT_SCALE: i32 = 2;

const BLACK: Color = Color::rgb(0, 0, 0);
const WHITE: Color = Color::rgb(255, 255, 255);
const BACKGROUND: Color = Color::rgb(28, 28, 28);
const WATERMARK: Color = Color::rgb(46, 46, 46);
const GREY: Color = Color::rgb(150, 150, 150);
const DIM: Color = Color::rgb(90, 90, 90);
const TERM_TEXT: Color = Color::rgb(220, 220, 220);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Key(Key),
    /// Pointer at (x, y) on the screen.
    Move(i32, i32),
    /// Primary button pressed / released at (x, y).
    Press(i32, i32),
    Release(i32, i32),
    /// Wheel notches, positive = down.
    Wheel(i32),
}

/// Requests to the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Start a shell for terminal window `id`.
    SpawnShell(u32),
    /// Send bytes to the program of terminal window `id`.
    Write(u32, Vec<u8>),
    /// Ctrl-C in terminal window `id`.
    Interrupt(u32),
    /// Terminal window `id` was closed: end its program.
    Hangup(u32),
    /// Leave the desktop (back to the text console).
    Exit,
}

enum Content {
    /// Boxed: the browser state is about 1 KiB, a terminal much less.
    Browser(Box<Gui>),
    Terminal(Terminal),
}

struct Window {
    id: u32,
    title: String,
    /// Outer rectangle (border, title bar and content).
    rect: Rect,
    content: Content,
    canvas: Option<Canvas>,
    dirty: bool,
    /// Browser state last drawn (hover and status line).
    shown: Option<(Hover, String)>,
}

impl Window {
    fn content_rect(&self) -> Rect {
        Rect {
            x: self.rect.x + 1,
            y: self.rect.y + 1 + TITLE_H,
            w: self.rect.w - 2,
            h: self.rect.h - 2 - TITLE_H,
        }
    }

    fn close_rect(&self) -> Rect {
        Rect {
            x: self.rect.x + self.rect.w - 1 - TITLE_H,
            y: self.rect.y + 1,
            w: TITLE_H,
            h: TITLE_H,
        }
    }

    fn title_rect(&self) -> Rect {
        Rect {
            x: self.rect.x,
            y: self.rect.y,
            w: self.rect.w,
            h: TITLE_H + 1,
        }
    }

    fn render(&mut self) {
        let r = self.content_rect();
        match &mut self.content {
            Content::Browser(gui) => {
                self.title = if gui.browser.page.title.is_empty() {
                    gui.browser.url.clone()
                } else {
                    gui.browser.page.title.clone()
                };
                self.canvas = Some(gui.frame());
            }
            Content::Terminal(t) => {
                let mut c = Canvas::new(r.w.max(1), r.h.max(1), BLACK).ok();
                if let Some(c) = &mut c {
                    let (rows, cursor) = t.view();
                    for (i, row) in rows.iter().enumerate() {
                        let y = TERM_PAD + i as i32 * CELL_H;
                        c.draw_text(TERM_PAD, y, row, TERM_TEXT, TEXT_SCALE, false);
                    }
                    if let Some((col, row)) = cursor {
                        c.fill_rect(
                            Rect {
                                x: TERM_PAD + col as i32 * CELL_W,
                                y: TERM_PAD + row as i32 * CELL_H + CELL_H - 4,
                                w: CELL_W - 2,
                                h: 3,
                            },
                            WHITE,
                        );
                    }
                }
                self.canvas = c;
            }
        }
        self.dirty = false;
    }
}

/// Folder of pictures opened by the "Imágenes" launcher: the browser shows
/// it as an index with thumbnails and opens each image.
pub const IMAGES: &str = "/usr/share/imagenes/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarItem {
    Browser,
    Images,
    Terminal,
    Window(u32),
    Exit,
}

struct Drag {
    id: u32,
    dx: i32,
    dy: i32,
}

pub struct Desktop {
    width: i32,
    height: i32,
    /// Bottom to top; the last one has the focus.
    windows: Vec<Window>,
    next_id: u32,
    pointer: (i32, i32),
    drag: Option<Drag>,
    clock: String,
    base: Canvas,
    frame: Canvas,
    base_dirty: bool,
    /// Pointer position in `frame`, if drawn.
    drawn: Option<(i32, i32)>,
    actions: Vec<Action>,
    opened: u32,
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// Copies `src` to `dst` at (`x`, `y`), clipped.
fn blit(dst: &mut Canvas, src: &Canvas, x: i32, y: i32) {
    let (dw, dh) = (dst.width as i32, dst.height as i32);
    let x0 = x.max(0);
    let x1 = (x + src.width as i32).min(dw);
    if x0 >= x1 {
        return;
    }
    for sy in 0..src.height as i32 {
        let ty = y + sy;
        if ty < 0 || ty >= dh {
            continue;
        }
        let s = ((sy * src.width as i32 + (x0 - x)) * 3) as usize;
        let d = ((ty * dw + x0) * 3) as usize;
        let n = ((x1 - x0) * 3) as usize;
        dst.pixels[d..d + n].copy_from_slice(&src.pixels[s..s + n]);
    }
}

fn outline(c: &mut Canvas, r: Rect, color: Color) {
    let edges = [
        Rect { h: 1, ..r },
        Rect {
            y: r.y + r.h - 1,
            h: 1,
            ..r
        },
        Rect { w: 1, ..r },
        Rect {
            x: r.x + r.w - 1,
            w: 1,
            ..r
        },
    ];
    for e in edges {
        c.fill_rect(e, color);
    }
}

fn text_width(text: &str) -> i32 {
    text.chars().count() as i32 * CELL_W
}

/// `text` cut to `max` characters with an ellipsis.
fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return String::from(text);
    }
    let mut s: String = text.chars().take(max.saturating_sub(1)).collect();
    s.push('…');
    s
}

impl Desktop {
    pub fn new(width: i32, height: i32) -> Self {
        let blank = || Canvas::new(width.max(1), height.max(1), BACKGROUND).expect("screen size");
        Self {
            width,
            height,
            windows: Vec::new(),
            next_id: 1,
            pointer: (width / 2, height / 2),
            drag: None,
            clock: String::new(),
            base: blank(),
            frame: blank(),
            base_dirty: true,
            drawn: None,
            actions: Vec::new(),
            opened: 0,
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    /// Number of open windows.
    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// Titles of the open windows, bottom to top.
    pub fn titles(&self) -> Vec<String> {
        self.windows.iter().map(|w| w.title.clone()).collect()
    }

    /// Shows `text` (e.g. "12:34") at the right of the bar.
    pub fn set_clock(&mut self, text: &str) {
        if self.clock != text {
            self.clock = String::from(text);
            self.base_dirty = true;
        }
    }

    /// Requests made since the last call.
    pub fn take_actions(&mut self) -> Vec<Action> {
        core::mem::take(&mut self.actions)
    }

    fn cascade(&mut self, w: i32, h: i32) -> Rect {
        let k = (self.opened % 6) as i32;
        self.opened += 1;
        let w = w.min(self.width - 8);
        let h = h.min(self.height - BAR_H - 8);
        Rect {
            x: (24 + 32 * k).min(self.width - w).max(0),
            y: (BAR_H + 16 + 28 * k).min(self.height - h).max(BAR_H),
            w,
            h,
        }
    }

    fn add(&mut self, title: &str, rect: Rect, content: Content) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.windows.push(Window {
            id,
            title: String::from(title),
            rect,
            content,
            canvas: None,
            dirty: true,
            shown: None,
        });
        self.base_dirty = true;
        id
    }

    /// Opens a browser window on `address`.
    pub fn open_browser(&mut self, address: &str, loader: &mut dyn Loader) -> u32 {
        let rect = self.cascade(900, 620);
        let w = Window {
            id: 0,
            title: String::new(),
            rect,
            content: Content::Terminal(Terminal::new(1, 1)),
            canvas: None,
            dirty: false,
            shown: None,
        };
        let c = w.content_rect();
        let gui = Gui::new(c.w, c.h, address, loader);
        self.add("Navegador", rect, Content::Browser(Box::new(gui)))
    }

    /// Opens a terminal window and asks the host for its shell.
    pub fn open_terminal(&mut self) -> u32 {
        let (cols, rows) = (72, 24);
        let rect = self.cascade(
            cols * CELL_W + 2 * TERM_PAD + 2,
            rows * CELL_H + 2 * TERM_PAD + TITLE_H + 2,
        );
        let inner_w = rect.w - 2 - 2 * TERM_PAD;
        let inner_h = rect.h - 2 - TITLE_H - 2 * TERM_PAD;
        let term = Terminal::new((inner_w / CELL_W) as usize, (inner_h / CELL_H) as usize);
        let id = self.add("Terminal", rect, Content::Terminal(term));
        self.actions.push(Action::SpawnShell(id));
        id
    }

    fn window_mut(&mut self, id: u32) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    /// Output of the program of terminal window `id`.
    pub fn terminal_output(&mut self, id: u32, bytes: &[u8]) {
        if let Some(w) = self.window_mut(id)
            && let Content::Terminal(t) = &mut w.content
        {
            t.feed(bytes);
            w.dirty = true;
            self.base_dirty = true;
        }
    }

    /// The program of terminal window `id` ended (or could not start).
    pub fn terminal_exited(&mut self, id: u32, message: &str) {
        if let Some(w) = self.window_mut(id)
            && let Content::Terminal(t) = &mut w.content
        {
            t.feed(format!("\r\n[{message}]\r\n").as_bytes());
            t.exited = true;
            w.dirty = true;
            self.base_dirty = true;
        }
    }

    fn close(&mut self, index: usize) {
        let w = self.windows.remove(index);
        if let Content::Terminal(t) = &w.content
            && !t.exited
        {
            self.actions.push(Action::Hangup(w.id));
        }
        self.drag = None;
        self.base_dirty = true;
    }

    fn focus(&mut self, index: usize) {
        if index + 1 != self.windows.len() {
            let w = self.windows.remove(index);
            self.windows.push(w);
            self.base_dirty = true;
        }
    }

    fn window_at(&self, x: i32, y: i32) -> Option<usize> {
        self.windows.iter().rposition(|w| contains(w.rect, x, y))
    }

    fn bar_items(&self) -> Vec<(Rect, BarItem, String)> {
        let mut items = Vec::new();
        let mut x = 12 + logo::WIDTH as i32 + 16;
        let mut push = |x: &mut i32, item, label: String| {
            let w = text_width(&label) + 16;
            items.push((
                Rect {
                    x: *x,
                    y: 4,
                    w,
                    h: BAR_H - 8,
                },
                item,
                label,
            ));
            *x += w + 6;
        };
        push(&mut x, BarItem::Browser, String::from("Navegador"));
        push(&mut x, BarItem::Terminal, String::from("Terminal"));
        push(&mut x, BarItem::Images, String::from("Imágenes"));
        x += 10;
        let exit_w = text_width("Salir") + 16;
        let right = self.width - exit_w - 12 - text_width(&self.clock) - 16;
        for w in &self.windows {
            let label = shorten(&w.title, 14);
            if x + text_width(&label) + 16 > right {
                break;
            }
            push(&mut x, BarItem::Window(w.id), label);
        }
        items.push((
            Rect {
                x: self.width - exit_w - 8,
                y: 4,
                w: exit_w,
                h: BAR_H - 8,
            },
            BarItem::Exit,
            String::from("Salir"),
        ));
        items
    }

    fn bar_click(&mut self, x: i32, y: i32, loader: &mut dyn Loader) {
        let Some(item) = self
            .bar_items()
            .into_iter()
            .find(|(r, _, _)| contains(*r, x, y))
            .map(|(_, item, _)| item)
        else {
            return;
        };
        match item {
            BarItem::Browser => {
                self.open_browser(HOME, loader);
            }
            BarItem::Images => {
                self.open_browser(IMAGES, loader);
            }
            BarItem::Terminal => {
                self.open_terminal();
            }
            BarItem::Window(id) => {
                if let Some(i) = self.windows.iter().position(|w| w.id == id) {
                    self.focus(i);
                }
            }
            BarItem::Exit => self.actions.push(Action::Exit),
        }
    }

    /// Sends a browser event to window `index`; closes it when the browser
    /// quits. Marks it dirty when what it shows changed.
    fn browser_event(&mut self, index: usize, ev: Event, loader: &mut dyn Loader) {
        let w = &mut self.windows[index];
        let Content::Browser(gui) = &mut w.content else {
            return;
        };
        let generation = gui.browser.generation;
        if !gui.handle(ev, loader) {
            self.close(index);
            return;
        }
        let state = (gui.hover(), gui.status());
        let changed = gui.browser.generation != generation
            || !matches!(ev, Event::Move(..))
            || w.shown.as_ref() != Some(&state);
        if changed {
            w.shown = Some(state);
            w.dirty = true;
            self.base_dirty = true;
        }
    }

    pub fn handle(&mut self, input: Input, loader: &mut dyn Loader) {
        match input {
            Input::Move(x, y) => {
                let (x, y) = (x.clamp(0, self.width - 1), y.clamp(0, self.height - 1));
                self.pointer = (x, y);
                if let Some(d) = &self.drag {
                    let (id, dx, dy) = (d.id, d.dx, d.dy);
                    let (sw, sh) = (self.width, self.height);
                    if let Some(w) = self.window_mut(id) {
                        w.rect.x = (x - dx).clamp(-w.rect.w + 60, sw - 60);
                        w.rect.y = (y - dy).clamp(BAR_H, sh - TITLE_H);
                    }
                    self.base_dirty = true;
                    return;
                }
                if let Some(i) = self.window_at(x, y) {
                    let c = self.windows[i].content_rect();
                    if contains(c, x, y) {
                        self.browser_event(i, Event::Move(x - c.x, y - c.y), loader);
                    }
                }
            }
            Input::Press(x, y) => {
                self.pointer = (x, y);
                if y < BAR_H {
                    return self.bar_click(x, y, loader);
                }
                let Some(i) = self.window_at(x, y) else {
                    return;
                };
                self.focus(i);
                let i = self.windows.len() - 1;
                let w = &self.windows[i];
                if contains(w.close_rect(), x, y) {
                    return self.close(i);
                }
                if contains(w.title_rect(), x, y) {
                    self.drag = Some(Drag {
                        id: w.id,
                        dx: x - w.rect.x,
                        dy: y - w.rect.y,
                    });
                    return;
                }
                let c = w.content_rect();
                if contains(c, x, y) {
                    self.browser_event(i, Event::Click(x - c.x, y - c.y), loader);
                }
            }
            Input::Release(..) => self.drag = None,
            Input::Wheel(n) => {
                let (x, y) = self.pointer;
                let Some(i) = self.window_at(x, y) else {
                    return;
                };
                if let Content::Terminal(t) = &mut self.windows[i].content {
                    t.scroll_by(-(n as isize) * 3);
                    self.windows[i].dirty = true;
                    self.base_dirty = true;
                } else {
                    self.browser_event(i, Event::Wheel(n), loader);
                }
            }
            Input::Key(key) => self.key(key, loader),
        }
    }

    fn key(&mut self, key: Key, loader: &mut dyn Loader) {
        let Some(i) = self.windows.len().checked_sub(1) else {
            // No window: shortcuts for the launchers.
            match key {
                Key::Char('i' | 'I') => {
                    self.open_browser(IMAGES, loader);
                }
                Key::Char('n' | 'N') => {
                    self.open_browser(HOME, loader);
                }
                Key::Char('t' | 'T') | Key::Enter => {
                    self.open_terminal();
                }
                _ => {}
            }
            return;
        };
        let id = self.windows[i].id;
        let w = &mut self.windows[i];
        match &mut w.content {
            Content::Browser(_) => self.browser_event(i, Event::Key(key), loader),
            Content::Terminal(t) => {
                match key {
                    Key::Char(c) if !t.exited => t.type_char(c),
                    Key::Tab if !t.exited => t.type_char(' '),
                    Key::Backspace => t.backspace(),
                    Key::Enter if !t.exited => {
                        let line = t.enter();
                        self.actions.push(Action::Write(id, line));
                    }
                    Key::Interrupt if !t.exited => {
                        t.input.clear();
                        t.feed(b"^C");
                        self.actions.push(Action::Interrupt(id));
                    }
                    Key::PageUp => t.scroll_by(t.rows as isize - 1),
                    Key::PageDown => t.scroll_by(1 - t.rows as isize),
                    _ => return,
                }
                w.dirty = true;
                self.base_dirty = true;
            }
        }
    }

    fn compose(&mut self) {
        let (sw, sh) = (self.width, self.height);
        let items = self.bar_items();
        let focused = self.windows.last().map(|w| w.id);
        let clock = self.clock.clone();
        let c = &mut self.base;
        c.fill_rect(
            Rect {
                x: 0,
                y: 0,
                w: sw,
                h: sh,
            },
            BACKGROUND,
        );
        // Large IRON logo in the middle of the screen.
        let scale = 4;
        let (lw, lh) = (logo::WIDTH as i32 * scale, logo::HEIGHT as i32 * scale);
        let (lx, ly) = ((sw - lw) / 2, (sh - lh) / 2 + BAR_H / 2);
        for y in 0..logo::HEIGHT {
            for x in 0..logo::WIDTH {
                if logo::pixel(x, y) {
                    c.fill_rect(
                        Rect {
                            x: lx + x as i32 * scale,
                            y: ly + y as i32 * scale,
                            w: scale,
                            h: scale,
                        },
                        WATERMARK,
                    );
                }
            }
        }
        if self.windows.is_empty() {
            let hint = "Navegador (n) · Imágenes (i) · Terminal (t) · Salir vuelve a la consola";
            c.draw_text(
                (sw - text_width(hint)) / 2,
                ly + lh + 24,
                hint,
                GREY,
                TEXT_SCALE,
                false,
            );
        }
        let top = self.windows.len().saturating_sub(1);
        for (i, w) in self.windows.iter_mut().enumerate() {
            if w.dirty || w.canvas.is_none() {
                w.render();
            }
            let focused = i == top;
            let r = w.rect;
            let frame_color = if focused { WHITE } else { DIM };
            outline(c, r, frame_color);
            let title_bg = if focused { WHITE } else { DIM };
            let title_fg = if focused { BLACK } else { WHITE };
            c.fill_rect(
                Rect {
                    x: r.x + 1,
                    y: r.y + 1,
                    w: r.w - 2,
                    h: TITLE_H,
                },
                title_bg,
            );
            let max = ((r.w - TITLE_H - 16) / CELL_W).max(1) as usize;
            c.draw_text(
                r.x + 8,
                r.y + 3,
                &shorten(&w.title, max),
                title_fg,
                TEXT_SCALE,
                focused,
            );
            let close = w.close_rect();
            c.draw_text(close.x + 6, close.y + 3, "x", title_fg, TEXT_SCALE, true);
            if let Some(canvas) = &w.canvas {
                let cr = w.content_rect();
                blit(c, canvas, cr.x, cr.y);
            }
        }
        // Top bar.
        c.fill_rect(
            Rect {
                x: 0,
                y: 0,
                w: sw,
                h: BAR_H,
            },
            BLACK,
        );
        c.draw_logo(12, (BAR_H - logo::HEIGHT as i32) / 2, WHITE);
        for (r, item, label) in items {
            let active = matches!(item, BarItem::Window(id) if Some(id) == focused);
            if active {
                c.fill_rect(r, WHITE);
            } else {
                outline(
                    c,
                    r,
                    if matches!(item, BarItem::Window(_)) {
                        DIM
                    } else {
                        GREY
                    },
                );
            }
            let fg = if active { BLACK } else { WHITE };
            c.draw_text(r.x + 8, r.y + 2, &label, fg, TEXT_SCALE, false);
        }
        let exit_x = sw - text_width("Salir") - 16 - 8;
        c.draw_text(
            exit_x - 16 - text_width(&clock),
            6,
            &clock,
            WHITE,
            TEXT_SCALE,
            false,
        );
    }

    /// True when the pointer is over a link in a browser window.
    fn pointer_on_link(&self) -> bool {
        let (x, y) = self.pointer;
        self.window_at(x, y).is_some_and(|i| {
            let w = &self.windows[i];
            matches!(&w.content, Content::Browser(g) if g.hover() == Hover::Link)
                && contains(w.content_rect(), x, y)
        })
    }

    /// The screen, and the rows that changed since the last call
    /// (`None`: nothing to copy).
    pub fn frame(&mut self) -> (&Canvas, Option<(usize, usize)>) {
        let stride = self.width as usize * 3;
        let height = self.height;
        let rows = move |y: i32| -> (usize, usize) {
            let y0 = y.clamp(0, height) as usize;
            let y1 = (y + 18).clamp(0, height) as usize;
            (y0, y1)
        };
        let damage = if self.base_dirty {
            self.compose();
            self.base_dirty = false;
            self.frame.pixels.copy_from_slice(&self.base.pixels);
            Some((0, self.height as usize))
        } else if self.drawn != Some(self.pointer) {
            let mut d = rows(self.pointer.1);
            if let Some((_, oy)) = self.drawn {
                let (a, b) = rows(oy);
                // Restore the rows under the old pointer.
                self.frame.pixels[a * stride..b * stride]
                    .copy_from_slice(&self.base.pixels[a * stride..b * stride]);
                d = (d.0.min(a), d.1.max(b));
            }
            Some(d)
        } else {
            None
        };
        if damage.is_some() {
            let (a, b) = rows(self.pointer.1);
            self.frame.pixels[a * stride..b * stride]
                .copy_from_slice(&self.base.pixels[a * stride..b * stride]);
            let link = self.pointer_on_link();
            gui::draw_pointer(&mut self.frame, self.pointer.0, self.pointer.1, link);
            self.drawn = Some(self.pointer);
        }
        (&self.frame, damage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iron_browser_core::browser::{Fetched, Post};

    struct Pages;

    impl Loader for Pages {
        fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
            Err(String::from("no existe"))
        }
        fn fetch(&mut self, _: &str, _: Option<&Post>) -> Result<Fetched, String> {
            Err(String::from("sin red"))
        }
    }

    fn click(d: &mut Desktop, x: i32, y: i32) {
        d.handle(Input::Move(x, y), &mut Pages);
        d.handle(Input::Press(x, y), &mut Pages);
        d.handle(Input::Release(x, y), &mut Pages);
    }

    fn item(d: &Desktop, which: BarItem) -> Rect {
        d.bar_items()
            .into_iter()
            .find(|(_, i, _)| *i == which)
            .unwrap()
            .0
    }

    #[test]
    fn launchers_open_windows_and_exit() {
        let mut d = Desktop::new(1024, 768);
        let (_, damage) = d.frame();
        assert_eq!(damage, Some((0, 768)));
        let b = item(&d, BarItem::Browser);
        click(&mut d, b.x + 4, b.y + 4);
        assert_eq!(d.window_count(), 1);
        let t = item(&d, BarItem::Terminal);
        click(&mut d, t.x + 4, t.y + 4);
        assert_eq!(d.window_count(), 2);
        assert_eq!(d.take_actions(), [Action::SpawnShell(2)]);
        d.frame();
        assert_eq!(d.titles(), ["Inicio", "Terminal"]);
        let e = item(&d, BarItem::Exit);
        click(&mut d, e.x + 2, e.y + 2);
        assert_eq!(d.take_actions(), [Action::Exit]);
    }

    #[test]
    fn images_launcher_opens_the_picture_folder() {
        struct Folder;
        impl Loader for Folder {
            fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
                Err(String::from("es una carpeta"))
            }
            fn list(&mut self, path: &str) -> Option<Vec<iron_browser_core::browser::DirEntry>> {
                (path.trim_end_matches('/') == IMAGES.trim_end_matches('/')).then(Vec::new)
            }
        }
        // Keyboard shortcut (no window open yet), then the bar button.
        let mut d = Desktop::new(1024, 768);
        d.handle(Input::Key(Key::Char('i')), &mut Folder);
        let r = item(&d, BarItem::Images);
        d.handle(Input::Move(r.x + 4, r.y + 4), &mut Folder);
        d.handle(Input::Press(r.x + 4, r.y + 4), &mut Folder);
        d.handle(Input::Release(r.x + 4, r.y + 4), &mut Folder);
        d.frame();
        let title = format!("Índice de {IMAGES}");
        assert_eq!(d.titles(), [title.clone(), title]);
    }

    #[test]
    fn terminal_lines_go_to_the_program() {
        let mut d = Desktop::new(1024, 768);
        let id = d.open_terminal();
        d.terminal_output(id, b"iron / $ ");
        for c in "ls -l".chars() {
            d.handle(Input::Key(Key::Char(c)), &mut Pages);
        }
        d.handle(Input::Key(Key::Backspace), &mut Pages);
        d.handle(Input::Key(Key::Enter), &mut Pages);
        d.handle(Input::Key(Key::Interrupt), &mut Pages);
        assert_eq!(
            d.take_actions(),
            [
                Action::SpawnShell(id),
                Action::Write(id, b"ls -\n".to_vec()),
                Action::Interrupt(id)
            ]
        );
        d.terminal_exited(id, "terminado");
        // Closing a finished terminal does not hang anything up.
        let close = d.windows[0].close_rect();
        click(&mut d, close.x + 4, close.y + 4);
        assert_eq!(d.window_count(), 0);
        assert!(d.take_actions().is_empty());
    }

    #[test]
    fn windows_focus_drag_and_close() {
        let mut d = Desktop::new(1024, 768);
        let a = d.open_terminal();
        let b = d.open_terminal();
        d.take_actions();
        // Clicking the lower window brings it to the front.
        let ra = d.windows[0].rect;
        click(&mut d, ra.x + 2, ra.y + ra.h - 3);
        assert_eq!(d.windows.last().unwrap().id, a);
        // Dragging the title bar moves it.
        let (x, y) = (ra.x + 40, ra.y + 10);
        d.handle(Input::Move(x, y), &mut Pages);
        d.handle(Input::Press(x, y), &mut Pages);
        d.handle(Input::Move(x + 100, y + 50), &mut Pages);
        d.handle(Input::Release(x + 100, y + 50), &mut Pages);
        let moved = d.windows.last().unwrap().rect;
        assert_eq!((moved.x, moved.y), (ra.x + 100, ra.y + 50));
        // Close box: the running shell is hung up.
        let close = d.windows.last().unwrap().close_rect();
        click(&mut d, close.x + 4, close.y + 4);
        assert_eq!(d.take_actions(), [Action::Hangup(a)]);
        assert_eq!(d.windows[0].id, b);
    }

    #[test]
    fn pointer_moves_redraw_only_their_rows() {
        let mut d = Desktop::new(640, 480);
        d.frame();
        d.handle(Input::Move(100, 200), &mut Pages);
        let (_, damage) = d.frame();
        // Rows of the old pointer (240) and of the new one (200).
        assert_eq!(damage, Some((200, 258)));
        let (_, damage) = d.frame();
        assert_eq!(damage, None);
    }

    #[test]
    fn browser_window_follows_links_with_the_mouse() {
        let mut d = Desktop::new(1024, 768);
        d.open_browser(HOME, &mut Pages);
        d.frame();
        assert_eq!(d.titles(), ["Inicio"]);
        // Keys go to the browser: `g` + address opens the demo page.
        d.handle(Input::Key(Key::Char('g')), &mut Pages);
        for c in "iron://demo".chars() {
            d.handle(Input::Key(Key::Char(c)), &mut Pages);
        }
        d.handle(Input::Key(Key::Enter), &mut Pages);
        d.frame();
        assert_eq!(d.titles(), ["IRON Browser — B1"]);
        d.handle(Input::Key(Key::Char('q')), &mut Pages);
        assert_eq!(d.window_count(), 0);
    }
}
