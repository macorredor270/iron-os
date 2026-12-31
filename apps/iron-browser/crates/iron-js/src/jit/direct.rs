//! Calls from compiled code to compiled code, without anything in between.
//!
//! What a function needs to be called that way is emitted apart from its body:
//! it keeps what the context says of the caller in a [`Call`] on the machine's
//! stack, puts the callee's there, copies the arguments to registers that are on
//! the stack too, and runs the body as Rust would. When the body gives up, Rust
//! takes over in `helper_leave`.

use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::mem::offset_of;

use crate::bytecode::{Chunk, FunctionProto, Op};
use crate::jit::asm::{Asm, Cond, Label, Reg, Xmm};
use crate::jit::compile::CompiledChunk;
use crate::jit::mem::CodeBuf;
use crate::jit::{
    JitContext, JitHelpers, JitVal, MAX_JIT_CALL_DEPTH, TAG_NULL, TAG_OBJ, TAG_OTHER, TAG_UNDEF,
};
use crate::value::ScopeEnv;
use crate::value::layout;

/// What it returns when it did nothing: the caller goes the long way.
pub(super) const NOT_THIS_WAY: i32 = 0xfe;

/// How a function is called: just so, with a `this` that is before it, or by
/// `new`, the object in the context where results go.
pub(super) const PLAIN: u32 = 0;
pub(super) const METHOD: u32 = 1;
pub(super) const MAKES: u32 = 2;

/// The caller's side of a context, while a function it called runs.
#[repr(C)]
pub(crate) struct Call {
    pub(super) prev: *const Call,
    pub(super) chunk: *const Chunk,
    env: *const ScopeEnv,
    /// The bits of an `Option<Rc<ScopeEnv>>`.
    env_rc: *const u8,
    pub(super) direct: *const Direct,
    /// How many values were held.
    pub(super) mark: usize,
    this_bits: u64,
    this_tag: u32,
    hops_bias: u32,
    /// The function called.
    pub(super) id: u32,
    /// One of the ways below.
    pub(super) how: u32,
}

/// How to call a function.
pub(crate) struct Direct {
    /// Once it is made.
    code: Option<CodeBuf>,
    pub(super) compiled: Rc<CompiledChunk>,
    /// The one that keeps it.
    pub(super) chunk: *const Chunk,
    /// The types its registers start with, eight in each.
    tags: Vec<u64>,
    /// The slot of the first parameter, and how many there are.
    pub(super) params: (usize, usize),
    pub(super) itself: Option<u16>,
    pub(super) is_arrow: bool,
}

impl Direct {
    pub(super) fn entry(&self) -> *const u8 {
        let none = core::ptr::null();
        self.code.as_ref().map_or(none, |code| code.entry(0))
    }

    /// `None` when the function needs more than this can do.
    pub(super) fn new(proto: &FunctionProto, compiled: &Rc<CompiledChunk>) -> Option<Rc<Direct>> {
        let chunk = &proto.chunk;
        let n = usize::from(chunk.n_locals);
        let first = if proto.is_arrow { 0 } else { 3 };
        let mut tags = vec![[TAG_UNDEF; 8]; n.div_ceil(8)];
        let mut starts = |slot: u16, tag: u8| {
            let slot = usize::from(slot);
            if slot < n {
                tags[slot / 8][slot % 8] = tag;
            }
        };
        for &slot in &chunk.let_slots {
            starts(slot, TAG_OTHER);
        }
        if let Some(slot) = proto.itself {
            starts(slot, TAG_OBJ);
        }
        let mut made = Rc::new(Direct {
            code: None,
            compiled: compiled.clone(),
            chunk: Rc::as_ptr(chunk),
            tags: tags.into_iter().map(u64::from_le_bytes).collect(),
            params: (first, usize::from(chunk.n_params)),
            itself: proto.itself,
            is_arrow: proto.is_arrow,
        });
        // Its address goes into the code: it stays where it is.
        let code = Emitter {
            asm: Asm::new(),
            frame: size_of::<Call>().next_multiple_of(16) as i32,
        }
        .emit(proto, &made)?;
        Rc::get_mut(&mut made)?.code = Some(code);
        Some(made)
    }
}

struct Emitter {
    asm: Asm,
    /// How far under `RBP` the [`Call`] starts.
    frame: i32,
}

/// Where a field of the context is, from `RBX`.
macro_rules! ctx {
    ($field:ident) => {
        offset_of!(JitContext, $field) as i32
    };
}

impl Emitter {
    fn helper(&mut self, at: usize) {
        self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rbx, ctx!(helpers));
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rax, at as i32);
        self.asm.call_r(Reg::Rax);
    }

    /// Leaves with the answer in `RAX`.
    fn leave(&mut self) {
        self.asm.mov_rr(Reg::Rsp, Reg::Rbp);
        self.asm.pop(Reg::Rbp);
        // Where the C convention of AArch64 has it.
        self.asm.mov_rr(Reg::Rdi, Reg::Rax);
        self.asm.ret();
    }

    /// `this` for a call the way `RCX` says of the function at `RSI`: its type to
    /// `RAX`, its bits to `XMM0`.
    fn this(&mut self, proto: &FunctionProto, needs_env: bool, bail: Label) {
        const BITS: i32 = -(size_of::<JitVal>() as i32);
        const TAG: i32 = BITS + offset_of!(JitVal, tag) as i32;
        let looks = needs_env || proto.chunk.code.contains(&Op::This);
        let as_given = proto.strict || !looks;
        let [none, done] = [self.asm.label(), self.asm.label()];
        if !proto.is_arrow {
            let called = self.asm.label();
            self.asm.cmp32_r_imm(Reg::Rcx, MAKES as i32);
            self.asm
                .jcc(Cond::Ne, if proto.is_class { bail } else { called });
            self.asm.movsd_x_mem(Xmm::Xmm0, Reg::Rbx, ctx!(ret_bits));
            self.asm.mov32_r_imm(Reg::Rax, TAG_OBJ.into());
            self.asm.jmp(done);
            self.asm.bind(called);
            self.asm.test32_rr(Reg::Rcx, Reg::Rcx);
            self.asm.jcc(Cond::E, none);
            self.asm.movsd_x_mem(Xmm::Xmm0, Reg::Rsi, BITS);
            self.asm.movzx8_r_mem(Reg::Rax, Reg::Rsi, TAG);
            if as_given {
                self.asm.jmp(done);
            } else {
                self.asm.cmp32_r_imm(Reg::Rax, TAG_OBJ.into());
                self.asm.jcc(Cond::E, done);
                self.asm.cmp32_r_imm(Reg::Rax, TAG_UNDEF.into());
                self.asm.jcc(Cond::B, bail);
                self.asm.cmp32_r_imm(Reg::Rax, TAG_NULL.into());
                self.asm.jcc(Cond::A, bail);
            }
            self.asm.bind(none);
        }
        if proto.is_arrow || as_given {
            let tag = if proto.is_arrow { TAG_OTHER } else { TAG_UNDEF };
            self.asm.xorpd(Xmm::Xmm0, Xmm::Xmm0);
            self.asm.mov32_r_imm(Reg::Rax, tag.into());
        } else {
            self.asm.movsd_x_mem(Xmm::Xmm0, Reg::Rbx, ctx!(global_bits));
            self.asm.movzx8_r_mem(Reg::Rax, Reg::Rbx, ctx!(global_tag));
        }
        self.asm.bind(done);
    }

    /// In: `RDI` the function, `RSI` its slot (the arguments go on from there),
    /// `RDX` how many, `RCX` the way it is called. Out: `RAX` the type
    /// of the result, whose bits are in the context; what `helper_call` says
    /// otherwise.
    fn emit(mut self, proto: &FunctionProto, direct: &Direct) -> Option<CodeBuf> {
        const SLOT: i32 = size_of::<JitVal>() as i32;
        const TAG: i32 = offset_of!(JitVal, tag) as i32;
        let compiled = &direct.compiled;
        let frame = -self.frame;
        macro_rules! call {
            ($field:ident) => {
                frame + offset_of!(Call, $field) as i32
            };
        }
        let n = usize::from(proto.chunk.n_locals);
        let bytes = n.next_multiple_of(8) as i32;
        let dirty = frame - bytes;
        let tags = dirty - bytes;
        let regs = tags - 8 * n as i32;
        let [bail, slow, back] = core::array::from_fn(|_| self.asm.label());

        self.asm.push(Reg::Rbp);
        self.asm.mov_rr(Reg::Rbp, Reg::Rsp);
        self.asm
            .sub_r_imm32(Reg::Rsp, (-regs as u32).next_multiple_of(16) as i32);
        self.asm.sub_mem_imm32(Reg::Rbx, ctx!(steps_left), 8);
        self.asm.jcc(Cond::Le, bail);
        self.asm.mov32_mem_r(Reg::Rbp, call!(how), Reg::Rcx);
        // The environment around the function.
        let none = self.asm.label();
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rdi, layout::ENV as i32);
        self.asm.test_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::E, none);
        self.asm.add_r_imm32(Reg::Rax, layout::COUNTED as i32);
        self.asm.bind(none);
        self.asm.mov_ptr_r(Reg::Rbp, call!(env), Reg::Rax);
        self.asm.mov_r_ptr(Reg::Rdi, Reg::Rbx, ctx!(nest));
        self.asm.mov32_r_mem(Reg::Rax, Reg::Rdi, 0);
        self.asm.cmp32_r_imm(Reg::Rax, MAX_JIT_CALL_DEPTH as i32);
        self.asm.jcc(Cond::Ae, bail);
        self.this(proto, compiled.needs_env, bail);

        // Nothing stops it from here on.
        self.asm.movzx8_r_mem(Reg::Rcx, Reg::Rbx, ctx!(this_tag));
        self.asm.mov32_mem_r(Reg::Rbp, call!(this_tag), Reg::Rcx);
        self.asm.mov8_mem_r(Reg::Rbx, ctx!(this_tag), Reg::Rax);
        self.asm.movsd_x_mem(Xmm::Xmm1, Reg::Rbx, ctx!(this_bits));
        self.asm.movsd_mem_x(Reg::Rbp, call!(this_bits), Xmm::Xmm1);
        self.asm.movsd_mem_x(Reg::Rbx, ctx!(this_bits), Xmm::Xmm0);
        self.asm.mov32_r_mem(Reg::Rax, Reg::Rdi, 0);
        self.asm.add_r_imm32(Reg::Rax, 1);
        self.asm.mov32_mem_r(Reg::Rdi, 0, Reg::Rax);

        self.asm.mov_r_ptr(Reg::Rax, Reg::Rbx, ctx!(chunk));
        self.asm.mov_ptr_r(Reg::Rbp, call!(chunk), Reg::Rax);
        self.asm.mov_r_address(Reg::Rax, direct.chunk as usize);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(chunk), Reg::Rax);
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rbx, ctx!(calls));
        self.asm.mov_ptr_r(Reg::Rbp, call!(prev), Reg::Rax);
        self.asm.lea_r_mem(Reg::Rax, Reg::Rbp, frame);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(calls), Reg::Rax);
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rbx, ctx!(env_rc));
        self.asm.mov_ptr_r(Reg::Rbp, call!(env_rc), Reg::Rax);
        self.asm.mov32_r_imm(Reg::Rax, 0);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(env_rc), Reg::Rax);
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rbx, ctx!(env));
        self.asm.mov_r_ptr(Reg::Rcx, Reg::Rbp, call!(env));
        self.asm.mov_ptr_r(Reg::Rbp, call!(env), Reg::Rax);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(env), Reg::Rcx);
        self.asm.mov32_r_mem(Reg::Rax, Reg::Rbx, ctx!(hops_bias));
        self.asm.mov32_mem_r(Reg::Rbp, call!(hops_bias), Reg::Rax);
        self.asm.mov32_mem_imm(Reg::Rbx, ctx!(hops_bias), 1);
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rbx, ctx!(held));
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rax, 0);
        self.asm.mov_ptr_r(Reg::Rbp, call!(mark), Reg::Rax);
        self.asm
            .mov_r_address(Reg::Rax, core::ptr::from_ref(direct) as usize);
        self.asm.mov_ptr_r(Reg::Rbp, call!(direct), Reg::Rax);
        self.asm.mov32_r_mem(Reg::Rax, Reg::Rsi, 0);
        self.asm.mov32_mem_r(Reg::Rbp, call!(id), Reg::Rax);

        // The registers. Comparisons look at the bits of `undefined` too.
        let (first, count) = direct.params;
        for slot in 0..n as i32 {
            self.asm.mov_mem_imm32(Reg::Rbp, regs + slot * 8, 0);
        }
        if n > 0 {
            self.asm
                .mov_r_address(Reg::Rdi, direct.tags.as_ptr() as usize);
        }
        for at in (0..bytes).step_by(8) {
            self.asm.movsd_x_mem(Xmm::Xmm0, Reg::Rdi, at);
            self.asm.movsd_mem_x(Reg::Rbp, tags + at, Xmm::Xmm0);
            self.asm.mov_mem_imm32(Reg::Rbp, dirty + at, 0);
        }
        if let Some(slot) = direct.itself.map(i32::from).filter(|at| *at < n as i32) {
            self.asm.mov_mem_r(Reg::Rbp, regs + slot * 8, Reg::Rax);
        }
        let given = self.asm.label();
        for at in 0..count.min(n.saturating_sub(first)) as i32 {
            let slot = first as i32 + at;
            let from = SLOT * (at + 1);
            self.asm.cmp32_r_imm(Reg::Rdx, at);
            self.asm.jcc(Cond::Be, given);
            self.asm.movsd_x_mem(Xmm::Xmm0, Reg::Rsi, from);
            self.asm.movzx8_r_mem(Reg::Rax, Reg::Rsi, from + TAG);
            self.asm.movsd_mem_x(Reg::Rbp, regs + slot * 8, Xmm::Xmm0);
            self.asm.mov8_mem_r(Reg::Rbp, tags + slot, Reg::Rax);
        }
        self.asm.bind(given);
        self.asm.lea_r_mem(Reg::Rax, Reg::Rbp, regs);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(regs), Reg::Rax);
        self.asm.lea_r_mem(Reg::Rax, Reg::Rbp, tags);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(tags), Reg::Rax);
        self.asm.lea_r_mem(Reg::Rax, Reg::Rbp, dirty);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(dirty), Reg::Rax);
        self.asm
            .mov_r_address(Reg::Rax, compiled.consts.as_ptr() as usize);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(consts), Reg::Rax);
        if compiled.needs_env {
            self.helper(offset_of!(JitHelpers, enter));
        }

        self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
        let body = compiled.code.entry(compiled.entry_offset);
        self.asm.mov_r_address(Reg::Rsi, body as usize);
        self.asm
            .mov_r_address(Reg::Rax, compiled.code.entry(0) as usize);
        self.asm.call_r(Reg::Rax);

        self.asm.mov32_r_mem(Reg::Rax, Reg::Rbx, ctx!(status));
        self.asm.test32_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::Ne, slow);
        if compiled.needs_env {
            self.helper(offset_of!(JitHelpers, drop_env));
        }
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rbx, ctx!(held));
        self.asm.mov32_r_mem(Reg::Rax, Reg::Rax, 0);
        self.asm.mov32_r_mem(Reg::Rcx, Reg::Rbp, call!(mark));
        self.asm.cmp32_rr(Reg::Rax, Reg::Rcx);
        self.asm.jcc(Cond::Ne, slow);
        self.asm.movzx8_r_mem(Reg::Rax, Reg::Rbx, ctx!(ret_tag));

        // The caller's side again.
        self.asm.bind(back);
        self.asm.movsd_x_mem(Xmm::Xmm0, Reg::Rbp, call!(this_bits));
        self.asm.movsd_mem_x(Reg::Rbx, ctx!(this_bits), Xmm::Xmm0);
        self.asm.mov32_r_mem(Reg::Rcx, Reg::Rbp, call!(this_tag));
        self.asm.mov8_mem_r(Reg::Rbx, ctx!(this_tag), Reg::Rcx);
        self.asm.mov32_r_mem(Reg::Rcx, Reg::Rbp, call!(hops_bias));
        self.asm.mov32_mem_r(Reg::Rbx, ctx!(hops_bias), Reg::Rcx);
        for (from, to) in [
            (call!(chunk), ctx!(chunk)),
            (call!(prev), ctx!(calls)),
            (call!(env), ctx!(env)),
            (call!(env_rc), ctx!(env_rc)),
        ] {
            self.asm.mov_r_ptr(Reg::Rcx, Reg::Rbp, from);
            self.asm.mov_ptr_r(Reg::Rbx, to, Reg::Rcx);
        }
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(regs), Reg::R12);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(tags), Reg::R13);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(consts), Reg::R14);
        self.asm.mov_ptr_r(Reg::Rbx, ctx!(dirty), Reg::R15);
        self.asm.mov_r_ptr(Reg::Rdi, Reg::Rbx, ctx!(nest));
        self.asm.mov32_r_mem(Reg::Rcx, Reg::Rdi, 0);
        self.asm.sub_r_imm32(Reg::Rcx, 1);
        self.asm.mov32_mem_r(Reg::Rdi, 0, Reg::Rcx);
        self.leave();

        self.asm.bind(slow);
        self.asm.lea_r_mem(Reg::Rsi, Reg::Rbp, frame);
        self.helper(offset_of!(JitHelpers, leave));
        self.asm.jmp(back);

        self.asm.bind(bail);
        self.asm.mov32_r_imm(Reg::Rax, NOT_THIS_WAY as u32);
        self.leave();
        CodeBuf::from_bytes(&self.asm.finish()?)
    }
}
