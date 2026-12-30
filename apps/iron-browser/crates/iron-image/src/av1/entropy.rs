//! Bit reader of the headers and the adaptive arithmetic decoder of the
//! tiles.

use super::tables::{CDF, COEF, COEF_LEN};
use alloc::vec::Vec;

/// Reads the plain bit fields of the headers. Past the end it reads zeros,
/// which `overrun` reports.
pub struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline(never)]
    pub fn bit(&mut self) -> bool {
        let byte = self.data.get(self.pos / 8).copied().unwrap_or(0);
        let bit = byte >> (7 - self.pos % 8) & 1;
        self.pos += 1;
        bit != 0
    }

    #[inline(never)]
    pub fn f(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | u32::from(self.bit()))
    }

    /// A signed value of `n` bits.
    pub fn su(&mut self, n: u32) -> i32 {
        let v = self.f(n) as i32;
        if v >> (n - 1) & 1 != 0 {
            v - (1 << n)
        } else {
            v
        }
    }

    /// A value below `n`, spending fewer bits on the first ones.
    pub fn ns(&mut self, n: u32) -> u32 {
        let w = 32 - n.leading_zeros();
        let m = (1u32 << w) - n;
        let v = self.f(w - 1);
        if v < m { v } else { (v << 1) - m + self.f(1) }
    }

    pub fn align(&mut self) {
        self.pos = self.pos.next_multiple_of(8);
    }

    /// Bytes read so far, counting a partial one.
    pub fn bytes(&self) -> usize {
        self.pos.div_ceil(8)
    }

    pub fn overrun(&self) -> bool {
        self.pos > self.data.len() * 8
    }
}

/// The probabilities a tile starts from.
pub fn probabilities(base_q: u8) -> Vec<u16> {
    let set = match base_q {
        0..=20 => 0,
        21..=60 => 1,
        61..=120 => 2,
        _ => 3,
    };
    let mut all = CDF.to_vec();
    all.extend_from_slice(&COEF[set * COEF_LEN..][..COEF_LEN]);
    all
}

const WINDOW: i32 = 64;

/// The arithmetic decoder of a tile together with its probabilities.
pub struct Symbols<'a> {
    data: &'a [u8],
    pos: usize,
    /// Next bits of the stream less the start of the range, inverted, at the
    /// top of the word.
    window: u64,
    range: u32,
    /// Bits of `window` still unread.
    count: i32,
    cdf: Vec<u16>,
    adapt: bool,
}

impl<'a> Symbols<'a> {
    pub fn new(data: &'a [u8], cdf: Vec<u16>, adapt: bool) -> Self {
        let mut s = Self {
            data,
            pos: 0,
            window: (1 << 63) - 1,
            range: 0x8000,
            count: -15,
            cdf,
            adapt,
        };
        s.refill();
        s
    }

    fn refill(&mut self) {
        let mut shift = WINDOW - 24 - self.count;
        while shift >= 0 {
            let Some(&b) = self.data.get(self.pos) else {
                // Zeros from here on, which are ones once inverted.
                self.count = i32::MAX / 2;
                return;
            };
            self.window ^= u64::from(b) << shift;
            self.pos += 1;
            shift -= 8;
        }
        self.count = WINDOW - 24 - shift;
    }

    #[inline(always)]
    fn renormalise(&mut self, window: u64, range: u32) {
        let d = range.leading_zeros() as i32 - 16;
        self.count -= d;
        self.window = ((window.wrapping_add(1)) << d).wrapping_sub(1);
        self.range = range << d;
        if self.count < 0 {
            self.refill();
        }
    }

    /// Like [`Self::symbol`], written out where it is used: for the few
    /// places that read most of the stream.
    #[inline(always)]
    pub fn read<const N: usize>(&mut self, at: usize) -> usize {
        self.next(at, N)
    }

    /// Decodes one of `n` symbols with the table at `at`, and adapts it.
    #[inline(never)]
    pub fn symbol(&mut self, at: usize, n: usize) -> usize {
        self.next(at, n)
    }

    #[inline(always)]
    fn next(&mut self, at: usize, n: usize) -> usize {
        let table = &mut self.cdf[at..at + n + 1];
        let target = (self.window >> 48) as u32;
        let r = self.range >> 8;
        let mut low = self.range;
        let mut high;
        let mut value = 0;
        loop {
            high = low;
            low = (r * u32::from(table[value] >> 6)) >> 1;
            low += 4 * (n - 1 - value) as u32;
            if target >= low || value + 1 == n {
                break;
            }
            value += 1;
        }
        if self.adapt {
            let count = table[n];
            let rate = 3
                + u32::from(count > 15)
                + u32::from(count > 31)
                + (usize::BITS - 1 - n.leading_zeros()).min(2);
            for (i, p) in table[..n - 1].iter_mut().enumerate() {
                if i < value {
                    *p += (32768 - *p) >> rate;
                } else {
                    *p -= *p >> rate;
                }
            }
            table[n] = count + u16::from(count < 32);
        }
        let window = self.window.wrapping_sub(u64::from(low) << 48);
        self.renormalise(window, high - low);
        value
    }

    #[inline]
    pub fn flag(&mut self, at: usize) -> bool {
        self.symbol(at, 2) != 0
    }

    /// A flag with the given inverse probability, which does not adapt.
    #[inline(always)]
    pub fn chance(&mut self, p: u32) -> bool {
        let low = (((self.range >> 8) * (p >> 6)) >> 1) + 4;
        if (self.window >> 48) as u32 >= low {
            let window = self.window - (u64::from(low) << 48);
            self.renormalise(window, self.range - low);
            false
        } else {
            self.renormalise(self.window, low);
            true
        }
    }

    pub fn bit(&mut self) -> bool {
        self.chance(16384)
    }

    #[inline(never)]
    pub fn literal(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | u32::from(self.bit()))
    }

    /// A value below `n`, all about as likely.
    #[inline(never)]
    pub fn uniform(&mut self, n: u32) -> u32 {
        let w = 32 - n.leading_zeros();
        let m = (1u32 << w) - n;
        let v = self.literal(w - 1);
        if v < m {
            v
        } else {
            (v << 1) - m + self.literal(1)
        }
    }

    pub fn probability(&self, at: usize) -> u32 {
        u32::from(self.cdf[at])
    }
}
