//! UTF-16 (Unicode chapter 3.9, RFC 2781): surrogate pairs, LE/BE byte
//! order, BOM detection and UTF-8 <-> UTF-16 conversion without a heap.
//! Used later by UEFI (UCS-2/UTF-16 strings), FAT long names and JavaScript.

use super::utf8::{self, Utf8Error};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Utf16Error {
    /// A high surrogate without a following low surrogate, or a lone low
    /// surrogate, at code-unit index `position`.
    UnpairedSurrogate { position: usize },
    /// A byte buffer with an odd length cannot hold whole code units.
    OddLength,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConvertError {
    Utf8(Utf8Error),
    Utf16(Utf16Error),
    /// The output buffer is too small; `written` units/bytes are valid.
    OutputTooSmall {
        written: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ByteOrder {
    Little,
    Big,
}

const fn is_high(unit: u16) -> bool {
    matches!(unit, 0xd800..=0xdbff)
}

const fn is_low(unit: u16) -> bool {
    matches!(unit, 0xdc00..=0xdfff)
}

/// Encodes `ch` as one or two UTF-16 code units.
pub fn encode(ch: char, output: &mut [u16; 2]) -> &[u16] {
    let value = ch as u32;
    if value < 0x10000 {
        output[0] = value as u16;
        &output[..1]
    } else {
        let offset = value - 0x10000;
        output[0] = 0xd800 | (offset >> 10) as u16;
        output[1] = 0xdc00 | (offset & 0x3ff) as u16;
        &output[..2]
    }
}

/// Decodes the first scalar value, returning it and the units consumed.
pub fn decode_first(input: &[u16]) -> Option<Result<(char, usize), Utf16Error>> {
    let &first = input.first()?;
    if is_low(first) {
        return Some(Err(Utf16Error::UnpairedSurrogate { position: 0 }));
    }
    if !is_high(first) {
        // Not a surrogate: always a valid scalar value.
        return Some(
            char::from_u32(first as u32)
                .map(|ch| (ch, 1))
                .ok_or(Utf16Error::UnpairedSurrogate { position: 0 }),
        );
    }
    match input.get(1) {
        Some(&second) if is_low(second) => {
            let value = 0x10000 + (((first as u32) & 0x3ff) << 10) + ((second as u32) & 0x3ff);
            Some(
                char::from_u32(value)
                    .map(|ch| (ch, 2))
                    .ok_or(Utf16Error::UnpairedSurrogate { position: 0 }),
            )
        }
        _ => Some(Err(Utf16Error::UnpairedSurrogate { position: 0 })),
    }
}

/// Iterates over scalar values; unpaired surrogates are reported, not hidden.
pub struct Chars<'a> {
    input: &'a [u16],
    position: usize,
}

impl<'a> Chars<'a> {
    pub const fn new(input: &'a [u16]) -> Self {
        Self { input, position: 0 }
    }
}

impl Iterator for Chars<'_> {
    type Item = Result<char, Utf16Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let start = self.position;
        match decode_first(&self.input[start..])? {
            Ok((ch, used)) => {
                self.position += used;
                Some(Ok(ch))
            }
            Err(_) => {
                self.position += 1;
                Some(Err(Utf16Error::UnpairedSurrogate { position: start }))
            }
        }
    }
}

/// Number of UTF-16 code units needed for valid UTF-8 `input`.
pub fn utf16_len_of_utf8(input: &[u8]) -> Result<usize, Utf8Error> {
    let mut units = 0usize;
    for ch in utf8::Chars::new(input) {
        units += if (ch? as u32) < 0x10000 { 1 } else { 2 };
    }
    Ok(units)
}

/// Converts UTF-8 to UTF-16 code units, returning the units written.
pub fn from_utf8(input: &[u8], output: &mut [u16]) -> Result<usize, ConvertError> {
    let mut written = 0;
    let mut units = [0u16; 2];
    for ch in utf8::Chars::new(input) {
        let encoded = encode(ch.map_err(ConvertError::Utf8)?, &mut units);
        let end = written + encoded.len();
        if end > output.len() {
            return Err(ConvertError::OutputTooSmall { written });
        }
        output[written..end].copy_from_slice(encoded);
        written = end;
    }
    Ok(written)
}

/// Converts UTF-16 code units to UTF-8, returning the bytes written.
pub fn to_utf8(input: &[u16], output: &mut [u8]) -> Result<usize, ConvertError> {
    let mut written = 0;
    let mut bytes = [0u8; 4];
    for ch in Chars::new(input) {
        let encoded = utf8::encode(ch.map_err(ConvertError::Utf16)?, &mut bytes);
        let end = written + encoded.len();
        if end > output.len() {
            return Err(ConvertError::OutputTooSmall { written });
        }
        output[written..end].copy_from_slice(encoded);
        written = end;
    }
    Ok(written)
}

/// Detects a byte-order mark, returning the order and the BOM length.
pub fn detect_bom(bytes: &[u8]) -> Option<(ByteOrder, usize)> {
    match bytes {
        [0xff, 0xfe, ..] => Some((ByteOrder::Little, 2)),
        [0xfe, 0xff, ..] => Some((ByteOrder::Big, 2)),
        _ => None,
    }
}

/// Reads code units from raw bytes in the given order.
pub fn units_from_bytes(
    bytes: &[u8],
    order: ByteOrder,
    output: &mut [u16],
) -> Result<usize, ConvertError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(ConvertError::Utf16(Utf16Error::OddLength));
    }
    let count = bytes.len() / 2;
    if count > output.len() {
        return Err(ConvertError::OutputTooSmall { written: 0 });
    }
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let pair = [pair[0], pair[1]];
        output[index] = match order {
            ByteOrder::Little => u16::from_le_bytes(pair),
            ByteOrder::Big => u16::from_be_bytes(pair),
        };
    }
    Ok(count)
}

/// Writes code units as raw bytes in the given order.
pub fn units_to_bytes(
    units: &[u16],
    order: ByteOrder,
    output: &mut [u8],
) -> Result<usize, ConvertError> {
    let length = units.len() * 2;
    if length > output.len() {
        return Err(ConvertError::OutputTooSmall { written: 0 });
    }
    for (index, unit) in units.iter().enumerate() {
        let pair = match order {
            ByteOrder::Little => unit.to_le_bytes(),
            ByteOrder::Big => unit.to_be_bytes(),
        };
        output[index * 2..index * 2 + 2].copy_from_slice(&pair);
    }
    Ok(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_every_scalar_like_core() {
        let mut ours = [0u16; 2];
        let mut reference = [0u16; 2];
        for ch in (0..=0x10ffffu32).filter_map(char::from_u32) {
            assert_eq!(encode(ch, &mut ours), ch.encode_utf16(&mut reference));
            let encoded = encode(ch, &mut ours);
            assert_eq!(decode_first(encoded), Some(Ok((ch, encoded.len()))));
        }
    }

    #[test]
    fn decodes_every_unit_pair_like_core() {
        // Every single unit, and every surrogate-range pair boundary.
        for first in 0..=0xffffu16 {
            let ours = decode_first(&[first]).unwrap().ok().map(|(ch, _)| ch);
            let reference = char::decode_utf16([first]).next().unwrap().ok();
            assert_eq!(ours, reference, "{first:04x}");
        }
        for (high, low) in [(0xd800, 0xdc00), (0xdbff, 0xdfff), (0xd83d, 0xde00)] {
            let ours = decode_first(&[high, low]).unwrap().unwrap().0;
            let reference = char::decode_utf16([high, low]).next().unwrap().unwrap();
            assert_eq!(ours, reference);
        }
    }

    #[test]
    fn known_surrogate_pairs() {
        let mut units = [0u16; 2];
        assert_eq!(encode('😀', &mut units), &[0xd83d, 0xde00]);
        assert_eq!(encode('\u{10000}', &mut units), &[0xd800, 0xdc00]);
        assert_eq!(encode('\u{10ffff}', &mut units), &[0xdbff, 0xdfff]);
        assert_eq!(encode('\u{ffff}', &mut units), &[0xffff]);
    }

    #[test]
    fn reports_unpaired_surrogates() {
        let input = [0x0061, 0xd800, 0x0062, 0xdc00, 0xd83d, 0xde00];
        let mut chars = Chars::new(&input);
        assert_eq!(chars.next(), Some(Ok('a')));
        assert_eq!(
            chars.next(),
            Some(Err(Utf16Error::UnpairedSurrogate { position: 1 }))
        );
        assert_eq!(chars.next(), Some(Ok('b')));
        assert_eq!(
            chars.next(),
            Some(Err(Utf16Error::UnpairedSurrogate { position: 3 }))
        );
        assert_eq!(chars.next(), Some(Ok('😀')));
        assert_eq!(chars.next(), None);
        // High surrogate at the very end.
        assert_eq!(
            Chars::new(&[0xd800]).next(),
            Some(Err(Utf16Error::UnpairedSurrogate { position: 0 }))
        );
    }

    #[test]
    fn converts_utf8_to_utf16_and_back() {
        let text = "IRON OS: ñandú, €, 日本語, 😀 y \u{10ffff}";
        let mut units = [0u16; 64];
        let count = from_utf8(text.as_bytes(), &mut units).unwrap();
        assert_eq!(count, text.encode_utf16().count());
        assert_eq!(count, utf16_len_of_utf8(text.as_bytes()).unwrap());
        for (ours, reference) in units[..count].iter().zip(text.encode_utf16()) {
            assert_eq!(*ours, reference);
        }
        let mut bytes = [0u8; 128];
        let length = to_utf8(&units[..count], &mut bytes).unwrap();
        assert_eq!(&bytes[..length], text.as_bytes());
    }

    #[test]
    fn conversion_errors_are_explicit() {
        let mut units = [0u16; 2];
        assert_eq!(
            from_utf8("ab😀".as_bytes(), &mut units),
            Err(ConvertError::OutputTooSmall { written: 2 })
        );
        assert!(matches!(
            from_utf8(b"a\xff", &mut units),
            Err(ConvertError::Utf8(Utf8Error::Invalid { position: 1 }))
        ));
        let mut bytes = [0u8; 8];
        assert_eq!(
            to_utf8(&[0x61, 0xdc00], &mut bytes),
            Err(ConvertError::Utf16(Utf16Error::UnpairedSurrogate {
                position: 1
            }))
        );
        assert_eq!(
            to_utf8(&[0x20ac, 0x20ac, 0x20ac], &mut bytes),
            Err(ConvertError::OutputTooSmall { written: 6 })
        );
    }

    #[test]
    fn byte_order_and_bom() {
        let bytes_le = [0xff, 0xfe, 0x3d, 0xd8, 0x00, 0xde];
        let bytes_be = [0xfe, 0xff, 0xd8, 0x3d, 0xde, 0x00];
        for bytes in [bytes_le, bytes_be] {
            let (order, skip) = detect_bom(&bytes).unwrap();
            let mut units = [0u16; 2];
            assert_eq!(units_from_bytes(&bytes[skip..], order, &mut units), Ok(2));
            assert_eq!(units, [0xd83d, 0xde00]);
            let mut back = [0u8; 4];
            assert_eq!(units_to_bytes(&units, order, &mut back), Ok(4));
            assert_eq!(back, bytes[skip..]);
        }
        assert_eq!(detect_bom(b"ab"), None);
        let mut units = [0u16; 2];
        assert_eq!(
            units_from_bytes(&[1, 2, 3], ByteOrder::Little, &mut units),
            Err(ConvertError::Utf16(Utf16Error::OddLength))
        );
    }
}
