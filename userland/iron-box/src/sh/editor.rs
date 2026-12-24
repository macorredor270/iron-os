//! Interactive line editor. The line is shown in a one-row window that scrolls
//! sideways, so only `\r`, `ESC[K` and `ESC[nC` are needed (the text console
//! has no "cursor up").

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use iron_rt::sys;

const HISTORY_ENTRIES: usize = 1000;
const HISTORY_BYTES: usize = 64 * 1024;
/// Stands for a newline inside one history file line.
const NEWLINE_MARK: &str = "\x1e";

pub static HANGUP: AtomicUsize = AtomicUsize::new(0);

extern "C" fn on_hangup(signal: usize) {
    HANGUP.store(signal, Ordering::SeqCst);
}

/// What the shell knows, for highlighting and completion.
#[derive(Default)]
pub struct Context {
    /// Sorted names that can start a command.
    pub commands: Vec<String>,
    pub variables: Vec<String>,
    pub home: String,
}

impl Context {
    fn known(&self, name: &str) -> bool {
        if name.contains(['/', '$', '=', '\\', '"', '\'', '~']) {
            return true;
        }
        self.commands
            .binary_search_by(|c| c.as_str().cmp(name))
            .is_ok()
    }
}

#[derive(Debug, PartialEq)]
pub enum Input {
    Line(String),
    Interrupted,
    Eof,
}

/// Appends `text` with control characters made visible (`^[`), so that names
/// from the file system cannot drive the terminal.
pub fn escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '\0'..='\x1f' => {
                out.push('^');
                out.push((ch as u8 + 64) as char);
            }
            '\x7f' => out.push_str("^?"),
            '\u{80}'..='\u{9f}' => out.push('?'),
            _ => out.push(ch),
        }
    }
    out
}

fn width(ch: char) -> usize {
    match ch as u32 {
        0..=0x1f | 0x7f => 2,
        0x300..=0x36f | 0x200b..=0x200f | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f
        | 0x2e80..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

pub fn visible_width(text: &str) -> usize {
    let mut total = 0;
    let mut escape = false;
    for ch in text.chars() {
        if escape {
            escape = !ch.is_ascii_alphabetic();
        } else if ch == '\x1b' {
            escape = true;
        } else {
            total += width(ch);
        }
    }
    total
}

/// The text being edited and the cursor as a byte offset.
#[derive(Default)]
pub struct Line {
    pub text: String,
    pub cursor: usize,
    killed: String,
}

impl Line {
    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
    }
    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }
    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }
    fn next(&self) -> usize {
        self.text[self.cursor..]
            .chars()
            .next()
            .map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }
    fn word_left(&self, blank: fn(char) -> bool) -> usize {
        let head = self.text[..self.cursor].trim_end_matches(blank);
        head.trim_end_matches(|c| !blank(c)).len()
    }
    fn word_right(&self) -> usize {
        let tail = &self.text[self.cursor..];
        let tail = tail.trim_start_matches(separator);
        let tail = tail.trim_start_matches(|c| !separator(c));
        self.text.len() - tail.len()
    }
    fn kill(&mut self, from: usize, to: usize) {
        if from < to {
            self.killed = self.text[from..to].to_string();
            self.text.replace_range(from..to, "");
            self.cursor = from;
        }
    }

    /// Applies an editing key; false when the key is not an editing key.
    pub fn apply(&mut self, key: Key) -> bool {
        match key {
            Key::Left => self.cursor = self.previous(),
            Key::Right => self.cursor = self.next(),
            Key::WordLeft => self.cursor = self.word_left(separator),
            Key::WordRight => self.cursor = self.word_right(),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = self.text.len(),
            Key::Backspace => {
                let from = self.previous();
                self.text.replace_range(from..self.cursor, "");
                self.cursor = from;
            }
            Key::Delete => {
                let to = self.next();
                self.text.replace_range(self.cursor..to, "");
            }
            Key::KillEnd => self.kill(self.cursor, self.text.len()),
            Key::KillStart => self.kill(0, self.cursor),
            Key::KillWord => self.kill(self.word_left(char::is_whitespace), self.cursor),
            Key::KillWordLeft => self.kill(self.word_left(separator), self.cursor),
            Key::KillWordRight => self.kill(self.cursor, self.word_right()),
            Key::Yank => {
                let text = self.killed.clone();
                self.insert(&text);
            }
            Key::Char(ch) => self.insert(ch.encode_utf8(&mut [0; 4])),
            _ => return false,
        }
        true
    }
}

fn separator(ch: char) -> bool {
    !(ch.is_alphanumeric() || ch == '_')
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    Home,
    End,
    Backspace,
    Delete,
    KillEnd,
    KillStart,
    KillWord,
    KillWordLeft,
    KillWordRight,
    Yank,
    Clear,
    Search,
    Interrupt,
    EndOfFile,
    Cancel,
    Other,
}

/// Reads one byte; `None` on end of input or a signal. One at a time so that
/// typed-ahead input stays in the terminal for the command that runs next.
fn byte() -> Result<Option<u8>, i64> {
    let mut one = [0u8; 1];
    Ok((sys::read(0, &mut one)? == 1).then_some(one[0]))
}

fn pending_input() -> bool {
    let mut fds = [sys::PollFd {
        fd: 0,
        events: sys::POLLIN,
        revents: 0,
    }];
    matches!(sys::ppoll(&mut fds, Some(50)), Ok(n) if n > 0)
}

/// Decodes one key, reading further bytes through `next`.
pub fn decode(first: u8, mut next: impl FnMut() -> Option<u8>) -> Key {
    match first {
        b'\r' | b'\n' => Key::Enter,
        b'\t' => Key::Tab,
        1 => Key::Home,
        2 => Key::Left,
        3 => Key::Interrupt,
        4 => Key::EndOfFile,
        5 => Key::End,
        6 => Key::Right,
        7 => Key::Cancel,
        8 | 127 => Key::Backspace,
        11 => Key::KillEnd,
        12 => Key::Clear,
        14 => Key::Down,
        16 => Key::Up,
        18 => Key::Search,
        21 => Key::KillStart,
        23 => Key::KillWord,
        25 => Key::Yank,
        0x1b => match next() {
            Some(b'b') => Key::WordLeft,
            Some(b'f') => Key::WordRight,
            Some(b'd') => Key::KillWordRight,
            Some(8 | 127) => Key::KillWordLeft,
            Some(b'[' | b'O') => {
                let mut parameters = [0u8; 8];
                let mut count = 0;
                let last = loop {
                    match next() {
                        Some(b @ (b'0'..=b'9' | b';')) => {
                            if count < parameters.len() {
                                parameters[count] = b;
                                count += 1;
                            }
                        }
                        other => break other,
                    }
                };
                let parameters = &parameters[..count];
                let modified = parameters.contains(&b';');
                match last {
                    Some(b'A') => Key::Up,
                    Some(b'B') => Key::Down,
                    Some(b'C') if modified => Key::WordRight,
                    Some(b'D') if modified => Key::WordLeft,
                    Some(b'C') => Key::Right,
                    Some(b'D') => Key::Left,
                    Some(b'H') => Key::Home,
                    Some(b'F') => Key::End,
                    Some(b'~') => match parameters.first() {
                        Some(b'1' | b'7') => Key::Home,
                        Some(b'3') => Key::Delete,
                        Some(b'4' | b'8') => Key::End,
                        _ => Key::Other,
                    },
                    _ => Key::Other,
                }
            }
            _ => Key::Other,
        },
        0..=31 => Key::Other,
        _ => {
            let length = match first {
                0..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                _ => 4,
            };
            let mut bytes = [first, 0, 0, 0];
            for slot in bytes.iter_mut().take(length).skip(1) {
                *slot = next().unwrap_or(0);
            }
            core::str::from_utf8(&bytes[..length])
                .ok()
                .and_then(|s| s.chars().next())
                .map_or(Key::Other, Key::Char)
        }
    }
}

const KEYWORDS: [&str; 10] = [
    "if", "then", "elif", "else", "while", "until", "do", "!", "{", "time",
];

/// One colour (SGR parameters, "" for none) per byte of the line.
pub fn colours(line: &str, context: &Context) -> Vec<&'static str> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    out.resize(bytes.len(), "");
    let mut i = 0;
    let mut command = true;
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b' ' | b'\t' => i += 1,
            b'|' | b'&' | b';' | b'(' | b')' | b'\n' => {
                command = true;
                out[i] = "1";
                i += 1;
            }
            b'<' | b'>' => {
                out[i] = "1";
                i += 1;
            }
            b'#' => {
                out[i..].fill("90");
                break;
            }
            _ => {
                let mut quote = 0u8;
                while i < bytes.len() {
                    let b = bytes[i];
                    if quote != 0 {
                        out[i] = "33";
                        if b == b'\\' && quote == b'"' && i + 1 < bytes.len() {
                            i += 1;
                            out[i] = "33";
                        } else if b == quote {
                            quote = 0;
                        }
                    } else if b" \t|&;()<>\n".contains(&b) {
                        break;
                    } else if b == b'\'' || b == b'"' {
                        quote = b;
                        out[i] = "33";
                    } else if b == b'\\' {
                        i += 1;
                    } else if b == b'$' {
                        out[i] = "36";
                        while i + 1 < bytes.len()
                            && (bytes[i + 1].is_ascii_alphanumeric() || bytes[i + 1] == b'_')
                        {
                            i += 1;
                            out[i] = "36";
                        }
                    }
                    i += 1;
                }
                i = i.min(bytes.len());
                if command {
                    let word = &line[start..i];
                    if KEYWORDS.contains(&word) {
                        out[start..i].fill("1;35");
                    } else if !(word.contains('=') && !word.starts_with('=')) {
                        out[start..i].fill(if context.known(word) { "32" } else { "31" });
                        command = false;
                    }
                }
            }
        }
    }
    out
}

/// Entries of a directory with whether each is itself a directory.
pub fn directory(path: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let Ok(fd) = sys::openat(
        sys::AT_FDCWD,
        path,
        sys::O_RDONLY | sys::O_DIRECTORY | sys::O_CLOEXEC,
        0,
    ) else {
        return out;
    };
    let mut buffer = [0u8; 2048];
    while let Ok(count) = sys::getdents64(fd, &mut buffer) {
        if count == 0 || out.len() > 8192 {
            break;
        }
        let mut at = 0;
        while at + 19 < count {
            let length = u16::from_le_bytes([buffer[at + 16], buffer[at + 17]]) as usize;
            if length < 20 || at + length > count {
                break;
            }
            let kind = buffer[at + 18];
            let name = &buffer[at + 19..at + length];
            let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
            if let Ok(name) = core::str::from_utf8(name)
                && name != "."
                && name != ".."
            {
                // Links and unknown types need a stat to be classified.
                let is_dir = kind == 4
                    || (kind != 8
                        && sys::fstatat(fd as isize, name, true)
                            .is_ok_and(|s| s.mode & 0o170_000 == 0o040_000));
                out.push((name.to_string(), is_dir));
            }
            at += length;
        }
    }
    let _ = sys::close(fd);
    out.sort();
    out
}

fn quote_name(name: &str) -> String {
    if name.contains('\n') {
        return format!("'{}'", name.replace('\'', "'\\''"));
    }
    let mut out = String::new();
    for ch in name.chars() {
        if " \t\\'\"$`|&;()<>*?[]#{}!".contains(ch) || ch.is_control() {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Completes the word before the cursor; returns the choices when ambiguous.
pub fn complete(line: &mut Line, context: &Context) -> Vec<String> {
    let head = &line.text[..line.cursor];
    let mut start = 0;
    let mut escaped = false;
    for (i, ch) in head.char_indices() {
        if !escaped && " \t\n|&;()<>".contains(ch) {
            start = i + 1;
        }
        escaped = !escaped && ch == '\\';
    }
    let raw = head[start..].to_string();
    let before = head[..start].trim_end();
    // `word`: what was typed, unescaped. `prefix`: the part candidates replace.
    let mut word = String::new();
    let mut escaped = false;
    for ch in raw.chars() {
        if ch == '\\' && !escaped {
            escaped = true;
        } else {
            word.push(ch);
            escaped = false;
        }
    }
    let mut found: Vec<(String, &str)> = Vec::new();
    let typed;
    if let Some(at) = raw.rfind('$') {
        let brace = raw[at + 1..].starts_with('{');
        typed = raw[at + 1 + usize::from(brace)..].to_string();
        for name in &context.variables {
            if name.starts_with(&typed) {
                found.push((name.clone(), if brace { "}" } else { "" }));
            }
        }
    } else if !word.contains('/') && (before.is_empty() || before.ends_with(['|', '&', ';', '('])) {
        typed = word;
        for name in &context.commands {
            if name.starts_with(&typed) {
                found.push((name.clone(), " "));
            }
        }
    } else {
        let (dir, base) = match word.rfind('/') {
            Some(at) => (&word[..=at], &word[at + 1..]),
            None => ("", word.as_str()),
        };
        let real = match dir.strip_prefix("~/") {
            Some(rest) => format!("{}/{rest}", context.home),
            None if dir.is_empty() => ".".to_string(),
            None => dir.to_string(),
        };
        typed = base.to_string();
        for (name, is_dir) in directory(&real) {
            if name.starts_with(base) && (base.starts_with('.') || !name.starts_with('.')) {
                found.push((name, if is_dir { "/" } else { " " }));
            }
        }
    }
    let Some((first, suffix)) = found.first() else {
        return Vec::new();
    };
    let mut common = first.len();
    for (name, _) in &found {
        common = first
            .char_indices()
            .zip(name.chars())
            .take_while(|((_, a), b)| a == b)
            .last()
            .map_or(0, |((i, a), _)| i + a.len_utf8())
            .min(common);
    }
    let single = found.len() == 1;
    let mut add = quote_name(&first[typed.len().min(common)..common]);
    if single {
        add.push_str(suffix);
    }
    let progressed = !add.is_empty();
    line.insert(&add);
    if single || progressed {
        return Vec::new();
    }
    found
        .into_iter()
        .map(|(name, suffix)| format!("{}{}", escape(&name), suffix.trim()))
        .collect()
}

#[derive(Default)]
pub struct History {
    pub entries: Vec<String>,
    path: Option<String>,
}

impl History {
    pub fn load(path: Option<String>) -> History {
        let mut history = History {
            entries: Vec::new(),
            path,
        };
        let Some(path) = history.path.as_deref() else {
            return history;
        };
        let Ok(fd) = sys::openat(
            sys::AT_FDCWD,
            path,
            sys::O_RDONLY | sys::O_NOFOLLOW | sys::O_CLOEXEC,
            0,
        ) else {
            return history;
        };
        // Only the tail is kept if something else made the file grow.
        let size = sys::fstat(fd).map_or(0, |s| s.size as usize);
        if size > 4 * HISTORY_BYTES {
            let _ = sys::lseek(fd, (size - HISTORY_BYTES) as isize, 0);
        }
        let mut data = Vec::new();
        let mut chunk = [0u8; 1024];
        while let Ok(count) = sys::read(fd, &mut chunk) {
            if count == 0 || data.len() > 4 * HISTORY_BYTES {
                break;
            }
            data.extend_from_slice(&chunk[..count]);
        }
        let _ = sys::close(fd);
        for entry in String::from_utf8_lossy(&data).lines() {
            history.entries.push(entry.replace(NEWLINE_MARK, "\n"));
        }
        if history.entries.len() > HISTORY_ENTRIES || data.len() > HISTORY_BYTES {
            history.trim();
        }
        history
    }

    fn trim(&mut self) {
        let mut bytes = 0;
        let mut keep = 0;
        for entry in self.entries.iter().rev().take(HISTORY_ENTRIES / 2) {
            bytes += entry.len() + 1;
            if bytes > HISTORY_BYTES / 2 {
                break;
            }
            keep += 1;
        }
        self.entries.drain(..self.entries.len() - keep);
        let mut text = String::new();
        for entry in &self.entries {
            text.push_str(&entry.replace('\n', NEWLINE_MARK));
            text.push('\n');
        }
        self.write(&text, sys::O_TRUNC);
    }

    fn write(&self, text: &str, mode: usize) {
        if let Some(path) = self.path.as_deref()
            && let Ok(fd) = sys::openat(
                sys::AT_FDCWD,
                path,
                sys::O_WRONLY | sys::O_CREAT | sys::O_NOFOLLOW | sys::O_CLOEXEC | mode,
                0o600,
            )
        {
            let _ = sys::write_all(fd, text.as_bytes());
            let _ = sys::close(fd);
        }
    }

    /// Lines that start with a space are private and are not remembered.
    pub fn add(&mut self, entry: &str) {
        let entry = entry.trim_end_matches('\n');
        if entry.trim().is_empty()
            || entry.starts_with(' ')
            || entry.len() > 4096
            || self.entries.last().is_some_and(|last| last == entry)
        {
            return;
        }
        self.entries.push(entry.to_string());
        self.write(
            &format!("{}\n", entry.replace('\n', NEWLINE_MARK)),
            sys::O_APPEND,
        );
        if self.entries.len() > HISTORY_ENTRIES {
            self.trim();
        }
    }

    /// Newest entry before `end` that satisfies `wanted`.
    fn find(&self, end: usize, wanted: impl Fn(&str) -> bool) -> Option<usize> {
        (0..end.min(self.entries.len()))
            .rev()
            .find(|&i| wanted(&self.entries[i]))
    }

    pub fn suggestion(&self, typed: &str) -> &str {
        if typed.is_empty() {
            return "";
        }
        self.find(self.entries.len(), |e| {
            e.len() > typed.len() && e.starts_with(typed)
        })
        .map_or("", |i| &self.entries[i][typed.len()..])
    }
}

/// Builds the redraw sequence: the part of the line around the cursor that fits.
pub fn render(
    prompt: &str,
    line: &Line,
    suggestion: &str,
    colours: &[&str],
    columns: usize,
) -> String {
    let room = columns.saturating_sub(visible_width(prompt) + 1).max(8);
    let cursor_column = |from: usize| {
        line.text[from..line.cursor]
            .chars()
            .map(width)
            .sum::<usize>()
    };
    let mut from = 0;
    while cursor_column(from) >= room {
        from += line.text[from..].chars().next().map_or(1, char::len_utf8);
    }
    let mut out = format!("\r{prompt}");
    let mut used = 0;
    let mut current = "";
    let text = line.text[from..]
        .char_indices()
        .map(|(i, c)| (colours.get(from + i).copied().unwrap_or(""), c));
    for (colour, ch) in text.chain(suggestion.chars().map(|c| ("90", c))) {
        if used + width(ch) > room {
            break;
        }
        used += width(ch);
        if colour != current {
            out.push_str("\x1b[0m");
            if !colour.is_empty() {
                out.push_str(&format!("\x1b[{colour}m"));
            }
            current = colour;
        }
        out.push_str(&escape(ch.encode_utf8(&mut [0; 4])));
    }
    out.push_str("\x1b[0m\x1b[K\r");
    let column = visible_width(prompt) + cursor_column(from);
    if column > 0 {
        out.push_str(&format!("\x1b[{column}C"));
    }
    out
}

fn columns() -> usize {
    let mut size = [0u16; 4];
    match sys::ioctl(1, sys::TIOCGWINSZ, size.as_mut_ptr() as usize) {
        Ok(_) if size[1] > 0 => size[1] as usize,
        _ => 80,
    }
}

fn put(text: &str) {
    let _ = sys::write_all(1, text.as_bytes());
}

/// Reads one line with the terminal in raw mode. The previous terminal modes
/// are restored on every way out, so commands never see raw mode.
pub fn read_line(
    saved: &sys::Termios,
    prompt: &str,
    history: &mut History,
    context: &Context,
) -> Result<Input, i64> {
    let mut raw = *saved;
    // Off: ICRNL, IXON; ISIG, ICANON, ECHO, IEXTEN. VTIME = 0, VMIN = 1.
    raw.iflag &= !(0x100 | 0x400);
    raw.lflag &= !(0x1 | 0x2 | 0x8 | 0x8000);
    raw.cc[5] = 0;
    raw.cc[6] = 1;
    let _ = sys::sigaction(1, on_hangup as *const () as usize, 0);
    let _ = sys::sigaction(sys::SIGTERM, on_hangup as *const () as usize, 0);
    sys::tcsetattr(0, &raw)?;
    let result = edit(prompt, history, context);
    let _ = sys::tcsetattr(0, saved);
    let _ = sys::sigaction(1, 0, 0);
    let _ = sys::sigaction(sys::SIGTERM, 0, 0);
    let signal = HANGUP.load(Ordering::SeqCst);
    if signal != 0 {
        sys::exit_group(128 + signal as i32);
    }
    put("\n");
    result
}

fn next_key() -> Result<Option<Key>, i64> {
    let Some(first) = byte()? else {
        return Ok(None);
    };
    Ok(Some(decode(first, || {
        // A lone Escape has nothing behind it.
        (first != 0x1b || pending_input())
            .then(|| byte().ok().flatten())
            .flatten()
    })))
}

fn edit(prompt: &str, history: &mut History, context: &Context) -> Result<Input, i64> {
    let mut line = Line::default();
    let mut at = history.entries.len();
    let mut typed = String::new();
    let mut search: Option<(String, usize)> = None;
    let columns = columns();
    // Only the last line of the prompt is redrawn with every key.
    let (header, prompt) = prompt.rsplit_once('\n').unwrap_or(("", prompt));
    let head = || {
        if !header.is_empty() {
            put(header);
            put("\n");
        }
    };
    let draw = |line: &Line, suggestion: &str| {
        put(&render(
            prompt,
            line,
            suggestion,
            &colours(&line.text, context),
            columns,
        ));
    };
    head();
    draw(&line, "");
    loop {
        let key = match next_key() {
            Ok(Some(key)) => key,
            Ok(None) => return Ok(Input::Eof),
            Err(sys::EINTR) if HANGUP.load(Ordering::SeqCst) == 0 => return Ok(Input::Interrupted),
            Err(error) => return Err(error),
        };
        if let Some((query, found)) = search.as_mut() {
            let mut end = None;
            match key {
                Key::Char(ch) => {
                    query.push(ch);
                    end = Some(*found + 1);
                }
                Key::Backspace => {
                    query.pop();
                    end = Some(history.entries.len());
                }
                Key::Search => end = Some(*found),
                _ => {}
            }
            if let Some(end) = end {
                if let Some(i) = history.find(end, |e| e.contains(query.as_str())) {
                    *found = i;
                    line.set(&history.entries[i]);
                }
                let label = format!("(search '{}'): ", escape(query));
                put(&render(&label, &line, "", &[], columns));
                continue;
            }
            search = None;
            if matches!(key, Key::Cancel | Key::Interrupt) {
                line.set(&typed);
                draw(&line, "");
                continue;
            }
        }
        let at_end = line.cursor == line.text.len();
        match key {
            Key::Enter => {
                line.cursor = line.text.len();
                draw(&line, "");
                return Ok(Input::Line(line.text));
            }
            Key::Interrupt => {
                line.cursor = line.text.len();
                draw(&line, "");
                put("^C");
                return Ok(Input::Interrupted);
            }
            Key::EndOfFile if line.text.is_empty() => return Ok(Input::Eof),
            Key::EndOfFile => {
                line.apply(Key::Delete);
            }
            Key::Right | Key::End if at_end => {
                let rest = history.suggestion(&line.text).to_string();
                line.insert(&rest);
            }
            Key::Up | Key::Down => {
                if at == history.entries.len() {
                    typed = line.text.clone();
                }
                let matches = |e: &str| e.starts_with(typed.as_str()) && e != line.text;
                let next = if key == Key::Up {
                    history.find(at, matches)
                } else {
                    (at + 1..history.entries.len()).find(|&i| matches(&history.entries[i]))
                };
                if let Some(i) = next {
                    at = i;
                    line.set(&history.entries[i]);
                } else if key == Key::Down {
                    at = history.entries.len();
                    line.set(&typed);
                }
            }
            Key::Search => {
                typed = line.text.clone();
                search = Some((String::new(), history.entries.len()));
                put(&render("(search ''): ", &line, "", &[], columns));
                continue;
            }
            Key::Clear => {
                put("\x1b[H\x1b[2J");
                head();
            }
            Key::Tab => {
                let choices = complete(&mut line, context);
                if !choices.is_empty() {
                    let mut list = String::from("\n");
                    let cell = choices.iter().map(|c| visible_width(c)).max().unwrap_or(0) + 2;
                    let per_row = (columns / cell.max(1)).max(1);
                    for (i, choice) in choices.iter().take(200).enumerate() {
                        list.push_str(choice);
                        if (i + 1) % per_row == 0 {
                            list.push('\n');
                        } else {
                            for _ in visible_width(choice)..cell {
                                list.push(' ');
                            }
                        }
                    }
                    if choices.len() > 200 {
                        list.push_str("...");
                    }
                    if !list.ends_with('\n') {
                        list.push('\n');
                    }
                    put(&list);
                    head();
                }
            }
            other => {
                if line.apply(other) && matches!(other, Key::Char(_) | Key::Backspace) {
                    at = history.entries.len();
                }
            }
        }
        let suggestion = if line.cursor == line.text.len() {
            history
                .suggestion(&line.text)
                .split('\n')
                .next()
                .unwrap_or("")
        } else {
            ""
        };
        draw(&line, suggestion);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(line: &mut Line, bytes: &[u8]) {
        let mut input = bytes.iter().copied();
        while let Some(first) = input.next() {
            line.apply(decode(first, || input.next()));
        }
    }

    #[test]
    fn editing_keys() {
        let mut line = Line::default();
        keys(&mut line, "echo ñandú dos".as_bytes());
        keys(&mut line, b"\x1bb\x1b[D\x7f");
        assert_eq!(line.text, "echo ñand dos");
        keys(&mut line, b"\x01\x1b[1;5C\x0b");
        assert_eq!(line.text, "echo");
        keys(&mut line, b"\x19\x15");
        assert_eq!(line.text, "");
        keys(&mut line, b"a b\x17c\x1b[H\x1b[3~");
        assert_eq!(line.text, " c");
    }

    #[test]
    fn history_suggestion_and_privacy() {
        let mut history = History::default();
        history.add("echo one");
        history.add(" secret");
        history.add("echo one");
        assert_eq!(history.entries, ["echo one"]);
        assert_eq!(history.suggestion("ec"), "ho one");
    }

    #[test]
    fn highlighting_completion_and_escaping() {
        let context = Context {
            commands: alloc::vec!["echo".to_string(), "env".to_string()],
            variables: alloc::vec!["HOME".to_string()],
            home: String::new(),
        };
        let colour = colours("nope; echo 'a' $X", &context);
        assert_eq!((colour[0], colour[6], colour[11]), ("31", "32", "33"));
        let mut line = Line::default();
        line.set("e");
        assert_eq!(complete(&mut line, &context), ["echo", "env"]);
        line.set("echo $HO");
        complete(&mut line, &context);
        assert_eq!(line.text, "echo $HOME");
        assert_eq!(escape("a\x1b[2J"), "a^[[2J");
        line.set("x");
        assert!(render("$ ", &line, "", &[], 80).ends_with("\x1b[3C"));
    }
}
