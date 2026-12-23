//! `grid-*` values.

use alloc::vec::Vec;

use crate::style::GridTrack;
use crate::syntax::{call, hash, ident, split_outside};
use crate::values::{Length, parse_length, parse_number};

fn parse_grid_track(token: &str, em: i32) -> Option<GridTrack> {
    let token = token.trim().trim_end_matches(',');
    let token = &*token.to_ascii_lowercase();
    let by_content = match token {
        "auto" => Some(Length::Auto),
        "min-content" => Some(Length::MinContent),
        "max-content" => Some(Length::MaxContent),
        _ => token
            .starts_with("fit-content")
            .then_some(Length::FitContent),
    };
    if let Some(length) = by_content {
        let limit = call(token, "fit-content").and_then(|l| parse_length(l.trim(), em, false));
        let cap = match limit {
            Some(Length::Px(px)) => px.max(0),
            _ => i32::MAX,
        };
        return Some(GridTrack {
            length,
            cap,
            ..GridTrack::AUTO
        });
    }
    if let Some(number) = token.strip_suffix("fr") {
        let (n, unit) = parse_number(number)?;
        if !unit.is_empty() {
            return None;
        }
        // `0fr` is as small as its contents allow.
        return Some(GridTrack {
            length: if n > 0 { Length::Auto } else { Length::Px(0) },
            fr: n.max(0),
            ..GridTrack::AUTO
        });
    }
    match parse_length(token, em, false) {
        Some(l @ (Length::Px(_) | Length::Percent(_))) => Some(GridTrack {
            length: l,
            fr: 0,
            min: i32::MAX,
            cap: i32::MAX,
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

/// `grid-template-columns` / `-rows`: tracks, `repeat(n, …)` and `minmax()`.
/// A `minmax()` minimum counts when it is in pixels.
/// The second value is the minimum track width of `repeat(auto-fill|auto-fit,
/// …)` and whether it is `auto-fit`; layout then decides the count.
// shortcut: auto repetition counts its first track only.
pub(crate) fn parse_grid_tracks(value: &str, em: i32) -> (Vec<GridTrack>, Option<(i32, bool)>) {
    let track = |token: &str| match call(token, "minmax") {
        Some(args) => {
            let (low, high) = args.split_once(',')?;
            let mut track = parse_grid_track(high, em).or_else(|| parse_grid_track(low, em))?;
            track.min = match parse_length(low.trim(), em, false) {
                Some(Length::Px(low)) => low.max(0),
                _ => GridTrack::AUTO.min,
            };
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
            // `min(100%, 20rem)` is 20rem wherever that fits.
            if let Some(px) = minimum
                .filter(|l| !matches!(l, Length::Percent(_)))
                .and_then(|l| l.resolve(10_000))
            {
                let track = list.first().and_then(|first| track(first));
                return (
                    track.into_iter().collect(),
                    Some((px.max(1), times == "auto-fit")),
                );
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

/// `[name]` line names as (hash, 1-based line, side): 0 is the name as written,
/// 1 and 2 are `name` for a line written `name-start` or `name-end`.
// shortcut: names inside `repeat()` are dropped.
pub(crate) fn line_names(value: &str, em: i32) -> Vec<(u32, u8, u8)> {
    let mut names = Vec::new();
    let mut at = 0;
    while let Some(open) = value[at..].find('[').map(|i| at + i) {
        let Some(close) = value[open..].find(']').map(|i| open + i) else {
            break;
        };
        let before = &value[..open];
        if before.matches('(').count() == before.matches(')').count() {
            let line = parse_grid_tracks(before, em).0.len().min(MAX_TRACKS) as u8 + 1;
            for name in value[open + 1..close].split_ascii_whitespace() {
                if names.len() >= 4 * MAX_TRACKS {
                    return names;
                }
                let name = name.to_ascii_lowercase();
                names.push((hash(&name), line, 0));
                for (side, suffix) in [(1, "-start"), (2, "-end")] {
                    if let Some(base) = name.strip_suffix(suffix) {
                        names.push((hash(base), line, side));
                    }
                }
            }
        }
        at = close + 1;
    }
    names
}

/// `grid-column` / `grid-row` that may name lines: the numeric placement and
/// the hashes of the start and end names (0 for none).
pub(crate) fn parse_named_placement(value: &str) -> Option<((u8, u8), [u32; 2])> {
    let (first, second) = match value.split_once('/') {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (value.trim(), None),
    };
    let start = area_name(first);
    // A lone name stands for both of its lines.
    let end = second.map_or(start, area_name);
    let first = if start.is_some() { "auto" } else { first };
    let second = second.filter(|_| end.is_none());
    let numbers = grid_pair(first, second)?;
    Some((numbers, [start.unwrap_or(0), end.unwrap_or(0)]))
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
pub(crate) fn parse_grid_placement(value: &str) -> Option<(u8, u8)> {
    match value.split_once('/') {
        Some((a, b)) => grid_pair(a.trim(), Some(b.trim())),
        None => grid_pair(value.trim(), None),
    }
}

/// `grid-area: <name>` (a single identifier).
pub(crate) fn area_name(value: &str) -> Option<u32> {
    let (name, rest) = ident(value.trim())?;
    let named = !name.starts_with(|c: char| c.is_ascii_digit() || c == '-')
        && !["auto", "span"]
            .iter()
            .any(|w| name.eq_ignore_ascii_case(w));
    (rest.is_empty() && named).then(|| hash(&name))
}

pub(crate) struct GridAreas {
    pub names: [u32; MAX_AREA_NAMES],
    pub count: u8,
    pub cells: [[u8; MAX_AREAS]; MAX_AREAS],
    pub rows: u8,
    pub cols: u8,
}

/// `grid-template-areas`: quoted rows of area names; `.` is an empty cell.
pub(crate) fn parse_grid_areas(value: &str) -> Option<GridAreas> {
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
            if !token.starts_with('.') {
                let hash = hash(token);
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
pub(crate) fn parse_grid_area(value: &str) -> Option<((u8, u8), (u8, u8))> {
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
