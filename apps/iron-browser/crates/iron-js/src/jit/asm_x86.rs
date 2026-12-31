//! x86-32 + SSE2 back end of the baseline JIT, written from scratch.
//!
//! The shared compiler (`compile.rs`) is written against the API of the x86-64
//! [`Asm`] in `asm.rs`: sixteen 64-bit registers. Here they are:
//!
//! - `RBP`, `RSP`, `RBX`, `R12`, `R13`: `ebp`, `esp`, `ebx`, `esi`, `edi`. They
//!   hold addresses, so 32 bits are all of them.
//! - `R14`, `R15`: a word each, where `ebp` points.
//! - `RAX`, `RCX`, `RDX`: `eax`, `ecx`, `edx` while they hold 32 bits.
//! - All of the scratch registers also have a home, eight bytes of the frame
//!   below what the compiler reserved.
//! - `xmm7` is this file's own; [`Asm::xmm`] says where the others are.
//!
//! What a scratch register holds is tracked ([`Val`]): an address or an integer
//! up to 32 bits is *narrow*, and its upper half reads as zero; sixty-four bits
//! copied from a value are *wide*, and stay in an XMM register or in the home,
//! since two 32-bit halves would be slow to read back as one number. Constants
//! and addresses in the frame are only written down when something needs them,
//! which for arguments is the call itself; a constant address is best left in
//! `RSI`, `RDI` or above, as it then costs nothing to read through.
//!
//! # Rules for the compiler
//!
//! - Load a pointer with `mov_r_ptr`. `mov_r_mem` reads eight bytes, a value.
//! - A helper takes its arguments from `RDI`, `RSI`, `RDX`, `RCX`, `R8`, up to
//!   the first one not set since the last call or label. cdecl puts them on the
//!   stack: a wide one as two words, a narrow one as one. So a `u64` parameter
//!   has to come from `mov_r_mem`, `mov_r_imm64` or `movq_r_x`, and any other
//!   from a 32-bit method, `mov_r_ptr`, `lea_r_mem` or `mov_rr` of an address.
//! - Compiled code is called the same way, with narrow arguments only: they are
//!   in the registers of the convention from `mov_rr(RBP, RSP)` on. A function
//!   that does not push `R14` finds it and `R15` in the frame of its caller,
//!   which has to be one that did, and may only read them.
//! - A result of a call is narrow, except to a `movq_x_r` or `mov_mem_r` of
//!   `RAX` that comes right after it.
//! - Across a label a register keeps its value only if it was narrow, or wide,
//!   on every way there; from `RSI` on, also only if it was not another constant.
//!   Nothing survives a `fresh_label`, which costs less.
//! - `add`, `sub`, `cmp` and `test` of a narrow register work on 32 bits.
//! - What cannot be encoded makes [`Asm::finish`] return `None`, and the code
//!   stays interpreted; the tests stop at it instead.
//!
//! # A new method
//!
//! 1. Get the sources: `base(r, disp)` is an address, `low(r)` a physical
//!    register with the low 32 bits,
//!    `xsrc(x)` an SSE operand, `xload(p, r)` puts 64 bits in an XMM register.
//! 2. Get the destination: `out(r)` or `xout(x)` is where to write it. For an
//!    operation that also reads its destination, `place(r)` comes first.
//! 3. Emit, with `mem` or `sib` for an address and `rr` between registers.
//! 4. Finish with `put(r, phys)` or `xput(x)`, then `done()`, which gives back
//!    the physical registers that were borrowed. If it sets flags that the
//!    compiler may test, set `self.flags`; otherwise they are lost.

use alloc::vec::Vec;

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

/// Registers that cache the first slots of the stack.
pub const SLOT_CACHE: &[Xmm] = &[Xmm::Xmm4, Xmm::Xmm5];
/// Registers that cache variables.
pub const REG_CACHE: &[Xmm] = &[Xmm::Xmm8, Xmm::Xmm9];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Cond {
    B = 0x2,
    Ae = 0x3,
    E = 0x4,
    Ne = 0x5,
    Be = 0x6,
    A = 0x7,
    P = 0xA,
    Np = 0xB,
    L = 0xC,
    Ge = 0xD,
    Le = 0xE,
    G = 0xF,
}

const EAX: u8 = 0;
const ECX: u8 = 1;
const EDX: u8 = 2;
const EBX: u8 = 3;
const ESP: u8 = 4;
const EBP: u8 = 5;
const ESI: u8 = 6;
const EDI: u8 = 7;
/// The XMM register that no other name stands for.
const XTMP: u8 = 7;

/// The scratch registers, in the order of their homes.
const SCRATCH: [Reg; 9] = [
    Reg::Rax,
    Reg::Rcx,
    Reg::Rdx,
    Reg::Rsi,
    Reg::Rdi,
    Reg::R8,
    Reg::R9,
    Reg::R10,
    Reg::R11,
];

/// In place of a register: the address is all in the displacement.
const NONE: u8 = 0xff;

// The frame below what the compiler reserved, as distances down from there.
const HOMES_AT: i32 = 16;
const XMMS_AT: i32 = 88;
const SAVED_AT: i32 = 108;
const XSAVED_AT: i32 = 128;
const XCONST_AT: i32 = 136;
/// All of that, and the arguments of calls: at most five of two words.
const EXTRA: i32 = 144 + 48;

/// What a scratch register holds.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Val {
    /// Nothing that may be read.
    Dead,
    /// 32 bits, in its own physical register or else in the home.
    Low,
    /// 64 bits in the home.
    Wide,
    /// 64 bits in a physical XMM register.
    Xmm(u8),
    /// The result of a call: `eax`, or `edx:eax` if it has 64 bits.
    Result,
    Imm(u32),
    Imm64(u64),
    /// The address `ebp + disp`.
    Frame(i32),
    /// The same as a physical register that never changes.
    Same(u8),
    /// An argument of the compiled function, at `ebp + disp`.
    Arg(i32),
}

impl Val {
    fn narrow(self) -> bool {
        !matches!(self, Val::Dead | Val::Wide | Val::Xmm(_) | Val::Imm64(_))
    }
}

/// What the flags tell.
#[derive(Clone, Copy, PartialEq)]
enum Flags {
    Lost,
    Real,
    /// Only `E` and `Ne`.
    Equal,
    /// The sign of the 64 bits that are left of a counter.
    Counter,
    /// A wide register is about to be tested against zero.
    Test(Reg),
}

/// An operand: a physical register or a word of the frame.
#[derive(Clone, Copy)]
enum Loc {
    Phys(u8),
    Frame(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(usize);

#[derive(Clone, Copy, Default)]
struct Target {
    at: Option<usize>,
    fresh: bool,
    /// Which of `states` has what the scratch registers hold there, once
    /// something goes there.
    state: Option<u32>,
}

/// What the scratch registers hold at a label, and a set of those that are read
/// after it before they are written.
struct State {
    vals: [Val; SCRATCH.len()],
    read: u16,
}

struct Fixup {
    at: usize,
    label: Label,
}

pub struct Asm {
    code: Vec<u8>,
    labels: Vec<Target>,
    states: Vec<State>,
    /// What a loop holds each time it goes back to one of `states`.
    loops: Vec<(u32, [Val; SCRATCH.len()])>,
    /// The states of the labels bound so far.
    passed: Vec<u32>,
    /// By register, how many of `passed` are known to need what it holds, or
    /// came before it was set.
    since: [u32; 16],
    fixups: Vec<Fixup>,
    /// Bytes the compiler reserved below `ebp`.
    frame: i32,
    /// Words from `ebp` up to the return address.
    pushed: i32,
    /// `R14` and `R15` are in this frame, not in that of the caller.
    keeps: bool,
    /// `ebp` is the caller's again.
    left: bool,
    vals: [Val; 16],
    flags: Flags,
    /// Whether anything gets to the next instruction.
    reachable: bool,
    /// Physical registers in use by the method being encoded, as a set.
    used: u8,
    /// Those of them that a value was moved away from.
    saved: [Option<u8>; 3],
    failed: bool,
}

/// The physical register that is all of `r`.
fn pinned(r: Reg) -> Option<u8> {
    Some(match r {
        Reg::Rbx => EBX,
        Reg::Rsp => ESP,
        Reg::Rbp => EBP,
        Reg::R12 => ESI,
        Reg::R13 => EDI,
        _ => return None,
    })
}

/// The physical register of the low half of `r`.
fn own(r: Reg) -> Option<u8> {
    Some(match r {
        Reg::Rax => EAX,
        Reg::Rcx => ECX,
        Reg::Rdx => EDX,
        _ => return None,
    })
}

#[allow(dead_code)]
impl Asm {
    pub fn new() -> Asm {
        let mut vals = [Val::Dead; 16];
        vals[Reg::R14 as usize] = Val::Low;
        vals[Reg::R15 as usize] = Val::Low;
        Asm {
            code: Vec::with_capacity(1024),
            labels: Vec::new(),
            states: Vec::new(),
            loops: Vec::new(),
            passed: Vec::new(),
            since: [0; 16],
            fixups: Vec::new(),
            frame: 0,
            pushed: 0,
            keeps: false,
            left: false,
            vals,
            flags: Flags::Lost,
            reachable: true,
            used: 0,
            saved: [None; 3],
            failed: false,
        }
    }

    pub fn offset(&self) -> usize {
        self.code.len()
    }

    pub fn label(&mut self) -> Label {
        self.labels.push(Target::default());
        Label(self.labels.len() - 1)
    }

    /// A label that no scratch register has a value at.
    pub fn fresh_label(&mut self) -> Label {
        let label = self.label();
        self.labels[label.0].fresh = true;
        label
    }

    pub fn bind(&mut self, label: Label) {
        let target = self.labels[label.0];
        if self.reachable && !target.fresh {
            if target.state.is_none() {
                // A loop: what is constant now may not be the next time.
                self.flush(true);
            }
            self.reach(label);
        }
        let target = &mut self.labels[label.0];
        target.at = Some(self.code.len());
        let state = target.state.map(|state| self.states[state as usize].vals);
        self.passed.extend(target.state);
        self.reachable |= target.fresh || state.is_some();
        let state = state.unwrap_or([Val::Dead; SCRATCH.len()]);
        for (r, val) in SCRATCH.into_iter().zip(state) {
            self.vals[r as usize] = val;
        }
        self.flags = Flags::Lost;
    }

    pub fn finish(mut self) -> Option<Vec<u8>> {
        self.reachable = true;
        for (state, now) in core::mem::take(&mut self.loops) {
            let there = &self.states[state as usize];
            let lost = |at: usize| there.read & 1 << at != 0 && there.vals[at] != now[at];
            if (0..now.len()).any(lost) {
                self.fail("a loop changes what a register holds");
            }
        }
        if self.failed {
            return None;
        }
        for fix in self.fixups {
            let target = self.labels[fix.label.0].at?;
            let rel = i32::try_from(target as isize - (fix.at + 4) as isize).ok()?;
            self.code[fix.at..fix.at + 4].copy_from_slice(&rel.to_le_bytes());
        }
        Some(self.code)
    }

    /// There is no code for this. Tests must not take it for a slow function.
    fn fail(&mut self, what: &str) {
        if !self.reachable {
            return; // Nothing jumped to the last label: this never runs.
        }
        if cfg!(any(test, debug_assertions)) || option_env!("IRON_JIT_EAGER").is_some() {
            panic!("no x86-32 code: {what}");
        }
        self.failed = true;
    }

    // ------------------------------------------------------------ encoding

    fn byte(&mut self, b: u8) {
        self.code.push(b);
    }

    fn bytes(&mut self, b: &[u8]) {
        self.code.extend_from_slice(b);
    }

    fn imm32(&mut self, v: i32) {
        self.bytes(&v.to_le_bytes());
    }

    /// ModRM and what follows it for `[base + disp]`.
    fn mem(&mut self, reg: u8, base: u8, disp: i32) {
        if base == NONE {
            self.byte(reg << 3 | 5);
            return self.imm32(disp);
        }
        let short = i8::try_from(disp);
        let mode = match short {
            Ok(0) if base != EBP => 0,
            Ok(_) => 0x40,
            Err(_) => 0x80,
        };
        self.byte(mode | (reg & 7) << 3 | base);
        if base == ESP {
            self.byte(0x24);
        }
        match (mode, short) {
            (0, _) => {}
            (_, Ok(short)) => self.byte(short as u8),
            _ => self.imm32(disp),
        }
    }

    /// The same for `[base + index * scale + disp]`.
    fn sib(&mut self, reg: u8, [base, index]: [u8; 2], scale: u8, disp: i32) {
        self.byte(0x80 | (reg & 7) << 3 | 4);
        self.byte((scale.trailing_zeros() as u8) << 6 | index << 3 | base);
        self.imm32(disp);
    }

    /// `op` between a register (or an extension of `op`) and an operand.
    fn op(&mut self, op: u8, reg: u8, rm: Loc) {
        self.byte(op);
        self.modrm(reg, rm);
    }

    fn modrm(&mut self, reg: u8, rm: Loc) {
        match rm {
            Loc::Phys(rm) => self.byte(0xc0 | reg << 3 | rm),
            Loc::Frame(at) => self.mem(reg, EBP, at),
        }
    }

    fn rr(&mut self, op: u8, reg: u8, rm: u8) {
        self.op(op, reg, Loc::Phys(rm));
    }

    /// `mov phys, phys`
    fn copy(&mut self, to: u8, from: u8) {
        if to != from {
            self.rr(0x89, from, to);
        }
    }

    /// `mov dword [ebp + at], imm`
    fn frame_imm(&mut self, at: i32, imm: u32) {
        self.op(0xc7, 0, Loc::Frame(at));
        self.imm32(imm as i32);
    }

    /// `op rm, imm` with the shorter form of the immediate if it fits.
    fn arith_imm(&mut self, kind: u8, rm: Loc, imm: i32) {
        match i8::try_from(imm) {
            Ok(short) => {
                self.op(0x83, kind, rm);
                self.byte(short as u8);
            }
            Err(_) => {
                self.op(0x81, kind, rm);
                self.imm32(imm);
            }
        }
    }

    // ----------------------------------------------------------- registers

    fn home(&self, r: Reg) -> i32 {
        match r {
            Reg::R14 => 0,
            Reg::R15 => 4,
            _ => {
                let at = SCRATCH.iter().position(|s| *s == r).unwrap_or(0);
                -(self.frame + HOMES_AT + 8 * at as i32)
            }
        }
    }

    fn val(&self, r: Reg) -> Val {
        match pinned(r) {
            Some(p) => Val::Same(p),
            None => self.vals[r as usize],
        }
    }

    /// Notes what the scratch register `r` holds from now on.
    fn set(&mut self, r: Reg, val: Val) {
        if self.flags == Flags::Test(r) {
            self.flags = Flags::Lost;
        }
        if r == Reg::Rdx && val == Val::Low {
            // `edx` is no longer the upper half of a result.
            self.settle_result();
        }
        self.vals[r as usize] = val;
        self.since[r as usize] = self.passed.len() as u32;
    }

    /// Notes that what `r` holds is needed.
    fn read(&mut self, r: Reg) {
        let since = core::mem::replace(&mut self.since[r as usize], self.passed.len() as u32);
        if let Some(at) = SCRATCH.iter().position(|s| *s == r) {
            for state in self.passed.get(since as usize..).unwrap_or_default() {
                self.states[*state as usize].read |= 1 << at;
            }
        }
    }

    fn settle_result(&mut self) {
        let rax = &mut self.vals[Reg::Rax as usize];
        if *rax == Val::Result {
            *rax = Val::Low;
        }
    }

    /// A physical register to use until [`Asm::done`].
    fn tmp(&mut self) -> u8 {
        let free = [(ECX, Reg::Rcx), (EDX, Reg::Rdx), (EAX, Reg::Rax)];
        for (p, r) in free {
            let result = p == EDX && self.val(Reg::Rax) == Val::Result;
            let taken = matches!(self.val(r), Val::Low | Val::Result) || result;
            if self.used & 1 << p == 0 && !taken {
                self.used |= 1 << p;
                return p;
            }
        }
        for (p, _) in free {
            if self.used & 1 << p == 0 {
                self.used |= 1 << p;
                let at = self.saved.iter().position(Option::is_none).unwrap_or(0);
                self.op(0x89, p, Loc::Frame(self.saved_at(at)));
                self.saved[at] = Some(p);
                return p;
            }
        }
        self.fail("out of registers");
        EAX
    }

    fn saved_at(&self, at: usize) -> i32 {
        -(self.frame + SAVED_AT + 4 * at as i32)
    }

    /// Where the value of `p` is while `p` is borrowed.
    fn moved(&self, p: u8) -> Option<i32> {
        let at = self.saved.iter().position(|saved| *saved == Some(p))?;
        Some(self.saved_at(at))
    }

    /// Gives back what the method borrowed. Leaves the flags alone.
    fn done(&mut self) {
        for at in 0..self.saved.len() {
            if let Some(p) = self.saved[at].take() {
                self.op(0x8b, p, Loc::Frame(self.saved_at(at)));
            }
        }
        self.used = 0;
    }

    /// Puts the low half of `val`, which `r` holds, in the physical `p`.
    fn fetch(&mut self, p: u8, r: Reg, val: Val) {
        match val {
            Val::Low | Val::Result => match own(r) {
                Some(from) => match self.moved(from) {
                    Some(at) => self.op(0x8b, p, Loc::Frame(at)),
                    None => self.copy(p, from),
                },
                None if matches!(r, Reg::R14 | Reg::R15) && !self.keeps => {
                    self.op(0x8b, p, Loc::Frame(0));
                    self.byte(0x8b);
                    self.mem(p, p, self.home(r));
                }
                None => self.op(0x8b, p, Loc::Frame(self.home(r))),
            },
            Val::Wide => self.op(0x8b, p, Loc::Frame(self.home(r))),
            Val::Xmm(x) => {
                self.bytes(&[0x66, 0x0f]);
                self.rr(0x7e, x, p); // movd p, x
            }
            Val::Imm(_) | Val::Imm64(_) => {
                let imm = match val {
                    Val::Imm(imm) => imm,
                    Val::Imm64(imm) => imm as u32,
                    _ => 0,
                };
                self.byte(0xb8 | p);
                self.imm32(imm as i32);
            }
            Val::Frame(disp) => self.op(0x8d, p, Loc::Frame(disp)),
            Val::Same(from) => self.copy(p, from),
            Val::Arg(at) => self.op(0x8b, p, Loc::Frame(at)),
            Val::Dead => self.fail("a register without a value is read"),
        }
    }

    /// A physical register with the low 32 bits of `r`, only to be read.
    fn low(&mut self, r: Reg) -> u8 {
        self.read(r);
        let val = self.val(r);
        let p = match (val, own(r)) {
            (Val::Same(p), _) => p,
            (Val::Low | Val::Result, Some(p)) if self.moved(p).is_none() => p,
            // Written down where it belongs, for the next one to read it.
            (Val::Imm(_) | Val::Frame(_) | Val::Arg(_), Some(p))
                if self.used & 1 << p == 0 && !(p == EDX && self.val(Reg::Rax) == Val::Result) =>
            {
                self.fetch(p, r, val);
                self.vals[r as usize] = Val::Low;
                p
            }
            _ => {
                let p = self.tmp();
                self.fetch(p, r, val);
                p
            }
        };
        self.used |= 1 << p;
        p
    }

    /// The address `r + disp` as a physical register and what to add.
    fn base(&mut self, r: Reg, disp: i32) -> (u8, i32) {
        self.read(r);
        match self.val(r) {
            Val::Imm(at) => (NONE, (at as i32).wrapping_add(disp)),
            Val::Frame(at) => (EBP, at + disp),
            _ => (self.low(r), disp),
        }
    }

    /// Where the low 32 bits of `r` can be read and written. Its upper half is
    /// zero from here on.
    fn place(&mut self, r: Reg) -> Loc {
        self.read(r);
        let val = self.val(r);
        if let Val::Same(p) = val
            && pinned(r).is_some()
        {
            return Loc::Phys(p);
        }
        let Some(p) = own(r) else {
            let home = Loc::Frame(self.home(r));
            match val {
                Val::Low | Val::Wide => {}
                Val::Imm(imm) => self.frame_imm(self.home(r), imm),
                _ => {
                    let p = self.low(r);
                    self.op(0x89, p, home);
                }
            }
            self.set(r, Val::Low);
            return home;
        };
        if !matches!(val, Val::Low | Val::Result) {
            self.fetch(p, r, val);
        }
        self.set(r, Val::Low);
        self.used |= 1 << p;
        Loc::Phys(p)
    }

    /// The physical register to write the 32 bits for `r` in, before `put`.
    fn out(&mut self, r: Reg) -> u8 {
        if let Some(p) = pinned(r) {
            return p;
        }
        let Some(p) = own(r) else {
            return self.tmp();
        };
        self.used |= 1 << p;
        // What it had need not come back.
        for saved in &mut self.saved {
            if *saved == Some(p) {
                *saved = None;
            }
        }
        p
    }

    fn put(&mut self, r: Reg, p: u8) {
        if pinned(r).is_none() {
            if own(r).is_none() {
                if matches!(r, Reg::R14 | Reg::R15) && !self.keeps {
                    self.fail("the caller's register is written");
                }
                self.op(0x89, p, Loc::Frame(self.home(r)));
            }
            self.set(r, Val::Low);
        }
    }

    /// Writes down what the registers hold, where a label expects it. Leaves the
    /// flags alone, and constants too unless `all`.
    fn flush(&mut self, all: bool) {
        self.settle_result();
        for r in SCRATCH {
            let home = self.home(r);
            let val = self.vals[r as usize];
            self.vals[r as usize] = match (val, own(r)) {
                (Val::Dead | Val::Low | Val::Wide, _) => continue,
                (Val::Xmm(x), _) => {
                    self.xstore(x, EBP, home);
                    Val::Wide
                }
                (Val::Imm64(_), _) if !all => continue,
                (Val::Imm64(imm), _) => {
                    self.store_imms(EBP, home, imm);
                    Val::Wide
                }
                (_, Some(p)) => {
                    self.fetch(p, r, val);
                    Val::Low
                }
                _ if !all => continue,
                (Val::Imm(imm), None) => {
                    self.frame_imm(home, imm);
                    Val::Low
                }
                _ => {
                    let p = self.low(r);
                    self.op(0x89, p, Loc::Frame(home));
                    self.done();
                    Val::Low
                }
            };
        }
    }

    /// The code can go on at `label` from here.
    fn reach(&mut self, label: Label) {
        if self.labels[label.0].fresh || !self.reachable {
            return;
        }
        self.flush(false);
        let now = SCRATCH.map(|r| self.vals[r as usize]);
        let bound = self.labels[label.0].at.is_some();
        match self.labels[label.0].state {
            Some(state) if bound => self.loops.push((state, now)),
            None if bound => self.fail("a loop that nothing got to"),
            Some(state) => {
                for (there, now) in self.states[state as usize].vals.iter_mut().zip(now) {
                    if *there != now {
                        *there = Val::Dead;
                    }
                }
            }
            None => {
                self.labels[label.0].state = Some(self.states.len() as u32);
                self.states.push(State { vals: now, read: 0 });
            }
        }
    }

    // ------------------------------------------------------------- stack / flow

    /// The compiler saves the registers of the x86-64 convention, `R14` after
    /// the others: its place and what pads the frame are three words.
    pub fn push(&mut self, r: Reg) {
        match (r, pinned(r)) {
            (_, Some(p)) => {
                self.byte(0x50 | p);
                self.pushed += 1;
            }
            (Reg::R14, _) => {
                self.arith_imm(5, Loc::Phys(ESP), 12);
                self.pushed += 3;
                self.keeps = true;
            }
            (Reg::R15, _) => {}
            _ => self.fail("push of a scratch register"),
        }
    }

    pub fn pop(&mut self, r: Reg) {
        match (r, pinned(r)) {
            (_, Some(p)) => self.byte(0x58 | p),
            (Reg::R14, _) => self.arith_imm(0, Loc::Phys(ESP), 12),
            (Reg::R15, _) => {}
            _ => self.fail("pop of a scratch register"),
        }
    }

    pub fn ret(&mut self) {
        if let Val::Imm(_) = self.val(Reg::Rax) {
            self.place(Reg::Rax);
            self.done();
        }
        self.byte(0xc3);
        self.reachable = false;
        self.left = false;
    }

    fn rel32(&mut self, label: Label) {
        self.fixups.push(Fixup {
            at: self.code.len(),
            label,
        });
        self.imm32(0);
    }

    pub fn jmp(&mut self, label: Label) {
        self.reach(label);
        self.byte(0xe9);
        self.rel32(label);
        self.reachable = false;
    }

    pub fn jcc(&mut self, cond: Cond, label: Label) {
        self.reach(label);
        let cond = match (self.flags, cond) {
            (Flags::Real, _) | (Flags::Equal, Cond::E | Cond::Ne) => cond,
            // shortcut: exactly none left counts as some: one turn more.
            (Flags::Counter, Cond::Le | Cond::L) => Cond::L,
            (Flags::Test(r), Cond::L | Cond::Ge) => match self.val(r) {
                Val::Xmm(x) => {
                    let p = self.tmp();
                    self.bytes(&[0x66, 0x0f]);
                    self.rr(0x50, p, x); // movmskpd
                    self.rr(0xf6, 0, p); // test p, 1
                    self.byte(1);
                    self.done();
                    if cond == Cond::L { Cond::Ne } else { Cond::E }
                }
                _ => {
                    self.arith_imm(7, Loc::Frame(self.home(r) + 4), 0);
                    cond
                }
            },
            (Flags::Test(r), Cond::E | Cond::Ne) => {
                self.to_home(r);
                let (p, home) = (self.tmp(), self.home(r));
                self.op(0x8b, p, Loc::Frame(home));
                self.op(0x0b, p, Loc::Frame(home + 4)); // or
                self.done();
                cond
            }
            _ => {
                self.fail("a jump on flags that are not there");
                cond
            }
        };
        self.bytes(&[0x0f, 0x80 | cond as u8]);
        self.rel32(label);
    }

    /// Calls a helper with the arguments of the x86-64 convention.
    pub fn call_r(&mut self, r: Reg) {
        let target = self.low(r);
        let mut at = 0;
        for arg in [Reg::Rdi, Reg::Rsi, Reg::Rdx, Reg::Rcx, Reg::R8] {
            let val = self.val(arg);
            self.read(arg);
            match val {
                Val::Dead => break,
                Val::Wide => {
                    self.xclaim(XTMP);
                    self.xfetch(XTMP, EBP, self.home(arg));
                    self.xstore(XTMP, ESP, at);
                }
                Val::Xmm(x) => self.xstore(x, ESP, at),
                Val::Imm(_) | Val::Imm64(_) => {
                    let imm = match val {
                        Val::Imm64(imm) => imm,
                        Val::Imm(imm) => u64::from(imm),
                        _ => 0,
                    };
                    self.byte(0xc7);
                    self.mem(0, ESP, at);
                    self.imm32(imm as i32);
                    if !val.narrow() {
                        self.byte(0xc7);
                        self.mem(0, ESP, at + 4);
                        self.imm32((imm >> 32) as i32);
                    }
                }
                _ => {
                    let used = self.used;
                    let p = self.low(arg);
                    self.byte(0x89);
                    self.mem(p, ESP, at);
                    self.done();
                    self.used = used;
                }
            }
            at += if val.narrow() { 4 } else { 8 };
        }
        self.rr(0xff, 2, target);
        self.used = 0;
        for r in SCRATCH {
            self.vals[r as usize] = Val::Dead;
        }
        self.vals[Reg::Rax as usize] = Val::Result;
        self.flags = Flags::Lost;
    }

    pub fn jmp_r(&mut self, r: Reg) {
        let p = self.low(r);
        self.rr(0xff, 4, p);
        self.done();
        self.reachable = false;
    }

    // --------------------------------------------------------------- moves

    pub fn mov_rr(&mut self, dst: Reg, src: Reg) {
        if dst == src {
            return;
        }
        if (dst, src) == (Reg::Rbp, Reg::Rsp) {
            // cdecl has the arguments above the return address.
            let args = [Reg::Rdi, Reg::Rsi, Reg::Rdx, Reg::Rcx, Reg::R8];
            for (at, r) in (self.pushed + 1..).zip(args) {
                self.set(r, Val::Arg(4 * at));
            }
        }
        if (dst, src) == (Reg::Rsp, Reg::Rbp) {
            self.left = true;
        } else if self.left {
            // The homes are gone. Only `RAX` matters now.
            return;
        }
        self.read(src);
        let val = self.val(src);
        if pinned(dst).is_some() || dst == Reg::R14 || dst == Reg::R15 {
            let p = self.out(dst);
            self.fetch(p, src, val);
            self.put(dst, p);
        } else {
            match val {
                Val::Low | Val::Result => match own(dst) {
                    Some(_) => {
                        let p = self.out(dst);
                        self.fetch(p, src, val);
                        self.put(dst, p);
                    }
                    None => {
                        let p = self.low(src);
                        self.put(dst, p);
                    }
                },
                Val::Wide => {
                    self.xclaim(XTMP);
                    self.xfetch(XTMP, EBP, self.home(src));
                    self.set(dst, Val::Xmm(XTMP));
                }
                Val::Dead => self.fail("a register without a value is copied"),
                _ => self.set(dst, val),
            }
        }
        self.done();
    }

    pub fn mov_r_imm64(&mut self, dst: Reg, imm: u64) {
        self.set(dst, Val::Imm64(imm));
    }

    pub fn mov32_r_imm(&mut self, dst: Reg, imm: u32) {
        self.set(dst, Val::Imm(imm));
    }

    /// Loads the eight bytes of a value.
    pub fn mov_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        if !SCRATCH.contains(&dst) {
            return self.mov_r_ptr(dst, base, disp);
        }
        let (base, disp) = self.base(base, disp);
        self.set(dst, Val::Dead);
        self.xclaim(XTMP);
        self.xfetch(XTMP, base, disp);
        self.set(dst, Val::Xmm(XTMP));
        self.done();
    }

    /// Loads a pointer.
    pub fn mov_r_ptr(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.mov32_r_mem(dst, base, disp);
    }

    /// Stores a pointer.
    pub fn mov_ptr_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.mov32_mem_r(base, disp, src);
    }

    /// An address known now.
    pub fn mov_r_address(&mut self, dst: Reg, address: usize) {
        self.mov32_r_imm(dst, address as u32);
    }

    pub fn mov_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.read(src);
        let (base, disp) = self.base(base, disp);
        match self.val(src) {
            Val::Xmm(x) => self.xstore(x, base, disp),
            Val::Wide => {
                self.xclaim(XTMP);
                self.xfetch(XTMP, EBP, self.home(src));
                self.xstore(XTMP, base, disp);
            }
            Val::Imm(imm) => self.store_imms(base, disp, u64::from(imm)),
            Val::Imm64(imm) => self.store_imms(base, disp, imm),
            Val::Result => {
                self.byte(0x89);
                self.mem(EAX, base, disp);
                self.byte(0x89);
                self.mem(EDX, base, disp + 4);
            }
            _ => {
                // One store: it is read back as one.
                let p = self.low(src);
                self.xclaim(XTMP);
                self.movd(XTMP, p);
                self.xstore(XTMP, base, disp);
            }
        }
        self.done();
    }

    fn store_imms(&mut self, base: u8, disp: i32, imm: u64) {
        for (at, half) in [(disp, imm as i32), (disp + 4, (imm >> 32) as i32)] {
            self.byte(0xc7);
            self.mem(0, base, at);
            self.imm32(half);
        }
    }

    pub fn mov_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        let (base, disp) = self.base(base, disp);
        self.store_imms(base, disp, i64::from(imm) as u64);
        self.done();
    }

    pub fn mov32_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        self.read(src);
        if let Val::Imm(imm) = self.val(src) {
            return self.mov32_mem_imm(base, disp, imm);
        }
        let ((base, disp), src) = (self.base(base, disp), self.low(src));
        self.byte(0x89);
        self.mem(src, base, disp);
        self.done();
    }

    pub fn mov32_mem_imm(&mut self, base: Reg, disp: i32, imm: u32) {
        let (base, disp) = self.base(base, disp);
        self.byte(0xc7);
        self.mem(0, base, disp);
        self.imm32(imm as i32);
        self.done();
    }

    pub fn mov32_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        let (base, disp) = self.base(base, disp);
        let p = self.out(dst);
        self.byte(0x8b);
        self.mem(p, base, disp);
        self.put(dst, p);
        self.done();
    }

    pub fn movzx8_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        let (base, disp) = self.base(base, disp);
        let p = self.out(dst);
        self.bytes(&[0x0f, 0xb6]);
        self.mem(p, base, disp);
        self.put(dst, p);
        self.done();
    }

    /// The low byte of `r` in a register that has one.
    fn low8(&mut self, r: Reg) -> u8 {
        let p = self.low(r);
        if p <= EBX {
            return p;
        }
        let q = self.tmp();
        self.copy(q, p);
        q
    }

    pub fn mov8_mem_r(&mut self, base: Reg, disp: i32, src: Reg) {
        let ((base, disp), src) = (self.base(base, disp), self.low8(src));
        self.byte(0x88);
        self.mem(src, base, disp);
        self.done();
    }

    pub fn mov8_mem_imm(&mut self, base: Reg, disp: i32, imm: u8) {
        let (base, disp) = self.base(base, disp);
        self.byte(0xc6);
        self.mem(0, base, disp);
        self.byte(imm);
        self.done();
    }

    pub fn lea_r_mem(&mut self, dst: Reg, base: Reg, disp: i32) {
        if base == Reg::Rbp && SCRATCH.contains(&dst) {
            return self.set(dst, Val::Frame(disp));
        }
        let (base, disp) = self.base(base, disp);
        let p = self.out(dst);
        self.byte(0x8d);
        self.mem(p, base, disp);
        self.put(dst, p);
        self.done();
    }

    pub fn mov_r_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        let at = [self.low(base), self.low(index)];
        self.set(dst, Val::Dead);
        self.xclaim(XTMP);
        self.bytes(&[0xf3, 0x0f, 0x7e]);
        self.sib(XTMP, at, scale, disp);
        self.set(dst, Val::Xmm(XTMP));
        self.done();
    }

    pub fn mov_sib_r(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.read(src);
        let at = [self.low(base), self.low(index)];
        let x = match self.val(src) {
            Val::Xmm(x) => x,
            _ => {
                self.xclaim(XTMP);
                self.xload(XTMP, src);
                XTMP
            }
        };
        self.bytes(&[0x66, 0x0f, 0xd6]);
        self.sib(x, at, scale, disp);
        self.done();
    }

    pub fn mov8_sib_r(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        let at = [self.low(base), self.low(index)];
        let src = self.low8(src);
        self.byte(0x88);
        self.sib(src, at, scale, disp);
        self.done();
    }

    // --------------------------------------------------------- integer ALU

    /// The 64 bits of `r` in its home.
    fn to_home(&mut self, r: Reg) {
        self.read(r);
        let home = self.home(r);
        match self.val(r) {
            Val::Wide => {}
            Val::Xmm(x) => self.xstore(x, EBP, home),
            Val::Imm64(imm) => self.store_imms(EBP, home, imm),
            _ => {
                let p = self.low(r);
                self.op(0x89, p, Loc::Frame(home));
                self.frame_imm(home + 4, 0);
            }
        }
        self.vals[r as usize] = Val::Wide;
    }

    /// `kind` and `carry` are the operation on the low and the high half.
    fn arith(&mut self, dst: Reg, kind: u8, carry: u8, imm: i32) {
        if self.val(dst).narrow() {
            let at = self.place(dst);
            self.arith_imm(kind, at, imm);
            self.flags = Flags::Real;
        } else {
            self.to_home(dst);
            self.set(dst, Val::Wide);
            let home = self.home(dst);
            self.arith_imm(kind, Loc::Frame(home), imm);
            self.arith_imm(carry, Loc::Frame(home + 4), imm >> 31);
            self.flags = Flags::Lost;
        }
        self.done();
    }

    pub fn add_r_imm32(&mut self, dst: Reg, imm: i32) {
        self.arith(dst, 0, 2, imm); // add, adc
    }

    /// On `RSP` this is the prologue: it makes the frame, with room for what
    /// this file keeps in it.
    pub fn sub_r_imm32(&mut self, dst: Reg, imm: i32) {
        if dst == Reg::Rsp {
            self.frame = (imm + 15) & !15;
            // `esp` was 16-byte aligned before the return address.
            let align = -4 * (self.pushed + 1) & 15;
            self.arith_imm(5, Loc::Phys(ESP), self.frame + EXTRA + align);
        } else {
            self.arith(dst, 5, 3, imm); // sub, sbb
        }
    }

    /// Only the sign of what is left can be told: `Le` asks for that.
    pub fn sub_mem_imm32(&mut self, base: Reg, disp: i32, imm: i32) {
        let (base, disp) = self.base(base, disp);
        for (kind, at, imm) in [(5, disp, imm), (3, disp + 4, imm >> 31)] {
            let short = i8::try_from(imm);
            self.byte(if short.is_ok() { 0x83 } else { 0x81 });
            self.mem(kind, base, at);
            match short {
                Ok(short) => self.byte(short as u8),
                Err(_) => self.imm32(imm),
            }
        }
        self.done();
        self.flags = Flags::Counter;
    }

    pub fn cmp8_mem_imm(&mut self, base: Reg, disp: i32, imm: u8) {
        let (base, disp) = self.base(base, disp);
        self.byte(0x80);
        self.mem(7, base, disp);
        self.byte(imm);
        self.done();
        self.flags = Flags::Real;
    }

    pub fn cmp_rr(&mut self, a: Reg, b: Reg) {
        if self.val(a).narrow() && self.val(b).narrow() {
            let (a, b) = (self.low(a), self.low(b));
            self.rr(0x39, b, a);
            self.flags = Flags::Real;
        } else {
            self.to_home(a);
            self.to_home(b);
            let (a, b) = (self.home(a), self.home(b));
            let (p, q) = (self.tmp(), self.tmp());
            self.op(0x8b, p, Loc::Frame(a));
            self.op(0x33, p, Loc::Frame(b)); // xor
            self.op(0x8b, q, Loc::Frame(a + 4));
            self.op(0x33, q, Loc::Frame(b + 4));
            self.rr(0x09, q, p); // or
            self.flags = Flags::Equal;
        }
        self.done();
    }

    pub fn cmp32_rr(&mut self, a: Reg, b: Reg) {
        let (a, b) = (self.low(a), self.low(b));
        self.rr(0x39, b, a);
        self.done();
        self.flags = Flags::Real;
    }

    pub fn cmp32_r_imm(&mut self, r: Reg, imm: i32) {
        self.read(r);
        if self.val(r) == Val::Wide {
            self.arith_imm(7, Loc::Frame(self.home(r)), imm);
        } else {
            let p = self.low(r);
            self.arith_imm(7, Loc::Phys(p), imm);
        }
        self.done();
        self.flags = Flags::Real;
    }

    pub fn test32_rr(&mut self, a: Reg, b: Reg) {
        let (a, b) = (self.low(a), self.low(b));
        self.rr(0x85, b, a);
        self.done();
        self.flags = Flags::Real;
    }

    /// Of a register with itself: against zero, or for the sign if it is wide.
    pub fn test_rr(&mut self, a: Reg, b: Reg) {
        if a != b {
            self.fail("test of two registers");
        }
        self.read(a);
        if self.val(a).narrow() {
            self.test32_rr(a, a);
            self.flags = Flags::Equal;
        } else {
            if matches!(self.val(a), Val::Imm64(_)) {
                self.to_home(a);
            }
            self.flags = Flags::Test(a);
        }
    }

    /// `op dst32, src32`
    fn arith32(&mut self, op: u8, dst: Reg, src: Reg) {
        let to = self.place(dst);
        let from = self.low(src);
        self.op(op, from, to);
        self.done();
        self.flags = Flags::Real;
    }

    pub fn xor32_rr(&mut self, dst: Reg, src: Reg) {
        if dst == src {
            self.set(dst, Val::Imm(0));
            self.flags = Flags::Lost;
        } else {
            self.arith32(0x31, dst, src);
        }
    }

    pub fn and32_rr(&mut self, dst: Reg, src: Reg) {
        self.arith32(0x21, dst, src);
    }

    pub fn or32_rr(&mut self, dst: Reg, src: Reg) {
        self.arith32(0x09, dst, src);
    }

    pub fn sub32_rr(&mut self, dst: Reg, src: Reg) {
        self.arith32(0x29, dst, src);
    }

    /// Adds two addresses or lengths.
    pub fn add_ptr(&mut self, dst: Reg, src: Reg) {
        self.arith32(0x01, dst, src);
    }

    /// `dst32 * by`, a size.
    pub fn scale32(&mut self, dst: Reg, by: u32) {
        if by.is_power_of_two() {
            let at = self.place(dst);
            self.op(0xc1, 4, at); // shl
            self.byte(by.trailing_zeros() as u8);
            self.done();
            self.flags = Flags::Lost;
        } else {
            self.imul32_r_r_imm32(dst, dst, by as i32);
        }
    }

    pub fn not32_r(&mut self, dst: Reg) {
        let at = self.place(dst);
        self.op(0xf7, 2, at);
        self.done();
    }

    fn shift(&mut self, kind: u8, dst: Reg) {
        self.place(Reg::Rcx);
        let at = self.place(dst);
        self.op(0xd3, kind, at);
        self.done();
        self.flags = Flags::Lost;
    }

    pub fn shl32_cl(&mut self, dst: Reg) {
        self.shift(4, dst);
    }

    pub fn sar32_cl(&mut self, dst: Reg) {
        self.shift(7, dst);
    }

    pub fn shr32_cl(&mut self, dst: Reg) {
        self.shift(5, dst);
    }

    pub fn xor_r_imm32(&mut self, dst: Reg, imm: i32) {
        if imm < 0 && self.val(dst).narrow() {
            self.to_home(dst);
        }
        self.arith(dst, 6, 6, imm);
    }

    pub fn xor_rr(&mut self, dst: Reg, src: Reg) {
        if self.val(dst).narrow() && self.val(src).narrow() {
            return self.xor32_rr(dst, src);
        }
        self.settle_result();
        if self.val(dst) != Val::Xmm(XTMP) {
            self.xclaim(XTMP);
            self.xload(XTMP, dst);
            self.done();
        }
        // The other operand borrows a register that a cache may be in.
        const OTHER: u8 = 6;
        let kept = -(self.frame + XSAVED_AT);
        self.set(dst, Val::Dead);
        self.xclaim(XTMP);
        self.set(dst, Val::Xmm(XTMP));
        self.xstore(OTHER, EBP, kept);
        self.xload(OTHER, src);
        self.sse(0x66, 0xef, XTMP, Loc::Phys(OTHER)); // pxor
        self.xfetch(OTHER, EBP, kept);
        self.done();
        self.flags = Flags::Lost;
    }

    pub fn movsxd(&mut self, dst: Reg, src: Reg) {
        let from = self.low(src);
        let p = self.tmp();
        self.copy(p, from);
        let home = self.home(dst);
        self.op(0x89, p, Loc::Frame(home));
        self.rr(0xc1, 7, p); // sar p, 31
        self.byte(31);
        self.op(0x89, p, Loc::Frame(home + 4));
        self.set(dst, Val::Wide);
        self.done();
        self.flags = Flags::Lost;
    }

    pub fn cdq(&mut self) {
        self.place(Reg::Rax);
        self.byte(0x99);
        self.set(Reg::Rdx, Val::Low);
        self.done();
    }

    pub fn idiv32(&mut self, src: Reg) {
        self.place(Reg::Rax);
        self.place(Reg::Rdx);
        let p = self.low(src);
        self.rr(0xf7, 7, p);
        self.done();
        self.flags = Flags::Lost;
    }

    /// `RDX` = the upper half of `RAX * src`, for a narrow `RAX` and a constant:
    /// the one use is a remainder by its reciprocal. The lower half is lost.
    pub fn mul64(&mut self, src: Reg) {
        self.read(src);
        let Val::Imm64(by) = self.val(src) else {
            return self.fail("mul by something else than a constant");
        };
        if !self.val(Reg::Rax).narrow() {
            return self.fail("mul of 64 bits");
        }
        self.place(Reg::Rax);
        self.set(Reg::Rdx, Val::Low);
        self.used |= 1 << EDX;
        let carried = self.tmp();
        let kept = Loc::Frame(-(self.frame + XSAVED_AT));
        self.op(0x89, EAX, kept);
        self.byte(0xb8 | EDX);
        self.imm32(by as i32);
        self.rr(0xf7, 4, EDX); // mul edx
        self.copy(carried, EDX);
        self.byte(0xb8 | EAX);
        self.imm32((by >> 32) as i32);
        self.op(0xf7, 4, kept);
        self.rr(0x01, carried, EAX);
        self.arith_imm(2, Loc::Phys(EDX), 0); // adc
        self.set(Reg::Rax, Val::Dead);
        self.done();
        self.flags = Flags::Lost;
    }

    pub fn imul32_r_r_imm32(&mut self, dst: Reg, src: Reg, imm: i32) {
        let from = self.low(src);
        let p = self.out(dst);
        match i8::try_from(imm) {
            Ok(short) => {
                self.rr(0x6b, p, from);
                self.byte(short as u8);
            }
            Err(_) => {
                self.rr(0x69, p, from);
                self.imm32(imm);
            }
        }
        self.put(dst, p);
        self.done();
        self.flags = Flags::Lost;
    }

    // ------------------------------------------------------------- SSE2 f64

    /// Where an XMM register is.
    fn xmm(&mut self, x: Xmm) -> Loc {
        let slot = match x {
            Xmm::Xmm0 => return Loc::Phys(0),
            Xmm::Xmm1 => return Loc::Phys(1),
            Xmm::Xmm2 => return Loc::Phys(2),
            Xmm::Xmm4 => return Loc::Phys(4),
            Xmm::Xmm5 => return Loc::Phys(5),
            Xmm::Xmm8 => return Loc::Phys(6),
            Xmm::Xmm9 => return Loc::Phys(3),
            Xmm::Xmm3 => 0,
            Xmm::Xmm6 => 1,
            Xmm::Xmm7 => 2,
            _ => {
                self.fail("an XMM register that is not there");
                0
            }
        };
        Loc::Frame(-(self.frame + XMMS_AT + 8 * slot))
    }

    /// `prefix 0F op reg, rm`
    fn sse(&mut self, prefix: u8, op: u8, reg: u8, rm: Loc) {
        self.bytes(&[prefix, 0x0f]);
        self.op(op, reg, rm);
    }

    /// `movq x, [base + disp]`
    fn xfetch(&mut self, x: u8, base: u8, disp: i32) {
        self.bytes(&[0xf3, 0x0f, 0x7e]);
        self.mem(x, base, disp);
    }

    /// `movq [base + disp], x`
    fn xstore(&mut self, x: u8, base: u8, disp: i32) {
        self.bytes(&[0x66, 0x0f, 0xd6]);
        self.mem(x, base, disp);
    }

    /// `movd x, p`
    fn movd(&mut self, x: u8, p: u8) {
        self.sse(0x66, 0x6e, x, Loc::Phys(p));
    }

    /// `movaps to, from`
    fn xcopy(&mut self, to: u8, from: u8) {
        if to != from {
            self.byte(0x0f);
            self.rr(0x28, to, from);
        }
    }

    /// The physical `x` is about to be written: what is only there goes home.
    fn xclaim(&mut self, x: u8) {
        for r in SCRATCH {
            if self.vals[r as usize] == Val::Xmm(x) {
                self.xstore(x, EBP, self.home(r));
                self.vals[r as usize] = Val::Wide;
            }
        }
    }

    /// Puts the 64 bits of `r` in the physical `x`, which was claimed.
    fn xload(&mut self, x: u8, r: Reg) {
        self.read(r);
        match self.val(r) {
            Val::Xmm(from) => self.xcopy(x, from),
            Val::Wide => self.xfetch(x, EBP, self.home(r)),
            Val::Imm(imm) => self.xconst(x, u64::from(imm)),
            Val::Imm64(imm) => self.xconst(x, imm),
            Val::Result if x != XTMP => {
                self.xclaim(XTMP);
                self.movd(x, EAX);
                self.movd(XTMP, EDX);
                self.sse(0x66, 0x62, x, Loc::Phys(XTMP)); // punpckldq
            }
            Val::Result => {
                let home = self.home(r);
                self.op(0x89, EAX, Loc::Frame(home));
                self.op(0x89, EDX, Loc::Frame(home + 4));
                self.xfetch(x, EBP, home);
            }
            _ => {
                let p = self.low(r);
                self.movd(x, p);
            }
        }
    }

    fn xconst(&mut self, x: u8, bits: u64) {
        if bits == 0 {
            return self.sse(0x66, 0xef, x, Loc::Phys(x));
        }
        let halves = [bits as u32, (bits >> 32) as u32];
        if halves[0] != 0 {
            let at = -(self.frame + XCONST_AT);
            self.frame_imm(at, halves[0]);
            self.frame_imm(at + 4, halves[1]);
            return self.xfetch(x, EBP, at);
        }
        let p = self.tmp();
        self.byte(0xb8 | p);
        self.imm32(halves[1] as i32);
        self.movd(x, p);
        self.sse(0x66, 0x73, 6, Loc::Phys(x)); // psllq x, 32
        self.byte(32);
    }

    /// The physical register to write `x` in, before [`Asm::xput`].
    fn xout(&mut self, x: Xmm) -> u8 {
        let p = match self.xmm(x) {
            Loc::Phys(p) => p,
            Loc::Frame(_) => XTMP,
        };
        self.xclaim(p);
        p
    }

    fn xput(&mut self, x: Xmm) {
        if let Loc::Frame(at) = self.xmm(x) {
            self.xstore(XTMP, EBP, at);
        }
    }

    /// A physical register with `x`, only to be read.
    fn xin(&mut self, x: Xmm) -> u8 {
        match self.xmm(x) {
            Loc::Phys(p) => p,
            Loc::Frame(at) => {
                self.xclaim(XTMP);
                self.xfetch(XTMP, EBP, at);
                XTMP
            }
        }
    }

    pub fn movsd_x_mem(&mut self, dst: Xmm, base: Reg, disp: i32) {
        let (base, disp) = self.base(base, disp);
        let x = self.xout(dst);
        self.xfetch(x, base, disp);
        self.xput(dst);
        self.done();
    }

    pub fn movsd_mem_x(&mut self, base: Reg, disp: i32, src: Xmm) {
        let (base, disp) = self.base(base, disp);
        let x = self.xin(src);
        self.xstore(x, base, disp);
        self.done();
    }

    pub fn movsd_xx(&mut self, dst: Xmm, src: Xmm) {
        if dst == src {
            return;
        }
        let from = self.xmm(src);
        let x = self.xout(dst);
        match from {
            Loc::Phys(p) => self.xcopy(x, p),
            Loc::Frame(at) => self.xfetch(x, EBP, at),
        }
        self.xput(dst);
    }

    pub fn movq_x_r(&mut self, dst: Xmm, src: Reg) {
        let x = self.xout(dst);
        self.xload(x, src);
        self.xput(dst);
        self.done();
    }

    pub fn movq_r_x(&mut self, dst: Reg, src: Xmm) {
        let x = self.xin(src);
        self.set(dst, Val::Xmm(x));
    }

    fn binary(&mut self, op: u8, dst: Xmm, src: Xmm) {
        let from = self.xmm(src);
        let x = match self.xmm(dst) {
            Loc::Phys(p) => p,
            Loc::Frame(_) => self.xin(dst),
        };
        self.xclaim(x);
        self.sse(0xf2, op, x, from);
        self.xput(dst);
    }

    pub fn addsd(&mut self, dst: Xmm, src: Xmm) {
        self.binary(0x58, dst, src);
    }

    pub fn subsd(&mut self, dst: Xmm, src: Xmm) {
        self.binary(0x5c, dst, src);
    }

    pub fn mulsd(&mut self, dst: Xmm, src: Xmm) {
        self.binary(0x59, dst, src);
    }

    pub fn divsd(&mut self, dst: Xmm, src: Xmm) {
        self.binary(0x5e, dst, src);
    }

    pub fn ucomisd(&mut self, a: Xmm, b: Xmm) {
        let b = self.xmm(b);
        let a = self.xin(a);
        self.sse(0x66, 0x2e, a, b);
        self.flags = Flags::Real;
    }

    pub fn xorpd(&mut self, dst: Xmm, src: Xmm) {
        // A packed operand in memory would have to be 16-byte aligned.
        let (Loc::Phys(x), Loc::Phys(from)) = (self.xmm(dst), self.xmm(src)) else {
            return self.fail("xorpd in memory");
        };
        self.xclaim(x);
        self.sse(0x66, 0x57, x, Loc::Phys(from));
    }

    pub fn cvttsd2si32(&mut self, dst: Reg, src: Xmm) {
        let from = self.xmm(src);
        let p = self.out(dst);
        self.sse(0xf2, 0x2c, p, from);
        self.put(dst, p);
        self.done();
    }

    pub fn cvtsi2sd32(&mut self, dst: Xmm, src: Reg) {
        let x = self.xout(dst);
        let p = self.low(src);
        self.sse(0xf2, 0x2a, x, Loc::Phys(p));
        self.xput(dst);
        self.done();
    }

    /// Of a narrow register: an unsigned 32-bit integer.
    pub fn cvtsi2sd64(&mut self, dst: Xmm, src: Reg) {
        let from = self.low(src);
        if !self.val(src).narrow() {
            return self.fail("conversion of 64 bits");
        }
        let p = self.tmp();
        let x = self.xout(dst);
        if x == XTMP {
            return self.fail("conversion to memory");
        }
        self.xclaim(XTMP);
        // As a signed one, 2^31 lower; then that is added again.
        self.byte(0x8d);
        self.mem(p, from, i32::MIN);
        self.sse(0xf2, 0x2a, x, Loc::Phys(p));
        self.byte(0xb8 | p);
        self.imm32((2_147_483_648f64.to_bits() >> 32) as i32);
        self.movd(XTMP, p);
        self.sse(0x66, 0x73, 6, Loc::Phys(XTMP)); // psllq
        self.byte(32);
        self.sse(0xf2, 0x58, x, Loc::Phys(XTMP));
        self.done();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jit::mem::CodeBuf;

    extern "C" fn mix(at: *const u64, a: u64, b: u32, c: u64, d: u32) -> u64 {
        let first = unsafe { *at };
        first ^ a.rotate_left(b) ^ c.wrapping_mul(u64::from(d))
    }

    /// Runs what `emit` makes with `RBX` = `words`.
    fn run(words: &mut [u64], emit: impl FnOnce(&mut Asm)) {
        let mut a = Asm::new();
        let regs = [Reg::Rbp, Reg::Rbx, Reg::R12, Reg::R13, Reg::R14, Reg::R15];
        for r in regs {
            a.push(r);
        }
        a.mov_rr(Reg::Rbp, Reg::Rsp);
        a.sub_r_imm32(Reg::Rsp, 40);
        a.mov_rr(Reg::Rbx, Reg::Rdi);
        a.mov_rr(Reg::R14, Reg::Rdi);
        emit(&mut a);
        a.mov_rr(Reg::Rsp, Reg::Rbp);
        for r in regs.into_iter().rev() {
            a.pop(r);
        }
        a.ret();
        let buf = CodeBuf::from_bytes(&a.finish().unwrap()).unwrap();
        let f: extern "C" fn(*mut u64, usize) = unsafe { core::mem::transmute(buf.entry(0)) };
        f(words.as_mut_ptr(), 0);
    }

    #[test]
    fn copies_and_changes_wide_values() {
        let (x, y) = (0x8123_4567_89ab_cdef, 0x0fed_cba9_7654_3210);
        let mut w = [x, y, 0, 0, 0, 0, 0, 0];
        run(&mut w, |a| {
            a.mov_r_mem(Reg::Rax, Reg::Rbx, 0);
            a.mov_r_mem(Reg::Rcx, Reg::R14, 8);
            a.mov_mem_r(Reg::Rbx, 16, Reg::Rcx);
            a.mov_mem_r(Reg::Rbx, 24, Reg::Rax);
            a.mov_rr(Reg::R8, Reg::Rax);
            a.xor_rr(Reg::Rax, Reg::Rcx);
            a.mov_mem_r(Reg::Rbx, 32, Reg::Rax);
            a.mov_r_imm64(Reg::Rdx, 1 << 63);
            a.xor_rr(Reg::Rcx, Reg::Rdx);
            a.mov_mem_r(Reg::Rbx, 40, Reg::Rcx);
            a.add_r_imm32(Reg::R8, -1);
            a.mov_mem_r(Reg::Rbx, 48, Reg::R8);
            a.mov_r_imm64(Reg::Rdx, x);
            a.movq_x_r(Xmm::Xmm3, Reg::Rdx);
            a.movsd_mem_x(Reg::Rbx, 56, Xmm::Xmm3);
        });
        assert_eq!(w, [x, y, y, x, x ^ y, y ^ 1 << 63, x - 1, x]);
    }

    #[test]
    fn remainders_by_a_reciprocal() {
        for d in [2i32, 3, 7, 10, 1_000_003, i32::MAX] {
            let magic = (((1u128 << 64) + (d as u128 - 1)) / d as u128) as u64;
            for x in [
                0,
                1,
                2,
                d as u32 - 1,
                d as u32,
                1_000_000_000,
                i32::MAX as u32,
            ] {
                let mut w = [u64::from(x), 0];
                run(&mut w, |a| {
                    a.mov32_r_mem(Reg::Rax, Reg::Rbx, 0);
                    a.mov_rr(Reg::R8, Reg::Rax);
                    a.mov_r_imm64(Reg::Rcx, magic);
                    a.mul64(Reg::Rcx);
                    a.imul32_r_r_imm32(Reg::Rdx, Reg::Rdx, d);
                    a.sub32_rr(Reg::R8, Reg::Rdx);
                    a.mov_mem_r(Reg::Rbx, 8, Reg::R8);
                });
                assert_eq!(w[1], u64::from(x % d as u32), "{x} % {d}");
            }
        }
    }

    #[test]
    fn calls_take_wide_and_narrow_arguments() {
        let mut w = [5, 0x1234_5678_9abc_def0, 0, 0, 0];
        let table = [mix as *const () as u32, 0];
        w[4] = u64::from(table.as_ptr() as u32);
        run(&mut w, |a| {
            // The address of a word of the frame, a value, a number, a constant.
            a.mov_r_mem(Reg::Rax, Reg::Rbx, 0);
            a.mov_mem_r(Reg::Rbp, -16, Reg::Rax);
            a.lea_r_mem(Reg::Rdi, Reg::Rbp, -16);
            a.mov_r_mem(Reg::Rsi, Reg::Rbx, 8);
            a.mov32_r_imm(Reg::Rdx, 9);
            a.mov_r_imm64(Reg::Rcx, 0x1_0000_0001);
            a.mov32_r_mem(Reg::R8, Reg::Rbx, 0);
            a.mov_r_ptr(Reg::Rax, Reg::Rbx, 32);
            a.mov_r_ptr(Reg::Rax, Reg::Rax, 0);
            a.call_r(Reg::Rax);
            a.movq_x_r(Xmm::Xmm0, Reg::Rax);
            a.movsd_mem_x(Reg::Rbx, 16, Xmm::Xmm0);
        });
        assert_eq!(w[2], mix(&5, w[1], 9, 0x1_0000_0001, 5));
    }

    #[test]
    fn flags_and_conversions() {
        let signs = [(-0.0f64, 1), (0.0, 0), (-3.5, 1), (7.0, 0)];
        for (x, negative) in signs {
            let mut w = [x.to_bits(), 0, 0, 0xffff_fffe, 0, 3];
            run(&mut w, |a| {
                let (positive, loop_top, end) = (a.label(), a.label(), a.label());
                a.movsd_x_mem(Xmm::Xmm0, Reg::Rbx, 0);
                a.movq_r_x(Reg::Rdx, Xmm::Xmm0);
                a.test_rr(Reg::Rdx, Reg::Rdx);
                a.jcc(Cond::Ge, positive);
                a.mov_mem_imm32(Reg::Rbx, 8, 1);
                a.bind(positive);
                // `Rdx` is wide on both ways here.
                a.mov_mem_r(Reg::Rbx, 16, Reg::Rdx);
                a.mov32_r_mem(Reg::Rcx, Reg::Rbx, 24);
                a.cvtsi2sd64(Xmm::Xmm1, Reg::Rcx);
                a.movsd_mem_x(Reg::Rbx, 32, Xmm::Xmm1);
                a.bind(loop_top);
                a.sub_mem_imm32(Reg::Rbx, 40, 1);
                a.jcc(Cond::Le, end);
                a.jmp(loop_top);
                a.bind(end);
            });
            assert_eq!(w[1], negative, "{x}");
            assert_eq!(w[2], x.to_bits());
            assert_eq!(f64::from_bits(w[4]), 4_294_967_294.0);
            assert_eq!(w[5] as i64, -1);
        }
    }

    /// A function that keeps nothing but `RBP`, called from one that keeps all.
    #[test]
    fn light_functions_find_the_registers_of_the_caller() {
        let mut a = Asm::new();
        a.push(Reg::Rbp);
        a.mov_rr(Reg::Rbp, Reg::Rsp);
        a.sub_r_imm32(Reg::Rsp, 16);
        let few = a.label();
        a.cmp32_r_imm(Reg::Rdx, 5);
        a.jcc(Cond::Be, few);
        a.mov_r_mem(Reg::Rax, Reg::Rsi, 0);
        a.mov_mem_r(Reg::Rdi, 8, Reg::Rax);
        a.mov_ptr_r(Reg::Rdi, 16, Reg::R14);
        a.mov_ptr_r(Reg::Rdi, 24, Reg::R15);
        a.bind(few);
        a.mov32_r_imm(Reg::Rax, 77);
        a.mov_rr(Reg::Rsp, Reg::Rbp);
        a.pop(Reg::Rbp);
        a.mov_rr(Reg::Rdi, Reg::Rax);
        a.ret();
        let light = CodeBuf::from_bytes(&a.finish().unwrap()).unwrap();
        let mut w = [3, 0, 0, 0, 0];
        run(&mut w, |a| {
            a.mov32_r_imm(Reg::Rax, 9);
            a.mov_rr(Reg::R15, Reg::Rax);
            a.mov_rr(Reg::Rdi, Reg::Rbx);
            a.mov_rr(Reg::Rsi, Reg::Rbx);
            a.mov32_r_imm(Reg::Rdx, 6);
            a.mov_r_address(Reg::Rax, light.entry(0) as usize);
            a.call_r(Reg::Rax);
            a.mov_mem_r(Reg::Rbx, 32, Reg::Rax);
        });
        assert_eq!(w[1], 3);
        assert_eq!(w[2], w.as_ptr() as u64);
        assert_eq!([w[3], w[4] & 0xffff_ffff], [9, 77]);
    }

    /// Every scratch register in use at once, and stores with an index.
    #[test]
    fn borrowed_registers_come_back() {
        let mut w = [0u64; 12];
        run(&mut w, |a| {
            for (r, imm) in [(Reg::Rax, 1), (Reg::Rcx, 2), (Reg::Rdx, 3), (Reg::Rsi, 4)] {
                a.mov32_r_imm(r, imm);
                a.add_r_imm32(r, 10);
            }
            a.mov_rr(Reg::R8, Reg::Rbx);
            a.add_r_imm32(Reg::R8, 8);
            a.mov8_sib_r(Reg::R8, Reg::Rsi, 1, -8, Reg::Rsi);
            a.mov_sib_r(Reg::R8, Reg::Rcx, 4, 0, Reg::Rsi);
            a.mov_r_sib(Reg::R9, Reg::R8, Reg::Rcx, 4, 0);
            a.mov_mem_r(Reg::R14, 0, Reg::R9);
            a.mov_mem_r(Reg::Rbx, 64, Reg::Rax);
            a.mov_mem_r(Reg::Rbx, 72, Reg::Rcx);
            a.mov_mem_r(Reg::Rbx, 80, Reg::Rdx);
        });
        assert_eq!(w[0], 14);
        assert_eq!(w[1], 14 << 48);
        assert_eq!(w[7], 14);
        assert_eq!(w[8..11], [11, 12, 13]);
    }
}
