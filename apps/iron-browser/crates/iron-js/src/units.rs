//! UTF-16 code units on top of UTF-8 strings.
//!
//! Scripts index text by UTF-16 unit and may cut a pair in half. Half a pair
//! has no form in UTF-8, so it is kept as one of the last 2048 private
//! characters (`U+10F800` and up), and two halves that meet become one
//! character again.
//! shortcut: a page cannot use those private characters for itself.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::OnceCell;
use core::cmp::Ordering;

// shortcut: a lone surrogate is kept as a private-use character, so a real
// U+10F800..10FFFF reads as one; keeping them apart needs another string form.
const HALVES: u32 = 0x10f800;

fn is_half(c: char) -> bool {
    u32::from(c) >= HALVES
}

/// The text form of a code unit or code point.
pub fn from_code(code: u32) -> char {
    match code {
        0xd800..=0xdfff => char::from_u32(code - 0xd800 + HALVES),
        _ => char::from_u32(code),
    }
    .unwrap_or('\u{fffd}')
}

/// The code unit, or the code point of a whole character.
pub fn code_of(c: char) -> u32 {
    match u32::from(c) {
        code if code >= HALVES => code - HALVES + 0xd800,
        code => code,
    }
}

/// The character two halves make.
pub fn pair(high: char, low: char) -> Option<char> {
    let (high, low) = (code_of(high), code_of(low));
    ((0xd800..0xdc00).contains(&high) && (0xdc00..0xe000).contains(&low))
        .then(|| char::from_u32(0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00)))
        .flatten()
}

/// The UTF-16 units of `text`, one `char` each.
pub fn units(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().flat_map(|c| {
        let code = u32::from(c);
        if code < 0x10000 || is_half(c) {
            [Some(c), None]
        } else {
            let code = code - 0x10000;
            [
                Some(from_code(0xd800 + (code >> 10))),
                Some(from_code(0xdc00 + (code & 0x3ff))),
            ]
        }
        .into_iter()
        .flatten()
    })
}

pub fn count(text: &str) -> usize {
    if text.is_ascii() {
        return text.len();
    }
    text.chars()
        .map(|c| 1 + usize::from(u32::from(c) >= 0x10000 && !is_half(c)))
        .sum()
}

/// `text` with its halves joined, or `None` if there are none to join.
pub fn joined(text: &str) -> Option<String> {
    // Every half starts with this byte.
    if !text.as_bytes().contains(&0xf4) {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek().and_then(|next| pair(c, *next)) {
            Some(whole) => {
                chars.next();
                out.push(whole);
            }
            None => out.push(c),
        }
    }
    Some(out)
}

/// The text of a list of code units or code points.
pub fn from_codes(codes: impl IntoIterator<Item = u32>) -> String {
    let text: String = codes.into_iter().map(from_code).collect();
    joined(&text).unwrap_or(text)
}

pub fn is_well_formed(text: &str) -> bool {
    !text.chars().any(is_half)
}

/// `text` as it leaves the engine: a lone half becomes `U+FFFD`.
pub fn well_formed(text: &str) -> String {
    text.chars()
        .map(|c| if is_half(c) { '\u{fffd}' } else { c })
        .collect()
}

/// Units between two marks of an [`Index`].
const STRIDE: usize = 64;

/// Where the units of a text are, worked out once.
struct Index {
    units: usize,
    /// Byte and unit of the first character at or after each stride. Empty for
    /// ASCII, where a unit is a byte.
    marks: Vec<(usize, usize)>,
}

impl Index {
    fn new(text: &str) -> Index {
        if text.is_ascii() {
            return Index {
                units: text.len(),
                marks: Vec::new(),
            };
        }
        let mut marks = Vec::with_capacity(text.len() / STRIDE + 1);
        let mut units = 0;
        for (byte, c) in text.char_indices() {
            if units >= marks.len() * STRIDE {
                marks.push((byte, units));
            }
            units += width(c);
        }
        Index { units, marks }
    }
}

/// How many units `c` is.
fn width(c: char) -> usize {
    1 + usize::from(u32::from(c) >= 0x10000 && !is_half(c))
}

/// The half `second` of a character past U+FFFF.
fn half(c: char, second: bool) -> char {
    let code = u32::from(c) - 0x10000;
    from_code(if second {
        0xdc00 + (code & 0x3ff)
    } else {
        0xd800 + (code >> 10)
    })
}

struct Data {
    string: String,
    // Boxed: few strings are ever read by unit.
    index: OnceCell<Box<Index>>,
}

/// The text of a string value: shared, and grown in place by its only owner.
/// It derefs to `str`, so that hosts need not know how it is held.
#[derive(Clone)]
pub struct Text(Rc<Data>);

impl Text {
    pub fn ptr_eq(a: &Text, b: &Text) -> bool {
        Rc::ptr_eq(&a.0, &b.0)
    }

    /// The buffer itself if nobody else holds it, or a copy with room for
    /// `more` bytes.
    pub fn into_string(self, more: usize) -> String {
        match Rc::try_unwrap(self.0) {
            Ok(data) => data.string,
            Err(shared) => {
                let mut copy = String::with_capacity(shared.string.len() + more);
                copy.push_str(&shared.string);
                copy
            }
        }
    }

    fn index(&self) -> &Index {
        self.0
            .index
            .get_or_init(|| Box::new(Index::new(&self.0.string)))
    }

    /// The length in UTF-16 units.
    pub fn units_len(&self) -> usize {
        self.index().units
    }

    /// The byte of the character that holds unit `at`, and whether `at` is its
    /// second half. Past the end it is the end.
    pub fn byte_of(&self, at: usize) -> (usize, bool) {
        let index = self.index();
        if at >= index.units {
            return (self.len(), false);
        }
        if index.marks.is_empty() {
            return (at, false);
        }
        let mut mark = (at / STRIDE).min(index.marks.len() - 1);
        if index.marks[mark].1 > at {
            mark -= 1;
        }
        let (byte, mut unit) = index.marks[mark];
        for (offset, c) in self[byte..].char_indices() {
            let next = unit + width(c);
            if next > at {
                return (byte + offset, at > unit);
            }
            unit = next;
        }
        (self.len(), false)
    }

    /// The unit at which the character starting at byte `at` begins.
    pub fn unit_of(&self, at: usize) -> usize {
        let index = self.index();
        if index.marks.is_empty() {
            return at;
        }
        let mark = index.marks.partition_point(|mark| mark.0 <= at);
        let (byte, unit) = index.marks[mark.saturating_sub(1)];
        unit + count(&self[byte..at])
    }

    /// The code unit at `at`, as [`from_code`] writes it.
    pub fn unit_at(&self, at: usize) -> Option<char> {
        if at >= self.units_len() {
            return None;
        }
        let (byte, second) = self.byte_of(at);
        let c = self[byte..].chars().next()?;
        Some(if width(c) == 2 { half(c, second) } else { c })
    }

    /// The units from `from` up to `to`.
    pub fn slice_units(&self, from: usize, to: usize) -> Text {
        let to = to.min(self.units_len());
        if from >= to {
            return Text::from("");
        }
        if from == 0 && to == self.units_len() {
            return self.clone();
        }
        let (mut start, cut_start) = self.byte_of(from);
        let (end, cut_end) = self.byte_of(to);
        let mut out = String::with_capacity(end.saturating_sub(start) + 4);
        if cut_start && let Some(c) = self[start..].chars().next() {
            out.push(half(c, true));
            start += c.len_utf8();
        }
        if start < end {
            out.push_str(&self[start..end]);
        }
        if cut_end && let Some(c) = self[end..].chars().next() {
            out.push(half(c, false));
        }
        out.into()
    }
}

impl core::ops::Deref for Text {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        &self.0.string
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Text) -> bool {
        **self == **other
    }
}

impl Eq for Text {}

impl PartialOrd for Text {
    fn partial_cmp(&self, other: &Text) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Text {
    fn cmp(&self, other: &Text) -> Ordering {
        (**self).cmp(&**other)
    }
}

impl Default for Text {
    fn default() -> Self {
        Text::from(String::new())
    }
}

impl From<String> for Text {
    fn from(string: String) -> Self {
        Text(Rc::new(Data {
            string,
            index: OnceCell::new(),
        }))
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Text::from(String::from(text))
    }
}

impl core::fmt::Debug for Text {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(&**self, f)
    }
}

impl core::fmt::Display for Text {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Display::fmt(&**self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_of_a_long_mixed_text() {
        let text = Text::from("a\u{1f600}é".repeat(100));
        let all: Vec<char> = units(&text).collect();
        assert_eq!(text.units_len(), all.len());
        for (at, unit) in all.iter().enumerate() {
            assert_eq!(text.unit_at(at), Some(*unit));
        }
        for from in (0..all.len()).step_by(7) {
            for to in (from..all.len()).step_by(13) {
                let expected: String = all[from..to].iter().collect();
                let expected = joined(&expected).unwrap_or(expected);
                assert_eq!(&*text.slice_units(from, to), expected);
            }
        }
    }
}
