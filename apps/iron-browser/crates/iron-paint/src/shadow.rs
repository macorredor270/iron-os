//! `box-shadow`: a rounded rectangle under a Gaussian blur, worked out pixel by
//! pixel instead of drawn and blurred.

use alloc::vec::Vec;
use iron_layout::{Color, Rect};

use crate::{Canvas, blend_over, coverage};

/// The normal distribution up to 0, 1/16, 2/16… standard deviations.
const NORMAL: [f32; 57] = [
    0.50000, 0.52492, 0.54974, 0.57437, 0.59871, 0.62267, 0.64617, 0.66913, 0.69146, 0.71311,
    0.73401, 0.75412, 0.77337, 0.79175, 0.80921, 0.82575, 0.84134, 0.85600, 0.86971, 0.88248,
    0.89435, 0.90532, 0.91543, 0.92471, 0.93319, 0.94091, 0.94792, 0.95425, 0.95994, 0.96505,
    0.96960, 0.97366, 0.97725, 0.98042, 0.98321, 0.98565, 0.98778, 0.98962, 0.99123, 0.99261,
    0.99379, 0.99480, 0.99567, 0.99640, 0.99702, 0.99754, 0.99798, 0.99835, 0.99865, 0.99890,
    0.99911, 0.99928, 0.99942, 0.99954, 0.99963, 0.99971, 0.99977,
];

/// How much of a Gaussian of standard deviation `1 / per` is below `x`.
fn below(x: f32, per: f32) -> f32 {
    let at = x.abs() * per * 16.0;
    let up = if at >= 56.0 {
        1.0
    } else {
        let i = at as usize;
        NORMAL[i] + (NORMAL[i + 1] - NORMAL[i]) * (at - i as f32)
    };
    if x < 0.0 { 1.0 - up } else { up }
}

/// How far from the sides the blur changes anything.
pub(crate) fn reach(blur: i32) -> i32 {
    blur.clamp(0, 1000) * 7 / 4 + 1
}

/// The opacity, from 0 to 1, of a blurred rounded rectangle by rows.
struct Blurred {
    w: f32,
    h: f32,
    /// One over the standard deviation, which is half the blur.
    per: f32,
    /// What the corners take from the left and right of a slice near the top
    /// (and the bottom), and the height of the slices.
    insets: Vec<f32>,
    slice: f32,
}

impl Blurred {
    fn new(rect: Rect, radius: i32, blur: i32) -> Self {
        let radius = radius.clamp(0, rect.w.min(rect.h) / 2);
        let r = radius as f32;
        let count = radius.min(24);
        let slice = if count == 0 { 0.0 } else { r / count as f32 };
        let insets = (0..count).map(|i| {
            let up = r - (i as f32 + 0.5) * slice;
            r - iron_font::math::sqrt(r * r - up * up)
        });
        Blurred {
            w: rect.w as f32,
            h: rect.h as f32,
            per: 2.0 / blur as f32,
            insets: insets.collect(),
            slice,
        }
    }

    /// The slices that weigh in the row at `y` (from the top): how much and
    /// the inset of each.
    fn slices(&self, y: f32, out: &mut Vec<(f32, f32)>) {
        out.clear();
        let between = |from: f32, to: f32| below(to - y, self.per) - below(from - y, self.per);
        let r = self.insets.len() as f32 * self.slice;
        out.push((between(r, self.h - r), 0.0));
        for (i, &inset) in self.insets.iter().enumerate() {
            let (from, to) = (i as f32 * self.slice, (i + 1) as f32 * self.slice);
            let weight = between(from, to) + between(self.h - to, self.h - from);
            out.push((weight, inset));
        }
        out.retain(|(weight, _)| *weight > 0.0005);
    }

    fn at(&self, x: f32, slices: &[(f32, f32)]) -> f32 {
        slices
            .iter()
            .map(|&(weight, inset)| {
                let (left, right) = (inset - x, self.w - inset - x);
                weight * (below(right, self.per) - below(left, self.per))
            })
            .sum()
    }

    /// The opacities of the pixels `from..to` of the row `y`.
    fn row(&self, y: i32, (from, to): (i32, i32), edge: i32, out: &mut Vec<f32>) {
        let mut slices = Vec::new();
        self.slices(y as f32 + 0.5, &mut slices);
        out.clear();
        if slices.is_empty() {
            out.resize((to - from).max(0) as usize, 0.0);
            return;
        }
        // Between the corners the whole row is the same.
        let w = self.w as i32;
        let flat = (edge < w - edge).then(|| self.at(self.w / 2.0, &slices));
        for x in from..to {
            let v = match flat {
                Some(v) if x >= edge && x < w - edge => v,
                _ => self.at(x as f32 + 0.5, &slices),
            };
            out.push(v.clamp(0.0, 1.0));
        }
    }
}

impl Canvas {
    /// The shadow of `rect` with `blur` over 0, or (`inside`) what it leaves
    /// bare. `hole` is the box that casts it: the shadow shows only out of it,
    /// or only in it.
    pub(crate) fn blurred(
        &mut self,
        rect: Rect,
        radius: i32,
        blur: i32,
        color: Color,
        hole: Option<(Rect, [i32; 4])>,
        inside: bool,
    ) {
        let ext = reach(blur);
        let area = match hole {
            Some((hole, _)) if inside => hole,
            _ => Rect {
                x: rect.x - ext,
                y: rect.y - ext,
                w: rect.w + 2 * ext,
                h: rect.h + 2 * ext,
            },
        };
        let area = crate::intersect(area, self.open_area());
        if area.w <= 0 || area.h <= 0 {
            return;
        }
        let empty = rect.w <= 0 || rect.h <= 0;
        let shape = Blurred::new(rect, radius, blur);
        let edge = ext + radius.clamp(0, (rect.w.min(rect.h) / 2).max(0));
        let span = (area.x - rect.x, area.x + area.w - rect.x);
        let mut row = Vec::new();
        let mut flat = false;
        let layer = if self.silhouette { Color::WHITE } else { color };
        for y in area.y..area.y + area.h {
            let own = y - rect.y;
            // So are the rows between the corners.
            let same = own >= edge && own < rect.h - edge;
            if empty {
                row.clear();
                row.resize(area.w as usize, 0.0);
            } else if !(same && flat) {
                shape.row(own, span, edge, &mut row);
            }
            flat = same;
            // The columns wholly in the box that casts it.
            let mut covered = (0, 0);
            if let Some((hole, radii)) = hole
                && !inside
            {
                let corner = radii.into_iter().fold(0, i32::max);
                if y >= hole.y + corner && y < hole.y + hole.h - corner {
                    covered = (hole.x - area.x, hole.x + hole.w - area.x);
                }
            }
            let start = y as usize * self.width + area.x as usize;
            for (i, &alpha) in row.iter().enumerate() {
                if (covered.0..covered.1).contains(&(i as i32)) {
                    continue;
                }
                let x = area.x + i as i32;
                let mut alpha = if inside { 1.0 - alpha } else { alpha };
                if alpha <= 0.002 {
                    continue;
                }
                if let Some((hole, radii)) = hole {
                    let within =
                        x >= hole.x && x < hole.x + hole.w && y >= hole.y && y < hole.y + hole.h;
                    let cover = if within {
                        coverage(hole, radii, x, y)
                    } else {
                        0.0
                    };
                    alpha *= if inside { cover } else { 1.0 - cover };
                }
                if let Some((round, radii)) = self.round {
                    alpha *= coverage(round, radii, x, y);
                }
                let at = (start + i) * 3;
                let a = (alpha * f32::from(color.a) + 0.5) as u32;
                blend_over(&mut self.pixels[at..at + 3], layer, a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shadow_fades_as_a_gaussian() {
        let rect = Rect {
            x: 0,
            y: 0,
            w: 100,
            h: 100,
        };
        for radius in [0, 10] {
            let shape = Blurred::new(rect, radius, 20);
            let at = |x: i32, y: i32| {
                let mut row = Vec::new();
                shape.row(y, (x, x + 1), reach(20) + radius, &mut row);
                row[0]
            };
            // Half on the edge, all in the middle, nothing far away.
            assert!((at(50, 0) - 0.5).abs() < 0.03);
            assert!(at(50, 50) > 0.99 && at(50, -34) < 0.01);
            assert!((at(3, 50) - at(96, 50)).abs() < 0.001);
            assert!(at(0, 0) < 0.3);
        }
    }
}
