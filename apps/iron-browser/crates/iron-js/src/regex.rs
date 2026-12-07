//! A small regular-expression engine: parser and backtracking matcher.
//!
//! Supports literals, `.`, character classes, anchors, groups, alternation,
//! greedy/lazy quantifiers (`*`, `+`, `?`, `{n}`, `{n,}`, `{n,m}`),
//! backreferences and the usual escapes. Flags: `i`, `m`, `s`, `g`, `y`.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone, Debug)]
pub struct Regex {
    source: String,
    flags: String,
    case_insensitive: bool,
    multiline: bool,
    dot_all: bool,
    global: bool,
    sticky: bool,
    root: Node,
    pub groups: usize,
}

#[derive(Clone, Debug)]
pub enum Node {
    Empty,
    Char(char),
    Any,
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
    Start,
    End,
    WordBoundary(bool),
    Group(Option<usize>, alloc::boxed::Box<Node>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: alloc::boxed::Box<Node>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
    Backref(usize),
}

#[derive(Clone, Debug)]
pub enum ClassItem {
    Char(char),
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

/// A match: character offsets plus the capture positions.
#[derive(Clone, Debug)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    pub groups: Vec<Option<(usize, usize)>>,
}

impl Match {
    pub fn group(&self, index: usize) -> Option<(usize, usize)> {
        if index == 0 {
            Some((self.start, self.end))
        } else {
            self.groups.get(index).cloned().flatten()
        }
    }
}

const MATCH_BUDGET: u32 = 400_000;

impl Regex {
    pub fn new(source: &str, flags: &str) -> Result<Regex, String> {
        for flag in flags.chars() {
            if !matches!(flag, 'g' | 'i' | 'm' | 's' | 'y' | 'u') {
                return Err(alloc::format!("invalid regular expression flag: {flag}"));
            }
        }
        let chars: Vec<char> = source.chars().collect();
        let mut parser = Parser {
            chars,
            at: 0,
            groups: 0,
        };
        let root = parser.parse_alt()?;
        if parser.at < parser.chars.len() {
            return Err(String::from("unexpected character in regular expression"));
        }
        Ok(Regex {
            source: String::from(source),
            flags: String::from(flags),
            case_insensitive: flags.contains('i'),
            multiline: flags.contains('m'),
            dot_all: flags.contains('s'),
            global: flags.contains('g'),
            sticky: flags.contains('y'),
            root,
            groups: parser.groups,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn flags(&self) -> &str {
        &self.flags
    }

    pub fn is_global(&self) -> bool {
        self.global
    }

    pub fn is_sticky(&self) -> bool {
        self.sticky
    }

    pub fn is_case_insensitive(&self) -> bool {
        self.case_insensitive
    }

    /// First match at or after `from` (character offset).
    pub fn find(&self, text: &str, from: usize) -> Option<Match> {
        let chars: Vec<char> = text.chars().collect();
        let mut budget = MATCH_BUDGET;
        self.scan(&chars, from, &mut budget)
    }

    fn scan(&self, chars: &[char], from: usize, budget: &mut u32) -> Option<Match> {
        if self.sticky {
            return self.match_at(chars, from, budget);
        }
        let mut start = from.min(chars.len());
        loop {
            if let Some(found) = self.match_at(chars, start, budget) {
                return Some(found);
            }
            if start >= chars.len() || *budget == 0 {
                return None;
            }
            start += 1;
        }
    }

    pub fn test(&self, text: &str) -> bool {
        self.find(text, 0).is_some()
    }

    pub fn find_all(&self, text: &str) -> Vec<Match> {
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        let mut at = 0usize;
        let mut budget = MATCH_BUDGET;
        while at <= chars.len() {
            let Some(found) = self.scan(&chars, at, &mut budget) else {
                break;
            };
            let end = found.end;
            out.push(found);
            if end == at {
                at += 1;
            } else {
                at = end;
            }
            if budget == 0 {
                break;
            }
        }
        out
    }

    fn match_at(&self, chars: &[char], start: usize, budget: &mut u32) -> Option<Match> {
        let mut caps = vec![None; self.groups + 1];
        let mut ends = Vec::new();
        self.ends(&self.root, chars, start, &caps, budget, &mut ends);
        // Greedy overall: the longest match wins.
        let (end, groups) = ends.into_iter().max_by_key(|(end, _)| *end)?;
        caps = groups;
        caps[0] = Some((start, end));
        Some(Match {
            start,
            end,
            groups: caps[1..].to_vec(),
        })
    }

    fn ends(
        &self,
        node: &Node,
        chars: &[char],
        pos: usize,
        caps: &[Option<(usize, usize)>],
        budget: &mut u32,
        out: &mut Vec<(usize, Vec<Option<(usize, usize)>>)>,
    ) {
        if *budget == 0 || out.len() > 4096 {
            return;
        }
        *budget -= 1;
        match node {
            Node::Empty => out.push((pos, caps.to_vec())),
            Node::Char(expected) => {
                if let Some(actual) = chars.get(pos) {
                    if self.char_equals(*actual, *expected) {
                        out.push((pos + 1, caps.to_vec()));
                    }
                }
            }
            Node::Any => {
                if let Some(actual) = chars.get(pos) {
                    if self.dot_all || *actual != '\n' {
                        out.push((pos + 1, caps.to_vec()));
                    }
                }
            }
            Node::Class { negated, items } => {
                if let Some(actual) = chars.get(pos) {
                    let mut inside = false;
                    for item in items {
                        if self.class_matches(item, *actual) {
                            inside = true;
                            break;
                        }
                    }
                    if inside != *negated {
                        out.push((pos + 1, caps.to_vec()));
                    }
                }
            }
            Node::Start => {
                let at_start = pos == 0 || (self.multiline && chars.get(pos - 1) == Some(&'\n'));
                if at_start {
                    out.push((pos, caps.to_vec()));
                }
            }
            Node::End => {
                let at_end =
                    pos == chars.len() || (self.multiline && chars.get(pos) == Some(&'\n'));
                if at_end {
                    out.push((pos, caps.to_vec()));
                }
            }
            Node::WordBoundary(want) => {
                let before = pos > 0 && is_word(chars[pos - 1]);
                let after = chars.get(pos).map(|c| is_word(*c)).unwrap_or(false);
                if (before != after) == *want {
                    out.push((pos, caps.to_vec()));
                }
            }
            Node::Group(index, inner) => {
                let mut inner_ends = Vec::new();
                self.ends(inner, chars, pos, caps, budget, &mut inner_ends);
                for (end, mut groups) in inner_ends {
                    if let Some(index) = index {
                        if let Some(slot) = groups.get_mut(*index) {
                            *slot = Some((pos, end));
                        }
                    }
                    out.push((end, groups));
                }
            }
            Node::Backref(index) => {
                if let Some(Some((start, end))) = caps.get(*index) {
                    let length = end.saturating_sub(*start);
                    if *end <= chars.len() && pos + length <= chars.len() {
                        let expected = &chars[*start..*end];
                        let actual = &chars[pos..pos + length];
                        if expected
                            .iter()
                            .zip(actual.iter())
                            .all(|(a, b)| self.char_equals(*a, *b))
                        {
                            out.push((pos + length, caps.to_vec()));
                        }
                    }
                }
            }
            Node::Concat(items) => {
                let mut current: Vec<(usize, Vec<Option<(usize, usize)>>)> =
                    vec![(pos, caps.to_vec())];
                for item in items {
                    let mut next = Vec::new();
                    for (at, groups) in &current {
                        self.ends(item, chars, *at, groups, budget, &mut next);
                    }
                    if next.is_empty() {
                        return;
                    }
                    current = next;
                }
                out.extend(current);
            }
            Node::Alt(branches) => {
                for branch in branches {
                    self.ends(branch, chars, pos, caps, budget, out);
                }
            }
            Node::Repeat {
                node,
                min,
                max,
                greedy,
            } => {
                let mut frontier: Vec<(usize, usize, Vec<Option<(usize, usize)>>)> =
                    vec![(pos, 0, caps.to_vec())];
                let mut results = Vec::new();
                let mut guard = 0u32;
                while let Some((at, count, groups)) = frontier.pop() {
                    guard += 1;
                    if guard > 2000 || *budget == 0 {
                        break;
                    }
                    if count >= *min {
                        results.push((at, groups.clone()));
                    }
                    if max.map(|max| count < max).unwrap_or(true) {
                        let mut step_ends = Vec::new();
                        self.ends(node, chars, at, &groups, budget, &mut step_ends);
                        for (next_at, next_groups) in step_ends {
                            // An empty repetition would loop forever.
                            if next_at > at {
                                frontier.push((next_at, count + 1, next_groups));
                            }
                        }
                    }
                }
                if *greedy {
                    results.sort_by(|a, b| b.0.cmp(&a.0));
                } else {
                    results.sort_by(|a, b| a.0.cmp(&b.0));
                }
                out.extend(results);
            }
        }
    }

    fn char_equals(&self, actual: char, expected: char) -> bool {
        if actual == expected {
            return true;
        }
        if self.case_insensitive {
            return actual.to_ascii_lowercase() == expected.to_ascii_lowercase();
        }
        false
    }

    fn class_matches(&self, item: &ClassItem, actual: char) -> bool {
        match item {
            ClassItem::Char(expected) => self.char_equals(actual, *expected),
            ClassItem::Range(start, end) => {
                let actual = if self.case_insensitive {
                    actual.to_ascii_lowercase()
                } else {
                    actual
                };
                let start = if self.case_insensitive {
                    start.to_ascii_lowercase()
                } else {
                    *start
                };
                let end = if self.case_insensitive {
                    end.to_ascii_lowercase()
                } else {
                    *end
                };
                actual >= start && actual <= end
            }
            ClassItem::Digit(positive) => actual.is_ascii_digit() == *positive,
            ClassItem::Word(positive) => is_word(actual) == *positive,
            ClassItem::Space(positive) => actual.is_whitespace() == *positive,
        }
    }
}

fn is_word(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

struct Parser {
    chars: Vec<char>,
    at: usize,
    groups: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let character = self.peek()?;
        self.at += 1;
        Some(character)
    }

    fn eat(&mut self, character: char) -> bool {
        if self.peek() == Some(character) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_concat()?];
        while self.eat('|') {
            branches.push(self.parse_concat()?);
        }
        Ok(if branches.len() == 1 {
            branches.pop().expect("one branch")
        } else {
            Node::Alt(branches)
        })
    }

    fn parse_concat(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(character) = self.peek() {
            if character == '|' || character == ')' {
                break;
            }
            let atom = self.parse_atom()?;
            let atom = self.parse_quantifier(atom)?;
            items.push(atom);
        }
        Ok(match items.len() {
            0 => Node::Empty,
            1 => items.pop().expect("one item"),
            _ => Node::Concat(items),
        })
    }

    fn parse_quantifier(&mut self, atom: Node) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.at += 1;
                (0, None)
            }
            Some('+') => {
                self.at += 1;
                (1, None)
            }
            Some('?') => {
                self.at += 1;
                (0, Some(1))
            }
            Some('{') => {
                let saved = self.at;
                self.at += 1;
                match self.parse_braces() {
                    Some(bounds) => bounds,
                    None => {
                        self.at = saved;
                        return Ok(atom);
                    }
                }
            }
            _ => return Ok(atom),
        };
        let greedy = !self.eat('?');
        Ok(Node::Repeat {
            node: alloc::boxed::Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn parse_braces(&mut self) -> Option<(usize, Option<usize>)> {
        let min = self.parse_number()?;
        if self.eat('}') {
            return Some((min, Some(min)));
        }
        if !self.eat(',') {
            return None;
        }
        if self.eat('}') {
            return Some((min, None));
        }
        let max = self.parse_number()?;
        if !self.eat('}') {
            return None;
        }
        Some((min, Some(max)))
    }

    fn parse_number(&mut self) -> Option<usize> {
        let mut digits = String::new();
        while let Some(character) = self.peek() {
            if character.is_ascii_digit() {
                digits.push(character);
                self.at += 1;
            } else {
                break;
            }
        }
        if digits.is_empty() {
            return None;
        }
        digits.parse::<usize>().ok()
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let character = self.bump().ok_or_else(|| String::from("unexpected end"))?;
        match character {
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Start),
            '$' => Ok(Node::End),
            '(' => {
                let mut index = Some({
                    self.groups += 1;
                    self.groups
                });
                if self.eat('?') {
                    match self.peek() {
                        Some(':') => {
                            self.at += 1;
                            index = None;
                        }
                        Some('=') | Some('!') => {
                            // Lookahead is not supported; treat as a group so
                            // the pattern still matches something sensible.
                            self.at += 1;
                            index = None;
                        }
                        Some('<') => {
                            // Named group: `(?<name>…)` behaves like a group.
                            self.at += 1;
                            while let Some(c) = self.bump() {
                                if c == '>' {
                                    break;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let inner = self.parse_alt()?;
                if !self.eat(')') {
                    return Err(String::from("missing `)` in regular expression"));
                }
                Ok(Node::Group(index, alloc::boxed::Box::new(inner)))
            }
            '[' => self.parse_class(),
            '\\' => self.parse_escape(),
            '*' | '+' | '?' => Err(String::from("nothing to repeat")),
            ')' => Err(String::from("unmatched `)`")),
            other => Ok(Node::Char(other)),
        }
    }

    fn parse_escape(&mut self) -> Result<Node, String> {
        let escaped = self
            .bump()
            .ok_or_else(|| String::from("trailing backslash"))?;
        let item = match escaped {
            'd' => Some(ClassItem::Digit(true)),
            'D' => Some(ClassItem::Digit(false)),
            'w' => Some(ClassItem::Word(true)),
            'W' => Some(ClassItem::Word(false)),
            's' => Some(ClassItem::Space(true)),
            'S' => Some(ClassItem::Space(false)),
            _ => None,
        };
        if let Some(item) = item {
            return Ok(Node::Class {
                negated: false,
                items: vec![item],
            });
        }
        match escaped {
            'b' => Ok(Node::WordBoundary(true)),
            'B' => Ok(Node::WordBoundary(false)),
            'n' => Ok(Node::Char('\n')),
            'r' => Ok(Node::Char('\r')),
            't' => Ok(Node::Char('\t')),
            'f' => Ok(Node::Char('\u{c}')),
            'v' => Ok(Node::Char('\u{b}')),
            '0' => Ok(Node::Char('\0')),
            'u' => {
                let mut hex = String::new();
                for _ in 0..4 {
                    if let Some(character) = self.bump() {
                        hex.push(character);
                    }
                }
                let value =
                    u32::from_str_radix(&hex, 16).map_err(|_| String::from("bad \\u escape"))?;
                Ok(Node::Char(char::from_u32(value).unwrap_or('\u{fffd}')))
            }
            'x' => {
                let mut hex = String::new();
                for _ in 0..2 {
                    if let Some(character) = self.bump() {
                        hex.push(character);
                    }
                }
                let value =
                    u32::from_str_radix(&hex, 16).map_err(|_| String::from("bad \\x escape"))?;
                Ok(Node::Char(char::from_u32(value).unwrap_or('\u{fffd}')))
            }
            digit if digit.is_ascii_digit() => {
                let index = digit.to_digit(10).unwrap_or(0) as usize;
                Ok(Node::Backref(index))
            }
            other => Ok(Node::Char(other)),
        }
    }

    fn parse_class(&mut self) -> Result<Node, String> {
        let negated = self.eat('^');
        let mut items = Vec::new();
        let mut first = true;
        loop {
            let character = match self.bump() {
                Some(character) => character,
                None => return Err(String::from("missing `]` in regular expression")),
            };
            if character == ']' && !first {
                break;
            }
            first = false;
            if character == '\\' {
                let escaped = self
                    .bump()
                    .ok_or_else(|| String::from("trailing backslash"))?;
                match escaped {
                    'd' => items.push(ClassItem::Digit(true)),
                    'D' => items.push(ClassItem::Digit(false)),
                    'w' => items.push(ClassItem::Word(true)),
                    'W' => items.push(ClassItem::Word(false)),
                    's' => items.push(ClassItem::Space(true)),
                    'S' => items.push(ClassItem::Space(false)),
                    'n' => items.push(ClassItem::Char('\n')),
                    'r' => items.push(ClassItem::Char('\r')),
                    't' => items.push(ClassItem::Char('\t')),
                    other => items.push(ClassItem::Char(other)),
                }
                continue;
            }
            if character == '-' && !items.is_empty() && self.peek().is_some_and(|c| c != ']') {
                let end = self.bump().unwrap_or('-');
                // Turn the previous single character into a range.
                if let Some(ClassItem::Char(start)) = items.pop() {
                    items.push(ClassItem::Range(start, end));
                    continue;
                }
                items.push(ClassItem::Char('-'));
                items.push(ClassItem::Char(end));
                continue;
            }
            items.push(ClassItem::Char(character));
        }
        Ok(Node::Class { negated, items })
    }
}

/// Character offset to byte offset in `text`.
pub fn char_to_byte(text: &str, offset: usize) -> usize {
    text.char_indices()
        .nth(offset)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

/// A short description of the regex, as `RegExp.prototype.toString` prints it.
pub fn describe(source: &str, flags: &str) -> String {
    alloc::format!("/{source}/{flags}")
}
