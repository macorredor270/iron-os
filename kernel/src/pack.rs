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

/// Probabilities are 11-bit chances of a 0.
pub const HALF: u16 = 1 << 10;
const ADAPT: u32 = 4;
pub const MIN_MATCH: usize = 2;
pub const MAX_MATCH: usize = MIN_MATCH + 0xff;
/// Low distance bits with their own probabilities.
const LOW_BITS: u32 = 4;

/// Codes one binary decision. An encoder writes `bit` and returns it; a
/// decoder ignores it and returns the one it read.
pub trait Coder {
    /// `chance` is the probability of a 0 in 1/2048.
    fn code(&mut self, chance: u16, bit: u32) -> u32;
}

fn adaptive(coder: &mut impl Coder, chance: &mut u16, bit: u32) -> u32 {
    let bit = coder.code(*chance, bit);
    if bit == 0 {
        *chance += (2048 - *chance) >> ADAPT;
    } else {
        *chance -= *chance >> ADAPT;
    }
    bit
}

/// `bits` decisions, most significant first; each one selects the
/// probabilities of the next.
fn tree(coder: &mut impl Coder, chances: &mut [u16], bits: u32, value: u32) -> u32 {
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

pub struct Model {
    /// Whether the last steps were matches, newest in bit 0.
    history: usize,
    last_distance: usize,
    is_match: [u16; 8 * 4],
    is_repeat: [u16; 8],
    literals: Vec<u16>,
    lengths: [[u16; 256]; 2],
    /// Bit count of a distance, by match length.
    sizes: [[u16; 32]; 4],
    /// The bits after the leading one, for each size.
    high: [[u16; 4]; 32],
    low: [u16; 1 << LOW_BITS],
}

impl Default for Model {
    fn default() -> Self {
        Self {
            history: 0,
            last_distance: 1,
            is_match: [HALF; 32],
            is_repeat: [HALF; 8],
            literals: vec![HALF; 256 * 256],
            lengths: [[HALF; 256]; 2],
            sizes: [[HALF; 32]; 4],
            high: [[HALF; 4]; 32],
            low: [HALF; 1 << LOW_BITS],
        }
    }
}

impl Model {
    /// Codes the step at output position `at`, after the byte `previous`.
    pub fn step(&mut self, coder: &mut impl Coder, at: usize, previous: u8, step: Step) -> Step {
        let (kind, byte, length, distance) = match step {
            Step::Literal(byte) => (0, byte, MIN_MATCH, 1),
            Step::Match { length, distance } => (1, 0, length, distance),
        };
        let state = self.history & 7;
        let kind = adaptive(coder, &mut self.is_match[state * 4 + at % 4], kind);
        self.history = self.history << 1 | kind as usize;
        if kind == 0 {
            let context = &mut self.literals[previous as usize * 256..][..256];
            return Step::Literal(tree(coder, context, 8, byte as u32) as u8);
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
            out = out << 1 | coder.code(HALF, value >> left & 1);
        }
        if left == LOW_BITS {
            out = out << left | tree(coder, &mut self.low, left, value & ((1 << left) - 1));
        } else {
            for at in (0..left).rev() {
                out = out << 1 | coder.code(HALF, value >> at & 1);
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
    fn code(&mut self, chance: u16, _: u32) -> u32 {
        let bound = (self.range >> 11) * chance as u32;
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

/// Unpacks what `tools/pack.rs` wrote: the length (u32, little endian) and
/// the coded steps. `None` if a match reaches outside the data.
pub fn unpack(packed: &[u8]) -> Option<Vec<u8>> {
    let (length, input) = packed.split_first_chunk()?;
    let mut out = vec![0; u32::from_le_bytes(*length) as usize];
    let mut decoder = Decoder {
        input,
        range: u32::MAX,
        code: 0,
    };
    for _ in 0..5 {
        decoder.code = decoder.code << 8 | decoder.byte();
    }
    let mut model = Model::default();
    let (mut at, mut previous) = (0, 0);
    while at < out.len() {
        match model.step(&mut decoder, at, previous, Step::Literal(0)) {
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
    }
    Some(out)
}
