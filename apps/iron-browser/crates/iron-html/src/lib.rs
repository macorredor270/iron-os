//! IRON Browser HTML tokenizer and tree builder for a documented subset of
//! HTML. `#![no_std]` + `alloc`.
//!
//! Supported (B1):
//! - start/end/self-closing tags, quoted/unquoted/bare attributes
//!   (names lower-cased, first duplicate wins);
//! - text, comments, `<!DOCTYPE>` (accepted and ignored), `<?…>` bogus comments;
//! - character references: `&amp; &lt; &gt; &quot; &apos; &nbsp; &copy;
//!   &middot; &ndash; &mdash; &hellip; &laquo; &raquo; &euro;`,
//!   decimal `&#NN;` and hexadecimal `&#xHH;`; unknown references stay literal;
//! - raw text in `<script>` and `<style>`, entity-decoded text in `<title>`
//!   and `<textarea>`;
//! - implied `<html>`, `<head>`, `<body>`; head-only elements before the body;
//! - void elements; `<p>` closed by block starts; `<li>`, `<dd>`, `<dt>`
//!   and headings close their open sibling; unmatched end tags are ignored.
//!
//! Not supported: the full HTML5 insertion-mode algorithm (tables, formatting
//! element reconstruction, foster parenting), foreign content (SVG/MathML),
//! templates and the complete named character reference table.

#![no_std]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use iron_dom::{Attribute, Document, NodeId, NodeKind};

/// Largest accepted document, in bytes.
pub const MAX_INPUT: usize = 1 << 20;
/// Deepest element nesting; deeper elements are attached to the deepest open one.
pub const MAX_DEPTH: usize = 256;
/// Largest number of DOM nodes.
pub const MAX_NODES: usize = 65_536;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    TooLarge { len: usize, max: usize },
    TooManyNodes { max: usize },
}

impl core::fmt::Display for ParseError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooLarge { len, max } => {
                write!(f, "document too large ({len} bytes, limit {max})")
            }
            Self::TooManyNodes { max } => write!(f, "too many DOM nodes (limit {max})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Doctype,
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

/// Streaming tokenizer over a UTF-8 string.
pub struct Tokenizer<'a> {
    src: &'a str,
    pos: usize,
    /// Pending raw-text element: content up to `</name` is one text token.
    raw: Option<(&'static str, bool)>,
}

const RAW_TEXT: &[(&str, bool)] = &[
    ("script", false),
    ("style", false),
    ("title", true),
    ("textarea", true),
];

impl<'a> Tokenizer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            raw: None,
        }
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.rest().chars().next()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    fn take_until(&mut self, end: &str) -> &'a str {
        let rest = self.rest();
        match rest.find(end) {
            Some(i) => {
                self.pos += i + end.len();
                &rest[..i]
            }
            None => {
                self.pos = self.src.len();
                rest
            }
        }
    }

    fn raw_text(&mut self, name: &str, decode: bool) -> Token {
        let rest = self.rest();
        let bytes = rest.as_bytes();
        let mut end = rest.len();
        let mut i = 0;
        while i + 2 + name.len() <= bytes.len() {
            if bytes[i] == b'<'
                && bytes[i + 1] == b'/'
                && bytes[i + 2..i + 2 + name.len()].eq_ignore_ascii_case(name.as_bytes())
            {
                end = i;
                break;
            }
            i += 1;
        }
        self.pos += end;
        let text = &rest[..end];
        if decode {
            Token::Text(decode_entities(text))
        } else {
            Token::Text(String::from(text))
        }
    }

    fn tag_name(&mut self) -> String {
        let mut name = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_whitespace() || c == '>' || c == '/' {
                break;
            }
            self.pos += c.len_utf8();
            name.push(c.to_ascii_lowercase());
        }
        name
    }

    fn start_tag(&mut self) -> Token {
        let name = self.tag_name();
        let mut attributes: Vec<Attribute> = Vec::new();
        let mut self_closing = false;
        loop {
            self.skip_ws();
            match self.peek() {
                None => break,
                Some('>') => {
                    self.pos += 1;
                    break;
                }
                Some('/') => {
                    self.pos += 1;
                    if self.peek() == Some('>') {
                        self_closing = true;
                    }
                    continue;
                }
                _ => {}
            }
            let mut attr = String::new();
            while let Some(c) = self.peek() {
                if c.is_ascii_whitespace() || c == '=' || c == '>' || (c == '/' && !attr.is_empty())
                {
                    break;
                }
                self.pos += c.len_utf8();
                attr.push(c.to_ascii_lowercase());
            }
            self.skip_ws();
            let mut value = String::new();
            if self.peek() == Some('=') {
                self.pos += 1;
                self.skip_ws();
                match self.peek() {
                    Some(q @ ('"' | '\'')) => {
                        self.pos += 1;
                        let mut end = [0u8; 4];
                        let raw = self.take_until(q.encode_utf8(&mut end));
                        value = decode_entities(raw);
                    }
                    _ => {
                        let start = self.pos;
                        while self
                            .peek()
                            .is_some_and(|c| !c.is_ascii_whitespace() && c != '>')
                        {
                            self.bump();
                        }
                        value = decode_entities(&self.src[start..self.pos]);
                    }
                }
            }
            if !attr.is_empty() && !attributes.iter().any(|a| a.name == attr) {
                attributes.push(Attribute { name: attr, value });
            }
        }
        if !self_closing && let Some(&(raw, decode)) = RAW_TEXT.iter().find(|(n, _)| *n == name) {
            self.raw = Some((raw, decode));
        }
        Token::StartTag {
            name,
            attributes,
            self_closing,
        }
    }
}

impl Iterator for Tokenizer<'_> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        if let Some((name, decode)) = self.raw.take() {
            let token = self.raw_text(name, decode);
            if !matches!(&token, Token::Text(t) if t.is_empty()) {
                return Some(token);
            }
        }
        let rest = self.rest();
        if rest.is_empty() {
            return None;
        }
        if let Some(after) = rest.strip_prefix('<') {
            if after.starts_with("!--") {
                self.pos += 4;
                return Some(Token::Comment(String::from(self.take_until("-->"))));
            }
            if after.starts_with('!') || after.starts_with('?') {
                self.pos += 2;
                let body = self.take_until(">");
                if body.len() >= 7 && body[..7].eq_ignore_ascii_case("doctype") {
                    return Some(Token::Doctype);
                }
                return Some(Token::Comment(String::from(body)));
            }
            if let Some(after_slash) = after.strip_prefix('/') {
                if after_slash.starts_with(|c: char| c.is_ascii_alphabetic()) {
                    self.pos += 2;
                    let name = self.tag_name();
                    self.take_until(">");
                    return Some(Token::EndTag { name });
                }
                if after_slash.starts_with('>') {
                    self.pos += 3; // `</>` is ignored
                    return self.next();
                }
            } else if after.starts_with(|c: char| c.is_ascii_alphabetic()) {
                self.pos += 1;
                return Some(self.start_tag());
            }
            self.pos += 1;
            return Some(Token::Text(String::from("<")));
        }
        let end = rest.find('<').unwrap_or(rest.len());
        self.pos += end;
        Some(Token::Text(decode_entities(&rest[..end])))
    }
}

const NAMED_REFERENCES: &[(&str, char)] = &[
    ("amp", '&'),
    ("lt", '<'),
    ("gt", '>'),
    ("quot", '"'),
    ("apos", '\''),
    ("nbsp", '\u{a0}'),
    ("copy", '\u{a9}'),
    ("middot", '\u{b7}'),
    ("ndash", '\u{2013}'),
    ("mdash", '\u{2014}'),
    ("hellip", '\u{2026}'),
    ("laquo", '\u{ab}'),
    ("raquo", '\u{bb}'),
    ("euro", '\u{20ac}'),
];

/// Decodes the supported character references.
pub fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest[1..].find(';').map(|s| s + 1).filter(|&s| s <= 12) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..semi];
        let decoded = if let Some(num) = name.strip_prefix('#') {
            let value = if let Some(hex) = num.strip_prefix(['x', 'X']) {
                u32::from_str_radix(hex, 16).ok()
            } else {
                num.parse::<u32>().ok()
            };
            value.map(|v| match v {
                0 => '\u{fffd}',
                v => char::from_u32(v).unwrap_or('\u{fffd}'),
            })
        } else {
            NAMED_REFERENCES
                .iter()
                .find(|(n, _)| *n == name)
                .map(|&(_, c)| c)
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Whether `tag` never has content (`<br>`, `<img>`…).
pub fn is_void(tag: &str) -> bool {
    VOID.contains(&tag)
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

const HEAD_ONLY: &[&str] = &["base", "link", "meta", "script", "style", "title"];

const CLOSES_P: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "ul",
];

fn is_heading(tag: &str) -> bool {
    matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

struct Builder {
    doc: Document,
    html: NodeId,
    head: Option<NodeId>,
    body: Option<NodeId>,
    /// Open elements below `<html>`; never contains `html` itself.
    stack: Vec<NodeId>,
    nodes: usize,
}

impl Builder {
    fn new() -> Self {
        let mut doc = Document::new();
        let html = doc.append_element(Document::ROOT, "html", Vec::new());
        Self {
            doc,
            html,
            head: None,
            body: None,
            stack: Vec::new(),
            nodes: 2,
        }
    }

    fn count(&mut self) -> Result<(), ParseError> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            Err(ParseError::TooManyNodes { max: MAX_NODES })
        } else {
            Ok(())
        }
    }

    fn tag(&self, id: NodeId) -> &str {
        self.doc.element(id).map_or("", |e| e.tag.as_str())
    }

    fn head(&mut self) -> NodeId {
        if let Some(h) = self.head {
            return h;
        }
        let h = self.doc.append_element(self.html, "head", Vec::new());
        self.head = Some(h);
        h
    }

    fn body(&mut self) -> NodeId {
        if let Some(b) = self.body {
            return b;
        }
        self.head();
        // Leaving the head: anything left open there is closed.
        self.stack.clear();
        let b = self.doc.append_element(self.html, "body", Vec::new());
        self.body = Some(b);
        self.stack.push(b);
        b
    }

    fn current(&mut self) -> NodeId {
        match self.stack.last() {
            Some(&id) => id,
            None => self.body(),
        }
    }

    fn merge_attributes(&mut self, target: NodeId, attributes: Vec<Attribute>) {
        // Index-based: `Document` exposes no mutable element access on purpose.
        let existing: Vec<String> = self
            .doc
            .element(target)
            .map(|e| e.attributes.iter().map(|a| a.name.clone()).collect())
            .unwrap_or_default();
        let missing: Vec<Attribute> = attributes
            .into_iter()
            .filter(|a| !existing.contains(&a.name))
            .collect();
        if !missing.is_empty() {
            self.doc.add_attributes(target, missing);
        }
    }

    /// Pops the stack up to and including the nearest `tag`, stopping at `barrier` tags.
    fn close(&mut self, tag: &str, barrier: &[&str]) -> bool {
        let Some(pos) = self
            .stack
            .iter()
            .rposition(|&id| self.tag(id) == tag || barrier.contains(&self.tag(id)))
        else {
            return false;
        };
        if self.tag(self.stack[pos]) != tag || Some(self.stack[pos]) == self.body {
            return false;
        }
        self.stack.truncate(pos);
        true
    }

    /// A new cell or row ends the cell that was left open.
    fn close_cell(&mut self) {
        self.close("td", &["tr", "table"]);
        self.close("th", &["tr", "table"]);
    }

    fn start(
        &mut self,
        name: String,
        attributes: Vec<Attribute>,
        self_closing: bool,
    ) -> Result<(), ParseError> {
        match name.as_str() {
            "html" => {
                return {
                    self.merge_attributes(self.html, attributes);
                    Ok(())
                };
            }
            "head" => {
                self.head();
                return Ok(());
            }
            "body" => {
                let b = self.body();
                return {
                    self.merge_attributes(b, attributes);
                    Ok(())
                };
            }
            _ => {}
        }
        let parent = if self.body.is_none() && HEAD_ONLY.contains(&name.as_str()) {
            let head = self.head();
            if self.stack.is_empty() {
                self.stack.push(head);
            }
            head
        } else {
            if self.body.is_none() {
                self.body();
            }
            if CLOSES_P.contains(&name.as_str()) {
                self.close("p", &["button"]);
            }
            match name.as_str() {
                "li" => {
                    self.close("li", &["ul", "ol"]);
                }
                "dd" | "dt" => {
                    if !self.close("dd", &["dl"]) {
                        self.close("dt", &["dl"]);
                    }
                }
                "option" | "optgroup" => {
                    self.close("option", &["select", "datalist"]);
                    if name == "optgroup" {
                        self.close("optgroup", &["select"]);
                    }
                }
                "td" | "th" => self.close_cell(),
                "tr" => {
                    self.close_cell();
                    self.close("tr", &["table"]);
                }
                "tbody" | "thead" | "tfoot" => {
                    self.close_cell();
                    self.close("tr", &["table"]);
                    for section in ["tbody", "thead", "tfoot"] {
                        self.close(section, &["table"]);
                    }
                }
                t if is_heading(t) => {
                    let current = self.current();
                    if is_heading(self.tag(current)) {
                        self.stack.pop();
                    }
                }
                _ => {}
            }
            self.current()
        };
        self.count()?;
        let id = self.doc.append_element(parent, &name, attributes);
        if !self_closing && !VOID.contains(&name.as_str()) && self.stack.len() < MAX_DEPTH {
            self.stack.push(id);
        }
        Ok(())
    }

    fn end(&mut self, name: &str) {
        match name {
            "html" | "body" => {}
            "head" => {
                if self.body.is_none() {
                    self.stack.clear();
                }
            }
            _ => {
                if let Some(pos) = self.stack.iter().rposition(|&id| self.tag(id) == name)
                    && Some(self.stack[pos]) != self.body
                {
                    self.stack.truncate(pos);
                }
            }
        }
    }

    fn text(&mut self, text: &str) -> Result<(), ParseError> {
        if self.body.is_none() {
            let in_head = self.stack.last().is_some_and(|&id| Some(id) != self.head);
            if !in_head {
                let trimmed = text.trim_start_matches(|c: char| c.is_ascii_whitespace());
                if trimmed.is_empty() {
                    return Ok(());
                }
                let parent = self.body();
                self.count()?;
                self.doc.append_text(parent, trimmed);
                return Ok(());
            }
        }
        let parent = self.current();
        self.count()?;
        self.doc.append_text(parent, text);
        Ok(())
    }
}

/// Parses `html` into a DOM [`Document`].
pub fn parse(html: &str) -> Result<Document, ParseError> {
    if html.len() > MAX_INPUT {
        return Err(ParseError::TooLarge {
            len: html.len(),
            max: MAX_INPUT,
        });
    }
    let mut b = Builder::new();
    let mut doctype = false;
    for token in Tokenizer::new(html) {
        match token {
            Token::Doctype => doctype = true,
            Token::StartTag {
                name,
                attributes,
                self_closing,
            } => b.start(name, attributes, self_closing)?,
            Token::EndTag { name } => b.end(&name),
            Token::Text(t) => b.text(&t)?,
            Token::Comment(c) => {
                let parent = b.stack.last().copied().unwrap_or(b.html);
                b.count()?;
                b.doc.append(parent, NodeKind::Comment(c));
            }
        }
    }
    b.head();
    b.body();
    b.doc.quirks = !doctype;
    Ok(b.doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn tokens(src: &str) -> Vec<Token> {
        Tokenizer::new(src).collect()
    }

    #[test]
    fn tokenizes_tags_attributes_text_and_comments() {
        let t = tokens(
            "<!DOCTYPE html><P Class=\"a b\" id=x hidden data-v='1&amp;2'>Hi &lt;3<!-- c --></p><br/>",
        );
        assert_eq!(
            t,
            vec![
                Token::Doctype,
                Token::StartTag {
                    name: "p".into(),
                    attributes: vec![
                        Attribute {
                            name: "class".into(),
                            value: "a b".into()
                        },
                        Attribute {
                            name: "id".into(),
                            value: "x".into()
                        },
                        Attribute {
                            name: "hidden".into(),
                            value: "".into()
                        },
                        Attribute {
                            name: "data-v".into(),
                            value: "1&2".into()
                        },
                    ],
                    self_closing: false,
                },
                Token::Text("Hi <3".into()),
                Token::Comment(" c ".into()),
                Token::EndTag { name: "p".into() },
                Token::StartTag {
                    name: "br".into(),
                    attributes: vec![],
                    self_closing: true
                },
            ]
        );
    }

    #[test]
    fn raw_text_elements_do_not_tokenize_markup() {
        let t = tokens("<style>p > a { color: red }</style><script>if (a<b) x='</p>';</SCRIPT>");
        assert_eq!(t[1], Token::Text("p > a { color: red }".into()));
        assert_eq!(t[4], Token::Text("if (a<b) x='</p>';".into()));
        assert_eq!(
            t[5],
            Token::EndTag {
                name: "script".into()
            }
        );
    }

    #[test]
    fn decodes_character_references() {
        assert_eq!(
            decode_entities("a&amp;b&#65;&#x42;&nbsp;&bogus; & x"),
            "a&bAB\u{a0}&bogus; & x"
        );
        assert_eq!(decode_entities("&#0;&#x110000;"), "\u{fffd}\u{fffd}");
    }

    #[test]
    fn stray_less_than_is_text() {
        assert_eq!(
            tokens("1 < 2"),
            vec![
                Token::Text("1 ".into()),
                Token::Text("<".into()),
                Token::Text(" 2".into())
            ]
        );
    }

    #[test]
    fn builds_implied_structure() {
        let doc = parse("<title>T &amp; U</title><p>Hola<p>Adiós").unwrap();
        assert_eq!(
            doc.dump(),
            "#document\n  <html>\n    <head>\n      <title>\n        #text \"T & U\"\n    <body>\n      <p>\n        #text \"Hola\"\n      <p>\n        #text \"Adiós\"\n"
        );
    }

    #[test]
    fn auto_closes_list_items_and_paragraphs() {
        let doc = parse("<body class=b><ul><li>a<li>b</ul><p>x<div>y</div></body>").unwrap();
        assert_eq!(
            doc.dump(),
            "#document\n  <html>\n    <head>\n    <body class=\"b\">\n      <ul>\n        <li>\n          #text \"a\"\n        <li>\n          #text \"b\"\n      <p>\n        #text \"x\"\n      <div>\n        #text \"y\"\n"
        );
    }

    #[test]
    fn ignores_unmatched_end_tags_and_handles_void_elements() {
        let doc = parse("<div>a</span>b<br>c<img src=x>d</div>").unwrap();
        let body = doc
            .child_element(doc.child_element(Document::ROOT, "html").unwrap(), "body")
            .unwrap();
        let div = doc.children(body)[0];
        assert_eq!(doc.children(div).len(), 5);
        assert_eq!(doc.text_content(div), "abcd");
    }

    #[test]
    fn enforces_limits() {
        let big = "a".repeat(MAX_INPUT + 1);
        assert_eq!(
            parse(&big).unwrap_err(),
            ParseError::TooLarge {
                len: MAX_INPUT + 1,
                max: MAX_INPUT
            }
        );
        let deep = "<div>".repeat(MAX_DEPTH * 2);
        let doc = parse(&deep).unwrap();
        let mut depth = 0;
        let mut id = Document::ROOT;
        while let Some(&c) = doc.children(id).last() {
            id = c;
            depth += 1;
        }
        assert!(depth <= MAX_DEPTH + 3);
        let many = "<br>".repeat(MAX_NODES + 1);
        assert_eq!(
            parse(&many).unwrap_err(),
            ParseError::TooManyNodes { max: MAX_NODES }
        );
    }
}
