//! CSS animations and transitions of the page on screen: which boxes move and
//! the styles of one frame. What never ends waits until it is in the window.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::vec::Vec;
use iron_css::{ComputedStyle, StyleMap, Stylesheet};
use iron_dom::NodeId;
use iron_layout::{Layout, LayoutBox};

/// Milliseconds between frames; the renderer is software.
pub(crate) const MOTION_MS: u64 = 16;

/// shortcut: boxes followed on one page, the rest stay still.
const MAX_MOVING: usize = 4096;

struct Motion {
    node: NodeId,
    /// The style layout gave the box at rest.
    base: Rc<ComputedStyle>,
    /// What a transition started from.
    from: Option<Rc<ComputedStyle>>,
    /// The style of the last frame, with its `scale` as written.
    shown: Rc<ComputedStyle>,
    /// Milliseconds it has been running for, and when that was; `None` until
    /// the first frame that sees it.
    clock: Option<(u64, u64)>,
    /// Nothing will change until the page does.
    settled: bool,
    /// Its box, as [`Layout::repaint`] takes it.
    path: Vec<usize>,
}

/// What one frame did.
#[derive(Default)]
pub(crate) struct Frame {
    pub changed: bool,
    /// Something will change again.
    pub running: bool,
    /// A box changes the layout: the page has to be laid out with the styles
    /// of [`Motions::styles`].
    pub resized: bool,
}

#[derive(Default)]
pub(crate) struct Motions {
    list: Vec<Motion>,
}

fn each<'a>(b: &'a LayoutBox, path: &mut Vec<usize>, f: &mut impl FnMut(&'a LayoutBox, &[usize])) {
    f(b, path);
    for (i, child) in b.children.iter().enumerate() {
        path.push(i);
        each(child, path, f);
        path.pop();
    }
}

fn animated(s: &ComputedStyle) -> bool {
    s.animation.name != 0 || s.more_animations.iter().any(|t| t.name != 0)
}

/// `style` for the box laid out as `base`: its `scale`, but for the one the
/// box already has, goes to the matrix.
fn on_box(mut style: ComputedStyle, base: &ComputedStyle) -> ComputedStyle {
    let grows = base.scale.contains(&0) && base.rescales();
    let laid = if grows { [1000; 2] } else { base.scale };
    if grows {
        style.clipped_away = style.scale.contains(&0);
    }
    if style.scale == laid || laid.contains(&0) {
        return style;
    }
    let factor = |i: usize| i64::from(style.scale[i]) * 1000 / i64::from(laid[i]);
    let (x, y) = (factor(0), factor(1));
    let own = style.effects.as_ref().and_then(|e| e.matrix);
    let own = own.unwrap_or([1000, 0, 0, 1000]).map(i64::from);
    let matrix = [own[0] * x, own[1] * x, own[2] * y, own[3] * y].map(|v| (v / 1000) as i32);
    style.scale = laid;
    style.effects_mut().matrix = Some(matrix);
    style
}

impl Motions {
    /// Follows a new layout of the page; `same` when it is still the same page.
    pub(crate) fn keep(&mut self, same: bool, new: &Layout) {
        let mut before: BTreeMap<usize, Motion> = BTreeMap::new();
        for m in core::mem::take(&mut self.list) {
            if same {
                before.insert(m.node.0, m);
            }
        }
        let Some(root) = new.root.as_ref() else {
            return;
        };
        let mut found = BTreeSet::new();
        each(root, &mut Vec::new(), &mut |b, path| {
            let Some(node) = b.node else { return };
            let s = &b.style;
            let animated = animated(s);
            let eased =
                s.transition.duration > 0 || s.more_transitions.iter().any(|t| t.duration > 0);
            if !(animated || eased) || self.list.len() == MAX_MOVING || !found.insert(node.0) {
                return;
            }
            let base = Rc::clone(s);
            let motion = match before.remove(&node.0) {
                Some(mut m) => {
                    if m.base != base {
                        m.from = eased.then(|| Rc::clone(&m.shown));
                        // An animation goes on unless it is another one.
                        if m.from.is_some() || m.base.animation.name != base.animation.name {
                            m.clock = None;
                        }
                        m.base = base;
                    }
                    m.settled = m.from.is_none() && !animated;
                    m.path = path.to_vec();
                    m
                }
                None => Motion {
                    node,
                    shown: Rc::clone(&base),
                    base,
                    from: None,
                    clock: None,
                    settled: !animated,
                    path: path.to_vec(),
                },
            };
            self.list.push(motion);
        });
    }

    /// Follows a layout made again with [`Motions::styles`].
    pub(crate) fn moved(&mut self, layout: &Layout) {
        let nodes = self.list.iter().map(|m| m.node.0).collect();
        let mut paths = layout.paths(&nodes);
        for m in &mut self.list {
            m.path = paths.remove(&m.node.0).unwrap_or_default();
        }
    }

    /// The styles of the last frame that are not those at rest.
    pub(crate) fn styles(&self) -> Vec<(NodeId, Rc<ComputedStyle>)> {
        let moved = self.list.iter().filter(|m| m.shown != m.base);
        moved
            .map(|m| (m.node, Rc::new(on_box((*m.shown).clone(), &m.base))))
            .collect()
    }

    /// Gives the boxes their style at `now`; those that go on for ever only
    /// between `top` and `bottom` of `view` (the layout as scrolled).
    pub(crate) fn frame(
        &mut self,
        layout: &mut Layout,
        view: Option<&Layout>,
        (sheets, styles): (&[Stylesheet], Option<&StyleMap>),
        (top, bottom): (i32, i32),
        now: u64,
    ) -> Frame {
        let mut frame = Frame::default();
        for m in self.list.iter_mut().filter(|m| !m.settled) {
            let animated = animated(&m.base);
            let (ran, then) = *m.clock.get_or_insert((0, now));
            let ran = if animated && m.base.animation.paused && m.from.is_none() {
                ran
            } else {
                ran + now.saturating_sub(then)
            };
            m.clock = Some((ran, now));
            // What never ends waits until it is in view. What ends goes on: it
            // may be what brings the box into the window. Only up and down: a
            // marquee may start beside it.
            let endless = [m.base.animation]
                .iter()
                .chain(&m.base.more_animations)
                .any(|t| t.name != 0 && t.iterations.is_none());
            if endless {
                let seen = view.unwrap_or(layout);
                let rect = seen.box_at(&m.path).map(LayoutBox::border_box);
                if rect.is_none_or(|r| r.y >= bottom || r.y + r.h <= top) {
                    continue;
                }
            }
            let elapsed = u32::try_from(ran).unwrap_or(u32::MAX);
            let (mut style, mut more) = match &m.from {
                Some(from) => iron_css::transition(from, &m.base, elapsed, false),
                None => ((*m.base).clone(), false),
            };
            if m.from.is_some() && !more {
                m.from = None;
            }
            if animated {
                let resolve = |value: &str| match styles {
                    Some(styles) => styles.frame_value(m.node, &m.base, value),
                    None => Some(value.into()),
                };
                let (next, going) = iron_css::animate(&style, sheets, &resolve, elapsed, false);
                style = next;
                more |= going;
            }
            m.settled = !more;
            frame.running |= more && !(m.base.animation.paused && m.from.is_none());
            m.shown = Rc::new(style);
            let drawn = Rc::new(on_box((*m.shown).clone(), &m.base));
            if layout.box_at(&m.path).is_some_and(|b| b.style == drawn) {
                continue;
            }
            match layout.repaint(&m.path, &drawn) {
                true => frame.changed = true,
                false => frame.resized = true,
            }
        }
        frame
    }
}
