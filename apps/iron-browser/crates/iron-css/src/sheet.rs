//! Style sheets: rules, nesting, conditional groups, layers and `@property`.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::animation::{self, Keyframes};
use crate::apply::{font_weight, is_known, parse_display};
use crate::color::parse_color;
use crate::media::{Condition, condition, parse_container, parse_media_list};
use crate::selector::{Selector, parse_nested_list, parse_selector};
use crate::syntax::{
    block_body, block_end, bracketed, call, find_top, ident, split_outside, string, strip_comments,
    url, words,
};
use crate::values::{Units, expand_calc, expand_units, parse_size};

/// Largest accepted text, in bytes; the sheets of a page count together.
pub const MAX_SHEET: usize = 8 << 20;
/// Largest number of rules kept.
pub const MAX_RULES: usize = 1 << 17;
/// Blocks nested deeper than this are dropped.
const MAX_DEPTH: u8 = 32;

/// Separates the sheets of a page in one text, so that a brace missing in
/// one of them does not swallow the next.
pub(crate) const SHEET_END: char = '\u{1}';
/// Around the numbers of the shadow trees a sheet is for, before its text.
pub(crate) const SHEET_TREES: char = '\u{2}';

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    /// Lower-case property name, logical ones already as physical.
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub selectors: Rc<Vec<Selector>>,
    pub declarations: Vec<Declaration>,
    /// Order of its `@layer`, later ones win; `u32::MAX` outside any layer.
    pub layer: u32,
    /// What `@media` and `@container` ask for; all must hold.
    pub conditions: Rc<Vec<Condition>>,
    /// The shadow trees it is for, sorted; none when it is for the page.
    pub trees: Rc<[u32]>,
}

/// An `@property` registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    pub name: String,
    pub inherits: bool,
    pub initial: Option<String>,
}

/// An `@font-face` with something to download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFace {
    /// In lower case, like [`crate::ComputedStyle::families`].
    pub family: String,
    /// The addresses in formats that can be read, best first.
    pub sources: Vec<String>,
    pub weights: (u16, u16),
    pub italic: bool,
    /// `unicode-range`; empty for every character.
    pub ranges: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Stylesheet {
    /// Shared by the copies of a sheet.
    pub rules: Rc<Vec<Rule>>,
    pub keyframes: Vec<Keyframes>,
    pub properties: Vec<Property>,
    pub fonts: Vec<FontFace>,
}

/// `margin-inline-start` → `margin-left`: only left-to-right horizontal text
/// is laid out, so every logical side has one physical name.
// shortcut: `direction: rtl` and vertical writing modes do not swap sides.
fn physical(name: &str) -> Option<String> {
    if let Some(corner) = name
        .strip_prefix("border-")
        .and_then(|r| r.strip_suffix("-radius"))
    {
        let side = match corner {
            "start-start" => "top-left",
            "start-end" => "top-right",
            "end-end" => "bottom-right",
            "end-start" => "bottom-left",
            _ => return None,
        };
        return Some(alloc::format!("border-{side}-radius"));
    }
    if let Some(prefix) = ["", "min-", "max-"]
        .into_iter()
        .find(|p| matches!(name.strip_prefix(p), Some("inline-size" | "block-size")))
    {
        let axis = if name.ends_with("inline-size") {
            "width"
        } else {
            "height"
        };
        return Some(alloc::format!("{prefix}{axis}"));
    }
    if name.starts_with("inset-") {
        return Some(String::from(match name {
            "inset-inline-start" => "left",
            "inset-inline-end" => "right",
            "inset-block-start" => "top",
            "inset-block-end" => "bottom",
            _ => return None,
        }));
    }
    let prefixes = [
        "margin-",
        "padding-",
        "border-",
        "scroll-margin-",
        "scroll-padding-",
    ];
    let prefix = prefixes.into_iter().find(|p| name.starts_with(p))?;
    for (logical, side) in [
        ("inline-start", "left"),
        ("inline-end", "right"),
        ("block-start", "top"),
        ("block-end", "bottom"),
    ] {
        if let Some(rest) = name[prefix.len()..].strip_prefix(logical) {
            return Some(alloc::format!("{prefix}{side}{rest}"));
        }
    }
    None
}

/// `name: value !important`.
fn parse_declaration(text: &str) -> Option<Declaration> {
    let (raw_name, value) = text.split_once(':')?;
    let raw_name = raw_name.trim();
    // Custom properties are case-sensitive (`--Mhs7de` ≠ `--mhs7de`).
    let custom = raw_name.starts_with("--");
    let (name, rest) = ident(raw_name)?;
    if !rest.is_empty() {
        return None;
    }
    let mut value = value.trim();
    let mut important = false;
    if let Some(i) = value.rfind('!')
        && value[i + 1..].trim().eq_ignore_ascii_case("important")
    {
        important = true;
        value = value[..i].trim_end();
    }
    // Only a custom property may be empty.
    if value.is_empty() && !custom {
        return None;
    }
    let name = if custom {
        name
    } else {
        let lower = name.to_ascii_lowercase();
        let lower = lower
            .strip_prefix("-webkit-")
            .filter(|n| unprefixed(n))
            .map_or(lower.clone(), String::from);
        physical(&lower).unwrap_or(lower)
    };
    Some(Declaration {
        name,
        value: String::from(value),
        important,
    })
}

/// Properties whose `-webkit-` name means the same as the plain one.
fn unprefixed(name: &str) -> bool {
    [
        "align-",
        "animation",
        "appearance",
        "background-size",
        "border-radius",
        "box-shadow",
        "box-sizing",
        "isolation",
        "outline",
        "outline-color",
        "outline-offset",
        "outline-style",
        "outline-width",
        "clip-path",
        "filter",
        "flex",
        "justify-content",
        "mask",
        "opacity",
        "order",
        "transform",
        "transition",
        "user-select",
        "will-change",
    ]
    .iter()
    .any(|p| name.starts_with(p))
}

/// Parses a declaration block body (`a: b; c: d !important`).
pub fn parse_declarations(text: &str) -> Vec<Declaration> {
    let stripped = text.contains("/*").then(|| strip_comments(text));
    split_outside(stripped.as_deref().unwrap_or(text), |c| c == ';')
        .into_iter()
        .filter_map(parse_declaration)
        .collect()
}

struct Layer {
    name: String,
    parent: usize,
}

struct Parser {
    sheet: Stylesheet,
    /// Every layer named so far; the first is the page itself, no layer.
    layers: Vec<Layer>,
    /// The shadow trees the sheet being read is for.
    trees: Rc<[u32]>,
}

/// Where a block is.
#[derive(Clone)]
struct Scope {
    /// The selectors of the rule around it: what `&` means.
    parents: Option<Rc<Vec<Selector>>>,
    conditions: Rc<Vec<Condition>>,
    layer: usize,
    depth: u8,
}

/// Parses a stylesheet. Oversized input is truncated to [`MAX_SHEET`].
pub fn parse_stylesheet(text: &str) -> Stylesheet {
    let mut parser = Parser::new();
    for part in cut(text).split(SHEET_END) {
        parser.part(part);
    }
    let ranks = parser.ranks();
    parser.sheet.rank(&ranks);
    parser.sheet
}

/// `text` without what goes over [`MAX_SHEET`].
fn cut(text: &str) -> &str {
    let mut end = text.len().min(MAX_SHEET);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

// shortcut: not collision-proof; a page that makes two of its own sheets
// collide only keeps its own old style.
fn fingerprint(text: &str) -> (usize, u64) {
    let mix = |h: u64, v: u64| (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    let (words, rest) = text.as_bytes().as_chunks::<8>();
    let hash = words.iter().fold(0, |h, w| mix(h, u64::from_le_bytes(*w)));
    (
        text.len(),
        rest.iter().fold(hash, |h, &b| mix(h, u64::from(b))),
    )
}

/// The author sheets of a page, each one parsed only when it is new.
#[derive(Default, Clone)]
pub struct PageSheets {
    /// The length and hash of each text: a page holds megabytes of CSS, and
    /// the document has the text already.
    parts: Rc<Vec<(usize, u64)>>,
    sheets: Rc<Vec<Stylesheet>>,
    /// Which of them name layers.
    layered: Rc<Vec<usize>>,
}

/// The sheets that a page lost and got.
#[derive(Default)]
pub struct SheetChange {
    pub(crate) removed: Vec<Stylesheet>,
    pub(crate) added: Vec<Stylesheet>,
}

impl PageSheets {
    /// Takes the text of [`crate::collect_author_css`]; whether it changed.
    pub fn update(&mut self, css: &str) -> bool {
        self.update_from(css, None)
    }

    /// [`PageSheets::update`] sharing with `other` the rules of the texts both hold.
    pub fn update_from(&mut self, css: &str, other: Option<&PageSheets>) -> bool {
        let css = cut(css);
        let found: Vec<(usize, u64)> = css.split(SHEET_END).map(fingerprint).collect();
        if *self.parts == found {
            return false;
        }
        let parts = Rc::unwrap_or_clone(core::mem::take(&mut self.parts));
        let sheets = Rc::unwrap_or_clone(core::mem::take(&mut self.sheets));
        let (mut kept, mut keys) = (Vec::new(), Vec::new());
        let mut old: BTreeMap<(usize, u64), Stylesheet> = parts.into_iter().zip(sheets).collect();
        // The order of a layer depends on every sheet that names one.
        let mut layers = Parser::new();
        let mut layered = Vec::new();
        for (part, key) in css.split(SHEET_END).zip(found) {
            let named = |w: &[u8]| w.eq_ignore_ascii_case(b"@layer");
            kept.push(if part.as_bytes().windows(6).any(named) {
                layered.push(kept.len());
                layers.part(part);
                core::mem::take(&mut layers.sheet)
            } else {
                let shared = || {
                    let other = other?;
                    let at = other.parts.iter().position(|k| *k == key)?;
                    // A layered one is ranked among the sheets of its page.
                    let sheet = &other.sheets[at];
                    Some(sheet.clone())
                };
                old.remove(&key)
                    .or_else(shared)
                    .unwrap_or_else(|| parse_stylesheet(part))
            });
            keys.push(key);
        }
        let ranks = layers.ranks();
        for &at in &layered {
            let sheet: &mut Stylesheet = &mut kept[at];
            sheet.rank(&ranks);
        }
        self.parts = Rc::new(keys);
        self.sheets = Rc::new(kept);
        self.layered = Rc::new(layered);
        true
    }

    /// What changed since `old`; `None` when it may reach elements that none
    /// of those rules match: the order of layers, registered properties.
    pub fn since(&self, old: &PageSheets) -> Option<SheetChange> {
        if self.parts == old.parts {
            return Some(SheetChange::default());
        }
        if old.sheets.is_empty() {
            return None;
        }
        let same = |a: &mut dyn Iterator<Item = (&(usize, u64), &(usize, u64))>| {
            a.take_while(|(a, b)| a == b).count()
        };
        let ahead = same(&mut old.parts.iter().zip(self.parts.iter()));
        let rest = old.parts.len().min(self.parts.len()) - ahead;
        let behind = same(&mut (old.parts.iter().rev().zip(self.parts.iter().rev())).take(rest));
        let between = |page: &PageSheets| {
            let range = ahead..page.sheets.len() - behind;
            let sheets = &page.sheets[range.clone()];
            let plain = !page.layered.iter().any(|at| range.contains(at))
                && sheets.iter().all(|sheet| sheet.properties.is_empty());
            plain.then(|| sheets.to_vec())
        };
        Some(SheetChange {
            removed: between(old)?,
            added: between(self)?,
        })
    }

    pub fn sheets(&self) -> &[Stylesheet] {
        &self.sheets
    }
}

impl Stylesheet {
    /// Changes the number of each rule's layer for its order.
    fn rank(&mut self, ranks: &[u32]) {
        for rule in Rc::make_mut(&mut self.rules) {
            rule.layer = ranks[rule.layer as usize];
        }
    }
}

impl Parser {
    fn new() -> Self {
        Parser {
            sheet: Stylesheet::default(),
            layers: alloc::vec![Layer {
                name: String::new(),
                parent: 0,
            }],
            trees: Rc::default(),
        }
    }

    /// Adds the rules of one sheet.
    fn part(&mut self, sheet: &str) {
        let (trees, sheet) = sheet
            .strip_prefix(SHEET_TREES)
            .and_then(|rest| rest.split_once(SHEET_TREES))
            .unwrap_or(("", sheet));
        let mut trees: Vec<u32> = trees.split(',').filter_map(|t| t.parse().ok()).collect();
        trees.sort_unstable();
        self.trees = trees.into();
        self.block(
            &strip_comments(sheet),
            &Scope {
                parents: None,
                conditions: Rc::default(),
                layer: 0,
                depth: 0,
            },
        );
    }

    /// The layer `a.b.c` below `parent`; an empty name makes a new one.
    fn layer(&mut self, parent: usize, name: &str) -> usize {
        let mut at = parent;
        for part in name.split('.') {
            let part = part.trim();
            let found = self
                .layers
                .iter()
                .skip(1)
                .position(|l| l.parent == at && !part.is_empty() && l.name == part);
            at = match found {
                Some(i) => i + 1,
                None => {
                    self.layers.push(Layer {
                        name: String::from(part),
                        parent: at,
                    });
                    self.layers.len() - 1
                }
            };
        }
        at
    }

    /// The order of each layer: a layer's own rules come after (and so win
    /// over) those of the layers inside it.
    fn ranks(&self) -> Vec<u32> {
        fn visit(layers: &[Layer], at: usize, next: &mut u32, out: &mut [u32], depth: u8) {
            for (i, layer) in layers.iter().enumerate().skip(1) {
                if layer.parent == at && depth < 64 {
                    visit(layers, i, next, out, depth + 1);
                }
            }
            out[at] = *next;
            *next += 1;
        }
        let mut out = alloc::vec![0; self.layers.len()];
        visit(&self.layers, 0, &mut 0, &mut out, 0);
        out[0] = u32::MAX;
        out
    }

    fn flush(&mut self, scope: &Scope, pending: &mut Vec<Declaration>) {
        if let Some(selectors) = &scope.parents
            && !pending.is_empty()
            && self.sheet.rules.len() < MAX_RULES
        {
            Rc::make_mut(&mut self.sheet.rules).push(Rule {
                selectors: Rc::clone(selectors),
                declarations: core::mem::take(pending),
                layer: scope.layer as u32,
                conditions: Rc::clone(&scope.conditions),
                trees: Rc::clone(&self.trees),
            });
        }
        pending.clear();
    }

    /// Reads a sheet or the body of a block: rules, at-rules and, inside a
    /// style rule, declarations.
    fn block(&mut self, text: &str, scope: &Scope) {
        if scope.depth > MAX_DEPTH {
            return;
        }
        let nested = scope.parents.is_some();
        let mut pending = Vec::new();
        let mut pos = 0;
        while pos < text.len() {
            let rest = text[pos..].trim_start_matches(|c: char| {
                c.is_ascii_whitespace() || c == '\u{feff}' || (nested && c == ';')
            });
            pos = text.len() - rest.len();
            if rest.is_empty() {
                break;
            }
            if let Some(tail) = rest
                .strip_prefix("<!--")
                .or_else(|| rest.strip_prefix("-->"))
            {
                pos = text.len() - tail.len();
                continue;
            }
            let custom = rest.starts_with("--")
                && ident(rest).is_some_and(|(_, tail)| tail.trim_start().starts_with(':'));
            let ends: &[u8] = match rest.as_bytes()[0] {
                b'@' => b"{;",
                _ if custom && nested => b";",
                _ if nested => b"{;",
                _ => b"{",
            };
            let end = find_top(rest, 0, ends).unwrap_or(rest.len());
            let block = rest[end..].starts_with('{');
            let after = if block {
                block_end(rest, end)
            } else {
                (end + 1).min(rest.len())
            };
            pos += after;
            let head = rest[..end].trim();
            let body = block.then(|| block_body(rest, end, after));
            if let Some(rule) = head.strip_prefix('@') {
                self.flush(scope, &mut pending);
                self.at_rule(rule, body, scope);
            } else if let Some(body) = body {
                self.flush(scope, &mut pending);
                if let Some(selectors) = parse_nested_list(head, scope.parents.as_ref()) {
                    let inner = Scope {
                        parents: Some(Rc::new(selectors)),
                        depth: scope.depth + 1,
                        ..scope.clone()
                    };
                    self.block(body, &inner);
                }
            } else if nested {
                pending.extend(parse_declaration(head));
            }
        }
        self.flush(scope, &mut pending);
    }

    fn at_rule(&mut self, rule: &str, body: Option<&str>, scope: &Scope) {
        let Some((name, prelude)) = ident(rule) else {
            return;
        };
        let name = name.to_ascii_lowercase();
        let prelude = prelude.trim();
        let mut inner = Scope {
            depth: scope.depth + 1,
            ..scope.clone()
        };
        let Some(body) = body else {
            // `@layer a, b;` fixes the order up front.
            if name == "layer" {
                for name in split_outside(prelude, |c| c == ',') {
                    self.layer(scope.layer, name);
                }
            }
            return;
        };
        match name.as_str() {
            "media" | "container" => {
                let condition = if name == "media" {
                    parse_media_list(prelude)
                } else {
                    parse_container(prelude)
                };
                if condition != Condition::Known(true) {
                    Rc::make_mut(&mut inner.conditions).push(condition);
                }
                self.block(body, &inner);
            }
            "supports" => {
                if supports(prelude) {
                    self.block(body, &inner);
                }
            }
            "layer" => {
                inner.layer = self.layer(scope.layer, prelude);
                self.block(body, &inner);
            }
            // shortcut: `@scope (.card) to (.x)` applies below its root with
            // no lower limit; `@starting-style` has no effect.
            "scope" => {
                let root = bracketed(prelude).map(|(inside, _)| inside);
                inner.parents = root
                    .and_then(|r| parse_nested_list(r, scope.parents.as_ref()))
                    .map(Rc::new)
                    .or(inner.parents);
                self.block(body, &inner);
            }
            "keyframes" | "-webkit-keyframes" => {
                let name = string(prelude).or_else(|| ident(prelude));
                if let Some((name, _)) = name {
                    self.sheet
                        .keyframes
                        .push(animation::parse_keyframes(&name, body));
                }
            }
            "font-face" => self.sheet.fonts.extend(font_face(body)),
            "property" => {
                let list = parse_declarations(body);
                let find = |name: &str| {
                    list.iter()
                        .find(|d| d.name == name)
                        .map(|d| d.value.as_str())
                };
                self.sheet.properties.push(Property {
                    name: prelude.to_string(),
                    inherits: find("inherits") != Some("false"),
                    initial: find("initial-value").map(String::from),
                });
            }
            _ => {}
        }
    }
}

fn font_face(body: &str) -> Option<FontFace> {
    let list = parse_declarations(body);
    let find = |name: &str| {
        let found = list.iter().rev().find(|d| d.name == name);
        found.map(|d| d.value.trim())
    };
    let family = find("font-family")?;
    let family = string(family).map_or_else(|| String::from(family), |(name, _)| name);
    let sources: Vec<String> = split_outside(find("src")?, |c| c == ',')
        .into_iter()
        .filter(|source| {
            let format = source
                .rfind(')')
                .and_then(|_| source.split("format(").nth(1));
            !format.is_some_and(|f| f.contains("svg") || f.contains("embedded"))
        })
        .filter_map(url)
        .collect();
    if sources.is_empty() {
        return None;
    }
    let weights = find("font-weight").unwrap_or("normal");
    let mut weights = words(weights)
        .into_iter()
        .filter_map(|w| font_weight(w, 400));
    let low = weights.next().unwrap_or(400);
    let high = weights.next().unwrap_or(low);
    let ranges = find("unicode-range").unwrap_or("").split(',');
    let ranges = ranges.filter_map(|range| {
        let range = range.trim();
        let range = range
            .strip_prefix("U+")
            .or_else(|| range.strip_prefix("u+"))?;
        let hex = |text: &str| u32::from_str_radix(text.trim(), 16).ok();
        Some(match range.split_once('-') {
            Some((from, to)) => (hex(from)?, hex(to)?),
            // `4??` is every code from 400 to 4ff.
            None => (
                hex(&range.replace('?', "0"))?,
                hex(&range.replace('?', "f"))?,
            ),
        })
    });
    Some(FontFace {
        family: family.to_lowercase(),
        sources,
        weights: (low.min(high), low.max(high)),
        italic: find("font-style").is_some_and(|s| s != "normal"),
        ranges: ranges.collect(),
    })
}

/// Whether an `@supports` condition (or `CSS.supports()`) holds.
pub fn supports(text: &str) -> bool {
    let tree = condition(text, &|leaf| {
        if let Some(selector) = call(leaf, "selector") {
            return Condition::Known(parse_selector(selector).is_some());
        }
        let Some((inside, "")) = bracketed(leaf) else {
            return Condition::Known(false);
        };
        Condition::Known(match inside.split_once(':') {
            Some((name, value)) => supports_declaration(name, value),
            None => false,
        })
    });
    tree.matches(0, 0)
}

/// Whether `name: value` is something the cascade acts on.
pub fn supports_declaration(name: &str, value: &str) -> bool {
    let name = name.trim();
    if name.starts_with("--") {
        return true;
    }
    let Some(d) = parse_declaration(&alloc::format!("{name}:{value}")) else {
        return false;
    };
    let lower = d.value.to_ascii_lowercase();
    let wide = matches!(
        lower.as_str(),
        "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    );
    if lower.contains("var(") || (wide && is_known(&d.name)) {
        return true;
    }
    let units = Units {
        viewport: (1000, 1000),
        root: 16,
        container: (1000, 1000),
    };
    let color = || parse_color(&lower).is_some() || lower == "currentcolor";
    match d.name.as_str() {
        "display" => parse_display(&lower).is_some(),
        "position" => matches!(
            lower.as_str(),
            "static" | "relative" | "absolute" | "fixed" | "sticky"
        ),
        "color" | "background-color" => color(),
        name if name.starts_with("border") && name.ends_with("color") => color(),
        "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" | "top"
        | "right" | "bottom" | "left" => {
            matches!(lower.as_str(), "auto" | "none")
                || parse_size(&lower, 16).is_some()
                || expand_calc(&expand_units(&lower, &units), 16)
                    .is_some_and(|v| parse_size(&v, 16).is_some())
        }
        "grid-template-rows" | "grid-template-columns" => !words(&lower)
            .iter()
            .any(|w| matches!(*w, "subgrid" | "masonry")),
        name => is_known(name),
    }
}

#[cfg(test)]
mod page_sheets_tests {
    use super::*;

    #[test]
    fn only_a_changed_text_counts_as_a_change() {
        let mut page = PageSheets::default();
        let text = alloc::format!("a{{color:red}}{SHEET_END}b{{width:1px}}");
        assert!(page.update(&text));
        assert!(!page.update(&text));
        assert!(page.update(&text.replace("1px", "2px")));
        assert_eq!(page.sheets().len(), 2);
        let mut copy = PageSheets::default();
        copy.update_from(&text, Some(&page));
        let mut again = PageSheets::default();
        again.update_from(&text, Some(&copy));
        assert!(Rc::ptr_eq(
            &copy.sheets()[0].rules,
            &again.sheets()[0].rules
        ));
    }
}
