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

mod apps;
mod bar;
pub mod config;
mod damage;
pub mod files;
mod frame;
mod icons;
mod input;
pub mod keys;
mod launcher;
mod logo_shape;
mod notices;
pub mod popup;
pub mod remote;
pub mod settings;
mod shadow;
pub mod stats;
pub mod terminal;
pub mod tiling;
pub mod ui;
mod wallpaper;
mod window;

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
use ui::{GAP_L, GAP_M, GAP_S, LIST_ROW, Line, Mark, RADIUS_S, State};
use window::{Content, Remote, Window, content_rect, page_size, title_box, title_rect};

pub use iron_layout::Rect;
pub use terminal::Terminal;

/// Height of a window title bar.
pub const TITLE_H: i32 = 36;
/// Margin around the floating taskbar.
const FLOAT: i32 = 10;
/// How long a panel takes to open.
const ANIM_MS: u64 = 150;
/// How far below its place something opening starts.
const RISE: u64 = 16;
/// The quick settings panel, its tiles and its round buttons.
const PANEL_W: i32 = 336;
const PANEL_H: i32 = 344;
const TILES: i32 = 4;
const TILE_H: i32 = 64;
const ROUND: i32 = 48;
/// Width of a button of the file manager's toolbar.
pub(crate) const TOOL_W: i32 = 40;
/// Terminal text size, and its character cell: the fixed-width font is 0.6 em
/// wide.
const MONO_PX: i32 = 15;
pub const CELL_W: i32 = 9;
pub const CELL_H: i32 = 20;
const TERM_PAD: i32 = GAP_M;
/// Size of the pointer drawn by `gui::draw_pointer`.
const POINTER_W: i32 = 12;
const POINTER_H: i32 = 16;
/// An application cell of the launcher, and where the grid starts.
const APP_W: i32 = 112;
const APP_H: i32 = 108;
const APPS_TOP: i32 = 84;
const APP_ICON: i32 = 64;
/// Padding of the launcher panel.
const PANEL: i32 = 24;
/// Browser windows are laid out at most this often while resizing.
const RELAYOUT_MS: u64 = 100;
/// Bytes the clipboard keeps.
const CLIPBOARD_MAX: usize = 16 * 1024;
/// How long a notification stays, and how many show.
const NOTICE_MS: u64 = 5000;
const NOTICES: usize = 4;
const NOTICE_W: i32 = 480;
const NOTICE_H: i32 = 40;
/// Height of a power menu row.
const POPUP_ROW: i32 = 40;
/// Width of a window button in the taskbar, and of the icon in it.
const TASK_W: i32 = 48;
const TASK_ICON: i32 = 32;
/// Distance of the colour swatches from the right edge of the list.
const SWATCH_X: i32 = 112;
/// Extra space above a settings heading.
const HEADING_GAP: i32 = GAP_M;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Key(Key),
    /// Bytes as typed, for a terminal (see [`Desktop::raw_keys`]).
    Bytes(Vec<u8>),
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
    /// Middle button pressed at (x, y).
    MiddlePress(i32, i32),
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
    /// Tell the page process of browser window `id`, starting it on
    /// [`remote::Request::Open`] (see [`Desktop::isolate_pages`]).
    Page(u32, remote::Request),
    /// Browser window `id` was closed: end its page process.
    ClosePage(u32),
}

/// Folder of pictures opened by the "Imágenes" launcher: the browser shows
/// it as an index with thumbnails and opens each image.
pub const IMAGES: &str = "/usr/share/imagenes/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarItem {
    Menu,
    Workspace(usize),
    Window(u32),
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

pub struct Desktop {
    width: i32,
    height: i32,
    /// In focus order: the last one that shows has the focus.
    windows: Vec<Window>,
    closed: Vec<Gui>,
    /// Browser pages live in processes of the host.
    isolated: bool,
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
    shadow: shadow::Shadow,
    /// Corners of the floating taskbar.
    bar_mask: Vec<(u8, u8)>,
    icons: apps::Icons,
    /// Scratch of [`Desktop::compose`]: what windows paint over anyway.
    holes: Vec<Rect>,
    /// Scratch copy of a browser canvas, shared by the windows.
    scratch: Vec<u8>,
    /// Scratch for the pixels behind the corners.
    corners: Vec<(usize, [u8; 3])>,
    workspace: usize,
    fullscreen: Option<u32>,
    /// The leader was pressed.
    leader: bool,
    popup: Option<Popup>,
    /// Reboot and power off are offered.
    power: bool,
    super_held: bool,
    /// Super went down and nothing else happened yet: a tap opens the launcher.
    super_tap: bool,
    /// Milliseconds from the host, and the last browser layout while dragging.
    now: u64,
    /// The panel is opening since then; 0 until the clock is next read.
    anim: Option<u64>,
    /// The window that is opening, and since when.
    opening: Option<(u32, u64)>,
    wallpaper: wallpaper::Cache,
    relaid: u64,
    hold: bool,
    /// Coverage of the large logo, shown on an empty desktop.
    mark: (i32, i32, Vec<u8>),
    /// Text of `desktop.conf`, edited by the settings window.
    config_text: String,
    executable: fn(&str) -> bool,
    /// Messages and when they go away.
    notices: Vec<(String, u64)>,
    clipboard: String,
    /// The terminal window with selected text.
    selection: Option<u32>,
    /// The last press on a terminal: when, where and how many in a row.
    click: (u64, u32, (usize, usize), u8),
    /// The bar or menu item under the pointer.
    hover: Option<Rect>,
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// The subtle rim of a window; the focused one only a little clearer. Depth
/// comes from the shadow.
fn window_edge(theme: &config::Theme, focused: bool) -> Color {
    ui::blend(theme.surface, theme.text, if focused { 4 } else { 2 })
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
            isolated: false,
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
            bar_mask: Vec::new(),
            icons: apps::Icons::default(),
            holes: Vec::new(),
            shadow: shadow::Shadow::default(),
            config,
            corners: Vec::new(),
            scratch: Vec::new(),
            workspace: 0,
            fullscreen: None,
            leader: false,
            popup: None,
            power: false,
            super_held: false,
            super_tap: false,
            now: 0,
            anim: None,
            opening: None,
            wallpaper: Default::default(),
            relaid: 0,
            hold: false,
            mark: logo_shape::coverage(4),
            config_text: String::new(),
            executable: |_| true,
            notices: Vec::new(),
            clipboard: String::new(),
            selection: None,
            click: (0, 0, (0, 0), 0),
            hover: None,
        };
        desktop.damage_all();
        desktop
    }

    pub fn set_config(&mut self, config: Config) {
        self.config = config;
        self.wallpaper.1.clear();
        self.mask = damage::corner_mask(self.config.radius, self.config.border);
        self.shadow = shadow::Shadow::new(self.config.radius);
        self.bar_mask = damage::corner_mask(self.bar_radius(), 1);
        for w in &mut self.windows {
            match &mut w.content {
                Content::Browser(gui) => {
                    gui.set_light(self.config.light);
                    w.dirty = true;
                }
                Content::Page(_) => {
                    let light = remote::Request::Light(self.config.light);
                    self.actions.push(Action::Page(w.id, light));
                }
                _ => {}
            }
        }
        self.arrange();
    }

    /// The host's monotonic clock: paces layouts while resizing and expires
    /// notifications.
    pub fn tick(&mut self, ms: u64) {
        self.now = ms;
        let next = |start: u64| match start {
            0 => Some(ms.max(1)),
            s if ms >= s + ANIM_MS => None,
            s => Some(s),
        };
        if let Some(start) = self.anim {
            self.damage(shadow::reach(self.popup_rect()));
            self.anim = next(start);
            self.damage(shadow::reach(self.popup_rect()));
        }
        if let Some((id, start)) = self.opening {
            self.damage_opening(id);
            self.opening = next(start).map(|s| (id, s));
        }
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
                let tick = gui.tick(loader);
                window.dirty |= tick.redrawn;
                all.redrawn |= tick.redrawn;
                all.next = all.next.into_iter().chain(tick.next).min();
            }
        }
        all
    }

    /// Milliseconds until [`Desktop::tick`] has something to do.
    pub fn pending_ms(&self) -> Option<u64> {
        if self.anim.is_some() || self.opening.is_some() {
            return Some(16);
        }
        let layout = self.hold.then(|| self.relaid + RELAYOUT_MS);
        let notice = self.notices.iter().map(|n| n.1).min();
        let next = layout.into_iter().chain(notice).min()?;
        Some(next.saturating_sub(self.now).max(1))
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

    fn bar_radius(&self) -> i32 {
        match self.config.radius {
            0 => 0,
            r => r + 8,
        }
    }

    /// The screen without the bars (and the margin of a floating one).
    fn area(&self) -> Rect {
        let mut area = self.screen();
        for (r, bar, taskbar) in self.bars() {
            let h = r.h + if taskbar { FLOAT } else { 0 };
            area.h -= h;
            if bar.top {
                area.y += h;
            }
        }
        area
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

    /// Whether the keyboard goes untouched to the program of a terminal.
    pub fn raw_keys(&self) -> bool {
        self.popup.is_none()
            && !self.leader
            && self.focused().is_some_and(
                |i| matches!(&self.windows[i].content, Content::Terminal(t) if !t.exited),
            )
    }

    /// Whether Ctrl plus this control byte is a shortcut of the desktop.
    pub fn binds_ctrl(&self, byte: u8) -> bool {
        byte == self.config.leader || self.config.keys.iter().any(|k| k.1 == Chord::Ctrl(byte))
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
        // Pages whose window changed size since they were last told.
        let border = self.config.border;
        for w in self.windows.iter_mut().filter(|_| !self.hold) {
            if let Content::Page(page) = &mut w.content
                && page.ended.is_none()
            {
                let size = page_size(content_rect(w.rect, border));
                if page.size != size {
                    page.size = size;
                    let resize = Event::Resize(size.0, size.1);
                    let request = remote::Request::Event(resize);
                    self.actions.push(Action::Page(w.id, request));
                }
            }
        }
        core::mem::take(&mut self.actions)
    }

    /// Browser windows opened from now on have no page here: the host runs
    /// each one in a process ([`Action::Page`]), so none can stop the desktop.
    pub fn isolate_pages(&mut self) {
        self.isolated = true;
    }

    /// The page of window `id` changed: `read` copies from the shared buffer
    /// (at an offset) into the window's picture.
    pub fn page_update(
        &mut self,
        id: u32,
        update: &remote::Update,
        read: &mut dyn FnMut(usize, &mut [u8]) -> bool,
    ) {
        let (border, screen) = (self.config.border, self.screen());
        let fill = self.config.theme.background;
        let Some(w) = self.windows.iter_mut().find(|w| w.id == id) else {
            return;
        };
        let Content::Page(page) = &mut w.content else {
            return;
        };
        (page.url, page.typing) = (update.url.clone(), update.typing);
        // The page may write again once this is read.
        self.actions.push(Action::Page(id, remote::Request::Ack));
        let hover = if update.link {
            Hover::Link
        } else {
            Hover::Nothing
        };
        w.shown = Some((hover, String::new()));
        let titled = w.title != update.title;
        if titled {
            w.title.clone_from(&update.title);
        }
        let outer = w.rect;
        let (width, height) = (update.width, update.height);
        if w.canvas
            .as_ref()
            .is_none_or(|c| (c.width as i32, c.height as i32) != (width, height))
        {
            w.canvas = Canvas::new(width, height, fill).ok();
        }
        let content = content_rect(outer, border);
        if let Some(canvas) = &mut w.canvas {
            let bounds = Rect {
                x: 0,
                y: 0,
                w: width,
                h: height,
            };
            for r in &update.rects {
                let Some(r) = damage::intersect(*r, bounds) else {
                    continue;
                };
                for range in remote::rows(canvas.width, r) {
                    let at = range.start;
                    if !read(at, &mut canvas.pixels[range]) {
                        return;
                    }
                }
                let shown = Rect {
                    x: content.x + r.x,
                    y: content.y + r.y,
                    ..r
                };
                if let Some(d) = damage::intersect(shown, content) {
                    damage::add(&mut self.damage, screen, d);
                }
            }
        }
        if titled {
            self.damage(title_rect(outer, border));
            self.damage_bars();
        }
    }

    /// The browser of window `id` quit.
    pub fn page_closed(&mut self, id: u32) {
        if let Some(i) = self.windows.iter().position(|w| w.id == id) {
            self.close(i);
        }
    }

    /// The page process of window `id` is gone: the window stays, and says so.
    pub fn page_ended(&mut self, id: u32, message: &str) {
        if let Some(w) = self.window_mut(id)
            && let Content::Page(page) = &mut w.content
        {
            page.ended = Some(String::from(message));
            w.canvas = None;
            let rect = w.rect;
            self.damage(rect);
        }
    }

    /// Pixels still to rise for something opening since `start`, easing out.
    fn rise(&self, start: u64) -> i32 {
        let left = match start {
            0 => ANIM_MS,
            s => ANIM_MS.saturating_sub(self.now.saturating_sub(s)),
        };
        (RISE * left * left / (ANIM_MS * ANIM_MS)) as i32
    }

    /// Everywhere the opening window can be on its way up.
    fn damage_opening(&mut self, id: u32) {
        if let Some(w) = self.windows.iter().find(|w| w.id == id) {
            let mut r = shadow::reach(w.rect);
            r.h += RISE as i32;
            self.damage(r);
        }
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
        self.opening = self.config.animations.then_some((id, 0));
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
        if self.isolated {
            return self.open_page(rect, address);
        }
        let c = content_rect(rect, self.config.border);
        let mut gui = Gui::new(c.w, c.h, address, loader);
        // The hosts report when the button comes up.
        gui.releases = true;
        gui.set_light(self.config.light);
        self.add("Navegador", rect, Content::Browser(Box::new(gui)))
    }

    fn open_page(&mut self, rect: Rect, address: &str) -> u32 {
        let page = Remote {
            size: (0, 0),
            url: String::from(address),
            typing: false,
            ended: None,
        };
        let id = self.add("Navegador", rect, Content::Page(page));
        // The size the window got once it was arranged.
        let border = self.config.border;
        if let Some(w) = self.windows.iter_mut().find(|w| w.id == id)
            && let Content::Page(page) = &mut w.content
        {
            page.size = page_size(content_rect(w.rect, border));
            let open = remote::Request::Open {
                width: page.size.0,
                height: page.size.1,
                light: self.config.light,
                address: String::from(address),
            };
            self.actions.push(Action::Page(id, open));
        }
        id
    }

    /// Opens a terminal window and asks the host for its shell.
    pub fn open_terminal(&mut self) -> u32 {
        let b = self.config.border;
        let rect = self.cascade(
            72 * CELL_W + 2 * TERM_PAD + 2 * b,
            24 * CELL_H + 2 * TERM_PAD + TITLE_H + 2 * b,
        );
        // `arrange` sets the real size.
        let id = self.add(
            "Terminal",
            rect,
            Content::Terminal(Box::new(Terminal::new(72, 24))),
        );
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
            if !t.reply.is_empty() {
                let reply = core::mem::take(&mut t.reply);
                self.actions.push(Action::Write(id, reply));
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
            Content::Page(_) => self.actions.push(Action::ClosePage(w.id)),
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
        // Its pixels were freed: draw them again.
        w.dirty |= w.minimized;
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
            self.damage(shadow::reach(rect));
        }
        self.restyle(self.windows.len() - 1);
        self.damage_bars();
    }

    fn minimize(&mut self, id: u32) {
        // A page in another process only sends what changes: keep its pixels.
        if let Some(w) = self.window_mut(id)
            && !matches!(w.content, Content::Page(_))
        {
            (w.canvas, w.shown) = (None, None);
        }
        self.scratch = Vec::new();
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
        let cell = d.popup_cells()[1].1;
        click(&mut d, cell.x + 10, cell.y + 10);
        assert!(d.popup.is_none());
        assert_eq!(d.take_actions(), [Action::SpawnShell(1)]);
        // A click on the focused window's button minimises it.
        click_item(&mut d, BarItem::Window(1));
        assert!(d.stack().is_empty());
        click_item(&mut d, BarItem::Window(1));
        assert_eq!(d.stack().len(), 1);
        let button = d
            .bar_items()
            .into_iter()
            .find(|i| i.1 == BarItem::Window(1));
        let at = button.unwrap().0;
        d.handle(Input::MiddlePress(at.x + 5, at.y + 5), &mut Pages);
        assert_eq!(d.window_count(), 0);
        click_item(&mut d, BarItem::Exit);
        // Past the four tiles to the first button that leaves.
        for _ in 0..4 {
            d.handle(Input::Key(Key::Tab), &mut Pages);
        }
        for _ in 0..2 {
            d.handle(Input::Key(Key::Enter), &mut Pages);
        }
        assert_eq!(d.take_actions(), [Action::Hangup(1), Action::Exit]);
    }

    /// Plays the host of an isolated desktop, the page running right here.
    fn host(d: &mut Desktop, page: &mut Option<remote::Page>) -> Vec<Action> {
        let mut inbox = remote::Inbox::default();
        let mut others = Vec::new();
        loop {
            for action in d.take_actions() {
                let Action::Page(_, request) = &action else {
                    others.push(action);
                    continue;
                };
                inbox.push(&request.encode());
                let body = inbox.take().unwrap().unwrap();
                match remote::Request::decode(&body).unwrap() {
                    remote::Request::Open {
                        width,
                        height,
                        light,
                        address,
                    } => {
                        let new = remote::Page::new(width, height, light, &address, &mut Pages);
                        *page = Some(new);
                    }
                    request => assert!(page.as_mut().unwrap().request(request, &mut Pages)),
                }
            }
            let Some(page) = page else {
                return others;
            };
            let Some(update) = page.update() else {
                return others;
            };
            inbox.push(&remote::Reply::Update(update).encode());
            let body = inbox.take().unwrap().unwrap();
            let Some(remote::Reply::Update(update)) = remote::Reply::decode(&body) else {
                panic!("not an update");
            };
            let pixels = page.pixels();
            d.page_update(1, &update, &mut |at, out| {
                out.copy_from_slice(&pixels[at..at + out.len()]);
                true
            });
        }
    }

    #[test]
    fn a_page_in_another_process_looks_the_same() {
        let mut here = Desktop::new(1024, 768);
        let mut there = Desktop::new(1024, 768);
        there.isolate_pages();
        let mut page = None;
        assert_eq!(here.open_browser(HOME, &mut Pages), 1);
        assert_eq!(there.open_browser(HOME, &mut Pages), 1);
        host(&mut there, &mut page);
        // A second window halves the first one: the page is told to resize.
        for input in [
            Input::Ctrl(1),
            Input::Key(Key::Enter),
            Input::Move(100, 300),
            Input::Wheel(2),
        ] {
            for d in [&mut here, &mut there] {
                d.handle(input.clone(), &mut Pages);
            }
            host(&mut there, &mut page);
        }
        for d in [&mut here, &mut there] {
            d.tick(10_000);
            d.tick(20_000);
        }
        host(&mut there, &mut page);
        // The local page is drawn, and named, by `frame`.
        here.frame();
        there.frame();
        assert_eq!(there.windows[0].title, here.windows[0].title);
        assert!(there.frame == here.frame);
        // Closing only asks: nothing waits for the page.
        there.close(0);
        assert_eq!(there.take_actions(), [Action::ClosePage(1)]);
    }

    #[test]
    fn a_page_that_ends_leaves_a_closable_window() {
        let mut d = Desktop::new(1024, 768);
        d.isolate_pages();
        d.open_browser(HOME, &mut Pages);
        d.take_actions();
        d.page_ended(1, "La página se ha detenido");
        d.handle(Input::Key(Key::Down), &mut Pages);
        d.frame();
        assert!(d.take_actions().is_empty());
        d.page_closed(1);
        assert_eq!(d.window_count(), 0);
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
        for key in [Key::Char('l'), Key::Enter, Key::Interrupt] {
            d.handle(Input::Key(key), &mut Pages);
        }
        d.handle(Input::Bytes(b"\x1b[D".to_vec()), &mut Pages);
        d.terminal_output(id, b"\x1b[5n");
        assert_eq!(
            d.take_actions(),
            [
                Action::SpawnShell(id),
                Action::Write(id, b"l".to_vec()),
                Action::Write(id, b"\r".to_vec()),
                Action::Interrupt(id),
                Action::Write(id, b"\x1b[D".to_vec()),
                Action::Write(id, b"\x1b[0n".to_vec())
            ]
        );
    }

    #[test]
    fn dock_icons_keep_clear_of_the_workspaces() {
        let mut d = Desktop::new(1024, 768);
        d.set_clock("10:24 UTC");
        d.set_stats(Some(23), Some(41));
        for _ in 0..12 {
            d.open_terminal();
        }
        let items = d.bar_items();
        for (i, a) in items.iter().enumerate() {
            for b in &items[i + 1..] {
                assert_eq!(damage::intersect(a.0, b.0), None, "{:?} {:?}", a.1, b.1);
            }
        }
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
