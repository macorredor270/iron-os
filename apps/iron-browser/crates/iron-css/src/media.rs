//! `@media` and `@container` conditions: a tree of `and`, `or`, `not` over
//! tests of the environment.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::syntax::{bracketed, find_top, split_outside, words};
use crate::values::{calc_value, parse_number};

/// What conditions can ask about, besides the boxes of `@container`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Environment {
    /// The viewport in CSS pixels.
    pub width: i32,
    pub height: i32,
    /// The user asked for less motion.
    pub reduced_motion: bool,
}

/// A measure that a feature compares with a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Width,
    Height,
    /// Width over height.
    Aspect,
    /// Device pixels per CSS pixel.
    Resolution,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    All(Vec<Condition>),
    Any(Vec<Condition>),
    Not(Box<Condition>),
    /// The metric lies between two values in thousandths, inclusive.
    Between(Metric, i64, i64),
    ReducedMotion,
    /// Asked of the nearest ancestor that is a container (with that name).
    Container(Option<String>, Box<Condition>),
    Known(bool),
    /// Not understood: neither it nor its negation holds.
    Unknown,
}

/// The size of a container, or `None` when the element has no such ancestor.
pub(crate) type Containers<'a> = &'a dyn Fn(Option<&str>, bool) -> Option<(i32, i32)>;

impl Condition {
    pub(crate) fn needs_container(&self) -> bool {
        match self {
            Condition::Container(..) => true,
            Condition::All(list) | Condition::Any(list) => {
                list.iter().any(Condition::needs_container)
            }
            Condition::Not(inner) => inner.needs_container(),
            _ => false,
        }
    }

    pub(crate) fn needs_height(&self) -> bool {
        match self {
            Condition::Between(metric, ..) => matches!(metric, Metric::Height | Metric::Aspect),
            Condition::All(list) | Condition::Any(list) => list.iter().any(Condition::needs_height),
            Condition::Not(inner) => inner.needs_height(),
            _ => false,
        }
    }

    /// `None` when it cannot be told, which counts as false.
    pub(crate) fn eval(&self, env: &Environment, containers: Containers) -> Option<bool> {
        Some(match self {
            Condition::All(list) => {
                let mut known = true;
                for c in list {
                    match c.eval(env, containers) {
                        Some(false) => return Some(false),
                        Some(true) => {}
                        None => known = false,
                    }
                }
                return known.then_some(true);
            }
            Condition::Any(list) => {
                let mut known = true;
                for c in list {
                    match c.eval(env, containers) {
                        Some(true) => return Some(true),
                        Some(false) => {}
                        None => known = false,
                    }
                }
                return known.then_some(false);
            }
            Condition::Not(inner) => !inner.eval(env, containers)?,
            &Condition::Between(metric, low, high) => {
                let (w, h) = (i64::from(env.width), i64::from(env.height));
                let value = match metric {
                    Metric::Width => w * 1000,
                    Metric::Height => h * 1000,
                    Metric::Aspect => w * 1000 / h.max(1),
                    Metric::Resolution => 1000,
                };
                (low..=high).contains(&value)
            }
            Condition::ReducedMotion => env.reduced_motion,
            Condition::Container(name, inner) => {
                let (width, height) = containers(name.as_deref(), inner.needs_height())?;
                let env = Environment {
                    width,
                    height,
                    ..*env
                };
                inner.eval(&env, containers)?
            }
            Condition::Known(known) => *known,
            Condition::Unknown => return None,
        })
    }

    /// Whether it holds for a page of that size, with nothing to contain it.
    pub fn matches(&self, width: i32, height: i32) -> bool {
        let env = Environment {
            width,
            height,
            reduced_motion: false,
        };
        self.eval(&env, &|_, _| None) == Some(true)
    }
}

/// `screen and (min-width: 756px), print`. An empty list always holds.
pub fn parse_media_list(text: &str) -> Condition {
    if text.trim().is_empty() {
        return Condition::Known(true);
    }
    let queries = split_outside(text, |c| c == ',');
    simplify(queries.iter().map(|q| media_query(q)).collect(), false)
}

fn simplify(mut list: Vec<Condition>, all: bool) -> Condition {
    if list.len() == 1 {
        return list.remove(0);
    }
    if all {
        Condition::All(list)
    } else {
        Condition::Any(list)
    }
}

fn media_query(text: &str) -> Condition {
    let list = words(text);
    let lower = |i: usize| list.get(i).map(|w: &&str| w.to_ascii_lowercase());
    let first = lower(0).unwrap_or_default();
    let modifier =
        matches!(first.as_str(), "not" | "only") && lower(1).is_some_and(|w| !w.starts_with('('));
    let at = usize::from(modifier);
    let kind = lower(at).unwrap_or_default();
    if kind.starts_with('(') || kind == "not" {
        return condition(text, &media_feature);
    }
    let mut parts = vec![match kind.as_str() {
        "screen" | "all" => Condition::Known(true),
        _ => Condition::Known(false),
    }];
    if lower(at + 1).is_some() {
        if lower(at + 1).as_deref() != Some("and") {
            return Condition::Unknown;
        }
        let from = list[at + 1].as_ptr() as usize - text.as_ptr() as usize + 3;
        parts.push(condition(&text[from..], &media_feature));
    }
    let query = simplify(parts, true);
    if first == "not" && modifier {
        Condition::Not(Box::new(query))
    } else {
        query
    }
}

/// `not X`, `X and Y`, `X or Y` with `X` in brackets or a function.
pub(crate) fn condition(text: &str, leaf: &dyn Fn(&str) -> Condition) -> Condition {
    let text = text.trim();
    let list = words(&spaced(text))
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
    match list.first() {
        None => return Condition::Unknown,
        Some(word) if word.eq_ignore_ascii_case("not") => {
            let rest = text[3..].trim_start();
            return Condition::Not(Box::new(condition(rest, leaf)));
        }
        _ => {}
    }
    if list.len() > 1 {
        let joiner = list[1].to_ascii_lowercase();
        let same = list
            .iter()
            .skip(1)
            .step_by(2)
            .all(|w| w.eq_ignore_ascii_case(&joiner));
        if !matches!(joiner.as_str(), "and" | "or") || !same || list.len() % 2 == 0 {
            return Condition::Unknown;
        }
        let terms = list.iter().step_by(2).map(|t| condition(t, leaf));
        return simplify(terms.collect(), joiner == "and");
    }
    // One term: a group, or something for the caller.
    if let Some((inside, "")) = bracketed(text) {
        let inner = inside.trim_start();
        let word = inner.split([' ', '(']).next().unwrap_or("");
        if inner.starts_with('(') || word.eq_ignore_ascii_case("not") {
            return condition(inner, leaf);
        }
        // `(style(--x: 1) or (width > 3px))`
        if inner.contains('(')
            && find_top(inner, 0, b":<>=").is_none()
            && words(&spaced(inner)).len() > 1
        {
            return condition(inner, leaf);
        }
    }
    leaf(text)
}

/// Minified sheets write `(a)and (b)`: puts the spaces back.
fn spaced(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 4);
    let mut depth = 0usize;
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        out.push(c);
        if c == ')' && depth == 0 {
            out.push(' ');
        }
    }
    out
}

/// A length (or ratio, or resolution) in thousandths.
fn quantity(metric: Metric, text: &str) -> Option<i64> {
    let text = text.trim();
    match metric {
        Metric::Width | Metric::Height => {
            let term = calc_value(&mut { text }, 16, 0)?;
            match term.number {
                Some(0) => Some(0),
                None if term.percent == 0 => Some(term.px),
                _ => None,
            }
        }
        Metric::Aspect => {
            let (a, b) = text.split_once('/').unwrap_or((text, "1"));
            let number = |t: &str| match parse_number(t.trim()) {
                Some((n, "")) => Some(i64::from(n)),
                _ => None,
            };
            (number(a)? * 1000).checked_div(number(b)?)
        }
        Metric::Resolution => {
            let (n, unit) = parse_number(text)?;
            let n = i64::from(n);
            Some(match unit.to_ascii_lowercase().as_str() {
                "dppx" | "x" | "" => n,
                "dpi" => n / 96,
                "dpcm" => n * 254 / 9600,
                _ => return None,
            })
        }
    }
}

fn metric(name: &str) -> Option<Metric> {
    Some(match name {
        "width" | "inline-size" | "device-width" => Metric::Width,
        "height" | "block-size" | "device-height" => Metric::Height,
        "aspect-ratio" | "device-aspect-ratio" => Metric::Aspect,
        "resolution" | "-webkit-device-pixel-ratio" => Metric::Resolution,
        _ => return None,
    })
}

/// `(min-width: 1px)`, `(width >= 1px)`, `(1px < width <= 2px)`, `(width)`.
fn size_feature(inner: &str) -> Option<Condition> {
    const OPEN: (i64, i64) = (i64::MIN, i64::MAX);
    if let Some((name, value)) = inner.split_once(':') {
        let name = name.trim().to_ascii_lowercase();
        let (bound, plain) = if let Some(rest) = name.strip_prefix("-webkit-min-") {
            ("min", format_webkit(rest))
        } else if let Some(rest) = name.strip_prefix("-webkit-max-") {
            ("max", format_webkit(rest))
        } else if let Some(rest) = name.strip_prefix("min-") {
            ("min", String::from(rest))
        } else if let Some(rest) = name.strip_prefix("max-") {
            ("max", String::from(rest))
        } else {
            ("", name)
        };
        let metric = metric(&plain)?;
        let value = quantity(metric, value)?;
        return Some(match bound {
            "min" => Condition::Between(metric, value, OPEN.1),
            "max" => Condition::Between(metric, OPEN.0, value),
            _ => Condition::Between(metric, value, value),
        });
    }
    // Range syntax: split at the comparisons.
    let mut parts = Vec::new();
    let mut from = 0;
    while let Some(at) = find_top(inner, from, b"<>=") {
        let two = inner[at + 1..].starts_with('=');
        parts.push(inner[from..at].trim());
        parts.push(&inner[at..at + 1 + usize::from(two)]);
        from = at + 1 + usize::from(two);
    }
    parts.push(inner[from..].trim());
    // Bounds of `metric <op> value`.
    let bound = |op: &str, v: i64| match op {
        "<" => (OPEN.0, v - 1),
        "<=" => (OPEN.0, v),
        ">" => (v + 1, OPEN.1),
        ">=" => (v, OPEN.1),
        _ => (v, v),
    };
    let flip = |op: &str| match op {
        "<" => ">",
        "<=" => ">=",
        ">" => "<",
        ">=" => "<=",
        _ => "=",
    };
    let name = |t: &str| metric(&t.to_ascii_lowercase());
    match parts[..] {
        [a] => name(a).map(|m| Condition::Between(m, 1, OPEN.1)),
        [a, op, b] => Some(if let Some(m) = name(a) {
            let (low, high) = bound(op, quantity(m, b)?);
            Condition::Between(m, low, high)
        } else {
            let m = name(b)?;
            let (low, high) = bound(flip(op), quantity(m, a)?);
            Condition::Between(m, low, high)
        }),
        [a, first, b, second, c] => {
            let m = name(b)?;
            let x = bound(flip(first), quantity(m, a)?);
            let y = bound(second, quantity(m, c)?);
            Some(Condition::Between(m, x.0.max(y.0), x.1.min(y.1)))
        }
        _ => None,
    }
}

fn format_webkit(rest: &str) -> String {
    let mut out = String::from("-webkit-");
    out.push_str(rest);
    out
}

/// A media feature in its brackets.
fn media_feature(text: &str) -> Condition {
    let Some((inner, "")) = bracketed(text) else {
        return Condition::Unknown;
    };
    if let Some(size) = size_feature(inner) {
        return size;
    }
    let lower = inner.to_ascii_lowercase();
    let (name, value) = match lower.split_once(':') {
        Some((name, value)) => (name.trim(), value.trim()),
        None => (lower.trim(), ""),
    };
    // What IRON is: a colour screen with a mouse and a keyboard, light theme,
    // animations on and no forced colours. Without a value, a feature holds
    // when it is not `none`.
    let is = |own: &str| Condition::Known(value.is_empty() && own != "none" || value == own);
    match name {
        "orientation" => match value {
            "landscape" => Condition::Between(Metric::Aspect, 1001, i64::MAX),
            "portrait" => Condition::Between(Metric::Aspect, 0, 1000),
            _ => Condition::Unknown,
        },
        "prefers-reduced-motion" => match value {
            "reduce" | "" => Condition::ReducedMotion,
            "no-preference" => Condition::Not(Box::new(Condition::ReducedMotion)),
            _ => Condition::Unknown,
        },
        "prefers-color-scheme" => is("light"),
        "prefers-contrast" | "prefers-reduced-transparency" | "prefers-reduced-data" => {
            Condition::Known(value == "no-preference")
        }
        "hover" | "any-hover" => is("hover"),
        "pointer" | "any-pointer" => is("fine"),
        "forced-colors" | "inverted-colors" => is("none"),
        "scripting" => is("enabled"),
        "update" => is("fast"),
        "display-mode" => is("browser"),
        "overflow-block" | "overflow-inline" => is("scroll"),
        "color-gamut" => is("srgb"),
        "dynamic-range" | "video-dynamic-range" => is("standard"),
        "scan" => is("progressive"),
        "color" => is("8"),
        "min-color" => Condition::Known(value.parse::<u8>().is_ok_and(|n| n <= 8)),
        "grid" | "monochrome" | "color-index" => is("0"),
        "-webkit-transform-3d" | "transform-3d" => Condition::Known(true),
        _ => Condition::Unknown,
    }
}

/// `@container name (width > 400px)`.
pub(crate) fn parse_container(text: &str) -> Condition {
    let text = text.trim();
    let first = text
        .split(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("");
    let named = !first.is_empty()
        && !first.eq_ignore_ascii_case("not")
        && !text[first.len()..].starts_with('(');
    let (name, rest) = if named {
        (Some(String::from(first)), text[first.len()..].trim())
    } else {
        (None, text)
    };
    let query = if rest.is_empty() {
        Condition::Known(true)
    } else {
        // shortcut: `style()` and `scroll-state()` queries never hold.
        condition(rest, &|leaf| {
            let inside = bracketed(leaf).filter(|(_, tail)| tail.is_empty());
            let orientation = |inner: &str| {
                let lower = inner.to_ascii_lowercase();
                lower.contains("orientation").then(|| media_feature(leaf))
            };
            inside
                .and_then(|(inner, _)| size_feature(inner).or_else(|| orientation(inner)))
                .unwrap_or(Condition::Unknown)
        })
    };
    Condition::Container(name, Box::new(query))
}
