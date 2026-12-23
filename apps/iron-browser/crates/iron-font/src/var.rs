//! OpenType variations: `fvar`/`avar` coordinates, `gvar` outline deltas with
//! inference of untouched points, and `HVAR` advance deltas.

use crate::webfont::{i8_at, i16_at, off32, u8_at, u16_at, u32_at};
use alloc::vec;
use alloc::vec::Vec;

const MAX_AXES: usize = 64;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Axis {
    pub tag: [u8; 4],
    pub min: f32,
    pub default: f32,
    pub max: f32,
}

pub(crate) fn axes(fvar: &[u8]) -> Vec<Axis> {
    let read = || {
        let first = usize::from(u16_at(fvar, 4)?);
        let count = usize::from(u16_at(fvar, 8)?);
        let size = usize::from(u16_at(fvar, 10)?);
        if count > MAX_AXES || size < 20 {
            return None;
        }
        let fixed = |o: usize| Some(u32_at(fvar, o)? as i32 as f32 / 65536.0);
        (0..count)
            .map(|i| {
                let at = first + i * size;
                Some(Axis {
                    tag: u32_at(fvar, at)?.to_be_bytes(),
                    min: fixed(at + 4)?,
                    default: fixed(at + 8)?,
                    max: fixed(at + 12)?,
                })
            })
            .collect::<Option<Vec<_>>>()
    };
    read().unwrap_or_default()
}

fn f2dot14(d: &[u8], o: usize) -> Option<f32> {
    Some(f32::from(i16_at(d, o)?) / 16384.0)
}

/// Maps a user value of axis number `index` to the range -1..1.
pub(crate) fn normalize(axis: &Axis, index: usize, value: f32, avar: &[u8]) -> f32 {
    let v = value.max(axis.min).min(axis.max);
    let n = if v < axis.default && axis.default > axis.min {
        (v - axis.default) / (axis.default - axis.min)
    } else if v > axis.default && axis.max > axis.default {
        (v - axis.default) / (axis.max - axis.default)
    } else {
        0.0
    };
    remap(avar, index, n).unwrap_or(n)
}

/// The piecewise linear map of `avar`.
fn remap(avar: &[u8], index: usize, n: f32) -> Option<f32> {
    let mut at = 8;
    for _ in 0..index {
        at += 2 + usize::from(u16_at(avar, at)?) * 4;
    }
    let count = usize::from(u16_at(avar, at)?);
    let mut prev: Option<(f32, f32)> = None;
    for i in 0..count {
        let from = f2dot14(avar, at + 2 + i * 4)?;
        let to = f2dot14(avar, at + 4 + i * 4)?;
        if n <= from {
            return Some(match prev {
                Some((f, t)) if from > f => t + (to - t) * (n - f) / (from - f),
                _ => to,
            });
        }
        prev = Some((from, to));
    }
    None
}

/// Weight of one axis of a variation region at coordinate `v`.
fn tent(v: f32, start: f32, peak: f32, end: f32) -> f32 {
    if peak == 0.0 || v == peak || start > peak || peak > end || (start < 0.0 && end > 0.0) {
        1.0
    } else if v <= start || v >= end {
        0.0
    } else if v < peak {
        (v - start) / (peak - start)
    } else {
        (end - v) / (end - peak)
    }
}

/// One delta of an item variation store at `coords`.
fn item_delta(store: &[u8], outer: usize, inner: usize, coords: &[f32]) -> Option<f32> {
    if outer >= usize::from(u16_at(store, 6)?) {
        return None;
    }
    let regions = store.get(off32(store, 2)?..)?;
    let axis_count = usize::from(u16_at(regions, 0)?);
    let data = store.get(off32(store, 8 + outer * 4)?..)?;
    if inner >= usize::from(u16_at(data, 0)?) {
        return None;
    }
    let words = u16_at(data, 2)?;
    let long = words & 0x8000 != 0;
    let words = usize::from(words & 0x7fff);
    let used = usize::from(u16_at(data, 4)?);
    if words > used || used > 1024 {
        return None;
    }
    let small = if long { 2 } else { 1 };
    let mut at = 6 + used * 2 + inner * (used + words) * small;
    let mut total = 0.0;
    for i in 0..used {
        let delta = match (i < words, long) {
            (true, true) => {
                at += 4;
                u32_at(data, at - 4)? as i32 as f32
            }
            (true, false) | (false, true) => {
                at += 2;
                f32::from(i16_at(data, at - 2)?)
            }
            (false, false) => {
                at += 1;
                f32::from(i8_at(data, at - 1)?)
            }
        };
        let region = 4 + usize::from(u16_at(data, 6 + i * 2)?) * axis_count * 6;
        let mut scalar = 1.0;
        for axis in 0..axis_count.min(MAX_AXES) {
            let o = region + axis * 6;
            scalar *= tent(
                coords.get(axis).copied().unwrap_or(0.0),
                f2dot14(regions, o)?,
                f2dot14(regions, o + 2)?,
                f2dot14(regions, o + 4)?,
            );
            if scalar == 0.0 {
                break;
            }
        }
        total += scalar * delta;
    }
    Some(total)
}

/// Advance change of `gid` in font units, from `HVAR`.
pub(crate) fn hvar_delta(hvar: &[u8], gid: u16, coords: &[f32]) -> Option<f32> {
    let store = hvar.get(off32(hvar, 4)?..)?;
    let map = off32(hvar, 8)?;
    let (outer, inner) = if map == 0 {
        (0, usize::from(gid))
    } else {
        let map = hvar.get(map..)?;
        let entry = u8_at(map, 1)?;
        let (count, data) = if u8_at(map, 0)? == 0 {
            (usize::from(u16_at(map, 2)?), 4)
        } else {
            (u32_at(map, 2)? as usize, 6)
        };
        let size = usize::from((entry >> 4) & 3) + 1;
        let index = usize::from(gid).min(count.checked_sub(1)?);
        let mut v = 0u32;
        for i in 0..size {
            v = v << 8 | u32::from(u8_at(map, data + index * size + i)?);
        }
        let bits = u32::from(entry & 15) + 1;
        ((v >> bits) as usize, (v & ((1 << bits) - 1)) as usize)
    };
    item_delta(store, outer, inner, coords)
}

/// Point numbers of a packed list; empty means every point.
fn packed_points(d: &[u8], at: &mut usize) -> Option<Vec<usize>> {
    let mut count = usize::from(u8_at(d, *at)?);
    *at += 1;
    if count & 0x80 != 0 {
        count = (count & 0x7f) << 8 | usize::from(u8_at(d, *at)?);
        *at += 1;
    }
    let mut out = Vec::with_capacity(count);
    let mut point = 0;
    while out.len() < count {
        let control = u8_at(d, *at)?;
        *at += 1;
        for _ in 0..=(control & 0x7f) {
            point += if control & 0x80 != 0 {
                *at += 2;
                usize::from(u16_at(d, *at - 2)?)
            } else {
                *at += 1;
                usize::from(u8_at(d, *at - 1)?)
            };
            if out.len() < count {
                out.push(point);
            }
        }
    }
    Some(out)
}

fn packed_deltas(d: &[u8], at: &mut usize, count: usize) -> Option<Vec<f32>> {
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        let control = u8_at(d, *at)?;
        *at += 1;
        for _ in 0..=(control & 0x3f) {
            let v = match control & 0xc0 {
                0x80 => 0.0,
                0x40 => {
                    *at += 2;
                    f32::from(i16_at(d, *at - 2)?)
                }
                0 => {
                    *at += 1;
                    f32::from(i8_at(d, *at - 1)?)
                }
                _ => {
                    *at += 4;
                    u32_at(d, *at - 4)? as i32 as f32
                }
            };
            if out.len() < count {
                out.push(v);
            }
        }
    }
    Some(out)
}

/// Movement of an untouched coordinate between two touched neighbours.
fn infer(c: f32, c1: f32, d1: f32, c2: f32, d2: f32) -> f32 {
    if c1 == c2 {
        return if d1 == d2 { d1 } else { 0.0 };
    }
    let ((lo, dlo), (hi, dhi)) = if c1 < c2 {
        ((c1, d1), (c2, d2))
    } else {
        ((c2, d2), (c1, d1))
    };
    if c <= lo {
        dlo
    } else if c >= hi {
        dhi
    } else {
        dlo + (dhi - dlo) * (c - lo) / (hi - lo)
    }
}

/// Infers the deltas of the points a tuple does not list, contour by contour.
fn infer_untouched(
    points: &[(f32, f32)],
    ends: &[usize],
    touched: &[bool],
    deltas: &mut [(f32, f32)],
) {
    let mut from = 0;
    for &end in ends {
        let marks: Vec<usize> = (from..=end).filter(|&i| touched[i]).collect();
        for (k, &a) in marks.iter().enumerate() {
            let b = marks[(k + 1) % marks.len()];
            let mut i = if a == end { from } else { a + 1 };
            while i != b && !touched[i] {
                let (p, p1, p2, d1, d2) = (points[i], points[a], points[b], deltas[a], deltas[b]);
                deltas[i] = (
                    infer(p.0, p1.0, d1.0, p2.0, d2.0),
                    infer(p.1, p1.1, d1.1, p2.1, d2.1),
                );
                i = if i == end { from } else { i + 1 };
            }
        }
        from = end + 1;
    }
}

/// Summed `gvar` deltas of `gid`. `points` includes the four phantom points;
/// `ends` closes the contours of a simple glyph.
pub(crate) fn gvar_deltas(
    gvar: &[u8],
    gid: u16,
    coords: &[f32],
    points: &[(f32, f32)],
    ends: &[usize],
) -> Option<Vec<(f32, f32)>> {
    let axis_count = usize::from(u16_at(gvar, 4)?);
    if axis_count != coords.len() || gid >= u16_at(gvar, 12)? {
        return None;
    }
    let shared = off32(gvar, 8)?;
    let base = off32(gvar, 16)?;
    let gid = usize::from(gid);
    let (start, end) = if u16_at(gvar, 14)? & 1 != 0 {
        (off32(gvar, 20 + gid * 4)?, off32(gvar, 24 + gid * 4)?)
    } else {
        (
            usize::from(u16_at(gvar, 20 + gid * 2)?) * 2,
            usize::from(u16_at(gvar, 22 + gid * 2)?) * 2,
        )
    };
    let data = gvar.get(base + start..base + end)?;
    let mut total = vec![(0.0f32, 0.0f32); points.len()];
    if data.is_empty() {
        return Some(total);
    }
    let tuples = u16_at(data, 0)?;
    let mut body = usize::from(u16_at(data, 2)?);
    let shared_points = if tuples & 0x8000 != 0 {
        packed_points(data, &mut body)?
    } else {
        Vec::new()
    };
    let mut header = 4;
    // Keeps a hostile file from repeating a large tuple thousands of times.
    let mut work = 0usize;
    for _ in 0..tuples & 0x0fff {
        let size = usize::from(u16_at(data, header)?);
        let index = u16_at(data, header + 2)?;
        header += 4;
        let tuple = |d: &[u8], o: usize| -> Option<Vec<f32>> {
            (0..axis_count).map(|i| f2dot14(d, o + i * 2)).collect()
        };
        let peak = if index & 0x8000 != 0 {
            header += axis_count * 2;
            tuple(data, header - axis_count * 2)?
        } else {
            tuple(gvar, shared + usize::from(index & 0x0fff) * axis_count * 2)?
        };
        let region = if index & 0x4000 != 0 {
            header += axis_count * 4;
            Some((
                tuple(data, header - axis_count * 4)?,
                tuple(data, header - axis_count * 2)?,
            ))
        } else {
            None
        };
        let mut at = body;
        body += size;
        let mut scalar = 1.0;
        for (i, (&v, &p)) in coords.iter().zip(&peak).enumerate() {
            let (lo, hi) = match &region {
                Some((lo, hi)) => (lo[i], hi[i]),
                None => (p.min(0.0), p.max(0.0)),
            };
            scalar *= tent(v, lo, p, hi);
        }
        if scalar == 0.0 {
            continue;
        }
        work += points.len();
        if work > 1 << 20 {
            return None;
        }
        let own;
        let listed = if index & 0x2000 != 0 {
            own = packed_points(data, &mut at)?;
            &own
        } else {
            &shared_points
        };
        let count = if listed.is_empty() {
            points.len()
        } else {
            listed.len()
        };
        let xs = packed_deltas(data, &mut at, count)?;
        let ys = packed_deltas(data, &mut at, count)?;
        let mut deltas = vec![(0.0, 0.0); points.len()];
        if listed.is_empty() {
            for (d, (x, y)) in deltas.iter_mut().zip(xs.into_iter().zip(ys)) {
                *d = (x, y);
            }
        } else {
            let mut touched = vec![false; points.len()];
            for (k, &i) in listed.iter().enumerate() {
                if let Some(d) = deltas.get_mut(i) {
                    *d = (xs[k], ys[k]);
                    touched[i] = true;
                }
            }
            if ends.last().is_none_or(|&e| e < points.len()) {
                infer_untouched(points, ends, &touched, &mut deltas);
            }
        }
        for (t, d) in total.iter_mut().zip(deltas) {
            t.0 += d.0 * scalar;
            t.1 += d.1 * scalar;
        }
    }
    Some(total)
}
