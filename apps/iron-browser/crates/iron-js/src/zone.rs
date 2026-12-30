//! Time zones: UTC, fixed offsets and the named zones below, by the rules in
//! force today.
//!
//! shortcut: a named zone has no history before its current kind of rule (no
//! local mean time, no wartime changes); needs a tz table when a page needs it.

use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicI64, Ordering};

use crate::date::{civil_from_days, days_from_civil};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    None,
    Eu,
    Us,
    Au,
    Nz,
}

/// Name, standard offset in minutes, summer time rule.
const ZONES: &[(&str, i64, Rule)] = &[
    ("UTC", 0, Rule::None),
    ("Europe/London", 0, Rule::Eu),
    ("Europe/Dublin", 0, Rule::Eu),
    ("Europe/Lisbon", 0, Rule::Eu),
    ("Atlantic/Canary", 0, Rule::Eu),
    ("Europe/Madrid", 60, Rule::Eu),
    ("Europe/Paris", 60, Rule::Eu),
    ("Europe/Berlin", 60, Rule::Eu),
    ("Europe/Rome", 60, Rule::Eu),
    ("Europe/Amsterdam", 60, Rule::Eu),
    ("Europe/Brussels", 60, Rule::Eu),
    ("Europe/Vienna", 60, Rule::Eu),
    ("Europe/Zurich", 60, Rule::Eu),
    ("Europe/Stockholm", 60, Rule::Eu),
    ("Europe/Warsaw", 60, Rule::Eu),
    ("Europe/Athens", 120, Rule::Eu),
    ("Europe/Helsinki", 120, Rule::Eu),
    ("Europe/Kyiv", 120, Rule::Eu),
    ("Europe/Moscow", 180, Rule::None),
    ("Europe/Istanbul", 180, Rule::None),
    ("Africa/Lagos", 60, Rule::None),
    ("Africa/Johannesburg", 120, Rule::None),
    ("Asia/Dubai", 240, Rule::None),
    ("Asia/Kolkata", 330, Rule::None),
    ("Asia/Calcutta", 330, Rule::None),
    ("Asia/Kathmandu", 345, Rule::None),
    ("Asia/Bangkok", 420, Rule::None),
    ("Asia/Jakarta", 420, Rule::None),
    ("Asia/Shanghai", 480, Rule::None),
    ("Asia/Hong_Kong", 480, Rule::None),
    ("Asia/Singapore", 480, Rule::None),
    ("Asia/Tokyo", 540, Rule::None),
    ("Asia/Seoul", 540, Rule::None),
    ("Australia/Perth", 480, Rule::None),
    ("Australia/Brisbane", 600, Rule::None),
    ("Australia/Adelaide", 570, Rule::Au),
    ("Australia/Sydney", 600, Rule::Au),
    ("Australia/Melbourne", 600, Rule::Au),
    ("Pacific/Auckland", 720, Rule::Nz),
    ("Pacific/Honolulu", -600, Rule::None),
    ("America/Anchorage", -540, Rule::Us),
    ("America/Los_Angeles", -480, Rule::Us),
    ("America/Vancouver", -480, Rule::Us),
    ("America/Phoenix", -420, Rule::None),
    ("America/Denver", -420, Rule::Us),
    ("America/Chicago", -360, Rule::Us),
    ("America/Mexico_City", -360, Rule::None),
    ("America/Guatemala", -360, Rule::None),
    ("America/New_York", -300, Rule::Us),
    ("America/Toronto", -300, Rule::Us),
    ("America/Bogota", -300, Rule::None),
    ("America/Lima", -300, Rule::None),
    ("America/Caracas", -240, Rule::None),
    ("America/Halifax", -240, Rule::Us),
    ("America/Sao_Paulo", -180, Rule::None),
    ("America/Argentina/Buenos_Aires", -180, Rule::None),
    ("America/Montevideo", -180, Rule::None),
];

const ALIASES: &[&str] = &["Etc/UTC", "Etc/GMT", "GMT", "Etc/UCT", "UCT", "Zulu"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Zone {
    /// A fixed offset in minutes.
    Offset(i64),
    /// A place in `ZONES`, and the alias it was asked for by.
    Named(u16, u8),
}

pub(crate) const UTC: Zone = Zone::Named(0, 0);

/// The zone of the machine: a place in `ZONES`, or an offset in minutes above
/// `OFFSETS`.
static LOCAL: AtomicI64 = AtomicI64::new(0);
const OFFSETS: i64 = 1 << 20;

/// Sets the zone of the machine by name; false when there is none like it.
pub fn set_local(name: &str) -> bool {
    let value = match find(name) {
        Some(Zone::Named(at, _)) => i64::from(at),
        Some(Zone::Offset(minutes)) => OFFSETS + minutes,
        None => return false,
    };
    LOCAL.store(value, Ordering::Relaxed);
    true
}

pub(crate) fn local() -> Zone {
    match LOCAL.load(Ordering::Relaxed) {
        at @ ..0x1_0000 => Zone::Named(at as u16, 0),
        value => Zone::Offset(value - OFFSETS),
    }
}

/// Minutes east of UTC on this machine at an instant.
pub fn local_offset(epoch_ms: i64) -> i64 {
    match LOCAL.load(Ordering::Relaxed) {
        0 => 0,
        _ => offset_at(local(), epoch_ms),
    }
}

/// `CET`, `EDT`..., or the offset where there are no letters.
pub fn abbreviation(epoch_ms: i64) -> String {
    let zone = local();
    let offset = offset_at(zone, epoch_ms);
    let Zone::Named(at, _) = zone else {
        return offset_text(offset).replace(':', "");
    };
    let (name, standard, rule) = ZONES[usize::from(at)];
    let summer = usize::from(offset != standard);
    let pair = match (name, rule, standard) {
        ("UTC", ..) => ["UTC", "UTC"],
        ("Europe/London", ..) => ["GMT", "BST"],
        ("Europe/Dublin", ..) => ["GMT", "IST"],
        (_, Rule::Eu, 0) => ["WET", "WEST"],
        (_, Rule::Eu, 60) => ["CET", "CEST"],
        (_, Rule::Eu, 120) => ["EET", "EEST"],
        ("America/Phoenix", ..) => ["MST", "MST"],
        (_, Rule::Us, -240) => ["AST", "ADT"],
        (_, Rule::Us, -300) => ["EST", "EDT"],
        (_, Rule::Us, -360) => ["CST", "CDT"],
        (_, Rule::Us, -420) => ["MST", "MDT"],
        (_, Rule::Us, -480) => ["PST", "PDT"],
        (_, Rule::Us, -540) => ["AKST", "AKDT"],
        (_, Rule::Au, 570) => ["ACST", "ACDT"],
        (_, Rule::Au, _) => ["AEST", "AEDT"],
        (_, Rule::Nz, _) => ["NZST", "NZDT"],
        ("Asia/Tokyo", ..) => ["JST", "JST"],
        ("Asia/Seoul", ..) => ["KST", "KST"],
        ("Asia/Kolkata" | "Asia/Calcutta", ..) => ["IST", "IST"],
        ("Asia/Shanghai", ..) => ["CST", "CST"],
        ("Europe/Moscow", ..) => ["MSK", "MSK"],
        _ => {
            let text = offset_text(offset).replace(':', "");
            return String::from(text.strip_suffix("00").unwrap_or(&text));
        }
    };
    String::from(pair[summer])
}

pub(crate) const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

/// `±HH`, `±HHMM` or `±HH:MM`, as minutes.
pub(crate) fn parse_offset(text: &str) -> Option<i64> {
    let sign = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = &text[1..];
    let (hours, minutes) = match rest.len() {
        2 => (rest, "00"),
        4 => (rest.get(..2)?, rest.get(2..)?),
        5 if rest.as_bytes()[2] == b':' => (rest.get(..2)?, rest.get(3..)?),
        _ => return None,
    };
    let digits = |text: &str| -> Option<i64> {
        let ok = text.bytes().all(|b| b.is_ascii_digit());
        ok.then(|| text.parse().ok()).flatten()
    };
    let (hours, minutes) = (digits(hours)?, digits(minutes)?);
    (hours < 24 && minutes < 60).then_some(sign * (hours * 60 + minutes))
}

pub(crate) fn offset_text(minutes: i64) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let minutes = minutes.abs();
    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// A zone by its identifier, whatever its case.
pub(crate) fn find(text: &str) -> Option<Zone> {
    if let Some(minutes) = parse_offset(text) {
        return Some(Zone::Offset(minutes));
    }
    if let Some(alias) = ALIASES.iter().position(|a| a.eq_ignore_ascii_case(text)) {
        return Some(Zone::Named(0, alias as u8 + 1));
    }
    let at = ZONES.iter().position(|z| z.0.eq_ignore_ascii_case(text))?;
    Some(Zone::Named(at as u16, 0))
}

pub(crate) fn id(zone: Zone) -> String {
    match zone {
        Zone::Offset(minutes) => offset_text(minutes),
        Zone::Named(0, alias) if alias > 0 => String::from(ALIASES[usize::from(alias) - 1]),
        Zone::Named(at, _) => String::from(ZONES[usize::from(at)].0),
    }
}

pub(crate) fn names() -> impl Iterator<Item = &'static str> {
    ZONES.iter().map(|zone| zone.0)
}

/// Whether two identifiers name the same zone.
pub(crate) fn same(a: Zone, b: Zone) -> bool {
    match (a, b) {
        (Zone::Offset(a), Zone::Offset(b)) => a == b,
        (Zone::Named(a, _), Zone::Named(b, _)) => {
            let name = |at: u16| match ZONES[usize::from(at)].0 {
                "Asia/Calcutta" => "Asia/Kolkata",
                name => name,
            };
            name(a) == name(b)
        }
        _ => false,
    }
}

/// The `n`th Sunday of a month (from 1), or the last one when `n` is 0.
fn sunday(year: i64, month: i64, n: i64) -> i64 {
    // Day 0, 1970-01-01, was a Thursday.
    if n == 0 {
        let next = days_from_civil(year + month / 12, month % 12 + 1, 1) - 1;
        next - (next + 4).rem_euclid(7)
    } else {
        let first = days_from_civil(year, month, 1);
        first + (7 - (first + 4).rem_euclid(7)) % 7 + 7 * (n - 1)
    }
}

/// When summer time starts and ends in `year`, in UTC milliseconds.
fn changes(rule: Rule, standard: i64, year: i64) -> Option<(i64, i64)> {
    let local = |day: i64, hour: i64, offset: i64| day * DAY_MS + hour * HOUR_MS - offset * 60_000;
    Some(match rule {
        Rule::Eu if year >= 1981 => {
            let end = if year < 1996 { 9 } else { 10 };
            (
                local(sunday(year, 3, 0), 1, 0),
                local(sunday(year, end, 0), 1, 0),
            )
        }
        Rule::Us if year >= 1967 => {
            let (start, end) = match year {
                2007.. => (sunday(year, 3, 2), sunday(year, 11, 1)),
                1987..=2006 => (sunday(year, 4, 1), sunday(year, 10, 0)),
                _ => (sunday(year, 4, 0), sunday(year, 10, 0)),
            };
            (local(start, 2, standard), local(end, 2, standard + 60))
        }
        Rule::Au if year >= 2008 => (
            local(sunday(year, 10, 1), 2, standard),
            local(sunday(year, 4, 1), 3, standard + 60),
        ),
        Rule::Nz if year >= 2008 => (
            local(sunday(year, 9, 0), 2, standard),
            local(sunday(year, 4, 1), 3, standard + 60),
        ),
        _ => return None,
    })
}

fn year_of(epoch_ms: i64) -> i64 {
    civil_from_days(epoch_ms.div_euclid(DAY_MS)).0
}

/// The offset from UTC in force at an instant, in minutes.
pub(crate) fn offset_at(zone: Zone, epoch_ms: i64) -> i64 {
    let Zone::Named(at, _) = zone else {
        let Zone::Offset(minutes) = zone else {
            return 0;
        };
        return minutes;
    };
    let (_, standard, rule) = ZONES[usize::from(at)];
    let Some((start, end)) = changes(rule, standard, year_of(epoch_ms)) else {
        return standard;
    };
    let summer = if start < end {
        epoch_ms >= start && epoch_ms < end
    } else {
        epoch_ms >= start || epoch_ms < end
    };
    standard + if summer { 60 } else { 0 }
}

/// The next instant after (or the last one before) `epoch_ms` where the offset
/// changes.
pub(crate) fn transition(zone: Zone, epoch_ms: i64, next: bool) -> Option<i64> {
    let Zone::Named(at, _) = zone else {
        return None;
    };
    let (_, standard, rule) = ZONES[usize::from(at)];
    let first = match rule {
        Rule::None => return None,
        Rule::Eu => 1981,
        Rule::Us => 1967,
        Rule::Au | Rule::Nz => 2008,
    };
    let year = year_of(epoch_ms);
    // Rules repeat for ever, so the answer is within a year or at their start.
    let years = if next {
        [year.max(first), year.max(first) + 1, year.max(first) + 2]
    } else {
        [year + 1, year, year - 1]
    };
    let mut best: Option<i64> = None;
    for year in years {
        let Some((start, end)) = changes(rule, standard, year) else {
            continue;
        };
        for at in [start, end] {
            if (next && at > epoch_ms) || (!next && at < epoch_ms) {
                best = Some(best.map_or(at, |b| if next { b.min(at) } else { b.max(at) }));
            }
        }
        if best.is_some() && next {
            break;
        }
    }
    best
}
