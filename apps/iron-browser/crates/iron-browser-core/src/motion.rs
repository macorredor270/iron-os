//! CSS animations and transitions of the page on screen: which boxes move and
//! the styles of one frame. Only what is in the window is drawn or waited for.

use alloc::rc::Rc;
use alloc::vec::Vec;
use iron_css::{ComputedStyle, Stylesheet};
use iron_dom::NodeId;
use iron_layout::{Layout, LayoutBox};

/// Milliseconds between frames; the renderer is software.
pub(crate) const MOTION_MS: u64 = 33;

/// shortcut: boxes followed on one page, the rest stay still.
const MAX_MOVING: usize = 256;

struct Motion {
    node: NodeId,
    /// The style layout gave the box.
    base: Rc<ComputedStyle>,
    /// What a transition started from.
    from: Option<Rc<ComputedStyle>>,
    /// Set by the first frame that sees it.
    start: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Motions {
    list: Vec<Motion>,
    sheets: Vec<Stylesheet>,
}

fn each<'a>(b: &'a LayoutBox, f: &mut impl FnMut(&'a LayoutBox)) {
    f(b);
    b.children.iter().for_each(|c| each(c, f));
}

fn find(b: &LayoutBox, node: NodeId) -> Option<&LayoutBox> {
    if b.node == Some(node) {
        return Some(b);
    }
    b.children.iter().find_map(|c| find(c, node))
}

impl Motions {
    /// Follows a new layout. `old` is the previous one of the same page, with
    /// the styles on screen.
    pub(crate) fn keep(&mut self, old: Option<&Layout>, new: &Layout, sheets: Vec<Stylesheet>) {
        let mut before = core::mem::take(&mut self.list);
        if old.is_none() {
            before.clear();
        }
        self.sheets = sheets;
        let Some(root) = new.root.as_ref() else {
            return;
        };
        each(root, &mut |b| {
            let Some(node) = b.node else { return };
            let s = &b.style;
            let animated = s.animation.name != 0 || s.more_animations.iter().any(|t| t.name != 0);
            let eased =
                s.transition.duration > 0 || s.more_transitions.iter().any(|t| t.duration > 0);
            if !(animated || eased) || self.list.len() == MAX_MOVING {
                return;
            }
            let base = Rc::clone(&b.style);
            let motion = match before.iter().position(|m| m.node == node) {
                Some(at) => {
                    let mut m = before.swap_remove(at);
                    if m.base != base {
                        let shown = old.and_then(|l| l.root.as_ref());
                        m.from = shown
                            .and_then(|root| find(root, node))
                            .filter(|_| eased)
                            .map(|b| Rc::clone(&b.style));
                        // An animation goes on unless it is another one.
                        if m.from.is_some() || m.base.animation.name != base.animation.name {
                            m.start = None;
                        }
                        m.base = base;
                    }
                    m
                }
                None => Motion {
                    node,
                    base,
                    from: None,
                    start: None,
                },
            };
            self.list.push(motion);
        });
    }

    /// Gives the boxes between `top` and `bottom` of `view` (the layout as
    /// scrolled) their style at `now`. Returns whether any changed and whether
    /// any will change again.
    pub(crate) fn frame(
        &mut self,
        layout: &mut Layout,
        view: Option<&Layout>,
        (top, bottom): (i32, i32),
        now: u64,
    ) -> (bool, bool) {
        let (mut changed, mut running) = (false, false);
        for m in &mut self.list {
            let start = *m.start.get_or_insert(now);
            let seen = view.unwrap_or(layout).root.as_ref();
            let Some(shown) = seen.and_then(|root| find(root, m.node)) else {
                continue;
            };
            let rect = shown.border_box();
            // Only up and down: a marquee may start beside the window.
            if rect.y >= bottom || rect.y + rect.h <= top {
                continue;
            }
            let elapsed = u32::try_from(now.saturating_sub(start)).unwrap_or(u32::MAX);
            let (mut style, mut more) = match &m.from {
                Some(from) => iron_css::transition(from, &m.base, elapsed, false),
                None => ((*m.base).clone(), false),
            };
            if m.from.is_some() && !more {
                m.from = None;
            }
            if m.base.animation.name != 0 || m.base.more_animations.iter().any(|t| t.name != 0) {
                let (next, going) = iron_css::animate(&style, &self.sheets, elapsed, false);
                style = next;
                more |= going;
            }
            running |= more;
            let now_on = layout.root.as_ref().and_then(|root| find(root, m.node));
            if now_on.is_some_and(|b| *b.style != style) {
                // shortcut: what moves the layout (width, margins, offsets)
                // is not animated; lay the page out per frame when needed.
                changed |= layout.repaint(m.node, &Rc::new(style));
            }
        }
        (changed, running)
    }
}
