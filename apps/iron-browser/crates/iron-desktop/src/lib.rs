//! IRON OS desktop: tiling windows (master and stack) on four workspaces,
//! optional floating, a taskbar and/or a top bar, and a theme, all set by
//! `/etc/iron/desktop.conf` (see [`config`]) and drawn in software.
//!
//! The crate is platform independent (`#![no_std]` + `alloc`): a host turns
//! keyboard and mouse into [`Input`]s, runs the [`Action`]s the desktop asks
//! for (start a shell for a terminal window, send it a line, exit) and
//! copies the rectangles reported by [`Desktop::frame`] to the screen.

#![no_std]

extern crate alloc;

pub mod config;
mod damage;
pub mod files;
mod icons;
pub mod keys;
mod logo_shape;
pub mod popup;
pub mod settings;
pub mod stats;
pub mod terminal;
pub mod tiling;
pub mod ui;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use config::{Bar, Chord, Command, Config, Module, WORKSPACES};
use files::{Files, Request};
use iron_browser_core::browser::{DirEntry, Fetched, HOME, Key, Loader, Post, Tick};
use iron_browser_core::gui::{self, Event, Gui, Hover};
use iron_layout::Color;
use iron_paint::{Canvas, DisplayItem, logo};
use popup::{Choice, Popup};
use settings::Settings;
use ui::{LIST_ROW, Line, Mark};

pub use iron_layout::Rect;
pub use terminal::Terminal;

/// Height of a window title bar.
pub const TITLE_H: i32 = 24;
/// Terminal text size, and its character cell: the fixed-width font is 0.6 em
/// wide.
const MONO_PX: i32 = 15;
pub const CELL_W: i32 = 9;
pub const CELL_H: i32 = 20;
const TERM_PAD: i32 = GAP_M;
/// Size of the pointer drawn by `gui::draw_pointer`.
const POINTER_W: i32 = 12;
const POINTER_H: i32 = 16;
const MENU_W: i32 = 184;
const MENU_ROW: i32 = 28;
const MENU: [(&str, Command); 4] = [
    ("Navegador", Command::Browser),
    ("Terminal", Command::Terminal),
    ("Imágenes", Command::Images),
    ("Archivos", Command::Files),
];
const POPUP_W: i32 = 360;
/// Browser windows are laid out at most this often while resizing.
const RELAYOUT_MS: u64 = 100;
/// Bytes the clipboard keeps.
const CLIPBOARD_MAX: usize = 16 * 1024;
/// How long a notification stays, and how many show.
const NOTICE_MS: u64 = 5000;
const NOTICES: usize = 4;
const NOTICE_W: i32 = 480;
const NOTICE_H: i32 = 40;
/// Height of a launcher row.
const POPUP_ROW: i32 = 32;
/// The minimize and close boxes inside a taskbar item.
const TASK_BOX: i32 = 22;
/// Distance of the colour swatches from the right edge of the list.
const SWATCH_X: i32 = 112;
/// Extra space above a settings heading.
const HEADING_GAP: i32 = GAP_M;
/// The spacing scale: every pad and gap is one of these.
const GAP_S: i32 = 4;
const GAP_M: i32 = 8;
const GAP_L: i32 = 16;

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
    /// Ctrl plus a letter, as its control byte (1 is Ctrl-A).
    Ctrl(u8),
    /// A key with Super or Alt ([`keys`] modifier bits and character).
    Chord(u8, char),
    /// The Super key went down or up.
    Super(bool),
    /// Secondary button pressed at (x, y).
    RightPress(i32, i32),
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
    Reboot,
    PowerOff,
    /// Write `desktop.conf`.
    SaveConfig(String),
    /// A change asked for in file window `id`; answer with
    /// [`Desktop::files_done`].
    Files(u32, Request),
}

enum Content {
    /// Boxed: the browser state is about 1 KiB, a terminal much less.
    Browser(Box<Gui>),
    Terminal(Terminal),
    Files(Files),
    Settings(Settings),
}

struct Window {
    id: u32,
    title: String,
    /// Outer rectangle (border, title bar and content) as laid out.
    rect: Rect,
    /// Where it sits when it floats.
    float_rect: Rect,
    workspace: usize,
    floating: bool,
    minimized: bool,
    content: Content,
    /// Browser content. Terminals are drawn straight into the screen.
    canvas: Option<Canvas>,
    /// Terminal rows and cursor as they are on screen.
    rows: Vec<String>,
    cursor: Option<(usize, usize)>,
    dirty: bool,
    /// Lines last drawn by a file or settings window.
    list: Vec<Line>,
    /// Browser state last drawn (hover and status line).
    shown: Option<(Hover, String)>,
}

fn content_rect(window: Rect, border: i32) -> Rect {
    Rect {
        x: window.x + border,
        y: window.y + border + TITLE_H,
        w: (window.w - 2 * border).max(1),
        h: (window.h - 2 * border - TITLE_H).max(1),
    }
}

/// The close (`from_right` 0) or minimize (1) box of a title bar.
fn title_box(window: Rect, border: i32, from_right: i32) -> Rect {
    Rect {
        x: window.x + window.w - border - (from_right + 1) * TITLE_H,
        y: window.y + border,
        w: TITLE_H,
        h: TITLE_H,
    }
}

fn title_rect(window: Rect, border: i32) -> Rect {
    Rect {
        h: TITLE_H + border,
        ..window
    }
}

/// Browser resizes never load anything.
struct NoLoader;

impl Loader for NoLoader {
    fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
        Err(String::new())
    }
    fn fetch(&mut self, _: &str, _: Option<&Post>) -> Result<Fetched, String> {
        Err(String::new())
    }
}

impl Window {
    /// Makes the content fit `rect`.
    fn resize(&mut self, border: i32, relayout: bool) {
        let r = content_rect(self.rect, border);
        match &mut self.content {
            Content::Files(_) | Content::Settings(_) => self.dirty = true,
            Content::Browser(gui) if relayout => {
                // The browser has a minimum size of its own.
                let want = (r.w.clamp(200, 4096), r.h.clamp(150, 4096));
                if gui.size() != want {
                    gui.handle(Event::Resize(r.w, r.h), &mut NoLoader);
                    self.dirty = true;
                }
            }
            Content::Browser(_) => {}
            Content::Terminal(t) => {
                let cols = (((r.w - 2 * TERM_PAD) / CELL_W).max(10)) as usize;
                let rows = (((r.h - 2 * TERM_PAD) / CELL_H).max(3)) as usize;
                if (t.cols, t.rows) != (cols.max(10), rows.max(3)) {
                    t.resize(cols, rows);
                    self.dirty = true;
                }
            }
        }
    }

    /// Brings the content up to date and adds what changed to `damage`.
    fn update(
        &mut self,
        border: i32,
        screen: Rect,
        damage: &mut Vec<Rect>,
        old: &mut Vec<u8>,
        conf: &str,
    ) {
        self.dirty = false;
        let r = content_rect(self.rect, border);
        let title_bar = title_rect(self.rect, border);
        match &mut self.content {
            Content::Browser(gui) => {
                let title = if gui.browser.page.title.is_empty() {
                    &gui.browser.url
                } else {
                    &gui.browser.page.title
                };
                if self.title != *title {
                    self.title = title.clone();
                    // The bars show titles too: the caller damages them.
                    damage::add(damage, screen, title_bar);
                }
                // The window keeps its canvas (and glyph cache); what was
                // on it is copied aside to find what the repaint changed.
                let (w, h) = gui.size();
                let changed = match &mut self.canvas {
                    Some(c) if (c.width, c.height) == (w as usize, h as usize) => {
                        old.clear();
                        old.extend_from_slice(&c.pixels);
                        gui.frame_into(c);
                        damage::changes(c.width, old, &c.pixels)
                    }
                    slot => {
                        *slot = Some(gui.frame());
                        alloc::vec![Rect {
                            x: 0,
                            y: 0,
                            w: r.w,
                            h: r.h
                        }]
                    }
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
            }
            Content::Files(_) | Content::Settings(_) => {
                // Room for the taller settings headings.
                let extra = match self.content {
                    Content::Settings(_) => settings::HEADINGS as i32 * HEADING_GAP,
                    _ => 0,
                };
                let lines = ((r.h - 2 * TERM_PAD - extra) / LIST_ROW).max(3) as usize;
                let (list, selected) = match &mut self.content {
                    Content::Files(f) => f.view(lines),
                    Content::Settings(s) => s.view(lines, conf),
                    _ => return,
                };
                let cursor = selected.map(|row| (0, row));
                if list != self.list || cursor != self.cursor {
                    damage::add(damage, screen, r);
                }
                (self.list, self.cursor) = (list, cursor);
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

    /// Where line `i` of a list starts, below the top of the content, and
    /// how tall it is.
    fn line_box(&self, i: usize) -> (i32, i32) {
        let tall = |l: &Line| {
            LIST_ROW
                + if l.mark == Mark::Heading {
                    HEADING_GAP
                } else {
                    0
                }
        };
        let top: i32 = self.list.iter().take(i).map(tall).sum();
        (TERM_PAD + top, self.list.get(i).map_or(LIST_ROW, tall))
    }

    /// The list line `y` pixels below the top of the content.
    fn line_at(&self, y: i32) -> Option<usize> {
        (0..self.list.len()).find(|&i| {
            let (top, h) = self.line_box(i);
            y >= top && y < top + h
        })
    }

    /// The lines of a file or settings window, inside `cr`.
    fn draw_list(&self, c: &mut Canvas, inside: Rect, cr: Rect, cfg: &Config) {
        let theme = &cfg.theme;
        let left = cr.x + GAP_L;
        let right = cr.x + cr.w - GAP_L;
        for (i, line) in self.list.iter().enumerate() {
            let (top, height) = self.line_box(i);
            // A heading sits at the bottom of its taller box.
            let row = Rect {
                x: cr.x + GAP_M,
                y: cr.y + top + height - LIST_ROW,
                w: cr.w - GAP_L,
                h: LIST_ROW,
            };
            if damage::intersect(row, inside).is_none() {
                continue;
            }
            let chosen = self.cursor.is_some_and(|(_, at)| at == i);
            if chosen {
                ui::round(c, row, cfg.radius, theme.accent, theme.accent);
            }
            let (color, bold) = match line.mark {
                _ if chosen => (theme.background, false),
                Mark::Title => (theme.text, true),
                Mark::Heading => (theme.accent, true),
                Mark::Help => (theme.muted, false),
                _ => (theme.text, false),
            };
            let mut x = left;
            if let Mark::Row(Some(icon)) = line.mark {
                let y = row.y + (LIST_ROW - icons::SIZE) / 2;
                let tint = if chosen { color } else { theme.accent };
                icons::draw(c, inside, icon, x, y, tint);
                x += icons::SIZE + GAP_M;
            }
            // Values end at the right edge; labels get the rest.
            let value = ui::fit(&line.value, (right - left) / 2, false);
            let value_w = ui::width(&value, false);
            let swatch_x = right - SWATCH_X;
            let room = match line.mark {
                _ if line.value.is_empty() => right - x,
                Mark::Swatch(_) => swatch_x - GAP_M - x,
                _ => right - value_w - GAP_L - x,
            };
            let text = ui::fit(&line.text, room, bold);
            ui::text(c, x, row.y, LIST_ROW, &text, color, bold);
            if line.value.is_empty() {
                continue;
            }
            if let Mark::Swatch(swatch) = line.mark {
                let at = Rect {
                    x: swatch_x,
                    y: row.y + (LIST_ROW - GAP_L) / 2,
                    w: GAP_L,
                    h: GAP_L,
                };
                let ring = if chosen { color } else { theme.muted };
                ui::round(c, at, GAP_S, swatch, ring);
            }
            ui::text(c, right - value_w, row.y, LIST_ROW, &value, color, false);
        }
    }

    /// Draws the window into `c`, touching only `clip`.
    fn draw(
        &self,
        c: &mut Canvas,
        clip: Rect,
        cfg: &Config,
        focused: bool,
        selection: Option<((usize, usize), (usize, usize))>,
    ) {
        let (r, b, theme) = (self.rect, cfg.border, &cfg.theme);
        // Unfocused borders fade so that the focused one stands out.
        let edge = if focused {
            theme.accent
        } else {
            idle_edge(theme)
        };
        for e in edges(r, b) {
            damage::fill(c, clip, e, edge);
        }
        let bar = Rect {
            x: r.x + b,
            y: r.y + b,
            w: r.w - 2 * b,
            h: TITLE_H,
        };
        damage::fill(c, clip, bar, ui::blend(theme.surface, theme.text, 1));
        let fg = if focused { theme.text } else { theme.muted };
        if damage::intersect(bar, clip).is_some() {
            let max = r.w - 2 * TITLE_H - GAP_L;
            let title = ui::fit(&self.title, max, focused);
            ui::text(c, r.x + b + GAP_M, bar.y, TITLE_H, &title, fg, focused);
            for (i, icon) in [&icons::CLOSE, &icons::MINIMIZE].into_iter().enumerate() {
                let at = title_box(r, b, i as i32);
                let pad = (TITLE_H - icons::SIZE) / 2;
                icons::draw(c, clip, icon, at.x + pad, at.y + pad, fg);
            }
        }
        let cr = content_rect(r, b);
        let Some(inside) = damage::intersect(cr, clip) else {
            return;
        };
        if let Some(canvas) = &self.canvas {
            // While a resize waits for its layout the old page is clipped.
            if (canvas.width as i32) < cr.w || (canvas.height as i32) < cr.h {
                damage::fill(c, inside, cr, theme.background);
            }
            damage::blit(c, inside, canvas, cr.x, cr.y);
            return;
        }
        damage::fill(c, inside, cr, theme.surface);
        c.paint(&[DisplayItem::Clip {
            rect: inside,
            alpha: 255,
            radius: [0; 4],
        }]);
        if matches!(self.content, Content::Files(_) | Content::Settings(_)) {
            self.draw_list(c, inside, cr, cfg);
            c.paint(&[DisplayItem::ClipEnd]);
            return;
        }
        for (i, row) in self.rows.iter().enumerate() {
            let y = cr.y + TERM_PAD + i as i32 * CELL_H;
            if y < inside.y + inside.h && y + CELL_H > inside.y {
                ui::mono(c, cr.x + TERM_PAD, y, row, theme.text);
            }
        }
        if let Some((from, to)) = selection {
            for row in from.0..=to.0.min(self.rows.len().saturating_sub(1)) {
                let line = self.rows.get(row).map_or("", String::as_str);
                let first = if row == from.0 { from.1 } else { 0 };
                let last = if row == to.0 {
                    to.1 + 1
                } else {
                    line.chars().count()
                };
                let part: String = line.chars().take(last).skip(first).collect();
                let at = Rect {
                    x: cr.x + TERM_PAD + first as i32 * CELL_W,
                    y: cr.y + TERM_PAD + row as i32 * CELL_H,
                    w: text_width(&part),
                    h: CELL_H,
                };
                damage::fill(c, inside, at, theme.accent);
                ui::mono(c, at.x, at.y, &part, theme.background);
            }
        }
        if let Some((col, row)) = self.cursor {
            let cursor = Rect {
                x: cr.x + TERM_PAD + col as i32 * CELL_W,
                y: cr.y + TERM_PAD + row as i32 * CELL_H + CELL_H - 4,
                w: CELL_W - 2,
                h: 3,
            };
            damage::fill(c, inside, cursor, theme.accent);
        }
        c.paint(&[DisplayItem::ClipEnd]);
    }
}

/// Folder of pictures opened by the "Imágenes" launcher: the browser shows
/// it as an index with thumbnails and opens each image.
pub const IMAGES: &str = "/usr/share/imagenes/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarItem {
    Menu,
    Workspace(usize),
    Window(u32),
    Minimize(u32),
    Close(u32),
    Clock,
    Cpu,
    Memory,
    Exit,
}

type Item = (Rect, BarItem, String);

/// What the held button is doing.
enum Drag {
    /// Selecting terminal text.
    Select,
    /// Moving a floating window, grabbed at (`dx`, `dy`) from its corner.
    Move { id: u32, dx: i32, dy: i32 },
    /// Resizing a floating window from its bottom right.
    Size { id: u32, dx: i32, dy: i32 },
    /// Moving the split between the master column and the stack.
    Split,
}

/// A (row, column) place in a terminal.
type Place = (usize, usize);

pub struct Desktop {
    width: i32,
    height: i32,
    /// In focus order: the last one that shows has the focus.
    windows: Vec<Window>,
    closed: Vec<Gui>,
    next_id: u32,
    pointer: (i32, i32),
    drag: Option<Drag>,
    clock: String,
    /// Percent of CPU and memory in use, when the system says.
    cpu: Option<u8>,
    memory: Option<u8>,
    frame: Canvas,
    /// Screen rectangles to draw again.
    damage: Vec<Rect>,
    /// Pointer in `frame` (position and link shape), if drawn.
    drawn: Option<(i32, i32, bool)>,
    /// Pixels of `frame` hidden by the pointer.
    under: Vec<u8>,
    actions: Vec<Action>,
    opened: u32,
    config: Config,
    /// Coverage of a rounded corner (see [`damage::corner_mask`]).
    mask: Vec<(u8, u8)>,
    /// Scratch copy of a browser canvas, shared by the windows.
    scratch: Vec<u8>,
    /// Scratch for the pixels behind the corners.
    corners: Vec<(usize, [u8; 3])>,
    workspace: usize,
    fullscreen: Option<u32>,
    /// Open menu: the button that opened it and whether its bar is on top.
    menu: Option<(Rect, bool)>,
    /// The leader was pressed.
    leader: bool,
    popup: Option<Popup>,
    /// Reboot and power off are offered.
    power: bool,
    super_held: bool,
    /// Milliseconds from the host, and the last browser layout while dragging.
    now: u64,
    relaid: u64,
    hold: bool,
    /// Wallpaper colour of every screen row, rendered once.
    wallpaper: Canvas,
    /// Coverage of the large logo, shown on an empty desktop.
    mark: (i32, i32, Vec<u8>),
    /// Text of `desktop.conf`, edited by the settings window.
    config_text: String,
    executable: fn(&str) -> bool,
    /// Messages and when they go away.
    notices: Vec<(String, u64)>,
    clipboard: String,
    /// Selected terminal text: window and two (row, column) ends.
    selection: Option<(u32, Place, Place)>,
    /// The bar or menu item under the pointer.
    hover: Option<Rect>,
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// The border of a window without focus: faded, so the focused one stands out.
fn idle_edge(theme: &config::Theme) -> Color {
    ui::blend(theme.muted, theme.background, 8)
}

/// How far drawing a bar item can reach: a taskbar window item also paints
/// behind its two boxes.
fn item_reach(r: Rect) -> Rect {
    Rect {
        w: r.w + 2 * TASK_BOX,
        ..r
    }
}

fn edges(r: Rect, t: i32) -> [Rect; 4] {
    [
        Rect { h: t, ..r },
        Rect {
            y: r.y + r.h - t,
            h: t,
            ..r
        },
        Rect { w: t, ..r },
        Rect {
            x: r.x + r.w - t,
            w: t,
            ..r
        },
    ]
}

fn text_width(text: &str) -> i32 {
    text.chars().count() as i32 * CELL_W
}

impl Desktop {
    pub fn new(width: i32, height: i32) -> Self {
        let config = Config::default();
        let frame =
            Canvas::new(width.max(1), height.max(1), config.theme.background).expect("screen size");
        let mut desktop = Self {
            width,
            height,
            windows: Vec::new(),
            closed: Vec::new(),
            next_id: 1,
            pointer: (width / 2, height / 2),
            drag: None,
            clock: String::new(),
            cpu: None,
            memory: None,
            frame,
            damage: Vec::new(),
            drawn: None,
            under: Vec::new(),
            actions: Vec::new(),
            opened: 0,
            mask: damage::corner_mask(config.radius, config.border),
            config,
            corners: Vec::new(),
            scratch: Vec::new(),
            workspace: 0,
            fullscreen: None,
            menu: None,
            leader: false,
            popup: None,
            power: false,
            super_held: false,
            now: 0,
            relaid: 0,
            hold: false,
            mark: logo_shape::coverage(4),
            wallpaper: Canvas::new(1, 1, Color::rgb(0, 0, 0)).unwrap_or_else(|_| unreachable!()),
            config_text: String::new(),
            executable: |_| true,
            notices: Vec::new(),
            clipboard: String::new(),
            selection: None,
            hover: None,
        };
        desktop.render_wallpaper();
        desktop.damage_all();
        desktop
    }

    pub fn set_config(&mut self, config: Config) {
        self.mask = damage::corner_mask(config.radius, config.border);
        self.config = config;
        self.render_wallpaper();
        self.arrange();
    }

    /// The background gradient, drawn once per configuration.
    /// shortcut: one screen of memory.
    fn render_wallpaper(&mut self) {
        let theme = &self.config.theme;
        let (w, h) = (self.width.max(1), self.height.max(1));
        let Ok(mut wall) = Canvas::new(w, h, theme.background) else {
            return;
        };
        let (from, to) = (theme.background, theme.gradient.unwrap_or(theme.background));
        // Ordered dithering hides the bands of a gradient between dark colours.
        const BAYER: [[i64; 8]; 8] = [
            [0, 32, 8, 40, 2, 34, 10, 42],
            [48, 16, 56, 24, 50, 18, 58, 26],
            [12, 44, 4, 36, 14, 46, 6, 38],
            [60, 28, 52, 20, 62, 30, 54, 22],
            [3, 35, 11, 43, 1, 33, 9, 41],
            [51, 19, 59, 27, 49, 17, 57, 25],
            [15, 47, 7, 39, 13, 45, 5, 37],
            [63, 31, 55, 23, 61, 29, 53, 21],
        ];
        const ONE: i64 = 1 << 16;
        for y in 0..h {
            // Mostly downwards, slightly to the right.
            let down = i64::from(y) * ONE * 3 / i64::from(h) / 4;
            for x in 0..w {
                let t = down + i64::from(x) * ONE / i64::from(w) / 4;
                let noise = BAYER[y as usize % 8][x as usize % 8] * ONE / 64;
                let channel = |a: u8, b: u8| {
                    let exact = i64::from(a) * ONE + (i64::from(b) - i64::from(a)) * t;
                    ((exact + noise) / ONE).clamp(0, 255) as u8
                };
                let i = (y as usize * wall.width + x as usize) * 3;
                wall.pixels[i] = channel(from.r, to.r);
                wall.pixels[i + 1] = channel(from.g, to.g);
                wall.pixels[i + 2] = channel(from.b, to.b);
            }
        }
        self.wallpaper = wall;
    }

    /// The large logo, over the wallpaper, inside `clip`.
    fn compose_mark(frame: &mut Canvas, mark: &(i32, i32, Vec<u8>), color: Color, clip: Rect) {
        let &(w, h, ref coverage) = mark;
        let at = Rect {
            x: (frame.width as i32 - w) / 2,
            y: (frame.height as i32 - h) / 2,
            w,
            h,
        };
        let Some(seen) = damage::intersect(at, clip) else {
            return;
        };
        for y in seen.y..seen.y + seen.h {
            for x in seen.x..seen.x + seen.w {
                let a = u32::from(coverage[((y - at.y) * w + x - at.x) as usize]);
                if a == 0 || x < 0 || y < 0 || x >= frame.width as i32 || y >= frame.height as i32 {
                    continue;
                }
                let i = (y as usize * frame.width + x as usize) * 3;
                for (p, c) in frame.pixels[i..i + 3]
                    .iter_mut()
                    .zip([color.r, color.g, color.b])
                {
                    *p = ((u32::from(*p) * (255 - a) + u32::from(c) * a) / 255) as u8;
                }
            }
        }
    }

    /// The host's monotonic clock: paces layouts while resizing and expires
    /// notifications.
    pub fn tick(&mut self, ms: u64) {
        self.now = ms;
        if self.hold && ms.saturating_sub(self.relaid) >= RELAYOUT_MS {
            (self.hold, self.relaid) = (false, ms);
            for i in self.stack() {
                self.windows[i].resize(self.config.border, true);
            }
        }
        if self.notices.iter().any(|n| n.1 <= ms) {
            self.damage(self.notices_rect());
            self.notices.retain(|n| n.1 > ms);
        }
    }

    /// One turn of the event loop of every browser window: page timers and
    /// sockets. Says whether one redrew and when the earliest timer is due.
    pub fn tick_pages(&mut self, loader: &mut dyn Loader) -> Tick {
        let mut all = Tick::default();
        for mut gui in self.closed.drain(..) {
            gui.browser.leave(loader);
        }
        for window in &mut self.windows {
            if let Content::Browser(gui) = &mut window.content {
                let tick = gui.browser.tick(loader);
                window.dirty |= tick.redrawn;
                all.redrawn |= tick.redrawn;
                all.next = all.next.into_iter().chain(tick.next).min();
            }
        }
        all
    }

    /// Milliseconds until [`Desktop::tick`] has something to do.
    pub fn pending_ms(&self) -> Option<u64> {
        let layout = self.hold.then(|| self.relaid + RELAYOUT_MS);
        let notice = self.notices.iter().map(|n| n.1).min();
        let next = layout.into_iter().chain(notice).min()?;
        Some(next.saturating_sub(self.now).max(1))
    }

    /// Shows a short message for a few seconds.
    pub fn notify(&mut self, text: &str) {
        if self.notices.len() == NOTICES {
            self.notices.remove(0);
        }
        let text = text.chars().filter(|c| !c.is_control()).collect();
        self.notices.push((text, self.now + NOTICE_MS));
        self.damage(self.notices_rect());
    }

    fn notices_rect(&self) -> Rect {
        let w = NOTICE_W.min(self.width - 2 * GAP_L);
        Rect {
            x: self.width - w - GAP_L,
            // Below the title bar of a tiled window.
            y: self.area().y + TITLE_H + GAP_L,
            w,
            h: NOTICES as i32 * (NOTICE_H + GAP_S),
        }
    }

    /// Repaints everything on the next [`Desktop::frame`].
    pub fn invalidate(&mut self) {
        self.damage_all();
    }

    /// Takes the text of `desktop.conf` and applies it.
    pub fn load_config(&mut self, text: String) {
        let config = Config::parse(&text);
        self.config_text = text;
        self.set_config(config);
    }

    /// Applies and saves what the settings window changed.
    fn save_config(&mut self, text: Option<String>) {
        if let Some(text) = text {
            self.actions.push(Action::SaveConfig(text.clone()));
            self.load_config(text);
        }
    }

    /// How the launcher tells programs from other files.
    pub fn set_executable(&mut self, check: fn(&str) -> bool) {
        self.executable = check;
    }

    /// Entries of the folder a file window asked for ([`Request::List`]).
    /// `false` when no more are wanted.
    pub fn files_chunk(
        &mut self,
        id: u32,
        path: &str,
        entries: Option<Vec<DirEntry>>,
        done: bool,
    ) -> bool {
        let Some(w) = self.window_mut(id) else {
            return false;
        };
        let Content::Files(files) = &mut w.content else {
            return false;
        };
        w.dirty = true;
        files.chunk(path, entries, done)
    }

    fn copy(&mut self) {
        let Some(i) = self.focused() else {
            return;
        };
        let w = &self.windows[i];
        let text = match &w.content {
            Content::Browser(gui) => Some(gui.browser.url.clone()),
            Content::Files(f) => f.selection(),
            Content::Terminal(_) => self.selection.filter(|s| s.0 == w.id).map(|(_, a, b)| {
                let (from, to) = (a.min(b), a.max(b));
                let mut out = String::new();
                for row in from.0..=to.0 {
                    let line = w.rows.get(row).map_or("", String::as_str);
                    let first = if row == from.0 { from.1 } else { 0 };
                    let last = if row == to.0 { to.1 + 1 } else { usize::MAX };
                    out.extend(line.chars().take(last).skip(first));
                    if row != to.0 {
                        out.push('\n');
                    }
                }
                out
            }),
            Content::Settings(_) => None,
        };
        let Some(mut text) = text.filter(|t| !t.is_empty()) else {
            return;
        };
        if text.len() > CLIPBOARD_MAX {
            let mut end = CLIPBOARD_MAX;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            self.notify("Copiado solo el principio: texto demasiado largo");
        }
        self.clipboard = text;
    }

    fn paste(&mut self, loader: &mut dyn Loader) {
        let Some(i) = self.focused() else {
            return;
        };
        if self.clipboard.is_empty() {
            return;
        }
        let text = self.clipboard.clone();
        let id = self.windows[i].id;
        let w = &mut self.windows[i];
        match &mut w.content {
            Content::Terminal(t) if !t.exited => {
                if t.bracketed {
                    // No escapes: the text cannot end the bracket itself.
                    let clean: String = text
                        .chars()
                        .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
                        .collect();
                    let bytes = format!("\x1b[200~{clean}\x1b[201~").into_bytes();
                    self.actions.push(Action::Write(id, bytes));
                } else {
                    // Line breaks become spaces: nothing runs by itself.
                    for c in text.chars() {
                        let c = if c == '\n' || c == '\t' { ' ' } else { c };
                        if !c.is_control() {
                            t.type_char(c);
                        }
                    }
                    w.dirty = true;
                }
            }
            Content::Files(f) => {
                f.paste(&text);
                w.dirty = true;
            }
            Content::Settings(s) => {
                s.paste(&text);
                w.dirty = true;
            }
            // Outside a text field the letters would be commands.
            Content::Browser(gui)
                if gui.browser.input.is_some() || gui.browser.editing.is_some() =>
            {
                for c in text.chars().filter(|c| !c.is_control()).take(512) {
                    self.browser_event(i, Event::Key(Key::Char(c)), loader);
                }
            }
            _ => {}
        }
    }

    fn unselect(&mut self) {
        if let Some((id, ..)) = self.selection.take()
            && let Some(w) = self.windows.iter().find(|w| w.id == id)
        {
            self.damage(content_rect(w.rect, self.config.border));
        }
    }

    /// The terminal cell of window rectangle `rect` under (x, y).
    fn cell_at(&self, rect: Rect, x: i32, y: i32) -> (usize, usize) {
        let c = content_rect(rect, self.config.border);
        (
            ((y - c.y - TERM_PAD) / CELL_H).max(0) as usize,
            ((x - c.x - TERM_PAD) / CELL_W).max(0) as usize,
        )
    }

    fn hover_at(&mut self, x: i32, y: i32) {
        let item = if let Some(menu) = self.menu_rect().filter(|r| contains(*r, x, y)) {
            let row = (y - menu.y - 4) / MENU_ROW;
            (0..MENU.len() as i32).contains(&row).then(|| Rect {
                x: menu.x + GAP_S,
                y: menu.y + 4 + row * MENU_ROW,
                w: menu.w - 2 * GAP_S,
                h: MENU_ROW,
            })
        } else if self.bars().iter().any(|b| contains(b.0, x, y)) {
            self.bar_items()
                .into_iter()
                .find(|i| contains(i.0, x, y))
                .map(|i| i.0)
        } else {
            None
        };
        if item != self.hover {
            for r in [self.hover, item].into_iter().flatten() {
                self.damage(item_reach(r));
            }
            self.hover = item;
        }
    }

    /// Whether the host can reboot and power off.
    pub fn set_power(&mut self, available: bool) {
        self.power = available;
    }

    /// A bar shows CPU or memory, so they are worth sampling.
    pub fn wants_meters(&self) -> bool {
        self.bars().iter().any(|(_, bar, _)| {
            [&bar.left, &bar.center, &bar.right]
                .into_iter()
                .flatten()
                .any(|m| matches!(m, Module::Cpu | Module::Memory))
        })
    }

    /// The result of an [`Action::Files`] request.
    pub fn files_done(&mut self, id: u32, error: Option<&str>) {
        if let Some(error) = error {
            self.notify(&format!("No se pudo: {error}"));
        }
        if let Some(w) = self.window_mut(id)
            && let Content::Files(files) = &mut w.content
        {
            let list = files.reload();
            w.dirty = true;
            self.actions.push(Action::Files(id, list));
        }
    }

    fn files_request(&mut self, id: u32, request: Option<Request>, loader: &mut dyn Loader) {
        match request {
            Some(Request::Open(path)) => {
                self.open_browser(&path, loader);
            }
            Some(change) => self.actions.push(Action::Files(id, change)),
            None => {}
        }
    }

    pub fn open_files(&mut self, path: &str) {
        let mut files = Files::new(path);
        let list = files.reload();
        let rect = self.cascade(640, 480);
        let id = self.add("Archivos", rect, Content::Files(files));
        self.actions.push(Action::Files(id, list));
    }

    fn open_launcher(&mut self, loader: &mut dyn Loader) {
        let mut entries: Vec<(String, Choice)> = [
            ("Navegador", Choice::Browser),
            ("Terminal", Choice::Terminal),
            ("Archivos", Choice::Files),
            ("Imágenes", Choice::Images),
            ("Ajustes", Choice::Settings),
        ]
        .into_iter()
        .map(|(name, c)| (String::from(name), c))
        .collect();
        let dir = self.config.launcher_dir.clone();
        let mut programs = loader.list(&dir).unwrap_or_default();
        programs.sort_by(|a, b| a.name.cmp(&b.name));
        // The name is typed into a shell: nothing it would interpret.
        let plain = |n: &str| {
            !n.starts_with(['.', '-'])
                && n.chars()
                    .all(|c| c.is_alphanumeric() || "._-+[".contains(c))
        };
        for p in programs {
            if !p.dir && plain(&p.name) && (self.executable)(&format!("{dir}/{}", p.name)) {
                let path = format!("{dir}/{}", p.name);
                entries.push((p.name, Choice::Run(path)));
            }
        }
        self.show_popup(Popup::new(entries, false));
    }

    fn open_power(&mut self) {
        let mut entries = alloc::vec![(String::from("Salir a la consola"), Choice::Exit)];
        if self.power {
            entries.push((String::from("Reiniciar"), Choice::Reboot));
            entries.push((String::from("Apagar"), Choice::PowerOff));
        }
        self.show_popup(Popup::new(entries, true));
    }

    fn popup_rect(&self) -> Rect {
        let rows = self.popup.as_ref().map_or(popup::ROWS, Popup::rows);
        let h = (rows as i32 + 1) * POPUP_ROW + GAP_L;
        Rect {
            x: (self.width - POPUP_W) / 2,
            y: (self.height - h) / 2,
            w: POPUP_W,
            h,
        }
    }

    fn show_popup(&mut self, popup: Popup) {
        self.close_menu();
        self.popup = Some(popup);
        self.damage(self.popup_rect());
    }

    fn close_popup(&mut self) {
        self.popup = None;
        self.damage(self.popup_rect());
    }

    fn chosen(&mut self, choice: Option<Choice>, loader: &mut dyn Loader) {
        self.damage(self.popup_rect());
        let Some(choice) = choice else {
            return;
        };
        self.close_popup();
        match choice {
            Choice::Browser => self.run(Command::Browser, loader),
            Choice::Terminal => self.run(Command::Terminal, loader),
            Choice::Files => self.run(Command::Files, loader),
            Choice::Images => self.run(Command::Images, loader),
            Choice::Settings => self.run(Command::Settings, loader),
            Choice::Run(path) => {
                let id = self.open_terminal();
                let line = format!("{path}\n").into_bytes();
                self.actions.push(Action::Write(id, line));
            }
            Choice::Exit => self.actions.push(Action::Exit),
            Choice::Reboot => self.actions.push(Action::Reboot),
            Choice::PowerOff => self.actions.push(Action::PowerOff),
        }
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

    /// The enabled bars and where they are; bars on one edge stack.
    fn bars(&self) -> Vec<(Rect, &Bar, bool)> {
        let c = &self.config;
        let (mut top, mut bottom) = (0, 0);
        let mut out = Vec::new();
        for (on, bar, taskbar) in [
            (c.taskbar_on, &c.taskbar, true),
            (c.waybar_on, &c.waybar, false),
        ] {
            if !on {
                continue;
            }
            let y = if bar.top {
                top += bar.height;
                top - bar.height
            } else {
                bottom += bar.height;
                self.height - bottom
            };
            let rect = Rect {
                x: 0,
                y,
                w: self.width,
                h: bar.height,
            };
            out.push((rect, bar, taskbar));
        }
        out
    }

    /// The screen without the bars.
    fn area(&self) -> Rect {
        let mut area = self.screen();
        for (r, bar, _) in self.bars() {
            area.h -= r.h;
            if bar.top {
                area.y += r.h;
            }
        }
        area
    }

    fn damage_bars(&mut self) {
        let rects: Vec<Rect> = self.bars().into_iter().map(|b| b.0).collect();
        for r in rects {
            self.damage(r);
        }
    }

    fn floats(&self, w: &Window) -> bool {
        w.floating || !self.config.tiling
    }

    /// On the current workspace and not minimized.
    fn present(&self, w: &Window) -> bool {
        w.workspace == self.workspace && !w.minimized
    }

    /// Indices of the windows on screen, bottom to top.
    fn stack(&self) -> Vec<usize> {
        let mut out: Vec<usize> = (0..self.windows.len())
            .filter(|&i| {
                let w = &self.windows[i];
                self.present(w) && self.fullscreen.is_none_or(|id| id == w.id)
            })
            .collect();
        out.sort_by_key(|&i| self.floats(&self.windows[i]));
        out
    }

    fn focused(&self) -> Option<usize> {
        match self.fullscreen {
            Some(id) => self.windows.iter().position(|w| w.id == id),
            None => self.windows.iter().rposition(|w| self.present(w)),
        }
    }

    /// Lays the windows out again. Geometry changes repaint the screen.
    fn arrange(&mut self) {
        if let Some(id) = self.fullscreen
            && !self.windows.iter().any(|w| w.id == id && self.present(w))
        {
            self.fullscreen = None;
        }
        let area = self.area();
        let mut tiled: Vec<(u32, usize)> = (0..self.windows.len())
            .filter(|&i| self.present(&self.windows[i]) && !self.floats(&self.windows[i]))
            .map(|i| (self.windows[i].id, i))
            .collect();
        // By age, so that changing the focus does not move windows.
        tiled.sort_unstable();
        let rects = tiling::tile(area, tiled.len(), self.config.gap, self.config.master);
        for w in &mut self.windows {
            w.rect = w.float_rect;
        }
        for ((_, i), r) in tiled.into_iter().zip(rects) {
            self.windows[i].rect = r;
        }
        for w in &mut self.windows {
            if self.fullscreen == Some(w.id) {
                w.rect = area;
            }
        }
        for i in self.stack() {
            self.windows[i].resize(self.config.border, !self.hold);
        }
        self.drag = None;
        self.selection = None;
        self.hover = None;
        self.damage_all();
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    /// Number of open windows.
    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// Titles of the open windows, in focus order.
    pub fn titles(&self) -> Vec<String> {
        self.windows.iter().map(|w| w.title.clone()).collect()
    }

    /// Changes what a module shows, repainting only that module unless
    /// its neighbours moved.
    fn relabel(&mut self, item: BarItem, change: impl FnOnce(&mut Self)) {
        let rects = |d: &Desktop| -> Vec<Rect> {
            d.bar_items()
                .into_iter()
                .filter(|i| i.1 == item)
                .map(|i| i.0)
                .collect()
        };
        let before = rects(self);
        change(self);
        let after = rects(self);
        if before == after {
            for r in after {
                self.damage(r);
            }
        } else {
            self.damage_bars();
        }
    }

    /// Shows `text` (e.g. "12:34") in the clock module.
    pub fn set_clock(&mut self, text: &str) {
        if self.clock != text {
            self.relabel(BarItem::Clock, |d| d.clock = String::from(text));
        }
    }

    /// Percent of CPU and memory in use; `None` hides the module.
    pub fn set_stats(&mut self, cpu: Option<u8>, memory: Option<u8>) {
        if self.cpu != cpu {
            self.relabel(BarItem::Cpu, |d| d.cpu = cpu);
        }
        if self.memory != memory {
            self.relabel(BarItem::Memory, |d| d.memory = memory);
        }
    }

    /// Columns and rows of terminal window `id`.
    pub fn terminal_size(&self, id: u32) -> Option<(u16, u16)> {
        self.windows.iter().find(|w| w.id == id).and_then(|w| {
            let Content::Terminal(t) = &w.content else {
                return None;
            };
            Some((t.cols as u16, t.rows as u16))
        })
    }

    /// Requests made since the last call.
    pub fn take_actions(&mut self) -> Vec<Action> {
        core::mem::take(&mut self.actions)
    }

    fn cascade(&mut self, w: i32, h: i32) -> Rect {
        let k = (self.opened % 6) as i32;
        self.opened += 1;
        let area = self.area();
        let w = w.min(area.w - 8);
        let h = h.min(area.h - 8);
        Rect {
            x: (24 + 32 * k).min(self.width - w).max(0),
            y: (area.y + 16 + 28 * k).min(area.y + area.h - h).max(area.y),
            w,
            h,
        }
    }

    fn add(&mut self, title: &str, rect: Rect, content: Content) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.fullscreen = None;
        self.windows.push(Window {
            id,
            title: String::from(title),
            rect,
            float_rect: rect,
            workspace: self.workspace,
            floating: false,
            minimized: false,
            content,
            canvas: None,
            rows: Vec::new(),
            cursor: None,
            dirty: true,
            shown: None,
            list: Vec::new(),
        });
        self.arrange();
        id
    }

    /// Opens a browser window on `address`.
    pub fn open_browser(&mut self, address: &str, loader: &mut dyn Loader) -> u32 {
        let rect = self.cascade(900, 620);
        let c = content_rect(rect, self.config.border);
        let gui = Gui::new(c.w, c.h, address, loader);
        self.add("Navegador", rect, Content::Browser(Box::new(gui)))
    }

    /// Opens a terminal window and asks the host for its shell.
    pub fn open_terminal(&mut self) -> u32 {
        let b = self.config.border;
        let rect = self.cascade(
            72 * CELL_W + 2 * TERM_PAD + 2 * b,
            24 * CELL_H + 2 * TERM_PAD + TITLE_H + 2 * b,
        );
        // `arrange` sets the real size.
        let id = self.add("Terminal", rect, Content::Terminal(Terminal::new(72, 24)));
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
            if self.selection.is_some_and(|s| s.0 == id) {
                self.unselect();
            }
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
        match w.content {
            Content::Terminal(t) if !t.exited => self.actions.push(Action::Hangup(w.id)),
            // No loader here: `tick_pages` ends its page.
            Content::Browser(gui) => self.closed.push(*gui),
            _ => {}
        }
        self.arrange();
    }

    /// Damages what changes colour with the focus: title bar and border.
    fn restyle(&mut self, index: usize) {
        let (b, r) = (self.config.border, self.windows[index].rect);
        let corner = self.config.radius.max(b);
        self.damage(Rect {
            h: (TITLE_H + b).max(corner),
            ..r
        });
        self.damage(Rect {
            y: r.y + r.h - corner,
            h: corner,
            ..r
        });
        for e in edges(r, b) {
            self.damage(e);
        }
    }

    /// Focuses (and restores) window `id`, going to its workspace.
    fn focus(&mut self, id: u32) {
        let Some(index) = self.windows.iter().position(|w| w.id == id) else {
            return;
        };
        let old = self.focused().map(|i| self.windows[i].id);
        let mut w = self.windows.remove(index);
        let moved = w.minimized
            || w.workspace != self.workspace
            || self.fullscreen.is_some_and(|f| f != id);
        self.workspace = w.workspace;
        w.minimized = false;
        let (rect, floating) = (w.rect, w.floating || !self.config.tiling);
        self.windows.push(w);
        if moved {
            self.fullscreen = None;
            return self.arrange();
        }
        if old == Some(id) {
            return;
        }
        if let Some(i) = self.windows.iter().position(|w| Some(w.id) == old) {
            self.restyle(i);
        }
        if floating {
            // It may have been covered.
            self.damage(rect);
        }
        self.restyle(self.windows.len() - 1);
        self.damage_bars();
    }

    fn minimize(&mut self, id: u32) {
        if let Some(w) = self.window_mut(id) {
            w.minimized = true;
            self.arrange();
        }
    }

    fn switch(&mut self, workspace: usize) {
        if self.workspace != workspace {
            self.workspace = workspace;
            self.fullscreen = None;
            self.arrange();
        }
    }

    fn run(&mut self, command: Command, loader: &mut dyn Loader) {
        let focused = self.focused().map(|i| self.windows[i].id);
        match command {
            Command::Terminal => {
                self.open_terminal();
            }
            Command::Browser => {
                self.open_browser(HOME, loader);
            }
            Command::Images => {
                self.open_browser(IMAGES, loader);
            }
            Command::Files => self.open_files("/"),
            Command::Settings => {
                let rect = self.cascade(640, 480);
                let content = Content::Settings(Settings::default());
                self.add("Ajustes", rect, content);
            }
            Command::Copy => self.copy(),
            Command::Paste => self.paste(loader),
            Command::Launcher => {
                if self.popup.is_some() {
                    self.close_popup();
                } else {
                    self.open_launcher(loader);
                }
            }
            Command::Workspace(n) => self.switch(n),
            Command::Next | Command::Previous => {
                let mut ids: Vec<u32> = self
                    .windows
                    .iter()
                    .filter(|w| self.present(w))
                    .map(|w| w.id)
                    .collect();
                ids.sort_unstable();
                if let Some(at) = ids.iter().position(|&id| Some(id) == focused) {
                    let step = if command == Command::Next {
                        1
                    } else {
                        ids.len() - 1
                    };
                    self.focus(ids[(at + step) % ids.len()]);
                }
            }
            Command::Close => {
                if let Some(i) = self.focused() {
                    self.close(i);
                }
            }
            Command::Minimize => {
                if let Some(id) = focused {
                    self.minimize(id);
                }
            }
            Command::Fullscreen => {
                self.fullscreen = match self.fullscreen {
                    Some(_) => None,
                    None => focused,
                };
                self.arrange();
            }
            Command::Float => {
                if let Some(i) = self.focused() {
                    self.windows[i].floating = !self.windows[i].floating;
                    self.arrange();
                }
            }
            Command::MoveTo(n) => {
                if let Some(i) = self.focused() {
                    self.windows[i].workspace = n;
                    self.arrange();
                }
            }
        }
    }

    fn shortcut(&mut self, chord: Chord, loader: &mut dyn Loader) {
        let found = self.config.keys.iter().find(|k| k.1 == chord).map(|k| k.0);
        if let Some(command) = found {
            self.run(command, loader);
        }
    }

    /// True between the master column and the stack.
    fn on_split(&self, x: i32, y: i32) -> bool {
        if self.fullscreen.is_some()
            || self
                .window_at(x, y)
                .is_some_and(|i| self.floats(&self.windows[i]))
        {
            return false;
        }
        let mut tiled: Vec<&Window> = self
            .windows
            .iter()
            .filter(|w| self.present(w) && !self.floats(w))
            .collect();
        tiled.sort_by_key(|w| w.id);
        let area = self.area();
        tiled.len() > 1 && {
            let edge = tiled[0].rect.x + tiled[0].rect.w;
            x >= edge - 3 && x < edge + self.config.gap + 3 && y >= area.y && y < area.y + area.h
        }
    }

    fn dragged(&mut self, x: i32, y: i32) {
        let (sw, area, border) = (self.width, self.area(), self.config.border);
        let relayout = self.now.saturating_sub(self.relaid) >= RELAYOUT_MS;
        if relayout && matches!(self.drag, Some(Drag::Size { .. } | Drag::Split)) {
            self.relaid = self.now;
        }
        self.hold = !relayout && matches!(self.drag, Some(Drag::Size { .. } | Drag::Split));
        match self.drag {
            Some(Drag::Move { id, dx, dy }) => self.reshape(id, |r| Rect {
                x: (x - dx).clamp(-r.w + 60, sw - 60),
                y: (y - dy).clamp(area.y, area.y + area.h - TITLE_H),
                ..r
            }),
            Some(Drag::Size { id, dx, dy }) => {
                self.reshape(id, |r| Rect {
                    w: (x + dx - r.x).max(160),
                    h: (y + dy - r.y).max(TITLE_H + 2 * border + 3 * CELL_H),
                    ..r
                });
                if let Some(w) = self.window_mut(id) {
                    w.resize(border, relayout);
                }
            }
            Some(Drag::Split) => {
                let gap = self.config.gap;
                let room = (area.w - 3 * gap).max(1);
                let master = ((x - area.x - gap - gap / 2) * 100 / room).clamp(10, 90);
                if master != self.config.master {
                    self.config.master = master;
                    self.arrange();
                    // `arrange` ends drags: this one goes on.
                    self.drag = Some(Drag::Split);
                }
            }
            Some(Drag::Select) => {
                let Some((id, from, _)) = self.selection else {
                    return;
                };
                if let Some(rect) = self.window_mut(id).map(|w| w.rect) {
                    let to = self.cell_at(rect, x, y);
                    self.selection = Some((id, from, to));
                    self.damage(content_rect(rect, border));
                }
            }
            None => {}
        }
    }

    /// Changes the rectangle of floating window `id`.
    fn reshape(&mut self, id: u32, change: impl FnOnce(Rect) -> Rect) {
        let Some(w) = self.window_mut(id) else {
            return;
        };
        let old = w.rect;
        w.rect = change(old);
        w.float_rect = w.rect;
        let new = w.rect;
        if new != old {
            self.damage(old);
            self.damage(new);
        }
    }

    /// Super+drag: moves (or resizes) the window under the pointer from
    /// anywhere in it, floating it first.
    fn grab(&mut self, x: i32, y: i32, size: bool) -> bool {
        let Some(i) = self.window_at(x, y) else {
            return false;
        };
        let id = self.windows[i].id;
        self.focus(id);
        if self.fullscreen.is_some() {
            return true;
        }
        let tiled = self
            .windows
            .iter()
            .position(|w| w.id == id && !self.floats(w));
        if let Some(i) = tiled {
            self.windows[i].float_rect = self.windows[i].rect;
            self.windows[i].floating = true;
            self.arrange();
        }
        if let Some(w) = self.window_mut(id) {
            let r = w.rect;
            self.drag = Some(if size {
                Drag::Size {
                    id,
                    dx: r.x + r.w - x,
                    dy: r.y + r.h - y,
                }
            } else {
                Drag::Move {
                    id,
                    dx: x - r.x,
                    dy: y - r.y,
                }
            });
        }
        true
    }

    fn window_at(&self, x: i32, y: i32) -> Option<usize> {
        self.stack()
            .into_iter()
            .rev()
            .find(|&i| contains(self.windows[i].rect, x, y))
    }

    /// The items of one group of modules, placed from x = 0; window buttons
    /// stop at `room` pixels.
    fn group(&self, modules: &[Module], bar: Rect, taskbar: bool, room: i32) -> (Vec<Item>, i32) {
        let mut items = Vec::new();
        let mut x = 0;
        let mut push = |x: &mut i32, w: i32, item, label: String, gap: i32| {
            let rect = Rect {
                x: *x,
                y: bar.y + 4,
                w,
                h: bar.h - 8,
            };
            items.push((rect, item, label));
            *x += w + gap;
        };
        let button = |label: &str| ui::width(label, false) + GAP_L + GAP_M;
        for module in modules {
            match module {
                Module::Menu => push(
                    &mut x,
                    logo::WIDTH as i32 + GAP_L,
                    BarItem::Menu,
                    String::new(),
                    GAP_S,
                ),
                Module::Workspaces => {
                    for n in 0..WORKSPACES {
                        let label = format!("{}", n + 1);
                        push(&mut x, button(&label), BarItem::Workspace(n), label, 0);
                    }
                    x += GAP_S;
                }
                Module::Windows => {
                    let mut list: Vec<&Window> = self
                        .windows
                        .iter()
                        .filter(|w| w.workspace == self.workspace)
                        .collect();
                    list.sort_by_key(|w| w.id);
                    let end = x + room;
                    let boxes = if taskbar { 2 * TASK_BOX } else { 0 };
                    // Shorter titles before a window drops off the bar.
                    let each = room / (list.len() as i32).max(1);
                    let room_for_title = (each - boxes - GAP_L - GAP_M - GAP_S).clamp(32, 144);
                    for w in list {
                        let label = ui::fit(&w.title, room_for_title, false).into_owned();
                        if x + button(&label) + boxes > end {
                            break;
                        }
                        let gap = if taskbar { 0 } else { GAP_S };
                        push(&mut x, button(&label), BarItem::Window(w.id), label, gap);
                        if taskbar {
                            let mark = String::from("_");
                            push(&mut x, TASK_BOX, BarItem::Minimize(w.id), mark, 0);
                            push(
                                &mut x,
                                TASK_BOX,
                                BarItem::Close(w.id),
                                String::from("x"),
                                GAP_S,
                            );
                        }
                    }
                }
                Module::Clock if !self.clock.is_empty() => {
                    let label = self.clock.clone();
                    push(&mut x, button(&label), BarItem::Clock, label, GAP_S);
                }
                Module::Power => {
                    let label = String::from("Salir");
                    push(&mut x, button(&label), BarItem::Exit, label, GAP_S);
                }
                Module::Cpu if self.cpu.is_some() => {
                    // Fixed width: the bar does not move with the value.
                    let label = format!("CPU {}%", self.cpu.unwrap_or(0));
                    push(&mut x, button("CPU 100%"), BarItem::Cpu, label, GAP_S);
                }
                Module::Memory if self.memory.is_some() => {
                    let label = format!("RAM {}%", self.memory.unwrap_or(0));
                    push(&mut x, button("RAM 100%"), BarItem::Memory, label, GAP_S);
                }
                // No data to show (see `Module`).
                Module::Clock | Module::Cpu | Module::Memory | Module::Network => {}
            }
        }
        (items, x)
    }

    fn bar_items(&self) -> Vec<Item> {
        let mut out = Vec::new();
        for (rect, bar, taskbar) in self.bars() {
            let groups = [&bar.left, &bar.center, &bar.right];
            // Fixed modules first; window buttons get what is left.
            let fixed: i32 = groups
                .iter()
                .map(|g| self.group(g, rect, taskbar, 0).1)
                .sum();
            let mut room = (rect.w - fixed - 2 * GAP_L).max(0);
            let mut placed = groups.map(|g| {
                let group = self.group(g, rect, taskbar, room);
                if g.contains(&Module::Windows) {
                    room = 0;
                }
                group
            });
            let [left, center, right] = &placed;
            let starts = [
                GAP_M,
                ((rect.w - center.1) / 2).max(left.1 + GAP_L),
                rect.w - right.1 - GAP_S,
            ];
            for ((items, _), start) in placed.iter_mut().zip(starts) {
                for item in items.iter_mut() {
                    item.0.x += start;
                }
                out.append(items);
            }
        }
        out
    }

    fn menu_rect(&self) -> Option<Rect> {
        self.menu.map(|(button, top)| {
            let h = MENU.len() as i32 * MENU_ROW + 8;
            Rect {
                x: button.x.min(self.width - MENU_W).max(0),
                y: if top {
                    button.y + button.h + 4
                } else {
                    button.y - 4 - h
                },
                w: MENU_W,
                h,
            }
        })
    }

    fn close_menu(&mut self) {
        if let Some(r) = self.menu_rect() {
            self.damage(r);
            self.menu = None;
        }
    }

    /// A click on the menu or a bar; `false` when it was on neither.
    fn bar_click(&mut self, x: i32, y: i32, loader: &mut dyn Loader) -> bool {
        if let Some(menu) = self.menu_rect() {
            self.close_menu();
            if contains(menu, x, y) {
                let row = ((y - menu.y - 4) / MENU_ROW).max(0) as usize;
                if let Some(&(_, command)) = MENU.get(row) {
                    self.run(command, loader);
                }
                return true;
            }
        }
        if !self.bars().iter().any(|b| contains(b.0, x, y)) {
            return false;
        }
        let Some((rect, item, _)) = self.bar_items().into_iter().find(|i| contains(i.0, x, y))
        else {
            return true;
        };
        match item {
            BarItem::Menu => {
                let top = self.bars().iter().any(|b| contains(b.0, x, y) && b.1.top);
                self.menu = Some((rect, top));
                if let Some(r) = self.menu_rect() {
                    self.damage(r);
                }
            }
            BarItem::Workspace(n) => self.switch(n),
            BarItem::Window(id) => self.focus(id),
            BarItem::Minimize(id) => self.minimize(id),
            BarItem::Close(id) => {
                if let Some(i) = self.windows.iter().position(|w| w.id == id) {
                    self.close(i);
                }
            }
            BarItem::Clock | BarItem::Cpu | BarItem::Memory => {}
            BarItem::Exit => self.open_power(),
        }
        true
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
        let border = self.config.border;
        match input {
            Input::Move(x, y) => {
                let (x, y) = (x.clamp(0, self.width - 1), y.clamp(0, self.height - 1));
                self.pointer = (x, y);
                if self.drag.is_some() {
                    return self.dragged(x, y);
                }
                self.hover_at(x, y);
                if let Some(i) = self.window_at(x, y) {
                    let c = content_rect(self.windows[i].rect, border);
                    if contains(c, x, y) {
                        self.browser_event(i, Event::Move(x - c.x, y - c.y), loader);
                    }
                }
            }
            Input::Press(x, y) => {
                self.pointer = (x, y);
                self.unselect();
                let r = self.popup_rect();
                if let Some(popup) = &mut self.popup {
                    if !contains(r, x, y) {
                        return self.close_popup();
                    }
                    let row = (y - r.y - GAP_M) / POPUP_ROW - 1;
                    let choice = usize::try_from(row).ok().and_then(|n| {
                        if n < popup::ROWS {
                            popup.click(n)
                        } else {
                            None
                        }
                    });
                    return self.chosen(choice, loader);
                }
                if self.super_held && self.grab(x, y, false) {
                    return;
                }
                if self.bar_click(x, y, loader) {
                    return;
                }
                if self.on_split(x, y) {
                    self.drag = Some(Drag::Split);
                    return;
                }
                let Some(i) = self.window_at(x, y) else {
                    return;
                };
                let id = self.windows[i].id;
                self.focus(id);
                let Some(i) = self.windows.iter().position(|w| w.id == id) else {
                    return;
                };
                let w = &self.windows[i];
                let (rect, floating) = (w.rect, self.floats(w));
                if contains(title_box(rect, border, 0), x, y) {
                    return self.close(i);
                }
                if contains(title_box(rect, border, 1), x, y) {
                    return self.minimize(id);
                }
                // The bottom and right edges of a floating window resize it.
                let (right, bottom) = (rect.x + rect.w - x, rect.y + rect.h - y);
                let grip = border.max(6);
                if floating && self.fullscreen.is_none() && (right <= grip || bottom <= grip) {
                    self.drag = Some(Drag::Size {
                        id,
                        dx: right,
                        dy: bottom,
                    });
                    return;
                }
                if contains(title_rect(rect, border), x, y) {
                    // Tiled windows stay where the layout puts them.
                    if floating && self.fullscreen.is_none() {
                        self.drag = Some(Drag::Move {
                            id,
                            dx: x - rect.x,
                            dy: y - rect.y,
                        });
                    }
                    return;
                }
                let c = content_rect(rect, border);
                if contains(c, x, y) {
                    let w = &mut self.windows[i];
                    let line = w.line_at(y - c.y);
                    if let Content::Files(files) = &mut w.content {
                        let request = line.and_then(|n| files.click(n));
                        w.dirty = true;
                        return self.files_request(id, request, loader);
                    }
                    if let Content::Settings(s) = &mut w.content {
                        let text = line.and_then(|n| s.click(n, &self.config_text));
                        w.dirty = true;
                        return self.save_config(text);
                    }
                    if matches!(w.content, Content::Terminal(_)) {
                        let at = self.cell_at(rect, x, y);
                        self.selection = Some((id, at, at));
                        self.drag = Some(Drag::Select);
                        // The cell under the press shows selected at once.
                        self.damage(c);
                        return;
                    }
                    self.browser_event(i, Event::Click(x - c.x, y - c.y), loader);
                }
            }
            Input::Release(..) => {
                let dragged = self.drag.take().is_some();
                // Lay out what was waiting for the end of the drag, even
                // if something else ended it first.
                if core::mem::take(&mut self.hold) || dragged {
                    for i in self.stack() {
                        self.windows[i].resize(border, true);
                    }
                }
            }
            Input::Super(held) => self.super_held = held,
            Input::RightPress(x, y) => {
                self.pointer = (x, y);
                if self.super_held && self.popup.is_none() {
                    self.grab(x, y, true);
                }
            }
            Input::Wheel(n) => {
                let (x, y) = self.pointer;
                let Some(i) = self.window_at(x, y) else {
                    return;
                };
                match &mut self.windows[i].content {
                    Content::Terminal(t) => t.scroll_by(-(n as isize) * 3),
                    Content::Files(f) => f.scroll(n as isize * 3),
                    Content::Settings(s) => s.scroll(n as isize),
                    Content::Browser(_) => {
                        return self.browser_event(i, Event::Wheel(n), loader);
                    }
                }
                self.windows[i].dirty = true;
            }
            Input::Chord(mods, c) => {
                self.leader = false;
                let chord = Chord::Mod(mods, c);
                if self.config.keys.iter().any(|k| k.1 == chord) {
                    self.shortcut(chord, loader);
                } else if mods & keys::SUPER == 0 {
                    // An Alt nobody bound still types its character.
                    let c = if mods & keys::SHIFT != 0 {
                        c.to_ascii_uppercase()
                    } else {
                        c
                    };
                    let key = match c {
                        '\r' => Key::Enter,
                        '\x1b' => Key::Escape,
                        c => Key::Char(c),
                    };
                    // Through the launcher or menu, if one is open.
                    self.handle(Input::Key(key), loader);
                }
            }
            Input::Ctrl(byte) => {
                if byte == self.config.leader {
                    self.leader = !self.leader;
                } else {
                    self.leader = false;
                    self.shortcut(Chord::Ctrl(byte), loader);
                }
            }
            Input::Key(key) => {
                if core::mem::take(&mut self.leader) {
                    match key {
                        Key::Enter => self.shortcut(Chord::After('\r'), loader),
                        Key::Char(c) => self.shortcut(Chord::After(c), loader),
                        _ => {}
                    }
                } else if let Some(popup) = &mut self.popup {
                    if key == Key::Escape {
                        self.close_popup();
                    } else {
                        let choice = popup.key(key);
                        self.chosen(choice, loader);
                    }
                } else if self.menu.is_some() && key == Key::Escape {
                    self.close_menu();
                } else {
                    self.key(key, loader);
                }
            }
        }
    }

    fn key(&mut self, key: Key, loader: &mut dyn Loader) {
        let Some(i) = self.focused() else {
            // Nothing to type into: plain keys launch.
            match key {
                Key::Char('i' | 'I') => self.run(Command::Images, loader),
                Key::Char('n' | 'N') => self.run(Command::Browser, loader),
                Key::Char('t' | 'T') | Key::Enter => self.run(Command::Terminal, loader),
                _ => {}
            }
            return;
        };
        let id = self.windows[i].id;
        let w = &mut self.windows[i];
        match &mut w.content {
            Content::Browser(_) => self.browser_event(i, Event::Key(key), loader),
            Content::Settings(settings) => {
                let text = settings.key(key, &self.config_text);
                w.dirty = true;
                self.save_config(text);
            }
            Content::Files(files) => {
                let request = files.key(key);
                w.dirty = true;
                self.files_request(id, request, loader);
            }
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
        let stack = self.stack();
        let focused = self.focused();
        // Nothing below a window that covers the whole rectangle shows
        // (rounded corners aside).
        let inset = self.config.radius.max(self.config.border);
        let cover = stack.iter().rposition(|&i| {
            let r = self.windows[i].rect;
            let inner = Rect {
                x: r.x + inset,
                y: r.y + inset,
                w: r.w - 2 * inset,
                h: r.h - 2 * inset,
            };
            damage::intersect(inner, clip) == Some(clip)
        });
        // Text is clipped by the canvas, fills by `damage::fill`.
        self.frame.paint(&[DisplayItem::Clip {
            rect: clip,
            alpha: 255,
            radius: [0; 4],
        }]);
        let theme = self.config.theme.clone();
        let c = &mut self.frame;
        if cover.is_none() {
            damage::blit(c, clip, &self.wallpaper, 0, 0);
            if stack.is_empty() {
                let color = ui::blend(theme.surface, theme.text, 2);
                Self::compose_mark(c, &self.mark, color, clip);
                let ly = (sh - self.mark.1) / 2;
                let lh = self.mark.1;
                let hint = "Terminal (Super+Intro) · Navegador (Super+N) · Imágenes (Super+I)";
                let x = (sw - ui::width(hint, false)) / 2;
                ui::text(c, x, ly + lh + GAP_L, CELL_H, hint, theme.muted, false);
            }
        }
        for &i in stack.iter().skip(cover.unwrap_or(0)) {
            let w = &self.windows[i];
            if damage::intersect(w.rect, clip).is_none() {
                continue;
            }
            damage::save_corners(c, clip, w.rect, self.config.radius, &mut self.corners);
            let selection = self
                .selection
                .filter(|s| s.0 == w.id)
                .map(|(_, a, b)| (a.min(b), a.max(b)));
            w.draw(c, clip, &self.config, focused == Some(i), selection);
            let edge = if focused == Some(i) {
                theme.accent
            } else {
                idle_edge(&theme)
            };
            damage::round_corners(c, w.rect, &self.mask, edge, &self.corners);
        }
        self.compose_bars(clip);
        self.compose_menu(clip);
        self.compose_popup(clip);
        self.compose_notices(clip);
        self.frame.paint(&[DisplayItem::ClipEnd]);
    }

    fn compose_bars(&mut self, clip: Rect) {
        let bars: Vec<Rect> = self.bars().into_iter().map(|b| b.0).collect();
        if !bars.iter().any(|&r| damage::intersect(r, clip).is_some()) {
            return;
        }
        let items = self.bar_items();
        let taskbar = self.bars().into_iter().find(|b| b.2).map(|b| b.0);
        let focused = self.focused().map(|i| self.windows[i].id);
        let theme = &self.config.theme;
        let c = &mut self.frame;
        for r in bars {
            damage::fill(c, clip, r, theme.surface);
        }
        for (r, item, label) in items {
            if damage::intersect(item_reach(r), clip).is_none() {
                continue;
            }
            let (active, task) = match item {
                BarItem::Window(id) => (Some(id) == focused, Some(id)),
                BarItem::Minimize(id) | BarItem::Close(id) => (Some(id) == focused, None),
                BarItem::Workspace(n) => (n == self.workspace, None),
                _ => (false, None),
            };
            let minimized =
                task.is_some_and(|id| self.windows.iter().any(|w| w.id == id && w.minimized));
            let fg = if active {
                theme.background
            } else if minimized {
                theme.muted
            } else {
                theme.text
            };
            // One rounded item; in the taskbar it holds its two boxes too.
            let part = matches!(item, BarItem::Minimize(_) | BarItem::Close(_));
            let mut pill = r;
            if task.is_some() && taskbar.is_some_and(|t| contains(t, r.x, r.y)) {
                pill.w += 2 * TASK_BOX;
            }
            let hover = self.hover == Some(r);
            if !part && (active || task.is_some() || hover) {
                let fill = if active {
                    theme.accent
                } else {
                    ui::blend(theme.surface, theme.text, if hover { 3 } else { 1 })
                };
                ui::round(c, pill, self.config.radius, fill, fill);
            }
            if part && hover {
                let fill = ui::blend(theme.surface, theme.text, 4);
                let fill = if active {
                    ui::blend(theme.accent, theme.text, 8)
                } else {
                    fill
                };
                ui::round(c, r, GAP_S, fill, fill);
            }
            if item == BarItem::Menu {
                let y = r.y + (r.h - logo::HEIGHT as i32) / 2;
                c.draw_logo(r.x + GAP_M, y, theme.accent);
                continue;
            }
            let icon = match item {
                BarItem::Minimize(_) => Some(&icons::MINIMIZE),
                BarItem::Close(_) => Some(&icons::CLOSE),
                _ => None,
            };
            if let Some(icon) = icon {
                let x = r.x + (r.w - icons::SIZE) / 2;
                icons::draw(c, clip, icon, x, r.y + (r.h - icons::SIZE) / 2, fg);
                continue;
            }
            let x = r.x + (r.w - ui::width(&label, false)) / 2;
            ui::text(c, x, r.y, r.h, &label, fg, false);
        }
    }

    fn compose_menu(&mut self, clip: Rect) {
        let Some(r) = self.menu_rect() else {
            return;
        };
        if damage::intersect(r, clip).is_none() {
            return;
        }
        let theme = &self.config.theme;
        let c = &mut self.frame;
        ui::round(c, r, self.config.radius, theme.surface, theme.accent);
        let marks = [
            &icons::BROWSER,
            &icons::TERMINAL,
            &icons::IMAGE,
            &icons::FOLDER,
        ];
        for (row, ((label, _), icon)) in MENU.iter().zip(marks).enumerate() {
            let y = r.y + 8 + row as i32 * MENU_ROW;
            let over = Rect {
                x: r.x + GAP_S,
                y: y - GAP_S,
                w: r.w - 2 * GAP_S,
                h: MENU_ROW,
            };
            if self.hover == Some(over) {
                let fill = ui::blend(theme.surface, theme.text, 2);
                ui::round(c, over, self.config.radius, fill, fill);
            }
            let top = y - GAP_S + (MENU_ROW - icons::SIZE) / 2;
            icons::draw(c, clip, icon, r.x + GAP_L, top, theme.accent);
            let x = r.x + GAP_L + icons::SIZE + GAP_M;
            ui::text(c, x, y - GAP_S, MENU_ROW, label, theme.text, false);
        }
    }

    fn compose_popup(&mut self, clip: Rect) {
        let r = self.popup_rect();
        let Some(popup) = &self.popup else {
            return;
        };
        if damage::intersect(r, clip).is_none() {
            return;
        }
        let (title, rows, selected) = popup.view();
        let theme = &self.config.theme;
        let c = &mut self.frame;
        ui::round(c, r, self.config.radius, theme.surface, theme.accent);
        let x = r.x + GAP_L;
        ui::text(c, x, r.y + GAP_M, POPUP_ROW, &title, theme.text, true);
        for (i, (label, choice)) in rows.iter().enumerate() {
            let y = r.y + GAP_M + (i as i32 + 1) * POPUP_ROW;
            let mut fg = theme.text;
            let mut tint = theme.accent;
            if i == selected {
                let line = Rect {
                    x: r.x + GAP_M,
                    y,
                    w: r.w - GAP_L,
                    h: POPUP_ROW,
                };
                ui::round(c, line, self.config.radius, theme.accent, theme.accent);
                (fg, tint) = (theme.background, theme.background);
            }
            let icon = match choice {
                Choice::Browser => Some(&icons::BROWSER),
                Choice::Terminal | Choice::Run(_) => Some(&icons::TERMINAL),
                Choice::Files => Some(&icons::FOLDER),
                Choice::Images => Some(&icons::IMAGE),
                Choice::Settings => Some(&icons::GEAR),
                Choice::Exit | Choice::Reboot | Choice::PowerOff => None,
            };
            let mut at = x;
            if let Some(icon) = icon {
                icons::draw(c, clip, icon, at, y + (POPUP_ROW - icons::SIZE) / 2, tint);
                at += icons::SIZE + GAP_M;
            }
            let label = ui::fit(label, r.x + r.w - GAP_L - at, false);
            ui::text(c, at, y, POPUP_ROW, &label, fg, false);
        }
    }

    fn compose_notices(&mut self, clip: Rect) {
        let at = self.notices_rect();
        if damage::intersect(at, clip).is_none() {
            return;
        }
        let theme = &self.config.theme;
        let c = &mut self.frame;
        for (i, (text, _)) in self.notices.iter().enumerate() {
            let r = Rect {
                y: at.y + i as i32 * (NOTICE_H + GAP_S),
                h: NOTICE_H,
                ..at
            };
            ui::round(c, r, self.config.radius, theme.surface, theme.accent);
            let text = ui::fit(text, r.w - 2 * GAP_L, false);
            ui::text(c, r.x + GAP_L, r.y, r.h, &text, theme.text, false);
        }
    }

    /// True when the pointer is over a link in a browser window.
    fn pointer_on_link(&self) -> bool {
        let (x, y) = self.pointer;
        self.window_at(x, y).is_some_and(|i| {
            let w = &self.windows[i];
            matches!(&w.content, Content::Browser(g) if g.hover() == Hover::Link)
                && contains(content_rect(w.rect, self.config.border), x, y)
        })
    }

    /// The screen, and the rectangles that changed since the last call
    /// (empty: nothing to copy).
    pub fn frame(&mut self) -> (&Canvas, Vec<Rect>) {
        let screen = self.screen();
        let mut titled = false;
        for i in self.stack() {
            let w = &mut self.windows[i];
            if w.dirty {
                let title = w.title.clone();
                w.update(
                    self.config.border,
                    screen,
                    &mut self.damage,
                    &mut self.scratch,
                    &self.config_text,
                );
                titled |= title != w.title;
            }
        }
        if titled {
            self.damage_bars();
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

    fn click_item(d: &mut Desktop, which: BarItem) {
        let r = d.bar_items().into_iter().find(|i| i.1 == which).unwrap().0;
        click(d, r.x + 4, r.y + 4);
    }

    fn lead(d: &mut Desktop, key: Key) {
        d.handle(Input::Ctrl(1), &mut Pages);
        d.handle(Input::Key(key), &mut Pages);
    }

    #[test]
    fn menu_launches_and_taskbar_controls_windows() {
        let mut d = Desktop::new(1024, 768);
        click_item(&mut d, BarItem::Menu);
        let m = d.menu_rect().unwrap();
        // Second row: Terminal.
        click(&mut d, m.x + 10, m.y + 4 + MENU_ROW + 2);
        assert_eq!(d.take_actions(), [Action::SpawnShell(1)]);
        assert!(d.menu.is_none());
        click_item(&mut d, BarItem::Minimize(1));
        assert!(d.stack().is_empty());
        click_item(&mut d, BarItem::Window(1));
        assert_eq!(d.stack().len(), 1);
        click_item(&mut d, BarItem::Close(1));
        assert_eq!(d.window_count(), 0);
        click_item(&mut d, BarItem::Exit);
        for _ in 0..2 {
            d.handle(Input::Key(Key::Enter), &mut Pages);
        }
        assert_eq!(d.take_actions(), [Action::Hangup(1), Action::Exit]);
    }

    #[test]
    fn shortcuts_tile_move_and_fill_the_screen() {
        let mut d = Desktop::new(1024, 768);
        lead(&mut d, Key::Enter);
        lead(&mut d, Key::Enter);
        let (a, b) = (d.windows[0].rect, d.windows[1].rect);
        assert!(a.x + a.w < b.x && a.y == b.y);
        lead(&mut d, Key::Char('k'));
        assert_eq!(d.windows.last().unwrap().id, 1);
        assert_eq!(d.windows.last().unwrap().rect, a);
        lead(&mut d, Key::Char('f'));
        assert_eq!(d.stack().len(), 1);
        assert_eq!(d.windows.last().unwrap().rect, d.area());
        lead(&mut d, Key::Char('u'));
        assert_eq!(d.stack().len(), 1);
        lead(&mut d, Key::Char('1'));
        assert_eq!(d.stack().len(), 1);
    }

    #[test]
    fn terminal_lines_go_to_the_program() {
        let mut d = Desktop::new(1024, 768);
        let id = d.open_terminal();
        for key in [Key::Char('l'), Key::Char('s'), Key::Enter, Key::Interrupt] {
            d.handle(Input::Key(key), &mut Pages);
        }
        assert_eq!(
            d.take_actions(),
            [
                Action::SpawnShell(id),
                Action::Write(id, b"ls\n".to_vec()),
                Action::Interrupt(id)
            ]
        );
    }

    #[test]
    fn a_clock_tick_damages_only_the_clock() {
        let mut d = Desktop::new(1024, 768);
        d.set_clock("12:00");
        d.frame();
        d.set_clock("12:01");
        let damage = d.frame().1;
        let clock = d
            .bar_items()
            .into_iter()
            .find(|i| i.1 == BarItem::Clock)
            .unwrap()
            .0;
        assert!(damage.contains(&clock), "{damage:?}");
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
        d.run(Command::Float, &mut Pages);
        check(&mut d, &mut s, "float");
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
        while d.window_count() > 0 {
            d.close(0);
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
