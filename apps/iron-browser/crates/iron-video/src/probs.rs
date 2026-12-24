//! Probability tables, the compressed header (section 6.3) and backward
//! adaptation (section 8.4).

use crate::Error;
use crate::entropy::*;
use crate::header::Header;
use crate::tables::*;

pub(crate) type CoefProbs = [[[[[u8; 3]; 6]; 6]; 2]; 2];

#[derive(Clone)]
pub(crate) struct Probs {
    pub tx: [[[u8; 3]; 2]; 4],
    pub coef: [CoefProbs; 4],
    pub skip: [u8; 3],
    pub inter_mode: [[u8; 3]; 7],
    pub interp_filter: [[u8; 2]; 4],
    pub is_inter: [u8; 4],
    pub comp_mode: [u8; 5],
    pub single_ref: [[u8; 2]; 5],
    pub comp_ref: [u8; 5],
    pub y_mode: [[u8; 9]; 4],
    pub uv_mode: [[u8; 9]; 10],
    pub partition: [[u8; 3]; 16],
    pub mv_joint: [u8; 3],
    pub mv_sign: [u8; 2],
    pub mv_class: [[u8; 10]; 2],
    pub mv_class0_bit: [u8; 2],
    pub mv_bits: [[u8; 10]; 2],
    pub mv_class0_fr: [[[u8; 3]; 2]; 2],
    pub mv_fr: [[u8; 3]; 2],
    pub mv_class0_hp: [u8; 2],
    pub mv_hp: [u8; 2],
}

impl Default for Probs {
    fn default() -> Self {
        Self {
            tx: DEFAULT_TX_PROBS,
            coef: DEFAULT_COEF_PROBS,
            skip: DEFAULT_SKIP_PROB,
            inter_mode: DEFAULT_INTER_MODE_PROBS,
            interp_filter: DEFAULT_INTERP_FILTER_PROBS,
            is_inter: DEFAULT_IS_INTER_PROB,
            comp_mode: DEFAULT_COMP_MODE_PROB,
            single_ref: DEFAULT_SINGLE_REF_PROB,
            comp_ref: DEFAULT_COMP_REF_PROB,
            y_mode: DEFAULT_Y_MODE_PROBS,
            uv_mode: DEFAULT_UV_MODE_PROBS,
            partition: DEFAULT_PARTITION_PROBS,
            mv_joint: DEFAULT_MV_JOINT_PROBS,
            mv_sign: DEFAULT_MV_SIGN_PROB,
            mv_class: DEFAULT_MV_CLASS_PROBS,
            mv_class0_bit: DEFAULT_MV_CLASS0_BIT_PROB,
            mv_bits: DEFAULT_MV_BITS_PROB,
            mv_class0_fr: DEFAULT_MV_CLASS0_FR_PROBS,
            mv_fr: DEFAULT_MV_FR_PROBS,
            mv_class0_hp: DEFAULT_MV_CLASS0_HP_PROB,
            mv_hp: DEFAULT_MV_HP_PROB,
        }
    }
}

type PerCoefContext<T> = [[[[[T; 6]; 6]; 2]; 2]; 4];

#[derive(Default)]
pub(crate) struct Counts {
    pub intra_mode: [[u32; 10]; 4],
    pub uv_mode: [[u32; 10]; 10],
    pub partition: [[u32; 4]; 16],
    pub interp_filter: [[u32; 3]; 4],
    pub inter_mode: [[u32; 4]; 7],
    pub tx_size: [[[u32; 4]; 2]; 4],
    pub is_inter: [[u32; 2]; 4],
    pub comp_mode: [[u32; 2]; 5],
    pub single_ref: [[[u32; 2]; 2]; 5],
    pub comp_ref: [[u32; 2]; 5],
    pub skip: [[u32; 2]; 3],
    pub mv_joint: [u32; 4],
    pub mv_sign: [[u32; 2]; 2],
    pub mv_class: [[u32; 11]; 2],
    pub mv_class0_bit: [[u32; 2]; 2],
    pub mv_class0_fr: [[[u32; 4]; 2]; 2],
    pub mv_class0_hp: [[u32; 2]; 2],
    pub mv_bits: [[[u32; 2]; 10]; 2],
    pub mv_fr: [[u32; 4]; 2],
    pub mv_hp: [[u32; 2]; 2],
    pub token: PerCoefContext<[u32; 3]>,
    pub more_coefs: PerCoefContext<[u32; 2]>,
}

/// How block transform sizes are chosen: 0 to 3 cap the size, 4 is explicit.
pub(crate) const TX_MODE_SELECT: u8 = 4;
pub(crate) const SINGLE_REFERENCE: u8 = 0;
pub(crate) const COMPOUND_REFERENCE: u8 = 1;
pub(crate) const REFERENCE_MODE_SELECT: u8 = 2;

pub(crate) struct Compressed {
    pub tx_mode: u8,
    pub reference_mode: u8,
    pub comp_fixed: i8,
    pub comp_var: [i8; 2],
}

fn term_subexp(d: &mut Bool<'_>) -> u32 {
    if !d.flag() {
        return d.literal(4);
    }
    if !d.flag() {
        return d.literal(4) + 16;
    }
    if !d.flag() {
        return d.literal(5) + 32;
    }
    let v = d.literal(7);
    if v < 65 {
        return v + 64;
    }
    (v << 1) - 1 + d.literal(1)
}

fn diff_update(d: &mut Bool<'_>, prob: &mut u8) {
    if !d.read(252) {
        return;
    }
    let v = i32::from(INV_MAP_TABLE[term_subexp(d).min(254) as usize]);
    let m = i32::from(*prob) - 1;
    let recenter = |v: i32, m: i32| {
        if v > 2 * m {
            v
        } else if v & 1 != 0 {
            m - ((v + 1) >> 1)
        } else {
            m + (v >> 1)
        }
    };
    *prob = if m * 2 <= 255 {
        1 + recenter(v, m)
    } else {
        255 - recenter(v, 254 - m)
    }
    .clamp(1, 255) as u8;
}

fn update_all<const N: usize>(d: &mut Bool<'_>, probs: &mut [u8; N]) {
    probs.iter_mut().for_each(|p| diff_update(d, p));
}

fn update_mv<const N: usize>(d: &mut Bool<'_>, probs: &mut [u8; N]) {
    for p in probs {
        if d.read(252) {
            *p = (d.literal(7) << 1 | 1) as u8;
        }
    }
}

pub(crate) fn compressed_header(
    data: &[u8],
    h: &Header,
    p: &mut Probs,
) -> Result<Compressed, Error> {
    let d = &mut Bool::new(data)?;
    let mut out = Compressed {
        tx_mode: 0,
        reference_mode: SINGLE_REFERENCE,
        comp_fixed: 3,
        comp_var: [1, 2],
    };
    if !h.lossless() {
        out.tx_mode = d.literal(2) as u8;
        if out.tx_mode == 3 {
            out.tx_mode += d.literal(1) as u8;
        }
    }
    if out.tx_mode == TX_MODE_SELECT {
        for tx in 1..4 {
            for ctx in &mut p.tx[tx] {
                ctx[..tx].iter_mut().for_each(|p| diff_update(d, p));
            }
        }
    }
    for tx in 0..=usize::from(out.tx_mode.min(3)) {
        if !d.flag() {
            continue;
        }
        for plane in &mut p.coef[tx] {
            for reference in plane {
                for (band, contexts) in reference.iter_mut().enumerate() {
                    for ctx in &mut contexts[..if band == 0 { 3 } else { 6 }] {
                        update_all(d, ctx);
                    }
                }
            }
        }
    }
    update_all(d, &mut p.skip);
    if h.intra() {
        return Ok(out);
    }
    p.inter_mode.iter_mut().for_each(|x| update_all(d, x));
    if h.interp_filter == 4 {
        p.interp_filter.iter_mut().for_each(|x| update_all(d, x));
    }
    update_all(d, &mut p.is_inter);
    let bias = h.sign_bias;
    if (bias[2] != bias[1] || bias[3] != bias[1]) && d.flag() {
        out.reference_mode = if d.flag() {
            REFERENCE_MODE_SELECT
        } else {
            COMPOUND_REFERENCE
        };
        (out.comp_fixed, out.comp_var) = if bias[1] == bias[2] {
            (3, [1, 2])
        } else if bias[1] == bias[3] {
            (2, [1, 3])
        } else {
            (1, [2, 3])
        };
    }
    if out.reference_mode == REFERENCE_MODE_SELECT {
        update_all(d, &mut p.comp_mode);
    }
    if out.reference_mode != COMPOUND_REFERENCE {
        p.single_ref.iter_mut().for_each(|x| update_all(d, x));
    }
    if out.reference_mode != SINGLE_REFERENCE {
        update_all(d, &mut p.comp_ref);
    }
    p.y_mode.iter_mut().for_each(|x| update_all(d, x));
    p.partition.iter_mut().for_each(|x| update_all(d, x));

    update_mv(d, &mut p.mv_joint);
    for i in 0..2 {
        update_mv(d, core::array::from_mut(&mut p.mv_sign[i]));
        update_mv(d, &mut p.mv_class[i]);
        update_mv(d, core::array::from_mut(&mut p.mv_class0_bit[i]));
        update_mv(d, &mut p.mv_bits[i]);
    }
    for i in 0..2 {
        p.mv_class0_fr[i].iter_mut().for_each(|x| update_mv(d, x));
        update_mv(d, &mut p.mv_fr[i]);
    }
    if h.high_precision {
        for i in 0..2 {
            update_mv(d, core::array::from_mut(&mut p.mv_class0_hp[i]));
            update_mv(d, core::array::from_mut(&mut p.mv_hp[i]));
        }
    }
    Ok(out)
}

fn merge(pre: u8, ct0: u32, ct1: u32, sat: u32, max_factor: u32) -> u8 {
    let den = u64::from(ct0) + u64::from(ct1);
    let prob = (u64::from(ct0) * 256 + (den >> 1))
        .checked_div(den)
        .map_or(128, |p| p.clamp(1, 255) as u32);
    let factor = max_factor * (den.min(u64::from(sat)) as u32) / sat;
    ((u32::from(pre) * (256 - factor) + prob * factor + 128) >> 8) as u8
}

fn adapt_bool(prob: &mut u8, counts: &[u32; 2]) {
    *prob = merge(*prob, counts[0], counts[1], 20, 128);
}

fn adapt_tree(tree: &[i8], i: usize, probs: &mut [u8], counts: &[u32]) -> u32 {
    let side = |n: i8, probs: &mut [u8]| {
        if n <= 0 {
            counts[-n as usize]
        } else {
            adapt_tree(tree, n as usize, probs, counts)
        }
    };
    let left = side(tree[i], probs);
    let right = side(tree[i + 1], probs);
    probs[i >> 1] = merge(probs[i >> 1], left, right, 20, 128);
    left.wrapping_add(right)
}

/// `p` holds the saved context on entry, apart from what the caller keeps.
pub(crate) fn adapt_coefs(p: &mut Probs, c: &Counts, factor: u32) {
    for t in 0..4 {
        for i in 0..2 {
            for j in 0..2 {
                for k in 0..6 {
                    for l in 0..if k == 0 { 3 } else { 6 } {
                        let probs = &mut p.coef[t][i][j][k][l];
                        let n = c.token[t][i][j][k][l];
                        let more = c.more_coefs[t][i][j][k][l];
                        probs[2] = merge(probs[2], n[1], n[2], 24, factor);
                        probs[1] = merge(probs[1], n[0], n[1].wrapping_add(n[2]), 24, factor);
                        probs[0] = merge(probs[0], more[0], more[1], 24, factor);
                    }
                }
            }
        }
    }
}

pub(crate) fn adapt_noncoefs(p: &mut Probs, c: &Counts, h: &Header, tx_mode: u8) {
    macro_rules! bools {
        ($field:ident) => {
            p.$field
                .iter_mut()
                .zip(&c.$field)
                .for_each(|(p, c)| adapt_bool(p, c))
        };
    }
    macro_rules! trees {
        ($field:ident, $count:ident, $tree:expr) => {
            p.$field.iter_mut().zip(&c.$count).for_each(|(p, c)| {
                adapt_tree(&$tree, 0, p, c);
            })
        };
    }
    bools!(is_inter);
    bools!(comp_mode);
    bools!(comp_ref);
    bools!(skip);
    bools!(mv_sign);
    bools!(mv_class0_bit);
    for (p, c) in p.single_ref.iter_mut().zip(&c.single_ref) {
        p.iter_mut().zip(c).for_each(|(p, c)| adapt_bool(p, c));
    }
    trees!(inter_mode, inter_mode, INTER_MODE_TREE);
    trees!(y_mode, intra_mode, INTRA_MODE_TREE);
    trees!(uv_mode, uv_mode, INTRA_MODE_TREE);
    trees!(partition, partition, PARTITION_TREE);
    if h.interp_filter == 4 {
        trees!(interp_filter, interp_filter, INTERP_FILTER_TREE);
    }
    if tx_mode == TX_MODE_SELECT {
        for tx in 1..4 {
            for ctx in 0..2 {
                adapt_tree(
                    &TX_SIZE_TREE[tx - 1],
                    0,
                    &mut p.tx[tx][ctx],
                    &c.tx_size[tx][ctx],
                );
            }
        }
    }
    adapt_tree(&MV_JOINT_TREE, 0, &mut p.mv_joint, &c.mv_joint);
    for i in 0..2 {
        adapt_tree(&MV_CLASS_TREE, 0, &mut p.mv_class[i], &c.mv_class[i]);
        for j in 0..10 {
            adapt_bool(&mut p.mv_bits[i][j], &c.mv_bits[i][j]);
        }
        for j in 0..2 {
            let counts = &c.mv_class0_fr[i][j];
            adapt_tree(&MV_FR_TREE, 0, &mut p.mv_class0_fr[i][j], counts);
        }
        adapt_tree(&MV_FR_TREE, 0, &mut p.mv_fr[i], &c.mv_fr[i]);
        if h.high_precision {
            adapt_bool(&mut p.mv_class0_hp[i], &c.mv_class0_hp[i]);
            adapt_bool(&mut p.mv_hp[i], &c.mv_hp[i]);
        }
    }
}
