//! What the browser needs after layout: scroll-following boxes and the
//! clickable areas, in the order they are painted.

use alloc::vec::Vec;

use iron_css::{Length, Position};
use iron_dom::NodeId;

use super::{Layout, LayoutBox, Marker, Rect, translate};

impl LayoutBox {
    /// `transform-origin`, on the page.
    pub fn origin(&self, effects: &iron_css::Effects) -> (i32, i32) {
        let bb = self.border_box();
        let at = |l: Length, size: i32| l.resolve(size).unwrap_or(0);
        (
            bb.x + at(effects.origin[0], bb.w),
            bb.y + at(effects.origin[1], bb.h),
        )
    }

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

    fn areas(&self, own: &Own) -> Vec<(NodeId, Rect)> {
        fn walk(b: &LayoutBox, clip: Option<Rect>, own: &Own, out: &mut Vec<(NodeId, Rect)>) {
            // What scales to nothing has no place to point at.
            if b.style.clipped_away {
                return;
            }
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
            for child in b.paint_order() {
                walk(child, inner, own, out);
            }
            // shortcut: what is cut inside a turned box is cut unturned.
            let turned = b
                .style
                .effects
                .as_ref()
                .and_then(|e| Some((e, e.linear()?)));
            if let Some((effects, matrix)) = turned {
                let origin = b.origin(effects);
                for area in &mut out[start..] {
                    area.1 = transformed(area.1, matrix, origin);
                }
            }
            if let Some(clip) = clip {
                for area in &mut out[start..] {
                    area.1 = intersect(area.1, clip);
                }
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

/// The bounding box of `r` taken through the matrix (thousandths) at `origin`.
pub fn transformed(r: Rect, m: [i64; 4], origin: (i32, i32)) -> Rect {
    let corners = [
        (r.x, r.y),
        (r.x + r.w, r.y),
        (r.x, r.y + r.h),
        (r.x + r.w, r.y + r.h),
    ];
    let (mut x0, mut y0, mut x1, mut y1) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
    for (x, y) in corners {
        let (x, y) = (i64::from(x - origin.0), i64::from(y - origin.1));
        let tx = m[0] * x + m[2] * y;
        let ty = m[1] * x + m[3] * y;
        x0 = x0.min(tx.div_euclid(1000));
        y0 = y0.min(ty.div_euclid(1000));
        x1 = x1.max((tx + 999).div_euclid(1000));
        y1 = y1.max((ty + 999).div_euclid(1000));
    }
    let near = |v: i64| v.clamp(-(1 << 22), 1 << 22) as i32;
    Rect {
        x: near(x0) + origin.0,
        y: near(y0) + origin.1,
        w: near(x1 - x0),
        h: near(y1 - y0),
    }
}

/// Adds the areas of one box, without its children.
type Own = dyn Fn(&LayoutBox, &mut Vec<(NodeId, Rect)>);

fn intersect(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    Rect {
        x,
        y,
        w: ((a.x.saturating_add(a.w)).min(b.x.saturating_add(b.w)) - x).max(0),
        h: ((a.y.saturating_add(a.h)).min(b.y.saturating_add(b.h)) - y).max(0),
    }
}

impl LayoutBox {
    /// `scrollWidth` and `scrollHeight`: the padding box, grown to hold all
    /// that is inside.
    // shortcut: end padding after the content is not added.
    pub fn scroll_size(&self) -> (i32, i32) {
        fn reach(b: &LayoutBox, most: &mut (i32, i32)) {
            let grow = |most: &mut (i32, i32), r: Rect| {
                most.0 = most.0.max(r.x.saturating_add(r.w));
                most.1 = most.1.max(r.y.saturating_add(r.h));
            };
            for f in b.lines.iter().flat_map(|l| &l.fragments) {
                grow(most, f.rect);
            }
            for child in &b.children {
                if child.style.position == Position::Fixed {
                    continue;
                }
                grow(most, child.border_box());
                // What a clipping child hides does not count.
                if !child.style.clips && !child.style.clips_x {
                    reach(child, most);
                }
            }
        }
        let own = self.padding_box();
        let mut most = (own.x + own.w, own.y + own.h);
        reach(self, &mut most);
        (most.0 - own.x, most.1 - own.y)
    }

    /// Scrolls what the box holds by `x`, `y`, kept within its overflow, and
    /// returns the offsets used. Apply once to a fresh layout.
    pub fn scroll_content(&mut self, x: i32, y: i32) -> (i32, i32) {
        let ((w, h), own) = (self.scroll_size(), self.padding_box());
        let (x, y) = (x.clamp(0, w - own.w), y.clamp(0, h - own.h));
        for child in &mut self.children {
            translate(child, -x, -y);
        }
        for line in &mut self.lines {
            line.rect.x -= x;
            line.rect.y -= y;
            for f in &mut line.fragments {
                f.rect.x -= x;
                f.rect.y -= y;
            }
        }
        (x, y)
    }
}

impl Layout {
    /// [`LayoutBox::scroll_content`] for the box of `node`; `None` without one.
    pub fn scroll_box(&mut self, node: NodeId, x: i32, y: i32) -> Option<(i32, i32)> {
        fn find(b: &mut LayoutBox, node: NodeId) -> Option<&mut LayoutBox> {
            if b.node == Some(node) {
                return Some(b);
            }
            b.children.iter_mut().find_map(|c| find(c, node))
        }
        let found = find(self.root.as_mut()?, node)?;
        Some(found.scroll_content(x, y))
    }
}
