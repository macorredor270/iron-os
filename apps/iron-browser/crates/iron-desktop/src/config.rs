//! `/etc/iron/desktop.conf`: ini style. A missing key or a bad value keeps
//! the default of that key, so a broken file never stops the desktop.

use crate::keys::{ALT, SHIFT, SUPER};
use alloc::string::String;
use alloc::vec::Vec;
use iron_layout::Color;

pub const WORKSPACES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Module {
    Menu,
    Workspaces,
    Windows,
    Clock,
    /// cpu, memoria and red are accepted but hidden: the kernel exposes no
    /// data for them yet.
    Cpu,
    Memory,
    Network,
    Power,
}

/// What a shortcut does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Terminal,
    Browser,
    Images,
    Launcher,
    Files,
    Settings,
    Copy,
    Paste,
    Close,
    Next,
    Previous,
    Fullscreen,
    Float,
    Minimize,
    Workspace(usize),
    MoveTo(usize),
}

/// The key of a shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chord {
    Ctrl(u8),
    After(char),
    /// Super or Alt (and Shift), see [`crate::keys`]; Enter is `'\r'`.
    Mod(u8, char),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bar {
    pub top: bool,
    pub height: i32,
    pub left: Vec<Module>,
    pub center: Vec<Module>,
    pub right: Vec<Module>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub background: Color,
    /// Bottom colour of a vertical gradient wallpaper.
    pub gradient: Option<Color>,
    pub surface: Color,
    pub accent: Color,
    pub text: Color,
    pub muted: Color,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub taskbar_on: bool,
    pub waybar_on: bool,
    pub tiling: bool,
    pub gap: i32,
    /// Panels and windows move into place.
    pub animations: bool,
    pub radius: i32,
    pub border: i32,
    /// Width of the master column, percent.
    pub master: i32,
    pub taskbar: Bar,
    pub waybar: Bar,
    pub theme: Theme,
    /// `theme = light` was asked for.
    pub light: bool,
    /// Control byte that starts an `After` shortcut.
    pub leader: u8,
    /// Folder of programs the launcher lists.
    pub launcher_dir: String,
    pub keys: Vec<(Command, Chord)>,
}

impl Theme {
    /// `theme = dark`, the default.
    pub fn dark() -> Theme {
        Theme {
            background: Color::rgb(0x0f, 0x11, 0x15),
            gradient: Some(Color::rgb(0x1D, 0x22, 0x33)),
            surface: Color::rgb(0x17, 0x1a, 0x21),
            accent: Color::rgb(0xff, 0x7a, 0x1a),
            text: Color::rgb(0xd7, 0xda, 0xe0),
            muted: Color::rgb(0x8b, 0x90, 0x9a),
        }
    }

    /// `theme = light`: the accent is darker to stay readable on white.
    pub fn light() -> Theme {
        Theme {
            background: Color::rgb(0xe9, 0xeb, 0xf0),
            gradient: Some(Color::rgb(0xd3, 0xd8, 0xe3)),
            surface: Color::rgb(0xfb, 0xfb, 0xfd),
            accent: Color::rgb(0xb4, 0x4b, 0x06),
            text: Color::rgb(0x1c, 0x1f, 0x26),
            muted: Color::rgb(0x55, 0x5b, 0x66),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        use Module::*;
        // Super chords, and the same key after the leader as a fallback.
        let mut keys = Vec::new();
        let mut bind = |command, key: char, mods: u8, after: char| {
            keys.push((command, Chord::Mod(mods, key)));
            keys.push((command, Chord::After(after)));
        };
        bind(Command::Terminal, '\r', SUPER, '\r');
        for (command, key) in [
            (Command::Browser, 'n'),
            (Command::Images, 'i'),
            (Command::Launcher, 'd'),
            (Command::Files, 'e'),
            (Command::Settings, ','),
            (Command::Copy, 'c'),
            (Command::Paste, 'v'),
            (Command::Close, 'q'),
            (Command::Next, 'j'),
            (Command::Previous, 'k'),
            (Command::Fullscreen, 'f'),
            (Command::Float, ' '),
            (Command::Minimize, 'm'),
        ] {
            bind(command, key, SUPER, key);
        }
        for (n, after) in ['u', 'o', 'p', 'y'].into_iter().enumerate() {
            let digit = char::from(b'1' + n as u8);
            bind(Command::Workspace(n), digit, SUPER, digit);
            bind(Command::MoveTo(n), digit, SUPER | SHIFT, after);
        }
        Config {
            taskbar_on: true,
            waybar_on: false,
            tiling: true,
            gap: 16,
            animations: true,
            radius: 12,
            border: 1,
            master: 50,
            taskbar: Bar {
                top: false,
                height: 52,
                left: alloc::vec![Menu],
                center: alloc::vec![Windows],
                right: alloc::vec![Workspaces, Cpu, Memory, Clock, Power],
            },
            waybar: Bar {
                top: true,
                height: 32,
                left: alloc::vec![Menu, Workspaces, Windows],
                center: alloc::vec![Clock],
                right: alloc::vec![Cpu, Memory, Network, Power],
            },
            theme: Theme::dark(),
            light: false,
            leader: 1, // ctrl-a
            keys,
            launcher_dir: String::from("/bin"),
        }
    }
}

fn number(value: &str, min: i32, max: i32, out: &mut i32) {
    if let Ok(n) = value.parse::<i32>()
        && (min..=max).contains(&n)
    {
        *out = n;
    }
}

fn color(value: &str, out: &mut Color) {
    let Some(hex) = value.strip_prefix('#') else {
        return;
    };
    if hex.len() == 6
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
        && let Ok(n) = u32::from_str_radix(hex, 16)
    {
        *out = Color::rgb((n >> 16) as u8, (n >> 8) as u8, n as u8);
    }
}

/// A module list; one unknown name rejects the whole value.
fn modules(value: &str, out: &mut Vec<Module>) {
    let parsed: Option<Vec<Module>> = value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| {
            Some(match name {
                "menu" => Module::Menu,
                "escritorios" => Module::Workspaces,
                "ventanas" => Module::Windows,
                "reloj" => Module::Clock,
                "cpu" => Module::Cpu,
                "memoria" => Module::Memory,
                "red" => Module::Network,
                "apagar" => Module::Power,
                _ => return None,
            })
        })
        .collect();
    if let Some(list) = parsed {
        *out = list;
    }
}

/// `ctrl-x`. The letters the console uses for Ctrl-C, Backspace, Tab and
/// Enter are refused.
fn control(value: &str) -> Option<u8> {
    match value.strip_prefix("ctrl-")?.as_bytes() {
        [c @ b'a'..=b'z'] if !b"chijm".contains(c) => Some(c - b'a' + 1),
        _ => None,
    }
}

/// `enter`, `espacio` or one character.
fn key_name(value: &str) -> Option<char> {
    let mut chars = value.chars();
    match (value, chars.next(), chars.next()) {
        ("enter", ..) => Some('\r'),
        ("espacio", ..) => Some(' '),
        (_, Some(c), None) => Some(c),
        _ => None,
    }
}

/// `super+shift+1`, `alt+enter`, `ctrl-x`, or a key typed after the leader.
fn chord(value: &str) -> Option<Chord> {
    if let Some(byte) = control(value) {
        return Some(Chord::Ctrl(byte));
    }
    let (mut mods, mut rest) = (0, value);
    while let Some((name, after)) = rest.split_once('+')
        && !after.is_empty()
    {
        mods |= match name {
            "super" => SUPER,
            "alt" => ALT,
            "shift" => SHIFT,
            _ => return None,
        };
        rest = after;
    }
    let key = key_name(rest)?;
    match mods {
        0 => Some(Chord::After(key)),
        // Shift alone is just typing.
        SHIFT => None,
        _ => Some(Chord::Mod(mods, key)),
    }
}

/// The items of a comma separated list; the comma itself can be a key.
pub fn split_list(value: &str) -> Vec<&str> {
    let mut list = Vec::new();
    let mut rest = value.trim();
    loop {
        let comma = rest
            .char_indices()
            .find(|&(i, c)| c == ',' && i > 0 && !rest[..i].ends_with('+'));
        let Some((i, _)) = comma else {
            list.push(rest);
            return list;
        };
        list.push(rest[..i].trim());
        rest = rest[i + 1..].trim();
    }
}

fn chords(value: &str) -> Option<Vec<Chord>> {
    split_list(value).into_iter().map(chord).collect()
}

/// The value of `key` in `section`, as written.
pub fn get<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut at = "";
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            at = name.trim();
        } else if let Some((k, v)) = line.split_once('=')
            && at == section
            && k.trim() == key
        {
            found = Some(v.trim());
        }
    }
    found
}

/// `text` with `key` set in `section`; every other line is kept.
pub fn set_value(text: &str, section: &str, key: &str, value: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let new = alloc::format!("{key} = {value}");
    let mut at = String::new();
    let (mut end, mut replaced) = (None, false);
    for (i, line) in lines.iter_mut().enumerate() {
        let t = line.trim();
        if let Some(name) = t.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            at = String::from(name.trim());
        } else if at == section
            && !t.starts_with(['#', ';'])
            && t.split_once('=').is_some_and(|(k, _)| k.trim() == key)
        {
            *line = new.clone();
            replaced = true;
        }
        if at == section {
            end = Some(i + 1);
        }
    }
    if !replaced {
        match end {
            Some(i) => lines.insert(i, new),
            None => lines.extend([alloc::format!("[{section}]"), new]),
        }
    }
    lines.join("\n") + "\n"
}

/// `#RRGGBB`, if `value` is one.
pub fn parse_color(value: &str) -> Option<iron_layout::Color> {
    if !valid("tema", "fondo", value) {
        return None;
    }
    let mut out = iron_layout::Color::rgb(0, 0, 0);
    color(value, &mut out);
    Some(out)
}

/// Whether the parser would take `value` for one of the editable keys.
pub fn valid(section: &str, key: &str, value: &str) -> bool {
    match section {
        "tema" if key == "theme" => matches!(value, "dark" | "light"),
        "tema" => {
            (key == "degradado" && value == "no")
                || value.len() == 7
                    && value.starts_with('#')
                    && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
        }
        "atajos" => command(key).is_some() && chords(value).is_some(),
        _ => !value.is_empty() && !value.contains(['\n', '[']),
    }
}

fn command(name: &str) -> Option<Command> {
    let index = |n: &str| {
        n.parse::<usize>()
            .ok()
            .filter(|n| (1..=WORKSPACES).contains(n))
            .map(|n| n - 1)
    };
    Some(match name {
        "terminal" => Command::Terminal,
        "navegador" => Command::Browser,
        "imagenes" => Command::Images,
        "lanzador" => Command::Launcher,
        "archivos" => Command::Files,
        "ajustes" => Command::Settings,
        "copiar" => Command::Copy,
        "pegar" => Command::Paste,
        "cerrar" => Command::Close,
        "siguiente" => Command::Next,
        "anterior" => Command::Previous,
        "pantalla_completa" => Command::Fullscreen,
        "flotante" => Command::Float,
        "minimizar" => Command::Minimize,
        _ => {
            if let Some(n) = name.strip_prefix("escritorio") {
                Command::Workspace(index(n)?)
            } else {
                Command::MoveTo(index(name.strip_prefix("mover")?)?)
            }
        }
    })
}

impl Config {
    pub fn parse(text: &str) -> Config {
        let mut c = Config::default();
        // The palette goes first, so a written colour wins wherever it is.
        if get(text, "tema", "theme") == Some("light") {
            c.theme = Theme::light();
            c.light = true;
        }
        let mut section = "";
        for line in text.lines() {
            let line = line.trim();
            // Comments take a whole line: `#` also starts colours.
            if line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.trim();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            c.set(section, key.trim(), value.trim());
        }
        c
    }

    fn set(&mut self, section: &str, key: &str, value: &str) {
        match (section, key) {
            ("escritorio", "barra") => {
                if let Some((t, w)) = match value {
                    "tareas" => Some((true, false)),
                    "waybar" => Some((false, true)),
                    "ambas" => Some((true, true)),
                    _ => None,
                } {
                    (self.taskbar_on, self.waybar_on) = (t, w);
                }
            }
            ("escritorio", "animaciones") => self.animations = value != "no",
            ("escritorio", "modo") => match value {
                "mosaico" => self.tiling = true,
                "flotante" => self.tiling = false,
                _ => {}
            },
            ("escritorio", "hueco") => number(value, 0, 64, &mut self.gap),
            ("escritorio", "radio") => number(value, 0, 24, &mut self.radius),
            ("escritorio", "borde") => number(value, 0, 8, &mut self.border),
            ("escritorio", "principal") => number(value, 10, 90, &mut self.master),
            ("tareas" | "waybar", _) => {
                let bar = if section == "tareas" {
                    &mut self.taskbar
                } else {
                    &mut self.waybar
                };
                match key {
                    "posicion" if value == "arriba" => bar.top = true,
                    "posicion" if value == "abajo" => bar.top = false,
                    "altura" => number(value, 24, 64, &mut bar.height),
                    "izquierda" => modules(value, &mut bar.left),
                    "centro" => modules(value, &mut bar.center),
                    "derecha" => modules(value, &mut bar.right),
                    _ => {}
                }
            }
            ("tema", "fondo") => color(value, &mut self.theme.background),
            ("tema", "degradado") => {
                let mut to = self.theme.background;
                color(value, &mut to);
                self.theme.gradient = value.starts_with('#').then_some(to);
            }
            ("lanzador", "directorio") if value.starts_with('/') => {
                self.launcher_dir = String::from(value.trim_end_matches('/'));
            }
            ("tema", "superficie") => color(value, &mut self.theme.surface),
            ("tema", "acento") => color(value, &mut self.theme.accent),
            ("tema", "texto") => color(value, &mut self.theme.text),
            ("tema", "apagado") => color(value, &mut self.theme.muted),
            ("atajos", "lider") => {
                if let Some(byte) = control(value) {
                    self.leader = byte;
                }
            }
            ("atajos", _) => {
                // A comma separated list; it replaces the command's keys.
                let list: Option<Vec<Chord>> = chords(value);
                if let (Some(cmd), Some(list)) = (command(key), list) {
                    self.keys.retain(|(c, _)| *c != cmd);
                    self.keys.extend(list.into_iter().map(|k| (cmd, k)));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_file_is_the_default() {
        let text = include_str!("../../../../../userland/rootfs/etc/iron/desktop.conf");
        let mut parsed = Config::parse(text);
        let mut default = Config::default();
        // The file lists the commands in its own order.
        for c in [&mut parsed, &mut default] {
            c.keys.sort_by_key(|k| alloc::format!("{k:?}"));
        }
        assert_eq!(parsed, default);
    }

    #[test]
    fn editing_keeps_comments_and_unknown_keys() {
        let text = "# nota\n[tema]\nfondo = #000000\nraro = 1\n[otra]\nx=2\n";
        let new = set_value(text, "tema", "fondo", "#111111");
        let new = set_value(&new, "tema", "acento", "#222222");
        assert_eq!(
            new,
            "# nota\n[tema]\nfondo = #111111\nraro = 1\nacento = #222222\n[otra]\nx=2\n"
        );
        assert_eq!(get(&new, "tema", "fondo"), Some("#111111"));
        assert_eq!(
            chords("super+,, ,"),
            Some(alloc::vec![Chord::Mod(SUPER, ','), Chord::After(',')])
        );
    }

    #[test]
    fn good_values_apply_and_bad_ones_keep_the_default() {
        let c = Config::parse(
            "[escritorio]\nbarra = ambas\nhueco = -3\nradio=4\nmodo = raro\n\
             [tema]\nacento = #00ff00\nfondo = rojo\n\
             [waybar]\nderecha = reloj, nada\ncentro =\n\
             [atajos]\nlider = ctrl-c\ncerrar = ctrl-w\nmover9 = z\nsin sentido\n",
        );
        let d = Config::default();
        assert!(c.taskbar_on && c.waybar_on && c.tiling);
        assert_eq!((c.gap, c.radius), (d.gap, 4));
        assert_eq!(c.theme.accent, Color::rgb(0, 255, 0));
        assert_eq!(c.theme.background, d.theme.background);
        assert_eq!(c.waybar.right, d.waybar.right);
        assert!(c.waybar.center.is_empty());
        assert_eq!(c.leader, d.leader);
        assert!(c.keys.contains(&(Command::Close, Chord::Ctrl(23))));
        assert_eq!(chord("super+shift+1"), Some(Chord::Mod(SUPER | SHIFT, '1')));
        assert_eq!(chord("super+f9"), None);
    }
}

#[cfg(test)]
mod theme_tests {
    use super::*;

    #[test]
    fn written_colours_override_the_theme() {
        let light = Config::parse("[tema]\nacento = #010203\ntheme = light\n").theme;
        assert_eq!(light.accent, Color::rgb(1, 2, 3));
        assert_eq!(light.surface, Theme::light().surface);
        assert_eq!(Config::parse("").theme.surface, Theme::dark().surface);
    }
}
