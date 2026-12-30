//! The file manager: a list of the entries of one folder.

use crate::icons;
use crate::ui::{Line, Mark};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::{DirEntry, Key};

/// What the host or the desktop must do for the file manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Open(String),
    /// Send the entries of a folder with [`Files::chunk`].
    List(String),
    MakeDir(String),
    Rename(String, String),
    /// Path and whether it is a folder (only empty ones are removed).
    Remove(String, bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Mode {
    Browse,
    NewFolder(String),
    Rename(String),
    Delete,
}

pub struct Files {
    /// Ends in `/`.
    pub path: String,
    entries: Vec<DirEntry>,
    selected: usize,
    first: usize,
    mode: Mode,
    message: String,
    loading: bool,
}

fn picture(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ["png", "jpg", "jpeg", "gif", "webp", "avif", "svg"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
    })
}

/// A bound on memory; no real folder is meant to reach it.
const MAX_ENTRIES: usize = 200_000;

/// Lines above the list: folder and help or prompt.
pub const HEADER: usize = 2;

impl Files {
    /// An empty view of `path`; ask for its entries with [`Files::reload`].
    pub fn new(path: &str) -> Self {
        Files {
            path: String::from(path),
            entries: Vec::new(),
            selected: 0,
            first: 0,
            mode: Mode::Browse,
            message: String::new(),
            loading: false,
        }
    }

    /// Starts reading the folder again.
    pub fn reload(&mut self) -> Request {
        self.message.clear();
        self.entries.clear();
        self.loading = true;
        Request::List(self.path.clone())
    }

    /// Entries of `path` as the host reads them; `None` if it cannot.
    /// `false` when no more are wanted.
    pub fn chunk(&mut self, path: &str, entries: Option<Vec<DirEntry>>, done: bool) -> bool {
        if !self.loading || path != self.path {
            return false;
        }
        match entries {
            Some(list) => self
                .entries
                .extend(list.into_iter().filter(|e| e.name != "." && e.name != "..")),
            None => self.message = String::from("No se puede leer esta carpeta"),
        }
        let full = self.entries.len() >= MAX_ENTRIES;
        if full {
            self.message = String::from("Carpeta muy grande: lista incompleta");
        }
        if done || full {
            self.loading = false;
            self.entries
                .sort_unstable_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
            self.selected = self.selected.min(self.entries.len().saturating_sub(1));
        }
        self.loading
    }

    pub fn report(&mut self, error: &str) {
        self.message = String::from(error);
    }

    fn selected_path(&self) -> Option<(String, bool)> {
        self.entries
            .get(self.selected)
            .map(|e| (format!("{}{}", self.path, e.name), e.dir))
    }

    fn go(&mut self, path: String) -> Request {
        self.path = path;
        (self.selected, self.first) = (0, 0);
        self.reload()
    }

    fn activate(&mut self) -> Option<Request> {
        let (path, dir) = self.selected_path()?;
        if dir {
            Some(self.go(path + "/"))
        } else {
            Some(Request::Open(path))
        }
    }

    /// A click on toolbar button `n`: back, new folder, rename, delete.
    pub fn tool(&mut self, n: usize) -> Option<Request> {
        // Delete again confirms; any other button drops what was asked.
        if self.mode == Mode::Delete && n == 3 {
            return self.key(Key::Char('s'));
        }
        self.mode = Mode::Browse;
        let key = [
            Key::Backspace,
            Key::Char('n'),
            Key::Char('r'),
            Key::Char('d'),
        ];
        self.key(*key.get(n)?)
    }

    /// A click on visible line `line`: selects, or opens the selected one.
    pub fn click(&mut self, line: usize) -> Option<Request> {
        let index = self.first + line.checked_sub(HEADER)?;
        if self.mode != Mode::Browse || index >= self.entries.len() {
            return None;
        }
        if index == self.selected {
            return self.activate();
        }
        self.selected = index;
        None
    }

    pub fn scroll(&mut self, by: isize) {
        let last = self.entries.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + by).clamp(0, last.max(0)) as usize;
    }

    /// Adds pasted text to the name being typed.
    pub fn paste(&mut self, text: &str) {
        if let Mode::NewFolder(name) | Mode::Rename(name) = &mut self.mode {
            for c in text.chars().filter(|c| !c.is_control() && *c != '/') {
                if name.len() < 200 {
                    name.push(c);
                }
            }
        }
    }

    /// Path of the selected entry.
    pub fn selection(&self) -> Option<String> {
        self.selected_path().map(|p| p.0)
    }

    pub fn key(&mut self, key: Key) -> Option<Request> {
        match &mut self.mode {
            Mode::NewFolder(name) | Mode::Rename(name) => {
                match key {
                    // A name stays inside this folder.
                    Key::Char(c) if c != '/' && name.len() < 200 => name.push(c),
                    Key::Backspace => {
                        name.pop();
                    }
                    Key::Escape => self.mode = Mode::Browse,
                    Key::Enter => {
                        let name = core::mem::take(name);
                        let rename = matches!(self.mode, Mode::Rename(_));
                        self.mode = Mode::Browse;
                        if matches!(name.as_str(), "" | "." | "..") {
                            return None;
                        }
                        let new = format!("{}{name}", self.path);
                        if !rename {
                            return Some(Request::MakeDir(new));
                        }
                        let (old, _) = self.selected_path()?;
                        return (old != new).then_some(Request::Rename(old, new));
                    }
                    _ => {}
                }
                return None;
            }
            // Anything but "s" keeps the file.
            Mode::Delete => {
                self.mode = Mode::Browse;
                if matches!(key, Key::Char('s' | 'S')) {
                    let (path, dir) = self.selected_path()?;
                    return Some(Request::Remove(path, dir));
                }
                return None;
            }
            Mode::Browse => {}
        }
        match key {
            Key::Up => self.scroll(-1),
            Key::Down => self.scroll(1),
            Key::PageUp => self.scroll(-10),
            Key::PageDown => self.scroll(10),
            Key::Enter => return self.activate(),
            Key::Backspace => {
                let trimmed = self.path.trim_end_matches('/');
                if let Some(at) = trimmed.rfind('/') {
                    let parent = String::from(&trimmed[..=at]);
                    return Some(self.go(parent));
                }
            }
            Key::Char('n') => self.mode = Mode::NewFolder(String::new()),
            Key::Char('r') => {
                if let Some(e) = self.entries.get(self.selected) {
                    self.mode = Mode::Rename(e.name.clone());
                }
            }
            Key::Char('d') if !self.entries.is_empty() => self.mode = Mode::Delete,
            Key::Char('g') => return Some(self.reload()),
            _ => {}
        }
        None
    }

    /// The lines of a window that holds `rows` of them and which one is
    /// selected. Only those are built, however long the list.
    pub fn view(&mut self, rows: usize) -> (Vec<Line>, Option<usize>) {
        let visible = rows.saturating_sub(HEADER).max(1);
        self.first = self.first.min(self.selected);
        self.first = self.first.max((self.selected + 1).saturating_sub(visible));
        let help = match &self.mode {
            Mode::NewFolder(name) => format!("Carpeta nueva: {name}_"),
            Mode::Rename(name) => format!("Nuevo nombre: {name}_"),
            Mode::Delete => format!(
                "¿Borrar {}? (s/n)",
                self.entries.get(self.selected).map_or("", |e| &e.name)
            ),
            Mode::Browse if self.loading => format!("Cargando… {}", self.entries.len()),
            Mode::Browse if !self.message.is_empty() => self.message.clone(),
            Mode::Browse => String::new(),
        };
        let mut out = alloc::vec![
            Line::new(self.path.clone(), Mark::Title),
            Line::new(help, Mark::Toolbar),
        ];
        out.extend(self.entries.iter().skip(self.first).take(visible).map(|e| {
            let icon = if e.dir {
                &icons::FOLDER
            } else if picture(&e.name) {
                &icons::IMAGE
            } else {
                &icons::TEXT
            };
            Line::new(e.name.clone(), Mark::Row(Some(icon)))
        }));
        let selected = (!self.entries.is_empty()).then(|| self.selected - self.first + HEADER);
        (out, selected)
    }
}
