//! Soft drop shadow under rounded boxes. The falloff is computed once; each
//! frame only darkens the pixels outside the box that casts it.

use crate::damage;
use alloc::vec::Vec;
use iron_layout::Rect;
use iron_paint::Canvas;

const SPREAD: i32 = 10;
const DROP: i32 = 3;
const ALPHA: u32 = 80;

/// Everything the shadow of `r`, and `r` itself, can touch.
pub fn reach(r: Rect) -> Rect {
    Rect {
        x: r.x - SPREAD,
        y: r.y - SPREAD + DROP,
        w: r.w + 2 * SPREAD,
        h: r.h + 2 * SPREAD,
    }
}

#[derive(Default)]
pub struct Shadow {
    radius: i32,
    size: i32,
    /// Darkening by (distance down, distance right) from the inner box.
    table: Vec<u8>,
}

impl Shadow {
    pub fn new(radius: i32) -> Self {
        let radius = radius.max(1);
        let size = radius + SPREAD;
        let table = (0..size * size)
            .map(|i| {
                let (x, y) = ((i % size) as u32, (i / size) as u32);
                // Sixteenths of a pixel past the rounded edge.
                let past = ((x * x + y * y) * 256)
                    .isqrt()
                    .saturating_sub(radius as u32 * 16);
                let left = (SPREAD as u32 * 16).saturating_sub(past);
                (ALPHA * left * left / (SPREAD * SPREAD * 256) as u32) as u8
            })
            .collect();
        Shadow {
            radius,
            size,
            table,
        }
    }

    /// Darkens what is around `rect` inside `clip`. Pixels the box will cover
    /// are skipped, except its rounded corners.
    pub fn draw(&self, c: &mut Canvas, clip: Rect, rect: Rect, holes: &[Rect]) {
        let screen = Rect {
            x: 0,
            y: 0,
            w: c.width as i32,
            h: c.height as i32,
        };
        let Some(seen) =
            damage::intersect(reach(rect), clip).and_then(|r| damage::intersect(r, screen))
        else {
            return;
        };
        let r = self.radius;
        let (right, bottom) = (rect.x + rect.w, rect.y + rect.h);
        let (left_in, right_in) = (rect.x + r, right - 1 - r);
        let (top_in, bottom_in) = (rect.y + DROP + r, bottom - 1 + DROP - r);
        for y in seen.y..seen.y + seen.h {
            let dy = (top_in - y).max(y - bottom_in).max(0);
            if dy >= self.size {
                continue;
            }
            // The part of this row the box hides.
            let (from, to) = if y >= rect.y + r && y < bottom - r {
                (rect.x, right)
            } else if y >= rect.y && y < bottom {
                (rect.x + r, right - r)
            } else {
                (right, right)
            };
            let (end, row) = (seen.x + seen.w, y as usize * c.width);
            for (a, b) in [(seen.x, from.min(end)), (to.max(seen.x), end)] {
                // Past `size` from the inner box nothing darkens.
                let a = a.max(left_in - self.size + 1);
                let b = b.min(right_in + self.size);
                let table = &self.table[(dy * self.size) as usize..][..self.size as usize];
                damage::spans(holes, y, a, b, |a, b| {
                    let bytes = &mut c.pixels[(row + a as usize) * 3..(row + b as usize) * 3];
                    for (x, px) in (a..b).zip(bytes.as_chunks_mut::<3>().0) {
                        let dx = (left_in - x).max(x - right_in).max(0);
                        let dark = 256 - u32::from(table[dx as usize]);
                        for p in px {
                            *p = ((u32::from(*p) * dark) >> 8) as u8;
                        }
                    }
                });
            }
        }
    }
}
