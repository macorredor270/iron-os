//! Native baseline JIT compiler and runtime bridge for `iron-js`.
//!
//! Written 100% from scratch in `#![no_std]` + `alloc` Rust with W^X
//! executable memory (`mmap` RW -> emit -> `mprotect` RX). One compiler, one
//! assembler per architecture (x86-64, x86-32 and AArch64); it compiles out to a
//! zero-cost stub elsewhere.

#[cfg(jit)]
#[cfg_attr(target_arch = "aarch64", path = "asm_a64.rs")]
#[cfg_attr(target_arch = "x86", path = "asm_x86.rs")]
mod asm;
// The AArch64 encoder, checked from the host.
#[cfg(all(test, target_arch = "x86_64"))]
#[allow(dead_code)]
mod asm_a64;
#[cfg(jit)]
mod calls;
#[cfg(jit)]
mod compile;
#[cfg(jit)]
mod direct;
#[cfg(jit)]
mod mem;
#[cfg(jit)]
pub(crate) use calls::{Quick, Went, door};
#[cfg(jit)]
pub(crate) use compile::{Guard, State};
#[cfg(jit)]
pub(crate) use mem::CodeBuf;

#[cfg(jit)]
use crate::bytecode::{Chunk, Constant};
#[cfg(jit)]
use crate::units::Text;
#[cfg(jit)]
use crate::value::{ALL, Proto, ScopeEnv, Slot, Value};
use crate::vm::{Engine, Exit, Frame, Unwind};

#[cfg(jit)]
use alloc::boxed::Box;
#[cfg(jit)]
use alloc::rc::Rc;
#[cfg(jit)]
use alloc::vec;
#[cfg(jit)]
use alloc::vec::Vec;
#[cfg(jit)]
use core::cell::{Cell, RefCell};

/// Value tags shared between x86-64 machine code and Rust helpers.
#[cfg(jit)]
pub(crate) const TAG_OTHER: u8 = 0;
#[cfg(jit)]
pub(crate) const TAG_NUM: u8 = 1;
#[cfg(jit)]
pub(crate) const TAG_OBJ: u8 = 2;
#[cfg(jit)]
pub(crate) const TAG_BOOL: u8 = 3;
#[cfg(jit)]
pub(crate) const TAG_UNDEF: u8 = 4;
#[cfg(jit)]
pub(crate) const TAG_NULL: u8 = 5;
#[cfg(jit)]
pub(crate) const TAG_STR_CONST: u8 = 6;
/// Any other value (a text made at run time, a BigInt): an index into what the
/// engine holds while compiled code runs.
#[cfg(jit)]
pub(crate) const TAG_HELD: u8 = 7;

/// Exit status codes written by JIT epilogue into [`JitContext::status`].
#[cfg(jit)]
pub(crate) const STATUS_RETURN: u32 = 0;
#[cfg(jit)]
pub(crate) const STATUS_DEOPT: u32 = 1;
#[cfg(jit)]
pub(crate) const STATUS_STEP_LIMIT: u32 = 2;

/// Number of calls or backward loop jumps before compiling a [`Chunk`].
#[cfg(jit)]
// Tests build with `IRON_JIT_EAGER` set, to compile everything at once.
const TIER_UP: u16 = if option_env!("IRON_JIT_EAGER").is_some() {
    1
} else {
    16
};

/// Maximum native JIT-to-JIT call nesting depth before falling back to VM frames.
#[cfg(jit)]
const MAX_JIT_CALL_DEPTH: u32 = 128;

/// As many calls of compiled code from built-in functions.
#[cfg(jit)]
const NATIVE_DEPTH: usize = MAX_JIT_CALL_DEPTH as usize;

/// Maximum stack-resident locals for zero-allocation direct JIT function calls.
#[cfg(jit)]
const FAST_LOCALS: usize = 96;

/// Maximum virtual stack slots supported by the baseline JIT.
#[cfg(jit)]
const MAX_SPILL: usize = 96;

/// Maximum deopts before disabling JIT for a chunk (avoids thrashing).
#[cfg(jit)]
const MAX_DEOPTS: u8 = 16;

/// Compiles again at most this often to widen what met other types.
#[cfg(jit)]
const MAX_COMPILES: u8 = 6;

/// Most values held for compiled code; then the interpreter takes over.
#[cfg(jit)]
const MAX_HELD: usize = 1 << 15;

/// What the slot has compiled, once it tried.
#[cfg(jit)]
type Compiled = Option<Rc<compile::CompiledChunk>>;

/// Per-[`Chunk`] JIT hotness counter and cached compiled code.
#[derive(Default)]
pub(crate) struct JitSlot {
    #[cfg(jit)]
    hits: Cell<u16>,
    #[cfg(jit)]
    deopts: Cell<u8>,
    #[cfg(jit)]
    compiles: Cell<u8>,
    /// Calls of it that compiled code left to the interpreter below.
    #[cfg(jit)]
    lent: Cell<u8>,
    /// Operators that met something other than numbers.
    #[cfg(jit)]
    wide: RefCell<Vec<u32>>,
    #[cfg(jit)]
    compiled: RefCell<Option<Compiled>>,
    /// Where compiled code calls this one, once it can; and all that was ever
    /// made for that, some of which may be running.
    #[cfg(jit)]
    direct: Cell<Option<core::ptr::NonNull<u8>>>,
    #[cfg(jit)]
    directs: RefCell<Vec<Rc<direct::Direct>>>,
}

impl Clone for JitSlot {
    fn clone(&self) -> JitSlot {
        JitSlot::default()
    }
}

impl core::fmt::Debug for JitSlot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("JitSlot")
    }
}

impl PartialEq for JitSlot {
    fn eq(&self, _other: &JitSlot) -> bool {
        true
    }
}

#[cfg(jit)]
impl JitSlot {
    /// Where it says how to be called.
    const DIRECT: usize = core::mem::offset_of!(JitSlot, direct);

    #[inline(always)]
    fn bump(&self) -> bool {
        if self.deopts.get() >= MAX_DEOPTS {
            return false;
        }
        let n = self.hits.get();
        if n >= TIER_UP {
            return true;
        }
        self.hits.set(n + 1);
        n + 1 >= TIER_UP
    }

    /// Whether compiled code that calls this one, which is not compiled, should
    /// stop for it: a function that runs only a few times may well be the one
    /// that does all the work, and garbage is only collected below.
    pub(crate) fn lend(&self) -> bool {
        const MOST: u8 = 64;
        let n = self.lent.get();
        self.lent.set((n + 1).min(MOST));
        n < MOST
    }

    /// Compiled code gave up at `ip`. An operator that met other types is
    /// compiled again to take any.
    /// With `promoted` globals in registers it cannot run any instruction:
    /// the next code has none.
    fn note_deopt(&self, chunk: &Chunk, ip: usize, promoted: bool) {
        if chunk.code.get(ip) == Some(&crate::bytecode::Op::Throw) {
            return;
        }
        self.deopts.set(self.deopts.get().saturating_add(1));
        if self.deopts.get() >= MAX_DEOPTS {
            self.direct.set(None);
        }
        let mut found = compile::operators_at(chunk, ip);
        if found.is_empty() && promoted {
            found.push(u32::MAX);
        }
        if found.is_empty() || self.compiles.get() >= MAX_COMPILES {
            return;
        }
        let mut wide = self.wide.borrow_mut();
        let known = wide.len();
        for at in found {
            if !wide.contains(&at) {
                wide.push(at);
            }
        }
        if wide.len() > known {
            self.deopts.set(0);
            self.compiled.replace(None);
            self.direct.set(None);
        }
    }

    #[inline(always)]
    fn get_or_compile(&self, chunk: &Chunk) -> Compiled {
        if let Some(done) = &*self.compiled.borrow() {
            return done.clone();
        }
        self.compiles.set(self.compiles.get() + 1);
        let made = compile::compile_chunk(chunk, &self.wide.borrow()).map(Rc::new);
        self.compiled.replace(Some(made.clone()));
        made
    }
}

/// One 16-byte tagged slot on the JIT virtual operand stack.
#[cfg(jit)]
#[repr(C, align(8))] // x86-32 would make it 12 bytes
#[derive(Clone, Copy, Default)]
pub(crate) struct JitVal {
    pub bits: u64,
    pub tag: u8,
}

/// C-ABI helper function table invoked from native x86-64 JIT code.
#[cfg(jit)]
#[repr(C)]
pub(crate) struct JitHelpers {
    pub modulo: extern "C" fn(u64, u64) -> u64,
    pub pow: extern "C" fn(u64, u64) -> u64,
    pub int32: extern "C" fn(u64) -> i32,
    pub get_field: extern "C" fn(*mut JitContext, u64, u32, u32, *mut u64) -> u32,
    pub set_field: extern "C" fn(*mut JitContext, *const JitVal, u32, u32) -> u32,
    pub get_prop: extern "C" fn(*mut JitContext, *const JitVal, *mut u64) -> u32,
    pub set_prop: extern "C" fn(*mut JitContext, *const JitVal, u32) -> u32,
    pub get_global: extern "C" fn(*mut JitContext, u32, *mut u64) -> u32,
    pub get_global_or_undef: extern "C" fn(*mut JitContext, u32, *mut u64) -> u32,
    pub set_global: extern "C" fn(*mut JitContext, u32, *const JitVal) -> u32,
    pub resolve_global: extern "C" fn(*mut JitContext, u32) -> u32,
    pub get_env: extern "C" fn(*mut JitContext, u32, u32, *mut u64) -> u32,
    pub set_env: extern "C" fn(*mut JitContext, u32, u32, *const JitVal) -> u32,
    pub alloc_obj: extern "C" fn(*mut JitContext, u32, *mut u64) -> u32,
    pub array_push: extern "C" fn(*mut JitContext, *const JitVal) -> u32,
    pub array_hole: extern "C" fn(*mut JitContext, *const JitVal) -> u32,
    pub object_set: extern "C" fn(*mut JitContext, *const JitVal) -> u32,
    pub object_proto: extern "C" fn(*mut JitContext, *const JitVal) -> u32,
    pub destructure_open: extern "C" fn(*mut JitContext, *const JitVal, *mut u64) -> u32,
    pub iter_close: extern "C" fn(*mut JitContext, u32, u32) -> u32,
    pub iter_step: extern "C" fn(*mut JitContext, *const JitVal, u32, *mut u64) -> u32,
    pub iter_rest: extern "C" fn(*mut JitContext, *const JitVal, u32, *mut u64) -> u32,
    pub in_op: extern "C" fn(*mut JitContext, *const JitVal) -> u32,
    pub instanceof_op: extern "C" fn(*mut JitContext, *const JitVal) -> u32,
    pub delete_op: extern "C" fn(*mut JitContext, *const JitVal, u32) -> u32,
    pub make_closure: extern "C" fn(*mut JitContext, u32, *mut u64) -> u32,
    pub call: extern "C" fn(*mut JitContext, u32, u32, *const JitVal, *mut u64) -> u32,
    /// Runs one instruction the way the interpreter does.
    pub interpret: extern "C" fn(*mut JitContext, u32, u32, *const JitVal, *mut u64) -> u32,
    pub truthy: extern "C" fn(*mut JitContext, u64, u32) -> u32,
    pub typeof_is: extern "C" fn(*mut JitContext, u64, u32, u32) -> u32,
    pub loop_env: extern "C" fn(*mut JitContext, u32) -> u32,
    /// The object that `new` makes for a function that [`direct`] can call.
    pub construct: extern "C" fn(*mut JitContext, u32) -> u32,
    /// Around the body of a function called by [`direct`].
    pub enter: extern "C" fn(*mut JitContext),
    pub drop_env: extern "C" fn(*mut JitContext),
    pub leave: extern "C" fn(*mut JitContext, *const direct::Call) -> u32,
}

#[cfg(jit)]
static HELPERS: JitHelpers = JitHelpers {
    modulo: helper_modulo,
    pow: helper_pow,
    int32: helper_int32,
    get_field: helper_get_field,
    set_field: helper_set_field,
    get_prop: helper_get_prop,
    set_prop: helper_set_prop,
    get_global: helper_get_global,
    get_global_or_undef: helper_get_global_or_undef,
    set_global: helper_set_global,
    resolve_global: helper_resolve_global,
    get_env: helper_get_env,
    set_env: helper_set_env,
    alloc_obj: helper_alloc_obj,
    array_push: helper_array_push,
    array_hole: helper_array_hole,
    object_set: helper_object_set,
    object_proto: helper_object_proto,
    destructure_open: helper_destructure_open,
    iter_close: helper_iter_close,
    iter_step: helper_iter_step,
    iter_rest: helper_iter_rest,
    in_op: helper_in_op,
    instanceof_op: helper_instanceof_op,
    delete_op: helper_delete_op,
    make_closure: helper_make_closure,
    call: helper_call,
    interpret: helper_interpret,
    truthy: helper_truthy,
    typeof_is: helper_typeof_is,
    loop_env: helper_loop_env,
    construct: helper_construct,
    enter: helper_enter,
    drop_env: helper_drop_env,
    leave: helper_leave,
};

/// Execution state passed in `RDI` (pinned to `RBX`) into compiled x86-64 code.
#[cfg(jit)]
#[repr(C)]
pub(crate) struct JitContext {
    pub regs: *mut u64,
    pub tags: *mut u8,
    pub consts: *const f64,
    pub dirty: *mut u8,
    pub spill: *mut JitVal,
    pub helpers: *const JitHelpers,
    pub steps_left: i64,
    pub exit_ip: usize,
    pub ret_bits: u64,
    pub this_bits: u64,
    pub exit_depth: u32,
    pub status: u32,
    pub ret_tag: u8,
    pub this_tag: u8,
    /// The words with the address of the object table and of the flags.
    pub objects: *const u8,
    pub flags: *const u8,
    /// How many values are held, and how many runs of compiled code there are.
    pub held: *const u8,
    pub nest: *mut usize,
    /// The calls under this one that share the context.
    pub calls: *const direct::Call,
    /// The global object, and where the number of `let` and `const` names is.
    pub global: u32,
    pub stamp: *const u32,
    pub global_bits: u64,
    pub global_tag: u8,
    // Rust-side context for helpers (never accessed by offset from asm):
    pub engine: *mut Engine,
    pub chunk: *const Chunk,
    /// Current `ScopeEnv` when running OSR inside a materialized `Frame`,
    /// or the closure's `parent_env` when running a zero-alloc direct call
    /// (in which case `hops_bias == 1`, so `GetOuter(1, slot)` reads `env` directly!).
    pub env: *const ScopeEnv,
    pub env_rc: Option<Rc<ScopeEnv>>,
    pub hops_bias: u32,
    /// Instructions may run any code: no global is kept in a register.
    pub generic: bool,
    pub call_depth: u32,
    pub pending_val: Option<Value>,
    pub pending_err: Option<Unwind>,
    /// Whether the interpreter below can go on with the calls that are not over.
    lend: bool,
    /// Those of the call that made this one stop.
    handed: Vec<Box<Frame>>,
}

#[cfg(jit)]
impl JitContext {
    /// The functions that run with this context, newest first.
    pub(crate) fn chunks(&self) -> impl Iterator<Item = &Chunk> {
        let (mut next, mut call) = (self.chunk, self.calls);
        core::iter::from_fn(move || {
            let chunk = unsafe { next.as_ref()? };
            // SAFETY: they are on the stack while the context is in use.
            (next, call) = match unsafe { call.as_ref() } {
                Some(call) => (call.chunk, call.prev),
                None => (core::ptr::null(), call),
            };
            Some(chunk)
        })
    }

    /// Whether the interpreter should take over, for a collection.
    #[inline(always)]
    fn stops(&self, engine: &Engine) -> bool {
        self.lend && engine.jit_gc_needed()
    }
}

/// Where a list keeps the address of its elements.
#[cfg(jit)]
#[inline(always)]
fn table<T>(list: *const Vec<T>, pointer: usize) -> *const u8 {
    list.cast::<u8>().wrapping_add(pointer)
}

/// `value` for compiled code; [`TAG_OTHER`] for a variable without a value yet,
/// or when too many are held.
#[cfg(jit)]
#[inline(always)]
pub(crate) fn encode(held: &mut Vec<Value>, value: &Value) -> (u64, u8) {
    match value {
        Value::Number(n) => (n.to_bits(), TAG_NUM),
        Value::Object(id) if *id != ALL => (*id as u64, TAG_OBJ),
        Value::Bool(b) => (u64::from(*b), TAG_BOOL),
        Value::Undefined => (0, TAG_UNDEF),
        Value::Null => (0, TAG_NULL),
        Value::Tdz => (0, TAG_OTHER),
        _ if held.len() >= MAX_HELD => (0, TAG_OTHER),
        // The same text again and again, as `typeof` gives it.
        Value::Str(text) if matches!(held.last(), Some(Value::Str(last)) if Text::ptr_eq(last, text)) => {
            (held.len() as u64 - 1, TAG_HELD)
        }
        _ => {
            held.push(value.clone());
            (held.len() as u64 - 1, TAG_HELD)
        }
    }
}

#[cfg(jit)]
#[inline(always)]
pub(crate) fn decode(held: &[Value], _: &Chunk, bits: u64, tag: u8) -> Value {
    match tag {
        TAG_NUM => Value::Number(f64::from_bits(bits)),
        TAG_OBJ => Value::Object(bits as u32),
        TAG_BOOL => Value::Bool(bits != 0),
        TAG_UNDEF => Value::Undefined,
        TAG_NULL => Value::Null,
        TAG_STR_CONST => constant(bits).map_or(Value::Undefined, |s| Value::Str(s.clone())),
        TAG_HELD => held.get(bits as usize).cloned().unwrap_or(Value::Undefined),
        _ => Value::Tdz,
    }
}

/// The text of a [`TAG_STR_CONST`]: the address of a constant of some function
/// that is running, or was just now.
#[cfg(jit)]
#[inline(always)]
fn constant<'a>(bits: u64) -> Option<&'a Text> {
    match unsafe { &*(bits as usize as *const Constant) } {
        Constant::Str(text) => Some(text),
        _ => None,
    }
}

/// Leaves `value` where compiled code looks for a result; its tag, or
/// [`TAG_OTHER`] if it cannot take it.
#[cfg(jit)]
#[inline(always)]
fn give(engine: &mut Engine, value: &Value, out_bits: *mut u64) -> u32 {
    let (bits, tag) = encode(&mut engine.jit_held, value);
    if tag != TAG_OTHER {
        unsafe { *out_bits = bits };
    }
    u32::from(tag)
}

// ------------------------------------------------------------------ helpers

#[cfg(jit)]
// Numbers cross as their bits: IRON OS builds x86-64 programs with soft-float,
// so an `f64` argument there travels in an integer register, not in XMM.
extern "C" fn helper_modulo(a: u64, b: u64) -> u64 {
    crate::math::modulo(f64::from_bits(a), f64::from_bits(b)).to_bits()
}

#[cfg(jit)]
extern "C" fn helper_pow(a: u64, b: u64) -> u64 {
    crate::math::pow(f64::from_bits(a), f64::from_bits(b)).to_bits()
}

#[cfg(jit)]
extern "C" fn helper_int32(a: u64) -> i32 {
    crate::value::int32(f64::from_bits(a))
}

#[cfg(jit)]
extern "C" fn helper_get_field(
    ctx: *mut JitContext,
    obj_bits: u64,
    obj_tag: u32,
    const_idx: u32,
    out_bits: *mut u64,
) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    if obj_tag != u32::from(TAG_OBJ) {
        // A method of a text, or its length.
        let item = JitVal {
            bits: obj_bits,
            tag: obj_tag as u8,
            ..Default::default()
        };
        let (Some(receiver), Some(Constant::Str(name))) = (
            text(engine, chunk, &item),
            chunk.constants.get(const_idx as usize),
        ) else {
            return u32::from(TAG_OTHER);
        };
        if &**name == "length" {
            unsafe { *out_bits = (receiver.units_len() as f64).to_bits() };
            return u32::from(TAG_NUM);
        }
        if name.starts_with(|c: char| c.is_ascii_lowercase())
            && let Some(site) = chunk.hits.get(const_idx as usize)
            && let Some(found) = engine.heap.field(Proto::String.id(), name, site)
            && !matches!(found, Value::Undefined)
        {
            return give(engine, &found, out_bits);
        }
        return u32::from(TAG_OTHER);
    }
    // The globals kept in registers are not there.
    if !ctx.generic && obj_bits as u32 == engine.jit_global_object_id() {
        return u32::from(TAG_OTHER);
    }
    let (Some(Constant::Str(name)), Some(site)) = (
        chunk.constants.get(const_idx as usize),
        chunk.hits.get(const_idx as usize),
    ) else {
        return u32::from(TAG_OTHER);
    };
    let id = obj_bits as u32;
    let Some(val) = engine.heap.field(id, name, site) else {
        if &**name == "prototype" {
            return match engine.jit_prototype_of(id) {
                Some(value) if value != Value::Undefined => give(engine, &value, out_bits),
                _ => u32::from(TAG_OTHER),
            };
        }
        return match engine.heap.fast_get(id, name) {
            Some(Slot::Accessor(Some(getter)))
                if ctx.generic && engine.jit_can_nest(NATIVE_DEPTH) =>
            {
                engine.jit_sync_steps_left(ctx.steps_left);
                let result = engine.jit_getter(getter, Value::Object(id));
                ctx.steps_left = engine.jit_steps_left();
                if matches!(result, Ok(Value::Undefined)) {
                    engine.jit_note_missing(id, name.clone());
                }
                deliver(ctx, engine, result, out_bits)
            }
            _ if ctx.generic && engine.jit_can_nest(NATIVE_DEPTH) => {
                engine.jit_sync_steps_left(ctx.steps_left);
                let result = engine.jit_member(id, name.clone());
                ctx.steps_left = engine.jit_steps_left();
                deliver(ctx, engine, result, out_bits)
            }
            _ => u32::from(TAG_OTHER),
        };
    };
    if matches!(val, Value::Undefined) {
        engine.jit_note_missing(obj_bits as u32, name.clone());
    }
    give(engine, &val, out_bits)
}

#[cfg(jit)]
extern "C" fn helper_set_field(
    ctx: *mut JitContext,
    slots: *const JitVal,
    const_idx: u32,
    _strict: u32,
) -> u32 {
    let obj = unsafe { *slots };
    let val = unsafe { *slots.add(1) };
    if obj.tag != TAG_OBJ || val.tag == TAG_OTHER {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    if !ctx.generic && obj.bits as u32 == engine.jit_global_object_id() {
        return 0;
    }
    let chunk = unsafe { &*ctx.chunk };
    let (Some(Constant::Str(name)), Some(site)) = (
        chunk.constants.get(const_idx as usize),
        chunk.hits.get(const_idx as usize),
    ) else {
        return 0;
    };
    let value = decode(&engine.jit_held, chunk, val.bits, val.tag);
    u32::from(engine.heap.set_field(obj.bits as u32, name, site, &value))
}

#[cfg(jit)]
#[inline(always)]
fn fast_index(bits: u64, tag: u8) -> Option<usize> {
    if tag != TAG_NUM {
        return None;
    }
    let n = f64::from_bits(bits);
    if n >= 0.0 && n <= (u32::MAX as f64) {
        let idx = n as usize;
        if (idx as f64) == n {
            return Some(idx);
        }
    }
    None
}

#[cfg(jit)]
extern "C" fn helper_get_prop(
    ctx: *mut JitContext,
    slots: *const JitVal,
    out_bits: *mut u64,
) -> u32 {
    let obj = unsafe { *slots };
    let key = unsafe { *slots.add(1) };
    if obj.tag != TAG_OBJ {
        return u32::from(TAG_OTHER);
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let id = obj.bits as u32;
    if !ctx.generic && id == engine.jit_global_object_id() {
        return 0;
    }
    let Some(idx) = fast_index(key.bits, key.tag) else {
        let Some(name) = text(engine, unsafe { &*ctx.chunk }, &key).cloned() else {
            return u32::from(TAG_OTHER);
        };
        return match engine.heap.fast_get(id, &name) {
            Some(Slot::Data(value)) => {
                if matches!(value, Value::Undefined) {
                    engine.jit_note_missing(id, name);
                }
                give(engine, &value, out_bits)
            }
            _ => u32::from(TAG_OTHER),
        };
    };

    if let Some(val) = engine.heap.element(id, idx) {
        let val = val.clone();
        return give(engine, &val, out_bits);
    }

    if let Some(crate::value::Object::Typed(view)) = engine.heap.get(id) {
        if matches!(
            view.kind,
            crate::typed::Kind::View | crate::typed::Kind::I64 | crate::typed::Kind::U64
        ) {
            return u32::from(TAG_OTHER);
        }
        let len = view.measure()[0];
        if idx < len
            && let Some(val) = view.get(idx)
        {
            return give(engine, &val, out_bits);
        }
    }
    u32::from(TAG_OTHER)
}

#[cfg(jit)]
extern "C" fn helper_set_prop(ctx: *mut JitContext, slots: *const JitVal, _strict: u32) -> u32 {
    let obj = unsafe { *slots };
    let key = unsafe { *slots.add(1) };
    let val = unsafe { *slots.add(2) };
    if obj.tag != TAG_OBJ || val.tag == TAG_OTHER {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let id = obj.bits as u32;
    if !ctx.generic && id == engine.jit_global_object_id() {
        return 0;
    }
    let value = decode(&engine.jit_held, chunk, val.bits, val.tag);
    let Some(idx) = fast_index(key.bits, key.tag) else {
        let Some(name) = text(engine, chunk, &key).cloned() else {
            return 0;
        };
        return u32::from(engine.heap.fast_set(id, &name, &value));
    };
    if let Some(slot) = engine.heap.element_mut(id, idx) {
        *slot = value;
        return 1;
    }
    if let Some(items) = engine.heap.dense(id) {
        if idx == items.len() {
            items.push(value);
            return 1;
        }
        return 0;
    }

    if let Some(crate::value::Object::Typed(view)) = engine.heap.get(id) {
        if matches!(
            view.kind,
            crate::typed::Kind::View | crate::typed::Kind::I64 | crate::typed::Kind::U64
        ) || view.immutable
            // It says what number it is by running something.
            || matches!(value, Value::Object(_))
        {
            return 0;
        }
        if view.set(idx, &value, &engine.heap).is_ok() {
            return 1;
        }
    }
    0
}

#[cfg(jit)]
extern "C" fn helper_get_global(ctx: *mut JitContext, const_idx: u32, out_bits: *mut u64) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let Some(site) = chunk.hits.get(const_idx as usize) else {
        return u32::from(TAG_OTHER);
    };
    if engine.jit_cached_global(&site.hit).is_none() {
        engine.jit_warm_global(chunk, const_idx);
    }
    let Some(val) = engine.jit_cached_global(&site.hit).cloned() else {
        return u32::from(TAG_OTHER);
    };
    give(engine, &val, out_bits)
}

#[cfg(jit)]
extern "C" fn helper_get_global_or_undef(
    ctx: *mut JitContext,
    const_idx: u32,
    out_bits: *mut u64,
) -> u32 {
    let tag = helper_get_global(ctx, const_idx, out_bits);
    if tag != u32::from(TAG_OTHER) {
        return tag;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &*ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    if let Some(Constant::Str(name)) = chunk.constants.get(const_idx as usize)
        && engine.jit_global_exists(name) == Some(false)
    {
        unsafe { *out_bits = 0 };
        return u32::from(TAG_UNDEF);
    }
    u32::from(TAG_OTHER)
}

#[cfg(jit)]
extern "C" fn helper_resolve_global(ctx: *mut JitContext, const_idx: u32) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &*ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let Some(Constant::Str(name)) = chunk.constants.get(const_idx as usize) else {
        return 0;
    };
    match engine.jit_global_exists(name) {
        Some(false) => 1,
        Some(true) => 2,
        None => 0,
    }
}

#[cfg(jit)]
extern "C" fn helper_set_global(
    ctx: *mut JitContext,
    const_idx: u32,
    val_slot: *const JitVal,
) -> u32 {
    let val = unsafe { *val_slot };
    if val.tag == TAG_OTHER {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let Some(site) = chunk.hits.get(const_idx as usize) else {
        return 0;
    };
    let value = decode(&engine.jit_held, chunk, val.bits, val.tag);
    if engine.jit_write_global(&site.hit, &value) {
        return 1;
    }
    engine.jit_warm_global(chunk, const_idx);
    u32::from(engine.jit_write_global(&site.hit, &value))
}

#[cfg(jit)]
extern "C" fn helper_get_env(
    ctx: *mut JitContext,
    hops: u32,
    slot: u32,
    out_bits: *mut u64,
) -> u32 {
    let ctx = unsafe { &mut *ctx };
    if ctx.env.is_null() || hops < ctx.hops_bias {
        return u32::from(TAG_OTHER);
    }
    let mut cur = unsafe { &*ctx.env };
    for _ in 0..(hops - ctx.hops_bias) {
        let Some(parent) = cur.parent.as_deref() else {
            return u32::from(TAG_OTHER);
        };
        cur = parent;
    }
    let val = cur.get(slot as u16);
    give(unsafe { &mut *ctx.engine }, &val, out_bits)
}

#[cfg(jit)]
extern "C" fn helper_set_env(
    ctx: *mut JitContext,
    hops: u32,
    slot: u32,
    val_slot: *const JitVal,
) -> u32 {
    let val = unsafe { *val_slot };
    let ctx = unsafe { &mut *ctx };
    if ctx.env.is_null() || hops < ctx.hops_bias {
        return 0;
    }
    let mut cur = unsafe { &*ctx.env };
    for _ in 0..(hops - ctx.hops_bias) {
        let Some(parent) = cur.parent.as_deref() else {
            return 0;
        };
        cur = parent;
    }
    let chunk = unsafe { &*ctx.chunk };
    let engine = unsafe { &*ctx.engine };
    cur.set(
        slot as u16,
        decode(&engine.jit_held, chunk, val.bits, val.tag),
    );
    1
}

#[cfg(jit)]
extern "C" fn helper_alloc_obj(ctx: *mut JitContext, kind: u32, out_bits: *mut u64) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    if !engine.jit_can_alloc() {
        return 0;
    }
    let id = if kind == 0 {
        engine.heap.alloc_array(Vec::new())
    } else {
        engine.heap.alloc_plain()
    };
    unsafe { *out_bits = id as u64 };
    1
}

#[cfg(jit)]
extern "C" fn helper_array_push(ctx: *mut JitContext, slots: *const JitVal) -> u32 {
    let arr = unsafe { *slots };
    let val = unsafe { *slots.add(1) };
    if arr.tag != TAG_OBJ || val.tag == TAG_OTHER {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let value = decode(&engine.jit_held, chunk, val.bits, val.tag);
    let Some(items) = engine.heap.dense(arr.bits as u32) else {
        return 0;
    };
    items.push(value);
    1
}

#[cfg(jit)]
extern "C" fn helper_array_hole(ctx: *mut JitContext, slots: *const JitVal) -> u32 {
    let arr = unsafe { *slots };
    if arr.tag != TAG_OBJ {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let Some(items) = engine.heap.dense(arr.bits as u32) else {
        return 0;
    };
    items.push(Value::Tdz);
    1
}

#[cfg(jit)]
extern "C" fn helper_object_set(ctx: *mut JitContext, slots: *const JitVal) -> u32 {
    let obj = unsafe { *slots };
    let key = unsafe { *slots.add(1) };
    let val = unsafe { *slots.add(2) };
    if obj.tag != TAG_OBJ || key.tag != TAG_STR_CONST || val.tag == TAG_OTHER {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let Some(name) = constant(key.bits) else {
        return 0;
    };
    let value = decode(&engine.jit_held, chunk, val.bits, val.tag);
    // The names of one literal are found where they were, as in assignments.
    let first = chunk.constants.as_ptr() as usize;
    let at = (key.bits as usize).wrapping_sub(first) / size_of::<Constant>();
    if let Some(site) = chunk.hits.get(at)
        && engine.heap.set_field(obj.bits as u32, name, site, &value)
    {
        return 1;
    }
    engine.jit_define_prop(obj.bits as u32, name, value);
    1
}

#[cfg(jit)]
extern "C" fn helper_object_proto(ctx: *mut JitContext, slots: *const JitVal) -> u32 {
    let obj = unsafe { *slots };
    let proto = unsafe { *slots.add(1) };
    if obj.tag != TAG_OBJ {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    match proto.tag {
        TAG_OBJ => engine
            .heap
            .set_prototype(obj.bits as u32, Some(proto.bits as u32)),
        TAG_NULL => engine.heap.set_prototype(obj.bits as u32, None),
        TAG_OTHER => return 0,
        _ => {}
    }
    1
}

#[cfg(jit)]
extern "C" fn helper_destructure_open(
    ctx: *mut JitContext,
    slots: *const JitVal,
    out_bits: *mut u64,
) -> u32 {
    let src = unsafe { *slots };
    if src.tag != TAG_OBJ {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &*ctx.engine };
    let id = src.bits as u32;
    if engine.jit_destructure_fast(id) {
        unsafe { *out_bits = id as u64 };
        return u32::from(TAG_OBJ);
    }
    0
}

/// Nothing to close unless the slot holds a real iterator: an array walked in
/// place has no `return`. Answers 0 to leave it to the interpreter.
#[cfg(jit)]
extern "C" fn helper_iter_close(ctx: *mut JitContext, hops: u32, slot: u32) -> u32 {
    let ctx = unsafe { &mut *ctx };
    if ctx.env.is_null() || hops < ctx.hops_bias {
        return 0;
    }
    let mut cur = unsafe { &*ctx.env };
    for _ in 0..(hops - ctx.hops_bias) {
        let Some(parent) = cur.parent.as_deref() else {
            return 0;
        };
        cur = parent;
    }
    let Value::Object(id) = cur.get(slot as u16) else {
        return 1;
    };
    let engine = unsafe { &mut *ctx.engine };
    if !matches!(engine.heap.get(id), Some(crate::value::Object::Iterator(_)))
        || engine.jit_plain_iterator(id)
    {
        return 1;
    }
    // A `return()` may run any code.
    if !ctx.generic || !engine.jit_can_nest(NATIVE_DEPTH) {
        return 0;
    }
    engine.jit_sync_steps_left(ctx.steps_left);
    let result = engine.jit_iterator_close(id);
    ctx.steps_left = engine.jit_steps_left();
    match result {
        Ok(()) => 1,
        Err(err) => {
            ctx.pending_err = Some(err);
            0
        }
    }
}

#[cfg(jit)]
extern "C" fn helper_iter_step(
    ctx: *mut JitContext,
    slots: *const JitVal,
    at: u32,
    out_bits: *mut u64,
) -> u32 {
    let steps = unsafe { *slots };
    if steps.tag != TAG_OBJ {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let Some(crate::value::Object::Array(elements)) = engine.heap.get(steps.bits as u32) else {
        return 0;
    };
    let val = elements
        .get(at as usize)
        .map(Value::filled)
        .unwrap_or(Value::Undefined);
    give(engine, &val, out_bits)
}

#[cfg(jit)]
extern "C" fn helper_iter_rest(
    ctx: *mut JitContext,
    slots: *const JitVal,
    at: u32,
    out_bits: *mut u64,
) -> u32 {
    let steps = unsafe { *slots };
    if steps.tag != TAG_OBJ {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    if !engine.jit_can_alloc() {
        return 0;
    }
    let Some(mut elements) = engine.heap.array_elements(steps.bits as u32) else {
        return 0;
    };
    let items = elements.split_off(elements.len().min(at as usize));
    let id = engine.heap.alloc_array(items);
    unsafe { *out_bits = id as u64 };
    u32::from(TAG_OBJ)
}

#[cfg(jit)]
extern "C" fn helper_in_op(ctx: *mut JitContext, slots: *const JitVal) -> u32 {
    let key = unsafe { *slots };
    let obj = unsafe { *slots.add(1) };
    if obj.tag != TAG_OBJ {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let Some(name) = text(engine, unsafe { &*ctx.chunk }, &key).cloned() else {
        return 0;
    };
    match engine.jit_has_prop(obj.bits as u32, &name) {
        Ok(b) => 1 + u32::from(b),
        Err(err) => {
            ctx.pending_err = Some(err);
            0xff
        }
    }
}

#[cfg(jit)]
extern "C" fn helper_instanceof_op(ctx: *mut JitContext, slots: *const JitVal) -> u32 {
    let left = unsafe { *slots };
    let right = unsafe { *slots.add(1) };
    if left.tag == TAG_OTHER || right.tag == TAG_OTHER {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let l = decode(&engine.jit_held, chunk, left.bits, left.tag);
    let r = decode(&engine.jit_held, chunk, right.bits, right.tag);
    match engine.jit_instanceof(&l, &r) {
        Ok(b) => 1 + u32::from(b),
        Err(err) => {
            ctx.pending_err = Some(err);
            0xff
        }
    }
}

#[cfg(jit)]
extern "C" fn helper_delete_op(ctx: *mut JitContext, slots: *const JitVal, strict: u32) -> u32 {
    let obj = unsafe { *slots };
    let key = unsafe { *slots.add(1) };
    if obj.tag != TAG_OBJ || key.tag != TAG_STR_CONST {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    if !ctx.generic && obj.bits as u32 == engine.jit_global_object_id() {
        return 0;
    }
    let Some(name) = constant(key.bits) else {
        return 0;
    };
    match engine.jit_delete_prop(obj.bits as u32, name) {
        Ok(done) => {
            if strict != 0 && !done {
                // Going back to delete it again would run a trap twice.
                ctx.pending_err = Some(crate::vm::type_error("this property cannot be deleted"));
                return 0xff;
            }
            1 + u32::from(done)
        }
        Err(err) => {
            ctx.pending_err = Some(err);
            0xff
        }
    }
}

#[cfg(jit)]
extern "C" fn helper_make_closure(ctx: *mut JitContext, idx: u32, out_bits: *mut u64) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let Some(env) = ctx.env_rc.as_ref().cloned() else {
        return 0;
    };
    let engine = unsafe { &mut *ctx.engine };
    if !engine.jit_can_alloc() {
        return 0;
    }
    let chunk = unsafe { &*ctx.chunk };
    let Some(Constant::Function(proto)) = chunk.constants.get(idx as usize) else {
        return 0;
    };
    let id = engine.jit_make_closure(proto, env);
    unsafe { *out_bits = id as u64 };
    1
}

#[cfg(jit)]
extern "C" fn helper_call(
    ctx: *mut JitContext,
    argc: u32,
    is_method: u32,
    slots: *const JitVal,
    out_bits: *mut u64,
) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    if ctx.call_depth >= MAX_JIT_CALL_DEPTH
        || !engine.jit_can_nest(MAX_JIT_CALL_DEPTH as usize)
        || ctx.steps_left <= 16
    {
        return 0;
    }
    let method = is_method != 0;
    let callee_slot = unsafe { *slots.add(usize::from(method)) };
    if callee_slot.tag != TAG_OBJ {
        return 0;
    }
    let callee_id = callee_slot.bits as u32;
    let arg_slots =
        unsafe { core::slice::from_raw_parts(slots.add(1 + usize::from(method)), argc as usize) };
    let caller_chunk = unsafe { &*ctx.chunk };
    let this_slot = method.then(|| unsafe { *slots });

    // What loops over texts and arrays call most.
    if let (Some(this), [arg]) = (this_slot, arg_slots) {
        if callee_id == engine.code_at_id
            && let (Some(at), Some(text)) = (
                fast_index(arg.bits, arg.tag),
                text(engine, caller_chunk, &this),
            )
        {
            let unit = text.unit_at(at);
            let code = unit.map_or(f64::NAN, |unit| f64::from(crate::units::code_of(unit)));
            unsafe { *out_bits = code.to_bits() };
            return u32::from(TAG_NUM);
        }
        if callee_id == engine.push_id
            && this.tag == TAG_OBJ
            && arg.tag != TAG_OTHER
            && let array = this.bits as u32
            && engine.heap.bare_prototypes(array)
            && !engine.heap.is_frozen_array(array)
        {
            let value = decode(&engine.jit_held, caller_chunk, arg.bits, arg.tag);
            if let Some(items) = engine.heap.dense(array) {
                items.push(value);
                unsafe { *out_bits = (items.len() as f64).to_bits() };
                return u32::from(TAG_NUM);
            }
        }
    }

    // A built-in with nothing of its own runs right here.
    if let Some(function) = engine.jit_plain_native(callee_id) {
        let other = |item: &JitVal| item.tag == TAG_OTHER;
        if arg_slots.iter().any(other) || this_slot.as_ref().is_some_and(other) {
            return 0;
        }
        let value = |item: &JitVal| decode(&engine.jit_held, caller_chunk, item.bits, item.tag);
        let this = this_slot.as_ref().map_or(Value::Undefined, value);
        // Nearly all take so few.
        let result = match arg_slots {
            [] => engine.jit_call_native(function, this, &[]),
            [one] => {
                let args = [value(one)];
                engine.jit_call_native(function, this, &args)
            }
            [one, two] => {
                let args = [value(one), value(two)];
                engine.jit_call_native(function, this, &args)
            }
            list if list.len() <= 8 => {
                let args: Vec<Value> = list.iter().map(value).collect();
                engine.jit_call_native(function, this, &args)
            }
            _ => return 0,
        };
        return deliver(ctx, engine, result, out_bits);
    }

    // `f.call(…)` and `f.apply(…)` are the call they stand for.
    if let Some(function) = this_slot
        && function.tag == TAG_OBJ
        && let Some(apply) = engine.jit_forwards(callee_id)
    {
        let nothing = JitVal {
            bits: 0,
            tag: TAG_UNDEF,
            ..Default::default()
        };
        let mut moved = [nothing; MAX_ARGS + 2];
        moved[0] = arg_slots.first().copied().unwrap_or(nothing);
        moved[1] = function;
        let mark = engine.jit_held.len();
        let count = match (apply, arg_slots) {
            (false, [_, rest @ ..]) if rest.len() <= MAX_ARGS => {
                moved[2..2 + rest.len()].copy_from_slice(rest);
                rest.len()
            }
            (true, [_, list, ..]) if list.tag == TAG_OBJ => {
                let Some(items) = engine.heap.dense(list.bits as u32).cloned() else {
                    return 0;
                };
                if items.len() > MAX_ARGS || items.contains(&Value::Tdz) {
                    return 0;
                }
                for (slot, item) in moved[2..].iter_mut().zip(&items) {
                    (slot.bits, slot.tag) = encode(&mut engine.jit_held, item);
                }
                items.len()
            }
            (_, []) | (true, [_]) => 0,
            _ => return 0,
        };
        let native = matches!(
            engine.heap.get(function.bits as u32),
            Some(crate::value::Object::Native { .. })
        );
        // Those with properties may want to know themselves.
        let native = native && engine.jit_plain_native(function.bits as u32).is_none();
        let tag = match native {
            true => 0,
            false => helper_call(ctx, count as u32, 1, moved.as_ptr(), out_bits),
        };
        if tag == 0 {
            engine.jit_held.truncate(mark);
        }
        return tag;
    }

    // Fast path 1: a simple closure runs right here.
    if let Some((proto_ptr, parent_env)) = engine.jit_simple_closure_raw(callee_id) {
        let proto = unsafe { &*proto_ptr };
        if !proto.is_arrow
            && !proto.strict
            && this_slot.is_some_and(|this| !matches!(this.tag, TAG_OBJ | TAG_UNDEF | TAG_NULL))
        {
            return 0;
        }
        let Some(ready) = Ready::of(proto) else {
            return 0;
        };
        ready.open(proto);
        let all = match takes_lists(proto) {
            true if !engine.jit_can_alloc() || arg_slots.iter().any(|s| s.tag == TAG_OTHER) => {
                return 0;
            }
            true => Some(
                (arg_slots.iter())
                    .map(|item| decode(&engine.jit_held, caller_chunk, item.bits, item.tag))
                    .collect(),
            ),
            false => None,
        };
        let mark = engine.jit_held.len();
        ctx.steps_left -= 8;
        let mut args = [(0, TAG_UNDEF); MAX_ARGS];
        let taken = arg_slots.len().min(params(proto));
        if taken > MAX_ARGS {
            return 0;
        }
        for (arg, slot) in args.iter_mut().zip(&arg_slots[..taken]) {
            *arg = (slot.bits, slot.tag);
        }
        let this = match this_slot {
            Some(this) => (this.bits, this.tag),
            None => (0, TAG_UNDEF),
        };
        let result = ready.run(
            engine,
            (callee_id, proto, parent_env),
            this,
            &args[..taken],
            all,
            (&mut ctx.steps_left, ctx.call_depth + 1, ctx.lend),
            false,
        );
        let result = match result {
            Ok(Done::Encoded(bits, tag)) if tag != TAG_HELD && !ctx.stops(engine) => {
                engine.jit_held.truncate(mark);
                unsafe { *out_bits = bits };
                return u32::from(tag);
            }
            Ok(Done::Encoded(bits, tag)) => Ok(decode(&engine.jit_held, &proto.chunk, bits, tag)),
            Ok(Done::Value(value)) => Ok(value),
            Ok(Done::Frames(frames)) => {
                engine.jit_held.truncate(mark);
                ctx.handed = frames;
                return 0xff;
            }
            Err(err) => Err(err),
        };
        engine.jit_held.truncate(mark);
        return deliver(ctx, engine, result, out_bits);
    }

    0
}

/// Hands the result of what ran to compiled code: 0xff when the interpreter has
/// to take it from there.
#[cfg(jit)]
fn deliver(
    ctx: &mut JitContext,
    engine: &mut Engine,
    result: Result<Value, Unwind>,
    out_bits: *mut u64,
) -> u32 {
    match result {
        Ok(value) => {
            let tag = give(engine, &value, out_bits);
            if tag != u32::from(TAG_OTHER) && !ctx.stops(engine) {
                return tag;
            }
            ctx.pending_val = Some(value);
        }
        Err(err) => ctx.pending_err = Some(err),
    }
    0xff
}

/// Whether a value that is neither a number, a truth value nor an object is
/// true: 2, or 1 if not.
#[cfg(jit)]
extern "C" fn helper_truthy(ctx: *mut JitContext, bits: u64, tag: u32) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let (engine, chunk) = unsafe { (&*ctx.engine, &*ctx.chunk) };
    1 + u32::from(decode(&engine.jit_held, chunk, bits, tag as u8).truthy())
}

/// `typeof value === 'text'`, the text a constant: 2, or 1 if it is not.
#[cfg(jit)]
extern "C" fn helper_typeof_is(ctx: *mut JitContext, bits: u64, tag: u32, name: u32) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let (engine, chunk) = unsafe { (&*ctx.engine, &*ctx.chunk) };
    let Some(Constant::Str(name)) = chunk.constants.get(name as usize) else {
        return 1;
    };
    let value = decode(&engine.jit_held, chunk, bits, tag as u8);
    1 + u32::from(value.typeof_str(&engine.heap) == &**name)
}

/// The text of an operand, if it is one.
#[cfg(jit)]
#[inline(always)]
fn text<'a>(engine: &'a Engine, _: &Chunk, item: &JitVal) -> Option<&'a Text> {
    match item.tag {
        TAG_STR_CONST => constant(item.bits),
        TAG_HELD => match engine.jit_held.get(item.bits as usize) {
            Some(Value::Str(text)) => Some(text),
            _ => None,
        },
        _ => None,
    }
}

/// Whether two operands are equal, when a look is enough to tell.
#[cfg(jit)]
#[inline(always)]
fn plainly_equal(
    engine: &Engine,
    chunk: &Chunk,
    strict: bool,
    a: &JitVal,
    b: &JitVal,
) -> Option<bool> {
    let nullish = |item: &JitVal| matches!(item.tag, TAG_UNDEF | TAG_NULL);
    match (text(engine, chunk, a), text(engine, chunk, b)) {
        (Some(a), Some(b)) => Some(Text::ptr_eq(a, b) || a == b),
        (None, None) => None,
        // The text is neither nothing nor, strictly, anything else.
        _ => (strict || nullish(a) || nullish(b)).then_some(false),
    }
}

/// What instructions mostly meet beside numbers and objects, without a frame:
/// texts, methods of primitives, `typeof` and loops over arrays.
#[cfg(jit)]
#[inline(always)]
fn quick(
    ctx: &mut JitContext,
    engine: &mut Engine,
    chunk: &Chunk,
    op: &crate::bytecode::Op,
    operands: &[JitVal],
    out_bits: *mut u64,
) -> Option<u32> {
    use crate::bytecode::Op;
    let plain = |item: &JitVal| (TAG_NUM..=TAG_NULL).contains(&item.tag) && item.tag != TAG_OBJ;
    match (op, operands) {
        (Op::Typeof, [item]) => {
            let value = decode(&engine.jit_held, chunk, item.bits, item.tag);
            let text = Value::Str(engine.typeof_text(&value));
            Some(give(engine, &text, out_bits)).filter(|tag| *tag != u32::from(TAG_OTHER))
        }
        (Op::ToText, [item]) => {
            text(engine, chunk, item)?;
            unsafe { *out_bits = item.bits };
            Some(u32::from(item.tag))
        }
        (Op::Add, [left, right]) => {
            let short = match text(engine, chunk, left) {
                // A long one may grow where it is.
                Some(left) => left.len() <= 32,
                None => plain(left),
            };
            if !short || !plain(right) && text(engine, chunk, right).is_none() {
                return None;
            }
            let [left, right] =
                [left, right].map(|item| decode(&engine.jit_held, chunk, item.bits, item.tag));
            let sum = engine.jit_binary(Op::Add, left, right);
            Some(deliver(ctx, engine, sum, out_bits))
        }
        (
            Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
            | Op::UShr,
            [left, right],
        ) => {
            let known = |item: &JitVal| plain(item) || text(engine, chunk, item).is_some();
            if !known(left) || !known(right) {
                return None;
            }
            let [left, right] =
                [left, right].map(|item| decode(&engine.jit_held, chunk, item.bits, item.tag));
            let result = engine.jit_binary(*op, left, right);
            Some(deliver(ctx, engine, result, out_bits))
        }
        (Op::GetField(name), [item]) if matches!(item.tag, TAG_NUM | TAG_BOOL) => {
            let Some(Constant::Str(key)) = chunk.constants.get(*name as usize) else {
                return None;
            };
            let proto = match item.tag {
                TAG_NUM => Proto::Number,
                _ => Proto::Boolean,
            };
            let site = chunk.hits.get(*name as usize)?;
            let found = engine.heap.field(proto.id(), key, site)?;
            (!matches!(found, Value::Undefined)).then(|| give(engine, &found, out_bits))
        }
        (Op::GetProp, [item, key]) => {
            if let Some(index) = fast_index(key.bits, key.tag) {
                let unit = text(engine, chunk, item)?.unit_at(index)?;
                let unit = Value::Str(engine.unit_text(unit));
                let tag = give(engine, &unit, out_bits);
                return (tag != u32::from(TAG_OTHER)).then_some(tag);
            }
            let proto = match item.tag {
                TAG_NUM => Proto::Number,
                _ => text(engine, chunk, item).map(|_| Proto::String)?,
            };
            let key = text(engine, chunk, key)?.clone();
            if !key.starts_with(|c: char| c.is_ascii_lowercase()) || &*key == "length" {
                return None;
            }
            match engine.heap.fast_get(proto.id(), &key)? {
                Slot::Data(value) if !matches!(value, Value::Undefined) => {
                    Some(give(engine, &value, out_bits)).filter(|tag| *tag != u32::from(TAG_OTHER))
                }
                _ => None,
            }
        }
        (Op::IterNext(slot, _) | Op::ForInNext(slot, _), []) => {
            let Value::Object(iterator) = ctx.env_rc.as_ref()?.get(*slot) else {
                return None;
            };
            if !engine.jit_can_alloc() || !engine.jit_plain_iterator(iterator) {
                return None;
            }
            match engine.iterator_next(iterator) {
                Ok(Some(value)) => Some(deliver(ctx, engine, Ok(value), out_bits)),
                Ok(None) => Some(0xfe),
                Err(err) => {
                    ctx.pending_err = Some(err);
                    Some(0xff)
                }
            }
        }
        _ => None,
    }
}

/// Runs the instruction at `ip` as the interpreter does. `shape` has how many
/// operands it takes and, from bit 8, how deep the stack is; `slots` are those
/// operands. Answers 0 if it cannot, 0xfe when an iteration is over and 0xff
/// when the interpreter has to go on.
#[cfg(jit)]
extern "C" fn helper_interpret(
    ctx: *mut JitContext,
    ip: u32,
    shape: u32,
    slots: *const JitVal,
    out_bits: *mut u64,
) -> u32 {
    use crate::bytecode::Op;
    let ctx = unsafe { &mut *ctx };
    let (engine, chunk) = unsafe { (&mut *ctx.engine, &*ctx.chunk) };
    let Some(op) = chunk.code.get(ip as usize) else {
        return 0;
    };
    let operands = unsafe { core::slice::from_raw_parts(slots, (shape & 0xff) as usize) };
    if let (&Op::PassArgs(first), [list]) = (op, operands) {
        let below = if first { 2 } else { 3 };
        let under = unsafe { core::slice::from_raw_parts(slots.sub(below), 2) };
        let value = |item: &JitVal| match item.tag {
            TAG_OBJ => Value::Object(item.bits as u32),
            _ => Value::Undefined,
        };
        engine.pass_arguments(first, [&value(&under[0]), &value(&under[1]), &value(list)]);
        if list.tag != TAG_OTHER {
            unsafe { *out_bits = list.bits };
            return u32::from(list.tag);
        }
    }
    if let (Op::StrictEq | Op::StrictNe | Op::Eq | Op::Ne, [a, b]) = (op, operands) {
        let strict = matches!(op, Op::StrictEq | Op::StrictNe);
        let equal = plainly_equal(engine, chunk, strict, a, b).or_else(|| {
            strict.then(|| {
                let a = decode(&engine.jit_held, chunk, a.bits, a.tag);
                let b = decode(&engine.jit_held, chunk, b.bits, b.tag);
                crate::value::strict_equals(&a, &b)
            })
        });
        if let Some(equal) = equal {
            unsafe { *out_bits = u64::from(equal == matches!(op, Op::StrictEq | Op::Eq)) };
            return u32::from(TAG_BOOL);
        }
    }
    if !ctx.generic {
        return 0;
    }
    if let Some(tag) = quick(ctx, engine, chunk, op, operands, out_bits) {
        return tag;
    }
    if let (Op::Add, [left, _]) = (op, operands)
        && left.tag == TAG_HELD
    {
        release_held(ctx, engine, chunk, ip as usize, shape >> 8, slots);
    }
    engine.jit_sync_steps_left(ctx.steps_left);
    let values = operands
        .iter()
        .map(|item| decode(&engine.jit_held, chunk, item.bits, item.tag));
    let mut stack = engine.jit_stacks.pop().unwrap_or_default();
    stack.extend(values);
    if let (Op::Add, [left, _]) = (op, operands)
        && left.tag == TAG_HELD
        && let Some(held) = engine.jit_held.get_mut(left.bits as usize)
        && matches!(held, Value::Undefined)
    {
        // Only the stack has the text now: it grows where it is.
        stack[0] = core::mem::replace(&mut engine.jit_grown, Value::Undefined);
    }
    let env = ctx.env_rc.clone();
    let lent = ctx.lend.then_some(&mut ctx.handed);
    let result = engine.jit_interpret(ctx.chunk, ip as usize, env, stack, lent);
    if !ctx.handed.is_empty() {
        ctx.steps_left = engine.jit_steps_left();
        return 0xff;
    }
    ctx.steps_left = engine.jit_steps_left();
    match result {
        // It jumps, so what comes next is not the next instruction.
        Ok(Some(value)) if matches!(op, Op::TagCached(_)) => give(engine, &value, out_bits),
        Ok(Some(value)) => deliver(ctx, engine, Ok(value), out_bits),
        Ok(None) => 0xfe,
        Err(err) => {
            ctx.pending_err = Some(err);
            0xff
        }
    }
}

/// The environment `hops` up from the running function's.
#[cfg(jit)]
fn environment(ctx: &JitContext, hops: u32) -> Option<&ScopeEnv> {
    if ctx.env.is_null() || hops < ctx.hops_bias {
        return None;
    }
    // SAFETY: the running closure keeps its environments.
    let mut env = unsafe { &*ctx.env };
    for _ in ctx.hops_bias..hops {
        env = env.parent.as_deref()?;
    }
    Some(env)
}

/// `text += more`: when nothing but the variable about to be written has the
/// left text, it is taken out of what is held, so that it grows in place.
#[cfg(jit)]
fn release_held(
    ctx: &JitContext,
    engine: &mut Engine,
    chunk: &Chunk,
    ip: usize,
    depth: u32,
    slots: *const JitVal,
) {
    use crate::bytecode::Op;
    let (left, right) = unsafe { (*slots, *slots.add(1)) };
    // An object could throw before the store.
    if !matches!(right.tag, TAG_NUM | TAG_BOOL) && text(engine, chunk, &right).is_none() {
        return;
    }
    let register = |ip: usize| match chunk.code.get(ip) {
        Some(&(Op::SetReg(slot) | Op::PopReg(slot))) => Some(usize::from(slot)),
        _ => None,
    };
    // Where it goes, and for a script its completion value too.
    let written = match chunk.code.get(ip + 1) {
        Some(Op::SetReg(_) | Op::PopReg(_)) => [register(ip + 1), None],
        Some(
            Op::SetGlobal(_)
            | Op::SetGlobalStrict(_)
            | Op::SetLocal(_)
            | Op::SetOuter(..)
            | Op::SetField(..),
        ) => [None, register(ip + 2)],
        _ => return,
    };
    let same = |bits: u64, tag: u8| tag == TAG_HELD && bits == left.bits;
    let below = depth as usize - 2;
    let stack = unsafe { core::slice::from_raw_parts(slots.sub(below), below) };
    let n = chunk.n_locals as usize;
    let (regs, tags) = unsafe {
        (
            core::slice::from_raw_parts(ctx.regs, n),
            core::slice::from_raw_parts(ctx.tags, n),
        )
    };
    // `text += text` needs it on the right too.
    let alone = !same(right.bits, right.tag)
        && !stack.iter().any(|item| same(item.bits, item.tag))
        && (0..n).all(|at| written.contains(&Some(at)) || !same(regs[at], tags[at]));
    if alone
        && let Some(held) = engine.jit_held.get_mut(left.bits as usize)
        && matches!(held, Value::Str(text) if text.len() > 32)
    {
        let value = core::mem::replace(held, Value::Undefined);
        match (chunk.code.get(ip + 1), &value) {
            (Some(Op::SetField(name, _)), Value::Str(old)) => {
                if let Some(object) = stack.last()
                    && object.tag == TAG_OBJ
                    && let Some(Constant::Str(name)) = chunk.constants.get(*name as usize)
                {
                    engine.release_property(object.bits as u32, name, old);
                }
            }
            (Some(&Op::SetOuter(hops, slot)), Value::Str(old)) => {
                if let Some(env) = environment(ctx, hops.into())
                    && matches!(env.get(slot), Value::Str(held) if Text::ptr_eq(&held, old))
                {
                    env.set(slot, Value::Undefined);
                }
            }
            _ => {}
        }
        engine.jit_grown = value;
    }
}

/// `LoopEnter`, `LoopNext` and `LoopExit`: another environment.
#[cfg(jit)]
extern "C" fn helper_loop_env(ctx: *mut JitContext, ip: u32) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let chunk = unsafe { &*ctx.chunk };
    let Some(env) = &ctx.env_rc else {
        return 0;
    };
    match Engine::jit_loop_env(chunk, ip as usize, env) {
        Some(env) => {
            ctx.env = Rc::as_ptr(&env);
            ctx.env_rc = Some(env);
            1
        }
        None => 0,
    }
}

/// Most arguments of a call between compiled functions.
#[cfg(jit)]
const MAX_ARGS: usize = 16;

/// What became of a call that compiled code might do.
#[cfg_attr(not(jit), allow(dead_code))]
pub(crate) enum Tried {
    No,
    Done,
    /// Not over: the interpreter goes on with these, the last one first.
    Frames(alloc::vec::Vec<alloc::boxed::Box<Frame>>),
}

/// What a compiled call came to.
#[cfg(jit)]
enum Done {
    /// As compiled code has it; a [`TAG_STR_CONST`] is of the callee.
    Encoded(u64, u8),
    Value(Value),
    /// Not over: the interpreter goes on with these, the last one first.
    Frames(Vec<Box<Frame>>),
}

/// A function that compiled code can run.
#[cfg(jit)]
struct Ready(Rc<compile::CompiledChunk>);

#[cfg(jit)]
impl Ready {
    /// The code of `proto`, once it is hot.
    #[inline(always)]
    fn of(proto: &crate::bytecode::FunctionProto) -> Option<Ready> {
        let chunk = &proto.chunk;
        if chunk.n_locals as usize > FAST_LOCALS || !chunk.jit.bump() {
            return None;
        }
        let compiled = chunk.jit.get_or_compile(chunk)?;
        compiled
            .promoted_globals
            .is_empty()
            .then_some(Ready(compiled))
    }

    /// The next time, compiled code calls `proto` by itself.
    #[inline(always)]
    fn open(&self, proto: &crate::bytecode::FunctionProto) {
        let slot = &proto.chunk.jit;
        if slot.direct.get().is_some() || takes_lists(proto) {
            return;
        }
        if let Some(direct) = direct::Direct::new(proto, &self.0) {
            slot.direct
                .set(core::ptr::NonNull::new(direct.entry().cast_mut()));
            slot.directs.borrow_mut().push(direct);
        }
    }

    /// Calls the closure `id`. What it holds stays held: the caller lets go.
    fn run(
        &self,
        engine: &mut Engine,
        (id, proto, parent): (u32, &crate::bytecode::FunctionProto, *const ScopeEnv),
        this: (u64, u8),
        args: &[(u64, u8)],
        all: Option<Vec<Value>>,
        (steps_left, call_depth, lend): (&mut i64, u32, bool),
        made: bool,
    ) -> Result<Done, Unwind> {
        let [rest, list] = match all {
            Some(all) => engine.jit_lists(id, proto, all)?,
            None => [None, None],
        };
        let compiled = &*self.0;
        let chunk = &proto.chunk;
        let n_locals = chunk.n_locals as usize;
        let mut regs = core::mem::MaybeUninit::<[u64; FAST_LOCALS]>::uninit();
        let mut tags = core::mem::MaybeUninit::<[u8; FAST_LOCALS]>::uninit();
        let mut dirty = core::mem::MaybeUninit::<[u8; FAST_LOCALS]>::uninit();
        // Comparisons look at the bits of `undefined` too.
        let regs = unsafe {
            let p = regs.as_mut_ptr() as *mut u64;
            p.write_bytes(0, n_locals);
            core::slice::from_raw_parts_mut(p, n_locals)
        };
        let tags = unsafe {
            let p = tags.as_mut_ptr() as *mut u8;
            p.write_bytes(TAG_UNDEF, n_locals);
            core::slice::from_raw_parts_mut(p, n_locals)
        };
        let dirty = unsafe {
            let p = dirty.as_mut_ptr() as *mut u8;
            p.write_bytes(0, n_locals);
            core::slice::from_raw_parts_mut(p, n_locals)
        };
        for &slot in &chunk.let_slots {
            if let Some(tag) = tags.get_mut(slot as usize) {
                *tag = TAG_OTHER;
            }
        }
        let first = if proto.is_arrow { 0 } else { 3 };
        for (at, &(bits, tag)) in args.iter().enumerate() {
            if first + at < n_locals {
                (regs[first + at], tags[first + at]) = (bits, tag);
            }
        }
        let rest = proto.rest.map(|at| first + usize::from(at)).zip(rest);
        let lists = [rest, list.map(|list| (1, list))];
        for (slot, list) in lists.into_iter().flatten() {
            if slot < n_locals {
                (regs[slot], tags[slot]) = (u64::from(list), TAG_OBJ);
            }
        }
        if let Some(slot) = proto
            .itself
            .map(usize::from)
            .filter(|slot| *slot < n_locals)
        {
            (regs[slot], tags[slot]) = (u64::from(id), TAG_OBJ);
        }
        let this = if proto.is_arrow {
            (0, TAG_OTHER)
        } else if !proto.strict && matches!(this.1, TAG_UNDEF | TAG_NULL) {
            engine.jit_global_this_encoded()
        } else {
            this
        };
        // Variables that closures reach live in a real environment.
        let env = compiled.needs_env.then(|| {
            let env = engine.jit_env(id, chunk);
            if !proto.is_arrow {
                env.set(0, decode(&engine.jit_held, chunk, this.0, this.1));
                if made {
                    env.set(2, Value::Object(id));
                }
            }
            for (at, &(bits, tag)) in args.iter().enumerate() {
                let slot = (first + at) as u16;
                if chunk.registers.binary_search(&slot).is_err() {
                    env.set(slot, decode(&engine.jit_held, chunk, bits, tag));
                }
            }
            for (slot, list) in lists.into_iter().flatten() {
                if chunk.registers.binary_search(&(slot as u16)).is_err() {
                    env.set(slot as u16, Value::Object(list));
                }
            }
            if let Some(slot) = proto.itself {
                env.set(slot, Value::Object(id));
            }
            env
        });
        let (global_bits, global_tag) = engine.jit_global_this_encoded();
        let mut spill = core::mem::MaybeUninit::<[JitVal; MAX_SPILL]>::uninit();
        let mut ctx = JitContext {
            regs: regs.as_mut_ptr(),
            tags: tags.as_mut_ptr(),
            consts: compiled.consts.as_ptr(),
            dirty: dirty.as_mut_ptr(),
            spill: spill.as_mut_ptr() as *mut JitVal,
            helpers: &HELPERS,
            steps_left: *steps_left,
            exit_ip: 0,
            ret_bits: 0,
            this_bits: this.0,
            exit_depth: 0,
            status: STATUS_DEOPT,
            ret_tag: TAG_UNDEF,
            this_tag: this.1,
            objects: table(&raw const engine.heap.objects, compiled.words.pointer),
            flags: table(&raw const engine.heap.flags, compiled.words.pointer),
            held: table(&raw const engine.jit_held, compiled.words.len),
            nest: &raw mut engine.jit_depth,
            calls: core::ptr::null(),
            global: engine.jit_global_object_id(),
            stamp: &raw const engine.lexical_stamp,
            global_bits,
            global_tag,
            engine: engine as *mut Engine,
            chunk: Rc::as_ptr(chunk),
            env: env.as_ref().map_or(parent, Rc::as_ptr),
            hops_bias: u32::from(env.is_none()),
            env_rc: env,
            generic: true,
            call_depth,
            pending_val: None,
            pending_err: None,
            lend,
            handed: Vec::new(),
        };
        engine.jit_enter_call();
        engine.jit_begin(chunk, &raw const ctx);
        run_code(compiled, compiled.entry_offset, &mut ctx);
        engine.jit_end();
        *steps_left = ctx.steps_left;
        if ctx.status == STATUS_RETURN {
            engine.jit_leave_call();
            if let Some(env) = ctx.env_rc.take() {
                engine.jit_drop_env(env);
            }
            return Ok(Done::Encoded(ctx.ret_bits, ctx.ret_tag));
        }
        let (regs, tags) = (&*regs, &*tags);
        let result = settle(
            engine,
            &mut ctx,
            compiled,
            (id, chunk, this),
            (regs, tags),
            // Who asked for an object keeps it.
            (call_depth == 0, false),
        );
        engine.jit_leave_call();
        *steps_left = engine.jit_steps_left();
        result
    }
}

/// Goes on with the call of `id` that compiled code left as `ctx` says.
#[cfg(jit)]
fn settle(
    engine: &mut Engine,
    ctx: &mut JitContext,
    compiled: &compile::CompiledChunk,
    (id, chunk, this): (u32, &Chunk, (u64, u8)),
    (regs, tags): (&[u64], &[u8]),
    (outermost, made): (bool, bool),
) -> Result<Done, Unwind> {
    if ctx.status == STATUS_DEOPT
        && ctx.pending_err.is_none()
        && ctx.pending_val.is_none()
        && ctx.handed.is_empty()
        && !engine.jit_gc_needed()
        && engine.jit_held.len() < MAX_HELD
    {
        chunk.jit.note_deopt(chunk, ctx.exit_ip, false);
    }
    engine.jit_sync_steps_left(ctx.steps_left);
    let state = compiled.state(ctx.exit_ip);
    let guarded = state.is_some_and(|state| !state.guards.is_empty());
    let mut thrown = ctx.pending_err.take();
    if thrown.is_none() && ctx.status == STATUS_STEP_LIMIT {
        thrown = engine.jit_check_steps().err();
    }
    if !guarded && let Some(err) = thrown {
        return Err(err);
    }
    let held = &engine.jit_held;
    let spilled =
        unsafe { core::slice::from_raw_parts(ctx.spill.cast_const(), ctx.exit_depth as usize) };
    let mut stack = Vec::with_capacity(spilled.len() + 1);
    let values = spilled.iter();
    stack.extend(values.map(|item| decode(held, chunk, item.bits, item.tag)));
    stack.extend(ctx.pending_val.take());
    let registers = regs.iter().zip(tags);
    let registers = registers
        .map(|(&bits, &tag)| decode(held, chunk, bits, tag))
        .collect();
    let this = decode(held, chunk, this.0, this.1);
    let mut frame = engine.jit_frame(
        id,
        (ctx.env_rc.take(), this),
        registers,
        (ctx.exit_ip, state),
        stack,
    )?;
    if made {
        frame.jit_makes();
    }
    let due = outermost || engine.jit_gc_needed() || ctx.lend && chunk.jit.lend();
    // Below the interpreter's own loop, where garbage is collected.
    if ctx.lend && thrown.is_none() && (due || !ctx.handed.is_empty()) {
        let mut frames = vec![frame];
        frames.append(&mut ctx.handed);
        return Ok(Done::Frames(frames));
    }
    engine.jit_resume(frame, thrown).map(Done::Value)
}

#[cfg(jit)]
extern "C" fn helper_construct(ctx: *mut JitContext, id: u32) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let Some((proto, _)) = engine.jit_constructor_raw(id) else {
        return 0;
    };
    let proto = unsafe { &*proto };
    if proto.chunk.jit.direct.get().is_none() {
        let Some(ready) = Ready::of(proto) else {
            return 0;
        };
        ready.open(proto);
        if proto.chunk.jit.direct.get().is_none() {
            return 0;
        }
    }
    let Some(made) = engine.jit_new_object(id) else {
        return 0;
    };
    ctx.ret_bits = u64::from(made);
    1
}

/// Makes the environment of the function that starts, when closures reach some
/// of its variables.
#[cfg(jit)]
extern "C" fn helper_enter(ctx: *mut JitContext) {
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let call = unsafe { &*ctx.calls };
    let (direct, chunk) = unsafe { (&*call.direct, &*ctx.chunk) };
    let env = engine.jit_env(call.id, chunk);
    if !direct.is_arrow {
        let this = decode(&engine.jit_held, chunk, ctx.this_bits, ctx.this_tag);
        env.set(0, this);
        if call.how == direct::MAKES {
            env.set(2, Value::Object(call.id));
        }
    }
    let (first, count) = direct.params;
    for slot in first..(first + count).min(usize::from(chunk.n_locals)) {
        if chunk.registers.binary_search(&(slot as u16)).is_err() {
            let (bits, tag) = unsafe { (*ctx.regs.add(slot), *ctx.tags.add(slot)) };
            env.set(slot as u16, decode(&engine.jit_held, chunk, bits, tag));
        }
    }
    if let Some(slot) = direct.itself {
        env.set(slot, Value::Object(call.id));
    }
    ctx.env = Rc::as_ptr(&env);
    ctx.env_rc = Some(env);
    ctx.hops_bias = 0;
}

/// The function that returned had an environment.
#[cfg(jit)]
extern "C" fn helper_drop_env(ctx: *mut JitContext) {
    let ctx = unsafe { &mut *ctx };
    if let Some(env) = ctx.env_rc.take() {
        unsafe { &mut *ctx.engine }.jit_drop_env(env);
    }
}

/// A function called by [`direct`] did not simply return, or holds values.
/// Answers as [`helper_call`], the bits in the context.
#[cfg(jit)]
extern "C" fn helper_leave(ctx: *mut JitContext, call: *const direct::Call) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let call = unsafe { &*call };
    let direct = unsafe { &*call.direct };
    let chunk = unsafe { &*direct.chunk };
    // The caller is what runs now, if somebody asks.
    ctx.chunk = call.chunk;
    ctx.calls = call.prev;
    let result = match ctx.status {
        STATUS_RETURN => Ok(Done::Encoded(ctx.ret_bits, ctx.ret_tag)),
        _ => {
            let n = usize::from(chunk.n_locals);
            let slots = unsafe {
                let regs = core::slice::from_raw_parts(ctx.regs.cast_const(), n);
                (regs, core::slice::from_raw_parts(ctx.tags.cast_const(), n))
            };
            let this = (ctx.this_bits, ctx.this_tag);
            let compiled = &direct.compiled;
            let made = call.how == direct::MAKES;
            let result = settle(
                engine,
                ctx,
                compiled,
                (call.id, chunk, this),
                slots,
                (false, made),
            );
            ctx.steps_left = engine.jit_steps_left();
            ctx.env_rc = None;
            result
        }
    };
    let result = match result {
        Ok(Done::Encoded(bits, tag)) => Ok(decode(&engine.jit_held, chunk, bits, tag)),
        Ok(Done::Value(value)) => Ok(value),
        Ok(Done::Frames(frames)) => {
            engine.jit_held.truncate(call.mark);
            ctx.handed = frames;
            return 0xff;
        }
        Err(err) => Err(err),
    };
    engine.jit_held.truncate(call.mark);
    let bits = &raw mut ctx.ret_bits;
    deliver(ctx, engine, result, bits)
}

#[cfg(jit)]
#[inline(always)]
fn run_code(compiled: &compile::CompiledChunk, offset: usize, ctx: &mut JitContext) {
    type EntryFn = extern "C" fn(*mut JitContext, *const u8);
    let prologue: EntryFn = unsafe { core::mem::transmute(compiled.code.entry(0)) };
    let target = compiled.code.entry(offset);
    prologue(ctx as *mut JitContext, target);
}

// ------------------------------------------------------- VM entry points

/// Attempts On-Stack Replacement (OSR) at a backward-jump loop header `target_ip`.
#[cfg(jit)]
pub(crate) fn try_osr(
    engine: &mut Engine,
    frame: &mut Frame,
    target_ip: usize,
) -> Result<Option<Exit>, Unwind> {
    if !frame.jit_can_osr() {
        return Ok(None);
    }
    let chunk = frame.chunk_rc();
    if !chunk.jit.bump() {
        return Ok(None);
    }
    let Some(compiled) = chunk.jit.get_or_compile(&chunk) else {
        return Ok(None);
    };
    let Some(osr_off) = compiled.osr_offset(target_ip) else {
        return Ok(None);
    };
    if !frame.jit_guards_are(compiled.state(target_ip)) {
        return Ok(None);
    }

    let n_locals = chunk.n_locals as usize;
    let total_regs = n_locals + compiled.promoted_globals.len();
    let mut regs_arr = [0u64; FAST_LOCALS];
    let mut tags_arr = [TAG_OTHER; FAST_LOCALS];
    let mut dirty_arr = [0u8; FAST_LOCALS];
    let mut regs_vec;
    let mut tags_vec;
    let mut dirty_vec;

    let (regs, tags, dirty): (&mut [u64], &mut [u8], &mut [u8]) = if total_regs <= FAST_LOCALS {
        (
            &mut regs_arr[..total_regs],
            &mut tags_arr[..total_regs],
            &mut dirty_arr[..total_regs],
        )
    } else {
        regs_vec = vec![0u64; total_regs];
        tags_vec = vec![TAG_OTHER; total_regs];
        dirty_vec = vec![0u8; total_regs];
        (&mut regs_vec, &mut tags_vec, &mut dirty_vec)
    };

    let mark = engine.jit_held.len();
    frame.jit_pack_regs(
        &mut engine.jit_held,
        &mut regs[..n_locals],
        &mut tags[..n_locals],
    );
    // Pack promoted globals (warm cold sites once; abort OSR if any isn't a writable/data global).
    for (i, &(const_idx, is_written)) in compiled.promoted_globals.iter().enumerate() {
        let Some(site) = chunk.hits.get(const_idx as usize) else {
            return Ok(None);
        };
        if engine.jit_cached_global(&site.hit).is_none() {
            engine.jit_warm_global(&chunk, const_idx);
        }
        if is_written && !engine.jit_global_is_writable(&site.hit) {
            return Ok(None);
        }
        let Some(val) = engine.jit_cached_global(&site.hit).cloned() else {
            return Ok(None);
        };
        let (bits, tag) = encode(&mut engine.jit_held, &val);
        regs[n_locals + i] = bits;
        tags[n_locals + i] = tag;
    }
    let (this_bits, this_tag) = frame.jit_this_encoded(&mut engine.jit_held);
    // Without variables of its own there, code starts one environment up.
    let env_ptr = frame.jit_env_ptr(!compiled.needs_env);
    let env_rc = Some(frame.jit_env_rc());
    let mut spill = core::mem::MaybeUninit::<[JitVal; MAX_SPILL]>::uninit();
    let steps_before = engine.jit_steps_left();
    if steps_before <= 0 {
        return Ok(None);
    }

    let lend = engine.jit_lends();
    let (global_bits, global_tag) = engine.jit_global_this_encoded();
    let mut ctx = JitContext {
        regs: regs.as_mut_ptr(),
        tags: tags.as_mut_ptr(),
        consts: compiled.consts.as_ptr(),
        dirty: dirty.as_mut_ptr(),
        spill: spill.as_mut_ptr() as *mut JitVal,
        helpers: &HELPERS,
        steps_left: steps_before,
        exit_ip: target_ip,
        ret_bits: 0,
        this_bits,
        exit_depth: 0,
        status: STATUS_DEOPT,
        ret_tag: TAG_UNDEF,
        this_tag,
        objects: table(&raw const engine.heap.objects, compiled.words.pointer),
        flags: table(&raw const engine.heap.flags, compiled.words.pointer),
        held: table(&raw const engine.jit_held, compiled.words.len),
        nest: &raw mut engine.jit_depth,
        calls: core::ptr::null(),
        global: engine.jit_global_object_id(),
        stamp: &raw const engine.lexical_stamp,
        global_bits,
        global_tag,
        engine: engine as *mut Engine,
        chunk: Rc::as_ptr(&chunk),
        env: env_ptr,
        env_rc,
        hops_bias: u32::from(!compiled.needs_env),
        generic: compiled.promoted_globals.is_empty(),
        call_depth: 0,
        pending_val: None,
        pending_err: None,
        lend,
        handed: Vec::new(),
    };

    engine.jit_enter_call();
    engine.jit_goes_on(&raw const ctx);
    run_code(&compiled, osr_off, &mut ctx);
    engine.jit_runs.pop();
    engine.jit_leave_call();

    engine.jit_sync_steps_left(ctx.steps_left);
    frame.jit_unpack_regs(
        &engine.jit_held,
        &regs[..n_locals],
        &tags[..n_locals],
        &dirty[..n_locals],
    );
    if let Some(env) = ctx.env_rc.take() {
        frame.jit_set_env(env);
    }
    if ctx.status != STATUS_RETURN {
        frame.jit_open_guards(compiled.state(ctx.exit_ip));
    }
    // Flush dirty promoted globals back to global_object!
    for (i, &(const_idx, _)) in compiled.promoted_globals.iter().enumerate() {
        if dirty[n_locals + i] != 0
            && let Some(site) = chunk.hits.get(const_idx as usize)
        {
            let val = decode(
                &engine.jit_held,
                &chunk,
                regs[n_locals + i],
                tags[n_locals + i],
            );
            let ok = engine.jit_write_global(&site.hit, &val);
            debug_assert!(ok);
        }
    }

    let spilled_slice = unsafe {
        core::slice::from_raw_parts(spill.as_ptr() as *const JitVal, ctx.exit_depth as usize)
    };
    let done = match ctx.status {
        STATUS_RETURN => Ok(Some(Exit::Return(decode(
            &engine.jit_held,
            &chunk,
            ctx.ret_bits,
            ctx.ret_tag,
        )))),
        STATUS_STEP_LIMIT => {
            frame.jit_restore_state(&engine.jit_held, ctx.exit_ip, spilled_slice, None);
            engine.jit_check_steps().map(|()| None)
        }
        _ => {
            if ctx.pending_err.is_none()
                && ctx.pending_val.is_none()
                && ctx.handed.is_empty()
                && !engine.jit_gc_needed()
                && engine.jit_held.len() < MAX_HELD
            {
                chunk.jit.note_deopt(&chunk, ctx.exit_ip, !ctx.generic);
            }
            let extra = ctx.pending_val.take();
            frame.jit_restore_state(&engine.jit_held, ctx.exit_ip, spilled_slice, extra);
            let handed = core::mem::take(&mut ctx.handed);
            match ctx.pending_err.take() {
                Some(err) => Err(err),
                None => Ok((!handed.is_empty()).then_some(Exit::Calls(handed))),
            }
        }
    };
    engine.jit_held.truncate(mark);
    done
}

/// Whether a call of `proto` makes a rest parameter or `arguments`.
#[cfg(jit)]
#[inline(always)]
fn takes_lists(proto: &crate::bytecode::FunctionProto) -> bool {
    proto.rest.is_some() || proto.uses_arguments
}

/// How many parameters of `proto` take one argument each.
#[cfg(jit)]
#[inline(always)]
fn params(proto: &crate::bytecode::FunctionProto) -> usize {
    usize::from(proto.rest.unwrap_or(proto.chunk.n_params))
}

/// Attempts to execute a hot simple function call directly in native x86-64
/// without allocating a [`Frame`] or [`ScopeEnv`].
#[cfg(jit)]
pub(crate) fn try_call_simple(
    engine: &mut Engine,
    caller: &mut Frame,
    count: u8,
    method: bool,
) -> Result<Tried, Unwind> {
    if !engine.jit_can_nest(MAX_JIT_CALL_DEPTH as usize) {
        return Ok(Tried::No);
    }
    let Some((callee_id, at)) = caller.jit_peek_call(count, method) else {
        return Ok(Tried::No);
    };
    let Some((proto_ptr, parent_env_ptr)) = engine.jit_simple_closure_raw(callee_id) else {
        return Ok(Tried::No);
    };
    let proto = unsafe { &*proto_ptr };
    if method && !proto.is_arrow && !proto.strict && !caller.jit_receiver_is_object_or_nullish(at) {
        return Ok(Tried::No);
    }
    let taken = usize::from(count).min(params(proto));
    if taken > MAX_ARGS || takes_lists(proto) && !engine.jit_can_alloc() {
        return Ok(Tried::No);
    }
    let Some(ready) = Ready::of(proto) else {
        return Ok(Tried::No);
    };
    let steps_before = engine.jit_steps_left();
    if steps_before <= 16 {
        return Ok(Tried::No);
    }
    let mark = engine.jit_held.len();
    let mut args = [(0, TAG_UNDEF); MAX_ARGS];
    if !caller.jit_pack_call_args(&mut engine.jit_held, at, &mut args[..taken]) {
        engine.jit_held.truncate(mark);
        return Ok(Tried::No);
    }
    let this = if method {
        caller.jit_receiver_encoded(&mut engine.jit_held, at)
    } else {
        (0, TAG_UNDEF)
    };
    let all = takes_lists(proto).then(|| caller.jit_call_args(at).to_vec());
    let lend = engine.jit_lends();
    let mut steps_left = steps_before - 8;
    let result = ready.run(
        engine,
        (callee_id, proto, parent_env_ptr),
        this,
        &args[..taken],
        all,
        (&mut steps_left, 0, lend),
        false,
    );
    engine.jit_sync_steps_left(steps_left);
    let result = result.map(|done| match done {
        Done::Encoded(bits, tag) => Ok(decode(&engine.jit_held, &proto.chunk, bits, tag)),
        Done::Value(value) => Ok(value),
        Done::Frames(frames) => Err(frames),
    });
    engine.jit_held.truncate(mark);
    // The callee and what it was given stay on the stack until here.
    match result? {
        Ok(value) => caller.jit_finish_call(at, method, Some(value)),
        Err(frames) => {
            caller.jit_finish_call(at, method, None);
            return Ok(Tried::Frames(frames));
        }
    }
    Ok(Tried::Done)
}

/// Calls the closure `id` for a native, if it is compiled: `None` leaves it to
/// the interpreter. With `made`, the object a constructor fills.
#[cfg(jit)]
pub(crate) fn try_call(
    engine: &mut Engine,
    id: crate::value::ObjId,
    this: &Value,
    args: &[Value],
    made: bool,
) -> Option<Result<Value, Unwind>> {
    if !engine.jit_can_nest(MAX_JIT_CALL_DEPTH as usize) {
        return None;
    }
    let (proto, parent) = match made {
        true => engine.jit_constructor_raw(id)?,
        false => engine.jit_simple_closure_raw(id)?,
    };
    let proto = unsafe { &*proto };
    if !proto.is_arrow
        && !proto.strict
        && !matches!(this, Value::Object(_) | Value::Undefined | Value::Null)
    {
        return None;
    }
    if !takes_lists(proto)
        && let held = engine.jit_held.len()
        && let Some(mut quick) = Quick::new(engine, id, this, made)
    {
        engine.jit_goes_on(quick.context());
        let mut result = Value::Undefined;
        let went = quick.call(engine, args, &mut result);
        engine.jit_runs.pop();
        engine.jit_held.truncate(held);
        match went {
            Went::Well if made && !matches!(result, Value::Object(_)) => {
                return Some(Ok(this.clone()));
            }
            Went::Well => return Some(Ok(result)),
            Went::Wrong => return Some(Err(quick.thrown())),
            Went::Nowhere => {}
        }
    }
    let taken = args.len().min(params(proto));
    if taken > MAX_ARGS || takes_lists(proto) && !engine.jit_can_alloc() {
        return None;
    }
    let ready = Ready::of(proto)?;
    let steps_before = engine.jit_steps_left();
    if steps_before <= 16 {
        return None;
    }
    let mark = engine.jit_held.len();
    let mut encoded = [(0, TAG_UNDEF); MAX_ARGS];
    for (slot, value) in encoded.iter_mut().zip(&args[..taken]) {
        *slot = encode(&mut engine.jit_held, value);
    }
    let receiver = encode(&mut engine.jit_held, this);
    if receiver.1 == TAG_OTHER || encoded[..taken].iter().any(|arg| arg.1 == TAG_OTHER) {
        engine.jit_held.truncate(mark);
        return None;
    }
    let mut steps_left = steps_before - 8;
    let closure = (id, proto, parent);
    let steps = (&mut steps_left, 0, false);
    let all = takes_lists(proto).then(|| args.to_vec());
    let result = ready.run(
        engine,
        closure,
        receiver,
        &encoded[..taken],
        all,
        steps,
        made,
    );
    engine.jit_sync_steps_left(steps_left);
    let result = result.map(|done| match done {
        Done::Encoded(bits, tag) => decode(&engine.jit_held, &proto.chunk, bits, tag),
        Done::Value(value) => value,
        // Only to those that lend.
        Done::Frames(_) => Value::Undefined,
    });
    engine.jit_held.truncate(mark);
    Some(result.map(|value| match value {
        value @ Value::Object(_) => value,
        _ if made => this.clone(),
        value => value,
    }))
}

#[cfg(not(jit))]
pub(crate) fn try_osr(
    _engine: &mut Engine,
    _frame: &mut Frame,
    _target_ip: usize,
) -> Result<Option<Exit>, Unwind> {
    Ok(None)
}

#[cfg(not(jit))]
pub(crate) fn try_call_simple(
    _engine: &mut Engine,
    _caller: &mut Frame,
    _count: u8,
    _method: bool,
) -> Result<Tried, Unwind> {
    Ok(Tried::No)
}

#[cfg(not(jit))]
pub(crate) fn try_call(
    _engine: &mut Engine,
    _id: crate::value::ObjId,
    _this: &crate::value::Value,
    _args: &[crate::value::Value],
    _made: bool,
) -> Option<Result<crate::value::Value, Unwind>> {
    None
}
