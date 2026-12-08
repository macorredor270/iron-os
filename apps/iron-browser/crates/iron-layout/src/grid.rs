//! CSS grid layout: `grid-template-columns` plus automatic rows in source
//! order. Explicit placement (`grid-column`/`grid-row`), areas and
//! `grid-template-rows` are parsed but not laid out yet.

use super::*;

/// Lays out the children of `node` as grid items inside `lb`; returns the
/// content height. Every item is a block in its column; rows are as tall as
/// their tallest item.
pub(super) fn layout_grid(ctx: &Ctx<'_>, node: NodeId, lb: &mut LayoutBox, depth: usize) -> i32 {
    let style = lb.style;
    let (cx, cy, width) = (lb.content.x, lb.content.y, lb.content.w);
    let count = style.grid_column_count.max(1) as usize;
    let column_gap = style.flex.gap[1].resolve(width).unwrap_or(0).max(0);
    let row_gap = style.flex.gap[0].resolve(width).unwrap_or(0).max(0);

    // Track widths: fixed lengths first, the rest shared by `fr` factors
    // (or equally between `auto` tracks when there is no `fr`).
    let mut fixed = 0i64;
    let mut fr_total = 0i64;
    let mut auto = 0i64;
    for index in 0..count {
        let track = track(style, index);
        if track.fr > 0 {
            fr_total += i64::from(track.fr);
        } else if track.length == Length::Auto {
            auto += 1;
        } else if let Some(px) = track.length.resolve(width) {
            fixed += i64::from(px.max(0));
        }
    }
    let free = (i64::from(width) - column_gap as i64 * (count as i64 - 1) - fixed).max(0);
    // `fr` factors are thousandths, so one unit is "px per 1000fr".
    let unit = if fr_total > 0 {
        free * 1000 / fr_total
    } else if auto > 0 {
        free / auto
    } else {
        0
    };
    let mut widths = [0i32; 6];
    let mut starts = [0i32; 6];
    let mut x = cx;
    for index in 0..count {
        let track = track(style, index);
        widths[index] = if track.fr > 0 {
            (i64::from(track.fr) * unit / 1000) as i32
        } else if track.length == Length::Auto {
            unit as i32
        } else {
            track.length.resolve(width).unwrap_or(0).max(0)
        };
        starts[index] = x;
        x += widths[index] + column_gap;
    }

    let mut boxes: Vec<LayoutBox> = Vec::new();
    let mut row_y = cy;
    let mut row_height = 0i32;
    let mut column = 0usize;
    for child in classify_children(ctx, node, depth) {
        match child {
            Child::Abs(id) => push_pending(ctx, id, Some((cx, row_y))),
            Child::InlineRun(items) => {
                // Text spans the whole grid, in its own row.
                if column != 0 {
                    row_y += row_height + row_gap;
                    row_height = 0;
                    column = 0;
                }
                let anon = ComputedStyle {
                    display: Display::Block,
                    ..ComputedStyle::inherit_from(&style)
                };
                let mut block = layout_block(
                    ctx,
                    None,
                    anon,
                    BlockContent::Inline(&items),
                    cx,
                    row_y,
                    width,
                    depth,
                );
                let margin_box = block.margin_box();
                row_y += margin_box.h + row_gap;
                relative(&mut block, width);
                boxes.push(block);
            }
            Child::Block(id, child_depth) => {
                let Some(child_style) = ctx.styles.get(id).copied() else {
                    continue;
                };
                if child_style.display == Display::None {
                    continue;
                }
                let slot = column.min(count - 1);
                let mut block = layout_block(
                    ctx,
                    Some(id),
                    child_style,
                    BlockContent::Element(id),
                    starts[slot],
                    row_y,
                    widths[slot],
                    child_depth,
                );
                row_height = row_height.max(block.margin_box().h);
                relative(&mut block, widths[slot]);
                boxes.push(block);
                column += 1;
                if column >= count {
                    row_y += row_height + row_gap;
                    row_height = 0;
                    column = 0;
                }
            }
        }
    }
    let height = if column == 0 {
        if row_y > cy { row_y - cy - row_gap } else { 0 }
    } else {
        row_y - cy + row_height
    };
    lb.children = boxes;
    height.clamp(0, MAX_HEIGHT)
}

fn track(style: ComputedStyle, index: usize) -> GridTrack {
    if index < style.grid_column_count as usize {
        style.grid_columns[index]
    } else {
        GridTrack::AUTO
    }
}
