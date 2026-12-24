//! A wall clock reading, in a zone or not, and the arithmetic between two:
//! adding, `until`, and rounding by calendar units.

use alloc::string::String;
use alloc::vec::Vec;

use super::*;

#[derive(Clone, Copy)]
pub(crate) struct Point {
    pub date: Date,
    /// Nanoseconds since midnight.
    pub time: i128,
    pub zone: Option<Zone>,
    /// The instant, when there is a zone; repeated hours need it.
    pub instant: i128,
}

pub(crate) struct Rounding {
    pub largest: usize,
    pub smallest: usize,
    pub increment: i128,
    pub mode: String,
}

/// The offset of `zone` at an instant, in nanoseconds.
pub(crate) fn offset_ns(zone: Zone, epoch: i128) -> i128 {
    let millis = epoch.div_euclid(1_000_000) as i64;
    i128::from(zone::offset_at(zone, millis)) * SIZE[MINUTE]
}

/// The instants that show `local` (nanoseconds as if UTC) in the zone.
pub(crate) fn candidates(zone: Zone, local: i128) -> Vec<i128> {
    let mut out: Vec<i128> = Vec::new();
    for probe in [local - DAY_NS, local, local + DAY_NS] {
        let epoch = local - offset_ns(zone, probe);
        if epoch + offset_ns(zone, epoch) == local && !out.contains(&epoch) {
            out.push(epoch);
        }
    }
    out.sort_unstable();
    out
}

pub(crate) fn disambiguate(zone: Zone, local: i128, how: &str) -> Result<i128, JsError> {
    let found = candidates(zone, local);
    let pick = match (found.first(), found.last()) {
        (Some(first), Some(last)) => {
            if found.len() > 1 && how == "reject" {
                return fail("RangeError: that time happens twice");
            }
            if how == "later" { *last } else { *first }
        }
        _ => {
            if how == "reject" {
                return fail("RangeError: that time does not exist");
            }
            // In the gap: as far past it as it was into it.
            let before = offset_ns(zone, local - DAY_NS);
            let after = offset_ns(zone, local + DAY_NS);
            local - if how == "earlier" { after } else { before }
        }
    };
    check_instant(pick)
}

impl Point {
    pub fn local(date: Date, time: i128) -> i128 {
        i128::from(date.days()) * DAY_NS + time
    }

    pub fn zoned(zone: Zone, epoch: i128) -> Point {
        let local = epoch + offset_ns(zone, epoch);
        Point {
            date: Date::from_days(local.div_euclid(DAY_NS) as i64),
            time: local.rem_euclid(DAY_NS),
            zone: Some(zone),
            instant: epoch,
        }
    }

    pub fn plain(date: Date, time: i128) -> Point {
        Point {
            date,
            time,
            zone: None,
            instant: 0,
        }
    }

    /// Where this falls on the timeline; plain readings count as UTC.
    pub fn epoch(&self) -> i128 {
        match self.zone {
            Some(_) => self.instant,
            None => Point::local(self.date, self.time),
        }
    }

    /// The point with the same zone showing `date` and `time`.
    pub fn at(&self, date: Date, time: i128) -> Result<Point, JsError> {
        match self.zone {
            Some(zone) if date == self.date && time == self.time => {
                Ok(Point::zoned(zone, self.instant))
            }
            Some(zone) => {
                let epoch = disambiguate(zone, Point::local(date, time), "compatible")?;
                Ok(Point::zoned(zone, epoch))
            }
            None => Ok(Point::plain(date, time)),
        }
    }

    /// Calendar units on the wall clock, then exact time.
    pub fn add(&self, date: [i64; 4], time: i128, reject: bool) -> Result<Point, JsError> {
        let [years, months, weeks, days] = date;
        let days = weeks.saturating_mul(7).saturating_add(days);
        match self.zone {
            Some(zone) => {
                let mut epoch = self.instant;
                if years != 0 || months != 0 || days != 0 {
                    let moved = self.date.add(years, months, days, reject)?;
                    epoch = self.at(moved, self.time)?.instant;
                }
                let epoch = check_instant(epoch.saturating_add(time))?;
                Ok(Point::zoned(zone, epoch))
            }
            None => {
                let total = self.time.saturating_add(time);
                let carry = total.div_euclid(DAY_NS);
                if carry.unsigned_abs() > 300_000_000 {
                    return fail("RangeError: date is out of range");
                }
                let days = days.saturating_add(carry as i64);
                let date = self.date.add(years, months, days, reject)?;
                Ok(Point::plain(date, total.rem_euclid(DAY_NS)))
            }
        }
    }
}

/// The unrounded difference: calendar units and the time left over.
fn split(start: &Point, end: &Point, largest: usize) -> Result<([i64; 4], i128), JsError> {
    if largest > DAY || (largest == DAY && start.zone.is_none()) {
        return Ok(([0; 4], end.epoch() - start.epoch()));
    }
    let sign = (end.epoch() - start.epoch()).signum();
    if sign == 0 {
        return Ok(([0; 4], 0));
    }
    let mut day = end.date;
    let mut time;
    // Step the end date back while the clock would point the other way.
    let mut back = i64::from(start.zone.is_none() && (end.time - start.time).signum() == -sign);
    loop {
        if back > 0 {
            day = Date::from_days(end.date.days() - back * sign as i64);
        }
        let middle = start.at(day, start.time)?;
        time = end.epoch() - middle.epoch();
        if time.signum() != -sign || back > 2 {
            break;
        }
        back += 1;
    }
    Ok((start.date.until(day, largest.min(DAY)), time))
}

/// Rounds the difference at a calendar unit by looking at both neighbours.
fn nudge(
    start: &Point,
    end: &Point,
    date: [i64; 4],
    rounding: &Rounding,
) -> Result<([i64; 4], bool, f64), JsError> {
    let unit = rounding.smallest;
    let sign: i64 = if end.epoch() < start.epoch() { -1 } else { 1 };
    let increment = rounding.increment as i64;
    let mut low = [0; 4];
    low[..unit].copy_from_slice(&date[..unit]);
    let count = if unit == WEEK {
        // Weeks count from the date the larger units lead to.
        let base = start.date.add(low[0], low[1], 0, false)?;
        let days = base.until(end.date, DAY)[3];
        days / 7
    } else {
        date[unit]
    };
    low[unit] = count / increment * increment;
    let mut high = low;
    high[unit] += increment * sign;
    let from = start.add(low, 0, false)?.epoch();
    let to = start.add(high, 0, false)?.epoch();
    if to == from {
        return Ok((low, false, low[unit] as f64));
    }
    let done = end.epoch() - from;
    let span = to - from;
    let total = low[unit] as f64 + (increment * sign) as f64 * duration::ratio(done, span);
    // Round the progress between the neighbours, keeping the sign of the whole.
    let value = i128::from(low[unit] / increment) * span.abs() + i128::from(sign) * done.abs();
    let rounded = iso::round(value, span.abs(), &rounding.mode);
    let up = rounded / span.abs() != i128::from(low[unit] / increment);
    let up = up || done == span;
    Ok((if up { high } else { low }, up, total))
}

/// The duration from `start` to `end`.
pub(crate) fn difference(
    start: &Point,
    end: &Point,
    rounding: &Rounding,
) -> Result<duration::Fields, JsError> {
    let Rounding {
        largest,
        smallest,
        increment,
        ref mode,
    } = *rounding;
    let (date, time) = split(start, end, largest)?;
    let exact = smallest == NANOSECOND && increment == 1;
    if exact {
        return duration::balance(date, time, largest);
    }
    let zoned_day = smallest == DAY && start.zone.is_some();
    if smallest < DAY || zoned_day {
        let date = if largest > DAY {
            split(start, end, DAY)?.0
        } else {
            date
        };
        let (rounded, up, _) = nudge(start, end, date, rounding)?;
        let mut result = rounded;
        if up {
            // Rounding up may fill the units above; weeks only when asked for.
            let sign: i64 = if end.epoch() < start.epoch() { -1 } else { 1 };
            let reached = start.add(rounded, 0, false)?.epoch();
            for unit in (largest..smallest).rev() {
                if unit == WEEK && largest != WEEK {
                    continue;
                }
                let mut next = [0; 4];
                next[..=unit].copy_from_slice(&result[..=unit]);
                next[unit] += sign;
                let at = start.add(next, 0, false)?.epoch();
                if (reached - at).signum() == i128::from(-sign) {
                    break;
                }
                result = next;
            }
        }
        return duration::balance(result, 0, largest.min(DAY));
    }
    let step = SIZE[smallest] * increment;
    if largest > DAY || start.zone.is_none() {
        let total = if start.zone.is_none() && largest < DAY {
            let ns = time + i128::from(date[3]) * DAY_NS;
            iso::round(ns, step, mode)
        } else {
            iso::round(time, step, mode)
        };
        if start.zone.is_none() && largest < DAY {
            let days = total / DAY_NS;
            let sign = (end.epoch() - start.epoch()).signum() as i64;
            if days as i64 != date[3] && sign != 0 {
                // A rounded day more may make a month.
                let mut moved = date;
                moved[3] = 0;
                let base = start.add(moved, 0, false)?;
                let reached = base.add([0, 0, 0, days as i64], 0, false)?;
                let again = start.date.until(reached.date, largest);
                return duration::balance(again, total % DAY_NS, largest);
            }
            let date = [date[0], date[1], date[2], days as i64];
            return duration::balance(date, total % DAY_NS, largest);
        }
        return duration::balance(date, total, largest);
    }
    let rounded = iso::round(time, step, mode);
    duration::balance(date, rounded, largest)
}

/// The difference in `unit`, with its fraction.
pub(crate) fn total(start: &Point, end: &Point, unit: usize) -> Result<f64, JsError> {
    if unit > DAY || (unit == DAY && start.zone.is_none()) {
        return Ok(duration::ratio(end.epoch() - start.epoch(), SIZE[unit]));
    }
    let (date, _) = split(start, end, unit)?;
    let rounding = Rounding {
        largest: unit,
        smallest: unit,
        increment: 1,
        mode: String::from("trunc"),
    };
    Ok(nudge(start, end, date, &rounding)?.2)
}

pub(crate) fn relative_to(engine: &mut Engine, value: &Value) -> Result<Point, JsError> {
    if let Some(data) = slots::<Temporal>(engine, value) {
        match data.kind {
            Kind::Zoned => return Ok(Point::zoned(data.zone, data.epoch)),
            Kind::Date | Kind::DateTime => return Ok(Point::plain(data.date, 0)),
            _ => {}
        }
    }
    let data = if let Value::Str(text) = value {
        let parsed = iso::parse_any(text).filter(|p| p.dated);
        match parsed {
            Some(p) if p.zone.is_some() => {
                convert::convert(engine, Kind::Zoned, value, &Value::Undefined)?
            }
            _ => convert::convert(engine, Kind::DateTime, value, &Value::Undefined)?,
        }
    } else if is_object(engine, value) {
        convert::relative_bag(engine, value)?
    } else {
        return fail("TypeError: invalid relativeTo");
    };
    Ok(match data.kind {
        Kind::Zoned => Point::zoned(data.zone, data.epoch),
        _ => Point::plain(data.date, 0),
    })
}
