//! UTF-16 code units on top of UTF-8 strings.
//!
//! Scripts index text by UTF-16 unit and may cut a pair in half. Half a pair
//! has no form in UTF-8, so it is kept as one of the last 2048 private
//! characters (`U+10F800` and up), and two halves that meet become one
//! character again.
//! shortcut: a page cannot use those private characters for itself.

use alloc::string::String;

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

/// The text of a string value: shared, and grown in place by its only owner.
/// It derefs to `str`, so that hosts need not know how it is held.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Text(alloc::rc::Rc<String>);

impl Text {
    pub fn ptr_eq(a: &Text, b: &Text) -> bool {
        alloc::rc::Rc::ptr_eq(&a.0, &b.0)
    }

    /// The buffer itself if nobody else holds it, or a copy with room for
    /// `more` bytes.
    pub fn into_string(self, more: usize) -> String {
        alloc::rc::Rc::try_unwrap(self.0).unwrap_or_else(|shared| {
            let mut copy = String::with_capacity(shared.len() + more);
            copy.push_str(&shared);
            copy
        })
    }
}

impl core::ops::Deref for Text {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        &self.0
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        Text(alloc::rc::Rc::new(text))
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
