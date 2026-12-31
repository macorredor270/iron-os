//! Functions that Rust calls, once or many times, as compiled code would: by
//! the entry [`direct`] makes, through a context that is set up only once.

use alloc::rc::Rc;
use core::mem::{MaybeUninit, offset_of};

use crate::bytecode::FunctionProto;
use crate::jit::asm::{Asm, Reg};
use crate::jit::direct;
use crate::jit::mem::CodeBuf;
use crate::jit::{
    HELPERS, JitContext, JitVal, MAX_JIT_CALL_DEPTH, MAX_SPILL, Ready, STATUS_DEOPT, TAG_OTHER,
    TAG_UNDEF, decode, encode, table, takes_lists,
};
use crate::value::layout;
use crate::value::{ObjId, Value};
use crate::vm::{Engine, Unwind};

/// Most arguments a call takes from here.
const MOST: usize = 4;

/// What [`door`] is told.
#[repr(C)]
struct Going {
    code: *const u8,
    function: *const u8,
    slots: *const JitVal,
    count: u32,
    how: u32,
}

type Door = extern "C" fn(*mut JitContext, *const Going) -> u32;

/// The way in from Rust to the entry of any function.
pub(crate) fn door() -> Option<CodeBuf> {
    let kept = [Reg::Rbp, Reg::Rbx, Reg::R12, Reg::R13, Reg::R14, Reg::R15];
    let mut asm = Asm::new();
    kept.iter().for_each(|reg| asm.push(*reg));
    asm.mov_rr(Reg::Rbp, Reg::Rsp);
    asm.sub_r_imm32(Reg::Rsp, 24);
    asm.mov_rr(Reg::Rbx, Reg::Rdi);
    // The entry leaves them in the context when it is done.
    for (reg, at) in [
        (Reg::R12, offset_of!(JitContext, regs)),
        (Reg::R13, offset_of!(JitContext, tags)),
        (Reg::R14, offset_of!(JitContext, consts)),
        (Reg::R15, offset_of!(JitContext, dirty)),
    ] {
        asm.mov_r_ptr(reg, Reg::Rbx, at as i32);
    }
    asm.mov_r_ptr(Reg::Rax, Reg::Rsi, offset_of!(Going, code) as i32);
    asm.mov_r_ptr(Reg::Rdi, Reg::Rsi, offset_of!(Going, function) as i32);
    asm.mov32_r_mem(Reg::Rdx, Reg::Rsi, offset_of!(Going, count) as i32);
    asm.mov32_r_mem(Reg::Rcx, Reg::Rsi, offset_of!(Going, how) as i32);
    asm.mov_r_ptr(Reg::Rsi, Reg::Rsi, offset_of!(Going, slots) as i32);
    asm.call_r(Reg::Rax);
    asm.mov_rr(Reg::Rsp, Reg::Rbp);
    kept.iter().rev().for_each(|reg| asm.pop(*reg));
    // Where the C convention of AArch64 has it.
    asm.mov_rr(Reg::Rdi, Reg::Rax);
    asm.ret();
    CodeBuf::from_bytes(&asm.finish()?)
}

/// How a call from here went.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Went {
    /// It is for somebody else, and nothing is done.
    Nowhere,
    /// Its result is given.
    Well,
    /// What it threw is in [`Quick::thrown`].
    Wrong,
}

/// A function ready to be called from Rust again and again.
pub(crate) struct Quick {
    ctx: JitContext,
    proto: Rc<FunctionProto>,
    id: ObjId,
    how: u32,
    words: layout::Words,
    /// `this`, the function and the arguments.
    slots: [JitVal; 2 + MOST],
    spill: MaybeUninit<[JitVal; MAX_SPILL]>,
}

impl Quick {
    /// `None` if the function is not compiled yet, or cannot be called so. With
    /// `made`, `this` is the object that a constructor fills.
    #[inline]
    pub(crate) fn new(engine: &mut Engine, id: ObjId, this: &Value, made: bool) -> Option<Quick> {
        let raw = match made {
            true => engine.jit_constructor_raw(id)?,
            false => engine.jit_simple_closure_raw(id)?,
        };
        // SAFETY: the function keeps it.
        let proto = unsafe { &*raw.0 };
        if takes_lists(proto) || !engine.jit_can_nest(MAX_JIT_CALL_DEPTH as usize) {
            return None;
        }
        let words = Ready::of(proto)?.0.words;
        let proto = engine.jit_proto(id)?;
        let (bits, tag) = encode(&mut engine.jit_held, this);
        let how = match () {
            () if made => direct::MAKES,
            () if tag == TAG_UNDEF => direct::PLAIN,
            () => direct::METHOD,
        };
        if tag == TAG_OTHER {
            return None;
        }
        let (global_bits, global_tag) = engine.jit_global_this_encoded();
        let nowhere = core::ptr::null_mut();
        let mut quick = Quick {
            ctx: JitContext {
                regs: nowhere,
                tags: nowhere.cast(),
                consts: core::ptr::null(),
                dirty: nowhere.cast(),
                spill: nowhere.cast(),
                helpers: &HELPERS,
                steps_left: 0,
                exit_ip: 0,
                ret_bits: 0,
                this_bits: 0,
                exit_depth: 0,
                status: STATUS_DEOPT,
                ret_tag: TAG_UNDEF,
                this_tag: TAG_UNDEF,
                // These are the engine's: each call puts them there.
                objects: core::ptr::null(),
                flags: core::ptr::null(),
                held: core::ptr::null(),
                nest: nowhere.cast(),
                calls: core::ptr::null(),
                global: engine.jit_global_object_id(),
                stamp: core::ptr::null(),
                global_bits,
                global_tag,
                engine: nowhere.cast(),
                // Under the functions that run there is a built-in, which
                // nobody asks for.
                chunk: Rc::as_ptr(&proto.chunk),
                env: core::ptr::null(),
                env_rc: None,
                hops_bias: 1,
                generic: true,
                call_depth: 0,
                pending_val: None,
                pending_err: None,
                lend: false,
                handed: alloc::vec::Vec::new(),
            },
            proto,
            id,
            how,
            words,
            slots: [JitVal::default(); 2 + MOST],
            spill: MaybeUninit::uninit(),
        };
        (quick.slots[0].bits, quick.slots[0].tag) = (bits, tag);
        (quick.slots[1].bits, quick.slots[1].tag) = (u64::from(id), crate::jit::TAG_OBJ);
        Some(quick)
    }

    /// The context, which stays where it is as long as the engine knows of it.
    pub(crate) fn context(&self) -> *const JitContext {
        &raw const self.ctx
    }

    pub(crate) fn thrown(&mut self) -> Unwind {
        let nothing = || Unwind::Throw(Value::Undefined);
        self.ctx.pending_err.take().unwrap_or_else(nothing)
    }

    /// Where the function is called, if it is compiled now.
    #[cold]
    #[inline(never)]
    fn compiled(&self) -> Option<core::ptr::NonNull<u8>> {
        Ready::of(&self.proto)?.open(&self.proto);
        self.proto.chunk.jit.direct.get()
    }

    /// Calls it. An answer is small and the result goes to its place, as this is
    /// what loops over lists do.
    #[inline]
    pub(crate) fn call(&mut self, engine: &mut Engine, args: &[Value], out: &mut Value) -> Went {
        let known = self.proto.chunk.jit.direct.get();
        // Not made yet, or compiled again since.
        let (Some(code), Some(door)) = (known.or_else(|| self.compiled()), engine.jit_door())
        else {
            return Went::Nowhere;
        };
        let left = engine.jit_steps_left();
        if left <= 16 {
            return Went::Nowhere;
        }
        let mark = engine.jit_held.len();
        let args = &args[..args.len().min(self.proto.chunk.n_params.into())];
        if args.len() > MOST {
            return Went::Nowhere;
        }
        for (slot, value) in self.slots[2..].iter_mut().zip(args) {
            (slot.bits, slot.tag) = encode(&mut engine.jit_held, value);
            if slot.tag == TAG_OTHER {
                engine.jit_held.truncate(mark);
                return Went::Nowhere;
            }
        }
        let function = (&raw const engine.heap.objects[self.id as usize]).cast();
        let outer = core::mem::replace(&mut engine.collectable, false);
        // By way of this very borrow, or what the call does to the engine would
        // go unseen here: the compiler takes `engine` for the only way to it.
        let shared: *mut Engine = engine;
        // SAFETY: `shared` is `engine`, which nothing else uses until the call.
        unsafe {
            self.ctx.engine = shared;
            self.ctx.objects = table(&raw const (*shared).heap.objects, self.words.pointer);
            self.ctx.flags = table(&raw const (*shared).heap.flags, self.words.pointer);
            self.ctx.held = table(&raw const (*shared).jit_held, self.words.len);
            self.ctx.nest = &raw mut (*shared).jit_depth;
            self.ctx.stamp = &raw const (*shared).lexical_stamp;
        }
        self.ctx.steps_left = left;
        self.ctx.spill = self.spill.as_mut_ptr().cast();
        if self.how == direct::MAKES {
            self.ctx.ret_bits = self.slots[0].bits;
        }
        let going = Going {
            code: code.as_ptr(),
            function,
            slots: &raw const self.slots[1],
            count: args.len() as u32,
            how: self.how,
        };
        // SAFETY: `door` made it for these arguments, and `Direct` the entry.
        let enter: Door = unsafe { core::mem::transmute(door) };
        let tag = enter(&mut self.ctx, &going);
        engine.collectable = outer;
        engine.jit_sync_steps_left(self.ctx.steps_left);
        let went = if tag == direct::NOT_THIS_WAY as u32 {
            Went::Nowhere
        } else if tag != 0xff {
            let bits = self.ctx.ret_bits;
            *out = decode(&engine.jit_held, &self.proto.chunk, bits, tag as u8);
            Went::Well
        } else if self.ctx.pending_err.is_some() {
            Went::Wrong
        } else {
            *out = self.ctx.pending_val.take().unwrap_or(Value::Undefined);
            Went::Well
        };
        if engine.jit_held.len() != mark {
            engine.jit_held.truncate(mark);
        }
        went
    }
}
