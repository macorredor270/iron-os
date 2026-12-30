//! The constructors, getters and methods of the types. Most methods are one
//! function for every type, told apart by the receiver's kind.

use alloc::string::String;
use alloc::vec::Vec;

use super::convert::*;
use super::duration::{self, make_duration};
use super::*;

const PLAIN_DATE: u8 = 0;
const DATE_TIME: u8 = 1;
const PLAIN_TIME: u8 = 2;
const YEAR_MONTH: u8 = 3;
const MONTH_DAY: u8 = 4;
const INSTANT: u8 = 5;
const ZONED: u8 = 6;

const fn kind_of(n: u8) -> Kind {
    match n {
        PLAIN_DATE => Kind::Date,
        DATE_TIME => Kind::DateTime,
        PLAIN_TIME => Kind::Time,
        YEAR_MONTH => Kind::YearMonth,
        MONTH_DAY => Kind::MonthDay,
        INSTANT => Kind::Instant,
        _ => Kind::Zoned,
    }
}

/// The receiver, which must be of type `K`.
fn this<const K: u8>(engine: &Engine, value: &Value) -> Result<Temporal, JsError> {
    match slots::<Temporal>(engine, value) {
        Some(data) if data.kind == kind_of(K) => Ok(*data),
        _ => fail(format!(
            "TypeError: this is not a Temporal.{}",
            kind_of(K).name()
        )),
    }
}

// -------------------------------------------------------------- constructors

fn finite(engine: &mut Engine, value: &Value) -> Result<i64, JsError> {
    let number = engine.number_of(value)?;
    if !number.is_finite() {
        return fail("RangeError: a field must be finite");
    }
    Ok(crate::math::trunc(number).clamp(-1e15, 1e15) as i64)
}

fn epoch_argument(engine: &mut Engine, value: &Value) -> Result<i128, JsError> {
    let primitive = engine.primitive_of(value)?;
    let big = crate::bigint::to_big(engine.heap(), &primitive)?;
    match big {
        crate::bigint::Big::Small(number) => check_instant(number),
        _ => fail("RangeError: instant is out of range"),
    }
}

fn zone_argument(value: &Value) -> Result<Zone, JsError> {
    let Value::Str(text) = value else {
        return fail("TypeError: a time zone must be a string");
    };
    match zone::find(text) {
        Some(zone) => Ok(zone),
        None => fail(format!("RangeError: invalid time zone: {text}")),
    }
}

fn calendar_argument(value: &Value) -> Result<(), JsError> {
    match value {
        Value::Undefined => Ok(()),
        Value::Str(text) if text.eq_ignore_ascii_case("iso8601") => Ok(()),
        Value::Str(text) => fail(format!("RangeError: unsupported calendar: {text}")),
        _ => fail("TypeError: a calendar must be a string"),
    }
}

fn time_arguments(engine: &mut Engine, args: &[Value], from: usize) -> Result<i128, JsError> {
    let mut fields = [0; 6];
    for (index, slot) in fields.iter_mut().enumerate() {
        let value = argument(args, from + index);
        if value != Value::Undefined {
            *slot = finite(engine, &value)?;
        }
    }
    regulate_time(fields, true)
}

fn construct<const K: u8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let id = constructing(engine, &object, kind_of(K).name())?;
    let data = match kind_of(K) {
        Kind::Instant => Temporal::instant(epoch_argument(engine, &argument(args, 0))?),
        Kind::Zoned => {
            let epoch = epoch_argument(engine, &argument(args, 0))?;
            let zone = zone_argument(&argument(args, 1))?;
            calendar_argument(&argument(args, 2))?;
            Temporal::zoned(zone, epoch)
        }
        Kind::Time => {
            let time = time_arguments(engine, args, 0)?;
            Temporal::new(Kind::Time, Date::from_days(0), time)
        }
        kind => {
            // The year, month and day come first, or one of them is a reference.
            let order: [usize; 3] = match kind {
                Kind::YearMonth => [0, 1, 3],
                Kind::MonthDay => [3, 0, 1],
                _ => [0, 1, 2],
            };
            let mut fields = [1972, 1, 1];
            let mut values = [0; 3];
            for (slot, at) in order.into_iter().enumerate() {
                let value = argument(args, at);
                let reference =
                    (kind == Kind::YearMonth && slot == 2) || (kind == Kind::MonthDay && slot == 0);
                if reference && value == Value::Undefined {
                    continue;
                }
                values[slot] = finite(engine, &value)?;
                fields[slot] = values[slot];
            }
            let time = if kind == Kind::DateTime {
                time_arguments(engine, args, 3)?
            } else {
                0
            };
            let calendar = match kind {
                Kind::Date => 3,
                Kind::DateTime => 9,
                _ => 2,
            };
            calendar_argument(&argument(args, calendar))?;
            let date = Date::regulate(fields[0], fields[1], fields[2], true)?;
            Temporal::new(kind, date, time)
        }
    };
    data.check()?;
    set_slots(engine, id, data);
    Ok(object)
}

fn from<const K: u8>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let value = argument(args, 0);
    let data = convert(engine, kind_of(K), &value, &argument(args, 1))?;
    data.value(engine)
}

fn compare<const K: u8>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let kind = kind_of(K);
    let one = convert(engine, kind, &argument(args, 0), &Value::Undefined)?;
    let two = convert(engine, kind, &argument(args, 1), &Value::Undefined)?;
    let key = |t: &Temporal| match kind {
        Kind::Instant | Kind::Zoned => t.epoch,
        Kind::Time => t.time,
        _ => Point::local(t.date, t.time),
    };
    Ok(Value::Number(key(&one).cmp(&key(&two)) as i8 as f64))
}

fn equals<const K: u8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let one = this::<K>(engine, &object)?;
    let two = convert(engine, kind_of(K), &argument(args, 0), &Value::Undefined)?;
    let same = match kind_of(K) {
        Kind::Instant => one.epoch == two.epoch,
        Kind::Zoned => one.epoch == two.epoch && zone::same(one.zone, two.zone),
        _ => one.date == two.date && one.time == two.time,
    };
    Ok(Value::Bool(same))
}

// ------------------------------------------------------------------- getters

fn number(value: i64) -> Value {
    Value::Number(value as f64)
}

/// A date or time field, by position in `FIELDS`.
fn field<const K: u8, const F: usize>(engine: &mut Engine, object: Value, _: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    let date = data.date;
    let time = time_fields(data.time);
    Ok(match F {
        0 => Value::str("iso8601"),
        1 | 2 => Value::Undefined,
        3 => number(date.year),
        4 => number(date.month),
        5 => Value::str(&format!("M{:02}", date.month)),
        6 => number(date.day),
        7..=12 => number(time[F - 7]),
        13 => number(date.week_day()),
        14 => number(date.day_of_year()),
        15 => number(date.week().0),
        16 => number(date.week().1),
        17 => number(7),
        18 => number(days_in_month(date.year, date.month)),
        19 => number(if leap(date.year) { 366 } else { 365 }),
        20 => number(12),
        21 => Value::Bool(leap(date.year)),
        22 => Value::Number(data.epoch.div_euclid(1_000_000) as f64),
        23 => crate::bigint::value(data.epoch),
        24 => Value::str(&zone::id(data.zone)),
        25 => Value::str(&offset_text(point::offset_ns(data.zone, data.epoch))),
        26 => Value::Number(point::offset_ns(data.zone, data.epoch) as f64),
        _ => {
            let today = start_of_day(data.zone, date)?;
            let next = Date::from_days(date.days() + 1);
            let tomorrow = start_of_day(data.zone, next)?;
            Value::Number(duration::ratio(tomorrow - today, SIZE[HOUR]))
        }
    })
}

const FIELDS: [&str; 28] = [
    "calendarId",
    "era",
    "eraYear",
    "year",
    "month",
    "monthCode",
    "day",
    "hour",
    "minute",
    "second",
    "millisecond",
    "microsecond",
    "nanosecond",
    "dayOfWeek",
    "dayOfYear",
    "weekOfYear",
    "yearOfWeek",
    "daysInWeek",
    "daysInMonth",
    "daysInYear",
    "monthsInYear",
    "inLeapYear",
    "epochMilliseconds",
    "epochNanoseconds",
    "timeZoneId",
    "offset",
    "offsetNanoseconds",
    "hoursInDay",
];

macro_rules! fields {
    ($k:expr, $($f:literal)*) => {
        [$(($f, field::<$k, $f> as NativeFn)),*]
    };
}

fn all_fields<const K: u8>() -> [(usize, NativeFn); 28] {
    fields!(K, 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27)
}

fn has_field(kind: Kind, field: usize) -> bool {
    let date = field <= 6 || (13..=21).contains(&field);
    match kind {
        Kind::Date => date,
        Kind::DateTime => date || (7..=12).contains(&field),
        Kind::Time => (7..=12).contains(&field),
        Kind::YearMonth => matches!(field, 0..=5 | 18..=21),
        Kind::MonthDay => matches!(field, 0 | 5 | 6),
        Kind::Instant => matches!(field, 22 | 23),
        Kind::Zoned => true,
    }
}

// ------------------------------------------------------------------- strings

pub(crate) fn offset_text(nanos: i128) -> String {
    let sign = if nanos < 0 { '-' } else { '+' };
    let nanos = nanos.abs();
    let mut out = format!("{sign}{}", iso::time_text(nanos, Some(-1)));
    if nanos % SIZE[MINUTE] != 0 {
        out = format!("{sign}{}", iso::time_text(nanos, None));
    }
    out
}

struct Print {
    precision: Option<i32>,
    step: i128,
    mode: String,
    calendar: String,
    zone: String,
    offset: bool,
}

impl Default for Print {
    fn default() -> Print {
        Print {
            precision: None,
            step: 1,
            mode: String::from("trunc"),
            calendar: String::from("auto"),
            zone: String::from("auto"),
            offset: true,
        }
    }
}

fn format_text(data: &Temporal, print: &Print, zone: Option<Zone>) -> Result<String, JsError> {
    let annotation = |name: &str| match name {
        "always" => "[u-ca=iso8601]",
        "critical" => "[!u-ca=iso8601]",
        _ => "",
    };
    let calendar = annotation(&print.calendar);
    let kind = data.kind;
    Ok(match kind {
        Kind::Date => format!("{}{calendar}", date_text(data.date)),
        Kind::YearMonth | Kind::MonthDay => {
            let full = !calendar.is_empty();
            let text = if full {
                date_text(data.date)
            } else if kind == Kind::MonthDay {
                format!("{:02}-{:02}", data.date.month, data.date.day)
            } else {
                format!("{}-{:02}", year_text(data.date.year), data.date.month)
            };
            format!("{text}{calendar}")
        }
        Kind::Time => {
            let time = iso::round(data.time, print.step, &print.mode).rem_euclid(DAY_NS);
            iso::time_text(time, print.precision)
        }
        Kind::DateTime => {
            let local = iso::round(Point::local(data.date, data.time), print.step, &print.mode);
            let date = Date::from_days(local.div_euclid(DAY_NS) as i64);
            let time = local.rem_euclid(DAY_NS);
            Temporal::new(Kind::DateTime, date, time).check()?;
            format!(
                "{}T{}{calendar}",
                date_text(date),
                iso::time_text(time, print.precision)
            )
        }
        Kind::Instant | Kind::Zoned => {
            let epoch = iso::round_up_from_floor(data.epoch, print.step, &print.mode);
            let zone = if kind == Kind::Zoned {
                Some(data.zone)
            } else {
                zone
            };
            let shown = Point::zoned(zone.unwrap_or(zone::UTC), check_instant(epoch)?);
            let offset = point::offset_ns(zone.unwrap_or(zone::UTC), epoch);
            let mut out = format!(
                "{}T{}",
                date_text(shown.date),
                iso::time_text(shown.time, print.precision)
            );
            if zone.is_none() {
                out.push('Z');
            } else if print.offset {
                out.push_str(&offset_text(iso::round(offset, SIZE[MINUTE], "halfExpand")));
            }
            if kind == Kind::Zoned {
                if print.zone != "never" {
                    let mark = if print.zone == "critical" { "!" } else { "" };
                    out.push_str(&format!("[{mark}{}]", zone::id(data.zone)));
                }
                out.push_str(calendar);
            }
            out
        }
    })
}

fn to_string<const K: u8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    let kind = data.kind;
    let bag = options(engine, argument(args, 0))?;
    let mut print = Print::default();
    let mut zone = None;
    let dated = !matches!(kind, Kind::Time | Kind::Instant);
    let timed = !matches!(kind, Kind::Date | Kind::YearMonth | Kind::MonthDay);
    // Read in alphabetical order.
    if dated {
        let names = ["auto", "always", "never", "critical"];
        if let Some(value) = choice(engine, &bag, "calendarName", &names)? {
            print.calendar = value;
        }
    }
    let mut digits = None;
    if timed {
        digits = digits_option(engine, &bag)?;
    }
    if kind == Kind::Zoned
        && let Some(value) = choice(engine, &bag, "offset", &["auto", "never"])?
    {
        print.offset = value == "auto";
    }
    if timed {
        print.mode = mode_option(engine, &bag, "trunc")?;
        let smallest = unit_option(engine, &bag, "smallestUnit", false)?.flatten();
        if kind == Kind::Instant {
            let value = read(engine, &bag, "timeZone")?;
            if value != Value::Undefined {
                zone = Some(to_zone(engine, &value)?);
            }
        }
        if kind == Kind::Zoned {
            let names = ["auto", "never", "critical"];
            if let Some(value) = choice(engine, &bag, "timeZoneName", &names)? {
                print.zone = value;
            }
        }
        if smallest.is_some_and(|u| u < MINUTE) {
            return fail("RangeError: invalid smallestUnit");
        }
        (print.precision, print.step) = precision(smallest, digits);
    }
    Ok(Value::str(&format_text(&data, &print, zone)?))
}

fn to_json<const K: u8>(engine: &mut Engine, object: Value, _: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    Ok(Value::str(&format_text(&data, &Print::default(), None)?))
}

fn to_locale_string<const K: u8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    use crate::intl::date::{DateFormat, Show};
    let data = this::<K>(engine, &object)?;
    let (locales, bag) = (argument(args, 0), argument(args, 1));
    let (required, defaults) = match data.kind {
        Kind::Date => (Show::Date, Show::Date),
        Kind::Time => (Show::Time, Show::Time),
        Kind::YearMonth => (Show::YearMonth, Show::YearMonth),
        Kind::MonthDay => (Show::MonthDay, Show::MonthDay),
        _ => (Show::All, Show::All),
    };
    let mut format = DateFormat::new(engine, &locales, &bag, required, defaults)?;
    let epoch = match data.kind {
        Kind::Instant => data.epoch,
        Kind::Zoned => {
            format.zone = data.zone;
            data.epoch
        }
        _ => {
            format.zone = zone::UTC;
            Point::local(data.date, data.time)
        }
    };
    let millis = epoch.div_euclid(1_000_000) as f64;
    Ok(Value::str(&format.format(millis)?))
}

// ---------------------------------------------------------------- arithmetic

fn add<const K: u8, const SIGN: i8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    let fields = duration::to_fields(engine, &argument(args, 0))?;
    let fields = fields.map(|f| f * f64::from(SIGN) + 0.0);
    let kind = data.kind;
    let mut reject = false;
    if !matches!(kind, Kind::Instant | Kind::Time) {
        let bag = options(engine, argument(args, 1))?;
        reject = overflow(engine, &bag)?;
    }
    let date = [0, 1, 2, 3].map(|i| fields[i] as i64);
    let time: i128 = (HOUR..10).map(|u| fields[u] as i128 * SIZE[u]).sum();
    let out = match kind {
        Kind::Instant => {
            if fields[..HOUR].iter().any(|f| *f != 0.0) {
                return fail("RangeError: an instant has no calendar");
            }
            Temporal::instant(check_instant(data.epoch + time)?)
        }
        Kind::Zoned => {
            let moved = Point::zoned(data.zone, data.epoch).add(date, time, reject)?;
            Temporal::zoned(data.zone, moved.instant)
        }
        Kind::Time => Temporal::new(kind, data.date, (data.time + time).rem_euclid(DAY_NS)),
        Kind::DateTime => {
            let moved = Point::plain(data.date, data.time).add(date, time, reject)?;
            Temporal::new(kind, moved.date, moved.time)
        }
        Kind::Date => {
            // Time units only count as whole days.
            let mut date = date;
            date[3] += (time / DAY_NS) as i64;
            let moved = Point::plain(data.date, 0).add(date, 0, reject)?;
            Temporal::new(kind, moved.date, 0)
        }
        _ => {
            if fields[WEEK..].iter().any(|f| *f != 0.0) {
                return fail("RangeError: only years and months apply to a year and month");
            }
            let moved = data.date.add(date[0], date[1], 0, reject)?;
            Temporal::new(kind, Date { day: 1, ..moved }, 0)
        }
    };
    out.value(engine)
}

fn until<const K: u8, const SINCE: bool>(
    engine: &mut Engine,
    object: Value,
    args: &[Value],
) -> Res {
    let data = this::<K>(engine, &object)?;
    let kind = data.kind;
    let other = convert(engine, kind, &argument(args, 0), &Value::Undefined)?;
    let bag = options(engine, argument(args, 1))?;
    let largest = unit_option(engine, &bag, "largestUnit", true)?.flatten();
    let increment = increment_option(engine, &bag)?;
    let mut mode = mode_option(engine, &bag, "trunc")?;
    let smallest = unit_option(engine, &bag, "smallestUnit", false)?.flatten();
    if SINCE {
        mode = match mode.as_str() {
            "ceil" => "floor".into(),
            "floor" => "ceil".into(),
            "halfCeil" => "halfFloor".into(),
            "halfFloor" => "halfCeil".into(),
            _ => mode,
        };
    }
    let (first, last, normal, usual) = match kind {
        Kind::Date => (YEAR, DAY, DAY, DAY),
        Kind::DateTime => (YEAR, NANOSECOND, NANOSECOND, DAY),
        Kind::Zoned => (YEAR, NANOSECOND, NANOSECOND, HOUR),
        Kind::Time => (HOUR, NANOSECOND, NANOSECOND, HOUR),
        Kind::Instant => (HOUR, NANOSECOND, NANOSECOND, SECOND),
        _ => (YEAR, MONTH, MONTH, YEAR),
    };
    let allowed =
        |unit: usize| (first..=last).contains(&unit) && !(kind == Kind::YearMonth && unit > MONTH);
    let smallest = smallest.unwrap_or(normal);
    let largest = largest.unwrap_or(usual.min(smallest));
    if !allowed(smallest) || !allowed(largest) || largest > smallest {
        return fail("RangeError: invalid unit for this difference");
    }
    check_increment(smallest, increment, false)?;
    let rounding = Rounding {
        largest,
        smallest,
        increment,
        mode,
    };
    let (start, end) = match kind {
        Kind::Instant => {
            let at = |t: &Temporal| Point::plain(Date::from_days(0), t.epoch);
            (at(&data), at(&other))
        }
        Kind::Zoned => {
            if largest <= DAY && !zone::same(data.zone, other.zone) {
                return fail("RangeError: the two time zones differ");
            }
            (
                Point::zoned(data.zone, data.epoch),
                Point::zoned(data.zone, other.epoch),
            )
        }
        _ => (
            Point::plain(data.date, data.time),
            Point::plain(other.date, other.time),
        ),
    };
    let mut fields = if matches!(kind, Kind::Instant | Kind::Time) {
        let ns = iso::round(
            end.epoch() - start.epoch(),
            SIZE[smallest] * increment,
            &rounding.mode,
        );
        duration::balance([0; 4], ns, largest)?
    } else {
        point::difference(&start, &end, &rounding)?
    };
    if SINCE {
        fields = fields.map(|f| -f + 0.0);
    }
    Ok(make_duration(engine, fields))
}

fn round<const K: u8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    let kind = data.kind;
    let bag = match argument(args, 0) {
        Value::Undefined => return fail("TypeError: round needs options"),
        Value::Str(unit) => shorthand(engine, "smallestUnit", unit),
        value => options(engine, value)?,
    };
    let increment = increment_option(engine, &bag)?;
    let mode = mode_option(engine, &bag, "halfExpand")?;
    let Some(unit) = unit_option(engine, &bag, "smallestUnit", false)?.flatten() else {
        return fail("RangeError: round needs smallestUnit");
    };
    let first = if matches!(kind, Kind::DateTime | Kind::Zoned) {
        DAY
    } else {
        HOUR
    };
    if unit < first {
        return fail("RangeError: invalid smallestUnit");
    }
    if kind == Kind::Instant {
        // Any step that divides a day.
        let step = SIZE[unit] * increment;
        if step > DAY_NS || DAY_NS % step != 0 {
            return fail("RangeError: invalid roundingIncrement for that unit");
        }
        let epoch = iso::round_up_from_floor(data.epoch, step, &mode);
        return Temporal::instant(check_instant(epoch)?).value(engine);
    }
    if unit == DAY && increment != 1 {
        return fail("RangeError: invalid roundingIncrement for days");
    }
    check_increment(unit, increment, false)?;
    let step = SIZE[unit] * increment;
    let out = match kind {
        Kind::Time => Temporal::new(
            kind,
            data.date,
            iso::round(data.time, step, &mode).rem_euclid(DAY_NS),
        ),
        Kind::DateTime => {
            let total = iso::round(data.time, step, &mode);
            let days = data.date.days() + (total / DAY_NS) as i64;
            Temporal::new(kind, Date::from_days(days), total % DAY_NS)
        }
        _ if unit == DAY => {
            let start = start_of_day(data.zone, data.date)?;
            let next = Date::from_days(data.date.days() + 1);
            let end = start_of_day(data.zone, next)?;
            let done = data.epoch - start;
            let rounded = iso::round(done, end - start, &mode);
            Temporal::zoned(data.zone, check_instant(start + rounded)?)
        }
        _ => {
            let total = iso::round(data.time, step, &mode);
            let days = data.date.days() + (total / DAY_NS) as i64;
            let offset = point::offset_ns(data.zone, data.epoch);
            let choices = Choices {
                disambiguation: "compatible".into(),
                offset: "prefer".into(),
                reject: false,
            };
            let epoch = interpret(
                data.zone,
                Date::from_days(days),
                Some(total % DAY_NS),
                Some(offset),
                false,
                &choices,
                false,
            )?;
            Temporal::zoned(data.zone, epoch)
        }
    };
    out.value(engine)
}

// ---------------------------------------------------------------------- with

fn with<const K: u8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    let kind = data.kind;
    let fields = argument(args, 0);
    if !is_object(engine, &fields) || slots::<Temporal>(engine, &fields).is_some() {
        return fail("TypeError: with needs a plain object");
    }
    for name in ["calendar", "timeZone"] {
        if engine.read(&fields, name)? != Value::Undefined {
            return fail(format!("TypeError: with does not take {name}"));
        }
    }
    let mut wants = wants(kind);
    wants.zoned = false;
    let mut bag = read_bag(engine, &fields, wants)?;
    if kind == Kind::Zoned {
        let value = engine.read(&fields, "offset")?;
        if value != Value::Undefined {
            let text = engine.text_of(&value)?;
            bag.offset = Some(parse_offset(&text)?);
        }
    }
    if bag.day.is_none()
        && bag.month.is_none()
        && bag.month_code.is_none()
        && bag.year.is_none()
        && bag.offset.is_none()
        && bag.time.iter().all(Option::is_none)
    {
        return fail("TypeError: with needs at least one field");
    }
    let picked = choices(engine, &argument(args, 1), kind, "prefer")?;
    let time = bag.time_of_day(data.time, picked.reject)?;
    let mut merged = bag.clone();
    if wants.year {
        merged.year = bag.year.or(Some(data.date.year));
    }
    if bag.month.is_none() && bag.month_code.is_none() {
        merged.month = Some(data.date.month);
    }
    merged.day = bag.day.or(Some(data.date.day));
    let date = if kind == Kind::Time {
        data.date
    } else {
        merged.date(kind, picked.reject)?
    };
    let out = if kind == Kind::Zoned {
        let offset = bag
            .offset
            .unwrap_or_else(|| point::offset_ns(data.zone, data.epoch));
        let epoch = interpret(
            data.zone,
            date,
            Some(time),
            Some(offset),
            false,
            &picked,
            false,
        )?;
        Temporal::zoned(data.zone, epoch)
    } else {
        Temporal::new(kind, date, time)
    };
    out.value(engine)
}

/// `PlainTime`, or midnight when absent.
fn time_or_midnight(engine: &mut Engine, value: &Value) -> Result<Option<i128>, JsError> {
    if *value == Value::Undefined {
        return Ok(None);
    }
    Ok(Some(
        convert(engine, Kind::Time, value, &Value::Undefined)?.time,
    ))
}

fn with_plain_time<const K: u8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    let time = time_or_midnight(engine, &argument(args, 0))?;
    let out = if data.kind == Kind::Zoned {
        let epoch = match time {
            Some(time) => {
                point::disambiguate(data.zone, Point::local(data.date, time), "compatible")?
            }
            None => start_of_day(data.zone, data.date)?,
        };
        Temporal::zoned(data.zone, epoch)
    } else {
        Temporal::new(data.kind, data.date, time.unwrap_or(0))
    };
    out.value(engine)
}

fn with_calendar<const K: u8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    let calendar = argument(args, 0);
    if calendar == Value::Undefined {
        return fail("TypeError: a calendar is required");
    }
    check_calendar(engine, &calendar)?;
    data.value(engine)
}

fn with_time_zone(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<ZONED>(engine, &object)?;
    let zone = to_zone(engine, &argument(args, 0))?;
    Temporal::zoned(zone, data.epoch).value(engine)
}

// --------------------------------------------------------------- conversions

/// `to<Type>`, `T` being the target.
fn to<const K: u8, const T: u8>(engine: &mut Engine, object: Value, _: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    let kind = kind_of(T);
    let (date, time) = (data.date, data.time);
    let out = match kind {
        Kind::Instant => Temporal::instant(data.epoch),
        Kind::Time => Temporal::new(kind, Date::from_days(0), time),
        Kind::YearMonth => Temporal::new(kind, Date { day: 1, ..date }, 0),
        Kind::MonthDay => Temporal::new(kind, Date { year: 1972, ..date }, 0),
        Kind::Date => Temporal::new(kind, date, 0),
        _ => Temporal::new(kind, date, time),
    };
    out.value(engine)
}

fn date_to_date_time(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<PLAIN_DATE>(engine, &object)?;
    let time = time_or_midnight(engine, &argument(args, 0))?;
    Temporal::new(Kind::DateTime, data.date, time.unwrap_or(0)).value(engine)
}

fn date_to_zoned(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<PLAIN_DATE>(engine, &object)?;
    let item = argument(args, 0);
    let (zone, time) = if is_object(engine, &item) {
        let value = engine.read(&item, "timeZone")?;
        if value == Value::Undefined {
            (to_zone(engine, &item)?, Value::Undefined)
        } else {
            let zone = to_zone(engine, &value)?;
            (zone, engine.read(&item, "plainTime")?)
        }
    } else {
        (to_zone(engine, &item)?, Value::Undefined)
    };
    let epoch = match time_or_midnight(engine, &time)? {
        Some(time) => point::disambiguate(zone, Point::local(data.date, time), "compatible")?,
        None => start_of_day(zone, data.date)?,
    };
    Temporal::zoned(zone, epoch).value(engine)
}

fn date_time_to_zoned(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<DATE_TIME>(engine, &object)?;
    let zone = to_zone(engine, &argument(args, 0))?;
    let bag = options(engine, argument(args, 1))?;
    let how = ["compatible", "earlier", "later", "reject"];
    let how = choice(engine, &bag, "disambiguation", &how)?;
    let how = how.unwrap_or_else(|| "compatible".into());
    let epoch = point::disambiguate(zone, Point::local(data.date, data.time), &how)?;
    Temporal::zoned(zone, epoch).value(engine)
}

fn instant_to_zoned(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<INSTANT>(engine, &object)?;
    let zone = to_zone(engine, &argument(args, 0))?;
    Temporal::zoned(zone, data.epoch).value(engine)
}

/// `toPlainDate` of a year and month, or of a month and day.
fn partial_to_date<const K: u8>(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<K>(engine, &object)?;
    let item = argument(args, 0);
    if !is_object(engine, &item) {
        return fail("TypeError: an object is required");
    }
    let name = if data.kind == Kind::YearMonth {
        "day"
    } else {
        "year"
    };
    let value = engine.read(&item, name)?;
    if value == Value::Undefined {
        return fail(format!("TypeError: {name} is required"));
    }
    let number = finite(engine, &value)?;
    let (year, day) = if data.kind == Kind::YearMonth {
        if number < 1 {
            return fail("RangeError: day must be positive");
        }
        (data.date.year, number)
    } else {
        (number, data.date.day)
    };
    let date = Date::regulate(year, data.date.month, day, false)?;
    Temporal::new(Kind::Date, date, 0).value(engine)
}

fn start_of_day_method(engine: &mut Engine, object: Value, _: &[Value]) -> Res {
    let data = this::<ZONED>(engine, &object)?;
    let epoch = start_of_day(data.zone, data.date)?;
    Temporal::zoned(data.zone, epoch).value(engine)
}

fn transition(engine: &mut Engine, object: Value, args: &[Value]) -> Res {
    let data = this::<ZONED>(engine, &object)?;
    let bag = match argument(args, 0) {
        Value::Undefined => return fail("TypeError: direction is required"),
        Value::Str(text) => shorthand(engine, "direction", text),
        value => options(engine, value)?,
    };
    let Some(direction) = choice(engine, &bag, "direction", &["next", "previous"])? else {
        return fail("RangeError: direction is required");
    };
    let next = direction == "next";
    // The instant may lie between two milliseconds.
    let millis = if next {
        data.epoch.div_euclid(1_000_000)
    } else {
        (data.epoch + 999_999).div_euclid(1_000_000)
    };
    match zone::transition(data.zone, millis as i64, next) {
        Some(at) => Temporal::zoned(data.zone, i128::from(at) * 1_000_000).value(engine),
        None => Ok(Value::Null),
    }
}

fn from_milliseconds(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let number = engine.number_of(&argument(args, 0))?;
    if !number.is_finite() || crate::math::trunc(number) != number {
        return fail("RangeError: an integer number of milliseconds is required");
    }
    let number = number.clamp(-1e18, 1e18);
    Temporal::instant(check_instant(number as i128 * 1_000_000)?).value(engine)
}

fn from_nanoseconds(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let epoch = epoch_argument(engine, &argument(args, 0))?;
    Temporal::instant(epoch).value(engine)
}

// ----------------------------------------------------------------------- Now

fn now_ns(engine: &mut Engine) -> i128 {
    engine.script_ms() as i128 * 1_000_000
}

fn now<const K: u8>(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let epoch = now_ns(engine);
    if K == INSTANT {
        return Temporal::instant(epoch).value(engine);
    }
    let zone = match argument(args, 0) {
        Value::Undefined => zone::UTC,
        value => to_zone(engine, &value)?,
    };
    let point = Point::zoned(zone, epoch);
    let out = match kind_of(K) {
        Kind::Zoned => Temporal::zoned(zone, epoch),
        Kind::Date => Temporal::new(Kind::Date, point.date, 0),
        kind => Temporal::new(kind, point.date, point.time),
    };
    out.value(engine)
}

fn zone_id(_: &mut Engine, _: Value, _: &[Value]) -> Res {
    Ok(Value::str(&crate::zone::id(crate::zone::local())))
}

// ------------------------------------------------------------------- install

/// The class of `kind` with the methods every type has and the ones given.
fn define<const K: u8>(engine: &mut Engine, temporal: ObjId, length: u8, list: &[Method]) {
    let kind = kind_of(K);
    let tag = format!("Temporal.{}", kind.name());
    let (id, prototype) = class(engine, temporal, kind.name(), length, construct::<K>, &tag);
    methods(engine, id, &[("from", 1, from::<K>)]);
    if kind != Kind::MonthDay {
        methods(engine, id, &[("compare", 2, compare::<K>)]);
    }
    methods(
        engine,
        prototype,
        &[
            ("equals", 1, equals::<K>),
            ("toString", 0, to_string::<K>),
            ("toJSON", 0, to_json::<K>),
            ("toLocaleString", 0, to_locale_string::<K>),
            ("valueOf", 0, value_of),
        ],
    );
    methods(engine, prototype, list);
    for (field, code) in all_fields::<K>() {
        if has_field(kind, field) {
            getter(engine, prototype, FIELDS[field], code);
        }
    }
}

/// `add`, `subtract`, `until` and `since`.
fn arithmetic<const K: u8>() -> [Method; 4] {
    [
        ("add", 1, add::<K, 1>),
        ("subtract", 1, add::<K, -1>),
        ("until", 1, until::<K, false>),
        ("since", 1, until::<K, true>),
    ]
}

pub(super) fn install(engine: &mut Engine, temporal: ObjId) {
    let mut list: Vec<Method> = arithmetic::<PLAIN_DATE>().to_vec();
    list.extend_from_slice(&[
        ("with", 1, with::<PLAIN_DATE> as NativeFn),
        ("withCalendar", 1, with_calendar::<PLAIN_DATE>),
        ("toPlainDateTime", 0, date_to_date_time),
        ("toPlainYearMonth", 0, to::<PLAIN_DATE, YEAR_MONTH>),
        ("toPlainMonthDay", 0, to::<PLAIN_DATE, MONTH_DAY>),
        ("toZonedDateTime", 1, date_to_zoned),
    ]);
    define::<PLAIN_DATE>(engine, temporal, 3, &list);

    let mut list: Vec<Method> = arithmetic::<DATE_TIME>().to_vec();
    list.extend_from_slice(&[
        ("with", 1, with::<DATE_TIME> as NativeFn),
        ("withPlainTime", 0, with_plain_time::<DATE_TIME>),
        ("withCalendar", 1, with_calendar::<DATE_TIME>),
        ("round", 1, round::<DATE_TIME>),
        ("toPlainDate", 0, to::<DATE_TIME, PLAIN_DATE>),
        ("toPlainTime", 0, to::<DATE_TIME, PLAIN_TIME>),
        ("toZonedDateTime", 1, date_time_to_zoned),
    ]);
    define::<DATE_TIME>(engine, temporal, 3, &list);

    let mut list: Vec<Method> = arithmetic::<PLAIN_TIME>().to_vec();
    list.extend_from_slice(&[
        ("with", 1, with::<PLAIN_TIME> as NativeFn),
        ("round", 1, round::<PLAIN_TIME>),
    ]);
    define::<PLAIN_TIME>(engine, temporal, 0, &list);

    let mut list: Vec<Method> = arithmetic::<YEAR_MONTH>().to_vec();
    list.extend_from_slice(&[
        ("with", 1, with::<YEAR_MONTH> as NativeFn),
        ("toPlainDate", 1, partial_to_date::<YEAR_MONTH>),
    ]);
    define::<YEAR_MONTH>(engine, temporal, 2, &list);

    define::<MONTH_DAY>(
        engine,
        temporal,
        2,
        &[
            ("with", 1, with::<MONTH_DAY>),
            ("toPlainDate", 1, partial_to_date::<MONTH_DAY>),
        ],
    );

    let mut list: Vec<Method> = arithmetic::<INSTANT>().to_vec();
    list.extend_from_slice(&[
        ("round", 1, round::<INSTANT> as NativeFn),
        ("toZonedDateTimeISO", 1, instant_to_zoned),
    ]);
    define::<INSTANT>(engine, temporal, 1, &list);
    if let Some(prototype) = intrinsic(engine, "Instant")
        && let Value::Object(id) = engine.heap().get_property(prototype, "constructor")
    {
        methods(
            engine,
            id,
            &[
                ("fromEpochMilliseconds", 1, from_milliseconds),
                ("fromEpochNanoseconds", 1, from_nanoseconds),
            ],
        );
    }

    let mut list: Vec<Method> = arithmetic::<ZONED>().to_vec();
    list.extend_from_slice(&[
        ("with", 1, with::<ZONED> as NativeFn),
        ("withPlainTime", 0, with_plain_time::<ZONED>),
        ("withTimeZone", 1, with_time_zone),
        ("withCalendar", 1, with_calendar::<ZONED>),
        ("round", 1, round::<ZONED>),
        ("startOfDay", 0, start_of_day_method),
        ("getTimeZoneTransition", 1, transition),
        ("toInstant", 0, to::<ZONED, INSTANT>),
        ("toPlainDate", 0, to::<ZONED, PLAIN_DATE>),
        ("toPlainTime", 0, to::<ZONED, PLAIN_TIME>),
        ("toPlainDateTime", 0, to::<ZONED, DATE_TIME>),
    ]);
    define::<ZONED>(engine, temporal, 2, &list);

    let namespace = namespace(engine, "Temporal.Now");
    hidden(engine, temporal, "Now", Value::Object(namespace));
    methods(
        engine,
        namespace,
        &[
            ("instant", 0, now::<INSTANT>),
            ("timeZoneId", 0, zone_id),
            ("plainDateISO", 0, now::<PLAIN_DATE>),
            ("plainTimeISO", 0, now::<PLAIN_TIME>),
            ("plainDateTimeISO", 0, now::<DATE_TIME>),
            ("zonedDateTimeISO", 0, now::<ZONED>),
        ],
    );
}
