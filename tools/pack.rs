//! Packs the programs inside the kernels, for `kernel/src/pack.rs` to unpack.
//! Host check: rustc --edition 2024 --test tools/pack.rs

#[path = "../kernel/src/pack.rs"]
mod format;

use format::{Coder, MAX_MATCH, MIN_MATCH, Model, Step};

/// Matches tried at each position.
const DEPTH: usize = 128;
/// Costs in 1/16 of a bit.
const BIT: u32 = 16;

struct Encoder {
    out: Vec<u8>,
    low: u64,
    range: u32,
    /// Bytes held back because a carry may still change them.
    held: u8,
    held_ff: usize,
}

impl Encoder {
    fn shift(&mut self) {
        if self.low < 0xff00_0000 || self.low > u32::MAX as u64 {
            let carry = (self.low >> 32) as u8;
            self.out.push(self.held.wrapping_add(carry));
            for _ in 0..self.held_ff {
                self.out.push(0xffu8.wrapping_add(carry));
            }
            self.held_ff = 0;
            self.held = (self.low >> 24) as u8;
        } else {
            self.held_ff += 1;
        }
        self.low = (self.low & 0x00ff_ffff) << 8;
    }
}

impl Coder for Encoder {
    fn code(&mut self, chance: u16, bit: u32) -> u32 {
        let bound = (self.range >> 11) * chance as u32;
        if bit == 0 {
            self.range = bound;
        } else {
            self.low += bound as u64;
            self.range -= bound;
        }
        while self.range < 1 << 24 {
            self.range <<= 8;
            self.shift();
        }
        bit
    }
}

/// Typical cost of each byte after each kind of byte.
fn literal_costs(data: &[u8]) -> Vec<[u32; 256]> {
    let mut counts = vec![[1u32; 256]; 8];
    for pair in data.windows(2) {
        counts[pair[0] as usize >> 5][pair[1] as usize] += 1;
    }
    for row in &mut counts {
        let total: u32 = row.iter().sum();
        for count in row {
            *count = ((total as f64 / *count as f64).log2() * BIT as f64) as u32 + BIT;
        }
    }
    counts
}

fn match_cost(length: usize, distance: usize, repeat: bool) -> u32 {
    let length_cost = if length < 10 { 3 } else { 6 } * BIT;
    if repeat {
        return 2 * BIT + length_cost;
    }
    2 * BIT + length_cost + (3 + distance.ilog2()) * BIT
}

/// The cheapest way through `data` that these costs can tell.
fn plan(data: &[u8]) -> Vec<Step> {
    let size = data.len();
    let costs = literal_costs(data);
    let common = |a: usize, b: usize| {
        let pairs = data[a..].iter().zip(&data[b..]).take(MAX_MATCH);
        pairs.take_while(|(a, b)| a == b).count()
    };
    let mut cost = vec![u32::MAX; size + 1];
    // How the cheapest way arrives at each position, and its last distance.
    let mut arrive = vec![Step::Literal(0); size + 1];
    let mut last = vec![1usize; size + 1];
    let mut head = vec![0u32; 1 << 16];
    let mut earlier = vec![0u32; size];
    cost[0] = 0;
    for at in 0..size {
        let previous = if at == 0 { 0 } else { data[at - 1] };
        let here = cost[at];
        let literal = here + costs[previous as usize >> 5][data[at] as usize];
        if literal < cost[at + 1] {
            cost[at + 1] = literal;
            arrive[at + 1] = Step::Literal(data[at]);
            last[at + 1] = last[at];
        }
        let repeat = last[at];
        let mut offer = |from: usize, lengths: std::ops::RangeInclusive<usize>, repeat| {
            let distance = at - from;
            for length in lengths {
                let price = here + match_cost(length, distance, repeat);
                if price < cost[at + length] {
                    cost[at + length] = price;
                    arrive[at + length] = Step::Match { length, distance };
                    last[at + length] = distance;
                }
            }
        };
        if repeat <= at {
            let from = at - repeat;
            offer(from, MIN_MATCH..=common(from, at), true);
        }
        if at + 3 > size {
            continue;
        }
        let key = u32::from_le_bytes([data[at], data[at + 1], data[at + 2], 0]);
        let slot = &mut head[(key.wrapping_mul(0x9e37_79b1) >> 16) as usize];
        earlier[at] = std::mem::replace(slot, at as u32 + 1);
        let (mut candidate, mut longest) = (earlier[at] as usize, MIN_MATCH);
        for _ in 0..DEPTH {
            if candidate == 0 || longest == MAX_MATCH {
                break;
            }
            let from = candidate - 1;
            let length = common(from, at);
            // A longer match further back is no use for the shorter lengths.
            if length > longest {
                offer(from, longest + 1..=length, false);
                longest = length;
            }
            candidate = earlier[from] as usize;
        }
    }
    let mut steps = Vec::new();
    let mut at = size;
    while at > 0 {
        steps.push(arrive[at]);
        at -= match arrive[at] {
            Step::Literal(_) => 1,
            Step::Match { length, .. } => length,
        };
    }
    steps.reverse();
    steps
}

pub fn pack(data: &[u8]) -> Vec<u8> {
    let mut encoder = Encoder {
        out: Vec::new(),
        low: 0,
        range: u32::MAX,
        held: 0,
        held_ff: 0,
    };
    let mut model = Model::default();
    let (mut at, mut previous) = (0, 0);
    for step in plan(data) {
        model.step(&mut encoder, at, previous, step);
        at += match step {
            Step::Literal(_) => 1,
            Step::Match { length, .. } => length,
        };
        previous = data[at - 1];
    }
    for _ in 0..5 {
        encoder.shift();
    }
    let mut out = (data.len() as u32).to_le_bytes().to_vec();
    out.extend(encoder.out);
    assert!(
        format::unpack(&out).as_deref() == Some(data),
        "pack: round trip"
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_damaged_input() {
        let mut mixed = vec![7u8; 1000];
        mixed.extend((0..30_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8));
        mixed.extend(b"abcabcabcabcabcabc");
        mixed.extend_from_within(500..20_000);
        for data in [&b""[..], b"a", b"abc", &mixed, &[0; 70_000], &[0xff; 3000]] {
            pack(data); // checks its own round trip
        }
        let packed = pack(&mixed);
        assert!(packed.len() < mixed.len());
        // The first coded byte is always 0 and the last ones only flush.
        for at in (5..packed.len() - 5).step_by(97) {
            let mut bad = packed.clone();
            bad[at] ^= 0x55;
            assert_ne!(format::unpack(&bad).as_deref(), Some(&mixed[..]));
            let _ = format::unpack(&packed[..at]);
        }
    }
}
