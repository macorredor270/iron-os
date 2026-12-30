//! `nano`: a text editor for the terminal, with the keys of GNU nano.

use super::live::{Keys, window};
use super::text::opts;
use super::*;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

/// Bytes that are not UTF-8 are kept as characters nobody uses.
const RAW: u32 = 0x10_FF00;
const TAB: usize = 8;
/// Undone changes kept.
const HISTORY: usize = 10_000;

/// A place in the text: line and character.
type Place = (usize, usize);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Key {
    Char(char),
    /// Ctrl and a letter, as its capital.
    Ctrl(u8),
    /// Alt and a character.
    Alt(char),
    Enter,
    Tab,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    WordLeft,
    WordRight,
    Home,
    End,
    First,
    Last,
    PageUp,
    PageDown,
    Escape,
    Unknown,
}

/// Takes one key from the front of what the terminal sent; `None` when a
/// character is not complete yet.
fn next_key(input: &mut Vec<u8>) -> Option<Key> {
    let first = *input.first()?;
    let (key, used) = match first {
        0x1b => escape(input),
        b'\r' | b'\n' => (Key::Enter, 1),
        b'\t' => (Key::Tab, 1),
        8 | 127 => (Key::Backspace, 1),
        1..=31 => (Key::Ctrl(first + 64), 1),
        0 => (Key::Unknown, 1),
        32..=126 => (Key::Char(first as char), 1),
        _ => {
            let length = match first {
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => 1,
            };
            if input.len() < length {
                return None;
            }
            match core::str::from_utf8(&input[..length]) {
                Ok(text) => (Key::Char(text.chars().next()?), length),
                Err(_) => (Key::Unknown, 1),
            }
        }
    };
    input.drain(..used);
    Some(key)
}

fn escape(input: &[u8]) -> (Key, usize) {
    let Some(&kind) = input.get(1) else {
        return (Key::Escape, 1);
    };
    if kind != b'[' && kind != b'O' || input.len() == 2 {
        return match kind {
            0x20..=0x7e => (Key::Alt((kind as char).to_ascii_lowercase()), 2),
            _ => (Key::Escape, 1),
        };
    }
    // Parameters, then the byte that says which key it is.
    let Some(end) = input[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
        return (Key::Unknown, input.len());
    };
    let parameters = core::str::from_utf8(&input[2..2 + end]).unwrap_or("");
    let mut numbers = parameters.split(';').map(|n| n.parse::<u32>().unwrap_or(0));
    let (number, modifier) = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(1));
    let control = modifier >= 5;
    let key = match (input[2 + end], number) {
        (b'A', _) => Key::Up,
        (b'B', _) => Key::Down,
        (b'C', _) if control => Key::WordRight,
        (b'D', _) if control => Key::WordLeft,
        (b'C', _) => Key::Right,
        (b'D', _) => Key::Left,
        (b'H', _) | (b'~', 1 | 7) if control => Key::First,
        (b'F', _) | (b'~', 4 | 8) if control => Key::Last,
        (b'H', _) | (b'~', 1 | 7) => Key::Home,
        (b'F', _) | (b'~', 4 | 8) => Key::End,
        (b'~', 3) => Key::Delete,
        (b'~', 5) => Key::PageUp,
        (b'~', 6) => Key::PageDown,
        _ => Key::Unknown,
    };
    (key, 3 + end)
}

/// One change, to be made again backwards.
#[derive(Clone, Debug)]
struct Change {
    at: Place,
    removed: Vec<char>,
    added: Vec<char>,
    /// Where the cursor was.
    cursor: Place,
}

/// What a file's colours follow.
struct Language {
    endings: &'static [&'static str],
    line: &'static str,
    block: (&'static str, &'static str),
    quotes: &'static str,
    words: &'static str,
}

const LANGUAGES: &[Language] = &[
    Language {
        endings: &[".rs"],
        line: "//",
        block: ("/*", "*/"),
        quotes: "\"",
        words: "as async await break const continue crate dyn else enum extern false fn for if impl in \
                let loop match mod move mut pub ref return self Self static struct super trait true type \
                unsafe use where while",
    },
    Language {
        endings: &[".c", ".h", ".cpp", ".hpp", ".cc", ".java", ".go"],
        line: "//",
        block: ("/*", "*/"),
        quotes: "\"'",
        words: "auto bool break case char class const continue default do double else enum extern false \
                float for func goto if import int long namespace new nullptr package private protected \
                public return short signed sizeof static struct switch template this true type typedef \
                union unsigned using var virtual void volatile while",
    },
    Language {
        endings: &[".js", ".mjs", ".ts", ".jsx", ".tsx", ".json"],
        line: "//",
        block: ("/*", "*/"),
        quotes: "\"'`",
        words: "async await break case catch class const continue default delete do else export extends \
                false finally for from function if import in instanceof let new null of return static \
                super switch this throw true try typeof undefined var void while yield",
    },
    Language {
        endings: &[".css"],
        line: "",
        block: ("/*", "*/"),
        quotes: "\"'",
        words: "",
    },
    Language {
        endings: &[".html", ".htm", ".xml", ".svg"],
        line: "",
        block: ("<!--", "-->"),
        quotes: "\"'",
        words: "",
    },
    Language {
        endings: &[".py"],
        line: "#",
        block: ("\"\"\"", "\"\"\""),
        quotes: "\"'",
        words: "False None True and as assert async await break class continue def del elif else except \
                finally for from global if import in is lambda nonlocal not or pass raise return try \
                while with yield",
    },
    Language {
        endings: &[
            ".sh", ".toml", ".yml", ".yaml", ".conf", ".ini", ".profile", ".bashrc",
        ],
        line: "#",
        block: ("", ""),
        quotes: "\"'",
        words: "case do done elif else esac export false fi for function if in local return then true \
                until while",
    },
];

const PLAIN: u8 = 0;
const COMMENT: u8 = 1;
const TEXT: u8 = 2;
const WORD: u8 = 3;
const NUMBER: u8 = 4;
const MARKED: u8 = 5;

fn starts(line: &[char], at: usize, what: &str) -> bool {
    !what.is_empty()
        && line.len() - at >= what.chars().count()
        && what.chars().zip(&line[at..]).all(|(a, &b)| a == b)
}

/// Colours `line`; `inside` says whether it starts within a block comment.
/// Returns whether the next one does.
fn colour(language: &Language, line: &[char], mut inside: bool, out: &mut Vec<u8>) -> bool {
    out.clear();
    out.resize(line.len(), PLAIN);
    let (open, close) = language.block;
    let mut at = 0;
    while at < line.len() {
        if inside {
            let end = (at..line.len()).find(|&i| starts(line, i, close));
            let stop = end.map_or(line.len(), |i| i + close.len());
            out[at..stop].fill(COMMENT);
            inside = end.is_none();
            at = stop;
            continue;
        }
        let c = line[at];
        if starts(line, at, open) {
            let stop = at + open.len();
            out[at..stop].fill(COMMENT);
            (inside, at) = (true, stop);
        } else if starts(line, at, language.line) {
            out[at..].fill(COMMENT);
            break;
        } else if language.quotes.contains(c) {
            let mut end = at + 1;
            while end < line.len() && line[end] != c {
                end += if line[end] == '\\' { 2 } else { 1 };
            }
            let stop = (end + 1).min(line.len());
            out[at..stop].fill(TEXT);
            at = stop;
        } else if is_word(c) {
            let length = line[at..].iter().take_while(|&&c| is_word(c)).count();
            let word: String = line[at..at + length].iter().collect();
            if c.is_ascii_digit() {
                out[at..at + length].fill(NUMBER);
            } else if language.words.split_ascii_whitespace().any(|w| w == word) {
                out[at..at + length].fill(WORD);
            }
            at += length;
        } else {
            at += 1;
        }
    }
    inside
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// What the line at the bottom is asking.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ask {
    Name,
    /// Before leaving: whether to save.
    Save,
    Find,
    Replace,
    With,
    /// Whether to change this one.
    Each,
    Line,
}

struct Question {
    ask: Ask,
    typed: Vec<char>,
}

struct Editor {
    path: String,
    lines: Vec<Vec<char>>,
    cursor: Place,
    /// The column up and down try to keep.
    wanted: usize,
    top: usize,
    left: usize,
    /// Rows and columns of the screen.
    size: (usize, usize),
    mark: Option<Place>,
    clipboard: Vec<char>,
    /// The last key cut a line, so that the next one adds to it.
    cutting: bool,
    undo: Vec<Change>,
    redo: Vec<Change>,
    /// How many changes the saved file has; `None` if they are gone.
    saved: Option<usize>,
    /// The next character joins the last change.
    typing: bool,
    question: Option<Question>,
    message: String,
    find: Vec<char>,
    with: Vec<char>,
    leaving: bool,
    numbers: bool,
    language: Option<&'static Language>,
    /// Whether each line starts inside a block comment, as far as known.
    inside: Vec<bool>,
    read_only: bool,
    over: bool,
    /// What the screen shows.
    shown: Vec<String>,
}

fn decode(bytes: &[u8]) -> Vec<Vec<char>> {
    let mut lines = vec![Vec::new()];
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\n' => lines.push(Vec::new()),
                c => lines.last_mut().into_iter().for_each(|line| line.push(c)),
            }
        }
        let raw = chunk.invalid().iter();
        let raw = raw.filter_map(|&byte| char::from_u32(RAW + u32::from(byte)));
        lines
            .last_mut()
            .into_iter()
            .for_each(|l| l.extend(raw.clone()));
    }
    lines
}

fn encode(lines: &[Vec<char>]) -> Vec<u8> {
    let mut out = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        if at > 0 {
            out.push(b'\n');
        }
        for &c in line {
            match u32::from(c)
                .checked_sub(RAW)
                .and_then(|b| u8::try_from(b).ok())
            {
                Some(byte) => out.push(byte),
                None => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            }
        }
    }
    out
}

impl Editor {
    fn new(path: &str, bytes: &[u8], size: (usize, usize)) -> Editor {
        let mut editor = Editor {
            path: String::new(),
            lines: decode(bytes),
            cursor: (0, 0),
            wanted: 0,
            top: 0,
            left: 0,
            size,
            mark: None,
            clipboard: Vec::new(),
            cutting: false,
            undo: Vec::new(),
            redo: Vec::new(),
            saved: Some(0),
            typing: false,
            question: None,
            message: String::new(),
            find: Vec::new(),
            with: Vec::new(),
            leaving: false,
            numbers: false,
            language: None,
            inside: Vec::new(),
            read_only: false,
            over: false,
            shown: Vec::new(),
        };
        editor.name(path);
        editor
    }

    fn name(&mut self, path: &str) {
        self.path = path.to_string();
        let name = path.rsplit('/').next().unwrap_or(path);
        self.language = LANGUAGES
            .iter()
            .find(|language| language.endings.iter().any(|end| name.ends_with(end)));
        // A script says what runs it.
        if self.language.is_none()
            && let [first, ..] = &self.lines[..]
            && starts(first, 0, "#!")
        {
            let kind = match first.iter().collect::<String>() {
                line if line.contains("python") => ".py",
                line if line.contains("node") => ".js",
                _ => ".sh",
            };
            self.language = LANGUAGES
                .iter()
                .find(|language| language.endings.contains(&kind));
        }
        self.inside.clear();
    }

    fn changed(&self) -> bool {
        self.saved != Some(self.undo.len())
    }

    // ---------------------------------------------------------------- changes

    /// The place after `text` when it starts `at`.
    fn after(at: Place, text: &[char]) -> Place {
        match text.iter().rposition(|&c| c == '\n') {
            Some(last) => (
                at.0 + text.iter().filter(|&&c| c == '\n').count(),
                text.len() - last - 1,
            ),
            None => (at.0, at.1 + text.len()),
        }
    }

    fn between(&self, from: Place, to: Place) -> Vec<char> {
        if from.0 == to.0 {
            return self.lines[from.0][from.1..to.1].to_vec();
        }
        let mut out = self.lines[from.0][from.1..].to_vec();
        for line in &self.lines[from.0 + 1..to.0] {
            out.push('\n');
            out.extend_from_slice(line);
        }
        out.push('\n');
        out.extend_from_slice(&self.lines[to.0][..to.1]);
        out
    }

    /// Puts `text` instead of what is between two places, and nothing else.
    fn put(&mut self, from: Place, to: Place, text: &[char]) {
        let tail = self.lines[to.0][to.1..].to_vec();
        self.lines[from.0].truncate(from.1);
        let mut parts = text.split(|&c| c == '\n');
        self.lines[from.0].extend_from_slice(parts.next().unwrap_or(&[]));
        let more: Vec<Vec<char>> = parts.map(<[char]>::to_vec).collect();
        let last = from.0 + more.len();
        self.lines.splice(from.0 + 1..=to.0, more);
        self.lines[last].extend_from_slice(&tail);
        self.inside.truncate(from.0 + 1);
    }

    /// The same as a change that can be undone.
    fn change(&mut self, from: Place, to: Place, text: &[char]) {
        if self.read_only {
            self.message = "El archivo es de solo lectura".to_string();
            return;
        }
        let removed = self.between(from, to);
        let cursor = self.cursor;
        self.put(from, to, text);
        self.cursor = Self::after(from, text);
        self.wanted = self.column(self.cursor);
        self.mark = None;
        if self.saved.is_some_and(|saved| saved > self.undo.len()) {
            self.saved = None;
        }
        self.redo.clear();
        let joins = self.typing && removed.is_empty() && self.saved != Some(self.undo.len());
        if joins
            && let Some(last) = self.undo.last_mut()
            && Self::after(last.at, &last.added) == from
        {
            last.added.extend_from_slice(text);
            return;
        }
        if self.undo.len() == HISTORY {
            self.undo.remove(0);
            self.saved = self.saved.and_then(|saved| saved.checked_sub(1));
        }
        self.undo.push(Change {
            at: from,
            removed,
            added: text.to_vec(),
            cursor,
        });
    }

    fn back(&mut self) {
        let Some(change) = self.undo.pop() else {
            self.message = "Nada que deshacer".to_string();
            return;
        };
        let end = Self::after(change.at, &change.added);
        self.put(change.at, end, &change.removed);
        self.cursor = change.cursor;
        self.redo.push(change);
    }

    fn again(&mut self) {
        let Some(change) = self.redo.pop() else {
            self.message = "Nada que rehacer".to_string();
            return;
        };
        let end = Self::after(change.at, &change.removed);
        self.put(change.at, end, &change.added);
        self.cursor = Self::after(change.at, &change.added);
        self.undo.push(change);
    }

    // --------------------------------------------------------------- movement

    /// The screen column of a place in its line.
    fn column(&self, at: Place) -> usize {
        self.lines[at.0][..at.1]
            .iter()
            .fold(0, |column, &c| match c {
                '\t' => column + TAB - column % TAB,
                _ => column + 1,
            })
    }

    /// The character of a line that a screen column falls on.
    fn at_column(&self, line: usize, wanted: usize) -> usize {
        let mut column = 0;
        for (at, &c) in self.lines[line].iter().enumerate() {
            let next = match c {
                '\t' => column + TAB - column % TAB,
                _ => column + 1,
            };
            if next > wanted {
                return at;
            }
            column = next;
        }
        self.lines[line].len()
    }

    fn vertical(&mut self, line: usize) {
        self.cursor = (line, self.at_column(line, self.wanted));
    }

    fn step(&self, at: Place, forwards: bool) -> Option<Place> {
        match (forwards, at) {
            (true, (y, x)) if x < self.lines[y].len() => Some((y, x + 1)),
            (true, (y, _)) => (y + 1 < self.lines.len()).then_some((y + 1, 0)),
            (false, (y, x)) if x > 0 => Some((y, x - 1)),
            (false, (y, _)) => y.checked_sub(1).map(|y| (y, self.lines[y].len())),
        }
    }

    fn word(&self, forwards: bool) -> Place {
        let here = |(y, x): Place| self.lines[y].get(x).is_some_and(|&c| is_word(c));
        let mut at = self.cursor;
        if forwards {
            while here(at) {
                at.1 += 1;
            }
            while !here(at) {
                let Some(next) = self.step(at, true) else {
                    break;
                };
                at = next;
            }
            return at;
        }
        while let Some(before) = self.step(at, false) {
            at = before;
            if here(at) {
                break;
            }
        }
        while at.1 > 0 && here((at.0, at.1 - 1)) {
            at.1 -= 1;
        }
        at
    }

    fn page(&self) -> usize {
        self.size.0.saturating_sub(4).max(1)
    }

    // ----------------------------------------------------------------- search

    /// The next place that has `find`, from `at` on and round the end.
    fn search(&self, find: &[char], from: Place) -> Option<Place> {
        let plain = |c: char| c.to_lowercase().next().unwrap_or(c);
        // Capitals in what is searched for count.
        let exact = find.iter().any(|c| c.is_uppercase());
        let same = |a: char, b: char| a == b || !exact && plain(a) == plain(b);
        let within = |line: &[char], start: usize, end: usize| {
            (start..end.min((line.len() + 1).saturating_sub(find.len())))
                .find(|&x| line[x..].iter().zip(find).all(|(&a, &b)| same(a, b)))
        };
        if find.is_empty() {
            return None;
        }
        let (y, x) = from;
        let count = self.lines.len();
        within(&self.lines[y], x, usize::MAX)
            .map(|x| (y, x))
            .or_else(|| {
                (1..count)
                    .map(|by| (y + by) % count)
                    .find_map(|y| within(&self.lines[y], 0, usize::MAX).map(|x| (y, x)))
            })
            .or_else(|| within(&self.lines[y], 0, x).map(|x| (y, x)))
    }

    fn go_to_match(&mut self, from: Place) -> bool {
        let find = core::mem::take(&mut self.find);
        let found = self.search(&find, from);
        if let Some(at) = found {
            self.cursor = at;
            self.wanted = self.column(at);
        } else {
            let text: String = find.iter().collect();
            self.message = format!("No se encuentra «{text}»");
        }
        self.find = find;
        found.is_some()
    }

    // ------------------------------------------------------------------- keys

    fn marked(&self) -> Option<(Place, Place)> {
        let mark = self.mark?;
        Some((mark.min(self.cursor), mark.max(self.cursor)))
    }

    fn copy(&mut self) -> (Place, Place) {
        let (from, to) = self.marked().unwrap_or_else(|| {
            let y = self.cursor.0;
            match y + 1 < self.lines.len() {
                true => ((y, 0), (y + 1, 0)),
                false => ((y, 0), (y, self.lines[y].len())),
            }
        });
        let text = self.between(from, to);
        if self.cutting {
            self.clipboard.extend(text);
        } else {
            self.clipboard = text;
        }
        (from, to)
    }

    fn ask(&mut self, ask: Ask) {
        let typed = match ask {
            Ask::Name => self.path.chars().collect(),
            _ => Vec::new(),
        };
        self.question = Some(Question { ask, typed });
    }

    fn key(&mut self, key: Key) {
        self.message.clear();
        if let Some(question) = self.question.take() {
            self.answer(question, key);
            return;
        }
        let typing = matches!(key, Key::Char(_));
        self.typing &= typing;
        let cuts = key == Key::Ctrl(b'K') && self.mark.is_none();
        let (y, x) = self.cursor;
        let last = self.lines.len() - 1;
        match key {
            Key::Char(c) => self.change((y, x), (y, x), &[c]),
            Key::Tab => self.change((y, x), (y, x), &['\t']),
            Key::Enter => {
                // The new line starts where this one does.
                let blank = |c: &&char| matches!(**c, ' ' | '\t');
                let indent = self.lines[y][..x].iter().take_while(blank);
                let mut text = vec!['\n'];
                text.extend(indent);
                self.change((y, x), (y, x), &text);
            }
            Key::Backspace | Key::Delete => {
                let range = self.marked().or_else(|| {
                    let other = self.step((y, x), key == Key::Delete)?;
                    Some((other.min((y, x)), other.max((y, x))))
                });
                if let Some((from, to)) = range {
                    self.change(from, to, &[]);
                }
            }
            Key::Up | Key::Ctrl(b'P') => match y {
                0 => self.cursor.1 = 0,
                _ => self.vertical(y - 1),
            },
            Key::Down | Key::Ctrl(b'N') => match y == last {
                true => self.cursor.1 = self.lines[y].len(),
                false => self.vertical(y + 1),
            },
            Key::PageUp | Key::Ctrl(b'Y') => {
                self.top = self.top.saturating_sub(self.page());
                self.vertical(y.saturating_sub(self.page()));
            }
            Key::PageDown | Key::Ctrl(b'V') => {
                self.top = (self.top + self.page()).min(last);
                self.vertical((y + self.page()).min(last));
            }
            Key::Left | Key::Ctrl(b'B') => self.cursor = self.step((y, x), false).unwrap_or((y, x)),
            Key::Right | Key::Ctrl(b'F') => self.cursor = self.step((y, x), true).unwrap_or((y, x)),
            Key::WordLeft => self.cursor = self.word(false),
            Key::WordRight => self.cursor = self.word(true),
            Key::Home | Key::Ctrl(b'A') => self.cursor.1 = 0,
            Key::End | Key::Ctrl(b'E') => self.cursor.1 = self.lines[y].len(),
            Key::First | Key::Alt('\\') => self.cursor = (0, 0),
            Key::Last | Key::Alt('/') => self.cursor = (last, self.lines[last].len()),
            Key::Ctrl(b'K') => {
                let (from, to) = self.copy();
                self.change(from, to, &[]);
            }
            Key::Alt('6') => {
                self.copy();
                self.mark = None;
            }
            Key::Ctrl(b'U') => {
                let text = core::mem::take(&mut self.clipboard);
                self.change((y, x), (y, x), &text);
                self.clipboard = text;
            }
            // Ctrl-6 is Ctrl-^.
            Key::Alt('a') | Key::Ctrl(b'^') => {
                self.mark = match self.mark {
                    Some(_) => None,
                    None => Some((y, x)),
                };
            }
            Key::Alt('u') | Key::Ctrl(b'Z') => self.back(),
            Key::Alt('e') | Key::Ctrl(b'R') => self.again(),
            Key::Alt('n') => self.numbers = !self.numbers,
            Key::Alt('w') if !self.find.is_empty() => {
                self.go_to_match(self.step((y, x), true).unwrap_or((0, 0)));
            }
            Key::Ctrl(b'W') => self.ask(Ask::Find),
            Key::Ctrl(b'\\') | Key::Alt('r') => self.ask(Ask::Replace),
            Key::Ctrl(b'_') | Key::Alt('g') => self.ask(Ask::Line),
            Key::Ctrl(b'O') => self.ask(Ask::Name),
            Key::Ctrl(b'S') if self.path.is_empty() => self.ask(Ask::Name),
            Key::Ctrl(b'S') => self.save(),
            Key::Ctrl(b'X') if self.changed() => self.ask(Ask::Save),
            Key::Ctrl(b'X') => self.over = true,
            Key::Ctrl(b'C') => {
                self.message = format!(
                    "Línea {} de {}, columna {}",
                    y + 1,
                    self.lines.len(),
                    self.column((y, x)) + 1
                );
            }
            Key::Ctrl(b'L') => self.shown.clear(),
            _ => {}
        }
        if !matches!(
            key,
            Key::Up
                | Key::Down
                | Key::PageUp
                | Key::PageDown
                | Key::Ctrl(b'P' | b'N' | b'Y' | b'V')
        ) {
            self.wanted = self.column(self.cursor);
        }
        (self.typing, self.cutting) = (typing, cuts);
    }

    fn answer(&mut self, mut question: Question, key: Key) {
        let yes = matches!(key, Key::Char('s' | 'S' | 'y' | 'Y'));
        let no = matches!(key, Key::Char('n' | 'N'));
        let all = matches!(key, Key::Char('t' | 'T' | 'a' | 'A'));
        match (question.ask, key) {
            (_, Key::Ctrl(b'C') | Key::Escape) => {
                self.leaving = false;
                self.message = "Cancelado".to_string();
            }
            (Ask::Save, _) if yes => {
                self.leaving = true;
                self.ask(Ask::Name);
            }
            (Ask::Save, _) if no => self.over = true,
            (Ask::Each, _) if yes || no || all => self.replace(yes, all),
            (Ask::Save | Ask::Each, _) => self.question = Some(question),
            (_, Key::Char(c)) => {
                question.typed.push(c);
                self.question = Some(question);
            }
            (_, Key::Backspace) => {
                question.typed.pop();
                self.question = Some(question);
            }
            (_, Key::Ctrl(b'U' | b'K')) => {
                question.typed.clear();
                self.question = Some(question);
            }
            (ask, Key::Enter) => self.answered(ask, question.typed),
            _ => self.question = Some(question),
        }
    }

    fn answered(&mut self, ask: Ask, typed: Vec<char>) {
        match ask {
            Ask::Name if typed.is_empty() => self.leaving = false,
            Ask::Name => {
                let path: String = typed.iter().collect();
                if path != self.path {
                    self.name(&path);
                }
                self.save();
            }
            Ask::Find | Ask::Replace => {
                if !typed.is_empty() {
                    self.find = typed;
                }
                if self.find.is_empty() {
                    return;
                }
                if ask == Ask::Replace {
                    self.ask(Ask::With);
                } else {
                    self.go_to_match(self.step(self.cursor, true).unwrap_or((0, 0)));
                }
            }
            Ask::With => {
                self.with = typed;
                if self.go_to_match(self.cursor) {
                    self.ask(Ask::Each);
                }
            }
            Ask::Line => {
                let text: String = typed.iter().collect();
                let mut numbers = text.split([',', ' ', ':']).map(str::parse::<usize>);
                if let Some(Ok(line)) = numbers.next() {
                    let line = line.clamp(1, self.lines.len()) - 1;
                    let column = numbers.next().and_then(Result::ok).unwrap_or(1);
                    self.cursor = (line, self.at_column(line, column.max(1) - 1));
                    self.wanted = self.column(self.cursor);
                }
            }
            Ask::Save | Ask::Each => {}
        }
    }

    /// Changes the match under the cursor, or all from there on, and goes to
    /// the next one.
    fn replace(&mut self, this: bool, all: bool) {
        let (find, with) = (self.find.clone(), self.with.clone());
        let mut done = 0;
        loop {
            let at = self.cursor;
            if this || all {
                self.change(at, (at.0, at.1 + find.len()), &with);
                done += 1;
            } else {
                self.cursor.1 += 1;
            }
            // Down to the end only: what was put may have it too.
            match self.search(&find, self.cursor) {
                Some(next) if next >= self.cursor && !self.read_only => self.cursor = next,
                _ => {
                    self.message = match done {
                        0 => "No hay más".to_string(),
                        done => format!("{done} cambiados; no hay más"),
                    };
                    return;
                }
            }
            if !all {
                self.ask(Ask::Each);
                return;
            }
        }
    }

    fn save(&mut self) {
        // A text file ends its last line.
        if self.lines.last().is_some_and(|line| !line.is_empty()) {
            self.lines.push(Vec::new());
        }
        let bytes = encode(&self.lines);
        let written = create(&self.path, 0o666).and_then(|fd| {
            let written = sys::write_all(fd, &bytes);
            sys::close(fd).and(written)
        });
        match written {
            Ok(()) => {
                self.saved = Some(self.undo.len());
                self.message = format!("{} líneas guardadas", self.lines.len() - 1);
                self.over = self.leaving;
            }
            Err(error) => {
                self.leaving = false;
                self.message = format!("{}: {}", self.path, sys::strerror(error));
            }
        }
    }

    // ---------------------------------------------------------------- drawing

    fn margin(&self) -> usize {
        match self.numbers {
            true => self.lines.len().to_string().len().max(3) + 1,
            false => 0,
        }
    }

    /// One line of the text as the screen shows it.
    fn row(&mut self, y: usize, width: usize) -> String {
        let mut kinds = Vec::new();
        if let Some(language) = self.language {
            if self.inside.is_empty() {
                self.inside.push(false);
            }
            while self.inside.len() <= y + 1 && self.inside.len() <= self.lines.len() {
                let line = self.inside.len() - 1;
                let next = colour(language, &self.lines[line], self.inside[line], &mut kinds);
                self.inside.push(next);
            }
            colour(language, &self.lines[y], self.inside[y], &mut kinds);
        }
        let line = &self.lines[y];
        kinds.resize(line.len(), PLAIN);
        if let Some((from, to)) = self.marked() {
            for (x, kind) in kinds.iter_mut().enumerate() {
                if (y, x) >= from && (y, x) < to {
                    *kind = MARKED;
                }
            }
        }
        let mut out = String::new();
        if self.numbers {
            let digits = self.margin() - 1;
            out.push_str(&format!("\x1b[90m{:>digits$} \x1b[0m", y + 1));
        }
        let (mut column, mut now) = (0, PLAIN);
        for (&c, &kind) in line.iter().zip(&kinds) {
            let step = match c {
                '\t' => TAB - column % TAB,
                _ => 1,
            };
            if column >= self.left + width {
                break;
            }
            let seen = column.max(self.left)..(column + step).min(self.left + width);
            column += step;
            if seen.is_empty() {
                continue;
            }
            if kind != now {
                now = kind;
                out.push_str(match kind {
                    COMMENT => "\x1b[0;90m",
                    TEXT => "\x1b[0;32m",
                    WORD => "\x1b[0;36m",
                    NUMBER => "\x1b[0;33m",
                    MARKED => "\x1b[0;7m",
                    _ => "\x1b[0m",
                });
            }
            match c {
                '\t' => out.extend(seen.map(|_| ' ')),
                c if c.is_control() || u32::from(c) >= RAW => out.push('?'),
                c => out.push(c),
            }
        }
        if now != PLAIN {
            out.push_str("\x1b[0m");
        }
        out
    }

    /// What the terminal has to be sent for the screen to show this.
    fn draw(&mut self, size: (usize, usize)) -> String {
        if size != self.size {
            self.size = size;
            self.shown.clear();
        }
        let (rows, cols) = (size.0.max(5), size.1.max(20));
        let height = rows - 4;
        let y = self.cursor.0;
        if y < self.top || y >= self.top + height {
            // Far away, the line goes to the middle.
            let near = y + 1 == self.top || y == self.top + height;
            self.top = match (near, y < self.top) {
                (true, true) => y,
                (true, false) => y + 1 - height,
                _ => y.saturating_sub(height / 2),
            };
        }
        let margin = self.margin();
        let width = cols - margin;
        let column = self.column(self.cursor);
        if column < self.left || column >= self.left + width {
            self.left = column.saturating_sub(width / 2);
        }
        if column < width {
            self.left = 0;
        }

        let mut rows_now = Vec::with_capacity(rows);
        let name = match self.path.as_str() {
            "" => "Archivo nuevo",
            path => path,
        };
        let state = match (self.read_only, self.changed()) {
            (true, _) => "solo lectura",
            (_, true) => "modificado",
            _ => "",
        };
        let title = format!(" nano  {name}  {state}");
        rows_now.push(bar(&title, cols));
        for line in self.top..self.top + height {
            let row = match line < self.lines.len() {
                true => self.row(line, width),
                false => String::new(),
            };
            rows_now.push(row);
        }
        let mut place = (y - self.top + 2, margin + column - self.left + 1);
        let status = match &self.question {
            Some(question) => {
                let label = match question.ask {
                    Ask::Name => "Archivo donde guardar: ",
                    Ask::Save => "¿Guardar los cambios? (s/n, ^C cancela) ",
                    Ask::Find => "Buscar: ",
                    Ask::Replace => "Buscar para cambiar: ",
                    Ask::With => "Cambiar por: ",
                    Ask::Each => "¿Cambiar este? (s/n, t todos, ^C deja de cambiar) ",
                    Ask::Line => "Ir a la línea, columna: ",
                };
                let room = cols.saturating_sub(label.chars().count() + 2);
                let hidden = question.typed.len().saturating_sub(room);
                let typed: String = question.typed[hidden..].iter().collect();
                let text = format!("{label}{typed}");
                if question.ask != Ask::Each {
                    place = (rows - 2, text.chars().count() + 1);
                }
                bar(&text, cols)
            }
            None if !self.message.is_empty() => bar(&format!(" {} ", self.message), cols),
            None => String::new(),
        };
        rows_now.push(status);
        for help in [
            "^O Guardar  ^X Salir   ^W Buscar   ^\\ Cambiar  ^K Cortar  ^U Pegar",
            "^Z Deshacer ^R Rehacer M-A Marcar  M-6 Copiar  ^_ Línea   M-N Números",
        ] {
            rows_now.push(help.chars().take(cols).collect());
        }

        let mut out = String::from("\x1b[?25l");
        if self.shown.len() != rows_now.len() {
            self.shown.clear();
            out.push_str("\x1b[0m\x1b[2J");
        }
        for (at, row) in rows_now.iter().enumerate() {
            if self.shown.get(at) != Some(row) {
                out.push_str(&format!("\x1b[{};1H{row}\x1b[K", at + 1));
            }
        }
        self.shown = rows_now;
        out.push_str(&format!("\x1b[{};{}H\x1b[?25h", place.0, place.1));
        out
    }
}

/// `text` in inverse video, as wide as the screen.
fn bar(text: &str, cols: usize) -> String {
    let text: String = text.chars().take(cols).collect();
    format!("\x1b[7m{text:<cols$}\x1b[0m")
}

/// `nano [-lv] [+line[,column]] [file]`
pub fn nano(a: &[&str]) -> i32 {
    let (places, rest): (Vec<&str>, Vec<&str>) = a.iter().partition(|word| word.starts_with('+'));
    let o = opts!(&rest, "lvimwESAx");
    if !sys::is_tty(1) {
        warn(a[0], "necesita una terminal");
        return 1;
    }
    let path = o.args.first().copied().unwrap_or("");
    let bytes = match read_all(path) {
        _ if path.is_empty() => Vec::new(),
        Ok(bytes) => bytes,
        Err(2) => Vec::new(),
        Err(error) => return fail(a[0], path, error),
    };
    let mut editor = Editor::new(path, &bytes, window(1));
    editor.numbers = o.has(b'l');
    editor.read_only = o.has(b'v');
    if let Some(place) = places.first() {
        editor.answered(Ask::Line, place[1..].chars().collect());
    }
    let keys = Keys::open_raw();
    let mut input = Vec::new();
    let _ = sys::write_all(1, b"\x1b[?1049h");
    while !editor.over {
        let screen = editor.draw(window(1));
        let _ = sys::write_all(1, screen.as_bytes());
        // All that is there before drawing again: pasted text comes in pieces.
        loop {
            let waiting = !input.is_empty();
            match keys.more(&mut input, waiting) {
                true => {}
                false if waiting => break,
                false => {
                    editor.over = true;
                    break;
                }
            }
            while !editor.over
                && let Some(key) = next_key(&mut input)
            {
                editor.key(key);
            }
            if input.is_empty() {
                break;
            }
        }
    }
    let _ = sys::write_all(1, b"\x1b[0m\x1b[?1049l");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(editor: &mut Editor, text: &str) {
        let mut input = text.as_bytes().to_vec();
        while let Some(key) = next_key(&mut input) {
            editor.key(key);
        }
    }

    fn text(editor: &Editor) -> String {
        String::from_utf8(encode(&editor.lines)).unwrap()
    }

    #[test]
    fn typing_undoing_and_moving() {
        let mut e = Editor::new("", b"uno\ndos\n", (24, 80));
        typed(&mut e, "\x1b[B\x1b[F y medio\r\tñ");
        assert_eq!(text(&e), "uno\ndos y medio\n\tñ\n");
        assert_eq!((e.cursor, e.column(e.cursor)), ((2, 2), 9));
        // The word, the line, the tab and the letter are four changes.
        typed(&mut e, "\x1a\x1a\x1a");
        assert_eq!(text(&e), "uno\ndos y medio\n");
        typed(&mut e, "\x1a");
        assert!(!e.changed());
        typed(&mut e, "\x12\x12");
        assert_eq!(text(&e), "uno\ndos y medio\n\n");
        typed(&mut e, "\x7f\x7f");
        assert_eq!(text(&e), "uno\ndos y medi\n");
        typed(&mut e, "\x1b[1;5D\x1b[1;5D\x1b[3~");
        assert_eq!(text(&e), "uno\ndos  medi\n");
        // A new line starts where the one before does.
        let mut e = Editor::new("", b"    a", (24, 80));
        typed(&mut e, "\x05\rb");
        assert_eq!(text(&e), "    a\n    b");
    }

    #[test]
    fn cutting_marking_and_pasting() {
        let mut e = Editor::new("", b"a\nb\nc\n", (24, 80));
        typed(&mut e, "\x0b\x0b\x1b[B\x15");
        assert_eq!(text(&e), "c\na\nb\n");
        let mut e = Editor::new("", b"hola mundo\n", (24, 80));
        typed(&mut e, "\x1ba\x1b[1;5C\x1b6\x1b[F\x15");
        assert_eq!(text(&e), "hola mundohola \n");
        typed(&mut e, "\x1ba\x01\x7f");
        assert_eq!(text(&e), "\n");
    }

    #[test]
    fn searching_and_replacing() {
        let mut e = Editor::new("", b"Uno dos\nuno tres\n", (24, 80));
        typed(&mut e, "\x17uno\r");
        assert_eq!(e.cursor, (1, 0));
        typed(&mut e, "\x17Uno\r");
        assert_eq!(e.cursor, (0, 0));
        typed(&mut e, "\x1cuno\runo y uno\rt");
        assert_eq!(text(&e), "uno y uno dos\nuno y uno tres\n");
        typed(&mut e, "\x1f2,5\r");
        assert_eq!(e.cursor, (1, 4));
        typed(&mut e, "\x17nada\r");
        assert_eq!(e.message, "No se encuentra «nada»");
    }

    #[test]
    fn bytes_that_are_no_text_survive() {
        let bytes = b"a\xffb\r\n\xc3\nfin";
        let e = Editor::new("", bytes, (24, 80));
        assert_eq!(encode(&e.lines), bytes);
    }

    #[test]
    fn colours_follow_the_language() {
        let mut e = Editor::new("a.rs", b"fn a() { /* x\ny */ 1 } // z\n", (24, 80));
        assert_eq!(
            e.row(0, 80),
            "\x1b[0;36mfn\x1b[0m a() { \x1b[0;90m/* x\x1b[0m"
        );
        assert_eq!(
            e.row(1, 80),
            "\x1b[0;90my */\x1b[0m \x1b[0;33m1\x1b[0m } \x1b[0;90m// z\x1b[0m"
        );
        // Ending the comment earlier changes the line below.
        typed(&mut e, "\x05*/");
        assert!(e.row(1, 80).starts_with("y"));
    }

    #[test]
    fn only_what_changed_is_drawn() {
        let mut e = Editor::new("n", b"uno\ndos\n", (10, 40));
        assert!(e.draw((10, 40)).contains("dos"));
        typed(&mut e, "x");
        let screen = e.draw((10, 40));
        assert!(screen.contains("xuno") && screen.contains("modificado"));
        assert!(!screen.contains("dos"));
        // A long line moves sideways.
        let mut e = Editor::new("", &[b'a'; 100], (10, 40));
        typed(&mut e, "\x05b");
        assert!(e.draw((10, 40)).contains("aab"));
    }

    #[test]
    fn leaving_asks_when_there_are_changes() {
        let mut e = Editor::new("/no/such/place", b"", (24, 80));
        typed(&mut e, "a\x18");
        assert_eq!(e.question.as_ref().map(|q| q.ask), Some(Ask::Save));
        typed(&mut e, "s\r");
        assert!(!e.over && e.message.starts_with("/no/such/place"));
        typed(&mut e, "\x18n");
        assert!(e.over);
    }
}
