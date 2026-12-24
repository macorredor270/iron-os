//! Picks the Super and Alt chords (`ESC [ mods ; code u`) out of the console
//! bytes; everything else goes on to the usual key decoder.

use alloc::vec::Vec;

pub const SHIFT: u8 = 1;
pub const ALT: u8 = 2;
pub const SUPER: u8 = 4;

#[derive(Debug, Default)]
pub struct Chords {
    held: Vec<u8>,
}

impl Chords {
    /// Releases an Escape typed on its own, which starts no chord.
    pub fn flush_escape(&mut self, out: &mut Vec<u8>) {
        if self.held == [0x1b] {
            out.append(&mut self.held);
        }
    }

    /// Takes one byte: returns a finished chord, or appends to `out` the
    /// bytes that turned out not to be part of one.
    pub fn feed(&mut self, byte: u8, out: &mut Vec<u8>) -> Option<(u8, char)> {
        if self.held.is_empty() && byte != 0x1b {
            out.push(byte);
            return None;
        }
        self.held.push(byte);
        let fits = match self.held.as_slice() {
            [_] | [_, b'['] => true,
            [_, b'[', b'0'..=b'7'] | [_, b'[', _, b';'] => true,
            [_, b'[', _, b';', rest @ ..] => {
                let digits = rest.strip_suffix(b"u").unwrap_or(rest);
                digits.len() <= 7 && digits.iter().all(u8::is_ascii_digit)
            }
            _ => false,
        };
        if !fits {
            out.append(&mut self.held);
            return None;
        }
        if byte != b'u' {
            return None;
        }
        let mods = self.held[2] - b'0';
        let code = self.held[4..self.held.len() - 1]
            .iter()
            .fold(0, |n, d| n * 10 + u32::from(d - b'0'));
        self.held.clear();
        char::from_u32(code).map(|c| (mods, c))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_are_taken_out_and_the_rest_passes() {
        let mut chords = Chords::default();
        let mut out = Vec::new();
        let found: Vec<_> = b"a\x1b[5;49u\x1b[A\x1b\x1b"
            .iter()
            .filter_map(|&b| chords.feed(b, &mut out))
            .collect();
        assert_eq!(found, [(SHIFT | SUPER, '1')]);
        assert_eq!(out, b"a\x1b[A\x1b\x1b");
    }
}
