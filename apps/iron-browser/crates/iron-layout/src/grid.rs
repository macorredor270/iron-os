//! CSS grid layout: `grid-template-columns` / `-rows`, named areas and
//! explicit placement, automatic placement in both flows, tracks sized by
//! their contents and the alignment of tracks and items.

use super::flex::first_baseline;
use super::*;

use iron_css::{MAX_AREAS, MAX_TRACKS};

/// Rows automatic placement may create; a runaway document would otherwise
/// allocate without bound.
const MAX_ROWS: usize = 4096;

/// One grid item: an element, a generated box or a run of text.
struct Item {
    node: Option<NodeId>,
    style: Style,
    inline: Vec<Inline>,
    depth: usize,
}

impl Item {
    fn content(&self) -> BlockContent<'_> {
        match self.node {
            Some(node) => BlockContent::Element(node),
            None => BlockContent::Inline(&self.inline),
        }
    }
}

/// Where an item goes on one axis: its first track, if it asked for one, and
/// how many it takes.
#[derive(Clone, Copy)]
struct Lines {
    start: Option<usize>,
    span: usize,
}

/// What an item asks of the tracks it covers.
struct Demand {
    start: usize,
    span: usize,
    /// The least it stands, and as wide as its longest word: what a
    /// `min-content` track gives it.
    min: i32,
    narrow: i32,
    max: i32,
}

/// Lays out the children of `node` as grid items inside `lb`; returns the
/// content height.
pub(super) fn layout_grid(ctx: &Ctx<'_>, node: NodeId, lb: &mut LayoutBox, depth: usize) -> i32 {
    let style = lb.style.clone();
    let grid = style.grid();
    let (cx, cy, width) = (lb.content.x, lb.content.y, lb.content.w);
    let gap = |l: Length| l.resolve(width).unwrap_or(0).clamp(0, MAX_HEIGHT);
    let (row_gap, column_gap) = (gap(style.flex.gap[0]), gap(style.flex.gap[1]));
    // Measuring the widest the contents get: there is no width to share.
    let unbounded = ctx.measuring.get() > 0 && width >= UNBOUNDED;

    let mut items = Vec::new();
    for child in classify_children(ctx, node, depth) {
        let (node, own, inline, depth) = match child {
            Child::Abs(id) => {
                push_pending(ctx, id, Some((cx, cy)));
                continue;
            }
            Child::Block(id, d) => (
                Some(id),
                ctx.styles.get(id).cloned().unwrap_or_default(),
                Vec::new(),
                d,
            ),
            Child::Generated(s, inline) => (None, s, inline, depth),
            Child::InlineRun(inline) => (
                None,
                Rc::new(ComputedStyle::inherit_from(&style)),
                inline,
                depth,
            ),
        };
        let style = restyle(&own, |new| {
            new.display = match own.display {
                Display::Table | Display::ListItem => own.display,
                _ => Display::Block,
            };
            new.float = None;
            stack_item(new);
        });
        items.push(Item {
            node,
            style,
            inline,
            depth,
        });
    }
    items.sort_by_key(|item| item.style.order);

    // The explicit grid.
    let mut columns: Vec<GridTrack> = grid.columns[..usize::from(grid.column_count)].to_vec();
    if let Some((minimum, fit)) = grid.auto_repeat {
        let room = width.saturating_add(column_gap) / minimum.saturating_add(column_gap).max(1);
        let mut count = (room.max(1) as usize).min(MAX_TRACKS);
        if fit || unbounded {
            count = count.min(items.len().max(1));
        }
        let track = columns.first().copied().unwrap_or(GridTrack::AUTO);
        columns = alloc::vec![track; count];
    }
    let mut rows: Vec<GridTrack> = grid.rows[..usize::from(grid.row_count)].to_vec();

    // `-1` as an end line reaches the edge of the explicit grid.
    let lines = |start: u8, span: u8, explicit: usize| {
        let start = usize::from(start).checked_sub(1);
        let span = match usize::from(span.max(1)) {
            MAX_TRACKS => explicit.saturating_sub(start.unwrap_or(0)).max(1),
            span => span,
        };
        Lines { start, span }
    };
    let places: Vec<[Lines; 2]> = items
        .iter()
        .map(|item| {
            let s = &item.style;
            match named_area(&style, s.grid_area_name) {
                Some((row, column, height, breadth)) => [
                    Lines {
                        start: Some(row),
                        span: height,
                    },
                    Lines {
                        start: Some(column),
                        span: breadth,
                    },
                ],
                None => {
                    let [rs, re, cs, ce] = s.grid_named;
                    let row = (s.grid_row_start, s.grid_row_span);
                    let column = (s.grid_column_start, s.grid_column_span);
                    let row = by_name(&grid.row_lines, [rs, re], row);
                    let column = by_name(&grid.column_lines, [cs, ce], column);
                    [
                        lines(row.0, row.1, rows.len()),
                        lines(column.0, column.1, columns.len()),
                    ]
                }
            }
        })
        .collect();
    let slots = place(
        &places,
        style.grid_flow_column,
        style.grid_flow_dense,
        rows.len(),
        columns.len(),
    );
    let reach = |axis: usize| {
        let ends = slots.iter().zip(&places);
        ends.map(|(slot, place)| slot[axis] + place[axis].span)
            .max()
            .unwrap_or(0)
    };
    let extend = |tracks: &mut Vec<GridTrack>, auto: &[GridTrack], count: usize| {
        let more = count.saturating_sub(tracks.len());
        let auto = if auto.is_empty() {
            &[GridTrack::AUTO]
        } else {
            auto
        };
        tracks.extend(auto.iter().cycle().take(more));
    };
    let (below, right) = (reach(0), reach(1).max(1));
    extend(&mut rows, &grid.auto_rows, below);
    extend(&mut columns, &grid.auto_columns, right);

    // Columns.
    let by_content = columns
        .iter()
        .any(|t| t.min < 0 || t.length.resolve(width).is_none());
    let demands: Vec<Demand> = items
        .iter_mut()
        .zip(slots.iter().zip(&places))
        .map(|(item, (slot, place))| {
            let (mut min, mut narrow, mut max) = (0, 0, 0);
            if by_content || unbounded {
                (min, narrow, max) = breadth(ctx, item, width);
            }
            Demand {
                start: slot[1],
                span: place[1].span,
                min,
                narrow,
                max,
            }
        })
        .collect();
    let widths = size_tracks(
        &columns,
        (!unbounded).then_some(width),
        column_gap,
        &demands,
        style.flex.justify == Justify::Start,
    );
    let starts = positions(&widths, column_gap, width, style.flex.justify, unbounded);

    // Each item at the width of its columns: its height decides the rows.
    let mut boxes: Vec<LayoutBox> = Vec::with_capacity(items.len());
    for (item, (slot, place)) in items.iter_mut().zip(slots.iter().zip(&places)) {
        let area = covered(&widths, slot[1], place[1].span, column_gap);
        let style_of = &item.style;
        let align = style_of.justify_self.unwrap_or(style.flex.justify_items);
        let auto = style_of.margin[1] == Length::Auto || style_of.margin[3] == Length::Auto;
        if style_of.width.resolve(area).is_none()
            && (align != Align::Stretch || auto)
            && item.node.is_none_or(|n| natural_size(ctx, n).is_none())
        {
            item.style = restyle(&item.style, |new| new.width = Length::FitContent);
        }
        let mut bx = layout_block(
            ctx,
            item.node,
            item.style.clone(),
            item.content(),
            cx + starts[slot[1]],
            cy,
            area,
            item.depth,
        );
        let free = area - bx.margin_box().w;
        let shift = aligned(align, free);
        if shift != 0 && !auto {
            translate(&mut bx, shift, 0);
        }
        boxes.push(bx);
    }

    // Rows.
    let demands: Vec<Demand> = boxes
        .iter()
        .zip(slots.iter().zip(&places))
        .map(|(bx, (slot, place))| {
            let h = bx.margin_box().h;
            Demand {
                start: slot[0],
                span: place[0].span,
                min: if bx.style.clips { 0 } else { h },
                narrow: h,
                max: h,
            }
        })
        .collect();
    let stretch = style.flex.lines.is_none();
    let sized = |room| size_tracks(&rows, room, row_gap, &demands, stretch);
    let total = |heights: &[i32]| covered(heights, 0, heights.len(), row_gap);
    let mut room = definite_height(&style, width);
    let mut heights = sized(room);
    if room.is_none()
        && let Length::Px(min) = style.min_size[1]
        && total(&heights) < min - outset(&style, 1, width)
    {
        room = Some(min - outset(&style, 1, width));
        heights = sized(room);
    }
    let used = total(&heights);
    let tops = positions(
        &heights,
        row_gap,
        room.unwrap_or(used),
        style.flex.lines.unwrap_or(Justify::Start),
        false,
    );

    // How far below its area's top the lowest shared baseline of each row is.
    let baseline = |bx: &LayoutBox| first_baseline(bx).map(|y| y - bx.margin_box().y);
    let mut lowest = BTreeMap::new();
    for ((bx, item), slot) in boxes.iter().zip(&items).zip(&slots) {
        if item.style.on_baseline(&style.flex)
            && let Some(own) = baseline(bx)
        {
            let row = lowest.entry(slot[0]).or_insert(own);
            *row = own.max(*row);
        }
    }

    for ((mut bx, item), (slot, place)) in
        boxes.into_iter().zip(&items).zip(slots.iter().zip(&places))
    {
        let area = covered(&heights, slot[0], place[0].span, row_gap);
        let s = &item.style;
        let align = s.align_self.unwrap_or(style.flex.align);
        let auto = [0, 2].map(|side| s.margin[side] == Length::Auto);
        let sizeless =
            s.aspect_ratio.is_none() && item.node.is_none_or(|n| natural_size(ctx, n).is_none());
        let height = match s.height {
            Length::Auto if align == Align::Stretch && auto == [false; 2] && sizeless => {
                let edges = bx.margin_box().h - bx.content.h;
                Some((area - edges).max(0) + outset(s, 1, width))
            }
            Length::Auto | Length::Px(_) => None,
            l => l.resolve(area),
        };
        let mb = bx.margin_box();
        // Heights do not change widths, so a measurement skips this.
        if let Some(height) = height
            && ctx.measuring.get() == 0
            && (mb.h != area || s.height != Length::Auto)
        {
            let st = restyle(&bx.style, |new| {
                new.height = Length::Px(height);
                new.margin = [
                    bx.margin.top,
                    bx.margin.right,
                    bx.margin.bottom,
                    bx.margin.left,
                ]
                .map(Length::Px);
                new.width = Length::Px(bx.content.w + outset(s, 0, width));
            });
            let across = covered(&widths, slot[1], place[1].span, column_gap);
            let content = item.content();
            bx = layout_block(ctx, item.node, st, content, mb.x, mb.y, across, item.depth);
        }
        let free = area - bx.margin_box().h;
        let shift = match auto {
            [true, true] => free / 2,
            [true, false] => free,
            [false, true] => 0,
            _ => match lowest.get(&slot[0]) {
                Some(&row) if item.style.on_baseline(&style.flex) => {
                    baseline(&bx).map_or(0, |own| row - own)
                }
                _ => aligned(align, free),
            },
        };
        translate(&mut bx, 0, tops[slot[0]] + shift);
        relative(
            &mut bx,
            covered(&widths, slot[1], place[1].span, column_gap),
        );
        lb.children.push(bx);
    }
    room.unwrap_or(used).clamp(0, MAX_HEIGHT)
}

fn aligned(align: Align, free: i32) -> i32 {
    match align {
        Align::Center => free / 2,
        Align::End => free,
        Align::Stretch | Align::Start => 0,
    }
}

/// The least width `item` asks for, the one of its longest word and the most,
/// margins included.
fn breadth(ctx: &Ctx<'_>, item: &mut Item, width: i32) -> (i32, i32, i32) {
    let style = item.style.clone();
    let content = item.content();
    item.style = settle(ctx, item.node, style, content, width, item.depth);
    let s = &item.style;
    let (edges, _) = edges_of(s, 0);
    let margin = |side: usize| match s.margin[side] {
        Length::Px(px) => px,
        _ => 0,
    };
    let outer = margin(1) + margin(3);
    let bound = |l: Length| match l {
        Length::Px(px) => Some(if s.border_box {
            px.max(edges)
        } else {
            px + edges
        }),
        _ => None,
    };
    let (mut min, mut narrow, mut max) = match bound(s.width) {
        Some(w) => (w, w, w),
        None => {
            let content = item.content();
            let (min, max) = content_widths(ctx, item.node, s.clone(), content, item.depth);
            (if s.clips_x { 0 } else { min }, min, max)
        }
    };
    if let Some(most) = bound(s.max_size[0]) {
        (min, narrow, max) = (min.min(most), narrow.min(most), max.min(most));
    }
    if let Some(least) = bound(s.min_size[0]) {
        // A `min-width` of its own is the least the track owes it, however
        // wide its content.
        (min, narrow, max) = (least, narrow.max(least), max.max(least));
    }
    let whole = |w: i32| (w + outer).max(0);
    (whole(min), whole(narrow), whole(max))
}

/// Track sizes along one axis: contents first, then the free part of `room`
/// up to what the contents want, then `fr` tracks, then (`stretch`) `auto`.
fn size_tracks(
    tracks: &[GridTrack],
    room: Option<i32>,
    gap: i32,
    demands: &[Demand],
    stretch: bool,
) -> Vec<i32> {
    let fixed = |t: &GridTrack| match (t.length, room) {
        (Length::Px(px), _) => Some(px.max(0)),
        (l, Some(room)) => l.resolve(room).map(|v| v.max(0)),
        _ => None,
    };
    let mut base: Vec<i32> = tracks
        .iter()
        .map(|t| match fixed(t).filter(|_| t.fr == 0) {
            Some(px) => t.min.clamp(0, px),
            None if t.min == i32::MAX => 0,
            None => t.min.max(0),
        })
        .collect();
    let mut most: Vec<i32> = tracks.iter().map(|t| fixed(t).unwrap_or(0)).collect();
    let by_content = |t: &GridTrack| fixed(t).is_none();
    for d in demands.iter().filter(|d| d.span == 1) {
        let t = &tracks[d.start];
        if t.min < 0 {
            let least = match t.length {
                Length::MaxContent => d.max,
                Length::MinContent => d.narrow,
                _ => d.min,
            };
            base[d.start] = base[d.start].max(least);
        }
        if by_content(t) {
            let up_to = if t.length == Length::MinContent {
                d.narrow
            } else {
                d.max
            };
            most[d.start] = most[d.start].max(up_to);
        }
    }
    for d in demands.iter().filter(|d| d.span > 1) {
        let covers = d.start..d.start + d.span;
        let gaps = gap * (d.span as i32 - 1);
        if tracks[covers.clone()].iter().any(|t| t.fr > 0) {
            continue;
        }
        for (sizes, wanted) in [(&mut base, d.min), (&mut most, d.max)] {
            let takers: Vec<usize> = covers.clone().filter(|&i| by_content(&tracks[i])).collect();
            let missing = wanted - gaps - sizes[covers.clone()].iter().sum::<i32>();
            if missing > 0 && !takers.is_empty() {
                let each = missing / takers.len() as i32;
                let rest = missing as usize % takers.len();
                for (n, i) in takers.into_iter().enumerate() {
                    sizes[i] += each + i32::from(n < rest);
                }
            }
        }
    }
    for (most, base) in most.iter_mut().zip(&base) {
        *most = (*most).max(*base);
    }
    for ((most, base), t) in most.iter_mut().zip(&base).zip(tracks) {
        *most = (*most).min(t.cap).max(*base);
    }
    let gaps = gap * (tracks.len() as i32 - 1).max(0);
    let Some(room) = room else {
        // No limit: every track gets what it wants, `fr` ones in proportion.
        let unit = tracks
            .iter()
            .zip(&most)
            .filter(|(t, _)| t.fr > 0)
            .map(|(t, &most)| i64::from(most) * 1000 / i64::from(t.fr.max(1000)))
            .max()
            .unwrap_or(0);
        return tracks
            .iter()
            .zip(most)
            .map(|(t, most)| match t.fr {
                0 => most,
                fr => (unit * i64::from(fr) / 1000) as i32,
            })
            .collect();
    };
    let mut free = room - gaps - base.iter().sum::<i32>();
    while free > 0 {
        let growing: Vec<usize> = (0..tracks.len())
            .filter(|&i| tracks[i].fr == 0 && base[i] < most[i])
            .collect();
        if growing.is_empty() {
            break;
        }
        let each = (free / growing.len() as i32).max(1);
        for i in growing {
            let more = each.min(most[i] - base[i]).min(free);
            base[i] += more;
            free -= more;
        }
    }
    if tracks.iter().any(|t| t.fr > 0) {
        share_flexible(tracks, &mut base, room - gaps);
    } else if stretch && free > 0 {
        let autos: Vec<usize> = (0..tracks.len())
            .filter(|&i| tracks[i].length == Length::Auto)
            .collect();
        for (n, &i) in autos.iter().enumerate() {
            base[i] += free / autos.len() as i32 + i32::from(n < free as usize % autos.len());
        }
    }
    base
}

/// Shares among the `fr` tracks what the others leave of `room`. A track
/// whose share is below its minimum keeps the minimum and stops sharing.
fn share_flexible(tracks: &[GridTrack], sizes: &mut [i32], room: i32) {
    let mut sharing: Vec<bool> = tracks.iter().map(|t| t.fr > 0).collect();
    loop {
        let (mut left, mut factors) = (i64::from(room), 0);
        for ((t, &size), &shares) in tracks.iter().zip(&*sizes).zip(&sharing) {
            if shares {
                factors += i64::from(t.fr);
            } else {
                left -= i64::from(size);
            }
        }
        if factors == 0 {
            return;
        }
        // Factors adding up to less than 1 take only that fraction.
        let (left, whole) = (left.max(0), factors.max(1000));
        let short = (0..tracks.len())
            .filter(|&i| sharing[i] && left * i64::from(tracks[i].fr) / whole < i64::from(sizes[i]))
            .collect::<Vec<_>>();
        if short.is_empty() {
            let (mut given, mut seen) = (0, 0);
            for (i, t) in tracks.iter().enumerate().filter(|&(i, _)| sharing[i]) {
                seen += i64::from(t.fr);
                let end = left * seen / whole;
                sizes[i] = (end - given) as i32;
                given = end;
            }
            return;
        }
        for i in short {
            sharing[i] = false;
        }
    }
}

/// Where each track starts, with the space `justify` leaves around them.
fn positions(sizes: &[i32], gap: i32, room: i32, justify: Justify, packed: bool) -> Vec<i32> {
    let free = room - covered(sizes, 0, sizes.len(), gap);
    let (mut at, between) = if packed {
        (0, 0)
    } else {
        spread(justify, free, sizes.len() as i32)
    };
    sizes
        .iter()
        .map(|size| {
            let start = at;
            at += size + gap + between;
            start
        })
        .collect()
}

/// Length of `span` tracks from `start`, with the gaps between them.
fn covered(sizes: &[i32], start: usize, span: usize, gap: i32) -> i32 {
    let tracks = &sizes[start.min(sizes.len())..(start + span).min(sizes.len())];
    (tracks.iter().sum::<i32>() + gap * (tracks.len() as i32 - 1)).max(0)
}

/// Cells covered by the named area: 0-based row, column and their spans.
fn named_area(style: &ComputedStyle, hash: u32) -> Option<(usize, usize, usize, usize)> {
    if hash == 0 {
        return None;
    }
    let grid = style.grid();
    let rows = usize::from(grid.area_rows).min(MAX_AREAS);
    let cols = usize::from(grid.area_cols).min(MAX_AREAS);
    let names = usize::from(grid.area_name_count);
    let mut found: Option<(usize, usize, usize, usize)> = None;
    for row in 0..rows {
        for col in 0..cols {
            let index = usize::from(grid.area_cells[row][col]);
            if index == 0 || index > names || grid.area_names[index - 1] != hash {
                continue;
            }
            found = Some(match found {
                Some((top, left, bottom, right)) => {
                    (top.min(row), left.min(col), bottom.max(row), right.max(col))
                }
                None => (row, col, row, col),
            });
        }
    }
    found.map(|(top, left, bottom, right)| (top, left, bottom - top + 1, right - left + 1))
}

/// `start` and `span` with the line names that exist in `lines` applied.
fn by_name(lines: &[(u32, u8, u8)], names: [u32; 2], numbers: (u8, u8)) -> (u8, u8) {
    let find = |name: u32, side: u8| {
        let found = |side| {
            lines
                .iter()
                .find(|l| name != 0 && l.0 == name && l.2 == side)
        };
        found(side).or_else(|| found(0)).map(|l| l.1)
    };
    let start = find(names[0], 1).or((numbers.0 > 0).then_some(numbers.0));
    match (start, find(names[1], 2)) {
        (Some(start), Some(end)) => (start, end.saturating_sub(start).max(1)),
        (None, Some(end)) => (end.saturating_sub(numbers.1).max(1), numbers.1),
        (start, None) => (start.unwrap_or(0), numbers.1),
    }
}

/// The first row and column of each item. Items that asked for a cell get it;
/// the rest follow one another along the flow, skipping what is taken.
fn place(
    places: &[[Lines; 2]],
    by_column: bool,
    dense: bool,
    rows: usize,
    columns: usize,
) -> Vec<[usize; 2]> {
    // `major` is the axis the grid grows along, `minor` the one that wraps.
    let (major, minor) = if by_column { (1, 0) } else { (0, 1) };
    let most = if by_column { MAX_TRACKS } else { MAX_ROWS };
    let explicit = if by_column { rows } else { columns };
    let wrap = places
        .iter()
        .map(|p| p[minor].start.unwrap_or(0) + p[minor].span)
        .fold(explicit.max(1), usize::max);
    let mut taken: Vec<Vec<bool>> = Vec::new();
    let free = |taken: &[Vec<bool>], at: [usize; 2], place: &[Lines; 2]| {
        at[1] + place[minor].span <= wrap
            && taken
                .iter()
                .skip(at[0])
                .take(place[major].span)
                .all(|line| !line[at[1]..at[1] + place[minor].span].contains(&true))
    };
    let take = |taken: &mut Vec<Vec<bool>>, at: [usize; 2], place: &[Lines; 2]| {
        let end = at[0] + place[major].span;
        if taken.len() < end {
            taken.resize(end, alloc::vec![false; wrap]);
        }
        for line in &mut taken[at[0]..end] {
            line[at[1]..at[1] + place[minor].span].fill(true);
        }
    };
    let mut found: Vec<Option<[usize; 2]>> = alloc::vec![None; places.len()];
    for (place, found) in places.iter().zip(&mut found) {
        if let (Some(a), Some(b)) = (place[major].start, place[minor].start) {
            take(&mut taken, [a, b], place);
            *found = Some([a, b]);
        }
    }
    for (place, found) in places.iter().zip(&mut found) {
        if let (Some(a), None) = (place[major].start, place[minor].start) {
            let b = (0..wrap)
                .find(|&b| free(&taken, [a, b], place))
                .unwrap_or(0);
            take(&mut taken, [a, b], place);
            *found = Some([a, b]);
        }
    }
    let mut cursor = [0, 0];
    for (place, found) in places.iter().zip(&mut found) {
        if found.is_some() {
            continue;
        }
        let last = most - place[major].span.min(most);
        // `dense` looks again from the start for a hole.
        let mut at = if dense { [0, 0] } else { cursor };
        if let Some(b) = place[minor].start {
            at[0] += usize::from(b < at[1]);
            at[1] = b;
        }
        while !free(&taken, at, place) && at[0] < last {
            if place[minor].start.is_none() && at[1] + place[minor].span < wrap {
                at[1] += 1;
            } else {
                at = [at[0] + 1, place[minor].start.unwrap_or(0)];
            }
        }
        at[0] = at[0].min(last);
        at[1] = at[1].min(wrap - place[minor].span);
        take(&mut taken, at, place);
        cursor = at;
        *found = Some(at);
    }
    found
        .into_iter()
        .map(|at| {
            let at = at.unwrap_or([0, 0]);
            if by_column { [at[1], at[0]] } else { at }
        })
        .collect()
}

#[cfg(test)]
mod line_tests {
    use super::by_name;

    #[test]
    fn a_name_spans_from_its_start_to_its_end_line() {
        let lines = [(7, 2, 1), (7, 5, 2)];
        assert_eq!(by_name(&lines, [7, 7], (0, 1)), (2, 3));
        assert_eq!(by_name(&lines, [0, 0], (4, 2)), (4, 2));
    }
}
