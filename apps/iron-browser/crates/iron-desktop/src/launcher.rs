//! The launcher and the power menu.

use super::*;

impl Desktop {
    pub(crate) fn open_launcher(&mut self, loader: &mut dyn Loader) {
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
            // The browser is already there as an application.
            if !p.dir
                && p.name != "iron-browser"
                && plain(&p.name)
                && (self.executable)(&format!("{dir}/{}", p.name))
            {
                let path = format!("{dir}/{}", p.name);
                entries.push((p.name, Choice::Run(path)));
            }
        }
        let power = self.power_entries();
        self.show_popup(Popup::new(entries, power));
    }

    fn power_entries(&self) -> Vec<(String, Choice)> {
        let mut entries = alloc::vec![(String::from("Salir a la consola"), Choice::Exit)];
        if self.power {
            entries.push((String::from("Reiniciar"), Choice::Reboot));
            entries.push((String::from("Apagar"), Choice::PowerOff));
        }
        entries
    }

    /// The quick settings: leaving first, then what changes in place.
    pub(crate) fn open_power(&mut self) {
        // Tiles first, so nothing that leaves is ever preselected.
        let mut entries = alloc::vec![
            (String::from("Tema claro"), Choice::Theme),
            (String::from("Barra"), Choice::Bar),
            (String::from("Animaciones"), Choice::Animations),
            (String::from("Escritorios"), Choice::Overview),
        ];
        entries.extend(self.power_entries());
        self.show_popup(Popup::new(Vec::new(), entries));
    }

    pub(crate) fn open_overview(&mut self) {
        let cards = (0..WORKSPACES)
            .map(|n| (format!("Escritorio {}", n + 1), Choice::Workspace(n)))
            .collect();
        self.show_popup(Popup::new(Vec::new(), cards));
    }

    /// The size of an overview card: the screen, scaled.
    fn card_size(&self) -> (i32, i32) {
        let w = ((self.width - 6 * GAP_L) / WORKSPACES as i32).min(280);
        (w, w * self.height / self.width.max(1))
    }

    pub(crate) fn popup_rect(&self) -> Rect {
        let tall = |rows: i32| rows * APP_H + APPS_TOP + 72;
        let (w, h, most) = match &self.popup {
            Some(p) if p.is_panel() => (PANEL_W, PANEL_H, PANEL_H),
            Some(p) if p.is_overview() => {
                let (cw, ch) = self.card_size();
                let w = WORKSPACES as i32 * (cw + GAP_L) + GAP_L;
                let h = ch + POPUP_ROW + 2 * GAP_L;
                (w, h, h)
            }
            Some(p) if !p.is_grid() => {
                let h = (p.power().len() as i32 + 1) * POPUP_ROW + GAP_L;
                (300, h, h)
            }
            Some(p) => {
                let rows = p.apps_len().div_ceil(popup::COLS).clamp(1, popup::ROWS) as i32;
                let w = popup::COLS as i32 * APP_W + 2 * PANEL;
                (w, tall(rows), tall(popup::ROWS as i32))
            }
            None => (0, 0, 0),
        };
        let mut r = Rect {
            x: (self.width - w) / 2,
            // The top stays put while a search changes the height.
            y: (self.height - most) / 2,
            w,
            h,
        };
        // The quick settings hang from the status area, over the taskbar.
        if let Some(p) = &self.popup
            && !p.is_grid()
            && !p.is_overview()
        {
            let area = self.area();
            r.x = self.width - w - FLOAT;
            r.y = area.y + area.h - h - GAP_S;
        }
        // Opening: rises into place, easing out.
        if let Some(start) = self.anim {
            let left = match start {
                0 => ANIM_MS,
                s => ANIM_MS.saturating_sub(self.now.saturating_sub(s)),
            };
            r.y += (16 * left * left / (ANIM_MS * ANIM_MS)) as i32;
        }
        r
    }

    /// Where each entry on screen is, by its index: what a click and the
    /// pointer hit, and where it is drawn.
    pub(crate) fn popup_cells(&self) -> Vec<(usize, Rect)> {
        let r = self.popup_rect();
        let Some(popup) = &self.popup else {
            return Vec::new();
        };
        if popup.is_overview() {
            let (cw, ch) = self.card_size();
            return (0..WORKSPACES)
                .map(|i| {
                    let cell = Rect {
                        x: r.x + GAP_L + i as i32 * (cw + GAP_L),
                        y: r.y + GAP_L,
                        w: cw,
                        h: ch,
                    };
                    (i, cell)
                })
                .collect();
        }
        if popup.is_panel() {
            let n = popup.power().len() as i32 - TILES;
            let tile = (r.w - 2 * GAP_L - GAP_M) / 2;
            let tiles = (0..TILES).map(|i| Rect {
                x: r.x + GAP_L + i % 2 * (tile + GAP_M),
                y: r.y + GAP_L + i / 2 * (TILE_H + GAP_M),
                w: tile,
                h: TILE_H,
            });
            let width = n * ROUND + (n - 1) * PANEL;
            let power = (0..n).map(|i| Rect {
                x: r.x + (r.w - width) / 2 + i * (ROUND + PANEL),
                y: r.y + r.h - GAP_L - ROUND,
                w: ROUND,
                h: ROUND,
            });
            return tiles.chain(power).enumerate().collect();
        }
        if !popup.is_grid() {
            return (0..popup.power().len())
                .map(|i| {
                    let cell = Rect {
                        x: r.x + GAP_M,
                        y: r.y + GAP_M + (i as i32 + 1) * POPUP_ROW,
                        w: r.w - GAP_L,
                        h: POPUP_ROW,
                    };
                    (i, cell)
                })
                .collect();
        }
        let (first, apps) = popup.visible();
        let grid = (0..apps.len()).map(|i| {
            let (col, row) = ((i % popup::COLS) as i32, (i / popup::COLS) as i32);
            let cell = Rect {
                x: r.x + PANEL + col * APP_W,
                y: r.y + APPS_TOP + row * APP_H,
                w: APP_W,
                h: APP_H,
            };
            (first + i, cell)
        });
        let n = popup.power().len() as i32;
        let w = (r.w - 2 * PANEL - (n - 1) * GAP_M) / n.max(1);
        let power = (0..n).map(|i| {
            let cell = Rect {
                x: r.x + PANEL + i * (w + GAP_M),
                y: r.y + r.h - 20 - 36,
                w,
                h: 36,
            };
            (popup.apps_len() + i as usize, cell)
        });
        grid.chain(power).collect()
    }

    /// The quick settings: toggle tiles, load bars, the time and round
    /// buttons to leave.
    fn draw_panel(&mut self, clip: Rect, r: Rect, cells: Vec<(usize, Rect)>) {
        let Some(popup) = &self.popup else {
            return;
        };
        let theme = &self.config.theme;
        let radius = self.config.radius;
        let c = &mut self.frame;
        let off = ui::blend(theme.surface, theme.text, 1);
        for &(i, cell) in &cells {
            let (label, choice) = &popup.power()[i];
            let lit = i == popup.selected() || self.hover == Some(cell);
            let line = if lit { theme.accent } else { off };
            if (i as i32) < TILES {
                let (on, state) = match choice {
                    Choice::Theme if self.config.light => (true, "Activado"),
                    Choice::Animations if self.config.animations => (true, "Activadas"),
                    Choice::Theme => (false, "Desactivado"),
                    Choice::Animations => (false, "Desactivadas"),
                    Choice::Bar => match (self.config.taskbar_on, self.config.waybar_on) {
                        (true, true) => (false, "Ambas"),
                        (false, _) => (false, "Waybar"),
                        _ => (false, "Tareas"),
                    },
                    _ => (false, "Ver todos"),
                };
                let fill = if on {
                    ui::blend(theme.surface, theme.accent, 4)
                } else {
                    off
                };
                let line = if lit { theme.accent } else { fill };
                ui::round(c, cell, radius, fill, line);
                let x = cell.x + GAP_M + GAP_S;
                ui::text(c, x, cell.y + 8, 24, label, theme.text, true);
                ui::text(c, x, cell.y + 32, 24, state, theme.text, false);
                continue;
            }
            let fill = match choice {
                _ if i == popup.selected() && popup.asking() => theme.accent,
                _ => off,
            };
            ui::round(
                c,
                cell,
                cell.w / 2,
                fill,
                if lit { theme.accent } else { line },
            );
            let icon = match choice {
                Choice::Reboot => &icons::REBOOT,
                Choice::PowerOff => &icons::POWER,
                _ => &icons::EXIT,
            };
            let ink = if fill == theme.accent {
                theme.surface
            } else {
                theme.text
            };
            let pad = (cell.w - icons::SIZE) / 2;
            icons::draw(c, clip, icon, cell.x + pad, cell.y + pad, ink);
        }
        let mut y = r.y + GAP_L + 2 * TILE_H + GAP_M + GAP_L;
        for (name, value) in [("CPU", self.cpu), ("RAM", self.memory)] {
            let Some(value) = value else {
                continue;
            };
            ui::text(c, r.x + GAP_L, y, 24, name, theme.muted, false);
            let track = Rect {
                x: r.x + GAP_L + 48,
                y: y + 9,
                w: r.w - 2 * GAP_L - 96,
                h: 6,
            };
            ui::round(c, track, 3, off, off);
            let done = Rect {
                w: (track.w * i32::from(value) / 100).max(6),
                ..track
            };
            ui::round(c, done, 3, theme.accent, theme.accent);
            let text = format!("{value}%");
            let x = r.x + r.w - GAP_L - ui::width(&text, false);
            ui::text(c, x, y, 24, &text, theme.text, false);
            y += 24;
        }
        let asked = cells.get(popup.selected()).filter(|_| popup.asking());
        let (text, color) = match asked {
            Some(_) => ("Pulsa otra vez para confirmar", theme.accent),
            None => (self.clock.as_str(), theme.text),
        };
        let x = r.x + (r.w - ui::width(text, true)) / 2;
        ui::text(c, x, r.y + r.h - GAP_L - ROUND - 36, 28, text, color, true);
    }

    pub(crate) fn show_popup(&mut self, popup: Popup) {
        self.close_popup();
        self.popup = Some(popup);
        self.anim = self.config.animations.then_some(0);
        self.damage(shadow::reach(self.popup_rect()));
    }

    pub(crate) fn close_popup(&mut self) {
        if self.popup.is_some() {
            self.damage(shadow::reach(self.popup_rect()));
            self.popup = None;
            self.anim = None;
            self.hover = None;
        }
    }

    pub(crate) fn chosen(&mut self, choice: Option<Choice>, loader: &mut dyn Loader) {
        self.damage(self.popup_rect());
        let Some(choice) = choice else {
            return;
        };
        // Toggles change in place and leave the panel open.
        let toggle = match choice {
            Choice::Theme if self.config.light => Some(("tema", "theme", "dark")),
            Choice::Theme => Some(("tema", "theme", "light")),
            Choice::Animations if self.config.animations => {
                Some(("escritorio", "animaciones", "no"))
            }
            Choice::Animations => Some(("escritorio", "animaciones", "si")),
            Choice::Bar => Some(match (self.config.taskbar_on, self.config.waybar_on) {
                (true, true) => ("escritorio", "barra", "tareas"),
                (false, _) => ("escritorio", "barra", "ambas"),
                _ => ("escritorio", "barra", "waybar"),
            }),
            _ => None,
        };
        if let Some((section, key, value)) = toggle {
            let text = crate::config::set_value(&self.config_text, section, key, value);
            self.save_config(Some(text));
            self.invalidate();
            return;
        }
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
            Choice::Theme | Choice::Bar | Choice::Animations => {}
            Choice::Overview => self.open_overview(),
            Choice::Workspace(n) => self.switch(n),
        }
    }

    pub(crate) fn compose_popup(&mut self, clip: Rect) {
        let r = self.popup_rect();
        if self.popup.is_none() || damage::intersect(shadow::reach(r), clip).is_none() {
            return;
        }
        let cells = self.popup_cells();
        let card = self.card_size();
        let Some(popup) = &self.popup else {
            return;
        };
        let theme = &self.config.theme;
        let radius = self.config.radius;
        let c = &mut self.frame;
        self.shadow.draw(c, clip, r, &[]);
        ui::card(c, r, radius + 8, theme);
        if popup.is_overview() {
            let ch = card.1;
            let (sw, sh) = (self.width.max(1), self.height.max(1));
            for (n, cell) in cells {
                let on = n == popup.selected();
                let line = if on || self.hover == Some(cell) {
                    theme.accent
                } else {
                    ui::edge(theme)
                };
                let fill = ui::blend(theme.background, theme.text, 1);
                ui::round(c, cell, radius, fill, line);
                for w in &self.windows {
                    if w.workspace != n || w.minimized {
                        continue;
                    }
                    let small = Rect {
                        x: cell.x + w.rect.x * cell.w / sw,
                        y: cell.y + w.rect.y * ch / sh,
                        w: w.rect.w * cell.w / sw,
                        h: w.rect.h * ch / sh,
                    };
                    ui::round(c, small, 6, theme.surface, ui::edge(theme));
                    let size = 32.min(small.h - 4).min(small.w - 4);
                    if size > 8 {
                        let x = small.x + (small.w - size) / 2;
                        let y = small.y + (small.h - size) / 2;
                        self.icons.draw(c, x, y, size, w.app());
                    }
                }
                let label = &popup.power()[n].0;
                let color = if n == self.workspace {
                    theme.accent
                } else {
                    theme.text
                };
                let x = cell.x + (cell.w - ui::width(label, false)) / 2;
                ui::text(
                    c,
                    x,
                    cell.y + cell.h + GAP_S,
                    POPUP_ROW,
                    label,
                    color,
                    false,
                );
            }
            return;
        }
        if popup.is_panel() {
            return self.draw_panel(clip, r, cells);
        }
        let grid = popup.is_grid();
        let ask = "¿Seguro? Intro otra vez";
        if grid {
            let field = Rect {
                x: r.x + PANEL,
                y: r.y + PANEL,
                w: r.w - 2 * PANEL,
                h: 44,
            };
            let fill = ui::blend(theme.surface, theme.text, 1);
            ui::round(c, field, field.h / 2, fill, fill);
            let x = field.x + GAP_L;
            icons::draw(c, clip, &icons::SEARCH, x, field.y + 14, theme.muted);
            let x = x + icons::SIZE + GAP_M;
            let typed = popup.filter();
            let (text, color) = match typed {
                _ if popup.asking() => (ask, theme.accent),
                "" => ("Buscar aplicaciones", theme.muted),
                _ => (typed, theme.text),
            };
            let text = ui::fit(text, field.x + field.w - GAP_L - x, false);
            ui::text(c, x, field.y, field.h, &text, color, false);
            if !typed.is_empty() && !popup.asking() {
                let caret = Rect {
                    x: x + ui::width(&text, false) + 2,
                    y: field.y + 13,
                    w: 2,
                    h: field.h - 26,
                };
                damage::fill(c, clip, caret, theme.accent);
            }
        } else {
            let title = if popup.asking() { ask } else { "Salir" };
            ui::text(
                c,
                r.x + GAP_L,
                r.y + GAP_M,
                POPUP_ROW,
                title,
                theme.text,
                true,
            );
        }
        let (first, apps) = popup.visible();
        if grid && apps.is_empty() {
            let y = r.y + APPS_TOP;
            ui::text(
                c,
                r.x + GAP_L,
                y,
                APP_H,
                "Nada coincide",
                theme.muted,
                false,
            );
        }
        for (i, cell) in cells {
            let state = if i == popup.selected() {
                State::Selected
            } else if self.hover == Some(cell) {
                State::Hover
            } else {
                State::Rest
            };
            let app = i
                .checked_sub(first)
                .and_then(|k| apps.get(k))
                .filter(|_| grid && i < popup.apps_len());
            if let Some((label, choice)) = app {
                ui::back(c, cell, radius + 2, theme, state);
                let app = match choice {
                    Choice::Browser => apps::App::Browser,
                    Choice::Terminal => apps::App::Terminal,
                    Choice::Files => apps::App::Files,
                    Choice::Images => apps::App::Images,
                    Choice::Settings => apps::App::Settings,
                    _ => apps::App::Program,
                };
                let x = cell.x + (cell.w - APP_ICON) / 2;
                self.icons.draw(c, x, cell.y + 10, APP_ICON, app);
                let label = ui::fit_px(label, cell.w - GAP_M, ui::TEXT_S);
                let x = cell.x + (cell.w - ui::width_px(&label, ui::TEXT_S)) / 2;
                ui::text_px(c, x, cell.y + 80, 22, &label, theme.text, ui::TEXT_S);
                continue;
            }
            let Some((label, _)) = popup.power().get(i - popup.apps_len()) else {
                continue;
            };
            if grid && state == State::Rest {
                ui::round(c, cell, radius, theme.surface, ui::edge(theme));
            }
            ui::row(c, cell, radius, theme, state);
            let x = cell.x + (cell.w - ui::width(label, false)) / 2;
            ui::text(c, x, cell.y, cell.h, label, theme.text, false);
        }
    }
}
