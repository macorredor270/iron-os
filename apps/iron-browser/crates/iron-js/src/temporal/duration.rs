//! `Temporal.Duration`.

use alloc::string::{String, ToString};

use super::*;

pub(crate) type Fields = [f64; 10];

const PLURALS: [&str; 10] = [
    "years",
    "months",
    "weeks",
    "days",
    "hours",
    "minutes",
    "seconds",
    "milliseconds",
    "microseconds",
    "nanoseconds",
];
/// The order in which the properties of a bag are read.
const ALPHABETICAL: [usize; 10] = [3, 4, 8, 7, 5, 1, 9, 6, 2, 0];

pub(crate) fn sign(fields: &Fields) -> i64 {
    let first = fields.iter().find(|f| **f != 0.0);
    first.map_or(0, |f| if *f < 0.0 { -1 } else { 1 })
}

/// Days and smaller as nanoseconds.
pub(crate) fn time_ns(fields: &Fields) -> i128 {
    (DAY..10)
        .map(|unit| fields[unit] as i128 * SIZE[unit])
        .sum()
}

pub(crate) fn valid(fields: Fields) -> Result<Fields, JsError> {
    let sign = sign(&fields);
    let mixed = fields
        .iter()
        .any(|f| !f.is_finite() || (*f < 0.0 && sign > 0) || (*f > 0.0 && sign < 0));
    let calendar = fields[..DAY]
        .iter()
        .any(|f| crate::math::abs(*f) >= 4_294_967_296.0);
    let large = fields[DAY..].iter().any(|f| crate::math::abs(*f) >= 1e26);
    if mixed
        || calendar
        || large
        || time_ns(&fields).unsigned_abs() >= (1_u128 << 53) * 1_000_000_000
    {
        return fail("RangeError: invalid duration");
    }
    Ok(fields.map(|f| f + 0.0))
}

/// `ns` split into units, none above `largest`.
pub(crate) fn balance(date: [i64; 4], ns: i128, largest: usize) -> Result<Fields, JsError> {
    let mut fields = [0.0; 10];
    for (slot, value) in fields.iter_mut().zip(date) {
        *slot = value as f64;
    }
    let mut rest = ns;
    for unit in largest.max(DAY)..10 {
        let whole = rest / SIZE[unit];
        fields[unit] += whole as f64;
        rest -= whole * SIZE[unit];
    }
    valid(fields)
}

/// The largest unit that is not zero.
pub(crate) fn default_largest(fields: &Fields) -> usize {
    fields.iter().position(|f| *f != 0.0).unwrap_or(NANOSECOND)
}

pub(crate) fn make_duration(engine: &mut Engine, fields: Fields) -> Value {
    make(engine, "Duration", Duration(fields))
}

/// The fields a bag has; `None` when it has none of them.
fn partial(engine: &mut Engine, bag: &Value) -> Result<Option<[Option<f64>; 10]>, JsError> {
    let mut out = [None; 10];
    for unit in ALPHABETICAL {
        let value = engine.read(bag, PLURALS[unit])?;
        if value != Value::Undefined {
            out[unit] = Some(integer(engine, &value)?);
        }
    }
    Ok(out.iter().any(Option::is_some).then_some(out))
}

pub(crate) fn to_fields(engine: &mut Engine, value: &Value) -> Result<Fields, JsError> {
    if let Some(duration) = slots::<Duration>(engine, value) {
        return Ok(duration.0);
    }
    if !is_object(engine, value) {
        let Value::Str(text) = value else {
            return fail("TypeError: a duration must be a string or an object");
        };
        let Some(fields) = parse_duration(text) else {
            return fail("RangeError: invalid duration string");
        };
        return valid(fields);
    }
    let Some(found) = partial(engine, value)? else {
        return fail("TypeError: a duration needs at least one field");
    };
    valid(found.map(|f| f.unwrap_or(0.0)))
}

fn construct(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let id = constructing(engine, &this, "Temporal.Duration")?;
    let mut fields = [0.0; 10];
    for (index, slot) in fields.iter_mut().enumerate() {
        let value = argument(args, index);
        if value != Value::Undefined {
            *slot = integer(engine, &value)?;
        }
    }
    let fields = valid(fields)?;
    set_slots(engine, id, Duration(fields));
    Ok(this)
}

fn this_fields(engine: &Engine, this: &Value) -> Result<Fields, JsError> {
    match slots::<Duration>(engine, this) {
        Some(duration) => Ok(duration.0),
        None => fail("TypeError: this is not a Temporal.Duration"),
    }
}

fn field<const N: usize>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let fields = this_fields(engine, &this)?;
    Ok(match N {
        10 => Value::Number(sign(&fields) as f64),
        11 => Value::Bool(sign(&fields) == 0),
        _ => Value::Number(fields[N]),
    })
}

fn from(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let fields = to_fields(engine, &argument(args, 0))?;
    Ok(make_duration(engine, fields))
}

fn with(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let mut fields = this_fields(engine, &this)?;
    let bag = argument(args, 0);
    if !is_object(engine, &bag) {
        return fail("TypeError: with needs an object");
    }
    let Some(found) = partial(engine, &bag)? else {
        return fail("TypeError: a duration needs at least one field");
    };
    for (slot, value) in fields.iter_mut().zip(found) {
        *slot = value.unwrap_or(*slot);
    }
    let fields = valid(fields)?;
    Ok(make_duration(engine, fields))
}

fn negated<const ABS: bool>(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let fields = this_fields(engine, &this)?;
    let fields = fields.map(|f| {
        let f = if ABS { crate::math::abs(f) } else { -f };
        f + 0.0
    });
    Ok(make_duration(engine, fields))
}

fn add<const SIGN: i8>(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let one = this_fields(engine, &this)?;
    let other = to_fields(engine, &argument(args, 0))?;
    let largest = default_largest(&one).min(default_largest(&other));
    if largest < DAY {
        return fail("RangeError: calendar units need relativeTo; use round");
    }
    let ns = time_ns(&one) + i128::from(SIGN) * time_ns(&other);
    let fields = balance([0; 4], ns, largest)?;
    Ok(make_duration(engine, fields))
}

/// `relativeTo`: a date to count from, in a zone or not.
fn relative(engine: &mut Engine, bag: &Value) -> Result<Option<Point>, JsError> {
    let value = read(engine, bag, "relativeTo")?;
    if value == Value::Undefined {
        return Ok(None);
    }
    point::relative_to(engine, &value).map(Some)
}

/// Where `start` ends up after `fields`.
fn moved(start: &Point, fields: &Fields) -> Result<Point, JsError> {
    let time = (HOUR..10).map(|u| fields[u] as i128 * SIZE[u]).sum();
    start.add(
        [
            fields[0] as i64,
            fields[1] as i64,
            fields[2] as i64,
            fields[3] as i64,
        ],
        time,
        false,
    )
}

fn compare(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let one = to_fields(engine, &argument(args, 0))?;
    let two = to_fields(engine, &argument(args, 1))?;
    let bag = options(engine, argument(args, 2))?;
    let start = relative(engine, &bag)?;
    if one == two {
        return Ok(Value::Number(0.0));
    }
    let calendar = default_largest(&one) < DAY || default_largest(&two) < DAY;
    let (a, b) = match &start {
        Some(start) if calendar || start.zone.is_some() => {
            (moved(start, &one)?.epoch(), moved(start, &two)?.epoch())
        }
        _ if calendar => return fail("RangeError: calendar units need relativeTo"),
        _ => (time_ns(&one), time_ns(&two)),
    };
    Ok(Value::Number(a.cmp(&b) as i8 as f64))
}

fn round_method(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let fields = this_fields(engine, &this)?;
    let bag = match argument(args, 0) {
        Value::Undefined => return fail("TypeError: round needs options"),
        Value::Str(unit) => engine.object(&[("smallestUnit", Value::Str(unit))]),
        value => options(engine, value)?,
    };
    let largest = unit_option(engine, &bag, "largestUnit", true)?;
    let start = relative(engine, &bag)?;
    let increment = increment_option(engine, &bag)?;
    let mode = mode_option(engine, &bag, "halfExpand")?;
    let smallest = unit_option(engine, &bag, "smallestUnit", false)?.flatten();
    if smallest.is_none() && largest.is_none() {
        return fail("RangeError: round needs smallestUnit or largestUnit");
    }
    let existing = default_largest(&fields);
    let smallest = smallest.unwrap_or(NANOSECOND);
    let largest = largest.flatten().unwrap_or(existing.min(smallest));
    if largest > smallest {
        return fail("RangeError: smallestUnit is larger than largestUnit");
    }
    check_increment(smallest, increment, false)?;
    if increment > 1 && largest != smallest && smallest <= DAY {
        return fail("RangeError: that rounding increment needs largestUnit = smallestUnit");
    }
    let calendar = existing < DAY || largest < DAY || smallest < DAY;
    let rounding = Rounding {
        largest,
        smallest,
        increment,
        mode,
    };
    let result = match start {
        Some(start) => {
            let end = moved(&start, &fields)?;
            point::difference(&start, &end, &rounding)?
        }
        None if calendar => return fail("RangeError: calendar units need relativeTo"),
        None => {
            let step = SIZE[smallest] * increment;
            let ns = iso::round(time_ns(&fields), step, &rounding.mode);
            balance([0; 4], ns, largest)?
        }
    };
    Ok(make_duration(engine, result))
}

fn total(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let fields = this_fields(engine, &this)?;
    let bag = match argument(args, 0) {
        Value::Undefined => return fail("TypeError: total needs options"),
        Value::Str(unit) => engine.object(&[("unit", Value::Str(unit))]),
        value => options(engine, value)?,
    };
    let start = relative(engine, &bag)?;
    let Some(unit) = unit_option(engine, &bag, "unit", false)?.flatten() else {
        return fail("RangeError: total needs a unit");
    };
    let calendar = default_largest(&fields) < DAY || unit < DAY;
    let total = match start {
        Some(start) => {
            let end = moved(&start, &fields)?;
            point::total(&start, &end, unit)?
        }
        None if calendar => return fail("RangeError: calendar units need relativeTo"),
        None => ratio(time_ns(&fields), SIZE[unit]),
    };
    Ok(Value::Number(total))
}

/// `a / b`, keeping the precision of whole part and remainder.
pub(crate) fn ratio(a: i128, b: i128) -> f64 {
    let (whole, rest) = (a / b, a % b);
    if whole == 0 {
        return rest as f64 / b as f64;
    }
    // Scaled so that the division rounds once.
    match a.checked_mul(1_000_000_000_000) {
        Some(scaled) => (scaled / b) as f64 / 1e12,
        None => whole as f64 + rest as f64 / b as f64,
    }
}

pub(crate) fn text(fields: &Fields, precision: Option<i32>) -> String {
    let mut out = String::new();
    if sign(fields) < 0 {
        out.push('-');
    }
    out.push('P');
    let whole = |f: f64| (crate::math::abs(f) as u128).to_string();
    for (unit, letter) in ["Y", "M", "W", "D"].iter().enumerate() {
        if fields[unit] != 0.0 {
            out.push_str(&whole(fields[unit]));
            out.push_str(letter);
        }
    }
    let mut time = String::new();
    for (unit, letter) in [(HOUR, 'H'), (MINUTE, 'M')] {
        if fields[unit] != 0.0 {
            time.push_str(&whole(fields[unit]));
            time.push(letter);
        }
    }
    let ns: i128 = (SECOND..10).map(|u| fields[u] as i128 * SIZE[u]).sum();
    let ns = ns.unsigned_abs() as i128;
    let calendar_and_clock = fields[..SECOND].iter().all(|f| *f == 0.0);
    if ns != 0 || calendar_and_clock || precision.is_some() {
        time.push_str(&(ns / SIZE[SECOND]).to_string());
        let digits = precision.map(|p| p as usize);
        time.push_str(&iso::fraction_text(ns % SIZE[SECOND], digits));
        time.push('S');
    }
    if !time.is_empty() {
        out.push('T');
        out.push_str(&time);
    }
    out
}

fn to_string(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let fields = this_fields(engine, &this)?;
    let bag = options(engine, argument(args, 0))?;
    let digits = digits_option(engine, &bag)?;
    let mode = mode_option(engine, &bag, "trunc")?;
    let smallest = unit_option(engine, &bag, "smallestUnit", false)?.flatten();
    if smallest.is_some_and(|u| u < SECOND) {
        return fail("RangeError: invalid smallestUnit");
    }
    let (precision, step) = precision(smallest, digits);
    if step == 1 {
        return Ok(Value::str(&text(&fields, precision)));
    }
    let largest = default_largest(&fields).max(DAY).min(SECOND);
    let ns: i128 = (HOUR..10).map(|u| fields[u] as i128 * SIZE[u]).sum();
    let ns = iso::round(ns, step, &mode);
    let mut rounded = balance([0; 4], ns, largest.max(HOUR))?;
    let days = fields[DAY]
        + if largest <= DAY {
            let extra = crate::math::trunc(rounded[HOUR] / 24.0);
            rounded[HOUR] -= extra * 24.0;
            extra
        } else {
            0.0
        };
    rounded[..DAY].copy_from_slice(&fields[..DAY]);
    rounded[DAY] = days;
    Ok(Value::str(&text(&valid(rounded)?, precision)))
}

fn to_json(engine: &mut Engine, this: Value, _: &[Value]) -> Res {
    let fields = this_fields(engine, &this)?;
    Ok(Value::str(&text(&fields, None)))
}

pub(super) fn install(engine: &mut Engine, temporal: ObjId) {
    let (id, prototype) = class(
        engine,
        temporal,
        "Duration",
        0,
        construct,
        "Temporal.Duration",
    );
    methods(engine, id, &[("from", 1, from), ("compare", 2, compare)]);
    methods(
        engine,
        prototype,
        &[
            ("with", 1, with),
            ("negated", 0, negated::<false>),
            ("abs", 0, negated::<true>),
            ("add", 1, add::<1>),
            ("subtract", 1, add::<-1>),
            ("round", 1, round_method),
            ("total", 1, total),
            ("toString", 0, to_string),
            ("toJSON", 0, to_json),
            ("toLocaleString", 0, to_json),
            ("valueOf", 0, value_of),
        ],
    );
    let getters: [(&str, NativeFn); 12] = [
        ("years", field::<0>),
        ("months", field::<1>),
        ("weeks", field::<2>),
        ("days", field::<3>),
        ("hours", field::<4>),
        ("minutes", field::<5>),
        ("seconds", field::<6>),
        ("milliseconds", field::<7>),
        ("microseconds", field::<8>),
        ("nanoseconds", field::<9>),
        ("sign", field::<10>),
        ("blank", field::<11>),
    ];
    for (name, code) in getters {
        getter(engine, prototype, name, code);
    }
}
