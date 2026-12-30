//! Presentational HTML attributes as declarations.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use iron_dom::{Document, ElementData, Namespace, NodeId};

use crate::sheet::Declaration;

/// HTML length attribute (`width="80%"`, `width=120`) as CSS text.
fn html_length(value: &str) -> Option<String> {
    let v = value.trim();
    let digits = v.trim_end_matches('%').trim_end_matches("px");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(if v.ends_with('%') {
        format!("{digits}%")
    } else {
        format!("{digits}px")
    })
}

/// A length of a drawing, where a bare number is in pixels.
fn svg_length(value: &str) -> String {
    let value = value.trim();
    let bare = value.ends_with(|c: char| c.is_ascii_digit() || c == '.');
    format!("{value}{}", if bare { "px" } else { "" })
}

/// The nearest `<table>` ancestor of a cell or row.
fn table_of(doc: &Document, mut node: NodeId) -> Option<&ElementData> {
    for _ in 0..4 {
        node = doc.parent(node)?;
        let e = doc.element(node)?;
        if e.tag == "table" {
            return Some(e);
        }
    }
    None
}

/// The `<body>` an element is in.
fn body_of(doc: &Document, mut node: NodeId) -> Option<&ElementData> {
    loop {
        node = doc.parent(node)?;
        if let Some(e) = doc.element(node)
            && e.tag == "body"
        {
            return Some(e);
        }
    }
}

/// Declarations equivalent to an element's presentational attributes.
pub(crate) fn presentational_hints(doc: &Document, node: NodeId) -> Vec<Declaration> {
    let mut out = Vec::new();
    let Some(e) = doc.element(node) else {
        return out;
    };
    let mut push = |name: &str, value: String| {
        out.push(Declaration {
            name: String::from(name),
            value,
            important: false,
        })
    };
    let tag = e.tag.as_str();
    if e.namespace == Namespace::Svg {
        for name in ["fill", "stroke", "color", "display"] {
            if let Some(value) = e.attr(name) {
                push(name, String::from(value));
            }
        }
        for name in ["width", "height"] {
            if let Some(value) = e.attr(name).filter(|_| tag == "svg") {
                push(name, svg_length(value));
            }
        }
        return out;
    }
    if let Some(c) = e.attr("bgcolor") {
        push("background-color", String::from(c));
    }
    if matches!(tag, "body" | "font")
        && let Some(c) = e.attr(if tag == "body" { "text" } else { "color" })
    {
        push("color", String::from(c));
    }
    if matches!(tag, "table" | "td" | "th" | "col" | "hr" | "img" | "iframe")
        && let Some(w) = e.attr("width").and_then(html_length)
    {
        push("width", w);
    }
    if matches!(tag, "td" | "th" | "tr" | "img")
        && let Some(h) = e.attr("height").and_then(html_length)
    {
        push("height", h);
    }
    if matches!(tag, "ol" | "ul" | "li")
        && let Some(kind) = e.attr("type")
    {
        let kind = match kind {
            "1" => "decimal",
            "a" => "lower-alpha",
            "A" => "upper-alpha",
            "i" => "lower-roman",
            "I" => "upper-roman",
            other => other,
        };
        push("list-style-type", kind.to_ascii_lowercase());
    }
    // A rule narrower than the page is centred unless it says otherwise.
    if tag == "hr" && e.attr("width").is_some() {
        let (left, right) = match e.attr("align").map(str::to_ascii_lowercase).as_deref() {
            Some("left") => ("0", "auto"),
            Some("right") => ("auto", "0"),
            _ => ("auto", "auto"),
        };
        push("margin-left", String::from(left));
        push("margin-right", String::from(right));
    }
    if tag == "a"
        && e.attr("href").is_some()
        && let Some(c) = body_of(doc, node).and_then(|body| body.attr("link"))
    {
        push("color", String::from(c));
    }
    match (tag, e.attr("align").map(str::to_ascii_lowercase).as_deref()) {
        ("table", Some("center")) => {
            push("margin-left", String::from("auto"));
            push("margin-right", String::from("auto"));
        }
        ("td" | "th" | "tr" | "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6", Some(a))
            if matches!(a, "left" | "center" | "right") =>
        {
            push("text-align", String::from(a));
        }
        _ => {}
    }
    if matches!(tag, "td" | "th" | "tr")
        && let Some(v) = e.attr("valign")
    {
        push("vertical-align", v.to_ascii_lowercase());
    }
    if tag == "table" {
        if doc.quirks {
            // Quirks mode: tables start a new text-align (like other browsers).
            push("text-align", String::from("left"));
        }
        if let Some(sp) = e.attr("cellspacing").and_then(html_length) {
            push("border-spacing", sp);
        }
        if let Some(b) = e
            .attr("border")
            .and_then(html_length)
            .filter(|b| b != "0px")
        {
            push("border", format!("{b} solid #808080"));
        }
    }
    if matches!(tag, "td" | "th")
        && let Some(table) = table_of(doc, node)
    {
        if let Some(p) = table.attr("cellpadding").and_then(html_length) {
            push("padding", p);
        }
        if table
            .attr("border")
            .and_then(html_length)
            .is_some_and(|b| b != "0px")
        {
            push("border", String::from("1px solid #808080"));
        }
    }
    out
}
