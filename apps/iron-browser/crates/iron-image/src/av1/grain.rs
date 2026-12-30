//! Film grain: noise the encoder took away and described so that it can be
//! put back.

use super::Picture;
use super::entropy::Bits;
use super::header::Sequence;
use super::tables::GAUSSIAN;
use alloc::vec::Vec;

/// Where a sample value gets how much noise.
type Points = Vec<(u8, u8)>;

#[derive(Clone, Default)]
pub struct Grain {
    seed: u16,
    /// For luma and both colour planes.
    points: [Points; 3],
    from_luma: bool,
    scaling: u32,
    lag: usize,
    coefficients: [Vec<i32>; 3],
    shift: u32,
    scale_shift: u32,
    /// Weights of colour and luma, and what is added to them.
    mix: [[i32; 3]; 2],
    overlap: bool,
    restricted: bool,
}

impl Grain {
    pub fn parse(s: &Sequence, b: &mut Bits) -> Option<Self> {
        if !b.bit() {
            return None;
        }
        let mut g = Self {
            seed: b.f(16) as u16,
            ..Self::default()
        };
        let points = |b: &mut Bits| -> Points {
            (0..b.f(4)).map(|_| (b.f(8) as u8, b.f(8) as u8)).collect()
        };
        g.points[0] = points(b);
        g.from_luma = !s.mono && b.bit();
        let halved = s.sub_x == 1 && s.sub_y == 1;
        if !(s.mono || g.from_luma || halved && g.points[0].is_empty()) {
            g.points[1] = points(b);
            g.points[2] = points(b);
        }
        g.scaling = b.f(2) + 8;
        g.lag = b.f(2) as usize;
        let count = 2 * g.lag * (g.lag + 1);
        let luma = !g.points[0].is_empty();
        let mut list = |n: usize| (0..n).map(|_| b.f(8) as i32 - 128).collect::<Vec<_>>();
        if luma {
            g.coefficients[0] = list(count);
        }
        for p in 1..3 {
            if g.from_luma || !g.points[p].is_empty() {
                g.coefficients[p] = list(count + usize::from(luma));
            }
        }
        g.shift = b.f(2) + 6;
        g.scale_shift = b.f(2);
        for p in 0..2 {
            if !g.points[p + 1].is_empty() {
                g.mix[p] = [
                    b.f(8) as i32 - 128,
                    b.f(8) as i32 - 128,
                    b.f(9) as i32 - 256,
                ];
            }
        }
        g.overlap = b.bit();
        g.restricted = b.bit();
        Some(g)
    }

    /// Adds the noise to a picture.
    pub fn apply(&self, p: &mut Picture) {
        let up = p.depth - 8;
        let centre = 128 << up;
        let limits = (-centre, centre - 1);
        let grains = self.grains(p, limits);
        let (low, high, high_colour) = if self.restricted {
            let colour = if p.matrix == 0 { 235 } else { 240 };
            (16 << up, 235 << up, colour << up)
        } else {
            let max = (256 << up) - 1;
            (0, max, max)
        };
        let add = |table: &[i32; 257], at: i32, v: u16, noise: i32, high: i32| {
            let (x, rest) = ((at >> up) as usize, at & ((1 << up) - 1));
            let scale = table[x] + round((table[x + 1] - table[x]) * rest, up);
            (i32::from(v) + round(scale * noise, self.scaling)).clamp(low, high) as u16
        };
        let max = (1 << p.depth) - 1;
        // Colour first: it depends on luma without noise.
        for i in (0..p.planes.len()).rev() {
            if self.points[i].is_empty() && !(i > 0 && self.from_luma) {
                continue;
            }
            let (sx, sy) = if i > 0 { (p.sub_x, p.sub_y) } else { (0, 0) };
            let (w, h) = ((p.width + sx) >> sx, (p.height + sy) >> sy);
            let table = scales(&self.points[if self.from_luma { 0 } else { i }]);
            let noise = self.image(&grains[i], (p.width, p.height), (sx, sy), limits);
            let (luma, colours) = p.planes.split_at_mut(1);
            for y in 0..h {
                let noise = &noise[y * w..][..w];
                if i == 0 {
                    let row = &mut luma[0].data[y * luma[0].stride..][..w];
                    for (v, &n) in row.iter_mut().zip(noise) {
                        *v = add(&table, i32::from(*v), *v, n, high);
                    }
                    continue;
                }
                let line = &luma[0].data[(y << sy) * luma[0].stride..][..p.width];
                let plane = &mut colours[i - 1];
                let row = &mut plane.data[y * plane.stride..][..w];
                for (x, (v, &n)) in row.iter_mut().zip(noise).enumerate() {
                    let mut at = i32::from(line[x << sx]);
                    if sx == 1 {
                        let next = line[((x << 1) + 1).min(p.width - 1)];
                        at = (at + i32::from(next) + 1) >> 1;
                    }
                    if !self.from_luma {
                        let [own, luma, more] = self.mix[i - 1];
                        let sum = at * luma + i32::from(*v) * own;
                        at = ((sum >> 6) + (more << up)).clamp(0, max);
                    }
                    *v = add(&table, at, *v, n, high_colour);
                }
            }
        }
    }

    /// The patterns noise is cut from.
    fn grains(&self, p: &Picture, (low, high): (i32, i32)) -> Vec<Plane32> {
        let shift = 12 - p.depth + self.scale_shift;
        let mut all: Vec<Plane32> = Vec::new();
        for i in 0..p.planes.len() {
            let (sx, sy) = if i > 0 { (p.sub_x, p.sub_y) } else { (0, 0) };
            let (w, h) = (if sx == 1 { 44 } else { 82 }, if sy == 1 { 38 } else { 73 });
            let mut data = alloc::vec![0; w * h];
            if !self.points[i].is_empty() || i > 0 && self.from_luma {
                let mut random = Random(self.seed ^ [0, 0xb524, 0x49d8][i]);
                for v in &mut data {
                    *v = round(i32::from(GAUSSIAN[random.next(11)]), shift);
                }
                for y in 3..h {
                    for x in 3..w - 3 {
                        let at = y * w + x;
                        let mut c = self.coefficients[i].iter();
                        let mut sum = 0;
                        for back in (0..=self.lag).rev() {
                            let count = if back > 0 { 2 * self.lag + 1 } else { self.lag };
                            let from = at - back * w - self.lag;
                            for (v, c) in data[from..from + count].iter().zip(&mut c) {
                                sum += v * c;
                            }
                        }
                        // The last one follows luma.
                        if let (true, Some(c)) = (i > 0, c.next()) {
                            let (lx, ly) = (((x - 3) << sx) + 3, ((y - 3) << sy) + 3);
                            let mut luma = 0;
                            for r in ly..=ly + sy {
                                for c in lx..=lx + sx {
                                    luma += all[0].0[r * 82 + c];
                                }
                            }
                            sum += round(luma, (sx + sy) as u32) * c;
                        }
                        data[at] = (data[at] + round(sum, self.shift)).clamp(low, high);
                    }
                }
            }
            all.push(Plane32(data, w));
        }
        all
    }

    /// Noise for a whole plane, from pieces of the pattern at random.
    fn image(
        &self,
        grain: &Plane32,
        (width, height): (usize, usize),
        (sx, sy): (usize, usize),
        (low, high): (i32, i32),
    ) -> Vec<i32> {
        let (w, h) = ((width + sx) >> sx, (height + sy) >> sy);
        // Pieces overlap by two samples, or one when halved.
        let blend = |old: i32, new: i32, i: usize, halved: usize| {
            let (a, b) = match (halved, i) {
                (1, _) => (23, 22),
                (_, 0) => (27, 17),
                _ => (17, 27),
            };
            round(old * a + new * b, 5).clamp(low, high)
        };
        let mut out = alloc::vec![0; w * h];
        let (tall, wide) = (32 >> sy, 32 >> sx);
        let (over_y, over_x) = (2 >> sy, 2 >> sx);
        let mut stripe = alloc::vec![0; w * (tall + over_y)];
        for number in 0..height.div_ceil(32) {
            let before = stripe.clone();
            let mut random = Random(
                self.seed
                    ^ ((number * 37 + 178) as u16 & 255) << 8
                    ^ ((number * 173 + 105) as u16 & 255),
            );
            for piece in 0..width.div_ceil(32) {
                let v = random.next(8);
                let start = |v: usize, sub: usize| if sub == 1 { 6 + v } else { 9 + v * 2 };
                let (from_x, from_y) = (start(v >> 4, sx), start(v & 15, sy));
                for i in 0..tall + over_y {
                    for j in 0..wide + over_x {
                        let x = piece * wide + j;
                        if x >= w {
                            break;
                        }
                        let mut g = grain.0[(from_y + i) * grain.1 + from_x + j];
                        let cell = &mut stripe[i * w + x];
                        if j < over_x && self.overlap && piece > 0 {
                            g = blend(*cell, g, j, sx);
                        }
                        *cell = g;
                    }
                }
            }
            for i in 0..tall {
                let y = number * tall + i;
                if y >= h {
                    break;
                }
                for x in 0..w {
                    let mut g = stripe[i * w + x];
                    if i < over_y && number > 0 && self.overlap {
                        g = blend(before[(i + tall) * w + x], g, i, sy);
                    }
                    out[y * w + x] = g;
                }
            }
        }
        out
    }
}

/// Signed samples and how many there are to a row.
struct Plane32(Vec<i32>, usize);

struct Random(u16);

impl Random {
    fn next(&mut self, bits: u32) -> usize {
        let r = self.0;
        let bit = (r ^ r >> 1 ^ r >> 3 ^ r >> 12) & 1;
        self.0 = r >> 1 | bit << 15;
        usize::from(self.0 >> (16 - bits))
    }
}

fn round(v: i32, bits: u32) -> i32 {
    if bits == 0 {
        v
    } else {
        (v + (1 << (bits - 1))) >> bits
    }
}

/// Amount of noise for each value, along lines between the points. The last
/// one is there twice.
fn scales(points: &[(u8, u8)]) -> [i32; 257] {
    let mut table = [0; 257];
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return table;
    };
    table[..usize::from(first.0)].fill(i32::from(first.1));
    for pair in points.windows(2) {
        let (x, y) = (usize::from(pair[0].0), i32::from(pair[0].1));
        let width = i32::from(pair[1].0) - i32::from(pair[0].0);
        if width <= 0 {
            continue;
        }
        let step = (i32::from(pair[1].1) - y) * ((65536 + (width >> 1)) / width);
        for i in 0..width {
            table[x + i as usize] = y + ((i * step + 32768) >> 16);
        }
    }
    table[usize::from(last.0)..].fill(i32::from(last.1));
    table
}
