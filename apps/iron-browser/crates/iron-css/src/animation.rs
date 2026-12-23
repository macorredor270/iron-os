//! `transition` and `@keyframes` as a library: the browser owns the clock and
//! asks for the style at a given time.

use alloc::string::String;
use alloc::vec::Vec;

use crate::{
    ComputedStyle, Declaration, Length, Stylesheet, apply, area_hash, block_body, block_end,
    parse_declarations,
};

/// Most `@keyframes` rules per sheet and frames per rule.
const MAX_ANIMATIONS: usize = 256;
const MAX_FRAMES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keyframes {
    name: u32,
    /// Position in thousandths, sorted.
    frames: Vec<(i32, Vec<Declaration>)>,
}

/// Timing of an element's `animation` or `transition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timing {
    /// Hash of the `@keyframes` name; 0 for none (and for transitions).
    pub name: u32,
    pub duration: i32,
    pub delay: i32,
    /// `None` is `infinite`.
    pub iterations: Option<u16>,
    pub alternate: bool,
    pub reverse: bool,
    pub forwards: bool,
    pub backwards: bool,
    pub easing: Easing,
    /// Transitions only: bit mask of the property groups covered.
    pub property: u8,
}

/// An `animation-timing-function`; numbers are in thousandths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Easing {
    Linear,
    Bezier([i32; 4]),
    /// Number of steps, and whether the jump is at the start of each.
    Steps(u16, bool),
}

impl Default for Easing {
    fn default() -> Self {
        Easing::Bezier([250, 100, 250, 1000])
    }
}

/// Animations or transitions kept per element.
pub(crate) const MAX_TIMINGS: usize = 3;

impl Timing {
    pub const NONE: Timing = Timing {
        name: 0,
        duration: 0,
        delay: 0,
        iterations: Some(1),
        alternate: false,
        reverse: false,
        forwards: false,
        backwards: false,
        easing: Easing::Bezier([250, 100, 250, 1000]),
        property: u8::MAX,
    };
}

pub(crate) fn parse_keyframes(text: &str) -> Vec<Keyframes> {
    let mut out = Vec::new();
    let mut rest = text;
    while out.len() < MAX_ANIMATIONS
        && let Some(at) = rest.find("@keyframes")
    {
        rest = &rest[at + "@keyframes".len()..];
        let Some(open) = rest.find('{') else { break };
        let end = block_end(rest, open);
        let name = area_hash(rest[..open].trim().trim_matches(['"', '\'']));
        let mut body = block_body(rest, open, end);
        let mut frames = Vec::new();
        while frames.len() < MAX_FRAMES
            && let Some(open) = body.find('{')
        {
            let end = block_end(body, open);
            let declarations = parse_declarations(block_body(body, open, end));
            for stop in body[..open].split(',') {
                let stop = stop.trim();
                let position = match stop {
                    "from" => Some(0),
                    "to" => Some(1000),
                    _ => stop
                        .strip_suffix('%')
                        .and_then(|n| n.trim().parse::<f32>().ok())
                        .map(|n| (n.clamp(0.0, 100.0) * 10.0) as i32),
                };
                if let Some(position) = position {
                    frames.push((position, declarations.clone()));
                }
            }
            body = &body[end..];
        }
        frames.sort_by_key(|f| f.0);
        out.push(Keyframes { name, frames });
        rest = &rest[end..];
    }
    out
}

/// `300ms` / `0.3s` in milliseconds.
fn time(word: &str) -> Option<i32> {
    let (number, scale) = match word.strip_suffix("ms") {
        Some(n) => (n, 1.0),
        None => (word.strip_suffix('s')?, 1000.0),
    };
    Some((number.parse::<f32>().ok()? * scale) as i32)
}

fn parse_easing(word: &str) -> Option<Easing> {
    let bezier = |p: [i32; 4]| Some(Easing::Bezier(p));
    match word {
        "linear" => return Some(Easing::Linear),
        "ease" => return Some(Easing::default()),
        "ease-in" => return bezier([420, 0, 1000, 1000]),
        "ease-out" => return bezier([0, 0, 580, 1000]),
        "ease-in-out" => return bezier([420, 0, 580, 1000]),
        "step-start" => return Some(Easing::Steps(1, true)),
        "step-end" => return Some(Easing::Steps(1, false)),
        _ => {}
    }
    let (name, args) = word.strip_suffix(')')?.split_once('(')?;
    let mut args = args.split(',').map(str::trim);
    match name {
        "cubic-bezier" => {
            let mut p = [0; 4];
            for (i, slot) in p.iter_mut().enumerate() {
                let v: f32 = args.next()?.parse().ok()?;
                // The curve's x must stay within the duration.
                let limit = if i % 2 == 0 {
                    (0.0, 1.0)
                } else {
                    (-10.0, 10.0)
                };
                *slot = (v.clamp(limit.0, limit.1) * 1000.0) as i32;
            }
            bezier(p)
        }
        "steps" => {
            let count = args.next()?.parse::<u16>().ok()?.max(1);
            let start = matches!(args.next(), Some("start" | "jump-start"));
            Some(Easing::Steps(count, start))
        }
        _ => None,
    }
}

fn property_mask(name: &str) -> u8 {
    match name {
        "all" => u8::MAX,
        "opacity" => 1,
        "color" => 2,
        "background" | "background-color" => 4,
        "transform" | "translate" | "scale" => 8,
        "width" | "height" => 16,
        "top" | "right" | "bottom" | "left" => 64,
        _ if name.starts_with("margin") => 32,
        _ => 0,
    }
}

/// One comma-separated item of a shorthand or longhand.
fn parse_item(timing: &mut Timing, property: &str, item: &str) {
    let longhand = property.split_once('-').map(|p| p.1);
    let transition = property.starts_with("transition");
    let mut times = 0;
    for word in crate::split_outside(item, |c| c.is_ascii_whitespace()) {
        if let Some(t) = time(word) {
            if longhand == Some("delay") || (longhand.is_none() && times > 0) {
                timing.delay = t;
            } else {
                timing.duration = t.max(0);
            }
            times += 1;
            continue;
        }
        if let Some(easing) = parse_easing(word) {
            timing.easing = easing;
            continue;
        }
        match word {
            "infinite" => timing.iterations = None,
            "normal" => (timing.alternate, timing.reverse) = (false, false),
            "alternate" => (timing.alternate, timing.reverse) = (true, false),
            "reverse" => (timing.alternate, timing.reverse) = (false, true),
            "alternate-reverse" => (timing.alternate, timing.reverse) = (true, true),
            "forwards" => (timing.forwards, timing.backwards) = (true, false),
            "backwards" => (timing.forwards, timing.backwards) = (false, true),
            "both" => (timing.forwards, timing.backwards) = (true, true),
            "running" | "paused" => {}
            "none" if longhand == Some("fill-mode") => {
                (timing.forwards, timing.backwards) = (false, false)
            }
            "none" if transition => timing.property = 0,
            "none" => timing.name = 0,
            _ if transition => timing.property = property_mask(word),
            _ => {
                if let Ok(n) = word.parse() {
                    timing.iterations = Some(n);
                } else if property == "animation" || longhand == Some("name") {
                    timing.name = area_hash(word);
                }
            }
        }
    }
}

/// Applies one `animation*` / `transition*` value (lower-cased) to `list`.
pub(crate) fn parse_timing(list: &mut [Timing; MAX_TIMINGS], property: &str, value: &str) {
    let items = crate::split_outside(value, |c| c == ',');
    if items.is_empty() {
        return;
    }
    let shorthand = !property.contains('-');
    let named = shorthand || property == "transition-property";
    for (i, timing) in list.iter_mut().enumerate() {
        if shorthand {
            *timing = Timing::NONE;
        }
        if named && i >= items.len() {
            if property.starts_with("transition") {
                timing.property = 0;
            } else {
                timing.name = 0;
            }
        } else {
            parse_item(timing, property, items[i % items.len()]);
        }
    }
}

/// Eased progress, in thousandths, at linear progress `t`.
fn ease(timing: &Timing, t: i64) -> i64 {
    match timing.easing {
        Easing::Linear => t,
        Easing::Steps(count, start) => {
            let n = i64::from(count);
            let step = t * n / 1000 + i64::from(start);
            step.min(n) * 1000 / n
        }
        Easing::Bezier([x1, y1, x2, y2]) => {
            let at = |s: f32, a: i32, b: i32| {
                let r = 1.0 - s;
                (3.0 * r * r * s * a as f32) + (3.0 * r * s * s * b as f32) + s * s * s * 1000.0
            };
            // x only grows with the parameter, so bisection finds it.
            let (mut low, mut high) = (0.0f32, 1.0f32);
            for _ in 0..20 {
                let middle = (low + high) / 2.0;
                if at(middle, x1, x2) < t as f32 {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            at((low + high) / 2.0, y1, y2) as i64
        }
    }
}

/// `a` moved `t` thousandths of the way to `b`; what cannot be interpolated
/// switches half way.
fn mix(a: &ComputedStyle, b: &ComputedStyle, t: i64) -> ComputedStyle {
    let number = |a: i32, b: i32| (i64::from(a) + (i64::from(b) - i64::from(a)) * t / 1000) as i32;
    let byte = |a: u8, b: u8| number(a.into(), b.into()).clamp(0, 255) as u8;
    let color = |a: crate::Color, b: crate::Color| crate::Color {
        r: byte(a.r, b.r),
        g: byte(a.g, b.g),
        b: byte(a.b, b.b),
        a: byte(a.a, b.a),
    };
    let length = |a: Length, b: Length| match (a, b) {
        (Length::Px(a), Length::Px(b)) => Length::Px(number(a, b)),
        (Length::Percent(a), Length::Percent(b)) => Length::Percent(number(a, b)),
        // A zero takes the other side's unit.
        (Length::Px(0), Length::Percent(b)) => Length::Percent(number(0, b)),
        (Length::Percent(a), Length::Px(0)) => Length::Percent(number(a, 0)),
        _ => {
            if t < 500 {
                a
            } else {
                b
            }
        }
    };
    let mut out = if t < 500 { a.clone() } else { b.clone() };
    out.opacity = byte(a.opacity, b.opacity);
    out.color = color(a.color, b.color);
    out.background = color(a.background, b.background);
    out.width = length(a.width, b.width);
    out.height = length(a.height, b.height);
    for i in 0..2 {
        out.translate[i] = length(a.translate[i], b.translate[i]);
        out.scale[i] = number(a.scale[i], b.scale[i]);
    }
    for i in 0..4 {
        out.margin[i] = length(a.margin[i], b.margin[i]);
        out.offsets[i] = length(a.offsets[i], b.offsets[i]);
    }
    out
}

/// The style of an element with animations, `elapsed` milliseconds after it
/// appeared, and whether it will still change. With `reduced_motion` it jumps
/// to where the animations would leave it.
pub fn animate(
    style: &ComputedStyle,
    sheets: &[Stylesheet],
    elapsed: u32,
    reduced_motion: bool,
) -> (ComputedStyle, bool) {
    let mut out = style.clone();
    let mut running = false;
    for timing in [style.animation].into_iter().chain(style.more_animations) {
        let (next, more) = animate_one(&out, timing, sheets, elapsed, reduced_motion);
        out = next;
        running |= more;
    }
    (out, running)
}

fn animate_one(
    style: &ComputedStyle,
    timing: Timing,
    sheets: &[Stylesheet],
    elapsed: u32,
    reduced_motion: bool,
) -> (ComputedStyle, bool) {
    let found = sheets
        .iter()
        .rev()
        .flat_map(|s| s.keyframes.iter().rev())
        .find(|k| k.name == timing.name);
    let Some(keyframes) = found.filter(|_| timing.name != 0 && timing.duration > 0) else {
        return (style.clone(), false);
    };
    let duration = i64::from(timing.duration);
    let mut since = i64::from(elapsed) - i64::from(timing.delay);
    let total = timing.iterations.map(|n| duration * i64::from(n));
    let done = reduced_motion || total.is_some_and(|t| since >= t);
    if (done && !timing.forwards) || (!done && since < 0 && !timing.backwards) {
        return (style.clone(), !done);
    }
    since = since.max(0);
    let (iteration, mut at) = if done {
        let last = i64::from(timing.iterations.unwrap_or(1).max(1)) - 1;
        (last, 1000)
    } else {
        (since / duration, since % duration * 1000 / duration)
    };
    if timing.reverse != (timing.alternate && iteration % 2 == 1) {
        at = 1000 - at;
    }
    let styled = |declarations: &[Declaration]| {
        let mut out = style.clone();
        for d in declarations {
            let value: String = d.value.clone();
            apply(&mut out, style, &d.name, &value);
        }
        out
    };
    // Missing end frames are the element's own style.
    let before = keyframes.frames.iter().rev().find(|f| i64::from(f.0) <= at);
    let after = keyframes.frames.iter().find(|f| i64::from(f.0) >= at);
    let (from, start) =
        before.map_or_else(|| (style.clone(), 0), |f| (styled(&f.1), i64::from(f.0)));
    let (to, end) = after.map_or_else(|| (style.clone(), 1000), |f| (styled(&f.1), i64::from(f.0)));
    let t = if end > start {
        (at - start) * 1000 / (end - start)
    } else {
        1000
    };
    (mix(&from, &to, ease(&timing, t)), !done)
}

/// The style `elapsed` milliseconds after an element's style changed from
/// `from` to `to`, using `to`'s transitions, and whether it is still moving.
pub fn transition(
    from: &ComputedStyle,
    to: &ComputedStyle,
    elapsed: u32,
    reduced_motion: bool,
) -> (ComputedStyle, bool) {
    let mut out = to.clone();
    let mut running = false;
    if reduced_motion {
        return (out, false);
    }
    for bit in (0..7).map(|i| 1u8 << i) {
        // The last item naming a property wins.
        let Some(timing) = [to.transition]
            .into_iter()
            .chain(to.more_transitions)
            .rfind(|t| t.property & bit != 0)
        else {
            continue;
        };
        let since = i64::from(elapsed) - i64::from(timing.delay);
        if timing.duration <= 0 || since >= i64::from(timing.duration) {
            continue;
        }
        let t = since.max(0) * 1000 / i64::from(timing.duration);
        let mixed = mix(from, to, ease(&timing, t));
        match bit {
            1 => out.opacity = mixed.opacity,
            2 => out.color = mixed.color,
            4 => out.background = mixed.background,
            8 => (out.translate, out.scale) = (mixed.translate, mixed.scale),
            16 => (out.width, out.height) = (mixed.width, mixed.height),
            32 => out.margin = mixed.margin,
            _ => out.offsets = mixed.offsets,
        }
        running = true;
    }
    (out, running)
}

/// Whether going from `a` to `b` resizes anything; if not, only opacity,
/// colours and `translate` differ and the boxes can be patched in place.
pub fn needs_layout(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    let mut border = b.border;
    for (side, old) in border.iter_mut().zip(a.border) {
        side.color = old.color;
    }
    let painted = ComputedStyle {
        border,
        opacity: a.opacity,
        background: a.background,
        color: a.color,
        translate: a.translate,
        ..b.clone()
    };
    painted != *a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes_and_transitions_interpolate() {
        let sheet =
            crate::parse_stylesheet("@keyframes fade { from { opacity: 0 } to { opacity: 1 } }");
        let mut style = ComputedStyle::INITIAL;
        let mut list = [Timing::NONE; MAX_TIMINGS];
        parse_timing(&mut list, "animation", "fade 1s linear forwards");
        style.animation = list[0];
        let sheets = [sheet];
        let (mid, running) = animate(&style, &sheets, 500, false);
        assert!(running && (120..136).contains(&mid.opacity));
        assert_eq!(animate(&style, &sheets, 2000, false).0.opacity, 255);
        assert!(!animate(&style, &sheets, 0, true).1);
        assert!(!transition(&style, &style, 0, false).1);
    }

    #[test]
    fn easings_and_lists() {
        let mut list = [Timing::NONE; MAX_TIMINGS];
        parse_timing(
            &mut list,
            "transition",
            "opacity 1s steps(4), width 2s cubic-bezier(0, 0, 1, 1)",
        );
        assert_eq!(
            (list[0].property, list[1].property, list[2].property),
            (1, 16, 0)
        );
        assert_eq!(ease(&list[0], 600), 500);
        assert!((495..505).contains(&ease(&list[1], 500)));
    }
}
