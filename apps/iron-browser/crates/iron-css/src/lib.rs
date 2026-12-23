//! IRON Browser CSS: stylesheet parser, selectors, cascade and computed
//! styles. `#![no_std]` + `alloc`, integer arithmetic only (results are
//! bit-identical on every architecture).
//!
//! Supported (B1):
//! - rules with selector lists; `/* comments */`; at-rules are skipped;
//! - selectors: `*`, type, `.class`, `#id`, compounds (`p.a#b`), descendant
//!   (`a b`) and child (`a > b`) combinators; a selector list containing any
//!   unsupported selector (attributes, pseudo-classes…) drops the whole rule;
//! - cascade: user-agent sheet < author sheets < `style` attribute, then
//!   `!important` author < `!important` inline; specificity and source order;
//! - inheritance of `color`, `font-size`, `font-weight`, `text-align`,
//!   `white-space`, `text-decoration`; the `inherit` and `initial` keywords;
//! - properties: `display` (block, inline, list-item, none; inline-block is
//!   treated as inline), `color`, `background`/`background-color`,
//!   `margin*`, `padding*`, `border*` (any visible style draws solid),
//!   `width`, `height`, `font-size`, `font-weight`, `text-align`,
//!   `text-decoration`, `white-space` (normal, pre);
//! - units: `px`, `em`, `rem`, `%`, unitless `0`; colours `#rgb`, `#rrggbb`,
//!   `rgb()`, `rgba()` (with alpha) and 18 named colours.

#![no_std]

extern crate alloc;

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use iron_dom::{Document, ElementData, NodeId, NodeKind};

/// Largest accepted stylesheet text, in bytes.
pub const MAX_SHEET: usize = 1 << 20;
/// Largest number of rules kept from one stylesheet.
pub const MAX_RULES: usize = 8192;

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    /// 0 = transparent, anything else is painted opaque in B1.
    pub a: u8,
}

impl Color {
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    pub const TRANSPARENT: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub fn is_transparent(self) -> bool {
        self.a == 0
    }
}

impl core::fmt::Display for Color {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.is_transparent() {
            f.write_str("transparent")
        } else {
            write!(f, "#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        }
    }
}

const NAMED_COLORS: &[(&str, Color)] = &[
    ("black", Color::rgb(0, 0, 0)),
    ("white", Color::rgb(255, 255, 255)),
    ("red", Color::rgb(255, 0, 0)),
    ("green", Color::rgb(0, 128, 0)),
    ("blue", Color::rgb(0, 0, 255)),
    ("gray", Color::rgb(128, 128, 128)),
    ("grey", Color::rgb(128, 128, 128)),
    ("silver", Color::rgb(192, 192, 192)),
    ("maroon", Color::rgb(128, 0, 0)),
    ("purple", Color::rgb(128, 0, 128)),
    ("fuchsia", Color::rgb(255, 0, 255)),
    ("lime", Color::rgb(0, 255, 0)),
    ("olive", Color::rgb(128, 128, 0)),
    ("yellow", Color::rgb(255, 255, 0)),
    ("navy", Color::rgb(0, 0, 128)),
    ("teal", Color::rgb(0, 128, 128)),
    ("aqua", Color::rgb(0, 255, 255)),
    ("orange", Color::rgb(255, 165, 0)),
];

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
    let value = (whole * 1000 + frac) as i32;
    Some((if negative { -value } else { value }, &text[i..]))
}

fn parse_grid_track(token: &str, em: i32) -> Option<GridTrack> {
    let token = token.trim().trim_end_matches(',');
    if token.eq_ignore_ascii_case("auto") {
        return Some(GridTrack::AUTO);
    }
    if let Some(number) = token.strip_suffix("fr") {
        let (n, unit) = parse_number(number)?;
        if !unit.is_empty() {
            return None;
        }
        return (n > 0).then_some(GridTrack {
            length: Length::Auto,
            fr: n.max(1),
            min: 0,
        });
    }
    match parse_length(token, em, false) {
        Some(l @ (Length::Px(_) | Length::Percent(_))) => Some(GridTrack {
            length: l,
            fr: 0,
            min: 0,
        }),
        _ => None,
    }
}

/// Most tracks an explicit grid keeps.
// shortcut: fixed limits; use vectors in `GridTemplate` if a page needs more.
pub const MAX_TRACKS: usize = 24;
/// Rows and columns of `grid-template-areas`, and how many names it keeps.
pub const MAX_AREAS: usize = 12;
pub const MAX_AREA_NAMES: usize = 24;

/// Splits `text` at `separator`s that are outside parentheses.
fn split_outside(text: &str, separator: impl Fn(char) -> bool) -> Vec<&str> {
    let mut depth = 0usize;
    text.split(|c| {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && separator(c)
    })
    .map(str::trim)
    .filter(|part| !part.is_empty())
    .collect()
}

/// `name(args)` → `args`, ignoring case.
fn call<'a>(token: &'a str, name: &str) -> Option<&'a str> {
    let head = token.get(..name.len())?;
    head.eq_ignore_ascii_case(name).then_some(())?;
    token[name.len()..].strip_prefix('(')?.strip_suffix(')')
}

/// `grid-template-columns` / `-rows`: tracks, `repeat(n, …)` and `minmax()`.
/// A `minmax()` minimum counts when it is in pixels.
/// The second value is the minimum track width of `repeat(auto-fill|auto-fit,
/// …)` and whether it is `auto-fit`; layout then decides the count.
// shortcut: auto repetition counts its first track only.
fn parse_grid_tracks(value: &str, em: i32) -> (Vec<GridTrack>, Option<(i32, bool)>) {
    let track = |token: &str| match call(token, "minmax") {
        Some(args) => {
            let (low, high) = args.split_once(',')?;
            let mut track = parse_grid_track(high, em).or_else(|| parse_grid_track(low, em))?;
            if let Some(Length::Px(low)) = parse_length(low.trim(), em, false) {
                track.min = low.max(0);
            }
            Some(track)
        }
        None => parse_grid_track(token, em),
    };
    let mut tracks = Vec::new();
    for token in split_outside(value, char::is_whitespace) {
        let Some(args) = call(token, "repeat") else {
            if tracks.len() < MAX_TRACKS {
                tracks.extend(track(token));
            }
            continue;
        };
        let Some((times, list)) = args.split_once(',') else {
            continue;
        };
        let list = split_outside(list, char::is_whitespace);
        let times = times.trim().to_ascii_lowercase();
        if times == "auto-fill" || times == "auto-fit" {
            let minimum = list.first().and_then(|first| {
                let low = call(first, "minmax")
                    .and_then(|a| a.split_once(','))
                    .map_or(*first, |(low, _)| low.trim());
                parse_length(low, em, false)
            });
            if let Some(Length::Px(px)) = minimum {
                return (Vec::new(), Some((px.max(1), times == "auto-fit")));
            }
            continue;
        }
        let times = times.parse::<usize>().unwrap_or(0).min(MAX_TRACKS);
        for _ in 0..times {
            for token in &list {
                if tracks.len() < MAX_TRACKS {
                    tracks.extend(track(token));
                }
            }
        }
    }
    (tracks, None)
}

/// One side of `grid-column`/`grid-row`: a line, a span or `auto`.
enum GridLine {
    Auto,
    Number(u8),
    Span(u8),
}

fn grid_line(text: &str) -> Option<GridLine> {
    let mut words = text.split_ascii_whitespace();
    let mut first = words.next()?;
    let mut span = false;
    if first.eq_ignore_ascii_case("span") {
        span = true;
        first = words.next()?;
    }
    if words.next().is_some() {
        return None;
    }
    if first.eq_ignore_ascii_case("auto") && !span {
        return Some(GridLine::Auto);
    }
    let (value, rest) = parse_number(first)?;
    if !rest.trim().is_empty() || value < 1000 {
        return None;
    }
    let line = u8::try_from((value / 1000).min(MAX_TRACKS as i32)).ok()?;
    Some(if span {
        GridLine::Span(line.max(1))
    } else {
        GridLine::Number(line)
    })
}

/// One placement pair: `start`, `span N`, `start / end` or `start / span N`.
fn grid_pair(first: &str, second: Option<&str>) -> Option<(u8, u8)> {
    if first.is_empty() {
        return None;
    }
    let mut start = 0u8;
    let mut span = 1u8;
    match grid_line(first)? {
        GridLine::Number(line) => start = line,
        GridLine::Span(lines) => span = lines,
        GridLine::Auto => {}
    }
    if second == Some("-1") {
        // To the last line: layout clamps the span to the column count.
        span = MAX_TRACKS as u8;
    } else if let Some(second) = second {
        match grid_line(second)? {
            GridLine::Span(lines) => span = lines,
            GridLine::Number(end) if start > 0 => {
                span = end.saturating_sub(start).clamp(1, MAX_TRACKS as u8)
            }
            _ => {}
        }
    }
    Some((start, span.max(1)))
}

/// `grid-column` / `grid-row`: `auto`, `N`, `span N`, `N / span M`, `N / M`.
fn parse_grid_placement(value: &str) -> Option<(u8, u8)> {
    match value.split_once('/') {
        Some((a, b)) => grid_pair(a.trim(), Some(b.trim())),
        None => grid_pair(value.trim(), None),
    }
}

/// FNV-1a hash of an area identifier; 0 for anything that is not one.
fn area_hash(name: &str) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    let mut len = 0usize;
    for byte in name.bytes() {
        if !(byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_') {
            return 0;
        }
        len += 1;
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if len == 0 || hash == 0 { 0 } else { hash }
}

/// `grid-area: <name>` (a single identifier).
fn area_name(value: &str) -> Option<u32> {
    let value = value.trim();
    if value.is_empty() || value.contains('/') || value.split_ascii_whitespace().count() != 1 {
        return None;
    }
    let hash = area_hash(value);
    if hash == 0 { None } else { Some(hash) }
}

struct GridAreas {
    names: [u32; MAX_AREA_NAMES],
    count: u8,
    cells: [[u8; MAX_AREAS]; MAX_AREAS],
    rows: u8,
    cols: u8,
}

/// `grid-template-areas`: quoted rows of area names; `.` is an empty cell.
fn parse_grid_areas(value: &str) -> Option<GridAreas> {
    let mut names = [0u32; MAX_AREA_NAMES];
    let mut count = 0u8;
    let mut cells = [[0u8; MAX_AREAS]; MAX_AREAS];
    let (mut rows, mut cols) = (0usize, 0usize);
    let bytes = value.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let quote = bytes[index];
        if quote != b'"' && quote != b'\'' {
            index += 1;
            continue;
        }
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index] != quote {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let row = &value[start..index];
        index += 1;
        if rows >= MAX_AREAS {
            continue;
        }
        let mut column = 0usize;
        for token in row.split_ascii_whitespace() {
            if column >= MAX_AREAS {
                break;
            }
            if token != "." {
                let hash = area_hash(token);
                if hash != 0 {
                    let mut slot = names[..usize::from(count)]
                        .iter()
                        .position(|&name| name == hash);
                    if slot.is_none() && usize::from(count) < MAX_AREA_NAMES {
                        names[usize::from(count)] = hash;
                        slot = Some(usize::from(count));
                        count += 1;
                    }
                    if let Some(slot) = slot {
                        cells[rows][column] = slot as u8 + 1;
                    }
                }
            }
            column += 1;
        }
        rows += 1;
        cols = cols.max(column);
    }
    if rows == 0 || cols == 0 {
        return None;
    }
    Some(GridAreas {
        names,
        count,
        cells,
        rows: rows as u8,
        cols: cols as u8,
    })
}

/// `grid-area`: `row-start / column-start / row-end / column-end`.
fn parse_grid_area(value: &str) -> Option<((u8, u8), (u8, u8))> {
    let parts: Vec<&str> = value.split('/').map(str::trim).collect();
    if parts.is_empty() || parts.len() > 4 || parts[0].is_empty() {
        return None;
    }
    let row = grid_pair(parts[0], parts.get(2).copied())?;
    let column = match parts.get(1) {
        Some(column) if !column.is_empty() => grid_pair(column, parts.get(3).copied())?,
        _ => (0, 1),
    };
    Some((row, column))
}

/// Colour of a `box-shadow` value, including `rgb()`/`rgba()` with spaces.
fn shadow_color(value: &str) -> Option<Color> {
    let lower = value.to_ascii_lowercase();
    for prefix in ["rgba(", "rgb("] {
        if let Some(start) = lower.find(prefix)
            && let Some(end) = lower[start..].find(')')
            && let Some(color) = parse_color(&value[start..start + end + 1])
        {
            return Some(color);
        }
    }
    value.split_whitespace().find_map(parse_color)
}

pub fn parse_color(text: &str) -> Option<Color> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix('#') {
        let digit = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok();
        return match hex.len() {
            3 if hex.is_ascii() => Some(Color::rgb(digit(0)? * 17, digit(1)? * 17, digit(2)? * 17)),
            6 if hex.is_ascii() => {
                let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
                Some(Color::rgb(byte(0)?, byte(2)?, byte(4)?))
            }
            _ => None,
        };
    }
    let lower = text.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(Color::TRANSPARENT);
    }
    if let Some(args) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|a| a.strip_suffix(')'))
    {
        let parts: Vec<&str> = args
            .split([',', ' ', '/'])
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() != 3 && parts.len() != 4 {
            return None;
        }
        let mut channels = [0u8; 3];
        for (slot, part) in channels.iter_mut().zip(&parts) {
            let (value, unit) = parse_number(part)?;
            let value = match unit {
                "" => value / 1000,
                "%" => value * 255 / 100_000,
                _ => return None,
            };
            *slot = value.clamp(0, 255) as u8;
        }
        let alpha = match parts.get(3) {
            Some(part) => {
                let (value, unit) = parse_number(part)?;
                let value = if unit == "%" { value / 100 } else { value };
                (i64::from(value.clamp(0, 1000)) * 255 + 500) / 1000
            }
            None => 255,
        };
        if alpha == 0 {
            return Some(Color::TRANSPARENT);
        }
        return Some(Color {
            a: alpha as u8,
            ..Color::rgb(channels[0], channels[1], channels[2])
        });
    }
    NAMED_COLORS
        .iter()
        .find(|(n, _)| *n == lower)
        .map(|&(_, c)| c)
}

mod animation;
mod background;
pub use animation::{Easing, Keyframes, Timing, animate, needs_layout, transition};
pub use background::{BackgroundLayer, BackgroundSize, MAX_LAYERS};

/// A specified length before layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Length {
    Auto,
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
            Length::Auto => None,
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

fn round_milli(value: i64) -> i32 {
    let rounded = if value >= 0 {
        (value + 500) / 1000
    } else {
        (value - 500) / 1000
    };
    rounded.clamp(-1_000_000, 1_000_000) as i32
}

/// Parses a length; `em` is relative to `em_px`, `rem` to 16 px.
fn parse_length(text: &str, em_px: i32, allow_auto: bool) -> Option<Length> {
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
    let unit = unit.to_ascii_lowercase();
    Some(match unit.as_str() {
        "px" => Length::Px(round_milli(i64::from(value))),
        "em" => Length::Px(round_milli(i64::from(value) * i64::from(em_px))),
        "rem" => Length::Px(round_milli(i64::from(value) * 16)),
        "%" => Length::Percent(value),
        "" if value == 0 => Length::Px(0),
        _ => return None,
    })
}

/// A `calc()` operand in thousandths: pixels, percent, and whether it is a
/// plain number (the only thing `*` and `/` accept on one side).
#[derive(Clone, Copy)]
struct Term {
    px: i64,
    percent: i64,
    number: Option<i64>,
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

fn calc_value(text: &mut &str, em_px: i32, depth: u8) -> Option<Term> {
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
    let (value, unit) = parse_number(&text[..end])?;
    *text = &text[end..];
    let value = i64::from(value);
    let (mut px, mut percent, mut number) = (0, 0, None);
    match unit.to_ascii_lowercase().as_str() {
        "px" => px = value,
        "em" => px = value.saturating_mul(i64::from(em_px)),
        "rem" => px = value.saturating_mul(16),
        "%" => percent = value,
        "" => number = Some(value),
        _ => return None,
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
fn find_math(lower: &str, at: usize) -> Option<usize> {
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

/// Rewrites every `calc(…)` in `value` as one space-free token that
/// [`parse_length`] reads, so shorthands keep splitting on whitespace.
/// `None` if any of them is invalid.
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

fn expand_calc(value: &str, em_px: i32) -> Option<String> {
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
            out.push_str(&format!("{}", round_milli(n)));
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

// ---------------------------------------------------------------------------
// Stylesheets and selectors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Compound {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    /// The `:root` pseudo-class (the document's `<html>` element).
    pub root: bool,
    /// `[name]`, `[name^=value]`…
    pub attributes: Vec<AttributeSelector>,
    pub pseudos: Vec<PseudoClass>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeSelector {
    name: String,
    /// The operator's first character (`=` for plain equality) and value.
    test: Option<(u8, String)>,
    ignore_case: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoClass {
    /// `:is()` and, when `weightless`, `:where()`.
    Is {
        any: Vec<Selector>,
        weightless: bool,
    },
    Not(Vec<Selector>),
    /// Relative selectors: how the match relates to this element.
    Has(Vec<(Combinator, Selector)>),
    /// `an+b`, counted from the end, only among the same tag.
    Nth {
        a: i32,
        b: i32,
        from_end: bool,
        of_type: bool,
    },
    Empty,
    State(State),
}

/// Pseudo-classes about what an element is or how it is being used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Link,
    Checked,
    Disabled,
    Enabled,
    Required,
    Optional,
    PlaceholderShown,
    /// Holds for every element (`:defined`, `:valid`).
    Always,
    // shortcut: no pointer, focus or history state reaches the cascade, so
    // `:hover`, `:focus`, `:visited`… never match; pass it in to support them.
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    /// `a + b`: the element right after.
    Next,
    /// `a ~ b`: any later sibling.
    Later,
}

/// A complex selector: `parts[0]` is the rightmost compound; `parts[i]`
/// relates to `parts[i - 1]` through `parts[i].0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    pub parts: Vec<(Combinator, Compound)>,
    /// `::before` (`Some(false)`) or `::after` (`Some(true)`).
    pub pseudo: Option<bool>,
}

/// (ids, classes, types), compared lexicographically.
pub type Specificity = (u32, u32, u32);

impl Selector {
    pub fn specificity(&self) -> Specificity {
        let mut s = (0, 0, 0);
        for (_, c) in &self.parts {
            s.0 += u32::from(c.id.is_some());
            s.1 += (c.classes.len() + c.attributes.len()) as u32 + u32::from(c.root);
            s.2 += u32::from(c.tag.is_some());
            for pseudo in &c.pseudos {
                // `:is()`, `:not()` and `:has()` weigh as their heaviest argument.
                let inner = match pseudo {
                    PseudoClass::Is {
                        weightless: true, ..
                    } => Some((0, 0, 0)),
                    PseudoClass::Is { any: list, .. } | PseudoClass::Not(list) => {
                        list.iter().map(Selector::specificity).max()
                    }
                    PseudoClass::Has(list) => list.iter().map(|(_, s)| s.specificity()).max(),
                    PseudoClass::Nth { .. } | PseudoClass::Empty | PseudoClass::State(_) => {
                        Some((0, 1, 0))
                    }
                };
                let (i, c, t) = inner.unwrap_or_default();
                s = (s.0 + i, s.1 + c, s.2 + t);
            }
        }
        s
    }

    pub fn matches(&self, doc: &Document, node: NodeId) -> bool {
        self.match_from(doc, node, 0)
    }

    fn match_from(&self, doc: &Document, node: NodeId, index: usize) -> bool {
        let Some((_, compound)) = self.parts.get(index) else {
            return true;
        };
        let Some(element) = doc.element(node) else {
            return false;
        };
        if !compound_matches(compound, doc, node, element) {
            return false;
        }
        let Some((combinator, _)) = self.parts.get(index + 1) else {
            return true;
        };
        let combinator = *combinator;
        let step = |n: NodeId| match combinator {
            Combinator::Descendant | Combinator::Child => doc.parent(n),
            Combinator::Next | Combinator::Later => previous_element(doc, n),
        };
        let mut other = step(node);
        while let Some(a) = other {
            if doc.element(a).is_none() {
                return false;
            }
            if self.match_from(doc, a, index + 1) {
                return true;
            }
            if matches!(combinator, Combinator::Child | Combinator::Next) {
                return false;
            }
            other = step(a);
        }
        false
    }
}

fn previous_element(doc: &Document, node: NodeId) -> Option<NodeId> {
    let siblings = doc.children(doc.parent(node)?);
    let at = siblings.iter().position(|&s| s == node)?;
    siblings[..at]
        .iter()
        .rev()
        .copied()
        .find(|&s| doc.element(s).is_some())
}

/// Most elements one `:has()` looks at.
const MAX_HAS_VISITS: usize = 256;

fn has_matches(doc: &Document, anchor: NodeId, how: Combinator, selector: &Selector) -> bool {
    let siblings = || {
        let all = doc.parent(anchor).map_or(&[][..], |p| doc.children(p));
        let at = all
            .iter()
            .position(|&s| s == anchor)
            .map_or(all.len(), |i| i + 1);
        all[at..]
            .iter()
            .copied()
            .filter(|&s| doc.element(s).is_some())
    };
    // shortcut: the argument's own combinators may reach above `anchor`.
    match how {
        Combinator::Child => doc
            .children(anchor)
            .iter()
            .take(MAX_HAS_VISITS)
            .any(|&c| selector.matches(doc, c)),
        Combinator::Next => siblings().take(1).any(|c| selector.matches(doc, c)),
        Combinator::Later => siblings()
            .take(MAX_HAS_VISITS)
            .any(|c| selector.matches(doc, c)),
        Combinator::Descendant => {
            let mut stack = doc.children(anchor).to_vec();
            for _ in 0..MAX_HAS_VISITS {
                let Some(c) = stack.pop() else { break };
                if selector.matches(doc, c) {
                    return true;
                }
                stack.extend_from_slice(doc.children(c));
            }
            false
        }
    }
}

fn state_matches(state: State, e: &ElementData) -> bool {
    let has = |name| e.attr(name).is_some();
    let control = matches!(
        e.tag.as_str(),
        "input" | "button" | "select" | "textarea" | "option" | "optgroup" | "fieldset"
    );
    let entry = matches!(e.tag.as_str(), "input" | "select" | "textarea");
    match state {
        State::Link => matches!(e.tag.as_str(), "a" | "area") && has("href"),
        State::Checked => {
            (e.tag == "input" && has("checked")) || (e.tag == "option" && has("selected"))
        }
        State::Disabled => control && has("disabled"),
        State::Enabled => control && !has("disabled"),
        State::Required => entry && has("required"),
        State::Optional => entry && !has("required"),
        State::PlaceholderShown => has("placeholder") && e.attr("value").is_none_or(str::is_empty),
        State::Always => true,
        State::Never => false,
    }
}

fn compound_matches(c: &Compound, doc: &Document, node: NodeId, e: &ElementData) -> bool {
    c.tag
        .as_ref()
        .is_none_or(|t| t.eq_ignore_ascii_case(&e.tag))
        && c.id.as_ref().is_none_or(|id| e.id() == Some(id.as_str()))
        && c.classes.iter().all(|class| e.has_class(class))
        && (!c.root || e.tag == "html")
        && c.attributes.iter().all(|a| attribute_matches(a, e))
        && c.pseudos.iter().all(|p| match p {
            PseudoClass::Is { any, .. } => any.iter().any(|s| s.matches(doc, node)),
            PseudoClass::Not(list) => !list.iter().any(|s| s.matches(doc, node)),
            PseudoClass::Has(list) => list.iter().any(|(how, s)| has_matches(doc, node, *how, s)),
            PseudoClass::State(state) => state_matches(*state, e),
            PseudoClass::Empty => doc.children(node).iter().all(|&c| {
                doc.element(c).is_none()
                    && !matches!(&doc.node(c).kind, iron_dom::NodeKind::Text(t) if !t.is_empty())
            }),
            &PseudoClass::Nth {
                a,
                b,
                from_end,
                of_type,
            } => {
                let all = doc.parent(node).map_or(&[][..], |p| doc.children(p));
                let counted = |&&s: &&NodeId| {
                    doc.element(s)
                        .is_some_and(|other| !of_type || other.tag == e.tag)
                };
                let index = if from_end {
                    all.iter().rev().filter(counted).position(|&s| s == node)
                } else {
                    all.iter().filter(counted).position(|&s| s == node)
                };
                index.is_some_and(|i| {
                    let delta = i64::from(i as u32) + 1 - i64::from(b);
                    if a == 0 {
                        delta == 0
                    } else {
                        delta % i64::from(a) == 0 && delta / i64::from(a) >= 0
                    }
                })
            }
        })
}

fn attribute_matches(a: &AttributeSelector, e: &ElementData) -> bool {
    // SVG names have capitals and selectors came in lower case.
    let mut named = e.attributes.iter();
    let named = named.find(|other| other.name.eq_ignore_ascii_case(&a.name));
    let Some(actual) = named.map(|other| other.value.as_str()) else {
        return false;
    };
    let Some((operator, wanted)) = &a.test else {
        return true;
    };
    let fold = |s: &str| {
        if a.ignore_case {
            s.to_ascii_lowercase()
        } else {
            String::from(s)
        }
    };
    let (actual, wanted) = (fold(actual), fold(wanted));
    let w = wanted.as_str();
    match operator {
        b'=' => actual == w,
        b'~' => actual.split_ascii_whitespace().any(|word| word == w),
        b'|' => actual
            .strip_prefix(w)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-')),
        _ if w.is_empty() => false,
        b'^' => actual.starts_with(w),
        b'$' => actual.ends_with(w),
        _ => actual.contains(w),
    }
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii()
}

/// Selector arguments nested deeper than this are rejected.
const MAX_SELECTOR_DEPTH: u8 = 4;

/// The inside of the bracket that `text` starts with, and what follows.
fn bracketed(text: &str) -> Option<(&str, &str)> {
    let (mut depth, mut quote) = (0usize, None);
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some((&text[1..i], &text[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_attribute(text: &str) -> Option<AttributeSelector> {
    let (name, rest) = match text.split_once('=') {
        Some((name, value)) => (name, Some(value.trim())),
        None => (text, None),
    };
    let mut name = name.trim();
    let mut operator = b'=';
    if rest.is_some()
        && let Some(last @ (b'~' | b'|' | b'^' | b'$' | b'*')) = name.bytes().last()
    {
        operator = last;
        name = name[..name.len() - 1].trim_end();
    }
    let mut ignore_case = false;
    let test = rest.map(|mut value| {
        if value.ends_with(" i") || value.ends_with(" I") {
            ignore_case = true;
            value = value[..value.len() - 2].trim_end();
        }
        (
            operator,
            String::from(value.trim_matches(|c| c == '"' || c == '\'')),
        )
    });
    (!name.is_empty()).then(|| AttributeSelector {
        name: name.to_ascii_lowercase(),
        test,
        ignore_case,
    })
}

/// `odd`, `even`, `5`, `-n+3`, `2n + 1`.
fn parse_nth(text: &str) -> Option<(i32, i32)> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match text.as_str() {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    let Some((a, b)) = text.split_once('n') else {
        return Some((0, text.parse().ok()?));
    };
    let a = match a {
        "" | "+" => 1,
        "-" => -1,
        a => a.parse().ok()?,
    };
    let b = if b.is_empty() { 0 } else { b.parse().ok()? };
    Some((a, b))
}

fn parse_pseudo(name: &str, argument: Option<&str>, depth: u8) -> Option<PseudoClass> {
    let nth = |a, b, from_end, of_type| PseudoClass::Nth {
        a,
        b,
        from_end,
        of_type,
    };
    let name = name.to_ascii_lowercase();
    let Some(argument) = argument else {
        return Some(match name.as_str() {
            "first-child" => nth(0, 1, false, false),
            "last-child" => nth(0, 1, true, false),
            "first-of-type" => nth(0, 1, false, true),
            "last-of-type" => nth(0, 1, true, true),
            "empty" => PseudoClass::Empty,
            "only-child" | "only-of-type" => {
                let of_type = name == "only-of-type";
                // Not (a sibling before or after): both ends at once.
                let ends = [false, true].map(|end| Selector {
                    parts: alloc::vec![(
                        Combinator::Descendant,
                        Compound {
                            pseudos: alloc::vec![nth(0, 1, end, of_type)],
                            ..Compound::default()
                        },
                    )],
                    pseudo: None,
                });
                let not = |s: Selector| Selector {
                    parts: alloc::vec![(
                        Combinator::Descendant,
                        Compound {
                            pseudos: alloc::vec![PseudoClass::Not(alloc::vec![s])],
                            ..Compound::default()
                        },
                    )],
                    pseudo: None,
                };
                PseudoClass::Not(ends.map(not).to_vec())
            }
            "link" | "any-link" => PseudoClass::State(State::Link),
            "checked" => PseudoClass::State(State::Checked),
            "disabled" => PseudoClass::State(State::Disabled),
            "enabled" => PseudoClass::State(State::Enabled),
            "required" => PseudoClass::State(State::Required),
            "optional" => PseudoClass::State(State::Optional),
            "placeholder-shown" => PseudoClass::State(State::PlaceholderShown),
            "defined" | "valid" => PseudoClass::State(State::Always),
            "hover" | "active" | "focus" | "focus-visible" | "focus-within" | "visited"
            | "target" | "autofill" | "-webkit-autofill" | "fullscreen" | "invalid"
            | "indeterminate" | "modal" | "popover-open" | "playing" | "paused" => {
                PseudoClass::State(State::Never)
            }
            _ => return None,
        });
    };
    if let Some(kind) = name.strip_prefix("nth-") {
        let (a, b) = parse_nth(argument)?;
        return Some(match kind {
            "child" => nth(a, b, false, false),
            "last-child" => nth(a, b, true, false),
            "of-type" => nth(a, b, false, true),
            "last-of-type" => nth(a, b, true, true),
            _ => return None,
        });
    }
    if depth >= MAX_SELECTOR_DEPTH {
        return None;
    }
    let list = split_outside(argument, |c| c == ',');
    if list.is_empty() || list.len() > 32 {
        return None;
    }
    let parse = |text: &str| parse_complex(text, depth + 1);
    Some(match name.as_str() {
        "is" | "where" => PseudoClass::Is {
            // Forgiving: unsupported entries are dropped, not fatal.
            any: list.iter().filter_map(|s| parse(s)).collect(),
            weightless: name == "where",
        },
        "not" => PseudoClass::Not(list.iter().map(|s| parse(s)).collect::<Option<_>>()?),
        "has" if !argument.contains(":has(") => PseudoClass::Has(
            list.iter()
                .map(|text| {
                    let (how, rest) = match text.chars().next()? {
                        '>' => (Combinator::Child, &text[1..]),
                        '+' => (Combinator::Next, &text[1..]),
                        '~' => (Combinator::Later, &text[1..]),
                        _ => (Combinator::Descendant, *text),
                    };
                    Some((how, parse(rest)?))
                })
                .collect::<Option<_>>()?,
        ),
        _ => return None,
    })
}

fn parse_compound(text: &str, depth: u8) -> Option<Compound> {
    let mut c = Compound::default();
    let mut rest = text;
    let ident = |t: &str| t.find(|ch: char| !is_ident_char(ch)).unwrap_or(t.len());
    if let Some(r) = rest.strip_prefix('*') {
        rest = r;
    } else {
        let end = ident(rest);
        if end > 0 {
            c.tag = Some(rest[..end].to_ascii_lowercase());
            rest = &rest[end..];
        }
    }
    while let Some(kind) = rest.chars().next() {
        if kind == '[' {
            let (inside, tail) = bracketed(rest)?;
            c.attributes.push(parse_attribute(inside)?);
            rest = tail;
            continue;
        }
        let body = &rest[kind.len_utf8()..];
        let end = ident(body);
        if end == 0 {
            return None;
        }
        let name = String::from(&body[..end]);
        rest = &body[end..];
        match kind {
            '.' => c.classes.push(name),
            '#' if c.id.is_none() => c.id = Some(name),
            ':' if name.eq_ignore_ascii_case("root") => c.root = true,
            ':' => {
                let argument = if rest.starts_with('(') {
                    let (inside, tail) = bracketed(rest)?;
                    rest = tail;
                    Some(inside)
                } else {
                    None
                };
                c.pseudos.push(parse_pseudo(&name, argument, depth)?);
            }
            _ => return None,
        }
    }
    Some(c)
}

/// A comma-separated list; `None` when any of it is invalid.
pub fn parse_selector_list(text: &str) -> Option<Vec<Selector>> {
    split_outside(text, |c| c == ',')
        .into_iter()
        .map(parse_selector)
        .collect()
}

pub fn parse_selector(text: &str) -> Option<Selector> {
    let mut text = String::from(text.trim());
    let mut pseudo = None;
    for (name, after) in [("before", false), ("after", true)] {
        let cut = text.len().saturating_sub(name.len());
        if text
            .get(cut..)
            .is_some_and(|t| t.eq_ignore_ascii_case(name))
            && text[..cut].ends_with(':')
        {
            text.truncate(cut - 1);
            if text.ends_with(':') {
                text.pop();
            }
            if text.is_empty() || text.ends_with([' ', '>']) {
                text.push('*');
            }
            pseudo = Some(after);
            break;
        }
    }
    let mut selector = parse_complex(&text, 0)?;
    selector.pseudo = pseudo;
    Some(selector)
}

fn parse_complex(text: &str, depth: u8) -> Option<Selector> {
    // Set the combinators apart, leaving brackets and parentheses alone.
    let mut spaced = String::with_capacity(text.len());
    let mut nested = 0usize;
    for c in text.chars() {
        match c {
            '(' | '[' => nested += 1,
            ')' | ']' => nested = nested.saturating_sub(1),
            _ => {}
        }
        if nested == 0 && matches!(c, '>' | '+' | '~') {
            spaced.extend([' ', c, ' ']);
        } else {
            spaced.push(c);
        }
    }
    let mut parts: Vec<(Combinator, Compound)> = Vec::new();
    let mut pending = Combinator::Descendant;
    for word in split_outside(&spaced, |c| c.is_ascii_whitespace()) {
        let combinator = match word {
            ">" => Some(Combinator::Child),
            "+" => Some(Combinator::Next),
            "~" => Some(Combinator::Later),
            _ => None,
        };
        if let Some(combinator) = combinator {
            if parts.is_empty() || pending != Combinator::Descendant {
                return None;
            }
            pending = combinator;
            continue;
        }
        parts.push((pending, parse_compound(word, depth)?));
        pending = Combinator::Descendant;
    }
    if parts.is_empty() || pending != Combinator::Descendant {
        return None;
    }
    // Stored rightmost first. `parts[i]` (left to right) carries the
    // combinator linking it to its left neighbour; after reversal entry `k`
    // must carry the link between itself and entry `k - 1` (to its right).
    let n = parts.len();
    let out = (0..n)
        .map(|k| {
            let combinator = if k == 0 {
                Combinator::Descendant
            } else {
                parts[n - k].0
            };
            (combinator, parts[n - 1 - k].1.clone())
        })
        .collect();
    Some(Selector {
        parts: out,
        pseudo: None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    /// Lower-case property name.
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
    /// Position of its `@layer`; `u32::MAX` outside any layer.
    pub layer: u32,
    /// `@media` conditions: a rule applies when any query matches (empty
    /// means unconditional).
    pub media: Vec<MediaQuery>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    pub keyframes: Vec<Keyframes>,
}

/// One `@media` query: its features, joined by `and` (all must hold).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MediaQuery {
    pub negated: bool,
    pub parts: Vec<MediaPart>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaPart {
    Screen,
    Print,
    MinWidth(i32),
    MaxWidth(i32),
    MinHeight(i32),
    MaxHeight(i32),
    LightScheme,
    DarkScheme,
    ReducedMotion,
    NoReducedMotion,
    ForcedColors,
    NoForcedColors,
    /// A feature this engine does not evaluate (never matches).
    Unknown,
}

impl MediaQuery {
    /// `width`/`height` are the viewport in CSS pixels.
    pub fn matches(&self, width: i32, height: i32) -> bool {
        self.matches_with(width, height, false)
    }

    /// [`MediaQuery::matches`] with the user's `prefers-reduced-motion`.
    pub fn matches_with(&self, width: i32, height: i32, reduced_motion: bool) -> bool {
        let all = self.parts.iter().all(|part| match part {
            MediaPart::ReducedMotion => reduced_motion,
            MediaPart::NoReducedMotion => !reduced_motion,
            _ => part.matches(width, height),
        });
        if self.negated { !all } else { all }
    }
}

impl MediaPart {
    fn matches(&self, width: i32, height: i32) -> bool {
        match self {
            MediaPart::Screen => true,
            MediaPart::Print => false,
            MediaPart::MinWidth(w) => width >= *w,
            MediaPart::MaxWidth(w) => width <= *w,
            MediaPart::MinHeight(h) => height >= *h,
            MediaPart::MaxHeight(h) => height <= *h,
            // Light theme, animations enabled, no forced colours: IRON's
            // environment as it is today.
            MediaPart::LightScheme | MediaPart::NoReducedMotion | MediaPart::NoForcedColors => true,
            MediaPart::DarkScheme | MediaPart::ReducedMotion | MediaPart::ForcedColors => false,
            MediaPart::Unknown => false,
        }
    }
}

fn media_length(text: &str) -> Option<i32> {
    match parse_length(text.trim(), 16, false)? {
        Length::Px(px) => Some(px),
        Length::Percent(_) | Length::Calc(..) | Length::Math(_) | Length::Auto => None,
    }
}

fn parse_media_part(text: &str) -> MediaPart {
    let lower = text.trim().to_ascii_lowercase();
    match lower.as_str() {
        "screen" | "all" => MediaPart::Screen,
        "print" => MediaPart::Print,
        _ => {
            let Some(inner) = lower.strip_prefix('(').and_then(|s| s.strip_suffix(')')) else {
                return MediaPart::Unknown;
            };
            let Some((name, value)) = inner.split_once(':') else {
                return MediaPart::Unknown;
            };
            let (name, value) = (name.trim(), value.trim());
            match name {
                "min-width" => media_length(value).map_or(MediaPart::Unknown, MediaPart::MinWidth),
                "max-width" => media_length(value).map_or(MediaPart::Unknown, MediaPart::MaxWidth),
                "min-height" => {
                    media_length(value).map_or(MediaPart::Unknown, MediaPart::MinHeight)
                }
                "max-height" => {
                    media_length(value).map_or(MediaPart::Unknown, MediaPart::MaxHeight)
                }
                "prefers-color-scheme" => match value {
                    "light" => MediaPart::LightScheme,
                    "dark" => MediaPart::DarkScheme,
                    _ => MediaPart::Unknown,
                },
                "prefers-reduced-motion" => match value {
                    "reduce" => MediaPart::ReducedMotion,
                    "no-preference" => MediaPart::NoReducedMotion,
                    _ => MediaPart::Unknown,
                },
                "forced-colors" => match value {
                    "active" => MediaPart::ForcedColors,
                    "none" => MediaPart::NoForcedColors,
                    _ => MediaPart::Unknown,
                },
                _ => MediaPart::Unknown,
            }
        }
    }
}

/// `screen and (min-width: 756px), print` → one query per comma.
pub fn parse_media_list(text: &str) -> Vec<MediaQuery> {
    let lower = text.to_ascii_lowercase();
    lower
        .split(',')
        .map(|query| {
            let mut query = query.trim();
            let mut negated = false;
            if let Some(rest) = query.strip_prefix("not ") {
                negated = true;
                query = rest.trim();
            }
            if let Some(rest) = query.strip_prefix("only ") {
                query = rest.trim();
            }
            let parts = if query.is_empty() {
                Vec::new()
            } else {
                query.split(" and ").map(parse_media_part).collect()
            };
            MediaQuery { negated, parts }
        })
        .collect()
}

/// Nested `@media` blocks intersect: every outer query is combined with every
/// inner one (the parts of a query are already ANDed).
fn merge_media(outer: &[MediaQuery], inner: &[MediaQuery]) -> Vec<MediaQuery> {
    if outer.is_empty() {
        return inner.to_vec();
    }
    if inner.is_empty() {
        return outer.to_vec();
    }
    let mut out = Vec::new();
    for a in outer {
        for b in inner {
            let mut parts = a.parts.clone();
            parts.extend(b.parts.iter().cloned());
            out.push(MediaQuery {
                negated: a.negated || b.negated,
                parts,
            });
        }
    }
    out
}

fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        out.push(' ');
        rest = match rest[start + 2..].find("*/") {
            Some(end) => &rest[start + 2 + end + 2..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// Index just past the `}` matching the `{` at `open`, or the text length.
fn block_end(text: &str, open: usize) -> usize {
    let mut depth = 0usize;
    for (i, b) in text.bytes().enumerate().skip(open) {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
    }
    text.len()
}

/// What is between the braces. An unterminated block runs to the end of the
/// text, whose last character may be longer than one byte.
fn block_body(text: &str, open: usize, end: usize) -> &str {
    let inner = &text[open + 1..end];
    inner.strip_suffix('}').unwrap_or(inner)
}

/// Parses a declaration block body (`a: b; c: d !important`).
pub fn parse_declarations(text: &str) -> Vec<Declaration> {
    let mut out = Vec::new();
    for item in text.split(';') {
        let Some((name, value)) = item.split_once(':') else {
            continue;
        };
        // Custom properties are case-sensitive (`--Mhs7de` ≠ `--mhs7de`).
        let raw_name = name.trim();
        let name = if raw_name.starts_with("--") {
            String::from(raw_name)
        } else {
            raw_name.to_ascii_lowercase()
        };
        let mut value = value.trim();
        let mut important = false;
        if let Some(i) = value.rfind('!')
            && value[i + 1..].trim().eq_ignore_ascii_case("important")
        {
            important = true;
            value = value[..i].trim_end();
        }
        if name.is_empty() || value.is_empty() || !name.chars().all(is_ident_char) {
            continue;
        }
        out.push(Declaration {
            name,
            value: String::from(value),
            important,
        });
    }
    out
}

/// Parses a stylesheet. Oversized input is truncated to [`MAX_SHEET`].
pub fn parse_stylesheet(text: &str) -> Stylesheet {
    let mut cut = text.len().min(MAX_SHEET);
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let text = strip_comments(&text[..cut]);
    let mut rules = Vec::new();
    let mut layers = Vec::new();
    parse_rules_into(&text, Vec::new(), 0, (&mut layers, u32::MAX), &mut rules);
    Stylesheet {
        rules,
        keyframes: animation::parse_keyframes(&text),
    }
}

const MAX_MEDIA_DEPTH: u8 = 8;
const MAX_MEDIA_QUERIES: usize = 64;

fn layer_index(layers: &mut Vec<String>, name: &str) -> u32 {
    let found = layers.iter().position(|l| !name.is_empty() && l == name);
    found.unwrap_or_else(|| {
        if layers.len() < 256 {
            layers.push(String::from(name));
        }
        layers.len() - 1
    }) as u32
}

/// Properties `@supports` answers yes to.
const SUPPORTED: &str = " display position width height min-width max-width \
min-height max-height margin padding border border-radius color background \
background-color background-image transform flex flex-wrap flex-direction \
grid grid-template-columns grid-template-areas gap box-shadow opacity \
z-index overflow order box-sizing align-items justify-content font-size font-weight ";

fn supports(condition: &str, depth: u8) -> bool {
    let condition = condition.trim();
    if depth > 8 {
        return false;
    }
    let lower = condition.to_ascii_lowercase();
    if let Some(inner) = lower.strip_prefix("not ") {
        return !supports(inner, depth + 1);
    }
    if let Some(selector) = call(condition, "selector") {
        return parse_selector(selector).is_some();
    }
    let words = split_outside(&lower, |c| c.is_ascii_whitespace());
    for (joiner, all) in [("or", false), ("and", true)] {
        if words.contains(&joiner) {
            let mut terms = words
                .iter()
                .filter(|w| **w != joiner)
                .map(|w| supports(w, depth + 1));
            return if all {
                terms.all(|t| t)
            } else {
                terms.any(|t| t)
            };
        }
    }
    let Some((inside, "")) = bracketed(condition) else {
        return false;
    };
    match inside.split_once(':') {
        Some((name, _)) if !inside.trim_start().starts_with('(') => {
            let name = name.trim().to_ascii_lowercase();
            name.starts_with("--") || SUPPORTED.split(' ').any(|p| p == name)
        }
        _ => supports(inside, depth + 1),
    }
}

/// Parses rules, descending into `@media` blocks. Other at-rules are skipped.
fn parse_rules_into(
    text: &str,
    media: Vec<MediaQuery>,
    depth: u8,
    (layers, layer): (&mut Vec<String>, u32),
    rules: &mut Vec<Rule>,
) {
    let mut pos = 0;
    while pos < text.len() && rules.len() < MAX_RULES {
        let rest = &text[pos..];
        let trimmed = rest.trim_start();
        pos += rest.len() - trimmed.len();
        if trimmed.is_empty() {
            break;
        }
        let brace = trimmed.find('{');
        if trimmed.starts_with('@') {
            let semi = trimmed.find(';');
            let is_media = trimmed
                .get(..6)
                .is_some_and(|q| q.eq_ignore_ascii_case("@media"));
            if is_media
                && let Some(b) = brace
                && semi.is_none_or(|s| b < s)
            {
                let end = block_end(trimmed, b);
                let prelude = &trimmed[6..b];
                let body = block_body(trimmed, b, end);
                pos += end;
                // A block past the limits is dropped whole: neither the
                // stack nor the query product can grow without bound.
                let inner = parse_media_list(prelude);
                if depth < MAX_MEDIA_DEPTH
                    && media.len().max(1).saturating_mul(inner.len()) <= MAX_MEDIA_QUERIES
                {
                    let nested = merge_media(&media, &inner);
                    parse_rules_into(body, nested, depth + 1, (layers, layer), rules);
                }
                continue;
            }
            let head = trimmed[..brace.unwrap_or(0).min(semi.unwrap_or(trimmed.len()))].trim();
            if let Some(b) = brace
                && semi.is_none_or(|s| b < s)
            {
                let (word, rest) = head.split_once([' ', '(']).unwrap_or((head, ""));
                let target = if word.eq_ignore_ascii_case("@supports") {
                    supports(head["@supports".len()..].trim(), 0).then_some(layer)
                } else if word.eq_ignore_ascii_case("@layer") {
                    Some(layer_index(layers, rest.trim()))
                } else {
                    None
                };
                if let Some(target) = target
                    && depth < MAX_MEDIA_DEPTH
                {
                    let end = block_end(trimmed, b);
                    let body = block_body(trimmed, b, end);
                    pos += end;
                    parse_rules_into(body, media.clone(), depth + 1, (layers, target), rules);
                    continue;
                }
            }
            // `@layer a, b;` fixes the order up front.
            if let Some(s) = semi
                && brace.is_none_or(|b| s < b)
                && let Some(names) = trimmed[..s].strip_prefix("@layer ")
            {
                for name in names.split(',') {
                    layer_index(layers, name.trim());
                }
            }
            pos += match (brace, semi) {
                (Some(b), Some(s)) if s < b => s + 1,
                (Some(b), _) => block_end(trimmed, b),
                (None, Some(s)) => s + 1,
                (None, None) => trimmed.len(),
            };
            continue;
        }
        let Some(b) = brace else { break };
        let end = block_end(trimmed, b);
        let prelude = &trimmed[..b];
        let body = block_body(trimmed, b, end);
        pos += end;
        let selectors: Option<Vec<Selector>> = split_outside(prelude, |c| c == ',')
            .into_iter()
            .map(parse_selector)
            .collect();
        if let Some(selectors) = selectors {
            rules.push(Rule {
                selectors,
                declarations: parse_declarations(body),
                media: media.clone(),
                layer,
            });
        }
    }
}

/// Built-in user-agent stylesheet (written for IRON Browser).
pub const USER_AGENT_CSS: &str = "
html, body, div, p, h1, h2, h3, h4, h5, h6, ul, ol, dl, dt, dd, header, footer,
main, nav, section, article, aside, address, blockquote, figure, figcaption,
form, fieldset, hr, pre, center, details, summary, caption { display: block }
table { display: table; border-spacing: 2px }
thead, tbody, tfoot { display: table-row-group }
tr { display: table-row }
td, th { display: table-cell; padding: 1px; vertical-align: middle }
th { text-align: center }
caption { text-align: center }
li { display: list-item }
head, style, script, title, meta, link, base, template,
noscript, noembed, noframes, datalist, rp { display: none }
body { margin: 8px }
h1 { font-size: 32px; font-weight: bold; margin: 21px 0 }
h2 { font-size: 24px; font-weight: bold; margin: 20px 0 }
h3 { font-size: 18px; font-weight: bold; margin: 18px 0 }
h4 { font-weight: bold; margin: 21px 0 }
h5 { font-size: 13px; font-weight: bold; margin: 22px 0 }
h6 { font-size: 11px; font-weight: bold; margin: 25px 0 }
p, ul, ol, dl, pre, figure { margin: 16px 0 }
blockquote { margin: 16px 40px }
ul, ol { padding-left: 40px }
ul ul, ul ol, ol ul, ol ol { margin: 0 }
dd { margin-left: 40px }
b, strong, th { font-weight: bold }
a { color: #0000ee; text-decoration: underline }
u, ins { text-decoration: underline }
pre { white-space: pre }
hr { border: 1px solid #808080; margin: 8px 0 }
center { text-align: center }
iron-field, iron-button, iron-check, iron-radio { display: inline-block;
  font-size: 13px; font-weight: normal; text-decoration: none; color: #1f1f1f;
  border: 1px solid #767676; background: #ffffff; white-space: pre }
iron-field { padding: 2px 4px; border-radius: 3px; overflow: hidden; text-align: left }
iron-button { padding: 2px 8px; border-radius: 4px; background: #efefef; text-align: center }
iron-check, iron-radio { width: 13px; height: 13px; margin: 3px 4px; font-size: 11px;
  border-radius: 3px; text-align: center; color: #1a73e8; font-weight: bold }
iron-radio { border-radius: 50% }
iron-placeholder { color: #757575 }
iron-caret { color: #1a73e8 }
";

// ---------------------------------------------------------------------------
// Computed style and cascade
// ---------------------------------------------------------------------------

/// One `grid-template-columns` track: a fixed length or a flex factor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridTrack {
    pub length: Length,
    /// `1fr` → 1000; zero for `auto` and fixed tracks.
    pub fr: i32,
    /// Smallest width in pixels, from `minmax()`.
    pub min: i32,
}

impl GridTrack {
    pub const AUTO: GridTrack = GridTrack {
        length: Length::Auto,
        fr: 0,
        min: 0,
    };
}

/// `box-shadow`: one outer shadow, all lengths in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxShadow {
    pub dx: i32,
    pub dy: i32,
    pub blur: i32,
    pub spread: i32,
    pub color: Color,
}

/// `object-fit`: how a replaced element fills its content box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ObjectFit {
    /// Stretch to the box (the initial value).
    #[default]
    Fill,
    /// Keep the aspect ratio and fit inside the box.
    Contain,
    /// Keep the aspect ratio and cover the box (the overflow is cropped).
    Cover,
    /// Natural size, centred (cropped when it does not fit).
    None,
    /// `contain`, but never scaled above the natural size.
    ScaleDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    /// `inline-block` (and `inline-flex`/`inline-grid`): a block box placed
    /// in the line like a word.
    InlineBlock,
    ListItem,
    None,
    Table,
    /// `thead`, `tbody`, `tfoot`.
    TableRowGroup,
    TableRow,
    TableCell,
}

/// `vertical-align`, as far as table cells use it (`baseline` is laid out
/// as `top`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalAlign {
    Baseline,
    Top,
    Middle,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    Pre,
}

/// `position`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    /// Stays in the flow; its offsets only matter while scrolling.
    Sticky,
}

/// `justify-content` along the main axis of a flex container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Justify {
    Start,
    End,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// `align-items` / `align-self` across the main axis (`baseline` is laid
/// out as `start`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Stretch,
    Start,
    End,
    Center,
}

/// Flex container properties (`display: flex`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flex {
    /// `flex-direction: column | column-reverse`.
    pub column: bool,
    /// `row-reverse` / `column-reverse`.
    pub reverse: bool,
    /// `flex-wrap: wrap | wrap-reverse`.
    pub wrap: bool,
    pub justify: Justify,
    pub align: Align,
    /// `row-gap`, `column-gap`.
    pub gap: [Length; 2],
}

impl Flex {
    pub const INITIAL: Flex = Flex {
        column: false,
        reverse: false,
        wrap: false,
        justify: Justify::Start,
        align: Align::Stretch,
        gap: [Length::Px(0); 2],
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorderSide {
    pub width: i32,
    pub visible: bool,
    /// `None` = `currentColor`, resolved at the end of the cascade.
    pub color: Option<Color>,
}

impl BorderSide {
    /// Width used for layout and painting (0 unless a visible style is set).
    pub fn used_width(&self) -> i32 {
        if self.visible { self.width } else { 0 }
    }
}

const BORDER_NONE: BorderSide = BorderSide {
    width: 3,
    visible: false,
    color: None,
};

/// The explicit grid of a container: `grid-template-columns`, `-rows` and
/// `-areas`. Shared, because few elements have one and it is large.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridTemplate {
    /// `grid-template-columns` (up to six tracks).
    pub columns: [GridTrack; MAX_TRACKS],
    pub column_count: u8,
    /// `repeat(auto-fill | auto-fit, …)` columns: minimum width, `auto-fit`.
    pub auto_repeat: Option<(i32, bool)>,
    /// `grid-template-rows` (up to six tracks).
    pub rows: [GridTrack; MAX_TRACKS],
    pub row_count: u8,
    /// `grid-template-areas`: up to eight area names (32-bit FNV hashes,
    /// 0 means no name) and a 6×6 map of cells (index + 1 into the names,
    /// 0 means empty).
    pub area_names: [u32; MAX_AREA_NAMES],
    pub area_name_count: u8,
    pub area_cells: [[u8; MAX_AREAS]; MAX_AREAS],
    pub area_rows: u8,
    pub area_cols: u8,
}

impl GridTemplate {
    const NONE: GridTemplate = GridTemplate {
        columns: [GridTrack::AUTO; MAX_TRACKS],
        column_count: 0,
        auto_repeat: None,
        rows: [GridTrack::AUTO; MAX_TRACKS],
        row_count: 0,
        area_names: [0; MAX_AREA_NAMES],
        area_name_count: 0,
        area_cells: [[0; MAX_AREAS]; MAX_AREAS],
        area_rows: 0,
        area_cols: 0,
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputedStyle {
    pub display: Display,
    pub color: Color,
    pub background: Color,
    pub font_size: i32,
    /// `line-height` in pixels, or `auto` for `normal` (font metrics).
    pub line_height: Length,
    pub bold: bool,
    pub underline: bool,
    pub text_align: TextAlign,
    pub white_space: WhiteSpace,
    /// top, right, bottom, left.
    pub margin: [Length; 4],
    pub padding: [Length; 4],
    pub border: [BorderSide; 4],
    pub width: Length,
    pub height: Length,
    /// `object-fit` for replaced elements (`<img>`).
    pub object_fit: ObjectFit,
    /// `box-shadow` (one outer shadow; `None` when there is none).
    pub shadow: Option<BoxShadow>,
    pub gradient: Option<Gradient>,
    /// `min-width`, `min-height`; `auto` when unset.
    pub min_size: [Length; 2],
    /// `max-width`, `max-height`; `auto` means `none`.
    pub max_size: [Length; 2],
    /// Flex `order`.
    pub order: i32,
    /// `box-sizing: border-box`: sizes include padding and border.
    pub border_box: bool,
    /// `text-overflow: ellipsis`.
    pub ellipsis: bool,
    /// `url()` backgrounds, topmost first.
    pub layers: [BackgroundLayer; MAX_LAYERS],
    /// `list-style: none` (inherited).
    pub no_marker: bool,
    /// `clear`: 1 left, 2 right, 3 both.
    pub clear: u8,
    /// `border-collapse: collapse` (inherited).
    pub border_collapse: bool,
    /// Further items of comma-separated `animation` / `transition` lists.
    pub more_animations: [Timing; 2],
    pub more_transitions: [Timing; 2],
    /// The gradient is listed before the images, so it covers them.
    pub gradient_on_top: bool,
    pub animation: Timing,
    pub transition: Timing,
    /// `transform: translate()`; percentages are of the box itself.
    pub translate: [Length; 2],
    /// `transform: scale()` in thousandths.
    pub scale: [i32; 2],
    /// `display: grid`: children are placed in the columns below.
    pub grid_container: bool,
    /// Explicit grid; `None` until a `grid-template-*` property sets it.
    pub grid_template: Option<Rc<GridTemplate>>,
    /// `grid-column`/`grid-row`: 1-based start line (0: auto) and span.
    pub grid_column_start: u8,
    pub grid_column_span: u8,
    pub grid_row_start: u8,
    pub grid_row_span: u8,
    /// `grid-auto-flow: column` (items fill columns before rows).
    pub grid_flow_column: bool,
    /// `grid-area: <name>`: hash of the requested area (0: none).
    pub grid_area_name: u32,
    pub vertical_align: VerticalAlign,
    /// `border-spacing` in px (inherited; one value for both axes).
    pub border_spacing: i32,
    pub position: Position,
    /// `top`, `right`, `bottom`, `left` (for positioned boxes).
    pub offsets: [Length; 4],
    /// `z-index`: paint order for positioned boxes (`None`: auto).
    pub z_index: Option<i32>,
    /// `display: flex`: the box lays its children out as flex items.
    pub flex_container: bool,
    pub flex: Flex,
    /// `flex-grow` and `flex-shrink` in thousandths (`1` → 1000).
    pub grow: i32,
    pub shrink: i32,
    /// `flex-basis` (`auto` → use `width`/`height`).
    pub basis: Length,
    pub align_self: Option<Align>,
    /// `float: left | right` (laid out as a shrink-to-fit block).
    pub float: Option<TextAlign>,
    /// `visibility: visible` (inherited): hidden boxes keep their space
    /// but are not painted.
    pub visible: bool,
    /// `opacity` from 0 to 255 (0: the box and its contents are not painted).
    pub opacity: u8,
    /// `overflow: hidden | clip` (content past a fixed height is dropped).
    pub clips: bool,
    /// `border-radius`: top-left, top-right, bottom-right, bottom-left.
    // shortcut: corners are circular; the values after `/` are ignored.
    pub radius: [Length; 4],
    /// `object-position`; also how `object-fit` centres by default.
    pub object_position: [Length; 2],
}

/// A computed style shared between the cascade, the boxes and their text runs:
/// it is large, and layout passes it down at every nesting level.
pub type Style = Rc<ComputedStyle>;

/// `style` with some properties changed.
pub fn restyle(style: &Style, change: impl FnOnce(&mut ComputedStyle)) -> Style {
    let mut style = Rc::clone(style);
    change(Rc::make_mut(&mut style));
    style
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self::INITIAL
    }
}

impl ComputedStyle {
    pub fn grid(&self) -> &GridTemplate {
        static NONE: GridTemplate = GridTemplate::NONE;
        self.grid_template.as_deref().unwrap_or(&NONE)
    }

    pub fn grid_mut(&mut self) -> &mut GridTemplate {
        Rc::make_mut(
            self.grid_template
                .get_or_insert_with(|| Rc::new(GridTemplate::NONE)),
        )
    }

    pub const INITIAL: ComputedStyle = ComputedStyle {
        display: Display::Inline,
        color: Color::BLACK,
        background: Color::TRANSPARENT,
        font_size: 16,
        line_height: Length::Auto,
        bold: false,
        underline: false,
        text_align: TextAlign::Left,
        white_space: WhiteSpace::Normal,
        margin: [Length::Px(0); 4],
        padding: [Length::Px(0); 4],
        border: [BORDER_NONE; 4],
        width: Length::Auto,
        height: Length::Auto,
        object_fit: ObjectFit::Fill,
        shadow: None,
        gradient: None,
        min_size: [Length::Auto; 2],
        max_size: [Length::Auto; 2],
        order: 0,
        border_box: false,
        ellipsis: false,
        layers: [BackgroundLayer::NONE; MAX_LAYERS],
        no_marker: false,
        clear: 0,
        border_collapse: false,
        more_animations: [Timing::NONE; 2],
        more_transitions: [Timing::NONE; 2],
        gradient_on_top: false,
        animation: Timing::NONE,
        transition: Timing::NONE,
        translate: [Length::Px(0); 2],
        scale: [1000; 2],
        grid_container: false,
        grid_template: None,
        grid_column_start: 0,
        grid_column_span: 1,
        grid_row_start: 0,
        grid_row_span: 1,
        grid_flow_column: false,
        grid_area_name: 0,
        vertical_align: VerticalAlign::Baseline,
        border_spacing: 0,
        position: Position::Static,
        offsets: [Length::Auto; 4],
        z_index: None,
        flex_container: false,
        flex: Flex::INITIAL,
        grow: 0,
        shrink: 1000,
        basis: Length::Auto,
        align_self: None,
        float: None,
        visible: true,
        opacity: 255,
        clips: false,
        radius: [Length::Px(0); 4],
        object_position: [Length::Percent(50_000); 2],
    };

    /// `position: absolute | fixed`: taken out of the normal flow.
    pub fn out_of_flow(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed)
    }

    /// Initial values with inherited properties taken from `parent`.
    pub fn inherit_from(parent: &ComputedStyle) -> Self {
        Self {
            color: parent.color,
            font_size: parent.font_size,
            line_height: parent.line_height,
            bold: parent.bold,
            underline: parent.underline,
            text_align: parent.text_align,
            white_space: parent.white_space,
            no_marker: parent.no_marker,
            border_collapse: parent.border_collapse,
            border_spacing: parent.border_spacing,
            visible: parent.visible,
            ..Self::INITIAL
        }
    }
}

/// Expands 1–4 box values (`a`, `a b`, `a b c`, `a b c d`) to top/right/bottom/left.
fn four<T: Copy>(values: &[T]) -> Option<[T; 4]> {
    Some(match values {
        [a] => [*a; 4],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    })
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

fn border_width(word: &str, em: i32) -> Option<i32> {
    match word.to_ascii_lowercase().as_str() {
        "thin" => Some(1),
        "medium" => Some(3),
        "thick" => Some(5),
        _ => match parse_length(word, em, false)? {
            Length::Px(px) => Some(px.max(0)),
            _ => None,
        },
    }
}

fn border_style(word: &str) -> Option<bool> {
    match word.to_ascii_lowercase().as_str() {
        "none" | "hidden" => Some(false),
        "solid" | "dashed" | "dotted" | "double" | "groove" | "ridge" | "inset" | "outset" => {
            Some(true)
        }
        _ => None,
    }
}

fn flex_direction(style: &mut ComputedStyle, word: &str) {
    match word {
        "row" | "row-reverse" | "column" | "column-reverse" => {
            style.flex.column = word.starts_with("column");
            style.flex.reverse = word.ends_with("reverse");
        }
        _ => {}
    }
}

fn align(word: &str) -> Option<Align> {
    Some(match word.split_ascii_whitespace().last()? {
        "stretch" | "normal" => Align::Stretch,
        "flex-start" | "start" | "self-start" | "baseline" | "first" | "last" => Align::Start,
        "flex-end" | "end" | "self-end" => Align::End,
        "center" => Align::Center,
        _ => return None,
    })
}

/// Applies one declaration. `parent` provides `inherit` and `em` for font-size.
fn apply(style: &mut ComputedStyle, parent: &ComputedStyle, name: &str, value: &str) {
    let lower = value.to_ascii_lowercase();
    if lower == "inherit" || lower == "initial" {
        let source = if lower == "inherit" {
            parent
        } else {
            &ComputedStyle::INITIAL
        };
        copy_property(style, source, name);
        return;
    }
    let em = style.font_size;
    let words: Vec<&str> = value.split_ascii_whitespace().collect();
    match name {
        "display" => {
            let display = match lower.as_str() {
                "flex" => Display::Block,
                "block" | "grid" | "flow-root" | "table-caption" => Display::Block,
                "inline" | "contents" => Display::Inline,
                "inline-block" | "inline-flex" | "inline-grid" => Display::InlineBlock,
                "list-item" => Display::ListItem,
                "none" => Display::None,
                "table" | "inline-table" => Display::Table,
                "table-row-group" | "table-header-group" | "table-footer-group" => {
                    Display::TableRowGroup
                }
                "table-row" => Display::TableRow,
                "table-cell" => Display::TableCell,
                _ => return,
            };
            style.flex_container = lower == "flex" || lower == "inline-flex";
            style.grid_container = lower == "grid" || lower == "inline-grid";
            style.display = display;
        }
        "grid-template-columns" => {
            let (tracks, auto) = parse_grid_tracks(value, em);
            style.grid_mut().auto_repeat = auto;
            if !tracks.is_empty() {
                let count = tracks.len().min(MAX_TRACKS);
                style.grid_mut().columns = [GridTrack::AUTO; MAX_TRACKS];
                style.grid_mut().columns[..count].copy_from_slice(&tracks[..count]);
                style.grid_mut().column_count = count as u8;
            }
        }
        "grid-template-rows" => {
            let (tracks, _) = parse_grid_tracks(value, em);
            if !tracks.is_empty() {
                let count = tracks.len().min(MAX_TRACKS);
                style.grid_mut().rows = [GridTrack::AUTO; MAX_TRACKS];
                style.grid_mut().rows[..count].copy_from_slice(&tracks[..count]);
                style.grid_mut().row_count = count as u8;
            }
        }
        "grid-column" => {
            if let Some((start, span)) = parse_grid_placement(value) {
                style.grid_column_start = start;
                style.grid_column_span = span;
            }
        }
        "grid-row" => {
            if let Some((start, span)) = parse_grid_placement(value) {
                style.grid_row_start = start;
                style.grid_row_span = span;
            }
        }
        "grid-auto-flow" => {
            style.grid_flow_column = words.iter().any(|word| word.eq_ignore_ascii_case("column"));
        }
        "grid-area" => {
            if let Some(hash) = area_name(value) {
                style.grid_area_name = hash;
            } else if let Some((row, column)) = parse_grid_area(value) {
                style.grid_row_start = row.0;
                style.grid_row_span = row.1;
                style.grid_column_start = column.0;
                style.grid_column_span = column.1;
            }
        }
        "grid-template-areas" => {
            if let Some(areas) = parse_grid_areas(value) {
                style.grid_mut().area_names = areas.names;
                style.grid_mut().area_name_count = areas.count;
                style.grid_mut().area_cells = areas.cells;
                style.grid_mut().area_rows = areas.rows;
                style.grid_mut().area_cols = areas.cols;
                // The named rows and columns are part of the explicit grid.
                style.grid_mut().row_count = style.grid().row_count.max(areas.rows);
                style.grid_mut().column_count = style.grid().column_count.max(areas.cols);
            }
        }
        "color" => {
            if let Some(c) = parse_color(value) {
                style.color = c;
            }
        }
        "transform" => (style.translate, style.scale) = parse_transform(value, em),
        "background-image" | "background-size" | "background-position" | "background-repeat" => {
            background::apply_layers(style, name, value, em);
        }
        "background" if lower.contains("linear-gradient(") => {
            style.gradient = None;
            background::apply_layers(style, name, value, em);
        }
        "background" | "background-color" => {
            if name == "background" {
                style.gradient = None;
                background::apply_layers(style, name, value, em);
            }
            // Colour functions contain spaces: try them whole first.
            let function = lower
                .find("rgb")
                .and_then(|i| Some(&value[i..=i + lower[i..].find(')')?]));
            if let Some(c) = function
                .and_then(parse_color)
                .or_else(|| words.iter().find_map(|w| parse_color(w)))
            {
                style.background = c;
            } else if lower == "none" {
                style.background = Color::TRANSPARENT;
            }
        }
        "font-size" => {
            let px = match lower.as_str() {
                "xx-small" => Some(9),
                "x-small" => Some(10),
                "small" => Some(13),
                "medium" => Some(16),
                "large" => Some(18),
                "x-large" => Some(24),
                "xx-large" => Some(32),
                _ => match parse_length(value, parent.font_size, false) {
                    Some(Length::Px(px)) => Some(px),
                    Some(Length::Percent(p)) => Some(round_milli(
                        i64::from(parent.font_size) * i64::from(p) / 100,
                    )),
                    _ => None,
                },
            };
            if let Some(px) = px {
                style.font_size = px.clamp(1, 512);
            }
        }
        "line-height" => match lower.as_str() {
            "normal" => style.line_height = Length::Auto,
            _ => match parse_length(value, em, false) {
                Some(Length::Px(px)) => style.line_height = Length::Px(px.max(0)),
                Some(Length::Percent(p)) => {
                    style.line_height =
                        Length::Px((i64::from(style.font_size) * i64::from(p) / 100_000) as i32);
                }
                Some(calc @ (Length::Calc(..) | Length::Math(_))) => {
                    let px = calc.resolve(style.font_size).unwrap_or(0);
                    style.line_height = Length::Px(px.max(0));
                }
                Some(Length::Auto) | None => {
                    // A bare number multiplies the element's font size.
                    if let Some((n, "")) = parse_number(&lower) {
                        style.line_height =
                            Length::Px((i64::from(style.font_size) * i64::from(n) / 1000) as i32);
                    }
                }
            },
        },
        "box-shadow" => {
            if lower == "none" {
                style.shadow = None;
                return;
            }
            // One shadow: offsets/blur/spread in px plus a colour, which may
            // be an `rgb()`/`rgba()` function with spaces inside.
            if words.iter().any(|w| w.eq_ignore_ascii_case("inset")) {
                return;
            }
            let color = shadow_color(value);
            let mut lengths = Vec::new();
            for word in &words {
                let signed = word
                    .chars()
                    .next()
                    .is_some_and(|c| c == '-' || c.is_ascii_digit());
                if word.contains('(') || !signed {
                    continue;
                }
                if let Some(Length::Px(px)) = parse_length(word, em, false) {
                    lengths.push(px);
                }
            }
            if lengths.len() >= 2 {
                style.shadow = Some(BoxShadow {
                    dx: lengths[0],
                    dy: lengths[1],
                    blur: lengths.get(2).copied().unwrap_or(0).max(0),
                    spread: lengths.get(3).copied().unwrap_or(0),
                    color: color.unwrap_or(Color::BLACK),
                });
            }
        }
        "object-fit" => {
            style.object_fit = match lower.as_str() {
                "fill" => ObjectFit::Fill,
                "contain" => ObjectFit::Contain,
                "cover" => ObjectFit::Cover,
                "none" => ObjectFit::None,
                "scale-down" => ObjectFit::ScaleDown,
                _ => return,
            }
        }
        "font-weight" => match lower.as_str() {
            "bold" | "bolder" => style.bold = true,
            "normal" | "lighter" => style.bold = false,
            _ => {
                if let Some((n, "")) = parse_number(&lower) {
                    style.bold = n >= 600_000;
                }
            }
        },
        "text-align" => {
            style.text_align = match lower.as_str() {
                "left" | "start" | "justify" => TextAlign::Left,
                "center" => TextAlign::Center,
                "right" | "end" => TextAlign::Right,
                _ => return,
            }
        }
        "text-decoration" | "text-decoration-line" => {
            if words.iter().any(|w| w.eq_ignore_ascii_case("underline")) {
                style.underline = true;
            } else if lower == "none" {
                style.underline = false;
            }
        }
        "vertical-align" => {
            style.vertical_align = match lower.as_str() {
                "top" | "text-top" => VerticalAlign::Top,
                "middle" => VerticalAlign::Middle,
                "bottom" | "text-bottom" => VerticalAlign::Bottom,
                _ => VerticalAlign::Baseline,
            }
        }
        "position" => {
            style.position = match lower.as_str() {
                "static" => Position::Static,
                "relative" => Position::Relative,
                "sticky" => Position::Sticky,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                _ => return,
            }
        }
        "z-index" => {
            if lower == "auto" {
                style.z_index = None;
            } else if let Some((n, "")) = parse_number(&lower)
                && n % 1000 == 0
            {
                style.z_index = Some((n / 1000).clamp(-10_000, 10_000));
            }
        }
        "top" | "right" | "bottom" | "left" => {
            if let Some(l) = parse_length(value, em, true) {
                let i = SIDES.iter().position(|s| *s == name).unwrap_or(0);
                style.offsets[i] = l;
            }
        }
        "inset" => {
            let values: Option<Vec<Length>> =
                words.iter().map(|w| parse_length(w, em, true)).collect();
            if let Some(sides) = values.as_deref().and_then(four) {
                style.offsets = sides;
            }
        }
        "visibility" => {
            style.visible = match lower.as_str() {
                "visible" => true,
                "hidden" | "collapse" => false,
                _ => return,
            }
        }
        "opacity" => {
            let (n, unit) = match parse_number(&lower) {
                Some((n, "")) => (n, 1000),
                Some((n, "%")) => (n, 100_000),
                _ => return,
            };
            style.opacity = (i64::from(n.clamp(0, unit)) * 255 / i64::from(unit)) as u8;
        }
        "float" => {
            style.float = match lower.as_str() {
                "left" | "inline-start" => Some(TextAlign::Left),
                "right" | "inline-end" => Some(TextAlign::Right),
                "none" => None,
                _ => return,
            }
        }
        "flex-direction" => flex_direction(style, &lower),
        "flex-wrap" => style.flex.wrap = lower.starts_with("wrap"),
        "flex-flow" => {
            for w in &words {
                let w = w.to_ascii_lowercase();
                if w.starts_with("wrap") || w == "nowrap" {
                    style.flex.wrap = w != "nowrap";
                } else {
                    flex_direction(style, &w);
                }
            }
        }
        "justify-content" => {
            style.flex.justify = match words.last().map(|w| w.to_ascii_lowercase()).as_deref() {
                Some("flex-start" | "start" | "left" | "normal") => Justify::Start,
                Some("flex-end" | "end" | "right") => Justify::End,
                Some("center") => Justify::Center,
                Some("space-between") => Justify::SpaceBetween,
                Some("space-around") => Justify::SpaceAround,
                Some("space-evenly") => Justify::SpaceEvenly,
                _ => return,
            }
        }
        "align-items" => {
            if let Some(a) = align(&lower) {
                style.flex.align = a;
            }
        }
        "align-self" => style.align_self = if lower == "auto" { None } else { align(&lower) },
        "gap" | "grid-gap" | "row-gap" | "column-gap" | "grid-row-gap" | "grid-column-gap" => {
            let values: Option<Vec<Length>> = words
                .iter()
                .map(|w| {
                    if w.eq_ignore_ascii_case("normal") {
                        Some(Length::Px(0))
                    } else {
                        parse_length(w, em, false)
                    }
                })
                .collect();
            let Some(values) = values else { return };
            match (name, values.as_slice()) {
                ("gap" | "grid-gap", [a]) => style.flex.gap = [*a, *a],
                ("gap" | "grid-gap", [a, b]) => style.flex.gap = [*a, *b],
                ("row-gap" | "grid-row-gap", [a]) => style.flex.gap[0] = *a,
                ("column-gap" | "grid-column-gap", [a]) => style.flex.gap[1] = *a,
                _ => {}
            }
        }
        "flex-grow" | "flex-shrink" => {
            if let Some((n, "")) = parse_number(&lower)
                && n >= 0
            {
                if name == "flex-grow" {
                    style.grow = n
                } else {
                    style.shrink = n
                }
            }
        }
        "flex-basis" => {
            if lower == "content" {
                style.basis = Length::Auto;
            } else if let Some(l) = parse_length(value, em, true) {
                style.basis = l;
            }
        }
        "flex" => {
            let (grow, shrink, basis) = match lower.as_str() {
                "none" => (0, 0, Length::Auto),
                "auto" => (1000, 1000, Length::Auto),
                "initial" => (0, 1000, Length::Auto),
                _ => {
                    let mut numbers = Vec::new();
                    let mut basis = None;
                    for w in &words {
                        match parse_number(w) {
                            Some((n, "")) if basis.is_none() || numbers.len() < 2 => {
                                numbers.push(n.max(0))
                            }
                            _ => basis = Some(parse_length(w, em, true).unwrap_or(Length::Auto)),
                        }
                    }
                    match numbers.as_slice() {
                        [] => (1000, 1000, basis.unwrap_or(Length::Auto)),
                        [g] => (*g, 1000, basis.unwrap_or(Length::Px(0))),
                        [g, s, ..] => (*g, *s, basis.unwrap_or(Length::Px(0))),
                    }
                }
            };
            style.grow = grow;
            style.shrink = shrink;
            style.basis = basis;
        }
        "overflow" | "overflow-y" => {
            style.clips = matches!(
                words.first().map(|w| w.to_ascii_lowercase()).as_deref(),
                Some("hidden" | "clip")
            )
        }
        "list-style" | "list-style-type" => {
            style.no_marker = lower.split_ascii_whitespace().any(|w| w == "none");
        }
        "border-collapse" => style.border_collapse = lower == "collapse",
        "clear" => {
            style.clear = match lower.as_str() {
                "left" => 1,
                "right" => 2,
                "both" => 3,
                _ => 0,
            }
        }
        "border-spacing" => {
            if let Some(Length::Px(px)) = words.first().and_then(|w| parse_length(w, em, false)) {
                style.border_spacing = px.clamp(0, 100);
            }
        }
        "white-space" => {
            style.white_space = match lower.as_str() {
                "pre" | "pre-wrap" => WhiteSpace::Pre,
                "normal" | "nowrap" | "pre-line" => WhiteSpace::Normal,
                _ => return,
            }
        }
        "border-radius" => {
            let values: Vec<Length> = value
                .split('/')
                .next()
                .unwrap_or("")
                .split_ascii_whitespace()
                .filter_map(|w| corner_radius(w, em))
                .collect();
            style.radius = match values[..] {
                [a] => [a; 4],
                [a, b] => [a, b, a, b],
                [a, b, c] => [a, b, c, b],
                [a, b, c, d] => [a, b, c, d],
                _ => return,
            };
        }
        "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-right-radius"
        | "border-bottom-left-radius" => {
            let corner = match name {
                "border-top-left-radius" => 0,
                "border-top-right-radius" => 1,
                "border-bottom-right-radius" => 2,
                _ => 3,
            };
            let first = value.split_ascii_whitespace().next().unwrap_or("");
            if let Some(l) = corner_radius(first, em) {
                style.radius[corner] = l;
            }
        }
        "object-position" => style.object_position = parse_position(&lower, em),
        "min-width" | "min-height" | "max-width" | "max-height" => {
            let parsed = if lower == "none" {
                Some(Length::Auto)
            } else {
                parse_length(value, em, true).filter(|l| !matches!(l, Length::Px(px) if *px < 0))
            };
            if let Some(l) = parsed {
                let axis = usize::from(name.ends_with("height"));
                if name.starts_with("min") {
                    style.min_size[axis] = l;
                } else {
                    style.max_size[axis] = l;
                }
            }
        }
        "box-sizing" | "-webkit-box-sizing" | "-moz-box-sizing" => match lower.as_str() {
            "border-box" => style.border_box = true,
            "content-box" => style.border_box = false,
            _ => {}
        },
        "animation"
        | "animation-name"
        | "animation-duration"
        | "animation-delay"
        | "animation-iteration-count"
        | "animation-direction"
        | "animation-fill-mode"
        | "animation-timing-function" => {
            let [b, c] = style.more_animations;
            let mut list = [style.animation, b, c];
            animation::parse_timing(&mut list, name, &lower);
            [
                style.animation,
                style.more_animations[0],
                style.more_animations[1],
            ] = list;
        }
        "transition"
        | "transition-duration"
        | "transition-delay"
        | "transition-property"
        | "transition-timing-function" => {
            let [b, c] = style.more_transitions;
            let mut list = [style.transition, b, c];
            animation::parse_timing(&mut list, name, &lower);
            [
                style.transition,
                style.more_transitions[0],
                style.more_transitions[1],
            ] = list;
        }
        "text-overflow" => style.ellipsis = lower.starts_with("ellipsis"),
        "order" => {
            if let Ok(n) = lower.trim().parse() {
                style.order = n;
            }
        }
        "width" | "height" => {
            if let Some(l) = parse_length(value, em, true) {
                let l = match l {
                    Length::Px(px) if px < 0 => return,
                    l => l,
                };
                if name == "width" {
                    style.width = l
                } else {
                    style.height = l
                }
            }
        }
        "margin" | "padding" => {
            let allow_auto = name == "margin";
            let values: Option<Vec<Length>> = words
                .iter()
                .map(|w| parse_length(w, em, allow_auto))
                .collect();
            if let Some(sides) = values.as_deref().and_then(four) {
                if name == "margin" {
                    style.margin = sides
                } else {
                    style.padding = sides
                }
            }
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let mut side = BorderSide {
                width: 3,
                visible: false,
                color: None,
            };
            for w in &words {
                if let Some(v) = border_style(w) {
                    side.visible = v;
                } else if let Some(width) = border_width(w, em) {
                    side.width = width;
                } else if let Some(c) = parse_color(w) {
                    side.color = Some(c);
                } else {
                    return;
                }
            }
            for (i, s) in SIDES.iter().enumerate() {
                if name == "border" || name[7..] == **s {
                    style.border[i] = side;
                }
            }
        }
        "border-width" => {
            let values: Option<Vec<i32>> = words.iter().map(|w| border_width(w, em)).collect();
            if let Some(sides) = values.as_deref().and_then(four) {
                for i in 0..4 {
                    style.border[i].width = sides[i];
                }
            }
        }
        "border-style" => {
            let values: Option<Vec<bool>> = words.iter().map(|w| border_style(w)).collect();
            if let Some(sides) = values.as_deref().and_then(four) {
                for i in 0..4 {
                    style.border[i].visible = sides[i];
                }
            }
        }
        "border-color" => {
            let values: Option<Vec<Color>> = words.iter().map(|w| parse_color(w)).collect();
            if let Some(sides) = values.as_deref().and_then(four) {
                for i in 0..4 {
                    style.border[i].color = Some(sides[i]);
                }
            }
        }
        _ => {
            // Longhands: margin-top, padding-left, border-top-width…
            for (i, side) in SIDES.iter().enumerate() {
                if name.strip_prefix("margin-") == Some(side) {
                    if let Some(l) = parse_length(value, em, true) {
                        style.margin[i] = l;
                    }
                } else if name.strip_prefix("padding-") == Some(side) {
                    if let Some(l) = parse_length(value, em, false) {
                        style.padding[i] = l;
                    }
                } else if let Some(part) = name
                    .strip_prefix("border-")
                    .and_then(|r| r.strip_prefix(side))
                    .and_then(|r| r.strip_prefix('-'))
                {
                    match part {
                        "width" => {
                            if let Some(w) = border_width(value, em) {
                                style.border[i].width = w;
                            }
                        }
                        "style" => {
                            if let Some(v) = border_style(value) {
                                style.border[i].visible = v;
                            }
                        }
                        "color" => {
                            if let Some(c) = parse_color(value) {
                                style.border[i].color = Some(c);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

fn copy_property(style: &mut ComputedStyle, source: &ComputedStyle, name: &str) {
    match name {
        "display" => {
            style.display = source.display;
            style.flex_container = source.flex_container;
            style.grid_container = source.grid_container;
            style.grid_mut().columns = source.grid().columns;
            style.grid_mut().column_count = source.grid().column_count;
            style.grid_mut().auto_repeat = source.grid().auto_repeat;
            style.grid_mut().rows = source.grid().rows;
            style.grid_mut().row_count = source.grid().row_count;
            style.grid_column_start = source.grid_column_start;
            style.grid_column_span = source.grid_column_span;
            style.grid_row_start = source.grid_row_start;
            style.grid_row_span = source.grid_row_span;
        }
        "color" => style.color = source.color,
        "background" | "background-color" => {
            style.background = source.background;
            if name == "background" {
                style.gradient = source.gradient;
                style.layers = source.layers;
                style.gradient_on_top = source.gradient_on_top;
            }
        }
        "background-image" => (style.gradient, style.layers) = (source.gradient, source.layers),
        "transform" => (style.translate, style.scale) = (source.translate, source.scale),
        "font-size" => style.font_size = source.font_size,
        "line-height" => style.line_height = source.line_height,
        "font-weight" => style.bold = source.bold,
        "text-align" => style.text_align = source.text_align,
        "text-decoration" => style.underline = source.underline,
        "white-space" => style.white_space = source.white_space,
        "vertical-align" => style.vertical_align = source.vertical_align,
        "border-spacing" => style.border_spacing = source.border_spacing,
        "position" => style.position = source.position,
        "top" => style.offsets[0] = source.offsets[0],
        "right" => style.offsets[1] = source.offsets[1],
        "bottom" => style.offsets[2] = source.offsets[2],
        "left" => style.offsets[3] = source.offsets[3],
        "z-index" => style.z_index = source.z_index,
        "grid-auto-flow" => style.grid_flow_column = source.grid_flow_column,
        "grid-area" => {
            style.grid_row_start = source.grid_row_start;
            style.grid_row_span = source.grid_row_span;
            style.grid_column_start = source.grid_column_start;
            style.grid_column_span = source.grid_column_span;
            style.grid_area_name = source.grid_area_name;
        }
        "grid-template-areas" => {
            style.grid_mut().area_names = source.grid().area_names;
            style.grid_mut().area_name_count = source.grid().area_name_count;
            style.grid_mut().area_cells = source.grid().area_cells;
            style.grid_mut().area_rows = source.grid().area_rows;
            style.grid_mut().area_cols = source.grid().area_cols;
        }
        "float" => style.float = source.float,
        "visibility" => style.visible = source.visible,
        "opacity" => style.opacity = source.opacity,
        "flex-direction" | "flex-wrap" | "flex-flow" | "justify-content" | "align-items"
        | "gap" => style.flex = source.flex,
        "flex" | "flex-grow" | "flex-shrink" | "flex-basis" => {
            style.grow = source.grow;
            style.shrink = source.shrink;
            style.basis = source.basis;
        }
        "align-self" => style.align_self = source.align_self,
        "overflow" | "overflow-y" => style.clips = source.clips,
        "width" => style.width = source.width,
        "border-radius" => style.radius = source.radius,
        "object-position" => style.object_position = source.object_position,
        "height" => style.height = source.height,
        "min-width" => style.min_size[0] = source.min_size[0],
        "min-height" => style.min_size[1] = source.min_size[1],
        "max-width" => style.max_size[0] = source.max_size[0],
        "max-height" => style.max_size[1] = source.max_size[1],
        "order" => style.order = source.order,
        "box-sizing" => style.border_box = source.border_box,
        "text-overflow" => style.ellipsis = source.ellipsis,
        "margin" => style.margin = source.margin,
        "padding" => style.padding = source.padding,
        "border" => style.border = source.border,
        _ => {}
    }
}

/// Computed styles for every element; `None` for non-elements.
#[derive(Debug, Clone)]
pub struct StyleMap {
    styles: Vec<Option<Style>>,
    /// Generated `::before` / `::after` boxes by (node, is after).
    pseudo: BTreeMap<(usize, bool), (Style, String)>,
    urls: BTreeMap<u32, String>,
    /// Custom properties in force at each node.
    custom: Vec<Rc<Vec<(String, String)>>>,
}

impl StyleMap {
    /// The value of the custom property `name` (`--x`) at `node`.
    pub fn custom_property(&self, node: NodeId, name: &str) -> Option<&str> {
        custom_value(self.custom.get(node.0)?, name)
    }

    /// Background images to load: the key that styles carry, and the address.
    pub fn image_urls(&self) -> impl Iterator<Item = (u32, &str)> {
        self.urls.iter().map(|(&key, url)| (key, url.as_str()))
    }

    /// One node's style, for applying an animation frame.
    pub fn get_mut(&mut self, node: NodeId) -> Option<&mut ComputedStyle> {
        self.styles
            .get_mut(node.0)
            .and_then(Option::as_mut)
            .map(Rc::make_mut)
    }

    /// Style and text of `node`'s `::after` (`after`) or `::before`.
    pub fn pseudo(&self, node: NodeId, after: bool) -> Option<(&Style, &str)> {
        let (style, text) = self.pseudo.get(&(node.0, after))?;
        Some((style, text))
    }

    pub fn get(&self, node: NodeId) -> Option<&Style> {
        self.styles.get(node.0).and_then(Option::as_ref)
    }

    /// Mutable access to every computed style (used by presentation modes
    /// such as the text-mode browser, which uses one uniform font size).
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut ComputedStyle> {
        self.styles
            .iter_mut()
            .flatten()
            .chain(self.pseudo.values_mut().map(|(style, _)| style))
            .map(Rc::make_mut)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    UserAgent,
    /// Presentational HTML attributes (`bgcolor`, `width`, `align`…).
    Hint,
    Author,
    Inline,
    AuthorImportant,
    InlineImportant,
}

/// HTML length attribute (`width="80%"`, `width=120`) as CSS text.
fn html_length(value: &str) -> Option<String> {
    let v = value.trim();
    let digits = v.trim_end_matches('%').trim_end_matches("px");
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(if v.ends_with('%') {
        format!("{digits}%")
    } else {
        format!("{digits}px")
    })
}

/// The nearest `<table>` ancestor of a cell or row.
fn table_of(doc: &Document, mut node: NodeId) -> Option<&ElementData> {
    for _ in 0..4 {
        node = doc.parent(node)?;
        let e = doc.element(node)?;
        if e.tag == "table" {
            return Some(e);
        }
    }
    None
}

/// Declarations equivalent to an element's presentational attributes.
fn presentational_hints(doc: &Document, node: NodeId) -> Vec<Declaration> {
    let mut out = Vec::new();
    let Some(e) = doc.element(node) else {
        return out;
    };
    let mut push = |name: &str, value: String| {
        out.push(Declaration {
            name: String::from(name),
            value,
            important: false,
        })
    };
    let tag = e.tag.as_str();
    if let Some(c) = e.attr("bgcolor") {
        push("background-color", String::from(c));
    }
    if matches!(tag, "body" | "font")
        && let Some(c) = e.attr(if tag == "body" { "text" } else { "color" })
    {
        push("color", String::from(c));
    }
    if matches!(tag, "table" | "td" | "th" | "col" | "hr" | "img" | "iframe")
        && let Some(w) = e.attr("width").and_then(html_length)
    {
        push("width", w);
    }
    if matches!(tag, "td" | "th" | "tr" | "img")
        && let Some(h) = e.attr("height").and_then(html_length)
    {
        push("height", h);
    }
    match (tag, e.attr("align").map(str::to_ascii_lowercase).as_deref()) {
        ("table", Some("center")) => {
            push("margin-left", String::from("auto"));
            push("margin-right", String::from("auto"));
        }
        ("td" | "th" | "tr" | "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6", Some(a))
            if matches!(a, "left" | "center" | "right") =>
        {
            push("text-align", String::from(a));
        }
        _ => {}
    }
    if matches!(tag, "td" | "th" | "tr")
        && let Some(v) = e.attr("valign")
    {
        push("vertical-align", v.to_ascii_lowercase());
    }
    if tag == "table" {
        if doc.quirks {
            // Quirks mode: tables start a new text-align (like other browsers).
            push("text-align", String::from("left"));
        }
        if let Some(sp) = e.attr("cellspacing").and_then(html_length) {
            push("border-spacing", sp);
        }
        if let Some(b) = e
            .attr("border")
            .and_then(html_length)
            .filter(|b| b != "0px")
        {
            push("border", format!("{b} solid #808080"));
        }
    }
    if matches!(tag, "td" | "th")
        && let Some(table) = table_of(doc, node)
    {
        if let Some(p) = table.attr("cellpadding").and_then(html_length) {
            push("padding", p);
        }
        if table
            .attr("border")
            .and_then(html_length)
            .is_some_and(|b| b != "0px")
        {
            push("border", String::from("1px solid #808080"));
        }
    }
    out
}

/// Concatenated text of every `<style>` element, in document order, and of
/// `<link>`, where the browser puts the sheet it downloaded.
pub fn collect_author_css(doc: &Document) -> String {
    let mut css = String::new();
    for node in doc.descendants(Document::ROOT) {
        if doc
            .element(node)
            .is_some_and(|e| matches!(e.tag.as_str(), "style" | "link"))
        {
            for &child in doc.children(node) {
                if let NodeKind::Text(t) = &doc.node(child).kind {
                    css.push_str(t);
                    css.push('\n');
                }
            }
        }
    }
    css
}

/// Last definition of `--name` in cascade order wins.
fn custom_value<'a>(vars: &'a [(String, String)], name: &str) -> Option<&'a str> {
    vars.iter()
        .rev()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// Replaces every `var(--name[, fallback])` in `value`, including nested
/// ones and variables that expand to other variables.
///
/// Returns `None` when a variable is undefined and has no fallback: the
/// declaration is then invalid at computed-value time, as CSS requires.
/// Also `None` past the nesting, count or size limits, so that hostile sheets
/// (`--b: var(--a)var(--a)` repeated) cannot blow up.
fn substitute_vars(value: &str, vars: &[(String, String)], depth: u8) -> Option<String> {
    let mut out = String::from(value);
    let mut count = 0;
    while let Some(start) = out.find("var(") {
        count += 1;
        if depth > 16 || count > 64 || out.len() > MAX_VALUE {
            return None;
        }
        let mut level = 0usize;
        let end = start
            + 3
            + out[start + 3..].bytes().position(|b| {
                match b {
                    b'(' => level += 1,
                    b')' => level -= 1,
                    _ => {}
                }
                level == 0
            })?;
        let inside = &out[start + 4..end];
        let (name, fallback) = match inside.split_once(',') {
            Some((name, fallback)) => (name.trim(), Some(fallback.trim())),
            None => (inside.trim(), None),
        };
        if !name.starts_with("--") || name.len() < 3 {
            return None;
        }
        let replacement = match custom_value(vars, name) {
            Some(defined) => substitute_vars(defined, vars, depth + 1)?,
            None => substitute_vars(fallback?, vars, depth + 1)?,
        };
        out.replace_range(start..=end, &replacement);
    }
    (out.len() <= MAX_VALUE).then_some(out)
}

/// Longest value `var()` expansion may produce.
const MAX_VALUE: usize = 16 * 1024;

/// The text of a `content` value: quoted strings and `attr()`. `None` when no
/// box is generated (`none`, `normal`, or only unsupported functions).
fn parse_content(
    value: &str,
    vars: &[(String, String)],
    element: &iron_dom::ElementData,
) -> Option<String> {
    let value = substitute_vars(value, vars, 0)?;
    let mut rest = value.trim_start();
    let mut out = None::<String>;
    while let Some(first) = rest.chars().next() {
        if first == '"' || first == '\'' {
            let text = out.get_or_insert_default();
            let mut chars = rest[1..].chars();
            while let Some(c) = chars.next() {
                if c == first {
                    break;
                }
                if c != '\\' {
                    text.push(c);
                    continue;
                }
                let tail = chars.as_str();
                let hex = tail
                    .bytes()
                    .take(6)
                    .take_while(u8::is_ascii_hexdigit)
                    .count();
                if hex == 0 {
                    text.extend(chars.next());
                    continue;
                }
                let code = u32::from_str_radix(&tail[..hex], 16).unwrap_or(0);
                text.extend(char::from_u32(code));
                chars = tail[hex..]
                    .strip_prefix(' ')
                    .unwrap_or(&tail[hex..])
                    .chars();
            }
            rest = chars.as_str().trim_start();
        } else if let Some(inner) = rest.strip_prefix("attr(") {
            let (name, tail) = inner.split_once(')')?;
            out.get_or_insert_default()
                .push_str(element.attr(name.trim()).unwrap_or(""));
            rest = tail.trim_start();
        } else {
            break;
        }
    }
    out
}

/// `translate*()` and `scale*()` from a `transform` value; other functions
/// (rotate, skew, matrix) are ignored.
fn parse_transform(value: &str, em_px: i32) -> ([Length; 2], [i32; 2]) {
    let mut translate = [Length::Px(0); 2];
    let mut scale = [1000; 2];
    for function in value.split(')') {
        let Some((name, args)) = function.split_once('(') else {
            continue;
        };
        let mut args = args.split(',').map(str::trim);
        let (a, b) = (args.next().unwrap_or(""), args.next());
        let length = |t: &str| parse_length(t, em_px, false).unwrap_or(Length::Px(0));
        let factor = |t: &str| match parse_number(t) {
            Some((n, "")) => n,
            Some((n, "%")) => n / 100,
            _ => 1000,
        };
        match name.trim().to_ascii_lowercase().as_str() {
            "translate" | "translate3d" => {
                translate = [length(a), b.map_or(Length::Px(0), length)];
            }
            "translatex" => translate[0] = length(a),
            "translatey" => translate[1] = length(a),
            "scale" | "scale3d" => scale = [factor(a), factor(b.unwrap_or(a))],
            "scalex" => scale[0] = factor(a),
            "scaley" => scale[1] = factor(a),
            _ => {}
        }
    }
    (translate, scale)
}

/// Most color stops a gradient keeps.
const MAX_STOPS: usize = 8;

/// A `linear-gradient()` background.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gradient {
    /// Unit vector it points along, in thousandths (`y` grows downwards).
    pub direction: (i32, i32),
    /// Color and position (thousandths of a percent), in order.
    pub stops: [(Color, i32); MAX_STOPS],
    pub len: u8,
}

/// `sin(degrees)` in thousandths (Bhaskara's approximation, without `libm`).
fn sine(degrees: i32) -> i32 {
    let d = degrees.rem_euclid(360);
    let (d, sign) = if d > 180 { (d - 180, -1) } else { (d, 1) };
    let p = d * (180 - d);
    sign * (4000 * p / (40500 - p))
}

fn parse_gradient(value: &str) -> Option<Gradient> {
    let lower = value.to_ascii_lowercase();
    let start = lower.find("linear-gradient(")? + "linear-gradient(".len();
    let mut args = Vec::new();
    let (mut depth, mut from) = (0usize, start);
    for (i, b) in lower.bytes().enumerate().skip(start) {
        match b {
            b'(' => depth += 1,
            b')' if depth > 0 => depth -= 1,
            b',' | b')' if depth == 0 => {
                args.push(lower[from..i].trim());
                from = i + 1;
                if b == b')' {
                    break;
                }
            }
            _ => {}
        }
    }
    let first = *args.first()?;
    let degrees = if let Some(side) = first.strip_prefix("to ") {
        // shortcut: corners are 45° steps, not the box-dependent CSS angle.
        let has = |name| side.split_ascii_whitespace().any(|w| w == name);
        let x = i32::from(has("right")) - i32::from(has("left"));
        let y = i32::from(has("bottom")) - i32::from(has("top"));
        Some(match (x, y) {
            (0, -1) => 0,
            (1, -1) => 45,
            (1, 0) => 90,
            (1, 1) => 135,
            (-1, 1) => 225,
            (-1, 0) => 270,
            (-1, -1) => 315,
            _ => 180,
        })
    } else {
        match parse_number(first) {
            Some((n, "deg")) => Some(n / 1000),
            Some((n, "turn")) => Some((i64::from(n) * 360 / 1000) as i32),
            _ => None,
        }
    };
    let mut colors: Vec<(Color, Option<i32>)> = Vec::new();
    for arg in args.iter().skip(usize::from(degrees.is_some())) {
        let (color, position) = match arg.rsplit_once(char::is_whitespace) {
            Some((color, p)) if !p.ends_with(')') => (
                color.trim(),
                parse_number(p).and_then(|(n, unit)| (unit == "%").then_some(n)),
            ),
            _ => (*arg, None),
        };
        if colors.len() < MAX_STOPS {
            colors.push((parse_color(color)?, position));
        }
    }
    let n = colors.len();
    if n < 2 {
        return None;
    }
    colors[0].1.get_or_insert(0);
    colors[n - 1].1.get_or_insert(100_000);
    let mut stops = [(Color::TRANSPARENT, 0); MAX_STOPS];
    let mut last = 0;
    for i in 0..n {
        let position = colors[i].1.unwrap_or_else(|| {
            // Spread unplaced stops up to the next placed one.
            let gap = colors[i..].iter().position(|c| c.1.is_some()).unwrap_or(0);
            let next = colors[i + gap].1.unwrap_or(100_000);
            last + (next - last) / (gap as i32 + 1)
        });
        last = position.clamp(last, 100_000);
        stops[i] = (colors[i].0, last);
    }
    Some(Gradient {
        direction: {
            let a = degrees.unwrap_or(180);
            (sine(a), -sine(a.rem_euclid(360) + 90))
        },
        stops,
        len: n as u8,
    })
}

/// Rewrites viewport units (`vw`, `vmax`, `dvh`…) as pixels, so they work
/// wherever a length does, `calc()` included. The dynamic, small and large
/// viewports are the same here.
fn expand_viewport(value: &str, viewport: (i32, i32)) -> String {
    let (w, h) = viewport;
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    let mut previous = ' ';
    while let Some(c) = rest.chars().next() {
        let starts_number = (c.is_ascii_digit() || c == '.' || c == '-' || c == '+')
            && !(previous.is_alphanumeric() || previous == '#' || previous == '_');
        if starts_number && let Some((n, tail)) = parse_number(rest) {
            let unit_len = tail
                .find(|c: char| !c.is_ascii_alphabetic())
                .unwrap_or(tail.len());
            let unit = tail[..unit_len].to_ascii_lowercase();
            let unit = unit.strip_prefix(['d', 's', 'l']).unwrap_or(&unit);
            let base = match unit {
                "vw" => Some(w),
                "vh" => Some(h),
                "vmin" => Some(w.min(h)),
                "vmax" => Some(w.max(h)),
                _ => None,
            };
            let used = rest.len() - tail.len() + unit_len;
            match base {
                Some(base) => {
                    let px = round_milli(i64::from(n) * i64::from(base) / 100);
                    out.push_str(&format!("{px}px"));
                }
                None => out.push_str(&rest[..used]),
            }
            previous = rest[..used].chars().next_back().unwrap_or(' ');
            rest = &rest[used..];
            continue;
        }
        out.push(c);
        previous = c;
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Rules that apply to the viewport, bucketed by what their rightmost
/// compound requires, so that a node only tries the rules it could match.
struct RuleIndex<'a> {
    /// In cascade order: the position is the rule's order.
    rules: Vec<(Level, &'a Rule)>,
    /// Keyed by (0, id), (1, class) or (2, tag).
    buckets: BTreeMap<(u8, &'a str), Vec<usize>>,
    anything: Vec<usize>,
}

impl<'a> RuleIndex<'a> {
    fn new(
        sheets: impl Iterator<Item = (Level, &'a Stylesheet)>,
        viewport: (i32, i32),
        reduced: bool,
    ) -> Self {
        let mut index = RuleIndex {
            rules: Vec::new(),
            buckets: BTreeMap::new(),
            anything: Vec::new(),
        };
        for (level, sheet) in sheets {
            for rule in &sheet.rules {
                if !rule.media.is_empty()
                    && !rule
                        .media
                        .iter()
                        .any(|query| query.matches_with(viewport.0, viewport.1, reduced))
                {
                    continue;
                }
                let at = index.rules.len();
                index.rules.push((level, rule));
                for selector in &rule.selectors {
                    let key = selector.parts.first().and_then(|(_, c)| {
                        let id = c.id.as_deref().map(|id| (0, id));
                        let class = c.classes.first().map(|class| (1, class.as_str()));
                        id.or(class).or(c.tag.as_deref().map(|tag| (2, tag)))
                    });
                    let bucket = match key {
                        Some(key) => index.buckets.entry(key).or_default(),
                        None => &mut index.anything,
                    };
                    bucket.push(at);
                }
            }
        }
        index
    }

    /// Positions of the rules `element` could match, in order.
    fn candidates(&self, element: &ElementData) -> Vec<usize> {
        let mut out = self.anything.clone();
        let id = element.id().map(|id| (0, id));
        // SVG names have capitals; the index is in lower case.
        let tag = element.tag.to_ascii_lowercase();
        let keys = id
            .into_iter()
            .chain(element.classes().map(|class| (1, class)))
            .chain(core::iter::once((2, tag.as_str())));
        for key in keys {
            if let Some(bucket) = self.buckets.get(&key) {
                out.extend_from_slice(bucket);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

fn corner_radius(word: &str, em: i32) -> Option<Length> {
    match parse_length(word, em, false)? {
        Length::Px(px) => Some(Length::Px(px.max(0))),
        l => Some(l),
    }
}

/// `left`, `center top`, `25% 8px`… as horizontal and vertical offsets.
fn parse_position(value: &str, em: i32) -> [Length; 2] {
    let mut out = [Length::Percent(50_000); 2];
    let mut words = value.split_ascii_whitespace().take(2).collect::<Vec<_>>();
    // `top left` names the vertical side first.
    if matches!(words.first(), Some(&("top" | "bottom")))
        || matches!(words.get(1), Some(&("left" | "right")))
    {
        words.reverse();
        if words.len() == 1 {
            words.insert(0, "center");
        }
    }
    for (axis, word) in words.into_iter().enumerate() {
        out[axis] = match word {
            "left" | "top" => Length::Percent(0),
            "right" | "bottom" => Length::Percent(100_000),
            "center" => Length::Percent(50_000),
            _ => parse_length(word, em, false).unwrap_or(out[axis]),
        };
    }
    out
}

/// Applies one declaration, substituting CSS custom properties first.
fn apply_declaration(
    style: &mut ComputedStyle,
    parent: &ComputedStyle,
    vars: &[(String, String)],
    declaration: &Declaration,
    viewport: (i32, i32),
    urls: &mut BTreeMap<u32, String>,
) {
    let mut value = Cow::Borrowed(declaration.value.as_str());
    if value.contains("var(") {
        match substitute_vars(&value, vars, 0) {
            Some(v) => value = Cow::Owned(v),
            None => return,
        }
    }
    let lower = value.to_ascii_lowercase();
    if ["vw", "vh", "vmin", "vmax"]
        .iter()
        .any(|u| lower.contains(u))
        && !lower.contains("url(")
    {
        value = Cow::Owned(expand_viewport(&value, viewport));
    }
    if find_math(&lower, 0).is_some() {
        // In `font-size`, `em` is the parent's.
        let em = if declaration.name == "font-size" {
            parent.font_size
        } else {
            style.font_size
        };
        match expand_calc(&value, em) {
            Some(v) => value = Cow::Owned(v),
            None => return,
        }
    }
    if declaration.name.starts_with("background") && value.contains('(') {
        background::collect_urls(&value, urls);
    }
    apply(style, parent, &declaration.name, &value);
}

/// Runs the cascade over `doc` with the user-agent sheet and `author` sheets.
///
/// `@media` queries are evaluated for a 1024×768 viewport; callers that know
/// their real viewport should use [`cascade_with`].
pub fn cascade(doc: &Document, user_agent: &Stylesheet, author: &[Stylesheet]) -> StyleMap {
    cascade_with(doc, user_agent, author, 1024, 768)
}

/// [`cascade`] with `width`×`height` as the viewport for `@media` queries.
pub fn cascade_with(
    doc: &Document,
    user_agent: &Stylesheet,
    author: &[Stylesheet],
    width: i32,
    height: i32,
) -> StyleMap {
    cascade_motion(doc, user_agent, author, width, height, false)
}

/// [`cascade_with`], telling `@media (prefers-reduced-motion)` the same flag
/// that [`animate`] takes.
pub fn cascade_motion(
    doc: &Document,
    user_agent: &Stylesheet,
    author: &[Stylesheet],
    width: i32,
    height: i32,
    reduced_motion: bool,
) -> StyleMap {
    let mut styles: Vec<Option<Style>> = alloc::vec![None; doc.len()];
    // Inherited custom properties per node, in cascade order (later wins).
    // Shared with the parent unless a node defines properties of its own.
    let mut custom: Vec<Rc<Vec<(String, String)>>> = alloc::vec![Rc::default(); doc.len()];
    let sheets = core::iter::once((Level::UserAgent, user_agent))
        .chain(author.iter().map(|s| (Level::Author, s)));
    let index = RuleIndex::new(sheets, (width, height), reduced_motion);
    let mut pseudo = BTreeMap::new();
    let mut urls = BTreeMap::new();
    for node in doc.descendants(Document::ROOT) {
        let Some(element) = doc.element(node) else {
            continue;
        };
        let parent = doc
            .parent(node)
            .and_then(|p| styles[p.0].clone())
            .unwrap_or_default();
        // (level, specificity, order) → declaration.
        let mut matched: Vec<((Level, u32, Specificity, usize), &Declaration)> = Vec::new();
        let mut generated: [Vec<((Level, u32, Specificity, usize), &Declaration)>; 2] =
            [Vec::new(), Vec::new()];
        for order in index.candidates(element) {
            let (level, rule) = index.rules[order];
            for target in [None, Some(false), Some(true)] {
                let best = rule
                    .selectors
                    .iter()
                    .filter(|s| s.pseudo == target && s.matches(doc, node))
                    .map(Selector::specificity)
                    .max();
                let Some(spec) = best else { continue };
                let list = match target {
                    None => &mut matched,
                    Some(after) => &mut generated[usize::from(after)],
                };
                for d in &rule.declarations {
                    // Important declarations reverse the layer order.
                    let (lvl, layer) = if d.important && level == Level::Author {
                        (Level::AuthorImportant, u32::MAX - rule.layer)
                    } else {
                        (level, rule.layer)
                    };
                    list.push(((lvl, layer, spec, order), d));
                }
            }
        }
        let mut order = index.rules.len();
        let hints = presentational_hints(doc, node);
        for d in &hints {
            order += 1;
            matched.push(((Level::Hint, u32::MAX, (0, 0, 0), order), d));
        }
        let inline = element
            .attr("style")
            .map(parse_declarations)
            .unwrap_or_default();
        for d in &inline {
            order += 1;
            let lvl = if d.important {
                Level::InlineImportant
            } else {
                Level::Inline
            };
            matched.push(((lvl, u32::MAX, (0, 0, 0), order), d));
        }
        matched.sort_by_key(|(key, _)| *key);
        let mut vars = doc
            .parent(node)
            .and_then(|p| custom.get(p.0))
            .cloned()
            .unwrap_or_default();
        for (_, d) in matched.iter().filter(|(_, d)| d.name.starts_with("--")) {
            let vars = Rc::make_mut(&mut vars);
            let value = if d.value.contains("var(") {
                match substitute_vars(&d.value, &vars, 0) {
                    Some(value) => value,
                    None => continue,
                }
            } else {
                d.value.clone()
            };
            vars.retain(|(name, _)| *name != d.name);
            vars.push((d.name.clone(), value));
        }
        let mut style = ComputedStyle::inherit_from(&parent);
        // font-size first: em lengths in other properties depend on it.
        for (_, d) in matched
            .iter()
            .filter(|(_, d)| !d.name.starts_with("--") && d.name == "font-size")
        {
            apply_declaration(&mut style, &parent, &vars, d, (width, height), &mut urls);
        }
        for (_, d) in matched
            .iter()
            .filter(|(_, d)| !d.name.starts_with("--") && d.name != "font-size")
        {
            apply_declaration(&mut style, &parent, &vars, d, (width, height), &mut urls);
        }
        for side in &mut style.border {
            if side.color.is_none() {
                side.color = Some(style.color);
            }
        }
        for (after, mut list) in [false, true].into_iter().zip(generated) {
            list.sort_by_key(|(key, _)| *key);
            let Some(text) = list
                .iter()
                .rev()
                .find(|(_, d)| d.name == "content")
                .and_then(|(_, d)| parse_content(&d.value, &vars, element))
            else {
                continue;
            };
            let mut own = ComputedStyle::inherit_from(&style);
            list.sort_by_key(|(key, d)| (d.name != "font-size", *key));
            for (_, d) in list.iter().filter(|(_, d)| !d.name.starts_with("--")) {
                apply_declaration(&mut own, &style, &vars, d, (width, height), &mut urls);
            }
            pseudo.insert((node.0, after), (Rc::new(own), text));
        }
        styles[node.0] = Some(Rc::new(style));
        custom[node.0] = vars;
    }
    StyleMap {
        styles,
        pseudo,
        urls,
        custom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(html: &[(&str, &str, &str)]) -> (Document, Vec<NodeId>) {
        // Builds html > body > nested chain of (tag, id, class).
        let mut d = Document::new();
        let mut parent = Document::ROOT;
        let mut ids = Vec::new();
        for (tag, id, class) in html {
            let mut attrs = Vec::new();
            if !id.is_empty() {
                attrs.push(iron_dom::Attribute {
                    name: "id".into(),
                    value: (*id).into(),
                });
            }
            if !class.is_empty() {
                attrs.push(iron_dom::Attribute {
                    name: "class".into(),
                    value: (*class).into(),
                });
            }
            parent = d.append_element(parent, tag, attrs);
            ids.push(parent);
        }
        (d, ids)
    }

    #[test]
    fn parses_numbers_colors_and_lengths() {
        assert_eq!(parse_number("-1.25em"), Some((-1250, "em")));
        assert_eq!(parse_number(".5"), Some((500, "")));
        assert_eq!(parse_number("px"), None);
        assert_eq!(parse_color("#0af"), Some(Color::rgb(0, 0xaa, 0xff)));
        assert_eq!(parse_color("#102030"), Some(Color::rgb(0x10, 0x20, 0x30)));
        assert_eq!(parse_color("rgb(1, 2, 300)"), Some(Color::rgb(1, 2, 255)));
        assert_eq!(parse_color("rgba(1,2,3,0)"), Some(Color::TRANSPARENT));
        assert_eq!(parse_color("rgba(1,2,3,0.5)").map(|c| c.a), Some(128));
        assert_eq!(parse_color("rgb(1 2 3 / 25%)").map(|c| c.a), Some(64));
        assert_eq!(parse_color("Navy"), Some(Color::rgb(0, 0, 128)));
        assert_eq!(parse_color("#12"), None);
        assert_eq!(parse_length("1.5em", 20, false), Some(Length::Px(30)));
        assert_eq!(
            parse_length("50%", 16, false),
            Some(Length::Percent(50_000))
        );
        assert_eq!(Length::Percent(50_000).resolve(300), Some(150));
        assert_eq!(parse_length("auto", 16, false), None);
        assert_eq!(parse_length("12", 16, false), None);
    }

    #[test]
    fn calc_mixes_units() {
        assert_eq!(
            expand_calc("calc(10px + 2px * 3)", 16).as_deref(),
            Some("16px")
        );
        let mixed = expand_calc("calc(100% - (1em + 4px))", 16).unwrap();
        assert_eq!(
            parse_length(&mixed, 16, false),
            Some(Length::Calc(-20, 100_000, i32::MIN, i32::MAX))
        );
        assert_eq!(
            parse_length(&mixed, 16, false).unwrap().resolve(300),
            Some(280)
        );
        let capped = expand_calc("min(100%, 600px)", 16).unwrap();
        let capped = parse_length(&capped, 16, false).unwrap();
        assert_eq!(capped.resolve(800), Some(600));
        assert_eq!(capped.resolve(300), Some(300));
        assert_eq!(
            expand_calc("clamp(1px, 9px, 5px)", 16).as_deref(),
            Some("5px")
        );
        assert_eq!(expand_calc("calc(1px / 0)", 16), None);
        let deep = "calc(".repeat(100_000);
        assert_eq!(expand_calc(&deep, 16), None);
    }

    #[test]
    fn hostile_var_and_media_are_bounded() {
        let mut vars = alloc::vec![(String::from("--v0"), "x".repeat(100))];
        for i in 1..40 {
            let value = format!("var(--v{0})var(--v{0})", i - 1);
            if let Some(v) = substitute_vars(&value, &vars, 0) {
                vars.push((format!("--v{i}"), v));
            }
        }
        assert!(vars.iter().all(|(_, v)| v.len() <= MAX_VALUE));
        let sheet = "@media screen,print {".repeat(20_000) + "p { color: red }";
        assert!(parse_stylesheet(&sheet).rules.is_empty());
    }

    #[test]
    fn before_and_after_generate_content() {
        let (d, ids) = doc(&[("p", "", "")]);
        let sheet = parse_stylesheet(
            "p::before { content: '\\201C x'; color: #ff0000 } p:after { content: none }",
        );
        let map = cascade(&d, &sheet, &[]);
        let (style, text) = map.pseudo(ids[0], false).unwrap();
        assert_eq!(text, "\u{201C}x");
        assert_eq!(style.color, Color::rgb(255, 0, 0));
        assert!(map.pseudo(ids[0], true).is_none());
    }

    #[test]
    fn transform_and_gradient_parse() {
        let (translate, scale) = parse_transform("translateX(-100%) scale(1.5)", 16);
        assert_eq!(translate, [Length::Percent(-100_000), Length::Px(0)]);
        assert_eq!(scale, [1500, 1500]);
        let g = parse_gradient("linear-gradient(90deg, #000, rgb(1, 2, 3), #fff 80%)").unwrap();
        assert_eq!((g.direction, g.len), ((1000, 0), 3));
        assert_eq!(g.stops[1], (Color::rgb(1, 2, 3), 40_000));
        assert!(parse_gradient("linear-gradient(red)").is_none());
    }

    #[test]
    fn parses_selectors_and_specificity() {
        let s = parse_selector("div.box > p#a.b span").unwrap();
        assert_eq!(s.parts.len(), 3);
        assert_eq!(s.parts[0].1.tag.as_deref(), Some("span"));
        assert_eq!(s.parts[1].0, Combinator::Descendant);
        assert_eq!(s.parts[2].0, Combinator::Child);
        assert_eq!(s.specificity(), (1, 2, 3));
        assert!(parse_selector("a:bogus").is_none());
        assert!(parse_selector("a[href]").is_none());
        assert!(parse_selector("> a").is_none());
        assert_eq!(parse_selector("*").unwrap().specificity(), (0, 0, 0));
    }

    #[test]
    fn matches_descendant_and_child_combinators() {
        let (d, ids) = doc(&[("div", "", "box"), ("section", "", ""), ("p", "x", "a b")]);
        let p = ids[2];
        let sel = |s: &str| parse_selector(s).unwrap().matches(&d, p);
        assert!(sel("p") && sel(".a.b") && sel("#x") && sel("div p") && sel(".box #x"));
        assert!(sel("section > p") && sel("div > section > p"));
        assert!(!sel("div > p") && !sel("p.c") && !sel("span p"));
    }

    #[test]
    fn parses_stylesheets_skipping_at_rules_and_invalid_rules() {
        let sheet = parse_stylesheet(
            "/* c */ @import url(x.css); @media screen { p { color: red } }\n\
             h1, .t { color: blue; margin: 0 auto !important }\n\
             a:hover { color: red }\n p{color:green;;bogus}",
        );
        // @import is skipped; @media is kept with its condition.
        assert_eq!(sheet.rules.len(), 3);
        assert_eq!(sheet.rules[0].selectors.len(), 1);
        assert_eq!(
            sheet.rules[0].media,
            alloc::vec![MediaQuery {
                negated: false,
                parts: alloc::vec![MediaPart::Screen]
            }]
        );
        assert_eq!(sheet.rules[1].selectors.len(), 2);
        assert!(sheet.rules[1].media.is_empty());
        assert_eq!(
            sheet.rules[1].declarations[1],
            Declaration {
                name: "margin".into(),
                value: "0 auto".into(),
                important: true
            }
        );
        assert_eq!(sheet.rules[2].declarations.len(), 1);
    }

    #[test]
    fn cascade_orders_origin_specificity_importance_and_inherits() {
        let mut d = Document::new();
        let html = d.append_element(Document::ROOT, "html", Vec::new());
        let body = d.append_element(html, "body", Vec::new());
        let div = d.append_element(
            body,
            "div",
            alloc::vec![
                iron_dom::Attribute {
                    name: "id".into(),
                    value: "main".into()
                },
                iron_dom::Attribute {
                    name: "style".into(),
                    value: "background: #111; font-size: 2em".into()
                },
            ],
        );
        let span = d.append_element(div, "span", Vec::new());
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet(
            "#main { color: red; background: #222 !important; padding: 1em 2px }\n\
             div { color: blue; border: 2px solid } body { color: green; font-size: 10px }\n\
             span { margin-left: inherit }",
        );
        let map = cascade(&d, &ua, &[author]);
        let b = map.get(body).unwrap();
        assert_eq!(b.display, Display::Block);
        assert_eq!(b.margin, [Length::Px(8); 4]);
        let s = map.get(div).unwrap();
        assert_eq!(s.color, Color::rgb(255, 0, 0));
        assert_eq!(s.background, Color::rgb(0x22, 0x22, 0x22));
        assert_eq!(s.font_size, 20);
        assert_eq!(
            s.padding,
            [Length::Px(20), Length::Px(2), Length::Px(20), Length::Px(2)]
        );
        assert_eq!(
            s.border[0],
            BorderSide {
                width: 2,
                visible: true,
                color: Some(Color::rgb(255, 0, 0))
            }
        );
        let sp = map.get(span).unwrap();
        assert_eq!(sp.display, Display::Inline);
        assert_eq!((sp.color, sp.font_size), (Color::rgb(255, 0, 0), 20));
        assert!(sp.background.is_transparent());
        assert_eq!(sp.margin[3], Length::Px(0));
        assert!(map.get(Document::ROOT).is_none());
    }

    #[test]
    fn inline_block_and_border_radius() {
        let mut d = Document::new();
        let html = d.append_element(Document::ROOT, "html", Vec::new());
        let body = d.append_element(html, "body", Vec::new());
        let a = d.append_element(body, "a", Vec::new());
        let b = d.append_element(body, "b", Vec::new());
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet(
            "a { display: inline-block; border-radius: 8px 4px }\n\
             b { display: inline-flex; border-radius: 50% / 10% }",
        );
        let map = cascade(&d, &ua, &[author]);
        let sa = map.get(a).unwrap();
        assert_eq!(sa.display, Display::InlineBlock);
        assert_eq!(sa.radius[..2], [Length::Px(8), Length::Px(4)]);
        let sb = map.get(b).unwrap();
        assert_eq!(sb.display, Display::InlineBlock);
        assert!(sb.flex_container);
        assert_eq!(sb.radius, [Length::Percent(50_000); 4]);
        // Not inherited.
        assert_eq!(map.get(body).unwrap().radius, [Length::Px(0); 4]);
    }

    #[test]
    fn root_custom_properties_expand_through_var() {
        let mut d = Document::new();
        let html = d.append_element(Document::ROOT, "html", Vec::new());
        let body = d.append_element(html, "body", Vec::new());
        let div = d.append_element(body, "div", Vec::new());
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet(
            ":root { --base: 20px; --accent: rgb(1, 2, 3); --alias: var(--base) }\n\
             body { font-size: var(--base); color: var(--accent) }\n\
             div { font-size: var(--alias); color: var(--missing, #0a0b0c) }\n\
             p { color: var(--undefined); font-size: 9px }",
        );
        let map = cascade(&d, &ua, &[author]);
        let b = map.get(body).unwrap();
        assert_eq!(b.font_size, 20);
        assert_eq!(b.color, Color::rgb(1, 2, 3));
        let s = map.get(div).unwrap();
        assert_eq!(s.font_size, 20);
        assert_eq!(s.color, Color::rgb(0x0a, 0x0b, 0x0c));
    }

    #[test]
    fn grid_template_columns_parses_tracks_and_repeat() {
        let (d, ids) = doc(&[("html", "", ""), ("body", "", ""), ("div", "", "")]);
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet(
            "div { display: grid; grid-template-columns: 100px 1fr 2fr; gap: 10px }",
        );
        let map = cascade(&d, &ua, &[author]);
        let style = map.get(ids[2]).unwrap();
        assert!(style.grid_container);
        assert_eq!(style.grid().column_count, 3);
        assert_eq!(
            style.grid().columns[0],
            GridTrack {
                length: Length::Px(100),
                fr: 0,
                min: 0,
            }
        );
        assert_eq!(style.grid().columns[1].fr, 1000);
        assert_eq!(style.grid().columns[2].fr, 2000);
        let author =
            parse_stylesheet("div { display: grid; grid-template-columns: repeat(3, 1fr) }");
        let map = cascade(&d, &ua, &[author]);
        let style = map.get(ids[2]).unwrap();
        assert!(style.grid_container);
        assert_eq!(style.grid().column_count, 3);
        assert_eq!(style.grid().columns[2].fr, 1000);
    }

    #[test]
    fn box_shadow_parses_offsets_blur_spread_and_color() {
        let (d, ids) = doc(&[("html", "", ""), ("body", "", ""), ("div", "", "")]);
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet("div { box-shadow: 4px 6px 2px 1px rgba(1, 2, 3, 0.5) }");
        let map = cascade(&d, &ua, &[author]);
        let shadow = map.get(ids[2]).unwrap().shadow.unwrap();
        assert_eq!(
            (shadow.dx, shadow.dy, shadow.blur, shadow.spread),
            (4, 6, 2, 1)
        );
        assert_eq!(
            shadow.color,
            parse_color("rgba(1, 2, 3, 0.5)").unwrap(),
            "the colour function may contain spaces"
        );
        let author = parse_stylesheet("div { box-shadow: none }");
        let map = cascade(&d, &ua, &[author]);
        assert!(map.get(ids[2]).unwrap().shadow.is_none());
    }

    #[test]
    fn object_fit_parses_and_is_not_inherited() {
        let (d, ids) = doc(&[("html", "", ""), ("body", "", ""), ("img", "", "")]);
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet("body { object-fit: contain } img { object-fit: cover }");
        let map = cascade(&d, &ua, &[author]);
        assert_eq!(map.get(ids[2]).unwrap().object_fit, ObjectFit::Cover);
        assert_eq!(map.get(ids[1]).unwrap().object_fit, ObjectFit::Contain);
        let (d, ids) = doc(&[("html", "", ""), ("body", "", ""), ("div", "", "")]);
        let author = parse_stylesheet("body { object-fit: scale-down }");
        let map = cascade(&d, &ua, &[author]);
        assert_eq!(map.get(ids[2]).unwrap().object_fit, ObjectFit::Fill);
    }

    #[test]
    fn media_queries_match_the_viewport() {
        let mut d = Document::new();
        let html = d.append_element(Document::ROOT, "html", Vec::new());
        let body = d.append_element(html, "body", Vec::new());
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet(
            "body { color: #000000 }\n\
             @media (max-width: 600px) { body { color: #ff0000 } }\n\
             @media (min-width: 700px) and (prefers-color-scheme: light) \
             { body { font-size: 30px } }\n\
             @media print { body { font-size: 5px } }\n\
             @media (forced-colors: active) { body { font-size: 6px } }\n\
             @media (prefers-color-scheme: dark) { body { color: #00ff00 } }",
        );
        let narrow = cascade_with(&d, &ua, core::slice::from_ref(&author), 500, 400);
        let b = narrow.get(body).unwrap();
        assert_eq!(b.color, Color::rgb(255, 0, 0));
        assert_eq!(b.font_size, 16);
        let wide = cascade_with(&d, &ua, &[author], 800, 600);
        let b = wide.get(body).unwrap();
        assert_eq!(b.color, Color::rgb(0, 0, 0));
        assert_eq!(b.font_size, 30);
    }

    #[test]
    fn line_height_accepts_numbers_lengths_and_percentages() {
        let mut d = Document::new();
        let html = d.append_element(Document::ROOT, "html", Vec::new());
        let body = d.append_element(html, "body", Vec::new());
        let div = d.append_element(body, "div", Vec::new());
        let span = d.append_element(body, "span", Vec::new());
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet(
            "body { font-size: 20px; line-height: 1.5 }\n\
             div { line-height: 24px }\n\
             span { line-height: 150% }\n\
             p { line-height: normal }",
        );
        let map = cascade(&d, &ua, &[author]);
        assert_eq!(map.get(body).unwrap().line_height, Length::Px(30));
        assert_eq!(map.get(div).unwrap().line_height, Length::Px(24));
        assert_eq!(map.get(span).unwrap().line_height, Length::Px(30));
    }

    #[test]
    fn undefined_var_without_fallback_is_invalid_at_computed_value_time() {
        let mut d = Document::new();
        let html = d.append_element(Document::ROOT, "html", Vec::new());
        let body = d.append_element(html, "body", Vec::new());
        let div = d.append_element(body, "div", Vec::new());
        let ua = parse_stylesheet(USER_AGENT_CSS);
        let author = parse_stylesheet(
            "body { color: #123456; font-size: 13px }\n\
             html { color: #654321 }\n\
             div { color: var(--nope); font-size: var(--nope) }",
        );
        let map = cascade(&d, &ua, &[author]);
        assert_eq!(map.get(body).unwrap().font_size, 13);
        assert_eq!(map.get(body).unwrap().color, Color::rgb(0x12, 0x34, 0x56));
        // The declarations are dropped, so the inherited values apply.
        let s = map.get(div).unwrap();
        assert_eq!(s.font_size, 13);
        assert_eq!(s.color, Color::rgb(0x12, 0x34, 0x56));
    }

    #[test]
    fn grid_placement_parses_lines_spans_and_auto() {
        assert_eq!(parse_grid_placement("2"), Some((2, 1)));
        assert_eq!(parse_grid_placement("1 / 3"), Some((1, 2)));
        assert_eq!(parse_grid_placement("span 2"), Some((0, 2)));
        assert_eq!(parse_grid_placement("2 / span 2"), Some((2, 2)));
        assert_eq!(parse_grid_placement("auto"), Some((0, 1)));
        assert_eq!(parse_grid_placement("auto / auto"), Some((0, 1)));
        assert_eq!(parse_grid_placement(" 3 "), Some((3, 1)));
        assert_eq!(parse_grid_placement(""), None);
        assert_eq!(parse_grid_placement("foo"), None);
        assert_eq!(parse_grid_placement("1 / bar"), None);
    }

    #[test]
    fn grid_rows_and_placement_reach_the_computed_style() {
        let mut style = ComputedStyle::INITIAL;
        let parent = ComputedStyle::INITIAL;
        apply(&mut style, &parent, "display", "grid");
        apply(&mut style, &parent, "grid-template-rows", "40px 1fr");
        apply(&mut style, &parent, "grid-column", "2 / span 2");
        apply(&mut style, &parent, "grid-row", "3");
        assert!(style.grid_container);
        assert_eq!(style.grid().row_count, 2);
        assert_eq!(style.grid().rows[0].length, Length::Px(40));
        assert_eq!(style.grid().rows[1].fr, 1000);
        assert_eq!((style.grid_column_start, style.grid_column_span), (2, 2));
        assert_eq!((style.grid_row_start, style.grid_row_span), (3, 1));
    }

    #[test]
    fn grid_area_and_auto_flow_are_parsed() {
        let mut style = ComputedStyle::INITIAL;
        let parent = ComputedStyle::INITIAL;
        apply(&mut style, &parent, "grid-area", "1 / 2 / 3 / 4");
        assert_eq!((style.grid_row_start, style.grid_row_span), (1, 2));
        assert_eq!((style.grid_column_start, style.grid_column_span), (2, 2));
        apply(&mut style, &parent, "grid-auto-flow", "column");
        assert!(style.grid_flow_column);
        apply(&mut style, &parent, "grid-auto-flow", "row dense");
        assert!(!style.grid_flow_column);
    }

    #[test]
    fn grid_template_areas_map_names_to_cells() {
        let mut style = ComputedStyle::INITIAL;
        let parent = ComputedStyle::INITIAL;
        apply(
            &mut style,
            &parent,
            "grid-template-areas",
            "'head head' 'side main'",
        );
        assert_eq!((style.grid().area_rows, style.grid().area_cols), (2, 2));
        assert_eq!(style.grid().area_name_count, 3);
        assert_eq!((style.grid().row_count, style.grid().column_count), (2, 2));
        apply(&mut style, &parent, "grid-area", "main");
        assert_eq!(style.grid_area_name, area_hash("main"));
        assert_ne!(area_hash("head"), area_hash("side"));
    }

    #[test]
    fn overflow_hidden_marks_the_box_as_clipping() {
        let mut style = ComputedStyle::INITIAL;
        let parent = ComputedStyle::INITIAL;
        apply(&mut style, &parent, "overflow", "hidden");
        assert!(style.clips);
        apply(&mut style, &parent, "overflow-y", "visible");
        assert!(!style.clips);
    }

    #[test]
    fn z_index_parses_auto_and_integers() {
        let mut style = ComputedStyle::INITIAL;
        let parent = ComputedStyle::INITIAL;
        apply(&mut style, &parent, "z-index", "3");
        assert_eq!(style.z_index, Some(3));
        apply(&mut style, &parent, "z-index", "-2");
        assert_eq!(style.z_index, Some(-2));
        apply(&mut style, &parent, "z-index", "auto");
        assert_eq!(style.z_index, None);
        apply(&mut style, &parent, "z-index", "7");
        apply(&mut style, &parent, "z-index", "1.5");
        assert_eq!(style.z_index, Some(7), "a fractional value is ignored");
    }
}

#[cfg(test)]
mod unterminated_tests {
    #[test]
    fn modern_selectors_supports_and_layers() {
        let weight = |s: &str| super::parse_selector(s).unwrap().specificity();
        assert_eq!(
            weight(":where(#a) :is(.b, #c) p:nth-child(2n+1)"),
            (1, 1, 1)
        );
        assert!(super::parse_selector("a[href^='http'] + li:not(.x, .y):has(> img)").is_some());
        assert_eq!(super::parse_nth("-n + 3"), Some((-1, 3)));
        assert!(super::supports("(display: grid) and (not (foo: bar))", 0));
        let sheet =
            super::parse_stylesheet("@layer a, b; @layer b { p {} } @layer a { p {} } p {}");
        let layers: alloc::vec::Vec<u32> = sheet.rules.iter().map(|r| r.layer).collect();
        assert_eq!(layers, [1, 0, u32::MAX]);
    }

    #[test]
    fn grid_tracks_repeat_minmax_and_auto_fill() {
        let (tracks, auto) = super::parse_grid_tracks("80px repeat(2, minmax(0, 1fr))", 16);
        assert_eq!((tracks.len(), tracks[2].fr, auto), (3, 1000, None));
        let (_, auto) = super::parse_grid_tracks("repeat(auto-fit, minmax(200px, 1fr))", 16);
        assert_eq!(auto, Some((200, true)));
        assert_eq!(
            super::parse_grid_tracks("repeat(999999, 1fr)", 16).0.len(),
            12
        );
    }

    #[test]
    fn unterminated_block_ending_in_a_multibyte_character() {
        for sheet in ["a { content: 'é", "@media screen { a { b: ñ", "p{}a{€"] {
            let _ = super::parse_stylesheet(sheet);
        }
    }
    #[test]
    fn viewport_units_and_percent_folding() {
        use super::{expand_calc, expand_viewport, parse_length};
        assert_eq!(
            expand_viewport("calc(50vw - 1dvh) #1vh", (800, 600)),
            "calc(400px - 6px) #1vh"
        );
        let both = expand_calc("min(50%, 80%, 300px)", 16).unwrap();
        let both = parse_length(&both, 16, false).unwrap();
        assert_eq!(both.resolve(1000), Some(300));
        assert_eq!(both.resolve(400), Some(200));
    }
}

#[cfg(test)]
mod math_tests {
    use super::*;

    #[test]
    fn clamp_takes_percentages_in_every_argument() {
        let token = expand_calc("clamp(10%, 300px, 50%)", 16).unwrap();
        let length = parse_length(&token, 16, false).unwrap();
        assert_eq!(length.resolve(1000), Some(300));
        assert_eq!(length.resolve(400), Some(200));
        assert_eq!(length.resolve(4000), Some(400));
    }
}
