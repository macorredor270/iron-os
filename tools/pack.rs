//! Packs the programs inside the kernels, for `kernel/src/pack.rs` to unpack.
//! Host check: rustc --edition 2024 --test tools/pack.rs

#[path = "../kernel/src/pack.rs"]
mod format;

pub use format::Machine;
use format::{Coder, MAX_MATCH, MIN_MATCH, Model, Step};

/// Matches tried at each position.
const DEPTH: usize = 128;
/// Times the plan is made again with the measured costs.
const PASSES: usize = 2;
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
    fn code(&mut self, chance: u32, bit: u32) -> u32 {
        let bound = (self.range >> 12) * chance;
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

/// Costs of every choice. The first pass guesses them; the next ones measure
/// what the pass before chose.
struct Costs {
    /// By the byte before.
    literals: Vec<[u32; 256]>,
    /// Literal or match, after a literal and after a match.
    kinds: [[u32; 2]; 2],
    /// New distance or the last one again.
    repeats: [u32; 2],
    /// By whether the distance repeats.
    lengths: [[u32; 256]; 2],
    /// Bit counts of distances, by length.
    sizes: [[u32; 32]; 4],
    /// The two bits after the leading one, by size.
    high: [[u32; 4]; 32],
}

/// The cost in bits of each choice made `counts` times.
fn price<const N: usize>(counts: &[u32; N]) -> [u32; N] {
    // Something never seen still has to cost a finite amount.
    let total: f64 = counts.iter().map(|&c| c as f64 + 0.3).sum();
    counts.map(|c| ((total / (c as f64 + 0.3)).log2() * BIT as f64) as u32)
}

impl Costs {
    fn guess(data: &[u8]) -> Self {
        let mut counts = vec![[1u32; 256]; 256];
        for pair in data.windows(2) {
            counts[pair[0] as usize][pair[1] as usize] += 1;
        }
        Self {
            literals: counts.iter().map(price).collect(),
            kinds: [[BIT, BIT]; 2],
            repeats: [BIT; 2],
            lengths: [std::array::from_fn(|l| if l < 8 { 3 * BIT } else { 6 * BIT }); 2],
            sizes: [std::array::from_fn(|_| 3 * BIT); 4],
            high: [[2 * BIT; 4]; 32],
        }
    }

    fn measure(data: &[u8], steps: &[Step]) -> Self {
        let mut literals = vec![[0u32; 256]; 256];
        let (mut kinds, mut repeats) = ([[0u32; 2]; 2], [0u32; 2]);
        let (mut lengths, mut sizes) = ([[0u32; 256]; 2], [[0u32; 32]; 4]);
        let mut high = [[0u32; 4]; 32];
        let (mut at, mut before, mut last) = (0, 0, 1);
        for step in steps {
            match *step {
                Step::Literal(byte) => {
                    let previous = if at == 0 { 0 } else { data[at - 1] };
                    literals[previous as usize][byte as usize] += 1;
                    kinds[before][0] += 1;
                    before = 0;
                    at += 1;
                }
                Step::Match { length, distance } => {
                    let same = (distance == last) as usize;
                    kinds[before][1] += 1;
                    repeats[same] += 1;
                    lengths[same][length - MIN_MATCH] += 1;
                    if same == 0 {
                        let size = distance.ilog2() as usize;
                        sizes[(length - MIN_MATCH).min(3)][size] += 1;
                        if size >= 2 {
                            high[size][distance >> (size - 2) & 3] += 1;
                        }
                    }
                    (before, last) = (1, distance);
                    at += length;
                }
            }
        }
        Self {
            literals: literals.iter().map(price).collect(),
            kinds: kinds.map(|k| price(&k)),
            repeats: price(&repeats),
            lengths: lengths.map(|l| price(&l)),
            sizes: sizes.map(|s| price(&s)),
            high: high.map(|h| price(&h)),
        }
    }

    fn of_distance(&self, length: usize, distance: usize) -> u32 {
        let size = distance.ilog2() as usize;
        let known = self.sizes[(length - MIN_MATCH).min(3)][size];
        match size {
            0 => known,
            1 => known + BIT,
            _ => known + self.high[size][distance >> (size - 2) & 3] + (size as u32 - 2) * BIT,
        }
    }
}

/// The cheapest way through `data` that these costs can tell.
fn plan(data: &[u8], costs: &Costs) -> Vec<Step> {
    let size = data.len();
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
        let before = matches!(arrive[at], Step::Match { .. }) as usize;
        let [literal_kind, match_kind] = costs.kinds[before];
        let literal = here + literal_kind + costs.literals[previous as usize][data[at] as usize];
        if literal < cost[at + 1] {
            cost[at + 1] = literal;
            arrive[at + 1] = Step::Literal(data[at]);
            last[at + 1] = last[at];
        }
        let repeat = last[at];
        let mut offer = |from: usize, lengths: std::ops::RangeInclusive<usize>, repeat: bool| {
            let distance = at - from;
            let start = here + match_kind + costs.repeats[repeat as usize];
            for length in lengths {
                let mut price = start + costs.lengths[repeat as usize][length - MIN_MATCH];
                if !repeat {
                    price += costs.of_distance(length, distance);
                }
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

pub fn pack(data: &[u8], machine: Machine) -> Vec<u8> {
    let original = data;
    let mut filtered = data.to_vec();
    format::filter(&mut filtered, machine, true);
    let data = &filtered[..];
    let mut encoder = Encoder {
        out: Vec::new(),
        low: 0,
        range: u32::MAX,
        held: 0,
        held_ff: 0,
    };
    let mut model = Model::default();
    let (mut at, mut previous) = (0usize, 0);
    let mut steps = plan(data, &Costs::guess(data));
    for _ in 0..PASSES {
        steps = plan(data, &Costs::measure(data, &steps));
    }
    for step in steps {
        let guess = at
            .checked_sub(model.last_distance())
            .map_or(0, |from| data[from]);
        model.step(&mut encoder, at, previous, guess, step);
        let from = at;
        at += match step {
            Step::Literal(_) => 1,
            Step::Match { length, .. } => length,
        };
        previous = data[at - 1];
        model.saw(&data[from..at]);
    }
    for _ in 0..5 {
        encoder.shift();
    }
    let mut out = (data.len() as u32).to_le_bytes().to_vec();
    out.push(machine as u8);
    out.extend(encoder.out);
    assert!(
        format::unpack(&out).as_deref() == Some(original),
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
            // Each checks its own round trip.
            for machine in [Machine::None, Machine::X86, Machine::Arm64] {
                pack(data, machine);
            }
        }
        let packed = pack(&mixed, Machine::X86);
        assert!(packed.len() < mixed.len());
        // The first coded byte is always 0 and the last ones only flush.
        for at in (6..packed.len() - 5).step_by(97) {
            let mut bad = packed.clone();
            bad[at] ^= 0x55;
            assert_ne!(format::unpack(&bad).as_deref(), Some(&mixed[..]));
            let _ = format::unpack(&packed[..at]);
        }
    }
}
