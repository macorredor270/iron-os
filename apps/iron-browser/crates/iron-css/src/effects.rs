//! What is applied to a box once it and its contents are painted: rotation and
//! skew, `clip-path`, `filter`, `backdrop-filter` and `mix-blend-mode`.

use alloc::vec::Vec;

use crate::color::{Color, parse_color, sin_cos};
use crate::syntax::{call, split_outside, words};
use crate::values::{Length, parse_length, parse_number};

/// Most filter functions and polygon points a box keeps.
const MAX_FILTERS: usize = 8;
const MAX_POINTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effects {
    /// `a b c d` of the linear part of `transform`, in thousandths.
    pub matrix: Option<[i32; 4]>,
    /// The `rotate` property, in thousandths like `matrix`.
    pub rotate: Option<[i32; 4]>,
    /// How far each of them turns, whole turns included, in thousandths of a
    /// degree: what an animation goes through.
    pub angle: i32,
    pub turned: i32,
    pub origin: [Length; 2],
    pub clip: Option<ClipPath>,
    pub filter: Vec<Filter>,
    pub backdrop: Vec<Filter>,
    pub blend: Blend,
}

impl Effects {
    pub const NONE: Effects = Effects {
        matrix: None,
        rotate: None,
        angle: 0,
        turned: 0,
        origin: [Length::Percent(50_000); 2],
        clip: None,
        filter: Vec::new(),
        backdrop: Vec::new(),
        blend: Blend::Normal,
    };

    /// The whole transform of a box: `rotate`, then `transform`.
    pub fn linear(&self) -> Option<[i64; 4]> {
        let wide = |m: [i32; 4]| m.map(i64::from);
        match (self.rotate.map(wide), self.matrix.map(wide)) {
            (Some(r), Some(m)) => Some([
                (r[0] * m[0] + r[2] * m[1]) / 1000,
                (r[1] * m[0] + r[3] * m[1]) / 1000,
                (r[0] * m[2] + r[2] * m[3]) / 1000,
                (r[1] * m[2] + r[3] * m[3]) / 1000,
            ]),
            (r, m) => r.or(m),
        }
    }

    /// Whether the box has to be painted on a layer of its own.
    pub fn layered(&self) -> bool {
        self.matrix.is_some()
            || self.rotate.is_some()
            || self.clip.is_some()
            || !self.filter.is_empty()
            || !self.backdrop.is_empty()
            || self.blend != Blend::Normal
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Blend {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Difference,
}

/// Amounts are in thousandths (1000 is 100%), lengths in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Blur(i32),
    Brightness(i32),
    Contrast(i32),
    Grayscale(i32),
    Invert(i32),
    Opacity(i32),
    Saturate(i32),
    DropShadow {
        dx: i32,
        dy: i32,
        blur: i32,
        color: Color,
    },
}

/// A basic shape of `clip-path`; percentages are of the border box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipPath {
    /// Top, right, bottom, left, and the radius of `round`.
    Inset([Length; 4], Length),
    /// `circle()` and `ellipse()`; without radii it reaches the closest side.
    Ellipse {
        radii: [Option<Length>; 2],
        circle: bool,
        at: [Length; 2],
    },
    Polygon(Vec<[Length; 2]>),
}

/// An angle in degrees.
fn degrees(text: &str) -> Option<f64> {
    let (n, unit) = parse_number(text.trim())?;
    let turn = match unit.to_ascii_lowercase().as_str() {
        "deg" => 1.0,
        "turn" => 360.0,
        "rad" => 180.0 / core::f64::consts::PI,
        "grad" => 0.9,
        "" if n == 0 => 1.0,
        _ => return None,
    };
    Some(f64::from(n) / 1000.0 * turn)
}

pub(crate) fn rotation(angle: f64) -> [f64; 4] {
    let (sin, cos) = sin_cos(angle);
    [cos, sin, -sin, cos]
}

/// `first` applied after `then`, both as `a b c d` column by column.
pub(crate) fn compose(m: [f64; 4], n: [f64; 4]) -> [f64; 4] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
    ]
}

fn milli(m: [f64; 4]) -> [i32; 4] {
    m.map(|v| (v.clamp(-1000.0, 1000.0) * 1000.0) as i32)
}

/// The linear part of a `transform` that turns, skews or flips; `None` when a
/// plain scale says it all, which layout applies to the box itself.
// shortcut: a `translate()` written after a rotation is not turned with it.
pub(crate) fn parse_matrix(value: &str) -> Option<[i32; 4]> {
    let mut total = [1.0, 0.0, 0.0, 1.0];
    for function in words(value) {
        let (name, rest) = function.split_once('(')?;
        let args = split_outside(rest.strip_suffix(')')?, |c| c == ',');
        let number = |i: usize| {
            let (n, unit) = parse_number(args.get(i)?.trim())?;
            Some(f64::from(n) / if unit == "%" { 100_000.0 } else { 1000.0 })
        };
        let angle = |i: usize| args.get(i).and_then(|a| degrees(a)).unwrap_or(0.0);
        let tan = |i: usize| {
            let (sin, cos) = sin_cos(angle(i));
            if cos.abs() < 0.001 { 0.0 } else { sin / cos }
        };
        let step = match name.to_ascii_lowercase().as_str() {
            "rotate" | "rotatez" => rotation(angle(0)),
            "skew" => [1.0, tan(1), tan(0), 1.0],
            "skewx" => [1.0, 0.0, tan(0), 1.0],
            "skewy" => [1.0, tan(0), 0.0, 1.0],
            "scale" | "scale3d" => {
                let x = number(0)?;
                [x, 0.0, 0.0, number(1).unwrap_or(x)]
            }
            "scalex" => [number(0)?, 0.0, 0.0, 1.0],
            "scaley" => [1.0, 0.0, 0.0, number(0)?],
            "matrix" => [number(0)?, number(1)?, number(2)?, number(3)?],
            _ => continue,
        };
        total = compose(total, step);
    }
    let plain = total[1].abs() < 0.001 && total[2].abs() < 0.001;
    (!plain || total[0] < 0.0 || total[3] < 0.0).then(|| milli(total))
}

/// Thousandths of a degree.
fn turns(angle: f64) -> i32 {
    (angle * 1000.0).clamp(-2e9, 2e9) as i32
}

/// How far the `rotate()` of a `transform` turn in all.
pub(crate) fn parse_angle(value: &str) -> i32 {
    let turn = |function: &str| {
        let (name, rest) = function.split_once('(')?;
        let own = name.eq_ignore_ascii_case("rotate") || name.eq_ignore_ascii_case("rotatez");
        degrees(rest.strip_suffix(')')?).filter(|_| own)
    };
    turns(words(value).into_iter().filter_map(turn).sum())
}

/// The `rotate` property: its matrix and its angle.
pub(crate) fn parse_rotate(value: &str) -> (Option<[i32; 4]>, i32) {
    let last = value.split_ascii_whitespace().last();
    let angle = last.and_then(degrees).unwrap_or(0.0);
    ((angle != 0.0).then(|| milli(rotation(angle))), turns(angle))
}

/// `filter` and `backdrop-filter`; `None` when a function is unknown.
pub fn parse_filters(value: &str, em: i32) -> Option<Vec<Filter>> {
    let mut filters = Vec::new();
    if value.eq_ignore_ascii_case("none") {
        return Some(filters);
    }
    let px = |text: &str| match parse_length(text, em, false) {
        Some(Length::Px(px)) => Some(px.clamp(-1000, 1000)),
        _ => None,
    };
    for function in words(value).into_iter().take(MAX_FILTERS) {
        let (name, rest) = function.split_once('(')?;
        let arg = rest.strip_suffix(')')?.trim();
        let amount = || {
            match parse_number(arg) {
                None if arg.is_empty() => Some(1000),
                Some((n, "")) => Some(n),
                Some((n, "%")) => Some(n / 100),
                _ => None,
            }
            .map(|n| n.clamp(0, 100_000))
        };
        filters.push(match name.to_ascii_lowercase().as_str() {
            "blur" => Filter::Blur(px(arg).unwrap_or(0).clamp(0, 64)),
            "brightness" => Filter::Brightness(amount()?),
            "contrast" => Filter::Contrast(amount()?),
            "grayscale" => Filter::Grayscale(amount()?.min(1000)),
            "invert" => Filter::Invert(amount()?.min(1000)),
            "opacity" => Filter::Opacity(amount()?.min(1000)),
            "saturate" => Filter::Saturate(amount()?),
            "drop-shadow" => {
                let mut color = Color::BLACK;
                let mut lengths = Vec::new();
                for word in words(arg) {
                    match px(word) {
                        Some(length) => lengths.push(length),
                        None => color = parse_color(word)?,
                    }
                }
                Filter::DropShadow {
                    dx: *lengths.first()?,
                    dy: *lengths.get(1)?,
                    blur: lengths.get(2).copied().unwrap_or(0).clamp(0, 64),
                    color,
                }
            }
            // `sepia` and `hue-rotate` are left out of the list.
            "sepia" | "hue-rotate" => continue,
            _ => return None,
        });
    }
    Some(filters)
}

pub(crate) fn parse_blend(value: &str) -> Blend {
    match value {
        "multiply" => Blend::Multiply,
        "screen" => Blend::Screen,
        "overlay" => Blend::Overlay,
        "darken" => Blend::Darken,
        "lighten" => Blend::Lighten,
        "difference" => Blend::Difference,
        _ => Blend::Normal,
    }
}

/// `x y` of a shape's centre or a polygon's point.
fn point(x: &str, y: &str, em: i32) -> Option<[Length; 2]> {
    let one = |text: &str| match text {
        "left" | "top" => Some(Length::Px(0)),
        "center" => Some(Length::Percent(50_000)),
        "right" | "bottom" => Some(Length::Percent(100_000)),
        _ => parse_length(text, em, false),
    };
    Some([one(x)?, one(y)?])
}

/// The basic shapes of `clip-path`.
pub(crate) fn parse_clip_path(value: &str, em: i32) -> Option<ClipPath> {
    let length = |text: &str| parse_length(text, em, false);
    if let Some(args) = call(value, "inset") {
        let (edges, round) = args.split_once("round").unwrap_or((args, "0"));
        let edges: Vec<Length> = words(edges).iter().filter_map(|w| length(w)).collect();
        let at = |i: usize, or: usize| edges.get(i).or_else(|| edges.get(or)).copied();
        let top = at(0, 0)?;
        let right = at(1, 0)?;
        let round = words(round).first().and_then(|w| length(w))?;
        let bottom = at(2, 0)?;
        let left = edges.get(3).copied().unwrap_or(right);
        return Some(ClipPath::Inset([top, right, bottom, left], round));
    }
    if let Some(args) = call(value, "polygon") {
        let points: Vec<[Length; 2]> = split_outside(args, |c| c == ',')
            .into_iter()
            .filter_map(|pair| match words(pair)[..] {
                [x, y] => point(x, y, em),
                _ => None,
            })
            .take(MAX_POINTS)
            .collect();
        return (points.len() > 2).then_some(ClipPath::Polygon(points));
    }
    let circle = call(value, "circle");
    let args = words(circle.or_else(|| call(value, "ellipse"))?);
    let split = args.iter().position(|w| *w == "at").unwrap_or(args.len());
    let radius = |i: usize| args[..split].get(i).and_then(|w| length(w));
    let place = args.get(split + 1..).unwrap_or(&[]);
    let at = match place {
        [x, y, ..] => point(x, y, em)?,
        [x] => point(x, "center", em)?,
        [] => [Length::Percent(50_000); 2],
    };
    Some(ClipPath::Ellipse {
        radii: [radius(0), radius(1)],
        circle: circle.is_some(),
        at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_turn_needs_a_matrix() {
        assert_eq!(parse_matrix("scale(2)"), None);
        assert_eq!(parse_matrix("rotate(90deg)"), Some([0, 1000, -1000, 0]));
    }
}
