//! Halfway between two styles: what `@keyframes` and transitions show.

use alloc::rc::Rc;
use alloc::vec::Vec;

use crate::apply::copy_property;
use crate::background::Layers;
use crate::color::Color;
use crate::effects::{ClipPath, Effects, Filter, compose, rotation};
use crate::style::{BorderSide, BoxShadow, ComputedStyle, SvgPaint};
use crate::values::Length;

/// What a transition can name, as bits: see `property_mask`.
pub(crate) const OPACITY: u16 = 1;
pub(crate) const COLOR: u16 = 2;
pub(crate) const BACKGROUND: u16 = 4;
pub(crate) const TRANSFORM: u16 = 8;
pub(crate) const SIZE: u16 = 16;
pub(crate) const SPACING: u16 = 32;
pub(crate) const OFFSETS: u16 = 64;
pub(crate) const BORDER: u16 = 128;
pub(crate) const SHADOW: u16 = 256;
pub(crate) const EFFECTS: u16 = 512;
pub(crate) const LAYERS: u16 = 1024;
pub(crate) const TEXT: u16 = 2048;
pub(crate) const FLEX: u16 = 4096;
pub(crate) const GROUPS: u16 = 13;

fn number(a: i32, b: i32, t: i64) -> i32 {
    let v = i64::from(a) + (i64::from(b) - i64::from(a)) * t / 1000;
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn byte(a: u8, b: u8, t: i64) -> u8 {
    number(a.into(), b.into(), t).clamp(0, 255) as u8
}

fn color(a: Color, b: Color, t: i64) -> Color {
    let (from, to) = (i64::from(a.a), i64::from(b.a));
    let alpha = byte(a.a, b.a, t);
    // Channels weigh by how opaque each side is, so that `transparent` does
    // not darken the way.
    let channel = |x: u8, y: u8| {
        let (x, y) = (i64::from(x) * from, i64::from(y) * to);
        let sum = x + (y - x) * t / 1000;
        let over = from + (to - from) * t / 1000;
        if over <= 0 {
            return 0;
        }
        (sum / over).clamp(0, 255) as u8
    };
    Color {
        r: channel(a.r, b.r),
        g: channel(a.g, b.g),
        b: channel(a.b, b.b),
        a: alpha,
    }
}

fn length(a: Length, b: Length, t: i64) -> Length {
    let parts = |l: Length| match l {
        Length::Px(px) => Some((px, 0)),
        Length::Percent(p) => Some((0, p)),
        Length::Calc(px, p, i32::MIN, i32::MAX) => Some((px, p)),
        _ => None,
    };
    match (parts(a), parts(b)) {
        (Some((ax, ap)), Some((bx, bp))) => match (number(ax, bx, t), number(ap, bp, t)) {
            (px, 0) if (ap, bp) == (0, 0) => Length::Px(px),
            (0, p) if (ax, bx) == (0, 0) => Length::Percent(p),
            (px, p) => Length::Calc(px, p, i32::MIN, i32::MAX),
        },
        _ if t < 500 => a,
        _ => b,
    }
}

fn lengths<const N: usize>(a: [Length; N], b: [Length; N], t: i64) -> [Length; N] {
    core::array::from_fn(|i| length(a[i], b[i], t))
}

/// Never below zero, wherever the easing goes.
fn sizes<const N: usize>(a: [Length; N], b: [Length; N], t: i64) -> [Length; N] {
    lengths(a, b, t).map(|l| match l {
        Length::Px(px) => Length::Px(px.max(0)),
        Length::Percent(p) => Length::Percent(p.max(0)),
        l => l,
    })
}

fn side(a: BorderSide, b: BorderSide, t: i64) -> BorderSide {
    let mut out = if t < 500 { a } else { b };
    if a.visible && b.visible {
        out.width = number(a.width, b.width, t).max(0);
    }
    if let (Some(a), Some(b)) = (a.color, b.color) {
        out.color = Some(color(a, b, t));
    }
    out
}

fn shadows(a: &ComputedStyle, b: &ComputedStyle, t: i64) -> Option<Rc<Vec<BoxShadow>>> {
    if a.shadows == b.shadows {
        return b.shadows.clone();
    }
    let list = |s: &ComputedStyle| s.shadows.as_deref().cloned().unwrap_or_default();
    let (a, b) = (list(a), list(b));
    let none = |like: &BoxShadow| BoxShadow {
        dx: 0,
        dy: 0,
        blur: 0,
        spread: 0,
        color: Color { a: 0, ..like.color },
        inset: like.inset,
    };
    let mixed = (0..a.len().max(b.len())).filter_map(|i| {
        let to = b.get(i).copied().or_else(|| a.get(i).map(none))?;
        let from = a.get(i).copied().unwrap_or_else(|| none(&to));
        Some(BoxShadow {
            dx: number(from.dx, to.dx, t),
            dy: number(from.dy, to.dy, t),
            blur: number(from.blur, to.blur, t).max(0),
            spread: number(from.spread, to.spread, t),
            color: color(from.color, to.color, t),
            inset: if t < 500 { from.inset } else { to.inset },
        })
    });
    Some(Rc::new(mixed.collect()))
}

/// The filter of the same kind that changes nothing.
fn idle(f: Filter) -> Filter {
    match f {
        Filter::Blur(_) => Filter::Blur(0),
        Filter::Brightness(_) => Filter::Brightness(1000),
        Filter::Contrast(_) => Filter::Contrast(1000),
        Filter::Grayscale(_) => Filter::Grayscale(0),
        Filter::Invert(_) => Filter::Invert(0),
        Filter::Opacity(_) => Filter::Opacity(1000),
        Filter::Saturate(_) => Filter::Saturate(1000),
        Filter::DropShadow { color, .. } => Filter::DropShadow {
            dx: 0,
            dy: 0,
            blur: 0,
            color: Color { a: 0, ..color },
        },
    }
}

fn filters(a: &[Filter], b: &[Filter], t: i64) -> Vec<Filter> {
    let one = |a: Filter, b: Filter| {
        let n = |a, b| number(a, b, t).max(0);
        Some(match (a, b) {
            (Filter::Blur(a), Filter::Blur(b)) => Filter::Blur(n(a, b)),
            (Filter::Brightness(a), Filter::Brightness(b)) => Filter::Brightness(n(a, b)),
            (Filter::Contrast(a), Filter::Contrast(b)) => Filter::Contrast(n(a, b)),
            (Filter::Grayscale(a), Filter::Grayscale(b)) => Filter::Grayscale(n(a, b).min(1000)),
            (Filter::Invert(a), Filter::Invert(b)) => Filter::Invert(n(a, b).min(1000)),
            (Filter::Opacity(a), Filter::Opacity(b)) => Filter::Opacity(n(a, b).min(1000)),
            (Filter::Saturate(a), Filter::Saturate(b)) => Filter::Saturate(n(a, b)),
            (
                Filter::DropShadow {
                    dx,
                    dy,
                    blur,
                    color: from,
                },
                Filter::DropShadow {
                    dx: x,
                    dy: y,
                    blur: r,
                    color: to,
                },
            ) => Filter::DropShadow {
                dx: number(dx, x, t),
                dy: number(dy, y, t),
                blur: n(blur, r),
                color: color(from, to, t),
            },
            _ => return None,
        })
    };
    let long = if a.len() > b.len() { a } else { b };
    let at = |list: &[Filter], i: usize| list.get(i).copied().unwrap_or_else(|| idle(long[i]));
    let mixed: Option<Vec<Filter>> = (0..long.len()).map(|i| one(at(a, i), at(b, i))).collect();
    let mixed = mixed.unwrap_or_else(|| if t < 500 { a } else { b }.to_vec());
    // What does nothing needs no layer.
    if mixed.iter().all(|f| *f == idle(*f)) {
        return Vec::new();
    }
    mixed
}

fn clip(a: &Option<ClipPath>, b: &Option<ClipPath>, t: i64) -> Option<ClipPath> {
    match (a, b) {
        (Some(ClipPath::Inset(a, r)), Some(ClipPath::Inset(b, q))) => {
            Some(ClipPath::Inset(lengths(*a, *b, t), length(*r, *q, t)))
        }
        (Some(ClipPath::Polygon(a)), Some(ClipPath::Polygon(b))) if a.len() == b.len() => {
            let points = a.iter().zip(b).map(|(a, b)| lengths(*a, *b, t));
            Some(ClipPath::Polygon(points.collect()))
        }
        (
            Some(ClipPath::Ellipse {
                radii: [Some(ax), Some(ay)],
                circle,
                at: from,
            }),
            Some(ClipPath::Ellipse {
                radii: [Some(bx), Some(by)],
                circle: other,
                at: to,
            }),
        ) if circle == other => Some(ClipPath::Ellipse {
            radii: [Some(length(*ax, *bx, t)), Some(length(*ay, *by, t))],
            circle: *circle,
            at: lengths(*from, *to, t),
        }),
        _ if t < 500 => a.clone(),
        _ => b.clone(),
    }
}

/// The linear part of the transform, before it is turned by its own angle.
fn unturned(s: &ComputedStyle) -> ([f64; 4], i32) {
    let (matrix, angle) = s
        .effects
        .as_ref()
        .map_or((None, 0), |e| (e.matrix, e.angle));
    let own = match matrix {
        Some(m) => m.map(|v| f64::from(v) / 1000.0),
        None => [
            f64::from(s.scale[0]) / 1000.0,
            0.0,
            0.0,
            f64::from(s.scale[1]) / 1000.0,
        ],
    };
    if angle == 0 {
        return (own, 0);
    }
    (compose(rotation(f64::from(-angle) / 1000.0), own), angle)
}

fn transform(out: &mut ComputedStyle, a: &ComputedStyle, b: &ComputedStyle, t: i64) {
    out.translate = lengths(a.translate, b.translate, t);
    out.stacks = a.stacks || b.stacks;
    let plain = |s: &ComputedStyle| {
        s.effects
            .as_ref()
            .is_none_or(|e| e.matrix.is_none() && e.angle == 0)
    };
    if plain(a) && plain(b) {
        out.scale = core::array::from_fn(|i| number(a.scale[i], b.scale[i], t));
        if out.scale.iter().any(|s| *s < 0) {
            let [x, y] = out.scale;
            out.scale = [1000; 2];
            out.effects_mut().matrix = Some([x, 0, 0, y]);
        }
        return;
    }
    let ((ma, from), (mb, to)) = (unturned(a), unturned(b));
    let along = t as f64 / 1000.0;
    let m: [f64; 4] = core::array::from_fn(|i| ma[i] + (mb[i] - ma[i]) * along);
    let angle = number(from, to, t);
    let m = compose(rotation(f64::from(angle) / 1000.0), m);
    let milli = m.map(|v| (v * 1000.0) as i32);
    let effects = out.effects_mut();
    effects.angle = angle;
    if milli[1] == 0 && milli[2] == 0 && milli[0] >= 0 && milli[3] >= 0 {
        effects.matrix = None;
        out.scale = [milli[0], milli[3]];
    } else {
        effects.matrix = Some(milli);
        out.scale = [1000; 2];
    }
}

fn effects(out: &mut ComputedStyle, a: &ComputedStyle, b: &ComputedStyle, t: i64) {
    if a.effects.is_none() && b.effects.is_none() {
        return;
    }
    let none = Effects::NONE;
    let (a, b) = (
        a.effects.as_deref().unwrap_or(&none),
        b.effects.as_deref().unwrap_or(&none),
    );
    let out = out.effects_mut();
    out.filter = filters(&a.filter, &b.filter, t);
    out.backdrop = filters(&a.backdrop, &b.backdrop, t);
    out.clip = clip(&a.clip, &b.clip, t);
}

fn turn(out: &mut ComputedStyle, a: &ComputedStyle, b: &ComputedStyle, t: i64) {
    let of = |s: &ComputedStyle| s.effects.as_ref().map_or(0, |e| e.turned);
    if (of(a), of(b)) == (0, 0) {
        return;
    }
    let turned = number(of(a), of(b), t);
    let effects = out.effects_mut();
    effects.turned = turned;
    effects.rotate = (turned % 360_000 != 0)
        .then(|| rotation(f64::from(turned) / 1000.0).map(|v| (v * 1000.0) as i32));
}

fn layers(a: &ComputedStyle, b: &ComputedStyle, t: i64) -> Option<Rc<Layers>> {
    match (&a.layers, &b.layers) {
        (Some(x), Some(y)) if x != y => Some(Rc::new(Layers::mix(x, y, t, length))),
        _ if t < 500 => a.layers.clone(),
        _ => b.layers.clone(),
    }
}

fn paint(a: SvgPaint, b: SvgPaint, t: i64) -> SvgPaint {
    match (a, b) {
        (SvgPaint::Color(a), SvgPaint::Color(b)) => SvgPaint::Color(color(a, b, t)),
        _ if t < 500 => a,
        _ => b,
    }
}

/// `a` moved `t` thousandths of the way to `b`; what cannot be interpolated
/// switches half way.
pub(crate) fn mix(a: &ComputedStyle, b: &ComputedStyle, t: i64) -> ComputedStyle {
    let mut out = if t < 500 { a.clone() } else { b.clone() };
    for bit in (0..GROUPS).map(|i| 1u16 << i) {
        mix_group(&mut out, a, b, t, bit);
    }
    out
}

/// Sets in `out` the properties of the group `bit`, between `a` and `b`.
pub(crate) fn mix_group(
    out: &mut ComputedStyle,
    a: &ComputedStyle,
    b: &ComputedStyle,
    t: i64,
    bit: u16,
) {
    match bit {
        OPACITY => out.opacity = byte(a.opacity, b.opacity, t),
        COLOR => out.color = color(a.color, b.color, t),
        BACKGROUND => out.background = color(a.background, b.background, t),
        TRANSFORM => {
            transform(out, a, b, t);
            turn(out, a, b, t);
        }
        SIZE => {
            [out.width, out.height] = sizes([a.width, a.height], [b.width, b.height], t);
            out.min_size = sizes(a.min_size, b.min_size, t);
            out.max_size = sizes(a.max_size, b.max_size, t);
        }
        SPACING => {
            out.margin = lengths(a.margin, b.margin, t);
            out.padding = sizes(a.padding, b.padding, t);
        }
        OFFSETS => out.offsets = lengths(a.offsets, b.offsets, t),
        BORDER => {
            out.border = core::array::from_fn(|i| side(a.border[i], b.border[i], t));
            out.radius = sizes(a.radius, b.radius, t);
            out.outline = side(a.outline, b.outline, t);
            out.outline_offset = number(a.outline_offset, b.outline_offset, t);
        }
        SHADOW => out.shadows = shadows(a, b, t),
        EFFECTS => effects(out, a, b, t),
        LAYERS => out.layers = layers(a, b, t),
        TEXT => {
            out.font_size = number(a.font_size, b.font_size, t).max(0);
            out.letter_spacing = number(a.letter_spacing, b.letter_spacing, t);
            out.line_height = length(a.line_height, b.line_height, t);
            out.fill = paint(a.fill, b.fill, t);
            out.stroke = paint(a.stroke, b.stroke, t);
        }
        FLEX => {
            out.flex.gap = sizes(a.flex.gap, b.flex.gap, t);
            out.basis = length(a.basis, b.basis, t);
            out.grow = number(a.grow, b.grow, t).max(0);
            out.shrink = number(a.shrink, b.shrink, t).max(0);
        }
        _ => {}
    }
}

/// `a` with what a transition cannot go through (`auto` sizes) as in `b`.
pub(crate) fn passable(a: &ComputedStyle, b: &ComputedStyle) -> ComputedStyle {
    let fixed = |l: Length| {
        !matches!(
            l,
            Length::Auto | Length::MinContent | Length::MaxContent | Length::FitContent
        )
    };
    let one = |a: &mut Length, b: Length| {
        if !fixed(*a) || !fixed(b) {
            *a = b;
        }
    };
    let mut out = a.clone();
    one(&mut out.width, b.width);
    one(&mut out.height, b.height);
    one(&mut out.basis, b.basis);
    one(&mut out.line_height, b.line_height);
    for i in 0..2 {
        one(&mut out.min_size[i], b.min_size[i]);
        one(&mut out.max_size[i], b.max_size[i]);
    }
    for i in 0..4 {
        one(&mut out.margin[i], b.margin[i]);
        one(&mut out.offsets[i], b.offsets[i]);
    }
    out
}

/// Copies what the property `name` of a keyframe sets from `source`; those
/// that live together in [`Effects`] one by one.
pub(crate) fn take(style: &mut ComputedStyle, source: &ComputedStyle, name: &str) {
    macro_rules! effect {
        ($($field:ident),+) => {
            if let Some(from) = &source.effects {
                let to = style.effects_mut();
                $(to.$field = from.$field.clone();)+
            } else if style.effects.is_some() {
                let to = style.effects_mut();
                $(to.$field = Effects::NONE.$field;)+
            }
        };
    }
    match name {
        "transform" => {
            style.translate = source.translate;
            style.scale = source.scale;
            style.stacks = source.stacks;
            effect!(matrix, angle);
        }
        "rotate" => {
            style.stacks = source.stacks;
            effect!(rotate, turned);
        }
        "transform-origin" => effect!(origin),
        "filter" => effect!(filter),
        "backdrop-filter" | "-webkit-backdrop-filter" => effect!(backdrop),
        "mix-blend-mode" => effect!(blend),
        "clip-path" => {
            style.clipped_away = source.clipped_away;
            effect!(clip);
        }
        _ => copy_property(style, source, name),
    }
}
