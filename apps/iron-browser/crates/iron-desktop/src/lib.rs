//! IRON OS desktop (H16 preview): a monochrome screen with the IRON logo, a
//! top bar (launchers, open windows, clock, exit), movable windows with a
//! title bar and close box, the IRON Browser as a window and a text
//! terminal window, all drawn in software with the IRON bitmap font.
//!
//! The crate is platform independent (`#![no_std]` + `alloc`): a host turns
//! keyboard and mouse into [`Input`]s, runs the [`Action`]s the desktop asks
//! for (start a shell for a terminal window, send it a line, exit) and
//! copies the rectangles reported by [`Desktop::frame`] to the screen.

#![no_std]

extern crate alloc;

pub mod config;
mod damage;
pub mod terminal;
pub mod tiling;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::{HOME, Key, Loader};
use iron_browser_core::gui::{self, Event, Gui, Hover};
use iron_layout::Color;
use iron_paint::{Canvas, DisplayItem, logo};

pub use iron_layout::Rect;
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
/// Size of the pointer drawn by `gui::draw_pointer`.
const POINTER_W: i32 = 12;
const POINTER_H: i32 = 16;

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
    /// Browser content. Terminals are drawn straight into the screen.
    canvas: Option<Canvas>,
    /// Terminal rows and cursor as they are on screen.
    rows: Vec<String>,
    cursor: Option<(usize, usize)>,
    dirty: bool,
    /// Browser state last drawn (hover and status line).
    shown: Option<(Hover, String)>,
}

fn content_rect(window: Rect) -> Rect {
    Rect {
        x: window.x + 1,
        y: window.y + 1 + TITLE_H,
        w: window.w - 2,
        h: window.h - 2 - TITLE_H,
    }
}

impl Window {
    fn content_rect(&self) -> Rect {
        content_rect(self.rect)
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

    /// Brings the content up to date and adds what changed to `damage`.
    fn update(&mut self, screen: Rect, damage: &mut Vec<Rect>) {
        self.dirty = false;
        let r = self.content_rect();
        let title_bar = self.title_rect();
        match &mut self.content {
            Content::Browser(gui) => {
                let title = if gui.browser.page.title.is_empty() {
                    &gui.browser.url
                } else {
                    &gui.browser.page.title
                };
                if self.title != *title {
                    self.title = title.clone();
                    let bar = Rect { h: BAR_H, ..screen };
                    damage::add(damage, screen, bar);
                    damage::add(damage, screen, title_bar);
                }
                let new = gui.frame();
                let changed = match &self.canvas {
                    Some(old) => damage::changes(old, &new),
                    None => alloc::vec![Rect {
                        x: 0,
                        y: 0,
                        w: r.w,
                        h: r.h
                    }],
                };
                for d in changed {
                    let d = Rect {
                        x: r.x + d.x,
                        y: r.y + d.y,
                        ..d
                    };
                    if let Some(d) = damage::intersect(d, r) {
                        damage::add(damage, screen, d);
                    }
                }
                self.canvas = Some(new);
            }
            Content::Terminal(t) => {
                let (rows, cursor) = t.view();
                let cell = |col: usize, row: usize, cols: usize| Rect {
                    x: r.x + TERM_PAD + col as i32 * CELL_W,
                    y: r.y + TERM_PAD + row as i32 * CELL_H,
                    w: cols as i32 * CELL_W,
                    h: CELL_H,
                };
                let mut add = |d| {
                    if let Some(d) = damage::intersect(d, r) {
                        damage::add(damage, screen, d);
                    }
                };
                for i in 0..rows.len().max(self.rows.len()) {
                    let old = self.rows.get(i).map_or("", String::as_str);
                    let new = rows.get(i).map_or("", String::as_str);
                    if old != new {
                        let same = old
                            .chars()
                            .zip(new.chars())
                            .take_while(|(a, b)| a == b)
                            .count();
                        let len = old.chars().count().max(new.chars().count());
                        add(cell(same, i, len - same));
                    }
                }
                if self.cursor != cursor {
                    for (col, row) in [self.cursor, cursor].into_iter().flatten() {
                        add(cell(col, row, 1));
                    }
                }
                self.rows = rows;
                self.cursor = cursor;
            }
        }
    }

    /// Draws the window into `c`, touching only `clip`.
    fn draw(&self, c: &mut Canvas, clip: Rect, focused: bool) {
        let r = self.rect;
        outline(c, clip, r, if focused { WHITE } else { DIM });
        let title_bg = if focused { WHITE } else { DIM };
        let title_fg = if focused { BLACK } else { WHITE };
        let bar = Rect {
            x: r.x + 1,
            y: r.y + 1,
            w: r.w - 2,
            h: TITLE_H,
        };
        damage::fill(c, clip, bar, title_bg);
        if damage::intersect(bar, clip).is_some() {
            let max = ((r.w - TITLE_H - 16) / CELL_W).max(1) as usize;
            c.draw_text(
                r.x + 8,
                r.y + 3,
                &shorten(&self.title, max),
                title_fg,
                TEXT_SCALE,
                focused,
            );
            let close = self.close_rect();
            c.draw_text(close.x + 6, close.y + 3, "x", title_fg, TEXT_SCALE, true);
        }
        let cr = self.content_rect();
        if let Some(canvas) = &self.canvas {
            damage::blit(c, clip, canvas, cr.x, cr.y);
        } else {
            damage::fill(c, clip, cr, BLACK);
            for (i, row) in self.rows.iter().enumerate() {
                let y = cr.y + TERM_PAD + i as i32 * CELL_H;
                if y < clip.y + clip.h && y + CELL_H > clip.y {
                    c.draw_text(cr.x + TERM_PAD, y, row, TERM_TEXT, TEXT_SCALE, false);
                }
            }
            if let Some((col, row)) = self.cursor {
                let cursor = Rect {
                    x: cr.x + TERM_PAD + col as i32 * CELL_W,
                    y: cr.y + TERM_PAD + row as i32 * CELL_H + CELL_H - 4,
                    w: CELL_W - 2,
                    h: 3,
                };
                damage::fill(c, clip, cursor, WHITE);
            }
        }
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
    frame: Canvas,
    /// Screen rectangles to draw again.
    damage: Vec<Rect>,
    /// Pointer in `frame` (position and link shape), if drawn.
    drawn: Option<(i32, i32, bool)>,
    /// Pixels of `frame` hidden by the pointer.
    under: Vec<u8>,
    actions: Vec<Action>,
    opened: u32,
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

fn outline(c: &mut Canvas, clip: Rect, r: Rect, color: Color) {
    for e in edges(r) {
        damage::fill(c, clip, e, color);
    }
}

fn edges(r: Rect) -> [Rect; 4] {
    [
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
    ]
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
        let frame = Canvas::new(width.max(1), height.max(1), BACKGROUND).expect("screen size");
        let mut desktop = Self {
            width,
            height,
            windows: Vec::new(),
            next_id: 1,
            pointer: (width / 2, height / 2),
            drag: None,
            clock: String::new(),
            frame,
            damage: Vec::new(),
            drawn: None,
            under: Vec::new(),
            actions: Vec::new(),
            opened: 0,
        };
        desktop.damage_all();
        desktop
    }

    fn screen(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        }
    }

    fn damage(&mut self, r: Rect) {
        let screen = self.screen();
        damage::add(&mut self.damage, screen, r);
    }

    fn damage_all(&mut self) {
        self.damage(self.screen());
    }

    fn damage_bar(&mut self) {
        self.damage(Rect {
            h: BAR_H,
            ..self.screen()
        });
    }

    /// The focus colours of window `index` changed: title bar and border.
    fn restyle(&mut self, index: usize) {
        if let Some(w) = self.windows.get(index) {
            let (title, rect) = (w.title_rect(), w.rect);
            self.damage(title);
            for e in edges(rect) {
                self.damage(e);
            }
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
            // A new length also moves the room left for window buttons.
            if text_width(text) == text_width(&self.clock) {
                let x = self.width - text_width("Salir") - 40 - text_width(text);
                self.damage(Rect {
                    x,
                    y: 0,
                    w: text_width(text),
                    h: BAR_H,
                });
            } else {
                self.damage_bar();
            }
            self.clock = String::from(text);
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
        // The first window also removes the hint on the background.
        match self.windows.len() {
            0 => self.damage_all(),
            n => self.restyle(n - 1),
        }
        self.damage(rect);
        self.damage_bar();
        self.windows.push(Window {
            id,
            title: String::from(title),
            rect,
            content,
            canvas: None,
            rows: Vec::new(),
            cursor: None,
            dirty: true,
            shown: None,
        });
        id
    }

    /// Opens a browser window on `address`.
    pub fn open_browser(&mut self, address: &str, loader: &mut dyn Loader) -> u32 {
        let rect = self.cascade(900, 620);
        let c = content_rect(rect);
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
        match self.windows.len() {
            0 => self.damage_all(),
            n => {
                self.restyle(n - 1);
                self.damage(w.rect);
                self.damage_bar();
            }
        }
    }

    fn focus(&mut self, index: usize) {
        if index + 1 != self.windows.len() {
            self.restyle(self.windows.len() - 1);
            let w = self.windows.remove(index);
            self.damage(w.rect);
            self.damage_bar();
            self.windows.push(w);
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
                        let old = w.rect;
                        w.rect.x = (x - dx).clamp(-w.rect.w + 60, sw - 60);
                        w.rect.y = (y - dy).clamp(BAR_H, sh - TITLE_H);
                        let new = w.rect;
                        if new != old {
                            self.damage(old);
                            self.damage(new);
                        }
                    }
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
            }
        }
    }

    /// Draws again everything inside `clip`.
    fn compose(&mut self, clip: Rect) {
        let (sw, sh) = (self.width, self.height);
        // Text is clipped by the canvas, fills by `damage::fill`.
        self.frame.paint(&[DisplayItem::Clip { rect: clip }]);
        let c = &mut self.frame;
        // Nothing below a window that covers the whole rectangle shows.
        let cover = self
            .windows
            .iter()
            .rposition(|w| damage::intersect(w.rect, clip) == Some(clip));
        if cover.is_none() {
            damage::fill(
                c,
                clip,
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
                        let dot = Rect {
                            x: lx + x as i32 * scale,
                            y: ly + y as i32 * scale,
                            w: scale,
                            h: scale,
                        };
                        damage::fill(c, clip, dot, WATERMARK);
                    }
                }
            }
            if self.windows.is_empty() {
                let hint =
                    "Navegador (n) · Imágenes (i) · Terminal (t) · Salir vuelve a la consola";
                c.draw_text(
                    (sw - text_width(hint)) / 2,
                    ly + lh + 24,
                    hint,
                    GREY,
                    TEXT_SCALE,
                    false,
                );
            }
        }
        let top = self.windows.len().saturating_sub(1);
        for (i, w) in self.windows.iter().enumerate().skip(cover.unwrap_or(0)) {
            if damage::intersect(w.rect, clip).is_some() {
                w.draw(c, clip, i == top);
            }
        }
        if clip.y < BAR_H {
            self.compose_bar(clip);
        }
        self.frame.paint(&[DisplayItem::ClipEnd]);
    }

    fn compose_bar(&mut self, clip: Rect) {
        let items = self.bar_items();
        let focused = self.windows.last().map(|w| w.id);
        let sw = self.width;
        let c = &mut self.frame;
        let bar = Rect {
            x: 0,
            y: 0,
            w: sw,
            h: BAR_H,
        };
        damage::fill(c, clip, bar, BLACK);
        c.draw_logo(12, (BAR_H - logo::HEIGHT as i32) / 2, WHITE);
        for (r, item, label) in items {
            let active = matches!(item, BarItem::Window(id) if Some(id) == focused);
            if active {
                damage::fill(c, clip, r, WHITE);
            } else {
                outline(
                    c,
                    clip,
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
            exit_x - 16 - text_width(&self.clock),
            6,
            &self.clock,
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

    /// The screen, and the rectangles that changed since the last call
    /// (empty: nothing to copy).
    pub fn frame(&mut self) -> (&Canvas, Vec<Rect>) {
        let screen = self.screen();
        for w in &mut self.windows {
            if w.dirty {
                w.update(screen, &mut self.damage);
            }
        }
        let pointer = (self.pointer.0, self.pointer.1, self.pointer_on_link());
        if self.damage.is_empty() && self.drawn == Some(pointer) {
            return (&self.frame, Vec::new());
        }
        let dirty = core::mem::take(&mut self.damage);
        let mut out = dirty.clone();
        let under = |x, y| {
            let r = Rect {
                x,
                y,
                w: POINTER_W,
                h: POINTER_H,
            };
            damage::intersect(r, screen)
        };
        // Take the old pointer off before drawing below it.
        if let Some((x, y, _)) = self.drawn
            && let Some(r) = under(x, y)
        {
            damage::restore(&mut self.frame, r, &self.under);
            damage::add(&mut out, screen, r);
        }
        for r in dirty {
            self.compose(r);
        }
        if let Some(r) = under(pointer.0, pointer.1) {
            damage::save(&self.frame, r, &mut self.under);
            gui::draw_pointer(&mut self.frame, pointer.0, pointer.1, pointer.2);
            damage::add(&mut out, screen, r);
        }
        self.drawn = Some(pointer);
        (&self.frame, out)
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
        assert_eq!(
            damage,
            [Rect {
                x: 0,
                y: 0,
                w: 1024,
                h: 768
            }]
        );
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
    fn pointer_moves_redraw_only_under_the_pointer() {
        let mut d = Desktop::new(640, 480);
        d.frame();
        d.handle(Input::Move(100, 200), &mut Pages);
        let (_, damage) = d.frame();
        let at = |x, y| Rect {
            x,
            y,
            w: POINTER_W,
            h: POINTER_H,
        };
        assert_eq!(damage, [at(320, 240), at(100, 200)]);
        assert!(d.frame().1.is_empty());
    }

    #[test]
    fn typing_damages_one_cell_and_the_cursor() {
        let mut d = Desktop::new(1024, 768);
        let id = d.open_terminal();
        d.terminal_output(id, b"iron / $ ");
        d.frame();
        d.handle(Input::Key(Key::Char('a')), &mut Pages);
        let pixels: i32 = d.frame().1.iter().map(|r| r.w * r.h).sum();
        // Two cells plus the pointer, restored and drawn again.
        assert!(
            pixels <= 2 * CELL_W * CELL_H + POINTER_W * POINTER_H,
            "{pixels}"
        );
    }

    /// The partial redraws must leave the same screen as a full one.
    #[test]
    fn damage_matches_a_full_redraw() {
        fn check(d: &mut Desktop, shadow: &mut Vec<u8>, step: &str) {
            let (frame, damage) = d.frame();
            // What a host that copies only the damage has on screen.
            for r in damage {
                for y in r.y..r.y + r.h {
                    let a = (y as usize * frame.width + r.x as usize) * 3;
                    let b = a + r.w as usize * 3;
                    shadow[a..b].copy_from_slice(&frame.pixels[a..b]);
                }
            }
            let partial = d.frame.pixels.clone();
            assert!(*shadow == partial, "host copy after {step}");
            d.damage_all();
            assert!(d.frame().0.pixels == partial, "frame after {step}");
        }
        let mut d = Desktop::new(1024, 768);
        let mut s = alloc::vec![0; 1024 * 768 * 3];
        check(&mut d, &mut s, "start");
        d.open_browser(HOME, &mut Pages);
        check(&mut d, &mut s, "browser");
        let a = d.open_terminal();
        check(&mut d, &mut s, "first terminal");
        let b = d.open_terminal();
        check(&mut d, &mut s, "second terminal");
        for i in 0..30 {
            d.terminal_output(a, format!("oculta {i}\r\n").as_bytes());
            d.terminal_output(b, format!("línea {i}\r\n").as_bytes());
            check(&mut d, &mut s, "output");
        }
        d.handle(Input::Key(Key::Char('x')), &mut Pages);
        check(&mut d, &mut s, "type");
        d.handle(Input::Key(Key::Backspace), &mut Pages);
        check(&mut d, &mut s, "backspace");
        d.handle(Input::Key(Key::PageUp), &mut Pages);
        check(&mut d, &mut s, "scrollback");
        d.set_clock("12:00");
        check(&mut d, &mut s, "clock");
        d.set_clock("12:01");
        check(&mut d, &mut s, "clock tick");
        let r = d.windows.last().unwrap().rect;
        d.handle(Input::Move(r.x + 40, r.y + 10), &mut Pages);
        d.handle(Input::Press(r.x + 40, r.y + 10), &mut Pages);
        for (x, y) in [(400, 300), (1023, 767), (0, 0)] {
            d.handle(Input::Move(x, y), &mut Pages);
            check(&mut d, &mut s, "drag");
        }
        d.handle(Input::Release(0, 0), &mut Pages);
        let below = d.windows[0].rect;
        click(&mut d, below.x + 2, below.y + 200);
        check(&mut d, &mut s, "focus");
        for key in "g iron://demo".chars().filter(|c| *c != ' ') {
            d.handle(Input::Key(Key::Char(key)), &mut Pages);
        }
        check(&mut d, &mut s, "address");
        d.handle(Input::Key(Key::Enter), &mut Pages);
        check(&mut d, &mut s, "page");
        d.handle(Input::Key(Key::Char('q')), &mut Pages);
        check(&mut d, &mut s, "close");
        while let Some(w) = d.windows.last() {
            let c = w.close_rect();
            click(&mut d, c.x + 4, c.y + 4);
            check(&mut d, &mut s, "close all");
        }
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
