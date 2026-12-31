//! Minimal x86-64 + SSE2 machine code assembler written from scratch.
//!
//! Covers the exact subset needed by the `iron-js` baseline JIT: 64-bit and
//! 32-bit GPR operations, SSE2 scalar `f64` arithmetic and comparisons,
//! `[base + disp]` and `[base + index*scale + disp]` addressing, indirect
//! calls, and rel32 label patching.

use alloc::vec::Vec;

/// x86-64 general-purpose registers (low 3 bits = encoding, bit 3 = REX bit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub enum Reg {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    Rbx = 3,
    Rsp = 4,
    Rbp = 5,
    Rsi = 6,
    Rdi = 7,
    R8 = 8,
    R9 = 9,
    R10 = 10,
    R11 = 11,
    R12 = 12,
    R13 = 13,
    R14 = 14,
    R15 = 15,
}

impl Reg {
    #[inline(always)]
    const fn low(self) -> u8 {
        (self as u8) & 7
    }

    #[inline(always)]
    const fn hi(self) -> u8 {
        (self as u8) >> 3
    }
}

/// SSE2 scalar/vector registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub enum Xmm {
    Xmm0 = 0,
    Xmm1 = 1,
    Xmm2 = 2,
    Xmm3 = 3,
    Xmm4 = 4,
    Xmm5 = 5,
    Xmm6 = 6,
    Xmm7 = 7,
    Xmm8 = 8,
    Xmm9 = 9,
    Xmm10 = 10,
    Xmm11 = 11,
    Xmm12 = 12,
    Xmm13 = 13,
    Xmm14 = 14,
    Xmm15 = 15,
}

impl Xmm {
    #[inline(always)]
    const fn low(self) -> u8 {
        (self as u8) & 7
    }

    #[inline(always)]
    const fn hi(self) -> u8 {
        (self as u8) >> 3
    }
}

/// Registers that cache the first slots of the stack.
pub const SLOT_CACHE: &[Xmm] = &[Xmm::Xmm4, Xmm::Xmm5, Xmm::Xmm6, Xmm::Xmm7];
/// Registers that cache variables.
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

/// x86-64 condition codes (`0F 8x` rel32 conditional jumps).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub enum Cond {
    B = 0x2,  // below (CF=1)
    Ae = 0x3, // above or equal (CF=0)
    E = 0x4,  // equal (ZF=1)
    Ne = 0x5, // not equal (ZF=0)
    Be = 0x6, // below or equal (CF=1 or ZF=1)
    A = 0x7,  // above (CF=0 and ZF=0)
    P = 0xA,  // parity / unordered (PF=1)
    Np = 0xB, // not parity / ordered (PF=0)
    L = 0xC,  // signed less
    Ge = 0xD, // signed greater or equal
    Le = 0xE, // signed less or equal
    G = 0xF,  // signed greater
}

/// Forward or backward jump target inside an [`Asm`] stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(usize);

struct Fixup {
    /// Byte offset of the 4-byte little-endian `rel32` field.
    at: usize,
    label: Label,
}

pub struct Asm {
    code: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<Fixup>,
}

#[allow(dead_code)]
impl Asm {
    pub fn new() -> Asm {
        Asm {
            code: Vec::with_capacity(512),
            labels: Vec::new(),
            fixups: Vec::new(),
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

    /// Resolves all label fixups and returns the finished machine code.
    pub fn finish(mut self) -> Option<Vec<u8>> {
        for fix in self.fixups {
            let target = self.labels[fix.label.0]?;
            let next = fix.at + 4;
            let rel = i32::try_from(target as isize - next as isize).ok()?;
            self.code[fix.at..fix.at + 4].copy_from_slice(&rel.to_le_bytes());
        }
        Some(self.code)
    }

    #[inline(always)]
    fn byte(&mut self, b: u8) {
        self.code.push(b);
    }

    #[inline(always)]
    fn i32(&mut self, v: i32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    #[inline(always)]
    fn u32(&mut self, v: u32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    #[inline(always)]
    fn u64(&mut self, v: u64) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    #[inline(always)]
    fn rex(&mut self, w: u8, r: u8, x: u8, b: u8) {
        let v = 0x40 | (w << 3) | (r << 2) | (x << 1) | b;
        if v != 0x40 {
            self.byte(v);
        }
    }

    #[inline(always)]
    fn modrm(&mut self, m: u8, reg: u8, rm: u8) {
        self.byte((m << 6) | ((reg & 7) << 3) | (rm & 7));
    }

    /// Encodes `[base + disp]` with `reg_field` in the ModRM `reg` bits.
    fn modrm_mem(&mut self, reg_field: u8, base: Reg, disp: i32) {
        let rm = base.low();
        let needs_sib = rm == 4; // RSP / R12
        let force_disp = rm == 5; // RBP / R13 cannot use mod=00 without disp
        if disp == 0 && !force_disp {
            self.modrm(0, reg_field, rm);
            if needs_sib {
                self.byte(0x24); // scale=1, index=none(4), base=4
            }
        } else if (-128..=127).contains(&disp) {
            self.modrm(1, reg_field, rm);
            if needs_sib {
                self.byte(0x24);
            }
            self.byte(disp as i8 as u8);
        } else {
            self.modrm(2, reg_field, rm);
            if needs_sib {
                self.byte(0x24);
            }
            self.i32(disp);
        }
    }

    /// Encodes `[base + index * scale + disp]` (`scale` in {1, 2, 4, 8}; `index != RSP`).
    fn modrm_sib(&mut self, reg_field: u8, base: Reg, index: Reg, scale: u8, disp: i32) {
        debug_assert_ne!(index, Reg::Rsp);
        let ss = match scale {
            1 => 0,
            2 => 1,
            4 => 2,
            8 => 3,
            _ => unreachable!(),
        };
        let sib = (ss << 6) | (index.low() << 3) | base.low();
        let force_disp = base.low() == 5;
        if disp == 0 && !force_disp {
            self.modrm(0, reg_field, 4);
            self.byte(sib);
        } else if (-128..=127).contains(&disp) {
            self.modrm(1, reg_field, 4);
            self.byte(sib);
            self.byte(disp as i8 as u8);
        } else {
            self.modrm(2, reg_field, 4);
            self.byte(sib);
            self.i32(disp);
        }
    }

    // ------------------------------------------------------------- stack / flow

    pub fn push(&mut self, r: Reg) {
        self.rex(0, 0, 0, r.hi());
        self.byte(0x50 + r.low());
    }

    pub fn pop(&mut self, r: Reg) {
        self.rex(0, 0, 0, r.hi());
        self.byte(0x58 + r.low());
    }

    pub fn ret(&mut self) {
        self.byte(0xc3);
    }

    pub fn jmp(&mut self, label: Label) {
        self.byte(0xe9);
        let at = self.code.len();
        self.i32(0);
        self.fixups.push(Fixup { at, label });
    }

    pub fn jcc(&mut self, cond: Cond, label: Label) {
        self.byte(0x0f);
        self.byte(0x80 | (cond as u8));
        let at = self.code.len();
        self.i32(0);
        self.fixups.push(Fixup { at, label });
    }

    /// `call reg` (indirect 64-bit call).
    pub fn call_r(&mut self, r: Reg) {
        self.rex(0, 0, 0, r.hi());
        self.byte(0xff);
        self.modrm(3, 2, r.low());
    }

    /// `jmp reg` (indirect 64-bit jump).
    pub fn jmp_r(&mut self, r: Reg) {
        self.rex(0, 0, 0, r.hi());
        self.byte(0xff);
        self.modrm(3, 4, r.low());
    }

    // --------------------------------------------------------------- moves

    /// `mov dst, src` (64-bit)
    pub fn mov_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(1, src.hi(), 0, dst.hi());
        self.byte(0x89);
        self.modrm(3, src.low(), dst.low());
    }

    /// `mov dst, imm64`
    pub fn mov_r_imm64(&mut self, dst: Reg, imm: u64) {
        self.rex(1, 0, 0, dst.hi());
        self.byte(0xb8 + dst.low());
        self.u64(imm);
    }

    /// `mov dst32, imm32` (zero-extends into 64-bit `dst`)
    pub fn mov32_r_imm(&mut self, dst: Reg, imm: u32) {
        self.rex(0, 0, 0, dst.hi());
        self.byte(0xb8 + dst.low());
        self.u32(imm);
    }

    /// `mov dst, [base + disp]` (64-bit)
    pub fn mov_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(1, dst.hi(), 0, base.hi());
        self.byte(0x8b);
        self.modrm_mem(dst.low(), base, disp);
    }

    /// Loads a pointer, whatever its size; `mov_r_mem` loads eight bytes.
    pub fn mov_r_ptr(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.mov_r_mem(dst, base, disp);
    }

    /// `mov [base + disp], src` (64-bit)
    pub fn mov_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(1, src.hi(), 0, base.hi());
        self.byte(0x89);
        self.modrm_mem(src.low(), base, disp);
    }

    /// `mov qword ptr [base + disp], sign_ext(imm32)`
    pub fn mov_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        self.rex(1, 0, 0, base.hi());
        self.byte(0xc7);
        self.modrm_mem(0, base, disp);
        self.i32(imm);
    }

    /// `mov dword ptr [base + disp], src32`
    pub fn mov32_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(0, src.hi(), 0, base.hi());
        self.byte(0x89);
        self.modrm_mem(src.low(), base, disp);
    }

    /// `mov dword ptr [base + disp], imm32`
    pub fn mov32_mem_imm(&mut self, base: Reg, disp: i32, imm: u32) {
        self.rex(0, 0, 0, base.hi());
        self.byte(0xc7);
        self.modrm_mem(0, base, disp);
        self.u32(imm);
    }

    /// `mov dst32, [base + disp]` (zero-extends to 64-bit)
    pub fn mov32_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(0, dst.hi(), 0, base.hi());
        self.byte(0x8b);
        self.modrm_mem(dst.low(), base, disp);
    }

    /// `movzx dst32, byte ptr [base + disp]`
    pub fn movzx8_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(0, dst.hi(), 0, base.hi());
        self.byte(0x0f);
        self.byte(0xb6);
        self.modrm_mem(dst.low(), base, disp);
    }

    /// `mov byte ptr [base + disp], src8`
    pub fn mov8_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        // Need REX prefix if src is RSP/RBP/RSI/RDI (4..7) to address low byte (spl/bpl/sil/dil)
        let force_rex = (src as u8) >= 4;
        if force_rex || base.hi() != 0 || src.hi() != 0 {
            self.byte(0x40 | (src.hi() << 2) | base.hi());
        }
        self.byte(0x88);
        self.modrm_mem(src.low(), base, disp);
    }

    /// `mov byte ptr [base + disp], imm8`
    pub fn mov8_mem_imm(&mut self, base: Reg, disp: i32, imm: u8) {
        self.rex(0, 0, 0, base.hi());
        self.byte(0xc6);
        self.modrm_mem(0, base, disp);
        self.byte(imm);
    }

    /// `lea dst, [base + disp]`
    pub fn lea_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(1, dst.hi(), 0, base.hi());
        self.byte(0x8d);
        self.modrm_mem(dst.low(), base, disp);
    }

    /// `mov dst, [base + index*scale + disp]` (64-bit)
    pub fn mov_r_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(1, dst.hi(), index.hi(), base.hi());
        self.byte(0x8b);
        self.modrm_sib(dst.low(), base, index, scale, disp);
    }

    /// `mov [base + index*scale + disp], src` (64-bit)
    pub fn mov_sib_r(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.rex(1, src.hi(), index.hi(), base.hi());
        self.byte(0x89);
        self.modrm_sib(src.low(), base, index, scale, disp);
    }

    /// `mov byte ptr [base + index*scale + disp], src8`
    pub fn mov8_sib_r(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        let force_rex = (src as u8) >= 4;
        if force_rex || src.hi() != 0 || index.hi() != 0 || base.hi() != 0 {
            self.byte(0x40 | (src.hi() << 2) | (index.hi() << 1) | base.hi());
        }
        self.byte(0x88);
        self.modrm_sib(src.low(), base, index, scale, disp);
    }

    // --------------------------------------------------------- integer ALU

    /// `add dst, imm32` (64-bit)
    pub fn add_r_imm32(&mut self, dst: Reg, imm: i32) {
        self.rex(1, 0, 0, dst.hi());
        if (-128..=127).contains(&imm) {
            self.byte(0x83);
            self.modrm(3, 0, dst.low());
            self.byte(imm as i8 as u8);
        } else {
            self.byte(0x81);
            self.modrm(3, 0, dst.low());
            self.i32(imm);
        }
    }

    /// `sub dst, imm32` (64-bit)
    pub fn sub_r_imm32(&mut self, dst: Reg, imm: i32) {
        self.rex(1, 0, 0, dst.hi());
        if (-128..=127).contains(&imm) {
            self.byte(0x83);
            self.modrm(3, 5, dst.low());
            self.byte(imm as i8 as u8);
        } else {
            self.byte(0x81);
            self.modrm(3, 5, dst.low());
            self.i32(imm);
        }
    }

    /// `sub qword ptr [base + disp], imm32` (sets SF/ZF/OF for `jle`)
    pub fn sub_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        self.rex(1, 0, 0, base.hi());
        if (-128..=127).contains(&imm) {
            self.byte(0x83);
            self.modrm_mem(5, base, disp);
            self.byte(imm as i8 as u8);
        } else {
            self.byte(0x81);
            self.modrm_mem(5, base, disp);
            self.i32(imm);
        }
    }

    /// `cmp byte ptr [base + disp], imm8`
    pub fn cmp8_mem_imm(&mut self, base: Reg, disp: i32, imm: u8) {
        self.rex(0, 0, 0, base.hi());
        self.byte(0x80);
        self.modrm_mem(7, base, disp);
        self.byte(imm);
    }

    /// `cmp r64, r64`
    pub fn cmp_rr(&mut self, a: Reg, b: Reg) {
        self.rex(1, b.hi(), 0, a.hi());
        self.byte(0x39);
        self.modrm(3, b.low(), a.low());
    }

    /// `cmp a32, b32`
    pub fn cmp32_rr(&mut self, a: Reg, b: Reg) {
        self.rex(0, b.hi(), 0, a.hi());
        self.byte(0x39);
        self.modrm(3, b.low(), a.low());
    }

    /// Adds two addresses or lengths of the machine's size.
    pub fn add_ptr(&mut self, dst: Reg, src: Reg) {
        self.rex(1, src.hi(), 0, dst.hi());
        self.byte(0x01);
        self.modrm(3, src.low(), dst.low());
    }

    /// Loads an address: less than `mov_r_mem` where those have 32 bits.
    pub fn mov_r_ptr(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.mov_r_mem(dst, base, disp);
    }

    /// An address known now.
    pub fn mov_r_address(&mut self, dst: Reg, address: usize) {
        self.mov_r_imm64(dst, address as u64);
    }

    /// `dst32 * by`, a size: what is above 32 bits ends up clear.
    pub fn scale32(&mut self, dst: Reg, by: u32) {
        if by.is_power_of_two() {
            self.rex(0, 0, 0, dst.hi());
            self.byte(0xc1);
            self.modrm(3, 4, dst.low());
            self.byte(by.trailing_zeros() as u8);
        } else {
            self.imul32_r_r_imm32(dst, dst, by as i32);
        }
    }

    /// `cmp r32, imm32`
    pub fn cmp32_r_imm(&mut self, r: Reg, imm: i32) {
        self.rex(0, 0, 0, r.hi());
        if (-128..=127).contains(&imm) {
            self.byte(0x83);
            self.modrm(3, 7, r.low());
            self.byte(imm as i8 as u8);
        } else {
            self.byte(0x81);
            self.modrm(3, 7, r.low());
            self.i32(imm);
        }
    }

    /// `test r32, r32`
    pub fn test32_rr(&mut self, a: Reg, b: Reg) {
        self.rex(0, b.hi(), 0, a.hi());
        self.byte(0x85);
        self.modrm(3, b.low(), a.low());
    }

    /// `test r64, r64`
    pub fn test_rr(&mut self, a: Reg, b: Reg) {
        self.rex(1, b.hi(), 0, a.hi());
        self.byte(0x85);
        self.modrm(3, b.low(), a.low());
    }

    /// `xor dst32, src32`
    pub fn xor32_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(0, src.hi(), 0, dst.hi());
        self.byte(0x31);
        self.modrm(3, src.low(), dst.low());
    }

    /// `and dst32, src32`
    pub fn and32_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(0, src.hi(), 0, dst.hi());
        self.byte(0x21);
        self.modrm(3, src.low(), dst.low());
    }

    /// `or dst32, src32`
    pub fn or32_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(0, src.hi(), 0, dst.hi());
        self.byte(0x09);
        self.modrm(3, src.low(), dst.low());
    }

    /// `not dst32`
    pub fn not32_r(&mut self, dst: Reg) {
        self.rex(0, 0, 0, dst.hi());
        self.byte(0xf7);
        self.modrm(3, 2, dst.low());
    }

    /// `shl dst32, cl`
    pub fn shl32_cl(&mut self, dst: Reg) {
        self.rex(0, 0, 0, dst.hi());
        self.byte(0xd3);
        self.modrm(3, 4, dst.low());
    }

    /// `sar dst32, cl`
    pub fn sar32_cl(&mut self, dst: Reg) {
        self.rex(0, 0, 0, dst.hi());
        self.byte(0xd3);
        self.modrm(3, 7, dst.low());
    }

    /// `shr dst32, cl`
    pub fn shr32_cl(&mut self, dst: Reg) {
        self.rex(0, 0, 0, dst.hi());
        self.byte(0xd3);
        self.modrm(3, 5, dst.low());
    }

    /// `xor r64, imm32` (sign-extended; e.g. `xor rax, 1` to flip bool)
    pub fn xor_r_imm32(&mut self, dst: Reg, imm: i32) {
        self.rex(1, 0, 0, dst.hi());
        if (-128..=127).contains(&imm) {
            self.byte(0x83);
            self.modrm(3, 6, dst.low());
            self.byte(imm as i8 as u8);
        } else {
            self.byte(0x81);
            self.modrm(3, 6, dst.low());
            self.i32(imm);
        }
    }

    /// `xor dst64, src64`
    pub fn xor_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(1, src.hi(), 0, dst.hi());
        self.byte(0x31);
        self.modrm(3, src.low(), dst.low());
    }

    /// `movsxd dst64, src32`
    pub fn movsxd(&mut self, dst: Reg, src: Reg) {
        self.rex(1, dst.hi(), 0, src.hi());
        self.byte(0x63);
        self.modrm(3, dst.low(), src.low());
    }

    /// `cdq`: sign-extends `eax` into `edx:eax` before 32-bit `idiv`.
    pub fn cdq(&mut self) {
        self.byte(0x99);
    }

    /// `idiv src32`: signed divide `edx:eax` by `src32` -> quotient in `eax`, remainder in `edx`.
    pub fn idiv32(&mut self, src: Reg) {
        self.rex(0, 0, 0, src.hi());
        self.byte(0xf7);
        self.modrm(3, 7, src.low());
    }

    /// `mul src64`: unsigned multiply `rdx:rax = rax * src64`.
    pub fn mul64(&mut self, src: Reg) {
        self.rex(1, 0, 0, src.hi());
        self.byte(0xf7);
        self.modrm(3, 4, src.low());
    }

    /// `imul dst32, src32, imm32` (32-bit signed multiply by immediate).
    pub fn imul32_r_r_imm32(&mut self, dst: Reg, src: Reg, imm: i32) {
        self.rex(0, dst.hi(), 0, src.hi());
        if (-128..=127).contains(&imm) {
            self.byte(0x6b);
            self.modrm(3, dst.low(), src.low());
            self.byte(imm as i8 as u8);
        } else {
            self.byte(0x69);
            self.modrm(3, dst.low(), src.low());
            self.i32(imm);
        }
    }

    /// `sub dst32, src32` (32-bit subtract, zero-extends result into `dst64`).
    pub fn sub32_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(0, src.hi(), 0, dst.hi());
        self.byte(0x29);
        self.modrm(3, src.low(), dst.low());
    }

    // ------------------------------------------------------------- SSE2 f64

    /// `movsd dst, [base + disp]`
    pub fn movsd_x_mem(&mut self, dst: Xmm, base: Reg, disp: i32) {
        self.byte(0xf2);
        self.rex(0, dst.hi(), 0, base.hi());
        self.byte(0x0f);
        self.byte(0x10);
        self.modrm_mem(dst.low(), base, disp);
    }

    /// `movsd [base + disp], src`
    pub fn movsd_mem_x(&mut self, base: Reg, disp: i32, src: Xmm) {
        self.byte(0xf2);
        self.rex(0, src.hi(), 0, base.hi());
        self.byte(0x0f);
        self.byte(0x11);
        self.modrm_mem(src.low(), base, disp);
    }

    /// `movsd dst, src`
    pub fn movsd_xx(&mut self, dst: Xmm, src: Xmm) {
        self.byte(0xf2);
        self.rex(0, dst.hi(), 0, src.hi());
        self.byte(0x0f);
        self.byte(0x10);
        self.modrm(3, dst.low(), src.low());
    }

    /// `movq xmm, gpr64`
    pub fn movq_x_r(&mut self, dst: Xmm, src: Reg) {
        self.byte(0x66);
        self.rex(1, dst.hi(), 0, src.hi());
        self.byte(0x0f);
        self.byte(0x6e);
        self.modrm(3, dst.low(), src.low());
    }

    /// `movq gpr64, xmm`
    pub fn movq_r_x(&mut self, dst: Reg, src: Xmm) {
        self.byte(0x66);
        self.rex(1, src.hi(), 0, dst.hi());
        self.byte(0x0f);
        self.byte(0x7e);
        self.modrm(3, src.low(), dst.low());
    }

    fn sse2_sd(&mut self, op: u8, dst: Xmm, src: Xmm) {
        self.byte(0xf2);
        self.rex(0, dst.hi(), 0, src.hi());
        self.byte(0x0f);
        self.byte(op);
        self.modrm(3, dst.low(), src.low());
    }

    pub fn addsd(&mut self, dst: Xmm, src: Xmm) {
        self.sse2_sd(0x58, dst, src);
    }

    pub fn subsd(&mut self, dst: Xmm, src: Xmm) {
        self.sse2_sd(0x5c, dst, src);
    }

    pub fn mulsd(&mut self, dst: Xmm, src: Xmm) {
        self.sse2_sd(0x59, dst, src);
    }

    pub fn divsd(&mut self, dst: Xmm, src: Xmm) {
        self.sse2_sd(0x5e, dst, src);
    }

    /// `ucomisd a, b`: sets ZF/PF/CF (NaN => ZF=1, PF=1, CF=1).
    pub fn ucomisd(&mut self, a: Xmm, b: Xmm) {
        self.byte(0x66);
        self.rex(0, a.hi(), 0, b.hi());
        self.byte(0x0f);
        self.byte(0x2e);
        self.modrm(3, a.low(), b.low());
    }

    /// `xorpd dst, src` (useful to zero an XMM register: `xorpd(x, x)`)
    pub fn xorpd(&mut self, dst: Xmm, src: Xmm) {
        self.byte(0x66);
        self.rex(0, dst.hi(), 0, src.hi());
        self.byte(0x0f);
        self.byte(0x57);
        self.modrm(3, dst.low(), src.low());
    }

    /// `cvttsd2si dst32, src` (truncates `f64` to signed `i32`; returns `0x8000_0000` on overflow/NaN).
    pub fn cvttsd2si32(&mut self, dst: Reg, src: Xmm) {
        self.byte(0xf2);
        self.rex(0, dst.hi(), 0, src.hi());
        self.byte(0x0f);
        self.byte(0x2c);
        self.modrm(3, dst.low(), src.low());
    }

    /// `cvtsi2sd dst, src32` (signed `i32` -> `f64`).
    pub fn cvtsi2sd32(&mut self, dst: Xmm, src: Reg) {
        self.byte(0xf2);
        self.rex(0, dst.hi(), 0, src.hi());
        self.byte(0x0f);
        self.byte(0x2a);
        self.modrm(3, dst.low(), src.low());
    }

    /// `cvtsi2sd dst, src64` (signed `i64` -> `f64`, used for `u32` zero-extended in `src64`).
    pub fn cvtsi2sd64(&mut self, dst: Xmm, src: Reg) {
        self.byte(0xf2);
        self.rex(1, dst.hi(), 0, src.hi());
        self.byte(0x0f);
        self.byte(0x2a);
        self.modrm(3, dst.low(), src.low());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jit::mem::CodeBuf;

    #[test]
    fn encodes_and_runs_sse2_loop() {
        // extern "C" fn(n: i64) -> f64: computes sum of 0..n as f64.
        let mut a = Asm::new();
        a.xorpd(Xmm::Xmm0, Xmm::Xmm0); // sum = 0.0
        a.xor32_rr(Reg::Rcx, Reg::Rcx); // i = 0
        let top = a.label();
        let done = a.label();
        a.bind(top);
        a.cmp_rr(Reg::Rcx, Reg::Rdi);
        a.jcc(Cond::Ge, done);
        a.cvtsi2sd64(Xmm::Xmm1, Reg::Rcx);
        a.addsd(Xmm::Xmm0, Xmm::Xmm1);
        a.add_r_imm32(Reg::Rcx, 1);
        a.jmp(top);
        a.bind(done);
        a.ret();

        let bytes = a.finish().unwrap();
        let buf = CodeBuf::from_bytes(&bytes).unwrap();
        let f: extern "C" fn(i64) -> f64 = unsafe { core::mem::transmute(buf.entry(0)) };
        assert_eq!(f(100), 4950.0);
        assert_eq!(f(10_000), 49_995_000.0);
    }

    #[test]
    fn mul64_const_mod_matches_exact_rem() {
        for d in [2i32, 3, 7, 10, 1000003, i32::MAX] {
            let m = (((1u128 << 64) + (d as u128 - 1)) / (d as u128)) as u64;
            let mut a = Asm::new();
            // extern "C" fn(x: u32) -> u32
            a.mov_rr(Reg::Rax, Reg::Rdi);
            a.mov_rr(Reg::R8, Reg::Rax);
            a.mov_r_imm64(Reg::Rcx, m);
            a.mul64(Reg::Rcx);
            a.imul32_r_r_imm32(Reg::Rdx, Reg::Rdx, d);
            a.sub32_rr(Reg::R8, Reg::Rdx);
            a.mov_rr(Reg::Rax, Reg::R8);
            a.ret();
            let bytes = a.finish().unwrap();
            let buf = CodeBuf::from_bytes(&bytes).unwrap();
            let f: extern "C" fn(u32) -> u32 = unsafe { core::mem::transmute(buf.entry(0)) };
            for x in [
                0u32,
                1,
                2,
                (d - 1) as u32,
                d as u32,
                (d as u32).saturating_add(1),
                1_000_000_000,
                i32::MAX as u32,
            ] {
                assert_eq!(f(x), x % (d as u32), "x={x}, d={d}");
            }
        }
    }
}
