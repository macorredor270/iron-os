//! VT100/xterm terminal emulator (a subset): a grid of cells fed by the
//! output of a program on a pseudo-terminal, plus a compact scrollback.
//! Echo and line editing belong to the line discipline or the program.
//!
//! All output is hostile: parameters, strings and repeats are bounded, and
//! answers only ever contain numbers chosen here.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

/// Scrollback limit in lines ...
pub const SCROLLBACK: usize = 2000;
/// ... and in bytes of text and attributes; the oldest lines go first.
pub const SCROLLBACK_BYTES: usize = 1 << 20;
const MAX_COLS: usize = 500;
const MAX_ROWS: usize = 200;
const MAX_TITLE: usize = 128;
const MAX_REPLY: usize = 256;

pub const BOLD: u16 = 1;
pub const DIM: u16 = 2;
pub const ITALIC: u16 = 4;
pub const UNDERLINE: u16 = 8;
pub const REVERSE: u16 = 16;
pub const SELECTED: u16 = 32;

/// Colours: 0 is the default, `INDEXED | n` a palette entry and
/// `RGB | 0xrrggbb` a direct colour.
pub const INDEXED: u32 = 1 << 24;
pub const RGB: u32 = 2 << 24;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: u32,
    pub bg: u32,
    pub flags: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    /// `'\0'` is the second half of a wide character.
    pub ch: char,
    /// One combining mark, or `'\0'`.
    pub mark: char,
    pub style: Style,
}

const BLANK: Cell = Cell {
    ch: ' ',
    mark: '\0',
    style: Style {
        fg: 0,
        bg: 0,
        flags: 0,
    },
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Shape {
    #[default]
    Block,
    Underline,
    Bar,
}

/// Input the program has not taken yet.
#[derive(Default)]
pub struct Outbox(VecDeque<u8>);

impl Outbox {
    /// Most bytes kept for a program that does not read.
    pub const MAX: usize = 1 << 20;

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Queues `bytes` after what waits; all or nothing.
    pub fn push(&mut self, bytes: &[u8]) -> bool {
        let fits = bytes.len() <= Self::MAX - self.0.len();
        if fits {
            self.0.extend(bytes);
        }
        fits
    }

    /// Writes until done or `write` fails with `again`; any other error
    /// drops the queue and comes back.
    pub fn flush(
        &mut self,
        again: i64,
        mut write: impl FnMut(&[u8]) -> Result<usize, i64>,
    ) -> Result<(), i64> {
        while !self.0.is_empty() {
            match write(self.0.as_slices().0) {
                Ok(0) => return Ok(()),
                Ok(n) => drop(self.0.drain(..n.min(self.0.len()))),
                Err(e) if e == again => return Ok(()),
                Err(e) => {
                    *self = Self::default();
                    return Err(e);
                }
            }
        }
        // A large paste does not keep its memory.
        *self = Self::default();
        Ok(())
    }
}

/// The cursor on screen: column, row and shape.
pub type Caret = (usize, usize, Shape);

/// A scrollback line: its text and the styles as runs of cells.
struct Line {
    text: Box<str>,
    runs: Box<[(u16, Style)]>,
    /// Goes on in the next line.
    wrapped: bool,
}

impl Line {
    fn pack(cells: &[Cell], wrapped: bool) -> Line {
        let mut len = cells.len();
        while !wrapped && len > 0 && cells[len - 1] == BLANK {
            len -= 1;
        }
        let mut text = String::new();
        let mut runs: Vec<(u16, Style)> = Vec::new();
        for c in cells[..len].iter().filter(|c| c.ch != '\0') {
            text.push(c.ch);
            if c.mark != '\0' {
                text.push(c.mark);
            }
            match runs.last_mut() {
                Some(r) if r.1 == c.style => r.0 += 1,
                _ => runs.push((1, c.style)),
            }
        }
        Line {
            text: text.into_boxed_str(),
            runs: runs.into_boxed_slice(),
            wrapped,
        }
    }

    fn unpack(&self) -> Vec<Cell> {
        let mut out: Vec<Cell> = Vec::new();
        let mut runs = self.runs.iter();
        let (mut left, mut style) = (0, Style::default());
        for ch in self.text.chars() {
            let w = width(ch);
            if w == 0 {
                if let Some(c) = out.iter_mut().rev().find(|c| c.ch != '\0') {
                    c.mark = ch;
                }
                continue;
            }
            if left == 0 {
                (left, style) = runs.next().copied().unwrap_or((1, style));
            }
            left -= 1;
            out.push(Cell {
                ch,
                mark: '\0',
                style,
            });
            if w == 2 {
                out.push(Cell {
                    ch: '\0',
                    mark: '\0',
                    style,
                });
            }
        }
        out
    }

    fn bytes(&self) -> usize {
        size_of::<Line>() + self.text.len() + size_of_val(&*self.runs)
    }
}

/// Columns a character takes.
pub fn width(c: char) -> usize {
    match c as u32 {
        0x300..=0x36f
        | 0x1ab0..=0x1aff
        | 0x1dc0..=0x1dff
        | 0x200b..=0x200f
        | 0x20d0..=0x20ff
        | 0xfe00..=0xfe0f
        | 0xfe20..=0xfe2f
        | 0x1f3fb..=0x1f3ff
        | 0xe0000..=0xe01ef => 0,
        0x1100..=0x115f
        | 0x2e80..=0x303e
        | 0x3041..=0x33ff
        | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0xa000..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1f64f
        | 0x1f900..=0x1f9ff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    /// After an intermediate byte such as `ESC (`: one more to drop.
    EscSkip,
    Csi,
    Osc,
    /// DCS, APC, PM, SOS: ignored.
    Str,
    OscEsc,
    StrEsc,
}

#[derive(Clone, Copy, Default)]
struct Cursor {
    x: usize,
    y: usize,
    style: Style,
    /// The last column was written; the next character wraps.
    wrap: bool,
}

struct Screen {
    lines: Vec<Vec<Cell>>,
    wrapped: Vec<bool>,
}

impl Screen {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            lines: alloc::vec![alloc::vec![BLANK; cols]; rows],
            wrapped: alloc::vec![false; rows],
        }
    }

    fn fit(&mut self, cols: usize, rows: usize) {
        self.lines.resize(rows, Vec::new());
        self.wrapped.resize(rows, false);
        for l in &mut self.lines {
            l.resize(cols, BLANK);
        }
    }
}

/// An absolute line number (scrollback included) and a column.
type Spot = (u64, usize);

pub struct Terminal {
    pub cols: usize,
    pub rows: usize,
    screen: Screen,
    /// The main screen while the alternate one is shown.
    main: Option<Screen>,
    history: VecDeque<Line>,
    history_bytes: usize,
    /// Lines that have left the scrollback for good.
    dropped: u64,
    cursor: Cursor,
    saved: Cursor,
    main_saved: Cursor,
    /// Scroll region, both inclusive.
    top: usize,
    bottom: usize,
    tabs: Vec<bool>,
    autowrap: bool,
    visible: bool,
    pub shape: Shape,
    app_cursor: bool,
    /// The program asked for bracketed paste (`ESC [?2004h`).
    pub bracketed: bool,
    pub title: String,
    /// Answers to status requests, to be written to the program.
    pub reply: Vec<u8>,
    /// Lines scrolled back from the bottom.
    pub scroll: usize,
    select: Option<(Spot, Spot)>,
    state: State,
    params: [u16; 16],
    count: usize,
    /// `?`, `>` or a space-like intermediate of the current CSI.
    private: u8,
    inter: u8,
    osc: Vec<u8>,
    /// Character being decoded and continuation bytes still expected.
    utf8: (u32, u8),
    last: char,
    /// The program has finished.
    pub exited: bool,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.clamp(10, MAX_COLS);
        let rows = rows.clamp(3, MAX_ROWS);
        Self {
            cols,
            rows,
            screen: Screen::new(cols, rows),
            main: None,
            history: VecDeque::new(),
            history_bytes: 0,
            dropped: 0,
            cursor: Cursor::default(),
            saved: Cursor::default(),
            main_saved: Cursor::default(),
            top: 0,
            bottom: rows - 1,
            tabs: (0..MAX_COLS).map(|i| i % 8 == 0).collect(),
            autowrap: true,
            visible: true,
            shape: Shape::Block,
            app_cursor: false,
            bracketed: false,
            title: String::new(),
            reply: Vec::new(),
            scroll: 0,
            select: None,
            state: State::Ground,
            params: [0; 16],
            count: 0,
            private: 0,
            inter: 0,
            osc: Vec::new(),
            utf8: (0, 0),
            last: ' ',
            exited: false,
        }
    }

    pub fn alternate(&self) -> bool {
        self.main.is_some()
    }

    fn remember(&mut self, line: Line) {
        self.history_bytes += line.bytes();
        self.history.push_back(line);
        while self.history.len() > SCROLLBACK || self.history_bytes > SCROLLBACK_BYTES {
            let Some(old) = self.history.pop_front() else {
                break;
            };
            self.history_bytes -= old.bytes();
            self.dropped += 1;
        }
    }

    /// Changes the size; the main screen and the scrollback wrap again.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.clamp(10, MAX_COLS);
        let rows = rows.clamp(3, MAX_ROWS);
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        let alt = self.main.take();
        let (mut screen, cursor) = match alt {
            Some(main) => (main, self.main_saved),
            None => (
                core::mem::replace(&mut self.screen, Screen::new(0, 0)),
                self.cursor,
            ),
        };
        // Blank lines under the cursor are not content.
        let mut used = screen.lines.len();
        while used > cursor.y + 1 && screen.lines[used - 1].iter().all(|&c| c == BLANK) {
            used -= 1;
        }
        let mut logical: Vec<(Vec<Cell>, Option<usize>)> = Vec::new();
        let mut open = false;
        let history = core::mem::take(&mut self.history);
        self.history_bytes = 0;
        let old = history
            .iter()
            .map(|l| (l.unpack(), l.wrapped, false))
            .chain(
                screen
                    .lines
                    .drain(..used)
                    .zip(screen.wrapped.drain(..used))
                    .enumerate()
                    .map(|(y, (l, w))| (l, w, y == cursor.y)),
            );
        for (mut cells, wrapped, has_cursor) in old {
            if !open {
                logical.push((Vec::new(), None));
            }
            let Some(last) = logical.last_mut() else {
                continue;
            };
            if has_cursor {
                last.1 = Some(last.0.len() + cursor.x);
            }
            if !wrapped {
                while cells.last() == Some(&BLANK) {
                    cells.pop();
                }
            }
            last.0.append(&mut cells);
            open = wrapped;
        }
        let mut lines: Vec<(Vec<Cell>, bool)> = Vec::new();
        let mut at = (0, 0);
        for (cells, cursor) in logical {
            let mut start = 0;
            loop {
                let mut end = (start + cols).min(cells.len());
                // A wide character does not straddle two lines.
                if end < cells.len() && cells[end].ch == '\0' {
                    end -= 1;
                }
                let more = end < cells.len();
                if let Some(c) = cursor
                    && c >= start
                    && (c < end || !more)
                {
                    at = (lines.len(), (c - start).min(cols - 1));
                }
                lines.push((cells[start..end].to_vec(), more));
                if !more {
                    break;
                }
                start = end;
            }
        }
        let first = lines.len().saturating_sub(rows).min(at.0);
        let mut new = Screen::new(cols, rows);
        for (i, (cells, wrapped)) in lines.into_iter().enumerate() {
            if i < first {
                self.remember(Line::pack(&cells, wrapped));
            } else if i - first < rows {
                new.lines[i - first][..cells.len()].copy_from_slice(&cells);
                new.wrapped[i - first] = wrapped;
            }
        }
        let cursor = Cursor {
            x: at.1,
            y: at.0 - first,
            wrap: false,
            ..cursor
        };
        if self.alternate_saved() {
            self.screen.fit(cols, rows);
            self.main = Some(new);
            self.main_saved = cursor;
        } else {
            self.screen = new;
            self.cursor = cursor;
        }
        (self.cols, self.rows) = (cols, rows);
        (self.top, self.bottom) = (0, rows - 1);
        self.cursor.x = self.cursor.x.min(cols - 1);
        self.cursor.y = self.cursor.y.min(rows - 1);
        self.cursor.wrap = false;
        self.scroll = 0;
        self.select = None;
    }

    /// Whether `screen` still holds the alternate one during a resize.
    fn alternate_saved(&self) -> bool {
        !self.screen.lines.is_empty()
    }

    pub fn scroll_by(&mut self, back: isize) {
        let max = if self.alternate() {
            0
        } else {
            self.history.len() as isize
        };
        self.scroll = (self.scroll as isize).saturating_add(back).clamp(0, max) as usize;
    }

    /// Keys as typed, adjusted to what the program asked for.
    pub fn encode(&self, keys: &[u8]) -> Vec<u8> {
        let mut out = keys.to_vec();
        if self.app_cursor {
            for i in 0..out.len().saturating_sub(2) {
                if out[i] == 0x1b && out[i + 1] == b'[' && b"ABCDHF".contains(&out[i + 2]) {
                    out[i + 1] = b'O';
                }
            }
        }
        out
    }

    /// Pasted text. Controls are removed, so it cannot close the bracket;
    /// without bracketed paste line breaks become spaces: nothing runs by
    /// itself.
    pub fn paste(&self, text: &str) -> Vec<u8> {
        let mut out = String::new();
        if self.bracketed {
            out.push_str("\x1b[200~");
        }
        for c in text.chars() {
            match c {
                '\n' if self.bracketed => out.push('\r'),
                '\n' | '\t' if !self.bracketed => out.push(' '),
                '\t' => out.push('\t'),
                c if c.is_control() => {}
                c => out.push(c),
            }
        }
        if self.bracketed {
            out.push_str("\x1b[201~");
        }
        out.into_bytes()
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            let (acc, need) = self.utf8;
            if need > 0 {
                if b & 0xc0 == 0x80 {
                    let acc = acc << 6 | u32::from(b & 0x3f);
                    self.utf8 = (acc, need - 1);
                    if need == 1 {
                        self.input(char::from_u32(acc).unwrap_or('\u{fffd}'));
                    }
                    continue;
                }
                self.utf8 = (0, 0);
                self.input('\u{fffd}');
            }
            match b {
                0..=0x7f => self.input(b as char),
                0xc2..=0xdf => self.utf8 = (u32::from(b & 0x1f), 1),
                0xe0..=0xef => self.utf8 = (u32::from(b & 0x0f), 2),
                0xf0..=0xf4 => self.utf8 = (u32::from(b & 0x07), 3),
                _ => self.input('\u{fffd}'),
            }
        }
    }

    fn input(&mut self, c: char) {
        match (self.state, c) {
            (State::Osc, '\x07') => self.end_osc(),
            (State::Osc | State::Str, '\x18' | '\x1a') => self.state = State::Ground,
            (State::Osc, '\x1b') => self.state = State::OscEsc,
            (State::Str, '\x1b') => self.state = State::StrEsc,
            (State::Osc, _) => {
                if self.osc.len() + c.len_utf8() <= MAX_TITLE + 2 {
                    self.osc
                        .extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                }
            }
            (State::Str, _) => {}
            (State::OscEsc, _) => {
                self.end_osc();
                if c != '\\' {
                    self.state = State::Esc;
                    self.input(c);
                }
            }
            (State::StrEsc, _) => {
                self.state = State::Ground;
                if c != '\\' {
                    self.state = State::Esc;
                    self.input(c);
                }
            }
            (_, '\x1b') => self.state = State::Esc,
            (_, '\x18' | '\x1a') => self.state = State::Ground,
            (_, '\0'..='\x1f') => self.control(c),
            (_, '\x7f'..='\u{9f}') => {}
            (State::Ground, _) => self.print(c),
            (State::Esc, _) => self.escape(c),
            (State::EscSkip, _) => self.state = State::Ground,
            (State::Csi, '0'..='9') => {
                if self.count < self.params.len() {
                    let p = &mut self.params[self.count];
                    *p = p.saturating_mul(10).saturating_add(c as u16 - 48);
                }
            }
            (State::Csi, ';' | ':') => self.count = (self.count + 1).min(self.params.len()),
            (State::Csi, '<'..='?') => self.private = c as u8,
            (State::Csi, ' '..='/') => self.inter = c as u8,
            (State::Csi, '@'..='~') => {
                self.state = State::Ground;
                self.csi(c);
            }
            (State::Csi, _) => self.state = State::Ground,
        }
    }

    fn end_osc(&mut self) {
        self.state = State::Ground;
        if let [b'0' | b'2', b';', title @ ..] = self.osc.as_slice() {
            self.title = String::from_utf8_lossy(title)
                .chars()
                .filter(|c| !c.is_control())
                .collect();
        }
    }

    fn control(&mut self, c: char) {
        match c {
            '\x08' => {
                self.cursor.x = self.cursor.x.saturating_sub(1);
                self.cursor.wrap = false;
            }
            '\t' => self.tab(1),
            '\n' | '\x0b' | '\x0c' => self.index(),
            '\r' => {
                self.cursor.x = 0;
                self.cursor.wrap = false;
            }
            _ => {}
        }
    }

    fn tab(&mut self, n: usize) {
        for _ in 0..n.min(self.cols) {
            let next = (self.cursor.x + 1..self.cols).find(|&i| self.tabs[i]);
            self.cursor.x = next.unwrap_or(self.cols - 1);
        }
    }

    fn erased(&self) -> Cell {
        let mut c = BLANK;
        c.style.bg = self.cursor.style.bg;
        c
    }

    fn scroll_up(&mut self, top: usize, n: usize, keep: bool) {
        let blank = self.erased();
        for _ in 0..n.min(self.bottom + 1 - top) {
            if keep && top == 0 && !self.alternate() {
                let line = Line::pack(&self.screen.lines[0], self.screen.wrapped[0]);
                self.remember(line);
                // A scrolled back view stays on the same text.
                if self.scroll > 0 {
                    self.scroll = (self.scroll + 1).min(self.history.len());
                }
            }
            let mut line = self.screen.lines.remove(top);
            line.fill(blank);
            self.screen.lines.insert(self.bottom, line);
            self.screen.wrapped.remove(top);
            self.screen.wrapped.insert(self.bottom, false);
        }
    }

    fn scroll_down(&mut self, top: usize, n: usize) {
        let blank = self.erased();
        for _ in 0..n.min(self.bottom + 1 - top) {
            let mut line = self.screen.lines.remove(self.bottom);
            line.fill(blank);
            self.screen.lines.insert(top, line);
            self.screen.wrapped.remove(self.bottom);
            self.screen.wrapped.insert(top, false);
        }
    }

    fn index(&mut self) {
        self.cursor.wrap = false;
        if self.cursor.y == self.bottom {
            self.scroll_up(self.top, 1, true);
        } else if self.cursor.y + 1 < self.rows {
            self.cursor.y += 1;
        }
    }

    /// Blanks what is left of a wide character cut at column `x`.
    fn split(&mut self, x: usize) {
        let line = &mut self.screen.lines[self.cursor.y];
        if x > 0 && x < line.len() && line[x].ch == '\0' {
            line[x - 1].ch = ' ';
            line[x].ch = ' ';
        }
    }

    fn print(&mut self, c: char) {
        let w = width(c);
        if w == 0 {
            let line = &mut self.screen.lines[self.cursor.y];
            let mut x = self.cursor.x;
            if !self.cursor.wrap {
                x = x.saturating_sub(1);
            }
            if line[x].ch == '\0' {
                x = x.saturating_sub(1);
            }
            line[x].mark = c;
            return;
        }
        self.last = c;
        if self.cursor.wrap || self.cursor.x + w > self.cols {
            if self.autowrap {
                self.screen.wrapped[self.cursor.y] = true;
                self.cursor.x = 0;
                self.index();
            } else {
                self.cursor.x = self.cols - w;
            }
            self.cursor.wrap = false;
        }
        let x = self.cursor.x;
        self.split(x);
        self.split(x + w);
        let style = self.cursor.style;
        let line = &mut self.screen.lines[self.cursor.y];
        line[x] = Cell {
            ch: c,
            mark: '\0',
            style,
        };
        if w == 2 {
            line[x + 1] = Cell {
                ch: '\0',
                mark: '\0',
                style,
            };
        }
        if x + w >= self.cols {
            self.cursor.x = self.cols - 1;
            self.cursor.wrap = true;
        } else {
            self.cursor.x = x + w;
        }
    }

    fn escape(&mut self, c: char) {
        self.state = State::Ground;
        match c {
            '[' => {
                self.state = State::Csi;
                self.params = [0; 16];
                self.count = 0;
                self.private = 0;
                self.inter = 0;
            }
            ']' => {
                self.state = State::Osc;
                self.osc.clear();
            }
            'P' | 'X' | '^' | '_' => self.state = State::Str,
            ' '..='/' => self.state = State::EscSkip,
            '7' => self.saved = self.cursor,
            '8' => self.restore(),
            'D' => self.index(),
            'E' => {
                self.cursor.x = 0;
                self.index();
            }
            'H' => self.tabs[self.cursor.x] = true,
            'M' => {
                self.cursor.wrap = false;
                if self.cursor.y == self.top {
                    self.scroll_down(self.top, 1);
                } else {
                    self.cursor.y = self.cursor.y.saturating_sub(1);
                }
            }
            'c' => {
                let mut new = Terminal::new(self.cols, self.rows);
                new.history = core::mem::take(&mut self.history);
                new.history_bytes = self.history_bytes;
                new.dropped = self.dropped;
                *self = new;
            }
            _ => {}
        }
    }

    fn restore(&mut self) {
        self.cursor = self.saved;
        self.cursor.x = self.cursor.x.min(self.cols - 1);
        self.cursor.y = self.cursor.y.min(self.rows - 1);
    }

    fn answer(&mut self, text: &str) {
        if self.reply.len() + text.len() <= MAX_REPLY {
            self.reply.extend_from_slice(text.as_bytes());
        }
    }

    fn csi(&mut self, c: char) {
        let p = self.params;
        let a = usize::from(p[0]);
        let n = a.max(1);
        let (x, y) = (self.cursor.x, self.cursor.y);
        match (self.private, self.inter, c) {
            (b'?', 0, 'h' | 'l') => {
                for &mode in &p[..(self.count + 1).min(p.len())] {
                    self.mode(mode, c == 'h');
                }
                return;
            }
            (b'>', 0, 'c') => return self.answer("\x1b[>0;1;0c"),
            (0, b' ', 'q') => {
                self.shape = match a {
                    3 | 4 => Shape::Underline,
                    5 | 6 => Shape::Bar,
                    _ => Shape::Block,
                };
                return;
            }
            (0, 0, _) => {}
            _ => return,
        }
        match c {
            'm' => return self.sgr(),
            'c' if a == 0 => return self.answer("\x1b[?62;22c"),
            'n' if a == 5 => return self.answer("\x1b[0n"),
            'n' if a == 6 => {
                return self.answer(&alloc::format!("\x1b[{};{}R", y + 1, x + 1));
            }
            'b' => {
                // More than a screenful changes nothing visible.
                for _ in 0..n.min(self.cols * self.rows) {
                    self.print(self.last);
                }
                return;
            }
            's' => {
                self.saved = self.cursor;
                return;
            }
            'u' => return self.restore(),
            'g' => {
                match a {
                    0 => self.tabs[x] = false,
                    3 => self.tabs.fill(false),
                    _ => {}
                }
                return;
            }
            _ => {}
        }
        self.cursor.wrap = false;
        let last_row = self.rows - 1;
        let last_col = self.cols - 1;
        match c {
            'A' => {
                self.cursor.y = y
                    .saturating_sub(n)
                    .max(if y >= self.top { self.top } else { 0 })
            }
            'B' | 'e' => {
                let end = if y <= self.bottom {
                    self.bottom
                } else {
                    last_row
                };
                self.cursor.y = (y + n).min(end);
            }
            'C' | 'a' => self.cursor.x = (x + n).min(last_col),
            'D' => self.cursor.x = x.saturating_sub(n),
            'E' => (self.cursor.x, self.cursor.y) = (0, (y + n).min(last_row)),
            'F' => (self.cursor.x, self.cursor.y) = (0, y.saturating_sub(n)),
            'G' | '`' => self.cursor.x = (n - 1).min(last_col),
            'd' => self.cursor.y = (n - 1).min(last_row),
            'H' | 'f' => {
                self.cursor.y = (n - 1).min(last_row);
                self.cursor.x = usize::from(p[1].max(1) - 1).min(last_col);
            }
            'I' => self.tab(n),
            'Z' => {
                for _ in 0..n.min(self.cols) {
                    self.cursor.x = (0..self.cursor.x)
                        .rev()
                        .find(|&i| self.tabs[i])
                        .unwrap_or(0);
                }
            }
            'J' => {
                let blank = self.erased();
                let rows = match a {
                    0 => y + 1..self.rows,
                    1 => 0..y,
                    2 => 0..self.rows,
                    3 => {
                        self.dropped += self.history.len() as u64;
                        self.history.clear();
                        self.history_bytes = 0;
                        self.scroll = 0;
                        return;
                    }
                    _ => return,
                };
                for i in rows {
                    self.screen.lines[i].fill(blank);
                    self.screen.wrapped[i] = false;
                }
                if a < 2 {
                    self.erase_line(a);
                }
            }
            'K' => self.erase_line(a),
            '@' | 'P' | 'X' => {
                let blank = self.erased();
                let n = n.min(self.cols - x);
                self.split(x);
                if c != '@' {
                    self.split(x + n);
                }
                let line = &mut self.screen.lines[y][x..];
                let len = line.len();
                match c {
                    '@' => {
                        line.rotate_right(n);
                        line[..n].fill(blank);
                    }
                    'P' => {
                        line.rotate_left(n);
                        line[len - n..].fill(blank);
                    }
                    _ => line[..n].fill(blank),
                }
            }
            'L' | 'M' if (self.top..=self.bottom).contains(&y) => {
                if c == 'L' {
                    self.scroll_down(y, n);
                } else {
                    self.scroll_up(y, n, false);
                }
                self.cursor.x = 0;
            }
            'S' => self.scroll_up(self.top, n, true),
            'T' => self.scroll_down(self.top, n),
            'r' => {
                let top = n - 1;
                let bottom = match p[1] {
                    0 => last_row,
                    b => usize::from(b - 1).min(last_row),
                };
                if top < bottom {
                    (self.top, self.bottom) = (top, bottom);
                    (self.cursor.x, self.cursor.y) = (0, 0);
                }
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, how: usize) {
        let (x, y) = (self.cursor.x, self.cursor.y);
        let range = match how {
            0 => x..self.cols,
            1 => 0..x + 1,
            2 => 0..self.cols,
            _ => return,
        };
        self.split(range.start);
        self.split(range.end);
        let blank = self.erased();
        if range.end == self.cols {
            self.screen.wrapped[y] = false;
        }
        self.screen.lines[y][range].fill(blank);
    }

    fn mode(&mut self, mode: u16, on: bool) {
        match mode {
            1 => self.app_cursor = on,
            7 => self.autowrap = on,
            25 => self.visible = on,
            2004 => self.bracketed = on,
            1048 if on => self.saved = self.cursor,
            1048 => self.restore(),
            47 | 1047 | 1049 if on && !self.alternate() => {
                self.main_saved = self.cursor;
                let new = Screen::new(self.cols, self.rows);
                self.main = Some(core::mem::replace(&mut self.screen, new));
                self.scroll = 0;
                self.select = None;
            }
            47 | 1047 | 1049 if !on => {
                if let Some(main) = self.main.take() {
                    self.screen = main;
                    self.select = None;
                    if mode == 1049 {
                        self.cursor = self.main_saved;
                    }
                }
            }
            _ => {}
        }
    }

    fn sgr(&mut self) {
        let p = &self.params[..(self.count + 1).min(self.params.len())];
        let s = &mut self.cursor.style;
        let mut i = 0;
        while i < p.len() {
            match p[i] {
                0 => *s = Style::default(),
                1 => s.flags |= BOLD,
                2 => s.flags |= DIM,
                3 => s.flags |= ITALIC,
                4 => s.flags |= UNDERLINE,
                7 => s.flags |= REVERSE,
                22 => s.flags &= !(BOLD | DIM),
                23 => s.flags &= !ITALIC,
                24 => s.flags &= !UNDERLINE,
                27 => s.flags &= !REVERSE,
                v @ 30..=37 => s.fg = INDEXED | u32::from(v - 30),
                v @ 40..=47 => s.bg = INDEXED | u32::from(v - 40),
                v @ 90..=97 => s.fg = INDEXED | u32::from(v - 82),
                v @ 100..=107 => s.bg = INDEXED | u32::from(v - 92),
                39 => s.fg = 0,
                49 => s.bg = 0,
                v @ (38 | 48) => {
                    let byte = |k: usize| p.get(k).map_or(0, |&v| u32::from(v.min(255)));
                    let colour = match p.get(i + 1) {
                        Some(5) => {
                            i += 2;
                            INDEXED | byte(i)
                        }
                        Some(2) => {
                            i += 4;
                            RGB | byte(i - 2) << 16 | byte(i - 1) << 8 | byte(i)
                        }
                        _ => break,
                    };
                    if v == 38 {
                        s.fg = colour;
                    } else {
                        s.bg = colour;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// Absolute number of the first line shown.
    fn first(&self) -> u64 {
        self.dropped + (self.history.len() - self.scroll) as u64
    }

    /// An absolute line's cells and whether it goes on.
    fn line(&self, at: u64) -> (Vec<Cell>, bool) {
        let i = at.saturating_sub(self.dropped) as usize;
        if let Some(l) = self.history.get(i) {
            return (l.unpack(), l.wrapped);
        }
        let y = (i - self.history.len()).min(self.rows - 1);
        (self.screen.lines[y].clone(), self.screen.wrapped[y])
    }

    /// Selects from a click on a cell shown: a character, its word (2) or
    /// its line (3).
    pub fn select(&mut self, row: usize, col: usize, clicks: u8) {
        let at = self.first() + row.min(self.rows - 1) as u64;
        let col = col.min(self.cols - 1);
        let (mut from, mut to) = (col, col);
        if clicks == 2 {
            let (cells, _) = self.line(at);
            let word = |i: usize| {
                cells.get(i).is_some_and(|c| {
                    c.ch == '\0' || c.ch.is_alphanumeric() || "_-./~".contains(c.ch)
                })
            };
            if word(col) {
                while from > 0 && word(from - 1) {
                    from -= 1;
                }
                while word(to + 1) {
                    to += 1;
                }
            }
        } else if clicks == 3 {
            (from, to) = (0, self.cols - 1);
        }
        self.select = Some(((at, from), (at, to)));
    }

    pub fn select_to(&mut self, row: usize, col: usize) {
        let at = self.first() + row.min(self.rows - 1) as u64;
        if let Some(s) = &mut self.select {
            s.1 = (at, col.min(self.cols - 1));
        }
    }

    pub fn unselect(&mut self) {
        self.select = None;
    }

    fn span(&self) -> Option<(Spot, Spot)> {
        self.select.map(|(a, b)| (a.min(b), a.max(b)))
    }

    /// The selected text; wrapped lines come back as one.
    pub fn selected_text(&self) -> String {
        let mut out = String::new();
        let Some((from, to)) = self.span() else {
            return out;
        };
        let end = self.dropped + (self.history.len() + self.rows) as u64;
        for at in from.0.max(self.dropped)..=to.0.min(end - 1) {
            let (cells, wrapped) = self.line(at);
            let a = if at == from.0 { from.1 } else { 0 };
            let b = if at == to.0 { to.1 + 1 } else { usize::MAX };
            let start = out.len();
            for c in cells.iter().take(b).skip(a).filter(|c| c.ch != '\0') {
                out.push(c.ch);
                if c.mark != '\0' {
                    out.push(c.mark);
                }
            }
            if !wrapped {
                while out.len() > start && out.ends_with(' ') {
                    out.pop();
                }
                if at != to.0 {
                    out.push('\n');
                }
            }
        }
        out
    }

    /// The rows shown, exactly `cols` cells each, and the cursor as (column,
    /// row).
    pub fn view(&self) -> (Vec<Vec<Cell>>, Option<Caret>) {
        let first = self.first();
        let span = self.span();
        let rows = (0..self.rows)
            .map(|y| {
                let at = first + y as u64;
                let mut cells = self.line(at).0;
                cells.resize(self.cols, BLANK);
                if let Some((from, to)) = span {
                    for (x, c) in cells.iter_mut().enumerate() {
                        if (at, x) >= from && (at, x) <= to {
                            c.style.flags |= SELECTED;
                        }
                    }
                }
                cells
            })
            .collect();
        let cursor = (self.visible && !self.exited && self.scroll == 0).then_some((
            self.cursor.x,
            self.cursor.y,
            self.shape,
        ));
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &Terminal) -> Vec<String> {
        t.view()
            .0
            .iter()
            .map(|r| {
                let s: String = r.iter().filter(|c| c.ch != '\0').map(|c| c.ch).collect();
                String::from(s.trim_end())
            })
            .collect()
    }

    #[test]
    fn colours_cursor_and_split_utf8() {
        let mut t = Terminal::new(20, 3);
        for b in "\x1b[1;38;2;1;2;3;48;5;200mé\x1b[0m\x1b[2;3Hx漢e\u{301}".bytes() {
            t.feed(&[b]);
        }
        let (rows, cursor) = t.view();
        assert_eq!(rows[0][0].style.fg, RGB | 0x010203);
        assert_eq!(rows[0][0].style.bg, INDEXED | 200);
        assert_eq!(rows[0][0].style.flags, BOLD);
        assert_eq!(text(&t)[1], "  x漢e");
        assert_eq!((rows[1][4].ch, rows[1][5].mark), ('\0', '\u{301}'));
        assert_eq!(cursor, Some((6, 1, Shape::Block)));
    }

    #[test]
    fn wrapping_scrollback_and_resize() {
        let mut t = Terminal::new(10, 3);
        t.feed(b"abcdefghijklmno\r\n1\r\n2\r\n3");
        t.scroll_by(10);
        assert_eq!(text(&t), ["abcdefghij", "klmno", "1"]);
        t.resize(20, 3);
        t.scroll_by(10);
        assert_eq!(text(&t), ["abcdefghijklmno", "1", "2"]);
        t.scroll_by(-10);
        t.feed(b"4");
        assert_eq!(text(&t)[2], "34");
    }

    #[test]
    fn alternate_screen_comes_back() {
        let mut t = Terminal::new(20, 3);
        t.feed(b"shell$ \x1b[?1049h\x1b[2J\x1b[Heditor");
        assert_eq!(text(&t)[0], "editor");
        t.resize(30, 4);
        t.feed(b"\x1b[?1049l");
        assert_eq!(text(&t)[0], "shell$");
        assert_eq!(t.cursor.x, 7);
    }

    #[test]
    fn hostile_output_stays_bounded() {
        let mut t = Terminal::new(80, 24);
        t.feed(b"a\x1b[999999999b\x1b[99999999999;99999999999H\x1b[999999999L\x1b[999999999@");
        t.feed(b"\x1b]0;");
        t.feed(&[b'x'; 100_000]);
        t.feed(b"\x07\x1b[21t\x1b[20t");
        assert!(t.title.len() <= MAX_TITLE && t.osc.len() <= MAX_TITLE + 2);
        assert!(t.reply.is_empty(), "no title report");
        for _ in 0..2000 {
            t.feed(b"\x1b[6n\x1b[999999S");
        }
        assert!(t.reply.len() <= MAX_REPLY);
        assert!(t.history.len() <= SCROLLBACK && t.history_bytes <= SCROLLBACK_BYTES);
    }

    #[test]
    fn unsent_input_keeps_its_order() {
        let mut q = Outbox::default();
        let mut got = Vec::new();
        let mut room = 3;
        let mut write = |b: &[u8]| {
            let n = b.len().min(room);
            room -= n;
            got.extend_from_slice(&b[..n]);
            if n > 0 { Ok(n) } else { Err(11) }
        };
        assert!(q.push(b"paste"));
        q.flush(11, &mut write).unwrap();
        assert!(!q.is_empty() && q.push(b"key"));
        q.flush(11, |b| {
            got.extend_from_slice(b);
            Ok(b.len())
        })
        .unwrap();
        assert!(q.is_empty());
        assert_eq!(got, b"pastekey");
        assert!(!q.push(&alloc::vec![0; Outbox::MAX + 1]));
        q.push(b"x");
        assert_eq!(q.flush(11, |_| Err(5)), Err(5));
        assert!(q.is_empty());
    }

    #[test]
    fn selection_words_lines_and_paste() {
        let mut t = Terminal::new(10, 3);
        t.feed(b"ls /usr/bin\r\nok");
        t.select(0, 4, 2);
        assert_eq!(t.selected_text(), "/usr/bi");
        t.select(0, 1, 3);
        assert_eq!(t.selected_text(), "ls /usr/bi");
        t.select_to(2, 1);
        assert_eq!(t.selected_text(), "ls /usr/bin\nok");
        assert_eq!(t.paste("a\nb\x1b"), b"a b");
        t.feed(b"\x1b[?2004h\x1b[?1h");
        assert_eq!(t.paste("a\nb\x1b"), b"\x1b[200~a\rb\x1b[201~");
        assert_eq!(t.encode(b"\x1b[A"), b"\x1bOA");
    }
}
