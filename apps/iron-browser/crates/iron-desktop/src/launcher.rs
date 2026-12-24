//! The launcher and power popup.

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
        self.show_popup(Popup::new(entries, false));
    }

    pub(crate) fn open_power(&mut self) {
        let mut entries = alloc::vec![(String::from("Salir a la consola"), Choice::Exit)];
        if self.power {
            entries.push((String::from("Reiniciar"), Choice::Reboot));
            entries.push((String::from("Apagar"), Choice::PowerOff));
        }
        self.show_popup(Popup::new(entries, true));
    }

    pub(crate) fn popup_rect(&self) -> Rect {
        let rows = self.popup.as_ref().map_or(popup::ROWS, Popup::rows);
        let h = (rows as i32 + 1) * POPUP_ROW + GAP_L;
        Rect {
            x: (self.width - POPUP_W) / 2,
            y: (self.height - h) / 2,
            w: POPUP_W,
            h,
        }
    }

    pub(crate) fn show_popup(&mut self, popup: Popup) {
        self.close_menu();
        self.popup = Some(popup);
        self.damage(self.popup_rect());
    }

    pub(crate) fn close_popup(&mut self) {
        self.popup = None;
        self.damage(self.popup_rect());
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
}
