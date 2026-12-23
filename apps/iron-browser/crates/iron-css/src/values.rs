//! Numbers, lengths, `calc()` and units.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Parses a decimal number as thousandths (`1.5` → 1500) followed by a unit.
pub fn parse_number(text: &str) -> Option<(i32, &str)> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let negative = match bytes.first() {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let mut whole: i64 = 0;
    let mut digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        whole = (whole * 10 + i64::from(bytes[i] - b'0')).min(1_000_000);
        i += 1;
        digits += 1;
    }
    let mut frac: i64 = 0;
    let mut scale = 100;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            frac += i64::from(bytes[i] - b'0') * scale;
            scale /= 10;
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    let mut value = whole * 1000 + frac;
    // `1e3`, but not the unit of `1em`.
    if let Some(b'e' | b'E') = bytes.get(i) {
        let sign = usize::from(matches!(bytes.get(i + 1), Some(b'+' | b'-')));
        let from = i + 1 + sign;
        let count = bytes[from.min(bytes.len())..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if count > 0 {
            let power = text[from..from + count].parse::<u32>().unwrap_or(99).min(9);
            let factor = 10i64.pow(power);
            value = if bytes[i + 1] == b'-' {
                value / factor
            } else {
                (value * factor).min(1_000_000_000)
            };
            i = from + count;
        }
    }
    let value = value as i32;
    Some((if negative { -value } else { value }, &text[i..]))
}

/// A specified length before layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Length {
    Auto,
    /// Sizes that follow the contents; other properties never hold them.
    MinContent,
    MaxContent,
    FitContent,
    /// Whole CSS pixels.
    Px(i32),
    /// Percentage in thousandths of a percent (`50%` → 50 000).
    Percent(i32),
    /// `calc()`, `min()`, `max()`, `clamp()` that depend on the reference:
    /// pixels plus thousandths of a percent, kept within `[low, high]` px.
    Calc(i32, i32, i32, i32),
    /// `clamp(low, value, high)` whose bounds depend on the reference too
    /// (also `min()` / `max()` of two such terms). Each term is pixels and
    /// hundredths of a percent; small, so `Length` does not grow.
    // shortcut: flat arguments only, within ±32767 px and 327%.
    Math([(i16, i16); 3]),
}

impl Length {
    /// Resolves against the containing block width; `auto` → `None`.
    pub fn resolve(self, reference: i32) -> Option<i32> {
        match self {
            Length::Auto | Length::MinContent | Length::MaxContent | Length::FitContent => None,
            Length::Px(px) => Some(px),
            Length::Percent(p) => Some((i64::from(reference) * i64::from(p) / 100_000) as i32),
            Length::Calc(px, p, low, high) => {
                let v = px.saturating_add((i64::from(reference) * i64::from(p) / 100_000) as i32);
                Some(v.min(high).max(low))
            }
            Length::Math(terms) => {
                let [low, value, high] = terms.map(|(px, centi)| match (px, centi) {
                    // An open bound.
                    (i16::MIN, 0) => i32::MIN,
                    (i16::MAX, 0) => i32::MAX,
                    _ => (i64::from(px) + i64::from(reference) * i64::from(centi) / 10_000) as i32,
                });
                Some(value.min(high).max(low))
            }
        }
    }
}

pub(crate) fn round_milli(value: i64) -> i32 {
    let rounded = if value >= 0 {
        (value + 500) / 1000
    } else {
        (value - 500) / 1000
    };
    rounded.clamp(-1_000_000, 1_000_000) as i32
}

/// Parses a length; `em` is relative to `em_px`, `rem` to 16 px.
pub(crate) fn parse_length(text: &str, em_px: i32, allow_auto: bool) -> Option<Length> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("auto") {
        return allow_auto.then_some(Length::Auto);
    }
    // The token `expand_calc` leaves for a mixed `calc()`.
    if let Some(rest) = text.strip_prefix('~') {
        let mut n = rest.split('~').map(|n| n.parse::<i32>().ok());
        let mut next = || n.next().flatten();
        return Some(Length::Calc(next()?, next()?, next()?, next()?));
    }
    // And the one for bounds that depend on a percentage.
    if let Some(rest) = text.strip_prefix('^') {
        let mut n = rest.split('^').map(|n| n.parse::<i16>().ok());
        let mut next = || n.next().flatten();
        let mut term = || Some((next()?, next()?));
        return Some(Length::Math([term()?, term()?, term()?]));
    }
    let (value, unit) = parse_number(text)?;
    Some(match unit {
        "%" => Length::Percent(value),
        "" if value == 0 => Length::Px(0),
        unit => Length::Px(round_milli(i64::from(value) * unit_px(unit, em_px)? / 1000)),
    })
}

/// Pixels in one `unit`, in thousandths.
fn unit_px(unit: &str, em_px: i32) -> Option<i64> {
    let em = i64::from(em_px) * 1000;
    Some(match unit.to_ascii_lowercase().as_str() {
        "px" => 1000,
        "em" => em,
        // `expand_units` has already replaced those of the page.
        "rem" => 16_000,
        "ch" | "ex" => em / 2,
        "ic" => em,
        "lh" => em * 6 / 5,
        "rlh" => 19_200,
        "pt" => 1333,
        "pc" => 16_000,
        "in" => 96_000,
        "cm" => 37_795,
        "mm" => 3780,
        "q" => 945,
        _ => return None,
    })
}

/// A box size: a length, `auto` or one of the content-based keywords.
pub(crate) fn parse_size(text: &str, em_px: i32) -> Option<Length> {
    let lower = text.trim().to_ascii_lowercase();
    Some(match lower.as_str() {
        "min-content" | "-moz-min-content" => Length::MinContent,
        "max-content" | "-moz-max-content" | "intrinsic" => Length::MaxContent,
        "fit-content" | "-moz-fit-content" => Length::FitContent,
        // As wide as there is room for.
        "stretch" | "-webkit-fill-available" | "-moz-available" => Length::Percent(100_000),
        _ if lower.starts_with("fit-content(") => Length::FitContent,
        _ => parse_length(&lower, em_px, true)?,
    })
}

/// A `calc()` operand in thousandths: pixels, percent, and whether it is a
/// plain number (the only thing `*` and `/` accept on one side).
#[derive(Clone, Copy)]
pub(crate) struct Term {
    pub px: i64,
    pub percent: i64,
    pub number: Option<i64>,
    /// Bounds in thousandths of a pixel from `min()` / `max()` / `clamp()`.
    low: i64,
    high: i64,
}

impl Term {
    fn bounded(&self) -> bool {
        self.low != i64::MIN || self.high != i64::MAX
    }
}

/// `min()` / `max()` / `clamp()` after the `(`.
// shortcut: arguments mixing `%` and `px` (`calc(50% - 8px)`) may appear only
// once; comparing two of them needs an expression tree.
fn calc_function(name: &str, text: &mut &str, em_px: i32, depth: u8) -> Option<Term> {
    let mut args = Vec::new();
    loop {
        args.push(calc_sum(text, em_px, depth)?);
        *text = text.trim_start();
        if let Some(rest) = text.strip_prefix(',') {
            *text = rest;
        } else {
            *text = text.strip_prefix(')')?;
            break;
        }
        if args.len() >= 16 {
            return None;
        }
    }
    if let Some(numbers) = args.iter().map(|a| a.number).collect::<Option<Vec<_>>>() {
        let number = match (name, numbers.as_slice()) {
            ("min", list) => *list.iter().min()?,
            ("max", list) => *list.iter().max()?,
            (_, &[low, value, high]) => value.min(high).max(low),
            _ => return None,
        };
        return Some(Term {
            px: 0,
            percent: 0,
            number: Some(number),
            low: i64::MIN,
            high: i64::MAX,
        });
    }
    if args.iter().any(|a| a.number.is_some() || a.bounded()) {
        return None;
    }
    // Arguments that are pure percentages compare among themselves.
    if name != "clamp" && args.iter().filter(|a| a.percent != 0).all(|a| a.px == 0) {
        let smallest = name == "min";
        let folded = args
            .iter()
            .filter(|a| a.percent != 0)
            .map(|a| a.percent)
            .reduce(|a, b| if smallest { a.min(b) } else { a.max(b) });
        if let Some(percent) = folded {
            args.retain(|a| a.percent == 0 || a.percent == percent);
            args.dedup_by(|a, b| a.percent != 0 && a.percent == b.percent);
            let mut seen = false;
            args.retain(|a| a.percent == 0 || !core::mem::replace(&mut seen, true));
        }
    }
    let constant = |a: &Term| (a.percent == 0).then_some(a.px);
    let mut relative = args.iter().filter(|a| a.percent != 0);
    let dependent = relative.next().copied();
    if relative.next().is_some() {
        return None;
    }
    if name == "clamp" {
        let [low, value, high] = args[..] else {
            return None;
        };
        let (low, high) = (constant(&low)?, constant(&high)?);
        if value.percent == 0 {
            return Some(Term {
                px: value.px.min(high).max(low),
                ..value
            });
        }
        return Some(Term { low, high, ..value });
    }
    let smallest = name == "min";
    let fixed = args
        .iter()
        .filter_map(constant)
        .reduce(|a, b| if smallest { a.min(b) } else { a.max(b) });
    let mut out = dependent.or_else(|| args.first().copied())?;
    match (dependent, fixed) {
        (Some(_), Some(f)) if smallest => out.high = f,
        (Some(_), Some(f)) => out.low = f,
        (None, Some(f)) => out.px = f,
        _ => {}
    }
    Some(out)
}

/// Nesting limit of `calc()` parentheses.
const MAX_CALC_DEPTH: u8 = 16;

fn calc_sum(text: &mut &str, em_px: i32, depth: u8) -> Option<Term> {
    let mut left = calc_product(text, em_px, depth)?;
    loop {
        *text = text.trim_start();
        let sign = match text.as_bytes().first() {
            Some(b'+') => 1,
            Some(b'-') => -1,
            _ => return Some(left),
        };
        *text = &text[1..];
        let right = calc_product(text, em_px, depth)?;
        if left.number.is_some() != right.number.is_some() || left.bounded() || right.bounded() {
            return None;
        }
        left.px = left.px.saturating_add(sign * right.px);
        left.percent = left.percent.saturating_add(sign * right.percent);
        left.number = left
            .number
            .zip(right.number)
            .map(|(a, b)| a.saturating_add(sign * b));
    }
}

fn calc_product(text: &mut &str, em_px: i32, depth: u8) -> Option<Term> {
    let mut left = calc_value(text, em_px, depth)?;
    loop {
        *text = text.trim_start();
        let divide = match text.as_bytes().first() {
            Some(b'*') => false,
            Some(b'/') => true,
            _ => return Some(left),
        };
        *text = &text[1..];
        let mut right = calc_value(text, em_px, depth)?;
        if !divide && right.number.is_none() {
            core::mem::swap(&mut left, &mut right);
        }
        let factor = right.number?;
        if left.bounded() {
            return None;
        }
        let apply = |v: i64| {
            if divide {
                v.saturating_mul(1000).checked_div(factor)
            } else {
                Some(v.saturating_mul(factor) / 1000)
            }
        };
        left.px = apply(left.px)?;
        left.percent = apply(left.percent)?;
        left.number = match left.number {
            Some(n) => Some(apply(n)?),
            None => None,
        };
    }
}

pub(crate) fn calc_value(text: &mut &str, em_px: i32, depth: u8) -> Option<Term> {
    *text = text.trim_start();
    let open = if text.starts_with('(') {
        Some(1)
    } else {
        text.get(..5)
            .filter(|p| p.eq_ignore_ascii_case("calc("))
            .map(|_| 5)
    };
    if let Some(skip) = open {
        if depth >= MAX_CALC_DEPTH {
            return None;
        }
        *text = &text[skip..];
        let inner = calc_sum(text, em_px, depth + 1)?;
        *text = text.trim_start().strip_prefix(')')?;
        return Some(inner);
    }
    for name in ["min", "max", "clamp"] {
        let n = name.len();
        if text.get(..n).is_some_and(|p| p.eq_ignore_ascii_case(name)) && text[n..].starts_with('(')
        {
            if depth >= MAX_CALC_DEPTH {
                return None;
            }
            *text = &text[n + 1..];
            return calc_function(name, text, em_px, depth + 1);
        }
    }
    let sign_len = usize::from(text.starts_with(['+', '-']));
    let end = text[sign_len..]
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '%'))
        .map_or(text.len(), |i| i + sign_len);
    let (value, unit) = match &text[sign_len..end] {
        // `calc(infinity * 1px)`: as large as lengths get.
        word if word.eq_ignore_ascii_case("infinity") => (1_000_000_000, ""),
        _ => parse_number(&text[..end])?,
    };
    *text = &text[end..];
    let value = i64::from(value);
    let (mut px, mut percent, mut number) = (0, 0, None);
    match unit {
        "%" => percent = value,
        "" => number = Some(value),
        unit => px = value.saturating_mul(unit_px(unit, em_px)?) / 1000,
    }
    Some(Term {
        px,
        percent,
        number,
        low: i64::MIN,
        high: i64::MAX,
    })
}

/// Byte index of the next math function at or after `at` in lower-case text.
pub(crate) fn find_math(lower: &str, at: usize) -> Option<usize> {
    ["calc(", "min(", "max(", "clamp("]
        .iter()
        .filter_map(|name| {
            lower[at..]
                .match_indices(name)
                .map(|(i, _)| at + i)
                // Not the tail of a longer name such as `minmax(`.
                .find(|&i| !lower[..i].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '-'))
        })
        .min()
}

/// The `^` token for `min()`, `max()` or `clamp()` with more than one
/// argument that depends on a percentage.
fn several_percentages(text: &mut &str, em_px: i32) -> Option<String> {
    let (name, rest) = text.split_once('(')?;
    let name = name.trim().to_ascii_lowercase();
    *text = rest;
    let mut terms = Vec::new();
    loop {
        let term = calc_sum(text, em_px, 1)?;
        if term.number.is_some() || term.bounded() || terms.len() == 3 {
            return None;
        }
        let px = i16::try_from(round_milli(term.px)).ok()?;
        terms.push((px, i16::try_from(term.percent / 10).ok()?));
        *text = text.trim_start();
        if let Some(rest) = text.strip_prefix(',') {
            *text = rest;
        } else {
            *text = text.strip_prefix(')')?;
            break;
        }
    }
    let (low, high) = ((i16::MIN, 0), (i16::MAX, 0));
    let [a, b, c] = match (name.as_str(), terms.as_slice()) {
        ("clamp", &[a, b, c]) => [a, b, c],
        ("min", &[a, b]) => [low, a, b],
        ("max", &[a, b]) => [a, b, high],
        _ => return None,
    };
    Some(format!("^{}^{}^{}^{}^{}^{}", a.0, a.1, b.0, b.1, c.0, c.1))
}

/// Rewrites every `calc(…)` in `value` as one space-free token that
/// [`parse_length`] reads, so shorthands keep splitting on whitespace.
/// `None` if any of them is invalid.
pub(crate) fn expand_calc(value: &str, em_px: i32) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let mut out = String::new();
    let mut at = 0;
    while let Some(start) = find_math(&lower, at) {
        out.push_str(&value[at..start]);
        let mut rest = &value[start..];
        let Some(term) = calc_value(&mut rest, em_px, 0) else {
            rest = &value[start..];
            out.push_str(&several_percentages(&mut rest, em_px)?);
            at = value.len() - rest.len();
            continue;
        };
        if let Some(n) = term.number {
            let sign = if n < 0 { "-" } else { "" };
            let n = n.unsigned_abs();
            out.push_str(&format!("{sign}{}.{:03}", n / 1000, n % 1000));
        } else if term.percent == 0 && !term.bounded() {
            out.push_str(&format!("{}px", round_milli(term.px)));
        } else {
            let percent = term.percent.clamp(-100_000_000, 100_000_000);
            let bound = |v: i64, open: i32| match v {
                i64::MIN | i64::MAX => open,
                v => round_milli(v),
            };
            out.push_str(&format!(
                "~{}~{percent}~{}~{}",
                round_milli(term.px),
                bound(term.low, i32::MIN),
                bound(term.high, i32::MAX)
            ));
        }
        at = value.len() - rest.len();
    }
    out.push_str(&value[at..]);
    Some(out)
}

/// What the units that depend on more than the element stand for.
#[derive(Clone, Copy)]
pub(crate) struct Units {
    pub viewport: (i32, i32),
    /// Font size of the root element.
    pub root: i32,
    /// The nearest container, for `cqw` and the like.
    pub container: (i32, i32),
}

/// Rewrites `vw`, `dvh`, `rem`, `cqi`… as pixels, so they work wherever a
/// length does, `calc()` included. The dynamic, small and large viewports are
/// the same here.
pub(crate) fn expand_units(value: &str, units: &Units) -> String {
    let mut out = String::with_capacity(value.len());
    let b = value.as_bytes();
    let (mut i, mut from) = (0, 0);
    while i < b.len() {
        let c = b[i];
        let starts = (c.is_ascii_digit() || c == b'.')
            && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || matches!(b[i - 1], b'#' | b'_' | b'.')));
        let number = starts.then(|| parse_number(&value[i..])).flatten();
        let Some((n, tail)) = number else {
            i = crate::syntax::step(b, i);
            continue;
        };
        let (start, at) = (i, value.len() - tail.len());
        let length = tail
            .bytes()
            .take_while(|b| b.is_ascii_alphabetic())
            .count();
        i = at + length;
        let unit = tail[..length].to_ascii_lowercase();
        let ((w, h), kind) = if let Some(kind) = unit.strip_prefix("cq") {
            let kind = match kind {
                "i" => "w",
                "b" => "h",
                kind => kind,
            };
            (units.container, kind)
        } else {
            let unit = unit.strip_prefix(['d', 's', 'l']).unwrap_or(&unit);
            (units.viewport, unit.strip_prefix('v').unwrap_or("-"))
        };
        let hundredth = match kind {
            "w" | "i" => w,
            "h" | "b" => h,
            "min" => w.min(h),
            "max" => w.max(h),
            _ if unit == "rem" => units.root.saturating_mul(100),
            _ => continue,
        };
        let milli = i64::from(n) * i64::from(hundredth) / 100;
        out.push_str(&value[from..start]);
        out.push_str(&format!("{}.{:03}px", milli / 1000, milli % 1000));
        from = i;
    }
    out.push_str(&value[from..]);
    out
}
