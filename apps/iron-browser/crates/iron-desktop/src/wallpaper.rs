//! The desktop background, computed while it is drawn: a vertical gradient and
//! three rings of the accent rising from below the screen, like heat in iron.
//! No picture is kept in memory, only 24 bytes per row.

use alloc::vec::Vec;

use crate::config::Theme;
use crate::damage;
use iron_layout::Rect;
use iron_paint::Canvas;

/// What a row needs, worked out once per size and theme: where the rings
/// cross it, in sixteenths of a pixel, and its four tones.
pub type Line = ([u16; 6], [[u8; 3]; 4]);

/// The screen size and its rows.
#[derive(Default)]
pub struct Cache((i32, i32), pub Vec<Line>);

/// Ordered dithering hides the bands of a gradient between close colours.
const BAYER: [[i32; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

fn lines(w: i32, h: i32, theme: &Theme) -> Vec<Line> {
    let (from, to) = (theme.background, theme.gradient.unwrap_or(theme.background));
    let ink = theme.accent;
    // The centre of the rings, below the screen, and their radii.
    let (cx, cy) = (i64::from(w) * 82 / 100, i64::from(h) * 125 / 100);
    let radii = [135, 102, 68].map(|p| i64::from(h) * p / 100);
    let line = |y: i32| {
        // One colour per row and tone, dithered from row to row.
        let noise = BAYER[y as usize % 8][0] * 4;
        let tones = [0, 16, 32, 52].map(|lift| {
            let mix = |a: u8, b: u8, ink: u8| {
                let (a, b) = (i32::from(a) * 256, i32::from(b) * 256);
                let base = a + (b - a) / h * y;
                let lit = base + (i32::from(ink) * 256 - base) / 255 * lift;
                ((lit + noise) / 256).clamp(0, 255) as u8
            };
            [
                mix(from.r, to.r, ink.r),
                mix(from.g, to.g, ink.g),
                mix(from.b, to.b, ink.b),
            ]
        });
        // Where the rings cross this row, in sixteenths of a pixel, from left
        // to right: entering the three, then leaving them.
        let dy = i64::from(y) - cy;
        let mut edges = [i64::from(w) * 16; 6];
        for (i, radius) in radii.iter().enumerate() {
            let inside = radius * radius - dy * dy;
            if inside > 0 {
                // Fits in 32 bits up to 4K, where the root is several times cheaper.
                let half = i64::from((inside as u32).saturating_mul(256).isqrt());
                edges[i] = (cx * 16 - half).clamp(0, i64::from(w) * 16);
                edges[5 - i] = (cx * 16 + half).clamp(0, i64::from(w) * 16);
            }
        }
        // A ring the row misses collapses onto its neighbour.
        for i in (0..3).rev() {
            if radii[i] * radii[i] <= dy * dy {
                edges[i] = if i == 2 { cx * 16 } else { edges[i + 1] };
                edges[5 - i] = edges[i].max(if i == 2 { cx * 16 } else { edges[4 - i] });
            }
        }
        // shortcut: 16 bits hold screens up to 4095 wide.
        (edges.map(|e| e.min(i64::from(u16::MAX)) as u16), tones)
    };
    (0..h).map(line).collect()
}

/// Draws the background of a screen as big as `c` inside `clip`, leaving out
/// what `holes` will cover. `cache` is emptied by whoever changes the theme.
pub fn draw(c: &mut Canvas, clip: Rect, theme: &Theme, holes: &[Rect], cache: &mut Cache) {
    let (w, h) = (c.width as i32, c.height as i32);
    let screen = Rect { x: 0, y: 0, w, h };
    let Some(r) = damage::intersect(clip, screen) else {
        return;
    };
    if cache.0 != (w, h) || cache.1.is_empty() {
        *cache = Cache((w, h), lines(w, h, theme));
    }
    for y in r.y..r.y + r.h {
        let (edges, tones) = cache.1[y as usize];
        let edges = edges.map(i32::from);
        let row = y as usize * c.width;
        let ends = edges.map(|e| e / 16);
        damage::spans(holes, y, r.x, r.x + r.w, |a, b| {
            // Most runs are a margin inside one band: start there.
            let mut band = ends.iter().take_while(|&&e| e < a).count();
            let mut start = a;
            loop {
                let tone = [0usize, 1, 2, 3, 2, 1, 0][band];
                let end = ends.get(band).map_or(w, |&e| e);
                if start < b.min(end) {
                    fill(c, row, start, b.min(end), tones[tone]);
                }
                if end >= b || band == ends.len() {
                    break;
                }
                // The pixel an edge crosses takes a share of both sides.
                if edges[band] < w * 16 {
                    let next = if band < 3 { tone + 1 } else { tone - 1 };
                    let part = (edges[band] % 16) as u16;
                    let (left, right) = (tones[tone], tones[next]);
                    let at = (row + end as usize) * 3;
                    for k in 0..3 {
                        let mixed = u16::from(left[k]) * part + u16::from(right[k]) * (16 - part);
                        c.pixels[at + k] = (mixed / 16) as u8;
                    }
                    start = end + 1;
                } else {
                    start = end.max(start);
                }
                band += 1;
            }
        });
    }
}

/// Paints pixels `from..to` of the row starting at pixel `row`: eight by hand,
/// then copies of what is done, which is far faster than one pixel at a time.
fn fill(c: &mut Canvas, row: usize, from: i32, to: i32, color: [u8; 3]) {
    let out = &mut c.pixels[(row + from as usize) * 3..(row + to as usize) * 3];
    // A short run is cheaper pixel by pixel than through copies.
    let mut done = out.len().min(96);
    out[..done].as_chunks_mut().0.fill(color);
    while done < out.len() {
        let n = done.min(out.len() - done);
        out.copy_within(..n, done);
        done += n;
    }
}
