//! What a change to the document can restyle: what the selectors in force
//! depend on, and the elements whose style may differ from last time.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use iron_dom::{Document, ElementData, NodeId};

use crate::selector::{Combinator, Compound, PseudoClass, Selector};

const TAG: u8 = 0;
const CLASS: u8 = 1;
const ID: u8 = 2;
const ATTR: u8 = 3;

type Names = BTreeSet<(u8, String)>;

/// What matching looks at besides an element and those above it.
#[derive(Default)]
pub(crate) struct Deps {
    /// Some selector looks at siblings or positions.
    structural: bool,
    empty: bool,
    /// Names asked of an earlier sibling.
    sibling: Names,
    /// Names in `:nth-child(… of …)`: they count siblings on both sides.
    of: Names,
    has: BTreeSet<Has>,
    /// What the style of the elements below depends on: names asked of another
    /// element than the subject, or read from above it, each with who asks.
    above: BTreeMap<(u8, String), Askers>,
    /// The same for a name of each such element that looks at its siblings,
    /// its position or what is in it.
    positional: BTreeMap<(u8, String), Askers>,
    /// For those without one: it may be any element.
    above_any: Askers,
    /// Names of the elements that an element put after their siblings can
    /// restyle: matching there counts from the end.
    forward: Names,
    /// The same, for those only named by their parent: `.list > :last-child`.
    forward_under: Names,
    forward_any: bool,
}

/// Which elements some selectors are about.
#[derive(Default, Clone)]
struct Askers {
    /// A name of each.
    keys: Keys,
    /// The selectors about elements without one.
    unnamed: Vec<(Rc<Vec<Selector>>, u32)>,
}

/// With more selectors to try than these on each element, everything under a
/// change is styled again.
const MANY: usize = 40;

impl Askers {
    fn add(&mut self, (list, at): (&Rc<Vec<Selector>>, u32)) {
        let subject = list[at as usize].parts.first().and_then(|(_, c)| key(c));
        match subject {
            Some((kind, name)) => drop(self.keys.0[usize::from(kind)].insert(name)),
            None => self.add_unnamed(list, at),
        }
    }

    fn add_unnamed(&mut self, list: &Rc<Vec<Selector>>, at: u32) {
        let same = |(l, a): &(Rc<Vec<Selector>>, u32)| *a == at && Rc::ptr_eq(l, list);
        if self.unnamed.len() <= MANY && !self.unnamed.iter().any(same) {
            self.unnamed.push((list.clone(), at));
        }
    }

    fn join(&mut self, other: &Askers) {
        for (mine, names) in self.keys.0.iter_mut().zip(&other.keys.0) {
            mine.extend(names.iter().cloned());
        }
        for (list, at) in &other.unnamed {
            self.add_unnamed(list, *at);
        }
    }

    fn is_empty(&self) -> bool {
        self.unnamed.is_empty() && self.keys.0.iter().all(BTreeSet::is_empty)
    }

    /// Whether one of them is, or was, about `node`.
    fn ask(&self, old: &Document, new: &Document, node: NodeId, e: &ElementData) -> bool {
        self.keys.any_of(e)
            || self.unnamed.iter().any(|(list, at)| {
                let selector = &list[*at as usize];
                selector.matches(new, node) || node.0 < old.len() && selector.matches(old, node)
            })
    }
}

/// One `:has()`, as far as a change can reach it.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Has {
    /// A name of its subject or of an element the subject is inside; `None`
    /// when there is none: any element may be the subject.
    anchor: Option<(u8, String)>,
    /// The names inside.
    names: Names,
    /// One name of the element the argument ends on: a subtree put in or
    /// taken out without it changes no match.
    last: Option<(u8, String)>,
    /// It depends on more than names.
    any: bool,
    /// It looks at siblings, so the subject may come before the change.
    sideways: bool,
    /// Set when each element the argument is about is named and judged by
    /// itself: a change of attributes elsewhere changes no match.
    only: Option<Vec<(u8, String)>>,
}

fn lower(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// The selector lists inside `p`.
fn nested(p: &PseudoClass) -> Vec<&Selector> {
    match p {
        PseudoClass::Is { any, .. } => any.iter().collect(),
        PseudoClass::Not(list)
        | PseudoClass::Host(list)
        | PseudoClass::HostContext(list)
        | PseudoClass::Slotted(list)
        | PseudoClass::Nth { of: list, .. } => list.iter().collect(),
        PseudoClass::Has(list) => list.iter().map(|(_, s)| s).collect(),
        _ => Vec::new(),
    }
}

fn valued(name: &str, value: &str) -> (u8, String) {
    (ATTR, lower(&alloc::format!("{name}={value}")))
}

/// A name an element must have to match `c`.
fn key(c: &Compound) -> Option<(u8, String)> {
    let id = c.ids.first().map(|n| (ID, lower(n)));
    let class = || c.classes.first().map(|n| (CLASS, lower(n)));
    let attribute = || c.attributes.first().map(|a| (ATTR, lower(a.name())));
    let tag = || c.tag.as_ref().map(|t| (TAG, lower(t)));
    id.or_else(class).or_else(attribute).or_else(tag)
}

fn names(c: &Compound, out: &mut Names) {
    out.extend(c.tag.iter().map(|t| (TAG, lower(t))));
    out.extend(c.classes.iter().map(|n| (CLASS, lower(n))));
    out.extend(c.ids.iter().map(|n| (ID, lower(n))));
    let attributes = c.attributes.iter();
    // With the value when it asks for one: other values change nothing.
    out.extend(attributes.map(|a| match a.exact() {
        Some(value) => valued(a.name(), value),
        None => (ATTR, lower(a.name())),
    }));
    for p in &c.pseudos {
        match p {
            // The attributes that states are read from.
            PseudoClass::State(_) => {
                let read = [
                    "href",
                    "checked",
                    "selected",
                    "disabled",
                    "readonly",
                    "contenteditable",
                    "required",
                    "placeholder",
                    "value",
                    "iron-focus",
                    "open",
                    "type",
                ];
                out.extend(read.map(|n| (ATTR, String::from(n))));
            }
            PseudoClass::Lang(_) => {
                out.insert((ATTR, String::from("lang")));
            }
            _ => {}
        }
        for s in nested(p) {
            for (_, c) in &s.parts {
                names(c, out);
            }
        }
    }
}

impl Deps {
    /// Adds the selector at `at` in `list`.
    pub(crate) fn add(&mut self, list: &Rc<Vec<Selector>>, at: u32) {
        let selector = &list[at as usize];
        self.add_inside(selector, None);
        self.add_above(selector, false, (list, at));
        self.add_forward(selector);
    }

    /// `outer` names the element that the rightmost compound is on, or one
    /// that element is inside.
    fn add_inside(&mut self, selector: &Selector, outer: Option<(u8, String)>) {
        for (i, (how, c)) in selector.parts.iter().enumerate() {
            // Its own name, else that of the nearest compound it is inside of.
            let above = || {
                let up = selector.parts[i + 1..].iter();
                up.take_while(|(how, _)| matches!(how, Combinator::Descendant | Combinator::Child))
                    .find_map(|(_, c)| key(c))
            };
            let own = key(c)
                .or_else(above)
                .or_else(|| outer.clone().filter(|_| i == 0));
            if i > 0 && matches!(how, Combinator::Next | Combinator::Later) {
                self.structural = true;
                names(c, &mut self.sibling);
            }
            for p in &c.pseudos {
                match p {
                    PseudoClass::Empty => self.empty = true,
                    PseudoClass::Nth { of, .. } => {
                        self.structural = true;
                        for (_, c) in of.iter().flat_map(|s| &s.parts) {
                            names(c, &mut self.of);
                        }
                    }
                    PseudoClass::Has(list) => {
                        for (how, inner) in list {
                            let sideways = matches!(how, Combinator::Next | Combinator::Later);
                            let mut has = Has {
                                anchor: own.clone(),
                                names: Names::new(),
                                last: inner.parts.first().and_then(|(_, c)| {
                                    let asked = c.attributes.first();
                                    let asked = asked.and_then(|a| Some((a.name(), a.exact()?)));
                                    let valued = asked.map(|(n, v)| valued(n, v));
                                    let classed = !c.ids.is_empty() || !c.classes.is_empty();
                                    valued.filter(|_| !classed).or_else(|| key(c))
                                }),
                                any: sideways,
                                sideways,
                                only: local_names(inner),
                            };
                            has.look_at(inner);
                            self.has.insert(has);
                        }
                    }
                    _ => {}
                }
                let same = matches!(p, PseudoClass::Is { .. } | PseudoClass::Not(_));
                for s in nested(p) {
                    self.add_inside(s, own.clone().filter(|_| same));
                }
            }
        }
    }
}

/// A name per compound of `s`, when whether an element matches one depends on
/// that element alone.
fn local_names(s: &Selector) -> Option<Vec<(u8, String)>> {
    let alone = |p: &PseudoClass| {
        matches!(p, PseudoClass::Not(_) | PseudoClass::Is { .. })
            && (nested(p).iter()).all(|s| s.parts.len() == 1 && s.parts[0].1.pseudos.is_empty())
    };
    let name = |c: &Compound| key(c).filter(|_| c.pseudos.iter().all(alone));
    s.parts.iter().map(|(_, c)| name(c)).collect()
}

/// Whether what `c` matches depends on the siblings after it.
fn looks_forward(c: &Compound) -> bool {
    let beside = |how: &Combinator| matches!(how, Combinator::Next | Combinator::Later);
    c.pseudos.iter().any(|p| {
        // `:has(+ …)` asks a later sibling; what is under it is followed apart.
        matches!(p, PseudoClass::Has(list) if list.iter().any(|(how, s)| {
            beside(how) || s.parts.iter().skip(1).any(|(how, _)| beside(how))
        })) || matches!(p, PseudoClass::Nth { from_end: true, .. })
            || nested(p)
                .iter()
                .any(|s| s.parts.iter().any(|(_, c)| looks_forward(c)))
    })
}

/// Whether what `c` matches depends on siblings or children.
fn positioned(c: &Compound) -> bool {
    c.pseudos.iter().any(|p| {
        matches!(
            p,
            PseudoClass::Empty | PseudoClass::Nth { .. } | PseudoClass::Has(_)
        ) || nested(p).iter().any(|s| {
            (s.parts.iter()).any(|(how, c)| {
                matches!(how, Combinator::Next | Combinator::Later) || positioned(c)
            })
        })
    })
}

impl Deps {
    /// Who asks about what is under `e` when its position changes.
    fn moved(&self, e: &ElementData) -> Askers {
        let mut out = self.above_any.clone();
        for name in own_names(e) {
            if let Some(askers) = self.positional.get(&name) {
                out.join(askers);
            }
        }
        out
    }

    fn add_forward(&mut self, selector: &Selector) {
        let parts = &selector.parts;
        for (mut i, (_, c)) in parts.iter().enumerate() {
            for s in c.pseudos.iter().flat_map(nested) {
                if s.parts.len() > 1 {
                    self.add_forward(s);
                }
            }
            if !looks_forward(c) {
                continue;
            }
            // This element, and the later siblings that hang on it.
            loop {
                let up = parts.get(i + 1);
                match key(&parts[i].1) {
                    Some(name) => drop(self.forward.insert(name)),
                    None => match up.filter(|(how, _)| *how == Combinator::Child) {
                        Some((_, parent)) if key(parent).is_some() => {
                            self.forward_under.extend(key(parent));
                        }
                        _ => self.forward_any = true,
                    },
                }
                if i == 0 || !matches!(parts[i].0, Combinator::Next | Combinator::Later) {
                    break;
                }
                i -= 1;
            }
        }
    }

    /// `whole` is the selector that `selector` is in, or itself.
    fn add_above(&mut self, selector: &Selector, outer: bool, whole: (&Rc<Vec<Selector>>, u32)) {
        let note = |above: &mut BTreeMap<_, Askers>, c: &Compound| {
            let mut found = Names::new();
            names(c, &mut found);
            for name in found {
                above.entry(name).or_default().add(whole);
            }
        };
        // The subject comes first.
        for (i, (_, c)) in selector.parts.iter().enumerate() {
            let above = outer || i > 0;
            if above {
                note(&mut self.above, c);
                let sibling = selector
                    .parts
                    .get(i + 1)
                    .is_some_and(|(how, _)| matches!(how, Combinator::Next | Combinator::Later));
                if sibling || positioned(c) {
                    match key(c) {
                        Some(name) => self.positional.entry(name).or_default().add(whole),
                        None => self.above_any.add(whole),
                    }
                }
            }
            for p in &c.pseudos {
                // States and languages may come from an ancestor.
                if matches!(p, PseudoClass::State(_) | PseudoClass::Lang(_)) {
                    note(&mut self.above, c);
                }
                for s in nested(p) {
                    self.add_above(s, above, whole);
                }
            }
        }
    }
}

impl Has {
    fn look_at(&mut self, selector: &Selector) {
        for (i, (how, c)) in selector.parts.iter().enumerate() {
            let sideways = i > 0 && matches!(how, Combinator::Next | Combinator::Later);
            self.sideways |= sideways;
            self.any |= sideways
                || c.tag.is_none()
                    && c.ids.is_empty()
                    && c.classes.is_empty()
                    && c.attributes.is_empty()
                || c.pseudos
                    .iter()
                    .any(|p| matches!(p, PseudoClass::Empty | PseudoClass::Nth { .. }));
            names(c, &mut self.names);
        }
    }
}

/// The names that `old` and `new` do not share.
fn changed(old: &ElementData, new: &ElementData) -> Names {
    let all = |e: &ElementData| {
        let mut out = Names::new();
        out.insert((TAG, lower(&e.tag)));
        for a in &e.attributes {
            let name = lower(&a.name);
            if name == "class" {
                let classes = a.value.split_ascii_whitespace();
                out.extend(classes.map(|c| (CLASS, lower(c))));
            } else if name == "id" {
                out.insert((ID, lower(&a.value)));
            }
        }
        out
    };
    let mut out: Names = all(old).symmetric_difference(&all(new)).cloned().collect();
    for (one, other) in [(old, new), (new, old)] {
        let differs = one
            .attributes
            .iter()
            .filter(|a| !(other.attributes.iter()).any(|b| a.name == b.name && a.value == b.value));
        for a in differs {
            out.insert((ATTR, lower(&a.name)));
            out.insert(valued(&a.name, &a.value));
        }
    }
    out
}

fn elements(doc: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let children = doc.children(node).iter().copied();
    children.filter(|&c| doc.element(c).is_some())
}

fn is_empty(doc: &Document, node: NodeId) -> bool {
    doc.children(node).iter().all(|&c| {
        doc.element(c).is_none()
            && !matches!(&doc.node(c).kind, iron_dom::NodeKind::Text(t) if !t.is_empty())
    })
}

/// The names of one element.
fn own_names(e: &ElementData) -> Names {
    changed(&ElementData::default(), e)
}

fn same_subtree(old: &Document, a: NodeId, new: &Document, b: NodeId) -> bool {
    old.node(a).kind == new.node(b).kind
        && old.children(a).len() == new.children(b).len()
        && (old.children(a).iter().zip(new.children(b)))
            .all(|(&a, &b)| same_subtree(old, a, new, b))
}

/// Marks what may answer differently after a change at `node` to a `:has()`
/// that `hit` picks: its subjects above the change, or before one of those.
/// `None` when that is anything.
fn mark_subjects(
    new: &Document,
    node: NodeId,
    deps: &Deps,
    hit: impl Fn(&Has) -> bool,
) -> Option<Vec<NodeId>> {
    let mut out = Vec::new();
    let hits: Vec<&Has> = deps.has.iter().filter(|h| hit(h)).collect();
    if hits.is_empty() {
        return Some(out);
    }
    if hits.iter().any(|h| h.anchor.is_none()) {
        return None;
    }
    // Without building its names: this runs for every sibling up the tree.
    let anchor = |n: NodeId, sideways_only: bool| {
        new.element(n).is_some_and(|e| {
            let hits = hits.iter().filter(|h| h.sideways || !sideways_only);
            hits.filter_map(|h| h.anchor.as_ref())
                .any(|(kind, name)| match *kind {
                    TAG => e.tag.eq_ignore_ascii_case(name),
                    CLASS => (e.attr("class").unwrap_or("").split_ascii_whitespace())
                        .any(|c| c.eq_ignore_ascii_case(name)),
                    ID => e.id().is_some_and(|id| id.eq_ignore_ascii_case(name)),
                    _ => (e.attributes.iter()).any(|a| a.name.eq_ignore_ascii_case(name)),
                })
        })
    };
    let sideways = hits.iter().any(|h| h.sideways);
    let mut at = Some(node);
    while let Some(n) = at {
        at = new.parent(n);
        let Some(parent) = at else { break };
        // Later siblings of a subject hang on it through `+` and `~`.
        let mut after = false;
        for c in elements(new, parent) {
            let subject = match c == n {
                true => anchor(c, false),
                false => sideways && !after && anchor(c, true),
            };
            if subject {
                out.push(c);
                if deps.structural {
                    out.extend(elements(new, parent).skip_while(|&s| s != c).skip(1));
                }
            }
            after |= c == n;
        }
    }
    Some(out)
}

/// The names of the elements in the subtrees at `roots`.
fn names_under<'a>(doc: &Document, roots: impl Iterator<Item = &'a usize>) -> Names {
    let all = roots.flat_map(|&n| doc.descendants(NodeId(n)));
    all.filter_map(|n| doc.element(n))
        .flat_map(own_names)
        .collect()
}

/// The elements of `new` to style again, each with all under it. `None` when
/// that cannot be told: everything is.
/// Whether `new` holds everything matching reads in `old`.
fn unchanged(old: &Document, new: &Document) -> bool {
    core::ptr::eq(old, new)
        || old.len() == new.len()
            && old.quirks == new.quirks
            && (0..new.len()).map(NodeId).all(|n| {
                old.parent(n) == new.parent(n)
                    && old.children(n) == new.children(n)
                    && old.tree(n) == new.tree(n)
                    && old.hosted(n) == new.hosted(n)
                    && old.is_defined(n) == new.is_defined(n)
                    && old.node(n).kind == new.node(n).kind
            })
}

pub(crate) fn dirty(old: &Document, new: &Document, deps: &Deps) -> Option<(Vec<bool>, Vec<bool>)> {
    let has = !deps.has.is_empty();
    // `dirty` elements are styled again; all that is under `deep` ones too.
    let mut dirty = alloc::vec![false; new.len()];
    let mut deep = alloc::vec![false; new.len()];
    // Nothing changed: nothing to style again, shadow trees or not.
    if unchanged(old, new) {
        return Some((dirty, deep));
    }
    // What to ask of the elements under some that changed.
    let mut below: BTreeMap<usize, Askers> = BTreeMap::new();
    fn ask(below: &mut BTreeMap<usize, Askers>, node: NodeId, askers: &Askers) {
        if !askers.is_empty() {
            below.entry(node.0).or_default().join(askers);
        }
    }
    // Its place among its siblings, or what is in it, may count.
    let moved = |below: &mut BTreeMap<usize, Askers>, dirty: &mut [bool], c: NodeId| {
        dirty[c.0] = true;
        if let Some(e) = new.element(c) {
            ask(below, c, &deps.moved(e));
        }
    };
    for node in new.descendants(Document::ROOT) {
        let element = new.element(node);
        if element.is_none() && node != Document::ROOT {
            continue;
        }
        // Each shadow tree has rules of its own.
        if node.0 < old.len()
            && (old.tree(node), old.hosted(node)) != (new.tree(node), new.hosted(node))
        {
            deep[node.0] = true;
        }
        // New to the document, or somewhere else in it.
        if node.0 >= old.len() || old.parent(node) != new.parent(node) {
            deep[node.0] = true;
            if node.0 >= old.len() {
                continue;
            }
        }
        if old.is_defined(node) != new.is_defined(node) {
            deep[node.0] = true;
            if let Some(parent) = new.parent(node) {
                deep[parent.0] = true;
            }
        }
        if let (Some(was), Some(is)) = (old.element(node), element)
            && was != is
        {
            dirty[node.0] = true;
            let names = changed(was, is);
            // The parts of a table read its attributes.
            // Those of a shadow tree read its host, and it styles the parts.
            for askers in names.iter().filter_map(|name| deps.above.get(name)) {
                ask(&mut below, node, askers);
            }
            deep[node.0] |= new.hosted(node) != 0
                || matches!(is.tag.as_str(), "table" | "colgroup" | "col" | "tr");
            let (was, is) = (own_names(was), own_names(is));
            let hit = |h: &Has| {
                let named = |n| was.contains(n) || is.contains(n);
                !names.is_disjoint(&h.names)
                    && (h.only.as_ref()).is_none_or(|only| only.iter().any(named))
            };
            for c in mark_subjects(new, node, deps, hit)? {
                moved(&mut below, &mut dirty, c);
            }
            if let Some(parent) = new.parent(node) {
                if !names.is_disjoint(&deps.of) {
                    deep[parent.0] = true;
                } else if !names.is_disjoint(&deps.sibling) {
                    let later = elements(new, parent).skip_while(|&c| c != node);
                    later.for_each(|c| moved(&mut below, &mut dirty, c));
                }
            }
        }
        // Generated widgets get new numbers each time: a twin in the same
        // place changes nothing for the others.
        let twins = elements(old, node).count() == elements(new, node).count()
            && (elements(old, node).zip(elements(new, node)))
                .all(|(a, b)| a == b || same_subtree(old, a, new, b));
        if twins {
            for (a, b) in elements(old, node).zip(elements(new, node)) {
                deep[b.0] |= a != b;
            }
        } else {
            if deps.structural {
                // Those that stay ahead of everything new or gone only see a
                // change in what selectors count from the end.
                let same = (elements(old, node).zip(elements(new, node)))
                    .take_while(|(a, b)| a == b)
                    .count();
                let appended = same == elements(old, node).count();
                let all = deps.forward_any
                    || (new.element(node))
                        .is_some_and(|e| !own_names(e).is_disjoint(&deps.forward_under));
                for (i, c) in elements(new, node).enumerate() {
                    let ahead = appended && i < same && !all;
                    if ahead
                        && (new.element(c)).is_none_or(|e| own_names(e).is_disjoint(&deps.forward))
                    {
                        continue;
                    }
                    moved(&mut below, &mut dirty, c);
                }
            }
            if has {
                let before: BTreeSet<usize> = elements(old, node).map(|c| c.0).collect();
                let after: BTreeSet<usize> = elements(new, node).map(|c| c.0).collect();
                let mut gone = names_under(old, before.difference(&after));
                gone.extend(names_under(new, after.difference(&before)));
                let hit = |h: &Has| h.any || h.last.as_ref().is_none_or(|n| gone.contains(n));
                for c in mark_subjects(new, node, deps, hit)? {
                    moved(&mut below, &mut dirty, c);
                }
            }
        }
        if (deps.empty || has) && is_empty(old, node) != is_empty(new, node) {
            for c in mark_subjects(new, node, deps, |h| h.any)? {
                moved(&mut below, &mut dirty, c);
            }
            moved(&mut below, &mut dirty, node);
            if deps.structural
                && let Some(parent) = new.parent(node)
            {
                for c in elements(new, parent) {
                    moved(&mut below, &mut dirty, c);
                }
            }
        }
    }
    if !below.is_empty() {
        let mut asked: Vec<Option<Rc<Askers>>> = alloc::vec![None; new.len()];
        for node in new.descendants(Document::ROOT) {
            let from = new.parent(node).and_then(|p| asked[p.0].clone());
            if let (Some(askers), Some(e)) = (&from, new.element(node))
                && !dirty[node.0]
            {
                dirty[node.0] = askers.ask(old, new, node, e);
            }
            asked[node.0] = match below.remove(&node.0) {
                Some(mut askers) => {
                    if let Some(from) = &from {
                        askers.join(from);
                    }
                    // Those of a shadow tree see their host in other ways.
                    if askers.unnamed.len() > MANY || new.hosted(node) != 0 {
                        deep[node.0] = true;
                    }
                    Some(Rc::new(askers))
                }
                None => from,
            };
        }
    }
    Some((dirty, deep))
}

/// Names to look for in elements, by kind.
#[derive(Default, Clone)]
struct Keys([BTreeSet<String>; 4]);

impl Keys {
    /// Whether `e` has any of them.
    fn any_of(&self, e: &ElementData) -> bool {
        let has = |kind: u8, name: &str| {
            let set = &self.0[usize::from(kind)];
            !set.is_empty()
                && match name.bytes().any(|b| b.is_ascii_uppercase()) {
                    true => set.contains(&lower(name)),
                    false => set.contains(name),
                }
        };
        has(TAG, &e.tag)
            || (e.attr("class").unwrap_or("").split_ascii_whitespace()).any(|c| has(CLASS, c))
            || e.id().is_some_and(|id| has(ID, id))
            || e.attributes.iter().any(|a| has(ATTR, &a.name))
    }
}

#[cfg(test)]
mod tests {
    use alloc::collections::BTreeMap;
    use alloc::format;

    use iron_dom::{Attribute, NodeKind};

    use super::*;
    use crate::{Environment, RuleCache, StyleMap, USER_AGENT_CSS, parse_stylesheet};

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    const TAGS: [&str; 5] = ["div", "p", "span", "ul", "li"];

    fn attribute(name: &str, value: &str) -> Attribute {
        Attribute {
            name: String::from(name),
            value: String::from(value),
        }
    }

    fn mutate(dom: &mut Document, random: &mut Random) {
        let all = dom.descendants(Document::ROOT);
        let elements: Vec<NodeId> = all
            .into_iter()
            .filter(|&n| dom.element(n).is_some_and(|e| e.tag != "html"))
            .collect();
        let node = elements[random.below(elements.len())];
        let other = elements[random.below(elements.len())];
        let body = elements[0];
        match random.below(9) {
            0..=2 => {
                let (name, value) = match random.below(6) {
                    0 => ("id", String::from(["x", "y"][random.below(2)])),
                    1 => ("style", format!("--g:{}px;width:2em", random.below(9))),
                    2 => ("data-k", format!("{}", random.below(3))),
                    3 => ("lang", String::from(["es", "en"][random.below(2)])),
                    _ => {
                        let classes = ["a", "b", "c", "d", "e"];
                        let one = classes[random.below(5)];
                        ("class", format!("{one} {}", classes[random.below(5)]))
                    }
                };
                if let NodeKind::Element(e) = &mut dom.node_mut(node).kind {
                    let had = e.remove_attr(name);
                    if !had || random.below(2) == 0 {
                        e.attributes.push(attribute(name, &value));
                    }
                }
            }
            3 => {
                let new = dom.append_element(node, TAGS[random.below(5)], Vec::new());
                if random.below(2) == 0 {
                    dom.insert_before(node, new, dom.children(node).first().copied());
                }
            }
            4 if node != body => dom.detach(node),
            5 => {
                let under = |mut n: NodeId| loop {
                    if n == node {
                        break true;
                    }
                    match dom.parent(n) {
                        Some(p) => n = p,
                        None => break false,
                    }
                };
                if node != body && !under(other) {
                    dom.insert(other, node);
                }
            }
            // A twin takes its place, as regenerated widgets do.
            7 if node != body && dom.children(node).is_empty() => {
                if let (Some(parent), Some(e)) = (dom.parent(node), dom.element(node)) {
                    let (tag, attributes) = (e.tag.clone(), e.attributes.clone());
                    let twin = dom.append_element(parent, &tag, attributes);
                    dom.insert_before(parent, twin, Some(node));
                    dom.detach(node);
                }
            }
            6 => {
                dom.node_mut(node).children.clear();
            }
            _ => {
                dom.append_text(node, "t");
            }
        }
    }

    fn assert_same(dom: &Document, a: &StyleMap, b: &StyleMap, what: &str) {
        for node in dom.descendants(Document::ROOT) {
            let tag = dom.element(node).map(|e| (&e.tag, &e.attributes));
            assert_eq!(a.get(node), b.get(node), "{what} {node:?} {tag:?}");
            for after in [false, true] {
                assert_eq!(a.pseudo(node, after), b.pseudo(node, after), "{what}");
            }
            for name in ["--g", "--h"] {
                let (a, b) = (a.custom_property(node, name), b.custom_property(node, name));
                assert_eq!(a, b, "{what} {node:?}");
            }
        }
    }

    const SHEETS: [&str; 8] = [
        ".a{color:red} .a .b{margin-left:3px} .c > p{padding:2px} [data-k='1']{width:5px} \
             #x span{height:4px} :root{--g:1px} .d{--h:var(--g);margin:var(--g)} \
             p::before{content:'-'} :lang(es){font-style:italic}",
        ".a + p{color:blue} .b ~ .c span{width:7px} li:nth-child(2){color:green} \
             div:empty{height:9px} :empty + li{width:1px} \
             span:nth-last-child(odd of .e){margin-top:1px} .d:first-child{width:3px}",
        "div:has(.e){border:1px solid} ul:has(> li.a) span{color:red} .a:not(.b .c){height:2px}",
        "li:first-child span{width:11px} .e:empty ~ p b{width:12px} p + div span{height:13px} \
             .a:nth-child(2) > .b{width:14px} :disabled span{width:15px} .c{font-size:20px} \
             html.d p{width:2rem} :root.e{font-size:30px}",
        "div:has(> :first-child){width:8px} p:has(+ .a){color:red} \
             ol{counter-reset:n} li{counter-increment:n} li::after{content:counter(n)}",
        "div{container-type:inline-size} .a{width:10cqw} @container (min-width:300px){.b{color:red}}",
        ":root:has(.a[data-k='1']) p{width:4px} :has(> .b:not([lang=es]) span.c){height:5px} \
             :has(> [data-k]:not(.d) .e) p{margin-left:6px} .a:has(.e){border:2px solid} ul:not(:has(> li)) p{width:2px} .d:has(~ .b) span{color:red} \
             p:is(.c:has(span)){height:3px} .b:has(:empty) + p{width:9px} \
             .c > :has(.e){margin-top:2px} #x :has(~ span) p{height:6px} \
             :has(> [data-k='1']) > .d{height:7px} [lang=es] ~ p{width:6px}",
        "li:last-child{color:red} .a:nth-last-child(2) + p{width:4px} .c > :last-child{height:1px} \
             div:only-child span{width:3px} :is(.b:last-of-type .e){margin-top:5px} \
             .d:nth-last-child(2) ~ span{height:8px} ul:last-child > li{width:9px}",
    ];

    /// Sheets come and go while the document changes.
    #[test]
    fn matches_a_full_cascade_after_other_sheets() {
        let agent = parse_stylesheet(USER_AGENT_CSS);
        let env = Environment {
            width: 800,
            height: 600,
            reduced_motion: false,
        };
        let extra = [
            "@layer a{.a{color:blue}} @layer b{.a{color:green}}",
            "@layer b{p{margin:9px}} .b{margin-left:1px!important}",
            "@property --g{syntax:'*';inherits:false;initial-value:2px}",
            "@media (max-width:300px){p{color:red}} html{font-size:18px} li{margin:1rem}",
            "p::after{content:'+'} .c{--g:7px} span:not(.a){height:1px}",
        ];
        let texts: Vec<&str> = SHEETS.into_iter().chain(extra).collect();
        let mut reused = 0;
        for seed in 1..150 {
            let mut random = Random(seed * 0x9e37_79b9);
            let mut dom = Document::new();
            let html = dom.append_element(Document::ROOT, "html", Vec::new());
            let body = dom.append_element(html, "body", Vec::new());
            for i in 0..40 {
                let all = dom.descendants(body);
                let parent = all[random.below(all.len())];
                dom.append_element(parent, TAGS[i % 5], Vec::new());
            }
            let mut on = alloc::vec![random.below(texts.len()), random.below(texts.len())];
            let mut page = crate::PageSheets::default();
            let sizes = BTreeMap::new();
            let mut last: Option<(Document, StyleMap, crate::PageSheets)> = None;
            for step in 0..60 {
                match random.below(4) {
                    0 | 1 => on.insert(random.below(on.len() + 1), random.below(texts.len())),
                    2 if on.len() > 1 => drop(on.remove(random.below(on.len()))),
                    _ => {}
                }
                for _ in 0..random.below(3) {
                    mutate(&mut dom, &mut random);
                }
                let css: Vec<&str> = on.iter().map(|&i| texts[i]).collect();
                page.update(&css.join("\u{1}"));
                let change = last.as_ref().and_then(|l| page.since(&l.2));
                let previous = (last.as_ref()).filter(|_| change.is_some());
                let previous = previous.map(|l| (&l.0, &l.1));
                let change = change.unwrap_or_default();
                let mut cache = RuleCache::default();
                let author = page.sheets();
                let next = crate::cascade_after(
                    &dom, &agent, author, &env, &sizes, previous, &change, &mut cache,
                );
                let full = crate::cascade_sized(&dom, &agent, author, &env, &sizes);
                assert_same(&dom, &next, &full, &format!("{seed} {step} {on:?}"));
                reused += next.reused;
                last = Some((dom.clone(), next, page.clone()));
            }
        }
        assert!(reused > 10_000, "{reused}");
    }

    #[test]
    fn matches_a_full_cascade_after_mutations() {
        let sheets = SHEETS;
        let agent = parse_stylesheet(USER_AGENT_CSS);
        let env = Environment {
            width: 800,
            height: 600,
            reduced_motion: false,
        };
        let mut reused = 0;
        for (mask, seed) in (1..256).flat_map(|mask| (1..5).map(move |seed| (mask, seed))) {
            let mut sizes = BTreeMap::new();
            let author: Vec<_> = (0..sheets.len())
                .filter(|i| mask & (1 << (i % 8)) != 0)
                .map(|i| parse_stylesheet(sheets[i]))
                .collect();
            let mut random = Random(seed * 0x9e37_79b9 + mask);
            let mut dom = Document::new();
            let html = dom.append_element(Document::ROOT, "html", Vec::new());
            let body = dom.append_element(html, "body", Vec::new());
            for i in 0..30 {
                let all = dom.descendants(body);
                let parent = all[random.below(all.len())];
                dom.append_element(parent, TAGS[i % 5], Vec::new());
            }
            let mut cache = RuleCache::default();
            let mut old = dom.clone();
            let mut map = crate::cascade_cached(&dom, &agent, &author, &env, &sizes, &mut cache);
            for step in 0..150 {
                for _ in 0..=random.below(3) {
                    mutate(&mut dom, &mut random);
                }
                if random.below(3) == 0 {
                    let at = random.below(dom.len());
                    sizes.insert(at, (100 + random.below(400) as i32, 100));
                }
                let previous = Some((&old, &map));
                let next = crate::cascade_after(
                    &dom,
                    &agent,
                    &author,
                    &env,
                    &sizes,
                    previous,
                    &Default::default(),
                    &mut cache,
                );
                let full = crate::cascade_sized(&dom, &agent, &author, &env, &sizes);
                assert_same(&dom, &next, &full, &format!("{mask} {seed} {step}"));
                reused += next.reused;
                map = next;
                old = dom.clone();
            }
        }
        assert!(reused > 10_000, "{reused}");
    }

    #[test]
    fn an_unchanged_document_with_a_shadow_tree_is_reused() {
        let sheet = [parse_stylesheet(
            "div{container-type:inline-size;--g:1px} p{margin:var(--g)} p:first-child{color:red} \
             @container (min-width:300px){p{width:5px}} div:has(> p) + span{height:2px}",
        )];
        let agent = parse_stylesheet(USER_AGENT_CSS);
        let env = Environment {
            width: 800,
            height: 600,
            reduced_motion: false,
        };
        let mut dom = Document::new();
        let html = dom.append_element(Document::ROOT, "html", Vec::new());
        let div = dom.append_element(html, "div", Vec::new());
        let p = dom.append_element(div, "p", Vec::new());
        dom.append_element(html, "span", Vec::new());
        dom.set_hosted(div, 1);
        dom.set_tree(p, 1);
        let mut cache = RuleCache::default();
        let mut sizes = BTreeMap::new();
        let mut map = crate::cascade_cached(&dom, &agent, &sheet, &env, &sizes, &mut cache);
        for width in [100, 400, 400] {
            sizes.insert(div.0, (width, 10));
            let copy = dom.clone();
            let previous = Some((&copy, &map));
            let next = crate::cascade_after(
                &dom,
                &agent,
                &sheet,
                &env,
                &sizes,
                previous,
                &Default::default(),
                &mut cache,
            );
            let full = crate::cascade_sized(&dom, &agent, &sheet, &env, &sizes);
            assert_same(&dom, &next, &full, &format!("{width}"));
            assert!(next.reused > 0);
            map = next;
        }
    }
}
