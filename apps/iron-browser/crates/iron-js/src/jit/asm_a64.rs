//! AArch64 back end of the baseline JIT, written from scratch.
//!
//! The shared compiler (`compile.rs`) is written against the API of the x86-64
//! [`Asm`] in `asm.rs`. This module offers the same methods and emits A64 with
//! the same meaning, so register names and condition codes are the x86 ones:
//! flags follow the last compare, `ucomisd` is unordered on NaN, and
//! `cvttsd2si32` answers `i32::MIN` for what does not fit.
//!
//! `x15`-`x17` are scratch registers of this module and `x24` holds 1. Anything
//! it cannot encode makes [`Asm::finish`] return `None`, which leaves the code
//! interpreted.
//!
//! # Adding a method
//!
//! - Say in `asm.rs` what the method leaves in registers, memory and flags, then
//!   give it here with the same name and the same results. Instructions the
//!   compiler branches on set the flags; say so, as A64 has two of most: `ADDS`
//!   for `ADD`. A branch may follow only the compare just before it (or another
//!   branch on it).
//! - Before emitting what sets the flags call [`Asm::compared`]: [`Asm::jcc`]
//!   picks other conditions after `FCMP`, where unordered sets `C` and `V`.
//! - Registers go through [`Reg::x`] and [`Xmm::d`], memory through
//!   [`Asm::mem`], constants through [`Asm::imm`], sums through [`Asm::add`]:
//!   those know the ranges of the immediates. `mem` and `add` use `x17` when a
//!   number does not fit, so a value kept across them belongs in `x15`.
//! - 32-bit operations clear the upper half, as on x86. Shifts of a `W` register
//!   take the count modulo 32 like x86.
//! - Number 31 is `SP` as the base of a load and in `ADD` with an immediate, but
//!   the zero register everywhere else.
//! - `SP` has to stay a multiple of 16, whatever is in the frame.
//! - Where x86 needs a sequence that A64 has an instruction for (or the other way
//!   round), prefer one method for the whole sequence: see `to_int32`,
//!   `truncate32` and `rem_const`, with their x86 form in `compile.rs`.
//! - Add the method to `sample` below and look at the words with
//!   `IRON_A64_DUMP=file cargo test every_form` and `llvm-objdump`; then run
//!   `tests/suite.sh`, which runs the code.

use alloc::vec::Vec;

/// The virtual registers of the compiler. [`Reg::x`] says where each one lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Reg {
    Rax,
    Rcx,
    Rdx,
    Rbx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    R10,
    R11,
    R12,
    R13,
    R14,
    R15,
}

impl Reg {
    /// The System V argument registers land on `x0`-`x5`, the callee-saved
    /// ones on `x19`-`x23` and the frame pointer on `x29`.
    const fn x(self) -> u32 {
        match self {
            Reg::Rdi => 0,
            Reg::Rsi => 1,
            Reg::Rdx => 2,
            Reg::Rcx => 3,
            Reg::R8 => 4,
            Reg::R9 => 5,
            Reg::Rax => 9,
            Reg::R10 => 10,
            Reg::R11 => 11,
            Reg::Rbx => 19,
            Reg::R12 => 20,
            Reg::R13 => 21,
            Reg::R14 => 22,
            Reg::R15 => 23,
            Reg::Rbp => 29,
            Reg::Rsp => 31,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Xmm {
    Xmm0,
    Xmm1,
    Xmm2,
    Xmm3,
    Xmm4,
    Xmm5,
    Xmm6,
    Xmm7,
    Xmm8,
    Xmm9,
    Xmm10,
    Xmm11,
    Xmm12,
    Xmm13,
    Xmm14,
    Xmm15,
}

impl Xmm {
    /// `d8`-`d15` are callee-saved in AAPCS64, so the upper half skips them.
    const fn d(self) -> u32 {
        let n = self as u32;
        if n < 8 { n } else { n + 8 }
    }
}

/// Registers that cache the first slots of the stack.
#[allow(dead_code)]
pub const SLOT_CACHE: &[Xmm] = &[Xmm::Xmm4, Xmm::Xmm5, Xmm::Xmm6, Xmm::Xmm7];
/// Registers that cache variables.
#[allow(dead_code)]
pub const REG_CACHE: &[Xmm] = &[
    Xmm::Xmm8,
    Xmm::Xmm9,
    Xmm::Xmm10,
    Xmm::Xmm11,
    Xmm::Xmm12,
    Xmm::Xmm13,
    Xmm::Xmm14,
    Xmm::Xmm15,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Cond {
    B,
    Ae,
    E,
    Ne,
    Be,
    A,
    P,
    Np,
    L,
    Ge,
    Le,
    G,
}

// A64 condition numbers.
const EQ: u32 = 0;
const NE: u32 = 1;
const HS: u32 = 2;
const LO: u32 = 3;
const VS: u32 = 6;
const VC: u32 = 7;
const HI: u32 = 8;
const LS: u32 = 9;
const GE: u32 = 10;
const LT: u32 = 11;
const GT: u32 = 12;
const LE: u32 = 13;

/// Scratch for values, addresses and large offsets.
const VAL: u32 = 15;
const ADDR: u32 = 16;
const OFF: u32 = 17;
/// Holds 1 inside compiled code: the tag of numbers, `true`, and "written".
const ONE: u32 = 24;
const SP: u32 = 31;
const ZR: u32 = 31;

// Unscaled (`LDUR`/`STUR`) forms; the size in the top two bits gives the scale.
const LDR_X: u32 = 0xF840_0000;
const STR_X: u32 = 0xF800_0000;
const LDR_W: u32 = 0xB840_0000;
const STR_W: u32 = 0xB800_0000;
const LDR_B: u32 = 0x3840_0000;
const STR_B: u32 = 0x3800_0000;
const LDR_D: u32 = 0xFC40_0000;
const STR_D: u32 = 0xFC00_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(usize);

struct Fixup {
    /// Byte offset of the branch instruction.
    at: usize,
    label: Label,
    conditional: bool,
}

/// How far back a conditional branch may wait for its target before an island
/// takes it further: well within its 1 MiB.
const ISLAND: usize = 700 << 10;

/// What a branch that comes next can make use of.
#[derive(Clone, Copy, PartialEq)]
enum Hint {
    None,
    /// The compare of a register (64 bits if `wide`) with zero that starts at
    /// this offset, or that was left out when it equals `at`'s end.
    Zero {
        at: usize,
        reg: u32,
        wide: bool,
        dropped: bool,
    },
    /// A branch taken if the numbers are unordered came just before.
    Ordered,
}

/// A 64-bit load or store with an offset.
#[derive(Clone, Copy)]
struct Single {
    at: usize,
    op: u32,
    rt: u32,
    base: u32,
    disp: i32,
}

pub struct Asm {
    code: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<Fixup>,
    /// The flags come from a floating point compare.
    float: bool,
    /// Something could not be encoded.
    failed: bool,
    hint: Hint,
    /// Where `hint` holds: the end of the code when it was noted.
    hint_at: usize,
    /// Where the last label is: what is before it cannot be merged with what
    /// comes after.
    bound_at: usize,
    /// Fixups before this one need no island.
    settled: usize,
    /// Bytes from `SP` up to the frame pointer; 0 outside of the frame.
    frame: i32,
    /// The same for what comes after a way out.
    made: i32,
    /// The last load or store, if it can become one of a pair.
    single: Option<Single>,
    /// `ONE` is set.
    pinned: bool,
}

#[allow(dead_code)]
impl Asm {
    pub fn new() -> Asm {
        Asm {
            code: Vec::with_capacity(1024),
            labels: Vec::new(),
            fixups: Vec::new(),
            float: false,
            failed: false,
            hint: Hint::None,
            hint_at: 0,
            bound_at: 0,
            settled: 0,
            frame: 0,
            made: 0,
            single: None,
            pinned: false,
        }
    }

    pub fn offset(&self) -> usize {
        self.code.len()
    }

    pub fn label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    /// A label that no scratch register has a value at.
    pub fn fresh_label(&mut self) -> Label {
        self.label()
    }

    pub fn bind(&mut self, label: Label) {
        self.labels[label.0] = Some(self.code.len());
        self.bound_at = self.code.len();
    }

    pub fn finish(mut self) -> Option<Vec<u8>> {
        if self.failed {
            return None;
        }
        for fix in self.fixups {
            let target = self.labels[fix.label.0]?;
            let words = (target as i64 - fix.at as i64) / 4;
            // `B` holds 26 bits of displacement, `B.cond` 19.
            let (bits, shift) = if fix.conditional { (19, 5) } else { (26, 0) };
            if words < -(1 << (bits - 1)) || words >= 1 << (bits - 1) {
                return None;
            }
            let field = (words as u32 & ((1 << bits) - 1)) << shift;
            let bytes = &mut self.code[fix.at..fix.at + 4];
            let word = u32::from_le_bytes(bytes.try_into().ok()?) | field;
            bytes.copy_from_slice(&word.to_le_bytes());
        }
        Some(self.code)
    }

    fn word(&mut self, w: u32) {
        self.code.extend_from_slice(&w.to_le_bytes());
    }

    /// `op Rd, Rn, Rm`
    fn rrr(&mut self, op: u32, d: u32, n: u32, m: u32) {
        self.word(op | m << 16 | n << 5 | d);
    }

    /// Loads an integer constant with `MOVZ` or `MOVN` and then `MOVK`.
    fn imm(&mut self, rd: u32, value: u64) {
        let half = |i: u32| (value >> (16 * i) & 0xffff) as u32;
        let count = |what: u32| (0..4).filter(|&i| half(i) == what).count();
        // Halves that the first instruction leaves right.
        let filler = if count(0xffff) > count(0) { 0xffff } else { 0 };
        let first = (0..4).find(|&i| half(i) != filler).unwrap_or(0);
        let (op, bits) = match filler {
            0 => (0xD280_0000, half(first)),
            _ => (0x9280_0000, half(first) ^ 0xffff),
        };
        self.word(op | first << 21 | bits << 5 | rd);
        for i in first + 1..4 {
            if half(i) != filler {
                self.word(0xF280_0000 | i << 21 | half(i) << 5 | rd);
            }
        }
    }

    /// A register that holds `value`: a scratch one if no other does.
    fn small(&mut self, value: u64) -> u32 {
        match value {
            0 => ZR,
            1 if self.pinned => ONE,
            _ => {
                self.imm(VAL, value);
                VAL
            }
        }
    }

    /// New flags, of a floating point compare or not.
    fn compared(&mut self, float: bool) {
        self.float = float;
        self.hint = Hint::None;
    }

    /// Notes something for the branch that comes next.
    fn note(&mut self, hint: Hint) {
        self.hint = hint;
        self.hint_at = self.code.len();
    }

    /// What was noted, if nothing was emitted or bound since.
    fn hint(&self) -> Hint {
        if self.hint_at == self.code.len() && self.bound_at != self.hint_at {
            return self.hint;
        }
        Hint::None
    }

    /// A load or store of `[x(base) + disp]`; `op` is the unscaled form.
    fn mem(&mut self, op: u32, rt: u32, mut base: u32, mut disp: i32) {
        // Offsets up from `SP` reach further than down from the frame pointer.
        if base == Reg::Rbp.x() && disp < 0 && disp >= -self.frame {
            (base, disp) = (SP, disp + self.frame);
        }
        let end = self.code.len();
        if let Some(last) = self.single.take()
            && last.at + 4 == end
            && self.bound_at != end
            && self.pair(last, op, rt, base, disp)
        {
            return;
        }
        // The size field, except that `D` registers reuse 0b11 like `X`.
        let scale = op >> 30;
        let step = 1i32 << scale;
        let word = if disp >= 0 && disp % step == 0 && disp / step < 4096 {
            op | 0x0100_0000 | ((disp / step) as u32) << 10
        } else if (-256..=255).contains(&disp) {
            op | ((disp & 0x1ff) as u32) << 12
        } else {
            self.imm(OFF, disp as i64 as u64);
            // Register offset, `LSL #0`.
            op | 0x0020_6800 | OFF << 16
        };
        self.word(word | base << 5 | rt);
        if op >> 30 == 3 && self.code.len() == end + 4 {
            self.single = Some(Single {
                at: end,
                op,
                rt,
                base,
                disp,
            });
        }
    }

    /// Makes one instruction of two that load or store neighbours, if it can.
    fn pair(&mut self, first: Single, op: u32, rt: u32, base: u32, disp: i32) -> bool {
        let load = op == LDR_X || op == LDR_D;
        let float = op == LDR_D || op == STR_D;
        let (low, high) = match disp - first.disp {
            8 => ((first.disp, first.rt), rt),
            -8 => ((disp, rt), first.rt),
            _ => return false,
        };
        // The second load must not need what the first one brings.
        if op != first.op
            || base != first.base
            || low.0 % 8 != 0
            || !(-512..=504).contains(&low.0)
            || load && (rt == first.rt || !float && first.rt == base)
        {
            return false;
        }
        let mut word = if float { 0x6D00_0000 } else { 0xA900_0000 };
        if load {
            word |= 0x0040_0000;
        }
        word |= (low.0 as u32 / 8 & 0x7f) << 15 | high << 10 | base << 5 | low.1;
        self.code.truncate(first.at);
        self.word(word);
        true
    }

    /// `rd = rn + value`, setting the flags when `flags` (never with `SP`).
    fn add(&mut self, rd: u32, rn: u32, value: i32, flags: bool) {
        let magnitude = value.unsigned_abs();
        let set = if flags { 0x2000_0000 } else { 0 };
        // Subtracts what is negative, so that `sub` leaves the carry `jcc` expects.
        let minus = if value < 0 { 0x4000_0000 } else { 0 };
        if magnitude < 4096 {
            self.word(0x9100_0000 | minus | set | magnitude << 10 | rn << 5 | rd);
        } else if magnitude < 1 << 24 && magnitude & 0xfff == 0 {
            self.word(0x9140_0000 | minus | set | magnitude >> 12 << 10 | rn << 5 | rd);
        } else if rd == ZR || rn == ZR {
            // Register 31 means zero, not `SP`, in the register form.
            self.failed = true;
        } else {
            self.imm(OFF, u64::from(magnitude));
            self.rrr(0x8B00_0000 | minus | set, rd, rn, OFF);
        }
    }

    /// A load or store of `[base + index * scale + disp]`.
    fn indexed(&mut self, op: u32, rt: u32, base: Reg, index: Reg, scale: u8, disp: i32) {
        if !matches!(scale, 1 | 2 | 4 | 8) || base == Reg::Rsp {
            self.failed = true;
        }
        let shift = scale.trailing_zeros();
        let place = index.x() << 16 | base.x() << 5;
        if disp == 0 && (shift == 0 || shift == op >> 30) {
            let scaled = if shift == 0 { 0 } else { 0x1000 };
            self.word(op | 0x0020_6800 | scaled | place | rt);
        } else {
            self.word(0x8B00_0000 | shift << 10 | place | ADDR);
            self.mem(op, rt, ADDR, disp);
        }
    }

    // ------------------------------------------------------------- stack / flow

    /// The first push is the frame pointer, which here saves `LR` with it. Each
    /// takes 16 bytes: there is room for one more register, `ONE` with `Rbx`.
    pub fn push(&mut self, r: Reg) {
        match r {
            Reg::Rbp => self.word(0xA9BF_7BFD),  // stp x29, x30, [sp, #-16]!
            Reg::Rbx => self.word(0xA9BF_63F3),  // stp x19, x24, [sp, #-16]!
            _ => self.word(0xF81F_0FE0 | r.x()), // str xr, [sp, #-16]!
        }
    }

    pub fn pop(&mut self, r: Reg) {
        match r {
            Reg::Rbp => self.word(0xA8C1_7BFD),  // ldp x29, x30, [sp], #16
            Reg::Rbx => self.word(0xA8C1_63F3),  // ldp x19, x24, [sp], #16
            _ => self.word(0xF841_07E0 | r.x()), // ldr xr, [sp], #16
        }
    }

    pub fn ret(&mut self) {
        self.word(0xD65F_03C0);
        self.frame = self.made;
    }

    pub fn jmp(&mut self, label: Label) {
        self.fixups.push(Fixup {
            at: self.code.len(),
            label,
            conditional: false,
        });
        self.word(0x1400_0000);
        self.island();
    }

    /// After a jump, where nothing runs into it: jumps for the conditional
    /// branches further back whose target may end up out of their reach.
    fn island(&mut self) {
        let settled =
            |asm: &Asm, fix: &Fixup| !fix.conditional || asm.labels[fix.label.0].is_some();
        while let Some(fix) = self.fixups.get(self.settled) {
            if settled(self, fix) {
                self.settled += 1;
            } else if self.code.len() - fix.at < ISLAND {
                return;
            } else {
                break;
            }
        }
        for i in self.settled..self.fixups.len() {
            if settled(self, &self.fixups[i]) {
                continue;
            }
            let here = self.label();
            self.bind(here);
            let label = core::mem::replace(&mut self.fixups[i].label, here);
            self.fixups.push(Fixup {
                at: self.code.len(),
                label,
                conditional: false,
            });
            self.word(0x1400_0000);
        }
    }

    /// The conditional branch `op`, which jumps on the opposite with the bit
    /// `inverse` changed.
    fn branch_op(&mut self, op: u32, inverse: u32, label: Label) {
        let far = |at: usize| self.code.len() - at >= ISLAND;
        if self.labels[label.0].is_some_and(far) {
            self.word((op ^ inverse) | 2 << 5); // over the next one
            self.fixups.push(Fixup {
                at: self.code.len(),
                label,
                conditional: false,
            });
            self.word(0x1400_0000);
            return;
        }
        self.fixups.push(Fixup {
            at: self.code.len(),
            label,
            conditional: true,
        });
        self.word(op);
    }

    fn branch(&mut self, cond: u32, label: Label) {
        self.branch_op(0x5400_0000 | cond, 1, label);
    }

    /// Whether the branch just before goes to `label` too; if so it is undone.
    fn undo_branch(&mut self, label: Label) -> bool {
        let at = self.code.len() - 4;
        let same = |fix: &Fixup| fix.conditional && fix.at == at && fix.label == label;
        let undone = self.fixups.last().is_some_and(same);
        if undone {
            self.fixups.pop();
            self.code.truncate(at);
        }
        undone
    }

    /// Branches on the compare just before, which may be left out when the
    /// branch itself can do it. Several may follow one compare.
    pub fn jcc(&mut self, cond: Cond, label: Label) {
        let hint = self.hint();
        if self.float {
            let ordered = hint == Hint::Ordered;
            // After `FCMP`, unordered is `C` and `V`.
            match cond {
                Cond::A => self.branch(GT, label),
                Cond::Ae => self.branch(GE, label),
                Cond::B => self.branch(LT, label),
                Cond::Be => self.branch(LE, label),
                Cond::P => {
                    self.branch(VS, label);
                    self.note(Hint::Ordered);
                }
                Cond::Np => self.branch(VC, label),
                Cond::E if ordered => self.branch(EQ, label),
                // `NE` holds for unordered too.
                Cond::Ne if ordered => {
                    self.undo_branch(label);
                    self.branch(NE, label);
                }
                // x86 counts unordered as equal.
                Cond::E => {
                    self.branch(EQ, label);
                    self.branch(VS, label);
                }
                Cond::Ne => {
                    let skip = self.label();
                    self.branch(VS, skip);
                    self.branch(NE, label);
                    self.bind(skip);
                }
                Cond::L | Cond::Ge | Cond::Le | Cond::G => self.failed = true,
            }
            return;
        }
        if let Hint::Zero {
            at,
            reg,
            wide,
            dropped,
        } = hint
        {
            let size = if wide { 1 << 31 } else { 0 };
            let zero = match cond {
                Cond::E => Some(0x3400_0000),
                Cond::Ne => Some(0x3500_0000),
                _ => None,
            };
            if let Some(op) = zero {
                if !dropped {
                    self.code.truncate(at);
                }
                self.branch_op(op | size | reg, 1 << 24, label);
                self.note(Hint::Zero {
                    at,
                    reg,
                    wide,
                    dropped: true,
                });
                return;
            }
            if dropped {
                self.zero(reg, wide);
            }
        } else if matches!(self.hint, Hint::Zero { dropped: true, .. }) {
            // The compare this one is for is gone.
            self.failed = true;
        }
        let code = match cond {
            Cond::B => LO,
            Cond::Ae => HS,
            Cond::E => EQ,
            Cond::Ne => NE,
            Cond::Be => LS,
            Cond::A => HI,
            Cond::L => LT,
            Cond::Ge => GE,
            Cond::Le => LE,
            Cond::G => GT,
            Cond::P | Cond::Np => {
                self.failed = true;
                return;
            }
        };
        self.branch(code, label);
    }

    /// Calls the function at `r`; the result is then in `Rax` as on x86.
    pub fn call_r(&mut self, r: Reg) {
        self.word(0xD63F_0000 | r.x() << 5);
        self.rrr(0xAA00_03E0, Reg::Rax.x(), 0, 0);
    }

    pub fn jmp_r(&mut self, r: Reg) {
        self.word(0xD61F_0000 | r.x() << 5);
    }

    // --------------------------------------------------------------- moves

    pub fn mov_rr(&mut self, dst: Reg, src: Reg) {
        if dst == Reg::Rsp || src == Reg::Rsp {
            self.add(dst.x(), src.x(), 0, false);
        } else {
            self.rrr(0xAA00_03E0, dst.x(), 0, src.x());
        }
        if dst == Reg::Rsp {
            self.frame = 0;
        }
    }

    pub fn mov_r_imm64(&mut self, dst: Reg, imm: u64) {
        self.imm(dst.x(), imm);
    }

    /// Zero-extends into the 64-bit register.
    pub fn mov32_r_imm(&mut self, dst: Reg, imm: u32) {
        self.imm(dst.x(), u64::from(imm));
    }

    pub fn mov_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.mem(LDR_X, dst.x(), base.x(), disp);
    }

    pub fn mov_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.mem(STR_X, src.x(), base.x(), disp);
    }

    pub fn mov_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        let value = self.small(imm as i64 as u64);
        self.mem(STR_X, value, base.x(), disp);
    }

    pub fn mov32_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.mem(STR_W, src.x(), base.x(), disp);
    }

    pub fn mov32_mem_imm(&mut self, base: Reg, disp: i32, imm: u32) {
        let value = self.small(u64::from(imm));
        self.mem(STR_W, value, base.x(), disp);
    }

    pub fn mov32_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.mem(LDR_W, dst.x(), base.x(), disp);
    }

    pub fn movzx8_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.mem(LDR_B, dst.x(), base.x(), disp);
    }

    pub fn mov8_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.mem(STR_B, src.x(), base.x(), disp);
    }

    pub fn mov8_mem_imm(&mut self, base: Reg, disp: i32, imm: u8) {
        let value = self.small(u64::from(imm));
        self.mem(STR_B, value, base.x(), disp);
    }

    pub fn lea_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.add(dst.x(), base.x(), disp, false);
    }

    pub fn mov_r_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.indexed(LDR_X, dst.x(), base, index, scale, disp);
    }

    pub fn mov_sib_r(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.indexed(STR_X, src.x(), base, index, scale, disp);
    }

    pub fn mov8_sib_r(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.indexed(STR_B, src.x(), base, index, scale, disp);
    }

    // --------------------------------------------------------- integer ALU

    pub fn add_r_imm32(&mut self, dst: Reg, imm: i32) {
        self.compared(false);
        self.add(dst.x(), dst.x(), imm, true);
    }

    pub fn sub_r_imm32(&mut self, dst: Reg, imm: i32) {
        let Some(negated) = imm.checked_neg() else {
            self.failed = true;
            return;
        };
        if dst == Reg::Rsp {
            // Makes the frame, just below the frame pointer; 16-byte aligned.
            self.frame = (imm + 15) & !15;
            self.add(SP, SP, -self.frame, false);
            self.made = self.frame;
            self.pinned = true;
            self.imm(ONE, 1);
        } else {
            self.compared(false);
            self.add(dst.x(), dst.x(), negated, true);
        }
    }

    pub fn sub_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        let Some(negated) = imm.checked_neg() else {
            self.failed = true;
            return;
        };
        self.compared(false);
        self.mem(LDR_X, VAL, base.x(), disp);
        self.add(VAL, VAL, negated, true);
        self.mem(STR_X, VAL, base.x(), disp);
    }

    pub fn cmp8_mem_imm(&mut self, base: Reg, disp: i32, imm: u8) {
        self.compared(false);
        self.mem(LDR_B, VAL, base.x(), disp);
        if imm == 0 {
            self.zero(VAL, false);
            return;
        }
        // subs wzr, w15, #imm
        self.word(0x7100_0000 | u32::from(imm) << 10 | VAL << 5 | ZR);
    }

    pub fn cmp_rr(&mut self, a: Reg, b: Reg) {
        self.compared(false);
        self.rrr(0xEB00_0000, ZR, a.x(), b.x());
    }

    pub fn cmp32_rr(&mut self, a: Reg, b: Reg) {
        self.compared(false);
        self.rrr(0x6B00_0000, ZR, a.x(), b.x());
    }

    /// `dst += src * by`, an address and a `src` whose upper half is clear.
    pub fn add_scaled(&mut self, dst: Reg, src: Reg, by: u32) {
        if by.is_power_of_two() {
            let place = src.x() << 16 | dst.x() << 5 | dst.x();
            self.word(0x8B00_0000 | by.trailing_zeros() << 10 | place);
        } else {
            // madd dst, src, x17, dst
            self.imm(OFF, by.into());
            self.word(0x9B00_0000 | OFF << 16 | dst.x() << 10 | src.x() << 5 | dst.x());
        }
    }

    pub fn add_ptr(&mut self, dst: Reg, src: Reg) {
        self.rrr(0x8B00_0000, dst.x(), dst.x(), src.x());
    }

    pub fn mov_r_ptr(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.mov_r_mem(dst, base, disp);
    }

    pub fn mov_ptr_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.mov_mem_r(base, disp, src);
    }

    pub fn mov_r_address(&mut self, dst: Reg, address: usize) {
        self.mov_r_imm64(dst, address as u64);
    }

    pub fn scale32(&mut self, dst: Reg, by: u32) {
        if by.is_power_of_two() {
            // `lsl w, w, #n` is `ubfm w, w, #(-n % 32), #(31 - n)`.
            let n = by.trailing_zeros();
            let bits = ((32 - n) % 32) << 16 | (31 - n) << 10;
            self.word(0x5300_0000 | bits | dst.x() << 5 | dst.x());
        } else {
            self.imul32_r_r_imm32(dst, dst, by as i32);
        }
    }

    pub fn cmp32_r_imm(&mut self, r: Reg, imm: i32) {
        self.compared(false);
        if imm == 0 {
            self.zero(r.x(), false);
        } else if (0..4096).contains(&imm) {
            self.word(0x7100_0000 | (imm as u32) << 10 | r.x() << 5 | ZR);
        } else {
            self.imm(OFF, u64::from(imm as u32));
            self.rrr(0x6B00_0000, ZR, r.x(), OFF);
        }
    }

    /// Compares a register with zero: the flags of `test` with itself.
    fn zero(&mut self, reg: u32, wide: bool) {
        let at = self.code.len();
        let size = if wide { 1 << 31 } else { 0 };
        self.word(0x7100_0000 | size | reg << 5 | ZR);
        self.note(Hint::Zero {
            at,
            reg,
            wide,
            dropped: false,
        });
    }

    pub fn test32_rr(&mut self, a: Reg, b: Reg) {
        self.compared(false);
        if a == b {
            self.zero(a.x(), false);
        } else {
            self.rrr(0x6A00_0000, ZR, a.x(), b.x());
        }
    }

    pub fn test_rr(&mut self, a: Reg, b: Reg) {
        self.compared(false);
        if a == b {
            self.zero(a.x(), true);
        } else {
            self.rrr(0xEA00_0000, ZR, a.x(), b.x());
        }
    }

    pub fn xor32_rr(&mut self, dst: Reg, src: Reg) {
        self.rrr(0x4A00_0000, dst.x(), dst.x(), src.x());
    }

    pub fn and32_rr(&mut self, dst: Reg, src: Reg) {
        self.rrr(0x0A00_0000, dst.x(), dst.x(), src.x());
    }

    pub fn or32_rr(&mut self, dst: Reg, src: Reg) {
        self.rrr(0x2A00_0000, dst.x(), dst.x(), src.x());
    }

    pub fn not32_r(&mut self, dst: Reg) {
        self.rrr(0x2A20_0000, dst.x(), ZR, dst.x());
    }

    pub fn shl32_cl(&mut self, dst: Reg) {
        self.rrr(0x1AC0_2000, dst.x(), dst.x(), Reg::Rcx.x());
    }

    pub fn sar32_cl(&mut self, dst: Reg) {
        self.rrr(0x1AC0_2800, dst.x(), dst.x(), Reg::Rcx.x());
    }

    pub fn shr32_cl(&mut self, dst: Reg) {
        self.rrr(0x1AC0_2400, dst.x(), dst.x(), Reg::Rcx.x());
    }

    pub fn xor_r_imm32(&mut self, dst: Reg, imm: i32) {
        self.imm(OFF, imm as i64 as u64);
        self.rrr(0xCA00_0000, dst.x(), dst.x(), OFF);
    }

    pub fn xor_rr(&mut self, dst: Reg, src: Reg) {
        self.rrr(0xCA00_0000, dst.x(), dst.x(), src.x());
    }

    pub fn movsxd(&mut self, dst: Reg, src: Reg) {
        self.word(0x9340_7C00 | src.x() << 5 | dst.x());
    }

    /// Nothing: [`Asm::idiv32`] takes 32 bits.
    pub fn cdq(&mut self) {}

    /// Divides `Rax`: quotient in `Rax`,
    /// remainder in `Rdx`.
    pub fn idiv32(&mut self, src: Reg) {
        let (rax, rdx) = (Reg::Rax.x(), Reg::Rdx.x());
        self.rrr(0x1AC0_0C00, OFF, rax, src.x()); // sdiv w17, w9, src
        // msub w2, w17, src, w9
        self.word(0x1B00_8000 | src.x() << 16 | rax << 10 | OFF << 5 | rdx);
        self.rrr(0x2A00_03E0, rax, 0, OFF);
    }

    /// Unsigned `Rdx:Rax = Rax * src`.
    pub fn mul64(&mut self, src: Reg) {
        let (rax, rdx) = (Reg::Rax.x(), Reg::Rdx.x());
        self.rrr(0x9BC0_7C00, OFF, rax, src.x()); // umulh
        self.rrr(0x9B00_7C00, rax, rax, src.x()); // mul
        self.rrr(0xAA00_03E0, rdx, 0, OFF);
    }

    pub fn imul32_r_r_imm32(&mut self, dst: Reg, src: Reg, imm: i32) {
        self.imm(OFF, u64::from(imm as u32));
        self.rrr(0x1B00_7C00, dst.x(), src.x(), OFF);
    }

    pub fn sub32_rr(&mut self, dst: Reg, src: Reg) {
        self.compared(false);
        self.rrr(0x6B00_0000, dst.x(), dst.x(), src.x());
    }

    // ------------------------------------------------------------- f64

    pub fn movsd_x_mem(&mut self, dst: Xmm, base: Reg, disp: i32) {
        self.mem(LDR_D, dst.d(), base.x(), disp);
    }

    pub fn movsd_mem_x(&mut self, base: Reg, disp: i32, src: Xmm) {
        self.mem(STR_D, src.d(), base.x(), disp);
    }

    pub fn movsd_xx(&mut self, dst: Xmm, src: Xmm) {
        self.word(0x1E60_4000 | src.d() << 5 | dst.d());
    }

    pub fn movq_x_r(&mut self, dst: Xmm, src: Reg) {
        self.word(0x9E67_0000 | src.x() << 5 | dst.d());
    }

    pub fn movq_r_x(&mut self, dst: Reg, src: Xmm) {
        self.word(0x9E66_0000 | src.d() << 5 | dst.x());
    }

    pub fn addsd(&mut self, dst: Xmm, src: Xmm) {
        self.rrr(0x1E60_2800, dst.d(), dst.d(), src.d());
    }

    pub fn subsd(&mut self, dst: Xmm, src: Xmm) {
        self.rrr(0x1E60_3800, dst.d(), dst.d(), src.d());
    }

    pub fn mulsd(&mut self, dst: Xmm, src: Xmm) {
        self.rrr(0x1E60_0800, dst.d(), dst.d(), src.d());
    }

    pub fn divsd(&mut self, dst: Xmm, src: Xmm) {
        self.rrr(0x1E60_1800, dst.d(), dst.d(), src.d());
    }

    pub fn ucomisd(&mut self, a: Xmm, b: Xmm) {
        self.compared(true);
        self.rrr(0x1E60_2000, 0, a.d(), b.d()); // fcmp
    }

    pub fn xorpd(&mut self, dst: Xmm, src: Xmm) {
        self.rrr(0x2E20_1C00, dst.d(), dst.d(), src.d()); // eor v.8b
    }

    /// `FCVTZS` saturates and turns NaN into 0, x86 answers `i32::MIN` for
    /// both, and the compiler relies on it. Clobbers the flags.
    pub fn cvttsd2si32(&mut self, dst: Reg, src: Xmm) {
        self.compared(false);
        self.word(0x9E78_0000 | src.d() << 5 | ADDR); // fcvtzs x16, d
        self.word(0x52B0_0000 | OFF); // mov w17, #0x8000_0000
        self.word(0xEB20_C000 | ADDR << 16 | ADDR << 5 | ZR); // cmp x16, w16, sxtw
        self.rrr(0x1A80_0000 | EQ << 12, ADDR, ADDR, OFF); // csel w16
        self.rrr(0x1E60_2000, 0, src.d(), src.d()); // fcmp d, d
        self.rrr(0x1A80_0000 | VS << 12, dst.x(), OFF, ADDR); // csel dst
    }

    /// The integer part of `src` if it is an `i32`; anything otherwise, so that
    /// only a caller that converts it back and compares can use it.
    pub fn truncate32(&mut self, dst: Reg, src: Xmm) {
        self.word(0x1E78_0000 | src.d() << 5 | dst.x()); // fcvtzs w, d
    }

    /// `ToInt32(src)` in `dst`, and to `done`; goes on if it takes more work.
    /// Below 2^63 the low half of the integer is the answer, and NaN gives 0.
    pub fn to_int32(&mut self, dst: Reg, src: Xmm, done: Label) {
        self.compared(false);
        self.word(0x9E78_0000 | src.d() << 5 | ADDR); // fcvtzs x16, d
        self.rrr(0x2A00_03E0, dst.x(), 0, ADDR); // mov w, w16
        // `V` if it saturated: x16 - 1 or x16 + 1 overflows.
        self.word(0xF100_0400 | ADDR << 5 | ZR); // cmp x16, #1
        self.word(0xBA41_0801 | VC << 12 | ADDR << 5); // ccmn x16, #1, #v, vc
        self.branch(VC, done);
    }

    /// `dst = src % divisor`, both 32 bits, not negative.
    pub fn rem_const(&mut self, dst: Reg, src: Reg, divisor: i32) {
        if divisor.count_ones() == 1 && divisor > 1 {
            let ones = divisor.trailing_zeros();
            // and w, w, #(divisor - 1)
            self.word(0x1200_0000 | (ones - 1) << 10 | src.x() << 5 | dst.x());
            return;
        }
        self.imm(OFF, divisor as u64);
        self.rrr(0x1AC0_0C00, ADDR, src.x(), OFF); // sdiv w16, src, w17
        // msub dst, w16, w17, src
        self.word(0x1B00_8000 | OFF << 16 | src.x() << 10 | ADDR << 5 | dst.x());
    }

    /// Loads a constant. Changes `Rax`.
    pub fn mov_x_f64(&mut self, dst: Xmm, value: f64) {
        let bits = value.to_bits();
        // ±(16..=31) / 16 * 2^(-3..=4) has a form of its own.
        let exponent = (bits >> 52 & 0x7ff) as i32 - 1023;
        if bits << 16 == 0 && (-3..=4).contains(&exponent) {
            let short = (bits >> 63) << 7 | ((exponent + 3) as u64 ^ 4) << 4 | (bits >> 48 & 15);
            self.word(0x1E60_1000 | (short as u32) << 13 | dst.d()); // fmov d, #
        } else if bits == 0 {
            self.xorpd(dst, dst);
        } else {
            self.imm(Reg::Rax.x(), bits);
            self.movq_x_r(dst, Reg::Rax);
        }
    }

    pub fn cvtsi2sd32(&mut self, dst: Xmm, src: Reg) {
        self.word(0x1E62_0000 | src.x() << 5 | dst.d());
    }

    pub fn cvtsi2sd64(&mut self, dst: Xmm, src: Reg) {
        self.word(0x9E62_0000 | src.x() << 5 | dst.d());
    }
}

#[cfg(test)]
mod tests {
    use super::{Asm, Cond, Reg, Xmm};

    /// One of everything, with every addressing form.
    fn sample() -> alloc::vec::Vec<u8> {
        use Reg::*;
        let mut a = Asm::new();
        let top = a.label();
        a.bind(top);
        a.push(Rbp);
        a.push(R12);
        a.push(Rbx);
        a.mov_rr(Rbp, Rsp);
        a.sub_r_imm32(Rsp, 1576);
        a.mov_rr(Rbx, Rdi);
        a.mov_r_imm64(Rax, 0x1234_0000_ffff_0001);
        a.mov32_r_imm(Rsi, 0x8000_0000);
        a.mov_r_mem(R12, Rbx, 8);
        a.mov_r_mem(Rax, Rbp, -16);
        a.mov_r_mem(Rax, Rbp, -1568);
        a.mov_mem_r(Rbp, -24, Rax);
        a.mov_mem_imm32(Rbp, -32, -1);
        a.mov32_mem_r(R13, 4, Rcx);
        a.mov32_mem_imm(R13, 4, 7);
        a.mov32_r_mem(Rdx, R13, 4096);
        a.movzx8_r_mem(Rax, R13, 5);
        a.mov8_mem_r(R13, 5, Rax);
        a.mov8_mem_imm(R15, 3, 1);
        a.lea_r_mem(Rcx, Rbp, -16);
        a.lea_r_mem(Rcx, Rbp, -5000);
        a.mov_r_sib(Rax, R12, Rcx, 8, 0);
        a.mov_sib_r(R12, Rcx, 8, 16, Rax);
        a.mov8_sib_r(R13, Rcx, 1, 0, Rax);
        a.add_r_imm32(Rsi, 16);
        a.sub_r_imm32(Rcx, 1);
        a.add_r_imm32(Rsi, 100_000);
        a.sub_mem_imm32(Rbx, 40, 8);
        a.cmp8_mem_imm(Rbp, -8, 1);
        a.cmp_rr(Rax, Rcx);
        a.cmp32_r_imm(Rax, 6);
        a.cmp32_r_imm(Rax, i32::MIN);
        a.test32_rr(Rax, Rax);
        a.test_rr(Rdx, Rdx);
        a.xor32_rr(Rax, Rcx);
        a.and32_rr(Rax, Rcx);
        a.or32_rr(Rax, Rcx);
        a.not32_r(Rax);
        a.shl32_cl(Rax);
        a.sar32_cl(Rax);
        a.shr32_cl(Rax);
        a.xor_r_imm32(Rax, 1);
        a.xor_rr(R8, R9);
        a.movsxd(Rax, Rcx);
        a.cdq();
        a.idiv32(Rcx);
        a.mul64(Rcx);
        a.imul32_r_r_imm32(Rdx, Rdx, 7);
        a.sub32_rr(R8, Rdx);
        a.movsd_x_mem(Xmm::Xmm0, R14, 8);
        a.movsd_mem_x(Rbp, -40, Xmm::Xmm1);
        a.movsd_xx(Xmm::Xmm8, Xmm::Xmm4);
        a.movq_x_r(Xmm::Xmm1, Rax);
        a.movq_r_x(Rdx, Xmm::Xmm0);
        a.addsd(Xmm::Xmm0, Xmm::Xmm1);
        a.subsd(Xmm::Xmm0, Xmm::Xmm1);
        a.mulsd(Xmm::Xmm0, Xmm::Xmm1);
        a.divsd(Xmm::Xmm0, Xmm::Xmm1);
        a.xorpd(Xmm::Xmm1, Xmm::Xmm1);
        a.cvttsd2si32(Rax, Xmm::Xmm0);
        a.cvtsi2sd32(Xmm::Xmm0, Rax);
        a.cvtsi2sd64(Xmm::Xmm0, Rax);
        a.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
        for cond in [
            Cond::A,
            Cond::Ae,
            Cond::B,
            Cond::Be,
            Cond::P,
            Cond::Np,
            Cond::E,
            Cond::Ne,
        ] {
            a.jcc(cond, top);
        }
        a.cmp_rr(Rax, Rcx);
        for cond in [Cond::E, Cond::Ne, Cond::L, Cond::Le, Cond::A, Cond::B] {
            a.jcc(cond, top);
        }
        a.jmp(top);
        a.call_r(Rax);
        a.jmp_r(Rsi);
        a.truncate32(Rcx, Xmm::Xmm9);
        let done = a.label();
        a.to_int32(Rcx, Xmm::Xmm1, done);
        a.bind(done);
        a.rem_const(R8, Rax, 1_000_003);
        a.rem_const(R8, Rax, 1024);
        for value in [1.0, -1.0, 0.125, 31.0, 0.0, -0.0, 0.1, 1e6] {
            a.mov_x_f64(Xmm::Xmm9, value);
        }
        for value in [
            0,
            1,
            u64::MAX,
            !5,
            5 << 32,
            i64::MIN as u64,
            0xffff_0000_1234_ffff,
        ] {
            a.mov_r_imm64(Rdx, value);
        }
        a.add_r_imm32(Rsi, -8192);
        a.cmp32_rr(Rcx, Rax);
        a.add_ptr(Rdx, Rsi);
        a.mov_r_ptr(Rcx, R8, 16);
        a.mov_ptr_r(R8, 24, Rcx);
        a.mov_r_address(Rcx, 0x0123_4567_89ab_cdef);
        for by in [1, 16, 32, 24] {
            a.scale32(Rcx, by);
            a.add_scaled(Rdx, Rcx, by);
        }
        a.cmp8_mem_imm(R8, 0, 0);
        a.jcc(Cond::Ne, top);
        // Pairs, and what is none.
        a.mov_mem_imm32(Rdi, 8, 0);
        a.mov_mem_imm32(Rdi, 16, 0);
        a.mov_mem_imm32(Rdi, 24, 0);
        a.mov_r_mem(Rcx, Rdi, -8);
        a.mov_r_mem(Rdx, Rdi, -16);
        a.mov_r_mem(Rdi, Rdi, 0);
        a.mov_r_mem(Rdx, Rdi, 8);
        a.movsd_x_mem(Xmm::Xmm0, Rsi, 0);
        a.movsd_x_mem(Xmm::Xmm1, Rsi, 8);
        a.movsd_mem_x(Rsi, 16, Xmm::Xmm8);
        a.movsd_mem_x(Rsi, 24, Xmm::Xmm1);
        a.mov_mem_r(Rsi, 32, Rax);
        a.test32_rr(Rax, Rax);
        a.jcc(Cond::E, top);
        a.jcc(Cond::L, top);
        a.test_rr(Rax, Rcx);
        a.jcc(Cond::Ne, top);
        a.cmp32_r_imm(Rcx, 0);
        a.jcc(Cond::Ne, top);
        a.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
        a.jcc(Cond::P, top);
        a.jcc(Cond::Ne, top);
        a.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
        a.jcc(Cond::P, done);
        a.jcc(Cond::E, top);
        a.mov8_mem_imm(R15, 3, 0);
        a.mov32_mem_imm(R15, 4, 0);
        a.mov_mem_imm32(R15, 8, 3);
        a.mov_rr(Rsp, Rbp);
        a.pop(Rbx);
        a.pop(R12);
        a.pop(Rbp);
        a.ret();
        a.finish().expect("everything encodes")
    }

    /// Running the code takes an AArch64 machine: `tests/suite.sh` does that.
    #[test]
    fn every_form_encodes() {
        extern crate std;
        let code = sample();
        assert_eq!(code.len() % 4, 0);
        // For `llvm-objdump`, as `.inst` lines of an assembly file.
        if let Ok(path) = std::env::var("IRON_A64_DUMP") {
            let words = code
                .chunks(4)
                .map(|w| u32::from_le_bytes(w.try_into().unwrap()));
            let text: std::vec::Vec<_> = words.map(|w| std::format!(".inst {w:#010x}")).collect();
            std::fs::write(path, text.join("\n") + "\n").unwrap();
        }
    }

    /// Follows the branch at `at`, and the ones it leads to.
    fn follow(code: &[u8], mut at: usize) -> usize {
        loop {
            let word = u32::from_le_bytes(code[at..at + 4].try_into().unwrap());
            let (bits, shift) = match word >> 24 {
                0x54 | 0x34 | 0x35 | 0xb4 | 0xb5 => (19, 5),
                0x14..=0x17 => (26, 0),
                _ => return at,
            };
            let field = (word >> shift << (32 - bits)) as i32 >> (32 - bits);
            at = at.checked_add_signed(field as isize * 4).unwrap();
        }
    }

    #[test]
    fn conditional_branches_reach_any_distance() {
        let mut a = Asm::new();
        let (start, end) = (a.label(), a.label());
        a.bind(start);
        a.ret();
        let mut forward = alloc::vec::Vec::new();
        for i in 0..2000 {
            a.test_rr(Reg::Rax, Reg::Rax);
            forward.push(a.offset() - 4);
            a.jcc(Cond::E, end);
            let next = a.label();
            a.jmp(next);
            for _ in 0..300 {
                a.mov_rr(Reg::Rax, Reg::Rcx);
            }
            a.bind(next);
            if i % 500 == 499 {
                a.cmp_rr(Reg::Rax, Reg::Rcx);
                a.jcc(Cond::Ne, start);
            }
        }
        a.bind(end);
        let last = a.offset();
        a.ret();
        a.cmp_rr(Reg::Rax, Reg::Rcx);
        let back = a.offset();
        a.jcc(Cond::L, start);
        a.ret();
        let code = a.finish().expect("in reach");
        assert!(last > 2 << 20);
        for at in forward {
            assert_eq!(follow(&code, at), last);
        }
        // The opposite condition jumps over the long branch.
        assert_eq!(code[back], 0x4a);
        assert_eq!(follow(&code, back), back + 8);
        assert_eq!(follow(&code, back + 4), 0);
    }

    #[test]
    fn a_compare_that_is_gone_is_not_branched_on() {
        let mut a = Asm::new();
        let label = a.label();
        a.bind(label);
        a.test_rr(Reg::Rax, Reg::Rax);
        a.jcc(Cond::E, label);
        a.mov_rr(Reg::Rcx, Reg::Rax);
        a.jcc(Cond::L, label);
        assert!(a.finish().is_none());
    }
}
