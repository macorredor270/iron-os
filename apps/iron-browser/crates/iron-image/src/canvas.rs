//! The pixels behind a 2D canvas. Paths arrive flattened, in device pixels;
//! the fill rule and antialiasing are those of the SVG rasteriser.

use alloc::vec::Vec;

use crate::Image;
use crate::svg::scan;

pub type Polys = Vec<Vec<(f64, f64)>>;

/// Source-over of `rgb` at opacity `a` onto one straight-alpha pixel.
pub(crate) fn over(dst: &mut [u8], rgb: [u8; 3], a: f32) {
    if a <= 0.0 {
        return;
    }
    let da = f32::from(dst[3]) / 255.0;
    let out = a + da * (1.0 - a);
    for k in 0..3 {
        let mixed = f32::from(rgb[k]) * a + f32::from(dst[k]) * da * (1.0 - a);
        dst[k] = (mixed / out.max(1e-6)).clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out * 255.0 + 0.5) as u8;
}

/// Paints `polys` with the colour `paint` gives at each pixel centre, inside
/// every clip. `erase` removes what is there instead.
pub fn fill(
    img: &mut Image,
    polys: &Polys,
    even_odd: bool,
    clips: &[(Polys, bool)],
    erase: bool,
    paint: &dyn Fn(f64, f64) -> [u8; 4],
) {
    let (w, h) = (img.width, img.height);
    let mask = mask(w, h, clips);
    scan(w, h, polys, even_odd, &mut |at, c| {
        let c = c * mask.as_ref().map_or(1.0, |m| m[at]);
        let px = &mut img.rgba[at * 4..at * 4 + 4];
        if erase {
            px[3] = (f32::from(px[3]) * (1.0 - c) + 0.5) as u8;
            // Nothing has no colour.
            if px[3] == 0 {
                px.fill(0);
            }
        } else {
            let [r, g, b, a] = paint((at % w) as f64 + 0.5, (at / w) as f64 + 0.5);
            over(px, [r, g, b], c * f32::from(a) / 255.0);
        }
    });
}

// shortcut: clip masks are rebuilt on every fill; cache them if clipped
// animations get slow.
fn mask(w: usize, h: usize, clips: &[(Polys, bool)]) -> Option<Vec<f32>> {
    let mut mask: Option<Vec<f32>> = None;
    for (clip, rule) in clips {
        let mut next = alloc::vec![0f32; w * h];
        scan(w, h, clip, *rule, &mut |at, c| {
            next[at] = c * mask.as_ref().map_or(1.0, |m| m[at]);
        });
        mask = Some(next);
    }
    mask
}

/// Draws `layer`, whose corner is at `(x, y)` of `img`, with a
/// `globalCompositeOperation`, inside every clip.
pub fn composite(
    img: &mut Image,
    layer: &Image,
    (x, y): (i32, i32),
    clips: &[(Polys, bool)],
    mode: &str,
) {
    let mask = mask(img.width, img.height, clips);
    for (at, px) in img.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let m = mask.as_ref().map_or(1.0, |m| m[at]);
        let (lx, ly) = ((at % img.width) as i32 - x, (at / img.width) as i32 - y);
        let inside =
            lx >= 0 && ly >= 0 && (lx as usize) < layer.width && (ly as usize) < layer.height;
        let src = if inside {
            layer.get(lx as usize, ly as usize)
        } else {
            [0; 4]
        };
        let (a, b) = (f32::from(src[3]) / 255.0, f32::from(px[3]) / 255.0);
        // What the source and what is there keep of themselves.
        let (fa, fb) = match mode {
            "destination-over" => (1.0 - b, 1.0),
            "source-in" => (b, 0.0),
            "destination-in" => (0.0, a),
            "source-out" => (1.0 - b, 0.0),
            "destination-out" => (0.0, 1.0 - a),
            "source-atop" => (b, 1.0 - a),
            "destination-atop" => (1.0 - b, a),
            "xor" => (1.0 - b, 1.0 - a),
            "copy" => (1.0, 0.0),
            "lighter" => (1.0, 1.0),
            _ => (1.0, 1.0 - a),
        };
        if m <= 0.0 || (a == 0.0 && fb == 1.0) {
            continue;
        }
        let out = (a * fa + b * fb).min(1.0);
        let new_a = b + (out - b) * m;
        for k in 0..3 {
            let (s, d) = (f32::from(src[k]) / 255.0, f32::from(px[k]) / 255.0);
            let screen = d + s - d * s;
            let blended = match mode {
                "multiply" => d * s,
                "screen" => screen,
                "overlay" if d <= 0.5 => 2.0 * d * s,
                "overlay" => 1.0 - 2.0 * (1.0 - d) * (1.0 - s),
                "darken" => d.min(s),
                "lighten" => d.max(s),
                "difference" => (d - s).max(s - d),
                _ => s,
            };
            let s = s + (blended - s) * b;
            let premultiplied = (a * fa * s + b * fb * d).min(1.0);
            let mixed = d * b + (premultiplied - d * b) * m;
            px[k] = (mixed / new_a.max(1e-6) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        px[3] = (new_a * 255.0 + 0.5) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clipped_square_paints_and_erases() {
        let square = |s: f64| alloc::vec![alloc::vec![(0.0, 0.0), (s, 0.0), (s, s), (0.0, s)]];
        let mut img = Image::new(4, 4);
        fill(
            &mut img,
            &square(4.0),
            false,
            &[(square(2.0), false)],
            false,
            &|_, _| [255; 4],
        );
        assert_eq!((img.get(1, 1)[3], img.get(3, 3)[3]), (255, 0));
        fill(&mut img, &square(4.0), false, &[], true, &|_, _| [0; 4]);
        assert_eq!(img.get(1, 1)[3], 0);
    }

    #[test]
    #[allow(clippy::approx_constant)]
    fn many_edges_under_a_clip_paint_these_pixels() {
        // Stars over one another, inside a star: edges start and end on every
        // line, some outside the picture.
        let star = |cx: f64, cy: f64, r: f64, n: u32| {
            (0..n)
                .map(|i| {
                    let t = f64::from(i * 7 % n) * core::f64::consts::TAU / f64::from(n);
                    let r = r * (1.0 + f64::from(i % 3) * 0.25);
                    (cx + r * libm_cos(t), cy + r * libm_cos(t - 1.5707963))
                })
                .collect::<alloc::vec::Vec<_>>()
        };
        let polys: alloc::vec::Vec<_> = (0..20)
            .map(|k| star(f64::from(k * 5), f64::from(k * 3) + 0.3, 17.5, 23))
            .collect();
        let clip = alloc::vec![star(48.0, 32.0, 30.0, 17)];
        let mut img = Image::new(96, 64);
        for even_odd in [false, true] {
            let clips = [(clip.clone(), even_odd)];
            fill(&mut img, &polys, even_odd, &clips, false, &|_, _| {
                [9, 8, 7, 99]
            });
        }
        let hash = img.rgba.iter().fold(0u64, |h, &b| {
            h.wrapping_mul(1_099_511_628_211) ^ u64::from(b)
        });
        assert_eq!(hash, 3_789_120_842_176_383_225);
    }

    fn libm_cos(t: f64) -> f64 {
        extern crate std;
        std::primitive::f64::cos(t)
    }
}
