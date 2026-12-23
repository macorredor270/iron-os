//! HTML forms without JavaScript: extraction of `<form>` controls, their
//! presentation as focusable links, editing state and submission data
//! (`application/x-www-form-urlencoded`).
//!
//! Each visible control is rewritten in the DOM into
//! `<a href="iron-form:F:C">label</a>`, so the text and graphical views
//! can focus and activate it like any link. `<img>` becomes its `alt` text.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use iron_dom::{Attribute, Document, ElementData, NodeId, NodeKind};

pub const SCHEME: &str = "iron-form:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Text,
    Password,
    Hidden,
    Submit,
    /// `<input type=button>` or `reset`: only the page's scripts answer it.
    Button,
    Checkbox,
    Radio,
    TextArea,
    Select(Vec<(String, String)>),
}

#[derive(Debug, Clone)]
pub struct Control {
    pub kind: Kind,
    pub name: String,
    pub value: String,
    pub checked: bool,
    /// Visible width in characters for text fields.
    pub size: usize,
    /// Button text (`<button>` contents), when it differs from the value.
    pub caption: Option<String>,
    disabled: bool,
    node: NodeId,
}

impl Control {
    /// The element this control came from.
    pub fn node(&self) -> NodeId {
        self.node
    }

    /// Writes what the user left in the control to its element, where the
    /// page's scripts read it.
    pub fn write(&self, dom: &mut Document) {
        match &self.kind {
            Kind::Text | Kind::Password => set_attr(dom, self.node, "value", Some(&self.value)),
            Kind::TextArea => {
                dom.node_mut(self.node).children.clear();
                dom.append_text(self.node, &self.value);
            }
            Kind::Checkbox | Kind::Radio => {
                set_attr(dom, self.node, "checked", self.checked.then_some(""));
            }
            Kind::Select(options) => {
                let chosen = options.iter().position(|(v, _)| *v == self.value);
                let nodes = dom.descendants(self.node).into_iter();
                let nodes: Vec<NodeId> = nodes
                    .filter(|&id| dom.element(id).is_some_and(|e| e.tag == "option"))
                    .collect();
                for (i, id) in nodes.into_iter().enumerate() {
                    set_attr(dom, id, "selected", (Some(i) == chosen).then_some(""));
                }
            }
            Kind::Hidden | Kind::Submit | Kind::Button => {}
        }
    }
}

fn set_attr(dom: &mut Document, id: NodeId, name: &str, value: Option<&str>) {
    if let NodeKind::Element(element) = &mut dom.node_mut(id).kind {
        element.remove_attr(name);
        if let Some(value) = value {
            element.attributes.push(Attribute {
                name: String::from(name),
                value: String::from(value),
            });
        }
    }
}

#[derive(Debug, Clone)]
pub struct Form {
    pub action: String,
    pub post: bool,
    pub controls: Vec<Control>,
    /// The `<form>`; the document itself for the controls outside any, which
    /// are never sent.
    pub node: NodeId,
}

impl Control {
    /// The text drawn for the control.
    pub fn label(&self) -> String {
        match &self.kind {
            Kind::Text | Kind::Password | Kind::TextArea => {
                let shown: String = if self.kind == Kind::Password {
                    self.value.chars().map(|_| '*').collect()
                } else {
                    self.value.chars().filter(|c| *c != '\n').collect()
                };
                let width = self.size.clamp(8, 40);
                let mut s: String = shown.chars().take(width).collect();
                let len = s.chars().count();
                for _ in len..width {
                    s.push('_');
                }
                format!("[{s}]")
            }
            Kind::Submit | Kind::Button => {
                let v = self.caption.as_deref().unwrap_or(&self.value).trim();
                let v = if v.is_empty() { "Enviar" } else { v };
                format!("[ {v} ]")
            }
            Kind::Checkbox => String::from(if self.checked { "[x]" } else { "[ ]" }),
            Kind::Radio => String::from(if self.checked { "(*)" } else { "( )" }),
            Kind::Select(options) => {
                let label = options
                    .iter()
                    .find(|(v, _)| *v == self.value)
                    .or(options.first())
                    .map_or("", |(_, l)| l.as_str());
                format!("[{label} v]")
            }
            Kind::Hidden => String::new(),
        }
    }
}

fn attr(e: &ElementData, name: &str) -> String {
    e.attr(name).unwrap_or("").to_string()
}

/// The form of `forms` that `control` belongs to (its `form` attribute, or
/// the one around it), the last entry if none; `None` inside a `<template>`.
fn owner(dom: &Document, forms: &[Form], control: NodeId) -> Option<usize> {
    let position = |id| forms.iter().position(|form| form.node == id);
    let mut found = dom
        .element(control)
        .and_then(|e| e.attr("form"))
        .and_then(|name| {
            forms
                .iter()
                .position(|form| dom.element(form.node).is_some_and(|e| e.id() == Some(name)))
        });
    let mut parent = dom.parent(control);
    while let Some(id) = parent {
        if dom.element(id).is_some_and(|e| e.tag == "template") {
            return None;
        }
        found = found.or_else(|| position(id));
        parent = dom.parent(id);
    }
    found
}

/// Collects the forms of `dom` with their initial control values, and last
/// the controls outside any form, if there are.
pub fn extract(dom: &Document) -> Vec<Form> {
    let new = |node: NodeId, e: Option<&ElementData>| Form {
        action: e.map_or_else(String::new, |e| attr(e, "action")),
        post: e.is_some_and(|e| attr(e, "method").eq_ignore_ascii_case("post")),
        controls: Vec::new(),
        node,
    };
    let all = dom.descendants(Document::ROOT);
    let mut forms: Vec<Form> = all
        .iter()
        .filter_map(|&id| dom.element(id).map(|e| (id, e)))
        .filter(|(_, e)| e.tag == "form")
        .map(|(id, e)| new(id, Some(e)))
        .collect();
    forms.push(new(Document::ROOT, None));
    for cid in all {
        let Some(c) = dom.element(cid) else { continue };
        let (name, disabled) = (attr(c, "name"), c.attr("disabled").is_some());
        let control = match c.tag.as_str() {
            "input" => {
                let kind = match attr(c, "type").to_ascii_lowercase().as_str() {
                    "hidden" => Kind::Hidden,
                    "submit" | "image" => Kind::Submit,
                    "button" | "reset" => Kind::Button,
                    "checkbox" => Kind::Checkbox,
                    "radio" => Kind::Radio,
                    "password" => Kind::Password,
                    "file" => continue,
                    _ => Kind::Text,
                };
                let value = match (&kind, c.attr("value")) {
                    (Kind::Checkbox | Kind::Radio, None) => String::from("on"),
                    (_, v) => v.unwrap_or("").to_string(),
                };
                let size = c.attr("size").and_then(|s| s.parse().ok()).unwrap_or(20);
                Control {
                    kind,
                    name,
                    value,
                    checked: c.attr("checked").is_some(),
                    size,
                    caption: None,
                    disabled,
                    node: cid,
                }
            }
            "button" => {
                let t = attr(c, "type").to_ascii_lowercase();
                if t == "button" || t == "reset" {
                    continue;
                }
                let mut label = dom
                    .text_content(cid)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if label.is_empty() {
                    label = attr(c, "aria-label");
                }
                let value = c.attr("value").map_or_else(|| label.clone(), String::from);
                Control {
                    kind: Kind::Submit,
                    name,
                    value,
                    checked: false,
                    size: 0,
                    caption: Some(label),
                    disabled,
                    node: cid,
                }
            }
            "textarea" => Control {
                kind: Kind::TextArea,
                name,
                value: dom.text_content(cid),
                checked: false,
                size: c.attr("cols").and_then(|s| s.parse().ok()).unwrap_or(30),
                caption: None,
                disabled,
                node: cid,
            },
            "select" => {
                let mut options = Vec::new();
                let mut value = None;
                for oid in dom.descendants(cid) {
                    let Some(o) = dom.element(oid) else { continue };
                    if o.tag != "option" {
                        continue;
                    }
                    let label = dom
                        .text_content(oid)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    let v = o.attr("value").map_or_else(|| label.clone(), String::from);
                    if o.attr("selected").is_some() || value.is_none() && options.is_empty() {
                        value = Some(v.clone());
                    }
                    options.push((v, label));
                }
                Control {
                    kind: Kind::Select(options),
                    name,
                    value: value.unwrap_or_default(),
                    checked: false,
                    size: 0,
                    caption: None,
                    disabled,
                    node: cid,
                }
            }
            _ => continue,
        };
        if let Some(form) = owner(dom, &forms, cid) {
            forms[form].controls.push(control);
        }
    }
    if forms.last().is_some_and(|loose| loose.controls.is_empty()) {
        forms.pop();
    }
    forms
}

fn replace_with_link(dom: &mut Document, id: NodeId, href: String, label: String) {
    let text = dom.append(id, NodeKind::Text(label));
    let node = dom.node_mut(id);
    node.kind = NodeKind::Element(ElementData {
        tag: String::from("a"),
        attributes: alloc::vec![Attribute {
            name: String::from("href"),
            value: href
        }],
        ..ElementData::default()
    });
    node.children = alloc::vec![text];
}

/// Rewrites controls (with the current `forms` state) and images.
/// Turns form controls into links and `<img>` elements into their `alt`
/// text, except images that `loaded` says are drawn as pictures.
pub fn present(dom: &mut Document, forms: &[Form], loaded: &dyn Fn(NodeId) -> bool) {
    present_links(dom, forms);
    present_images(dom, loaded);
}

/// Like [`present`], for the graphical view: each control becomes
/// `<a href="iron-form:F:C">` around an `<iron-field>`, `<iron-button>`,
/// `<iron-check>` or `<iron-radio>` element that keeps the control's `id`,
/// `class` and `style` (so the page's CSS sizes it) and is drawn by the
/// user-agent style as a real widget. `editing` is the control being typed
/// into, with its current text.
pub fn present_widgets(
    dom: &mut Document,
    forms: &[Form],
    loaded: &dyn Fn(NodeId) -> bool,
    editing: Option<(usize, usize, &str)>,
) {
    for (f, form) in forms.iter().enumerate() {
        for (c, control) in form.controls.iter().enumerate() {
            if control.kind == Kind::Hidden {
                dom.node_mut(control.node).children.clear();
                continue;
            }
            let typed = editing
                .filter(|&(ef, ec, _)| (ef, ec) == (f, c))
                .map(|(_, _, text)| text);
            widget(dom, control, format!("{SCHEME}{f}:{c}"), typed);
        }
    }
    present_images(dom, loaded);
}

fn widget(dom: &mut Document, control: &Control, href: String, typed: Option<&str>) {
    let id = control.node;
    let original = dom.element(id).cloned();
    let keep = |name: &str| {
        original
            .as_ref()
            .and_then(|e| e.attr(name))
            .map(|v| Attribute {
                name: String::from(name),
                value: String::from(v),
            })
    };
    let mut attributes: Vec<Attribute> = ["id", "class", "style"]
        .into_iter()
        .filter_map(&keep)
        .collect();
    let placeholder = original
        .as_ref()
        .and_then(|e| e.attr("placeholder"))
        .unwrap_or("")
        .to_string();
    let (tag, text) = match &control.kind {
        Kind::Text | Kind::Password | Kind::TextArea => {
            attributes.push(Attribute {
                name: String::from("size"),
                value: control.size.to_string(),
            });
            let value = typed.unwrap_or(&control.value);
            let shown: String = if control.kind == Kind::Password {
                value.chars().map(|_| '•').collect()
            } else {
                value
                    .chars()
                    .map(|c| if c == '\n' { ' ' } else { c })
                    .collect()
            };
            ("iron-field", shown)
        }
        Kind::Submit | Kind::Button => {
            let v = control.caption.as_deref().unwrap_or(&control.value).trim();
            (
                "iron-button",
                String::from(if v.is_empty() { "Enviar" } else { v }),
            )
        }
        Kind::Checkbox => (
            "iron-check",
            String::from(if control.checked { "✓" } else { "" }),
        ),
        Kind::Radio => (
            "iron-radio",
            String::from(if control.checked { "•" } else { "" }),
        ),
        Kind::Select(_) => {
            let label = control.label();
            let label = label.trim_start_matches('[').trim_end_matches(" v]");
            ("iron-button", format!("{label}  ▾"))
        }
        Kind::Hidden => return,
    };
    let node = dom.node_mut(id);
    node.children.clear();
    node.kind = NodeKind::Element(ElementData {
        tag: String::from("a"),
        attributes: alloc::vec![Attribute {
            name: String::from("href"),
            value: href,
        }],
        ..ElementData::default()
    });
    let w = dom.append(
        id,
        NodeKind::Element(ElementData {
            tag: String::from(tag),
            attributes,
            ..ElementData::default()
        }),
    );
    if !text.is_empty() {
        dom.append(w, NodeKind::Text(text));
    } else if typed.is_none() && !placeholder.is_empty() {
        let p = dom.append(
            w,
            NodeKind::Element(ElementData {
                tag: String::from("iron-placeholder"),
                attributes: Vec::new(),
                ..ElementData::default()
            }),
        );
        dom.append(p, NodeKind::Text(placeholder));
    } else if typed.is_none() {
        // Keeps one line of height in an empty field or box.
        dom.append(w, NodeKind::Text(String::from("\u{a0}")));
    }
    if typed.is_some() {
        let caret = dom.append(
            w,
            NodeKind::Element(ElementData {
                tag: String::from("iron-caret"),
                attributes: Vec::new(),
                ..ElementData::default()
            }),
        );
        dom.append(caret, NodeKind::Text(String::from("│")));
    }
}

fn present_links(dom: &mut Document, forms: &[Form]) {
    for (f, form) in forms.iter().enumerate() {
        for (c, control) in form.controls.iter().enumerate() {
            if control.kind == Kind::Hidden {
                dom.node_mut(control.node).children.clear();
                continue;
            }
            replace_with_link(
                dom,
                control.node,
                format!("{SCHEME}{f}:{c}"),
                control.label(),
            );
        }
    }
}

fn present_images(dom: &mut Document, loaded: &dyn Fn(NodeId) -> bool) {
    let images: Vec<(NodeId, String)> = dom
        .descendants(Document::ROOT)
        .into_iter()
        .filter_map(|id| {
            let e = dom.element(id)?;
            (e.tag == "img" && !loaded(id))
                .then(|| (id, e.attr("alt").unwrap_or("").trim().to_string()))
        })
        .collect();
    for (id, alt) in images {
        if !alt.is_empty() {
            let text = dom.append(id, NodeKind::Text(format!("[{alt}]")));
            let node = dom.node_mut(id);
            node.kind = NodeKind::Element(ElementData {
                tag: String::from("span"),
                attributes: Vec::new(),
                ..ElementData::default()
            });
            node.children = alloc::vec![text];
        }
    }
}

/// Parses `iron-form:F:C`.
pub fn parse_ref(href: &str) -> Option<(usize, usize)> {
    let (f, c) = href.strip_prefix(SCHEME)?.split_once(':')?;
    Some((f.parse().ok()?, c.parse().ok()?))
}

impl Form {
    /// Name/value pairs to submit; `submitter` is the activated button.
    pub fn data(&self, submitter: Option<usize>) -> Vec<(String, String)> {
        let mut pairs = Vec::new();
        for (i, c) in self.controls.iter().enumerate() {
            if c.name.is_empty() || c.disabled {
                continue;
            }
            let include = match c.kind {
                Kind::Submit => submitter == Some(i),
                Kind::Button => false,
                Kind::Checkbox | Kind::Radio => c.checked,
                _ => true,
            };
            if include {
                pairs.push((c.name.clone(), c.value.clone()));
            }
        }
        pairs
    }

    /// Checks a radio button and unchecks the others of its group.
    pub fn select_radio(&mut self, index: usize) {
        let name = self.controls[index].name.clone();
        for (i, c) in self.controls.iter_mut().enumerate() {
            if c.kind == Kind::Radio && c.name == name {
                c.checked = i == index;
            }
        }
    }

    /// Index of the first submit button, used for implicit submission.
    pub fn default_button(&self) -> Option<usize> {
        self.controls.iter().position(|c| c.kind == Kind::Submit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_presents_and_submits() {
        let html = "<form action='/s' method=post><input type=hidden name=h value='1 2'>\
            <input name=q value=pan><input type=checkbox name=c checked>\
            <input type=radio name=r value=a><input type=radio name=r value=b checked>\
            <select name=s><option value=x>Equis<option value=y selected>Ye</select>\
            <textarea name=t>hola</textarea><button name=go value=1>Buscar ya</button>\
            <input type=submit value=Rechazar name=no></form><img alt='logo'>";
        let mut dom = iron_html::parse(html).unwrap();
        let mut forms = extract(&dom);
        assert_eq!(forms.len(), 1);
        let f = &mut forms[0];
        assert!(f.post);
        assert_eq!(f.action, "/s");
        assert_eq!(f.controls.len(), 9);
        assert_eq!(f.controls[5].label(), "[Ye v]");
        assert_eq!(f.controls[7].label(), "[ Buscar ya ]");
        assert_eq!(f.default_button(), Some(7));
        f.select_radio(3);
        f.controls[1].value = String::from("pan rico");
        let data = f.data(Some(8));
        let names: Vec<&str> = data.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["h", "q", "c", "r", "s", "t", "no"]);
        assert_eq!(data[3].1, "a");
        present(&mut dom, &forms, &|_| false);
        let text = dom.text_content(Document::ROOT);
        assert!(text.contains("[pan rico"), "{text}");
        assert!(text.contains("( )(*)") || text.contains("(*)( )"), "{text}");
        assert!(text.contains("[logo]"));
        assert!(!text.contains("1 2"));
        assert_eq!(parse_ref("iron-form:0:7"), Some((0, 7)));
    }

    #[test]
    fn graphical_presentation_draws_widgets() {
        let html = "<form><input name=q class=lst placeholder='Busca'><input type=password \
            name=p value=abc><input type=checkbox name=c checked><input type=submit value=Ir>\
            </form>";
        let dom = iron_html::parse(html).unwrap();
        let forms = extract(&dom);
        let widgets = |editing| {
            let mut d = dom.clone();
            present_widgets(&mut d, &forms, &|_| false, editing);
            let mut found = Vec::new();
            for id in d.descendants(Document::ROOT) {
                if let Some(e) = d.element(id)
                    && e.tag.starts_with("iron-")
                {
                    found.push((String::from(e.tag.as_str()), d.text_content(id)));
                }
            }
            (d, found)
        };
        let (d, found) = widgets(None);
        let tags: Vec<&str> = found.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(
            tags,
            [
                "iron-field",
                "iron-placeholder",
                "iron-field",
                "iron-check",
                "iron-button"
            ]
        );
        assert_eq!(found[0].1, "Busca");
        assert_eq!(found[2].1, "•••");
        assert_eq!(found[3].1, "✓");
        assert_eq!(found[4].1, "Ir");
        // The page's class stays on the widget, inside the control link.
        let field = d
            .descendants(Document::ROOT)
            .into_iter()
            .find(|&id| d.element(id).is_some_and(|e| e.tag == "iron-field"))
            .unwrap();
        assert_eq!(d.element(field).unwrap().attr("class"), Some("lst"));
        let link = d.element(d.parent(field).unwrap()).unwrap();
        assert_eq!(link.attr("href"), Some("iron-form:0:0"));
        // While typing, the text and a caret replace the placeholder.
        let (_, found) = widgets(Some((0, 0, "pan")));
        assert_eq!(found[0].1, "pan│");
        assert_eq!(found[1].0, "iron-caret");
    }
}
