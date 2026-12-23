//! What the browser needs after layout: scroll-following boxes and the
//! clickable areas, in the order they are painted.

use alloc::vec::Vec;

use iron_css::{Length, Position};
use iron_dom::NodeId;

use super::{Layout, LayoutBox, Marker, Rect, translate};

impl LayoutBox {
    /// Children from bottom to top: tree order, reordered by `z-index`, with
    /// sticky boxes above their in-flow siblings.
    pub fn paint_order(&self) -> Vec<&LayoutBox> {
        let mut children: Vec<&LayoutBox> = self.children.iter().collect();
        children.sort_by_key(|c| {
            let positioned = c.style.position != Position::Static;
            let z = c.style.z_index.filter(|_| positioned).unwrap_or(0);
            (z, c.style.position == Position::Sticky)
        });
        children
    }
}

impl Layout {
    /// Whether [`Layout::scrolled`] differs from the layout itself.
    pub fn follows_scroll(&self) -> bool {
        fn any(b: &LayoutBox) -> bool {
            matches!(b.style.position, Position::Fixed | Position::Sticky)
                || b.children.iter().any(any)
        }
        self.root.as_ref().is_some_and(any)
    }

    /// The layout as seen scrolled down `scroll` pixels, still in document
    /// coordinates: `fixed` boxes move with the viewport and `sticky` ones
    /// stop at their `top` while their parent lasts.
    // shortcut: only the page's vertical scroll exists, so sticky `left` /
    // `right` and scrolling inside an `overflow` box are not handled.
    pub fn scrolled(&self, scroll: i32) -> Layout {
        fn follow(b: &mut LayoutBox, scroll: i32, viewport: i32) {
            let parent = b.content;
            for child in &mut b.children {
                match child.style.position {
                    Position::Fixed => {
                        translate(child, 0, scroll);
                        continue;
                    }
                    Position::Sticky => {
                        let inset = |l: Length| match l {
                            Length::Auto => None,
                            l => l.resolve(viewport),
                        };
                        let own = child.border_box();
                        let [top, _, bottom, _] = child.style.offsets.map(inset);
                        let mut dy = 0;
                        if let Some(bottom) = bottom {
                            // Pulled up to stay `bottom` above the lower edge.
                            let edge = scroll.saturating_add(viewport - bottom);
                            let room = (own.y - parent.y).max(0);
                            dy = edge.saturating_sub(own.y + own.h).clamp(-room, 0);
                        }
                        if let Some(top) = top {
                            let room = (parent.y + parent.h - own.y - own.h).max(0);
                            let down = scroll.saturating_add(top).saturating_sub(own.y);
                            if down > 0 {
                                dy = down.min(room);
                            }
                        }
                        translate(child, 0, dy);
                    }
                    _ => {}
                }
                follow(child, scroll, viewport);
            }
        }
        let mut layout = self.clone();
        if let Some(root) = &mut layout.root {
            follow(root, scroll, self.viewport.1);
        }
        layout
    }

    /// Text and images inside links: the `<a>` element and the visible
    /// rectangle, topmost first (take the first that contains the pointer).
    pub fn link_areas(&self) -> Vec<(NodeId, Rect)> {
        self.areas(&|b, out| {
            let fragments = b.lines.iter().flat_map(|line| &line.fragments);
            let marker = match &b.marker {
                Some(Marker::Text(f)) => Some(f),
                _ => None,
            };
            for f in fragments.chain(marker) {
                if let Some(link) = f.style.link {
                    out.push((link, f.rect));
                }
            }
        })
    }

    /// Every element box: the element and its visible border box, topmost
    /// first. Form controls are found by their element here.
    pub fn box_areas(&self) -> Vec<(NodeId, Rect)> {
        self.areas(&|b, out| {
            if let Some(node) = b.node {
                out.push((node, b.border_box()));
            }
        })
    }

    fn areas(&self, own: &dyn Fn(&LayoutBox, &mut Vec<(NodeId, Rect)>)) -> Vec<(NodeId, Rect)> {
        fn walk(
            b: &LayoutBox,
            clip: Option<Rect>,
            own: &dyn Fn(&LayoutBox, &mut Vec<(NodeId, Rect)>),
            out: &mut Vec<(NodeId, Rect)>,
        ) {
            let start = out.len();
            if b.style.visible {
                own(b, out);
            }
            // A box clips its content, not its own border box.
            let inner = if b.style.clips {
                Some(clip.map_or(b.padding_box(), |c| intersect(c, b.padding_box())))
            } else {
                clip
            };
            if let Some(clip) = clip {
                for area in &mut out[start..] {
                    area.1 = intersect(area.1, clip);
                }
            }
            for child in b.paint_order() {
                walk(child, inner, own, out);
            }
        }
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            walk(root, None, own, &mut out);
        }
        out.retain(|(_, r)| r.w > 0 && r.h > 0);
        out.reverse();
        out
    }
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Rect {
        x,
        y,
        w: ((a.x.saturating_add(a.w)).min(b.x.saturating_add(b.w)) - x).max(0),
        h: ((a.y.saturating_add(a.h)).min(b.y.saturating_add(b.h)) - y).max(0),
    }
}
