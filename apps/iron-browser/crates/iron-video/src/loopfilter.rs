//! The deblocking filter (specification section 8.8).

use crate::header::{ALT_LF, LoopFilter, Segmentation};
use crate::predict::Picture;
use crate::tables::*;
use crate::tile::Mi;

/// Lines filtered together: they always share their conditions.
const LANES: usize = 4;

#[derive(Clone, Copy)]
struct Strength {
    limit: i32,
    blimit: i32,
    thresh: i32,
}

/// Filters one line of 16 samples; the edge is between `s[7]` and `s[8]`.
#[inline(always)]
fn filter_line(s: &mut [i32; 16], size: usize, k: Strength) {
    let old = *s;
    let p = |i: usize| old[7 - i];
    let q = |i: usize| old[8 + i];
    let near =
        (1..4).all(|i| (p(i) - p(i - 1)).abs() <= k.limit && (q(i) - q(i - 1)).abs() <= k.limit);
    if !near || (p(0) - q(0)).abs() * 2 + (p(1) - q(1)).abs() / 2 > k.blimit {
        return;
    }
    let flat = |from: usize, to: usize| {
        (from..to).all(|i| (p(i) - p(0)).abs() <= 1 && (q(i) - q(0)).abs() <= 1)
    };
    if size > 0 && flat(1, 4) {
        // The low pass filter over `n` samples each side.
        let (log2, n) = if size > 1 && flat(4, 8) {
            (4, 7)
        } else {
            (3, 3)
        };
        let (low, high) = (7 - n, 8 + n);
        for i in low + 1..high {
            let mut sum = old[i];
            for j in 0..=2 * n {
                sum += old[(i + j).saturating_sub(n).clamp(low, high)];
            }
            s[i] = (sum + (1 << (log2 - 1))) >> log2;
        }
        return;
    }
    let high = (p(1) - p(0)).abs() > k.thresh || (q(1) - q(0)).abs() > k.thresh;
    let clamp = |v: i32| v.clamp(-128, 127);
    let (ps1, ps0, qs0, qs1) = (p(1) - 128, p(0) - 128, q(0) - 128, q(1) - 128);
    let base = if high { clamp(ps1 - qs1) } else { 0 };
    let filter = clamp(base + 3 * (qs0 - ps0));
    let one = clamp(filter + 4) >> 3;
    let two = clamp(filter + 3) >> 3;
    s[8] = clamp(qs0 - one) + 128;
    s[7] = clamp(ps0 + two) + 128;
    if !high {
        let half = (one + 1) >> 1;
        s[9] = clamp(qs1 - half) + 128;
        s[6] = clamp(ps1 + half) + 128;
    }
}

/// Filters `LANES` lines. `at` is the first sample after the edge, `across`
/// and `along` the distances between samples and between lines.
fn filter_edge(data: &mut [u8], at: usize, across: usize, along: usize, size: usize, k: Strength) {
    let reach = if size > 1 { 8 } else { 4 };
    let Some(first) = at.checked_sub(reach * across) else {
        return;
    };
    if first + (2 * reach - 1) * across + (LANES - 1) * along >= data.len() {
        return;
    }
    for lane in 0..LANES {
        let start = first + lane * along;
        let mut s = [0; 16];
        for i in 0..2 * reach {
            s[8 - reach + i] = i32::from(data[start + i * across]);
        }
        filter_line(&mut s, size, k);
        for i in 0..2 * reach {
            data[start + i * across] = s[8 - reach + i] as u8;
        }
    }
}

pub(crate) fn apply(
    picture: &mut Picture,
    grid: &[Mi],
    mi_rows: usize,
    mi_cols: usize,
    lf: &LoopFilter,
    seg: &Segmentation,
) {
    // Filter level by segment, reference frame and mode type.
    let levels: [[[u8; 2]; 4]; 8] = core::array::from_fn(|s| {
        let level = match seg.feature(s as u8, ALT_LF) {
            Some(v) if seg.abs => v.clamp(0, 63),
            Some(v) => (i32::from(lf.level) + v).clamp(0, 63),
            None => i32::from(lf.level),
        };
        // The deltas are doubled for strong levels, segment level included.
        let scale = 1 << (level >> 5);
        core::array::from_fn(|r| {
            core::array::from_fn(|mode| {
                if !lf.delta_enabled {
                    return level as u8;
                }
                let mut v = level + i32::from(lf.ref_deltas[r]) * scale;
                if r > 0 {
                    v += i32::from(lf.mode_deltas[mode]) * scale;
                }
                v.clamp(0, 63) as u8
            })
        })
    });
    let shift = match lf.sharpness {
        0 => 0,
        1..=4 => 1,
        _ => 2,
    };
    let strengths: [Strength; 64] = core::array::from_fn(|level| {
        let level = level as i32;
        let limit = if lf.sharpness > 0 {
            (level >> shift).min(9 - i32::from(lf.sharpness)).max(1)
        } else {
            (level >> shift).max(1)
        };
        Strength {
            limit,
            blimit: 2 * (level + 2) + limit,
            thresh: level >> 4,
        }
    });

    for row in (0..mi_rows).step_by(8) {
        for col in (0..mi_cols).step_by(8) {
            for plane in 0..3 {
                let sub = usize::from(plane > 0);
                let p = &mut picture.planes[plane];
                for pass in 0..2 {
                    let (across, along) = if pass == 0 {
                        (1, p.stride)
                    } else {
                        (p.stride, 1)
                    };
                    for edge in 0..16 >> sub {
                        for i in (0..64 >> sub).step_by(LANES) {
                            let step = edge * (4 << sub);
                            let (x, y) = if pass == 0 {
                                (col * 8 + step, row * 8 + (i << sub))
                            } else {
                                (col * 8 + (i << sub), row * 8 + step)
                            };
                            let edge_pos = if pass == 0 { x } else { y };
                            if x >= 8 * mi_cols || y >= 8 * mi_rows || edge_pos == 0 {
                                continue;
                            }
                            let mi_row = ((y >> 3) >> sub) << sub;
                            let mi_col = ((x >> 3) >> sub) << sub;
                            let mi = &grid[mi_row * mi_cols + mi_col];
                            let size = usize::from(mi.size);
                            let tx = if plane == 0 {
                                mi.tx
                            } else if size < 3 {
                                0
                            } else {
                                let uv = usize::from(SS_SIZE_LOOKUP[size][1][1]).min(12);
                                mi.tx.min(MAX_TXSIZE_LOOKUP[uv])
                            };
                            let tx = usize::from(tx);
                            let block = if sub == 0 { size } else { size.max(6) };
                            let blocks = if pass == 0 {
                                NUM_8X8_BLOCKS_WIDE_LOOKUP[block]
                            } else {
                                NUM_8X8_BLOCKS_HIGH_LOOKUP[block]
                            };
                            let block_edge = edge_pos % (8 * usize::from(blocks)) == 0;
                            // A horizontal chroma edge that crosses the right
                            // side of an odd number of columns.
                            let crossing = pass == 1
                                && sub == 1
                                && mi_cols & 1 == 1
                                && edge & 1 == 1
                                && x + 8 >= mi_cols * 8;
                            let tx_edge = !crossing && edge & ((1 << tx) - 1) == 0;
                            let intra = mi.refs[0] <= 0;
                            if !(block_edge || tx_edge && (intra || !mi.skip)) {
                                continue;
                            }
                            let mode_type = usize::from(matches!(mi.y_mode, 10 | 11 | 13));
                            let reference = mi.refs[0].clamp(0, 3) as usize;
                            let level = levels[usize::from(mi.segment & 7)][reference][mode_type];
                            if level == 0 {
                                continue;
                            }
                            let base = if tx == 0 && edge & 7 == 0 {
                                1
                            } else {
                                tx.min(2)
                            };
                            let last = if pass == 0 { mi_cols } else { mi_rows } - 1;
                            let filter = if sub == 1 && base == 2 && edge_pos >> 3 == last {
                                1
                            } else {
                                base
                            };
                            let at = (y >> sub) * p.stride + (x >> sub);
                            filter_edge(
                                &mut p.data,
                                at,
                                across,
                                along,
                                filter,
                                strengths[usize::from(level.min(63))],
                            );
                        }
                    }
                }
            }
        }
    }
}
