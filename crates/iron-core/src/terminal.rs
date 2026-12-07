//! Architecture-independent serial terminal with UTF-8 line editing.

use crate::Console;
use crate::text::{utf8, utf16, width};

/// Line buffer size in bytes (up to 128 four-byte characters).
const LINE_CAPACITY: usize = 512;

pub fn write_str<C: Console>(console: &mut C, text: &str) {
    for byte in text.bytes() {
        if byte == b'\n' {
            console.write_byte(b'\r');
        }
        console.write_byte(byte);
    }
}

fn write_hex<C: Console>(console: &mut C, value: u32, digits: u32) {
    for shift in (0..digits).rev() {
        let digit = ((value >> (shift * 4)) & 0xf) as u8;
        console.write_byte(if digit < 10 {
            b'0' + digit
        } else {
            b'A' + digit - 10
        });
    }
}

fn write_decimal<C: Console>(console: &mut C, mut value: usize) {
    let mut digits = [0u8; 20];
    let mut used = 0;
    loop {
        digits[used] = b'0' + (value % 10) as u8;
        used += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for &digit in digits[..used].iter().rev() {
        console.write_byte(digit);
    }
}

/// Writes a log message with its leading tag coloured.
pub fn write_log<C: Console>(console: &mut C, text: &str) {
    crate::style::write_log(text, |part| write_str(console, part));
}

fn report<C: Console>(console: &mut C, passed: bool, name: &str) {
    write_log(console, if passed { "[OK] " } else { "[FAIL] " });
    write_str(console, name);
    write_str(
        console,
        if passed {
            " self-test passed\n"
        } else {
            " self-test failed\n"
        },
    );
}

fn spaces<C: Console>(console: &mut C, count: usize) {
    for _ in 0..count {
        console.write_byte(b' ');
    }
}

fn field<C: Console>(console: &mut C, label: &str) {
    use crate::style::{CYAN, RESET};
    write_str(console, "  ");
    write_str(console, CYAN);
    write_str(console, label);
    write_str(console, RESET);
    spaces(console, 10usize.saturating_sub(label.len()));
}

fn write_mib<C: Console>(console: &mut C, bytes: u64) {
    write_decimal(console, (bytes >> 20) as usize);
    write_str(console, " MiB");
}

/// Welcome banner in the style of fastfetch: the IRON logo, the machine and
/// the state of every component. Fits a 80x25 VGA text screen (23 rows,
/// prompt included).
pub fn banner<C: Console>(console: &mut C, version: &str, architecture: &str) {
    use crate::style::{BOLD_WHITE, GREEN, GREY, RESET};
    let info = console.system_info();
    write_str(console, "\n");
    let indent = 80usize.saturating_sub(crate::logo::WIDTH) / 2;
    for line in crate::logo::LINES {
        spaces(console, indent);
        write_str(console, line);
        write_str(console, "\n");
    }
    write_str(console, "\n  ");
    write_str(console, BOLD_WHITE);
    write_str(console, "IRON OS ");
    write_str(console, version);
    write_str(console, RESET);
    write_str(console, GREY);
    write_str(console, " · ");
    write_str(console, RESET);
    write_str(console, "IRON Core");
    write_str(console, GREY);
    write_str(console, " · ");
    write_str(console, RESET);
    write_str(console, architecture);
    write_str(console, "\n  ");
    write_str(console, GREY);
    write_str(console, "──────────────────────────────────────────────");
    write_str(console, RESET);
    write_str(console, "\n");

    field(console, "CPU");
    write_str(console, info.cpu());
    write_str(console, "\n");
    field(console, "Memory");
    match console.memory_info() {
        Some(memory) => {
            write_mib(
                console,
                memory.usable_bytes.saturating_sub(memory.free_frame_bytes),
            );
            write_str(console, " used / ");
            write_mib(console, memory.usable_bytes);
        }
        None => write_str(console, "not managed"),
    }
    write_str(console, "\n");
    field(console, "Uptime");
    match console.uptime_ms() {
        Some(milliseconds) => {
            write_decimal(console, (milliseconds / 1000) as usize);
            write_str(console, ".");
            let hundredths = (milliseconds % 1000 / 10) as usize;
            if hundredths < 10 {
                write_str(console, "0");
            }
            write_decimal(console, hundredths);
            write_str(console, " s");
        }
        None => write_str(console, "no timer"),
    }
    write_str(console, "\n");
    field(console, "Boot");
    write_str(console, info.boot);
    write_str(console, "\n");
    field(console, "Console");
    write_str(console, info.console);
    write_str(console, "\n");

    // Components, wrapped at 76 columns.
    field(console, "Status");
    let mut column = 12;
    let guardian = [("IRON Guardian", true)];
    let extra: &[(&str, bool)] = if info.guardian { &guardian } else { &[] };
    // Working components first, then the pending ones.
    let all = || info.components.iter().chain(extra);
    let ordered = all()
        .filter(|(_, working)| *working)
        .chain(all().filter(|(_, working)| !*working));
    for &(name, working) in ordered {
        let width = name.len() + 4;
        if column + width > 76 {
            write_str(console, "\n");
            spaces(console, 12);
            column = 12;
        }
        write_str(console, if working { GREEN } else { GREY });
        write_str(console, if working { "✓ " } else { "○ " });
        write_str(console, name);
        write_str(console, RESET);
        write_str(console, "  ");
        column += width;
    }
    write_str(console, "\n");

    // Colour palette, like fastfetch: 8 normal and 8 bright colours.
    spaces(console, 12);
    for bright in [false, true] {
        for colour in 0..8u8 {
            write_str(console, "\x1b[");
            write_str(console, if bright { "9" } else { "3" });
            console.write_byte(b'0' + colour);
            write_str(console, "m██");
        }
    }
    write_str(console, RESET);
    write_str(console, "\n\n  Type ");
    write_str(console, BOLD_WHITE);
    write_str(console, "help");
    write_str(console, RESET);
    write_str(console, " to list the commands.\n\n");
}

pub fn run<C: Console>(console: &mut C, version: &str, architecture: &str) -> ! {
    report(console, crate::crypto::self_test(), "SHA-256");
    report(console, crate::ssh::self_test(), "SSH framing");
    report(console, crate::text::self_test(), "UTF-8/UTF-16");
    banner(console, version, architecture);
    let mut editor = LineEditor::new();
    loop {
        write_prompt(console);
        loop {
            let Some(byte) = console.read_byte() else {
                console.idle();
                continue;
            };
            if editor.feed(console, byte) {
                break;
            }
        }
        execute(console, editor.line(), version, architecture);
        editor.clear();
    }
}

/// `iron ❯`, or `iron /tmp ❯` outside the root directory.
fn write_prompt<C: Console>(console: &mut C) {
    #[cfg(feature = "alloc")]
    if let Some(directory) = crate::fileshell::prompt_directory() {
        write_str(console, "\x1b[1;96miron\x1b[0m \x1b[1;94m");
        write_str(console, &directory);
        write_str(console, "\x1b[0m \x1b[1;93m❯\x1b[0m ");
        return;
    }
    write_str(console, crate::style::PROMPT);
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Escape {
    None,
    /// ESC received.
    Start,
    /// Inside a CSI (`ESC [`) sequence, waiting for its final byte.
    Csi,
}

/// Line editor that only ever stores complete, valid UTF-8 characters.
pub struct LineEditor {
    buffer: [u8; LINE_CAPACITY],
    used: usize,
    decoder: utf8::Decoder,
    escape: Escape,
}

impl Default for LineEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl LineEditor {
    pub const fn new() -> Self {
        Self {
            buffer: [0; LINE_CAPACITY],
            used: 0,
            decoder: utf8::Decoder::new(),
            escape: Escape::None,
        }
    }

    /// The current line. Always valid UTF-8 by construction.
    pub fn line(&self) -> &str {
        utf8::to_str(&self.buffer[..self.used]).unwrap_or("")
    }

    pub fn clear(&mut self) {
        self.used = 0;
        self.decoder.reset();
        self.escape = Escape::None;
    }

    /// Processes one input byte. Returns true when a line is complete.
    pub fn feed<C: Console>(&mut self, console: &mut C, byte: u8) -> bool {
        // Swallow ANSI escape sequences (arrow keys, etc.) for now.
        match self.escape {
            Escape::Start => {
                self.escape = if byte == b'[' {
                    Escape::Csi
                } else {
                    Escape::None
                };
                return false;
            }
            Escape::Csi => {
                if (0x40..=0x7e).contains(&byte) {
                    self.escape = Escape::None;
                }
                return false;
            }
            Escape::None => {}
        }

        match self.decoder.push(byte) {
            utf8::Step::Pending => false,
            utf8::Step::Char(ch) => self.handle(console, ch),
            utf8::Step::Invalid => {
                console.write_byte(0x07);
                false
            }
            utf8::Step::InvalidThen(ch) => {
                console.write_byte(0x07);
                self.handle(console, ch)
            }
        }
    }

    fn handle<C: Console>(&mut self, console: &mut C, ch: char) -> bool {
        match ch {
            '\r' | '\n' => {
                write_str(console, "\r\n");
                true
            }
            '\u{8}' | '\u{7f}' => {
                self.erase_last(console);
                false
            }
            '\u{3}' => {
                // Ctrl-C: abandon the line.
                write_str(console, "^C\r\n");
                self.used = 0;
                true
            }
            '\u{15}' => {
                // Ctrl-U: erase the whole line.
                while self.used > 0 {
                    self.erase_last(console);
                }
                false
            }
            '\u{1b}' => {
                self.escape = Escape::Start;
                false
            }
            ch if (ch as u32) < 0x20 || (0x80..0xa0).contains(&(ch as u32)) => false,
            ch => {
                let mut bytes = [0u8; 4];
                let encoded = utf8::encode(ch, &mut bytes);
                if self.used + encoded.len() > self.buffer.len() {
                    console.write_byte(0x07);
                    return false;
                }
                self.buffer[self.used..self.used + encoded.len()].copy_from_slice(encoded);
                self.used += encoded.len();
                for &byte in encoded {
                    console.write_byte(byte);
                }
                false
            }
        }
    }

    /// Removes the last whole character and erases its terminal columns.
    fn erase_last<C: Console>(&mut self, console: &mut C) {
        if self.used == 0 {
            return;
        }
        let mut start = self.used - 1;
        while start > 0 && (self.buffer[start] & 0xc0) == 0x80 {
            start -= 1;
        }
        let columns = match utf8::decode_first(&self.buffer[start..self.used]) {
            Ok((ch, _)) => width::char_width(ch),
            Err(_) => 1,
        };
        self.used = start;
        for _ in 0..columns {
            write_str(console, "\x08 \x08");
        }
    }
}

fn execute<C: Console>(console: &mut C, line: &str, version: &str, architecture: &str) {
    let line = line.trim_matches(' ');
    if line.is_empty() {
        return;
    }
    let (command, arguments) = match line.find(' ') {
        Some(index) => (&line[..index], line[index + 1..].trim_start_matches(' ')),
        None => (line, ""),
    };
    match command {
        "help" => {
            write_str(
                console,
                "Built-ins: help, version, clear, cd [dir], mem, uptime, ps, echo <text>, unicode <text>, utf-test, crypto-test, ssh-info, halt\n",
            );
            #[cfg(feature = "alloc")]
            write_str(
                console,
                "Programs (/bin): ls, cat, echo, pwd, mkdir, rmdir, rm, mv, ln, touch, stat, uname, true, false, run <prog> [args...]\n",
            );
        }
        "version" => {
            write_str(console, "IRON OS ");
            write_str(console, version);
            write_str(console, " | ");
            write_str(console, architecture);
            write_str(console, " | Rust no_std\n");
        }
        "clear" => write_str(console, "\x1b[2J\x1b[H"),
        "echo" => {
            #[cfg(feature = "alloc")]
            if crate::process::try_exec("echo", arguments).is_some() {
                return;
            }
            write_str(console, arguments);
            write_str(console, "\n");
        }
        "unicode" => describe(console, arguments),
        "uptime" => match console.uptime_ms() {
            Some(milliseconds) => {
                write_str(console, "up ");
                write_decimal(console, (milliseconds / 1000) as usize);
                write_str(console, ".");
                let fraction = (milliseconds % 1000) as usize;
                if fraction < 100 {
                    write_str(console, "0");
                }
                if fraction < 10 {
                    write_str(console, "0");
                }
                write_decimal(console, fraction);
                write_str(console, " s\n");
            }
            None => write_str(console, "No timer on this architecture\n"),
        },
        #[cfg(feature = "alloc")]
        "ps" if crate::sched::is_initialized() => {
            write_str(console, "  ID  STATE     TICKS  NAME\n");
            crate::sched::for_each_thread(|thread| {
                write_str(console, if thread.current { "* " } else { "  " });
                let id = thread.id as usize;
                if id < 10 {
                    write_str(console, " ");
                }
                write_decimal(console, id);
                write_str(console, "  ");
                write_str(console, thread.state.name());
                for _ in thread.state.name().len()..10 {
                    write_str(console, " ");
                }
                write_decimal(console, thread.ticks as usize);
                write_str(console, "  ");
                write_str(console, &thread.name);
                write_str(console, "\n");
            });
            write_str(console, "context switches: ");
            write_decimal(console, crate::sched::context_switches() as usize);
            write_str(console, "\n");
        }
        "mem" => match console.memory_info() {
            Some(info) => {
                write_str(console, "RAM usable: ");
                write_decimal(console, (info.usable_bytes >> 20) as usize);
                write_str(console, " MiB | frames free: ");
                write_decimal(console, (info.free_frame_bytes >> 20) as usize);
                write_str(console, " MiB | heap: ");
                write_decimal(console, info.heap_used_bytes >> 10);
                write_str(console, " KiB used of ");
                write_decimal(console, info.heap_bytes >> 10);
                write_str(console, " KiB, ");
                write_decimal(console, info.heap_free_blocks);
                write_str(console, " free blocks\n");
            }
            None => write_str(
                console,
                "Memory management not enabled on this architecture\n",
            ),
        },
        "utf-test" => {
            if crate::text::self_test() {
                write_log(console, "[PASS] UTF-8/UTF-16 known-answer tests\n");
            } else {
                write_log(console, "[FAIL] UTF-8/UTF-16 self-test\n");
            }
        }
        "crypto-test" => {
            if crate::crypto::self_test() {
                write_log(console, "[PASS] SHA-256 known-answer tests\n");
            } else {
                write_log(console, "[FAIL] SHA-256 self-test\n");
            }
        }
        "ssh-info" => {
            write_str(
                console,
                "IRON SSH: RFC 4253 packet framing only; no key exchange, authentication or network service.\n",
            );
            if crate::ssh::self_test() {
                write_log(console, "[PASS] SSH packet framing test\n");
            } else {
                write_log(console, "[FAIL] SSH packet framing test\n");
            }
        }
        "halt" => {
            write_str(console, "CPU halted. Reset the machine to continue.\n");
            console.halt();
        }
        #[cfg(feature = "alloc")]
        _ if crate::fileshell::command(command, arguments, &mut |text| {
            write_str(console, text)
        }) => {}
        _ if console.arch_command(command, arguments) => {}
        #[cfg(feature = "alloc")]
        _ if crate::process::command(command, arguments) => {}
        #[cfg(feature = "alloc")]
        _ if crate::process::try_exec(command, arguments).is_some() => {}
        _ => {
            write_str(console, "Unknown command: ");
            write_str(console, command);
            write_str(console, "\n");
        }
    }
}

/// Prints code point, width, UTF-8 bytes and UTF-16 units of each character.
fn describe<C: Console>(console: &mut C, text: &str) {
    for ch in text.chars() {
        write_str(console, "U+");
        let value = ch as u32;
        write_hex(console, value, if value > 0xffff { 6 } else { 4 });
        write_str(console, " '");
        if width::char_width(ch) == 0 {
            // Show combining marks on a dotted circle so they stay visible.
            write_str(console, "\u{25cc}");
        }
        let mut bytes = [0u8; 4];
        let encoded = utf8::encode(ch, &mut bytes);
        for &byte in encoded {
            console.write_byte(byte);
        }
        write_str(console, "' width ");
        write_decimal(console, width::char_width(ch));
        write_str(console, " utf8");
        for &byte in encoded {
            write_str(console, " ");
            write_hex(console, byte as u32, 2);
        }
        write_str(console, " utf16");
        let mut units = [0u16; 2];
        for &unit in utf16::encode(ch, &mut units) {
            write_str(console, " ");
            write_hex(console, unit as u32, 4);
        }
        write_str(console, "\n");
    }
    write_str(console, "chars ");
    write_decimal(console, text.chars().count());
    write_str(console, ", bytes ");
    write_decimal(console, text.len());
    write_str(console, ", columns ");
    write_decimal(console, width::str_width(text));
    write_str(console, "\n");
}

#[cfg(test)]
mod tests {
    use super::{LineEditor, execute};
    use crate::Console;

    struct Capture {
        output: [u8; 4096],
        used: usize,
    }

    impl Capture {
        fn new() -> Self {
            Self {
                output: [0; 4096],
                used: 0,
            }
        }
        fn text(&self) -> &str {
            core::str::from_utf8(&self.output[..self.used]).unwrap()
        }
    }

    impl Console for Capture {
        fn write_byte(&mut self, byte: u8) {
            self.output[self.used] = byte;
            self.used += 1;
        }
        fn read_byte(&mut self) -> Option<u8> {
            None
        }
        fn halt(&mut self) -> ! {
            panic!("halt");
        }
    }

    fn type_bytes(editor: &mut LineEditor, console: &mut Capture, input: &[u8]) -> bool {
        let mut done = false;
        for &byte in input {
            assert!(!done, "input continued after end of line");
            done = editor.feed(console, byte);
        }
        done
    }

    #[test]
    fn edits_multibyte_characters_as_units() {
        let mut editor = LineEditor::new();
        let mut console = Capture::new();
        // Type "añ日😀", erase the emoji and the ideograph, then type "é".
        let done = type_bytes(&mut editor, &mut console, "añ日😀\x7f\x08é\r".as_bytes());
        assert!(done);
        assert_eq!(editor.line(), "añé");
        // Wide characters are erased with two column erases each.
        assert!(
            console
                .text()
                .contains("😀\x08 \x08\x08 \x08\x08 \x08\x08 \x08é")
        );
    }

    #[test]
    fn rejects_malformed_input_but_keeps_valid_characters() {
        let mut editor = LineEditor::new();
        let mut console = Capture::new();
        assert!(type_bytes(
            &mut editor,
            &mut console,
            b"a\xffb\xe2\x82c\xc0\xafd\r"
        ));
        assert_eq!(editor.line(), "abcd");
        assert_eq!(console.text().matches('\u{7}').count(), 4);
    }

    #[test]
    fn ignores_escape_sequences_and_handles_control_keys() {
        let mut editor = LineEditor::new();
        let mut console = Capture::new();
        assert!(type_bytes(
            &mut editor,
            &mut console,
            b"ab\x1b[A\x1b[1;5Cc\x15xy\r"
        ));
        assert_eq!(editor.line(), "xy");
        editor.clear();
        assert!(type_bytes(
            &mut editor,
            &mut console,
            "señal\x03".as_bytes()
        ));
        assert_eq!(editor.line(), "");
    }

    #[test]
    fn full_buffer_rejects_characters_that_do_not_fit() {
        let mut editor = LineEditor::new();
        let mut console = Capture::new();
        for _ in 0..511 {
            editor.feed(&mut console, b'x');
        }
        // A 2-byte character does not fit in the last free byte.
        type_bytes(&mut editor, &mut console, "ñ".as_bytes());
        assert_eq!(editor.line().len(), 511);
        assert!(editor.feed(&mut console, b'\r'));
    }

    #[test]
    fn unicode_and_echo_commands() {
        let mut console = Capture::new();
        execute(&mut console, "unicode ñ😀", "0.1.0", "test");
        let text = console.text();
        assert!(text.contains("U+00F1 'ñ' width 1 utf8 C3 B1 utf16 00F1"));
        assert!(text.contains("U+01F600 '😀' width 2 utf8 F0 9F 98 80 utf16 D83D DE00"));
        assert!(text.contains("chars 2, bytes 6, columns 3"));

        let mut console = Capture::new();
        execute(&mut console, "  echo   hola ñandú 日本  ", "0.1.0", "test");
        assert_eq!(console.text(), "hola ñandú 日本\r\n");
    }
}
