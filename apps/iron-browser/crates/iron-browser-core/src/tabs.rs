//! What the tabs of a window share: history, bookmarks, closed tabs and the
//! theme; and the commands keys and menus give.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use iron_image::Image;

use crate::browser::Browser;

const MAX_VISITED: usize = 500;
const MAX_CLOSED: usize = 20;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// What the settings page changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub theme: Theme,
    /// The address of the home button.
    pub home: String,
    /// Zoom of new tabs, per cent.
    pub zoom: i32,
    /// Index into [`crate::settings::ENGINES`].
    pub engine: usize,
    /// Start at `home` and not at the start page.
    pub start_home: bool,
    pub keep_history: bool,
    /// (name, address) of the tiles of the start page.
    pub shortcuts: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            home: String::from(crate::browser::HOME),
            zoom: 100,
            engine: 0,
            start_home: false,
            keep_history: true,
            shortcuts: [
                ("Wikipedia", "https://es.wikipedia.org/"),
                ("Brave Search", "https://search.brave.com/"),
                ("DuckDuckGo", "https://lite.duckduckgo.com/lite/"),
                ("Google", "https://www.google.com/"),
            ]
            .map(|(name, url)| (String::from(name), String::from(url)))
            .into(),
        }
    }
}

/// Shared by every tab of a window.
// shortcut: history is kept for the session only; settings and bookmarks are saved.
#[derive(Debug, Default)]
pub struct Places {
    /// (address, title), the latest last.
    pub visited: Vec<(String, String)>,
    pub marks: Vec<(String, String)>,
    pub closed: Vec<String>,
    pub settings: Settings,
    /// The picture of each site, `None` where there is none to show.
    icons: Vec<(String, Option<Rc<Image>>)>,
}

pub type SharedPlaces = Rc<RefCell<Places>>;

impl Places {
    pub fn icon_of(&self, site: &str) -> Option<&Option<Rc<Image>>> {
        self.icons.iter().find(|i| i.0 == site).map(|i| &i.1)
    }

    pub fn keep_icon(&mut self, site: String, image: Option<Rc<Image>>) {
        if self.icons.len() == 64 {
            self.icons.remove(0);
        }
        self.icons.push((site, image));
    }

    pub fn light(&self) -> bool {
        self.settings.theme == Theme::Light
    }

    pub fn visit(&mut self, url: &str, title: &str) {
        if url.starts_with("iron://") || !self.settings.keep_history {
            return;
        }
        self.visited.retain(|(u, _)| u != url);
        self.visited.push((String::from(url), String::from(title)));
        if self.visited.len() > MAX_VISITED {
            self.visited.remove(0);
        }
    }

    pub fn is_marked(&self, url: &str) -> bool {
        self.marks.iter().any(|(u, _)| u == url)
    }

    pub fn toggle_mark(&mut self, url: &str, title: &str) {
        if self.is_marked(url) {
            self.marks.retain(|(u, _)| u != url);
        } else {
            self.marks.push((String::from(url), String::from(title)));
        }
    }

    pub fn close(&mut self, url: &str) {
        self.closed.push(String::from(url));
        if self.closed.len() > MAX_CLOSED {
            self.closed.remove(0);
        }
    }

    /// Bookmarks first, then the latest visits, that contain `typed`.
    pub fn suggest(&self, typed: &str, max: usize) -> Vec<(String, String)> {
        let typed = typed.to_lowercase();
        let mut out: Vec<(String, String)> = Vec::new();
        if typed.is_empty() {
            return out;
        }
        for (url, title) in self.marks.iter().chain(self.visited.iter().rev()) {
            if out.len() == max {
                break;
            }
            let hit = url.to_lowercase().contains(&typed) || title.to_lowercase().contains(&typed);
            if hit && !out.iter().any(|(u, _)| u == url) {
                out.push((url.clone(), title.clone()));
            }
        }
        out
    }
}

/// A tab; the active one keeps its browser in [`crate::gui::Gui::browser`].
pub(crate) struct Tab {
    pub browser: Option<Box<Browser>>,
    pub scroll: i32,
    /// Per cent.
    pub zoom: i32,
    /// Keeps the downloads of one tab apart from those of another.
    pub id: u32,
}

/// A command from a key chord or a menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    NewTab,
    CloseTab,
    ReopenTab,
    NextTab,
    PrevTab,
    /// Ctrl+1..9: the 9th is the last tab.
    Tab(u8),
    Address,
    Find,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Bookmark,
    Bookmarks,
    History,
    Help,
    Back,
    Reload,
    Home,
    Menu,
    Forward,
    Settings,
    /// Of the link a context menu was opened on.
    OpenLink,
}

impl Shortcut {
    /// The command of Ctrl (and maybe Shift) with the character `c`.
    pub fn with_ctrl(c: char, shift: bool) -> Option<Self> {
        Some(match c.to_ascii_lowercase() {
            't' if shift => Self::ReopenTab,
            't' => Self::NewTab,
            'w' => Self::CloseTab,
            'l' => Self::Address,
            'f' => Self::Find,
            'd' => Self::Bookmark,
            'h' => Self::History,
            ',' => Self::Settings,
            'o' if shift => Self::Bookmarks,
            'r' => Self::Reload,
            '+' | '=' => Self::ZoomIn,
            '-' => Self::ZoomOut,
            '0' => Self::ZoomReset,
            n @ '1'..='9' => Self::Tab(n as u8 - b'0'),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_give_their_commands() {
        assert_eq!(Shortcut::with_ctrl('t', false), Some(Shortcut::NewTab));
        assert_eq!(Shortcut::with_ctrl('T', true), Some(Shortcut::ReopenTab));
        assert_eq!(Shortcut::with_ctrl('9', false), Some(Shortcut::Tab(9)));
        assert_eq!(Shortcut::with_ctrl('x', false), None);
    }

    #[test]
    fn suggestions_put_bookmarks_first_and_do_not_repeat() {
        let mut places = Places::default();
        places.visit("https://a.test/", "Uno");
        places.visit("https://b.test/", "Dos");
        places.visit("iron://inicio", "Inicio");
        places.toggle_mark("https://a.test/", "Uno");
        let found: Vec<_> = places.suggest("TEST", 5).into_iter().map(|s| s.0).collect();
        assert_eq!(found, ["https://a.test/", "https://b.test/"]);
        assert!(places.suggest("", 5).is_empty());
    }
}
