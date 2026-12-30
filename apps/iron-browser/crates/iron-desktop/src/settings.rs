//! The settings window: a list of the common keys of `desktop.conf`. Each
//! change edits the text of the file, so comments and unknown keys stay.

use crate::config;
use crate::ui::{Line, Mark};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::Key;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Enter goes to the next of these.
    Choice(&'static [&'static str]),
    /// `+` and `-`.
    Number(i32, i32),
    /// Typed.
    Text,
}

const BARS: Kind = Kind::Choice(&["tareas", "waybar", "ambas"]);

/// Section, key, kind, default and label.
const ROWS: &[(&str, &str, Kind, &str, &str)] = &[
    ("escritorio", "barra", BARS, "tareas", "Tipo de barra"),
    (
        "escritorio",
        "hueco",
        Kind::Number(0, 64),
        "8",
        "Hueco entre ventanas",
    ),
    (
        "escritorio",
        "radio",
        Kind::Number(0, 24),
        "8",
        "Radio de las esquinas",
    ),
    (
        "escritorio",
        "animaciones",
        Kind::Choice(&["si", "no"]),
        "si",
        "Animaciones",
    ),
    (
        "tema",
        "theme",
        Kind::Choice(&["dark", "light"]),
        "dark",
        "Tema claro",
    ),
    ("tema", "fondo", Kind::Text, "#0F1115", "Fondo"),
    ("tema", "degradado", Kind::Text, "#1D2233", "Degradado"),
    ("tema", "superficie", Kind::Text, "#171A21", "Superficie"),
    ("tema", "acento", Kind::Text, "#FF7A1A", "Acento"),
    ("tema", "texto", Kind::Text, "#d7dae0", "Texto"),
    ("tema", "apagado", Kind::Text, "#8b909a", "Texto atenuado"),
    (
        "atajos",
        "terminal",
        Kind::Text,
        "super+enter, enter",
        "Abrir terminal",
    ),
    (
        "atajos",
        "cerrar",
        Kind::Text,
        "super+q, q",
        "Cerrar ventana",
    ),
    ("atajos", "lanzador", Kind::Text, "super+d, d", "Lanzador"),
    ("atajos", "archivos", Kind::Text, "super+e, e", "Archivos"),
    ("atajos", "ajustes", Kind::Text, "super+,, ,", "Ajustes"),
    ("atajos", "copiar", Kind::Text, "super+c, c", "Copiar"),
    ("atajos", "pegar", Kind::Text, "super+v, v", "Pegar"),
    (
        "atajos",
        "pantalla_completa",
        Kind::Text,
        "super+f, f",
        "Pantalla completa",
    ),
    (
        "atajos",
        "flotante",
        Kind::Text,
        "super+espacio, espacio",
        "Ventana flotante",
    ),
];

/// Number of groups.
pub const HEADINGS: usize = GROUPS.len();

/// First row of each group.
const GROUPS: [(usize, &str); 4] = [
    (0, "Barra"),
    (1, "Ventanas"),
    (4, "Colores"),
    (11, "Atajos"),
];

/// What the list shows: a heading or the row with that index.
fn layout() -> impl Iterator<Item = Result<usize, &'static str>> {
    (0..ROWS.len()).flat_map(|row| {
        let heading = GROUPS.iter().find(|g| g.0 == row).map(|g| Err(g.1));
        heading.into_iter().chain([Ok(row)])
    })
}

/// The bindings of `value` as a person reads them. A bare key only works
/// after the leader, so it is shown only when there is nothing else.
fn shortcut(value: &str) -> String {
    let all = config::split_list(value);
    let chords = all
        .iter()
        .filter(|c| c.contains('+') || c.starts_with("ctrl-"));
    let mut shown: Vec<&str> = chords.copied().collect();
    if shown.is_empty() {
        shown.extend(all.first());
    }
    let names: Vec<String> = shown
        .iter()
        .map(|chord| {
            let parts: Vec<String> = chord
                .split(['+', '-'])
                .map(|key| match key {
                    "enter" => String::from("Intro"),
                    "," => String::from("coma"),
                    "." => String::from("punto"),
                    "shift" => String::from("Mayús"),
                    key => {
                        let mut c = key.chars();
                        let first = c.next().map(|f| f.to_uppercase());
                        first.into_iter().flatten().chain(c).collect()
                    }
                })
                .collect();
            parts.join(" + ")
        })
        .collect();
    names.join(" o ")
}

/// Lines above the list.
pub const HEADER: usize = 1;

#[derive(Default)]
pub struct Settings {
    selected: usize,
    first: usize,
    typed: Option<String>,
    message: String,
}

impl Settings {
    fn value(text: &str, row: usize) -> String {
        let (section, key, _, default, _) = ROWS[row];
        String::from(config::get(text, section, key).unwrap_or(default))
    }

    /// The new file text, if the key changed something.
    fn change(&mut self, text: &str, value: &str) -> Option<String> {
        let (section, key, ..) = ROWS[self.selected];
        if !config::valid(section, key, value) {
            self.message = String::from("Valor no válido");
            return None;
        }
        self.message.clear();
        Some(config::set_value(text, section, key, value))
    }

    pub fn key(&mut self, key: Key, text: &str) -> Option<String> {
        if let Some(typed) = &mut self.typed {
            match key {
                Key::Char(c) if typed.len() < 100 => typed.push(c),
                Key::Backspace => {
                    typed.pop();
                }
                Key::Escape => self.typed = None,
                Key::Enter => {
                    let value = self.typed.take()?;
                    return self.change(text, value.trim());
                }
                _ => {}
            }
            return None;
        }
        let kind = ROWS[self.selected].2;
        let value = Self::value(text, self.selected);
        match (key, kind) {
            (Key::Up, _) => self.scroll(-1),
            (Key::Down, _) => self.scroll(1),
            (Key::Enter, Kind::Choice(all)) => {
                let at = all.iter().position(|v| *v == value);
                let next = all[at.map_or(0, |i| (i + 1) % all.len())];
                return self.change(text, next);
            }
            (Key::Char(c @ ('+' | '-')), Kind::Number(min, max)) => {
                let step = if c == '+' { 1 } else { -1 };
                let n = value.parse().unwrap_or(min).saturating_add(step);
                return self.change(text, &format!("{}", n.clamp(min, max)));
            }
            (Key::Enter, Kind::Text) => self.typed = Some(value),
            _ => {}
        }
        None
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(typed) = &mut self.typed {
            let room = 100usize.saturating_sub(typed.len());
            typed.extend(text.chars().filter(|c| !c.is_control()).take(room));
        }
    }

    pub fn scroll(&mut self, by: isize) {
        let last = ROWS.len() as isize - 1;
        self.selected = (self.selected as isize + by).clamp(0, last) as usize;
        self.typed = None;
    }

    /// A click selects; on the selected line it acts like Enter.
    pub fn click(&mut self, line: usize, step: Option<char>, text: &str) -> Option<String> {
        let at = self.first + line.checked_sub(HEADER)?;
        let index = layout().nth(at)?.ok()?;
        if let (Some(c), Kind::Number(..)) = (step, ROWS[index].2) {
            (self.selected, self.typed) = (index, None);
            return self.key(Key::Char(c), text);
        }
        if index == self.selected {
            return self.key(Key::Enter, text);
        }
        (self.selected, self.typed) = (index, None);
        None
    }

    pub fn view(&mut self, rows: usize, text: &str) -> (Vec<Line>, Option<usize>) {
        let visible = rows.saturating_sub(HEADER).max(1);
        let at = layout().position(|l| l == Ok(self.selected)).unwrap_or(0);
        // Keeps the heading of the first row in sight when it can.
        self.first = self.first.min(at.saturating_sub(1));
        self.first = self.first.max((at + 1).saturating_sub(visible));
        let help = if self.message.is_empty() {
            "Flechas: elegir · Intro: cambiar"
        } else {
            &self.message
        };
        let mut out = alloc::vec![Line::new(help, Mark::Help)];
        let theme = config::Config::parse(text).theme;
        out.extend(layout().skip(self.first).take(visible).map(|l| match l {
            Err(heading) => Line::new(heading, Mark::Heading),
            Ok(row) => {
                let saved = Self::value(text, row);
                let (section, key, ..) = ROWS[row];
                let value = match &self.typed {
                    Some(typed) if row == self.selected => format!("{typed}_"),
                    _ if section == "atajos" => shortcut(&saved),
                    // A colour is its swatch, not its number.
                    _ if section == "tema" => String::new(),
                    _ => saved.clone(),
                };
                let color = match key {
                    "fondo" => Some(theme.background),
                    "degradado" => Some(theme.gradient.unwrap_or(theme.background)),
                    "superficie" => Some(theme.surface),
                    "acento" => Some(theme.accent),
                    "texto" => Some(theme.text),
                    "apagado" => Some(theme.muted),
                    _ => None,
                };
                let mark = match color {
                    _ if key == "theme" => Mark::Switch(saved == "light"),
                    _ if key == "animaciones" => Mark::Switch(saved != "no"),
                    _ if matches!(ROWS[row].2, Kind::Number(..)) => Mark::Stepper,
                    Some(color) => Mark::Swatch(color),
                    None => Mark::Row(None),
                };
                Line {
                    value,
                    ..Line::new(ROWS[row].4, mark)
                }
            }
        }));
        (out, Some(at - self.first + HEADER))
    }
}
