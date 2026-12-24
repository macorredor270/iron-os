//! The application launcher (search field, grid, power actions) and the power
//! menu.

use alloc::string::String;
use alloc::vec::Vec;
use iron_browser_core::browser::Key;

/// Columns and visible rows of the application grid.
pub const COLS: usize = 5;
pub const ROWS: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Browser,
    Terminal,
    Files,
    Images,
    Settings,
    /// A program, by path.
    Run(String),
    /// Dark or light, from the quick settings.
    Theme,
    /// Opens the workspace overview.
    Overview,
    /// The next kind of bar.
    Bar,
    /// Motion on or off.
    Animations,
    /// A card of the overview.
    Workspace(usize),
    Exit,
    Reboot,
    PowerOff,
}

pub struct Popup {
    apps: Vec<(String, Choice)>,
    /// Always shown, whatever the filter says.
    power: Vec<(String, Choice)>,
    filter: String,
    /// Index into the matching apps followed by the power actions.
    selected: usize,
    /// A launcher; otherwise the power menu, a plain list.
    grid: bool,
    /// Leaving or switching off waits for a second Enter or click.
    asking: bool,
}

impl Popup {
    pub fn new(apps: Vec<(String, Choice)>, power: Vec<(String, Choice)>) -> Self {
        Popup {
            grid: !apps.is_empty(),
            apps,
            power,
            filter: String::new(),
            selected: 0,
            asking: false,
        }
    }

    fn matches(&self) -> impl Iterator<Item = &(String, Choice)> {
        let filter = self.filter.to_lowercase();
        self.apps
            .iter()
            // Console programs only when searched for.
            .filter(move |e| {
                let shown = !filter.is_empty() || !matches!(e.1, Choice::Run(_));
                shown && e.0.to_lowercase().contains(&filter)
            })
    }

    pub fn is_grid(&self) -> bool {
        self.grid
    }

    pub fn is_panel(&self) -> bool {
        matches!(self.power.first(), Some((_, Choice::Theme)))
    }

    pub fn is_overview(&self) -> bool {
        matches!(self.power.first(), Some((_, Choice::Workspace(_))))
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn asking(&self) -> bool {
        self.asking
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn power(&self) -> &[(String, Choice)] {
        &self.power
    }

    /// The apps on the visible rows and the index of the first one.
    pub fn visible(&self) -> (usize, Vec<&(String, Choice)>) {
        let count = self.matches().count();
        let row = self.selected.min(count.saturating_sub(1)) / COLS;
        let first = row.saturating_sub(ROWS - 1) * COLS;
        let apps = self.matches().skip(first).take(ROWS * COLS).collect();
        (first, apps)
    }

    /// Index of the first power action.
    pub fn apps_len(&self) -> usize {
        self.matches().count()
    }

    fn choose(&mut self) -> Option<Choice> {
        let count = self.matches().count();
        let choice = match self.selected.checked_sub(count) {
            None => self.matches().nth(self.selected)?.1.clone(),
            Some(i) => self.power.get(i)?.1.clone(),
        };
        let leaves = matches!(choice, Choice::Exit | Choice::Reboot | Choice::PowerOff);
        if leaves && !self.asking {
            self.asking = true;
            return None;
        }
        Some(choice)
    }

    /// A click on entry `index`.
    pub fn click(&mut self, index: usize) -> Option<Choice> {
        self.asking &= index == self.selected;
        self.selected = index;
        self.choose()
    }

    pub fn key(&mut self, key: Key) -> Option<Choice> {
        let apps = self.matches().count();
        let last = (apps + self.power.len()).saturating_sub(1);
        let at = self.selected;
        self.selected = match key {
            Key::Enter => return self.choose(),
            Key::Up if !self.grid => at.saturating_sub(1),
            Key::Down if !self.grid => (at + 1).min(last),
            // From the power actions back to the grid.
            Key::Up if at >= apps => apps.saturating_sub(1),
            Key::Up if at >= COLS => at - COLS,
            Key::Down if at < apps && at + COLS < apps => at + COLS,
            // A shorter last row, or on to the power actions.
            Key::Down if at < apps && at / COLS < (apps - 1) / COLS => apps - 1,
            Key::Down if at < apps => apps.min(last),
            Key::Tab => (at + 1) % (last + 1),
            Key::BackTab => at.checked_sub(1).unwrap_or(last),
            Key::Char(c) if self.grid && self.filter.len() < 64 => {
                self.filter.push(c);
                0
            }
            Key::Backspace if self.grid => {
                self.filter.pop();
                0
            }
            _ => at,
        };
        self.asking = false;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_keys_reach_apps_and_power() {
        let mut apps: Vec<_> = (0..7)
            .map(|i| (alloc::format!("a{i}"), Choice::Terminal))
            .collect();
        apps.push((String::from("ls"), Choice::Run(String::from("/bin/ls"))));
        let power = alloc::vec![(String::from("Salir"), Choice::Exit)];
        let mut p = Popup::new(apps, power);
        p.key(Key::Down);
        assert_eq!(p.selected(), 5);
        p.key(Key::Down);
        assert_eq!(p.selected(), 7);
        assert_eq!(p.key(Key::Enter), None);
        assert_eq!(p.key(Key::Enter), Some(Choice::Exit));
        p.key(Key::Up);
        assert_eq!(p.selected(), 6);
        assert_eq!(p.apps_len(), 7);
        p.key(Key::Char('3'));
        assert_eq!(p.key(Key::Enter), Some(Choice::Terminal));
    }
}
