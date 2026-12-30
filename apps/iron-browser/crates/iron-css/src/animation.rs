//! `transition` and `@keyframes` as a library: the browser owns the clock and
//! asks for the style at a given time.

use alloc::string::String;
use alloc::vec::Vec;

use crate::apply::apply;
use crate::mix::*;
use crate::sheet::{Declaration, Stylesheet, parse_declarations};
use crate::style::ComputedStyle;
use crate::syntax::{block_body, block_end, find_top, hash, split_outside, words};
use crate::values::parse_number;

/// Most frames kept per `@keyframes` rule.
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
    pub property: u16,
    /// `animation-play-state: paused`.
    pub paused: bool,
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
        property: u16::MAX,
        paused: false,
    };
}

/// One `@keyframes` rule.
pub(crate) fn parse_keyframes(name: &str, body: &str) -> Keyframes {
    let mut frames = Vec::new();
    let mut rest = body;
    while frames.len() < MAX_FRAMES
        && let Some(open) = find_top(rest, 0, b"{")
    {
        let end = block_end(rest, open);
        let declarations = parse_declarations(block_body(rest, open, end));
        for stop in rest[..open].split(',') {
            let stop = stop.trim().to_ascii_lowercase();
            let position = match stop.as_str() {
                "from" => Some(0),
                "to" => Some(1000),
                _ => match parse_number(&stop) {
                    Some((n, "%")) => Some(n.clamp(0, 100_000) / 100),
                    _ => None,
                },
            };
            if let Some(position) = position {
                frames.push((position, declarations.clone()));
            }
        }
        rest = &rest[end..];
    }
    frames.sort_by_key(|f| f.0);
    Keyframes {
        name: hash(name),
        frames,
    }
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

fn property_mask(name: &str) -> u16 {
    match name {
        "all" => u16::MAX,
        "opacity" => OPACITY,
        "color" => COLOR,
        "background-color" => BACKGROUND,
        "background" => BACKGROUND | LAYERS,
        "transform" | "translate" | "scale" | "rotate" => TRANSFORM,
        "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height" => SIZE,
        "top" | "right" | "bottom" | "left" | "inset" => OFFSETS,
        "filter" | "backdrop-filter" | "-webkit-backdrop-filter" | "clip-path" => EFFECTS,
        "box-shadow" => SHADOW,
        "font-size" | "letter-spacing" | "line-height" | "fill" | "stroke" => TEXT,
        "flex" | "flex-grow" | "flex-shrink" | "flex-basis" => FLEX,
        "gap" | "row-gap" | "column-gap" => FLEX,
        _ if name.starts_with("margin") || name.starts_with("padding") => SPACING,
        _ if name.starts_with("inset-") => OFFSETS,
        _ if name.starts_with("border") || name.starts_with("outline") => BORDER,
        _ if name.starts_with("background-") => LAYERS,
        _ => 0,
    }
}

/// One comma-separated item of a shorthand or longhand.
fn parse_item(timing: &mut Timing, property: &str, item: &str) {
    let longhand = property.split_once('-').map(|p| p.1);
    let transition = property.starts_with("transition");
    let mut times = 0;
    for name in words(item) {
        // Only the names of `@keyframes` tell capitals apart.
        let word = &*name.to_ascii_lowercase();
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
            "running" => timing.paused = false,
            "paused" => timing.paused = true,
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
                    timing.name = hash(name);
                }
            }
        }
    }
}

/// Applies one `animation*` / `transition*` value to `list`.
pub(crate) fn parse_timing(list: &mut [Timing; MAX_TIMINGS], property: &str, value: &str) {
    let items = split_outside(value, |c| c == ',');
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

/// What a value in a keyframe comes to on the element: without variables or
/// units of the page. See [`crate::StyleMap::frame_value`].
pub type Resolve<'a> = dyn Fn(&str) -> Option<String> + 'a;

/// The style of an element with animations, `elapsed` milliseconds after it
/// appeared, and whether it will still change. With `reduced_motion` it jumps
/// to where the animations would leave it.
pub fn animate(
    style: &ComputedStyle,
    sheets: &[Stylesheet],
    resolve: &Resolve<'_>,
    elapsed: u32,
    reduced_motion: bool,
) -> (ComputedStyle, bool) {
    let mut out = style.clone();
    let mut running = false;
    for timing in [style.animation].into_iter().chain(style.more_animations) {
        running |= animate_one(&mut out, timing, sheets, resolve, elapsed, reduced_motion);
    }
    (out, running)
}

/// Properties of a keyframe that say how, not what.
fn is_timing(d: &Declaration) -> bool {
    d.name.starts_with("animation")
}

fn animate_one(
    out: &mut ComputedStyle,
    timing: Timing,
    sheets: &[Stylesheet],
    resolve: &Resolve<'_>,
    elapsed: u32,
    reduced_motion: bool,
) -> bool {
    let found = sheets
        .iter()
        .rev()
        .flat_map(|s| s.keyframes.iter().rev())
        .find(|k| k.name == timing.name);
    let Some(keyframes) = found.filter(|_| timing.name != 0) else {
        return false;
    };
    let duration = i64::from(timing.duration);
    let mut since = i64::from(elapsed) - i64::from(timing.delay);
    let total = timing.iterations.map(|n| duration * i64::from(n));
    let done = reduced_motion || (duration <= 0 && since >= 0) || total.is_some_and(|t| since >= t);
    if (done && !timing.forwards) || (!done && since < 0 && !timing.backwards) {
        return !done;
    }
    since = since.max(0);
    let (iteration, mut at) = if done || duration <= 0 {
        let last = i64::from(timing.iterations.unwrap_or(1).max(1)) - 1;
        (last, if done { 1000 } else { 0 })
    } else {
        (since / duration, since % duration * 1000 / duration)
    };
    if timing.reverse != (timing.alternate && iteration % 2 == 1) {
        at = 1000 - at;
    }
    let style = out.clone();
    let styled = |d: Option<&Declaration>| {
        let mut out = style.clone();
        if let Some(d) = d
            && let Some(value) = resolve(&d.value)
        {
            apply(&mut out, &style, &d.name, &value);
        }
        out
    };
    // Each property goes between the frames that name it; missing end frames
    // are the element's own style.
    let mut names: Vec<&str> = Vec::new();
    for d in keyframes.frames.iter().flat_map(|f| &f.1) {
        if !is_timing(d) && !names.contains(&d.name.as_str()) {
            names.push(&d.name);
        }
    }
    for name in names {
        let mut frames = keyframes
            .frames
            .iter()
            .filter_map(|f| Some((f, f.1.iter().rfind(|d| d.name == name)?)));
        let before = frames.clone().rfind(|(f, _)| i64::from(f.0) <= at);
        let after = frames.find(|(f, _)| i64::from(f.0) >= at);
        let start = before.map_or(0, |(f, _)| i64::from(f.0));
        let end = after.map_or(1000, |(f, _)| i64::from(f.0));
        let t = if end > start {
            (at - start) * 1000 / (end - start)
        } else {
            1000
        };
        // A frame may say how to leave it.
        let mut timing = timing;
        let own = before.and_then(|(f, _)| {
            let easing = |d: &&Declaration| d.name == "animation-timing-function";
            f.1.iter().rfind(easing)
        });
        if let Some(easing) = own.and_then(|d| parse_easing(&d.value.to_ascii_lowercase())) {
            timing.easing = easing;
        }
        let (from, to) = (styled(before.map(|b| b.1)), styled(after.map(|a| a.1)));
        take(out, &mix(&from, &to, ease(&timing, t)), name);
    }
    !done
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
    let from = &passable(from, to);
    for bit in (0..GROUPS).map(|i| 1u16 << i) {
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
        let mut start = to.clone();
        mix_group(&mut start, from, to, 0, bit);
        if start == *to {
            continue;
        }
        let t = since.max(0) * 1000 / i64::from(timing.duration);
        mix_group(&mut out, from, to, ease(&timing, t), bit);
        running = true;
    }
    (out, running)
}

/// Whether going from `a` to `b` resizes anything; if not the boxes can be
/// patched in place. A `scale` counts as painted: the caller puts it in the
/// matrix of the effects.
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
        scale: a.scale,
        stacks: a.stacks,
        clipped_away: a.clipped_away,
        effects: a.effects.clone(),
        shadows: a.shadows.clone(),
        outline: a.outline,
        outline_offset: a.outline_offset,
        radius: a.radius,
        layers: a.layers.clone(),
        object_position: a.object_position,
        animation: a.animation,
        more_animations: a.more_animations,
        transition: a.transition,
        more_transitions: a.more_transitions,
        ..b.clone()
    };
    painted != *a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes_and_transitions_interpolate() {
        let sheet = crate::sheet::parse_stylesheet(
            "@keyframes fade { from { opacity: 0 } to { opacity: 1 } }",
        );
        let mut style = ComputedStyle::INITIAL;
        let mut list = [Timing::NONE; MAX_TIMINGS];
        parse_timing(&mut list, "animation", "fade 1s linear forwards");
        style.animation = list[0];
        let sheets = [sheet];
        let (mid, running) = animate(&style, &sheets, &|v| Some(v.into()), 500, false);
        assert!(running && (120..136).contains(&mid.opacity));
        assert_eq!(
            animate(&style, &sheets, &|v| Some(v.into()), 2000, false)
                .0
                .opacity,
            255
        );
        assert!(!animate(&style, &sheets, &|v| Some(v.into()), 0, true).1);
        assert!(!transition(&style, &style, 0, false).1);
    }

    #[test]
    fn each_property_goes_between_the_frames_that_name_it() {
        let sheet = crate::sheet::parse_stylesheet(
            "@keyframes a { 0% { opacity: 0; transform: translateY(100px) } \
             50% { opacity: 1 } to { transform: none } } \
             @keyframes turn { to { transform: rotate(360deg) } } \
             @keyframes grow { from { width: 0; filter: blur(10px) } to { width: 200px } }",
        );
        let sheets = [sheet];
        let at = |animation: &str, ms: u32| {
            let mut style = ComputedStyle::INITIAL;
            let mut list = [Timing::NONE; MAX_TIMINGS];
            parse_timing(&mut list, "animation", animation);
            style.animation = list[0];
            animate(&style, &sheets, &|v| Some(v.into()), ms, false).0
        };
        use crate::values::Length;
        let half = at("a 1s linear", 500);
        assert_eq!((half.opacity, half.translate[1]), (255, Length::Px(50)));
        let quarter = at("turn 1s linear infinite", 250);
        let matrix = quarter.effects.as_ref().and_then(|e| e.matrix).unwrap();
        assert!(matrix[0].abs() < 3 && matrix[1] > 995, "{matrix:?}");
        let grown = at("grow 1s linear", 500);
        assert_eq!(grown.width, Length::Px(100));
        let blur = &grown.effects.as_ref().unwrap().filter;
        assert_eq!(blur[..], [crate::Filter::Blur(5)]);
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
