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
        if fixed && !root {
            keep.push(p);
        } else {
            // A box measured several times: its last static position wins.
            todo.retain(|q| q.node != p.node);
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
    let mut placed: Vec<LayoutBox> = Vec::new();
    for p in todo {
        if let Some(b) = layout_positioned(ctx, p, cb, depth + 1) {
            placed.push(b);
        }
    }
    // `z-index`: negative boxes paint behind the flow, the rest above it,
    // ascending and stable for equal values. Relative boxes keep their flow
    // position, so their `z-index` is not reordered yet.
    placed.sort_by_key(|b| b.style.z_index.unwrap_or(0));
    let mut behind = 0;
    for b in placed {
        if b.style.z_index.is_some_and(|z| z < 0) {
            lb.children.insert(behind, b);
            behind += 1;
        } else {
            lb.children.push(b);
        }
    }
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
        Rc::make_mut(&mut st).width = Length::Px(w.max(0) + outset(&s, 0, cb.w));
    }
    if s.height == Length::Auto
        && !picture
        && s.aspect_ratio.is_none()
        && let (Some(t), Some(b)) = (t, b)
    {
        let h = (cb.h - t - b - m[0] - m[2] - ev).max(0);
        Rc::make_mut(&mut st).height = Length::Px(h + outset(&s, 1, cb.w));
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

/// Lays out a run of floats from `top`: left ones from the left edge, right
/// ones from the right edge, wrapping to a new row when full. Text does not
/// flow around them: what follows starts below. Returns the boxes and the
/// bottom of the last row.
pub(super) fn layout_floats(
    ctx: &Ctx<'_>,
    group: &[Child],
    cx: i32,
    top: i32,
    width: i32,
) -> (Vec<LayoutBox>, i32) {
    let mut out = Vec::new();
    let (mut left, mut right, mut row_y, mut row_h) = (0, width, top, 0);
    for child in group {
        let Child::Block(id, d) = child else { continue };
        let Some(s) = ctx.styles.get(*id).cloned() else {
            continue;
        };
        let m = resolve4(s.margin, width).map(|v| v.unwrap_or(0));
        let content = BlockContent::Element(*id);
        let st = restyle(&s, |new| {
            new.display = if matches!(s.display, Display::Inline | Display::InlineBlock) {
                Display::Block
            } else {
                s.display
            };
            new.margin = m.map(Length::Px);
        });
        let mut st = settle(ctx, Some(*id), st, content, width, *d);
        if st.width.resolve(width).is_none()
            && s.display != Display::Table
            && natural_size(ctx, *id).is_none()
        {
            let (eh, _) = edges_of(&s, width);
            let (_, max) =
                content_widths(ctx, Some(*id), st.clone(), BlockContent::Element(*id), *d);
            let w = (max.min(width - m[1] - m[3]) - eh).max(0);
            Rc::make_mut(&mut st).width = Length::Px(w + outset(&s, 0, width));
        }
        let mut b = layout_block(
            ctx,
            Some(*id),
            st,
            BlockContent::Element(*id),
            0,
            0,
            width,
            *d,
        );
        let mb = b.margin_box();
        if left + mb.w > right && (left > 0 || right < width) {
            row_y += row_h;
            row_h = 0;
            left = 0;
            right = width;
        }
        let x = if s.float == Some(TextAlign::Right) {
            right -= mb.w;
            right
        } else {
            left += mb.w;
            left - mb.w
        };
        translate(&mut b, cx + x - mb.x, row_y - mb.y);
        relative(&mut b, width);
        row_h = row_h.max(mb.h);
        out.push(b);
    }
    (out, row_y + row_h)
}
