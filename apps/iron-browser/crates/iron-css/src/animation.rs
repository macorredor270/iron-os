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
    pub linear: bool,
}

impl Timing {
    pub const NONE: Timing = Timing {
        name: 0,
        duration: 0,
        delay: 0,
        iterations: Some(1),
        alternate: false,
        reverse: false,
        forwards: false,
        linear: false,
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

/// Applies one `animation*` / `transition*` value (lower-cased) to `timing`.
/// Only the first item of a comma list counts.
pub(crate) fn parse_timing(timing: &mut Timing, property: &str, value: &str) {
    let first = value.split(',').next().unwrap_or("");
    let longhand = property.split_once('-').map(|p| p.1);
    if longhand.is_none() {
        *timing = Timing::NONE;
    }
    let mut times = 0;
    for word in first.split_ascii_whitespace() {
        if let Some(t) = time(word) {
            if longhand == Some("delay") || (longhand.is_none() && times > 0) {
                timing.delay = t;
            } else {
                timing.duration = t.max(0);
            }
            times += 1;
            continue;
        }
        match word {
            "infinite" => timing.iterations = None,
            "alternate" => timing.alternate = true,
            "reverse" => timing.reverse = true,
            "alternate-reverse" => (timing.alternate, timing.reverse) = (true, true),
            "forwards" | "both" => timing.forwards = true,
            "linear" => timing.linear = true,
            "ease" | "ease-in" | "ease-out" | "ease-in-out" | "normal" | "running" | "paused"
            | "backwards" | "none" | "all" => {}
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

/// Smoothstep stands in for the `ease` family.
fn ease(timing: &Timing, t: i64) -> i64 {
    if timing.linear {
        t
    } else {
        t * t * (3000 - 2 * t) / 1_000_000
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
    let mut out = if t < 500 { *a } else { *b };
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

/// The style of an element with `style.animation`, `elapsed` milliseconds
/// after it appeared, and whether it will still change. With
/// `reduced_motion` it jumps to where the animation would leave it.
pub fn animate(
    style: &ComputedStyle,
    sheets: &[Stylesheet],
    elapsed: u32,
    reduced_motion: bool,
) -> (ComputedStyle, bool) {
    let timing = style.animation;
    let found = sheets
        .iter()
        .rev()
        .flat_map(|s| s.keyframes.iter().rev())
        .find(|k| k.name == timing.name);
    let Some(keyframes) = found.filter(|_| timing.name != 0 && timing.duration > 0) else {
        return (*style, false);
    };
    let duration = i64::from(timing.duration);
    let since = i64::from(elapsed) - i64::from(timing.delay);
    let total = timing.iterations.map(|n| duration * i64::from(n));
    let done = reduced_motion || total.is_some_and(|t| since >= t);
    if (done && !timing.forwards) || (!done && since < 0) {
        return (*style, !done);
    }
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
        let mut out = *style;
        for d in declarations {
            let value: String = d.value.clone();
            apply(&mut out, style, &d.name, &value);
        }
        out
    };
    // Missing end frames are the element's own style.
    let before = keyframes.frames.iter().rev().find(|f| i64::from(f.0) <= at);
    let after = keyframes.frames.iter().find(|f| i64::from(f.0) >= at);
    let (from, start) = before.map_or((*style, 0), |f| (styled(&f.1), i64::from(f.0)));
    let (to, end) = after.map_or((*style, 1000), |f| (styled(&f.1), i64::from(f.0)));
    let t = if end > start {
        (at - start) * 1000 / (end - start)
    } else {
        1000
    };
    (mix(&from, &to, ease(&timing, t)), !done)
}

/// The style `elapsed` milliseconds after an element's style changed from
/// `from` to `to`, using `to.transition`, and whether it is still moving.
pub fn transition(
    from: &ComputedStyle,
    to: &ComputedStyle,
    elapsed: u32,
    reduced_motion: bool,
) -> (ComputedStyle, bool) {
    let timing = to.transition;
    let since = i64::from(elapsed) - i64::from(timing.delay);
    if reduced_motion || timing.duration <= 0 || since >= i64::from(timing.duration) {
        return (*to, false);
    }
    let t = since.max(0) * 1000 / i64::from(timing.duration);
    (mix(from, to, ease(&timing, t)), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes_and_transitions_interpolate() {
        let sheet =
            crate::parse_stylesheet("@keyframes fade { from { opacity: 0 } to { opacity: 1 } }");
        let mut style = ComputedStyle::INITIAL;
        parse_timing(&mut style.animation, "animation", "fade 1s linear forwards");
        let sheets = [sheet];
        let (mid, running) = animate(&style, &sheets, 500, false);
        assert!(running && (120..136).contains(&mid.opacity));
        assert_eq!(animate(&style, &sheets, 2000, false).0.opacity, 255);
        assert!(!animate(&style, &sheets, 0, true).1);
        assert!(!transition(&style, &style, 0, false).1);
    }
}
