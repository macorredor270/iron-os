//! `Date`: time values, parsing, setters and the text forms.
//! Local time is that of the machine's zone (`zone::set_local`).

use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

use crate::JsError;
use crate::value::{Object, Value};
use crate::vm::{Engine, Hint, NativeFn};

const DAY: f64 = 86_400_000.0;
const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Year, month (from 0), day, hours, minutes, seconds, milliseconds.
type Fields = [f64; 7];

/// Days since the epoch to a civil (year, month from 1, day) date.
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468
}

/// `time` must be finite, as every stored time value is (or NaN).
fn fields(time: f64) -> Fields {
    let millis = time as i64;
    let rest = millis.rem_euclid(DAY as i64);
    let (year, month, day) = civil_from_days(millis.div_euclid(DAY as i64));
    [
        year,
        month - 1,
        day,
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1_000 % 60,
        rest % 1_000,
    ]
    .map(|field| field as f64)
}

/// An instant as the local clock shows it.
fn to_local(time: f64) -> f64 {
    if time.is_nan() {
        return time;
    }
    time + crate::zone::local_offset(time as i64) as f64 * 60_000.0
}

/// The instant at which the local clock shows `time`.
fn from_local(time: f64) -> f64 {
    if time.is_nan() {
        return time;
    }
    // The offset in force depends on the instant that is being looked for.
    let offset = |at: f64| crate::zone::local_offset(at as i64) as f64 * 60_000.0;
    let guess = time - offset(time);
    clip(time - offset(guess))
}

fn week_day(time: f64) -> usize {
    ((time as i64).div_euclid(DAY as i64) + 4).rem_euclid(7) as usize
}

/// Out-of-range fields carry over: month 12 is January of the next year.
fn time_from(fields: Fields) -> f64 {
    // Larger values are out of range whatever the other fields say.
    if fields.iter().any(|field| !(-1e15..=1e15).contains(field)) {
        return f64::NAN;
    }
    let [year, month, day, hours, minutes, seconds, millis] = fields.map(|field| field as i64);
    if !(-400_000..=400_000).contains(&(year + month / 12)) {
        return f64::NAN;
    }
    let first = days_from_civil(year + month.div_euclid(12), month.rem_euclid(12) + 1, 1);
    clip(
        (first + day - 1) as f64 * DAY
            + hours as f64 * 3_600_000.0
            + minutes as f64 * 60_000.0
            + seconds as f64 * 1_000.0
            + millis as f64,
    )
}

/// The range the language allows; anything else is an invalid date.
fn clip(time: f64) -> f64 {
    if (-8.64e15..=8.64e15).contains(&time) {
        time as i64 as f64
    } else {
        f64::NAN
    }
}

pub fn to_iso(time: f64) -> String {
    let [year, month, day, hours, minutes, seconds, millis] = fields(time).map(|f| f as i64);
    let year = match year {
        0..=9999 => format!("{year:04}"),
        _ => format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs()),
    };
    format!(
        "{year}-{:02}-{day:02}T{hours:02}:{minutes:02}:{seconds:02}.{millis:03}Z",
        month + 1
    )
}

fn date_text(time: f64) -> String {
    let [year, month, day, ..] = fields(time).map(|f| f as i64);
    let sign = if year < 0 { "-" } else { "" };
    format!(
        "{} {} {day:02} {sign}{:04}",
        DAYS[week_day(time)],
        MONTHS[month as usize],
        year.abs()
    )
}

/// `time` is an instant, not a local time.
fn time_text(time: f64) -> String {
    let [_, _, _, hours, minutes, seconds, _] = fields(to_local(time)).map(|f| f as i64);
    let offset = crate::zone::local_offset(time as i64);
    let sign = if offset < 0 { '-' } else { '+' };
    let name = match crate::zone::abbreviation(time as i64).as_str() {
        "UTC" => String::from("Coordinated Universal Time"),
        "CET" => String::from("Central European Standard Time"),
        "CEST" => String::from("Central European Summer Time"),
        "WET" => String::from("Western European Standard Time"),
        "WEST" => String::from("Western European Summer Time"),
        "GMT" => String::from("Greenwich Mean Time"),
        name => String::from(name),
    };
    format!(
        "{hours:02}:{minutes:02}:{seconds:02} GMT{sign}{:02}{:02} ({name})",
        offset.abs() / 60,
        offset.abs() % 60
    )
}

/// `String(date)`.
pub fn to_text(time: f64) -> String {
    if time.is_nan() {
        return String::from("Invalid Date");
    }
    format!("{} {}", local_date_text(time), time_text(time))
}

fn local_date_text(time: f64) -> String {
    date_text(to_local(time))
}

fn utc_text(time: f64) -> String {
    let [year, month, day, hours, minutes, seconds, _] = fields(time).map(|f| f as i64);
    let sign = if year < 0 { "-" } else { "" };
    format!(
        "{}, {day:02} {} {sign}{:04} {hours:02}:{minutes:02}:{seconds:02} GMT",
        DAYS[week_day(time)],
        MONTHS[month as usize],
        year.abs()
    )
}

/// `Date.parse`: ISO 8601, then the free forms browsers accept.
pub fn parse(text: &str) -> f64 {
    parse_iso(text.trim())
        .or_else(|| parse_free(text))
        .unwrap_or(f64::NAN)
}

/// Exactly `count` digits at the front of `text`.
fn take_digits(text: &mut &str, count: usize) -> Option<f64> {
    let digits = text.get(..count)?;
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    *text = &text[count..];
    digits.parse().ok()
}

fn take(text: &mut &str, prefix: char) -> bool {
    match text.strip_prefix(prefix) {
        Some(rest) => {
            *text = rest;
            true
        }
        None => false,
    }
}

/// The instant of a date at `offset` minutes from UTC, or in the local zone.
fn at_offset(date: Fields, offset: Option<f64>) -> f64 {
    match offset {
        Some(offset) => time_from(date) - offset * 60_000.0,
        None => from_local(time_from(date)),
    }
}

fn parse_iso(text: &str) -> Option<f64> {
    let mut text = text;
    let year = if take(&mut text, '+') {
        take_digits(&mut text, 6)?
    } else if take(&mut text, '-') {
        -take_digits(&mut text, 6)?
    } else {
        take_digits(&mut text, 4)?
    };
    let mut date = [year, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    if take(&mut text, '-') {
        date[1] = take_digits(&mut text, 2)? - 1.0;
        if take(&mut text, '-') {
            date[2] = take_digits(&mut text, 2)?;
        }
    }
    // A date alone is UTC; with a time and no zone it is local.
    let mut offset = Some(0.0);
    if take(&mut text, 'T') || take(&mut text, 't') || take(&mut text, ' ') {
        date[3] = take_digits(&mut text, 2)?;
        if !take(&mut text, ':') {
            return None;
        }
        date[4] = take_digits(&mut text, 2)?;
        if take(&mut text, ':') {
            date[5] = take_digits(&mut text, 2)?;
            if take(&mut text, '.') {
                let count = text.bytes().take_while(u8::is_ascii_digit).count();
                let mut scale = 100.0;
                for digit in text[..count].bytes().take(3) {
                    date[6] += f64::from(digit - b'0') * scale;
                    scale /= 10.0;
                }
                if count == 0 {
                    return None;
                }
                text = &text[count..];
            }
        }
        if text.is_empty() {
            offset = None;
        } else if !(take(&mut text, 'Z') || take(&mut text, 'z')) {
            let sign = match (take(&mut text, '+'), take(&mut text, '-')) {
                (true, _) => 1.0,
                (_, true) => -1.0,
                _ => return None,
            };
            let hours = take_digits(&mut text, 2)?;
            take(&mut text, ':');
            offset = Some(sign * (hours * 60.0 + take_digits(&mut text, 2)?));
        }
    }
    let [_, month, day, hours, minutes, seconds, millis] = date;
    let in_range = (0.0..12.0).contains(&month)
        && (1.0..=31.0).contains(&day)
        && minutes < 60.0
        && seconds < 60.0
        && (hours < 24.0 || hours == 24.0 && minutes + seconds + millis == 0.0);
    (text.is_empty() && in_range).then(|| at_offset(date, offset))
}

/// `25 Dec 1995 13:30 GMT+0200`, `Dec 25, 1995`, `12/25/1995 1:30 PM`.
fn parse_free(text: &str) -> Option<f64> {
    let mut numbers: Vec<f64> = Vec::new();
    let mut month = None;
    let mut clock: Option<Vec<f64>> = None;
    let mut offset = None;
    let mut half = None;
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        if first == '(' {
            // A time zone's name, after its offset.
            rest = rest.find(')').map_or("", |end| &rest[end + 1..]);
        } else if first.is_ascii_digit() {
            let end = rest
                .find(|c: char| !c.is_ascii_digit() && c != ':')
                .unwrap_or(rest.len());
            let word = &rest[..end];
            rest = &rest[end..];
            if word.contains(':') {
                if clock.is_some() {
                    return None;
                }
                let parts: Result<Vec<f64>, _> = word.split(':').map(str::parse).collect();
                clock = Some(parts.ok().filter(|parts| parts.len() <= 3)?);
            } else {
                numbers.push(word.parse().ok()?);
            }
        } else if (first == '+' || first == '-') && clock.is_some() {
            let digits: String = rest[1..]
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == ':')
                .collect();
            rest = &rest[1 + digits.len()..];
            let value: f64 = digits.replace(':', "").parse().ok()?;
            let (hours, minutes) = if digits.len() <= 2 {
                (value, 0.0)
            } else {
                ((value as i64 / 100) as f64, (value as i64 % 100) as f64)
            };
            offset = Some((hours * 60.0 + minutes) * if first == '-' { -1.0 } else { 1.0 });
        } else if first.is_ascii_alphabetic() {
            let end = rest
                .find(|c: char| !c.is_ascii_alphabetic())
                .unwrap_or(rest.len());
            let word = rest[..end].to_ascii_lowercase();
            rest = &rest[end..];
            let named = |names: &[&str]| {
                let start = word.get(..3)?;
                names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(start))
            };
            match word.as_str() {
                "am" => half = Some(0.0),
                "pm" => half = Some(12.0),
                "gmt" | "utc" | "ut" | "z" => offset = offset.or(Some(0.0)),
                "t" => {}
                _ => match named(&MONTHS) {
                    Some(index) => month = Some(index as f64),
                    None => {
                        named(&DAYS)?;
                    }
                },
            }
        } else {
            rest = &rest[first.len_utf8()..];
        }
    }
    let (year, month, day) = match (month, numbers.as_slice()) {
        (Some(month), [day, year]) if *day <= 31.0 => (*year, month, *day),
        (Some(month), [year, day]) => (*year, month, *day),
        (Some(month), [year]) if *year > 31.0 => (*year, month, 1.0),
        (None, [year, month, day]) if *year > 31.0 => (*year, month - 1.0, *day),
        (None, [month, day, year]) => (*year, month - 1.0, *day),
        _ => return None,
    };
    if !(0.0..12.0).contains(&month) || !(1.0..=31.0).contains(&day) {
        return None;
    }
    let year = match year {
        y if y < 50.0 => y + 2000.0,
        y if y < 100.0 => y + 1900.0,
        y => y,
    };
    let clock = clock.unwrap_or_default();
    let part = |index: usize| clock.get(index).copied().unwrap_or(0.0);
    let hours = match half {
        Some(_) if !(1.0..=12.0).contains(&part(0)) => return None,
        Some(half) => part(0) % 12.0 + half,
        None => part(0),
    };
    if hours > 24.0 || part(1) >= 60.0 || part(2) >= 60.0 {
        return None;
    }
    Some(at_offset(
        [year, month, day, hours, part(1), part(2), 0.0],
        offset,
    ))
}

// ------------------------------------------------------------- the constructor

/// The arguments of `new Date(y, m, …)` and `Date.UTC(y, m, …)`.
fn from_arguments(engine: &mut Engine, args: &[Value]) -> Result<f64, JsError> {
    let mut date = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    for (field, value) in date.iter_mut().zip(args) {
        *field = engine.number_of(value)?;
    }
    if date[0] > -1.0 && date[0] < 100.0 {
        date[0] = (date[0] as i64 + 1900) as f64;
    }
    Ok(time_from(date))
}

pub fn constructor(engine: &mut Engine, _: Value, args: &[Value]) -> Result<Value, JsError> {
    // Called without `new`, it is the current time as text.
    if engine.new_target.is_none() {
        return Ok(Value::str(&to_text(engine.script_ms())));
    }
    let time = match args {
        [] => engine.script_ms(),
        [value] => {
            let copied = match value {
                Value::Object(id) => match engine.heap().get(*id) {
                    Some(Object::Date { time }) => Some(*time),
                    _ => None,
                },
                _ => None,
            };
            match copied {
                Some(time) => time,
                None => match engine.primitive_of(value)? {
                    Value::Str(text) => parse(&text),
                    other => clip(engine.number_of(&other)?),
                },
            }
        }
        _ => from_local(from_arguments(engine, args)?),
    };
    Ok(Value::Object(
        engine.heap_mut().alloc(Object::Date { time }),
    ))
}

fn now(engine: &mut Engine, _this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(engine.script_ms()))
}

fn parse_static(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    let text = engine.text_of(args.first().unwrap_or(&Value::Undefined))?;
    Ok(Value::Number(parse(&text)))
}

fn utc(engine: &mut Engine, _this: Value, args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(from_arguments(engine, args)?))
}

/// `Date.prototype[Symbol.toPrimitive]`: no preference reads as text.
pub(crate) fn date_to_primitive(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text_first = match args.first() {
        Some(Value::Str(hint)) if matches!(&**hint, "string" | "default") => Some(true),
        Some(Value::Str(hint)) if &**hint == "number" => Some(false),
        _ => None,
    };
    let Some(text_first) = text_first.filter(|_| engine.is_object(&this)) else {
        return Err(JsError::new(
            "TypeError: not an object, or an unknown hint",
            0,
            0,
        ));
    };
    engine
        .ordinary_to_primitive(&this, text_first)
        .map_err(|unwind| engine.js_error(unwind))
}

pub const STATICS: &[(&str, NativeFn)] = &[("now", now), ("parse", parse_static), ("UTC", utc)];

// ----------------------------------------------------------------- the methods

fn time_of(engine: &Engine, this: &Value) -> Result<f64, JsError> {
    if let Value::Object(id) = this
        && let Some(Object::Date { time }) = engine.heap().get(*id)
    {
        return Ok(*time);
    }
    Err(JsError::new("TypeError: this is not a Date object", 0, 0))
}

fn store(engine: &mut Engine, this: &Value, value: f64) -> Value {
    if let Value::Object(id) = this
        && let Some(Object::Date { time }) = engine.heap_mut().get_mut(*id)
    {
        *time = value;
    }
    Value::Number(value)
}

fn get_time(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    Ok(Value::Number(time_of(engine, &this)?))
}

fn set_time(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    time_of(engine, &this)?;
    let time = engine.number_of(args.first().unwrap_or(&Value::Undefined))?;
    Ok(store(engine, &this, clip(time)))
}

/// `getUTCHours()` and its family; `LOCAL` for `getHours()`.
fn get<const FIELD: usize, const LOCAL: bool>(
    engine: &mut Engine,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let time = time_of(engine, &this)?;
    Ok(Value::Number(if time.is_nan() {
        time
    } else {
        fields(if LOCAL { to_local(time) } else { time })[FIELD]
    }))
}

fn get_day<const LOCAL: bool>(
    engine: &mut Engine,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let time = time_of(engine, &this)?;
    Ok(Value::Number(if time.is_nan() {
        time
    } else {
        week_day(if LOCAL { to_local(time) } else { time }) as f64
    }))
}

fn get_offset(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let time = time_of(engine, &this)?;
    Ok(Value::Number(if time.is_nan() {
        time
    } else {
        // Never `-0`.
        (0 - crate::zone::local_offset(time as i64)) as f64
    }))
}

/// `setMinutes(m, s, ms)` and its family: consecutive fields from `FIRST`, up
/// to the last one of its group (date or time).
fn set<const FIRST: usize, const LOCAL: bool>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let time = time_of(engine, &this)?;
    let end = if FIRST < 3 { 3 } else { 7 };
    let count = args.len().clamp(1, end - FIRST);
    let mut values = vec![f64::NAN; count];
    for (slot, value) in values.iter_mut().zip(args) {
        *slot = engine.number_of(value)?;
    }
    // Only a year can bring an invalid date back.
    let mut date = match (time.is_nan(), FIRST) {
        (true, 0) => fields(0.0),
        (true, _) => return Ok(Value::Number(f64::NAN)),
        (false, _) => fields(if LOCAL { to_local(time) } else { time }),
    };
    date[FIRST..FIRST + count].copy_from_slice(&values);
    let time = time_from(date);
    let time = if LOCAL { from_local(time) } else { time };
    Ok(store(engine, &this, time))
}

macro_rules! text_methods {
    ($($name:ident => $text:expr),* $(,)?) => {$(
        fn $name(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
            let time = time_of(engine, &this)?;
            if time.is_nan() {
                return Ok(Value::str("Invalid Date"));
            }
            Ok(Value::str(&$text(time)))
        }
    )*};
}
text_methods! {
    to_string => to_text,
    to_date_string => local_date_text,
    to_time_string => time_text,
    to_utc_string => utc_text,
}

fn to_iso_string(engine: &mut Engine, this: Value, _args: &[Value]) -> Result<Value, JsError> {
    let time = time_of(engine, &this)?;
    if time.is_nan() {
        return Err(JsError::new("RangeError: Invalid time value", 0, 0));
    }
    Ok(Value::str(&to_iso(time)))
}

/// Generic: any object with a `toISOString`.
fn to_json(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let object = Value::Object(crate::object::to_object(engine, &this)?);
    let time = engine
        .to_primitive(&object, Hint::Number)
        .map_err(|unwind| engine.js_error(unwind))?;
    if matches!(time, Value::Number(time) if !time.is_finite()) {
        return Ok(Value::Null);
    }
    let method = engine.read(&object, "toISOString")?;
    engine.call_function(method, object, Vec::new())
}

fn locale<const SHOW: u8>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    use crate::intl::date::Show;
    let time = time_of(engine, &this)?;
    let (required, defaults) = match SHOW {
        0 => (Show::All, Show::All),
        1 => (Show::Date, Show::Date),
        _ => (Show::Time, Show::Time),
    };
    crate::intl::date::date_to_locale_string(engine, time, args, required, defaults)
}

fn to_temporal_instant(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let time = time_of(engine, &this)?;
    crate::temporal::date_to_instant(engine, time)
}

pub const METHODS: &[(&str, NativeFn)] = &[
    ("toTemporalInstant", to_temporal_instant),
    ("getTime", get_time),
    ("valueOf", get_time),
    ("setTime", set_time),
    ("getTimezoneOffset", get_offset),
    ("getFullYear", get::<0, true>),
    ("getUTCFullYear", get::<0, false>),
    ("getMonth", get::<1, true>),
    ("getUTCMonth", get::<1, false>),
    ("getDate", get::<2, true>),
    ("getUTCDate", get::<2, false>),
    ("getDay", get_day::<true>),
    ("getUTCDay", get_day::<false>),
    ("getHours", get::<3, true>),
    ("getUTCHours", get::<3, false>),
    ("getMinutes", get::<4, true>),
    ("getUTCMinutes", get::<4, false>),
    ("getSeconds", get::<5, true>),
    ("getUTCSeconds", get::<5, false>),
    ("getMilliseconds", get::<6, true>),
    ("getUTCMilliseconds", get::<6, false>),
    ("setFullYear", set::<0, true>),
    ("setUTCFullYear", set::<0, false>),
    ("setMonth", set::<1, true>),
    ("setUTCMonth", set::<1, false>),
    ("setDate", set::<2, true>),
    ("setUTCDate", set::<2, false>),
    ("setHours", set::<3, true>),
    ("setUTCHours", set::<3, false>),
    ("setMinutes", set::<4, true>),
    ("setUTCMinutes", set::<4, false>),
    ("setSeconds", set::<5, true>),
    ("setUTCSeconds", set::<5, false>),
    ("setMilliseconds", set::<6, true>),
    ("setUTCMilliseconds", set::<6, false>),
    ("toString", to_string),
    ("toDateString", to_date_string),
    ("toTimeString", to_time_string),
    ("toUTCString", to_utc_string),
    ("toGMTString", to_utc_string),
    ("toISOString", to_iso_string),
    ("toJSON", to_json),
    ("toLocaleString", locale::<0>),
    ("toLocaleDateString", locale::<1>),
    ("toLocaleTimeString", locale::<2>),
];
