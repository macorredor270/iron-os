//! PC local console: VGA text screen and PS/2 keyboard decoding.
//!
//! Pure logic, no port I/O: the architecture reads scancodes and moves the
//! hardware cursor. Used by the x86 kernels and the Guardian.
//!
//! - `TextScreen`: 80x25 text buffer, UTF-8 input mapped to code page 437
//!   (ñ, á, ¿, ¡... look right), wide characters take two cells like in the
//!   line editor, and a small subset of ANSI (clear, home, erase line,
//!   cursor left/right; colours are ignored).
//! - `Keyboard`: scancode set 1 (what the 8042 delivers after translation)
//!   to UTF-8 bytes, Spanish or US layout, with Shift, Caps Lock, Ctrl,
//!   AltGr and Spanish dead keys (´ ` ^ ¨).

use crate::text::{utf8, width};

pub const COLUMNS: usize = 80;
pub const ROWS: usize = 25;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Escape {
    None,
    Start,
    Csi,
}

pub struct TextScreen {
    base: *mut u16,
    row: usize,
    column: usize,
    /// Attribute for new text (high byte of each cell) and the default one.
    attribute: u16,
    default_attribute: u16,
    bright: bool,
    decoder: utf8::Decoder,
    escape: Escape,
    parameters: [u16; 4],
    parameter_count: usize,
}

// SAFETY: the buffer is owned by whoever created the screen; access is
// serialised by the console lock of the user.
unsafe impl Send for TextScreen {}

impl TextScreen {
    /// # Safety
    /// `base` must point to `COLUMNS * ROWS` writable cells for the whole
    /// life of the screen (0xB8000 on a PC).
    pub const unsafe fn new(base: *mut u16, attribute: u8) -> Self {
        Self {
            base,
            row: 0,
            column: 0,
            attribute: (attribute as u16) << 8,
            default_attribute: (attribute as u16) << 8,
            bright: false,
            decoder: utf8::Decoder::new(),
            escape: Escape::None,
            parameters: [0; 4],
            parameter_count: 0,
        }
    }

    fn cell(&mut self, index: usize, glyph: u8) {
        // SAFETY: index < COLUMNS * ROWS (constructor contract).
        unsafe {
            self.base
                .add(index)
                .write_volatile(self.attribute | glyph as u16)
        };
    }

    pub fn clear(&mut self) {
        let attribute = core::mem::replace(&mut self.attribute, self.default_attribute);
        for index in 0..COLUMNS * ROWS {
            self.cell(index, b' ');
        }
        self.attribute = attribute;
        self.row = 0;
        self.column = 0;
    }

    /// Linear cursor position, for the CRTC cursor registers.
    pub fn cursor(&self) -> u16 {
        (self.row * COLUMNS + self.column) as u16
    }

    fn scroll(&mut self) {
        // SAFETY: inside the buffer.
        unsafe {
            for index in 0..COLUMNS * (ROWS - 1) {
                let value = self.base.add(index + COLUMNS).read_volatile();
                self.base.add(index).write_volatile(value);
            }
        }
        for index in COLUMNS * (ROWS - 1)..COLUMNS * ROWS {
            self.cell(index, b' ');
        }
    }

    fn new_line(&mut self) {
        self.column = 0;
        self.row += 1;
        if self.row == ROWS {
            self.scroll();
            self.row = ROWS - 1;
        }
    }

    fn put_glyph(&mut self, glyph: u8) {
        if self.column == COLUMNS {
            self.new_line();
        }
        let index = self.row * COLUMNS + self.column;
        self.cell(index, glyph);
        self.column += 1;
    }

    fn control(&mut self, ch: char) {
        match ch {
            '\n' => self.new_line(),
            '\r' => self.column = 0,
            '\u{8}' => self.column = self.column.saturating_sub(1),
            '\t' => {
                let next = (self.column / 8 + 1) * 8;
                while self.column < next.min(COLUMNS) {
                    self.put_glyph(b' ');
                }
            }
            '\u{1b}' => {
                self.escape = Escape::Start;
            }
            _ => {}
        }
    }

    fn csi(&mut self, final_byte: u8) {
        let first = if self.parameter_count == 0 {
            0
        } else {
            self.parameters[0] as usize
        };
        match final_byte {
            b'J' if first == 2 => {
                let (row, column) = (self.row, self.column);
                self.clear();
                (self.row, self.column) = (row, column);
            }
            b'H' => {
                let row = first.max(1) - 1;
                let column = if self.parameter_count > 1 {
                    self.parameters[1] as usize
                } else {
                    1
                }
                .max(1)
                    - 1;
                self.row = row.min(ROWS - 1);
                self.column = column.min(COLUMNS - 1);
            }
            b'K' => {
                let start = self.row * COLUMNS + self.column;
                for index in start..(self.row + 1) * COLUMNS {
                    self.cell(index, b' ');
                }
            }
            b'm' => self.select_graphic_rendition(),
            b'C' => self.column = (self.column + first.max(1)).min(COLUMNS - 1),
            b'D' => self.column = self.column.saturating_sub(first.max(1)),
            _ => {}
        }
    }

    /// ANSI SGR: reset, bold (bright), standard and bright foreground and
    /// background colours. Blinking/bright backgrounds are not used.
    fn select_graphic_rendition(&mut self) {
        /// ANSI colour index -> VGA colour index.
        const VGA: [u16; 8] = [0, 4, 2, 6, 1, 5, 3, 7];
        let count = self.parameter_count.max(1);
        for index in 0..count {
            let parameter = if self.parameter_count == 0 {
                0
            } else {
                self.parameters[index]
            };
            let foreground = (self.attribute >> 8) & 0x0f;
            let background = (self.attribute >> 12) & 0x07;
            let (foreground, background) = match parameter {
                0 => {
                    self.bright = false;
                    let default = self.default_attribute >> 8;
                    (default & 0x0f, (default >> 4) & 0x07)
                }
                1 => {
                    self.bright = true;
                    (foreground | 8, background)
                }
                22 => {
                    self.bright = false;
                    (foreground & 7, background)
                }
                30..=37 => (
                    VGA[(parameter - 30) as usize] | if self.bright { 8 } else { 0 },
                    background,
                ),
                39 => ((self.default_attribute >> 8) & 0x0f, background),
                40..=47 => (foreground, VGA[(parameter - 40) as usize]),
                49 => (foreground, (self.default_attribute >> 12) & 0x07),
                90..=97 => (VGA[(parameter - 90) as usize] | 8, background),
                100..=107 => (foreground, VGA[(parameter - 100) as usize]),
                _ => (foreground, background),
            };
            self.attribute = (foreground | (background << 4)) << 8;
        }
    }

    pub fn write_byte(&mut self, byte: u8) {
        match self.escape {
            Escape::Start => {
                if byte == b'[' {
                    self.escape = Escape::Csi;
                    self.parameters = [0; 4];
                    self.parameter_count = 0;
                } else {
                    self.escape = Escape::None;
                }
                return;
            }
            Escape::Csi => {
                match byte {
                    b'0'..=b'9' => {
                        if self.parameter_count == 0 {
                            self.parameter_count = 1;
                        }
                        let slot = &mut self.parameters[self.parameter_count - 1];
                        *slot = slot.saturating_mul(10).saturating_add((byte - b'0') as u16);
                    }
                    b';' => {
                        if self.parameter_count == 0 {
                            self.parameter_count = 1;
                        }
                        self.parameter_count = (self.parameter_count + 1).min(4);
                    }
                    0x40..=0x7e => {
                        self.escape = Escape::None;
                        self.csi(byte);
                    }
                    _ => {}
                }
                return;
            }
            Escape::None => {}
        }
        match self.decoder.push(byte) {
            utf8::Step::Pending => {}
            utf8::Step::Char(ch) => self.put_char(ch),
            utf8::Step::Invalid => self.put_glyph(b'?'),
            utf8::Step::InvalidThen(ch) => {
                self.put_glyph(b'?');
                self.put_char(ch);
            }
        }
    }

    fn put_char(&mut self, ch: char) {
        if (ch as u32) < 0x20 || ch == '\u{7f}' {
            return self.control(ch);
        }
        match width::char_width(ch) {
            0 => {}
            1 => self.put_glyph(cp437(ch)),
            _ => {
                self.put_glyph(b'?');
                self.put_glyph(b'?');
            }
        }
    }
}

/// Code page 437 glyph for a character ('?' when it has none).
pub fn cp437(ch: char) -> u8 {
    if (' '..='~').contains(&ch) {
        return ch as u8;
    }
    const TABLE: &[(char, u8)] = &[
        ('Ç', 0x80),
        ('ü', 0x81),
        ('é', 0x82),
        ('â', 0x83),
        ('ä', 0x84),
        ('à', 0x85),
        ('å', 0x86),
        ('ç', 0x87),
        ('ê', 0x88),
        ('ë', 0x89),
        ('è', 0x8a),
        ('ï', 0x8b),
        ('î', 0x8c),
        ('ì', 0x8d),
        ('Ä', 0x8e),
        ('Å', 0x8f),
        ('É', 0x90),
        ('æ', 0x91),
        ('Æ', 0x92),
        ('ô', 0x93),
        ('ö', 0x94),
        ('ò', 0x95),
        ('û', 0x96),
        ('ù', 0x97),
        ('ÿ', 0x98),
        ('Ö', 0x99),
        ('Ü', 0x9a),
        ('¢', 0x9b),
        ('£', 0x9c),
        ('¥', 0x9d),
        ('á', 0xa0),
        ('í', 0xa1),
        ('ó', 0xa2),
        ('ú', 0xa3),
        ('ñ', 0xa4),
        ('Ñ', 0xa5),
        ('ª', 0xa6),
        ('º', 0xa7),
        ('¿', 0xa8),
        ('¬', 0xaa),
        ('½', 0xab),
        ('¼', 0xac),
        ('¡', 0xad),
        ('«', 0xae),
        ('»', 0xaf),
        ('│', 0xb3),
        ('┐', 0xbf),
        ('└', 0xc0),
        ('─', 0xc4),
        ('┘', 0xd9),
        ('┌', 0xda),
        ('█', 0xdb),
        ('ß', 0xe1),
        ('µ', 0xe6),
        ('±', 0xf1),
        ('°', 0xf8),
        ('·', 0xfa),
        ('²', 0xfd),
        ('░', 0xb0),
        ('▒', 0xb1),
        ('▓', 0xb2),
        ('║', 0xba),
        ('╗', 0xbb),
        ('╝', 0xbc),
        ('╚', 0xc8),
        ('╔', 0xc9),
        ('═', 0xcd),
        ('▄', 0xdc),
        ('▌', 0xdd),
        ('▐', 0xde),
        ('▀', 0xdf),
        ('■', 0xfe),
        ('✓', 0xfb),
        ('√', 0xfb),
        ('●', 0x07),
        ('•', 0x07),
        ('○', 0x09),
        ('❯', 0xaf),
        ('✗', b'x'),
        ('€', b'E'),
        ('Á', b'A'),
        ('Í', b'I'),
        ('Ó', b'O'),
        ('Ú', b'U'),
        ('À', b'A'),
        ('È', b'E'),
        ('Ò', b'O'),
        ('´', b'\''),
        ('¨', b'"'),
    ];
    TABLE
        .iter()
        .find(|(candidate, _)| *candidate == ch)
        .map_or(b'?', |&(_, glyph)| glyph)
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum Layout {
    Spanish,
    Us,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Dead {
    None,
    Acute,
    Grave,
    Circumflex,
    Diaeresis,
}

/// Key meaning: plain character, or a dead key.
#[derive(Clone, Copy)]
enum Key {
    None,
    Char(char),
    Dead(Dead),
}

/// Set while a program holds `/dev/fb0` (see `fb::acquire`): only then are
/// Super and Alt reported, so the text console receives what it always did.
pub static CHORDS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub struct Keyboard {
    alt: bool,
    /// Left and right Super, one bit each.
    logo: u8,
    layout: Layout,
    shift: u8,
    ctrl: bool,
    alt_gr: bool,
    caps: bool,
    extended: bool,
    dead: Dead,
    queue: [u8; 64],
    head: usize,
    tail: usize,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self::new(Layout::Spanish)
    }
}

const US_NORMAL: &str =
    "\0\u{1b}1234567890-=\u{7f}\tqwertyuiop[]\r\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const US_SHIFT: &str =
    "\0\u{1b}!@#$%^&*()_+\u{7f}\tQWERTYUIOP{}\r\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";
const ES_NORMAL: &str =
    "\0\u{1b}1234567890'¡\u{7f}\tqwertyuiop`+\r\0asdfghjklñ´º\0çzxcvbnm,.-\0*\0 ";
const ES_SHIFT: &str =
    "\0\u{1b}!\"·$%&/()=?¿\u{7f}\tQWERTYUIOP^*\r\0ASDFGHJKLÑ¨ª\0ÇZXCVBNM;:_\0*\0 ";

fn table_char(table: &str, code: u8) -> Option<char> {
    table.chars().nth(code as usize).filter(|&ch| ch != '\0')
}

impl Keyboard {
    pub const fn new(layout: Layout) -> Self {
        Self {
            layout,
            alt: false,
            logo: 0,
            shift: 0,
            ctrl: false,
            alt_gr: false,
            caps: false,
            extended: false,
            dead: Dead::None,
            queue: [0; 64],
            head: 0,
            tail: 0,
        }
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    pub fn set_layout(&mut self, layout: Layout) {
        self.layout = layout;
        self.dead = Dead::None;
    }

    fn push(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            let next = (self.tail + 1) % self.queue.len();
            if next == self.head {
                return; // full: drop the rest of the key
            }
            self.queue[self.tail] = byte;
            self.tail = next;
        }
    }

    fn push_char(&mut self, ch: char) {
        let mut buffer = [0u8; 4];
        let length = utf8::encode(ch, &mut buffer).len();
        self.push(&buffer[..length]);
    }

    /// Queues `ESC [ mods ; code u` (1 shift, 2 Alt, 4 Super; `code` is the
    /// key's character without Shift). `false` for keys without one.
    fn chord(&mut self, make: u8) -> bool {
        let held = (self.shift, self.alt_gr);
        (self.shift, self.alt_gr) = (0, false);
        let key = self.key(make);
        (self.shift, self.alt_gr) = held;
        let Key::Char(ch) = key else {
            return false;
        };
        let mods =
            u8::from(self.shift != 0) | u8::from(self.alt) << 1 | u8::from(self.logo != 0) << 2;
        self.push(b"\x1b[");
        self.push(&[b'0' + mods, b';']);
        let mut code = u32::from(ch);
        let mut digits = [0u8; 7];
        let mut at = digits.len();
        loop {
            at -= 1;
            digits[at] = b'0' + (code % 10) as u8;
            code /= 10;
            if code == 0 {
                break;
            }
        }
        self.push(&digits[at..]);
        self.push(b"u");
        true
    }

    /// Caps Lock state, for keyboard LEDs.
    pub fn caps_lock(&self) -> bool {
        self.caps
    }

    /// Next decoded byte, if any.
    pub fn pop(&mut self) -> Option<u8> {
        if self.head == self.tail {
            return None;
        }
        let byte = self.queue[self.head];
        self.head = (self.head + 1) % self.queue.len();
        Some(byte)
    }

    fn key(&self, code: u8) -> Key {
        let shifted = self.shift != 0;
        match self.layout {
            Layout::Us => {
                let table = if shifted { US_SHIFT } else { US_NORMAL };
                table_char(table, code).map_or(Key::None, Key::Char)
            }
            Layout::Spanish => {
                if self.alt_gr {
                    return match code {
                        0x29 => Key::Char('\\'),
                        0x02 => Key::Char('|'),
                        0x03 => Key::Char('@'),
                        0x04 => Key::Char('#'),
                        0x05 => Key::Char('~'),
                        0x06 => Key::Char('€'),
                        0x07 => Key::Char('¬'),
                        0x12 => Key::Char('€'),
                        0x1a => Key::Char('['),
                        0x1b => Key::Char(']'),
                        0x28 => Key::Char('{'),
                        0x2b => Key::Char('}'),
                        _ => Key::None,
                    };
                }
                match (code, shifted) {
                    (0x1a, false) => return Key::Dead(Dead::Grave),
                    (0x1a, true) => return Key::Dead(Dead::Circumflex),
                    (0x28, false) => return Key::Dead(Dead::Acute),
                    (0x28, true) => return Key::Dead(Dead::Diaeresis),
                    (0x56, false) => return Key::Char('<'),
                    (0x56, true) => return Key::Char('>'),
                    _ => {}
                }
                // In the Spanish layout 0x29 is º/ª and 0x2b is ç/Ç.
                let table = if shifted { ES_SHIFT } else { ES_NORMAL };
                let code = match code {
                    0x29 => 0x28,
                    0x2b => 0x2b,
                    other => other,
                };
                let ch = if code == 0x28 {
                    if shifted { 'ª' } else { 'º' }
                } else {
                    match table_char(table, code) {
                        Some(ch) => ch,
                        None => return Key::None,
                    }
                };
                Key::Char(ch)
            }
        }
    }

    fn compose(dead: Dead, ch: char) -> Option<char> {
        let table: &[(char, char)] = match dead {
            Dead::Acute => &[
                ('a', 'á'),
                ('e', 'é'),
                ('i', 'í'),
                ('o', 'ó'),
                ('u', 'ú'),
                ('A', 'Á'),
                ('E', 'É'),
                ('I', 'Í'),
                ('O', 'Ó'),
                ('U', 'Ú'),
            ],
            Dead::Grave => &[
                ('a', 'à'),
                ('e', 'è'),
                ('i', 'ì'),
                ('o', 'ò'),
                ('u', 'ù'),
                ('A', 'À'),
                ('E', 'È'),
                ('O', 'Ò'),
            ],
            Dead::Circumflex => &[('a', 'â'), ('e', 'ê'), ('i', 'î'), ('o', 'ô'), ('u', 'û')],
            Dead::Diaeresis => &[
                ('a', 'ä'),
                ('e', 'ë'),
                ('i', 'ï'),
                ('o', 'ö'),
                ('u', 'ü'),
                ('U', 'Ü'),
            ],
            Dead::None => &[],
        };
        table
            .iter()
            .find(|(base, _)| *base == ch)
            .map(|&(_, composed)| composed)
    }

    fn dead_char(dead: Dead) -> char {
        match dead {
            Dead::Acute => '´',
            Dead::Grave => '`',
            Dead::Circumflex => '^',
            Dead::Diaeresis => '¨',
            Dead::None => ' ',
        }
    }

    /// Feeds one scancode byte from the controller.
    pub fn feed(&mut self, code: u8) {
        if code == 0xe0 {
            self.extended = true;
            return;
        }
        let extended = core::mem::replace(&mut self.extended, false);
        let released = code & 0x80 != 0;
        let make = code & 0x7f;
        if extended {
            let logo = self.logo;
            match make {
                0x38 => self.alt_gr = !released,
                0x1d => self.ctrl = !released,
                0x5b => self.logo = self.logo & !1 | u8::from(!released),
                0x5c => self.logo = self.logo & !2 | u8::from(!released) << 1,
                _ if released => {}
                0x48 => self.push(b"\x1b[A"),
                0x50 => self.push(b"\x1b[B"),
                0x4d => self.push(b"\x1b[C"),
                0x4b => self.push(b"\x1b[D"),
                0x47 => self.push(b"\x1b[H"),
                0x4f => self.push(b"\x1b[F"),
                0x53 => self.push(b"\x1b[3~"),
                0x1c => self.push(b"\r"),
                0x35 => self.push(b"/"),
                _ => {}
            }
            // Super alone is reported too (`code` 0), for Super+drag.
            if (logo == 0) != (self.logo == 0) && CHORDS.load(core::sync::atomic::Ordering::Relaxed)
            {
                self.push(b"\x1b[");
                self.push(&[if self.logo != 0 { b'4' } else { b'0' }]);
                self.push(b";0u");
            }
            return;
        }
        match make {
            0x2a => {
                self.shift = if released {
                    self.shift & !1
                } else {
                    self.shift | 1
                };
                return;
            }
            0x36 => {
                self.shift = if released {
                    self.shift & !2
                } else {
                    self.shift | 2
                };
                return;
            }
            0x1d => {
                self.ctrl = !released;
                return;
            }
            0x38 => {
                self.alt = !released;
                return;
            }
            _ => {}
        }
        if released {
            return;
        }
        if make == 0x3a {
            self.caps = !self.caps;
            return;
        }
        // Escape goes the same way: a lone ESC byte would look like the start
        // of a sequence until the next key.
        if (make == 0x01 || (self.alt || self.logo != 0) && !self.ctrl)
            && CHORDS.load(core::sync::atomic::Ordering::Relaxed)
            && self.chord(make)
        {
            return;
        }
        // Keypad with Num Lock assumed on.
        const KEYPAD: &[u8; 13] = b"789-456+1230.";
        if (0x47..=0x53).contains(&make) {
            self.push(&[KEYPAD[(make - 0x47) as usize]]);
            return;
        }
        match self.key(make) {
            Key::None => {}
            Key::Dead(dead) => {
                if self.dead == dead {
                    self.dead = Dead::None;
                    self.push_char(Self::dead_char(dead));
                } else {
                    self.dead = dead;
                }
            }
            Key::Char(mut ch) => {
                if self.caps && ch.is_alphabetic() {
                    ch = if self.shift != 0 {
                        ch.to_lowercase().next().unwrap_or(ch)
                    } else {
                        ch.to_uppercase().next().unwrap_or(ch)
                    };
                }
                if self.ctrl && ch.is_ascii_alphabetic() {
                    self.dead = Dead::None;
                    self.push(&[(ch as u8) & 0x1f]);
                    return;
                }
                let dead = core::mem::replace(&mut self.dead, Dead::None);
                if dead != Dead::None {
                    if let Some(composed) = Self::compose(dead, ch) {
                        self.push_char(composed);
                        return;
                    }
                    self.push_char(Self::dead_char(dead));
                    if ch == ' ' {
                        return;
                    }
                }
                self.push_char(ch);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::string::String;
    use std::vec::Vec;

    #[test]
    fn super_chords_are_reported_only_with_the_screen_open() {
        use core::sync::atomic::Ordering;
        // Super down, Shift down, "1", Shift up, Super up.
        let codes = [0xe0, 0x5b, 0x2a, 0x02, 0x82, 0xaa, 0xe0, 0xdb];
        let mut keyboard = Keyboard::new(Layout::Us);
        assert_eq!(typed(&mut keyboard, &codes), "!");
        CHORDS.store(true, Ordering::Relaxed);
        let reported = typed(&mut keyboard, &codes);
        CHORDS.store(false, Ordering::Relaxed);
        assert_eq!(reported, "\x1b[4;0u\x1b[5;49u\x1b[0;0u");
        CHORDS.store(true, Ordering::Relaxed);
        let escape = typed(&mut keyboard, &[0x01, 0x81]);
        CHORDS.store(false, Ordering::Relaxed);
        assert_eq!(escape, "\x1b[0;27u");
    }

    fn typed(keyboard: &mut Keyboard, codes: &[u8]) -> String {
        for &code in codes {
            keyboard.feed(code);
        }
        let mut bytes = Vec::new();
        while let Some(byte) = keyboard.pop() {
            bytes.push(byte);
        }
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn spanish_layout_with_altgr_dead_keys_and_ctrl() {
        let mut keyboard = Keyboard::new(Layout::Spanish);
        // h o l a, ñ
        assert_eq!(
            typed(&mut keyboard, &[0x23, 0x18, 0x26, 0x1e, 0x27]),
            "holañ"
        );
        // ´ + e -> é ; Shift+´ (¨) + u -> ü ; ´ + space -> ´
        assert_eq!(
            typed(
                &mut keyboard,
                &[0x28, 0x12, 0x2a, 0x28, 0xaa, 0x16, 0x28, 0x39]
            ),
            "éü´"
        );
        // Shift+1 = !, Shift+0x0d = ¿, AltGr+2 = @, AltGr+E = €
        assert_eq!(
            typed(
                &mut keyboard,
                &[0x2a, 0x02, 0x0d, 0xaa, 0xe0, 0x38, 0x03, 0x12, 0xe0, 0xb8]
            ),
            "!¿@€"
        );
        // Ctrl+C, arrows, Enter, Backspace
        assert_eq!(
            typed(&mut keyboard, &[0x1d, 0x2e, 0x9d, 0xe0, 0x48, 0x1c, 0x0e]),
            "\u{3}\x1b[A\r\u{7f}"
        );
        // Caps Lock, º and ç
        assert_eq!(typed(&mut keyboard, &[0x3a, 0x1e, 0x3a, 0x29, 0x2b]), "Aºç");
    }

    #[test]
    fn us_layout() {
        let mut keyboard = Keyboard::new(Layout::Us);
        assert_eq!(typed(&mut keyboard, &[0x2a, 0x03, 0xaa, 0x27, 0x28]), "@;'");
    }

    #[test]
    fn screen_maps_utf8_and_scrolls() {
        let mut cells = std::vec![0u16; COLUMNS * ROWS];
        // SAFETY: the vector outlives the screen.
        let mut screen = unsafe { TextScreen::new(cells.as_mut_ptr(), 0x07) };
        screen.clear();
        for byte in "Año ¿sí? 😀\n".bytes() {
            screen.write_byte(byte);
        }
        let glyphs: Vec<u8> = cells[..11].iter().map(|cell| *cell as u8).collect();
        assert_eq!(glyphs, b"A\xa4o \xa8s\xa1? ??");
        assert_eq!(screen.cursor(), COLUMNS as u16);
        for _ in 0..ROWS {
            screen.write_byte(b'\n');
        }
        assert_eq!(cells[0] as u8, b' '); // scrolled away
        for byte in b"ab\x08\x1b[K\x1b[2J\x1b[H" {
            screen.write_byte(*byte);
        }
        assert_eq!(screen.cursor(), 0);
        assert!(cells.iter().all(|cell| *cell as u8 == b' '));
        // Colours: bright yellow on default, then reset; logo blocks map.
        for byte in "\x1b[1;93m▀\x1b[0m▄\x1b[44m✓".bytes() {
            screen.write_byte(byte);
        }
        assert_eq!(cells[0], 0x0e00 | 0xdf); // yellow (VGA 14) '▀'
        assert_eq!(cells[1], 0x0700 | 0xdc); // default grey '▄'
        assert_eq!(cells[2], 0x1700 | 0xfb); // blue background '√'
    }
}

/// The keyboard state of machines without a PS/2 controller.
#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
static KEYBOARD: crate::sync::SpinLock<Keyboard> =
    crate::sync::SpinLock::new(Keyboard::new(Layout::Spanish));

/// Scancodes of a USB keyboard, from its thread; what they type goes to
/// `deliver`. On a PC they share the state of the PS/2 one.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub use x86::{caps_lock, inject};

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
pub fn inject(codes: &[u8], deliver: impl FnOnce(&[u8])) {
    let mut bytes = [0u8; 64];
    let mut count = 0;
    let mut keyboard = KEYBOARD.lock();
    for &code in codes {
        keyboard.feed(code);
        while let Some(byte) = keyboard.pop() {
            if count < bytes.len() {
                bytes[count] = byte;
                count += 1;
            }
        }
    }
    drop(keyboard);
    deliver(&bytes[..count]);
}

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
pub fn caps_lock() -> bool {
    KEYBOARD.lock().caps_lock()
}

/// Port I/O side for x86 PCs, shared by both x86 kernels and the Guardian:
/// COM1 (only if a UART answers), the VGA text screen with its hardware
/// cursor, and the 8042 keyboard controller, all polled.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub mod x86 {
    use super::{Keyboard, Layout, TextScreen};
    pub use crate::port::{inb, outb};
    use crate::sync::SpinLock;
    use core::arch::asm;
    use core::sync::atomic::{AtomicBool, Ordering};

    const COM1: u16 = 0x3f8;
    const VGA_TEXT: usize = 0xb8000;

    static UART: AtomicBool = AtomicBool::new(false);
    // SAFETY: 0xB8000 is the VGA text buffer on every PC booted in BIOS mode.
    static SCREEN: SpinLock<Option<TextScreen>> = SpinLock::new(None);
    static KEYBOARD: SpinLock<Keyboard> = SpinLock::new(Keyboard::new(Layout::Spanish));

    /// Sets up COM1 if present and the screen at `vga` (the virtual address
    /// of physical 0xB8000), cleared with `attribute` (e.g. 0x07, 0x1F).
    ///
    /// # Safety
    /// `vga` must map the VGA text buffer for the rest of the kernel's life.
    pub unsafe fn init(vga: usize, attribute: u8) {
        // SAFETY: probing the 16550 scratch register; absent UARTs read 0xFF.
        let present = unsafe {
            outb(COM1 + 7, 0xa5);
            let first = inb(COM1 + 7) == 0xa5;
            outb(COM1 + 7, 0x5a);
            first && inb(COM1 + 7) == 0x5a
        };
        if present {
            // SAFETY: standard 16550 setup: 115200 8N1, FIFO, no interrupts.
            unsafe {
                outb(COM1 + 1, 0);
                outb(COM1 + 3, 0x80);
                outb(COM1, 1);
                outb(COM1 + 1, 0);
                outb(COM1 + 3, 3);
                outb(COM1 + 2, 0xc7);
                outb(COM1 + 4, 0x0b);
            }
        }
        UART.store(present, Ordering::Relaxed);
        // SAFETY: caller contract.
        let mut screen = unsafe { TextScreen::new(vga as *mut u16, attribute) };
        screen.clear();
        *SCREEN.lock() = Some(screen);
        move_cursor(0);
    }

    /// CPUID processor brand string (48 bytes, NUL-padded), if the CPU has
    /// one (every SSE2-era CPU does).
    pub fn cpu_brand() -> Option<[u8; 48]> {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::__cpuid;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::__cpuid;
        if __cpuid(0x8000_0000).eax < 0x8000_0004 {
            return None;
        }
        let mut brand = [0u8; 48];
        for (index, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
            let result = __cpuid(leaf);
            for (word, value) in [result.eax, result.ebx, result.ecx, result.edx]
                .into_iter()
                .enumerate()
            {
                let at = index * 16 + word * 4;
                brand[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        Some(brand)
    }

    /// Console description for the welcome banner.
    pub fn console_description() -> &'static str {
        match (has_uart(), layout()) {
            (true, Layout::Spanish) => "serial · VGA · keyboard es",
            (true, Layout::Us) => "serial · VGA · keyboard us",
            (false, Layout::Spanish) => "VGA · keyboard es",
            (false, Layout::Us) => "VGA · keyboard us",
        }
    }

    /// Default physical address of the text buffer (identity-mapped users).
    pub const fn vga_physical() -> usize {
        VGA_TEXT
    }

    pub fn has_uart() -> bool {
        UART.load(Ordering::Relaxed)
    }

    fn move_cursor(position: u16) {
        // SAFETY: VGA CRTC cursor location registers.
        unsafe {
            outb(0x3d4, 0x0f);
            outb(0x3d5, position as u8);
            outb(0x3d4, 0x0e);
            outb(0x3d5, (position >> 8) as u8);
        }
    }

    fn uart_write(byte: u8) {
        if !has_uart() {
            return;
        }
        // SAFETY: COM1 registers; bounded wait.
        unsafe {
            for _ in 0..1_000_000 {
                if inb(COM1 + 5) & 0x20 != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            outb(COM1, byte);
        }
    }

    /// Writes one byte to COM1 and the screen. Re-entrant use (a fault while
    /// printing) skips the screen instead of deadlocking.
    pub fn write_byte(byte: u8) {
        uart_write(byte);
        if let Some(mut guard) = SCREEN.try_lock()
            && let Some(screen) = guard.as_mut()
        {
            screen.write_byte(byte);
            if byte < 0x80 {
                move_cursor(screen.cursor());
            }
        }
    }

    /// Next input byte from COM1 or the keyboard, if any.
    pub fn read_byte() -> Option<u8> {
        // SAFETY: COM1 line status and data registers.
        if has_uart() && unsafe { inb(COM1 + 5) } & 1 != 0 {
            return Some(unsafe { inb(COM1) });
        }
        let mut keyboard = KEYBOARD.try_lock()?;
        if let Some(byte) = keyboard.pop() {
            return Some(byte);
        }
        // SAFETY: 8042 status/data; bit 5 marks mouse data, left alone.
        for _ in 0..16 {
            let status = unsafe { inb(0x64) };
            if status & 0x01 == 0 || status & 0x20 != 0 {
                break;
            }
            keyboard.feed(unsafe { inb(0x60) });
        }
        keyboard.pop()
    }

    /// Interrupt-driven input: the UART raises IRQ 4 on received data; the
    /// keyboard controller already raises IRQ 1. The caller unmasks both.
    pub fn enable_input_interrupts() {
        if has_uart() {
            // SAFETY: COM1 interrupt enable register: received data only.
            unsafe { outb(COM1 + 1, 0x01) };
        }
    }

    /// IRQ 1 handler body: decodes the pending scancode(s) and hands the
    /// resulting bytes to `deliver`.
    pub fn keyboard_interrupt(deliver: impl FnOnce(&[u8])) {
        let mut bytes = [0u8; 64];
        let mut count = 0;
        let mut keyboard = KEYBOARD.lock();
        // SAFETY: 8042 status/data; bit 5 marks mouse data, left alone.
        for _ in 0..16 {
            let status = unsafe { inb(0x64) };
            if status & 0x01 == 0 || status & 0x20 != 0 {
                break;
            }
            keyboard.feed(unsafe { inb(0x60) });
        }
        while let Some(byte) = keyboard.pop() {
            if count < bytes.len() {
                bytes[count] = byte;
                count += 1;
            }
        }
        drop(keyboard);
        deliver(&bytes[..count]);
    }

    /// Scancodes from another keyboard (USB) through the same state as PS/2, so
    /// modifiers, chords and Caps Lock are shared.
    pub fn inject(codes: &[u8], deliver: impl FnOnce(&[u8])) {
        let mut bytes = [0u8; 64];
        let mut count = 0;
        interrupts_off(|| {
            let mut keyboard = KEYBOARD.lock();
            for &code in codes {
                keyboard.feed(code);
                while let Some(byte) = keyboard.pop() {
                    if count < bytes.len() {
                        bytes[count] = byte;
                        count += 1;
                    }
                }
            }
        });
        deliver(&bytes[..count]);
    }

    pub fn caps_lock() -> bool {
        interrupts_off(|| KEYBOARD.lock().caps_lock())
    }

    /// IRQ 4 handler body: drains the UART receive FIFO into `deliver`.
    pub fn serial_interrupt(deliver: impl FnOnce(&[u8])) {
        let mut bytes = [0u8; 64];
        let mut count = 0;
        // SAFETY: COM1 line status and data registers.
        while has_uart() && count < bytes.len() && unsafe { inb(COM1 + 5) } & 1 != 0 {
            bytes[count] = unsafe { inb(COM1) };
            count += 1;
        }
        deliver(&bytes[..count]);
    }

    /// Runs `body` with interrupts off, restoring the previous state: the
    /// keyboard state is shared with the IRQ 1 handler.
    fn interrupts_off<R>(body: impl FnOnce() -> R) -> R {
        let flags: usize;
        // SAFETY: saves the flags register and clears IF. The explicit
        // pushfd/pushfq matters: in 32-bit code LLVM assembles a bare
        // "pushf" as the 16-bit form, which would misalign the stack.
        #[cfg(target_arch = "x86")]
        unsafe {
            asm!("pushfd", "pop {}", "cli", out(reg) flags, options(nomem))
        };
        #[cfg(target_arch = "x86_64")]
        unsafe {
            asm!("pushfq", "pop {}", "cli", out(reg) flags, options(nomem))
        };
        let result = body();
        if flags & (1 << 9) != 0 {
            // SAFETY: interrupts were enabled before.
            unsafe { asm!("sti", options(nomem, nostack)) };
        }
        result
    }

    pub fn set_layout(layout: Layout) {
        interrupts_off(|| KEYBOARD.lock().set_layout(layout));
    }

    pub fn layout() -> Layout {
        interrupts_off(|| KEYBOARD.lock().layout())
    }
}

/// Terminal command `keymap [es|us]`; returns the text to print.
pub fn keymap_command(arguments: &str, current: Layout) -> (Option<Layout>, &'static str) {
    match arguments.trim() {
        "es" => (Some(Layout::Spanish), "Keyboard layout: Spanish (es)\n"),
        "us" => (Some(Layout::Us), "Keyboard layout: US (us)\n"),
        "" => (
            None,
            match current {
                Layout::Spanish => "Keyboard layout: Spanish (es). Usage: keymap es|us\n",
                Layout::Us => "Keyboard layout: US (us). Usage: keymap es|us\n",
            },
        ),
        _ => (None, "Usage: keymap es|us\n"),
    }
}
