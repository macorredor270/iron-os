//! Keyboard, pointer and clipboard.

use super::*;
use iron_browser_core::tabs::Shortcut;

impl Desktop {
    pub(crate) fn copy(&mut self) {
        let Some(i) = self.focused() else {
            return;
        };
        let w = &self.windows[i];
        let text = match &w.content {
            Content::Browser(gui) => Some(gui.browser.url.clone()),
            Content::Page(page) => Some(page.url.clone()),
            Content::Files(f) => f.selection(),
            Content::Terminal(t) => Some(t.selected_text()),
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

    pub(crate) fn paste(&mut self, loader: &mut dyn Loader) {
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
                let bytes = t.paste(&text);
                t.scroll = 0;
                w.dirty = true;
                self.actions.push(Action::Write(id, bytes));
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
                self.type_page(i, &text, loader);
            }
            Content::Page(page) if page.typing => self.type_page(i, &text, loader),
            _ => {}
        }
    }

    fn type_page(&mut self, index: usize, text: &str, loader: &mut dyn Loader) {
        for c in text.chars().filter(|c| !c.is_control()).take(512) {
            self.browser_event(index, Event::Key(Key::Char(c)), loader);
        }
    }

    pub(crate) fn unselect(&mut self) {
        if let Some(id) = self.selection.take()
            && let Some(w) = self.window_mut(id)
            && let Content::Terminal(t) = &mut w.content
        {
            t.unselect();
            w.dirty = true;
        }
    }

    /// Keys for the terminal of window `i`.
    fn type_bytes(&mut self, i: usize, keys: &[u8]) {
        self.unselect();
        let w = &mut self.windows[i];
        let Content::Terminal(t) = &mut w.content else {
            return;
        };
        let page = t.rows as isize - 1;
        match keys {
            b"\x1b[5~" if !t.alternate() => t.scroll_by(page),
            b"\x1b[6~" if !t.alternate() => t.scroll_by(-page),
            _ if t.exited => return,
            _ => {
                t.scroll = 0;
                let bytes = t.encode(keys);
                self.actions.push(Action::Write(w.id, bytes));
            }
        }
        w.dirty = true;
    }

    /// The terminal cell of window rectangle `rect` under (x, y).
    pub(crate) fn cell_at(&self, rect: Rect, x: i32, y: i32) -> (usize, usize) {
        let c = content_rect(rect, self.config.border);
        (
            ((y - c.y - TERM_PAD) / CELL_H).max(0) as usize,
            ((x - c.x - TERM_PAD) / CELL_W).max(0) as usize,
        )
    }

    pub(crate) fn hover_at(&mut self, x: i32, y: i32) {
        let item = if self.popup.is_some() {
            self.popup_cells()
                .into_iter()
                .find(|c| contains(c.1, x, y))
                .map(|c| c.1)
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
                self.damage(r);
            }
            self.hover = item;
        }
    }

    pub(crate) fn run(&mut self, command: Command, loader: &mut dyn Loader) {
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

    pub(crate) fn shortcut(&mut self, chord: Chord, loader: &mut dyn Loader) {
        let found = self.config.keys.iter().find(|k| k.1 == chord).map(|k| k.0);
        if let Some(command) = found {
            self.run(command, loader);
        }
    }

    /// True between the master column and the stack.
    pub(crate) fn on_split(&self, x: i32, y: i32) -> bool {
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

    pub(crate) fn dragged(&mut self, x: i32, y: i32) {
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
                let Some(id) = self.selection else {
                    return;
                };
                if let Some(rect) = self.window_mut(id).map(|w| w.rect) {
                    let to = self.cell_at(rect, x, y);
                    if let Some(w) = self.window_mut(id)
                        && let Content::Terminal(t) = &mut w.content
                    {
                        t.select_to(to.0, to.1);
                        w.dirty = true;
                    }
                }
            }
            None => {}
        }
    }

    /// Changes the rectangle of floating window `id`.
    pub(crate) fn reshape(&mut self, id: u32, change: impl FnOnce(Rect) -> Rect) {
        let Some(w) = self.window_mut(id) else {
            return;
        };
        let old = w.rect;
        w.rect = change(old);
        w.float_rect = w.rect;
        let new = w.rect;
        if new != old {
            self.damage(shadow::reach(old));
            self.damage(shadow::reach(new));
        }
    }

    /// Super+drag: moves (or resizes) the window under the pointer from
    /// anywhere in it, floating it first.
    pub(crate) fn grab(&mut self, x: i32, y: i32, size: bool) -> bool {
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

    pub(crate) fn window_at(&self, x: i32, y: i32) -> Option<usize> {
        self.stack()
            .into_iter()
            .rev()
            .find(|&i| contains(self.windows[i].rect, x, y))
    }

    /// Sends a browser event to window `index`; closes it when the browser
    /// quits. Marks it dirty when what it shows changed.
    pub(crate) fn browser_event(&mut self, index: usize, ev: Event, loader: &mut dyn Loader) {
        let w = &mut self.windows[index];
        if let Content::Page(page) = &w.content {
            if page.ended.is_none() {
                let request = remote::Request::Event(ev);
                self.actions.push(Action::Page(w.id, request));
            }
            return;
        }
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
        // Anything done while Super is down makes it a modifier, not a tap.
        if matches!(
            input,
            Input::Key(_)
                | Input::Chord(..)
                | Input::Bytes(_)
                | Input::Ctrl(_)
                | Input::Press(..)
                | Input::RightPress(..)
        ) {
            self.super_tap = false;
        }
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
                let hit = self.popup_cells().into_iter().find(|c| contains(c.1, x, y));
                if let Some(popup) = &mut self.popup {
                    if !contains(r, x, y) {
                        return self.close_popup();
                    }
                    let choice = hit.and_then(|c| popup.click(c.0));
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
                        let tool = (x - c.x - GAP_M) / TOOL_W;
                        let request = match line {
                            Some(1) if x >= c.x + GAP_M => files.tool(tool as usize),
                            _ => line.and_then(|n| files.click(n)),
                        };
                        w.dirty = true;
                        return self.files_request(id, request, loader);
                    }
                    if let Content::Settings(s) = &mut w.content {
                        let from_right = c.x + c.w - GAP_L - x;
                        let step = match from_right {
                            0..28 => Some('+'),
                            68..96 => Some('-'),
                            _ => None,
                        };
                        let text = line.and_then(|n| s.click(n, step, &self.config_text));
                        w.dirty = true;
                        return self.save_config(text);
                    }
                    if matches!(w.content, Content::Terminal(_)) {
                        let at = self.cell_at(rect, x, y);
                        let (when, win, place, n) = self.click;
                        let again = (win, place) == (id, at) && self.now - when < 400;
                        let clicks = if again { n % 3 + 1 } else { 1 };
                        self.click = (self.now, id, at, clicks);
                        if let Some(w) = self.window_mut(id)
                            && let Content::Terminal(t) = &mut w.content
                        {
                            t.select(at.0, at.1, clicks);
                            w.dirty = true;
                            self.selection = Some(id);
                            // A word or a line stays as it is.
                            self.drag = (clicks == 1).then_some(Drag::Select);
                        }
                        return;
                    }
                    self.browser_event(i, Event::Click(x - c.x, y - c.y), loader);
                }
            }
            Input::Release(..) => {
                let dragged = self.drag.take().is_some();
                if let Some(i) = self.focused() {
                    self.browser_event(i, Event::Release, loader);
                }
                // Lay out what was waiting for the end of the drag, even
                // if something else ended it first.
                if core::mem::take(&mut self.hold) || dragged {
                    for i in self.stack() {
                        self.windows[i].resize(border, true);
                    }
                }
            }
            Input::MiddlePress(x, y) => {
                self.pointer = (x, y);
                if self.popup.is_some() {
                    return;
                }
                if self.bars().iter().any(|b| contains(b.0, x, y)) {
                    let item = self.bar_items().into_iter().find(|i| contains(i.0, x, y));
                    if let Some((_, BarItem::Window(id), _)) = item
                        && let Some(i) = self.windows.iter().position(|w| w.id == id)
                    {
                        self.close(i);
                    }
                } else if let Some(i) = self.window_at(x, y) {
                    let c = content_rect(self.windows[i].rect, border);
                    if contains(c, x, y) {
                        self.browser_event(i, Event::Middle(x - c.x, y - c.y), loader);
                    }
                }
            }
            Input::Super(held) => {
                if held {
                    self.super_tap |= !self.super_held;
                } else if core::mem::take(&mut self.super_tap) {
                    self.run(Command::Launcher, loader);
                }
                self.super_held = held;
            }
            Input::RightPress(x, y) => {
                self.pointer = (x, y);
                if self.super_held && self.popup.is_none() {
                    self.grab(x, y, true);
                } else if self.popup.is_none()
                    && let Some(i) = self.window_at(x, y)
                {
                    let c = content_rect(self.windows[i].rect, border);
                    if contains(c, x, y) {
                        self.browser_event(i, Event::Context(x - c.x, y - c.y), loader);
                    }
                }
            }
            Input::Wheel(n) => {
                let (x, y) = self.pointer;
                let Some(i) = self.window_at(x, y) else {
                    return;
                };
                match &mut self.windows[i].content {
                    // A full screen program scrolls with its arrow keys.
                    Content::Terminal(t) if t.alternate() => {
                        let key: &[u8] = if n < 0 { b"\x1b[A" } else { b"\x1b[B" };
                        let keys = key.repeat(n.unsigned_abs().min(8) as usize * 3);
                        return self.type_bytes(i, &keys);
                    }
                    Content::Terminal(t) => t.scroll_by(-(n as isize) * 3),
                    Content::Files(f) => f.scroll(n as isize * 3),
                    Content::Settings(s) => s.scroll(n as isize),
                    Content::Browser(_) | Content::Page(_) => {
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
                    if self.raw_keys()
                        && let Some(i) = self.focused()
                    {
                        let mut keys = alloc::vec![0x1b];
                        keys.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                        return self.type_bytes(i, &keys);
                    }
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
                    let chord = Chord::Ctrl(byte);
                    // What the desktop does not use is the browser's.
                    let letter = char::from(byte.wrapping_add(b'a' - 1));
                    if self.config.keys.iter().any(|k| k.1 == chord) {
                        self.shortcut(chord, loader);
                    } else if let Some(i) = self.focused()
                        && let Some(s) = Shortcut::with_ctrl(letter, false)
                    {
                        self.browser_event(i, Event::Shortcut(s), loader);
                    }
                }
            }
            Input::Bytes(bytes) => {
                if let Some(i) = self.focused() {
                    self.type_bytes(i, &bytes);
                }
            }
            Input::Key(key) => {
                if core::mem::take(&mut self.leader) {
                    match key {
                        Key::Enter => self.shortcut(Chord::After('\r'), loader),
                        Key::Char(c) => self.shortcut(Chord::After(c), loader),
                        _ => {}
                    }
                } else if self.popup.is_some() {
                    let before = self.popup_rect();
                    let Some(popup) = &mut self.popup else {
                        return;
                    };
                    if key == Key::Escape {
                        self.close_popup();
                    } else {
                        let choice = popup.key(key);
                        // A search can shrink the panel: clear where it was.
                        self.damage(shadow::reach(before));
                        self.chosen(choice, loader);
                    }
                } else {
                    self.key(key, loader);
                }
            }
        }
    }

    pub(crate) fn key(&mut self, key: Key, loader: &mut dyn Loader) {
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
            Content::Browser(_) | Content::Page(_) => {
                self.browser_event(i, Event::Key(key), loader);
            }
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
                let mut utf8 = [0; 4];
                let keys: &[u8] = match key {
                    Key::Char(c) => c.encode_utf8(&mut utf8).as_bytes(),
                    Key::Enter => b"\r",
                    Key::Tab => b"\t",
                    Key::BackTab => b"\x1b[Z",
                    Key::Backspace => b"\x7f",
                    Key::Escape => b"\x1b",
                    Key::Up => b"\x1b[A",
                    Key::Down => b"\x1b[B",
                    Key::Home => b"\x1b[H",
                    Key::End => b"\x1b[F",
                    Key::PageUp => b"\x1b[5~",
                    Key::PageDown => b"\x1b[6~",
                    Key::Interrupt => {
                        if !t.exited {
                            self.actions.push(Action::Interrupt(id));
                        }
                        return;
                    }
                };
                self.type_bytes(i, keys);
            }
        }
    }
}
