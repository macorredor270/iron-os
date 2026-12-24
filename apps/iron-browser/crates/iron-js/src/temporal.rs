//! `Temporal`, made on first use. ISO 8601 calendar only: any other one is a
//! `RangeError`. Named zones follow the rules in [`crate::zone`].

use alloc::format;
use alloc::string::String;

use crate::JsError;
use crate::builtin::*;
use crate::stdlib::{argument, fail};
use crate::value::{ObjId, Value};
use crate::vm::{Engine, NativeFn};
use crate::zone::{self, Zone};

mod convert;
mod duration;
mod iso;
mod point;
mod types;

use iso::*;
use point::{Point, Rounding};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Date,
    DateTime,
    Time,
    YearMonth,
    MonthDay,
    Instant,
    Zoned,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Date => "PlainDate",
            Kind::DateTime => "PlainDateTime",
            Kind::Time => "PlainTime",
            Kind::YearMonth => "PlainYearMonth",
            Kind::MonthDay => "PlainMonthDay",
            Kind::Instant => "Instant",
            Kind::Zoned => "ZonedDateTime",
        }
    }
}

/// The internal slots of every type but `Duration`.
#[derive(Clone, Copy)]
pub(crate) struct Temporal {
    pub kind: Kind,
    pub date: Date,
    pub time: i128,
    pub epoch: i128,
    pub zone: Zone,
}

impl Temporal {
    pub fn new(kind: Kind, date: Date, time: i128) -> Temporal {
        Temporal {
            kind,
            date,
            time,
            epoch: 0,
            zone: zone::UTC,
        }
    }

    pub fn instant(epoch: i128) -> Temporal {
        Temporal {
            epoch,
            ..Temporal::new(Kind::Instant, Date::from_days(0), 0)
        }
    }

    pub fn zoned(zone: Zone, epoch: i128) -> Temporal {
        let point = Point::zoned(zone, epoch);
        Temporal {
            kind: Kind::Zoned,
            date: point.date,
            time: point.time,
            epoch,
            zone,
        }
    }

    /// Within the range of the type.
    pub fn check(&self) -> Result<(), JsError> {
        match self.kind {
            Kind::Date | Kind::MonthDay => {
                self.date.check()?;
            }
            Kind::DateTime => {
                if Point::local(self.date, self.time).abs() >= MAX_NS + DAY_NS {
                    return fail("RangeError: date-time is out of range");
                }
            }
            Kind::YearMonth => {
                let month = (self.date.year, self.date.month);
                if !((-271_821, 4)..=(275_760, 9)).contains(&month) {
                    return fail("RangeError: date is out of range");
                }
            }
            Kind::Instant | Kind::Zoned => {
                check_instant(self.epoch)?;
            }
            Kind::Time => {}
        }
        Ok(())
    }

    pub fn value(self, engine: &mut Engine) -> Result<Value, JsError> {
        self.check()?;
        Ok(make(engine, self.kind.name(), self))
    }
}

pub(crate) struct Duration(pub duration::Fields);

pub(crate) fn check_instant(epoch: i128) -> Result<i128, JsError> {
    if !(-MAX_NS..=MAX_NS).contains(&epoch) {
        return fail("RangeError: instant is out of range");
    }
    Ok(epoch)
}

/// The instant a Temporal value stands for, in milliseconds.
pub(crate) fn epoch_ms(engine: &Engine, value: &Value) -> Option<f64> {
    let data = slots::<Temporal>(engine, value)?;
    let epoch = match data.kind {
        Kind::Instant | Kind::Zoned => data.epoch,
        _ => Point::local(data.date, data.time),
    };
    Some(epoch.div_euclid(1_000_000) as f64)
}

// ------------------------------------------------------------------- options

/// A number that must already be an integer.
fn integer(engine: &mut Engine, value: &Value) -> Result<f64, JsError> {
    let number = engine.number_of(value)?;
    if !number.is_finite() || crate::math::trunc(number) != number {
        return fail("RangeError: an integer is required");
    }
    Ok(number + 0.0)
}

/// A unit by either name. `None` when absent, `Some(None)` for `auto`.
fn unit_option(
    engine: &mut Engine,
    bag: &Value,
    name: &str,
    auto: bool,
) -> Result<Option<Option<usize>>, JsError> {
    let Some(text) = choice(engine, bag, name, &[])? else {
        return Ok(None);
    };
    if auto && text == "auto" {
        return Ok(Some(None));
    }
    let singular = text.strip_suffix('s').unwrap_or(&text);
    match UNITS.iter().position(|unit| *unit == singular) {
        Some(unit) => Ok(Some(Some(unit))),
        None => fail(format!("RangeError: invalid {name}: {text}")),
    }
}

fn increment_option(engine: &mut Engine, bag: &Value) -> Result<i128, JsError> {
    let value = read(engine, bag, "roundingIncrement")?;
    if value == Value::Undefined {
        return Ok(1);
    }
    let number = crate::math::trunc(engine.number_of(&value)?);
    if !(1.0..=1e9).contains(&number) {
        return fail("RangeError: invalid roundingIncrement");
    }
    Ok(number as i128)
}

/// An increment must divide the next unit up.
fn check_increment(unit: usize, increment: i128, inclusive: bool) -> Result<(), JsError> {
    let most = match unit {
        ..=DAY => return Ok(()),
        HOUR => 24,
        MINUTE | SECOND => 60,
        _ => 1000,
    };
    if increment > most || (increment == most && !inclusive) || most % increment != 0 {
        return fail("RangeError: invalid roundingIncrement for that unit");
    }
    Ok(())
}

fn mode_option(engine: &mut Engine, bag: &Value, default: &str) -> Result<String, JsError> {
    let modes = [
        "ceil",
        "floor",
        "expand",
        "trunc",
        "halfCeil",
        "halfFloor",
        "halfExpand",
        "halfTrunc",
        "halfEven",
    ];
    let mode = choice(engine, bag, "roundingMode", &modes)?;
    Ok(mode.unwrap_or_else(|| default.into()))
}

/// `fractionalSecondDigits`: `None` is `auto`.
fn digits_option(engine: &mut Engine, bag: &Value) -> Result<Option<i32>, JsError> {
    let value = read(engine, bag, "fractionalSecondDigits")?;
    if value == Value::Undefined {
        return Ok(None);
    }
    if !matches!(value, Value::Number(_)) {
        if engine.text_of(&value)? == "auto" {
            return Ok(None);
        }
        return fail("RangeError: invalid fractionalSecondDigits");
    }
    let number = crate::math::floor(engine.number_of(&value)?);
    if !(0.0..=9.0).contains(&number) {
        return fail("RangeError: invalid fractionalSecondDigits");
    }
    Ok(Some(number as i32))
}

/// How many digits to print and the step to round to, in nanoseconds.
fn precision(smallest: Option<usize>, digits: Option<i32>) -> (Option<i32>, i128) {
    match smallest {
        Some(MINUTE) => (Some(-1), SIZE[MINUTE]),
        Some(unit) => {
            let digits = (unit as i32 - SECOND as i32) * 3;
            (Some(digits), SIZE[unit])
        }
        None => match digits {
            Some(digits) => (Some(digits), 10_i128.pow(9 - digits as u32)),
            None => (None, 1),
        },
    }
}

/// The options a single string stands for, with nothing inherited.
fn shorthand(engine: &mut Engine, name: &str, value: crate::units::Text) -> Value {
    let bag = engine.object(&[(name, Value::Str(value))]);
    if let Value::Object(id) = bag {
        engine.heap_mut().set_prototype(id, None);
    }
    bag
}

fn value_of(_: &mut Engine, _: Value, _: &[Value]) -> Res {
    fail("TypeError: use compare or equals to compare Temporal values")
}

// ------------------------------------------------------------------- install

fn create(engine: &mut Engine) -> ObjId {
    let temporal = namespace(engine, "Temporal");
    remember(engine, "Temporal", temporal);
    duration::install(engine, temporal);
    types::install(engine, temporal);
    temporal
}

fn get_temporal(engine: &mut Engine, _: Value, _: &[Value]) -> Res {
    let temporal = match intrinsic(engine, "Temporal") {
        Some(id) => id,
        None => create(engine),
    };
    Ok(settle(engine, "Temporal", Value::Object(temporal)))
}

fn set_temporal(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    settle(engine, "Temporal", argument(args, 0));
    Ok(Value::Undefined)
}

pub(crate) fn install(engine: &mut Engine) {
    lazy_global(engine, "Temporal", get_temporal, set_temporal);
}

/// `Date.prototype.toTemporalInstant`.
pub(crate) fn date_to_instant(engine: &mut Engine, time: f64) -> Res {
    if time.is_nan() {
        return fail("RangeError: Invalid time value");
    }
    if intrinsic(engine, "Temporal").is_none() {
        create(engine);
    }
    let epoch = time as i128 * 1_000_000;
    Temporal::instant(epoch).value(engine)
}
