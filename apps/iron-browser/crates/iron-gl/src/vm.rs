//! The register machine. A register holds one scalar for each of eight
//! lanes (two 2x2 quads), so derivatives are differences between lanes.

use crate::math;

pub const LANES: usize = 8;
pub type Reg = [f32; LANES];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Bin {
    Add,
    Sub,
    Mul,
    Div,
    /// Integer division: towards zero.
    Idiv,
    Mod,
    Min,
    Max,
    Pow,
    Atan2,
    Lt,
    Le,
    Eq,
    Ne,
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Un {
    Neg,
    Not,
    Abs,
    Sign,
    Floor,
    Ceil,
    Trunc,
    Fract,
    Sqrt,
    Isqrt,
    Exp,
    Log,
    Exp2,
    Log2,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Bin(Bin, u32, u32, u32),
    Un(Un, u32, u32),
    Mad(u32, u32, u32, u32),
    /// A write to a variable: only the lanes that are running.
    Store(u32, u32),
    /// `dst = regs[base + at]`.
    Load(u32, u32, u32),
    /// `regs[base + at] = src` in the running lanes.
    StoreAt(u32, u32, u32),
    /// Into four registers from `d`; `lod` is a bias unless `explicit`.
    Tex {
        d: u32,
        unit: u32,
        s: u32,
        t: u32,
        r: u32,
        lod: u32,
        cube: bool,
        explicit: bool,
    },
    /// `dFdx`, or `dFdy` when the flag is set.
    Deriv(u32, u32, bool),
    If(u32, u32),
    Else(u32),
    EndIf,
    Loop,
    Test(u32, u32),
    Join,
    Next(u32),
    EndLoop,
    Break,
    Continue,
    Call,
    Return,
    EndCall,
    Discard,
}

/// What reads textures. Unit numbers come from the page: check them.
pub trait Textures {
    fn sample(
        &self,
        unit: usize,
        cube: bool,
        coords: &[Reg; 3],
        lod: &Reg,
        explicit: bool,
        out: &mut [Reg; 4],
    );
}

pub struct NoTextures;

impl Textures for NoTextures {
    fn sample(&self, _: usize, _: bool, _: &[Reg; 3], _: &Reg, _: bool, out: &mut [Reg; 4]) {
        *out = [[0.0; LANES], [0.0; LANES], [0.0; LANES], [1.0; LANES]];
    }
}

pub fn bin(kind: Bin, a: f32, b: f32) -> f32 {
    let flag = |c: bool| if c { 1.0 } else { 0.0 };
    match kind {
        Bin::Add => a + b,
        Bin::Sub => a - b,
        Bin::Mul => a * b,
        Bin::Div => a / b,
        Bin::Idiv => math::trunc(a / b),
        Bin::Mod => a - b * math::floor(a / b),
        Bin::Min => a.min(b),
        Bin::Max => a.max(b),
        Bin::Pow => math::pow(a, b),
        Bin::Atan2 => math::atan2(a, b),
        Bin::Lt => flag(a < b),
        Bin::Le => flag(a <= b),
        Bin::Eq => flag(a == b),
        Bin::Ne => flag(a != b),
        Bin::And => flag(a != 0.0 && b != 0.0),
        Bin::Or => flag(a != 0.0 || b != 0.0),
        Bin::Xor => flag((a != 0.0) != (b != 0.0)),
    }
}

pub fn un(kind: Un, a: f32) -> f32 {
    match kind {
        Un::Neg => -a,
        Un::Not => f32::from(u8::from(a == 0.0)),
        Un::Abs => a.abs(),
        Un::Sign => {
            if a > 0.0 {
                1.0
            } else if a < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        Un::Floor => math::floor(a),
        Un::Ceil => math::ceil(a),
        Un::Trunc => math::trunc(a),
        Un::Fract => a - math::floor(a),
        Un::Sqrt => math::sqrt(a),
        Un::Isqrt => 1.0 / math::sqrt(a),
        Un::Exp => math::exp2(a * core::f32::consts::LOG2_E),
        Un::Log => math::log2(a) * core::f32::consts::LN_2,
        Un::Exp2 => math::exp2(a),
        Un::Log2 => math::log2(a),
        Un::Sin => math::sin(a),
        Un::Cos => math::cos(a),
        Un::Tan => math::sin(a) / math::cos(a),
        Un::Asin => math::asin(a),
        Un::Acos => math::acos(a),
        Un::Atan => math::atan(a),
    }
}

#[derive(Default, Clone, Copy)]
struct Frame {
    mask: u8,
    /// `If`: the condition. `Loop`: the lanes still looping.
    lanes: u8,
    brk: u8,
    cont: u8,
    ret: u8,
}

fn bits(r: &Reg) -> u8 {
    let mut m = 0;
    for (i, v) in r.iter().enumerate() {
        m |= u8::from(*v != 0.0) << i;
    }
    m
}

/// The stack of the masks, kept between runs.
#[derive(Default)]
pub struct Stack(alloc::vec::Vec<Frame>);

#[inline(always)]
fn zip(r: &mut [Reg], d: u32, a: u32, b: u32, f: impl Fn(f32, f32) -> f32) {
    let (a, b) = (r[a as usize], r[b as usize]);
    let d = &mut r[d as usize];
    for i in 0..LANES {
        d[i] = f(a[i], b[i]);
    }
}

/// Runs `code` for the lanes of `mask`. `budget` is what is left of the
/// instructions loops may spend. Returns the lanes not discarded, or `None`
/// when the budget ran out.
pub fn run(
    code: &[Op],
    r: &mut [Reg],
    stack: &mut Stack,
    mut mask: u8,
    textures: &dyn Textures,
    budget: &mut u64,
) -> Option<u8> {
    let (mut brk, mut cont, mut ret, mut kill) = (0u8, 0u8, 0u8, 0u8);
    let stack = &mut stack.0;
    stack.clear();
    let all = mask;
    let mut pc = 0;
    // Loop iterations of this run alone.
    let mut turns = 0u32;
    while let Some(&op) = code.get(pc) {
        pc += 1;
        match op {
            Op::Bin(kind, d, a, b) => match kind {
                Bin::Add => zip(r, d, a, b, |x, y| x + y),
                Bin::Sub => zip(r, d, a, b, |x, y| x - y),
                Bin::Mul => zip(r, d, a, b, |x, y| x * y),
                Bin::Div => zip(r, d, a, b, |x, y| x / y),
                Bin::Max => zip(r, d, a, b, f32::max),
                Bin::Min => zip(r, d, a, b, f32::min),
                _ => zip(r, d, a, b, |x, y| bin(kind, x, y)),
            },
            Op::Un(kind, d, a) => {
                let a = r[a as usize];
                let d = &mut r[d as usize];
                for i in 0..LANES {
                    d[i] = un(kind, a[i]);
                }
            }
            Op::Mad(d, a, b, c) => {
                let (a, b, c) = (r[a as usize], r[b as usize], r[c as usize]);
                let d = &mut r[d as usize];
                for i in 0..LANES {
                    d[i] = a[i] * b[i] + c[i];
                }
            }
            Op::Store(d, a) => {
                let a = r[a as usize];
                let d = &mut r[d as usize];
                if mask == 0xff {
                    *d = a;
                } else {
                    for i in 0..LANES {
                        if mask & (1 << i) != 0 {
                            d[i] = a[i];
                        }
                    }
                }
            }
            Op::Load(d, base, at) => {
                let at = r[at as usize];
                let mut out = [0.0; LANES];
                for i in 0..LANES {
                    out[i] = r.get(base as usize + at[i] as usize).map_or(0.0, |v| v[i]);
                }
                r[d as usize] = out;
            }
            Op::StoreAt(base, at, src) => {
                let (at, src) = (r[at as usize], r[src as usize]);
                for i in 0..LANES {
                    if mask & (1 << i) != 0
                        && let Some(v) = r.get_mut(base as usize + at[i] as usize)
                    {
                        v[i] = src[i];
                    }
                }
            }
            Op::Tex {
                d,
                unit,
                s,
                t,
                r: q,
                lod,
                cube,
                explicit,
            } => {
                let coords = [r[s as usize], r[t as usize], r[q as usize]];
                let lod = r[lod as usize];
                let mut out = [[0.0; LANES]; 4];
                let unit = r[unit as usize][0] as usize;
                textures.sample(unit, cube, &coords, &lod, explicit, &mut out);
                r[d as usize..d as usize + 4].copy_from_slice(&out);
            }
            Op::Deriv(d, a, y) => {
                let a = r[a as usize];
                let d = &mut r[d as usize];
                for i in 0..LANES {
                    let quad = i & !3;
                    d[i] = if y {
                        a[quad + 2 + (i & 1)] - a[quad + (i & 1)]
                    } else {
                        a[quad + 1 + (i & 2)] - a[quad + (i & 2)]
                    };
                }
            }
            Op::If(c, other) => {
                let c = bits(&r[c as usize]);
                stack.push(Frame {
                    mask,
                    lanes: c,
                    ..Frame::default()
                });
                mask &= c;
                if mask == 0 {
                    pc = other as usize;
                }
            }
            Op::Else(end) => {
                let f = stack.last().copied().unwrap_or_default();
                mask = f.mask & !f.lanes & !(brk | cont | ret | kill);
                if mask == 0 {
                    pc = end as usize;
                }
            }
            Op::EndIf => {
                let f = stack.pop().unwrap_or_default();
                mask = f.mask & !(brk | cont | ret | kill);
            }
            Op::Loop => {
                stack.push(Frame {
                    mask,
                    lanes: mask,
                    brk,
                    cont,
                    ret: 0,
                });
                (brk, cont) = (0, 0);
            }
            Op::Test(c, end) => {
                let c = bits(&r[c as usize]);
                mask &= c;
                if let Some(f) = stack.last_mut() {
                    f.lanes = mask;
                }
                if mask == 0 {
                    pc = end as usize;
                }
            }
            Op::Join => {
                cont = 0;
                let f = stack.last().copied().unwrap_or_default();
                mask = f.lanes & !(brk | ret | kill);
            }
            Op::Next(start) => {
                turns += 1;
                let cost = (pc - start as usize) as u64;
                if turns > 1 << 16 || *budget < cost {
                    *budget = 0;
                    return None;
                }
                *budget -= cost;
                pc = start as usize;
            }
            Op::EndLoop => {
                let f = stack.pop().unwrap_or_default();
                (brk, cont) = (f.brk, f.cont);
                mask = f.mask & !(brk | cont | ret | kill);
            }
            Op::Break => {
                brk |= mask;
                mask = 0;
            }
            Op::Continue => {
                cont |= mask;
                mask = 0;
            }
            Op::Call => {
                stack.push(Frame {
                    mask,
                    ret,
                    ..Frame::default()
                });
            }
            Op::Return => {
                ret |= mask;
                mask = 0;
            }
            Op::EndCall => {
                let f = stack.pop().unwrap_or_default();
                ret = f.ret;
                mask = f.mask & !(brk | cont | ret | kill);
            }
            Op::Discard => {
                kill |= mask;
                mask = 0;
            }
        }
    }
    Some(all & !kill)
}
