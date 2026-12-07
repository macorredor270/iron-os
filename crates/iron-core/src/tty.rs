//! The console TTY: input from interrupt handlers, a line discipline and
//! blocking reads for processes.
//!
//! Drivers call [`input`] from their interrupt handlers (keyboard, serial
//! port). Readers block in the scheduler until input arrives:
//! - [`read`]: canonical mode (what a shell's `read(0, ...)` sees). Complete
//!   lines with local editing and echo: Backspace removes a whole UTF-8
//!   character (and its screen columns), Ctrl-U clears the line, Ctrl-D ends
//!   input (EOF on an empty line), Ctrl-C discards the line, escape sequences
//!   (arrow keys) are ignored.
//! - [`read_raw_byte`] / [`wait_for_input`]: raw bytes for the kernel's own
//!   terminal.
//! Raw mode for programs (termios) arrives with the full TTY layer (H7).

extern crate alloc;

use crate::sched;
use crate::sync::SpinLock;
use crate::text::{utf8, width};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

const RAW_CAPACITY: usize = 4096;
const LINE_CAPACITY: usize = 4096;

/// Pure line-editing state, testable on the host.
#[derive(Default)]
pub struct LineDiscipline {
    line: Vec<u8>,
    /// Completed input not yet consumed by a reader.
    ready: VecDeque<u8>,
    /// Ctrl-D on an empty line: the next read returns 0.
    end_of_file: bool,
    /// Inside an escape sequence: 1 after ESC, 2 inside CSI.
    escape: u8,
}

impl LineDiscipline {
    pub const fn new() -> Self {
        Self {
            line: Vec::new(),
            ready: VecDeque::new(),
            end_of_file: false,
            escape: 0,
        }
    }

    /// True when a read can complete without more input.
    pub fn readable(&self) -> bool {
        !self.ready.is_empty() || self.end_of_file
    }

    /// Takes up to `buffer.len()` bytes of completed input. `None` when a
    /// reader must wait; `Some(0)` is end of file.
    pub fn take(&mut self, buffer: &mut [u8]) -> Option<usize> {
        if self.ready.is_empty() {
            return if core::mem::take(&mut self.end_of_file) {
                Some(0)
            } else {
                None
            };
        }
        let count = buffer.len().min(self.ready.len());
        for slot in buffer.iter_mut().take(count) {
            *slot = self.ready.pop_front().unwrap_or(0);
        }
        Some(count)
    }

    fn erase_last(&mut self, echo: &mut impl FnMut(&[u8])) {
        if self.line.is_empty() {
            return;
        }
        let mut start = self.line.len() - 1;
        while start > 0 && self.line[start] & 0xc0 == 0x80 {
            start -= 1;
        }
        let columns = match utf8::decode_first(&self.line[start..]) {
            Ok((ch, _)) => width::char_width(ch),
            Err(_) => 1,
        };
        self.line.truncate(start);
        for _ in 0..columns {
            echo(b"\x08 \x08");
        }
    }

    /// Processes one input byte, echoing through `echo`.
    pub fn feed(&mut self, byte: u8, echo: &mut impl FnMut(&[u8])) {
        match self.escape {
            1 => {
                self.escape = if byte == b'[' || byte == b'O' { 2 } else { 0 };
                return;
            }
            2 => {
                if (0x40..=0x7e).contains(&byte) {
                    self.escape = 0;
                }
                return;
            }
            _ => {}
        }
        match byte {
            b'\r' | b'\n' => {
                echo(b"\r\n");
                self.ready.extend(self.line.drain(..));
                self.ready.push_back(b'\n');
            }
            0x08 | 0x7f => self.erase_last(echo),
            0x15 => {
                while !self.line.is_empty() {
                    self.erase_last(echo);
                }
            }
            0x04 => {
                if self.line.is_empty() {
                    self.end_of_file = true;
                } else {
                    self.ready.extend(self.line.drain(..));
                }
            }
            0x03 => {
                echo(b"^C\r\n");
                self.line.clear();
            }
            0x1b => self.escape = 1,
            byte if byte < 0x20 && byte != b'\t' => {}
            byte => {
                if self.line.len() < LINE_CAPACITY {
                    self.line.push(byte);
                    echo(&[byte]);
                } else {
                    echo(b"\x07");
                }
            }
        }
    }
}

struct Raw {
    bytes: [u8; RAW_CAPACITY],
    head: usize,
    length: usize,
}

static RAW: SpinLock<Raw> = SpinLock::new(Raw {
    bytes: [0; RAW_CAPACITY],
    head: 0,
    length: 0,
});
static DISCIPLINE: SpinLock<LineDiscipline> = SpinLock::new(LineDiscipline::new());
static OUTPUT: SpinLock<Option<fn(&[u8])>> = SpinLock::new(None);

fn channel() -> usize {
    &RAW as *const _ as usize
}

/// Sets the console output used for echo.
pub fn init(output: fn(&[u8])) {
    *OUTPUT.lock() = Some(output);
}

fn echo(bytes: &[u8]) {
    let output = *OUTPUT.lock();
    if let Some(output) = output {
        output(bytes);
    }
}

/// Called by drivers (normally from interrupt handlers) with new input.
pub fn input(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    sched::without_interrupts(|| {
        let mut raw = RAW.lock();
        for &byte in bytes {
            if raw.length == RAW_CAPACITY {
                break; // full: drop, like a real UART overrun
            }
            let tail = (raw.head + raw.length) % RAW_CAPACITY;
            raw.bytes[tail] = byte;
            raw.length += 1;
        }
    });
    sched::wake(channel());
    crate::files::wake_poll();
}

fn pop_raw() -> Option<u8> {
    sched::without_interrupts(|| {
        let mut raw = RAW.lock();
        if raw.length == 0 {
            return None;
        }
        let byte = raw.bytes[raw.head];
        raw.head = (raw.head + 1) % RAW_CAPACITY;
        raw.length -= 1;
        Some(byte)
    })
}

fn raw_pending() -> bool {
    RAW.lock().length != 0
}

/// Next raw input byte without waiting (kernel terminal).
pub fn read_raw_byte() -> Option<u8> {
    pop_raw()
}

/// Blocks until raw input is available.
pub fn wait_for_input() {
    sched::wait_until(channel(), raw_pending);
}

fn drain_raw() {
    while let Some(byte) = pop_raw() {
        let mut echoes: Vec<u8> = Vec::new();
        DISCIPLINE
            .lock()
            .feed(byte, &mut |bytes: &[u8]| echoes.extend_from_slice(bytes));
        echo(&echoes);
    }
}

/// True if a canonical `read` on `/dev/console` would complete without blocking.
pub fn poll_readable() -> bool {
    drain_raw();
    DISCIPLINE.lock().readable()
}

/// Canonical read for processes: blocks until a line (or end of file) is
/// ready and returns up to `buffer.len()` bytes of it; the rest stays for
/// the next read. A zero-length read returns 0 at once, like Linux.
/// Only one reader is expected at a time (the foreground program).
pub fn read(buffer: &mut [u8]) -> usize {
    if buffer.is_empty() {
        return 0;
    }
    loop {
        drain_raw();
        if let Some(count) = DISCIPLINE.lock().take(buffer) {
            return count;
        }
        wait_for_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::string::String;

    fn feed(discipline: &mut LineDiscipline, input: &[u8]) -> String {
        let mut echoed = Vec::new();
        for &byte in input {
            discipline.feed(byte, &mut |bytes: &[u8]| echoed.extend_from_slice(bytes));
        }
        String::from_utf8(echoed).unwrap()
    }

    fn take_all(discipline: &mut LineDiscipline) -> Option<String> {
        let mut buffer = [0u8; 64];
        discipline
            .take(&mut buffer)
            .map(|count| String::from_utf8(buffer[..count].to_vec()).unwrap())
    }

    #[test]
    fn lines_are_edited_and_echoed() {
        let mut discipline = LineDiscipline::new();
        assert_eq!(feed(&mut discipline, "añ😀".as_bytes()), "añ😀");
        assert_eq!(take_all(&mut discipline), None); // no newline yet
        // Backspace removes the emoji (two columns) and then ñ (one).
        assert_eq!(
            feed(&mut discipline, b"\x7f\x7f"),
            "\x08 \x08\x08 \x08\x08 \x08"
        );
        assert_eq!(feed(&mut discipline, b"b\x1b[Dc\r"), "bc\r\n");
        assert_eq!(take_all(&mut discipline).as_deref(), Some("abc\n"));
        assert!(!discipline.readable());
    }

    #[test]
    fn control_keys_and_end_of_file() {
        let mut discipline = LineDiscipline::new();
        assert_eq!(feed(&mut discipline, b"xy\x15"), "xy\x08 \x08\x08 \x08");
        assert_eq!(feed(&mut discipline, b"zz\x03"), "zz^C\r\n");
        assert_eq!(take_all(&mut discipline), None);
        feed(&mut discipline, b"ok\x04"); // Ctrl-D with text: deliver it
        assert_eq!(take_all(&mut discipline).as_deref(), Some("ok"));
        feed(&mut discipline, b"\x04"); // Ctrl-D on an empty line: EOF
        assert_eq!(take_all(&mut discipline).as_deref(), Some(""));
        assert_eq!(take_all(&mut discipline), None);
    }

    #[test]
    fn small_reads_consume_a_line_in_pieces() {
        let mut discipline = LineDiscipline::new();
        feed(&mut discipline, b"hola\n");
        let mut buffer = [0u8; 3];
        assert_eq!(discipline.take(&mut buffer), Some(3));
        assert_eq!(&buffer, b"hol");
        assert_eq!(discipline.take(&mut buffer), Some(2));
        assert_eq!(&buffer[..2], b"a\n");
    }
}
