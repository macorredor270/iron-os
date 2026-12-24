//! Damage rectangles and the row-wise drawing that honours them.

use alloc::vec::Vec;
use iron_layout::{Color, Rect};
use iron_paint::Canvas;

/// The part of `a` inside `b`.
pub fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let w = (a.x + a.w).min(b.x + b.w) - x;
    let h = (a.y + a.h).min(b.y + b.h) - y;
    (w > 0 && h > 0).then_some(Rect { x, y, w, h })
}

/// Adds `r` to `list`, clipped to `screen`, joining rectangles whose
/// bounding box costs no more than drawing both.
pub fn add(list: &mut Vec<Rect>, screen: Rect, r: Rect) {
    let Some(mut r) = intersect(r, screen) else {
        return;
    };
    let area = |r: Rect| i64::from(r.w) * i64::from(r.h);
    let union = |a: Rect, b: Rect| {
        let (x, y) = (a.x.min(b.x), a.y.min(b.y));
        Rect {
            x,
            y,
            w: (a.x + a.w).max(b.x + b.w) - x,
            h: (a.y + a.h).max(b.y + b.h) - y,
        }
    };
    while let Some(i) = list
        .iter()
        .position(|&o| area(union(o, r)) <= area(o) + area(r))
    {
        r = union(list.swap_remove(i), r);
    }
    list.push(r);
}

/// Byte range of row `y` of `r` in a canvas `width` pixels wide.
fn span(width: usize, r: Rect, y: i32) -> core::ops::Range<usize> {
    let start = (y as usize * width + r.x as usize) * 3;
    start..start + r.w as usize * 3
}

fn bounds(c: &Canvas) -> Rect {
    Rect {
        x: 0,
        y: 0,
        w: c.width as i32,
        h: c.height as i32,
    }
}

/// Fills the part of `rect` inside `clip`: one row, then copies of it.
pub fn fill(c: &mut Canvas, clip: Rect, rect: Rect, color: Color) {
    let Some(r) = intersect(rect, clip).and_then(|r| intersect(r, bounds(c))) else {
        return;
    };
    let first = span(c.width, r, r.y);
    for px in c.pixels[first.clone()].as_chunks_mut::<3>().0 {
        *px = [color.r, color.g, color.b];
    }
    for y in r.y + 1..r.y + r.h {
        let to = span(c.width, r, y).start;
        c.pixels.copy_within(first.clone(), to);
    }
}

/// Copies `src` to `dst` at (`x`, `y`), only inside `clip`.
pub fn blit(dst: &mut Canvas, clip: Rect, src: &Canvas, x: i32, y: i32) {
    let at = Rect {
        x,
        y,
        ..bounds(src)
    };
    let Some(r) = intersect(at, clip).and_then(|r| intersect(r, bounds(dst))) else {
        return;
    };
    let from = Rect {
        x: r.x - x,
        y: r.y - y,
        ..r
    };
    for row in 0..r.h {
        let s = span(src.width, from, from.y + row);
        let d = span(dst.width, r, r.y + row);
        dst.pixels[d].copy_from_slice(&src.pixels[s]);
    }
}

/// Keeps the pixels of `r` (inside the canvas) in `out`.
pub fn save(c: &Canvas, r: Rect, out: &mut Vec<u8>) {
    out.clear();
    for y in r.y..r.y + r.h {
        out.extend_from_slice(&c.pixels[span(c.width, r, y)]);
    }
}

/// Puts back what [`save`] kept.
pub fn restore(c: &mut Canvas, r: Rect, saved: &[u8]) {
    for (y, row) in (r.y..r.y + r.h).zip(saved.chunks_exact(r.w as usize * 3)) {
        c.pixels[span(c.width, r, y)].copy_from_slice(row);
    }
}

/// Rectangles where two images of the same size, `width` pixels wide,
/// differ: one per run of changed rows.
pub fn changes(width: usize, old: &[u8], new: &[u8]) -> Vec<Rect> {
    let stride = width * 3;
    let mut out: Vec<Rect> = Vec::new();
    let rows = old.chunks_exact(stride);
    for (y, (a, b)) in rows.zip(new.chunks_exact(stride)).enumerate() {
        if a == b {
            continue;
        }
        let differs = |(p, q): (&u8, &u8)| p != q;
        let first = a.iter().zip(b).position(differs).unwrap_or(0) / 3;
        let last = a.iter().zip(b).rposition(differs).unwrap_or(0) / 3;
        let (x0, x1, y) = (first as i32, last as i32 + 1, y as i32);
        match out.last_mut() {
            Some(r) if r.y + r.h == y => {
                let right = (r.x + r.w).max(x1);
                r.x = r.x.min(x0);
                r.w = right - r.x;
                r.h += 1;
            }
            _ => out.push(Rect {
                x: x0,
                y,
                w: x1 - x0,
                h: 1,
            }),
        }
    }
    out
}

/// Calls `f` with every part of `from..to` on row `y` that no rectangle of
/// `holes` covers.
pub fn spans(holes: &[Rect], y: i32, mut from: i32, to: i32, mut f: impl FnMut(i32, i32)) {
    while from < to {
        // The nearest hole on this row that ends to the right of `from`.
        let next = holes
            .iter()
            .filter(|h| y >= h.y && y < h.y + h.h && h.x + h.w > from && h.x < to)
            .min_by_key(|h| h.x);
        let Some(hole) = next else {
            return f(from, to);
        };
        if hole.x > from {
            f(from, hole.x);
        }
        from = hole.x + hole.w;
    }
}

/// [`blit`] of a screen-sized `src`, leaving out what `holes` will cover.
pub fn blit_around(dst: &mut Canvas, clip: Rect, src: &Canvas, holes: &[Rect]) {
    let Some(r) = intersect(clip, bounds(src)).and_then(|r| intersect(r, bounds(dst))) else {
        return;
    };
    for y in r.y..r.y + r.h {
        spans(holes, y, r.x, r.x + r.w, |a, b| {
            let part = Rect {
                x: a,
                y,
                w: b - a,
                h: 1,
            };
            let at = span(dst.width, part, y);
            dst.pixels[at.clone()].copy_from_slice(&src.pixels[at]);
        });
    }
}

/// Coverage of the top-left corner of radius `radius`, row by row: of the
/// rounded window and of the area inside its `border`, 0..=255.
pub fn corner_mask(radius: i32, border: i32) -> Vec<(u8, u8)> {
    // Distances in eighths of a pixel; 4x4 samples per pixel.
    let inside = |x: i32, y: i32, r: i32| {
        let centre = radius * 8;
        let hits = (0..16)
            .filter(|s| {
                let dx = centre - (x * 8 + 2 * (s % 4) + 1);
                let dy = centre - (y * 8 + 2 * (s / 4) + 1);
                r > 0 && dx * dx + dy * dy <= (r * 8) * (r * 8)
            })
            .count();
        (hits * 255 / 16) as u8
    };
    (0..radius)
        .flat_map(|y| (0..radius).map(move |x| (x, y)))
        .map(|(x, y)| (inside(x, y, radius), inside(x, y, radius - border)))
        .collect()
}

/// Screen positions of mask entry (`x`, `y`) mirrored into the four corners.
fn mirrored(r: Rect, x: i32, y: i32) -> [(i32, i32); 4] {
    let (right, bottom) = (r.x + r.w - 1 - x, r.y + r.h - 1 - y);
    [
        (r.x + x, r.y + y),
        (right, r.y + y),
        (r.x + x, bottom),
        (right, bottom),
    ]
}

/// Keeps what is behind the corners of `r` before the window is drawn: one
/// entry per corner pixel, `usize::MAX` for those outside `clip`.
pub fn save_corners(c: &Canvas, clip: Rect, r: Rect, radius: i32, out: &mut Vec<(usize, [u8; 3])>) {
    out.clear();
    let Some(clip) = intersect(clip, bounds(c)) else {
        return;
    };
    if 2 * radius > r.w.min(r.h) {
        return;
    }
    for y in 0..radius {
        for x in 0..radius {
            for (px, py) in mirrored(r, x, y) {
                let seen =
                    px >= clip.x && py >= clip.y && px < clip.x + clip.w && py < clip.y + clip.h;
                out.push(if seen {
                    let i = (py as usize * c.width + px as usize) * 3;
                    (i, [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]])
                } else {
                    (usize::MAX, [0; 3])
                });
            }
        }
    }
}

/// Blends the corners of the window just drawn over what was behind.
pub fn round_corners(
    c: &mut Canvas,
    r: Rect,
    mask: &[(u8, u8)],
    edge: Color,
    saved: &[(usize, [u8; 3])],
) {
    if r.w <= 0 || r.h <= 0 {
        return;
    }
    let edge = [edge.r, edge.g, edge.b];
    for (quad, &(outer, inner)) in saved.as_chunks::<4>().0.iter().zip(mask) {
        let (outer, inner) = (u32::from(outer), u32::from(inner.min(outer)));
        for &(i, under) in quad {
            if i == usize::MAX {
                continue;
            }
            for k in 0..3 {
                let v = u32::from(under[k]) * (255 - outer)
                    + u32::from(edge[k]) * (outer - inner)
                    + u32::from(c.pixels[i + k]) * inner;
                c.pixels[i + k] = (v / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn rectangles_are_clipped_and_joined_when_it_is_cheap() {
        let screen = r(0, 0, 100, 100);
        let mut list = Vec::new();
        add(&mut list, screen, r(-5, 0, 15, 10));
        add(&mut list, screen, r(10, 0, 10, 10));
        add(&mut list, screen, r(80, 80, 40, 40));
        add(&mut list, screen, r(200, 0, 5, 5));
        assert_eq!(list, [r(0, 0, 20, 10), r(80, 80, 20, 20)]);
    }

    #[test]
    fn changes_cover_only_what_differs() {
        let black = Color::rgb(0, 0, 0);
        let white = Color::rgb(255, 255, 255);
        let old = Canvas::new(20, 10, black).unwrap();
        let mut new = old.clone();
        assert!(changes(20, &old.pixels, &new.pixels).is_empty());
        fill(&mut new, r(0, 0, 20, 10), r(3, 1, 2, 2), white);
        fill(&mut new, r(0, 0, 20, 10), r(10, 7, 5, 9), white);
        assert_eq!(
            changes(20, &old.pixels, &new.pixels),
            [r(3, 1, 2, 2), r(10, 7, 5, 3)]
        );
    }
}
