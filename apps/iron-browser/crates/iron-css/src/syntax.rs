//! Scanning CSS text: strings, escapes, comments, brackets and raw `url()`s
//! are stepped over whole, so the rest of the crate only sees delimiters
//! that mean something.

use alloc::string::String;
use alloc::vec::Vec;

pub(crate) fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80
}

/// Index after the string, escape, raw `url(…)` or single byte at `i`.
pub(crate) fn step(b: &[u8], i: usize) -> usize {
    let ended = |from: usize, close: u8| {
        let mut at = from;
        while at < b.len() {
            match b[at] {
                b'\\' => at += 2,
                // An unescaped line break ends a broken string.
                b'\n' if close != b')' => return at,
                c if c == close => return at + 1,
                _ => at += 1,
            }
        }
        b.len()
    };
    match b[i] {
        b'\\' => (i + 2).min(b.len()),
        q @ (b'"' | b'\'') => ended(i + 1, q),
        b'u' | b'U'
            if b.get(i..i + 4)
                .is_some_and(|w| w.eq_ignore_ascii_case(b"url("))
                && (i == 0 || !is_ident_byte(b[i - 1])) =>
        {
            let inner = b[i + 4..].iter().find(|c| !c.is_ascii_whitespace());
            match inner {
                Some(b'"' | b'\'') => i + 3,
                _ => ended(i + 4, b')'),
            }
        }
        _ => i + 1,
    }
}

/// The bytes `step` and `nest` treat apart from the rest. The loops below
/// pass over all the others with one look each.
const SPECIAL: [bool; 256] = {
    let mut table = [false; 256];
    let bytes = b"\\\"'()[]{}uU/";
    let mut i = 0;
    while i < bytes.len() {
        table[bytes[i] as usize] = true;
        i += 1;
    }
    table
};

/// Index of the first byte at or after `from`, outside brackets and strings,
/// that is one of `wanted`.
pub(crate) fn find_top(text: &str, from: usize, wanted: &[u8]) -> Option<usize> {
    let b = text.as_bytes();
    let (mut i, mut open) = (from, Vec::new());
    while i < b.len() {
        if open.is_empty() && wanted.contains(&b[i]) {
            return Some(i);
        }
        if !SPECIAL[usize::from(b[i])] {
            i += 1;
            continue;
        }
        nest(&mut open, b[i]);
        i = step(b, i);
    }
    None
}

/// Tracks the brackets still open: a closing one only counts for its pair.
fn nest(open: &mut Vec<u8>, byte: u8) {
    match byte {
        b'(' => open.push(b')'),
        b'[' => open.push(b']'),
        b'{' => open.push(b'}'),
        _ if open.last() == Some(&byte) => {
            open.pop();
        }
        _ => {}
    }
}

/// Index just past the bracket that closes the one at `open`, or the length.
pub(crate) fn block_end(text: &str, open: usize) -> usize {
    let b = text.as_bytes();
    let (mut i, mut stack) = (open, Vec::new());
    while i < b.len() {
        nest(&mut stack, b[i]);
        if stack.is_empty() {
            return i + 1;
        }
        i = step(b, i);
        while i < b.len() && !SPECIAL[usize::from(b[i])] {
            i += 1;
        }
    }
    b.len()
}

/// What is between the braces. An unterminated block runs to the end of the
/// text, whose last character may be longer than one byte.
pub(crate) fn block_body(text: &str, open: usize, end: usize) -> &str {
    let inner = &text[open + 1..end];
    inner.strip_suffix('}').unwrap_or(inner)
}

/// The inside of the bracket that `text` starts with, and what follows.
pub(crate) fn bracketed(text: &str) -> Option<(&str, &str)> {
    if !text.starts_with(['(', '[', '{']) {
        return None;
    }
    let end = block_end(text, 0);
    text[1..end]
        .ends_with([')', ']', '}'])
        .then(|| (&text[1..end - 1], &text[end..]))
}

/// Splits `text` at `separator`s that are outside brackets and strings.
pub(crate) fn split_outside(text: &str, separator: impl Fn(char) -> bool) -> Vec<&str> {
    let b = text.as_bytes();
    let (mut out, mut open) = (Vec::new(), Vec::new());
    let (mut i, mut from) = (0, 0);
    while i < b.len() {
        if open.is_empty() && b[i].is_ascii() && separator(char::from(b[i])) {
            out.push(text[from..i].trim());
            i += 1;
            from = i;
            continue;
        }
        if !SPECIAL[usize::from(b[i])] {
            i += 1;
            continue;
        }
        nest(&mut open, b[i]);
        i = step(b, i);
    }
    out.push(text[from..].trim());
    out.retain(|part| !part.is_empty());
    out
}

pub(crate) fn words(text: &str) -> Vec<&str> {
    split_outside(text, |c| c.is_ascii_whitespace())
}

/// `name(args)` → `args`, ignoring case.
pub(crate) fn call<'a>(token: &'a str, name: &str) -> Option<&'a str> {
    let head = token.get(..name.len())?;
    head.eq_ignore_ascii_case(name).then_some(())?;
    token[name.len()..].strip_prefix('(')?.strip_suffix(')')
}

/// Removes comments. Two names that a comment kept apart stay apart.
pub(crate) fn strip_comments(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut from) = (0, 0);
    while i < b.len() {
        if b[i] != b'/' || b.get(i + 1) != Some(&b'*') {
            i = if SPECIAL[usize::from(b[i])] {
                step(b, i)
            } else {
                i + 1
            };
            continue;
        }
        out.push_str(&text[from..i]);
        let end = text[i + 2..].find("*/").map_or(b.len(), |n| i + 4 + n);
        let joins = i > 0 && is_ident_byte(b[i - 1]);
        if joins && b.get(end).is_some_and(|&c| is_ident_byte(c)) {
            out.push(' ');
        }
        (i, from) = (end, end);
    }
    out.push_str(&text[from..]);
    out
}

/// Reads the escape after a `\`: the character it stands for and what follows.
pub(crate) fn unescape(text: &str) -> (Option<char>, &str) {
    let digits = text.bytes().take(6);
    let hex = digits.take_while(u8::is_ascii_hexdigit).count();
    if hex == 0 {
        let mut chars = text.chars();
        return (chars.next(), chars.as_str());
    }
    let code = u32::from_str_radix(&text[..hex], 16).unwrap_or(0);
    let c = char::from_u32(code).filter(|&c| c != '\0');
    let rest = &text[hex..];
    let rest = rest.strip_prefix("\r\n").unwrap_or(
        rest.strip_prefix(|c: char| c.is_ascii_whitespace())
            .unwrap_or(rest),
    );
    (Some(c.unwrap_or('\u{fffd}')), rest)
}

/// The name at the start of `text`, unescaped, and what follows it.
pub(crate) fn ident(text: &str) -> Option<(String, &str)> {
    let (mut out, mut rest) = (String::new(), text);
    while let Some(c) = rest.chars().next() {
        if is_ident_char(c) {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        } else if c == '\\' && rest.len() > 1 && !rest[1..].starts_with('\n') {
            let (c, tail) = unescape(&rest[1..]);
            out.extend(c);
            rest = tail;
        } else {
            break;
        }
    }
    (!out.is_empty()).then_some((out, rest))
}

/// The quoted string at the start of `text`, unescaped, and what follows.
pub(crate) fn string(text: &str) -> Option<(String, &str)> {
    let quote = text.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let (mut out, mut rest) = (String::new(), &text[1..]);
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c == quote {
            break;
        } else if c != '\\' {
            out.push(c);
        } else if let Some(tail) = rest.strip_prefix('\n') {
            rest = tail;
        } else {
            let (c, tail) = unescape(rest);
            out.extend(c);
            rest = tail;
        }
    }
    Some((out, rest))
}

/// The address of the first `url(…)` in `text`.
pub(crate) fn url(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let named = b
            .get(i..i + 4)
            .is_some_and(|w| w.eq_ignore_ascii_case(b"url("));
        if named && (i == 0 || !is_ident_byte(b[i - 1])) {
            let inner = text[i + 4..].trim_start();
            if let Some((address, _)) = string(inner) {
                return Some(address);
            }
            let (mut out, mut rest) = (String::new(), inner);
            while let Some(c) = rest.chars().next().filter(|&c| c != ')') {
                rest = &rest[c.len_utf8()..];
                if c == '\\' {
                    let (c, tail) = unescape(rest);
                    out.extend(c);
                    rest = tail;
                } else {
                    out.push(c);
                }
            }
            out.truncate(out.trim_end().len());
            return Some(out);
        }
        i = step(b, i);
    }
    None
}

/// FNV-1a hash of a name or address, never 0.
pub(crate) fn hash(text: &str) -> u32 {
    let hash = text.bytes().fold(0x811c_9dc5u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    hash.max(1)
}
