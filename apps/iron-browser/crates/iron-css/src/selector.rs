//! Selectors: parsing (escapes, nesting, `:is()`, `:has()`…) and matching.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use iron_dom::{Document, ElementData, NodeId, NodeKind};

use crate::syntax::{bracketed, find_top, ident, split_outside, string};

/// One element's own conditions: `a.b#c[d]:e`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Compound {
    pub tag: Option<String>,
    pub ids: Vec<String>,
    pub classes: Vec<String>,
    /// The `:root` pseudo-class (the document's `<html>` element).
    pub root: bool,
    /// `[name]`, `[name^=value]`…
    pub attributes: Vec<AttributeSelector>,
    pub pseudos: Vec<PseudoClass>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeSelector {
    name: String,
    /// The operator's first character (`=` for plain equality) and value.
    test: Option<(u8, String)>,
    ignore_case: bool,
}

impl AttributeSelector {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The value it asks for, when it asks for the whole of one.
    pub(crate) fn exact(&self) -> Option<&str> {
        match &self.test {
            Some((b'=', value)) => Some(value),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoClass {
    /// `:is()`, `&` (sharing its rule's parent list) and, when `weightless`,
    /// `:where()`.
    Is {
        any: Rc<Vec<Selector>>,
        weightless: bool,
    },
    Not(Vec<Selector>),
    /// Relative selectors: how the match relates to this element.
    Has(Vec<(Combinator, Selector)>),
    /// `an+b`, counted from the end, only among the same tag or, with a list,
    /// among the siblings that match it.
    Nth {
        a: i32,
        b: i32,
        from_end: bool,
        of_type: bool,
        of: Vec<Selector>,
    },
    Empty,
    /// `:lang()`: any of these language prefixes.
    Lang(Vec<String>),
    /// `:host`, or `:host()` with what the host must match.
    Host(Vec<Selector>),
    /// `:host-context()`: the host or something around it matches.
    HostContext(Vec<Selector>),
    /// The argument of `::slotted()`.
    Slotted(Vec<Selector>),
    /// The names of `::part()`.
    Part(Vec<String>),
    State(State),
}

/// Pseudo-classes about what an element is or how it is being used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    PopoverOpen,
    Modal,
    Defined,
    Link,
    Checked,
    Disabled,
    Enabled,
    Required,
    Optional,
    ReadOnly,
    ReadWrite,
    PlaceholderShown,
    Focus,
    Open,
    /// Holds for every element (`:defined`, `:valid`).
    Always,
    // shortcut: no pointer, focus or history state reaches the cascade, so
    // `:hover`, `:focus`, `:visited`… never match; pass it in to support them.
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    /// `a + b`: the element right after.
    Next,
    /// `a ~ b`: any later sibling.
    Later,
    /// `slot::slotted(a)`: from the element to the slot it is in.
    Slotted,
    /// `host::part(a)`: from the element to the host of its tree.
    Part,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PseudoElement {
    Before,
    After,
    /// Valid, but no box of its own here (`::selection`, `::-webkit-…`).
    Other,
}

/// (ids, classes, types), compared lexicographically.
pub type Specificity = (u32, u32, u32);

/// A complex selector: `parts[0]` is the rightmost compound; `parts[i]`
/// relates to `parts[i - 1]` through `parts[i].0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    pub parts: Vec<(Combinator, Compound)>,
    pub pseudo: Option<PseudoElement>,
    specificity: Specificity,
    /// The names it asks of the elements above.
    above: Names,
}

/// A set of tags, ids and classes that may answer yes for one it lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Names([u64; 4]);

impl Names {
    fn add(&mut self, kind: u8, name: &str) {
        let hash = name
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325 ^ u64::from(kind), |h, b| {
                (h ^ u64::from(b.to_ascii_lowercase())).wrapping_mul(0x100_0000_01b3)
            });
        for bit in [hash >> 56, (hash >> 48) & 255] {
            self.0[bit as usize / 64] |= 1 << (bit % 64);
        }
    }

    /// These and those of `e`.
    pub(crate) fn with(mut self, e: &ElementData) -> Self {
        self.add(0, &e.tag);
        e.id().into_iter().for_each(|id| self.add(1, id));
        e.classes().for_each(|class| self.add(2, class));
        self
    }

    fn holds(&self, all: &Names) -> bool {
        self.0
            .iter()
            .zip(all.0)
            .all(|(own, asked)| own & asked == asked)
    }

    /// Adds what `c` asks of the elements above: its own names if it is one
    /// of them, and what a lone `:is()` or `:where()` in it asks.
    fn demand(&mut self, c: &Compound, above: bool) {
        if above {
            c.tag.iter().for_each(|tag| self.add(0, tag));
            c.ids.iter().for_each(|id| self.add(1, id));
            c.classes.iter().for_each(|class| self.add(2, class));
        }
        for pseudo in &c.pseudos {
            if let PseudoClass::Is { any, .. } = pseudo
                && let [only] = any.as_slice()
                && let Some((_, subject)) = only.parts.first()
            {
                for (own, asked) in self.0.iter_mut().zip(only.above.0) {
                    *own |= asked;
                }
                self.demand(subject, above);
            }
        }
    }

    /// What `parts` ask of the elements above the subject; those beside it
    /// have the same ones above.
    fn asked(parts: &[(Combinator, Compound)]) -> Self {
        let mut names = Names::default();
        for (at, (combinator, c)) in parts.iter().enumerate() {
            let above = at > 0 && matches!(combinator, Combinator::Descendant | Combinator::Child);
            if at == 0 || above {
                names.demand(c, above);
            }
        }
        names
    }
}

fn heaviest<'a>(list: impl Iterator<Item = &'a Selector>) -> Specificity {
    list.map(Selector::specificity).max().unwrap_or_default()
}

impl Selector {
    fn new(parts: Vec<(Combinator, Compound)>, pseudo: Option<PseudoElement>) -> Self {
        let mut s = (0, 0, u32::from(pseudo.is_some()));
        for (_, c) in &parts {
            s.0 += c.ids.len() as u32;
            s.1 += (c.classes.len() + c.attributes.len()) as u32 + u32::from(c.root);
            s.2 += u32::from(c.tag.is_some());
            for pseudo in &c.pseudos {
                // `:is()`, `:not()` and `:has()` weigh as their heaviest argument.
                let (i, c, t) = match pseudo {
                    PseudoClass::Is {
                        weightless: true, ..
                    } => (0, 0, 0),
                    PseudoClass::Is { any, .. } => heaviest(any.iter()),
                    PseudoClass::Not(list) => heaviest(list.iter()),
                    PseudoClass::Has(list) => heaviest(list.iter().map(|(_, s)| s)),
                    PseudoClass::Host(list) | PseudoClass::HostContext(list) => {
                        let (i, c, t) = heaviest(list.iter());
                        (i, c + 1, t)
                    }
                    PseudoClass::Slotted(list) => {
                        let (i, c, t) = heaviest(list.iter());
                        (i, c, t + 1)
                    }
                    PseudoClass::Part(_) => (0, 0, 1),
                    PseudoClass::Nth { of, .. } => {
                        let (i, c, t) = heaviest(of.iter());
                        (i, c + 1, t)
                    }
                    _ => (0, 1, 0),
                };
                s = (s.0 + i, s.1 + c, s.2 + t);
            }
        }
        Self {
            above: Names::asked(&parts),
            parts,
            pseudo,
            specificity: s,
        }
    }

    /// Whether no element can ever match, as with `:hover`, which nothing
    /// sets here.
    pub(crate) fn never(&self) -> bool {
        self.parts.iter().any(|(_, c)| {
            c.pseudos.iter().any(|pseudo| match pseudo {
                PseudoClass::State(State::Never) => true,
                PseudoClass::Is { any, .. } => any.iter().all(Selector::never),
                _ => false,
            })
        })
    }

    /// Whether elements with these names above leave it a chance.
    pub(crate) fn fits(&self, above: &Names) -> bool {
        above.holds(&self.above)
    }

    pub fn specificity(&self) -> Specificity {
        self.specificity
    }

    /// Whether `node` (or the element whose pseudo-element this names) matches.
    pub fn matches(&self, doc: &Document, node: NodeId) -> bool {
        self.match_from(doc, node, 0, None)
    }

    /// [`Selector::matches`] for a rule of the shadow tree `tree`, which sees
    /// nothing outside it but its host.
    pub fn matches_in(&self, doc: &Document, node: NodeId, tree: u32) -> bool {
        self.match_from(doc, node, 0, Some(tree))
    }

    /// The tree whose rules this selector would have to come from to match
    /// `node`, and how far outside of `node`'s own that is.
    pub(crate) fn trees_reached(&self, doc: &Document, node: NodeId) -> [Option<(u32, u8)>; 2] {
        let own = doc.tree(node);
        match self.parts.get(1).map(|(how, _)| how) {
            Some(Combinator::Slotted) => {
                let slot = doc.parent(node).map_or(own, |p| doc.tree(p));
                [(slot != own).then_some((slot, 0)), None]
            }
            Some(Combinator::Part) => {
                let host = host_of(doc, node);
                [host.map(|host| (doc.tree(host), 2)), None]
            }
            _ => {
                let hosted = doc.hosted(node);
                let host = hosted != 0 && self.parts.first().is_some_and(|(_, c)| names_host(c));
                [Some((own, 1)), host.then_some((hosted, 0))]
            }
        }
    }

    fn match_from(&self, doc: &Document, node: NodeId, index: usize, tree: Tree) -> bool {
        let Some((_, compound)) = self.parts.get(index) else {
            return true;
        };
        let Some(element) = doc.element(node) else {
            return false;
        };
        let next = self.parts.get(index + 1).map(|(combinator, _)| *combinator);
        // What `::slotted()` and `::part()` name lives in another tree.
        let here = match next {
            Some(Combinator::Slotted | Combinator::Part) => None,
            _ => tree,
        };
        let at_host = here.is_some_and(|t| doc.tree(node) != t);
        if at_host && !(here == Some(doc.hosted(node)) && names_host(compound)) {
            return false;
        }
        if !compound_matches(compound, doc, node, element, here) {
            return false;
        }
        let Some(combinator) = next else {
            return true;
        };
        if at_host {
            return false; // Nothing is above or beside the host.
        }
        let step = |n: NodeId| match combinator {
            Combinator::Descendant | Combinator::Child => match tree {
                None => doc.parent(n),
                Some(_) if at_or_above(doc, n, tree) => None,
                Some(t) => {
                    let mut above = doc.parent(n);
                    while let Some(a) = above
                        && doc.tree(a) != t
                        && (t == 0 || doc.hosted(a) != t)
                    {
                        above = doc.parent(a);
                    }
                    above
                }
            },
            Combinator::Next | Combinator::Later => previous_element(doc, n),
            Combinator::Slotted => doc
                .parent(n)
                .filter(|&p| doc.element(p).is_some_and(|e| e.tag == "slot")),
            Combinator::Part => host_of(doc, n),
        };
        let mut other = step(node);
        while let Some(a) = other {
            if doc.element(a).is_none() {
                return false;
            }
            if self.match_from(doc, a, index + 1, tree) {
                return true;
            }
            if !matches!(combinator, Combinator::Descendant | Combinator::Later) {
                return false;
            }
            other = step(a);
        }
        false
    }
}

/// The shadow tree a selector is confined to; `None` when it sees everything.
type Tree = Option<u32>;

/// Whether `node` is the host of `tree`, seen from inside.
fn at_or_above(doc: &Document, node: NodeId, tree: Tree) -> bool {
    tree.is_some_and(|t| t != 0 && doc.hosted(node) == t)
}

/// The element whose shadow tree `node` is in.
fn host_of(doc: &Document, node: NodeId) -> Option<NodeId> {
    let tree = doc.tree(node);
    let mut above = doc.parent(node).filter(|_| tree != 0);
    while let Some(a) = above
        && doc.hosted(a) != tree
    {
        above = doc.parent(a);
    }
    above
}

/// Whether `compound` may match the host of the tree it is in.
pub(crate) fn names_host(compound: &Compound) -> bool {
    compound.pseudos.iter().any(|p| match p {
        PseudoClass::Host(_) | PseudoClass::HostContext(_) => true,
        PseudoClass::Is { any, .. } => any
            .iter()
            .any(|s| s.parts.first().is_some_and(|(_, c)| names_host(c))),
        _ => false,
    })
}

/// Whether `node` itself matches one of `list`; pseudo-elements do not count.
fn any_matches(list: &[Selector], doc: &Document, node: NodeId, tree: Tree) -> bool {
    list.iter()
        .any(|s| s.pseudo.is_none() && s.match_from(doc, node, 0, tree))
}

fn previous_element(doc: &Document, node: NodeId) -> Option<NodeId> {
    let siblings = doc.children(doc.parent(node)?);
    let at = siblings.iter().position(|&s| s == node)?;
    siblings[..at]
        .iter()
        .rev()
        .copied()
        .find(|&s| doc.element(s).is_some() && doc.tree(s) == doc.tree(node))
}

/// Most elements one `:has()` looks at.
const MAX_HAS_VISITS: usize = 50_000;

fn has_matches(
    doc: &Document,
    anchor: NodeId,
    how: Combinator,
    selector: &Selector,
    tree: Tree,
) -> bool {
    let siblings = || {
        let all = doc.parent(anchor).map_or(&[][..], |p| doc.children(p));
        let at = all
            .iter()
            .position(|&s| s == anchor)
            .map_or(all.len(), |i| i + 1);
        all[at..]
            .iter()
            .copied()
            .filter(|&s| doc.element(s).is_some())
    };
    // shortcut: the argument's own combinators may reach above `anchor`.
    match how {
        Combinator::Child => doc
            .children(anchor)
            .iter()
            .take(MAX_HAS_VISITS)
            .any(|&c| selector.match_from(doc, c, 0, tree)),
        Combinator::Next => siblings()
            .take(1)
            .any(|c| selector.match_from(doc, c, 0, tree)),
        Combinator::Later => siblings()
            .take(MAX_HAS_VISITS)
            .any(|c| selector.match_from(doc, c, 0, tree)),
        // The other two are never written before the argument.
        Combinator::Descendant | Combinator::Slotted | Combinator::Part => {
            // In the order of the document, as what is asked for is often near
            // the start.
            let mut levels = alloc::vec![doc.children(anchor).iter()];
            let mut visits = 0;
            while let Some(level) = levels.last_mut() {
                let Some(&c) = level.next() else {
                    levels.pop();
                    continue;
                };
                visits += 1;
                if visits > MAX_HAS_VISITS {
                    break;
                }
                if selector.match_from(doc, c, 0, tree) {
                    return true;
                }
                let below = doc.children(c);
                if !below.is_empty() {
                    levels.push(below.iter());
                }
            }
            false
        }
    }
}

fn state_matches(state: State, e: &ElementData) -> bool {
    let has = |name| e.attr(name).is_some();
    let tag = e.tag.as_str();
    let control = matches!(
        tag,
        "input" | "button" | "select" | "textarea" | "option" | "optgroup" | "fieldset"
    );
    let entry = matches!(tag, "input" | "select" | "textarea");
    let writable = matches!(tag, "input" | "textarea") && !has("readonly") && !has("disabled")
        || e.attr("contenteditable").is_some_and(|v| v != "false");
    match state {
        State::Link => matches!(tag, "a" | "area") && has("href"),
        State::Checked => {
            (tag == "input" && has("checked")) || (tag == "option" && has("selected"))
        }
        State::Disabled => control && has("disabled"),
        State::Enabled => control && !has("disabled"),
        State::Required => entry && has("required"),
        State::Optional => entry && !has("required"),
        State::ReadWrite => writable,
        State::ReadOnly => !writable,
        State::PlaceholderShown => has("placeholder") && e.attr("value").is_none_or(str::is_empty),
        // Set by the browser on the control being typed into.
        State::Focus => has("iron-focus"),
        // Set by `showPopover()` and `showModal()`.
        State::PopoverOpen => has("iron-popover-open"),
        State::Modal => has("iron-modal"),
        State::Open => matches!(tag, "details" | "dialog" | "select") && has("open"),
        State::Always | State::Defined => true,
        State::Never => false,
    }
}

/// `<html>`, or the outermost element of an XML document.
fn is_root(doc: &Document, node: NodeId, e: &ElementData) -> bool {
    let xml = |e: &ElementData| e.namespace == iron_dom::Namespace::Xml;
    e.tag == "html"
        || xml(e)
            && !doc
                .parent(node)
                .and_then(|p| doc.element(p))
                .is_some_and(xml)
}

fn compound_matches(
    c: &Compound,
    doc: &Document,
    node: NodeId,
    e: &ElementData,
    tree: Tree,
) -> bool {
    c.tag
        .as_ref()
        .is_none_or(|t| t.eq_ignore_ascii_case(&e.tag))
        && c.ids.iter().all(|id| e.id() == Some(id.as_str()))
        && c.classes.iter().all(|class| e.has_class(class))
        && (!c.root || is_root(doc, node, e))
        && c.attributes.iter().all(|a| attribute_matches(a, e))
        && c.pseudos
            .iter()
            .all(|p| pseudo_matches(p, doc, node, e, tree))
}

fn pseudo_matches(
    p: &PseudoClass,
    doc: &Document,
    node: NodeId,
    e: &ElementData,
    tree: Tree,
) -> bool {
    match p {
        PseudoClass::Is { any, .. } => any_matches(any, doc, node, tree),
        PseudoClass::Not(list) => !any_matches(list, doc, node, tree),
        PseudoClass::Has(list) => list
            .iter()
            .any(|(how, s)| has_matches(doc, node, *how, s, tree)),
        PseudoClass::State(State::Defined) => doc.is_defined(node),
        PseudoClass::State(state) => state_matches(*state, e),
        PseudoClass::Host(list) => {
            at_or_above(doc, node, tree) && (list.is_empty() || any_matches(list, doc, node, None))
        }
        PseudoClass::HostContext(list) => {
            at_or_above(doc, node, tree)
                && core::iter::successors(Some(node), |&n| doc.parent(n))
                    .any(|n| any_matches(list, doc, n, None))
        }
        PseudoClass::Slotted(list) => any_matches(list, doc, node, None),
        PseudoClass::Part(names) => {
            let parts = e.attr("part").unwrap_or("");
            names
                .iter()
                .all(|name| parts.split_ascii_whitespace().any(|p| p == name))
        }
        PseudoClass::Empty => doc.children(node).iter().all(|&c| {
            doc.element(c).is_none()
                && !matches!(&doc.node(c).kind, NodeKind::Text(t) if !t.is_empty())
        }),
        PseudoClass::Lang(wanted) => {
            let mut at = Some(node);
            let own = loop {
                let Some(e) = at.and_then(|n| doc.element(n)) else {
                    return false;
                };
                if let Some(lang) = e.attr("lang") {
                    break lang;
                }
                at = at.and_then(|n| doc.parent(n));
            };
            wanted.iter().any(|w| {
                own.get(..w.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(w))
                    && matches!(own.as_bytes().get(w.len()), None | Some(b'-'))
            })
        }
        PseudoClass::Nth {
            a,
            b,
            from_end,
            of_type,
            of,
        } => {
            if !of.is_empty() && !any_matches(of, doc, node, tree) {
                return false;
            }
            let all = doc.parent(node).map_or(&[][..], |p| doc.children(p));
            let counted = |&&s: &&NodeId| {
                doc.element(s)
                    .is_some_and(|other| !of_type || other.tag == e.tag)
                    && (of.is_empty() || any_matches(of, doc, s, tree))
            };
            let index = if *from_end {
                all.iter().rev().filter(counted).position(|&s| s == node)
            } else {
                all.iter().filter(counted).position(|&s| s == node)
            };
            index.is_some_and(|i| {
                let (a, delta) = (i64::from(*a), i64::from(i as u32) + 1 - i64::from(*b));
                if a == 0 {
                    delta == 0
                } else {
                    delta % a == 0 && delta / a >= 0
                }
            })
        }
    }
}

fn attribute_matches(a: &AttributeSelector, e: &ElementData) -> bool {
    // SVG names have capitals and selectors came in lower case.
    let mut named = e.attributes.iter();
    let named = named.find(|other| other.name.eq_ignore_ascii_case(&a.name));
    let Some(actual) = named.map(|other| other.value.as_str()) else {
        return false;
    };
    let Some((operator, wanted)) = &a.test else {
        return true;
    };
    let fold = |s: &str| {
        if a.ignore_case {
            s.to_ascii_lowercase()
        } else {
            String::from(s)
        }
    };
    let (actual, wanted) = (fold(actual), fold(wanted));
    let w = wanted.as_str();
    match operator {
        b'=' => actual == w,
        b'~' => actual.split_ascii_whitespace().any(|word| word == w),
        b'|' => actual
            .strip_prefix(w)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-')),
        _ if w.is_empty() => false,
        b'^' => actual.starts_with(w),
        b'$' => actual.ends_with(w),
        _ => actual.contains(w),
    }
}

/// `odd`, `even`, `5`, `-n+3`, `2n + 1`.
fn parse_nth(text: &str) -> Option<(i32, i32)> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match text.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    let Some((a, b)) = text.split_once('n') else {
        return Some((0, text.parse().ok()?));
    };
    let a = match a {
        "" | "+" => 1,
        "-" => -1,
        a => a.parse().ok()?,
    };
    let b = if b.is_empty() { 0 } else { b.parse().ok()? };
    Some((a, b))
}

/// Selector arguments nested deeper than this are rejected.
const MAX_SELECTOR_DEPTH: u8 = 8;

/// What a selector is being read inside of.
struct Context<'a> {
    depth: u8,
    /// What `&` stands for; `None` outside style rules.
    parents: Option<&'a Rc<Vec<Selector>>>,
    /// Set when a `&` was read.
    nested: &'a Cell<bool>,
}

/// `[name operator "value" i]`, without the brackets.
fn parse_attribute(text: &str) -> Option<AttributeSelector> {
    let mut text = text.trim();
    // Namespaces, `[*|href]` and `[|href]`: any will do.
    if let Some((_, name)) = text.split_once('|')
        && !name.starts_with('=')
        && !text[..text.len() - name.len()].contains(['=', '"', '\''])
    {
        text = name;
    }
    let (name, rest) = ident(text)?;
    let name = name.to_ascii_lowercase();
    let rest = rest.trim_start();
    if rest.is_empty() {
        return Some(AttributeSelector {
            name,
            test: None,
            ignore_case: false,
        });
    }
    let operator = rest.bytes().next()?;
    let value = match operator {
        b'=' => &rest[1..],
        b'~' | b'|' | b'^' | b'$' | b'*' => rest[1..].strip_prefix('=')?,
        _ => return None,
    }
    .trim_start();
    let (value, flag) = string(value).or_else(|| ident(value))?;
    let ignore_case = match flag.trim() {
        "" => matches!(name.as_str(), "type" | "method" | "dir" | "lang" | "rel"),
        "i" | "I" => true,
        "s" | "S" => false,
        _ => return None,
    };
    Some(AttributeSelector {
        name,
        test: Some((operator, value)),
        ignore_case,
    })
}

fn nth(a: i32, b: i32, from_end: bool, of_type: bool) -> PseudoClass {
    PseudoClass::Nth {
        a,
        b,
        from_end,
        of_type,
        of: Vec::new(),
    }
}

fn parse_pseudo(name: &str, argument: Option<&str>, cx: &Context) -> Option<Vec<PseudoClass>> {
    let state = |s| Some(vec![PseudoClass::State(s)]);
    let Some(argument) = argument else {
        return match name {
            "first-child" => Some(vec![nth(0, 1, false, false)]),
            "last-child" => Some(vec![nth(0, 1, true, false)]),
            "first-of-type" => Some(vec![nth(0, 1, false, true)]),
            "last-of-type" => Some(vec![nth(0, 1, true, true)]),
            // Both ends at once.
            // shortcut: these two weigh as two classes, not one.
            "only-child" => Some(vec![nth(0, 1, false, false), nth(0, 1, true, false)]),
            "only-of-type" => Some(vec![nth(0, 1, false, true), nth(0, 1, true, true)]),
            "empty" => Some(vec![PseudoClass::Empty]),
            "link" | "any-link" => state(State::Link),
            "checked" => state(State::Checked),
            "disabled" => state(State::Disabled),
            "enabled" => state(State::Enabled),
            "required" => state(State::Required),
            "optional" => state(State::Optional),
            "read-only" => state(State::ReadOnly),
            "read-write" => state(State::ReadWrite),
            "placeholder-shown" => state(State::PlaceholderShown),
            "open" => state(State::Open),
            "popover-open" => state(State::PopoverOpen),
            "modal" => state(State::Modal),
            "defined" => state(State::Defined),
            "valid" => state(State::Always),
            "focus" | "focus-visible" => state(State::Focus),
            "hover"
            | "active"
            | "focus-within"
            | "visited"
            | "target"
            | "target-within"
            | "autofill"
            | "-webkit-autofill"
            | "fullscreen"
            | "-webkit-full-screen"
            | "-webkit-any-link"
            | "invalid"
            | "user-invalid"
            | "user-valid"
            | "in-range"
            | "out-of-range"
            | "indeterminate"
            | "default"
            | "picture-in-picture"
            | "playing"
            | "paused"
            | "muted"
            | "seeking"
            | "buffering"
            | "stalled"
            | "local-link"
            | "current"
            | "past"
            | "future"
            | "has-slotted"
            | "active-view-transition" => state(State::Never),
            _ => return None,
        };
    };
    if cx.depth >= MAX_SELECTOR_DEPTH {
        return None;
    }
    let inner = Context {
        depth: cx.depth + 1,
        ..*cx
    };
    if let Some(kind) = name.strip_prefix("nth-") {
        let (formula, of) = match argument.find(" of ") {
            Some(at) => (&argument[..at], strict_list(&argument[at + 4..], &inner)?),
            None => (argument, Vec::new()),
        };
        let (a, b) = parse_nth(formula)?;
        let (from_end, of_type) = match kind {
            "child" => (false, false),
            "last-child" => (true, false),
            "of-type" => (false, true),
            "last-of-type" => (true, true),
            _ => return None,
        };
        return Some(vec![PseudoClass::Nth {
            a,
            b,
            from_end,
            of_type,
            of,
        }]);
    }
    let list = || split_outside(argument, |c| c == ',');
    Some(vec![match name {
        "is" | "where" | "-webkit-any" | "-moz-any" | "matches" => PseudoClass::Is {
            // Forgiving: unsupported entries are dropped, not fatal.
            any: Rc::new(
                list()
                    .iter()
                    .filter_map(|s| parse_complex(s, &inner))
                    .collect(),
            ),
            weightless: name == "where",
        },
        "not" => PseudoClass::Not(strict_list(argument, &inner)?),
        "has" if !argument.contains(":has(") => PseudoClass::Has(
            list()
                .iter()
                .map(|text| {
                    let (how, rest) = leading_combinator(text);
                    Some((
                        how.unwrap_or(Combinator::Descendant),
                        parse_complex(rest, &inner)?,
                    ))
                })
                .collect::<Option<_>>()?,
        ),
        "lang" => PseudoClass::Lang(
            list()
                .iter()
                .map(|l| String::from(l.trim_matches(['"', '\''])))
                .collect(),
        ),
        "dir" => PseudoClass::State(if argument.trim().eq_ignore_ascii_case("ltr") {
            State::Always
        } else {
            State::Never
        }),
        "host" => PseudoClass::Host(strict_list(argument, &inner)?),
        "host-context" => PseudoClass::HostContext(strict_list(argument, &inner)?),
        "state" | "active-view-transition-type" => PseudoClass::State(State::Never),
        _ => return None,
    }])
}

/// Every selector of a list that is invalid as a whole if one of them is.
fn strict_list(text: &str, cx: &Context) -> Option<Vec<Selector>> {
    let list = split_outside(text, |c| c == ',');
    (!list.is_empty()).then_some(())?;
    list.iter().map(|s| parse_complex(s, cx)).collect()
}

fn leading_combinator(text: &str) -> (Option<Combinator>, &str) {
    let text = text.trim_start();
    let how = match text.bytes().next() {
        Some(b'>') => Combinator::Child,
        Some(b'+') => Combinator::Next,
        Some(b'~') => Combinator::Later,
        _ => return (None, text),
    };
    (Some(how), text[1..].trim_start())
}

/// The compound at the start of `text`, its pseudo-element, and the rest.
fn parse_compound<'t>(
    text: &'t str,
    cx: &Context,
) -> Option<(Compound, Option<PseudoElement>, &'t str)> {
    let mut c = Compound::default();
    let mut pseudo = None;
    let mut rest = text;
    if let Some((name, tail)) = ident(rest) {
        c.tag = Some(name.to_ascii_lowercase());
        rest = tail;
    } else if let Some(tail) = rest.strip_prefix('*') {
        rest = tail;
    }
    // A namespace prefix: `svg|a`, `*|*`, `|a`.
    if let Some(tail) = rest.strip_prefix('|') {
        c.tag = None;
        rest = match tail.strip_prefix('*') {
            Some(tail) => tail,
            None => {
                let (name, tail) = ident(tail)?;
                c.tag = Some(name.to_ascii_lowercase());
                tail
            }
        };
    }
    while let Some(kind) = rest.bytes().next() {
        let body = &rest[rest.chars().next().map_or(1, char::len_utf8)..];
        match kind {
            b'.' | b'#' => {
                let (name, tail) = ident(body)?;
                if kind == b'.' {
                    c.classes.push(name);
                } else {
                    c.ids.push(name);
                }
                rest = tail;
            }
            b'[' => {
                let (inside, tail) = bracketed(rest)?;
                c.attributes.push(parse_attribute(inside)?);
                rest = tail;
            }
            b'&' => {
                cx.nested.set(true);
                match cx.parents {
                    Some(parents) => c.pseudos.push(PseudoClass::Is {
                        any: Rc::clone(parents),
                        weightless: false,
                    }),
                    None => c.root = true,
                }
                rest = body;
            }
            b':' => {
                let element = body.starts_with(':');
                let (name, tail) = ident(body.strip_prefix(':').unwrap_or(body))?;
                let name = name.to_ascii_lowercase();
                rest = tail;
                let mut argument = None;
                if rest.starts_with('(') {
                    let (inside, tail) = bracketed(rest)?;
                    argument = Some(inside);
                    rest = tail;
                }
                let old = matches!(
                    name.as_str(),
                    "before" | "after" | "first-line" | "first-letter"
                );
                if let Some(argument) = argument
                    && element
                    && matches!(name.as_str(), "slotted" | "part")
                {
                    let inner = Context {
                        depth: cx.depth + 1,
                        ..*cx
                    };
                    c.pseudos.push(match name.as_str() {
                        _ if cx.depth >= MAX_SELECTOR_DEPTH => return None,
                        "part" => PseudoClass::Part(
                            (argument.split_ascii_whitespace())
                                .map(String::from)
                                .collect(),
                        ),
                        _ => PseudoClass::Slotted(strict_list(argument, &inner)?),
                    });
                } else if element || old {
                    pseudo = Some(match name.as_str() {
                        "before" => PseudoElement::Before,
                        "after" => PseudoElement::After,
                        name if name.starts_with('-') || known_element(name) => {
                            PseudoElement::Other
                        }
                        _ => return None,
                    });
                } else if argument.is_none() && name == "root" {
                    c.root = true;
                } else if argument.is_none() && name == "host" {
                    c.pseudos.push(PseudoClass::Host(Vec::new()));
                } else {
                    let state = parse_pseudo(&name, argument, cx)?;
                    // `::-webkit-scrollbar:horizontal` and the like never show.
                    c.pseudos.extend(state);
                }
            }
            _ => break,
        }
    }
    (rest.len() < text.len()).then_some((c, pseudo, rest))
}

fn known_element(name: &str) -> bool {
    matches!(
        name,
        "first-line"
            | "first-letter"
            | "selection"
            | "placeholder"
            | "marker"
            | "backdrop"
            | "file-selector-button"
            | "slotted"
            | "part"
            | "cue"
            | "details-content"
            | "target-text"
            | "highlight"
            | "spelling-error"
            | "grammar-error"
            | "checkmark"
            | "picker"
            | "picker-icon"
            | "view-transition"
            | "view-transition-group"
            | "view-transition-image-pair"
            | "view-transition-new"
            | "view-transition-old"
            | "scroll-marker"
            | "scroll-marker-group"
            | "scroll-button"
            | "column"
    )
}

/// One complex selector, which must take the whole of `text`.
fn parse_complex(text: &str, cx: &Context) -> Option<Selector> {
    let mut rest = text.trim();
    // Left to right; each part carries the link to the one on its left.
    let mut parts = Vec::new();
    let mut link = Combinator::Descendant;
    loop {
        let (mut compound, mut pseudo, tail) = parse_compound(rest, cx)?;
        let other = compound.pseudos.iter().find_map(|p| match p {
            PseudoClass::Slotted(_) => Some(Combinator::Slotted),
            PseudoClass::Part(_) => Some(Combinator::Part),
            _ => None,
        });
        if let Some(how) = other {
            // From here on it is about an element of another tree.
            let at = compound
                .pseudos
                .iter()
                .position(|p| matches!(p, PseudoClass::Slotted(_) | PseudoClass::Part(_)))?;
            let pseudos = compound.pseudos.split_off(at);
            parts.push((link, compound));
            compound = Compound {
                pseudos,
                ..Compound::default()
            };
            link = how;
        }
        parts.push((link, compound));
        // The browser draws a placeholder as a child of its control.
        if rest[..rest.len() - tail.len()].ends_with("::placeholder") {
            let tag = Some(String::from("iron-placeholder"));
            parts.push((
                Combinator::Child,
                Compound {
                    tag,
                    ..Compound::default()
                },
            ));
            pseudo = None;
        }
        let (next, after) = leading_combinator(tail);
        if after.is_empty() {
            next.is_none().then_some(())?;
            return Some(Selector::new(from_the_right(parts), pseudo));
        }
        // Without a combinator there must be white space.
        if pseudo.is_some() || (next.is_none() && after.len() == tail.len()) {
            return None;
        }
        (link, rest) = (next.unwrap_or(Combinator::Descendant), after);
    }
}

/// Reverses parts read left to right. Each one carried the link to its left
/// neighbour; stored, entry `k` carries the link to entry `k - 1`.
fn from_the_right(mut parts: Vec<(Combinator, Compound)>) -> Vec<(Combinator, Compound)> {
    parts.reverse();
    for k in (1..parts.len()).rev() {
        parts[k].0 = parts[k - 1].0;
    }
    parts[0].0 = Combinator::Descendant;
    parts
}

/// The selectors of a rule nested in one with `parents`: `&` is any of them,
/// and a selector without it is their descendant (or relative, `> a`).
pub(crate) fn parse_nested_list(
    text: &str,
    parents: Option<&Rc<Vec<Selector>>>,
) -> Option<Vec<Selector>> {
    let mut out = Vec::new();
    for item in split_outside(text, |c| c == ',') {
        let nested = Cell::new(false);
        let cx = Context {
            depth: 0,
            parents,
            nested: &nested,
        };
        let (how, rest) = leading_combinator(item);
        if parents.is_none() && how.is_some() {
            return None;
        }
        let mut selector = parse_complex(rest, &cx)?;
        if let Some(parents) = parents
            && (how.is_some() || !nested.get())
        {
            let own = Compound {
                pseudos: vec![PseudoClass::Is {
                    any: Rc::clone(parents),
                    weightless: false,
                }],
                ..Compound::default()
            };
            let mut parts = selector.parts;
            parts.push((how.unwrap_or(Combinator::Descendant), own));
            selector = Selector::new(parts, selector.pseudo);
        }
        out.push(selector);
    }
    // `a, , b` and `a,` are invalid, not shorter.
    let commas = {
        let (mut n, mut from) = (0, 0);
        while let Some(at) = find_top(text, from, b",") {
            n += 1;
            from = at + 1;
        }
        n
    };
    (!out.is_empty() && out.len() == commas + 1).then_some(out)
}

/// A comma-separated list; `None` when any of it is invalid.
pub fn parse_selector_list(text: &str) -> Option<Vec<Selector>> {
    parse_nested_list(text, None)
}

pub fn parse_selector(text: &str) -> Option<Selector> {
    let nested = Cell::new(false);
    parse_complex(
        text,
        &Context {
            depth: 0,
            parents: None,
            nested: &nested,
        },
    )
}
