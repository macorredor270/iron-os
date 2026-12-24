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
            if !p.dir && plain(&p.name) && (self.executable)(&format!("{dir}/{}", p.name)) {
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

    pub(crate) fn open_power(&mut self) {
        self.show_popup(Popup::new(Vec::new(), self.power_entries()));
    }

    pub(crate) fn popup_rect(&self) -> Rect {
        let (w, h) = match &self.popup {
            Some(p) if !p.is_grid() => (300, (p.power().len() as i32 + 1) * POPUP_ROW + GAP_L),
            _ => (
                popup::COLS as i32 * APP_W + 2 * GAP_L,
                popup::ROWS as i32 * APP_H + APPS_TOP + 72,
            ),
        };
        Rect {
            x: (self.width - w) / 2,
            y: (self.height - h) / 2,
            w,
            h,
        }
    }

    /// Where each entry on screen is, by its index: what a click and the
    /// pointer hit, and where it is drawn.
    pub(crate) fn popup_cells(&self) -> Vec<(usize, Rect)> {
        let r = self.popup_rect();
        let Some(popup) = &self.popup else {
            return Vec::new();
        };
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
                x: r.x + GAP_L + col * APP_W,
                y: r.y + APPS_TOP + row * APP_H,
                w: APP_W,
                h: APP_H,
            };
            (first + i, cell)
        });
        let n = popup.power().len() as i32;
        let w = (r.w - 2 * GAP_L - (n - 1) * GAP_M) / n.max(1);
        let power = (0..n).map(|i| {
            let cell = Rect {
                x: r.x + GAP_L + i * (w + GAP_M),
                y: r.y + r.h - GAP_L - 36,
                w,
                h: 36,
            };
            (popup.apps_len() + i as usize, cell)
        });
        grid.chain(power).collect()
    }

    pub(crate) fn show_popup(&mut self, popup: Popup) {
        self.close_popup();
        self.popup = Some(popup);
        self.damage(shadow::reach(self.popup_rect()));
    }

    pub(crate) fn close_popup(&mut self) {
        if self.popup.is_some() {
            self.damage(shadow::reach(self.popup_rect()));
            self.popup = None;
            self.hover = None;
        }
    }

    pub(crate) fn chosen(&mut self, choice: Option<Choice>, loader: &mut dyn Loader) {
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

    pub(crate) fn compose_popup(&mut self, clip: Rect) {
        let r = self.popup_rect();
        if self.popup.is_none() || damage::intersect(shadow::reach(r), clip).is_none() {
            return;
        }
        let cells = self.popup_cells();
        let Some(popup) = &self.popup else {
            return;
        };
        let theme = &self.config.theme;
        let radius = self.config.radius;
        let c = &mut self.frame;
        self.shadow.draw(c, clip, r, &[]);
        ui::card(c, r, radius, theme);
        let grid = popup.is_grid();
        let ask = "¿Seguro? Intro otra vez";
        if grid {
            let field = Rect {
                x: r.x + GAP_L,
                y: r.y + GAP_L,
                w: r.w - 2 * GAP_L,
                h: 40,
            };
            let fill = ui::blend(theme.surface, theme.text, 1);
            ui::round(c, field, radius, fill, ui::edge(theme));
            let x = field.x + GAP_M + GAP_S;
            icons::draw(c, clip, &icons::SEARCH, x, field.y + 12, theme.muted);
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
                    y: field.y + 11,
                    w: 2,
                    h: field.h - 22,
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
                ui::back(c, cell, radius, theme, state);
                let tile = Rect {
                    x: cell.x + (cell.w - 48) / 2,
                    y: cell.y + GAP_M,
                    w: 48,
                    h: 48,
                };
                let fill = ui::blend(theme.surface, theme.text, 2);
                ui::round(c, tile, radius + 4, fill, ui::edge(theme));
                let icon = match choice {
                    Choice::Browser => &icons::BROWSER,
                    Choice::Files => &icons::FOLDER,
                    Choice::Images => &icons::IMAGE,
                    Choice::Settings => &icons::GEAR,
                    _ => &icons::TERMINAL,
                };
                let tint = if matches!(choice, Choice::Run(_)) {
                    theme.muted
                } else {
                    theme.accent
                };
                icons::draw_scaled(c, clip, icon, tile.x + 8, tile.y + 8, tint, 2);
                let label = ui::fit_px(label, cell.w - GAP_M, ui::TEXT_S);
                let x = cell.x + (cell.w - ui::width_px(&label, ui::TEXT_S)) / 2;
                ui::text_px(c, x, cell.y + 60, 24, &label, theme.text, ui::TEXT_S);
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
