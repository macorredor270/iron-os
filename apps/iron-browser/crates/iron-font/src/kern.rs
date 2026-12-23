//! Pair kerning: the `kern` feature of `GPOS`, or the old `kern` table.

use crate::webfont::{i16_at, off32, u16_at, u32_at};
use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use core::ops::Range;

const MAX_SUBTABLES: usize = 512;

pub(crate) enum Kern {
    /// For each lookup, the offsets of its pair subtables in the file.
    Gpos(Vec<Vec<usize>>),
    /// Offsets of the format 0 subtables of `kern`.
    Table(Vec<usize>),
}

impl Kern {
    pub fn parse(bytes: &[u8], gpos: Range<usize>, kern: Range<usize>) -> Self {
        let lookups = pair_lookups(bytes, gpos).unwrap_or_default();
        if lookups.is_empty() {
            Self::Table(old_subtables(bytes, kern).unwrap_or_default())
        } else {
            Self::Gpos(lookups)
        }
    }

    /// Adjustment of the advance of `a` before `b`, in font units.
    pub fn pair(&self, bytes: &[u8], a: u16, b: u16) -> i32 {
        match self {
            // Inside a lookup the first subtable that applies wins.
            Self::Gpos(lookups) => lookups
                .iter()
                .filter_map(|l| l.iter().find_map(|&at| pair_pos(bytes.get(at..)?, a, b)))
                .map(i32::from)
                .sum(),
            Self::Table(tables) => tables
                .iter()
                .filter_map(|&at| old_pair(bytes.get(at..)?, a, b))
                .map(i32::from)
                .sum(),
        }
    }
}

fn pair_lookups(bytes: &[u8], gpos: Range<usize>) -> Option<Vec<Vec<usize>>> {
    let base = gpos.start;
    let table = bytes.get(gpos)?;
    let features = usize::from(u16_at(table, 6)?);
    let lookups = usize::from(u16_at(table, 8)?);
    let mut wanted = BTreeSet::new();
    for i in 0..usize::from(u16_at(table, features)?) {
        let record = features + 2 + i * 6;
        if table.get(record..record + 4)? != b"kern" {
            continue;
        }
        let feature = features + usize::from(u16_at(table, record + 4)?);
        for k in 0..usize::from(u16_at(table, feature + 2)?).min(MAX_SUBTABLES) {
            wanted.insert(u16_at(table, feature + 4 + k * 2)?);
        }
    }
    let mut out = Vec::new();
    let mut total = 0;
    for index in wanted {
        let lookup = lookups + usize::from(u16_at(table, lookups + 2 + usize::from(index) * 2)?);
        let kind = u16_at(table, lookup)?;
        let mut subtables = Vec::new();
        for k in 0..usize::from(u16_at(table, lookup + 4)?) {
            let mut at = lookup + usize::from(u16_at(table, lookup + 6 + k * 2)?);
            let mut kind = kind;
            // Extension subtables only widen the offset.
            if kind == 9 {
                kind = u16_at(table, at + 2)?;
                at += off32(table, at + 4)?;
            }
            total += 1;
            if total > MAX_SUBTABLES {
                return Some(out);
            }
            if kind == 2 {
                subtables.push(base + at);
            }
        }
        if !subtables.is_empty() {
            out.push(subtables);
        }
    }
    Some(out)
}

/// Binary search over `count` records; `key` reads the key of one.
fn search(count: usize, target: u32, key: impl Fn(usize) -> Option<u32>) -> Option<usize> {
    let (mut lo, mut hi) = (0, count);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let k = key(mid)?;
        if k < target {
            lo = mid + 1;
        } else if k > target {
            hi = mid;
        } else {
            return Some(mid);
        }
    }
    None
}

/// The range record (start, end, value) holding `glyph`.
fn in_ranges(d: &[u8], first: usize, count: usize, glyph: u16) -> Option<(u16, u16)> {
    let (mut lo, mut hi) = (0, count);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let at = first + mid * 6;
        let start = u16_at(d, at)?;
        if glyph < start {
            hi = mid;
        } else if glyph > u16_at(d, at + 2)? {
            lo = mid + 1;
        } else {
            return Some((start, u16_at(d, at + 4)?));
        }
    }
    None
}

fn coverage(d: &[u8], glyph: u16) -> Option<usize> {
    let count = usize::from(u16_at(d, 2)?);
    match u16_at(d, 0)? {
        1 => search(count, u32::from(glyph), |i| {
            u16_at(d, 4 + i * 2).map(u32::from)
        }),
        2 => {
            let (start, index) = in_ranges(d, 4, count, glyph)?;
            Some(usize::from(index) + usize::from(glyph - start))
        }
        _ => None,
    }
}

fn class(d: &[u8], glyph: u16) -> usize {
    let read = || match u16_at(d, 0)? {
        1 => {
            let i = glyph.checked_sub(u16_at(d, 2)?)?;
            (i < u16_at(d, 4)?).then(|| u16_at(d, 6 + usize::from(i) * 2))?
        }
        2 => Some(in_ranges(d, 4, usize::from(u16_at(d, 2)?), glyph)?.1),
        _ => None,
    };
    usize::from(read().unwrap_or(0))
}

/// Horizontal advance adjustment of the first glyph; `None` when the subtable
/// does not apply to the pair.
fn pair_pos(d: &[u8], a: u16, b: u16) -> Option<i16> {
    let covered = coverage(d.get(usize::from(u16_at(d, 2)?)..)?, a)?;
    let first = u16_at(d, 4)?;
    let second = u16_at(d, 6)?;
    let size = |format: u16| format.count_ones() as usize * 2;
    let advance = |at: usize| {
        if first & 4 == 0 {
            Some(0)
        } else {
            i16_at(d, at + size(first & 3))
        }
    };
    let record = size(first) + size(second);
    match u16_at(d, 0)? {
        1 => {
            if covered >= usize::from(u16_at(d, 8)?) {
                return None;
            }
            let set = usize::from(u16_at(d, 10 + covered * 2)?);
            let count = usize::from(u16_at(d, set)?);
            let i = search(count, u32::from(b), |i| {
                u16_at(d, set + 2 + i * (2 + record)).map(u32::from)
            })?;
            advance(set + 4 + i * (2 + record))
        }
        2 => {
            let one = class(d.get(usize::from(u16_at(d, 8)?)..)?, a);
            let two = class(d.get(usize::from(u16_at(d, 10)?)..)?, b);
            let ones = usize::from(u16_at(d, 12)?);
            let twos = usize::from(u16_at(d, 14)?);
            if one >= ones || two >= twos {
                return None;
            }
            // At most 2^32 records of 32 bytes: checked for 32-bit targets.
            let index = one.checked_mul(twos)?.checked_add(two)?;
            let at = index.checked_mul(record)?.checked_add(16)?;
            if at > d.len() {
                return None;
            }
            advance(at)
        }
        _ => None,
    }
}

fn old_subtables(bytes: &[u8], kern: Range<usize>) -> Option<Vec<usize>> {
    let base = kern.start;
    let table = bytes.get(kern)?;
    if u16_at(table, 0)? != 0 {
        return None;
    }
    let mut at = 4;
    let mut out = Vec::new();
    for _ in 0..usize::from(u16_at(table, 2)?).min(32) {
        let length = usize::from(u16_at(table, at + 2)?);
        // Horizontal kerning values in format 0.
        if u16_at(table, at + 4)? & 0xff07 == 1 {
            out.push(base + at);
        }
        at += length.max(6);
    }
    Some(out)
}

fn old_pair(d: &[u8], a: u16, b: u16) -> Option<i16> {
    let count = usize::from(u16_at(d, 6)?);
    let target = u32::from(a) << 16 | u32::from(b);
    let i = search(count, target, |i| u32_at(d, 14 + i * 6))?;
    i16_at(d, 18 + i * 6)
}
