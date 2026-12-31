//! AArch64 back end of the baseline JIT, written from scratch.
//!
//! The shared compiler (`compile.rs`) is written against the API of the x86-64
//! [`Asm`] in `asm.rs`. This module offers the same methods and emits A64 with
//! the same meaning, so register names and condition codes are the x86 ones:
//! flags follow the last compare, `ucomisd` is unordered on NaN, and
//! `cvttsd2si32` answers `i32::MIN` for what does not fit.
//!
//! `x15`-`x17` are scratch registers of this module. Anything it cannot encode
//! makes [`Asm::finish`] return `None`, which leaves the code interpreted.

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

pub struct Asm {
    code: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<Fixup>,
    /// The flags come from a floating point compare.
    float: bool,
    /// Something could not be encoded.
    failed: bool,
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

    /// Loads an integer constant with `MOVZ`/`MOVK`.
    fn imm(&mut self, rd: u32, value: u64) {
        self.word(0xD280_0000 | ((value & 0xffff) as u32) << 5 | rd);
        for half in 1..4u32 {
            let bits = (value >> (16 * half) & 0xffff) as u32;
            if bits != 0 {
                self.word(0xF280_0000 | half << 21 | bits << 5 | rd);
            }
        }
    }

    /// A load or store of `[x(base) + disp]`; `op` is the unscaled form.
    fn mem(&mut self, op: u32, rt: u32, base: u32, disp: i32) {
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
    }

    /// `rd = rn + value`, setting the flags when `flags` (never with `SP`).
    fn add(&mut self, rd: u32, rn: u32, value: i32, flags: bool) {
        let magnitude = value.unsigned_abs();
        if magnitude < 4096 {
            let mut op = if value < 0 { 0xD100_0000 } else { 0x9100_0000 };
            if flags {
                op |= 0x2000_0000;
            }
            self.word(op | magnitude << 10 | rn << 5 | rd);
        } else if rd == ZR || rn == ZR {
            // Register 31 means zero, not `SP`, in the register form.
            self.failed = true;
        } else {
            self.imm(OFF, value as i64 as u64);
            let op = if flags { 0xAB00_0000 } else { 0x8B00_0000 };
            self.rrr(op, rd, rn, OFF);
        }
    }

    /// `x(base) + x(index) * scale` into `ADDR`.
    fn index(&mut self, base: Reg, index: Reg, scale: u8) {
        if !matches!(scale, 1 | 2 | 4 | 8) {
            self.failed = true;
        }
        let shift = scale.trailing_zeros();
        self.word(0x8B00_0000 | index.x() << 16 | shift << 10 | base.x() << 5 | ADDR);
    }

    // ------------------------------------------------------------- stack / flow

    /// The first push is the frame pointer, which here saves `LR` with it.
    pub fn push(&mut self, r: Reg) {
        match r {
            Reg::Rbp => self.word(0xA9BF_7BFD),  // stp x29, x30, [sp, #-16]!
            _ => self.word(0xF81F_0FE0 | r.x()), // str xr, [sp, #-16]!
        }
    }

    pub fn pop(&mut self, r: Reg) {
        match r {
            Reg::Rbp => self.word(0xA8C1_7BFD),  // ldp x29, x30, [sp], #16
            _ => self.word(0xF841_07E0 | r.x()), // ldr xr, [sp], #16
        }
    }

    pub fn ret(&mut self) {
        self.word(0xD65F_03C0);
    }

    pub fn jmp(&mut self, label: Label) {
        self.fixups.push(Fixup {
            at: self.code.len(),
            label,
            conditional: false,
        });
        self.word(0x1400_0000);
    }

    fn branch(&mut self, cond: u32, label: Label) {
        self.fixups.push(Fixup {
            at: self.code.len(),
            label,
            conditional: true,
        });
        self.word(0x5400_0000 | cond);
    }

    pub fn jcc(&mut self, cond: Cond, label: Label) {
        if self.float {
            // After `FCMP`, unordered is `C` and `V`.
            match cond {
                Cond::A => self.branch(GT, label),
                Cond::Ae => self.branch(GE, label),
                Cond::B => self.branch(LT, label),
                Cond::Be => self.branch(LE, label),
                Cond::P => self.branch(VS, label),
                Cond::Np => self.branch(VC, label),
                // x86 counts unordered as equal.
                Cond::E => {
                    self.branch(EQ, label);
                    self.branch(VS, label);
                }
                Cond::Ne => {
                    self.word(0x5400_0000 | 2 << 5 | VS); // skip the next one
                    self.branch(NE, label);
                }
                Cond::L | Cond::Ge | Cond::Le | Cond::G => self.failed = true,
            }
            return;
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

    /// Loads a pointer, whatever its size; `mov_r_mem` loads eight bytes.
    pub fn mov_r_ptr(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.mov_r_mem(dst, base, disp);
    }

    pub fn mov_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.mem(STR_X, src.x(), base.x(), disp);
    }

    pub fn mov_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        self.imm(VAL, imm as i64 as u64);
        self.mem(STR_X, VAL, base.x(), disp);
    }

    pub fn mov32_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.mem(STR_W, src.x(), base.x(), disp);
    }

    pub fn mov32_mem_imm(&mut self, base: Reg, disp: i32, imm: u32) {
        self.imm(VAL, u64::from(imm));
        self.mem(STR_W, VAL, base.x(), disp);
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
        self.imm(VAL, u64::from(imm));
        self.mem(STR_B, VAL, base.x(), disp);
    }

    pub fn lea_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.add(dst.x(), base.x(), disp, false);
    }

    pub fn mov_r_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.index(base, index, scale);
        self.mem(LDR_X, dst.x(), ADDR, disp);
    }

    pub fn mov_sib_r(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.index(base, index, scale);
        self.mem(STR_X, src.x(), ADDR, disp);
    }

    pub fn mov8_sib_r(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.index(base, index, scale);
        self.mem(STR_B, src.x(), ADDR, disp);
    }

    // --------------------------------------------------------- integer ALU

    pub fn add_r_imm32(&mut self, dst: Reg, imm: i32) {
        self.float = false;
        self.add(dst.x(), dst.x(), imm, true);
    }

    pub fn sub_r_imm32(&mut self, dst: Reg, imm: i32) {
        let Some(negated) = imm.checked_neg() else {
            self.failed = true;
            return;
        };
        if dst == Reg::Rsp {
            // `SP` stays 16-byte aligned.
            self.add(ZR, ZR, -((imm + 15) & !15), false);
        } else {
            self.float = false;
            self.add(dst.x(), dst.x(), negated, true);
        }
    }

    pub fn sub_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        let Some(negated) = imm.checked_neg() else {
            self.failed = true;
            return;
        };
        self.float = false;
        self.mem(LDR_X, VAL, base.x(), disp);
        self.add(VAL, VAL, negated, true);
        self.mem(STR_X, VAL, base.x(), disp);
    }

    pub fn cmp8_mem_imm(&mut self, base: Reg, disp: i32, imm: u8) {
        self.float = false;
        self.mem(LDR_B, VAL, base.x(), disp);
        // subs wzr, w15, #imm
        self.word(0x7100_0000 | u32::from(imm) << 10 | VAL << 5 | ZR);
    }

    pub fn cmp_rr(&mut self, a: Reg, b: Reg) {
        self.float = false;
        self.rrr(0xEB00_0000, ZR, a.x(), b.x());
    }

    pub fn cmp32_rr(&mut self, a: Reg, b: Reg) {
        self.float = false;
        self.rrr(0x6B00_0000, ZR, a.x(), b.x());
    }

    pub fn add_ptr(&mut self, dst: Reg, src: Reg) {
        self.rrr(0x8B00_0000, dst.x(), dst.x(), src.x());
    }

    pub fn mov_r_ptr(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.mov_r_mem(dst, base, disp);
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
        self.float = false;
        if (0..4096).contains(&imm) {
            self.word(0x7100_0000 | (imm as u32) << 10 | r.x() << 5 | ZR);
        } else {
            self.imm(OFF, u64::from(imm as u32));
            self.rrr(0x6B00_0000, ZR, r.x(), OFF);
        }
    }

    pub fn test32_rr(&mut self, a: Reg, b: Reg) {
        self.float = false;
        self.rrr(0x6A00_0000, ZR, a.x(), b.x());
    }

    pub fn test_rr(&mut self, a: Reg, b: Reg) {
        self.float = false;
        self.rrr(0xEA00_0000, ZR, a.x(), b.x());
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

    /// `asr w2, w9, #31`
    pub fn cdq(&mut self) {
        self.word(0x131F_7C00 | Reg::Rax.x() << 5 | Reg::Rdx.x());
    }

    /// Divides `Rax` (which `cdq` sign-extended): quotient in `Rax`,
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
        self.float = false;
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
        self.float = true;
        self.rrr(0x1E60_2000, 0, a.d(), b.d()); // fcmp
    }

    pub fn xorpd(&mut self, dst: Xmm, src: Xmm) {
        self.rrr(0x2E20_1C00, dst.d(), dst.d(), src.d()); // eor v.8b
    }

    /// `FCVTZS` saturates and turns NaN into 0, x86 answers `i32::MIN` for
    /// both, and the compiler relies on it. Clobbers the flags.
    pub fn cvttsd2si32(&mut self, dst: Reg, src: Xmm) {
        self.float = false;
        self.word(0x9E78_0000 | src.d() << 5 | ADDR); // fcvtzs x16, d
        self.word(0x52B0_0000 | OFF); // mov w17, #0x8000_0000
        self.word(0xEB20_C000 | ADDR << 16 | ADDR << 5 | ZR); // cmp x16, w16, sxtw
        self.rrr(0x1A80_0000 | EQ << 12, ADDR, ADDR, OFF); // csel w16
        self.rrr(0x1E60_2000, 0, src.d(), src.d()); // fcmp d, d
        self.rrr(0x1A80_0000 | VS << 12, dst.x(), OFF, ADDR); // csel dst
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
        a.mov_rr(Rbp, Rsp);
        a.sub_r_imm32(Rsp, 1576);
        a.mov_rr(Rsp, Rbp);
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
        a.pop(R12);
        a.pop(Rbp);
        a.ret();
        a.finish().expect("everything encodes")
    }

    /// Running the code takes an AArch64 machine: `tests/qemu.sh` does that.
    #[test]
    fn every_form_encodes() {
        assert_eq!(sample().len() % 4, 0);
    }
}
