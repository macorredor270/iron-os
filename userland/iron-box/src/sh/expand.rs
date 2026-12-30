//! Word expansion: braces, tilde, parameters, command substitution, arithmetic,
//! field splitting, patterns and file name generation.

use super::editor::directory;
use super::parser::{self, is_name};
use super::{
    DOTGLOB, FAILGLOB, GLOBSTAR, Key, NOCASEGLOB, NOCASEMATCH, NULLGLOB, Shell, Value, shopt,
};
use alloc::borrow::Cow;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_rt::sys;

const MAX_FIELDS: usize = 100_000;
const MAX_DEPTH: usize = 64;

type Result<T> = core::result::Result<T, String>;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Field splitting and file name generation.
    Fields,
    /// One string, as in assignments and redirection targets.
    Single,
    /// One pattern: quoted characters are escaped with a backslash.
    Pattern,
    /// A regular expression, with the same rule.
    Regex,
}

struct Out {
    mode: Mode,
    fields: Vec<String>,
    text: String,
    pattern: String,
    started: bool,
    magic: bool,
    globs: bool,
    /// Some pattern matched no file.
    unmatched: bool,
}

impl Out {
    fn new(mode: Mode) -> Out {
        Out {
            mode,
            fields: Vec::new(),
            text: String::new(),
            pattern: String::new(),
            started: false,
            magic: false,
            globs: true,
            unmatched: false,
        }
    }

    fn literal(&mut self, ch: char) {
        self.text.push(ch);
        if self.mode == Mode::Single {
            self.started = true;
            return;
        }
        if matches!(ch, '*' | '?' | '[' | ']' | '\\' | '(' | ')' | '|')
            || (self.mode == Mode::Regex && matches!(ch, '.' | '^' | '$' | '+' | '{' | '}'))
        {
            self.pattern.push('\\');
        }
        self.pattern.push(ch);
        self.started = true;
    }

    fn plain(&mut self, ch: char) {
        self.text.push(ch);
        self.pattern.push(ch);
        self.magic |= matches!(ch, '*' | '?' | '[' | '(');
        self.started = true;
    }

    fn end_field(&mut self) {
        if !self.started {
            return;
        }
        let text = core::mem::take(&mut self.text);
        let pattern = core::mem::take(&mut self.pattern);
        let magic = core::mem::take(&mut self.magic);
        self.started = false;
        if self.fields.len() >= MAX_FIELDS {
            return;
        }
        let magic = magic && self.globs && has_magic(&pattern);
        let found = if magic { glob(&pattern) } else { Vec::new() };
        if found.is_empty() {
            self.unmatched |= magic;
            if !(magic && shopt(NULLGLOB)) {
                self.fields.push(text);
            }
        } else {
            self.fields.extend(found);
        }
    }

    /// Adds the result of an expansion. It is data: never parsed again.
    fn value(&mut self, value: &str, quoted: bool, ifs: &str) {
        // One string has no fields and no patterns.
        if self.mode == Mode::Single {
            self.text.push_str(value);
            self.started |= !value.is_empty();
            return;
        }
        for ch in value.chars() {
            if quoted {
                self.literal(ch);
            } else if self.mode == Mode::Fields && ifs.contains(ch) {
                // Non-blank separators delimit even empty fields.
                self.started |= !ch.is_whitespace();
                self.end_field();
            } else {
                self.plain(ch);
            }
        }
    }

    fn values(&mut self, values: &[String], quoted: bool, separate: bool, ifs: &str) {
        for (i, value) in values.iter().enumerate() {
            if i > 0 {
                if self.mode == Mode::Fields && (separate || !quoted) {
                    self.end_field();
                } else {
                    let join = if separate {
                        Some(' ')
                    } else {
                        ifs.chars().next()
                    };
                    if let Some(join) = join {
                        self.literal(join);
                    }
                }
            }
            self.value(value, quoted, ifs);
            self.started |= quoted;
        }
    }
}

/// Position of the `close` that matches an opening already consumed.
fn closing(chars: &[char], mut at: usize, open: char, close: char) -> Option<usize> {
    if close == ')' && chars.get(at).is_some_and(|c| *c != '(') {
        let rest = string(&chars[at..]);
        let end = parser::substitution_end(&rest)?;
        return Some(at + rest[..end].chars().count() - 1);
    }
    let mut depth = 0;
    let mut quote = None;
    while at < chars.len() {
        let ch = chars[at];
        if ch == '\\' && quote != Some('\'') {
            at += 2;
            continue;
        }
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == close && depth == 0 => return Some(at),
            None if ch == '\'' || ch == '"' || ch == '`' => quote = Some(ch),
            None if ch == open => depth += 1,
            None if ch == close => depth -= 1,
            None => {}
        }
        at += 1;
    }
    None
}

fn string(chars: &[char]) -> String {
    chars.iter().collect()
}

/// `{a,b}` and `{1..5}` expansion of a raw word.
pub fn braces(word: &str, out: &mut Vec<String>) {
    let chars: Vec<char> = word.chars().collect();
    let mut at = 0;
    let mut quote = None;
    while at < chars.len() && out.len() < MAX_FIELDS {
        let ch = chars[at];
        if ch == '\\' && quote != Some('\'') {
            at += 2;
            continue;
        }
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '\'' || ch == '"' || ch == '`' => quote = Some(ch),
            None if ch == '$' && matches!(chars.get(at + 1), Some('{' | '(')) => {
                let (open, close) = if chars[at + 1] == '{' {
                    ('{', '}')
                } else {
                    ('(', ')')
                };
                at = closing(&chars, at + 2, open, close).unwrap_or(chars.len());
            }
            None if ch == '{' => {
                if let Some(end) = closing(&chars, at + 1, '{', '}')
                    && let Some(parts) = alternatives(&chars[at + 1..end])
                {
                    for part in parts {
                        let joined = string(&chars[..at]) + &part + &string(&chars[end + 1..]);
                        braces(&joined, out);
                        if out.len() >= MAX_FIELDS {
                            break;
                        }
                    }
                    return;
                }
            }
            None => {}
        }
        at += 1;
    }
    out.push(word.to_string());
}

fn alternatives(body: &[char]) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let (mut start, mut depth, mut at) = (0, 0, 0);
    while at < body.len() {
        match body[at] {
            '\\' => at += 1,
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(string(&body[start..at]));
                start = at + 1;
            }
            _ => {}
        }
        at += 1;
    }
    if !parts.is_empty() {
        parts.push(string(&body[start..]));
        return Some(parts);
    }
    let text = string(body);
    let mut range = text.split("..");
    let (from, to) = (range.next()?, range.next()?);
    let step = match range.next() {
        Some(s) => s.parse::<i64>().ok()?.unsigned_abs().max(1),
        None => 1,
    };
    let letter = |s: &str| {
        let mut c = s.chars();
        c.next()
            .filter(|ch| ch.is_ascii_alphabetic() && c.next().is_none())
    };
    let (low, high, letters) = match (from.parse::<i64>(), to.parse::<i64>()) {
        (Ok(a), Ok(b)) => (a, b, false),
        _ => (letter(from)? as i64, letter(to)? as i64, true),
    };
    let count = low.abs_diff(high) / step;
    if count >= MAX_FIELDS as u64 {
        return None;
    }
    let pad = if from.starts_with('0') || to.starts_with('0') {
        from.len().max(to.len())
    } else {
        0
    };
    Some(
        (0..=count)
            .map(|i| {
                let offset = (i * step) as i64;
                let n = if low <= high {
                    low + offset
                } else {
                    low - offset
                };
                if letters {
                    (n as u8 as char).to_string()
                } else {
                    format!("{n:0pad$}")
                }
            })
            .collect(),
    )
}

/// Length of a `[...]` class at the start of `pattern`, and whether `ch`
/// belongs to it. `None` when it is not a class.
fn class(pattern: &[char], ch: char) -> Option<(usize, bool)> {
    let mut at = 1;
    let negate = matches!(pattern.get(at), Some('!' | '^'));
    at += usize::from(negate);
    let mut matched = false;
    let first = at;
    loop {
        let &c = pattern.get(at)?;
        if c == ']' && at > first {
            return Some((at + 1, matched != negate));
        }
        if c == '[' && pattern.get(at + 1) == Some(&':') {
            let end = (at + 2..pattern.len()).find(|&i| pattern[i] == ']')?;
            matched |= match string(&pattern[at + 2..end]).trim_end_matches(':') {
                "alpha" => ch.is_alphabetic(),
                "digit" => ch.is_ascii_digit(),
                "alnum" => ch.is_alphanumeric(),
                "space" => ch.is_whitespace(),
                "upper" => ch.is_uppercase(),
                "lower" => ch.is_lowercase(),
                "punct" => ch.is_ascii_punctuation(),
                _ => false,
            };
            at = end + 1;
        } else if pattern.get(at + 1) == Some(&'-')
            && pattern.get(at + 2).is_some_and(|&e| e != ']')
        {
            matched |= c <= ch && ch <= pattern[at + 2];
            at += 3;
        } else {
            matched |= c == ch;
            at += 1;
        }
    }
}

/// End of the group `(...)` whose `(` is at `at`.
fn group_end(pattern: &[char], at: usize) -> Option<usize> {
    let mut depth = 0;
    let mut i = at;
    while i < pattern.len() {
        match pattern[i] {
            '\\' => i += 1,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn group_at(pattern: &[char], at: usize) -> Option<usize> {
    let opens = matches!(pattern.get(at), Some('?' | '*' | '+' | '@' | '!'))
        && pattern.get(at + 1) == Some(&'(');
    if opens {
        group_end(pattern, at + 1)
    } else {
        None
    }
}

fn has_groups(pattern: &[char]) -> bool {
    let mut at = 0;
    while at < pattern.len() {
        if pattern[at] == '\\' {
            at += 2;
        } else if group_at(pattern, at).is_some() {
            return true;
        } else {
            at += 1;
        }
    }
    false
}

/// Matches a pattern with groups: `?(a|b)`, `*(...)`, `+(...)`, `@(...)`, `!(...)`.
fn match_groups(pattern: &[char], text: &[char], fuel: &mut usize) -> bool {
    let (mut p, mut t) = (0, 0);
    loop {
        *fuel = fuel.saturating_sub(1);
        if *fuel == 0 {
            return false;
        }
        let Some(&c) = pattern.get(p) else {
            return t == text.len();
        };
        if let Some(end) = group_at(pattern, p) {
            let rest = &pattern[end + 1..];
            let text = &text[t..];
            let mut choices = Vec::new();
            let (mut from, mut i) = (p + 2, p + 2);
            while i < end {
                match pattern[i] {
                    '\\' => i += 1,
                    '(' => i = group_end(pattern, i).unwrap_or(i),
                    '|' => {
                        choices.push(&pattern[from..i]);
                        from = i + 1;
                    }
                    _ => {}
                }
                i += 1;
            }
            choices.push(&pattern[from..end]);
            let mut again = Vec::new();
            if matches!(c, '*' | '+') {
                again.push('*');
                again.extend_from_slice(&pattern[p + 1..]);
            }
            if matches!(c, '?' | '*') && match_groups(rest, text, fuel) {
                return true;
            }
            for cut in 0..=text.len() {
                let (head, tail) = text.split_at(cut);
                let hit = choices
                    .iter()
                    .any(|choice| match_groups(choice, head, fuel));
                if hit != (c != '!') {
                    continue;
                }
                if match_groups(rest, tail, fuel)
                    || (cut > 0 && !again.is_empty() && match_groups(&again, tail, fuel))
                {
                    return true;
                }
            }
            return false;
        }
        if c == '*' {
            return (t..=text.len()).any(|i| match_groups(&pattern[p + 1..], &text[i..], fuel));
        }
        let Some(&letter) = text.get(t) else {
            return false;
        };
        let step = match c {
            '?' => Some(1),
            '[' => match class(&pattern[p..], letter) {
                Some((length, found)) => found.then_some(length),
                None => (letter == '[').then_some(1),
            },
            '\\' if p + 1 < pattern.len() => (pattern[p + 1] == letter).then_some(2),
            c => (c == letter).then_some(1),
        };
        let Some(step) = step else {
            return false;
        };
        p += step;
        t += 1;
    }
}

fn match_chars(pattern: &[char], text: &[char]) -> bool {
    if has_groups(pattern) {
        return match_groups(pattern, text, &mut 2_000_000);
    }
    let (mut p, mut t) = (0, 0);
    // Backtracking to the last `*` only keeps this polynomial.
    let mut star = None;
    while t < text.len() {
        let step = match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
                continue;
            }
            Some('?') => Some(1),
            Some('[') => match class(&pattern[p..], text[t]) {
                Some((length, found)) => found.then_some(length),
                None => (text[t] == '[').then_some(1),
            },
            Some('\\') if p + 1 < pattern.len() => (pattern[p + 1] == text[t]).then_some(2),
            Some(&c) => (c == text[t]).then_some(1),
            None => None,
        };
        if let Some(step) = step {
            p += step;
            t += 1;
        } else if let Some((at, from)) = star {
            p = at + 1;
            t = from + 1;
            star = Some((at, t));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// `matches` for `case` and `[[`, which `nocasematch` affects.
pub fn match_name(pattern: &str, text: &str) -> bool {
    if shopt(NOCASEMATCH) {
        matches(&pattern.to_lowercase(), &text.to_lowercase())
    } else {
        matches(pattern, text)
    }
}

pub fn matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    match_chars(&pattern, &text)
}

fn unescape_pattern(pattern: &str) -> String {
    let mut out = String::new();
    let mut escaped = false;
    for ch in pattern.chars() {
        if ch == '\\' && !escaped {
            escaped = true;
        } else {
            out.push(ch);
            escaped = false;
        }
    }
    out
}

/// An unescaped `*`, `?` or `[...]` (a lone `[` is the `test` command).
fn has_magic(pattern: &str) -> bool {
    if pattern.contains('(') && has_groups(&pattern.chars().collect::<Vec<_>>()) {
        return true;
    }
    let mut escaped = false;
    let mut bracket = false;
    pattern.chars().any(|ch| {
        let live = !escaped;
        escaped = live && ch == '\\';
        bracket |= live && ch == '[';
        live && (matches!(ch, '*' | '?') || (ch == ']' && bracket))
    })
}

/// `**`: `base` itself and every directory below it, or everything.
fn descend(base: &str, everything: bool, depth: usize, out: &mut Vec<String>) {
    if !everything || depth == 0 && !base.is_empty() {
        out.push(base.to_string());
    }
    if depth >= MAX_DEPTH {
        return;
    }
    for (name, is_dir) in directory(if base.is_empty() { "." } else { base }) {
        if (name.starts_with('.') && !shopt(DOTGLOB)) || out.len() >= MAX_FIELDS {
            continue;
        }
        let path = format!("{base}{name}");
        // Links are listed but not followed.
        let link = sys::fstatat(sys::AT_FDCWD, &path, false)
            .is_ok_and(|s| s.mode & 0o170_000 == 0o120_000);
        if everything {
            out.push(path.clone());
        }
        if is_dir && !link {
            descend(&(path + "/"), everything, depth + 1, out);
        }
    }
}

/// Sorted paths that match; empty when none do.
fn glob(pattern: &str) -> Vec<String> {
    let mut paths = alloc::vec![String::new()];
    if pattern.starts_with('/') {
        paths[0].push('/');
    }
    let parts: Vec<&str> = pattern.split('/').filter(|p| !p.is_empty()).collect();
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len() && !pattern.ends_with('/');
        let mut next = Vec::new();
        for base in &paths {
            if *part == "**" && shopt(GLOBSTAR) {
                descend(base, last, 0, &mut next);
            } else if has_magic(part) {
                let dir = if base.is_empty() { "." } else { base };
                for (name, is_dir) in directory(dir) {
                    if (last || is_dir)
                        && (!name.starts_with('.') || part.starts_with('.') || shopt(DOTGLOB))
                        && if shopt(NOCASEGLOB) {
                            matches(&part.to_lowercase(), &name.to_lowercase())
                        } else {
                            matches(part, &name)
                        }
                        && next.len() < MAX_FIELDS
                    {
                        next.push(format!("{base}{name}{}", if last { "" } else { "/" }));
                    }
                }
            } else {
                let path = format!("{base}{}", unescape_pattern(part));
                if sys::fstatat(sys::AT_FDCWD, &path, false).is_ok() {
                    next.push(if last { path } else { path + "/" });
                }
            }
        }
        paths = next;
    }
    paths.sort();
    paths
}

/// Removes the shortest or longest prefix or suffix that matches.
fn trim(value: &str, pattern: &str, suffix: bool, longest: bool) -> String {
    let mut cuts: Vec<usize> = value.char_indices().map(|(i, _)| i).collect();
    cuts.push(value.len());
    // Ascending cuts give the shortest prefix and the longest suffix first.
    if suffix != longest {
        cuts.reverse();
    }
    for cut in cuts {
        let (head, tail) = value.split_at(cut);
        let (part, keep) = if suffix { (tail, head) } else { (head, tail) };
        if matches(pattern, part) {
            return keep.to_string();
        }
    }
    value.to_string()
}

fn replace(value: &str, pattern: &str, with: &str, all: bool, anchor: char) -> String {
    if !has_magic(pattern) {
        let plain = unescape_pattern(pattern);
        return match anchor {
            _ if plain.is_empty() && anchor == '#' => format!("{with}{value}"),
            _ if plain.is_empty() && anchor == '%' => format!("{value}{with}"),
            _ if plain.is_empty() => value.to_string(),
            '#' => match value.strip_prefix(&plain) {
                Some(rest) => format!("{with}{rest}"),
                None => value.to_string(),
            },
            '%' => match value.strip_suffix(&plain) {
                Some(rest) => format!("{rest}{with}"),
                None => value.to_string(),
            },
            _ if all => value.replace(&plain, with),
            _ => value.replacen(&plain, with, 1),
        };
    }
    let chars: Vec<char> = value.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    // shortcut: quadratic in the value length for patterns with `*`.
    if pattern.is_empty() || chars.len() > 16_384 {
        return value.to_string();
    }
    let mut out = String::new();
    let mut at = 0;
    let mut done = false;
    while at < chars.len() {
        let end = (!done && (anchor != '#' || at == 0))
            .then(|| {
                (at + 1..=chars.len()).rev().find(|&end| {
                    (anchor != '%' || end == chars.len()) && match_chars(&pattern, &chars[at..end])
                })
            })
            .flatten();
        match end {
            Some(end) => {
                out.push_str(with);
                at = end;
                done = !all;
            }
            None => {
                out.push(chars[at]);
                at += 1;
            }
        }
    }
    out
}

/// A word that expands to itself.
fn is_plain(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-./:,+%=@]".contains(&b))
}

/// The home directory of a user of `/etc/passwd`.
fn home_of(user: &str) -> Option<String> {
    super::read_script("/etc/passwd")
        .ok()?
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>())
        .find(|fields| fields.len() > 5 && fields[0] == user)
        .map(|fields| fields[5].to_string())
}

impl Shell {
    fn ifs(&self) -> Cow<'static, str> {
        match self.get("IFS") {
            Some(ifs) => Cow::Owned(ifs),
            None => Cow::Borrowed(" \t\n"),
        }
    }

    /// Expands the words of a command into its arguments.
    pub fn fields(&mut self, words: &[String]) -> Result<Vec<String>> {
        let mut out = Out::new(Mode::Fields);
        out.globs = !self.options.noglob;
        for word in words {
            if is_plain(word) {
                out.fields.push(word.clone());
                continue;
            }
            let mut alternatives = Vec::new();
            braces(word, &mut alternatives);
            for alternative in alternatives {
                self.walk_word(&alternative, &mut out)?;
                out.end_field();
            }
        }
        if out.unmatched && shopt(FAILGLOB) {
            return Err(format!("no match: {}", words.join(" ")));
        }
        Ok(out.fields)
    }

    pub fn single(&mut self, word: &str) -> Result<String> {
        if is_plain(word) {
            return Ok(word.to_string());
        }
        let mut out = Out::new(Mode::Single);
        self.walk_word(word, &mut out)?;
        Ok(out.text)
    }

    pub fn pattern(&mut self, word: &str) -> Result<String> {
        let mut out = Out::new(Mode::Pattern);
        self.walk_word(word, &mut out)?;
        Ok(out.pattern)
    }

    pub fn regex(&mut self, word: &str) -> Result<String> {
        let mut out = Out::new(Mode::Regex);
        self.walk_word(word, &mut out)?;
        Ok(out.pattern)
    }

    /// A here-document body: expansions, but quotes are ordinary characters.
    pub fn heredoc(&mut self, body: &str) -> Result<String> {
        let chars: Vec<char> = body.chars().collect();
        let mut out = Out::new(Mode::Single);
        self.walk(&chars, true, true, &mut out)?;
        Ok(out.text)
    }

    fn walk_word(&mut self, word: &str, out: &mut Out) -> Result<()> {
        let chars: Vec<char> = word.chars().collect();
        let mut start = 0;
        if chars.first() == Some(&'~') {
            let end = chars.iter().position(|c| *c == '/').unwrap_or(chars.len());
            let home = match string(&chars[1..end]).as_str() {
                "" => Some(self.get("HOME").unwrap_or_default()),
                "+" => Some(super::cwd()),
                "-" => self.get("OLDPWD"),
                user if user
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)) =>
                {
                    home_of(user)
                }
                _ => None,
            };
            if let Some(home) = home {
                for ch in home.chars() {
                    out.literal(ch);
                }
                start = end;
            }
        }
        self.walk(&chars[start..], false, false, out)
    }

    fn walk(&mut self, chars: &[char], quoted: bool, heredoc: bool, out: &mut Out) -> Result<()> {
        let mut at = 0;
        while at < chars.len() {
            let ch = chars[at];
            at += 1;
            match ch {
                '\\' => match chars.get(at) {
                    Some('\n') => at += 1,
                    Some(&next)
                        if !quoted
                            || matches!(next, '$' | '`' | '\\')
                            || (next == '"' && !heredoc) =>
                    {
                        out.literal(next);
                        at += 1;
                    }
                    _ => out.literal('\\'),
                },
                '\'' if !quoted => {
                    out.started = true;
                    while at < chars.len() && chars[at] != '\'' {
                        out.literal(chars[at]);
                        at += 1;
                    }
                    at += 1;
                }
                '"' if !heredoc => {
                    let mut end = at;
                    while end < chars.len() && chars[end] != '"' {
                        match chars[end] {
                            '\\' => end += 2,
                            '$' if matches!(chars.get(end + 1), Some('(' | '{')) => {
                                let (open, close) = if chars[end + 1] == '(' {
                                    ('(', ')')
                                } else {
                                    ('{', '}')
                                };
                                end =
                                    closing(chars, end + 2, open, close).unwrap_or(chars.len()) + 1;
                            }
                            _ => end += 1,
                        }
                    }
                    let inner = &chars[at..end.min(chars.len())];
                    // "$@" with no parameters is no word at all.
                    let text = string(inner);
                    let vanishes = (text == "$@" || text.ends_with("[@]}")) && !out.started;
                    let before = out.fields.len();
                    self.walk(inner, true, false, out)?;
                    out.started |= !(vanishes && out.text.is_empty() && out.fields.len() == before);
                    at = end + 1;
                }
                '$' if !quoted && chars.get(at) == Some(&'\'') => {
                    out.started = true;
                    let start = at + 1;
                    at = start;
                    while at < chars.len() && chars[at] != '\'' {
                        at += 1 + usize::from(chars[at] == '\\');
                    }
                    let end = at.min(chars.len());
                    let mut bytes = Vec::new();
                    super::builtins::unescape(&string(&chars[start..end]), &mut bytes, true);
                    for ch in String::from_utf8_lossy(&bytes).chars() {
                        out.literal(ch);
                    }
                    at = end + 1;
                }
                '<' | '>' if !quoted && chars.get(at) == Some(&'(') => {
                    let end = closing(chars, at + 1, '(', ')').ok_or("unterminated <(")?;
                    let source = string(&chars[at + 1..end]);
                    for c in self.process_substitution(&source, ch == '<')?.chars() {
                        out.literal(c);
                    }
                    at = end + 1;
                }
                '$' => at = self.dollar(chars, at, quoted, out)?,
                '`' => {
                    let mut source = String::new();
                    while at < chars.len() && chars[at] != '`' {
                        if chars[at] == '\\' && matches!(chars.get(at + 1), Some('$' | '`' | '\\'))
                        {
                            at += 1;
                        }
                        source.push(chars[at]);
                        at += 1;
                    }
                    at += 1;
                    let value = self.substitute(&source)?;
                    let ifs = self.ifs();
                    out.value(&value, quoted, &ifs);
                }
                _ if quoted => out.literal(ch),
                _ => out.plain(ch),
            }
        }
        Ok(())
    }

    /// Expands the `$` sequence at `at` and returns where to continue.
    fn dollar(&mut self, chars: &[char], at: usize, quoted: bool, out: &mut Out) -> Result<usize> {
        let ifs = self.ifs();
        // In a regular expression a lone `$` is the end of the text.
        let lone = |out: &mut Out| {
            if out.mode == Mode::Regex && !quoted {
                out.plain('$');
            } else {
                out.literal('$');
            }
        };
        let Some(&next) = chars.get(at) else {
            lone(out);
            return Ok(at);
        };
        if next == '(' {
            let end = closing(chars, at + 1, '(', ')').ok_or("unterminated $(")?;
            let inner = &chars[at + 1..end];
            let value = if inner.first() == Some(&'(') && inner.last() == Some(&')') {
                self.arithmetic(&string(&inner[1..inner.len() - 1]))?
                    .to_string()
            } else {
                self.substitute(&string(inner))?
            };
            out.value(&value, quoted, &ifs);
            return Ok(end + 1);
        }
        if next == '{' {
            let end = closing(chars, at + 1, '{', '}').ok_or("unterminated ${")?;
            self.parameter(&chars[at + 1..end], quoted, out)?;
            return Ok(end + 1);
        }
        let mut end = at;
        while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
            end += 1;
        }
        if next.is_ascii_digit() || "?$#!@*-".contains(next) {
            end = at + 1;
        }
        if end == at {
            lone(out);
            return Ok(at);
        }
        let name = string(&chars[at..end]);
        if name == "@" || name == "*" {
            let values = self.positional.clone();
            out.values(&values, quoted, name == "@", &ifs);
        } else {
            let value = match self.get(&name) {
                Some(value) => value,
                None if self.options.nounset => return Err(format!("{name}: unbound variable")),
                None => String::new(),
            };
            out.value(&value, quoted, &ifs);
        }
        Ok(end)
    }

    /// The inside of `${...}`.
    fn parameter(&mut self, body: &[char], quoted: bool, out: &mut Out) -> Result<()> {
        let bad = || format!("${{{}}}: bad substitution", string(body));
        let length = body.len() > 1 && body[0] == '#';
        let bang = body.len() > 1 && body[0] == '!';
        let mut keys = bang;
        let start = usize::from(length || bang);
        let mut at = start;
        while at < body.len() && (body[at].is_ascii_alphanumeric() || body[at] == '_') {
            at += 1;
        }
        if at == start && at < body.len() && "?$#!@*-".contains(body[at]) {
            at += 1;
        }
        let mut name = string(&body[start..at]);
        if name.is_empty() {
            return Err(bad());
        }
        // `${!prefix*}`: the names of variables.
        if bang && at + 1 == body.len() && matches!(body[at], '*' | '@') {
            let names = self.names_from(&name);
            let ifs = self.ifs();
            out.values(&names, quoted, body[at] == '@', &ifs);
            return Ok(());
        }
        let mut subscript = None;
        if body.get(at) == Some(&'[') {
            let end = closing(body, at + 1, '[', ']').ok_or_else(bad)?;
            subscript = Some(string(&body[at + 1..end]));
            at = end + 1;
        }
        if bang && !matches!(subscript.as_deref(), Some("@" | "*")) {
            keys = false;
            if subscript.is_none() && self.variables.get(&name).is_some_and(|v| v.reference) {
                // The name that a `declare -n` variable refers to.
                let target = self.target(&name).to_string();
                let ifs = self.ifs();
                out.value(&target, quoted, &ifs);
                return Ok(());
            }
            let target = match &subscript {
                Some(subscript) => {
                    let key = self.key(&name, subscript)?;
                    self.element(&name, &key)
                }
                None => self.get(&name),
            }
            .unwrap_or_default();
            let Some((other, inner)) = super::extra::split_reference(&target) else {
                return Err(format!("{name}: invalid indirect expansion"));
            };
            (name, subscript) = (other.to_string(), inner.map(str::to_string));
        }
        let all = name == "@" || name == "*" || matches!(subscript.as_deref(), Some("@" | "*"));
        let separate = name == "@" || subscript.as_deref() == Some("@");
        let ifs = self.ifs();
        let found: Option<Vec<String>> = if name == "@" || name == "*" {
            (!self.positional.is_empty()).then(|| self.positional.clone())
        } else if all {
            self.elements(&name).map(|e| {
                e.into_iter()
                    .map(|(k, v)| if keys { k } else { v })
                    .collect()
            })
        } else if let Some(subscript) = &subscript {
            let key = self.key(&name, subscript)?;
            self.element(&name, &key).map(|v| alloc::vec![v])
        } else {
            self.get(&name).map(|v| alloc::vec![v])
        };
        let mut values = found.clone().unwrap_or_default();
        let op = body.get(at).copied();
        if found.is_none()
            && self.options.nounset
            && !all
            && !matches!(op, Some('-' | '=' | '+' | '?' | ':'))
        {
            return Err(format!("{name}: unbound variable"));
        }
        if length {
            let count = if all {
                values.len()
            } else {
                values.first().map_or(0, |v| v.chars().count())
            };
            out.value(&count.to_string(), quoted, &ifs);
            return Ok(());
        }
        let Some(op) = op else {
            out.values(&values, quoted, separate, &ifs);
            return Ok(());
        };
        let colon = op == ':' && matches!(body.get(at + 1), Some('-' | '=' | '+' | '?'));
        let op = if colon { body[at + 1] } else { op };
        let rest = &body[at + 1 + usize::from(colon)..];
        match op {
            '-' | '=' | '+' | '?' => {
                let unset = found.is_none() || (colon && values.iter().all(String::is_empty));
                if (op == '+') != unset {
                    match op {
                        '-' | '+' => self.walk(rest, quoted, false, out)?,
                        '=' => {
                            let value = self.single(&string(rest))?;
                            if !is_name(&name) {
                                return Err(bad());
                            }
                            match &subscript {
                                Some(subscript) => {
                                    let key = self.key(&name, subscript)?;
                                    self.set_element(&name, key, &value, false)?;
                                }
                                None => self.set(&name, &value)?,
                            }
                            out.value(&value, quoted, &ifs);
                        }
                        _ => {
                            let message = self.single(&string(rest))?;
                            let message = if message.is_empty() {
                                "parameter not set".to_string()
                            } else {
                                message
                            };
                            return Err(format!("{name}: {message}"));
                        }
                    }
                } else if op != '+' {
                    out.values(&values, quoted, separate, &ifs);
                }
                return Ok(());
            }
            '#' | '%' => {
                let longest = rest.first() == Some(&op);
                let pattern = self.pattern(&string(&rest[usize::from(longest)..]))?;
                for value in &mut values {
                    *value = trim(value, &pattern, op == '%', longest);
                }
            }
            '/' => {
                let every = rest.first() == Some(&'/');
                let anchor = match rest.first() {
                    Some(&c @ ('#' | '%')) => c,
                    _ => ' ',
                };
                let rest = &rest[usize::from(every || anchor != ' ')..];
                let slash = closing(rest, 0, '\0', '/').unwrap_or(rest.len());
                let pattern = self.pattern(&string(&rest[..slash]))?;
                let with = self.single(&string(rest.get(slash + 1..).unwrap_or(&[])))?;
                for value in &mut values {
                    *value = replace(value, &pattern, &with, every, anchor);
                }
            }
            '^' | ',' => {
                let every = rest.first() == Some(&op);
                let pattern = self.pattern(&string(&rest[usize::from(every)..]))?;
                let chosen =
                    |c: char| pattern.is_empty() || matches(&pattern, c.encode_utf8(&mut [0; 4]));
                for value in &mut values {
                    *value = value
                        .chars()
                        .enumerate()
                        .map(|(i, c)| match ((every || i == 0) && chosen(c), op) {
                            (false, _) => c,
                            (true, '^') => c.to_uppercase().next().unwrap_or(c),
                            (true, _) => c.to_lowercase().next().unwrap_or(c),
                        })
                        .collect();
                }
            }
            ':' => {
                let split = closing(rest, 0, '(', ':');
                let offset = self.arithmetic(&string(&rest[..split.unwrap_or(rest.len())]))?;
                let count = match split {
                    Some(c) => Some(self.arithmetic(&string(&rest[c + 1..]))?),
                    None => None,
                };
                // Slice the elements of a list, or the characters of a string.
                let mut items: Vec<String> = if all {
                    let mut items = values;
                    if name == "@" || name == "*" {
                        items.insert(0, self.name.clone());
                    }
                    items
                } else {
                    values
                        .first()
                        .map_or(Vec::new(), |v| v.chars().map(String::from).collect())
                };
                let size = items.len() as i64;
                let from = if offset < 0 {
                    size.saturating_add(offset)
                } else {
                    offset.min(size)
                };
                let to = match count {
                    Some(n) if n < 0 => size.saturating_add(n),
                    Some(n) => from.saturating_add(n).min(size),
                    None => size,
                };
                items = if from < 0 || to < from {
                    Vec::new()
                } else {
                    items.drain(from as usize..to as usize).collect()
                };
                values = if all {
                    items
                } else {
                    alloc::vec![items.concat()]
                };
            }
            '@' if rest.len() == 1 => {
                let first = |value: &str, upper: bool| {
                    let mut chars = value.chars();
                    match chars.next() {
                        Some(c) if upper => c.to_uppercase().chain(chars).collect(),
                        Some(c) => c.to_lowercase().chain(chars).collect(),
                        None => String::new(),
                    }
                };
                match rest[0] {
                    'A' if !all => {
                        values = self.declaration(&name).into_iter().collect();
                    }
                    'a' => {
                        let text = self.declaration(&name).unwrap_or_default();
                        let flags = text.split(' ').nth(1).unwrap_or("").replace('-', "");
                        values = alloc::vec![flags];
                    }
                    kind => {
                        for value in &mut values {
                            *value = match kind {
                                'Q' => super::builtins::quoted(value),
                                'U' => value.to_uppercase(),
                                'L' => value.to_lowercase(),
                                'u' => first(value, true),
                                'E' => {
                                    let mut bytes = Vec::new();
                                    super::builtins::unescape(value, &mut bytes, true);
                                    String::from_utf8_lossy(&bytes).into_owned()
                                }
                                'P' => value.clone(),
                                _ => return Err(bad()),
                            };
                        }
                    }
                }
            }
            _ => return Err(bad()),
        }
        out.values(&values, quoted, separate, &ifs);
        Ok(())
    }

    // ----- arithmetic -----

    pub fn arithmetic(&mut self, text: &str) -> Result<i64> {
        // `$` expansions first, then evaluation, which runs no commands.
        let text = if text.contains(['$', '`', '"']) {
            // As inside quotes: `<(` and `~` are operators here.
            let chars: Vec<char> = text.chars().collect();
            let mut out = Out::new(Mode::Single);
            self.walk(&chars, true, false, &mut out)?;
            out.text
        } else {
            text.to_string()
        };
        let mut parser = Arithmetic {
            chars: text.chars().collect(),
            at: 0,
            depth: 0,
            live: true,
            seen: (usize::MAX, ""),
        };
        if parser.peek().is_none() {
            return Ok(0);
        }
        let value = parser.comma(self)?;
        if parser.peek().is_some() {
            return Err(format!("{text}: arithmetic syntax error"));
        }
        Ok(value)
    }
}

pub fn number(text: &str) -> Option<i64> {
    let text = text.trim();
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let value = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()?
    } else if let Some((base, digits)) = text.split_once('#') {
        let base = base.parse::<u32>().ok().filter(|b| (2..=36).contains(b))?;
        i64::from_str_radix(digits, base).ok()?
    } else if text.len() > 1 && text.starts_with('0') {
        i64::from_str_radix(&text[1..], 8).ok()?
    } else {
        text.parse().ok()?
    };
    Some(if negative {
        value.wrapping_neg()
    } else {
        value
    })
}

/// Binary operators from the loosest to the tightest level.
const LEVELS: [&[&str]; 10] = [
    &["||"],
    &["&&"],
    &["|"],
    &["^"],
    &["&"],
    &["==", "!="],
    &["<=", ">=", "<", ">"],
    &["<<", ">>"],
    &["+", "-"],
    &["*", "/", "%"],
];
/// Longest first, so that a prefix never wins.
const SYMBOLS: [&str; 39] = [
    "<<=", ">>=", "**", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "+=", "-=",
    "*=", "/=", "%=", "&=", "^=", "|=", "+", "-", "*", "/", "%", "<", ">", "&", "^", "|", "=", "!",
    "~", "?", ":", "(", ")", ",",
];

struct Arithmetic {
    chars: Vec<char>,
    at: usize,
    depth: usize,
    /// False in the branch `&&`, `||` or `?:` does not take.
    live: bool,
    /// The last symbol looked up and where.
    seen: (usize, &'static str),
}

impl Arithmetic {
    fn peek(&mut self) -> Option<char> {
        while self.chars.get(self.at).is_some_and(|c| c.is_whitespace()) {
            self.at += 1;
        }
        self.chars.get(self.at).copied()
    }

    fn symbol(&mut self) -> &'static str {
        // Every level of precedence asks for the same symbol.
        let next = self.peek();
        if self.seen.0 == self.at {
            return self.seen.1;
        }
        let symbol = match next {
            Some(c) if !c.is_ascii_alphanumeric() && c != '_' => self.find_symbol(),
            _ => "",
        };
        self.seen = (self.at, symbol);
        symbol
    }

    fn find_symbol(&self) -> &'static str {
        SYMBOLS
            .into_iter()
            .find(|s| {
                s.chars()
                    .enumerate()
                    .all(|(i, c)| self.chars.get(self.at + i) == Some(&c))
            })
            .unwrap_or("")
    }

    fn eat(&mut self, symbol: &str) -> bool {
        let found = self.symbol() == symbol;
        if found {
            self.at += symbol.len();
        }
        found
    }

    fn expect(&mut self, symbol: &str) -> Result<()> {
        if self.eat(symbol) {
            Ok(())
        } else {
            Err(format!("arithmetic: expected '{symbol}'"))
        }
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("arithmetic nested too deeply".to_string());
        }
        Ok(())
    }

    fn comma(&mut self, shell: &mut Shell) -> Result<i64> {
        let mut value = self.assign(shell)?;
        while self.eat(",") {
            value = self.assign(shell)?;
        }
        Ok(value)
    }

    fn name(&mut self) -> Option<String> {
        self.peek()?;
        let start = self.at;
        while self
            .chars
            .get(self.at)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            self.at += 1;
        }
        let name = string(&self.chars[start..self.at]);
        if is_name(&name) {
            Some(name)
        } else {
            self.at = start;
            None
        }
    }

    /// A variable with an optional `[index]`.
    fn variable(&mut self, shell: &mut Shell) -> Result<Option<(String, Option<Key>)>> {
        let Some(name) = self.name() else {
            return Ok(None);
        };
        let mut index = None;
        if self.chars.get(self.at) == Some(&'[') {
            self.at += 1;
            let value = shell.variables.get(shell.target(&name)).map(|v| &v.value);
            if matches!(value, Some(Value::Map(_))) {
                let start = self.at;
                while self.chars.get(self.at).is_some_and(|c| *c != ']') {
                    self.at += 1;
                }
                let key = string(&self.chars[start..self.at]);
                index = Some(Key::Name(key.trim_matches('\'').to_string()));
            } else {
                index = Some(Key::Index(self.comma(shell)?));
            }
            if self.peek() != Some(']') {
                return Err("expected ']'".to_string());
            }
            self.at += 1;
        }
        Ok(Some((name, index)))
    }

    /// Variable values are numbers, never expressions to evaluate.
    fn load(&self, shell: &Shell, name: &str, index: &Option<Key>) -> Result<i64> {
        let value = match index {
            Some(index) => shell.element(name, index),
            None => shell.get(name),
        };
        if value.is_none() && shell.options.nounset && self.live {
            return Err(format!("{name}: unbound variable"));
        }
        let value = value.unwrap_or_default();
        if value.trim().is_empty() {
            Ok(0)
        } else {
            number(&value).ok_or_else(|| format!("{name}: not a number"))
        }
    }

    fn store(&self, shell: &mut Shell, name: &str, index: Option<Key>, value: i64) -> Result<()> {
        if !self.live {
            return Ok(());
        }
        match index {
            Some(index) => shell.set_element(name, index, &value.to_string(), false),
            None => shell.set(name, &value.to_string()),
        }
    }

    /// The assignment operator that follows a variable here, if any. Looking
    /// ahead must not run the side effects of a subscript.
    fn assignment_ahead(&mut self, shell: &mut Shell) -> bool {
        let (start, live) = (self.at, self.live);
        self.live = false;
        let target = self.variable(shell);
        let symbol = self.symbol();
        self.live = live;
        self.at = start;
        matches!(target, Ok(Some(_)))
            && symbol.ends_with('=')
            && !["==", "!=", "<=", ">="].contains(&symbol)
    }

    fn assign(&mut self, shell: &mut Shell) -> Result<i64> {
        self.enter()?;
        let value = if self.assignment_ahead(shell) {
            let (name, index) = self.variable(shell)?.ok_or("expected a variable")?;
            let symbol = self.symbol();
            self.eat(symbol);
            let right = self.assign(shell)?;
            let value = if symbol == "=" {
                right
            } else {
                let left = self.load(shell, &name, &index)?;
                self.apply(&symbol[..symbol.len() - 1], left, right)?
            };
            self.store(shell, &name, index, value)?;
            value
        } else {
            self.ternary(shell)?
        };
        self.depth -= 1;
        Ok(value)
    }

    fn ternary(&mut self, shell: &mut Shell) -> Result<i64> {
        let condition = self.binary(shell, 0)?;
        if !self.eat("?") {
            return Ok(condition);
        }
        let live = self.live;
        self.live = live && condition != 0;
        let yes = self.assign(shell)?;
        self.expect(":")?;
        self.live = live && condition == 0;
        let no = self.assign(shell)?;
        self.live = live;
        Ok(if condition != 0 { yes } else { no })
    }

    fn apply(&self, op: &str, a: i64, b: i64) -> Result<i64> {
        if matches!(op, "/" | "%") && b == 0 {
            return if self.live {
                Err("division by zero".to_string())
            } else {
                Ok(0)
            };
        }
        Ok(match op {
            "||" => i64::from(a != 0 || b != 0),
            "&&" => i64::from(a != 0 && b != 0),
            "|" => a | b,
            "^" => a ^ b,
            "&" => a & b,
            "==" => i64::from(a == b),
            "!=" => i64::from(a != b),
            "<=" => i64::from(a <= b),
            ">=" => i64::from(a >= b),
            "<" => i64::from(a < b),
            ">" => i64::from(a > b),
            "<<" => a.wrapping_shl(b as u32),
            ">>" => a.wrapping_shr(b as u32),
            "+" => a.wrapping_add(b),
            "-" => a.wrapping_sub(b),
            "*" => a.wrapping_mul(b),
            "/" => a.wrapping_div(b),
            "%" => a.wrapping_rem(b),
            _ => return Err("bad arithmetic operator".to_string()),
        })
    }

    fn binary(&mut self, shell: &mut Shell, level: usize) -> Result<i64> {
        if level == LEVELS.len() {
            return self.power(shell);
        }
        let mut value = self.binary(shell, level + 1)?;
        loop {
            let symbol = self.symbol();
            if !LEVELS[level].contains(&symbol) {
                return Ok(value);
            }
            self.eat(symbol);
            let live = self.live;
            self.live = live && !(symbol == "&&" && value == 0) && !(symbol == "||" && value != 0);
            let right = self.binary(shell, level + 1)?;
            self.live = live;
            value = self.apply(symbol, value, right)?;
        }
    }

    fn power(&mut self, shell: &mut Shell) -> Result<i64> {
        let base = self.unary(shell)?;
        if !self.eat("**") {
            return Ok(base);
        }
        self.enter()?;
        let exponent = self.power(shell)?;
        self.depth -= 1;
        u32::try_from(exponent)
            .map(|e| base.wrapping_pow(e))
            .map_err(|_| "negative exponent".to_string())
    }

    fn unary(&mut self, shell: &mut Shell) -> Result<i64> {
        self.enter()?;
        let symbol = self.symbol();
        let value = match symbol {
            "!" | "~" | "-" | "+" => {
                self.eat(symbol);
                let v = self.unary(shell)?;
                match symbol {
                    "!" => i64::from(v == 0),
                    "~" => !v,
                    "-" => v.wrapping_neg(),
                    _ => v,
                }
            }
            "++" | "--" => {
                self.eat(symbol);
                let (name, index) = self.variable(shell)?.ok_or("expected a variable")?;
                let step = if symbol == "++" { 1 } else { -1 };
                let value = self.load(shell, &name, &index)?.wrapping_add(step);
                self.store(shell, &name, index, value)?;
                value
            }
            "(" => {
                self.eat("(");
                let value = self.comma(shell)?;
                self.expect(")")?;
                value
            }
            _ => self.primary(shell)?,
        };
        self.depth -= 1;
        Ok(value)
    }

    fn primary(&mut self, shell: &mut Shell) -> Result<i64> {
        if let Some((name, index)) = self.variable(shell)? {
            let value = self.load(shell, &name, &index)?;
            let symbol = self.symbol();
            if symbol == "++" || symbol == "--" {
                self.eat(symbol);
                let step = if symbol == "++" { 1 } else { -1 };
                self.store(shell, &name, index, value.wrapping_add(step))?;
            }
            return Ok(value);
        }
        self.peek();
        let start = self.at;
        while self
            .chars
            .get(self.at)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '#')
        {
            self.at += 1;
        }
        number(&string(&self.chars[start..self.at]))
            .ok_or_else(|| "arithmetic syntax error".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn braces_and_patterns() {
        let mut out = Vec::new();
        braces("a{b,c{1..3}}d", &mut out);
        assert_eq!(out, ["abd", "ac1d", "ac2d", "ac3d"]);
        out.clear();
        braces("'{x,y}'${v}{}", &mut out);
        assert_eq!(out, ["'{x,y}'${v}{}"]);
        assert!(matches("a*b?[!0-9]", "axxbyz"));
        assert!(!matches("a\\*", "ab"));
        assert!(!matches(&"a*".repeat(30), &"b".repeat(200)));
        assert_eq!(trim("a.tar.gz", ".*", true, false), "a.tar");
        assert_eq!(trim("a.tar.gz", ".*", true, true), "a");
        assert_eq!(trim("/a/b/c", "*/", false, true), "c");
        assert!(!has_magic("[") && has_magic("[ab]"));
    }
}
