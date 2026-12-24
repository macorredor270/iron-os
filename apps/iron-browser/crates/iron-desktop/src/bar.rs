//! The bars and the main menu: layout, clicks and drawing.

use super::*;

impl Desktop {
    /// The enabled bars and where they are; bars on one edge stack.
    pub(crate) fn bars(&self) -> Vec<(Rect, &Bar, bool)> {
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
            // The taskbar floats, away from the edges.
            let pad = if taskbar { FLOAT } else { 0 };
            let y = if bar.top {
                top += bar.height + pad;
                top - bar.height
            } else {
                bottom += bar.height + pad;
                self.height - bottom
            };
            let rect = Rect {
                x: pad,
                y,
                w: self.width - 2 * pad,
                h: bar.height,
            };
            out.push((rect, bar, taskbar));
        }
        out
    }

    pub(crate) fn damage_bars(&mut self) {
        let rects: Vec<Rect> = self.bars().into_iter().map(|b| b.0).collect();
        for r in rects {
            self.damage(r);
        }
    }

    /// Changes what a module shows, repainting only that module unless
    /// its neighbours moved.
    pub(crate) fn relabel(&mut self, item: BarItem, change: impl FnOnce(&mut Self)) {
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

    /// The items of one group of modules, placed from x = 0; window buttons
    /// stop at `room` pixels.
    pub(crate) fn group(
        &self,
        modules: &[Module],
        bar: Rect,
        taskbar: bool,
        room: i32,
    ) -> (Vec<Item>, i32) {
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
                        push(&mut x, 30, BarItem::Workspace(n), label, 0);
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
                    let mark = icons::SIZE + GAP_M;
                    let room_for_title =
                        (each - boxes - mark - GAP_L - GAP_M - GAP_S).clamp(32, 144);
                    for w in list {
                        let label = ui::fit(&w.title, room_for_title, false).into_owned();
                        if x + button(&label) + mark + boxes > end {
                            break;
                        }
                        let gap = if taskbar { 0 } else { GAP_S };
                        push(
                            &mut x,
                            button(&label) + mark,
                            BarItem::Window(w.id),
                            label,
                            gap,
                        );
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
                    push(&mut x, 36, BarItem::Exit, String::new(), GAP_S);
                }
                Module::Cpu if self.cpu.is_some() => {
                    // Fixed width: the bar does not move with the value.
                    let label = format!("{}%", self.cpu.unwrap_or(0));
                    push(
                        &mut x,
                        button("100%") + icons::SIZE,
                        BarItem::Cpu,
                        label,
                        GAP_S,
                    );
                }
                Module::Memory if self.memory.is_some() => {
                    let label = format!("{}%", self.memory.unwrap_or(0));
                    push(
                        &mut x,
                        button("100%") + icons::SIZE,
                        BarItem::Memory,
                        label,
                        GAP_S,
                    );
                }
                // No data to show (see `Module`).
                Module::Clock | Module::Cpu | Module::Memory | Module::Network => {}
            }
        }
        (items, x)
    }

    pub(crate) fn bar_items(&self) -> Vec<Item> {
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
                rect.x + GAP_M,
                rect.x + ((rect.w - center.1) / 2).max(left.1 + GAP_L),
                rect.x + rect.w - right.1 - GAP_S,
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

    pub(crate) fn menu_rect(&self) -> Option<Rect> {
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

    pub(crate) fn close_menu(&mut self) {
        if let Some(r) = self.menu_rect() {
            self.damage(r);
            self.menu = None;
        }
    }

    /// A click on the menu or a bar; `false` when it was on neither.
    pub(crate) fn bar_click(&mut self, x: i32, y: i32, loader: &mut dyn Loader) -> bool {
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

    pub(crate) fn compose_bars(&mut self, clip: Rect) {
        let bars: Vec<(Rect, bool, bool)> = self
            .bars()
            .into_iter()
            .map(|b| (b.0, b.1.top, b.2))
            .collect();
        if !bars
            .iter()
            .any(|&(r, ..)| damage::intersect(shadow::reach(r), clip).is_some())
        {
            return;
        }
        let items = self.bar_items();
        let radius = self.bar_radius();
        let taskbar = self.bars().into_iter().find(|b| b.2).map(|b| b.0);
        let focused = self.focused().map(|i| self.windows[i].id);
        let theme = &self.config.theme;
        let c = &mut self.frame;
        for (r, top, floating) in bars {
            if floating {
                self.shadow.draw(c, clip, r);
                damage::save_corners(c, clip, r, radius, &mut self.corners);
                damage::fill(c, clip, r, theme.surface);
                for e in edges(r, 1) {
                    damage::fill(c, clip, e, ui::edge(theme));
                }
                damage::round_corners(c, r, &self.bar_mask, ui::edge(theme), &self.corners);
                continue;
            }
            damage::fill(c, clip, r, theme.surface);
            let y = if top { r.y + r.h - 1 } else { r.y };
            damage::fill(c, clip, Rect { y, h: 1, ..r }, ui::edge(theme));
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
            let fg = if minimized { theme.muted } else { theme.text };
            // One rounded item; in the taskbar it holds its two boxes too.
            let part = matches!(item, BarItem::Minimize(_) | BarItem::Close(_));
            let mut pill = Rect {
                y: r.y + 4,
                h: r.h - 8,
                ..r
            };
            if task.is_some() && taskbar.is_some_and(|t| contains(t, r.x, r.y)) {
                pill.w += 2 * TASK_BOX;
            }
            let state = match (active, self.hover == Some(r)) {
                (true, _) => State::Selected,
                (false, true) => State::Hover,
                _ => State::Rest,
            };
            let radius = self.config.radius;
            if part {
                if self.hover == Some(r) {
                    let fill = ui::blend(theme.surface, theme.text, 4);
                    ui::round(
                        c,
                        Rect {
                            y: pill.y,
                            h: pill.h,
                            ..r
                        },
                        RADIUS_S,
                        fill,
                        fill,
                    );
                }
            } else {
                // Open windows keep a faint back at rest.
                if task.is_some() && state == State::Rest {
                    let fill = ui::blend(theme.surface, theme.text, 1);
                    ui::round(c, pill, radius, fill, fill);
                }
                ui::back(c, pill, radius, theme, state);
                if let BarItem::Workspace(n) = item
                    && !active
                    && self.windows.iter().any(|w| w.workspace == n)
                {
                    let dot = Rect {
                        x: pill.x + (pill.w - GAP_S) / 2,
                        y: pill.y + pill.h - 3,
                        w: GAP_S,
                        h: 3,
                    };
                    damage::fill(c, clip, dot, theme.muted);
                }
                // Running and active indicators.
                if task.is_some() || active {
                    let w = if active { GAP_L } else { GAP_S };
                    let mark = Rect {
                        x: pill.x + (pill.w - w) / 2,
                        y: pill.y + pill.h - 3,
                        w,
                        h: 3,
                    };
                    let tint = if active { theme.accent } else { theme.muted };
                    damage::fill(c, clip, mark, tint);
                }
            }
            if item == BarItem::Menu {
                let y = r.y + (r.h - logo::HEIGHT as i32) / 2;
                c.draw_logo(r.x + GAP_M, y, theme.accent);
                continue;
            }
            // Window boxes show on the active item and under the pointer.
            if part && !active && self.hover != Some(r) {
                continue;
            }
            let glyph = match item {
                BarItem::Window(id) => self.windows.iter().find(|w| w.id == id).map(Window::icon),
                BarItem::Cpu => Some(&icons::CPU),
                BarItem::Memory => Some(&icons::MEMORY),
                _ => None,
            };
            if let Some(glyph) = glyph {
                let y = r.y + (r.h - icons::SIZE) / 2;
                let tint = if active { theme.accent } else { theme.muted };
                icons::draw(c, clip, glyph, r.x + GAP_M, y, tint);
                let x = r.x + GAP_M + icons::SIZE + GAP_M;
                ui::text(c, x, r.y, r.h, &label, fg, false);
                continue;
            }
            let icon = match item {
                BarItem::Exit => Some(&icons::POWER),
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

    pub(crate) fn compose_menu(&mut self, clip: Rect) {
        let Some(r) = self.menu_rect() else {
            return;
        };
        if damage::intersect(r, clip).is_none() {
            return;
        }
        let theme = &self.config.theme;
        let c = &mut self.frame;
        ui::card(c, r, self.config.radius, theme);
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
                ui::row(c, over, self.config.radius, theme, State::Hover);
            }
            let top = y - GAP_S + (MENU_ROW - icons::SIZE) / 2;
            icons::draw(c, clip, icon, r.x + GAP_L, top, theme.accent);
            let x = r.x + GAP_L + icons::SIZE + GAP_M;
            ui::text(c, x, y - GAP_S, MENU_ROW, label, theme.text, false);
        }
    }
}
