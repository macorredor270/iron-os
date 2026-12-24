//! ISO 8601 calendar arithmetic, rounding and the strings of `Temporal`.

use alloc::format;
use alloc::string::{String, ToString};

use crate::JsError;
use crate::date::{civil_from_days, days_from_civil};
use crate::stdlib::fail;

pub(crate) const DAY_NS: i128 = 86_400_000_000_000;
/// The last instant either side of the epoch.
pub(crate) const MAX_NS: i128 = 8_640_000_000_000_000_000_000;

pub(crate) const UNITS: [&str; 10] = [
    "year",
    "month",
    "week",
    "day",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
];
pub(crate) const YEAR: usize = 0;
pub(crate) const MONTH: usize = 1;
pub(crate) const WEEK: usize = 2;
pub(crate) const DAY: usize = 3;
pub(crate) const HOUR: usize = 4;
pub(crate) const MINUTE: usize = 5;
pub(crate) const SECOND: usize = 6;
pub(crate) const NANOSECOND: usize = 9;

/// Nanoseconds of the units from days down.
pub(crate) const SIZE: [i128; 10] = [
    0,
    0,
    0,
    DAY_NS,
    3_600_000_000_000,
    60_000_000_000,
    1_000_000_000,
    1_000_000,
    1_000,
    1,
];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct Date {
    pub year: i64,
    pub month: i64,
    pub day: i64,
}

pub(crate) fn leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

pub(crate) fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl Date {
    pub fn days(self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    pub fn from_days(days: i64) -> Date {
        let (year, month, day) = civil_from_days(days);
        Date { year, month, day }
    }

    /// Month and day as given, or brought into range.
    pub fn regulate(year: i64, month: i64, day: i64, reject: bool) -> Result<Date, JsError> {
        if !(-300_000..=300_000).contains(&year) {
            return fail("RangeError: date is out of range");
        }
        if month < 1 || day < 1 || (reject && (month > 12 || day > days_in_month(year, month))) {
            return fail("RangeError: date field is out of range");
        }
        let month = month.min(12);
        let day = day.min(days_in_month(year, month));
        Ok(Date { year, month, day })
    }

    /// Days from -271821-04-19 to +275760-09-13.
    pub fn check(self) -> Result<Date, JsError> {
        if !(-100_000_001..=100_000_000).contains(&self.days()) {
            return fail("RangeError: date is out of range");
        }
        Ok(self)
    }

    /// `years` and `months` first, then `days`.
    pub fn add(self, years: i64, months: i64, days: i64, reject: bool) -> Result<Date, JsError> {
        let month = self.month - 1 + months;
        let year = self.year + years + month.div_euclid(12);
        let moved = Date::regulate(year, month.rem_euclid(12) + 1, self.day, reject)?;
        let total = moved.days().saturating_add(days);
        if total.abs() > 200_000_000 {
            return fail("RangeError: date is out of range");
        }
        Date::from_days(total).check()
    }

    /// Years, months, weeks and days from `self` to `end`, none above `largest`.
    pub fn until(self, end: Date, largest: usize) -> [i64; 4] {
        let sign = match end.cmp(&self) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Equal => return [0; 4],
            core::cmp::Ordering::Greater => 1,
        };
        // Whether moving so many months goes past the end, before constraining.
        let surpasses = |months: i64| {
            let month = self.month - 1 + months;
            let at = (
                self.year + month.div_euclid(12),
                month.rem_euclid(12) + 1,
                self.day,
            );
            let end = (end.year, end.month, end.day);
            if sign > 0 { at > end } else { at < end }
        };
        let mut months = 0;
        let mut years = 0;
        if largest <= MONTH {
            months = (end.year - self.year) * 12 + end.month - self.month;
            if surpasses(months) {
                months -= sign;
            }
            if largest == YEAR {
                years = months / 12;
            }
        }
        let month = self.month - 1 + months;
        let year = self.year + month.div_euclid(12);
        let month = month.rem_euclid(12) + 1;
        let day = self.day.min(days_in_month(year, month));
        let mut days = end.days() - Date { year, month, day }.days();
        let mut weeks = 0;
        if largest == WEEK {
            weeks = days / 7;
            days %= 7;
        }
        [years, months - years * 12, weeks, days]
    }

    pub fn week_day(self) -> i64 {
        (self.days() + 3).rem_euclid(7) + 1
    }

    pub fn day_of_year(self) -> i64 {
        self.days() - days_from_civil(self.year, 1, 1) + 1
    }

    /// ISO week number and the year it belongs to.
    pub fn week(self) -> (i64, i64) {
        let week = (self.day_of_year() - self.week_day() + 10) / 7;
        let weeks = |year: i64| {
            let first = Date {
                year,
                month: 1,
                day: 1,
            }
            .week_day();
            if first == 4 || (leap(year) && first == 3) {
                53
            } else {
                52
            }
        };
        if week < 1 {
            (weeks(self.year - 1), self.year - 1)
        } else if week > weeks(self.year) {
            (1, self.year + 1)
        } else {
            (week, self.year)
        }
    }
}

/// `value` rounded to a multiple of `step` (above zero).
pub(crate) fn round(value: i128, step: i128, mode: &str) -> i128 {
    let quotient = value.div_euclid(step);
    let rest = value.rem_euclid(step);
    if rest == 0 {
        return value;
    }
    let negative = value < 0;
    let half = rest.cmp(&(step - rest));
    let tie = |up: bool| half.is_gt() || (half.is_eq() && up);
    let up = match mode {
        "ceil" => true,
        "floor" => false,
        "expand" => !negative,
        "trunc" => negative,
        "halfCeil" => tie(true),
        "halfFloor" => tie(false),
        "halfTrunc" => tie(negative),
        "halfEven" => tie(quotient % 2 != 0),
        _ => tie(!negative),
    };
    (quotient + i128::from(up)) * step
}

/// Instants round "up" and "down" along the timeline, not away from zero.
pub(crate) fn round_up_from_floor(value: i128, step: i128, mode: &str) -> i128 {
    let mode = match mode {
        "trunc" => "floor",
        "expand" => "ceil",
        "halfTrunc" => "halfFloor",
        "halfExpand" => "halfCeil",
        mode => mode,
    };
    round(value, step, mode)
}

pub(crate) fn year_text(year: i64) -> String {
    match year {
        0..=9999 => format!("{year:04}"),
        _ => format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs()),
    }
}

pub(crate) fn date_text(date: Date) -> String {
    format!("{}-{:02}-{:02}", year_text(date.year), date.month, date.day)
}

/// The fraction of a second: `digits` of them, or what is not zero.
pub(crate) fn fraction_text(nanos: i128, digits: Option<usize>) -> String {
    let text = format!("{nanos:09}");
    let shown = match digits {
        Some(digits) => &text[..digits.min(9)],
        None => text.trim_end_matches('0'),
    };
    if shown.is_empty() {
        String::new()
    } else {
        format!(".{shown}")
    }
}

/// `HH:MM[:SS[.f]]` of the nanoseconds since midnight; `precision` of -1 stops
/// at the minute.
pub(crate) fn time_text(nanos: i128, precision: Option<i32>) -> String {
    let (hour, minute) = (nanos / SIZE[HOUR], nanos / SIZE[MINUTE] % 60);
    let mut out = format!("{hour:02}:{minute:02}");
    if precision != Some(-1) {
        let second = nanos / SIZE[SECOND] % 60;
        out.push_str(&format!(":{second:02}"));
        let digits = precision.map(|p| p as usize);
        out.push_str(&fraction_text(nanos % SIZE[SECOND], digits));
    }
    out
}

/// What a `Temporal` string holds.
#[derive(Default)]
pub(crate) struct Parsed {
    /// The year is `None` in `MM-DD`, the day in `YYYY-MM`.
    pub year: Option<i64>,
    pub month: i64,
    pub day: Option<i64>,
    pub dated: bool,
    /// Nanoseconds since midnight, when a time was written.
    pub time: Option<i128>,
    pub utc: bool,
    /// The offset in nanoseconds, and whether it went past the minutes.
    pub offset: Option<(i128, bool)>,
    pub zone: Option<String>,
    pub calendar: Option<String>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> u8 {
        self.bytes.get(self.at).copied().unwrap_or(0)
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == byte;
        self.at += usize::from(found);
        found
    }

    fn digits(&mut self, count: usize) -> Option<i64> {
        let text = self.bytes.get(self.at..self.at + count)?;
        let mut value = 0;
        for byte in text {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value * 10 + i64::from(byte - b'0');
        }
        self.at += count;
        Some(value)
    }

    /// `.fff` or `,fff`, as nanoseconds.
    fn fraction(&mut self) -> Option<i128> {
        if !(self.eat(b'.') || self.eat(b',')) {
            return Some(0);
        }
        let mut value = 0;
        let mut count = 0;
        while self.peek().is_ascii_digit() {
            value = value * 10 + i128::from(self.peek() - b'0');
            count += 1;
            self.at += 1;
            if count > 9 {
                return None;
            }
        }
        (count > 0).then(|| value * 10_i128.pow(9 - count))
    }

    /// `HH`, `HH:MM`, `HH:MM:SS.f` or without colons; the flag says seconds
    /// were written.
    fn clock(&mut self, leap: bool) -> Option<(i128, bool)> {
        let hour = self.digits(2).filter(|h| *h < 24)?;
        let mut nanos = i128::from(hour) * SIZE[HOUR];
        let colon = self.eat(b':');
        if !colon && !self.peek().is_ascii_digit() {
            return Some((nanos, false));
        }
        let minute = self.digits(2).filter(|m| *m < 60)?;
        nanos += i128::from(minute) * SIZE[MINUTE];
        let more = if colon {
            self.eat(b':')
        } else {
            self.peek().is_ascii_digit()
        };
        if !more {
            return Some((nanos, false));
        }
        let second = self.digits(2).filter(|s| *s < if leap { 61 } else { 60 })?;
        nanos += i128::from(second.min(59)) * SIZE[SECOND] + self.fraction()?;
        Some((nanos, true))
    }

    fn offset(&mut self) -> Option<(i128, bool)> {
        let sign = match self.peek() {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        self.at += 1;
        let (nanos, seconds) = self.clock(false)?;
        Some((sign * nanos, seconds))
    }

    fn annotations(&mut self, out: &mut Parsed) -> Option<()> {
        let mut first = true;
        let (mut calendars, mut critical_calendar) = (0, false);
        while self.eat(b'[') {
            let critical = self.eat(b'!');
            let rest = &self.bytes[self.at..];
            let end = rest.iter().position(|b| *b == b']')?;
            let body = core::str::from_utf8(&rest[..end]).ok()?;
            self.at += end + 1;
            match body.split_once('=') {
                Some((key, value)) => {
                    let valid = !key.is_empty()
                        && key.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b)
                        })
                        && !value.is_empty()
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
                    if !valid {
                        return None;
                    }
                    if key == "u-ca" {
                        calendars += 1;
                        critical_calendar |= critical;
                        if out.calendar.is_none() {
                            out.calendar = Some(value.to_string());
                        }
                    } else if critical {
                        return None;
                    }
                }
                // The time zone comes before the other annotations.
                None if first && !body.is_empty() => {
                    // An offset used as a zone stops at the minutes.
                    if body.starts_with(['+', '-']) && crate::zone::parse_offset(body).is_none() {
                        return None;
                    }
                    // A name is words split by `/`; none starts with a digit.
                    let name = body.split('/').all(|part| {
                        part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '.' || c == '_')
                            && part
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
                    });
                    if !name && !body.starts_with(['+', '-']) {
                        return None;
                    }
                    out.zone = Some(body.to_string());
                }
                None => return None,
            }
            first = false;
        }
        (calendars < 2 || !critical_calendar).then_some(())
    }

    fn rest(mut self, mut out: Parsed) -> Option<Parsed> {
        self.annotations(&mut out)?;
        (self.at == self.bytes.len()).then_some(out)
    }

    fn zone_part(&mut self, out: &mut Parsed) -> Option<()> {
        if self.eat(b'Z') || self.eat(b'z') {
            out.utc = true;
        } else if matches!(self.peek(), b'+' | b'-') {
            out.offset = Some(self.offset()?);
        }
        Some(())
    }
}

/// A date, with an optional time, offset and annotations.
fn date_time(text: &str) -> Option<Parsed> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        at: 0,
    };
    let mut out = Parsed::default();
    let year = match reader.peek() {
        sign @ (b'+' | b'-') => {
            reader.at += 1;
            let year = reader.digits(6)?;
            if sign == b'-' && year == 0 {
                return None;
            }
            if sign == b'-' { -year } else { year }
        }
        _ => reader.digits(4)?,
    };
    let dash = reader.eat(b'-');
    let month = reader.digits(2)?;
    if reader.eat(b'-') != dash {
        return None;
    }
    let day = reader.digits(2)?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    (out.year, out.month, out.day, out.dated) = (Some(year), month, Some(day), true);
    if matches!(reader.peek(), b'T' | b't' | b' ') {
        reader.at += 1;
        out.time = Some(reader.clock(true)?.0);
        reader.zone_part(&mut out)?;
    }
    reader.rest(out)
}

fn year_month(text: &str) -> Option<Parsed> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        at: 0,
    };
    let year = match reader.peek() {
        sign @ (b'+' | b'-') => {
            reader.at += 1;
            let year = reader.digits(6)?;
            if sign == b'-' && year == 0 {
                return None;
            }
            if sign == b'-' { -year } else { year }
        }
        _ => reader.digits(4)?,
    };
    reader.eat(b'-');
    let month = reader.digits(2).filter(|m| (1..=12).contains(m))?;
    let out = Parsed {
        year: Some(year),
        month,
        ..Parsed::default()
    };
    reader.rest(out)
}

fn month_day(text: &str) -> Option<Parsed> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        at: 0,
    };
    if text.starts_with("--") {
        reader.at = 2;
    }
    let month = reader.digits(2).filter(|m| (1..=12).contains(m))?;
    reader.eat(b'-');
    let day = reader.digits(2)?;
    if day < 1 || day > days_in_month(1972, month) {
        return None;
    }
    let out = Parsed {
        month,
        day: Some(day),
        ..Parsed::default()
    };
    reader.rest(out)
}

fn time_only(text: &str) -> Option<Parsed> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        at: 0,
    };
    let designated = reader.eat(b'T') || reader.eat(b't');
    let time = Some(reader.clock(true)?.0);
    let mut out = Parsed {
        time,
        ..Parsed::default()
    };
    reader.zone_part(&mut out)?;
    // Without the `T`, what could be a month and day or a year and month is one.
    if !designated {
        let bare = text.split('[').next().unwrap_or(text);
        if month_day(bare).is_some() || year_month(bare).is_some() {
            return None;
        }
    }
    reader.rest(out)
}

/// What the string is wanted for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Goal {
    DateTime,
    Time,
    YearMonth,
    MonthDay,
    Instant,
    Zoned,
}

pub(crate) fn parse(text: &str, goal: Goal) -> Result<Parsed, JsError> {
    let parsed = if text.len() > 200 {
        None
    } else {
        match goal {
            Goal::Time => time_only(text).or_else(|| date_time(text).filter(|p| p.time.is_some())),
            Goal::YearMonth => year_month(text).or_else(|| date_time(text)),
            Goal::MonthDay => month_day(text).or_else(|| date_time(text)),
            _ => date_time(text),
        }
    };
    let valid = parsed.filter(|p| match goal {
        Goal::Instant => p.time.is_some() && (p.utc || p.offset.is_some()),
        Goal::Zoned => p.zone.is_some(),
        // A `Z` says an instant, not a wall clock.
        _ => !p.utc,
    });
    let Some(parsed) = valid else {
        return fail(format!("RangeError: invalid ISO 8601 string: {text}"));
    };
    if !matches!(goal, Goal::Instant | Goal::Time)
        && let Some(calendar) = &parsed.calendar
        && !calendar.eq_ignore_ascii_case("iso8601")
    {
        return fail(format!("RangeError: unsupported calendar: {calendar}"));
    }
    // Short forms only exist in the ISO calendar.
    Ok(parsed)
}

/// Any of the date strings, for the zone or calendar they name.
pub(crate) fn parse_any(text: &str) -> Option<Parsed> {
    date_time(text)
        .or_else(|| time_only(text))
        .or_else(|| year_month(text))
        .or_else(|| month_day(text))
}

/// `PnYnMnWnDTnHnMnS`, as the ten fields of a duration.
pub(crate) fn parse_duration(text: &str) -> Option<[f64; 10]> {
    let mut reader = Reader {
        bytes: text.as_bytes(),
        at: 0,
    };
    let sign = if reader.eat(b'-') {
        -1
    } else {
        reader.eat(b'+');
        1
    };
    if !(reader.eat(b'P') || reader.eat(b'p')) {
        return None;
    }
    let mut fields = [0_i128; 10];
    let mut fraction: i128 = 0;
    let (mut next, mut timed, mut any, mut any_time, mut fractional) =
        (0, false, false, false, false);
    while reader.at < reader.bytes.len() {
        if !timed && (reader.eat(b'T') || reader.eat(b't')) {
            timed = true;
            next = HOUR;
            continue;
        }
        let start = reader.at;
        let mut value: i128 = 0;
        while reader.peek().is_ascii_digit() {
            value = value
                .checked_mul(10)?
                .checked_add(i128::from(reader.peek() - b'0'))?;
            reader.at += 1;
        }
        if reader.at == start || fractional || value > 1_i128 << 100 {
            return None;
        }
        let has = matches!(reader.peek(), b'.' | b',');
        let part = reader.fraction()?;
        let unit = match (reader.peek().to_ascii_uppercase(), timed) {
            (b'Y', false) => YEAR,
            (b'M', false) => MONTH,
            (b'W', false) => WEEK,
            (b'D', false) => DAY,
            (b'H', true) => HOUR,
            (b'M', true) => MINUTE,
            (b'S', true) => SECOND,
            _ => return None,
        };
        reader.at += 1;
        if unit < next || (has && unit < HOUR) {
            return None;
        }
        next = unit + 1;
        fields[unit] = value;
        if has {
            fractional = true;
            // In nanoseconds of the unit.
            fraction = part * (SIZE[unit] / SIZE[SECOND]);
        }
        any = true;
        any_time |= timed;
    }
    if !any || (timed && !any_time) {
        return None;
    }
    for unit in MINUTE..10 {
        let whole = fraction / SIZE[unit];
        fields[unit] += whole;
        fraction -= whole * SIZE[unit];
    }
    Some(fields.map(|field| (sign * field) as f64))
}
