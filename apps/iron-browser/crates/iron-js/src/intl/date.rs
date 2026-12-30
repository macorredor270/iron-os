//! `Intl.DateTimeFormat`, and the `toLocale*String` of dates.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::*;
use crate::date::civil_from_days;
use crate::zone::{self, Zone};

const DAY: i64 = 86_400_000;

const MONTHS: [[&str; 12]; 2] = [
    [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ],
    [
        "enero",
        "febrero",
        "marzo",
        "abril",
        "mayo",
        "junio",
        "julio",
        "agosto",
        "septiembre",
        "octubre",
        "noviembre",
        "diciembre",
    ],
];
const SHORT_MONTHS: [[&str; 12]; 2] = [
    [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ],
    [
        "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
    ],
];
const DAYS: [[&str; 7]; 2] = [
    [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ],
    [
        "domingo",
        "lunes",
        "martes",
        "miércoles",
        "jueves",
        "viernes",
        "sábado",
    ],
];
const SHORT_DAYS: [[&str; 7]; 2] = [
    ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
    ["dom", "lun", "mar", "mié", "jue", "vie", "sáb"],
];

/// The fields to show, each with its width, in the order of `NAMES`.
pub(crate) const NAMES: [(&str, &[&str]); 10] = [
    ("weekday", &["narrow", "short", "long"]),
    ("era", &["narrow", "short", "long"]),
    ("year", &["2-digit", "numeric"]),
    ("month", &["2-digit", "numeric", "narrow", "short", "long"]),
    ("day", &["2-digit", "numeric"]),
    ("dayPeriod", &["narrow", "short", "long"]),
    ("hour", &["2-digit", "numeric"]),
    ("minute", &["2-digit", "numeric"]),
    ("second", &["2-digit", "numeric"]),
    (
        "timeZoneName",
        &[
            "short",
            "long",
            "shortOffset",
            "longOffset",
            "shortGeneric",
            "longGeneric",
        ],
    ),
];
const WEEKDAY: usize = 0;
const ERA: usize = 1;
const YEAR: usize = 2;
const MONTH: usize = 3;
const DATE: usize = 4;
const PERIOD: usize = 5;
const HOUR: usize = 6;
const MINUTE: usize = 7;
const SECOND: usize = 8;
const ZONE: usize = 9;

/// What `toLocale…String` or a Temporal value asks to see by default.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Show {
    Date,
    Time,
    All,
    YearMonth,
    MonthDay,
}

#[derive(Clone)]
pub(crate) struct DateFormat {
    pub locale: Locale,
    pub zone: Zone,
    fields: [Option<&'static str>; 10],
    fraction: u32,
    cycle: &'static str,
    date_style: Option<String>,
    time_style: Option<String>,
}

impl DateFormat {
    pub fn new(
        engine: &mut Engine,
        locales: &Value,
        bag: &Value,
        required: Show,
        defaults: Show,
    ) -> Result<DateFormat, JsError> {
        let locale = resolve_locale(engine, locales)?;
        let bag = match bag {
            Value::Undefined => Value::Undefined,
            Value::Null => return fail("TypeError: options must be an object"),
            value => value.clone(),
        };
        choice(engine, &bag, "localeMatcher", &["lookup", "best fit"])?;
        choice(engine, &bag, "calendar", &[])?;
        choice(engine, &bag, "numberingSystem", &[])?;
        let hour12 = read(engine, &bag, "hour12")?;
        let asked_cycle = choice(engine, &bag, "hourCycle", &["h11", "h12", "h23", "h24"])?;
        let zone = match read(engine, &bag, "timeZone")? {
            Value::Undefined => zone::local(),
            value => {
                let text = engine.text_of(&value)?;
                let Some(zone) = zone::find(&text) else {
                    return fail(format!("RangeError: Invalid time zone specified: {text}"));
                };
                zone
            }
        };
        let mut fields = [None; 10];
        let mut fraction = 0;
        for (index, (name, allowed)) in NAMES.iter().enumerate() {
            if index == ZONE {
                let digits = read(engine, &bag, "fractionalSecondDigits")?;
                if digits != Value::Undefined {
                    let digits = engine.number_of(&digits)?;
                    if !(1.0..=3.0).contains(&digits) {
                        return fail("RangeError: fractionalSecondDigits value is out of range");
                    }
                    fraction = digits as u32;
                }
            }
            if let Some(text) = choice(engine, &bag, name, allowed)? {
                fields[index] = allowed.iter().find(|a| **a == text).copied();
            }
        }
        choice(engine, &bag, "formatMatcher", &["basic", "best fit"])?;
        let styles = ["full", "long", "medium", "short"];
        let date_style = choice(engine, &bag, "dateStyle", &styles)?;
        let time_style = choice(engine, &bag, "timeStyle", &styles)?;
        let styled = date_style.is_some() || time_style.is_some();
        if styled && (fraction > 0 || fields.iter().any(Option::is_some)) {
            return fail("TypeError: dateStyle and timeStyle can't be used with fields");
        }
        if (required == Show::Date && time_style.is_some() && date_style.is_none())
            || (required == Show::Time && date_style.is_some() && time_style.is_none())
        {
            return fail("TypeError: invalid date or time style for this method");
        }
        if !styled {
            let date = [WEEKDAY, YEAR, MONTH, DATE];
            let time = [PERIOD, HOUR, MINUTE, SECOND];
            let any = |list: [usize; 4]| list.iter().any(|&f| fields[f].is_some());
            let needs = match required {
                Show::Time => !(any(time) || fraction > 0),
                Show::Date | Show::YearMonth | Show::MonthDay => !any(date),
                Show::All => !(any(date) || any(time) || fraction > 0),
            };
            if needs {
                if matches!(defaults, Show::Date | Show::All) {
                    fields[YEAR] = Some("numeric");
                    fields[MONTH] = Some("numeric");
                    fields[DATE] = Some("numeric");
                }
                if matches!(defaults, Show::Time | Show::All) {
                    fields[HOUR] = Some("numeric");
                    fields[MINUTE] = Some("2-digit");
                    fields[SECOND] = Some("2-digit");
                }
                if defaults == Show::YearMonth {
                    fields[YEAR] = Some("numeric");
                    fields[MONTH] = Some("numeric");
                }
                if defaults == Show::MonthDay {
                    fields[MONTH] = Some("numeric");
                    fields[DATE] = Some("numeric");
                }
            }
        }
        let usual = match (locale.lang, locale.region.as_str()) {
            (Lang::En, "GB" | "IE" | "IN") | (Lang::Es, _) => "h23",
            _ => "h12",
        };
        let keyword = locale.tag.keyword("hc");
        let cycle = if hour12 != Value::Undefined {
            if hour12.truthy() { "h12" } else { "h23" }
        } else {
            let asked = asked_cycle.as_deref().or(keyword);
            ["h11", "h12", "h23", "h24"]
                .into_iter()
                .find(|c| Some(*c) == asked)
                .unwrap_or(usual)
        };
        Ok(DateFormat {
            locale,
            zone,
            fields,
            fraction,
            cycle,
            date_style,
            time_style,
        })
    }

    /// The fields the styles stand for.
    fn shown(&self) -> [Option<&'static str>; 10] {
        if self.date_style.is_none() && self.time_style.is_none() {
            return self.fields;
        }
        let mut fields = [None; 10];
        if let Some(style) = self.date_style.as_deref() {
            fields[DATE] = Some("numeric");
            fields[YEAR] = Some(if style == "short" {
                "2-digit"
            } else {
                "numeric"
            });
            fields[MONTH] = Some(match style {
                "short" => "numeric",
                "medium" => "short",
                _ => "long",
            });
            if style == "full" {
                fields[WEEKDAY] = Some("long");
            }
        }
        if let Some(style) = self.time_style.as_deref() {
            fields[HOUR] = Some("numeric");
            fields[MINUTE] = Some("2-digit");
            if style != "short" {
                fields[SECOND] = Some("2-digit");
            }
            match style {
                "full" => fields[ZONE] = Some("long"),
                "long" => fields[ZONE] = Some("short"),
                _ => {}
            }
        }
        fields
    }

    fn zone_name(&self, style: &str, offset: i64) -> String {
        let id = zone::id(self.zone);
        let sign = if offset < 0 { '-' } else { '+' };
        let (hours, minutes) = (offset.abs() / 60, offset.abs() % 60);
        let long = style.starts_with("long");
        let es = self.locale.es();
        if matches!(self.zone, Zone::Named(0, _)) && !style.ends_with("Offset") {
            return String::from(match (long, es) {
                (false, _) => "UTC",
                (true, false) => "Coordinated Universal Time",
                (true, true) => "tiempo universal coordinado",
            });
        }
        // The short names of North America are what English writes.
        let american = match (id.as_str(), offset) {
            ("America/New_York" | "America/Toronto", -300) => "EST",
            ("America/New_York" | "America/Toronto", -240) => "EDT",
            ("America/Chicago", -360) => "CST",
            ("America/Chicago", -300) => "CDT",
            ("America/Denver" | "America/Phoenix", -420) => "MST",
            ("America/Denver", -360) => "MDT",
            ("America/Los_Angeles" | "America/Vancouver", -480) => "PST",
            ("America/Los_Angeles" | "America/Vancouver", -420) => "PDT",
            _ => "",
        };
        if style.starts_with("short") && !style.ends_with("Offset") && !american.is_empty() && !es {
            return String::from(american);
        }
        if offset == 0 {
            String::from("GMT")
        } else if long {
            format!("GMT{sign}{hours:02}:{minutes:02}")
        } else if minutes == 0 {
            format!("GMT{sign}{hours}")
        } else {
            format!("GMT{sign}{hours}:{minutes:02}")
        }
    }

    /// The parts of an instant; `time` is in milliseconds since the epoch.
    pub fn parts(&self, time: f64) -> Result<Vec<(&'static str, String)>, JsError> {
        if !(-8.64e15..=8.64e15).contains(&time) {
            return fail("RangeError: Invalid time value");
        }
        let millis = crate::math::floor(time) as i64;
        let offset = zone::offset_at(self.zone, millis);
        let local = millis + offset * 60_000;
        let (year, month, day) = civil_from_days(local.div_euclid(DAY));
        let week_day = (local.div_euclid(DAY) + 4).rem_euclid(7) as usize;
        let rest = local.rem_euclid(DAY);
        let (hour, minute, second) = (rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60);
        let fields = self.shown();
        let es = self.locale.es();
        let lang = usize::from(es);
        let month_at = (month - 1) as usize;
        let two = |n: i64| format!("{n:02}");
        let number = |n: i64, width: &str| {
            if width == "2-digit" {
                two(n)
            } else {
                n.to_string()
            }
        };
        let british = !es
            && matches!(
                self.locale.region.as_str(),
                "GB" | "IE" | "IN" | "AU" | "NZ"
            );

        let mut out: Vec<(&'static str, String)> = Vec::new();
        let push =
            |out: &mut Vec<(&'static str, String)>, kind, value: String| out.push((kind, value));
        let literal = |out: &mut Vec<(&'static str, String)>, text: &str| {
            out.push(("literal", text.to_string()));
        };
        let worded = matches!(fields[MONTH], Some("long" | "short" | "narrow"));
        let weekday = fields[WEEKDAY].map(|width| match width {
            "long" => DAYS[lang][week_day].to_string(),
            "short" => SHORT_DAYS[lang][week_day].to_string(),
            _ => DAYS[lang][week_day]
                .chars()
                .take(1)
                .collect::<String>()
                .to_uppercase(),
        });
        let month_text = fields[MONTH].map(|width| match width {
            "long" => MONTHS[lang][month_at].to_string(),
            "short" => SHORT_MONTHS[lang][month_at].to_string(),
            "narrow" => MONTHS[lang][month_at]
                .chars()
                .take(1)
                .collect::<String>()
                .to_uppercase(),
            // Day first languages pad both parts together.
            _ if british && fields[DATE].is_some() => two(month),
            width => number(month, width),
        });
        let day_text = fields[DATE].map(|width| {
            if british && !worded && fields[MONTH].is_some() {
                two(day)
            } else {
                number(day, width)
            }
        });
        let year_text = fields[YEAR].map(|width| {
            let shown = if year <= 0 && fields[ERA].is_some() {
                1 - year
            } else {
                year
            };
            if width == "2-digit" {
                two(shown.rem_euclid(100))
            } else {
                shown.to_string()
            }
        });

        if let Some(weekday) = weekday {
            push(&mut out, "weekday", weekday);
            if month_text.is_some() || day_text.is_some() || year_text.is_some() {
                literal(&mut out, if british && worded { " " } else { ", " });
            }
        }
        let month_first = !es && !british;
        let mut order: Vec<(&'static str, String)> = Vec::new();
        let (first, second_part) = if month_first {
            (("month", month_text), ("day", day_text))
        } else {
            (("day", day_text), ("month", month_text))
        };
        for (kind, text) in [first, second_part, ("year", year_text)] {
            if let Some(text) = text {
                order.push((kind, text));
            }
        }
        for (index, (kind, text)) in order.iter().enumerate() {
            if index > 0 {
                let before = order[index - 1].0;
                let joiner = if !worded {
                    "/"
                } else if es {
                    if fields[MONTH] == Some("long") {
                        " de "
                    } else {
                        " "
                    }
                } else if *kind == "year" && month_first && fields[DATE].is_some() {
                    ", "
                } else {
                    let _ = before;
                    " "
                };
                literal(&mut out, joiner);
            }
            push(&mut out, kind, text.clone());
        }
        if let Some(width) = fields[ERA] {
            if !out.is_empty() {
                literal(&mut out, " ");
            }
            let after = year > 0;
            let text = match (es, width, after) {
                (false, "long", true) => "Anno Domini",
                (false, "long", false) => "Before Christ",
                (false, _, true) => "AD",
                (false, _, false) => "BC",
                (true, _, true) => "d. C.",
                (true, _, false) => "a. C.",
            };
            push(&mut out, "era", text.to_string());
        }

        let timed = fields[HOUR].is_some()
            || fields[MINUTE].is_some()
            || fields[SECOND].is_some()
            || fields[PERIOD].is_some()
            || self.fraction > 0;
        if timed {
            if !out.is_empty() {
                let long = matches!(self.date_style.as_deref(), Some("full" | "long"))
                    || fields[MONTH] == Some("long");
                literal(&mut out, if long && !es { " at " } else { ", " });
            }
            let twelve = matches!(self.cycle, "h11" | "h12");
            let mut separate = false;
            if let Some(width) = fields[HOUR] {
                let shown = match self.cycle {
                    "h11" => hour % 12,
                    "h12" => (hour + 11) % 12 + 1,
                    "h24" if hour == 0 => 24,
                    _ => hour,
                };
                let padded = width == "2-digit" || (!twelve && !es && fields[MINUTE].is_some());
                push(
                    &mut out,
                    "hour",
                    if padded {
                        two(shown)
                    } else {
                        shown.to_string()
                    },
                );
                separate = true;
            }
            if let Some(width) = fields[MINUTE] {
                if separate {
                    literal(&mut out, ":");
                }
                let alone = !separate && fields[SECOND].is_none();
                push(
                    &mut out,
                    "minute",
                    if alone {
                        number(minute, width)
                    } else {
                        two(minute)
                    },
                );
                separate = true;
            }
            if let Some(width) = fields[SECOND] {
                if separate {
                    literal(&mut out, ":");
                    push(&mut out, "second", two(second));
                } else {
                    push(&mut out, "second", number(second, width));
                }
            }
            if self.fraction > 0 {
                if fields[SECOND].is_some() {
                    literal(&mut out, if es { "," } else { "." });
                }
                let text = format!("{:03}", local.rem_euclid(1000));
                push(
                    &mut out,
                    "fractionalSecond",
                    text[..self.fraction as usize].to_string(),
                );
            }
            let period_word = fields[PERIOD].is_some();
            if (fields[HOUR].is_some() && twelve) || period_word {
                if fields[HOUR].is_some() {
                    literal(&mut out, " ");
                }
                let text = if period_word {
                    match (es, hour) {
                        (false, 12) => "noon",
                        (false, 0..6) => "at night",
                        (false, 6..12) => "in the morning",
                        (false, 12..18) => "in the afternoon",
                        (false, 18..21) => "in the evening",
                        (false, _) => "at night",
                        (true, 0..6) => "de la madrugada",
                        (true, 6..12) => "de la mañana",
                        (true, 12..21) => "de la tarde",
                        (true, _) => "de la noche",
                    }
                } else {
                    match (es, hour < 12) {
                        (false, true) => "AM",
                        (false, false) => "PM",
                        (true, true) => "a.\u{a0}m.",
                        (true, false) => "p.\u{a0}m.",
                    }
                };
                push(&mut out, "dayPeriod", text.to_string());
            }
        }
        if let Some(style) = fields[ZONE] {
            if !out.is_empty() {
                literal(&mut out, if timed { " " } else { ", " });
            }
            push(&mut out, "timeZoneName", self.zone_name(style, offset));
        }
        Ok(out)
    }

    pub fn format(&self, time: f64) -> Result<String, JsError> {
        Ok(join(&self.parts(time)?))
    }
}

/// `Date.prototype.toLocale{,Date,Time}String`.
pub(crate) fn date_to_locale_string(
    engine: &mut Engine,
    time: f64,
    args: &[Value],
    required: Show,
    defaults: Show,
) -> Res {
    if time.is_nan() {
        return Ok(Value::str("Invalid Date"));
    }
    let (locales, bag) = (argument(args, 0), argument(args, 1));
    let format = DateFormat::new(engine, &locales, &bag, required, defaults)?;
    Ok(Value::str(&format.format(time)?))
}

fn date_time_format(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let (locales, bag) = (argument(args, 0), argument(args, 1));
    let data = DateFormat::new(engine, &locales, &bag, Show::All, Show::Date)?;
    store(engine, this, "DateTimeFormat", true, data)
}

fn expect_format(engine: &Engine, this: &Value) -> Result<alloc::rc::Rc<DateFormat>, JsError> {
    expect(engine, this, "DateTimeFormat")
}

/// The argument of `format`: a time value, now when there is none.
fn time_argument(engine: &mut Engine, value: &Value) -> Result<f64, JsError> {
    match value {
        Value::Undefined => Ok(engine.script_ms()),
        Value::Object(id) => match engine.heap().get(*id) {
            Some(crate::value::Object::Date { time }) => Ok(*time),
            _ => match crate::temporal::epoch_ms(engine, value) {
                Some(time) => Ok(time),
                None => engine.number_of(value),
            },
        },
        value => engine.number_of(value),
    }
}

fn run(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect_format(engine, &this)?;
    let time = time_argument(engine, &argument(args, 0))?;
    Ok(Value::str(&data.format(time)?))
}

fn get_format(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    expect_format(engine, &this)?;
    bound(engine, &this, 1, run)
}

fn to_parts(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect_format(engine, &this)?;
    let time = time_argument(engine, &argument(args, 0))?;
    let parts = data.parts(time)?;
    Ok(parts_array(engine, &parts))
}

fn range_ends(engine: &mut Engine, args: &[Value]) -> Result<(f64, f64), JsError> {
    let (start, end) = (argument(args, 0), argument(args, 1));
    if start == Value::Undefined || end == Value::Undefined {
        return fail("TypeError: startDate and endDate are required");
    }
    Ok((time_argument(engine, &start)?, time_argument(engine, &end)?))
}

fn format_range(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect_format(engine, &this)?;
    let (start, end) = range_ends(engine, args)?;
    let (start, end) = (data.format(start)?, data.format(end)?);
    let text = if start == end {
        start
    } else {
        format!("{start} – {end}")
    };
    Ok(Value::str(&text))
}

fn range_parts(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let data = expect_format(engine, &this)?;
    let (start, end) = range_ends(engine, args)?;
    let (start, end) = (data.parts(start)?, data.parts(end)?);
    let mut all: Vec<(&str, String, &str)> = Vec::new();
    if join(&start) == join(&end) {
        all.extend(start.into_iter().map(|p| (p.0, p.1, "shared")));
    } else {
        all.extend(start.into_iter().map(|p| (p.0, p.1, "startRange")));
        all.push(("literal", " – ".to_string(), "shared"));
        all.extend(end.into_iter().map(|p| (p.0, p.1, "endRange")));
    }
    let list = all
        .iter()
        .map(|(kind, value, source)| {
            record(
                engine,
                &[
                    ("type", Value::str(kind)),
                    ("value", Value::str(value)),
                    ("source", Value::str(source)),
                ],
            )
        })
        .collect();
    Ok(array(engine, list))
}

fn resolved(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let data = expect_format(engine, &this)?;
    let mut fields = alloc::vec![
        ("locale", Value::str(&data.locale.name)),
        ("calendar", Value::str("gregory")),
        ("numberingSystem", Value::str("latn")),
        ("timeZone", Value::str(&zone::id(data.zone))),
    ];
    let shown = data.fields;
    if shown[HOUR].is_some() || data.time_style.is_some() {
        fields.push(("hourCycle", Value::str(data.cycle)));
        let twelve = matches!(data.cycle, "h11" | "h12");
        fields.push(("hour12", Value::Bool(twelve)));
    }
    for (index, (name, _)) in NAMES.iter().enumerate() {
        if index == ZONE && data.fraction > 0 {
            let digits = Value::Number(data.fraction.into());
            fields.push(("fractionalSecondDigits", digits));
        }
        if let Some(width) = shown[index] {
            fields.push((name, Value::str(width)));
        }
    }
    for (name, style) in [
        ("dateStyle", &data.date_style),
        ("timeStyle", &data.time_style),
    ] {
        if let Some(style) = style {
            fields.push((name, Value::str(style)));
        }
    }
    Ok(record(engine, &fields))
}

pub(super) fn install(engine: &mut Engine, intl: ObjId) {
    let prototype = service(
        engine,
        intl,
        "DateTimeFormat",
        date_time_format,
        resolved,
        &[
            ("formatToParts", 1, to_parts),
            ("formatRange", 2, format_range),
            ("formatRangeToParts", 2, range_parts),
        ],
    );
    getter(engine, prototype, "format", get_format);
}
