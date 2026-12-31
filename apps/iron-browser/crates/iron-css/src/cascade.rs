//! The cascade: which declarations win on each element, and the style they
//! leave it with.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use iron_dom::{Document, ElementData, NodeId, NodeKind, TEMPLATE_CONTENT};

use crate::apply::{apply, copy_property, font_parts, is_known};
use crate::background::{BackgroundImage, collect_urls};
use crate::color::Color;
use crate::counters::{CALL, PART};
use crate::hints::presentational_hints;
use crate::media::Environment;
use crate::restyle::Deps;
use crate::selector::{Compound, Names, PseudoClass, PseudoElement, Selector, Specificity};
use crate::sheet::{
    Declaration, Rule, SHEET_END, SHEET_TREES, SheetChange, Stylesheet, parse_declarations,
};
use crate::style::{ComputedStyle, Container, Display, Style};
use crate::syntax::{call, find_top, is_ident_char, split_outside, step, string};
use crate::values::{Units, expand_calc, expand_units, find_math};
use crate::vars::{Vars, VarsCache, Winners};

/// Computed styles for every element; `None` for non-elements.
#[derive(Debug, Clone, Default)]
pub struct StyleMap {
    styles: Vec<Option<Style>>,
    /// Generated `::before` / `::after` boxes by (node, is after).
    pseudo: BTreeMap<(usize, bool), (Style, String)>,
    urls: BTreeMap<u32, String>,
    /// Custom properties in force at each node.
    custom: Vec<Rc<Vars>>,
    uses_containers: bool,
    /// `pseudo` as it was before counters were written into its texts.
    uncounted: BTreeMap<(usize, bool), (Style, String)>,
    /// The container sizes it was worked out with.
    sizes: BTreeMap<usize, (i32, i32)>,
    dark_page: bool,
    quirks: bool,
    /// The viewport and the font size of the root element.
    page: ((i32, i32), i32),
    /// Elements taken from the previous cascade.
    pub(crate) reused: usize,
}

impl StyleMap {
    /// The value of the custom property `name` (`--x`) at `node`.
    pub fn custom_property(&self, node: NodeId, name: &str) -> Option<&str> {
        self.custom.get(node.0)?.get(name)
    }

    /// The `value` of a declaration outside the cascade (in a keyframe) for
    /// `node`, whose style is `style`, with its variables and units worked out.
    pub fn frame_value(&self, node: NodeId, style: &ComputedStyle, value: &str) -> Option<String> {
        let mut value = String::from(value);
        if value.contains("var(") || value.contains("env(") {
            value = self.custom.get(node.0)?.substitute(&value)?;
        }
        let lower = value.to_ascii_lowercase();
        if lower.contains("currentcolor") {
            let Color { r, g, b, a } = style.color;
            let color = format!("#{r:02x}{g:02x}{b:02x}{a:02x}");
            value = replace_word(&value, "currentcolor", &color);
        }
        let (viewport, root) = self.page;
        if ["vw", "vh", "vi", "vb", "vm", "rem", "cq"]
            .iter()
            .any(|unit| lower.contains(unit))
        {
            let units = Units {
                viewport,
                root,
                container: viewport,
            };
            value = expand_units(&value, &units);
        }
        if find_math(&lower, 0).is_some() && !lower.contains("(from ") {
            value = expand_calc(&value, style.font_size)?;
        }
        Some(value)
    }

    /// Changes the style of `node` and returns the one it had.
    pub fn replace(&mut self, node: NodeId, style: Style) -> Option<Style> {
        self.styles.get_mut(node.0)?.replace(style)
    }

    /// Background images to load: the key that styles carry, and the address.
    pub fn image_urls(&self) -> impl Iterator<Item = (u32, &str)> {
        self.urls.iter().map(|(&key, url)| (key, url.as_str()))
    }

    /// The result depends on the size of some box, which only layout knows:
    /// see [`cascade_sized`].
    pub fn uses_containers(&self) -> bool {
        self.uses_containers
    }

    /// The elements that `@container` can ask about.
    pub fn containers(&self) -> impl Iterator<Item = NodeId> + '_ {
        let contains =
            |s: &Option<Style>| s.as_ref().is_some_and(|s| s.container != Container::None);
        self.styles
            .iter()
            .enumerate()
            .filter(move |(_, s)| contains(s))
            .map(|(i, _)| NodeId(i))
    }

    /// One node's style, for applying an animation frame.
    pub fn get_mut(&mut self, node: NodeId) -> Option<&mut ComputedStyle> {
        self.styles
            .get_mut(node.0)
            .and_then(Option::as_mut)
            .map(Rc::make_mut)
    }

    /// Style and text of `node`'s `::after` (`after`) or `::before`.
    pub fn pseudo(&self, node: NodeId, after: bool) -> Option<(&Style, &str)> {
        let (style, text) = self.pseudo.get(&(node.0, after))?;
        Some((style, text))
    }

    /// Whether boxes come out as with `other` for `node`: at most what only
    /// paints differs.
    pub fn same_layout(&self, other: &StyleMap, node: NodeId) -> bool {
        // Layout reads neither these; a size or a place is never among them.
        let unpainted = |style: &ComputedStyle| {
            let mut style = style.clone();
            style.color = Color::BLACK;
            style.background = Color::TRANSPARENT;
            style.border.iter_mut().for_each(|b| b.color = None);
            style.outline.color = None;
            style.opacity = 0;
            style.shadows = None;
            style.layers = None;
            style.accent = None;
            style
        };
        // Equal styles need no copies to be compared.
        let same =
            |a: &Style, b: &Style| Rc::ptr_eq(a, b) || a == b || unpainted(a) == unpainted(b);
        let both = |a: Option<&Style>, b: Option<&Style>| match (a, b) {
            (Some(a), Some(b)) => same(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        both(self.get(node), other.get(node))
            && [false, true].into_iter().all(|after| {
                let (a, b) = (self.pseudo(node, after), other.pseudo(node, after));
                a.map(|p| p.1) == b.map(|p| p.1) && both(a.map(|p| p.0), b.map(|p| p.0))
            })
    }

    /// Whether `node` and its pseudo-elements look as with `other`.
    pub fn same_style(&self, other: &StyleMap, node: NodeId) -> bool {
        let both = |a: Option<&Style>, b: Option<&Style>| match (a, b) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b) || a == b,
            (a, b) => a.is_none() && b.is_none(),
        };
        both(self.get(node), other.get(node))
            && [false, true].into_iter().all(|after| {
                let (a, b) = (self.pseudo(node, after), other.pseudo(node, after));
                a.map(|p| p.1) == b.map(|p| p.1) && both(a.map(|p| p.0), b.map(|p| p.0))
            })
    }

    pub fn get(&self, node: NodeId) -> Option<&Style> {
        self.styles.get(node.0).and_then(Option::as_ref)
    }

    pub(crate) fn pseudo_texts(&self) -> impl Iterator<Item = &str> {
        self.pseudo.values().map(|(_, text)| text.as_str())
    }

    pub(crate) fn pseudo_mut(
        &mut self,
        node: NodeId,
        after: bool,
    ) -> Option<(&ComputedStyle, &mut String)> {
        let (style, text) = self.pseudo.get_mut(&(node.0, after))?;
        Some((style, text))
    }

    /// Mutable access to every computed style (used by presentation modes
    /// such as the text-mode browser, which uses one uniform font size).
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut ComputedStyle> {
        self.styles
            .iter_mut()
            .flatten()
            .chain(self.pseudo.values_mut().map(|(style, _)| style))
            .map(Rc::make_mut)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    UserAgent,
    /// Presentational HTML attributes (`bgcolor`, `width`, `align`…).
    Hint,
    Author,
    Inline,
    AuthorImportant,
    InlineImportant,
    UserAgentImportant,
}

/// Level, how far outside the element's shadow tree, layer, specificity and
/// position: later ones win.
type Rank = (Level, u8, u32, Specificity, usize);
type Matched<'a> = Vec<(Rank, &'a Declaration)>;

/// Whether `<meta name="color-scheme">` offers only the dark scheme; the CSS
/// property of the root still has the last word.
fn meta_dark(doc: &Document) -> bool {
    doc.descendants(Document::ROOT)
        .into_iter()
        .filter_map(|node| doc.element(node))
        .find(|e| {
            e.tag == "meta"
                && e.attr("name")
                    .is_some_and(|n| n.eq_ignore_ascii_case("color-scheme"))
        })
        .and_then(|e| e.attr("content"))
        .is_some_and(|c| {
            let offers = |s| c.split_whitespace().any(|w| w.eq_ignore_ascii_case(s));
            offers("dark") && !offers("light")
        })
}

/// The attribute of a `<style>` that stands for a constructed sheet: the
/// number of the node with its text.
pub const ADOPTS: &str = "iron-adopts";

/// Text of every `<style>` element, in document order, and of `<link>`, where
/// the browser puts the sheet it downloaded. Those of shadow trees come last,
/// each once, however many trees use it.
pub fn collect_author_css(doc: &Document) -> String {
    let mut css = String::new();
    // shortcut: trees that share two sheets in a different order get them in
    // the order of the first one.
    let mut shared: Vec<(Vec<u32>, String)> = Vec::new();
    let mut by_source: BTreeMap<NodeId, usize> = BTreeMap::new();
    let mut by_text: BTreeMap<String, usize> = BTreeMap::new();
    for node in doc.descendants(Document::ROOT) {
        let Some(element) = doc
            .element(node)
            .filter(|e| matches!(e.tag.as_str(), "style" | "link"))
        else {
            continue;
        };
        let source = element
            .attr(ADOPTS)
            .and_then(|n| n.parse().ok())
            .filter(|&n| n < doc.len())
            .map_or(node, NodeId);
        let text = || {
            let texts = doc.children(source).iter();
            texts.filter_map(|&child| match &doc.node(child).kind {
                NodeKind::Text(t) => Some(t.as_str()),
                _ => None,
            })
        };
        let tree = doc.tree(node);
        if tree == 0 {
            css.extend(text());
            css.push(SHEET_END);
            continue;
        }
        let at = *by_source.entry(source).or_insert_with(|| {
            let text: String = text().collect();
            *by_text.entry(text.clone()).or_insert_with(|| {
                shared.push((Vec::new(), text));
                shared.len() - 1
            })
        });
        shared[at].0.push(tree);
    }
    for (trees, text) in shared {
        css.push(SHEET_TREES);
        for tree in trees {
            css.push_str(&format!("{tree},"));
        }
        css.push(SHEET_TREES);
        css.push_str(&text);
        css.push(SHEET_END);
    }
    css
}

/// The text of a `content` value. `None` when no box is generated.
// shortcut: images and quotes leave an empty text.
fn parse_content(value: &str, element: &ElementData) -> Option<String> {
    // What follows `/` is for screen readers.
    let value = &value[..find_top(value, 0, b"/").unwrap_or(value.len())];
    let mut out = String::new();
    for word in split_outside(value, |c| c.is_ascii_whitespace()) {
        if matches!(
            word.to_ascii_lowercase().as_str(),
            "none" | "normal" | "initial" | "unset" | "revert" | "inherit"
        ) {
            return None;
        }
        // Strings may follow each other without a space.
        let mut rest = word;
        while let Some((text, tail)) = string(rest) {
            out.extend(text.chars().filter(|&c| c != CALL));
            rest = tail;
        }
        if let Some(inner) = call(rest, "attr") {
            let name = inner.split([',', ' ']).next().unwrap_or("");
            out.push_str(element.attr(name).unwrap_or(""));
        }
        for (function, nested) in [("counter", false), ("counters", true)] {
            let Some(inner) = call(rest, function) else {
                continue;
            };
            let mut args = split_outside(inner, |c| c == ',').into_iter();
            let name = args.next().unwrap_or("");
            let separator = nested.then(|| args.next().and_then(string).map(|s| s.0));
            let list = args.next().unwrap_or("decimal").to_ascii_lowercase();
            out.push(CALL);
            out.push_str(name);
            out.push(PART);
            out.push_str(&list);
            if let Some(separator) = separator {
                out.push(PART);
                out.push_str(&separator.unwrap_or_default());
            }
            out.push(CALL);
        }
    }
    Some(out)
}

/// (0, id), (1, class), (2, tag), (3, attribute name) or (4, "") for a host.
type Key<'a> = (u8, &'a str);

/// Finds what an element must have for `compound` to match it: at least one
/// of `out`. False when anything may match.
fn keys<'a>(compound: &'a Compound, out: &mut Vec<Key<'a>>) -> bool {
    if let Some(id) = compound.ids.first() {
        out.push((0, id));
    } else if let Some(class) = compound.classes.first() {
        out.push((1, class));
    } else if let Some(tag) = &compound.tag {
        out.push((2, tag));
    } else if compound.root {
        out.push((2, "html"));
    } else if let Some(attribute) = compound.attributes.first() {
        out.push((3, attribute.name()));
    } else {
        return compound.pseudos.iter().any(|pseudo| {
            let any: &[Selector] = match pseudo {
                PseudoClass::Is { any, .. } => any,
                PseudoClass::Slotted(any) => any,
                PseudoClass::Host(_) | PseudoClass::HostContext(_) => {
                    out.push((4, ""));
                    return true;
                }
                PseudoClass::Part(_) => {
                    out.push((3, "part"));
                    return true;
                }
                _ => return false,
            };
            let start = out.len();
            let all = any
                .iter()
                .all(|s| s.parts.first().is_some_and(|(_, c)| keys(c, out)));
            if !all {
                out.truncate(start);
            }
            all
        });
    }
    true
}

/// Rules that apply to the page, bucketed by what their rightmost compound
/// requires, so that a node only tries the selectors it could match.
struct RuleIndex<'a, 'c> {
    /// In cascade order: the position is the rule's order.
    rules: Vec<(Level, &'a Rule)>,
    buckets: &'c Buckets,
}

/// Rules and the position of each selector in them, by what it requires.
#[derive(Default)]
struct Buckets {
    keyed: [BTreeMap<String, Vec<(u32, u32)>>; 5],
    anything: Vec<(u32, u32)>,
    deps: Deps,
}

/// The buckets of the last cascade, kept while the sheets stay: filling them
/// is most of the work of a cascade over a small change.
#[derive(Default)]
pub struct RuleCache(Option<(i32, i32, bool, Buckets)>);

impl Buckets {
    fn new(rules: &[(Level, &Rule)]) -> Self {
        let mut index = Buckets::default();
        let mut found = Vec::new();
        for (at, (_, rule)) in rules.iter().enumerate() {
            for (i, selector) in rule.selectors.iter().enumerate() {
                if selector.never() {
                    continue;
                }
                index.deps.add(&rule.selectors, i as u32);
                let entry = (at as u32, i as u32);
                found.clear();
                let keyed = selector
                    .parts
                    .first()
                    .is_some_and(|(_, c)| keys(c, &mut found));
                if keyed {
                    for &(kind, name) in &found {
                        let map = &mut index.keyed[usize::from(kind)];
                        match map.get_mut(name) {
                            Some(bucket) => bucket.push(entry),
                            None => {
                                map.insert(String::from(name), alloc::vec![entry]);
                            }
                        }
                    }
                } else {
                    index.anything.push(entry);
                }
            }
        }
        index
    }
}

/// The rules that apply in `env`, in cascade order.
fn applying<'a>(
    sheets: impl Iterator<Item = (Level, &'a Stylesheet)>,
    env: &Environment,
) -> Vec<(Level, &'a Rule)> {
    let mut rules = Vec::new();
    for (level, sheet) in sheets {
        for rule in sheet.rules.iter() {
            // `@container` is asked for each element.
            let applies = rule
                .conditions
                .iter()
                .all(|c| c.needs_container() || c.eval(env, &|_, _| None) == Some(true));
            if applies {
                rules.push((level, rule));
            }
        }
    }
    rules
}

impl RuleIndex<'_, '_> {
    /// The selectors `element` could match, in rule order.
    fn candidates(&self, element: &ElementData, host: bool) -> Vec<(u32, u32)> {
        let mut out = self.buckets.anything.clone();
        // SVG names have capitals; the index is in lower case.
        let tag = element.tag.to_ascii_lowercase();
        let keys = (element.id().map(|id| (0u8, id)).into_iter())
            .chain(element.classes().map(|class| (1, class)))
            .chain(core::iter::once((2u8, tag.as_str())))
            // `:root` rules are filed under `html`, which an XML root is not.
            .chain((element.namespace == iron_dom::Namespace::Xml).then_some((2, "html")))
            .chain(host.then_some((4, "")))
            .chain(element.attributes.iter().map(|a| (3, a.name.as_str())));
        for key in keys {
            if let Some(bucket) = self.buckets.keyed[usize::from(key.0)].get(key.1) {
                out.extend_from_slice(bucket);
            }
        }
        // Each bucket is in order already, which the stable sort makes use of.
        out.sort();
        out.dedup();
        out
    }
}

/// What the values of one element are worked out against.
struct Context<'a> {
    parent: &'a ComputedStyle,
    vars: &'a Vars,
    units: Units,
}

/// Replaces the word `name` in `value`, outside strings.
fn replace_word(value: &str, name: &str, by: &str) -> String {
    let b = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let (mut i, mut from) = (0, 0);
    while i < b.len() {
        let end = i + name.len();
        let found = b
            .get(i..end)
            .is_some_and(|w| w.eq_ignore_ascii_case(name.as_bytes()))
            && (i == 0 || !is_ident_char(char::from(b[i - 1])))
            && b.get(end).is_none_or(|&c| !is_ident_char(char::from(c)));
        if found {
            out.push_str(&value[from..i]);
            out.push_str(by);
            (i, from) = (end, end);
        } else {
            i = step(b, i);
        }
    }
    out.push_str(&value[from..]);
    out
}

/// The system colours that differ on a dark scheme, as the whole value.
fn dark_system_color(value: &str) -> Option<&'static str> {
    Some(match value {
        "canvas" | "field" => "#121212",
        "canvastext" | "fieldtext" | "buttontext" => "#fff",
        "buttonface" => "#6b6b6b",
        "linktext" => "#9e9eff",
        "visitedtext" => "#d0adf0",
        _ => return None,
    })
}

/// Every `light-dark(a, b)` as the side in use.
fn pick_scheme(value: &str, dark: bool) -> Option<String> {
    let mut out = String::from(value);
    while let Some(start) = out.to_ascii_lowercase().find("light-dark(") {
        let open = start + "light-dark".len();
        let end = crate::syntax::block_end(&out, open);
        let sides = split_outside(out[open + 1..end].strip_suffix(')')?, |c| c == ',');
        let side = String::from(*sides.get(usize::from(dark))?);
        out.replace_range(start..end, &side);
    }
    Some(out)
}

impl Context<'_> {
    /// The value with nothing left that depends on the element: variables,
    /// `currentcolor`, units and `calc()`. `None` when it is invalid.
    fn compute<'v>(
        &self,
        style: &ComputedStyle,
        name: &str,
        value: &'v str,
        first_pass: bool,
    ) -> Option<Cow<'v, str>> {
        let mut value = Cow::Borrowed(value);
        if value.contains('(') && ["var(", "env("].iter().any(|f| value.contains(f)) {
            // A missing variable makes the declaration `unset`, not absent.
            value = match self.vars.substitute(&value) {
                Some(text) if !text.trim().is_empty() => Cow::Owned(text),
                _ => return Some(Cow::Borrowed("unset")),
            };
        }
        let lower = value.to_ascii_lowercase();
        if lower.contains("light-dark(") {
            value = Cow::Owned(pick_scheme(&value, style.dark)?);
        }
        if style.dark
            && let Some(dark) = dark_system_color(&lower)
        {
            value = Cow::Borrowed(dark);
        }
        if lower.contains("currentcolor") {
            let Color { r, g, b, a } = match name {
                "color" => self.parent.color,
                _ => style.color,
            };
            let color = format!("#{r:02x}{g:02x}{b:02x}{a:02x}");
            value = Cow::Owned(replace_word(&value, "currentcolor", &color));
        }
        if ["vw", "vh", "vi", "vb", "vm", "rem", "cq"]
            .iter()
            .any(|unit| lower.contains(unit))
        {
            value = Cow::Owned(expand_units(&value, &self.units));
        }
        // Relative colours do their own arithmetic.
        if find_math(&lower, 0).is_some() && !lower.contains("(from ") {
            // In `font-size`, `em` is the parent's.
            let em = if first_pass {
                self.parent.font_size
            } else {
                style.font_size
            };
            value = Cow::Owned(expand_calc(&value, em)?);
        }
        Some(value)
    }

    /// Applies `matched`, which is in cascade order.
    fn style(
        &self,
        matched: &[(Rank, &Declaration)],
        urls: &mut BTreeMap<u32, String>,
    ) -> ComputedStyle {
        let mut style = ComputedStyle::inherit_from(self.parent);
        // The scheme, then font size and colour: the rest is worked out from them.
        for pass in 0..3 {
            let first_pass = pass < 2;
            for (at, (_, d)) in matched.iter().enumerate() {
                let name = d.name.as_str();
                let due = match name {
                    "color-scheme" => pass == 0,
                    "font-size" | "color" => pass == 1,
                    "font" => pass > 0,
                    "all" => true,
                    _ => pass == 2,
                };
                if !due || name.starts_with("--") || !is_known(name) {
                    continue;
                }
                let Some(value) = self.compute(&style, name, &d.value, first_pass) else {
                    continue;
                };
                let first = (style.font_size, style.color, style.dark);
                if value.eq_ignore_ascii_case("revert")
                    || value.eq_ignore_ascii_case("revert-layer")
                {
                    let lower = self.rolled_back(&matched[..at], matched[at].0, value.len() == 6);
                    let base = self.style(&lower, urls);
                    if name == "font" && first_pass {
                        style.font_size = base.font_size;
                    } else {
                        copy_property(&mut style, &base, name);
                    }
                } else if name == "all" {
                    style = if value.eq_ignore_ascii_case("inherit") {
                        self.parent.clone()
                    } else if value.eq_ignore_ascii_case("initial") {
                        ComputedStyle::INITIAL
                    } else {
                        ComputedStyle::inherit_from(self.parent)
                    };
                } else if name == "font" && first_pass {
                    // The size of the shorthand; the second pass does the rest.
                    let size = font_parts(&value).map_or(&*value, |parts| parts.size);
                    apply(&mut style, self.parent, "font-size", size);
                } else {
                    if (name.starts_with("background") || name.starts_with("mask"))
                        && value.contains('(')
                    {
                        collect_urls(&value, urls);
                    }
                    apply(&mut style, self.parent, name, &value);
                }
                if pass == 2 && matches!(name, "font" | "all") {
                    (style.font_size, style.color, style.dark) = first;
                }
            }
        }
        self.finish(&mut style);
        style
    }

    /// What `revert` (`origin`) or `revert-layer` at `rank` goes back to.
    fn rolled_back<'d>(
        &self,
        before: &[(Rank, &'d Declaration)],
        rank: Rank,
        origin: bool,
    ) -> Matched<'d> {
        before
            .iter()
            .filter(|(r, _)| match origin {
                true => r.0 == Level::UserAgent,
                false => (r.0, r.1, r.2) < (rank.0, rank.1, rank.2),
            })
            .copied()
            .collect()
    }

    fn finish(&self, style: &mut ComputedStyle) {
        for side in &mut style.border {
            side.color.get_or_insert(style.color);
        }
        // Behind clipped text of an inline element there is no background.
        if style.clip_text && style.layers.is_some() && style.display == Display::Inline {
            style.background = Color::TRANSPARENT;
        }
    }
}

/// Marks the elements of `doc` that some rule of `sheets` matches.
fn mark_matching(doc: &Document, sheets: &[Stylesheet], env: &Environment, dirty: &mut [bool]) {
    let rules = applying(sheets.iter().map(|s| (Level::Author, s)), env);
    if rules.is_empty() {
        return;
    }
    let buckets = &Buckets::new(&rules);
    let index = RuleIndex { rules, buckets };
    let mut names = alloc::vec![Names::default(); doc.len()];
    for node in doc.descendants(Document::ROOT) {
        let Some(element) = doc.element(node) else {
            continue;
        };
        let above = doc.parent(node).map_or_else(Names::default, |p| names[p.0]);
        names[node.0] = above.with(element);
        let Some(mark) = dirty.get_mut(node.0).filter(|mark| !**mark) else {
            continue;
        };
        let candidates = index.candidates(element, doc.hosted(node) != 0);
        *mark = candidates.into_iter().any(|(at, i)| {
            let rule = index.rules[at as usize].1;
            let selector: &Selector = &rule.selectors[i as usize];
            selector.fits(&above)
                && !matches!(selector.pseudo, Some(PseudoElement::Other))
                && (selector.trees_reached(doc, node).into_iter().flatten()).any(|(tree, _)| {
                    (match &rule.trees[..] {
                        [] => tree == 0,
                        trees => trees.binary_search(&tree).is_ok(),
                    }) && selector.matches_in(doc, node, tree)
                })
        });
    }
}

/// Runs the cascade over `doc` with the user-agent sheet and `author` sheets.
///
/// `@media` queries are evaluated for a 1024×768 viewport; callers that know
/// their real viewport should use [`cascade_with`].
pub fn cascade(doc: &Document, user_agent: &Stylesheet, author: &[Stylesheet]) -> StyleMap {
    cascade_with(doc, user_agent, author, 1024, 768)
}

/// [`cascade`] with `width`×`height` as the viewport for `@media` queries.
pub fn cascade_with(
    doc: &Document,
    user_agent: &Stylesheet,
    author: &[Stylesheet],
    width: i32,
    height: i32,
) -> StyleMap {
    let env = Environment {
        width,
        height,
        reduced_motion: false,
    };
    cascade_sized(doc, user_agent, author, &env, &BTreeMap::new())
}

/// [`cascade`] in a given environment, with the content sizes that the
/// containers of `@container` had in the last layout, by node. One that is
/// not there yet counts as large as the viewport.
pub fn cascade_sized(
    doc: &Document,
    user_agent: &Stylesheet,
    author: &[Stylesheet],
    env: &Environment,
    sizes: &BTreeMap<usize, (i32, i32)>,
) -> StyleMap {
    let cache = &mut RuleCache::default();
    cascade_cached(doc, user_agent, author, env, sizes, cache)
}

/// [`cascade_sized`] that keeps in `cache` what only depends on the sheets:
/// the caller empties it when they change.
pub fn cascade_cached(
    doc: &Document,
    user_agent: &Stylesheet,
    author: &[Stylesheet],
    env: &Environment,
    sizes: &BTreeMap<usize, (i32, i32)>,
    cache: &mut RuleCache,
) -> StyleMap {
    let all = doc.descendants(Document::ROOT);
    cascade_nodes(doc, user_agent, author, env, sizes, &all, None, cache)
}

/// [`cascade_cached`] that takes from `previous`, an earlier document and its
/// styles under the same environment, what did not change. `change` is what the
/// sheets are not the same in.
#[allow(clippy::too_many_arguments)]
pub fn cascade_after(
    doc: &Document,
    user_agent: &Stylesheet,
    author: &[Stylesheet],
    env: &Environment,
    sizes: &BTreeMap<usize, (i32, i32)>,
    previous: Option<(&Document, &StyleMap)>,
    change: &SheetChange,
    cache: &mut RuleCache,
) -> StyleMap {
    let all = doc.descendants(Document::ROOT);
    let last = previous.map(|(then, styles)| (then, styles, change));
    let styles = cascade_nodes(doc, user_agent, author, env, sizes, &all, last, cache);
    // For builds that check the browser against pages of the web.
    if option_env!("IRON_CHECK_LAYOUT").is_some() && previous.is_some() {
        let fresh = cascade_nodes(doc, user_agent, author, env, sizes, &all, None, cache);
        if let Some(&n) = all.iter().find(|&&n| !styles.same_style(&fresh, n)) {
            let mut path = Vec::new();
            let mut at = Some(n);
            while let Some(e) = at.and_then(|n| doc.element(n)) {
                let class = e.attr("class").unwrap_or("");
                path.push(format!("{}.{class}", e.tag));
                at = at.and_then(|n| doc.parent(n));
            }
            let texts = [&styles, &fresh].map(|map| format!("{:?}", map.get(n)));
            let same = texts[0].bytes().zip(texts[1].bytes());
            let at = same.take_while(|(a, b)| a == b).count().saturating_sub(60);
            let [kept, fresh] =
                texts.map(|text| text.chars().skip(at).take(160).collect::<String>());
            panic!("kept style is stale: {n:?} {path:?}\n kept {kept}\nfresh {fresh}");
        }
    }
    styles
}

/// [`cascade_cached`] of one element and those above it only.
pub fn cascade_of(
    doc: &Document,
    user_agent: &Stylesheet,
    author: &[Stylesheet],
    env: &Environment,
    sizes: &BTreeMap<usize, (i32, i32)>,
    node: NodeId,
    cache: &mut RuleCache,
) -> StyleMap {
    let mut line = alloc::vec![node];
    while let Some(above) = doc.parent(line[line.len() - 1]) {
        line.push(above);
    }
    line.reverse();
    let is_content = |id: &NodeId| doc.element(*id).is_some_and(|e| e.tag == TEMPLATE_CONTENT);
    if line[0] != Document::ROOT || line[..line.len() - 1].iter().any(is_content) {
        line.clear();
    }
    cascade_nodes(doc, user_agent, author, env, sizes, &line, None, cache)
}

/// Of `nodes`, where each comes after the one above it.
#[allow(clippy::too_many_arguments)]
fn cascade_nodes(
    doc: &Document,
    user_agent: &Stylesheet,
    author: &[Stylesheet],
    env: &Environment,
    sizes: &BTreeMap<usize, (i32, i32)>,
    nodes: &[NodeId],
    previous: Option<(&Document, &StyleMap, &SheetChange)>,
    cached: &mut RuleCache,
) -> StyleMap {
    let sheets = core::iter::once((Level::UserAgent, user_agent))
        .chain(author.iter().map(|s| (Level::Author, s)));
    let rules = applying(sheets, env);
    let now = (env.width, env.height, env.reduced_motion);
    if (cached.0.as_ref()).is_none_or(|c| (c.0, c.1, c.2) != now) {
        cached.0 = Some((now.0, now.1, now.2, Buckets::new(&rules)));
    }
    let Some((.., buckets)) = cached.0.as_ref() else {
        unreachable!()
    };
    let index = RuleIndex { rules, buckets };
    let viewport = (env.width, env.height);
    let base = Vars::root(author.iter());
    let mut root_font = ComputedStyle::INITIAL.font_size;
    let mut cache = VarsCache::new();
    let mut twins = BTreeMap::new();
    let mut seen = BTreeMap::new();
    let mut out = StyleMap {
        styles: alloc::vec![None; doc.len()],
        pseudo: BTreeMap::new(),
        urls: BTreeMap::new(),
        custom: alloc::vec![Rc::clone(&base); doc.len()],
        uses_containers: false,
        uncounted: BTreeMap::new(),
        sizes: sizes.clone(),
        dark_page: meta_dark(doc),
        quirks: doc.quirks,
        page: (viewport, root_font),
        reused: 0,
    };
    let mut reuse = previous
        .filter(|(_, old, _)| old.dark_page == out.dark_page && old.quirks == out.quirks)
        .and_then(|(then, old, change)| {
            let mut found = crate::restyle::dirty(then, doc, &buckets.deps)?;
            // Where rules that are gone did match, and where new ones do.
            mark_matching(then, &change.removed, env, &mut found.0);
            mark_matching(doc, &change.added, env, &mut found.0);
            Some((old, found))
        });
    if let Some((old, (_, deep))) = &mut reuse {
        // What is under a container that changed size is styled again.
        for &node in old.sizes.keys().chain(sizes.keys()) {
            if node < deep.len() && old.sizes.get(&node) != sizes.get(&node) {
                deep[node] = true;
            }
        }
        out.uses_containers = old.uses_containers;
        // May name images no longer used: loading one too many is harmless.
        out.urls = old.urls.clone();
    }
    // Of each element styled again: whether what it hands down differs.
    let mut handed = alloc::vec![(false, false); doc.len()];
    // Of each element, with its own.
    let mut names = alloc::vec![Names::default(); doc.len()];
    let mut default = Style::default();
    Rc::make_mut(&mut default).dark = out.dark_page;
    for &node in nodes {
        let Some(element) = doc.element(node) else {
            continue;
        };
        let above = doc.parent(node);
        if let Some((old, (dirty, deep))) = &mut reuse {
            let style = old.styles.get(node.0).and_then(Option::as_ref);
            deep[node.0] |= style.is_none() || above.is_some_and(|p| deep[p.0]);
            let inherits = above.is_some_and(|p| handed[p.0] != (false, false));
            if !dirty[node.0]
                && !deep[node.0]
                && !inherits
                && let Some(style) = style
            {
                names[node.0] = above
                    .map_or_else(Names::default, |p| names[p.0])
                    .with(element);
                if element.tag == "html" {
                    root_font = style.font_size;
                }
                out.styles[node.0] = Some(Rc::clone(style));
                out.custom[node.0] = Rc::clone(&old.custom[node.0]);
                for after in [false, true] {
                    let key = (node.0, after);
                    if let Some(text) = old.uncounted.get(&key).or_else(|| old.pseudo.get(&key)) {
                        out.pseudo.insert(key, text.clone());
                    }
                }
                out.reused += 1;
                continue;
            }
        }
        let parent = above
            .and_then(|p| out.styles[p.0].clone())
            .unwrap_or_else(|| Rc::clone(&default));
        let styles = &out.styles;
        let container = |name: Option<&str>, tall: bool| {
            let mut at = above;
            while let Some(node) = at {
                let style = styles[node.0].as_ref()?;
                let named = name.is_none_or(|name| {
                    let names = style.container_names.as_ref();
                    names.is_some_and(|names| names.iter().any(|n| n == name))
                });
                if named
                    && (style.container == Container::Size
                        || (style.container == Container::InlineSize && !tall))
                {
                    return Some(sizes.get(&node.0).copied().unwrap_or(viewport));
                }
                at = doc.parent(node);
            }
            None
        };

        let names_above = above.map_or_else(Names::default, |p| names[p.0]);
        names[node.0] = names_above.with(element);
        let mut lists: [Matched; 3] = Default::default();
        let mut current = (None, true);
        let mut best = [None::<(u8, Specificity)>; 3];
        let candidates = index.candidates(element, doc.hosted(node) != 0);
        // One more, past the end, to hand over the last rule.
        for (at, i) in candidates.into_iter().chain([(u32::MAX, 0)]) {
            if Some(at) != current.0 {
                for (list, found) in lists.iter_mut().zip(core::mem::take(&mut best)) {
                    if let (Some(weight), Some(rule)) = (found, current.0) {
                        add_rule(list, &index, rule as usize, weight);
                    }
                }
                let Some((_, rule)) = index.rules.get(at as usize) else {
                    break;
                };
                let mut holds = true;
                for condition in rule.conditions.iter().filter(|c| c.needs_container()) {
                    out.uses_containers = true;
                    holds &= condition.eval(env, &container) == Some(true);
                }
                current = (Some(at), holds);
            }
            if !current.1 {
                continue;
            }
            let (level, rule) = index.rules[at as usize];
            let selector: &Selector = &rule.selectors[i as usize];
            if !selector.fits(&names_above) {
                continue;
            }
            let target = match selector.pseudo {
                None => 0,
                Some(PseudoElement::Before) => 1,
                Some(PseudoElement::After) => 2,
                Some(PseudoElement::Other) => continue,
            };
            let specificity = selector.specificity();
            if level == Level::UserAgent {
                if best[target] < Some((1, specificity)) && selector.matches(doc, node) {
                    best[target] = Some((1, specificity));
                }
                continue;
            }
            for (tree, outer) in selector.trees_reached(doc, node).into_iter().flatten() {
                let from_there = match &rule.trees[..] {
                    [] => tree == 0,
                    trees => trees.binary_search(&tree).is_ok(),
                };
                if from_there
                    && best[target] < Some((outer, specificity))
                    && selector.matches_in(doc, node, tree)
                {
                    best[target] = Some((outer, specificity));
                }
            }
        }

        let hints = presentational_hints(doc, node);
        let inline = element.attr("style").map(parse_declarations);
        let inline = inline.unwrap_or_default();
        let [matched, generated @ ..] = &mut lists;
        let own = hints.iter().map(|d| (Level::Hint, d));
        let own = own.chain(inline.iter().map(|d| match d.important {
            true => (Level::InlineImportant, d),
            false => (Level::Inline, d),
        }));
        for (i, (level, d)) in own.enumerate() {
            matched.push(((level, 1, u32::MAX, (0, 0, 0), index.rules.len() + i), d));
        }
        matched.sort_by_key(|(rank, _)| *rank);

        let inherited = above.map_or(&base, |p| &out.custom[p.0]);
        let shared = !inline.iter().any(|d| d.name.starts_with("--"));
        let vars = Vars::child(inherited, &winners(matched), shared.then_some(&mut cache));
        let mut units = Units {
            viewport,
            root: root_font,
            container: viewport,
        };
        let by_container = matched.iter().any(|(_, d)| d.value.contains("cq"));
        if by_container {
            out.uses_containers = true;
            let width = container(None, false).unwrap_or(viewport).0;
            units.container = (width, container(None, true).unwrap_or(viewport).1);
        }
        let context = Context {
            parent: &parent,
            vars: &vars,
            units,
        };
        let is_root = above.is_none_or(|p| doc.element(p).is_none());
        // Elements with the same parent style and rules look the same. Hints
        // and inline declarations live no longer than this element.
        let own = !hints.is_empty() || !inline.is_empty();
        let alike = (!own && !by_container && !is_root).then(|| {
            let rules = matched.iter().map(|&(_, d)| core::ptr::from_ref(d));
            let rules: Vec<_> = rules.collect();
            (Rc::as_ptr(&parent), Rc::as_ptr(&vars), rules)
        });
        let twin = alike.as_ref().and_then(|key| twins.get(key)).cloned();
        let style: Style = twin.unwrap_or_else(|| {
            let mut style = context.style(matched, &mut seen);
            // A dark page writes in white unless told otherwise.
            if is_root && style.dark && style.color == Color::BLACK {
                style.color = Color::WHITE;
            }
            if let Some(accent) = style.accent {
                paint_accent(&mut style, element, accent);
            }
            note_images(&style, &seen, &mut out.urls);
            let style = Rc::new(style);
            if let Some(key) = alike
                && style.accent.is_none()
            {
                twins.insert(key, Rc::clone(&style));
            }
            style
        });
        if element.tag == "html" {
            root_font = style.font_size;
            // `rem` is measured by the root wherever it is used.
            if let Some((old, (_, deep))) = &mut reuse {
                let was = old.styles.get(node.0).and_then(Option::as_ref);
                deep[node.0] |= was.is_none_or(|w| w.font_size != root_font);
            }
        }

        for (after, list) in [false, true].into_iter().zip(generated) {
            list.sort_by_key(|(rank, _)| *rank);
            let Some((_, content)) = list.iter().rev().find(|(_, d)| d.name == "content") else {
                continue;
            };
            let context = Context {
                parent: &style,
                vars: &Vars::child(&vars, &winners(list), Some(&mut cache)),
                units: Units {
                    root: root_font,
                    ..units
                },
            };
            let value = context.vars.substitute(&content.value);
            let Some(text) = value.and_then(|v| parse_content(&v, element)) else {
                continue;
            };
            let own = context.style(list, &mut seen);
            note_images(&own, &seen, &mut out.urls);
            out.pseudo.insert((node.0, after), (Rc::new(own), text));
        }
        if let Some((old, (_, deep))) = &reuse {
            let was = old.styles.get(node.0).and_then(Option::as_ref);
            let new_vars = above.is_some_and(|p| handed[p.0].1)
                || old.custom.get(node.0).is_none_or(|v| !v.same_own(&vars));
            let changed = deep[node.0] || was != Some(&style);
            handed[node.0].0 |= changed;
            handed[node.0].1 = new_vars;
        }
        out.styles[node.0] = Some(style);
        out.custom[node.0] = vars;
    }
    if out
        .pseudo_texts()
        .any(|t| t.contains(crate::counters::CALL))
    {
        out.uncounted = out.pseudo.clone();
    }
    crate::counters::number(doc, &mut out);
    out.page.1 = root_font;
    out
}

/// The page's `accent-color` on the parts of a control the user agent draws.
fn paint_accent(style: &mut ComputedStyle, element: &ElementData, accent: Color) {
    let kind = element.attr("type").unwrap_or("");
    let checked = element.tag == "input" && element.attr("checked").is_some();
    if element.tag == "iron-thumb" {
        style.background = accent;
    } else if checked && !style.no_appearance && matches!(kind, "checkbox" | "radio") {
        style
            .border
            .iter_mut()
            .for_each(|side| side.color = Some(accent));
        match kind {
            "checkbox" => style.background = accent,
            _ => style.color = accent,
        }
    }
}

fn add_rule<'a>(
    list: &mut Matched<'a>,
    index: &RuleIndex<'a, '_>,
    at: usize,
    (outer, specificity): (u8, Specificity),
) {
    let (level, rule) = index.rules[at];
    for d in &rule.declarations {
        // Important declarations reverse the order of origins, trees and layers.
        let (level, outer, layer) = match (level, d.important) {
            (Level::UserAgent, true) => (Level::UserAgentImportant, 1, 0),
            (_, true) => (Level::AuthorImportant, 2 - outer, u32::MAX - rule.layer),
            (level, false) => (level, outer, rule.layer),
        };
        list.push(((level, outer, layer, specificity, at), d));
    }
}

/// The custom properties that win; `matched` is in cascade order.
fn winners<'a>(matched: &[(Rank, &'a Declaration)]) -> Winners<'a> {
    matched
        .iter()
        .filter(|(_, d)| d.name.starts_with("--"))
        .map(|(_, d)| (d.name.as_str(), d.value.as_str()))
        .collect()
}

/// Notes the addresses that `style` ended up with.
fn note_images(
    style: &ComputedStyle,
    seen: &BTreeMap<u32, String>,
    used: &mut BTreeMap<u32, String>,
) {
    for layers in [&style.layers, &style.mask].into_iter().flatten() {
        for layer in layers.iter() {
            if let BackgroundImage::Url(key) = layer.image
                && let Some(url) = seen.get(&key)
            {
                used.entry(key).or_insert_with(|| url.clone());
            }
        }
    }
}
