//! CSS grid layout: `grid-template-columns`, `grid-template-rows`, named
//! areas (`grid-template-areas`/`grid-area`) and explicit placement with
//! `grid-column`/`grid-row` (including `span`). Items without a definite
//! position are auto-placed into the first free cells, row by row or down
//! the columns with `grid-auto-flow: column`. Implicit columns are not
//! created: items that would overflow the explicit columns wrap instead.

use super::*;

use iron_css::{MAX_AREAS, MAX_TRACKS};

/// Rows the auto-placement scan may create before giving up; a runaway
/// document would otherwise allocate without bound.
const MAX_GRID_ROWS: usize = 64;

/// One grid item: a block or an anonymous run of inline content.
enum Cell {
    Block {
        node: NodeId,
        depth: usize,
    },
    Run {
        own: Option<Style>,
        items: Vec<Inline>,
    },
}

/// Where an item sits in the grid. `col_auto`/`row_auto` mean "let the
/// placement algorithm choose".
#[derive(Clone, Copy)]
struct Slot {
    col: usize,
    col_span: usize,
    row: usize,
    row_span: usize,
    col_auto: bool,
    row_auto: bool,
}

/// Lays out the children of `node` as grid items inside `lb`; returns the
/// content height. Every item is a block inside its cells; rows are as tall
/// as their tallest item (or their `grid-template-rows` track).
pub(super) fn layout_grid(ctx: &Ctx<'_>, node: NodeId, lb: &mut LayoutBox, depth: usize) -> i32 {
    let mut style = lb.style.clone();
    let (cx, cy, width) = (lb.content.x, lb.content.y, lb.content.w);
    let column_gap = style.flex.gap[1].resolve(width).unwrap_or(0).max(0);
    if let Some((minimum, fit)) = style.grid().auto_repeat {
        let room = (width.saturating_add(column_gap)) / minimum.saturating_add(column_gap);
        let mut columns = (room.max(1) as usize).min(MAX_TRACKS);
        if fit {
            let items = classify_children(ctx, node, depth)
                .iter()
                .filter(|c| !matches!(c, Child::Abs(_)))
                .count();
            columns = columns.min(items.max(1));
        }
        let grid = Rc::make_mut(&mut style).grid_mut();
        grid.columns = [GridTrack {
            length: Length::Auto,
            fr: 1000,
            min: 0,
        }; MAX_TRACKS];
        grid.column_count = columns as u8;
    }
    let count = style.grid().column_count.max(1) as usize;
    let row_gap = style.flex.gap[0].resolve(width).unwrap_or(0).max(0);

    // Track widths: fixed lengths first, the rest shared by `fr` factors
    // (or equally between `auto` tracks when there is no `fr`).
    let mut fixed = 0i64;
    let mut fr_total = 0i64;
    let mut auto = 0i64;
    for index in 0..count {
        let track = column(&style, index);
        if track.fr > 0 {
            fr_total += i64::from(track.fr);
        } else if track.length == Length::Auto {
            auto += 1;
        } else if let Some(px) = track.length.resolve(width) {
            fixed += i64::from(px.max(0));
        }
    }
    let free = (i64::from(width) - column_gap as i64 * (count as i64 - 1) - fixed).max(0);
    // An `fr` track whose share is below its minimum keeps the minimum and
    // leaves the sharing; each pass freezes at least one.
    let mut free = free;
    let mut frozen = [false; MAX_TRACKS];
    for _ in 0..count {
        let mut changed = false;
        for index in 0..count {
            let track = column(&style, index);
            if track.fr > 0
                && !frozen[index]
                && fr_total > 0
                && free * i64::from(track.fr) / fr_total < i64::from(track.min)
            {
                frozen[index] = true;
                fr_total -= i64::from(track.fr);
                free = (free - i64::from(track.min)).max(0);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // `fr` factors are thousandths, so one unit is "px per 1000fr".
    let unit = if fr_total > 0 {
        free * 1000 / fr_total
    } else if auto > 0 {
        free / auto
    } else {
        0
    };
    let mut widths = [0i32; MAX_TRACKS];
    let mut starts = [0i32; MAX_TRACKS];
    let mut x = cx;
    for index in 0..count {
        let track = column(&style, index);
        widths[index] = if frozen[index] {
            track.min
        } else if track.fr > 0 {
            (i64::from(track.fr) * unit / 1000) as i32
        } else if track.length == Length::Auto {
            unit as i32
        } else {
            track.length.resolve(width).unwrap_or(0).max(track.min)
        };
        starts[index] = x;
        x += widths[index] + column_gap;
    }

    // Collect the items and their requested cells.
    let mut cells: Vec<Cell> = Vec::new();
    let mut slots: Vec<Slot> = Vec::new();
    for child in classify_children(ctx, node, depth) {
        match child {
            Child::Abs(id) => push_pending(ctx, id, Some((cx, cy))),
            run @ (Child::InlineRun(_) | Child::Generated(..)) => {
                let (own, items) = match run {
                    Child::Generated(s, items) => (Some(s), items),
                    Child::InlineRun(items) => (None, items),
                    _ => continue,
                };
                cells.push(Cell::Run { own, items });
                // Text spans the whole grid, in its own row.
                slots.push(Slot {
                    col: 0,
                    col_span: count,
                    row: 0,
                    row_span: 1,
                    col_auto: false,
                    row_auto: true,
                });
            }
            Child::Block(id, child_depth) => {
                let Some(child_style) = ctx.styles.get(id).cloned() else {
                    continue;
                };
                if child_style.display == Display::None {
                    continue;
                }
                let mut col = usize::from(child_style.grid_column_start.saturating_sub(1));
                let mut col_span = usize::from(child_style.grid_column_span.max(1)).min(count);
                let mut row = usize::from(child_style.grid_row_start.saturating_sub(1));
                let mut row_span = usize::from(child_style.grid_row_span.max(1)).min(MAX_GRID_ROWS);
                let mut col_auto = child_style.grid_column_start == 0;
                let mut row_auto = child_style.grid_row_start == 0;
                if let Some((area_row, area_col, area_rows, area_cols)) =
                    named_area(&style, child_style.grid_area_name)
                {
                    row = area_row;
                    col = area_col;
                    row_span = area_rows;
                    col_span = area_cols.min(count);
                    col_auto = false;
                    row_auto = false;
                }
                cells.push(Cell::Block {
                    node: id,
                    depth: child_depth,
                });
                slots.push(Slot {
                    col: col.min(count - col_span.min(count)),
                    col_span,
                    row: row.min(MAX_GRID_ROWS - 1),
                    row_span,
                    col_auto,
                    row_auto,
                });
            }
        }
    }

    // Reserve every fully definite cell first, then auto-place the rest, so
    // an earlier automatic item cannot steal a later item's explicit cell.
    let mut occupied: Vec<Vec<bool>> = Vec::new();
    for slot in slots.iter_mut() {
        if !slot.col_auto && !slot.row_auto {
            fill_cells(&mut occupied, *slot, count);
        }
    }
    for slot in slots.iter_mut() {
        if slot.col_auto || slot.row_auto {
            place_item(
                &mut occupied,
                slot,
                count,
                style.grid_flow_column,
                usize::from(style.grid().row_count).max(1),
            );
        }
    }

    // Measure each item at its column width: its height decides the row.
    let mut measured: Vec<(LayoutBox, usize, usize)> = Vec::new();
    for (cell, slot) in cells.iter().zip(slots.iter()) {
        let w = span_width(&widths, slot.col, slot.col_span, column_gap);
        let mut block = match cell {
            Cell::Block {
                node,
                depth: child_depth,
            } => {
                let Some(child_style) = ctx.styles.get(*node).cloned() else {
                    continue;
                };
                layout_block(
                    ctx,
                    Some(*node),
                    definite(child_style, definite_height(&style, width)),
                    BlockContent::Element(*node),
                    starts[slot.col],
                    0,
                    w,
                    *child_depth,
                )
            }
            Cell::Run { own, items } => {
                let anon = Rc::new(ComputedStyle {
                    display: Display::Block,
                    ..own
                        .as_deref()
                        .map_or_else(|| ComputedStyle::inherit_from(&style), Clone::clone)
                });
                layout_block(
                    ctx,
                    None,
                    anon,
                    BlockContent::Inline(items),
                    starts[slot.col],
                    0,
                    w,
                    depth,
                )
            }
        };
        relative(&mut block, w);
        measured.push((block, slot.row, slot.row_span));
    }

    // Row heights: `grid-template-rows` tracks set a minimum, content makes
    // them grow. A `fr` row in an auto-height grid behaves like `auto`.
    let rows = measured
        .iter()
        .map(|(_, row, span)| row + span)
        .max()
        .unwrap_or(0)
        .max(usize::from(style.grid().row_count))
        .min(MAX_GRID_ROWS);
    let mut heights = alloc::vec![0i32; rows];
    for (index, height) in heights.iter_mut().enumerate() {
        if index < usize::from(style.grid().row_count)
            && let Length::Px(px) = row_track(&style, index).length
        {
            *height = px.max(0);
        }
    }
    for (block, row, span) in &measured {
        let span = (*span).min(rows - *row).max(1);
        let share = (block.margin_box().h + span as i32 - 1) / span as i32;
        for offset in 0..span {
            heights[row + offset] = heights[row + offset].max(share);
        }
    }
    let mut row_y = alloc::vec![0i32; rows];
    let mut y = cy;
    for index in 0..rows {
        row_y[index] = y;
        y += heights[index] + row_gap;
    }
    let height = if rows == 0 {
        0
    } else {
        (y - cy - row_gap).max(0)
    };

    let mut boxes = Vec::new();
    for (mut block, row, _) in measured {
        let margin = block.margin_box();
        translate(&mut block, 0, row_y[row] - margin.y);
        boxes.push(block);
    }
    lb.children = boxes;
    height.clamp(0, MAX_HEIGHT)
}

/// `grid-template-columns` track `index` (or `auto` past the list).
fn column(style: &ComputedStyle, index: usize) -> GridTrack {
    if index < usize::from(style.grid().column_count) {
        style.grid().columns[index]
    } else {
        GridTrack::AUTO
    }
}

/// `grid-template-rows` track `index` (or `auto` past the list).
fn row_track(style: &ComputedStyle, index: usize) -> GridTrack {
    if index < usize::from(style.grid().row_count) {
        style.grid().rows[index]
    } else {
        GridTrack::AUTO
    }
}

fn span_width(widths: &[i32; MAX_TRACKS], col: usize, span: usize, gap: i32) -> i32 {
    let span = span.max(1).min(MAX_TRACKS - col);
    let mut total = 0;
    for index in 0..span {
        total += widths[col + index];
    }
    (total + gap * (span as i32 - 1)).max(0)
}

fn free_cells(occupied: &[Vec<bool>], slot: Slot, count: usize) -> bool {
    let cols = slot.col_span.min(count);
    if slot.col + cols > count {
        return false;
    }
    for line in occupied.iter().skip(slot.row).take(slot.row_span) {
        if line[slot.col..slot.col + cols].iter().any(|&taken| taken) {
            return false;
        }
    }
    true
}

fn fill_cells(occupied: &mut Vec<Vec<bool>>, slot: Slot, count: usize) {
    let cols = slot.col_span.min(count);
    while occupied.len() < slot.row + slot.row_span {
        occupied.push(alloc::vec![false; count]);
    }
    for line in occupied.iter_mut().skip(slot.row).take(slot.row_span) {
        for cell in &mut line[slot.col..slot.col + cols] {
            *cell = true;
        }
    }
}

/// Chooses the cells of an item that asked for `auto` on either axis and
/// marks them as taken.
/// Cells covered by the named area: 0-based row, column and their spans.
fn named_area(style: &ComputedStyle, hash: u32) -> Option<(usize, usize, usize, usize)> {
    if hash == 0 {
        return None;
    }
    let rows = usize::from(style.grid().area_rows).min(MAX_AREAS);
    let cols = usize::from(style.grid().area_cols).min(MAX_AREAS);
    let names = usize::from(style.grid().area_name_count);
    let mut found: Option<(usize, usize, usize, usize)> = None;
    for row in 0..rows {
        for col in 0..cols {
            let index = usize::from(style.grid().area_cells[row][col]);
            if index == 0 || index > names || style.grid().area_names[index - 1] != hash {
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

fn place_item(
    occupied: &mut Vec<Vec<bool>>,
    slot: &mut Slot,
    count: usize,
    column_flow: bool,
    row_limit: usize,
) {
    let cols = slot.col_span.min(count);
    if !slot.col_auto && !slot.row_auto {
        fill_cells(occupied, *slot, count);
        return;
    }
    if !slot.row_auto {
        // A definite row: first free column range in it.
        let mut row = slot.row;
        for _ in 0..MAX_GRID_ROWS {
            for col in 0..=count.saturating_sub(cols) {
                let mut candidate = Slot { col, row, ..*slot };
                candidate.col_auto = false;
                if free_cells(occupied, candidate, count) {
                    slot.col = col;
                    slot.row = row;
                    fill_cells(occupied, *slot, count);
                    return;
                }
            }
            row += 1;
        }
        slot.row = row;
        slot.col = 0;
        fill_cells(occupied, *slot, count);
        return;
    }
    if !slot.col_auto {
        // A definite column: first free row for it.
        let col = slot.col.min(count.saturating_sub(cols));
        slot.col = col;
        for row in 0..MAX_GRID_ROWS {
            let mut candidate = Slot { row, ..*slot };
            candidate.row_auto = false;
            if free_cells(occupied, candidate, count) {
                slot.row = row;
                fill_cells(occupied, *slot, count);
                return;
            }
        }
        slot.row = MAX_GRID_ROWS;
        fill_cells(occupied, *slot, count);
        return;
    }
    // Fully automatic: the first free cell that fits the span, row by row,
    // or — with `grid-auto-flow: column` — down the explicit rows and then
    // on to the next column. Without row tracks a column has one row, so the
    // items simply run across the columns (CSS would create implicit columns
    // here; this engine wraps into a new row instead).
    let fits = |occupied: &[Vec<bool>], row: usize, col: usize, slot: &Slot| {
        let mut candidate = Slot { col, row, ..*slot };
        candidate.col_auto = false;
        candidate.row_auto = false;
        free_cells(occupied, candidate, count)
    };
    if column_flow {
        let rows = row_limit.clamp(1, MAX_GRID_ROWS);
        let mut band = 0;
        while band * rows < MAX_GRID_ROWS {
            for col in 0..=count.saturating_sub(cols) {
                for row in band * rows..((band + 1) * rows).min(MAX_GRID_ROWS) {
                    if fits(occupied, row, col, slot) {
                        slot.col = col;
                        slot.row = row;
                        fill_cells(occupied, *slot, count);
                        return;
                    }
                }
            }
            band += 1;
        }
    } else {
        for row in 0..MAX_GRID_ROWS {
            for col in 0..=count.saturating_sub(cols) {
                if fits(occupied, row, col, slot) {
                    slot.col = col;
                    slot.row = row;
                    fill_cells(occupied, *slot, count);
                    return;
                }
            }
        }
    }
    slot.row = MAX_GRID_ROWS;
    slot.col = 0;
    fill_cells(occupied, *slot, count);
}
