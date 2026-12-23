//! What a sheet names outside itself: `url(…)` and `@import`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::syntax::{block_end, bracketed, find_top, ident, step, string, url};

/// An `@import`: the sheet at `url` goes at byte `at`, between `open` and
/// `close`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    pub at: usize,
    pub url: String,
    pub open: String,
    pub close: String,
}

/// Takes the `@import`s out of `css` and passes every address through
/// `resolve`, which knows where the sheet came from.
pub fn relocate(css: &str, resolve: &dyn Fn(&str) -> String) -> (String, Vec<Import>) {
    let b = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut imports = Vec::new();
    // Imports only count before the first rule.
    let mut heading = true;
    let (mut i, mut from) = (0, 0);
    while i < b.len() {
        let next = match b[i] {
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = css[i + 2..].find("*/").map_or(b.len(), |n| i + 4 + n);
                continue;
            }
            b'{' => {
                heading = false;
                i + 1
            }
            b'@' if heading
                && b.get(i..i + 7)
                    .is_some_and(|w| w.eq_ignore_ascii_case(b"@import")) =>
            {
                out.push_str(&css[from..i]);
                let end = find_top(css, i, b";").unwrap_or(b.len());
                if let Some(mut import) = import(&css[i + 7..end]) {
                    import.at = out.len();
                    import.url = resolve(&import.url);
                    imports.push(import);
                }
                i = (end + 1).min(b.len());
                from = i;
                continue;
            }
            _ => step(b, i),
        };
        if matches!(b[i], b'u' | b'U') && next > i + 1 {
            let end = match next == i + 3 {
                true => block_end(css, i + 3),
                false => next,
            };
            out.push_str(&css[from..i]);
            let address = url(&css[i..end]).unwrap_or_default();
            let address = resolve(&address)
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\a ");
            out.push_str(&format!("url(\"{address}\")"));
            (i, from) = (end, end);
            continue;
        }
        i = next;
    }
    out.push_str(&css[from.min(css.len())..]);
    (out, imports)
}

/// `url("x") layer(a) supports(b) screen`, what follows `@import`.
fn import(text: &str) -> Option<Import> {
    let text = text.trim_start();
    let (url, mut rest) = match string(text) {
        Some(found) => found,
        None => {
            let open = text.find('(')?;
            let raw = step(text.as_bytes(), 0);
            let end = if raw > open {
                raw
            } else {
                block_end(text, open)
            };
            (url(&text[..end])?, &text[end..])
        }
    };
    let (mut open, mut close) = (String::new(), String::new());
    let mut wrap = |head: String| {
        open.push_str(&head);
        open.push('{');
        close.push('}');
    };
    loop {
        rest = rest.trim();
        let Some((name, tail)) = ident(rest) else {
            break;
        };
        let name = name.to_ascii_lowercase();
        match (name.as_str(), bracketed(tail)) {
            ("layer", Some((inner, after))) => {
                wrap(format!("@layer {inner}"));
                rest = after;
            }
            ("layer", None) => {
                wrap(String::from("@layer"));
                rest = tail;
            }
            ("supports", Some((inner, after))) => {
                wrap(format!("@supports ({inner})"));
                rest = after;
            }
            _ => break,
        }
    }
    if !rest.is_empty() {
        wrap(format!("@media {rest}"));
    }
    Some(Import {
        at: 0,
        url,
        open,
        close,
    })
}
