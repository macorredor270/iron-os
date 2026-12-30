//! What one layout leaves for the next of the same page: the measurements and
//! boxes of the parts that did not change.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use iron_css::{Layers, StyleMap};
use iron_dom::{Document, ElementData, NodeId, NodeKind};
use iron_font::FontBook;

use crate::{CACHED_BOXES, Cached, Face, ImageSizes};

#[derive(Default)]
pub struct Kept {
    /// The viewport and the fonts it was laid out with.
    of: Option<((i32, i32), Face, Rc<FontBook>)>,
    /// The natural sizes that images had, `None` if they were not there.
    pub(crate) images: BTreeMap<usize, Option<(i32, i32)>>,
    pub(crate) widths: BTreeMap<usize, (i32, i32)>,
    pub(crate) cell_widths: BTreeMap<usize, (i32, i32)>,
    pub(crate) boxes: (BTreeMap<usize, Vec<Cached>>, usize),
    pub(crate) fills: Vec<(u32, Rc<Layers>)>,
    /// The blocks worth keeping: see [`grains`].
    pub(crate) grains: Vec<bool>,
}

/// Most nodes in a block that is kept whole.
const GRAIN: u32 = 160;

/// The largest blocks of a moderate size, by node, none inside another: enough
/// to go fast over what did not change without copying it at every level.
fn grains(doc: &Document) -> Vec<bool> {
    let all = doc.descendants(Document::ROOT);
    let mut sizes = alloc::vec![1u32; doc.len()];
    for &n in all.iter().rev() {
        sizes[n.0] = 1 + doc.children(n).iter().map(|c| sizes[c.0]).sum::<u32>();
    }
    let mut out = alloc::vec![false; doc.len()];
    let mut inside = alloc::vec![false; doc.len()];
    for &n in &all {
        // Parents come first.
        if doc.parent(n).is_some_and(|p| inside[p.0]) {
            inside[n.0] = true;
            continue;
        }
        let whole = doc.element(n).is_some_and(|e| {
            // These are laid out by their table.
            !matches!(&*e.tag, "tr" | "tbody" | "thead" | "tfoot")
        });
        if whole && (4..=GRAIN).contains(&sizes[n.0]) {
            (out[n.0], inside[n.0]) = (true, true);
        }
    }
    out
}

/// How much of a node, and of all it holds, is as it was.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Same {
    Nothing,
    /// At most what only paints differs.
    Sizes,
    All,
}

/// Whether selectors read the attribute and layout does not: the styles say
/// what came of it.
fn unread(name: &str) -> bool {
    matches!(
        name,
        "class" | "style" | "id" | "role" | "title" | "accesskey" | "rel" | "target" | "tabindex"
    ) || name.starts_with("data-")
        || name.starts_with("aria-")
}

/// Whether two nodes are laid out alike, going by all but their styles.
pub fn same_kind(a: &NodeKind, b: &NodeKind) -> bool {
    fn read(e: &ElementData) -> impl Iterator<Item = (&str, &str)> {
        let all = e.attributes.iter().filter(|a| !unread(&a.name));
        all.map(|a| {
            // Of a link it matters that it is one.
            let link = a.name == "href" && a.value.starts_with("iron-form:");
            let value = match &*a.name {
                "href" if link => "form",
                "href" => "",
                _ => &*a.value,
            };
            (&*a.name, value)
        })
    }
    match (a, b) {
        (NodeKind::Element(a), NodeKind::Element(b)) => {
            a.tag == b.tag && a.namespace == b.namespace && read(a).eq(read(b))
        }
        (a, b) => a == b,
    }
}

impl Kept {
    /// Forgets what changed from the page `old`, the one laid out last, to
    /// `doc` with `styles`. Whether all of it is laid out as it was.
    pub fn follow(
        &mut self,
        old: Option<(&Document, &StyleMap)>,
        doc: &Document,
        styles: &StyleMap,
    ) -> bool {
        let Some((was, wore)) = old.filter(|(was, _)| was.quirks == doc.quirks) else {
            *self = Kept::default();
            return false;
        };
        // The nodes as such, then with all they hold.
        let mut own = alloc::vec![Same::Nothing; doc.len()];
        let mut whole = own.clone();
        // Parents come before their children.
        for &n in doc.descendants(Document::ROOT).iter().rev() {
            if n.0 >= was.len()
                || was.children(n) != doc.children(n)
                || !same_kind(&was.node(n).kind, &doc.node(n).kind)
            {
                continue;
            }
            own[n.0] = if wore.same_style(styles, n) {
                Same::All
            } else if wore.same_layout(styles, n) {
                Same::Sizes
            } else {
                Same::Nothing
            };
            let within = doc.children(n).iter().map(|c| whole[c.0]).min();
            whole[n.0] = own[n.0].min(within.unwrap_or(Same::All));
        }
        // Text knows the link it is in, however far up.
        let mut relinked = alloc::vec![false; doc.len()];
        for n in doc.descendants(Document::ROOT) {
            let Some(p) = doc.parent(n) else { continue };
            let link = |doc: &Document| {
                doc.element(p)
                    .is_some_and(|e| e.tag == "a" || e.attr("href").is_some())
            };
            let changed = || p.0 >= was.len() || !same_kind(&was.node(p).kind, &doc.node(p).kind);
            relinked[n.0] = relinked[p.0]
                || n.0 < was.len() && was.parent(n) != Some(p)
                || (link(doc) || p.0 < was.len() && link(was)) && changed();
        }
        // How a parent lays out its children shows in their measurements.
        let same = |n: usize, least: Same| {
            whole.get(n).is_some_and(|s| *s >= least)
                && doc
                    .parent(NodeId(n))
                    .is_none_or(|p| p == Document::ROOT || own[p.0] >= Same::Sizes)
        };
        self.widths.retain(|&n, _| same(n, Same::Sizes));
        self.cell_widths.retain(|&n, _| same(n, Same::Sizes));
        self.boxes
            .0
            .retain(|&n, _| relinked.get(n) == Some(&false) && same(n, Same::All));
        self.boxes.1 = self.boxes.0.values().map(Vec::len).sum();
        self.fills
            .retain(|(owner, _)| own.get(*owner as usize - 1) == Some(&Same::All));
        let top = doc.children(Document::ROOT);
        was.children(Document::ROOT) == top && top.iter().all(|n| whole[n.0] >= Same::Sizes)
    }

    /// Gets ready for a layout with other sizes or images.
    pub(crate) fn start(
        &mut self,
        doc: &Document,
        images: ImageSizes<'_>,
        viewport: (i32, i32),
        (face, fonts): (Face, &Rc<FontBook>),
    ) {
        let same = |of: &((i32, i32), Face, Rc<FontBook>)| {
            of.0 == viewport && of.1 == face && Rc::ptr_eq(&of.2, fonts)
        };
        if !self.of.as_ref().is_some_and(same) || self.boxes.1 >= CACHED_BOXES {
            *self = Kept::default();
            self.of = Some((viewport, face, Rc::clone(fonts)));
            self.grains = grains(doc);
            return;
        }
        self.grains = grains(doc);
        let changed: Vec<usize> = self
            .images
            .iter()
            .filter(|(n, size)| images(NodeId(**n)) != **size)
            .map(|(n, _)| *n)
            .collect();
        for n in changed {
            self.images.remove(&n);
            let mut at = Some(NodeId(n)).filter(|n| n.0 < doc.len());
            while let Some(node) = at {
                self.widths.remove(&node.0);
                self.cell_widths.remove(&node.0);
                if let Some(held) = self.boxes.0.remove(&node.0) {
                    self.boxes.1 -= held.len();
                }
                at = doc.parent(node);
            }
        }
    }
}
