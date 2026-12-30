//! One window: its content, how it is kept up to date and drawn.

use super::*;
use crate::config::Theme;
use crate::terminal::{self, Cell, Shape};

pub(crate) enum Content {
    /// Boxed: the browser state is about 1 KiB, a terminal much less.
    Browser(Box<Gui>),
    /// A browser whose page is another process's ([`crate::remote`]).
    Page(Remote),
    Terminal(Box<Terminal>),
    Files(Files),
    Settings(Settings),
}

/// What the desktop knows of such a page.
pub(crate) struct Remote {
    /// The size last asked of it.
    pub(crate) size: (i32, i32),
    pub(crate) url: String,
    /// A text field has the keyboard.
    pub(crate) typing: bool,
    /// Why there is no page any more.
    pub(crate) ended: Option<String>,
}

/// The size a page is given for window content `r`: the browser has a minimum.
pub(crate) fn page_size(r: Rect) -> (i32, i32) {
    (r.w.clamp(200, 4096), r.h.clamp(150, 4096))
}

pub(crate) struct Window {
    pub(crate) id: u32,
    pub(crate) title: String,
    /// Outer rectangle (border, title bar and content) as laid out.
    pub(crate) rect: Rect,
    /// Where it sits when it floats.
    pub(crate) float_rect: Rect,
    pub(crate) workspace: usize,
    pub(crate) floating: bool,
    pub(crate) minimized: bool,
    pub(crate) content: Content,
    /// Browser content. Terminals are drawn straight into the screen.
    pub(crate) canvas: Option<Canvas>,
    /// Terminal rows and cursor as they are on screen.
    pub(crate) rows: Vec<Vec<Cell>>,
    pub(crate) cursor: Option<(usize, usize, Shape)>,
    pub(crate) dirty: bool,
    /// Lines last drawn by a file or settings window.
    pub(crate) list: Vec<Line>,
    /// Browser state last drawn (hover and status line).
    pub(crate) shown: Option<(Hover, String)>,
}

pub(crate) fn content_rect(window: Rect, border: i32) -> Rect {
    Rect {
        x: window.x + border,
        y: window.y + border + TITLE_H,
        w: (window.w - 2 * border).max(1),
        h: (window.h - 2 * border - TITLE_H).max(1),
    }
}

/// The close (`from_right` 0) or minimize (1) box of a title bar.
pub(crate) fn title_box(window: Rect, border: i32, from_right: i32) -> Rect {
    Rect {
        x: window.x + window.w - border - 4 - (from_right + 1) * TITLE_H,
        y: window.y + border,
        w: TITLE_H,
        h: TITLE_H,
    }
}

pub(crate) fn title_rect(window: Rect, border: i32) -> Rect {
    Rect {
        h: TITLE_H + border,
        ..window
    }
}

/// Browser resizes never load anything.
pub(crate) struct NoLoader;

impl Loader for NoLoader {
    fn load(&mut self, _: &str) -> Result<Vec<u8>, String> {
        Err(String::new())
    }
    fn fetch(&mut self, _: &str, _: Option<&Post>) -> Result<Fetched, String> {
        Err(String::new())
    }
}

impl Window {
    /// The application icon, for the title bar and the taskbar.
    pub(crate) fn icon(&self) -> &'static icons::Icon {
        match self.content {
            Content::Browser(_) | Content::Page(_) => &icons::BROWSER,
            Content::Terminal(_) => &icons::TERMINAL,
            Content::Files(_) => &icons::FOLDER,
            Content::Settings(_) => &icons::GEAR,
        }
    }

    pub(crate) fn app(&self) -> apps::App {
        match self.content {
            Content::Browser(_) | Content::Page(_) => apps::App::Browser,
            Content::Terminal(_) => apps::App::Terminal,
            Content::Files(_) => apps::App::Files,
            Content::Settings(_) => apps::App::Settings,
        }
    }

    /// Makes the content fit `rect`.
    pub(crate) fn resize(&mut self, border: i32, relayout: bool) {
        let r = content_rect(self.rect, border);
        match &mut self.content {
            Content::Files(_) | Content::Settings(_) => self.dirty = true,
            Content::Browser(gui) if relayout => {
                // The browser has a minimum size of its own.
                if gui.size() != page_size(r) {
                    gui.handle(Event::Resize(r.w, r.h), &mut NoLoader);
                    self.dirty = true;
                }
            }
            // `take_actions` tells a page in another process.
            Content::Browser(_) | Content::Page(_) => {}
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
    pub(crate) fn update(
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
                let title = iron_browser_core::text::document_title(gui.browser.dom());
                let title = if title.is_empty() {
                    gui.browser.url.clone()
                } else {
                    title
                };
                if self.title != title {
                    self.title = title;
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
            // `page_update` brought its pixels.
            Content::Page(_) => {}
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
                let cursor = selected.map(|row| (0, row, Shape::Block));
                if list != self.list || cursor != self.cursor {
                    damage::add(damage, screen, r);
                }
                (self.list, self.cursor) = (list, cursor);
            }
            Content::Terminal(t) => {
                if !t.title.is_empty() && self.title != t.title {
                    self.title = t.title.clone();
                    damage::add(damage, screen, title_bar);
                }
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
                    let old = self.rows.get(i).map_or(&[][..], Vec::as_slice);
                    let new = rows.get(i).map_or(&[][..], Vec::as_slice);
                    if old != new {
                        let same = old.iter().zip(new).take_while(|(a, b)| a == b).count();
                        // One cell back: a wide character starts there.
                        let same = same.saturating_sub(1);
                        add(cell(same, i, old.len().max(new.len()) - same));
                    }
                }
                if self.cursor != cursor {
                    for (col, row, _) in [self.cursor, cursor].into_iter().flatten() {
                        add(cell(col, row, 2));
                    }
                }
                self.rows = rows;
                self.cursor = cursor;
            }
        }
    }

    /// Where line `i` of a list starts, below the top of the content, and
    /// how tall it is.
    pub(crate) fn line_box(&self, i: usize) -> (i32, i32) {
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
    pub(crate) fn line_at(&self, y: i32) -> Option<usize> {
        (0..self.list.len()).find(|&i| {
            let (top, h) = self.line_box(i);
            y >= top && y < top + h
        })
    }

    /// The lines of a file or settings window, inside `cr`.
    pub(crate) fn draw_list(&self, c: &mut Canvas, inside: Rect, cr: Rect, cfg: &Config) {
        let theme = &cfg.theme;
        let left = cr.x + GAP_L;
        let right = cr.x + cr.w - GAP_L;
        let grouped = |l: &Line| {
            matches!(
                l.mark,
                Mark::Row(_) | Mark::Swatch(_) | Mark::Switch(_) | Mark::Stepper
            )
        };
        let card = ui::blend(theme.surface, theme.text, 1);
        for (i, line) in self.list.iter().enumerate() {
            let (top, height) = self.line_box(i);
            // Rows that follow each other share one rounded card.
            if grouped(line) && (i == 0 || !grouped(&self.list[i - 1])) {
                let rows = self.list[i..].iter().take_while(|l| grouped(l)).count() as i32;
                let group = Rect {
                    x: cr.x + GAP_M,
                    y: cr.y + top,
                    w: cr.w - GAP_L,
                    h: rows * LIST_ROW,
                };
                if damage::intersect(group, inside).is_some() {
                    ui::round(c, group, cfg.radius, card, card);
                }
            }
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
            let chosen = self.cursor.is_some_and(|(_, at, _)| at == i);
            if chosen {
                ui::row(c, row, cfg.radius, theme, State::Selected);
            }
            let (color, bold) = match line.mark {
                Mark::Title => (theme.text, true),
                Mark::Heading => (theme.accent, true),
                Mark::Help => (theme.muted, false),
                _ => (theme.text, false),
            };
            let mut x = left;
            if line.mark == Mark::Toolbar {
                let tools = [
                    &icons::BACK,
                    &icons::NEW_FOLDER,
                    &icons::RENAME,
                    &icons::TRASH,
                ];
                for (n, icon) in tools.into_iter().enumerate() {
                    let at = Rect {
                        x: row.x + n as i32 * TOOL_W,
                        w: TOOL_W - GAP_S,
                        ..row
                    };
                    ui::round(c, at, 8, card, card);
                    let pad = (at.w - icons::SIZE) / 2;
                    let y = at.y + (at.h - icons::SIZE) / 2;
                    icons::draw(c, inside, icon, at.x + pad, y, theme.text);
                }
                let at = row.x + 4 * TOOL_W + GAP_M;
                let prompt = ui::fit(&line.text, right - at, false);
                ui::text(c, at, row.y, LIST_ROW, &prompt, theme.accent, false);
                continue;
            }
            if line.mark == Mark::Stepper {
                let text = ui::fit(&line.text, right - left - 112, false);
                ui::text(c, left, row.y, LIST_ROW, &text, theme.text, false);
                for (from_right, sign) in [(24, "+"), (88, "−")] {
                    let at = Rect {
                        x: right - from_right,
                        y: row.y + (LIST_ROW - 24) / 2,
                        w: 24,
                        h: 24,
                    };
                    let fill = ui::blend(theme.surface, theme.text, 3);
                    ui::round(c, at, 12, fill, fill);
                    let x = at.x + (at.w - ui::width(sign, true)) / 2;
                    ui::text(c, x, at.y, at.h, sign, theme.text, true);
                }
                let x = right - 44 - ui::width(&line.value, false) / 2;
                ui::text(c, x, row.y, LIST_ROW, &line.value, theme.text, false);
                continue;
            }
            if let Mark::Row(Some(icon)) = line.mark {
                let y = row.y + (LIST_ROW - icons::SIZE) / 2;
                icons::draw(c, inside, icon, x, y, theme.accent);
                x += icons::SIZE + GAP_M;
            }
            // Values end at the right edge; labels get the rest.
            let value = ui::fit(&line.value, (right - left) / 2, false);
            let value_w = ui::width(&value, false);
            // With nothing typed, a swatch ends where the other controls do.
            let swatch_x = right - if value.is_empty() { GAP_L } else { SWATCH_X };
            let room = match line.mark {
                _ if line.value.is_empty()
                    && !matches!(line.mark, Mark::Switch(_) | Mark::Swatch(_)) =>
                {
                    right - x
                }
                Mark::Swatch(_) => swatch_x - GAP_M - x,
                Mark::Switch(_) => right - ui::SWITCH_W - GAP_M - x,
                _ => right - value_w - GAP_L - x,
            };
            let text = ui::fit(&line.text, room, bold);
            ui::text(c, x, row.y, LIST_ROW, &text, color, bold);
            let switch = right - ui::SWITCH_W;
            if let Mark::Switch(on) = line.mark {
                ui::switch(c, switch, row.y + (LIST_ROW - ui::SWITCH_H) / 2, on, theme);
                continue;
            }
            if let Mark::Swatch(swatch) = line.mark {
                let at = Rect {
                    x: swatch_x,
                    y: row.y + (LIST_ROW - GAP_L) / 2,
                    w: GAP_L,
                    h: GAP_L,
                };
                let ring = if chosen { theme.text } else { theme.muted };
                ui::round(c, at, GAP_S, swatch, ring);
            }
            ui::text(c, right - value_w, row.y, LIST_ROW, &value, color, false);
        }
    }

    /// Draws the window into `c`, touching only `clip`.
    pub(crate) fn draw(&self, c: &mut Canvas, clip: Rect, cfg: &Config, focused: bool) {
        let (r, b, theme) = (self.rect, cfg.border, &cfg.theme);
        let edge = window_edge(theme, focused);
        for e in edges(r, b) {
            damage::fill(c, clip, e, edge);
        }
        let bar = Rect {
            x: r.x + b,
            y: r.y + b,
            w: r.w - 2 * b,
            h: TITLE_H,
        };
        // The header is one surface with the content.
        damage::fill(c, clip, bar, theme.surface);
        let fg = if focused { theme.text } else { theme.muted };
        if damage::intersect(bar, clip).is_some() {
            let side = 2 * TITLE_H + GAP_M;
            let title = ui::fit(&self.title, r.w - 2 * side, focused);
            let x = r.x + (r.w - ui::width(&title, focused)) / 2;
            ui::text(c, x, bar.y, TITLE_H, &title, fg, focused);
            for (i, icon) in [&icons::CLOSE, &icons::MINIMIZE].into_iter().enumerate() {
                let at = title_box(r, b, i as i32);
                let circle = Rect {
                    x: at.x + (at.w - 24) / 2,
                    y: at.y + (at.h - 24) / 2,
                    w: 24,
                    h: 24,
                };
                let fill = ui::blend(theme.surface, theme.text, if focused { 2 } else { 1 });
                ui::round(c, circle, 12, fill, fill);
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
        if let Content::Page(page) = &self.content {
            let message = page.ended.as_deref().unwrap_or("Cargando la página…");
            ui::text(c, cr.x + 16, cr.y + 8, 24, message, theme.text, false);
            c.paint(&[DisplayItem::ClipEnd]);
            return;
        }
        if matches!(self.content, Content::Files(_) | Content::Settings(_)) {
            self.draw_list(c, inside, cr, cfg);
            c.paint(&[DisplayItem::ClipEnd]);
            return;
        }
        self.draw_cells(c, inside, cr, theme);
        c.paint(&[DisplayItem::ClipEnd]);
    }

    /// The terminal grid: backgrounds, text and cursor.
    fn draw_cells(&self, c: &mut Canvas, inside: Rect, cr: Rect, theme: &Theme) {
        let paper = theme.surface;
        let light = u32::from(paper.r) + u32::from(paper.g) + u32::from(paper.b) > 384;
        let colour = |v: u32, default: Color| {
            let hex = |v: u32| Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
            let n = v & 0xff_ffff;
            match v >> 24 {
                1 if n < 16 => hex(if light { LIGHT } else { DARK }[n as usize]),
                1 if n < 232 => {
                    let level = |k: u32| if k == 0 { 0 } else { 55 + 40 * k };
                    let n = n - 16;
                    hex(level(n / 36) << 16 | level(n / 6 % 6) << 8 | level(n % 6))
                }
                1 => hex((8 + 10 * (n - 232)) * 0x01_01_01),
                2 => hex(n),
                _ => default,
            }
        };
        for (y, row) in self.rows.iter().enumerate() {
            let top = cr.y + TERM_PAD + y as i32 * CELL_H;
            if top >= inside.y + inside.h || top + CELL_H <= inside.y {
                continue;
            }
            // Backgrounds first: a wide glyph spills into its second cell.
            let mut looks = Vec::with_capacity(row.len());
            for (x, cell) in row.iter().enumerate() {
                let s = cell.style;
                let mut fg = colour(s.fg, theme.text);
                let mut bg = colour(s.bg, paper);
                if s.flags & terminal::REVERSE != 0 {
                    (fg, bg) = (bg, fg);
                }
                if s.flags & terminal::DIM != 0 {
                    fg = ui::blend(fg, bg, 6);
                }
                if s.flags & terminal::SELECTED != 0 {
                    bg = ui::blend(paper, theme.accent, 5);
                    fg = theme.text;
                }
                if self.cursor == Some((x, y, Shape::Block)) {
                    (fg, bg) = (paper, theme.accent);
                }
                looks.push(fg);
                if bg != paper {
                    let at = Rect {
                        x: cr.x + TERM_PAD + x as i32 * CELL_W,
                        y: top,
                        w: CELL_W,
                        h: CELL_H,
                    };
                    damage::fill(c, inside, at, bg);
                }
            }
            let mut glyph = String::new();
            for (x, (cell, &fg)) in row.iter().zip(&looks).enumerate() {
                let left = cr.x + TERM_PAD + x as i32 * CELL_W;
                let flags = cell.style.flags;
                if flags & terminal::UNDERLINE != 0 {
                    let line = Rect {
                        x: left,
                        y: top + CELL_H - 3,
                        w: CELL_W,
                        h: 1,
                    };
                    damage::fill(c, inside, line, fg);
                }
                if let Some(part) = block(cell.ch) {
                    let part = Rect {
                        x: left + part.x,
                        y: top + part.y,
                        ..part
                    };
                    damage::fill(c, inside, part, fg);
                } else if cell.ch != ' ' && cell.ch != '\0' {
                    glyph.clear();
                    glyph.push(cell.ch);
                    if cell.mark != '\0' {
                        glyph.push(cell.mark);
                    }
                    ui::mono(c, left, top, &glyph, fg);
                    if flags & terminal::BOLD != 0 {
                        ui::mono(c, left + 1, top, &glyph, fg);
                    }
                }
            }
        }
        if let Some((col, row, shape)) = self.cursor {
            let x = cr.x + TERM_PAD + col as i32 * CELL_W;
            let y = cr.y + TERM_PAD + row as i32 * CELL_H;
            let (x, y, w, h) = match shape {
                Shape::Block => return,
                Shape::Underline => (x, y + CELL_H - 3, CELL_W, 2),
                Shape::Bar => (x, y, 2, CELL_H),
            };
            damage::fill(c, inside, Rect { x, y, w, h }, theme.accent);
        }
    }
}

/// The part of a cell a block element covers. They are filled instead of taken
/// from the font so that drawings made of blocks have no gaps.
fn block(ch: char) -> Option<Rect> {
    let n = ch as i32;
    let (y, w, h) = match ch {
        '▀' => (0, CELL_W, CELL_H / 2),
        '▁'..='█' => {
            let h = CELL_H * (n - 0x2580) / 8;
            (CELL_H - h, CELL_W, h)
        }
        '▉'..='▏' => (0, (CELL_W * (0x2590 - n) / 8).max(1), CELL_H),
        _ => return None,
    };
    Some(Rect { x: 0, y, w, h })
}

/// The 16 named colours on a dark and on a light background.
const DARK: [u32; 16] = [
    0x3b4252, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xc8ccd4, 0x6b7386,
    0xef8b93, 0xb1d99a, 0xf0d399, 0x83c3f7, 0xd799ea, 0x7ccfd9, 0xf2f4f8,
];
const LIGHT: [u32; 16] = [
    0x2e3440, 0xc0353f, 0x3f7d2c, 0x946200, 0x2463c4, 0x8e3fb0, 0x0f7c8a, 0x6b7080, 0x4c5266,
    0xd1454f, 0x4d9438, 0xa87300, 0x3478dc, 0xa34ec7, 0x14909f, 0x8b909c,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_fill_their_cells() {
        let size = |ch| block(ch).map(|r| (r.y, r.w, r.h));
        assert_eq!(size('█'), Some((0, CELL_W, CELL_H)));
        let (top, bottom) = (block('▀').unwrap(), block('▄').unwrap());
        assert_eq!((top.h, bottom.y + bottom.h), (bottom.y, CELL_H));
        assert_eq!(size('▏').map(|s| s.1), Some((CELL_W / 8).max(1)));
        assert_eq!(size('a'), None);
    }
}
