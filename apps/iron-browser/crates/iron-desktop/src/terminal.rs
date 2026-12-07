//! Text terminal for desktop windows: a character grid with scrollback fed
//! by a program's output (UTF-8, `\n`, `\r`, backspace, tabs and the ANSI
//! sequences shells commonly print), plus a local edit line.
//!
//! The program is connected through pipes (IRON OS has no pseudo-terminals
//! yet), so the terminal echoes and edits the line itself and sends it on
//! Enter, like a canonical-mode TTY.

use alloc::string::String;
use alloc::vec::Vec;

/// Lines kept, including those scrolled out of view.
pub const SCROLLBACK: usize = 1000;
/// Longest edit line.
pub const MAX_INPUT: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Escape {
    None,
    /// After `ESC`.
    Start,
    /// Inside `ESC [`, collecting parameter bytes.
    Csi,
    /// Inside `ESC ]` (title etc.), until BEL or `ESC \`.
    Osc,
}

pub struct Terminal {
    pub cols: usize,
    pub rows: usize,
    lines: Vec<Vec<char>>,
    col: usize,
    /// Line being typed (not yet sent).
    pub input: String,
    /// Lines scrolled back from the bottom.
    pub scroll: usize,
    escape: Escape,
    params: Vec<u8>,
    utf8: Vec<u8>,
    /// The program has finished.
    pub exited: bool,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize) -> Self {
        Self {
            cols: cols.max(10),
            rows: rows.max(3),
            lines: alloc::vec![Vec::new()],
            col: 0,
            input: String::new(),
            scroll: 0,
            escape: Escape::None,
            params: Vec::new(),
            utf8: Vec::new(),
            exited: false,
        }
    }

    fn new_line(&mut self) {
        self.lines.push(Vec::new());
        if self.lines.len() > SCROLLBACK {
            self.lines.remove(0);
        }
        self.col = 0;
    }

    fn put(&mut self, c: char) {
        if self.col >= self.cols {
            self.new_line();
        }
        let line = self.lines.last_mut().expect("at least one line");
        if line.len() <= self.col {
            line.resize(self.col, ' ');
            line.push(c);
        } else {
            line[self.col] = c;
        }
        self.col += 1;
    }

    fn csi(&mut self, last: u8) {
        let first: usize = core::str::from_utf8(&self.params)
            .ok()
            .and_then(|p| p.split(';').next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        match last {
            // Erase display: 2 (all) or 3 (all + scrollback) clears.
            b'J' if first >= 2 => {
                self.lines.clear();
                self.lines.push(Vec::new());
                self.col = 0;
            }
            // Erase to the end of the line.
            b'K' => {
                if let Some(line) = self.lines.last_mut() {
                    line.truncate(self.col);
                }
            }
            // Cursor to column 1 of the current line (home goes there too:
            // the grid has no addressable rows).
            b'H' | b'G' if first <= 1 => self.col = 0,
            _ => {} // colours (m) and other controls are ignored
        }
    }

    /// Feeds program output.
    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match self.escape {
                Escape::Start => {
                    self.escape = match b {
                        b'[' => {
                            self.params.clear();
                            Escape::Csi
                        }
                        b']' => Escape::Osc,
                        _ => Escape::None,
                    };
                    continue;
                }
                Escape::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        self.escape = Escape::None;
                        self.csi(b);
                    } else if self.params.len() < 32 {
                        self.params.push(b);
                    }
                    continue;
                }
                Escape::Osc => {
                    if b == 0x07 || b == b'\\' {
                        self.escape = Escape::None;
                    }
                    continue;
                }
                Escape::None => {}
            }
            if !self.utf8.is_empty() || b >= 0x80 {
                self.utf8.push(b);
                match core::str::from_utf8(&self.utf8) {
                    Ok(s) => {
                        let c = s.chars().next().unwrap_or('?');
                        self.utf8.clear();
                        self.put(c);
                    }
                    Err(e) if e.error_len().is_some() || self.utf8.len() >= 4 => {
                        self.utf8.clear();
                        self.put('?');
                    }
                    Err(_) => {}
                }
                continue;
            }
            match b {
                0x1b => self.escape = Escape::Start,
                b'\n' => self.new_line(),
                b'\r' => self.col = 0,
                0x08 => self.col = self.col.saturating_sub(1),
                b'\t' => {
                    let next = (self.col / 8 + 1) * 8;
                    while self.col < next.min(self.cols) {
                        self.put(' ');
                    }
                }
                0x07 => {}
                b if b < 0x20 || b == 0x7f => {}
                b => self.put(b as char),
            }
        }
        self.scroll = 0;
    }

    /// Adds a typed character to the edit line.
    pub fn type_char(&mut self, c: char) {
        if self.input.len() < MAX_INPUT {
            self.input.push(c);
        }
        self.scroll = 0;
    }

    /// Ends the edit line: shows it and returns the bytes to send.
    pub fn enter(&mut self) -> Vec<u8> {
        let mut line = core::mem::take(&mut self.input);
        line.push('\n');
        self.feed(line.as_bytes());
        line.into_bytes()
    }

    pub fn backspace(&mut self) {
        self.input.pop();
    }

    pub fn scroll_by(&mut self, lines: isize) {
        let max = self.lines.len().saturating_sub(self.rows);
        self.scroll = (self.scroll as isize + lines).clamp(0, max as isize) as usize;
    }

    /// The visible rows, the last one followed by the edit line, and the
    /// cursor position (column, row) when the bottom is visible.
    pub fn view(&self) -> (Vec<String>, Option<(usize, usize)>) {
        let mut all: Vec<String> = self.lines.iter().map(|l| l.iter().collect()).collect();
        // The edit line continues the program's current line (the prompt).
        let last = all.len() - 1;
        let mut tail = all[last].clone();
        let pad = self.col.saturating_sub(tail.chars().count());
        tail.extend(core::iter::repeat_n(' ', pad));
        let prefix: String = tail.chars().take(self.col).collect();
        let mut current = prefix;
        current.push_str(&self.input);
        all.truncate(last);
        // Wrap the current line to the width.
        let chars: Vec<char> = current.chars().collect();
        if chars.is_empty() {
            all.push(String::new());
        }
        for chunk in chars.chunks(self.cols) {
            all.push(chunk.iter().collect());
        }
        let cursor_col = chars.len() % self.cols;
        if !chars.is_empty() && cursor_col == 0 {
            all.push(String::new());
        }
        let bottom = all.len() - self.scroll.min(all.len().saturating_sub(1));
        let top = bottom.saturating_sub(self.rows);
        let cursor = (self.scroll == 0 && !self.exited).then(|| (cursor_col, bottom - 1 - top));
        (all[top..bottom].to_vec(), cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prints_lines_tabs_and_ignores_colours() {
        let mut t = Terminal::new(20, 4);
        t.feed(b"\x1b[1;36miron\x1b[0m / $ ");
        let (rows, cursor) = t.view();
        assert_eq!(rows, ["iron / $ "]);
        assert_eq!(cursor, Some((9, 0)));
        t.type_char('l');
        t.type_char('s');
        assert_eq!(t.view().0, ["iron / $ ls"]);
        assert_eq!(t.enter(), b"ls\n");
        t.feed("a\tb\r\nñandú\n".as_bytes());
        let (rows, cursor) = t.view();
        assert_eq!(rows, ["iron / $ ls", "a       b", "ñandú", ""]);
        assert_eq!(cursor, Some((0, 3)));
    }

    #[test]
    fn wraps_scrolls_and_clears() {
        let mut t = Terminal::new(10, 3);
        t.feed(b"0123456789abc\nx\ny\nz");
        assert_eq!(t.view().0, ["x", "y", "z"]);
        t.scroll_by(2);
        assert_eq!(t.view().0, ["0123456789", "abc", "x"]);
        assert_eq!(t.view().1, None);
        t.feed(b"\x1b[2J\x1b[Hlimpio");
        assert_eq!(t.view().0, ["limpio"]);
        t.feed("\x1b]0;título\x07ok\x08\x08OK".as_bytes());
        assert_eq!(t.view().0, ["limpioOK"]);
    }
}
