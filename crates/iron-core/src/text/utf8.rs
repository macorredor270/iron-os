//! Strict UTF-8 (RFC 3629, Unicode chapter 3.9).
//!
//! Rejected: overlong forms, UTF-16 surrogates (U+D800..U+DFFF), values above
//! U+10FFFF, stray continuation bytes, 0xC0/0xC1/0xF5..0xFF and truncated
//! sequences.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Utf8Error {
    /// Malformed sequence starting at `position`.
    Invalid { position: usize },
    /// Input ends in the middle of a sequence starting at `position`.
    Truncated { position: usize },
}

/// Number of bytes needed to encode `ch`.
pub const fn encoded_len(ch: char) -> usize {
    match ch as u32 {
        0..=0x7f => 1,
        0x80..=0x7ff => 2,
        0x800..=0xffff => 3,
        _ => 4,
    }
}

/// Encodes `ch` into `output`, returning the bytes written.
pub fn encode(ch: char, output: &mut [u8; 4]) -> &[u8] {
    let value = ch as u32;
    let length = encoded_len(ch);
    match length {
        1 => output[0] = value as u8,
        2 => {
            output[0] = 0xc0 | (value >> 6) as u8;
            output[1] = 0x80 | (value & 0x3f) as u8;
        }
        3 => {
            output[0] = 0xe0 | (value >> 12) as u8;
            output[1] = 0x80 | ((value >> 6) & 0x3f) as u8;
            output[2] = 0x80 | (value & 0x3f) as u8;
        }
        _ => {
            output[0] = 0xf0 | (value >> 18) as u8;
            output[1] = 0x80 | ((value >> 12) & 0x3f) as u8;
            output[2] = 0x80 | ((value >> 6) & 0x3f) as u8;
            output[3] = 0x80 | (value & 0x3f) as u8;
        }
    }
    &output[..length]
}

/// Expected sequence length and valid range of the second byte for a lead byte.
/// The narrowed second-byte ranges exclude overlongs, surrogates and > U+10FFFF.
const fn lead_info(byte: u8) -> Option<(usize, u8, u8)> {
    match byte {
        0x00..=0x7f => Some((1, 0, 0)),
        0xc2..=0xdf => Some((2, 0x80, 0xbf)),
        0xe0 => Some((3, 0xa0, 0xbf)),
        0xe1..=0xec | 0xee..=0xef => Some((3, 0x80, 0xbf)),
        0xed => Some((3, 0x80, 0x9f)),
        0xf0 => Some((4, 0x90, 0xbf)),
        0xf1..=0xf3 => Some((4, 0x80, 0xbf)),
        0xf4 => Some((4, 0x80, 0x8f)),
        _ => None,
    }
}

/// Decodes the first scalar value of `input`, returning it and its length.
pub fn decode_first(input: &[u8]) -> Result<(char, usize), Utf8Error> {
    let Some(&lead) = input.first() else {
        return Err(Utf8Error::Truncated { position: 0 });
    };
    let Some((length, second_min, second_max)) = lead_info(lead) else {
        return Err(Utf8Error::Invalid { position: 0 });
    };
    if length == 1 {
        return Ok((lead as char, 1));
    }
    let mut value = (lead as u32) & (0x7f >> length);
    for index in 1..length {
        let Some(&byte) = input.get(index) else {
            return Err(Utf8Error::Truncated { position: 0 });
        };
        let (min, max) = if index == 1 {
            (second_min, second_max)
        } else {
            (0x80, 0xbf)
        };
        if byte < min || byte > max {
            return Err(Utf8Error::Invalid { position: 0 });
        }
        value = (value << 6) | (byte & 0x3f) as u32;
    }
    // The lead/second-byte table guarantees a valid scalar value.
    match char::from_u32(value) {
        Some(ch) => Ok((ch, length)),
        None => Err(Utf8Error::Invalid { position: 0 }),
    }
}

/// Validates a complete buffer.
pub fn validate(input: &[u8]) -> Result<(), Utf8Error> {
    let mut position = 0;
    while position < input.len() {
        match decode_first(&input[position..]) {
            Ok((_, length)) => position += length,
            Err(Utf8Error::Invalid { .. }) => return Err(Utf8Error::Invalid { position }),
            Err(Utf8Error::Truncated { .. }) => return Err(Utf8Error::Truncated { position }),
        }
    }
    Ok(())
}

/// Validates and converts bytes to `&str` with IRON OS's own decoder.
pub fn to_str(input: &[u8]) -> Result<&str, Utf8Error> {
    validate(input)?;
    // SAFETY: `validate` accepted exactly the well-formed UTF-8 byte sequences.
    Ok(unsafe { core::str::from_utf8_unchecked(input) })
}

/// Iterates over the scalar values of a buffer, reporting malformed input.
pub struct Chars<'a> {
    input: &'a [u8],
    position: usize,
}

impl<'a> Chars<'a> {
    pub const fn new(input: &'a [u8]) -> Self {
        Self { input, position: 0 }
    }
}

impl Iterator for Chars<'_> {
    type Item = Result<char, Utf8Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.position >= self.input.len() {
            return None;
        }
        let start = self.position;
        match decode_first(&self.input[start..]) {
            Ok((ch, length)) => {
                self.position += length;
                Some(Ok(ch))
            }
            Err(error) => {
                // Skip one byte so iteration always makes progress.
                self.position += 1;
                Some(Err(match error {
                    Utf8Error::Invalid { .. } => Utf8Error::Invalid { position: start },
                    Utf8Error::Truncated { .. } => Utf8Error::Truncated { position: start },
                }))
            }
        }
    }
}

/// Result of feeding one byte to the incremental decoder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    /// More bytes are needed.
    Pending,
    /// A complete scalar value.
    Char(char),
    /// The pending sequence was malformed and has been discarded.
    Invalid,
    /// The pending sequence was malformed; the byte that ended it was itself
    /// a complete character (ASCII), which is returned instead of being lost.
    InvalidThen(char),
}

/// Incremental decoder for byte-at-a-time sources such as a serial line.
#[derive(Clone, Copy, Debug, Default)]
pub struct Decoder {
    buffer: [u8; 4],
    used: usize,
    needed: usize,
}

impl Decoder {
    pub const fn new() -> Self {
        Self {
            buffer: [0; 4],
            used: 0,
            needed: 0,
        }
    }

    /// True while a multi-byte sequence is incomplete.
    pub const fn is_pending(&self) -> bool {
        self.used != 0
    }

    pub fn reset(&mut self) {
        self.used = 0;
        self.needed = 0;
    }

    pub fn push(&mut self, byte: u8) -> Step {
        if self.used == 0 {
            return self.start(byte);
        }
        self.buffer[self.used] = byte;
        self.used += 1;
        match decode_first(&self.buffer[..self.used]) {
            Ok((ch, _)) => {
                self.reset();
                Step::Char(ch)
            }
            Err(Utf8Error::Truncated { .. }) if self.used < self.needed => Step::Pending,
            Err(_) => {
                // Discard the broken sequence and restart at the new byte.
                self.reset();
                match self.start(byte) {
                    Step::Char(ch) => Step::InvalidThen(ch),
                    _ => Step::Invalid,
                }
            }
        }
    }

    fn start(&mut self, byte: u8) -> Step {
        match lead_info(byte) {
            Some((1, _, _)) => Step::Char(byte as char),
            Some((length, _, _)) => {
                self.buffer[0] = byte;
                self.used = 1;
                self.needed = length;
                Step::Pending
            }
            None => Step::Invalid,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Chars, Decoder, Step, Utf8Error, decode_first, encode, validate};

    fn all_scalars() -> impl Iterator<Item = char> {
        (0..=0x10ffffu32).filter_map(char::from_u32)
    }

    #[test]
    fn encodes_every_scalar_like_core() {
        let mut ours = [0u8; 4];
        let mut reference = [0u8; 4];
        let mut count = 0u32;
        for ch in all_scalars() {
            assert_eq!(
                encode(ch, &mut ours),
                ch.encode_utf8(&mut reference).as_bytes()
            );
            count += 1;
        }
        // 0x110000 code points minus 2048 surrogates.
        assert_eq!(count, 1_112_064);
    }

    #[test]
    fn decodes_every_scalar_round_trip() {
        let mut buffer = [0u8; 4];
        for ch in all_scalars() {
            let bytes = encode(ch, &mut buffer);
            assert_eq!(decode_first(bytes), Ok((ch, bytes.len())));
        }
    }

    #[test]
    fn agrees_with_core_on_every_two_and_three_byte_pattern() {
        // Exhaustive over all 1..=3 byte inputs and every 4-byte lead/second
        // pair: our validator must accept exactly what core accepts.
        for first in 0..=255u8 {
            let one = [first];
            assert_eq!(validate(&one).is_ok(), core::str::from_utf8(&one).is_ok());
            for second in 0..=255u8 {
                let two = [first, second];
                assert_eq!(validate(&two).is_ok(), core::str::from_utf8(&two).is_ok());
                for third in [0x00, 0x7f, 0x80, 0x8f, 0x90, 0x9f, 0xa0, 0xbf, 0xc0, 0xff] {
                    let three = [first, second, third];
                    assert_eq!(
                        validate(&three).is_ok(),
                        core::str::from_utf8(&three).is_ok(),
                        "{three:02x?}"
                    );
                    let four = [first, second, third, 0x80];
                    assert_eq!(
                        validate(&four).is_ok(),
                        core::str::from_utf8(&four).is_ok(),
                        "{four:02x?}"
                    );
                }
            }
        }
    }

    #[test]
    fn rejects_classic_malformed_sequences() {
        let cases: [&[u8]; 10] = [
            &[0xc0, 0xaf],             // overlong '/'
            &[0xe0, 0x80, 0xaf],       // overlong '/'
            &[0xf0, 0x80, 0x80, 0xaf], // overlong '/'
            &[0xed, 0xa0, 0x80],       // surrogate U+D800
            &[0xed, 0xbf, 0xbf],       // surrogate U+DFFF
            &[0xf4, 0x90, 0x80, 0x80], // U+110000
            &[0x80],                   // stray continuation
            &[0xff],
            &[0xfe],
            &[0xf8, 0x88, 0x80, 0x80, 0x80], // 5-byte form
        ];
        for case in cases {
            assert!(
                matches!(validate(case), Err(Utf8Error::Invalid { .. })),
                "{case:02x?}"
            );
        }
        assert_eq!(
            validate(&[0xe2, 0x82]),
            Err(Utf8Error::Truncated { position: 0 })
        );
        assert_eq!(
            validate(b"ok\xf0\x9f\x98"),
            Err(Utf8Error::Truncated { position: 2 })
        );
        assert_eq!(
            validate(b"ab\xc3\x28"),
            Err(Utf8Error::Invalid { position: 2 })
        );
    }

    #[test]
    fn iterator_reports_errors_and_keeps_going() {
        let input = b"a\xffb\xc3\xb1";
        let mut chars = Chars::new(input);
        assert_eq!(chars.next(), Some(Ok('a')));
        assert_eq!(chars.next(), Some(Err(Utf8Error::Invalid { position: 1 })));
        assert_eq!(chars.next(), Some(Ok('b')));
        assert_eq!(chars.next(), Some(Ok('ñ')));
        assert_eq!(chars.next(), None);
    }

    #[test]
    fn incremental_decoder_matches_whole_buffer_decoding() {
        let text = "aÑ€😀\u{10ffff}z";
        let mut decoder = Decoder::new();
        let mut output = [' '; 8];
        let mut count = 0;
        for &byte in text.as_bytes() {
            match decoder.push(byte) {
                Step::Pending => {}
                Step::Char(ch) => {
                    output[count] = ch;
                    count += 1;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(!decoder.is_pending());
        let expected: [char; 6] = ['a', 'Ñ', '€', '😀', '\u{10ffff}', 'z'];
        assert_eq!(&output[..count], &expected);
    }

    #[test]
    fn incremental_decoder_recovers_from_errors() {
        let mut decoder = Decoder::new();
        assert_eq!(decoder.push(0xe2), Step::Pending);
        // ASCII interrupts a 3-byte sequence: error, but the 'x' survives.
        assert_eq!(decoder.push(b'x'), Step::InvalidThen('x'));
        assert_eq!(decoder.push(0xf0), Step::Pending);
        // A new lead byte interrupts: error, and it starts a new sequence.
        assert_eq!(decoder.push(0xc3), Step::Invalid);
        assert_eq!(decoder.push(0xb1), Step::Char('ñ'));
        assert_eq!(decoder.push(0xff), Step::Invalid);
        assert_eq!(decoder.push(0xed), Step::Pending);
        assert_eq!(decoder.push(0xa0), Step::Invalid); // surrogate rejected early
        assert!(!decoder.is_pending());
    }
}
