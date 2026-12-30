//! Flexbox layout.

use super::*;

// ---------------------------------------------------------------------------
// Flexbox
// ---------------------------------------------------------------------------

pub(super) struct FlexItem<'a> {
    node: Option<NodeId>,
    style: Style,
    content: BlockContent<'a>,
    /// Used margins (top, right, bottom, left) and which were `auto`.
    margin: [i32; 4],
    auto: [bool; 4],
    /// Padding + border: horizontal, vertical.
    edges: (i32, i32),
    /// Flex base size, minimum and final main size (content box).
    base: i32,
    min: i32,
    max: i32,
    size: i32,
}

impl FlexItem<'_> {
    fn main_edges(&self, column: bool) -> i32 {
        if column {
            self.edges.1 + self.margin[0] + self.margin[2]
        } else {
            self.edges.0 + self.margin[1] + self.margin[3]
        }
    }
}

/// Lays out the children of `node` as flex items inside `lb`; returns the
/// content height.
pub(super) fn layout_flex(ctx: &Ctx<'_>, node: NodeId, lb: &mut LayoutBox, depth: usize) -> i32 {
    let (doc, styles) = (ctx.doc, ctx.styles);
    let style = lb.style.clone();
    let mut flex = style.flex;
    if flex.wrap_reverse {
        // The cross axis runs the other way: its two ends swap.
        flex.lines = flex.lines.map(|j| match j {
            Justify::Start => Justify::End,
            Justify::End => Justify::Start,
            other => other,
        });
        flex.align = match flex.align {
            Align::Start => Align::End,
            Align::End => Align::Start,
            other => other,
        };
    }
    let column = flex.column;
    let (cx, cy, width) = (lb.content.x, lb.content.y, lb.content.w);
    let sizing = ctx.measuring.get() > 0;
    let anon = Rc::new(ComputedStyle {
        display: Display::Block,
        ..ComputedStyle::inherit_from(&style)
    });
    let paint = InlinePaint {
        owner: 0,
        background: Color::TRANSPARENT,
        link: link_of(ctx, node),
        shift: [0; 2],
    };

    // Items: element children, and runs of text in anonymous items.
    enum Source {
        Element(NodeId, Style),
        Inline(Style, Vec<Inline>),
    }
    let mut sources: Vec<Source> = Vec::new();
    let mut text: Vec<Inline> = Vec::new();
    let flush = |text: &mut Vec<Inline>, sources: &mut Vec<Source>| {
        if !is_blank(text) {
            sources.push(Source::Inline(anon.clone(), core::mem::take(text)));
        }
        text.clear();
    };
    for flat in flat_children(ctx, node) {
        let (child, owner) = match flat {
            Flat::Node(child, owner) => (child, owner),
            Flat::Pseudo(owner, after) => {
                let Some((s, items)) = generated(ctx, owner, after) else {
                    continue;
                };
                flush(&mut text, &mut sources);
                if s.out_of_flow() {
                    push_pseudo(ctx, owner, after, Some((cx, cy)));
                    continue;
                }
                let s = restyle(&s, |new| {
                    new.display = Display::Block;
                    new.float = None;
                });
                sources.push(Source::Inline(s, items));
                continue;
            }
        };
        match &doc.node(child).kind {
            NodeKind::Text(_) => {
                let own = styles.get(owner).unwrap_or(&style);
                collect_inline(ctx, child, own, paint, &mut text);
            }
            NodeKind::Element(e) if e.tag != "br" => {
                let Some(s) = styles.get(child).cloned() else {
                    continue;
                };
                if s.display == Display::None {
                    continue;
                }
                flush(&mut text, &mut sources);
                if s.out_of_flow() {
                    push_pending(ctx, child, Some((cx, cy)));
                    continue;
                }
                let s = restyle(&s, |new| {
                    new.display = match s.display {
                        Display::Table | Display::ListItem => s.display,
                        _ => Display::Block,
                    };
                    new.float = None;
                    stack_item(new);
                });
                sources.push(Source::Element(child, s));
            }
            _ => {}
        }
    }
    flush(&mut text, &mut sources);
    // Stable: equal `order` keeps document order.
    sources.sort_by_key(|source| match source {
        Source::Element(_, s) | Source::Inline(s, _) => s.order,
    });

    let mut main_avail = if column {
        match style.height {
            Length::Px(h) => Some((h - outset(&style, 1, width)).max(0)),
            _ => None,
        }
    } else {
        Some(width)
    };
    let gap_main = flex.gap[if column { 0 } else { 1 }]
        .resolve(width)
        .unwrap_or(0)
        .max(0);
    let gap_cross = flex.gap[if column { 1 } else { 0 }]
        .resolve(width)
        .unwrap_or(0)
        .max(0);

    let mut items: Vec<FlexItem<'_>> = Vec::with_capacity(sources.len());
    for src in &sources {
        let (node, s, content) = match src {
            Source::Element(n, s) => (Some(*n), s.clone(), BlockContent::Element(*n)),
            Source::Inline(s, items) => (None, s.clone(), BlockContent::Inline(items)),
        };
        let s = definite(s, definite_height(&style, width));
        let s = settle(ctx, node, s, content, width, depth + 1);
        let picture = node.is_some_and(|n| natural_size(ctx, n).is_some());
        // Whether the least width of the container is being looked for.
        let trial = ctx.measuring.get() > 0 && width <= 1;
        let mr = resolve4(s.margin, width);
        let auto = mr.map(|m| m.is_none());
        let margin = mr.map(|m| m.unwrap_or(0));
        let edges = edges_of(&s, width);
        let mut it = FlexItem {
            node,
            style: s.clone(),
            content,
            margin,
            auto,
            edges,
            base: 0,
            min: 0,
            max: i32::MAX,
            size: 0,
        };
        if column {
            let cross = column_cross(ctx, &it, &style, width, depth, false);
            let natural = || {
                let st = restyle(&s, |new| {
                    new.width = Length::Px(cross + outset(&s, 0, width));
                    new.margin = [Length::Px(0); 4];
                });
                measuring(ctx, || {
                    layout_block(ctx, node, st, content, 0, 0, width, depth + 1)
                        .content
                        .h
                })
            };
            let basis = match (s.basis, main_avail) {
                (Length::Px(px), _) => Some(px),
                (Length::Percent(_) | Length::Calc(..), Some(h)) => s.basis.resolve(h),
                _ => None,
            };
            let out = outset(&s, 1, width);
            let basis = basis.map(|b| (b - out).max(0));
            // `min-height: auto`: an item is never shorter than its content,
            // so `flex: 1` in a container of no set height keeps it.
            let content_height = (s.height == Length::Auto && (!s.clips || picture)).then(natural);
            it.base = match (basis, s.height) {
                (Some(b), _) => b,
                (None, Length::Px(h)) => (h - out).max(0),
                _ => content_height.unwrap_or_else(natural),
            };
            it.min = content_height.unwrap_or(0);
        } else {
            let measured = || content_widths(ctx, node, s.clone(), content, depth + 1);
            let out = outset(&s, 0, width);
            // The width a container wants does not depend on `flex-basis`.
            let basis = (width < UNBOUNDED).then(|| s.basis.resolve(width));
            // While the content is being measured a percentage has nothing
            // to be of.
            let relative = matches!(
                s.width,
                Length::Percent(_) | Length::Calc(..) | Length::Math(_)
            );
            let own = match s.width {
                _ if relative && (width <= 1 || width >= UNBOUNDED) => Length::Auto,
                length => length,
            };
            it.base = match basis.flatten().or_else(|| own.resolve(width)) {
                Some(b) => (b - out).max(0),
                None => measured().1 - edges.0,
            };
            // `min-width: auto`: never below the content's minimum (or the
            // specified width, if smaller); the hypothetical size starts there.
            it.min = if s.clips_x && !picture {
                0
            } else {
                let content = measured().0 - edges.0;
                own.resolve(width).map_or(content, |w| content.min(w - out))
            };
            // An item with a width of its own asks for all of it, however
            // short its contents could be.
            if let (Length::Px(w), true) = (own, trial) {
                it.min = it.min.max(w - out);
            }
        }
        let axis = usize::from(column);
        let bound = |l: Length| match l {
            Length::Px(px) => Some(px),
            _ if !column && width < UNBOUNDED => l.resolve(width),
            _ => None,
        };
        // Only a picture may shrink to nothing.
        let free = !column && trial && !picture;
        let out = outset(&s, axis, width);
        let bound = |l| bound(l).map(|v| v - out);
        if let Some(max) = bound(s.max_size[axis])
            && (!free || matches!(s.max_size[axis], Length::Px(_)))
        {
            it.max = max.max(0);
            it.min = it.min.min(it.max);
        }
        if let Some(min) = bound(s.min_size[axis]) {
            it.min = min;
            it.max = it.max.max(min);
        }
        it.base = it.base.max(0);
        it.min = it.min.max(0).min(it.max);
        // Hypothetical main size: the base, but never below the minimum.
        it.size = it.base.min(it.max).max(it.min);
        items.push(it);
    }

    // Lines.
    let mut lines: Vec<core::ops::Range<usize>> = Vec::new();
    let mut start = 0;
    // `min-height` alone still gives a column room to grow into or centre in.
    if column
        && main_avail.is_none()
        && let Length::Px(min) = style.min_size[1]
    {
        let content: i32 = items
            .iter()
            .map(|it| it.size + it.main_edges(column))
            .sum::<i32>()
            + gap_main * (items.len() as i32 - 1).max(0);
        main_avail = Some(content.max(min - outset(&style, 1, width)));
    }

    let mut used = 0;
    for (i, it) in items.iter().enumerate() {
        let outer = it.size + it.main_edges(column);
        if flex.wrap && i > start && main_avail.is_some_and(|avail| used + gap_main + outer > avail)
        {
            lines.push(start..i);
            start = i;
            used = 0;
        }
        used += outer + if i > start { gap_main } else { 0 };
    }
    if start < items.len() {
        lines.push(start..items.len());
    }

    let mut boxes: Vec<(usize, LayoutBox)> = Vec::with_capacity(items.len());
    // Boxes and cross size of each line.
    let mut laid: Vec<(Vec<(usize, LayoutBox)>, i32)> = Vec::with_capacity(lines.len());
    let mut main_total = 0;
    let single = lines.len() == 1 && !flex.wrap;
    let columns = column && lines.len() > 1;
    for line in &lines {
        let n = line.len() as i32;
        let gaps = gap_main * (n - 1).max(0);
        // Grow or shrink.
        // A measurement keeps the items' max-content sizes, except a row's
        // min-content one, where they shrink to their minimums.
        if let Some(avail) = main_avail
            && (!sizing || (!column && width < UNBOUNDED))
        {
            resolve_flexible(&mut items[line.clone()], avail - gaps, column);
        }
        let its = &mut items[line.clone()];
        let used: i32 = its
            .iter()
            .map(|it| it.size + it.main_edges(column))
            .sum::<i32>()
            + gaps;
        let mut free = main_avail.map_or(0, |a| a - used);
        if sizing {
            free = free.min(0);
        }
        // Auto margins take the free space first.
        let (a, b) = if column { (0, 2) } else { (3, 1) };
        let autos = its
            .iter()
            .map(|it| i32::from(it.auto[a]) + i32::from(it.auto[b]))
            .sum::<i32>();
        if free > 0 && autos > 0 {
            let each = free / autos;
            for it in its.iter_mut() {
                for side in [a, b] {
                    if it.auto[side] {
                        it.margin[side] = each;
                    }
                }
            }
            free = 0;
        }
        let (mut pos, between) = spread(flex.justify, free, n);
        // Lay the items out along the main axis.
        let mut line_boxes: Vec<(usize, LayoutBox)> = Vec::new();
        for (k, it) in its.iter().enumerate() {
            let idx = line.start + k;
            let st = restyle(&it.style, |new| {
                new.margin = it.margin.map(Length::Px);
                if column {
                    let cross = column_cross(ctx, it, &style, width, depth, columns);
                    new.width = Length::Px(cross + outset(&it.style, 0, width));
                    if it.size != it.base || it.style.basis != Length::Auto {
                        new.height = Length::Px(it.size + outset(&it.style, 1, width));
                    }
                } else {
                    new.width = Length::Px(it.size + outset(&it.style, 0, width));
                }
            });
            let outer = it.size + it.main_edges(column);
            let main_at = if flex.reverse {
                main_avail.unwrap_or(used) - pos - outer
            } else {
                pos
            };
            let (x, y) = if column {
                (cx, cy + main_at)
            } else {
                (cx + main_at, cy)
            };
            let b = layout_block(ctx, it.node, st, it.content, x, y, width, depth + 1);
            line_boxes.push((idx, b));
            pos += outer + gap_main + between;
        }
        main_total = main_total.max(pos - gap_main - between);
        let cross = if column && !columns {
            width
        } else {
            let sizes = line_boxes.iter().map(|(_, b)| b.margin_box());
            sizes
                .map(|b| if column { b.w } else { b.h })
                .max()
                .unwrap_or(0)
        };
        laid.push((line_boxes, cross));
    }

    // Cross axis: line sizes (`align-content`), then each item in its line.
    let content = |outer: i32| (outer - outset(&style, 1, width)).max(0);
    let across = match (column, style.height, style.min_size[1]) {
        (true, ..) => columns.then_some(width),
        (_, Length::Px(h), _) => Some(content(h)),
        (_, _, Length::Px(min)) => {
            let used =
                laid.iter().map(|l| l.1).sum::<i32>() + gap_cross * (laid.len() as i32 - 1).max(0);
            Some(content(min).max(used))
        }
        _ => None,
    };
    if flex.wrap_reverse {
        laid.reverse();
    }
    let (mut cross_pos, mut cross_between) = (0, gap_cross);
    if let Some(across) = across.filter(|_| !(sizing && column)) {
        let count = laid.len() as i32;
        let free = across - laid.iter().map(|l| l.1).sum::<i32>() - gap_cross * (count - 1).max(0);
        if single {
            laid.iter_mut().for_each(|l| l.1 = across);
        } else if let Some(justify) = flex.lines {
            let (before, between) = spread(justify, free, count);
            cross_pos = before;
            cross_between += between;
        } else if free > 0 {
            for (i, l) in laid.iter_mut().enumerate() {
                l.1 += free / count + i32::from((i as i32) < free % count);
            }
        }
    }
    let line_count = laid.len();
    for (li, (mut line_boxes, line_cross)) in laid.into_iter().enumerate() {
        let baseline_of = |b: &LayoutBox| first_baseline(b).map(|y| y - b.margin_box().y);
        let shared = |idx: usize| !column && items[idx].style.on_baseline(&flex);
        let lowest = line_boxes
            .iter()
            .filter(|(idx, _)| shared(*idx))
            .filter_map(|(_, b)| baseline_of(b))
            .max()
            .unwrap_or(0);
        for (idx, b) in &mut line_boxes {
            let it = &items[*idx];
            let align = it.style.align_self.unwrap_or(flex.align);
            let (cs, ce) = if column { (3, 1) } else { (0, 2) };
            let size = if column {
                b.margin_box().w
            } else {
                b.margin_box().h
            };
            let mut free = line_cross - size;
            // Heights do not change widths, so a measurement skips the
            // second layout.
            if !column
                && !sizing
                && align == Align::Stretch
                && it.style.height == Length::Auto
                && !it.auto[cs]
                && !it.auto[ce]
                && free != 0
            {
                let target = (line_cross - it.margin[0] - it.margin[2] - it.edges.1).max(0);
                let st = restyle(&b.style, |new| {
                    new.height = Length::Px(target + outset(&it.style, 1, width));
                });
                let bb = b.margin_box();
                *b = layout_block(ctx, it.node, st, it.content, bb.x, bb.y, width, depth + 1);
                free = 0;
            }
            let off = match (it.auto[cs], it.auto[ce]) {
                (true, true) => free / 2,
                (true, false) => free,
                (false, true) => 0,
                _ => match align {
                    Align::End => free,
                    Align::Center => free / 2,
                    _ if shared(*idx) => baseline_of(b).map_or(0, |own| lowest - own),
                    _ => 0,
                },
            } + cross_pos;
            if off != 0 {
                if column {
                    translate(b, off, 0);
                } else {
                    translate(b, 0, off);
                }
            }
        }
        cross_pos += line_cross
            + if li + 1 < line_count {
                cross_between
            } else {
                0
            };
        boxes.extend(line_boxes);
    }
    boxes.sort_by_key(|(i, _)| *i);
    for (_, mut b) in boxes {
        relative(&mut b, width);
        lb.children.push(b);
    }
    if column {
        main_avail.unwrap_or(main_total.max(0))
    } else {
        cross_pos
    }
}

/// Where the first of `n` boxes goes and the extra space between them when
/// `free` pixels are left over (or missing).
pub(super) fn spread(justify: Justify, free: i32, n: i32) -> (i32, i32) {
    let n = n.max(1);
    match justify {
        Justify::End => (free, 0),
        Justify::Center => (free / 2, 0),
        _ if free <= 0 => (0, 0),
        Justify::Start => (0, 0),
        Justify::SpaceBetween => (0, if n > 1 { free / (n - 1) } else { 0 }),
        Justify::SpaceAround => (free / n / 2, free / n),
        Justify::SpaceEvenly => (free / (n + 1), free / (n + 1)),
    }
}

/// The spec's "resolve flexible lengths": share the free space, freeze the
/// items that hit `min` / `max`, and share again among the rest.
fn resolve_flexible(items: &mut [FlexItem<'_>], avail: i32, column: bool) {
    let hypothetical: i64 = items
        .iter()
        .map(|it| i64::from(it.size) + i64::from(it.main_edges(column)))
        .sum();
    let growing = hypothetical < i64::from(avail);
    let factor = |it: &FlexItem<'_>| {
        i64::from(if growing {
            it.style.grow
        } else {
            it.style.shrink
        })
    };
    let mut frozen: Vec<bool> = items.iter().map(|it| factor(it) == 0).collect();
    // Bounded: each pass freezes at least one item; past 32 the targets of
    // the last pass stand, already clamped.
    for _ in 0..32 {
        let mut free = i64::from(avail);
        let (mut total, mut weight) = (0i64, 0i64);
        for (it, &done) in items.iter().zip(&frozen) {
            let size = if done { it.size } else { it.base };
            free -= i64::from(size) + i64::from(it.main_edges(column));
            if !done {
                total += factor(it);
                weight += factor(it) * if growing { 1 } else { i64::from(it.base) };
            }
        }
        if total <= 0 || weight <= 0 {
            return;
        }
        // Grow factors adding up to less than 1 take only that fraction.
        let share = if growing {
            free.max(0) * total.min(1000) / 1000
        } else {
            free.min(0)
        };
        let mut violation = 0i64;
        let mut wanted = Vec::with_capacity(items.len());
        for (it, &done) in items.iter_mut().zip(&frozen) {
            if done {
                wanted.push(0);
                continue;
            }
            let part = factor(it) * if growing { 1 } else { i64::from(it.base) };
            let target = (i64::from(it.base) + share.saturating_mul(part) / weight)
                .clamp(0, i64::from(i32::MAX)) as i32;
            it.size = target.min(it.max).max(it.min);
            violation += i64::from(it.size) - i64::from(target);
            wanted.push(target);
        }
        if violation == 0 {
            return;
        }
        for ((it, done), target) in items.iter().zip(&mut frozen).zip(wanted) {
            *done |= (violation > 0 && it.size > target) || (violation < 0 && it.size < target);
        }
    }
}

/// Width of an item in a column flex container; with several `columns` it
/// does not stretch.
pub(super) fn column_cross(
    ctx: &Ctx<'_>,
    it: &FlexItem<'_>,
    container: &ComputedStyle,
    width: i32,
    depth: usize,
    columns: bool,
) -> i32 {
    let s = &it.style;
    let room = width - it.margin[1] - it.margin[3] - it.edges.0;
    if let Some(w) = s.width.resolve(width) {
        let w = (w - outset(s, 0, width)).max(0);
        return w;
    }
    let align = s.align_self.unwrap_or(container.flex.align);
    let stretched = align == Align::Stretch && !it.auto[1] && !it.auto[3] && !columns;
    // A trial for the widths the container wants has no room of its own to
    // stretch into: the item brings its content's.
    let trial = ctx.measuring.get() > 0 && (width <= 1 || width >= UNBOUNDED);
    if stretched && !trial {
        return room.max(0);
    }
    let (min, max) = content_widths(ctx, it.node, s.clone(), it.content, depth + 1);
    let fit = (max - it.edges.0).min(room).max(0);
    if stretched {
        fit.max(min - it.edges.0)
    } else {
        fit
    }
}

/// Where the first line of text in a box sits, in page coordinates.
pub(super) fn first_baseline(b: &LayoutBox) -> Option<i32> {
    let own = b.lines.first().and_then(|line| {
        let f = line.fragments.iter().find(|f| !f.text.is_empty())?;
        Some(f.rect.y + f.style.ascent())
    });
    own.or_else(|| b.children.iter().find_map(first_baseline))
}
