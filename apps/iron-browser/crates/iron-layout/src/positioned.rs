//! Positioned boxes (`absolute`/`fixed`) and floats.

use super::*;

// ---------------------------------------------------------------------------
// Positioned boxes
// ---------------------------------------------------------------------------

/// Lays out the out-of-flow boxes queued since `mark` against `lb` (its
/// padding box), or against the viewport for the root. Fixed boxes wait
/// for the root.
pub(super) fn place_out_of_flow(
    ctx: &Ctx<'_>,
    lb: &mut LayoutBox,
    mark: usize,
    depth: usize,
    root: bool,
) {
    let taken = {
        let mut p = ctx.pending.borrow_mut();
        let at = mark.min(p.len());
        p.split_off(at)
    };
    let mut keep = Vec::new();
    let mut todo: Vec<Pending> = Vec::new();
    for p in taken {
        let fixed = ctx
            .styles
            .get(p.node)
            .is_some_and(|s| s.position == Position::Fixed);
        // A stacking context that is not positioned takes only what paints
        // under its flow, so that it stays inside it.
        // shortcut: it also places it, though only transforms should.
        let style = match p.pseudo {
            Some(after) => ctx.styles.pseudo(p.node, after).map(|(s, _)| s),
            None => ctx.styles.get(p.node),
        };
        let under = style.and_then(|s| s.z_index).is_some_and(|z| z < 0);
        let passed = !root && lb.style.position == Position::Static && !under;
        if fixed && !root || passed {
            keep.push(p);
        } else {
            // A box measured several times: its last static position wins.
            todo.retain(|q| q.node != p.node || q.pseudo != p.pseudo);
            todo.push(p);
        }
    }
    ctx.pending.borrow_mut().extend(keep);
    if depth >= MAX_BLOCK_DEPTH {
        return;
    }
    let cb = if root {
        Rect {
            x: 0,
            y: 0,
            w: ctx.viewport.0,
            h: ctx.viewport.1,
        }
    } else {
        lb.padding_box()
    };
    let mut placed: Vec<(Pending, LayoutBox)> = Vec::new();
    for p in todo {
        if let Some(b) = layout_positioned(ctx, p, cb, depth + 1) {
            placed.push((p, b));
        }
    }
    // `z-index`: negative boxes paint behind the flow, the rest above it,
    // ascending and stable for equal values. Above zero, one goes before the
    // relative children of the same value that follow it in the tree.
    // shortcut: at zero, and against deeper relative boxes, it stays on top.
    placed.sort_by_key(|(_, b)| b.style.z_index.unwrap_or(0));
    let mut behind = 0;
    for (p, b) in placed {
        let z = b.style.z_index;
        if z.is_some_and(|z| z < 0) {
            lb.children.insert(behind, b);
            behind += 1;
            continue;
        }
        let at = lb.children.iter().position(|c| {
            z.is_some_and(|z| z > 0)
                && c.style.position == Position::Relative
                && c.style.z_index == z
                && c.node.is_some_and(|c| follows(ctx, c, p))
        });
        lb.children.insert(at.unwrap_or(lb.children.len()), b);
    }
}

/// Whether the element `node` comes after the box `p` in tree order.
fn follows(ctx: &Ctx<'_>, node: NodeId, p: Pending) -> bool {
    let path = |mut n: NodeId| {
        let mut path = Vec::new();
        while let Some(parent) = ctx.doc.parent(n) {
            path.push(ctx.doc.children(parent).iter().position(|&c| c == n));
            n = parent;
        }
        path.reverse();
        path
    };
    let (mine, theirs) = (path(node), path(p.node));
    // `::after` follows all that its element holds.
    mine > theirs && !(p.pseudo == Some(true) && mine.starts_with(&theirs))
}

/// Lays out the waiting boxes whose containing block is the positioned
/// inline `anchor`, which covers `cb`.
pub(super) fn place_inside_inline(
    ctx: &Ctx<'_>,
    lb: &mut LayoutBox,
    anchor: NodeId,
    cb: Rect,
    depth: usize,
) {
    let mut mine = Vec::new();
    ctx.pending.borrow_mut().retain(|p| {
        let mut at = if p.pseudo.is_some() {
            Some(p.node)
        } else {
            ctx.doc.parent(p.node)
        };
        for _ in 0..MAX_BLOCK_DEPTH {
            match at {
                Some(n) if n == anchor => {
                    mine.retain(|q: &Pending| q.node != p.node || q.pseudo != p.pseudo);
                    mine.push(*p);
                    return false;
                }
                // Another positioned box in between owns it.
                Some(n)
                    if ctx
                        .styles
                        .get(n)
                        .is_some_and(|s| s.position != Position::Static) =>
                {
                    return true;
                }
                Some(n) => at = ctx.doc.parent(n),
                None => break,
            }
        }
        true
    });
    if depth >= MAX_BLOCK_DEPTH {
        return;
    }
    for p in mine {
        if ctx
            .styles
            .get(p.node)
            .is_some_and(|s| p.pseudo.is_none() && s.position == Position::Fixed)
        {
            ctx.pending.borrow_mut().push(p);
        } else if let Some(b) = layout_positioned(ctx, p, cb, depth + 1) {
            lb.children.push(b);
        }
    }
}

pub(super) fn layout_positioned(
    ctx: &Ctx<'_>,
    p: Pending,
    cb: Rect,
    depth: usize,
) -> Option<LayoutBox> {
    let node = p.node;
    let (s, text) = match p.pseudo {
        Some(after) => generated(ctx, node, after)?,
        None => (Rc::clone(ctx.styles.get(node)?), Vec::new()),
    };
    let s = definite(s, Some(cb.h));
    // Generated boxes have no element of their own.
    let own = p.pseudo.is_none().then_some(node);
    let picture = own.is_some_and(|n| natural_size(ctx, n).is_some());
    let o = s.offsets;
    let (l, r) = (o[3].resolve(cb.w), o[1].resolve(cb.w));
    let (t, b) = (o[0].resolve(cb.h), o[2].resolve(cb.h));
    let m = resolve4(s.margin, cb.w).map(|v| v.unwrap_or(0));
    let mut st = restyle(&s, |new| {
        new.display = Display::Block;
        new.float = None;
        new.margin = m.map(Length::Px);
    });
    let (eh, ev) = edges_of(&s, cb.w);
    let content = if p.pseudo.is_some() {
        BlockContent::Inline(&text)
    } else {
        BlockContent::Element(node)
    };
    st = settle(ctx, own, st, content, cb.w, depth);
    let s = &st.clone();
    if s.width.resolve(cb.w).is_none() && !picture {
        let w = match (l, r) {
            (Some(l), Some(r)) => cb.w - l - r - m[1] - m[3] - eh,
            _ => {
                let (_, max) = content_widths(ctx, own, st.clone(), content, depth);
                let avail = cb.w - l.unwrap_or(0) - r.unwrap_or(0) - m[1] - m[3];
                max.min(avail.max(0)) - eh
            }
        };
        Rc::make_mut(&mut st).width = Length::Px(w.max(0) + outset(s, 0, cb.w));
    }
    if s.height == Length::Auto
        && !picture
        && s.aspect_ratio.is_none()
        && let (Some(t), Some(b)) = (t, b)
    {
        let h = (cb.h - t - b - m[0] - m[2] - ev).max(0);
        Rc::make_mut(&mut st).height = Length::Px(h + outset(s, 1, cb.w));
    }
    let mut bx = layout_block(ctx, own, st, content, 0, 0, cb.w, depth);
    let mb = bx.margin_box();
    let (mut sx, mut sy) = p.at.unwrap_or((cb.x, cb.y));
    if let Some((w, h, across, down)) = p.within {
        sx += (w - mb.w) * i32::from(across) / 2;
        sy += (h - mb.h) * i32::from(down) / 2;
    }
    let x = match (l, r) {
        (Some(l), _) => cb.x + l,
        (None, Some(r)) => cb.x + cb.w - r - mb.w,
        _ => sx,
    };
    let y = match (t, b) {
        (Some(t), _) => cb.y + t,
        (None, Some(b)) => cb.y + cb.h - b - mb.h,
        _ => sy,
    };
    translate(&mut bx, x - mb.x, y - mb.y);
    // Only the transform: offsets are already applied.
    relative(&mut bx, cb.w);
    Some(bx)
}

// ---------------------------------------------------------------------------
// Floats
// ---------------------------------------------------------------------------

/// Margin boxes of floats, and whether each is a right one.
type Floats = [(Rect, bool)];

/// The room that floats leave of `lo..hi` level with `y..y + h`, and the next
/// float edge below `y` among those in the way.
pub(super) fn band(
    floats: &Floats,
    (mut lo, mut hi): (i32, i32),
    y: i32,
    h: i32,
) -> (i32, i32, Option<i32>) {
    let mut next = None;
    let bottom = y.saturating_add(h.max(1));
    for &(f, right) in floats {
        let end = f.y.saturating_add(f.h);
        if f.y < bottom && end > y {
            if right {
                hi = hi.min(f.x);
            } else {
                lo = lo.max(f.x.saturating_add(f.w));
            }
            next = Some(next.map_or(end, |n: i32| n.min(end)));
        }
    }
    (lo, hi, next)
}

/// The first height from `y` down where `w` by `h` fits beside the floats (or
/// nothing is in the way), and the room there.
pub(super) fn fit(
    floats: &Floats,
    range: (i32, i32),
    mut y: i32,
    (w, h): (i32, i32),
) -> (i32, i32, i32) {
    loop {
        let (lo, hi, next) = band(floats, range, y, h);
        match next {
            Some(next) if w > hi.saturating_sub(lo) => y = next,
            _ => return (lo, hi, y),
        }
    }
}

/// The lowest edge of the floats on the sides in `clear` (as in the style).
pub(super) fn floats_bottom(floats: &Floats, clear: u8) -> Option<i32> {
    floats
        .iter()
        .filter(|f| clear & (1 << u8::from(f.1)) != 0)
        .map(|f| f.0.y.saturating_add(f.0.h))
        .max()
}

/// Adds a float of margin size `size` to `floats`, at `y` or below: not above
/// an earlier float, past those it clears, where there is room (CSS 2, 9.5).
pub(super) fn place_beside(
    floats: &mut Vec<(Rect, bool)>,
    range: (i32, i32),
    y: i32,
    (w, h): (i32, i32),
    right: bool,
    clear: u8,
) -> Rect {
    let y = floats.iter().map(|f| f.0.y).fold(y, i32::max);
    let y = floats_bottom(floats, clear).map_or(y, |b| y.max(b));
    let (lo, hi, y) = fit(floats, range, y, (w, h));
    let x = if right { hi.saturating_sub(w) } else { lo };
    let at = Rect { x, y, w, h };
    floats.push((at, right));
    at
}

/// Lays out float `id` at the origin, shrink-to-fit when it has no width. The
/// caller places it, then applies its offsets.
pub(super) fn layout_float(ctx: &Ctx<'_>, id: NodeId, d: usize, width: i32) -> Option<LayoutBox> {
    let s = ctx.styles.get(id).cloned()?;
    let m = resolve4(s.margin, width).map(|v| v.unwrap_or(0));
    let content = BlockContent::Element(id);
    let st = restyle(&s, |new| {
        new.display = if matches!(s.display, Display::Inline | Display::InlineBlock) {
            Display::Block
        } else {
            s.display
        };
        new.margin = m.map(Length::Px);
    });
    let mut st = settle(ctx, Some(id), st, content, width, d);
    if st.width.resolve(width).is_none()
        && s.display != Display::Table
        && natural_size(ctx, id).is_none()
    {
        let (eh, _) = edges_of(&s, width);
        let (_, max) = content_widths(ctx, Some(id), st.clone(), BlockContent::Element(id), d);
        let w = (max.min(width - m[1] - m[3]) - eh).max(0);
        Rc::make_mut(&mut st).width = Length::Px(w + outset(&s, 0, width));
    }
    let mut b = layout_block(ctx, Some(id), st, BlockContent::Element(id), 0, 0, width, d);
    // Auto margins are zero and none takes up the rest of the line.
    (b.margin.right, b.margin.left) = (m[1], m[3]);
    Some(b)
}
