//! The boxes of a page that scroll by themselves.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use iron_dom::NodeId;
use iron_layout::{Layout, LayoutBox, Rect};

/// How far each box is scrolled, by node.
pub type Offsets = BTreeMap<usize, (i32, i32)>;

/// A scrolling box as it is shown, in document coordinates.
#[derive(Debug, Clone, Copy)]
pub struct Scroller {
    pub node: NodeId,
    /// Its padding box.
    pub pad: Rect,
    /// What of it the boxes around let see.
    pub shown: Rect,
    pub at: (i32, i32),
    pub max: (i32, i32),
}

/// `layout` with the boxes at `offsets`, which are clamped to what they hold.
pub fn apply(layout: &mut Layout, offsets: &mut Offsets) {
    for (&node, at) in offsets.iter_mut() {
        *at = layout.scroll_box(NodeId(node), at.0, at.1).unwrap_or(*at);
    }
}

fn scrolls(b: &LayoutBox) -> bool {
    b.node.is_some() && b.style.scrolls && b.style.clips
}

fn cut(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Rect {
        x,
        y,
        w: ((a.x + a.w).min(b.x + b.w) - x).max(0),
        h: ((a.y + a.h).min(b.y + b.h) - y).max(0),
    }
}

fn scroller(b: &LayoutBox, clip: Option<Rect>, offsets: &Offsets) -> Option<Scroller> {
    let node = b.node.filter(|_| scrolls(b))?;
    let pad = b.padding_box();
    let at = offsets.get(&node.0).copied().unwrap_or_default();
    // An offset never passes the overflow, so this is the size before it.
    let (w, h) = b.scroll_size();
    Some(Scroller {
        node,
        pad,
        shown: clip.map_or(pad, |c| cut(c, pad)),
        at,
        max: ((w + at.0 - pad.w).max(0), (h + at.1 - pad.h).max(0)),
    })
}

/// The scrolling boxes around what `hit` picks, the innermost first; `None`
/// if nothing is picked. A box picked by its own text counts as around it.
pub fn around(
    layout: &Layout,
    offsets: &Offsets,
    hit: &dyn Fn(&LayoutBox) -> (bool, bool),
) -> Option<Vec<Scroller>> {
    fn walk(
        b: &LayoutBox,
        clip: Option<Rect>,
        offsets: &Offsets,
        hit: &dyn Fn(&LayoutBox) -> (bool, bool),
        out: &mut Vec<Scroller>,
    ) -> bool {
        let (itself, inside) = hit(b);
        if inside {
            out.extend(scroller(b, clip, offsets));
        }
        if itself || inside {
            return true;
        }
        let inner = if b.style.clips {
            let pad = b.padding_box();
            Some(clip.map_or(pad, |c| cut(c, pad)))
        } else {
            clip
        };
        let found = b.children.iter().any(|c| walk(c, inner, offsets, hit, out));
        if found {
            out.extend(scroller(b, clip, offsets));
        }
        found
    }
    let mut out = Vec::new();
    walk(layout.root.as_ref()?, None, offsets, hit, &mut out).then_some(out)
}

/// Every scrolling box, the topmost and innermost first.
pub fn all(layout: &Layout, offsets: &Offsets) -> Vec<Scroller> {
    fn walk(b: &LayoutBox, clip: Option<Rect>, offsets: &Offsets, out: &mut Vec<Scroller>) {
        // What cannot be seen has no bar and takes no wheel; a hidden box may
        // still hold visible ones, a transparent one may not.
        if b.style.opacity == 0 || b.style.clipped_away {
            return;
        }
        out.extend(scroller(b, clip, offsets).filter(|_| b.style.visible));
        let inner = if b.style.clips {
            let pad = b.padding_box();
            Some(clip.map_or(pad, |c| cut(c, pad)))
        } else {
            clip
        };
        for child in b.paint_order() {
            walk(child, inner, offsets, out);
        }
    }
    let mut out = Vec::new();
    if let Some(root) = &layout.root {
        walk(root, None, offsets, &mut out);
    }
    out.reverse();
    out
}
