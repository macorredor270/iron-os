//! Unpacks the programs that `tools/user_build.rs` packs into the kernels:
//! LZ77 with adaptive binary range coding. Every decision (literal or match,
//! each bit of a byte, length or distance) has its own probability, learned
//! while decoding, so the stream carries no tables.
//!
//! [`Model`] is generic over the coder: the same walk drives this decoder and
//! the encoder in `tools/pack.rs`.

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

/// Two 16-bit chances of a 0, one that learns fast and one that learns well;
/// their mean is used.
pub const HALF: u32 = 0x8000_8000;
const FAST: u32 = 4;
const SLOW: u32 = 7;
pub const MIN_MATCH: usize = 2;
pub const MAX_MATCH: usize = MIN_MATCH + 0xff;
/// Low distance bits with their own probabilities.
const LOW_BITS: u32 = 4;

/// Codes one binary decision. An encoder writes `bit` and returns it; a
/// decoder ignores it and returns the one it read.
pub trait Coder {
    /// `chance` is the probability of a 0 in 1/4096.
    fn code(&mut self, chance: u32, bit: u32) -> u32;
}

/// The chance to code with, never quite 0 or 1.
pub fn mean(chances: u32) -> u32 {
    (((chances >> 16) + (chances & 0xffff)) >> 5).clamp(1, 4095)
}

fn adaptive(coder: &mut impl Coder, chances: &mut u32, bit: u32) -> u32 {
    let bit = coder.code(mean(*chances), bit);
    learn(chances, bit);
    bit
}

fn learn(chances: &mut u32, bit: u32) {
    let (mut fast, mut slow) = (*chances >> 16, *chances & 0xffff);
    if bit == 0 {
        fast += (0x1_0000 - fast) >> FAST;
        slow += (0x1_0000 - slow) >> SLOW;
        // The slow one could round up to 65536, which does not fit.
        (fast, slow) = (fast.min(0xffff), slow.min(0xffff));
    } else {
        fast -= fast >> FAST;
        slow -= slow >> SLOW;
    }
    *chances = fast << 16 | slow;
}

/// `ln(p / (1 - p))` for a chance `p` in 1/4096, in 1/256, up to ±8.
fn stretch(chance: u32) -> i32 {
    // The logarithm to base 2 by its bits, then to base e.
    let log2 = |v: u32| {
        let whole = v.ilog2();
        let mut rest = (v << (15 - whole)) as u64;
        let mut out = whole as i32;
        for _ in 0..10 {
            rest = rest * rest >> 15;
            out <<= 1;
            if rest >= 1 << 16 {
                rest >>= 1;
                out |= 1;
            }
        }
        out
    };
    let chance = chance.clamp(1, 4095);
    ((log2(chance) - log2(4096 - chance)) * 710 >> 12).clamp(-2047, 2047)
}

/// The mixer of several opinions on one bit, by what each has been worth.
pub struct Mixer {
    /// [`stretch`] of every chance.
    stretched: Vec<i16>,
    /// Its inverse, for -2047 to 2047.
    squashed: Vec<u16>,
    weights: Vec<[i32; OPINIONS]>,
}

/// Two for each chance that is mixed: the fast one and the slow one.
const OPINIONS: usize = 6;

impl Mixer {
    fn new(sets: usize) -> Self {
        let stretched: Vec<i16> = (0..4096).map(|p| stretch(p) as i16).collect();
        let mut squashed = vec![0u16; 4096];
        let mut at = 0;
        for (value, out) in squashed.iter_mut().enumerate() {
            while at < 4095 && (stretched[at] as i32) < value as i32 - 2048 {
                at += 1;
            }
            *out = (at as u16).clamp(1, 4095);
        }
        Self {
            stretched,
            squashed,
            weights: vec![[(1 << 16) / 4; OPINIONS]; sets],
        }
    }

    /// Codes `bit` with the chances in `cells`, which learn from it.
    fn code<const N: usize>(
        &mut self,
        coder: &mut impl Coder,
        cells: [&mut u32; N],
        set: usize,
        bit: u32,
    ) -> u32 {
        let mut opinions = [0i32; OPINIONS];
        for (pair, cell) in opinions.as_chunks_mut::<2>().0.iter_mut().zip(&cells) {
            pair[0] = self.stretched[(**cell >> 20) as usize] as i32;
            pair[1] = self.stretched[(**cell >> 4 & 0xfff) as usize] as i32;
        }
        let weights = &mut self.weights[set];
        let sum: i64 = (weights.iter().zip(&opinions))
            .map(|(&w, &o)| w as i64 * o as i64)
            .sum();
        let sum = (sum >> 16).clamp(-2047, 2047) as i32;
        let chance = self.squashed[(sum + 2048) as usize] as u32;
        let bit = coder.code(chance, bit);
        let error = ((1 - bit as i32) << 12) - chance as i32;
        for (weight, opinion) in weights.iter_mut().zip(opinions) {
            *weight += (opinion * error + (1 << (RATE - 1))) >> RATE;
        }
        for cell in cells {
            learn(cell, bit);
        }
        bit
    }
}

/// How slowly the weights learn.
const RATE: u32 = 10;

/// `bits` decisions, most significant first; each one selects the
/// probabilities of the next.
fn tree(coder: &mut impl Coder, chances: &mut [u32], bits: u32, value: u32) -> u32 {
    let mut node = 1;
    for at in (0..bits).rev() {
        node = node << 1 | adaptive(coder, &mut chances[node as usize], value >> at & 1);
    }
    node - (1 << bits)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Literal(u8),
    Match { length: usize, distance: usize },
}

/// Bits of the index into the chances by the two bytes before.
const HASHED: u32 = 20;

/// Where the chances after the bytes `recent` start.
fn place(recent: u32) -> usize {
    (recent.wrapping_mul(0x9e37_79b1) >> (32 - (HASHED - 8)) << 8) as usize
}

pub struct Model {
    /// Whether the last steps were matches, newest in bit 0.
    history: usize,
    last_distance: usize,
    is_match: [u32; 8 * 4],
    is_repeat: [u32; 8],
    literals: Vec<u32>,
    /// Literals right after a match, which differ from what it would have
    /// copied next: that byte guides them while it is right.
    guided: Vec<u32>,
    /// By the two bytes before.
    pairs: Vec<u32>,
    /// By the bits so far, apart for guided literals while right and after.
    mixer: Mixer,
    /// The last bytes, newest lowest.
    recent: u32,
    lengths: [[u32; 256]; 2],
    /// Bit count of a distance, by match length.
    sizes: [[u32; 32]; 4],
    /// The bits after the leading one, for each size.
    high: [[u32; 4]; 32],
    low: [u32; 1 << LOW_BITS],
}

impl Default for Model {
    fn default() -> Self {
        Self {
            history: 0,
            last_distance: 1,
            is_match: [HALF; 32],
            is_repeat: [HALF; 8],
            literals: vec![HALF; 256 * 256],
            guided: vec![HALF; 32 * 768],
            pairs: vec![HALF; 1 << HASHED],
            mixer: Mixer::new(768),
            recent: 0,
            lengths: [[HALF; 256]; 2],
            sizes: [[HALF; 32]; 4],
            high: [[HALF; 4]; 32],
            low: [HALF; 1 << LOW_BITS],
        }
    }
}

impl Model {
    /// Notes what a step put out, whose last bytes these are.
    pub fn saw(&mut self, out: &[u8]) {
        for &byte in &out[out.len().saturating_sub(4)..] {
            self.recent = self.recent << 8 | byte as u32;
        }
    }

    /// How far back the last match copied from.
    pub fn last_distance(&self) -> usize {
        self.last_distance
    }

    /// Codes the step at output position `at`, after the byte `previous`;
    /// `guess` is the byte the last match would copy here.
    pub fn step(
        &mut self,
        coder: &mut impl Coder,
        at: usize,
        previous: u8,
        guess: u8,
        step: Step,
    ) -> Step {
        let (kind, byte, length, distance) = match step {
            Step::Literal(byte) => (0, byte, MIN_MATCH, 1),
            Step::Match { length, distance } => (1, 0, length, distance),
        };
        let state = self.history & 7;
        let kind = adaptive(coder, &mut self.is_match[state * 4 + at % 4], kind);
        self.history = self.history << 1 | kind as usize;
        let pairs = &mut self.pairs[place(self.recent & 0xffff)..][..256];
        if kind == 0 && state & 1 == 1 {
            let context = &mut self.guided[(previous as usize >> 3) * 768..][..768];
            let mut node = 1usize;
            let mut right = true;
            for bit in (0..8).rev() {
                let guessed = (guess as usize >> bit) & 1;
                let row = if right { 256 * (1 + guessed) } else { 0 };
                let cells = [
                    &mut context[row + node],
                    &mut self.literals[previous as usize * 256 + node],
                    &mut pairs[node],
                ];
                let set = 256 + 256 * right as usize + node;
                let coded = self.mixer.code(coder, cells, set, byte as u32 >> bit & 1);
                right &= coded as usize == guessed;
                node = node << 1 | coded as usize;
            }
            return Step::Literal(node as u8);
        }
        if kind == 0 {
            let context = &mut self.literals[previous as usize * 256..][..256];
            let mut node = 1usize;
            for bit in (0..8).rev() {
                let cells = [&mut context[node], &mut pairs[node]];
                let coded = self.mixer.code(coder, cells, node, byte as u32 >> bit & 1);
                node = node << 1 | coded as usize;
            }
            return Step::Literal(node as u8);
        }
        let same = (distance == self.last_distance) as u32;
        let same = adaptive(coder, &mut self.is_repeat[state], same);
        let lengths = &mut self.lengths[same as usize];
        let length = MIN_MATCH + tree(coder, lengths, 8, (length - MIN_MATCH) as u32) as usize;
        if same == 0 {
            self.last_distance = self.distance(coder, length, distance as u32) as usize;
        }
        let distance = self.last_distance;
        Step::Match { length, distance }
    }

    fn distance(&mut self, coder: &mut impl Coder, length: usize, value: u32) -> u32 {
        let sizes = &mut self.sizes[(length - MIN_MATCH).min(3)];
        let size = tree(coder, sizes, 5, value.ilog2());
        let mut out = 1;
        let mut left = size;
        // Two learned bits, then even ones, then the learned low bits.
        let high = left.min(2);
        left -= high;
        out = out << high
            | tree(
                coder,
                &mut self.high[size as usize],
                high,
                value >> left & ((1 << high) - 1),
            );
        while left > LOW_BITS {
            left -= 1;
            out = out << 1 | coder.code(2048, value >> left & 1);
        }
        if left == LOW_BITS {
            out = out << left | tree(coder, &mut self.low, left, value & ((1 << left) - 1));
        } else {
            for at in (0..left).rev() {
                out = out << 1 | coder.code(2048, value >> at & 1);
            }
        }
        out
    }
}

struct Decoder<'a> {
    input: &'a [u8],
    range: u32,
    code: u32,
}

impl Decoder<'_> {
    /// Zeros after the end: the output then fails its checks or comes out
    /// wrong, but reading stays in bounds.
    fn byte(&mut self) -> u32 {
        match self.input.split_first() {
            Some((&byte, rest)) => {
                self.input = rest;
                byte as u32
            }
            None => 0,
        }
    }
}

impl Coder for Decoder<'_> {
    fn code(&mut self, chance: u32, _: u32) -> u32 {
        let bound = (self.range >> 12) * chance;
        let bit = (self.code >= bound) as u32;
        if bit == 0 {
            self.range = bound;
        } else {
            self.code -= bound;
            self.range -= bound;
        }
        while self.range < 1 << 24 {
            self.range <<= 8;
            self.code = self.code << 8 | self.byte();
        }
        bit
    }
}

/// The kind of machine code in the data, for [`filter`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Machine {
    None = 0,
    X86 = 1,
    Arm64 = 2,
}

/// Makes the targets of calls and jumps absolute (`encode`) or relative again.
/// The same function called from many places then looks the same everywhere.
pub fn filter(data: &mut [u8], machine: Machine, encode: bool) {
    match machine {
        Machine::None => {}
        Machine::X86 => filter_x86(data, encode),
        Machine::Arm64 => filter_arm64(data, encode),
    }
}

fn filter_x86(data: &mut [u8], encode: bool) {
    let size = data.len() as i64;
    let mut at = 0;
    while at + 6 <= data.len() {
        let (opcode, next) = (data[at], data[at + 1]);
        let field = match opcode {
            0xe8 | 0xe9 => at + 1,
            // `jcc`, and `lea`/`mov` relative to the instruction pointer.
            0x0f if next & 0xf0 == 0x80 => at + 2,
            0x8d | 0x8b | 0x89 if next & 0xc7 == 0x05 => at + 2,
            _ => {
                at += 1;
                continue;
            }
        };
        let here = field as i64;
        let bytes = &mut data[field..field + 4];
        // Absolute targets are stored big endian: their high bytes repeat.
        if encode {
            let value = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64;
            let moved = if value >= -here && value < size - here {
                value + here
            } else if value >= size - here && value < size {
                value - size
            } else {
                value
            };
            bytes.copy_from_slice(&(moved as i32).to_be_bytes());
        } else {
            let value = i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as i64;
            let moved = if value >= 0 && value < size {
                value - here
            } else if value >= -here && value < 0 {
                value + size
            } else {
                value
            };
            bytes.copy_from_slice(&(moved as i32).to_le_bytes());
        }
        at = field + 4;
    }
}

fn filter_arm64(data: &mut [u8], encode: bool) {
    let (words, _) = data.as_chunks_mut::<4>();
    for (index, bytes) in words.iter_mut().enumerate() {
        let word = u32::from_le_bytes(*bytes);
        let here = index as u32;
        // `bl` counts words and `adrp` pages, both from where they are.
        let new = if word >> 26 == 0b10_0101 {
            let target = if encode {
                word.wrapping_add(here)
            } else {
                word.wrapping_sub(here)
            };
            0b10_0101 << 26 | target & 0x03ff_ffff
        } else if word & 0x9f00_0000 == 0x9000_0000 {
            let page = (word >> 5 & 0x7_ffff) << 2 | word >> 29 & 3;
            let moved = if encode {
                page.wrapping_add(here >> 10)
            } else {
                page.wrapping_sub(here >> 10)
            } & 0x1f_ffff;
            word & 0x9f00_001f | (moved >> 2) << 5 | (moved & 3) << 29
        } else {
            word
        };
        *bytes = new.to_le_bytes();
    }
}

/// Unpacks what `tools/pack.rs` wrote: the length (u32, little endian), the
/// [`Machine`] and the coded steps. `None` if a match reaches outside the data.
pub fn unpack(packed: &[u8]) -> Option<Vec<u8>> {
    let (length, input) = packed.split_first_chunk()?;
    let (&machine, input) = input.split_first()?;
    let machine = match machine {
        0 => Machine::None,
        1 => Machine::X86,
        2 => Machine::Arm64,
        _ => return None,
    };
    let mut out = decode(u32::from_le_bytes(*length) as usize, input)?;
    filter(&mut out, machine, false);
    Some(out)
}

fn decode(length: usize, input: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![0; length];
    let mut decoder = Decoder {
        input,
        range: u32::MAX,
        code: 0,
    };
    for _ in 0..5 {
        decoder.code = decoder.code << 8 | decoder.byte();
    }
    let mut model = Model::default();
    let (mut at, mut previous) = (0usize, 0);
    while at < out.len() {
        let from = at;
        let guess = at
            .checked_sub(model.last_distance())
            .map_or(0, |from| out[from]);
        match model.step(&mut decoder, at, previous, guess, Step::Literal(0)) {
            Step::Literal(byte) => {
                out[at] = byte;
                at += 1;
            }
            Step::Match { length, distance } => {
                if distance > at || length > out.len() - at {
                    return None;
                }
                // Byte by byte: a match may overlap its own output.
                for index in at..at + length {
                    out[index] = out[index - distance];
                }
                at += length;
            }
        }
        previous = out[at - 1];
        model.saw(&out[from..at]);
    }
    Some(out)
}
