//! Boolean decoder (specification section 9.2) and tree decoding.

use crate::Error;

pub(crate) struct Bool<'a> {
    data: &'a [u8],
    pos: usize,
    /// Unread bits, left aligned.
    value: u64,
    bits: u32,
    range: u32,
}

impl<'a> Bool<'a> {
    pub fn new(data: &'a [u8]) -> Result<Self, Error> {
        if data.is_empty() {
            return Err(Error::Truncated);
        }
        let mut d = Self {
            data,
            pos: 0,
            value: 0,
            bits: 0,
            range: 255,
        };
        if d.flag() {
            return Err(Error::Corrupt); // marker bit
        }
        Ok(d)
    }

    fn fill(&mut self) {
        while self.bits <= 56 {
            // Zeros follow the end of the data.
            let byte = self.data.get(self.pos).copied().unwrap_or(0);
            self.value |= u64::from(byte) << (56 - self.bits);
            self.bits += 8;
            self.pos = self.pos.saturating_add(1);
        }
    }

    #[inline(always)]
    pub fn read(&mut self, prob: u8) -> bool {
        if self.bits < 8 {
            self.fill();
        }
        let split = 1 + (((self.range - 1) * u32::from(prob)) >> 8);
        let big = u64::from(split) << 56;
        let bit = self.value >= big;
        if bit {
            self.range -= split;
            self.value -= big;
        } else {
            self.range = split;
        }
        let shift = (self.range as u8).leading_zeros();
        self.range <<= shift;
        self.value <<= shift;
        self.bits -= shift;
        bit
    }

    pub fn flag(&mut self) -> bool {
        self.read(128)
    }

    pub fn literal(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | u32::from(self.flag()))
    }

    /// Reads a value coded with a tree whose leaves are non-positive.
    pub fn tree(&mut self, tree: &[i8], probs: &[u8]) -> u8 {
        let mut n = 0i8;
        loop {
            let i = n as usize;
            n = tree[i + usize::from(self.read(probs[i >> 1]))];
            if n <= 0 {
                return -n as u8;
            }
        }
    }
}

/// Tree of the intra modes: DC, V, H, D45, D135, D117, D153, D207, D63, TM.
pub(crate) const INTRA_MODE_TREE: [i8; 18] = [
    0, 2, -9, 4, -1, 6, 8, 12, -2, 10, -4, -5, -3, 14, -8, 16, -6, -7,
];
pub(crate) const SEGMENT_TREE: [i8; 14] = [2, 4, 6, 8, 10, 12, 0, -1, -2, -3, -4, -5, -6, -7];
pub(crate) const PARTITION_TREE: [i8; 6] = [0, 2, -1, 4, -2, -3];
/// Values are offsets from NEARESTMV.
pub(crate) const INTER_MODE_TREE: [i8; 6] = [-2, 2, 0, 4, -1, -3];
pub(crate) const INTERP_FILTER_TREE: [i8; 4] = [0, 2, -1, -2];
pub(crate) const MV_JOINT_TREE: [i8; 6] = [0, 2, -1, 4, -2, -3];
pub(crate) const MV_CLASS_TREE: [i8; 20] = [
    0, 2, -1, 4, 6, 8, -2, -3, 10, 12, -4, -5, -6, 14, 16, 18, -7, -8, -9, -10,
];
pub(crate) const MV_FR_TREE: [i8; 6] = [0, 2, -1, 4, -2, -3];
pub(crate) const TX_SIZE_TREE: [[i8; 6]; 3] = [
    [0, -1, 0, 0, 0, 0],
    [0, 2, -1, -2, 0, 0],
    [0, 2, -1, 4, -2, -3],
];
