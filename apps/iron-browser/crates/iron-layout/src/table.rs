//! Table layout.

use super::*;

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

pub(super) struct TableRow {
    node: NodeId,
    /// Cells and their `colspan`.
    cells: Vec<(NodeId, usize)>,
}

pub(super) fn display_of(ctx: &Ctx<'_>, node: NodeId) -> Option<Display> {
    ctx.doc.element(node)?;
    ctx.styles.get(node).map(|s| s.display)
}

/// Rows of `table` (directly, in row groups, or inside wrappers such as a
/// stray `<form>`), and its captions.
pub(super) fn table_rows(ctx: &Ctx<'_>, table: NodeId) -> (Vec<NodeId>, Vec<TableRow>) {
    fn walk(
        ctx: &Ctx<'_>,
        node: NodeId,
        level: usize,
        caps: &mut Vec<NodeId>,
        rows: &mut Vec<TableRow>,
    ) {
        for &child in ctx.doc.children(node) {
            match display_of(ctx, child) {
                Some(Display::TableRow) => {
                    let mut cells = Vec::new();
                    cells_of(ctx, child, 0, &mut cells);
                    rows.push(TableRow { node: child, cells });
                }
                Some(Display::None) | None => {}
                Some(_) if ctx.doc.element(child).is_some_and(|e| e.tag == "caption") => {
                    caps.push(child)
                }
                Some(Display::Table) => {}
                Some(_) if level < 3 => walk(ctx, child, level + 1, caps, rows),
                Some(_) => {}
            }
        }
    }
    fn cells_of(ctx: &Ctx<'_>, row: NodeId, level: usize, out: &mut Vec<(NodeId, usize)>) {
        for &child in ctx.doc.children(row) {
            match display_of(ctx, child) {
                Some(Display::TableCell) => {
                    let span = ctx
                        .doc
                        .element(child)
                        .and_then(|e| e.attr("colspan"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(1)
                        .clamp(1, 64);
                    out.push((child, span));
                }
                Some(Display::None) | Some(Display::Table) | None => {}
                Some(_) if level < 2 => cells_of(ctx, child, level + 1, out),
                Some(_) => {}
            }
        }
    }
    let mut caps = Vec::new();
    let mut rows = Vec::new();
    walk(ctx, table, 0, &mut caps, &mut rows);
    (caps, rows)
}

/// Width the content of a laid-out box needs (widest line or child).
pub(super) fn extent(lb: &LayoutBox) -> i32 {
    if lb.style.display == Display::Table {
        return lb.content.w;
    }
    if lb.style.flex_container && !lb.style.flex.column {
        // Measured rows are packed at the start: the last right edge.
        return lb
            .children
            .iter()
            .filter(|c| !c.style.out_of_flow())
            .map(|c| {
                let m = c.margin_box();
                m.x + m.w - lb.content.x
            })
            .max()
            .unwrap_or(0)
            .max(0);
    }
    let mut w = 0;
    for line in &lb.lines {
        if let (Some(first), Some(last)) = (line.fragments.first(), line.fragments.last()) {
            w = w.max(last.rect.x + last.rect.w - first.rect.x);
        }
    }
    for c in &lb.children {
        let inner = match c.style.width {
            Length::Px(px) => px,
            _ => extent(c),
        };
        let side = |l: Length, used: i32| if l == Length::Auto { 0 } else { used.max(0) };
        w = w.max(
            side(c.style.margin[3], c.margin.left)
                + c.border.left
                + c.padding.left
                + inner
                + c.padding.right
                + c.border.right
                + side(c.style.margin[1], c.margin.right),
        );
    }
    w
}

/// A cell's style as laid out inside its column: no margins, width from the
/// column.
pub(super) fn cell_style(ctx: &Ctx<'_>, cell: NodeId) -> ComputedStyle {
    let s = ctx
        .styles
        .get(cell)
        .copied()
        .unwrap_or(ComputedStyle::INITIAL);
    ComputedStyle {
        display: Display::Block,
        margin: [Length::Px(0); 4],
        width: Length::Auto,
        ..s
    }
}

/// Minimum and maximum border-box widths of a cell.
pub(super) fn cell_widths(ctx: &Ctx<'_>, cell: NodeId, depth: usize) -> (i32, i32) {
    let style = cell_style(ctx, cell);
    let measure = |cb: i32| {
        let lb = layout_block(
            ctx,
            Some(cell),
            style,
            BlockContent::Element(cell),
            0,
            0,
            cb,
            depth,
        );
        extent(&lb) + lb.padding.left + lb.padding.right + lb.border.left + lb.border.right
    };
    let (min, max) = measuring(ctx, || {
        let min = measure(1);
        (min, measure(1 << 16).max(min))
    });
    match ctx.styles.get(cell).map(|s| s.width) {
        // An explicit width fixes the column (but never below the content).
        Some(Length::Px(px)) => {
            let edges = style
                .padding
                .iter()
                .filter_map(|p| p.resolve(0))
                .sum::<i32>()
                + style.border[1].used_width()
                + style.border[3].used_width();
            let w = (px + edges).max(min);
            (w, w)
        }
        _ => (min, max),
    }
}

/// Moves a laid-out box and everything inside it.
pub(super) fn translate(lb: &mut LayoutBox, dx: i32, dy: i32) {
    lb.content.x += dx;
    lb.content.y += dy;
    translate_inside(lb, dx, dy);
}

pub(super) fn translate_inside(lb: &mut LayoutBox, dx: i32, dy: i32) {
    for line in &mut lb.lines {
        line.rect.x += dx;
        line.rect.y += dy;
        for f in &mut line.fragments {
            f.rect.x += dx;
            f.rect.y += dy;
        }
    }
    match &mut lb.marker {
        Some(Marker::Square { rect, .. }) => {
            rect.x += dx;
            rect.y += dy;
        }
        Some(Marker::Text(f)) => {
            f.rect.x += dx;
            f.rect.y += dy;
        }
        None => {}
    }
    for c in &mut lb.children {
        translate(c, dx, dy);
    }
}

/// Lays out the rows and cells of `table` inside `lb`, a box sized for a
/// containing block `cb` wide; returns the content height. Shrinks `lb` to its columns when its width is `auto`.
pub(super) fn layout_table(
    ctx: &Ctx<'_>,
    table: NodeId,
    lb: &mut LayoutBox,
    cb: i32,
    depth: usize,
) -> i32 {
    let style = lb.style;
    let sp = style.border_spacing;
    let (captions, rows) = table_rows(ctx, table);
    let ncols = rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.1).sum::<usize>())
        .max()
        .unwrap_or(0)
        .min(256);
    // Column minimum and maximum widths.
    let mut min = alloc::vec![0i32; ncols];
    let mut max = alloc::vec![0i32; ncols];
    let mut spanning = Vec::new();
    for row in &rows {
        let mut col = 0;
        for &(cell, span) in &row.cells {
            if col >= ncols {
                break;
            }
            let span = span.min(ncols - col);
            let (lo, hi) = cell_widths(ctx, cell, depth + 2);
            if span == 1 {
                min[col] = min[col].max(lo);
                max[col] = max[col].max(hi);
            } else {
                spanning.push((col, span, lo, hi));
            }
            col += span;
        }
    }
    // Spanning cells widen their columns evenly when they need more room.
    for (col, span, lo, hi) in spanning {
        let gaps = sp * (span as i32 - 1);
        for (w, need) in [(&mut min, lo), (&mut max, hi)] {
            let have: i32 = w[col..col + span].iter().sum::<i32>() + gaps;
            if need > have {
                let extra = need - have;
                for (i, c) in w[col..col + span].iter_mut().enumerate() {
                    *c += extra / span as i32 + i32::from((i as i32) < extra % span as i32);
                }
            }
        }
    }
    for i in 0..ncols {
        max[i] = max[i].max(min[i]);
    }
    let spacing = sp * (ncols as i32 + 1);
    let total_min: i32 = min.iter().sum::<i32>() + spacing;
    let total_max: i32 = max.iter().sum::<i32>() + spacing;
    // Table content width: explicit, or shrink-to-fit inside the space.
    let available = lb.content.w;
    let explicit = style.width != Length::Auto;
    let width = if explicit {
        available.max(total_min)
    } else {
        total_max.min(available).max(total_min)
    };
    let mut cols = min.clone();
    if width >= total_max {
        cols.clone_from(&max);
        let extra = width - total_max;
        let weight: i64 = max.iter().map(|&m| i64::from(m.max(1))).sum();
        if extra > 0 && weight > 0 {
            let mut given = 0;
            for i in 0..ncols {
                let share = (i64::from(extra) * i64::from(max[i].max(1)) / weight) as i32;
                cols[i] += share;
                given += share;
            }
            if let Some(last) = cols.last_mut() {
                *last += extra - given;
            }
        }
    } else if total_max > total_min {
        let free = i64::from(width - total_min);
        let range = i64::from(total_max - total_min);
        for i in 0..ncols {
            cols[i] += (i64::from(max[i] - min[i]) * free / range) as i32;
        }
    }
    let table_w = if ncols == 0 {
        width.min(available)
    } else {
        cols.iter().sum::<i32>() + spacing
    };
    // Auto margins centre the table in its containing block; so does a
    // centring parent (`<center>`, `align=center`), as in other browsers.
    let parent_centres = ctx
        .doc
        .parent(table)
        .and_then(|p| ctx.styles.get(p))
        .is_some_and(|p| p.text_align == TextAlign::Center);
    let edges = lb.padding.left + lb.padding.right + lb.border.left + lb.border.right;
    let auto = (
        style.margin[3] == Length::Auto,
        style.margin[1] == Length::Auto,
    );
    let left = if auto.1 && !auto.0 {
        lb.margin.left
    } else if auto.0 && !auto.1 {
        cb - table_w - edges - lb.margin.right
    } else if auto.0 || parent_centres {
        (cb - table_w - edges) / 2
    } else {
        lb.margin.left
    }
    .max(0);
    lb.content.x += left - lb.margin.left;
    lb.margin.left = left;
    lb.margin.right = cb - table_w - edges - left;
    lb.content.w = table_w;
    let (cx, cy) = (lb.content.x, lb.content.y);
    let mut y = cy;
    for cap in captions {
        let s = ctx
            .styles
            .get(cap)
            .copied()
            .unwrap_or(ComputedStyle::INITIAL);
        let s = ComputedStyle {
            display: Display::Block,
            ..s
        };
        let b = layout_block(
            ctx,
            Some(cap),
            s,
            BlockContent::Element(cap),
            cx,
            y,
            table_w,
            depth + 1,
        );
        let m = b.margin_box();
        y = m.y + m.h;
        lb.children.push(b);
    }
    y += sp;
    for row in &rows {
        let row_style = ctx
            .styles
            .get(row.node)
            .copied()
            .unwrap_or(ComputedStyle::INITIAL);
        let mut cells = Vec::new();
        let mut x = cx + sp;
        let mut col = 0;
        let mut height = match row_style.height {
            Length::Px(px) => px,
            _ => 0,
        };
        for &(cell, span) in &row.cells {
            if col >= ncols {
                break;
            }
            let span = span.min(ncols - col);
            let w = cols[col..col + span].iter().sum::<i32>() + sp * (span as i32 - 1);
            let s = cell_style(ctx, cell);
            let b = layout_block(
                ctx,
                Some(cell),
                s,
                BlockContent::Element(cell),
                x,
                y,
                w,
                depth + 2,
            );
            height = height.max(b.border_box().h);
            cells.push(b);
            x += w + sp;
            col += span;
        }
        // Cells stretch to the row; their content moves by vertical-align.
        for b in &mut cells {
            let extra = height - b.border_box().h;
            let dy = match b.style.vertical_align {
                VerticalAlign::Middle => extra / 2,
                VerticalAlign::Bottom => extra,
                VerticalAlign::Top | VerticalAlign::Baseline => 0,
            };
            translate_inside(b, 0, dy);
            b.content.h += extra;
        }
        lb.children.push(LayoutBox {
            node: Some(row.node),
            label: label(ctx.doc, row.node),
            style: ComputedStyle {
                display: Display::Block,
                margin: [Length::Px(0); 4],
                padding: [Length::Px(0); 4],
                border: ComputedStyle::INITIAL.border,
                ..row_style
            },
            content: Rect {
                x: cx,
                y,
                w: table_w,
                h: height,
            },
            padding: Edges::default(),
            border: Edges::default(),
            margin: Edges::default(),
            children: cells,
            lines: Vec::new(),
            marker: None,
        });
        y = (y + height + sp).min(MAX_HEIGHT);
    }
    y - cy
}
