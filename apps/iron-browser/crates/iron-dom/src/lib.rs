//! IRON Browser DOM: an arena tree of document, element, text and comment
//! nodes. `#![no_std]` + `alloc`; no host or platform types.

#![no_std]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

/// The tag of a `DocumentFragment`. A `<template>` keeps one as its only
/// child: its content, which is not part of the page.
pub const TEMPLATE_CONTENT: &str = "#fragment";
/// The tag of a `ShadowRoot`, kept as a child of its host.
pub const SHADOW: &str = "#shadow-root";

/// Index of a node inside a [`Document`] arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct NodeId(pub usize);

#[derive(Debug, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    pub value: String,
}

/// The language an element belongs to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Namespace {
    #[default]
    Html,
    Svg,
    MathMl,
    /// Any other XML element.
    Xml,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ElementData {
    /// Lower-case tag name; SVG ones keep their capitals (`linearGradient`).
    pub tag: String,
    pub attributes: Vec<Attribute>,
    pub namespace: Namespace,
}

impl ElementData {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.value.as_str())
    }

    pub fn remove_attr(&mut self, name: &str) -> bool {
        if let Some(pos) = self.attributes.iter().position(|a| a.name == name) {
            self.attributes.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn id(&self) -> Option<&str> {
        self.attr("id").filter(|v| !v.is_empty())
    }

    /// Whitespace-separated class names.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").unwrap_or("").split_ascii_whitespace()
    }

    pub fn has_class(&self, class: &str) -> bool {
        // Most tests fail, and a search tells faster than splitting does.
        self.attr("class").is_some_and(|all| {
            all.contains(class) && all.split_ascii_whitespace().any(|c| c == class)
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum NodeKind {
    Document,
    Doctype {
        name: String,
        public: String,
        system: String,
    },
    Element(ElementData),
    Text(String),
    Comment(String),
}

#[derive(Debug)]
pub struct Node {
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
}

/// A DOM document. Node 0 is always the document node.
#[derive(Debug)]
pub struct Document {
    nodes: Vec<Node>,
    /// The page had no `<!DOCTYPE>`: browsers lay it out in quirks mode
    /// (here: tables do not inherit `text-align`).
    pub quirks: bool,
    /// Counts changes, so what is derived from the tree knows when it is old.
    version: u64,
    /// See [`Document::shown`].
    shown: u64,
    /// By node, the shadow tree it belongs to and the one it hosts; 0 is the
    /// page. Only known once the shadow trees are in place.
    trees: Vec<(u32, u32)>,
    /// The custom elements that have been upgraded.
    defined: Vec<NodeId>,
}

// Written out for `clone_from`, which the derived `Clone` does not pass on: a
// copy made over an earlier one reuses its strings and lists.
macro_rules! clone_fields {
    ($type:ident { $($field:ident),* }) => {
        impl Clone for $type {
            fn clone(&self) -> Self {
                Self { $($field: self.$field.clone()),* }
            }
            fn clone_from(&mut self, from: &Self) {
                $(self.$field.clone_from(&from.$field);)*
            }
        }
    };
}
clone_fields!(Attribute { name, value });
clone_fields!(ElementData {
    tag,
    attributes,
    namespace
});
clone_fields!(Node {
    kind,
    parent,
    children
});
clone_fields!(Document {
    nodes,
    quirks,
    version,
    shown,
    trees,
    defined
});

impl Clone for NodeKind {
    fn clone(&self) -> Self {
        match self {
            Self::Document => Self::Document,
            Self::Doctype {
                name,
                public,
                system,
            } => Self::Doctype {
                name: name.clone(),
                public: public.clone(),
                system: system.clone(),
            },
            Self::Element(e) => Self::Element(e.clone()),
            Self::Text(t) => Self::Text(t.clone()),
            Self::Comment(t) => Self::Comment(t.clone()),
        }
    }
    fn clone_from(&mut self, from: &Self) {
        match (self, from) {
            (Self::Element(to), Self::Element(from)) => to.clone_from(from),
            (Self::Text(to), Self::Text(from)) | (Self::Comment(to), Self::Comment(from)) => {
                to.clone_from(from)
            }
            (to, from) => *to = from.clone(),
        }
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    pub const ROOT: NodeId = NodeId(0);

    pub fn new() -> Self {
        Self {
            nodes: alloc::vec![Node {
                kind: NodeKind::Document,
                parent: None,
                children: Vec::new(),
            }],
            quirks: false,
            version: 0,
            shown: 0,
            trees: Vec::new(),
            defined: Vec::new(),
        }
    }

    pub fn set_defined(&mut self, id: NodeId) {
        if let Err(at) = self.defined.binary_search(&id) {
            self.defined.insert(at, id);
            self.touched(id);
        }
    }

    /// Whether `:defined` holds: a custom element only once upgraded.
    pub fn is_defined(&self, id: NodeId) -> bool {
        let custom = self.element(id).is_some_and(|e| {
            // `iron-` elements are the browser's own widgets.
            e.namespace == Namespace::Html
                && (e.tag.contains('-') && !e.tag.starts_with("iron-") || e.attr("is").is_some())
        });
        !custom || self.defined.binary_search(&id).is_ok()
    }

    /// The shadow tree `id` belongs to; 0 is the page.
    pub fn tree(&self, id: NodeId) -> u32 {
        self.trees.get(id.0).map_or(0, |t| t.0)
    }

    /// The shadow tree `id` is the host of, or 0.
    pub fn hosted(&self, id: NodeId) -> u32 {
        self.trees.get(id.0).map_or(0, |t| t.1)
    }

    fn trees_of(&mut self, id: NodeId) -> &mut (u32, u32) {
        if self.trees.len() <= id.0 {
            self.trees.resize(self.nodes.len(), (0, 0));
        }
        &mut self.trees[id.0]
    }

    pub fn set_tree(&mut self, id: NodeId, tree: u32) {
        self.trees_of(id).0 = tree;
    }

    pub fn set_hosted(&mut self, id: NodeId, tree: u32) {
        self.trees_of(id).1 = tree;
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// Like [`Document::version`], but only of what styles and boxes can come
    /// from: a change under the root to something other than a comment.
    pub fn shown(&self) -> u64 {
        self.shown
    }

    /// Records a change of `id` or of what it holds.
    fn touched(&mut self, id: NodeId) {
        self.version += 1;
        if matches!(self.nodes[id.0].kind, NodeKind::Comment(_)) {
            return;
        }
        let mut at = id;
        while let Some(above) = self.nodes[at.0].parent {
            at = above;
        }
        if at == Document::ROOT {
            self.shown += 1;
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.0]
    }

    /// Mutable access, for presentation rewrites (form controls, images).
    pub fn node_mut(&mut self, id: NodeId) -> &mut Node {
        self.touched(id);
        &mut self.nodes[id.0]
    }

    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        match &self.nodes[id.0].kind {
            NodeKind::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id.0].children
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id.0].parent
    }

    /// Appends a new node as the last child of `parent`.
    pub fn append(&mut self, parent: NodeId, kind: NodeKind) -> NodeId {
        let comment = matches!(kind, NodeKind::Comment(_));
        let id = NodeId(self.nodes.len());
        self.nodes.push(Node {
            kind,
            parent: Some(parent),
            children: Vec::new(),
        });
        self.nodes[parent.0].children.push(id);
        self.touched(if comment { id } else { parent });
        let tree = self.tree(parent);
        if tree != 0 {
            self.set_tree(id, tree);
        }
        id
    }

    /// Allocates a node that is not attached to the tree yet, for
    /// `createElement`/`createTextNode`. [`Document::insert`] attaches it, so
    /// detached nodes are never reached by layout or painting.
    pub fn create_detached(&mut self, kind: NodeKind) -> NodeId {
        let id = NodeId(self.nodes.len());
        self.nodes.push(Node {
            kind,
            parent: None,
            children: Vec::new(),
        });
        id
    }

    /// Moves `child` under `parent`, detaching it from its previous parent
    /// first (what `appendChild` does).
    pub fn insert(&mut self, parent: NodeId, child: NodeId) {
        self.insert_before(parent, child, None);
    }

    /// Takes `child` out of the tree; it stays allocated.
    pub fn detach(&mut self, child: NodeId) {
        self.touched(child);
        if let Some(previous) = self.nodes[child.0].parent.take() {
            self.nodes[previous.0]
                .children
                .retain(|&node| node != child);
        }
    }

    /// [`Document::insert`] in front of `before`, a child of `parent`.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        self.detach(child);
        self.nodes[child.0].parent = Some(parent);
        let children = &mut self.nodes[parent.0].children;
        let at = before
            .and_then(|before| children.iter().position(|&node| node == before))
            .unwrap_or(children.len());
        children.insert(at, child);
        self.touched(child);
    }

    pub fn append_element(
        &mut self,
        parent: NodeId,
        tag: &str,
        attributes: Vec<Attribute>,
    ) -> NodeId {
        self.append(
            parent,
            NodeKind::Element(ElementData {
                tag: String::from(tag),
                attributes,
                ..ElementData::default()
            }),
        )
    }

    /// Adds attributes to an element (used for repeated `<html>`/`<body>` tags).
    pub fn add_attributes(&mut self, id: NodeId, attributes: Vec<Attribute>) {
        self.touched(id);
        if let NodeKind::Element(e) = &mut self.nodes[id.0].kind {
            e.attributes.extend(attributes);
        }
    }

    /// Appends text, merging with a preceding text sibling.
    pub fn append_text(&mut self, parent: NodeId, text: &str) -> NodeId {
        self.touched(parent);
        if let Some(&last) = self.nodes[parent.0].children.last()
            && let NodeKind::Text(existing) = &mut self.nodes[last.0].kind
        {
            existing.push_str(text);
            return last;
        }
        self.append(parent, NodeKind::Text(String::from(text)))
    }

    /// First element child of `parent` with tag `tag`.
    pub fn child_element(&self, parent: NodeId, tag: &str) -> Option<NodeId> {
        self.children(parent)
            .iter()
            .copied()
            .find(|&c| self.element(c).is_some_and(|e| e.tag == tag))
    }

    /// All nodes in document (pre-)order. What templates hold is not in the
    /// document, unless `root` is inside one.
    pub fn descendants(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = alloc::vec![root];
        while let Some(id) = stack.pop() {
            out.push(id);
            if id != root && self.element(id).is_some_and(|e| e.tag == TEMPLATE_CONTENT) {
                continue;
            }
            for &child in self.children(id).iter().rev() {
                stack.push(child);
            }
        }
        out
    }

    /// Concatenated text of all descendant text nodes.
    pub fn text_content(&self, id: NodeId) -> String {
        let mut out = String::new();
        for node in self.descendants(id) {
            if let NodeKind::Text(t) = &self.node(node).kind {
                out.push_str(t);
            }
        }
        out
    }

    /// Deterministic indented tree dump, for tests and `--dump-dom`.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        self.dump_node(Self::ROOT, 0, &mut out);
        out
    }

    fn dump_node(&self, id: NodeId, depth: usize, out: &mut String) {
        for _ in 0..depth {
            out.push_str("  ");
        }
        match &self.node(id).kind {
            NodeKind::Document => out.push_str("#document"),
            NodeKind::Doctype { name, .. } => {
                out.push_str("#doctype ");
                out.push_str(name);
            }
            NodeKind::Element(e) => {
                out.push('<');
                out.push_str(&e.tag);
                for a in &e.attributes {
                    out.push(' ');
                    out.push_str(&a.name);
                    out.push_str("=\"");
                    out.push_str(&a.value);
                    out.push('"');
                }
                out.push('>');
            }
            NodeKind::Text(t) => {
                out.push_str("#text ");
                push_quoted(out, t);
            }
            NodeKind::Comment(t) => {
                out.push_str("#comment ");
                push_quoted(out, t);
            }
        }
        out.push('\n');
        for &child in self.children(id) {
            self.dump_node(child, depth + 1, out);
        }
    }
}

/// Appends `text` in double quotes, escaping control characters.
pub fn push_quoted(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push('?'),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod clone_tests {
    use super::*;

    #[test]
    fn a_copy_over_another_is_the_same_as_a_new_one() {
        let element = |tag: &str| {
            NodeKind::Element(ElementData {
                tag: tag.into(),
                attributes: alloc::vec![Attribute {
                    name: "a".into(),
                    value: tag.into()
                }],
                namespace: Namespace::Html,
            })
        };
        let mut from = Document::new();
        let p = from.append(Document::ROOT, element("p"));
        from.append(p, NodeKind::Text("t".into()));
        let mut to = Document::new();
        let x = to.append(Document::ROOT, NodeKind::Text("long text".into()));
        for _ in 0..3 {
            to.append(x, element("div"));
        }
        to.clone_from(&from);
        assert_eq!(alloc::format!("{to:?}"), alloc::format!("{from:?}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn builds_tree_and_merges_text() {
        let mut doc = Document::new();
        let html = doc.append_element(Document::ROOT, "html", vec![]);
        let p = doc.append_element(
            html,
            "p",
            vec![Attribute {
                name: "class".into(),
                value: " a  b ".into(),
            }],
        );
        doc.append_text(p, "Hola ");
        doc.append_text(p, "mundo");
        doc.append(p, NodeKind::Comment("x".into()));
        assert_eq!(doc.children(p).len(), 2);
        assert_eq!(doc.text_content(html), "Hola mundo");
        let e = doc.element(p).unwrap();
        assert!(e.has_class("a") && e.has_class("b") && !e.has_class("c"));
        assert_eq!(doc.parent(p), Some(html));
        assert_eq!(
            doc.dump(),
            "#document\n  <html>\n    <p class=\" a  b \">\n      #text \"Hola mundo\"\n      #comment \"x\"\n"
        );
    }
}

#[cfg(test)]
mod shown_tests {
    use super::*;

    #[test]
    fn only_what_the_page_shows_counts_as_a_change() {
        let mut dom = Document::default();
        let body = dom.append_element(Document::ROOT, "body", Vec::new());
        let mut last = dom.shown();
        let mut changed =
            |dom: &Document| core::mem::replace(&mut last, dom.shown()) != dom.shown();
        let loose = dom.create_detached(NodeKind::Text(String::from("a")));
        let host = dom.create_detached(NodeKind::Text(String::from("b")));
        dom.node_mut(loose);
        dom.append(host, NodeKind::Text(String::from("c")));
        dom.append(body, NodeKind::Comment(String::from("marker")));
        assert!(!changed(&dom));
        dom.insert(body, loose);
        assert!(changed(&dom));
        dom.node_mut(loose);
        assert!(changed(&dom));
        dom.detach(loose);
        assert!(changed(&dom));
        dom.detach(loose);
        assert!(!changed(&dom));
    }
}
