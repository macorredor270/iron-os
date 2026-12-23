//! The HTML tokenizer.

use alloc::string::String;
use alloc::vec::Vec;
use iron_dom::Attribute;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Doctype {
        name: String,
        public: Option<String>,
        system: Option<String>,
    },
    StartTag {
        name: String,
        attributes: Vec<Attribute>,
        self_closing: bool,
    },
    EndTag {
        name: String,
    },
    Text(String),
    Comment(String),
}

/// How the content of an element that holds only text is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Raw {
    /// As it is.
    Text,
    /// With its character references decoded.
    Decoded,
    Script,
    /// To the end of the document.
    Plain,
}

/// Streaming tokenizer over a UTF-8 string.
pub struct Tokenizer<'a> {
    src: &'a str,
    pos: usize,
    /// The element whose text comes next, and how to read it.
    raw: Option<(String, Raw)>,
    /// The next tag belongs to SVG or MathML: no raw text, but CDATA.
    pub(crate) foreign: bool,
    /// `<noscript>` holds text, because scripts run.
    pub(crate) scripting: bool,
}

impl<'a> Tokenizer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            raw: None,
            foreign: false,
            scripting: true,
        }
    }

    /// Reads what follows as the content of a `name` element.
    pub(crate) fn enter(&mut self, name: &str) {
        let how = match name {
            "script" => Raw::Script,
            "title" | "textarea" => Raw::Decoded,
            "style" | "xmp" | "iframe" | "noembed" | "noframes" => Raw::Text,
            "noscript" if self.scripting => Raw::Text,
            "plaintext" => Raw::Plain,
            _ => return,
        };
        self.raw = Some((String::from(name), how));
    }

    /// [`Self::enter`] when the document is that content: nothing ends it.
    pub(crate) fn enter_whole(&mut self, name: &str) {
        self.enter(name);
        if let Some((name, how)) = &mut self.raw {
            name.clear();
            if *how == Raw::Script {
                *how = Raw::Text;
            }
        }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    /// Up to the first byte `stop` accepts, or the end.
    fn take_while_not(&mut self, stop: impl Fn(u8) -> bool) -> &'a str {
        let rest = self.rest();
        let end = rest.bytes().position(stop).unwrap_or(rest.len());
        self.pos += end;
        &rest[..end]
    }

    /// Up to `end`, which is consumed too.
    fn take_until(&mut self, end: &str) -> &'a str {
        let rest = self.rest();
        let found = rest.find(end);
        self.pos += found.map_or(rest.len(), |i| i + end.len());
        &rest[..found.unwrap_or(rest.len())]
    }

    fn raw_text(&mut self, name: &str, how: Raw) -> Token {
        let rest = self.rest();
        let end = match how {
            Raw::Plain => rest.len(),
            Raw::Script => script_end(rest),
            Raw::Text | Raw::Decoded => find_end_tag(rest, name).unwrap_or(rest.len()),
        };
        self.pos += end;
        let text = rest[..end].replace('\0', "\u{fffd}");
        Token::Text(if how == Raw::Decoded {
            decode_entities(&text)
        } else {
            text
        })
    }

    /// Name, attributes and whether it ends in `/>`; `None` when the
    /// document ends inside the tag.
    fn tag(&mut self) -> Option<(String, Vec<Attribute>, bool)> {
        let name = self.take_while_not(|c| c.is_ascii_whitespace() || c == b'>' || c == b'/');
        let name = lower(name);
        let mut attributes: Vec<Attribute> = Vec::new();
        loop {
            self.skip_ws();
            match self.peek()? {
                b'>' => {
                    self.pos += 1;
                    return Some((name, attributes, false));
                }
                b'/' => {
                    self.pos += 1;
                    if self.peek()? == b'>' {
                        self.pos += 1;
                        return Some((name, attributes, true));
                    }
                    continue;
                }
                _ => {}
            }
            // A name may start with `=`.
            let start = self.pos;
            self.pos += usize::from(self.peek() == Some(b'='));
            self.take_while_not(|c| c.is_ascii_whitespace() || matches!(c, b'=' | b'>' | b'/'));
            let attribute = lower(&self.src[start..self.pos]);
            self.skip_ws();
            let mut value = "";
            if self.peek()? == b'=' {
                self.pos += 1;
                self.skip_ws();
                value = match self.peek()? {
                    quote @ (b'"' | b'\'') => {
                        self.pos += 1;
                        let value = self.take_while_not(|c| c == quote);
                        self.peek()?;
                        self.pos += 1;
                        value
                    }
                    _ => self.take_while_not(|c| c.is_ascii_whitespace() || c == b'>'),
                };
            }
            if !attributes.iter().any(|a| a.name == attribute) {
                attributes.push(Attribute {
                    name: attribute,
                    value: decode(&value.replace('\0', "\u{fffd}"), true),
                });
            }
        }
    }

    fn comment(&mut self) -> Token {
        let rest = self.rest();
        for (empty, len) in [(">", 1), ("->", 2)] {
            if rest.starts_with(empty) {
                self.pos += len;
                return Token::Comment(String::new());
            }
        }
        let ends = [
            rest.find("-->").map(|i| (i, 3)),
            rest.find("--!>").map(|i| (i, 4)),
        ];
        let (end, len) = ends.into_iter().flatten().min().unwrap_or((rest.len(), 0));
        self.pos += end + len;
        Token::Comment(rest[..end].replace('\0', "\u{fffd}"))
    }

    fn doctype(&mut self) -> Token {
        let body = self.take_until(">").trim_ascii();
        let end = body
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(body.len());
        let (name, rest) = body.split_at(end);
        let rest = rest.trim_ascii_start();
        let keyword = rest.get(..6).unwrap_or("").to_ascii_lowercase();
        let (mut public, mut system) = (None, None);
        if keyword == "public" || keyword == "system" {
            let mut left = &rest[6..];
            let mut quoted = || {
                left = left.trim_ascii_start();
                let quote = left.chars().next().filter(|c| matches!(c, '"' | '\''))?;
                let (value, after) = left[1..].split_once(quote).unwrap_or((&left[1..], ""));
                left = after;
                Some(String::from(value))
            };
            if keyword == "public" {
                public = quoted();
            }
            system = quoted();
        }
        Token::Doctype {
            name: lower(name),
            public,
            system,
        }
    }
}

impl Iterator for Tokenizer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        if let Some((name, how)) = self.raw.take() {
            let token = self.raw_text(&name, how);
            if !matches!(&token, Token::Text(t) if t.is_empty()) {
                return Some(token);
            }
        }
        loop {
            let rest = self.rest();
            if rest.is_empty() {
                return None;
            }
            let Some(after) = rest.strip_prefix('<') else {
                let text = self.take_while_not(|c| c == b'<');
                return Some(Token::Text(decode_entities(text)));
            };
            let bytes = after.as_bytes();
            match bytes.first() {
                Some(c) if c.is_ascii_alphabetic() => {
                    self.pos += 1;
                    let (name, attributes, self_closing) = self.tag()?;
                    if !self.foreign {
                        self.enter(&name);
                    }
                    return Some(Token::StartTag {
                        name,
                        attributes,
                        self_closing,
                    });
                }
                Some(b'/') if bytes.get(1).is_some_and(u8::is_ascii_alphabetic) => {
                    self.pos += 2;
                    let (name, ..) = self.tag()?;
                    return Some(Token::EndTag { name });
                }
                Some(b'/') if bytes.get(1) == Some(&b'>') => self.pos += 3,
                Some(b'/') if bytes.len() > 1 => {
                    self.pos += 2;
                    return Some(Token::Comment(String::from(self.take_until(">"))));
                }
                Some(b'!') if after.starts_with("!--") => {
                    self.pos += 4;
                    return Some(self.comment());
                }
                Some(b'!') if self.foreign && after.starts_with("![CDATA[") => {
                    self.pos += 9;
                    let text = self.take_until("]]>");
                    if !text.is_empty() {
                        return Some(Token::Text(String::from(text)));
                    }
                }
                Some(b'!')
                    if after
                        .get(1..8)
                        .is_some_and(|word| word.eq_ignore_ascii_case("doctype")) =>
                {
                    self.pos += 9;
                    return Some(self.doctype());
                }
                Some(b'!') => {
                    self.pos += 2;
                    return Some(Token::Comment(String::from(self.take_until(">"))));
                }
                Some(b'?') => {
                    self.pos += 1;
                    return Some(Token::Comment(String::from(self.take_until(">"))));
                }
                _ => {
                    self.pos += 1;
                    return Some(Token::Text(String::from("<")));
                }
            }
        }
    }
}

fn lower(name: &str) -> String {
    name.replace('\0', "\u{fffd}").to_ascii_lowercase()
}

/// Whether `text` starts with the tag name `name` and nothing more.
fn is_named(text: &[u8], name: &str) -> bool {
    text.len() > name.len()
        && text[..name.len()].eq_ignore_ascii_case(name.as_bytes())
        && (text[name.len()].is_ascii_whitespace() || matches!(text[name.len()], b'/' | b'>'))
}

/// Where `</name` starts; nowhere without a name.
fn find_end_tag(text: &str, name: &str) -> Option<usize> {
    text.match_indices("</")
        .map(|(at, _)| at)
        .filter(|_| !name.is_empty())
        .find(|at| is_named(&text.as_bytes()[at + 2..], name))
}

/// Where the text of a `<script>` ends. After `<!--`, a `<script>` inside
/// it has an end tag of its own.
fn script_end(text: &str) -> usize {
    let bytes = text.as_bytes();
    let (mut at, mut comment, mut nested) = (0, false, false);
    while at < bytes.len() {
        let rest = &bytes[at..];
        match rest[0] {
            b'<' if rest.starts_with(b"</") && is_named(&rest[2..], "script") => {
                if !nested {
                    return at;
                }
                nested = false;
            }
            b'<' if comment && is_named(&rest[1..], "script") => nested = true,
            b'<' if rest.starts_with(b"<!--") => {
                comment = true;
                // `<!-->` is already closed: its dashes count.
                at += 2;
                continue;
            }
            b'-' if comment && rest.starts_with(b"-->") => (comment, nested) = (false, false),
            _ => {}
        }
        at += 1;
    }
    bytes.len()
}

/// The named character references of the HTML standard, sorted by name:
/// `name;` or, for the few that work without it, `name`; a space; the text.
const NAMED: &str = include_str!("entities.txt");
const LONGEST_NAME: usize = 32;

fn named(name: &str) -> Option<&'static str> {
    if name == "NewLine;" {
        return Some("\n");
    }
    let bytes = NAMED.as_bytes();
    let (mut low, mut high) = (0, bytes.len());
    while low < high {
        // The line around the middle.
        let middle = (low + high) / 2;
        let start = bytes[..middle]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |at| at + 1);
        let end = middle + bytes[middle..].iter().position(|&b| b == b'\n')?;
        let (found, text) = NAMED[start..end].split_once(' ')?;
        match found.cmp(name) {
            core::cmp::Ordering::Equal => return Some(text),
            core::cmp::Ordering::Less => low = end + 1,
            core::cmp::Ordering::Greater => high = start,
        }
    }
    None
}

/// What the Windows-1252 bytes 0x80 to 0x9F mean, for `&#150;` and the like.
const WINDOWS: [u16; 32] = [
    0x20ac, 0x81, 0x201a, 0x192, 0x201e, 0x2026, 0x2020, 0x2021, 0x2c6, 0x2030, 0x160, 0x2039,
    0x152, 0x8d, 0x17d, 0x8f, 0x90, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014, 0x2dc,
    0x2122, 0x161, 0x203a, 0x153, 0x9d, 0x17e, 0x178,
];

/// A numeric reference after its `#`: the character and its length.
fn numeric(text: &str) -> Option<(char, usize)> {
    let (digits, radix, skip) = match text.strip_prefix(['x', 'X']) {
        Some(hex) => (hex, 16, 1),
        None => (text, 10, 0),
    };
    let len = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    if len == 0 {
        return None;
    }
    let code = match u32::from_str_radix(&digits[..len], radix) {
        Ok(code @ 0x80..=0x9f) => u32::from(WINDOWS[code as usize - 0x80]),
        Ok(0) | Err(_) => 0xfffd,
        Ok(code) => code,
    };
    let semicolon = usize::from(digits[len..].starts_with(';'));
    let c = char::from_u32(code).unwrap_or('\u{fffd}');
    Some((c, skip + len + semicolon))
}

/// Decodes the character references of a text.
pub fn decode_entities(text: &str) -> String {
    decode(text, false)
}

fn decode(text: &str, attribute: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        if let Some(number) = rest.strip_prefix('#') {
            if let Some((c, len)) = numeric(number) {
                out.push(c);
                rest = &number[len..];
                continue;
            }
        } else {
            let len = rest
                .bytes()
                .take(LONGEST_NAME)
                .position(|c| !c.is_ascii_alphanumeric())
                .map_or(rest.len().min(LONGEST_NAME), |end| {
                    end + usize::from(rest.as_bytes()[end] == b';')
                });
            // The longest name wins: `&notin;` before `&not`.
            let found = (2..=len)
                .rev()
                .filter(|&len| rest.is_char_boundary(len))
                .find_map(|len| Some((named(&rest[..len])?, len)));
            if let Some((value, len)) = found {
                let next = rest.as_bytes().get(len);
                // `?a=1&copy=2` in an address is not a reference.
                let literal = attribute
                    && !rest[..len].ends_with(';')
                    && next.is_some_and(|c| *c == b'=' || c.is_ascii_alphanumeric());
                if !literal {
                    out.push_str(value);
                    rest = &rest[len..];
                    continue;
                }
            }
        }
        out.push('&');
    }
    out.push_str(rest);
    out
}
