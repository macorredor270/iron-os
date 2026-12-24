//! Layers: a box and its contents painted apart, then filtered, clipped,
//! turned and blended onto what is below.

use alloc::vec::Vec;

use iron_layout::{Blend, ClipPath, Color, Effects, Filter, Length, Rect};

use crate::{Canvas, DisplayItem, coverage, intersect};

/// Premultiplied RGBA pixels of a rectangle of the page.
struct Layer {
    rect: Rect,
    pixels: Vec<[u8; 4]>,
}

/// `v / 255`, rounded.
fn div255(v: u32) -> u8 {
    ((v + 127) / 255).min(255) as u8
}

fn grown(r: Rect, by: i32) -> Rect {
    Rect {
        x: r.x - by,
        y: r.y - by,
        w: r.w + by * 2,
        h: r.h + by * 2,
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}

/// How far past its source a list of filters can paint.
fn reach(filters: &[Filter]) -> i32 {
    filters
        .iter()
        .map(|f| match *f {
            Filter::Blur(r) => r * 3,
            Filter::DropShadow { dx, dy, blur, .. } => dx.abs().max(dy.abs()) + blur * 3,
            _ => 0,
        })
        .sum::<i32>()
        .min(1000)
}

/// The bounding box of `r` taken through the matrix (thousandths) at `origin`.
fn transformed(r: Rect, m: [i64; 4], origin: (i32, i32)) -> Rect {
    let corners = [
        (r.x, r.y),
        (r.x + r.w, r.y),
        (r.x, r.y + r.h),
        (r.x + r.w, r.y + r.h),
    ];
    let (mut x0, mut y0, mut x1, mut y1) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
    for (x, y) in corners {
        let (x, y) = (i64::from(x - origin.0), i64::from(y - origin.1));
        let tx = m[0] * x + m[2] * y;
        let ty = m[1] * x + m[3] * y;
        x0 = x0.min(tx.div_euclid(1000));
        y0 = y0.min(ty.div_euclid(1000));
        x1 = x1.max((tx + 999).div_euclid(1000));
        y1 = y1.max((ty + 999).div_euclid(1000));
    }
    let near = |v: i64| v.clamp(-(1 << 22), 1 << 22) as i32;
    Rect {
        x: near(x0) + origin.0,
        y: near(y0) + origin.1,
        w: near(x1 - x0),
        h: near(y1 - y0),
    }
}

/// The whole transform of a box: `rotate`, then `transform`.
fn matrix(effect: &Effects) -> Option<[i64; 4]> {
    let wide = |m: [i32; 4]| m.map(i64::from);
    match (effect.rotate.map(wide), effect.matrix.map(wide)) {
        (Some(r), Some(m)) => Some([
            (r[0] * m[0] + r[2] * m[1]) / 1000,
            (r[1] * m[0] + r[3] * m[1]) / 1000,
            (r[0] * m[2] + r[2] * m[3]) / 1000,
            (r[1] * m[2] + r[3] * m[3]) / 1000,
        ]),
        (r, m) => r.or(m),
    }
}

/// Everything a layer can paint over, for culling and clipping.
pub(crate) fn bounds(source: Rect, origin: (i32, i32), effect: &Effects) -> Rect {
    let grown = grown(source, reach(&effect.filter));
    matrix(effect).map_or(grown, |m| union(source, transformed(grown, m, origin)))
}

/// One box blur pass along lines of `length` pixels.
fn box_blur(
    pixels: &mut [[u8; 4]],
    starts: usize,
    between: usize,
    step: usize,
    length: usize,
    r: usize,
) {
    let mut line = alloc::vec![[0u8; 4]; length];
    let size = (2 * r + 1) as u32;
    for start in 0..starts {
        let first = start * between;
        for (i, p) in line.iter_mut().enumerate() {
            *p = pixels[first + i * step];
        }
        let mut sum = [0u32; 4];
        for p in line.iter().take(r + 1) {
            for (s, &v) in sum.iter_mut().zip(p) {
                *s += u32::from(v);
            }
        }
        for i in 0..length {
            pixels[first + i * step] = sum.map(|s| (s / size) as u8);
            if let Some(p) = line.get(i + r + 1) {
                for (s, &v) in sum.iter_mut().zip(p) {
                    *s += u32::from(v);
                }
            }
            if i >= r {
                for (s, &v) in sum.iter_mut().zip(&line[i - r]) {
                    *s -= u32::from(v);
                }
            }
        }
    }
}

/// Three box blurs of radius `r`, close to a Gaussian of that deviation.
/// Outside the layer counts as transparent.
fn blur(layer: &mut Layer, r: i32) {
    let (w, h, r) = (
        layer.rect.w as usize,
        layer.rect.h as usize,
        r.clamp(0, 64) as usize,
    );
    if r == 0 {
        return;
    }
    for _ in 0..3 {
        box_blur(&mut layer.pixels, h, w, 1, w, r);
        box_blur(&mut layer.pixels, w, 1, w, h, r);
    }
}

/// A colour filter on one unpremultiplied colour.
fn recolor(filter: Filter, c: [i32; 3]) -> [i32; 3] {
    // Luma weights in thousandths.
    let grey = (c[0] * 213 + c[1] * 715 + c[2] * 72) / 1000;
    let part = |v: i32, amount: i32| (i64::from(v) * i64::from(amount) / 1000) as i32;
    match filter {
        Filter::Brightness(n) => c.map(|v| part(v, n)),
        Filter::Contrast(n) => c.map(|v| part(v - 128, n) + 128),
        Filter::Grayscale(n) => c.map(|v| v + part(grey - v, n)),
        Filter::Invert(n) => c.map(|v| v + part(255 - 2 * v, n)),
        Filter::Saturate(n) => c.map(|v| grey + part(v - grey, n)),
        _ => c,
    }
}

fn apply(layer: &mut Layer, filters: &[Filter]) {
    for &filter in filters {
        match filter {
            Filter::Blur(r) => blur(layer, r),
            Filter::Opacity(n) => {
                for p in &mut layer.pixels {
                    *p = p.map(|v| (i32::from(v) * n / 1000) as u8);
                }
            }
            Filter::DropShadow {
                dx,
                dy,
                blur: r,
                color,
            } => {
                let (w, h) = (layer.rect.w, layer.rect.h);
                let mut shadow = Layer {
                    rect: layer.rect,
                    pixels: alloc::vec![[0; 4]; layer.pixels.len()],
                };
                for y in dy.max(0)..h.min(h + dy) {
                    for x in dx.max(0)..w.min(w + dx) {
                        let from = layer.pixels[((y - dy) * w + x - dx) as usize][3];
                        let a = u32::from(div255(u32::from(from) * u32::from(color.a)));
                        let tint = |v: u8| div255(u32::from(v) * a);
                        shadow.pixels[(y * w + x) as usize] =
                            [tint(color.r), tint(color.g), tint(color.b), a as u8];
                    }
                }
                blur(&mut shadow, r);
                for (p, under) in layer.pixels.iter_mut().zip(&shadow.pixels) {
                    let rest = 255 - u32::from(p[3]);
                    for (v, &below) in p.iter_mut().zip(under) {
                        *v = v.saturating_add(div255(u32::from(below) * rest));
                    }
                }
            }
            _ => {
                for p in &mut layer.pixels {
                    let a = i32::from(p[3]);
                    if a == 0 {
                        continue;
                    }
                    let plain = [0, 1, 2].map(|k| i32::from(p[k]) * 255 / a);
                    let new = recolor(filter, plain);
                    for k in 0..3 {
                        p[k] = (new[k].clamp(0, 255) * a / 255) as u8;
                    }
                }
            }
        }
    }
}

/// Applies CSS filters to straight-alpha RGBA pixels, `width` to a row.
pub fn filter_rgba(width: usize, rgba: &mut [u8], filters: &[Filter]) {
    if width == 0 || filters.is_empty() {
        return;
    }
    let pixels = rgba.as_chunks::<4>().0.iter().map(|p| {
        let a = u32::from(p[3]);
        let part = |v: u8| div255(u32::from(v) * a);
        [part(p[0]), part(p[1]), part(p[2]), p[3]]
    });
    let mut layer = Layer {
        rect: Rect {
            x: 0,
            y: 0,
            w: width as i32,
            h: (rgba.len() / 4 / width) as i32,
        },
        pixels: pixels.collect(),
    };
    apply(&mut layer, filters);
    for (to, from) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(&layer.pixels) {
        let a = u32::from(from[3]).max(1);
        let plain = |v: u8| (u32::from(v) * 255 / a).min(255) as u8;
        *to = [plain(from[0]), plain(from[1]), plain(from[2]), from[3]];
    }
}

/// Whether the centre of pixel (`x`, `y`) is inside the shape laid over `area`.
fn inside(shape: &ClipPath, area: Rect, x: i32, y: i32) -> f32 {
    let (px, py) = ((x - area.x) as f32 + 0.5, (y - area.y) as f32 + 0.5);
    let (w, h) = (area.w as f32, area.h as f32);
    let of = |l: Length, size: i32| l.resolve(size).unwrap_or(0);
    match shape {
        ClipPath::Inset(edges, radius) => {
            let [top, right, bottom, left] = *edges;
            let (top, left) = (of(top, area.h), of(left, area.w));
            let rect = Rect {
                x: area.x + left,
                y: area.y + top,
                w: area.w - left - of(right, area.w),
                h: area.h - top - of(bottom, area.h),
            };
            let kept =
                (rect.x..rect.x + rect.w).contains(&x) && (rect.y..rect.y + rect.h).contains(&y);
            match kept {
                true => coverage(rect, [of(*radius, area.w); 4], x, y),
                false => 0.0,
            }
        }
        ClipPath::Ellipse { radii, circle, at } => {
            let (cx, cy) = (of(at[0], area.w) as f32, of(at[1], area.h) as f32);
            let near = (cx.min(w - cx).abs(), cy.min(h - cy).abs());
            let diagonal = iron_font::math::sqrt((w * w + h * h) / 2.0) as i32;
            let radius = |l: Option<Length>, size: i32, side: f32| {
                l.and_then(|l| l.resolve(size)).map_or(side, |v| v as f32)
            };
            let (rx, ry) = if *circle {
                let r = radius(radii[0], diagonal, near.0.min(near.1));
                (r, r)
            } else {
                (
                    radius(radii[0], area.w, near.0),
                    radius(radii[1], area.h, near.1),
                )
            };
            if rx <= 0.0 || ry <= 0.0 {
                return 0.0;
            }
            let (dx, dy) = ((px - cx) / rx, (py - cy) / ry);
            let d = iron_font::math::sqrt(dx * dx + dy * dy);
            (0.5 + (1.0 - d) * rx.min(ry)).clamp(0.0, 1.0)
        }
        ClipPath::Polygon(points) => {
            // Even-odd rule.
            let mut odd = false;
            let mut last = points[points.len() - 1];
            for &point in points {
                let at = |p: [Length; 2]| (of(p[0], area.w) as f32, of(p[1], area.h) as f32);
                let ((x0, y0), (x1, y1)) = (at(last), at(point));
                if (y0 > py) != (y1 > py) && px < x0 + (py - y0) / (y1 - y0) * (x1 - x0) {
                    odd = !odd;
                }
                last = point;
            }
            if odd { 1.0 } else { 0.0 }
        }
    }
}

fn blend(mode: Blend, below: u32, over: u32) -> u32 {
    let screen = |a: u32, b: u32| a + b - a * b / 255;
    match mode {
        Blend::Normal => over,
        Blend::Multiply => below * over / 255,
        Blend::Screen => screen(below, over),
        Blend::Overlay if below < 128 => 2 * below * over / 255,
        Blend::Overlay => screen(over, 2 * below - 255),
        Blend::Darken => below.min(over),
        Blend::Lighten => below.max(over),
        Blend::Difference => below.abs_diff(over),
    }
}

impl Canvas {
    /// The part of the canvas that can be painted now.
    fn open_area(&self) -> Rect {
        let all = Rect {
            x: 0,
            y: 0,
            w: self.width as i32,
            h: self.height as i32,
        };
        self.clip.map_or(all, |clip| intersect(all, clip))
    }

    /// Paints `items` over black and over white: the difference is how
    /// transparent each pixel is.
    fn render(&self, rect: Rect, items: &[DisplayItem]) -> Option<Layer> {
        let mut moved = items.to_vec();
        for item in &mut moved {
            item.translate(-rect.x, -rect.y);
        }
        let on = |fill| {
            let mut canvas = Canvas::new(rect.w, rect.h, fill).ok()?;
            canvas.silhouette = self.silhouette;
            // Nested layers count against the same limit as groups.
            canvas.depth = self.depth + 1;
            canvas.paint(&moved);
            Some(canvas.pixels)
        };
        let (black, white) = (on(Color::BLACK)?, on(Color::WHITE)?);
        let pixels = black
            .as_chunks::<3>()
            .0
            .iter()
            .zip(white.as_chunks::<3>().0)
            .map(|(b, w)| [b[0], b[1], b[2], 255 - w[1].saturating_sub(b[1])])
            .collect();
        Some(Layer { rect, pixels })
    }

    pub(crate) fn layer(
        &mut self,
        source: Rect,
        origin: (i32, i32),
        area: (Rect, [i32; 4]),
        effect: &Effects,
        items: &[DisplayItem],
    ) {
        if self.depth >= 4 {
            self.paint(items);
            return;
        }
        if !effect.backdrop.is_empty() {
            self.backdrop(area, &effect.backdrop);
        }
        let target = intersect(bounds(source, origin, effect), self.open_area());
        if target.w <= 0 || target.h <= 0 {
            return;
        }
        let matrix = matrix(effect);
        // The inverse, in thousandths; a flat matrix shows nothing.
        let back = match matrix {
            None => None,
            Some(m) => {
                let det = (m[0] * m[3] - m[1] * m[2]) / 1000;
                if det == 0 {
                    return;
                }
                Some([m[3], -m[1], -m[2], m[0]].map(|v| v * 1000 / det))
            }
        };
        let margin = reach(&effect.filter);
        let needed = back.map_or(target, |m| transformed(target, m, origin));
        let needed = intersect(grown(needed, margin + 1), grown(source, margin));
        if needed.w <= 0 || needed.h <= 0 {
            return;
        }
        let Some(mut layer) = self.render(needed, items) else {
            return;
        };
        if let Some(shape) = &effect.clip {
            for (i, p) in layer.pixels.iter_mut().enumerate() {
                if p[3] == 0 {
                    continue;
                }
                let (x, y) = (i as i32 % needed.w, i as i32 / needed.w);
                let kept = inside(shape, area.0, needed.x + x, needed.y + y);
                *p = p.map(|v| (f32::from(v) * kept) as u8);
            }
        }
        apply(&mut layer, &effect.filter);
        let sample = |x: i32, y: i32| {
            let (x, y) = (x - layer.rect.x, y - layer.rect.y);
            match (0..layer.rect.w).contains(&x) && (0..layer.rect.h).contains(&y) {
                true => layer.pixels[(y * layer.rect.w + x) as usize],
                false => [0; 4],
            }
        };
        for y in target.y..target.y + target.h {
            for x in target.x..target.x + target.w {
                let p = match back {
                    None => sample(x, y),
                    Some(m) => {
                        // Bilinear, in thousandths of a pixel, between centres.
                        let dx = i64::from(x - origin.0) * 1000 + 500;
                        let dy = i64::from(y - origin.1) * 1000 + 500;
                        let sx = (m[0] * dx + m[2] * dy) / 1000 - 500;
                        let sy = (m[1] * dx + m[3] * dy) / 1000 - 500;
                        let (ix, iy) = (sx.div_euclid(1000), sy.div_euclid(1000));
                        let (fx, fy) = (sx.rem_euclid(1000) as u32, sy.rem_euclid(1000) as u32);
                        let (ix, iy) = (ix as i32 + origin.0, iy as i32 + origin.1);
                        let q = [
                            sample(ix, iy),
                            sample(ix + 1, iy),
                            sample(ix, iy + 1),
                            sample(ix + 1, iy + 1),
                        ];
                        [0, 1, 2, 3].map(|k| {
                            let top = u32::from(q[0][k]) * (1000 - fx) + u32::from(q[1][k]) * fx;
                            let low = u32::from(q[2][k]) * (1000 - fx) + u32::from(q[3][k]) * fx;
                            ((top / 1000 * (1000 - fy) + low / 1000 * fy) / 1000) as u8
                        })
                    }
                };
                self.composite(x, y, p, effect.blend);
            }
        }
    }

    /// Puts one premultiplied pixel over the canvas.
    fn composite(&mut self, x: i32, y: i32, p: [u8; 4], mode: Blend) {
        let cut = self
            .round
            .map_or(1.0, |(r, radius)| coverage(r, radius, x, y));
        let p = p.map(|v| (f32::from(v) * cut) as u8);
        let a = u32::from(p[3]);
        if a == 0 {
            return;
        }
        let i = (y as usize * self.width + x as usize) * 3;
        for k in 0..3 {
            let below = u32::from(self.pixels[i + k]);
            let mut over = u32::from(p[k]);
            if mode != Blend::Normal {
                over = blend(mode, below, (over * 255 / a).min(255)) * a / 255;
            }
            self.pixels[i + k] = div255(over * 255 + below * (255 - a));
        }
    }

    /// `backdrop-filter`: filters what is already painted under the box.
    fn backdrop(&mut self, area: (Rect, [i32; 4]), filters: &[Filter]) {
        let rect = intersect(area.0, self.open_area());
        if rect.w <= 0 || rect.h <= 0 {
            return;
        }
        let mut pixels = Vec::with_capacity(rect.w as usize * rect.h as usize);
        for y in rect.y..rect.y + rect.h {
            let from = (y as usize * self.width + rect.x as usize) * 3;
            let row = &self.pixels[from..from + rect.w as usize * 3];
            pixels.extend(
                row.as_chunks::<3>()
                    .0
                    .iter()
                    .map(|p| [p[0], p[1], p[2], 255]),
            );
        }
        let mut layer = Layer { rect, pixels };
        apply(&mut layer, filters);
        for (i, p) in layer.pixels.iter().enumerate() {
            let (x, y) = (rect.x + i as i32 % rect.w, rect.y + i as i32 / rect.w);
            // A blur fades at the edges of the copy; keep the colour there.
            let a = u32::from(p[3].max(1));
            let solid = [0, 1, 2].map(|k| (u32::from(p[k]) * 255 / a).min(255) as u8);
            let kept = (coverage(area.0, area.1, x, y) * 255.0) as u32;
            let j = (y as usize * self.width + x as usize) * 3;
            for k in 0..3 {
                let below = u32::from(self.pixels[j + k]);
                self.pixels[j + k] = div255(u32::from(solid[k]) * kept + below * (255 - kept));
            }
        }
    }

    /// An `inset` shadow: inside `hole`, whatever `rect` blurred leaves bare.
    pub(crate) fn inset_shadow(
        &mut self,
        rect: Rect,
        radius: i32,
        blur: i32,
        color: Color,
        hole: (Rect, [i32; 4]),
    ) {
        let area = intersect(hole.0, self.open_area());
        if color.a == 0 || area.w <= 0 || area.h <= 0 {
            return;
        }
        let half = (rect.w.min(rect.h) / 2).max(0);
        let r = radius.clamp(0, half) as f32;
        let (hw, hh) = (rect.w.max(0) as f32 / 2.0, rect.h.max(0) as f32 / 2.0);
        let (cx, cy) = (rect.x as f32 + hw, rect.y as f32 + hh);
        let soft = blur.max(1) as f32;
        // Deeper than this the shadow does not reach.
        let clear = grown(rect, -(blur + radius).max(1));
        for y in area.y..area.y + area.h {
            for x in area.x..area.x + area.w {
                if (clear.x..clear.x + clear.w).contains(&x)
                    && (clear.y..clear.y + clear.h).contains(&y)
                {
                    continue;
                }
                let qx = (x as f32 + 0.5 - cx).abs() - (hw - r);
                let qy = (y as f32 + 0.5 - cy).abs() - (hh - r);
                let (ox, oy) = (qx.max(0.0), qy.max(0.0));
                let d = iron_font::math::sqrt(ox * ox + oy * oy) + qx.max(qy).min(0.0) - r;
                let lit = if rect.w > 0 && rect.h > 0 {
                    (0.5 - d / soft).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let shade = (1.0 - lit) * coverage(hole.0, hole.1, x, y);
                let a = (shade * f32::from(color.a)) as u32;
                let tint = |v: u8| div255(u32::from(v) * a);
                let p = [tint(color.r), tint(color.g), tint(color.b), a as u8];
                self.composite(x, y, p, Blend::Normal);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quarter_turn_swaps_the_sides() {
        let r = Rect {
            x: 0,
            y: 0,
            w: 40,
            h: 10,
        };
        let turned = transformed(r, [0, 1000, -1000, 0], (20, 5));
        assert_eq!((turned.w, turned.h), (10, 40));
    }
}
