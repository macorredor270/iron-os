//! The settings window: a list of the common keys of `desktop.conf`. Each
//! change edits the text of the file, so comments and unknown keys stay.

use crate::config;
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

/// Section, key, kind and default.
const ROWS: &[(&str, &str, Kind, &str)] = &[
    ("escritorio", "barra", BARS, "tareas"),
    ("escritorio", "hueco", Kind::Number(0, 64), "8"),
    ("escritorio", "radio", Kind::Number(0, 24), "8"),
    ("tema", "fondo", Kind::Text, "#0F1115"),
    ("tema", "degradado", Kind::Text, "no"),
    ("tema", "superficie", Kind::Text, "#171A21"),
    ("tema", "acento", Kind::Text, "#FF7A1A"),
    ("tema", "texto", Kind::Text, "#d7dae0"),
    ("tema", "apagado", Kind::Text, "#8b909a"),
    ("atajos", "terminal", Kind::Text, "super+enter, enter"),
    ("atajos", "cerrar", Kind::Text, "super+q, q"),
    ("atajos", "lanzador", Kind::Text, "super+d, d"),
    ("atajos", "archivos", Kind::Text, "super+e, e"),
    ("atajos", "ajustes", Kind::Text, "super+,, ,"),
    ("atajos", "copiar", Kind::Text, "super+c, c"),
    ("atajos", "pegar", Kind::Text, "super+v, v"),
    ("atajos", "pantalla_completa", Kind::Text, "super+f, f"),
    ("atajos", "flotante", Kind::Text, "super+espacio, espacio"),
];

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
        let (section, key, _, default) = ROWS[row];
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
    pub fn click(&mut self, line: usize, text: &str) -> Option<String> {
        let index = self.first + line.checked_sub(HEADER)?;
        if index >= ROWS.len() {
            return None;
        }
        if index == self.selected {
            return self.key(Key::Enter, text);
        }
        (self.selected, self.typed) = (index, None);
        None
    }

    pub fn view(&mut self, rows: usize, text: &str) -> (Vec<String>, Option<usize>) {
        let visible = rows.saturating_sub(HEADER).max(1);
        self.first = self.first.min(self.selected);
        self.first = self.first.max((self.selected + 1).saturating_sub(visible));
        let help = if self.message.is_empty() {
            "Intro cambia · + y - en números"
        } else {
            &self.message
        };
        let mut out = alloc::vec![String::from(help)];
        for row in (self.first..ROWS.len()).take(visible) {
            let value = match &self.typed {
                Some(typed) if row == self.selected => format!("{typed}_"),
                _ => Self::value(text, row),
            };
            out.push(format!("{:<18}{value}", ROWS[row].1));
        }
        (out, Some(self.selected - self.first + HEADER))
    }
}
