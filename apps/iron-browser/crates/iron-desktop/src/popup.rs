//! A small centred list: the application launcher and the power menu.

use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::Key;

/// Rows of the list shown at once.
pub const ROWS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Browser,
    Terminal,
    Files,
    Images,
    Settings,
    /// A program, by path.
    Run(String),
    Exit,
    Reboot,
    PowerOff,
}

pub struct Popup {
    entries: Vec<(String, Choice)>,
    filter: String,
    selected: usize,
    /// The power menu asks twice and has no filter.
    confirm: bool,
    asking: bool,
}

impl Popup {
    pub fn new(entries: Vec<(String, Choice)>, confirm: bool) -> Self {
        Popup {
            entries,
            filter: String::new(),
            selected: 0,
            confirm,
            asking: false,
        }
    }

    fn matches(&self) -> impl Iterator<Item = &(String, Choice)> {
        let filter = self.filter.to_lowercase();
        self.entries
            .iter()
            .filter(move |e| e.0.to_lowercase().contains(&filter))
    }

    fn first(&self) -> usize {
        (self.selected + 1).saturating_sub(ROWS)
    }

    /// The title line, the visible entries and the selected row.
    /// Lines the box holds: a menu that asks to confirm has no filter, so it
    /// is as tall as its entries.
    pub fn rows(&self) -> usize {
        if self.confirm {
            self.entries.len()
        } else {
            ROWS
        }
    }

    pub fn view(&self) -> (String, Vec<(String, Choice)>, usize) {
        let title = if self.asking {
            String::from("¿Seguro? Intro otra vez")
        } else if self.confirm {
            String::from("Salir")
        } else {
            alloc::format!("Buscar: {}_", self.filter)
        };
        let rows = self.matches().skip(self.first()).take(ROWS);
        let rows = rows.cloned().collect();
        (title, rows, self.selected - self.first())
    }

    fn choose(&mut self) -> Option<Choice> {
        let choice = self.matches().nth(self.selected)?.1.clone();
        if self.confirm && !self.asking {
            self.asking = true;
            return None;
        }
        Some(choice)
    }

    /// A click on visible row `row`.
    pub fn click(&mut self, row: usize) -> Option<Choice> {
        let index = self.first() + row;
        if index >= self.matches().count() {
            return None;
        }
        self.asking &= index == self.selected;
        self.selected = index;
        self.choose()
    }

    pub fn key(&mut self, key: Key) -> Option<Choice> {
        let count = self.matches().count();
        match key {
            Key::Enter => return self.choose(),
            Key::Up => self.selected = self.selected.saturating_sub(1),
            Key::Down | Key::Tab => {
                self.selected = (self.selected + 1).min(count.saturating_sub(1))
            }
            Key::Char(c) if !self.confirm && self.filter.len() < 64 => {
                self.filter.push(c);
                self.selected = 0;
            }
            Key::Backspace if !self.confirm => {
                self.filter.pop();
                self.selected = 0;
            }
            _ => return None,
        }
        self.asking = false;
        None
    }
}
