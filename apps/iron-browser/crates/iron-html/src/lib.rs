//! IRON Browser HTML parser: the tokenizer and the tree construction of the
//! HTML standard, over [`iron_dom`]. `#![no_std]` + `alloc`.
//!
//! Every input gives a tree, the same one other browsers build: implied and
//! misnested tags, tables, templates, declarative shadow roots, SVG and
//! MathML names, the whole table of named character references.
//!
//! Not supported: `document.write` in the middle of parsing, and encodings
//! other than UTF-8 (the caller decodes).

#![no_std]

extern crate alloc;

mod foreign;
mod tokenizer;
mod tree;
mod xml;

pub use tokenizer::{Token, Tokenizer, decode_entities};
pub use xml::parse_xml;

use alloc::string::String;
use iron_dom::{Document, Namespace};

/// Largest accepted document, in bytes.
pub const MAX_INPUT: usize = 4 << 20;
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

/// Whether `tag` never has content (`<br>`, `<img>`…).
pub fn is_void(tag: &str) -> bool {
    VOID.contains(&tag)
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// Parses `html` into a DOM [`Document`], for a page whose scripts run: the
/// content of `<noscript>` is only text.
pub fn parse(html: &str) -> Result<Document, ParseError> {
    tree::document(&checked(html)?, true)
}

/// [`parse`] for a document without scripts, as `DOMParser` makes them.
pub fn parse_inert(html: &str) -> Result<Document, ParseError> {
    tree::document(&checked(html)?, false)
}

/// Parses `html` as the content of a `context` element (`innerHTML`). The
/// nodes come under the `<html>` of the result. A form does not go inside
/// another, so `in_form` drops the tags of new ones.
pub fn parse_fragment(
    html: &str,
    context: &str,
    ns: Namespace,
    in_form: bool,
) -> Result<Document, ParseError> {
    tree::fragment(&checked(html)?, context, ns, in_form)
}

/// The input with its line breaks as `\n`, unless it is too large.
fn checked(html: &str) -> Result<String, ParseError> {
    if html.len() > MAX_INPUT {
        return Err(ParseError::TooLarge {
            len: html.len(),
            max: MAX_INPUT,
        });
    }
    let html = html.strip_prefix('\u{feff}').unwrap_or(html);
    if html.contains('\r') {
        Ok(html.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Ok(String::from(html))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;
    use iron_dom::{Attribute, NodeId};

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
                Token::Doctype {
                    name: "html".into(),
                    public: None,
                    system: None
                },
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

    #[test]
    fn misnested_and_implied_elements() {
        for (source, tags, text) in [
            ("<b>1<p>2</b>3</p>", "html head body b p b", "123"),
            (
                "<table>a<tr><td>b</table>",
                "html head body table tbody tr td",
                "ab",
            ),
            (
                "<ul><li>a<li>b</ul><p>1<div></div>",
                "html head body ul li li p div",
                "ab1",
            ),
            ("<h1>a<h2>b", "html head body h1 h2", "ab"),
            (
                "<select><option>a<option>b</select>",
                "html head body select option option",
                "ab",
            ),
        ] {
            let dom = crate::parse(source).unwrap();
            let found: Vec<&str> = dom
                .descendants(iron_dom::Document::ROOT)
                .into_iter()
                .filter_map(|id| dom.element(id).map(|e| e.tag.as_str()))
                .collect();
            assert_eq!(found.join(" "), tags, "{source}");
            assert_eq!(dom.text_content(iron_dom::Document::ROOT), text, "{source}");
        }
    }
}
