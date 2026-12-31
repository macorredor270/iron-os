//! The entries of a `Map` or `Set`: a list in insertion order, and a hash
//! table of where each key is in it.

use crate::units::Text;
use crate::value::{Value, same_value_zero};
use alloc::vec::Vec;

#[derive(Debug)]
struct Entry {
    /// [`Value::Tdz`] where an entry was removed.
    key: Value,
    value: Value,
    /// Its number among all there ever were, so an iteration survives any
    /// change.
    place: u64,
}

/// A place of the table: the hash of a key, and one more than where it is.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    hash: u32,
    at: u32,
}

/// `Place::at` where an entry was removed; 0 is a free one.
const GONE: u32 = u32::MAX;
/// Lists up to this long are searched without a table.
const SCANNED: usize = 4;

#[derive(Debug, Default)]
pub struct Entries {
    list: Vec<Entry>,
    /// Before this one, only removed ones.
    first: usize,
    live: usize,
    /// A power of two long, at most half of it used; empty for a short list.
    table: Vec<Place>,
    used: usize,
    next: u64,
}

fn mix(bits: u64) -> u32 {
    let wide = u128::from(bits ^ 0x9e37_79b9_7f4a_7c15) * 0xd6e8_feb8_6659_fd93;
    ((wide >> 64) as u64 ^ wide as u64) as u32
}

fn hash(key: &Value) -> u32 {
    match key {
        Value::Undefined | Value::Tdz => 1,
        Value::Null => 2,
        Value::Bool(value) => 3 + u32::from(*value),
        // One `NaN` and one zero.
        Value::Number(value) if value.is_nan() => 5,
        Value::Number(value) => mix((value + 0.0).to_bits()),
        Value::BigInt(value) => Text::from(crate::bigint::to_radix(value, 16)).hash(),
        Value::Str(value) => value.hash(),
        Value::Object(id) => mix(u64::from(*id) << 8),
    }
}

impl Entries {
    /// Where `key` is in the table and in the list; without a table, the
    /// first is of no use.
    #[inline]
    fn find(&self, key: &Value, hash: u32) -> Option<(usize, usize)> {
        if self.table.is_empty() {
            let mut list = self.list.iter().enumerate();
            return list
                .find(|(_, entry)| same_value_zero(&entry.key, key))
                .map(|(at, _)| (0, at));
        }
        let mask = self.table.len() - 1;
        let mut place = hash as usize & mask;
        loop {
            match self.table[place] {
                Place { at: 0, .. } => return None,
                found if found.hash == hash && found.at != GONE => {
                    let at = found.at as usize - 1;
                    if same_value_zero(&self.list[at].key, key) {
                        return Some((place, at));
                    }
                }
                _ => {}
            }
            place = (place + 1) & mask;
        }
    }

    fn add(&mut self, hash: u32, at: usize) {
        let mask = self.table.len() - 1;
        let mut place = hash as usize & mask;
        while self.table[place].at != 0 {
            place = (place + 1) & mask;
        }
        self.table[place] = Place {
            hash,
            at: at as u32 + 1,
        };
        self.used += 1;
    }

    /// Drops the removed entries and makes the table again.
    fn rebuild(&mut self) {
        if self.live < self.list.len() {
            self.list
                .retain(|entry| !matches!(entry.key, Value::Tdz));
        }
        self.first = 0;
        self.table = Vec::new();
        self.used = 0;
        if self.list.len() > SCANNED {
            let size = (self.list.len() * 4).next_power_of_two();
            self.table.resize(size, Place::default());
            for at in 0..self.list.len() {
                self.add(hash(&self.list[at].key), at);
            }
        }
    }

    pub fn get(&self, key: &Value) -> Option<&Value> {
        let (_, at) = self.find(key, self.hash_for(key))?;
        Some(&self.list[at].value)
    }

    /// The hash of `key`, if the search will need it.
    #[inline]
    fn hash_for(&self, key: &Value) -> u32 {
        if self.table.is_empty() { 0 } else { hash(key) }
    }

    pub fn set(&mut self, key: Value, value: Value) {
        let mut code = self.hash_for(&key);
        if let Some((_, at)) = self.find(&key, code) {
            self.list[at].value = value;
            return;
        }
        let key = match key {
            Value::Number(number) => Value::Number(number + 0.0),
            Value::Tdz => Value::Undefined,
            key => key,
        };
        if self.table.is_empty() {
            code = hash(&key);
        }
        self.list.push(Entry {
            key,
            value,
            place: self.next,
        });
        self.next += 1;
        self.live += 1;
        if self.table.is_empty() {
            if self.list.len() > SCANNED {
                self.rebuild();
            }
        } else if (self.used + 1) * 2 > self.table.len() {
            self.rebuild();
        } else {
            self.add(code, self.list.len() - 1);
        }
    }

    pub fn remove(&mut self, key: &Value) -> bool {
        let Some((place, at)) = self.find(key, self.hash_for(key)) else {
            return false;
        };
        if let Some(place) = self.table.get_mut(place) {
            place.at = GONE;
        }
        let entry = &mut self.list[at];
        entry.key = Value::Tdz;
        entry.value = Value::Undefined;
        self.live -= 1;
        self.trim();
        true
    }

    /// After entries were removed: a queue is read from its first one, and
    /// what is mostly holes is put together.
    fn trim(&mut self) {
        while let Some(entry) = self.list.get(self.first)
            && matches!(entry.key, Value::Tdz)
        {
            self.first += 1;
        }
        if self.list.len() > 32 && self.live * 2 < self.list.len() || self.live == 0 {
            self.rebuild();
        }
    }

    pub fn clear(&mut self) {
        *self = Entries {
            next: self.next,
            ..Entries::default()
        };
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.list[self.first..]
            .iter()
            .filter(|entry| !matches!(entry.key, Value::Tdz))
            .map(|entry| (&entry.key, &entry.value))
    }

    /// Removes the entries whose key is `dead`.
    pub(crate) fn drop_keys(&mut self, dead: impl Fn(&Value) -> bool) {
        let before = self.live;
        for entry in &mut self.list {
            if !matches!(entry.key, Value::Tdz) && dead(&entry.key) {
                entry.key = Value::Tdz;
                entry.value = Value::Undefined;
                self.live -= 1;
            }
        }
        if self.live < before {
            self.rebuild();
        }
    }

    /// The first entry at `place` or later, and the place after it.
    pub fn from(&self, place: u64) -> Option<(u64, Value, Value)> {
        let first = self.list.get(self.first)?.place;
        // Places follow one another, but for the holes a rebuild took out.
        let near = self.first + place.saturating_sub(first) as usize;
        let mut at = match self.list.get(near) {
            Some(entry) if entry.place == place || near == self.first => near,
            _ => self.list.partition_point(|entry| entry.place < place),
        };
        loop {
            let entry = self.list.get(at)?;
            if !matches!(entry.key, Value::Tdz) {
                return Some((entry.place + 1, entry.key.clone(), entry.value.clone()));
            }
            at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    /// The same operations on a plain list.
    #[test]
    fn entries_match_a_list() {
        let mut entries = Entries::default();
        let mut list: Vec<(u64, u32, u32)> = Vec::new();
        let (mut seed, mut next) = (7u32, 0u64);
        let key = |n: u32| match n % 4 {
            0 => Value::Number(f64::from(n)),
            1 => Value::str(&alloc::format!("key {n}")),
            2 => Value::Object(n),
            _ => Value::Number(f64::from(n) + 0.5),
        };
        for round in 0..20_000u32 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = (seed >> 8) % 300;
            let known = list.iter().position(|entry| entry.1 == n);
            // Growing and shrinking in turns.
            if (seed >> 4) % 8 < if round / 2000 % 2 == 0 { 6 } else { 2 } {
                entries.set(key(n), Value::Number(f64::from(round)));
                match known {
                    Some(at) => list[at].2 = round,
                    None => {
                        list.push((next, n, round));
                        next += 1;
                    }
                }
            } else {
                assert_eq!(entries.remove(&key(n)), known.is_some());
                known.map(|at| list.remove(at));
            }
            assert_eq!(entries.len(), list.len());
            let place = u64::from(seed >> 3) % (next + 2);
            let expected = list.iter().find(|entry| entry.0 >= place);
            let found = entries.from(place).map(|(after, _, value)| (after, value));
            assert_eq!(
                found,
                expected.map(|e| (e.0 + 1, Value::Number(f64::from(e.2))))
            );
            let value = list.iter().find(|e| e.1 == n).map(|e| f64::from(e.2));
            assert_eq!(entries.get(&key(n)), value.map(Value::Number).as_ref());
        }
        entries.clear();
        assert!(entries.is_empty() && entries.from(0).is_none());
        entries.set(Value::Number(-0.0), Value::Null);
        entries.set(Value::Number(f64::NAN), Value::Null);
        assert!(entries.get(&Value::Number(0.0)).is_some());
        assert!(entries.get(&Value::Number(f64::NAN)).is_some());
        assert_eq!(entries.from(0).map(|e| e.0), Some(next + 1));
    }
}
