//! Table layout.

use super::*;

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

pub(super) struct TableRow {
    node: NodeId,
    /// Cells with their `colspan` and `rowspan`.
    pub(super) cells: Vec<TableCell>,
}

#[derive(Clone, Copy)]
pub(super) struct TableCell {
    node: NodeId,
    colspan: usize,
    rowspan: usize,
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
        // Whether the last row is one made up for cells that have none.
        let mut loose = false;
        for &child in ctx.doc.children(node) {
            let display = display_of(ctx, child);
            if display == Some(Display::TableCell) {
                if !loose {
                    let cells = Vec::new();
                    rows.push(TableRow { node: child, cells });
                    loose = true;
                }
                if let Some(row) = rows.last_mut() {
                    row.cells.push(cell(ctx, child));
                }
                continue;
            }
            loose &= display.is_none_or(|d| d == Display::None);
            match display {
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
    fn cell(ctx: &Ctx<'_>, node: NodeId) -> TableCell {
        let element = ctx.doc.element(node);
        let attr = |name: &str| {
            element
                .and_then(|e| e.attr(name))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, 64)
        };
        TableCell {
            node,
            colspan: attr("colspan"),
            rowspan: attr("rowspan"),
        }
    }
    fn cells_of(ctx: &Ctx<'_>, row: NodeId, level: usize, out: &mut Vec<TableCell>) {
        for &child in ctx.doc.children(row) {
            match display_of(ctx, child) {
                Some(Display::TableCell) => out.push(cell(ctx, child)),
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

/// How wide a line's content is. Borders come last in the list, so the ends
/// are not the first and last fragments.
fn span(line: &LineBox) -> i32 {
    let left = line
        .fragments
        .iter()
        .map(|f| f.rect.x - f.style.shift[0])
        .min()
        .unwrap_or(0);
    let right = line
        .fragments
        .iter()
        .map(|f| f.rect.x - f.style.shift[0] + f.rect.w)
        .max();
    right.map_or(0, |right| right - left)
}

/// Width the content of a laid-out box needs (widest line or child).
pub(super) fn extent(lb: &LayoutBox) -> i32 {
    if lb.style.display == Display::Table {
        return lb.content.w;
    }
    if lb.style.grid_container || (lb.style.flex_container && !lb.style.flex.column) {
        // A measured row has no free space between its items. `row-reverse`
        // packs them at the far end, so take both edges from the items.
        let items = || {
            let flow = lb.children.iter().filter(|c| !c.style.out_of_flow());
            flow.map(LayoutBox::margin_box)
        };
        let right = items().map(|m| m.x + m.w).max().unwrap_or(0);
        let left = items().map(|m| m.x).min().unwrap_or(0);
        return (right - left).max(0);
    }
    let mut w = 0;
    let indent = lb.style.text_indent.resolve(0).unwrap_or(0);
    for (i, line) in lb.lines.iter().enumerate() {
        w = w.max(span(line) + if i == 0 { indent } else { 0 });
    }
    for c in lb.children.iter().filter(|c| !c.style.out_of_flow()) {
        let inner = match c.style.width {
            Length::Px(px) => (px - outset(&c.style, 0, 0)).max(0),
            // Size containment: a query container counts as empty.
            _ if c.style.container != iron_css::Container::None => 0,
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
    // Floats on one row take room from each other and from its line.
    let floats = || {
        let floated = lb.children.iter().filter(|c| c.style.float.is_some());
        floated.map(LayoutBox::margin_box)
    };
    let covers = |r: Rect, y: i32| r.y <= y && y < r.y + r.h;
    for y in floats()
        .map(|m| m.y)
        .chain(lb.lines.iter().map(|l| l.rect.y))
    {
        let beside: i32 = floats().filter(|&m| covers(m, y)).map(|m| m.w).sum();
        if beside == 0 {
            continue;
        }
        let text = lb.lines.iter().filter(|l| covers(l.rect, y)).map(span);
        w = w.max(beside + text.max().unwrap_or(0));
    }
    w
}

/// A cell's style as laid out inside its column: no margins, width from the
/// column.
pub(super) fn cell_style(ctx: &Ctx<'_>, cell: NodeId) -> Style {
    let s = ctx.styles.get(cell).cloned().unwrap_or_default();
    restyle(&s, |new| {
        new.display = Display::Block;
        new.margin = [Length::Px(0); 4];
        new.width = Length::Auto;
    })
}

/// Minimum and maximum border-box widths of a cell.
pub(super) fn cell_widths(ctx: &Ctx<'_>, cell: NodeId, depth: usize) -> (i32, i32) {
    // Without this, each level of nested tables triples the work.
    if let Some(&widths) = ctx.cell_widths.borrow().get(&cell.0) {
        return widths;
    }
    let widths = measure_cell(ctx, cell, depth);
    ctx.cell_widths.borrow_mut().insert(cell.0, widths);
    widths
}

fn measure_cell(ctx: &Ctx<'_>, cell: NodeId, depth: usize) -> (i32, i32) {
    let style = cell_style(ctx, cell);
    let measure = |cb: i32| {
        let lb = layout_block(
            ctx,
            Some(cell),
            style.clone(),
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
            let mut edges = style
                .padding
                .iter()
                .filter_map(|p| p.resolve(0))
                .sum::<i32>()
                + style.border[1].used_width()
                + style.border[3].used_width();
            if ctx.styles.get(cell).is_some_and(|s| s.border_box) {
                edges = 0;
            }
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
        Some(Marker::Bullet { rect, .. }) => {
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

/// The columns of `table-layout: fixed`: what `<col>` says, then the cells of
/// the first row, then equal shares of the rest. Contents never count.
fn fixed_columns(
    ctx: &Ctx<'_>,
    table: NodeId,
    first: &[(usize, TableCell)],
    ncols: usize,
    room: i32,
) -> Vec<i32> {
    let tag = |id: NodeId| ctx.doc.element(id).map(|e| e.tag.as_str());
    let width = |id: NodeId| ctx.styles.get(id)?.width.resolve(room);
    let mut cols: Vec<Option<i32>> = alloc::vec![None; ncols];
    let mut at = 0;
    for &child in ctx.doc.children(table) {
        let inside = match tag(child) {
            Some("colgroup") => ctx.doc.children(child),
            Some("col") => core::slice::from_ref(&child),
            _ => continue,
        };
        for &col in inside.iter().filter(|&&c| tag(c) == Some("col")) {
            let span = ctx.doc.element(col).and_then(|e| e.attr("span"));
            for _ in 0..span
                .and_then(|s| s.parse().ok())
                .unwrap_or(1usize)
                .min(ncols)
            {
                if let Some(slot) = cols.get_mut(at) {
                    *slot = width(col);
                }
                at += 1;
            }
        }
    }
    for &(col, cell) in first {
        let Some(wide) = width(cell.node) else {
            continue;
        };
        let style = ctx.styles.get(cell.node);
        let edges = style.map_or(0, |s| edges_of(s, room).0 - outset(s, 0, room));
        let span = cell.colspan as i32;
        for slot in cols.iter_mut().skip(col).take(cell.colspan) {
            slot.get_or_insert((wide + edges) / span);
        }
    }
    let used: i32 = cols.iter().flatten().sum();
    let free = cols.iter().filter(|c| c.is_none()).count() as i32;
    // With no column left to take it, the spare room goes to all of them.
    let among = if free == 0 { ncols as i32 } else { free };
    let share = (room - used).max(0) / among.max(1);
    cols.iter()
        .map(|c| match c {
            Some(w) if free == 0 => w + share,
            Some(w) => *w,
            None => share,
        })
        .collect()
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
    let style = lb.style.clone();
    let (captions, rows) = table_rows(ctx, table);
    // Collapsed: neighbouring borders share their pixels, so they show once.
    let sp = if style.border_collapse {
        let cell = rows.iter().flat_map(|r| r.cells.first()).next();
        -cell.map_or(0, |c| cell_style(ctx, c.node).border[3].used_width())
    } else {
        style.border_spacing
    };
    // Columns are not known until every cell is placed (a `rowspan` from an
    // earlier row can push later cells to the right), so the sweep uses the
    // maximum width and the real count comes from the placed cells.
    const MAX_COLS: usize = 256;
    let mut placed: Vec<Vec<(usize, TableCell)>> = Vec::new();
    let mut taken = alloc::vec![alloc::vec![false; MAX_COLS]; rows.len()];
    for (r, row) in rows.iter().enumerate() {
        let mut col = 0;
        let mut cells = Vec::new();
        for cell in &row.cells {
            while col < MAX_COLS && taken[r][col] {
                col += 1;
            }
            if col >= MAX_COLS {
                break;
            }
            let colspan = cell.colspan.min(MAX_COLS - col);
            let rowspan = cell.rowspan.min(rows.len() - r);
            for line in taken.iter_mut().skip(r).take(rowspan) {
                for slot in &mut line[col..col + colspan] {
                    *slot = true;
                }
            }
            cells.push((
                col,
                TableCell {
                    colspan,
                    rowspan,
                    ..*cell
                },
            ));
            col += colspan;
        }
        placed.push(cells);
    }
    let ncols = placed
        .iter()
        .flat_map(|cells| cells.iter())
        .map(|(col, cell)| col + cell.colspan)
        .max()
        .unwrap_or(0)
        .min(MAX_COLS);
    // Column minimum and maximum widths.
    let mut min = alloc::vec![0i32; ncols];
    let mut max = alloc::vec![0i32; ncols];
    let mut spanning = Vec::new();
    // Columns whose cells give a length do not grow while others can.
    let mut fixed = alloc::vec![false; ncols];
    // Without a width to divide, `table-layout: fixed` works like `auto`.
    let explicit = style.width != Length::Auto;
    let by_first_row = style.table_fixed && explicit;
    for cells in placed.iter().filter(|_| !by_first_row) {
        for &(col, cell) in cells {
            let (lo, hi) = cell_widths(ctx, cell.node, depth + 2);
            if cell.colspan == 1 {
                min[col] = min[col].max(lo);
                max[col] = max[col].max(hi);
                let style = ctx.styles.get(cell.node);
                fixed[col] |= style.is_some_and(|s| matches!(s.width, Length::Px(_)));
            } else {
                spanning.push((col, cell.colspan, lo, hi));
            }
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
    let width = if explicit {
        available.max(total_min)
    } else {
        total_max.min(available).max(total_min)
    };
    let mut cols = min.clone();
    if width >= total_max {
        cols.clone_from(&max);
        let extra = width - total_max;
        let all = fixed.iter().all(|&f| f);
        let grows = |i: usize| all || !fixed[i];
        let weight: i64 = (0..ncols)
            .filter(|&i| grows(i))
            .map(|i| i64::from(max[i].max(1)))
            .sum();
        if extra > 0 && weight > 0 {
            let mut given = 0;
            for i in (0..ncols).filter(|&i| grows(i)) {
                let share = (i64::from(extra) * i64::from(max[i].max(1)) / weight) as i32;
                cols[i] += share;
                given += share;
            }
            if let Some(last) = (0..ncols).rev().find(|&i| grows(i)) {
                cols[last] += extra - given;
            }
        }
    } else if total_max > total_min {
        let free = i64::from(width - total_min);
        let range = i64::from(total_max - total_min);
        for i in 0..ncols {
            cols[i] += (i64::from(max[i] - min[i]) * free / range) as i32;
        }
    }
    if by_first_row {
        let first = placed.first().map_or(&[][..], |cells| &cells[..]);
        cols = fixed_columns(ctx, table, first, ncols, width - spacing);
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
        let s = ctx.styles.get(cap).cloned().unwrap_or_default();
        let s = restyle(&s, |new| {
            new.display = Display::Block;
        });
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
    let row_styles: Vec<Style> = rows
        .iter()
        .map(|row| ctx.styles.get(row.node).cloned().unwrap_or_default())
        .collect();
    // Measure every cell at its column width; the boxes move to their row
    // once the row heights are known.
    let mut starts = alloc::vec![cx + sp];
    for &w in cols.iter() {
        starts.push(starts[starts.len() - 1] + w + sp);
    }
    let x_of = |col: usize| starts[col];
    let width_of = |col: usize, span: usize| {
        cols[col..col + span].iter().sum::<i32>() + sp * (span as i32 - 1)
    };
    let mut measured: Vec<Vec<(TableCell, LayoutBox)>> = Vec::new();
    let mut heights = Vec::with_capacity(rows.len());
    for r in 0..rows.len() {
        heights.push(match row_styles[r].height {
            Length::Px(px) => px,
            _ => 0,
        });
        let mut cells = Vec::new();
        for &(col, cell) in &placed[r] {
            let b = layout_block(
                ctx,
                Some(cell.node),
                cell_style(ctx, cell.node),
                BlockContent::Element(cell.node),
                x_of(col),
                0,
                width_of(col, cell.colspan),
                depth + 2,
            );
            cells.push((cell, b));
        }
        measured.push(cells);
    }
    // Cells that occupy one row set its height; a `rowspan` shares its own
    // height between the rows it covers.
    for (r, cells) in measured.iter().enumerate() {
        for (cell, b) in cells {
            if cell.rowspan == 1 {
                heights[r] = heights[r].max(b.border_box().h);
            }
        }
    }
    for (r, cells) in measured.iter().enumerate() {
        for (cell, b) in cells {
            let end = (r + cell.rowspan).min(rows.len());
            if end <= r + 1 {
                continue;
            }
            let have: i32 = heights[r..end].iter().sum::<i32>() + sp * (end - r - 1) as i32;
            let extra = b.border_box().h - have;
            if extra <= 0 {
                continue;
            }
            let spanned = (end - r) as i32;
            for (i, height) in heights[r..end].iter_mut().enumerate() {
                *height += extra / spanned + i32::from((i as i32) < extra % spanned);
            }
        }
    }
    let mut row_y = y;
    for (r, row) in rows.iter().enumerate() {
        let mut cells = Vec::new();
        for (cell, mut b) in measured[r].drain(..) {
            translate(&mut b, 0, row_y);
            let end = (r + cell.rowspan).min(rows.len());
            let target = heights[r..end].iter().sum::<i32>() + sp * (end - r - 1) as i32;
            let extra = (target - b.border_box().h).max(0);
            let dy = match b.style.vertical_align {
                VerticalAlign::Middle => extra / 2,
                VerticalAlign::Bottom => extra,
                VerticalAlign::Top | VerticalAlign::Baseline => 0,
            };
            translate_inside(&mut b, 0, dy);
            b.content.h += extra;
            cells.push(b);
        }
        lb.children.push(LayoutBox {
            node: Some(row.node),
            order: 0,
            label: label(ctx.doc, row.node),
            style: restyle(&row_styles[r], |new| {
                new.display = Display::Block;
                new.margin = [Length::Px(0); 4];
                new.padding = [Length::Px(0); 4];
                new.border = ComputedStyle::INITIAL.border;
            }),
            content: Rect {
                x: cx,
                y: row_y,
                w: table_w,
                h: heights[r],
            },
            padding: Edges::default(),
            border: Edges::default(),
            margin: Edges::default(),
            children: cells,
            lines: Vec::new(),
            marker: None,
        });
        row_y = (row_y + heights[r] + sp).min(MAX_HEIGHT);
    }
    row_y - cy
}
