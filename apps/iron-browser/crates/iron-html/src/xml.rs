//! XML for `DOMParser`: well-formed documents with their names' case. No DTD
//! entities and no validation; anything malformed gives a `parsererror`
//! document.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_dom::{Attribute, Document, ElementData, Namespace, NodeId, NodeKind};

use crate::{MAX_DEPTH, MAX_INPUT, MAX_NODES, ParseError};

/// Parses `xml`; a malformed one gives a document whose root is `parsererror`.
pub fn parse_xml(xml: &str) -> Result<Document, ParseError> {
    if xml.len() > MAX_INPUT {
        return Err(ParseError::TooLarge {
            len: xml.len(),
            max: MAX_INPUT,
        });
    }
    Ok(document(xml).unwrap_or_else(|why| {
        let mut dom = Document::default();
        let error = element("parsererror", Vec::new(), Namespace::Xml);
        let error = dom.append(Document::ROOT, error);
        dom.append_text(error, why);
        dom
    }))
}

fn element(tag: &str, attributes: Vec<Attribute>, namespace: Namespace) -> NodeKind {
    NodeKind::Element(ElementData {
        tag: String::from(tag),
        attributes,
        namespace,
    })
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

fn is_name(name: &str) -> bool {
    let start = |c: char| c.is_alphabetic() || c == '_' || c == ':';
    name.starts_with(start)
        && name
            .chars()
            .all(|c| start(c) || c.is_numeric() || "-.·".contains(c))
}

/// Replaces the five predefined entities and character references.
fn decode(text: &str) -> Result<String, &'static str> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let (name, after) = rest[at + 1..]
            .split_once(';')
            .ok_or("unterminated reference")?;
        out.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = match name.strip_prefix("#x") {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => name.strip_prefix('#').and_then(|n| n.parse().ok()),
                };
                code.and_then(char::from_u32).ok_or("unknown entity")?
            }
        });
        rest = after;
    }
    out.push_str(rest);
    Ok(out)
}

/// What follows `end` in `text`, and what is before it.
fn until<'a>(text: &'a str, end: &str) -> Result<(&'a str, &'a str), &'static str> {
    text.split_once(end).ok_or("unexpected end of the document")
}

/// Skips a `<!DOCTYPE …>`, whose internal subset is in brackets.
fn after_doctype(text: &str) -> Result<&str, &'static str> {
    let mut open = 0usize;
    for (at, c) in text.char_indices() {
        match c {
            '[' => open += 1,
            ']' => open = open.saturating_sub(1),
            '>' if open == 0 => return Ok(&text[at + 1..]),
            _ => {}
        }
    }
    Err("unterminated doctype")
}

fn document(xml: &str) -> Result<Document, &'static str> {
    let mut dom = Document::default();
    // Open elements: node, name, default namespace.
    let mut open: Vec<(NodeId, &str, Namespace)> = Vec::new();
    let mut rooted = false;
    let mut nodes = 0;
    let mut rest = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    while !rest.is_empty() {
        nodes += 1;
        if nodes > MAX_NODES {
            return Err("too many nodes");
        }
        let parent = open.last().map_or(Document::ROOT, |o| o.0);
        if let Some(after) = rest.strip_prefix("<!--") {
            let (comment, after) = until(after, "-->")?;
            dom.append(parent, NodeKind::Comment(String::from(comment)));
            rest = after;
        } else if let Some(after) = rest.strip_prefix("<![CDATA[") {
            let (text, after) = until(after, "]]>")?;
            if open.is_empty() {
                return Err("text outside the root element");
            }
            dom.append_text(parent, text);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("<?") {
            rest = until(after, "?>")?.1;
        } else if let Some(after) = rest.strip_prefix("<!") {
            rest = after_doctype(after)?;
        } else if let Some(after) = rest.strip_prefix("</") {
            let (name, after) = until(after, ">")?;
            if open
                .pop()
                .is_none_or(|o| o.1 != name.trim_end_matches(is_space))
            {
                return Err("mismatched end tag");
            }
            rest = after;
        } else if let Some(after) = rest.strip_prefix('<') {
            let end = after
                .find(|c| is_space(c) || c == '/' || c == '>')
                .ok_or("unterminated tag")?;
            let (name, mut tail) = after.split_at(end);
            if !is_name(name) || (open.is_empty() && rooted) {
                return Err("bad tag");
            }
            let mut attributes: Vec<Attribute> = Vec::new();
            let empty = loop {
                let spaced = tail.starts_with(is_space);
                tail = tail.trim_start_matches(is_space);
                if let Some(after) = tail.strip_prefix("/>") {
                    tail = after;
                    break true;
                }
                if let Some(after) = tail.strip_prefix('>') {
                    tail = after;
                    break false;
                }
                let (name, value) = until(tail, "=")?;
                let name = name.trim_end_matches(is_space);
                let value = value.trim_start_matches(is_space);
                let quote = value.chars().next().filter(|&c| c == '"' || c == '\'');
                let quote = quote.ok_or("unquoted attribute")?;
                let (value, after) = until(&value[1..], if quote == '"' { "\"" } else { "'" })?;
                if !spaced || !is_name(name) || value.contains('<') {
                    return Err("bad attribute");
                }
                if attributes.iter().any(|a| a.name == name) || attributes.len() >= 256 {
                    return Err("repeated attribute");
                }
                attributes.push(Attribute {
                    name: name.to_string(),
                    value: decode(value)?,
                });
                tail = after;
            };
            let inherited = open.last().map_or(Namespace::Xml, |o| o.2);
            let namespace = match attributes.iter().find(|a| a.name == "xmlns") {
                Some(a) => match a.value.as_str() {
                    "http://www.w3.org/2000/svg" => Namespace::Svg,
                    "http://www.w3.org/1999/xhtml" => Namespace::Html,
                    "http://www.w3.org/1998/Math/MathML" => Namespace::MathMl,
                    _ => Namespace::Xml,
                },
                None => inherited,
            };
            let id = dom.append(parent, element(name, attributes, namespace));
            rooted = true;
            if !empty {
                if open.len() >= MAX_DEPTH {
                    return Err("too deeply nested");
                }
                open.push((id, name, namespace));
            }
            rest = tail;
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let (text, after) = rest.split_at(end);
            // Only a CDATA section may end so (XML 1.0, 2.4).
            if text.contains("]]>") {
                return Err("`]]>` in text");
            }
            if !open.is_empty() {
                dom.append_text(parent, &decode(text)?);
            } else if !text.chars().all(is_space) {
                return Err("text outside the root element");
            }
            rest = after;
        }
    }
    if !open.is_empty() || !rooted {
        return Err("unexpected end of the document");
    }
    Ok(dom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_names_and_reports_errors() {
        let dom = parse_xml(
            "<?xml version='1.0'?><feed><link href='a?x&amp;y'/><Title><![CDATA[<b>]]></Title></feed>",
        )
        .unwrap();
        let tags: Vec<&str> = dom
            .descendants(Document::ROOT)
            .into_iter()
            .filter_map(|id| dom.element(id).map(|e| e.tag.as_str()))
            .collect();
        assert_eq!(tags, ["feed", "link", "Title"]);
        assert_eq!(dom.text_content(Document::ROOT), "<b>");
        for bad in ["<a><b></a>", "<a>", "<a x=1/>", "<a/><b/>", "<a>&nbsp;</a>"] {
            let dom = parse_xml(bad).unwrap();
            let root = dom.child_element(Document::ROOT, "parsererror");
            assert!(root.is_some(), "{bad}");
        }
    }

    #[test]
    fn default_namespaces_are_inherited() {
        for (uri, namespace) in [
            ("http://www.w3.org/2000/svg", Namespace::Svg),
            ("http://www.w3.org/1999/xhtml", Namespace::Html),
        ] {
            let dom = parse_xml(&alloc::format!("<a xmlns='{uri}'><b/></a>")).unwrap();
            for id in dom.descendants(Document::ROOT) {
                if let Some(e) = dom.element(id) {
                    assert_eq!(e.namespace, namespace, "{uri}");
                }
            }
        }
    }

    #[test]
    fn predefined_and_numeric_entities() {
        let dom = parse_xml("<a t='&quot;&#65;'>&lt;&gt;&amp;&apos;&#x42;</a>").unwrap();
        assert_eq!(dom.text_content(Document::ROOT), "<>&'B");
        let a = dom.child_element(Document::ROOT, "a").unwrap();
        assert_eq!(dom.element(a).unwrap().attr("t"), Some("\"A"));
    }

    #[test]
    fn not_well_formed() {
        for bad in [
            "<a x='1' x='2'/>",
            "<a>]]></a>",
            "<1a/>",
            "x<a/>",
            "<a/>x",
            "<a x='<'/>",
        ] {
            let dom = parse_xml(bad).unwrap();
            let root = dom.child_element(Document::ROOT, "parsererror");
            assert!(root.is_some(), "{bad}");
        }
    }
}
