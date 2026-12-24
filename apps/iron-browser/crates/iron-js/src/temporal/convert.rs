//! Making a value of each type from another, a property bag or a string.

use crate::vm::Hint;
use alloc::format;
use alloc::string::String;

use super::*;

/// The fields a property bag may carry.
#[derive(Default, Clone)]
pub(crate) struct Bag {
    pub day: Option<i64>,
    pub month: Option<i64>,
    pub month_code: Option<(i64, bool)>,
    pub year: Option<i64>,
    /// Hour to nanosecond.
    pub time: [Option<i64>; 6],
    pub offset: Option<i128>,
    pub zone: Option<Zone>,
}

/// Which fields a type reads.
#[derive(Clone, Copy)]
pub(crate) struct Wants {
    pub year: bool,
    pub month: bool,
    pub day: bool,
    pub time: bool,
    pub zoned: bool,
}

pub(crate) fn wants(kind: Kind) -> Wants {
    let dated = !matches!(kind, Kind::Time | Kind::Instant);
    Wants {
        year: dated,
        month: dated,
        day: dated && kind != Kind::YearMonth,
        time: matches!(kind, Kind::Time | Kind::DateTime | Kind::Zoned),
        zoned: kind == Kind::Zoned,
    }
}

fn truncated(engine: &mut Engine, value: &Value) -> Result<i64, JsError> {
    let number = engine.number_of(value)?;
    if !number.is_finite() {
        return fail("RangeError: a field must be finite");
    }
    Ok(crate::math::trunc(number).clamp(-1e15, 1e15) as i64)
}

/// `M01`…`M12`, maybe with the leap month `L`.
/// `ToPrimitive` as the string fields of a bag want it: `toString` first.
fn text_primitive(engine: &mut Engine, value: &Value) -> Result<Value, JsError> {
    let value = engine.to_primitive(value, Hint::Text);
    value.map_err(|unwind| engine.js_error(unwind))
}

fn month_code(engine: &mut Engine, value: &Value) -> Result<(i64, bool), JsError> {
    let value = text_primitive(engine, value)?;
    let Value::Str(text) = value else {
        return fail("TypeError: monthCode must be a string");
    };
    let bytes = text.as_bytes();
    let valid = matches!(bytes.len(), 3 | 4)
        && bytes[0] == b'M'
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
        && (bytes.len() == 3 || bytes[3] == b'L');
    if !valid {
        return fail(format!("RangeError: invalid monthCode {text}"));
    }
    let month = i64::from(bytes[1] - b'0') * 10 + i64::from(bytes[2] - b'0');
    Ok((month, bytes.len() == 4))
}

pub(crate) fn read_bag(engine: &mut Engine, object: &Value, wants: Wants) -> Result<Bag, JsError> {
    let mut bag = Bag::default();
    // Alphabetical, as the standard reads them.
    let list: [(&str, bool); 12] = [
        ("day", wants.day),
        ("hour", wants.time),
        ("microsecond", wants.time),
        ("millisecond", wants.time),
        ("minute", wants.time),
        ("month", wants.month),
        ("monthCode", wants.month),
        ("nanosecond", wants.time),
        ("offset", wants.zoned),
        ("second", wants.time),
        ("timeZone", wants.zoned),
        ("year", wants.year),
    ];
    for (name, wanted) in list {
        if !wanted {
            continue;
        }
        let value = engine.read(object, name)?;
        if value == Value::Undefined {
            continue;
        }
        match name {
            "day" | "month" => {
                let number = truncated(engine, &value)?;
                if number < 1 {
                    return fail(format!("RangeError: {name} must be positive"));
                }
                if name == "day" {
                    bag.day = Some(number);
                } else {
                    bag.month = Some(number);
                }
            }
            "monthCode" => bag.month_code = Some(month_code(engine, &value)?),
            "offset" => {
                let value = text_primitive(engine, &value)?;
                let Value::Str(text) = value else {
                    return fail("TypeError: offset must be a string");
                };
                bag.offset = Some(parse_offset(&text)?);
            }
            "timeZone" => bag.zone = Some(to_zone(engine, &value)?),
            "year" => bag.year = Some(truncated(engine, &value)?),
            name => {
                let at = match name {
                    "hour" => 0,
                    "minute" => 1,
                    "second" => 2,
                    "millisecond" => 3,
                    "microsecond" => 4,
                    _ => 5,
                };
                bag.time[at] = Some(truncated(engine, &value)?);
            }
        }
    }
    Ok(bag)
}

pub(crate) fn parse_offset(text: &str) -> Result<i128, JsError> {
    // Borrowed from the string grammar: a date with just this offset.
    let probe = format!("2000-01-01T00:00{text}");
    let parsed = iso::parse_any(&probe).and_then(|p| p.offset);
    match parsed {
        Some((nanos, _)) if text.starts_with(['+', '-']) && !text.contains('[') => Ok(nanos),
        _ => fail(format!("RangeError: invalid offset {text}")),
    }
}

pub(crate) fn to_zone(engine: &mut Engine, value: &Value) -> Result<Zone, JsError> {
    if let Some(data) = slots::<Temporal>(engine, value)
        && data.kind == Kind::Zoned
    {
        return Ok(data.zone);
    }
    let Value::Str(text) = value else {
        return fail("TypeError: a time zone must be a string");
    };
    zone_from_text(text)
}

pub(crate) fn zone_from_text(text: &str) -> Result<Zone, JsError> {
    if let Some(zone) = zone::find(text) {
        return Ok(zone);
    }
    let found = iso::parse_any(text).and_then(|p| {
        if let Some(name) = p.zone {
            zone::find(&name)
        } else if p.utc {
            Some(zone::UTC)
        } else {
            let (nanos, seconds) = p.offset?;
            (!seconds).then(|| Zone::Offset((nanos / SIZE[MINUTE]) as i64))
        }
    });
    match found {
        Some(zone) => Ok(zone),
        None => fail(format!("RangeError: invalid time zone: {text}")),
    }
}

/// `calendar`: only the ISO one, by name or through a value that has it.
pub(crate) fn check_calendar(engine: &Engine, value: &Value) -> Result<(), JsError> {
    if value == &Value::Undefined {
        return Ok(());
    }
    if let Some(data) = slots::<Temporal>(engine, value)
        && !matches!(data.kind, Kind::Time | Kind::Instant)
    {
        return Ok(());
    }
    let Value::Str(text) = value else {
        return fail("TypeError: a calendar must be a string");
    };
    let named = iso::parse_any(text).map(|p| p.calendar);
    let name = match &named {
        Some(Some(calendar)) => calendar.as_str(),
        Some(None) => "iso8601",
        None => text,
    };
    if !name.eq_ignore_ascii_case("iso8601") {
        return fail(format!("RangeError: unsupported calendar: {name}"));
    }
    Ok(())
}

impl Bag {
    pub fn month(&self) -> Result<Option<i64>, JsError> {
        match self.month_code {
            None => Ok(self.month),
            Some((month, leap)) => {
                if leap || !(1..=12).contains(&month) {
                    return fail("RangeError: monthCode is not of this calendar");
                }
                if self.month.is_some_and(|m| m != month) {
                    return fail("RangeError: month and monthCode disagree");
                }
                Ok(Some(month))
            }
        }
    }

    pub fn date(&self, kind: Kind, reject: bool) -> Result<Date, JsError> {
        let missing = || fail("TypeError: a required field is missing");
        let year = self.year;
        if year.is_none() && kind != Kind::MonthDay {
            return missing();
        }
        if self.day.is_none() && kind != Kind::YearMonth {
            return missing();
        }
        if self.month.is_none() && self.month_code.is_none() {
            return missing();
        }
        let month = self.month()?.unwrap_or(1);
        let day = self.day.unwrap_or(1);
        match kind {
            Kind::MonthDay => {
                // Any year does, for its leap rule: the calendar repeats every 400.
                let year = year.map_or(1972, |year| year.rem_euclid(400));
                let date = Date::regulate(year, month, day, reject)?;
                Ok(Date { year: 1972, ..date })
            }
            Kind::YearMonth => Date::regulate(year.unwrap_or(0), month, 1, reject),
            _ => Date::regulate(year.unwrap_or(0), month, day, reject),
        }
    }

    /// The nanoseconds since midnight, over `base` for the fields missing.
    pub fn time_of_day(&self, base: i128, reject: bool) -> Result<i128, JsError> {
        let mut fields = time_fields(base);
        for (slot, value) in fields.iter_mut().zip(self.time) {
            *slot = value.unwrap_or(*slot);
        }
        regulate_time(fields, reject)
    }
}

const TIME_MAX: [i64; 6] = [23, 59, 59, 999, 999, 999];

pub(crate) fn time_fields(nanos: i128) -> [i64; 6] {
    let n = nanos as i64;
    [
        n / 3_600_000_000_000,
        n / 60_000_000_000 % 60,
        n / 1_000_000_000 % 60,
        n / 1_000_000 % 1000,
        n / 1000 % 1000,
        n % 1000,
    ]
}

pub(crate) fn regulate_time(mut fields: [i64; 6], reject: bool) -> Result<i128, JsError> {
    for (value, max) in fields.iter_mut().zip(TIME_MAX) {
        if !(0..=max).contains(value) {
            if reject {
                return fail("RangeError: time field is out of range");
            }
            *value = (*value).clamp(0, max);
        }
    }
    let nanos = fields
        .iter()
        .zip(HOUR..10)
        .map(|(value, unit)| i128::from(*value) * SIZE[unit])
        .sum();
    Ok(nanos)
}

pub(crate) struct Choices {
    pub disambiguation: String,
    pub offset: String,
    pub reject: bool,
}

/// The options of the `from` methods, in the order they are read.
pub(crate) fn choices(
    engine: &mut Engine,
    bag: &Value,
    kind: Kind,
    offset: &str,
) -> Result<Choices, JsError> {
    let bag = crate::builtin::options(engine, bag.clone())?;
    let mut out = Choices {
        disambiguation: "compatible".into(),
        offset: offset.into(),
        reject: false,
    };
    if kind == Kind::Zoned {
        let how = ["compatible", "earlier", "later", "reject"];
        if let Some(value) = choice(engine, &bag, "disambiguation", &how)? {
            out.disambiguation = value;
        }
        let how = ["prefer", "use", "ignore", "reject"];
        if let Some(value) = choice(engine, &bag, "offset", &how)? {
            out.offset = value;
        }
    }
    out.reject = overflow(engine, &bag)?;
    Ok(out)
}

pub(crate) fn overflow(engine: &mut Engine, bag: &Value) -> Result<bool, JsError> {
    let value = choice(engine, bag, "overflow", &["constrain", "reject"])?;
    Ok(value.is_some_and(|v| v == "reject"))
}

/// The instant of a wall clock with its written offset.
pub(crate) fn interpret(
    zone: Zone,
    date: Date,
    time: Option<i128>,
    offset: Option<i128>,
    exact: bool,
    choices: &Choices,
    minutes: bool,
) -> Result<i128, JsError> {
    date.check()?;
    let Some(time) = time else {
        return start_of_day(zone, date);
    };
    let local = Point::local(date, time);
    if exact {
        return check_instant(local);
    }
    let offset = offset.filter(|_| choices.offset != "ignore");
    match offset {
        Some(offset) if choices.offset == "use" => check_instant(local - offset),
        Some(offset) => {
            for epoch in point::candidates(zone, local) {
                let found = local - epoch;
                // A string may give the offset rounded to minutes.
                let rounded = iso::round(found, SIZE[MINUTE], "halfExpand");
                if found == offset || (minutes && rounded == offset) {
                    return check_instant(epoch);
                }
            }
            if choices.offset == "reject" {
                return fail("RangeError: offset does not match the time zone");
            }
            point::disambiguate(zone, local, &choices.disambiguation)
        }
        None => point::disambiguate(zone, local, &choices.disambiguation),
    }
}

pub(crate) fn start_of_day(zone: Zone, date: Date) -> Result<i128, JsError> {
    let local = Point::local(date, 0);
    match point::candidates(zone, local).first() {
        Some(epoch) => check_instant(*epoch),
        None => point::disambiguate(zone, local, "compatible"),
    }
}

/// `ToTemporalDate` and its siblings.
pub(crate) fn convert(
    engine: &mut Engine,
    kind: Kind,
    value: &Value,
    opts: &Value,
) -> Result<Temporal, JsError> {
    if let Some(data) = slots::<Temporal>(engine, value) {
        let found = match (kind, data.kind) {
            (a, b) if a == b => Some(*data),
            (Kind::Date | Kind::DateTime | Kind::Time, Kind::Zoned) => {
                let point = Point::zoned(data.zone, data.epoch);
                Some(Temporal::new(kind, point.date, point.time))
            }
            (Kind::Date | Kind::Time, Kind::DateTime) => {
                Some(Temporal::new(kind, data.date, data.time))
            }
            (Kind::DateTime, Kind::Date) => Some(Temporal::new(kind, data.date, 0)),
            (Kind::Instant, Kind::Zoned) => Some(Temporal::instant(data.epoch)),
            _ => None,
        };
        if let Some(found) = found {
            choices(engine, opts, kind, "reject")?;
            return Ok(found);
        }
    }
    if is_object(engine, value) && kind != Kind::Instant {
        return from_bag(engine, kind, value, opts);
    }
    let value = if is_object(engine, value) {
        engine.primitive_of(value)?
    } else {
        value.clone()
    };
    let Value::Str(text) = &value else {
        return fail("TypeError: invalid Temporal value");
    };
    let goal = match kind {
        Kind::Time => Goal::Time,
        Kind::YearMonth => Goal::YearMonth,
        Kind::MonthDay => Goal::MonthDay,
        Kind::Instant => Goal::Instant,
        Kind::Zoned => Goal::Zoned,
        _ => Goal::DateTime,
    };
    let parsed = iso::parse(text, goal)?;
    let date = Date {
        year: parsed.year.unwrap_or(1972),
        month: parsed.month.max(1),
        day: parsed.day.unwrap_or(1),
    };
    let time = parsed.time.unwrap_or(0);
    let offset = parsed.offset.map(|o| o.0);
    match kind {
        Kind::Instant => {
            let local = Point::local(date, time);
            let epoch = check_instant(local - offset.unwrap_or(0))?;
            Ok(Temporal::instant(epoch))
        }
        Kind::Zoned => {
            let name = parsed.zone.unwrap_or_default();
            let zone = zone_from_text(&name)?;
            let picked = choices(engine, opts, kind, "reject")?;
            let minutes = parsed.offset.is_none_or(|o| !o.1);
            let epoch = interpret(
                zone,
                date,
                parsed.time,
                offset,
                parsed.utc,
                &picked,
                minutes,
            )?;
            Ok(Temporal::zoned(zone, epoch))
        }
        _ => {
            choices(engine, opts, kind, "reject")?;
            let time = if kind == Kind::Date { 0 } else { time };
            // A time has no date: it gets the one the constructor gives.
            let date = match kind {
                Kind::Time => Date {
                    year: 1970,
                    month: 1,
                    day: 1,
                },
                _ => date,
            };
            let mut out = Temporal::new(kind, date, time);
            if kind == Kind::MonthDay {
                out.date.year = 1972;
            }
            if kind == Kind::YearMonth {
                out.date.day = 1;
            }
            out.check()?;
            Ok(out)
        }
    }
}

fn from_bag(
    engine: &mut Engine,
    kind: Kind,
    object: &Value,
    opts: &Value,
) -> Result<Temporal, JsError> {
    let wants = wants(kind);
    if kind != Kind::Time {
        let calendar = engine.read(object, "calendar")?;
        check_calendar(engine, &calendar)?;
    }
    let bag = read_bag(engine, object, wants)?;
    if kind == Kind::Time {
        if bag.time.iter().all(Option::is_none) {
            return fail("TypeError: no time fields");
        }
        let reject = choices(engine, opts, kind, "reject")?.reject;
        let time = bag.time_of_day(0, reject)?;
        return Ok(Temporal::new(kind, Date::from_days(0), time));
    }
    if kind == Kind::Zoned && bag.zone.is_none() {
        return fail("TypeError: timeZone is required");
    }
    let picked = choices(engine, opts, kind, "reject")?;
    let date = bag.date(kind, picked.reject)?;
    let time = bag.time_of_day(0, picked.reject)?;
    if let (Kind::Zoned, Some(zone)) = (kind, bag.zone) {
        let epoch = interpret(zone, date, Some(time), bag.offset, false, &picked, false)?;
        return Ok(Temporal::zoned(zone, epoch));
    }
    let time = if kind == Kind::DateTime { time } else { 0 };
    let out = Temporal::new(kind, date, time);
    out.check()?;
    Ok(out)
}

/// A bag given as `relativeTo`: zoned when it names a zone.
pub(crate) fn relative_bag(engine: &mut Engine, object: &Value) -> Result<Temporal, JsError> {
    let calendar = engine.read(object, "calendar")?;
    check_calendar(engine, &calendar)?;
    let bag = read_bag(engine, object, wants(Kind::Zoned))?;
    let date = bag.date(Kind::Date, false)?;
    let time = bag.time_of_day(0, false)?;
    if let Some(zone) = bag.zone {
        let picked = Choices {
            disambiguation: "compatible".into(),
            offset: "reject".into(),
            reject: false,
        };
        let epoch = interpret(zone, date, Some(time), bag.offset, false, &picked, false)?;
        return Ok(Temporal::zoned(zone, epoch));
    }
    date.check()?;
    Ok(Temporal::new(Kind::Date, date, 0))
}
