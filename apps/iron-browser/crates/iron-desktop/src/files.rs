//! The file manager: a list of the entries of one folder.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::{DirEntry, Key, Loader};

/// What the host or the desktop must do for the file manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Open(String),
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
}

/// Lines above the list: folder and help or prompt.
pub const HEADER: usize = 2;

impl Files {
    pub fn new(path: &str, loader: &mut dyn Loader) -> Self {
        let mut files = Files {
            path: String::from(path),
            entries: Vec::new(),
            selected: 0,
            first: 0,
            mode: Mode::Browse,
            message: String::new(),
        };
        files.reload(loader);
        files
    }

    /// Reads the folder again. The host stops listing very large folders, so
    /// this returns quickly.
    pub fn reload(&mut self, loader: &mut dyn Loader) {
        self.message.clear();
        match loader.list(&self.path) {
            Some(mut list) => {
                list.retain(|e| e.name != "." && e.name != "..");
                if list.len() > 4096 {
                    self.message = String::from("Carpeta muy grande: lista incompleta");
                }
                list.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
                self.entries = list;
            }
            None => {
                self.entries.clear();
                self.message = String::from("No se puede leer esta carpeta");
            }
        }
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
    }

    pub fn report(&mut self, error: &str) {
        self.message = String::from(error);
    }

    fn selected_path(&self) -> Option<(String, bool)> {
        self.entries
            .get(self.selected)
            .map(|e| (format!("{}{}", self.path, e.name), e.dir))
    }

    fn go(&mut self, path: String, loader: &mut dyn Loader) {
        self.path = path;
        (self.selected, self.first) = (0, 0);
        self.reload(loader);
    }

    fn activate(&mut self, loader: &mut dyn Loader) -> Option<Request> {
        let (path, dir) = self.selected_path()?;
        if dir {
            self.go(path + "/", loader);
            None
        } else {
            Some(Request::Open(path))
        }
    }

    /// A click on visible line `line`: selects, or opens the selected one.
    pub fn click(&mut self, line: usize, loader: &mut dyn Loader) -> Option<Request> {
        let index = self.first + line.checked_sub(HEADER)?;
        if self.mode != Mode::Browse || index >= self.entries.len() {
            return None;
        }
        if index == self.selected {
            return self.activate(loader);
        }
        self.selected = index;
        None
    }

    pub fn scroll(&mut self, by: isize) {
        let last = self.entries.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + by).clamp(0, last.max(0)) as usize;
    }

    pub fn key(&mut self, key: Key, loader: &mut dyn Loader) -> Option<Request> {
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
            Key::Enter => return self.activate(loader),
            Key::Backspace => {
                let trimmed = self.path.trim_end_matches('/');
                if let Some(at) = trimmed.rfind('/') {
                    let parent = String::from(&trimmed[..=at]);
                    self.go(parent, loader);
                }
            }
            Key::Char('n') => self.mode = Mode::NewFolder(String::new()),
            Key::Char('r') => {
                if let Some(e) = self.entries.get(self.selected) {
                    self.mode = Mode::Rename(e.name.clone());
                }
            }
            Key::Char('d') if !self.entries.is_empty() => self.mode = Mode::Delete,
            Key::Char('g') => self.reload(loader),
            _ => {}
        }
        None
    }

    /// The lines of a `cols` by `rows` window and which one is selected.
    /// Only those are built, however long the list.
    pub fn view(&mut self, cols: usize, rows: usize) -> (Vec<String>, Option<usize>) {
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
            Mode::Browse if !self.message.is_empty() => self.message.clone(),
            Mode::Browse => String::from("Intro abrir · n carpeta · r nombre · d borrar"),
        };
        let mut out = alloc::vec![self.path.clone(), help];
        out.extend(
            self.entries
                .iter()
                .skip(self.first)
                .take(visible)
                .map(|e| format!("{}{}", e.name, if e.dir { "/" } else { "" })),
        );
        for line in &mut out {
            if let Some((at, _)) = line.char_indices().nth(cols) {
                line.truncate(at);
            }
        }
        let selected = (!self.entries.is_empty()).then(|| self.selected - self.first + HEADER);
        (out, selected)
    }
}
