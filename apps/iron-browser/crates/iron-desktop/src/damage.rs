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

/// Rectangles where two canvases differ: one per run of changed rows. A new
/// size changes everything.
pub fn changes(old: &Canvas, new: &Canvas) -> Vec<Rect> {
    if (old.width, old.height) != (new.width, new.height) {
        return alloc::vec![bounds(new)];
    }
    let stride = new.width * 3;
    let mut out: Vec<Rect> = Vec::new();
    let rows = old.pixels.chunks_exact(stride);
    for (y, (a, b)) in rows.zip(new.pixels.chunks_exact(stride)).enumerate() {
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
        assert!(changes(&old, &new).is_empty());
        fill(&mut new, r(0, 0, 20, 10), r(3, 1, 2, 2), white);
        fill(&mut new, r(0, 0, 20, 10), r(10, 7, 5, 9), white);
        assert_eq!(changes(&old, &new), [r(3, 1, 2, 2), r(10, 7, 5, 3)]);
    }
}
