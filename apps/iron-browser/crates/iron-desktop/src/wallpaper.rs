//! The desktop background, computed while it is drawn: a vertical gradient and
//! two slanted facets leaning like the logo. No picture is kept in memory.

use crate::config::Theme;
use crate::damage;
use iron_layout::Rect;
use iron_paint::Canvas;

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

/// Draws the background of a screen as big as `c` inside `clip`, leaving out
/// what `holes` will cover.
pub fn draw(c: &mut Canvas, clip: Rect, theme: &Theme, holes: &[Rect]) {
    let (w, h) = (c.width as i32, c.height as i32);
    let screen = Rect { x: 0, y: 0, w, h };
    let Some(r) = damage::intersect(clip, screen) else {
        return;
    };
    let (from, to) = (theme.background, theme.gradient.unwrap_or(theme.background));
    let ink = theme.text;
    for y in r.y..r.y + r.h {
        // Where the facets start on this row, and how strong they are (of 255).
        let lean = y * 2 / 5;
        let (first, second) = (w * 62 / 100 - lean, w * 80 / 100 - lean);
        let bands = [(0, first, 0), (first, second, 5), (second, w, 9)];
        // Eight pixels of the row per band; the rest are copies of them.
        let tiles = bands.map(|(_, _, lift)| {
            let mut tile = [[0u8; 3]; 8];
            for (x, px) in tile.iter_mut().enumerate() {
                let noise = BAYER[y as usize % 8][x] * 4;
                let mix = |a: u8, b: u8, ink: u8| {
                    let base = i32::from(a) * 256 + (i32::from(b) - i32::from(a)) * 256 * y / h;
                    let lit = base + (i32::from(ink) * 256 - base) * (lift * y / h) / 255;
                    ((lit + noise) / 256).clamp(0, 255) as u8
                };
                *px = [
                    mix(from.r, to.r, ink.r),
                    mix(from.g, to.g, ink.g),
                    mix(from.b, to.b, ink.b),
                ];
            }
            tile
        });
        let row = y as usize * c.width;
        damage::spans(holes, y, r.x, r.x + r.w, |a, b| {
            for (band, tile) in bands.iter().zip(&tiles) {
                let (a, b) = (a.max(band.0), b.min(band.1));
                if a >= b {
                    continue;
                }
                let out = &mut c.pixels[(row + a as usize) * 3..(row + b as usize) * 3];
                let mut done = out.len().min(24);
                for (i, px) in out[..done].as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    *px = tile[(a as usize + i) % 8];
                }
                while done < out.len() {
                    let n = done.min(out.len() - done);
                    out.copy_within(..n, done);
                    done += n;
                }
            }
        });
    }
}
