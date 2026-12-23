//! The tree construction of the HTML standard: insertion modes, implied and
//! misnested tags, tables, templates, SVG and MathML.
//!
//! Section names in the comments are those of the standard, "13.2.6 Tree
//! construction".

use crate::foreign;
use crate::tokenizer::{Token, Tokenizer};
use crate::{MAX_DEPTH, MAX_NODES, ParseError, is_void};
use alloc::string::String;
use alloc::vec::Vec;
use iron_dom::{
    Attribute, Document, ElementData, Namespace as Ns, NodeId, NodeKind, SHADOW, TEMPLATE_CONTENT,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    InHeadNoscript,
    AfterHead,
    InBody,
    /// Inside an element that holds only text.
    Text,
    InTable,
    InCaption,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InTemplate,
    AfterBody,
    InFrameset,
    AfterFrameset,
    AfterAfterBody,
    AfterAfterFrameset,
}

/// An element of the stack of open elements.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Open {
    id: NodeId,
    ns: Ns,
    /// Where its children go: itself, but for a `<template>` its content.
    inside: NodeId,
}

/// Whether a token is finished or goes to the rules of the new mode.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Done,
    Again,
}
use Step::{Again, Done};

/// Where a node goes: under a parent, before one of its children or last.
type Place = (NodeId, Option<NodeId>);

const TABLE_PARTS: &[&str] = &["table", "tbody", "tfoot", "thead", "tr"];
const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];
/// Elements an end tag may leave open.
const IMPLIED: &[&str] = &[
    "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc",
];
/// The scope of an element ends at these.
const SCOPE: &[&str] = &[
    "applet", "caption", "html", "table", "td", "th", "marquee", "object", "select", "template",
];
/// Elements that go in the head wherever they come.
const METADATA: &[&str] = &[
    "base", "basefont", "bgsound", "link", "meta", "noframes", "script", "style", "template",
    "title",
];
/// Blocks: they close an open `<p>`, and their end tags close what is inside.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "header",
    "hgroup",
    "main",
    "menu",
    "nav",
    "ol",
    "search",
    "section",
    "summary",
    "ul",
];
const FORMATTING: &[&str] = &[
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u",
];
/// "Special" elements that are in none of the lists above.
const SPECIAL: &[&str] = &[
    "applet",
    "area",
    "body",
    "br",
    "button",
    "caption",
    "col",
    "colgroup",
    "dd",
    "dt",
    "embed",
    "form",
    "frame",
    "frameset",
    "head",
    "hr",
    "html",
    "iframe",
    "img",
    "input",
    "keygen",
    "li",
    "listing",
    "marquee",
    "noembed",
    "noscript",
    "object",
    "p",
    "param",
    "plaintext",
    "pre",
    "select",
    "source",
    "table",
    "tbody",
    "td",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "tr",
    "track",
    "wbr",
    "xmp",
];

struct Builder {
    doc: Document,
    mode: Mode,
    /// Where [`Mode::Text`] goes back to.
    original: Mode,
    templates: Vec<Mode>,
    stack: Vec<Open>,
    /// The active formatting elements; `None` is a marker.
    formatting: Vec<Option<Open>>,
    head: Option<NodeId>,
    form: Option<NodeId>,
    /// The element whose content is parsed, when it is not a whole document.
    context: Option<(String, Ns)>,
    scripting: bool,
    /// Declarative shadow roots work only in documents.
    shadows: bool,
    /// A `<frameset>` may still replace the body.
    frameset_ok: bool,
    /// What a table does not accept goes before it.
    foster: bool,
    /// The text of a table waits until it is known whether it is all spaces.
    table_text: String,
    /// `<pre>` and `<textarea>` drop a line break right after their tag.
    skip_newline: bool,
    nodes: usize,
}

/// Parses a whole document.
pub(crate) fn document(html: &str, scripting: bool) -> Result<Document, ParseError> {
    let mut b = Builder::new(scripting);
    b.shadows = scripting;
    b.run(html)?;
    Ok(b.doc)
}

/// Parses what goes inside a `context` element.
pub(crate) fn fragment(
    html: &str,
    context: &str,
    ns: Ns,
    in_form: bool,
) -> Result<Document, ParseError> {
    let mut b = Builder::new(true);
    let root = b.doc.append_element(Document::ROOT, "html", Vec::new());
    b.stack.push(Open {
        id: root,
        ns: Ns::Html,
        inside: root,
    });
    if context == "template" {
        b.templates.push(Mode::InTemplate);
    }
    b.form = in_form.then_some(root);
    b.context = Some((String::from(context), ns));
    b.reset_mode();
    b.run(html)?;
    Ok(b.doc)
}

impl Builder {
    fn new(scripting: bool) -> Self {
        Self {
            doc: Document::new(),
            mode: Mode::Initial,
            original: Mode::Initial,
            templates: Vec::new(),
            stack: Vec::new(),
            formatting: Vec::new(),
            head: None,
            form: None,
            context: None,
            scripting,
            shadows: false,
            frameset_ok: true,
            foster: false,
            table_text: String::new(),
            skip_newline: false,
            nodes: 0,
        }
    }

    fn run(&mut self, html: &str) -> Result<(), ParseError> {
        let mut tokens = Tokenizer::new(html);
        tokens.scripting = self.scripting;
        if let Some((name, Ns::Html)) = &self.context {
            tokens.enter_whole(name);
        }
        loop {
            tokens.foreign = self.is_foreign(None);
            let Some(mut token) = tokens.next() else {
                break;
            };
            if core::mem::take(&mut self.skip_newline)
                && let Token::Text(text) = &mut token
                && text.starts_with('\n')
            {
                text.remove(0);
            }
            if matches!(&token, Token::Text(text) if text.is_empty()) {
                continue;
            }
            if !matches!(token, Token::Text(_)) {
                self.flush_table_text();
            }
            self.dispatch(&mut token)?;
            if self.nodes > MAX_NODES {
                return Err(ParseError::TooManyNodes { max: MAX_NODES });
            }
        }
        self.flush_table_text();
        self.finish()
    }

    /// The end of the document: whatever is missing of `<html>`, `<head>` and
    /// `<body>` appears.
    fn finish(&mut self) -> Result<(), ParseError> {
        if self
            .context
            .as_ref()
            .is_some_and(|(name, _)| name != "html")
        {
            return Ok(());
        }
        while self.on_stack("template") && !self.templates.is_empty() {
            self.close_template();
        }
        if self.mode == Mode::Text {
            self.stack.pop();
            self.mode = self.original;
        }
        while matches!(
            self.mode,
            Mode::Initial
                | Mode::BeforeHtml
                | Mode::BeforeHead
                | Mode::InHead
                | Mode::InHeadNoscript
                | Mode::AfterHead
        ) {
            // An end tag that every one of these modes hands on.
            self.before_body(&mut Token::EndTag {
                name: String::from("br"),
            })?;
        }
        Ok(())
    }

    // ------------------------------------------------ the open elements

    /// Namespace and name of an open element.
    fn name(&self, open: Open) -> (Ns, &str) {
        let tag = self.doc.element(open.id).map_or("", |e| e.tag.as_str());
        // A declarative shadow root is still a `<template>` to the parser.
        (open.ns, if tag == SHADOW { "template" } else { tag })
    }

    fn is(&self, open: Open, names: &[&str]) -> bool {
        let (ns, name) = self.name(open);
        ns == Ns::Html && names.contains(&name)
    }

    fn current(&self) -> Option<Open> {
        self.stack.last().copied()
    }

    fn current_is(&self, names: &[&str]) -> bool {
        self.current().is_some_and(|open| self.is(open, names))
    }

    fn on_stack(&self, name: &str) -> bool {
        self.stack.iter().any(|&open| self.is(open, &[name]))
    }

    /// Whether one of `names` is open and nothing that ends its scope is
    /// inside it: [`SCOPE`] and `more`.
    fn in_scope_with(&self, names: &[&str], more: &[&str]) -> bool {
        for &open in self.stack.iter().rev() {
            if self.is(open, names) {
                return true;
            }
            if self.is(open, SCOPE) || self.is(open, more) || foreign::ends_scope(self.name(open)) {
                return false;
            }
        }
        false
    }

    fn in_scope(&self, names: &[&str]) -> bool {
        self.in_scope_with(names, &[])
    }

    fn in_button_scope(&self, name: &str) -> bool {
        self.in_scope_with(&[name], &["button"])
    }

    fn in_table_scope(&self, names: &[&str]) -> bool {
        for &open in self.stack.iter().rev() {
            if self.is(open, names) {
                return true;
            }
            if self.is(open, &["html", "table", "template"]) {
                return false;
            }
        }
        false
    }

    /// Closes elements up to and including one of `names`.
    fn pop_until(&mut self, names: &[&str]) {
        while self.stack.len() > 1 {
            let Some(open) = self.stack.pop() else { break };
            if self.is(open, names) {
                break;
            }
        }
    }

    /// Closes elements until the current one is one of `names`.
    fn clear_to(&mut self, names: &[&str]) {
        while self.stack.len() > 1 && !self.current_is(names) {
            self.stack.pop();
        }
    }

    fn close_implied(&mut self, except: &str) {
        while self
            .current()
            .is_some_and(|open| self.is(open, IMPLIED) && !self.is(open, &[except]))
        {
            self.stack.pop();
        }
    }

    fn close_p(&mut self) {
        if self.in_button_scope("p") {
            self.close_implied("p");
            self.pop_until(&["p"]);
        }
    }

    fn is_special(&self, open: Open) -> bool {
        match self.name(open) {
            (Ns::Html, name) => [SPECIAL, BLOCKS, HEADINGS, METADATA]
                .iter()
                .any(|list| list.contains(&name)),
            other => foreign::ends_scope(other),
        }
    }

    // ---------------------------------------------------- insertion

    /// "Appropriate place for inserting a node".
    fn place(&self, target: Open) -> Place {
        if !self.foster || !self.is(target, TABLE_PARTS) {
            return (target.inside, None);
        }
        let last = |name: &str| self.stack.iter().rposition(|&open| self.is(open, &[name]));
        let (template, table) = (last("template"), last("table"));
        match (template, table) {
            (Some(template), table) if table.is_none_or(|table| template > table) => {
                (self.stack[template].inside, None)
            }
            (_, Some(table)) => {
                let id = self.stack[table].id;
                match self.doc.parent(id) {
                    Some(parent) => (parent, Some(id)),
                    None => (self.stack[table.saturating_sub(1)].inside, None),
                }
            }
            _ => (self.stack[0].inside, None),
        }
    }

    fn here(&self) -> Place {
        self.current()
            .map_or((Document::ROOT, None), |open| self.place(open))
    }

    fn put(&mut self, kind: NodeKind, (parent, before): Place) -> NodeId {
        self.nodes += 1;
        match before {
            None => self.doc.append(parent, kind),
            Some(_) => {
                let id = self.doc.create_detached(kind);
                self.doc.insert_before(parent, id, before);
                id
            }
        }
    }

    fn put_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let (parent, before) = self.here();
        let siblings = self.doc.children(parent);
        let last = match before {
            None => siblings.last().copied(),
            Some(before) => siblings
                .iter()
                .position(|&id| id == before)
                .and_then(|at| at.checked_sub(1))
                .map(|at| siblings[at]),
        };
        if let Some(last) = last
            && let NodeKind::Text(old) = &mut self.doc.node_mut(last).kind
        {
            old.push_str(text);
            return;
        }
        self.put(NodeKind::Text(String::from(text)), (parent, before));
    }

    fn comment(&mut self, token: &mut Token, place: Place) {
        if let Token::Comment(text) = token {
            let text = core::mem::take(text);
            self.put(NodeKind::Comment(text), place);
        }
    }

    /// Adds an element at the current place and opens it.
    fn insert_as(&mut self, name: &str, attributes: Vec<Attribute>, ns: Ns) -> Open {
        // Deeper elements become siblings of the deepest one.
        if self.stack.len() >= MAX_DEPTH {
            self.stack.pop();
        }
        let place = self.here();
        let id = self.put(
            NodeKind::Element(ElementData {
                tag: String::from(name),
                attributes,
                namespace: ns,
            }),
            place,
        );
        let open = Open { id, ns, inside: id };
        self.stack.push(open);
        open
    }

    fn insert(&mut self, name: &str, attributes: Vec<Attribute>) -> Open {
        self.insert_as(name, attributes, Ns::Html)
    }

    /// Inserts the element of a start tag.
    fn insert_token(&mut self, token: &mut Token) -> Open {
        let Token::StartTag {
            name, attributes, ..
        } = token
        else {
            unreachable!("only start tags become elements")
        };
        let attributes = core::mem::take(attributes);
        self.insert(name, attributes)
    }

    fn insert_text_element(&mut self, token: &mut Token) {
        self.insert_token(token);
        self.original = self.mode;
        self.mode = Mode::Text;
    }

    fn insert_foreign(&mut self, token: &mut Token, ns: Ns) {
        let Token::StartTag {
            name,
            attributes,
            self_closing,
        } = token
        else {
            return;
        };
        let mut attributes = core::mem::take(attributes);
        for attribute in &mut attributes {
            foreign::fix_attribute(&mut attribute.name, ns);
        }
        let name = if ns == Ns::Svg {
            foreign::svg_tag(name)
        } else {
            name
        };
        self.insert_as(name, attributes, ns);
        if *self_closing {
            self.stack.pop();
        }
    }

    /// Adds the attributes of a repeated `<html>` or `<body>`.
    fn merge(&mut self, target: NodeId, token: &mut Token) {
        if let Token::StartTag { attributes, .. } = token {
            let mut missing = core::mem::take(attributes);
            missing.retain(|a| {
                self.doc
                    .element(target)
                    .is_some_and(|e| e.attr(&a.name).is_none())
            });
            self.doc.add_attributes(target, missing);
        }
    }

    // -------------------------------------------- active formatting elements

    fn remember(&mut self, open: Open) {
        // No more than three equal ones after the last marker.
        let equal: Vec<usize> = self
            .formatting
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, entry)| entry.is_some())
            .filter(|(_, entry)| {
                entry.is_some_and(|entry| {
                    let (a, b) = (self.doc.element(entry.id), self.doc.element(open.id));
                    a.zip(b).is_some_and(|(a, b)| {
                        a.tag == b.tag
                            && a.attributes.len() == b.attributes.len()
                            && a.attributes.iter().all(|x| b.attributes.contains(x))
                    })
                })
            })
            .map(|(at, _)| at)
            .collect();
        if let Some(&oldest) = equal.get(2) {
            self.formatting.remove(oldest);
        }
        self.formatting.push(Some(open));
    }

    fn clear_to_marker(&mut self) {
        while let Some(Some(_)) = self.formatting.pop() {}
    }

    /// Opens again the formatting elements that a block closed.
    fn reconstruct(&mut self) {
        let is_open = |b: &Self, at: usize| b.formatting[at].is_none_or(|e| b.stack.contains(&e));
        let Some(last) = self.formatting.len().checked_sub(1) else {
            return;
        };
        if is_open(self, last) {
            return;
        }
        let mut at = last;
        while at > 0 && !is_open(self, at - 1) {
            at -= 1;
        }
        for at in at..=last {
            let Some(entry) = self.formatting[at] else {
                continue;
            };
            let copy = self.doc.element(entry.id).cloned();
            if let Some(copy) = copy {
                self.formatting[at] = Some(self.insert(&copy.tag, copy.attributes));
            }
        }
    }

    /// The last formatting element called `name` after the last marker.
    fn formatting_element(&self, name: &str) -> Option<Open> {
        self.formatting
            .iter()
            .rev()
            .map_while(|entry| *entry)
            .find(|&open| self.is(open, &[name]))
    }

    fn forget(&mut self, open: Open) {
        self.formatting.retain(|entry| *entry != Some(open));
    }

    /// "The adoption agency algorithm": `<b><p></b></p>` and the like.
    fn adopt(&mut self, name: &str) {
        if let Some(open) = self.current()
            && self.is(open, &[name])
            && !self.formatting.contains(&Some(open))
        {
            self.stack.pop();
            return;
        }
        for _ in 0..8 {
            let Some(formatting) = self.formatting_element(name) else {
                return self.close_any(name);
            };
            let Some(at) = self.stack.iter().position(|&open| open == formatting) else {
                return self.forget(formatting);
            };
            if !self.in_scope(&[name]) {
                return;
            }
            let furthest = (at + 1..self.stack.len()).find(|&i| self.is_special(self.stack[i]));
            let Some(furthest_at) = furthest else {
                self.stack.truncate(at);
                return self.forget(formatting);
            };
            let furthest = self.stack[furthest_at];
            let ancestor = self.stack[at.saturating_sub(1)];
            let position =
                |b: &Self, open: Open| b.formatting.iter().position(|e| *e == Some(open));
            let mut bookmark = position(self, formatting).unwrap_or(0);
            let mut last = furthest;
            let mut node_at = furthest_at;
            let mut inner = 0;
            loop {
                inner += 1;
                node_at -= 1;
                if node_at <= at {
                    break;
                }
                let node = self.stack[node_at];
                let mut listed = position(self, node);
                if inner > 3
                    && let Some(i) = listed.take()
                {
                    self.formatting.remove(i);
                    bookmark -= usize::from(i < bookmark);
                }
                let Some(listed) = listed else {
                    self.stack.remove(node_at);
                    continue;
                };
                let Some(copy) = self.copy(node) else { break };
                self.formatting[listed] = Some(copy);
                self.stack[node_at] = copy;
                if last == furthest {
                    bookmark = listed + 1;
                }
                self.doc.insert(copy.id, last.id);
                last = copy;
            }
            let (parent, before) = self.foster_place(ancestor);
            self.doc.insert_before(parent, last.id, before);
            let Some(copy) = self.copy(formatting) else {
                return;
            };
            for child in self.doc.children(furthest.inside).to_vec() {
                self.doc.insert(copy.id, child);
            }
            self.doc.insert(furthest.inside, copy.id);
            if let Some(i) = position(self, formatting) {
                self.formatting.remove(i);
                bookmark -= usize::from(i < bookmark);
            }
            let bookmark = bookmark.min(self.formatting.len());
            self.formatting.insert(bookmark, Some(copy));
            self.stack.retain(|&open| open != formatting);
            let below = self.stack.iter().position(|&open| open == furthest);
            self.stack
                .insert(below.map_or(self.stack.len(), |i| i + 1), copy);
        }
    }

    /// The place inside `target`, or before the table when it is part of one.
    fn foster_place(&mut self, target: Open) -> Place {
        let before = core::mem::replace(&mut self.foster, true);
        let place = self.place(target);
        self.foster = before;
        place
    }

    /// A new element like `open`, not in the tree yet.
    fn copy(&mut self, open: Open) -> Option<Open> {
        let copy = self.doc.element(open.id)?.clone();
        self.nodes += 1;
        let id = self.doc.create_detached(NodeKind::Element(copy));
        Some(Open {
            id,
            ns: open.ns,
            inside: id,
        })
    }

    /// "Any other end tag" of the body.
    fn close_any(&mut self, name: &str) {
        for at in (1..self.stack.len()).rev() {
            if self.is(self.stack[at], &[name]) {
                self.stack.truncate(at);
                return;
            }
            if self.is_special(self.stack[at]) {
                return;
            }
        }
    }

    // ------------------------------------------------------- the rules

    /// Whether a token follows the rules of SVG and MathML; without one, the
    /// answer for a start tag.
    fn is_foreign(&self, token: Option<&Token>) -> bool {
        let Some(open) = self.current() else {
            return false;
        };
        let inner = (self.stack.len() == 1)
            .then_some(self.context.as_ref())
            .flatten();
        let (ns, name) = match inner {
            Some((name, ns)) => (*ns, name.as_str()),
            None => self.name(open),
        };
        if ns == Ns::Html {
            return false;
        }
        let html_inside = foreign::holds_html(ns, name) || {
            name == "annotation-xml"
                && self.doc.element(open.id).is_some_and(|e| {
                    e.attr("encoding").is_some_and(|v| {
                        v.eq_ignore_ascii_case("text/html")
                            || v.eq_ignore_ascii_case("application/xhtml+xml")
                    })
                })
        };
        let math_text = ns == Ns::MathMl && matches!(name, "mi" | "mo" | "mn" | "ms" | "mtext");
        match token {
            None => !(html_inside || math_text),
            Some(Token::Text(_)) => !(html_inside || math_text),
            Some(Token::StartTag { name: tag, .. }) => {
                let html = html_inside
                    || (math_text && !matches!(tag.as_str(), "mglyph" | "malignmark"))
                    || (name == "annotation-xml" && tag == "svg");
                !html
            }
            Some(_) => true,
        }
    }

    fn dispatch(&mut self, token: &mut Token) -> Result<(), ParseError> {
        // Each step moves to another mode; the limit only guards the loop.
        for _ in 0..64 {
            let step = if self.is_foreign(Some(token)) {
                self.foreign_content(token)?
            } else {
                self.step(self.mode, token)?
            };
            if step == Done {
                break;
            }
        }
        Ok(())
    }

    fn step(&mut self, mode: Mode, token: &mut Token) -> Result<Step, ParseError> {
        match mode {
            Mode::Initial
            | Mode::BeforeHtml
            | Mode::BeforeHead
            | Mode::InHead
            | Mode::InHeadNoscript
            | Mode::AfterHead => self.before_body(token),
            Mode::InBody => self.in_body(token),
            Mode::Text => Ok(self.in_text(token)),
            Mode::InTable => self.in_table(token),
            Mode::InCaption => self.in_caption(token),
            Mode::InColumnGroup => self.in_column_group(token),
            Mode::InTableBody => self.in_table_body(token),
            Mode::InRow => self.in_row(token),
            Mode::InCell => self.in_cell(token),
            Mode::InTemplate => self.in_template(token),
            Mode::AfterBody | Mode::AfterAfterBody => self.after_body(token),
            Mode::InFrameset | Mode::AfterFrameset | Mode::AfterAfterFrameset => self.frames(token),
        }
    }

    /// From the start of the document to its body.
    fn before_body(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        // Spaces at the start: dropped, or kept once the head is open.
        if let Token::Text(text) = token {
            let end = text
                .find(|c: char| !c.is_ascii_whitespace())
                .unwrap_or(text.len());
            if end > 0 {
                let rest = text.split_off(end);
                let spaces = core::mem::replace(text, rest);
                if matches!(
                    self.mode,
                    Mode::InHead | Mode::InHeadNoscript | Mode::AfterHead
                ) {
                    self.put_text(&spaces);
                }
            }
            if text.is_empty() {
                return Ok(Done);
            }
        }
        if let Token::Comment(_) = token {
            let place = match self.mode {
                Mode::Initial | Mode::BeforeHtml => (Document::ROOT, None),
                _ => self.here(),
            };
            self.comment(token, place);
            return Ok(Done);
        }
        let html_tag = matches!(token, Token::StartTag { name, .. } if name == "html");
        match self.mode {
            Mode::Initial => {
                self.mode = Mode::BeforeHtml;
                let Token::Doctype {
                    name,
                    public,
                    system,
                } = token
                else {
                    self.doc.quirks = true;
                    return Ok(Again);
                };
                self.doc.quirks = is_quirks(name, public.as_deref(), system.as_deref());
                let doctype = NodeKind::Doctype {
                    name: core::mem::take(name),
                    public: public.take().unwrap_or_default(),
                    system: system.take().unwrap_or_default(),
                };
                self.put(doctype, (Document::ROOT, None));
                return Ok(Done);
            }
            Mode::BeforeHtml => {
                if html_tag {
                    self.insert_token(token);
                    self.mode = Mode::BeforeHead;
                    return Ok(Done);
                }
                if is_stray_end(token) {
                    return Ok(Done);
                }
                self.insert("html", Vec::new());
                self.mode = Mode::BeforeHead;
                return Ok(Again);
            }
            _ => {}
        }
        if html_tag {
            return self.in_body(token);
        }
        if let Token::Doctype { .. } = token {
            return Ok(Done);
        }
        match self.mode {
            Mode::BeforeHead => {
                let head_tag = matches!(token, Token::StartTag { name, .. } if name == "head");
                if is_stray_end(token) {
                    return Ok(Done);
                }
                let head = if head_tag {
                    self.insert_token(token)
                } else {
                    self.insert("head", Vec::new())
                };
                self.head = Some(head.id);
                self.mode = Mode::InHead;
                Ok(if head_tag { Done } else { Again })
            }
            Mode::InHead => self.in_head(token),
            Mode::InHeadNoscript => {
                match token {
                    Token::EndTag { name } if name == "noscript" => {
                        self.stack.pop();
                        self.mode = Mode::InHead;
                        return Ok(Done);
                    }
                    Token::EndTag { name } if name != "br" => return Ok(Done),
                    Token::StartTag { name, .. } => match name.as_str() {
                        "basefont" | "bgsound" | "link" | "meta" | "noframes" | "style" => {
                            return self.in_head(token);
                        }
                        "head" | "noscript" => return Ok(Done),
                        _ => {}
                    },
                    _ => {}
                }
                self.stack.pop();
                self.mode = Mode::InHead;
                Ok(Again)
            }
            _ => self.after_head(token),
        }
    }

    fn after_head(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        match token {
            Token::StartTag { name, .. } => match name.as_str() {
                "body" => {
                    self.insert_token(token);
                    self.frameset_ok = false;
                    self.mode = Mode::InBody;
                    return Ok(Done);
                }
                "frameset" => {
                    self.insert_token(token);
                    self.mode = Mode::InFrameset;
                    return Ok(Done);
                }
                "head" => return Ok(Done),
                name if METADATA.contains(&name) => {
                    // Back into the head for this one.
                    let Some(id) = self.head else {
                        return Ok(Done);
                    };
                    let head = Open {
                        id,
                        ns: Ns::Html,
                        inside: id,
                    };
                    self.stack.push(head);
                    self.in_head(token)?;
                    self.stack.retain(|&open| open != head);
                    return Ok(Done);
                }
                _ => {}
            },
            Token::EndTag { name } if name == "template" => return self.in_head(token),
            Token::EndTag { name } if name == "head" || is_stray_end(token) => return Ok(Done),
            _ => {}
        }
        self.insert("body", Vec::new());
        self.mode = Mode::InBody;
        Ok(Again)
    }

    fn in_head(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        match token {
            Token::StartTag {
                name, attributes, ..
            } => match name.as_str() {
                "base" | "basefont" | "bgsound" | "link" | "meta" => {
                    self.insert_token(token);
                    self.stack.pop();
                    return Ok(Done);
                }
                "title" | "script" | "style" | "noframes" => {
                    self.insert_text_element(token);
                    return Ok(Done);
                }
                "noscript" if self.scripting => {
                    self.insert_text_element(token);
                    return Ok(Done);
                }
                "noscript" => {
                    self.insert_token(token);
                    self.mode = Mode::InHeadNoscript;
                    return Ok(Done);
                }
                "template" => {
                    let shadow = self.shadows
                        && attributes.iter().any(|a| a.name == "shadowrootmode")
                        && self.stack.len() > 1
                        && self.current().is_some_and(|host| {
                            self.doc.child_element(host.inside, SHADOW).is_none()
                        });
                    if shadow {
                        let attributes = core::mem::take(attributes);
                        self.insert(SHADOW, attributes);
                    } else {
                        let open = self.insert_token(token);
                        let inside = self
                            .doc
                            .append_element(open.id, TEMPLATE_CONTENT, Vec::new());
                        if let Some(last) = self.stack.last_mut() {
                            last.inside = inside;
                        }
                    }
                    self.formatting.push(None);
                    self.frameset_ok = false;
                    self.mode = Mode::InTemplate;
                    self.templates.push(Mode::InTemplate);
                    return Ok(Done);
                }
                "head" => return Ok(Done),
                _ => {}
            },
            Token::EndTag { name } => match name.as_str() {
                "head" => {
                    self.stack.pop();
                    self.mode = Mode::AfterHead;
                    return Ok(Done);
                }
                "template" => {
                    if self.on_stack("template") {
                        self.close_template();
                    }
                    return Ok(Done);
                }
                "body" | "html" | "br" => {}
                _ => return Ok(Done),
            },
            Token::Doctype { .. } => return Ok(Done),
            _ => {}
        }
        self.stack.pop();
        self.mode = Mode::AfterHead;
        Ok(Again)
    }

    fn close_template(&mut self) {
        self.pop_until(&["template"]);
        self.clear_to_marker();
        self.templates.pop();
        self.reset_mode();
    }

    /// "Reset the insertion mode appropriately".
    fn reset_mode(&mut self) {
        for at in (0..self.stack.len()).rev() {
            let last = at == 0;
            let (ns, name) = match (&self.context, last) {
                (Some((name, ns)), true) => (*ns, name.as_str()),
                _ => self.name(self.stack[at]),
            };
            if ns != Ns::Html && !last {
                continue;
            }
            self.mode = match name {
                "td" | "th" if !last => Mode::InCell,
                "tr" => Mode::InRow,
                "tbody" | "thead" | "tfoot" => Mode::InTableBody,
                "caption" => Mode::InCaption,
                "colgroup" => Mode::InColumnGroup,
                "table" => Mode::InTable,
                "template" => self.templates.last().copied().unwrap_or(Mode::InBody),
                "head" if !last => Mode::InHead,
                "body" => Mode::InBody,
                "frameset" => Mode::InFrameset,
                "html" if self.head.is_none() => Mode::BeforeHead,
                "html" => Mode::AfterHead,
                _ if last => Mode::InBody,
                _ => continue,
            };
            return;
        }
    }

    fn in_text(&mut self, token: &mut Token) -> Step {
        match token {
            Token::Text(text) => {
                self.put_text(text);
                Done
            }
            // Its end tag; anything else comes after the end of the text.
            Token::EndTag { .. } => {
                self.stack.pop();
                self.mode = self.original;
                Done
            }
            _ => {
                self.stack.pop();
                self.mode = self.original;
                Again
            }
        }
    }

    fn in_body(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        match token {
            Token::Text(text) => {
                text.retain(|c| c != '\0');
                if text.is_empty() {
                    return Ok(Done);
                }
                self.reconstruct();
                self.put_text(text);
                if text.contains(|c: char| !c.is_ascii_whitespace()) {
                    self.frameset_ok = false;
                }
                Ok(Done)
            }
            Token::Comment(_) => {
                let place = self.here();
                self.comment(token, place);
                Ok(Done)
            }
            Token::Doctype { .. } => Ok(Done),
            Token::StartTag { .. } => self.body_start(token),
            Token::EndTag { name } => {
                let name = core::mem::take(name);
                self.body_end(&name, token)
            }
        }
    }

    fn body_start(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        let Token::StartTag {
            name, attributes, ..
        } = token
        else {
            return Ok(Done);
        };
        match name.as_str() {
            "html" => {
                if !self.on_stack("template")
                    && let Some(html) = self.stack.first().copied()
                {
                    self.merge(html.id, token);
                }
            }
            name if METADATA.contains(&name) => return self.in_head(token),
            "body" => {
                if let Some(&body) = self.stack.get(1)
                    && self.is(body, &["body"])
                    && !self.on_stack("template")
                {
                    self.frameset_ok = false;
                    self.merge(body.id, token);
                }
            }
            "frameset" => {
                if self.frameset_ok
                    && let Some(&body) = self.stack.get(1)
                    && self.is(body, &["body"])
                {
                    self.doc.detach(body.id);
                    self.stack.truncate(1);
                    self.insert_token(token);
                    self.mode = Mode::InFrameset;
                }
            }
            name if BLOCKS.contains(&name) || name == "p" => {
                self.close_p();
                self.insert_token(token);
            }
            name if HEADINGS.contains(&name) => {
                self.close_p();
                if self.current_is(HEADINGS) {
                    self.stack.pop();
                }
                self.insert_token(token);
            }
            "pre" | "listing" => {
                self.close_p();
                self.insert_token(token);
                self.skip_newline = true;
                self.frameset_ok = false;
            }
            "form" => {
                let in_template = self.on_stack("template");
                if self.form.is_none() || in_template {
                    self.close_p();
                    let form = self.insert_token(token);
                    if !in_template {
                        self.form = Some(form.id);
                    }
                }
            }
            "li" | "dd" | "dt" => {
                self.frameset_ok = false;
                let siblings: &[&str] = if name == "li" { &["li"] } else { &["dd", "dt"] };
                for at in (0..self.stack.len()).rev() {
                    let open = self.stack[at];
                    if let Some(tag) = siblings.iter().find(|tag| self.is(open, &[tag])) {
                        self.close_implied(tag);
                        self.pop_until(&[tag]);
                        break;
                    }
                    if self.is_special(open) && !self.is(open, &["address", "div", "p"]) {
                        break;
                    }
                }
                self.close_p();
                self.insert_token(token);
            }
            "plaintext" => {
                self.close_p();
                self.insert_token(token);
            }
            "button" => {
                if self.in_scope(&["button"]) {
                    self.close_implied("");
                    self.pop_until(&["button"]);
                }
                self.reconstruct();
                self.insert_token(token);
                self.frameset_ok = false;
            }
            name if FORMATTING.contains(&name) => {
                if name == "a"
                    && let Some(open) = self.formatting_element("a")
                {
                    self.adopt("a");
                    self.forget(open);
                    self.stack.retain(|&other| other != open);
                }
                self.reconstruct();
                if name == "nobr" && self.in_scope(&["nobr"]) {
                    self.adopt("nobr");
                    self.reconstruct();
                }
                let open = self.insert_token(token);
                self.remember(open);
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct();
                self.insert_token(token);
                self.formatting.push(None);
                self.frameset_ok = false;
            }
            "table" => {
                if !self.doc.quirks {
                    self.close_p();
                }
                self.insert_token(token);
                self.frameset_ok = false;
                self.mode = Mode::InTable;
            }
            "image" => {
                *name = String::from("img");
                return Ok(Again);
            }
            "input" => {
                if self.in_scope_with(&["select"], &[]) {
                    self.pop_until(&["select"]);
                }
                let hidden = attributes
                    .iter()
                    .any(|a| a.name == "type" && a.value.eq_ignore_ascii_case("hidden"));
                self.reconstruct();
                self.insert_token(token);
                self.stack.pop();
                self.frameset_ok &= hidden;
            }
            "param" | "source" | "track" => {
                self.insert_token(token);
                self.stack.pop();
            }
            "hr" => {
                self.close_p();
                if self.in_scope(&["select"]) {
                    self.close_implied("");
                }
                self.insert_token(token);
                self.stack.pop();
                self.frameset_ok = false;
            }
            "textarea" => {
                self.insert_text_element(token);
                self.skip_newline = true;
                self.frameset_ok = false;
            }
            "xmp" => {
                self.close_p();
                self.reconstruct();
                self.frameset_ok = false;
                self.insert_text_element(token);
            }
            "iframe" => {
                self.frameset_ok = false;
                self.insert_text_element(token);
            }
            "noembed" => self.insert_text_element(token),
            "noscript" if self.scripting => self.insert_text_element(token),
            "select" => {
                if self.in_scope(&["select"]) {
                    // `<select>` inside a `<select>` ends it.
                    self.pop_until(&["select"]);
                } else {
                    self.reconstruct();
                    self.insert_token(token);
                    self.frameset_ok = false;
                }
            }
            "option" | "optgroup" => {
                if self.in_scope(&["select"]) {
                    self.close_implied(if name == "option" { "optgroup" } else { "" });
                } else if self.current_is(&["option"]) {
                    self.stack.pop();
                }
                self.reconstruct();
                self.insert_token(token);
            }
            "rb" | "rtc" | "rp" | "rt" => {
                if self.in_scope(&["ruby"]) {
                    let keep = matches!(name.as_str(), "rp" | "rt");
                    self.close_implied(if keep { "rtc" } else { "" });
                }
                self.insert_token(token);
            }
            "svg" | "math" => {
                let ns = if name == "svg" { Ns::Svg } else { Ns::MathMl };
                self.reconstruct();
                self.insert_foreign(token, ns);
            }
            "caption" | "col" | "colgroup" | "frame" | "head" | "tbody" | "td" | "tfoot" | "th"
            | "thead" | "tr" => {}
            name => {
                let empty = is_void(name) || name == "keygen";
                self.reconstruct();
                self.insert_token(token);
                if empty {
                    self.stack.pop();
                    self.frameset_ok = false;
                }
            }
        }
        Ok(Done)
    }

    /// `token` is the end tag called `name`, for the rules of the head.
    fn body_end(&mut self, name: &str, token: &mut Token) -> Result<Step, ParseError> {
        match name {
            "template" => {
                if self.on_stack("template") {
                    self.close_template();
                }
            }
            "body" | "html" => {
                if self.in_scope(&["body"]) {
                    self.mode = Mode::AfterBody;
                    if name == "html" {
                        *token = Token::EndTag {
                            name: String::from(name),
                        };
                        return Ok(Again);
                    }
                }
            }
            "form" => {
                if self.on_stack("template") {
                    if self.in_scope(&["form"]) {
                        self.close_implied("");
                        self.pop_until(&["form"]);
                    }
                } else if let Some(form) = self.form.take()
                    && self.in_scope(&["form"])
                {
                    self.close_implied("");
                    self.stack.retain(|open| open.id != form);
                }
            }
            "p" => {
                if !self.in_button_scope("p") {
                    self.insert("p", Vec::new());
                }
                self.close_p();
            }
            "li" => {
                if self.in_scope_with(&["li"], &["ol", "ul"]) {
                    self.close_implied("li");
                    self.pop_until(&["li"]);
                }
            }
            "dd" | "dt" => {
                if self.in_scope(&[name]) {
                    self.close_implied(name);
                    self.pop_until(&[name]);
                }
            }
            name if HEADINGS.contains(&name) => {
                if self.in_scope(HEADINGS) {
                    self.close_implied("");
                    self.pop_until(HEADINGS);
                }
            }
            name if FORMATTING.contains(&name) => self.adopt(name),
            "applet" | "marquee" | "object" => {
                if self.in_scope(&[name]) {
                    self.close_implied("");
                    self.pop_until(&[name]);
                    self.clear_to_marker();
                }
            }
            "br" => {
                self.reconstruct();
                self.insert("br", Vec::new());
                self.stack.pop();
                self.frameset_ok = false;
            }
            // `<select>` is what its own scope ends at.
            "select" => {
                if self.in_scope(&["select"]) {
                    self.close_implied("");
                    self.pop_until(&["select"]);
                }
            }
            name if BLOCKS.contains(&name) || matches!(name, "button" | "listing" | "pre") => {
                if self.in_scope(&[name]) {
                    self.close_implied("");
                    self.pop_until(&[name]);
                }
            }
            name => self.close_any(name),
        }
        Ok(Done)
    }

    // ---------------------------------------------------------- tables

    fn flush_table_text(&mut self) {
        let text = core::mem::take(&mut self.table_text);
        if text.is_empty() {
            return;
        }
        if text.contains(|c: char| !c.is_ascii_whitespace()) {
            // Text does not go in a table: it goes before it.
            self.foster = true;
            self.reconstruct();
            self.put_text(&text);
            self.foster = false;
            self.frameset_ok = false;
        } else {
            self.put_text(&text);
        }
    }

    fn in_table(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        match token {
            Token::Text(text) => {
                if self.current_is(TABLE_PARTS) || self.current_is(&["template"]) {
                    self.table_text.extend(text.chars().filter(|&c| c != '\0'));
                    return Ok(Done);
                }
            }
            Token::Comment(_) | Token::Doctype { .. } => return self.in_body(token),
            Token::StartTag {
                name, attributes, ..
            } => {
                const CONTEXT: &[&str] = &["table", "template", "html"];
                match name.as_str() {
                    "caption" => {
                        self.clear_to(CONTEXT);
                        self.formatting.push(None);
                        self.insert_token(token);
                        self.mode = Mode::InCaption;
                        return Ok(Done);
                    }
                    "colgroup" => {
                        self.clear_to(CONTEXT);
                        self.insert_token(token);
                        self.mode = Mode::InColumnGroup;
                        return Ok(Done);
                    }
                    "col" => {
                        self.clear_to(CONTEXT);
                        self.insert("colgroup", Vec::new());
                        self.mode = Mode::InColumnGroup;
                        return Ok(Again);
                    }
                    "tbody" | "tfoot" | "thead" => {
                        self.clear_to(CONTEXT);
                        self.insert_token(token);
                        self.mode = Mode::InTableBody;
                        return Ok(Done);
                    }
                    "td" | "th" | "tr" => {
                        self.clear_to(CONTEXT);
                        self.insert("tbody", Vec::new());
                        self.mode = Mode::InTableBody;
                        return Ok(Again);
                    }
                    "table" => {
                        if !self.in_table_scope(&["table"]) {
                            return Ok(Done);
                        }
                        self.pop_until(&["table"]);
                        self.reset_mode();
                        return Ok(Again);
                    }
                    "style" | "script" | "template" => return self.in_head(token),
                    "input" => {
                        let hidden = attributes
                            .iter()
                            .any(|a| a.name == "type" && a.value.eq_ignore_ascii_case("hidden"));
                        if hidden {
                            self.insert_token(token);
                            self.stack.pop();
                            return Ok(Done);
                        }
                    }
                    "form" => {
                        if self.form.is_none() && !self.on_stack("template") {
                            let form = self.insert_token(token);
                            self.form = Some(form.id);
                            self.stack.pop();
                        }
                        return Ok(Done);
                    }
                    _ => {}
                }
            }
            Token::EndTag { name } => match name.as_str() {
                "table" => {
                    if self.in_table_scope(&["table"]) {
                        self.pop_until(&["table"]);
                        self.reset_mode();
                    }
                    return Ok(Done);
                }
                "body" | "caption" | "col" | "colgroup" | "html" | "tbody" | "td" | "tfoot"
                | "th" | "thead" | "tr" => return Ok(Done),
                "template" => return self.in_head(token),
                _ => {}
            },
        }
        self.foster = true;
        let step = self.in_body(token);
        self.foster = false;
        step
    }

    fn in_caption(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        let (closes, again) = match token {
            Token::EndTag { name } if name == "caption" => (true, false),
            Token::EndTag { name } if name == "table" => (true, true),
            Token::StartTag { name, .. } => {
                let part = name == "caption" || name == "col" || name == "colgroup";
                let part = part || is_section(name) || is_cell(name) || name == "tr";
                (part, part)
            }
            Token::EndTag { name }
                if is_section(name)
                    || is_cell(name)
                    || matches!(name.as_str(), "body" | "col" | "colgroup" | "html" | "tr") =>
            {
                return Ok(Done);
            }
            _ => (false, false),
        };
        if !closes {
            return self.in_body(token);
        }
        if !self.in_table_scope(&["caption"]) {
            return Ok(Done);
        }
        self.close_implied("");
        self.pop_until(&["caption"]);
        self.clear_to_marker();
        self.mode = Mode::InTable;
        Ok(if again { Again } else { Done })
    }

    fn in_column_group(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        match token {
            Token::Text(text) => {
                let end = text
                    .find(|c: char| !c.is_ascii_whitespace())
                    .unwrap_or(text.len());
                let rest = text.split_off(end);
                self.put_text(text);
                *text = rest;
                if text.is_empty() {
                    return Ok(Done);
                }
            }
            Token::Comment(_) | Token::Doctype { .. } => return self.in_body(token),
            Token::StartTag { name, .. } => match name.as_str() {
                "html" => return self.in_body(token),
                "col" => {
                    self.insert_token(token);
                    self.stack.pop();
                    return Ok(Done);
                }
                "template" => return self.in_head(token),
                _ => {}
            },
            Token::EndTag { name } => match name.as_str() {
                "colgroup" => {
                    if self.current_is(&["colgroup"]) {
                        self.stack.pop();
                        self.mode = Mode::InTable;
                    }
                    return Ok(Done);
                }
                "col" => return Ok(Done),
                "template" => return self.in_head(token),
                _ => {}
            },
        }
        if !self.current_is(&["colgroup"]) {
            return Ok(Done);
        }
        self.stack.pop();
        self.mode = Mode::InTable;
        Ok(Again)
    }

    fn in_table_body(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        const CONTEXT: &[&str] = &["tbody", "tfoot", "thead", "template", "html"];
        const SECTIONS: &[&str] = &["tbody", "tfoot", "thead"];
        match token {
            Token::StartTag { name, .. } if name == "tr" => {
                self.clear_to(CONTEXT);
                self.insert_token(token);
                self.mode = Mode::InRow;
                Ok(Done)
            }
            Token::StartTag { name, .. } if is_cell(name) => {
                self.clear_to(CONTEXT);
                self.insert("tr", Vec::new());
                self.mode = Mode::InRow;
                Ok(Again)
            }
            Token::EndTag { name } if is_section(name) => {
                if self.in_table_scope(&[name.as_str()]) {
                    self.clear_to(CONTEXT);
                    self.stack.pop();
                    self.mode = Mode::InTable;
                }
                Ok(Done)
            }
            Token::StartTag { name, .. }
                if is_section(name) || matches!(name.as_str(), "caption" | "col" | "colgroup") =>
            {
                self.leave_section(CONTEXT, SECTIONS)
            }
            Token::EndTag { name } if name == "table" => self.leave_section(CONTEXT, SECTIONS),
            Token::EndTag { name }
                if is_cell(name)
                    || matches!(
                        name.as_str(),
                        "body" | "caption" | "col" | "colgroup" | "html" | "tr"
                    ) =>
            {
                Ok(Done)
            }
            _ => self.in_table(token),
        }
    }

    fn leave_section(&mut self, context: &[&str], sections: &[&str]) -> Result<Step, ParseError> {
        if !self.in_table_scope(sections) {
            return Ok(Done);
        }
        self.clear_to(context);
        self.stack.pop();
        self.mode = Mode::InTable;
        Ok(Again)
    }

    fn in_row(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        const CONTEXT: &[&str] = &["tr", "template", "html"];
        let (leaves, again) = match token {
            Token::StartTag { name, .. } if is_cell(name) => {
                self.clear_to(CONTEXT);
                self.insert_token(token);
                self.mode = Mode::InCell;
                self.formatting.push(None);
                return Ok(Done);
            }
            Token::EndTag { name } if name == "tr" => (true, false),
            Token::StartTag { name, .. } => {
                let part = is_section(name)
                    || matches!(name.as_str(), "caption" | "col" | "colgroup" | "tr");
                (part, part)
            }
            Token::EndTag { name } if name == "table" => (true, true),
            Token::EndTag { name } if is_section(name) => {
                (self.in_table_scope(&[name.as_str()]), true)
            }
            Token::EndTag { name }
                if is_cell(name)
                    || matches!(
                        name.as_str(),
                        "body" | "caption" | "col" | "colgroup" | "html"
                    ) =>
            {
                return Ok(Done);
            }
            _ => (false, false),
        };
        if !leaves {
            return match token {
                Token::EndTag { name } if is_section(name) => Ok(Done),
                _ => self.in_table(token),
            };
        }
        if !self.in_table_scope(&["tr"]) {
            return Ok(Done);
        }
        self.clear_to(CONTEXT);
        self.stack.pop();
        self.mode = Mode::InTableBody;
        Ok(if again { Again } else { Done })
    }

    fn in_cell(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        match token {
            Token::EndTag { name } if is_cell(name) => {
                if self.in_table_scope(&[name.as_str()]) {
                    self.close_implied("");
                    self.pop_until(&[name.as_str()]);
                    self.clear_to_marker();
                    self.mode = Mode::InRow;
                }
                return Ok(Done);
            }
            Token::StartTag { name, .. }
                if is_cell(name)
                    || is_section(name)
                    || matches!(name.as_str(), "caption" | "col" | "colgroup" | "tr") =>
            {
                if !self.in_table_scope(&["td", "th"]) {
                    return Ok(Done);
                }
            }
            Token::EndTag { name }
                if matches!(
                    name.as_str(),
                    "body" | "caption" | "col" | "colgroup" | "html"
                ) =>
            {
                return Ok(Done);
            }
            Token::EndTag { name }
                if is_section(name) || matches!(name.as_str(), "table" | "tr") =>
            {
                if !self.in_table_scope(&[name.as_str()]) {
                    return Ok(Done);
                }
            }
            _ => return self.in_body(token),
        }
        // Close the cell that was left open.
        self.close_implied("");
        self.pop_until(&["td", "th"]);
        self.clear_to_marker();
        self.mode = Mode::InRow;
        Ok(Again)
    }

    // ------------------------------------------ templates, frames, the end

    fn in_template(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        let mode = match token {
            Token::StartTag { name, .. } => match name.as_str() {
                name if METADATA.contains(&name) => return self.in_head(token),
                "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => Mode::InTable,
                "col" => Mode::InColumnGroup,
                "tr" => Mode::InTableBody,
                "td" | "th" => Mode::InRow,
                _ => Mode::InBody,
            },
            Token::EndTag { name } => {
                return if name == "template" {
                    self.in_head(token)
                } else {
                    Ok(Done)
                };
            }
            _ => return self.in_body(token),
        };
        self.templates.pop();
        self.templates.push(mode);
        self.mode = mode;
        Ok(Again)
    }

    fn after_body(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        let after_html = self.mode == Mode::AfterAfterBody;
        match token {
            Token::Text(text) if text.chars().all(|c| c.is_ascii_whitespace()) => {
                return self.in_body(token);
            }
            Token::Comment(_) => {
                // After `</body>` it goes at the end of `<html>`.
                let parent = match self.stack.first() {
                    Some(html) if !after_html => html.id,
                    _ => Document::ROOT,
                };
                self.comment(token, (parent, None));
                return Ok(Done);
            }
            Token::Doctype { .. } => return Ok(Done),
            Token::StartTag { name, .. } if name == "html" => return self.in_body(token),
            Token::EndTag { name } if name == "html" && !after_html => {
                if self.context.is_none() {
                    self.mode = Mode::AfterAfterBody;
                }
                return Ok(Done);
            }
            _ => {}
        }
        self.mode = Mode::InBody;
        Ok(Again)
    }

    fn frames(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        match token {
            Token::Text(text) => {
                text.retain(|c| c.is_ascii_whitespace());
                self.put_text(text);
            }
            Token::Comment(_) => {
                let place = match self.mode {
                    Mode::AfterAfterFrameset => (Document::ROOT, None),
                    _ => self.here(),
                };
                self.comment(token, place);
            }
            Token::Doctype { .. } => {}
            Token::StartTag { name, .. } => match name.as_str() {
                "html" => return self.in_body(token),
                "noframes" => return self.in_head(token),
                "frameset" if self.mode == Mode::InFrameset => {
                    self.insert_token(token);
                }
                "frame" if self.mode == Mode::InFrameset => {
                    self.insert_token(token);
                    self.stack.pop();
                }
                _ => {}
            },
            Token::EndTag { name } => match (name.as_str(), self.mode) {
                ("frameset", Mode::InFrameset) if self.stack.len() > 1 => {
                    self.stack.pop();
                    if self.context.is_none() && !self.current_is(&["frameset"]) {
                        self.mode = Mode::AfterFrameset;
                    }
                }
                ("html", Mode::AfterFrameset) => self.mode = Mode::AfterAfterFrameset,
                _ => {}
            },
        }
        Ok(Done)
    }

    // -------------------------------------------------- SVG and MathML

    fn foreign_content(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        match token {
            Token::Text(text) => {
                let text = text.replace('\0', "\u{fffd}");
                if text.contains(|c: char| !c.is_ascii_whitespace()) {
                    self.frameset_ok = false;
                }
                self.put_text(&text);
                Ok(Done)
            }
            Token::Comment(_) => {
                let place = self.here();
                self.comment(token, place);
                Ok(Done)
            }
            Token::Doctype { .. } => Ok(Done),
            Token::StartTag {
                name, attributes, ..
            } => {
                let html = foreign::BREAKOUT.contains(&name.as_str())
                    || (name == "font"
                        && attributes
                            .iter()
                            .any(|a| matches!(a.name.as_str(), "color" | "face" | "size")));
                if html {
                    return self.leave_foreign(token);
                }
                let ns = match (&self.context, self.current()) {
                    (Some((_, ns)), _) if self.stack.len() == 1 => *ns,
                    (_, Some(open)) => open.ns,
                    _ => Ns::Html,
                };
                self.insert_foreign(token, ns);
                Ok(Done)
            }
            Token::EndTag { name } => {
                if name == "br" || name == "p" {
                    return self.leave_foreign(token);
                }
                for at in (1..self.stack.len()).rev() {
                    let (ns, open) = self.name(self.stack[at]);
                    if ns == Ns::Html {
                        return self.step(self.mode, token);
                    }
                    if open.eq_ignore_ascii_case(name) {
                        self.stack.truncate(at);
                        break;
                    }
                }
                Ok(Done)
            }
        }
    }

    /// An HTML tag inside SVG or MathML closes it.
    fn leave_foreign(&mut self, token: &mut Token) -> Result<Step, ParseError> {
        while self.stack.len() > 1
            && let Some(open) = self.current()
            && self.is_foreign(None)
            && open.ns != Ns::Html
        {
            self.stack.pop();
        }
        self.step(self.mode, token)
    }
}

fn is_cell(name: &str) -> bool {
    name == "td" || name == "th"
}

fn is_section(name: &str) -> bool {
    matches!(name, "tbody" | "tfoot" | "thead")
}

/// End tags that mean nothing before the body.
fn is_stray_end(token: &Token) -> bool {
    matches!(token, Token::EndTag { name }
        if !matches!(name.as_str(), "head" | "body" | "html" | "br"))
}

/// Whether a doctype asks for the layout of old browsers.
fn is_quirks(name: &str, public: Option<&str>, system: Option<&str>) -> bool {
    /// Public identifiers of HTML before 4.01, and the frames of 4.0.
    const OLD: &[&str] = &[
        "-//w3c//dtd html 3",
        "-//w3c//dtd html 4.0 frameset//",
        "-//w3c//dtd html 4.0 transitional//",
        "-//w3c//dtd html experimental",
        "-//w3c//dtd w3 html",
        "-//w3o//dtd w3 html",
        "-//ietf//dtd html",
        "-//netscape comm. corp.//dtd",
        "-//microsoft//dtd internet explorer",
        "-//softquad",
        "-//silmaril//dtd",
        "-//as//dtd html",
        "+//silmaril//dtd",
    ];
    let public = public.map(str::to_ascii_lowercase);
    let old = public.is_some_and(|id| {
        OLD.iter().any(|old| id.starts_with(old))
            || id == "html"
            || (system.is_none()
                && (id.starts_with("-//w3c//dtd html 4.01 frameset//")
                    || id.starts_with("-//w3c//dtd html 4.01 transitional//")))
    });
    name != "html" || old
}
