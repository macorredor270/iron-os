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
    // shortcut: clip masks are rebuilt on every fill; cache them if clipped
    // animations get slow.
    let mut mask: Option<Vec<f32>> = None;
    for (clip, rule) in clips {
        let mut next = alloc::vec![0f32; w * h];
        scan(w, h, clip, *rule, &mut |at, c| {
            next[at] = c * mask.as_ref().map_or(1.0, |m| m[at]);
        });
        mask = Some(next);
    }
    scan(w, h, polys, even_odd, &mut |at, c| {
        let c = c * mask.as_ref().map_or(1.0, |m| m[at]);
        let px = &mut img.rgba[at * 4..at * 4 + 4];
        if erase {
            px[3] = (f32::from(px[3]) * (1.0 - c) + 0.5) as u8;
        } else {
            let [r, g, b, a] = paint((at % w) as f64 + 0.5, (at / w) as f64 + 0.5);
            over(px, [r, g, b], c * f32::from(a) / 255.0);
        }
    });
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
}
