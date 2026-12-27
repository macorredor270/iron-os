//! Native x86-64 baseline JIT compiler and runtime bridge for `iron-js`.
//!
//! Written 100% from scratch in `#![no_std]` + `alloc` Rust with W^X
//! executable memory (`mmap` RW -> emit -> `mprotect` RX). Compiles out to a
//! zero-cost stub on non-x86-64 architectures.

#[cfg(target_arch = "x86_64")]
mod asm;
#[cfg(target_arch = "x86_64")]
mod compile;
#[cfg(target_arch = "x86_64")]
mod mem;

#[cfg(target_arch = "x86_64")]
use crate::bytecode::Chunk;
use crate::vm::{Engine, Exit, Frame, Unwind};

#[cfg(target_arch = "x86_64")]
use alloc::boxed::Box;
#[cfg(target_arch = "x86_64")]
use alloc::rc::Rc;
#[cfg(target_arch = "x86_64")]
use alloc::vec;
#[cfg(target_arch = "x86_64")]
use alloc::vec::Vec;
#[cfg(target_arch = "x86_64")]
use core::cell::{Cell, OnceCell};

/// Value tags shared between x86-64 machine code and Rust helpers.
#[cfg(target_arch = "x86_64")]
pub(crate) const TAG_OTHER: u8 = 0;
#[cfg(target_arch = "x86_64")]
pub(crate) const TAG_NUM: u8 = 1;
#[cfg(target_arch = "x86_64")]
pub(crate) const TAG_OBJ: u8 = 2;
#[cfg(target_arch = "x86_64")]
pub(crate) const TAG_BOOL: u8 = 3;
#[cfg(target_arch = "x86_64")]
pub(crate) const TAG_UNDEF: u8 = 4;
#[cfg(target_arch = "x86_64")]
pub(crate) const TAG_NULL: u8 = 5;
#[cfg(target_arch = "x86_64")]
pub(crate) const TAG_STR_CONST: u8 = 6;

/// Exit status codes written by JIT epilogue into [`JitContext::status`].
#[cfg(target_arch = "x86_64")]
pub(crate) const STATUS_RETURN: u32 = 0;
#[cfg(target_arch = "x86_64")]
pub(crate) const STATUS_DEOPT: u32 = 1;
#[cfg(target_arch = "x86_64")]
pub(crate) const STATUS_STEP_LIMIT: u32 = 2;

/// Number of calls or backward loop jumps before compiling a [`Chunk`].
#[cfg(target_arch = "x86_64")]
const TIER_UP: u16 = 16;

/// Maximum native JIT-to-JIT call nesting depth before falling back to VM frames.
#[cfg(target_arch = "x86_64")]
const MAX_JIT_CALL_DEPTH: u32 = 128;

/// Maximum stack-resident locals for zero-allocation direct JIT function calls.
#[cfg(target_arch = "x86_64")]
const FAST_LOCALS: usize = 64;

/// Maximum virtual stack slots supported by the baseline JIT.
#[cfg(target_arch = "x86_64")]
const MAX_SPILL: usize = 96;

/// Maximum deopts before disabling JIT for a chunk (avoids thrashing).
#[cfg(target_arch = "x86_64")]
const MAX_DEOPTS: u8 = 16;

/// Per-[`Chunk`] JIT hotness counter and cached compiled code.
#[derive(Default)]
pub(crate) struct JitSlot {
    #[cfg(target_arch = "x86_64")]
    hits: Cell<u16>,
    #[cfg(target_arch = "x86_64")]
    deopts: Cell<u8>,
    #[cfg(target_arch = "x86_64")]
    compiled: OnceCell<Option<Box<compile::CompiledChunk>>>,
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

#[cfg(target_arch = "x86_64")]
impl JitSlot {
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

    #[inline(always)]
    fn note_deopt(&self) {
        let d = self.deopts.get();
        if d < MAX_DEOPTS {
            self.deopts.set(d + 1);
        }
    }

    #[inline(always)]
    fn get_or_compile(&self, chunk: &Chunk) -> Option<&compile::CompiledChunk> {
        self.compiled
            .get_or_init(|| compile::compile_chunk(chunk).map(Box::new))
            .as_deref()
    }
}

/// One 16-byte tagged slot on the JIT virtual operand stack.
#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct JitVal {
    pub bits: u64,
    pub tag: u8,
}

/// C-ABI helper function table invoked from native x86-64 JIT code.
#[cfg(target_arch = "x86_64")]
#[repr(C)]
pub(crate) struct JitHelpers {
    pub modulo: extern "C" fn(f64, f64) -> f64,
    pub pow: extern "C" fn(f64, f64) -> f64,
    pub int32: extern "C" fn(f64) -> i32,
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
}

#[cfg(target_arch = "x86_64")]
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
};

/// Execution state passed in `RDI` (pinned to `RBX`) into compiled x86-64 code.
#[cfg(target_arch = "x86_64")]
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
    // Rust-side context for helpers (never accessed by offset from asm):
    pub engine: *mut Engine,
    pub chunk: *const Chunk,
    /// Current `ScopeEnv` when running OSR inside a materialized `Frame`,
    /// or the closure's `parent_env` when running a zero-alloc direct call
    /// (in which case `hops_bias == 1`, so `GetOuter(1, slot)` reads `env` directly!).
    pub env: *const crate::value::ScopeEnv,
    pub env_rc: Option<Rc<crate::value::ScopeEnv>>,
    pub hops_bias: u32,
    pub call_depth: u32,
    pub pending_val: Option<crate::value::Value>,
    pub pending_err: Option<Unwind>,
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn encode_value(v: &crate::value::Value) -> (u64, u8) {
    use crate::value::{ALL, Value};
    match v {
        Value::Number(n) => (n.to_bits(), TAG_NUM),
        Value::Object(id) if *id != ALL => (*id as u64, TAG_OBJ),
        Value::Bool(b) => (u64::from(*b), TAG_BOOL),
        Value::Undefined => (0, TAG_UNDEF),
        Value::Null => (0, TAG_NULL),
        _ => (0, TAG_OTHER),
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn decode_value(chunk: &Chunk, bits: u64, tag: u8) -> crate::value::Value {
    use crate::value::Value;
    match tag {
        TAG_NUM => Value::Number(f64::from_bits(bits)),
        TAG_OBJ => Value::Object(bits as u32),
        TAG_BOOL => Value::Bool(bits != 0),
        TAG_UNDEF => Value::Undefined,
        TAG_NULL => Value::Null,
        TAG_STR_CONST => match chunk.constants.get(bits as usize) {
            Some(crate::bytecode::Constant::Str(s)) => Value::Str(s.clone()),
            _ => Value::Undefined,
        },
        _ => Value::Undefined,
    }
}

// ------------------------------------------------------------------ helpers

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_modulo(a: f64, b: f64) -> f64 {
    crate::math::modulo(a, b)
}

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_pow(a: f64, b: f64) -> f64 {
    crate::math::pow(a, b)
}

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_int32(a: f64) -> i32 {
    crate::value::int32(a)
}

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_get_field(
    ctx: *mut JitContext,
    obj_bits: u64,
    obj_tag: u32,
    const_idx: u32,
    out_bits: *mut u64,
) -> u32 {
    if obj_tag != u32::from(TAG_OBJ) {
        return u32::from(TAG_OTHER);
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    if obj_bits as u32 == engine.jit_global_object_id() {
        return u32::from(TAG_OTHER);
    }
    let chunk = unsafe { &*ctx.chunk };
    let (Some(crate::bytecode::Constant::Str(name)), Some(site)) = (
        chunk.constants.get(const_idx as usize),
        chunk.hits.get(const_idx as usize),
    ) else {
        return u32::from(TAG_OTHER);
    };
    let Some(val) = engine.heap.field(obj_bits as u32, name, site) else {
        return u32::from(TAG_OTHER);
    };
    let (bits, tag) = encode_value(&val);
    if tag == TAG_OTHER {
        return u32::from(TAG_OTHER);
    }
    if tag == TAG_UNDEF {
        engine.jit_note_missing(obj_bits as u32, name.clone());
    }
    unsafe { *out_bits = bits };
    u32::from(tag)
}

#[cfg(target_arch = "x86_64")]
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
    if obj.bits as u32 == engine.jit_global_object_id() {
        return 0;
    }
    let chunk = unsafe { &*ctx.chunk };
    let (Some(crate::bytecode::Constant::Str(name)), Some(site)) = (
        chunk.constants.get(const_idx as usize),
        chunk.hits.get(const_idx as usize),
    ) else {
        return 0;
    };
    let value = decode_value(chunk, val.bits, val.tag);
    u32::from(engine.heap.set_field(obj.bits as u32, name, site, &value))
}

#[cfg(target_arch = "x86_64")]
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

#[cfg(target_arch = "x86_64")]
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
    let Some(idx) = fast_index(key.bits, key.tag) else {
        return u32::from(TAG_OTHER);
    };
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let id = obj.bits as u32;
    if id == engine.jit_global_object_id() {
        return 0;
    }

    if let Some(items) = engine.heap.dense(id) {
        if let Some(val) = items.get(idx) {
            if matches!(val, crate::value::Value::Tdz) {
                return u32::from(TAG_OTHER);
            }
            let (bits, tag) = encode_value(val);
            if tag == TAG_OTHER {
                return u32::from(TAG_OTHER);
            }
            unsafe { *out_bits = bits };
            return u32::from(tag);
        }
        return u32::from(TAG_OTHER);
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
            let (bits, tag) = encode_value(&val);
            if tag != TAG_OTHER {
                unsafe { *out_bits = bits };
                return u32::from(tag);
            }
        }
    }
    u32::from(TAG_OTHER)
}

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_set_prop(ctx: *mut JitContext, slots: *const JitVal, _strict: u32) -> u32 {
    let obj = unsafe { *slots };
    let key = unsafe { *slots.add(1) };
    let val = unsafe { *slots.add(2) };
    if obj.tag != TAG_OBJ || val.tag == TAG_OTHER {
        return 0;
    }
    let Some(idx) = fast_index(key.bits, key.tag) else {
        return 0;
    };
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let id = obj.bits as u32;
    if id == engine.jit_global_object_id() {
        return 0;
    }

    if let Some(items) = engine.heap.dense(id) {
        if let Some(slot) = items
            .get_mut(idx)
            .filter(|slot| !matches!(slot, crate::value::Value::Tdz))
        {
            *slot = decode_value(chunk, val.bits, val.tag);
            return 1;
        }
        if idx == items.len() {
            items.push(decode_value(chunk, val.bits, val.tag));
            return 1;
        }
        return 0;
    }

    if let Some(crate::value::Object::Typed(view)) = engine.heap.get(id) {
        if matches!(
            view.kind,
            crate::typed::Kind::View | crate::typed::Kind::I64 | crate::typed::Kind::U64
        ) || view.immutable
        {
            return 0;
        }
        let value = decode_value(chunk, val.bits, val.tag);
        if view.set(idx, &value, &engine.heap).is_ok() {
            return 1;
        }
    }
    0
}

#[cfg(target_arch = "x86_64")]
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
    let Some(val) = engine.jit_cached_global(&site.hit) else {
        return u32::from(TAG_OTHER);
    };
    let (bits, tag) = encode_value(val);
    if tag == TAG_OTHER {
        return u32::from(TAG_OTHER);
    }
    unsafe { *out_bits = bits };
    u32::from(tag)
}

#[cfg(target_arch = "x86_64")]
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
    if let Some(crate::bytecode::Constant::Str(name)) = chunk.constants.get(const_idx as usize)
        && engine.jit_global_exists(name) == Some(false)
    {
        unsafe { *out_bits = 0 };
        return u32::from(TAG_UNDEF);
    }
    u32::from(TAG_OTHER)
}

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_resolve_global(ctx: *mut JitContext, const_idx: u32) -> u32 {
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &*ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let Some(crate::bytecode::Constant::Str(name)) = chunk.constants.get(const_idx as usize) else {
        return 0;
    };
    match engine.jit_global_exists(name) {
        Some(false) => 1,
        Some(true) => 2,
        None => 0,
    }
}

#[cfg(target_arch = "x86_64")]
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
    let value = decode_value(chunk, val.bits, val.tag);
    if engine.jit_write_global(&site.hit, &value) {
        return 1;
    }
    engine.jit_warm_global(chunk, const_idx);
    u32::from(engine.jit_write_global(&site.hit, &value))
}

#[cfg(target_arch = "x86_64")]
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
    if matches!(val, crate::value::Value::Tdz) {
        return u32::from(TAG_OTHER);
    }
    let (bits, tag) = encode_value(&val);
    if tag == TAG_OTHER {
        return u32::from(TAG_OTHER);
    }
    unsafe { *out_bits = bits };
    u32::from(tag)
}

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_set_env(
    ctx: *mut JitContext,
    hops: u32,
    slot: u32,
    val_slot: *const JitVal,
) -> u32 {
    let val = unsafe { *val_slot };
    if val.tag == TAG_OTHER {
        return 0;
    }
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
    cur.set(slot as u16, decode_value(chunk, val.bits, val.tag));
    1
}

#[cfg(target_arch = "x86_64")]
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

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_array_push(ctx: *mut JitContext, slots: *const JitVal) -> u32 {
    let arr = unsafe { *slots };
    let val = unsafe { *slots.add(1) };
    if arr.tag != TAG_OBJ || val.tag == TAG_OTHER {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let Some(items) = engine.heap.dense(arr.bits as u32) else {
        return 0;
    };
    items.push(decode_value(chunk, val.bits, val.tag));
    1
}

#[cfg(target_arch = "x86_64")]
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
    items.push(crate::value::Value::Tdz);
    1
}

#[cfg(target_arch = "x86_64")]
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
    let Some(crate::bytecode::Constant::Str(name)) = chunk.constants.get(key.bits as usize) else {
        return 0;
    };
    let value = decode_value(chunk, val.bits, val.tag);
    engine.jit_define_prop(obj.bits as u32, name, value);
    1
}

#[cfg(target_arch = "x86_64")]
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

#[cfg(target_arch = "x86_64")]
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
#[cfg(target_arch = "x86_64")]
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
    let engine = unsafe { &*ctx.engine };
    match cur.get(slot as u16) {
        crate::value::Value::Object(id) => u32::from(!matches!(
            engine.heap.get(id),
            Some(crate::value::Object::Iterator(_))
        )),
        _ => 1,
    }
}

#[cfg(target_arch = "x86_64")]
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
    let engine = unsafe { &*ctx.engine };
    let Some(crate::value::Object::Array(elements)) = engine.heap.get(steps.bits as u32) else {
        return 0;
    };
    let val = elements
        .get(at as usize)
        .map(crate::value::Value::filled)
        .unwrap_or(crate::value::Value::Undefined);
    let (bits, tag) = encode_value(&val);
    if tag == TAG_OTHER {
        return 0;
    }
    unsafe { *out_bits = bits };
    u32::from(tag)
}

#[cfg(target_arch = "x86_64")]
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

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_in_op(ctx: *mut JitContext, slots: *const JitVal) -> u32 {
    let key = unsafe { *slots };
    let obj = unsafe { *slots.add(1) };
    if obj.tag != TAG_OBJ || key.tag != TAG_STR_CONST {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let Some(crate::bytecode::Constant::Str(name)) = chunk.constants.get(key.bits as usize) else {
        return 0;
    };
    match engine.jit_has_prop(obj.bits as u32, name) {
        Ok(b) => 1 + u32::from(b),
        Err(err) => {
            ctx.pending_err = Some(err);
            0xff
        }
    }
}

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_instanceof_op(ctx: *mut JitContext, slots: *const JitVal) -> u32 {
    let left = unsafe { *slots };
    let right = unsafe { *slots.add(1) };
    if left.tag == TAG_OTHER || right.tag == TAG_OTHER {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    let chunk = unsafe { &*ctx.chunk };
    let l = decode_value(chunk, left.bits, left.tag);
    let r = decode_value(chunk, right.bits, right.tag);
    match engine.jit_instanceof(&l, &r) {
        Ok(b) => 1 + u32::from(b),
        Err(err) => {
            ctx.pending_err = Some(err);
            0xff
        }
    }
}

#[cfg(target_arch = "x86_64")]
extern "C" fn helper_delete_op(ctx: *mut JitContext, slots: *const JitVal, strict: u32) -> u32 {
    let obj = unsafe { *slots };
    let key = unsafe { *slots.add(1) };
    if obj.tag != TAG_OBJ || key.tag != TAG_STR_CONST {
        return 0;
    }
    let ctx = unsafe { &mut *ctx };
    let engine = unsafe { &mut *ctx.engine };
    if obj.bits as u32 == engine.jit_global_object_id() {
        return 0;
    }
    let chunk = unsafe { &*ctx.chunk };
    let Some(crate::bytecode::Constant::Str(name)) = chunk.constants.get(key.bits as usize) else {
        return 0;
    };
    match engine.jit_delete_prop(obj.bits as u32, name) {
        Ok(done) => {
            if strict != 0 && !done {
                return 0;
            }
            1 + u32::from(done)
        }
        Err(err) => {
            ctx.pending_err = Some(err);
            0xff
        }
    }
}

#[cfg(target_arch = "x86_64")]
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
    let Some(crate::bytecode::Constant::Function(proto)) = chunk.constants.get(idx as usize) else {
        return 0;
    };
    let id = engine.jit_make_closure(proto, env);
    unsafe { *out_bits = id as u64 };
    1
}

#[cfg(target_arch = "x86_64")]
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

    // Fast path 1: simple JS closure -> execute directly in JIT (zero Frame/ScopeEnv/Rc alloc!).
    if let Some((proto_ptr, parent_env_ptr)) = engine.jit_simple_closure_raw(callee_id) {
        let proto = unsafe { &*proto_ptr };
        let chunk = &proto.chunk;
        let n_locals = chunk.n_locals as usize;
        if n_locals <= FAST_LOCALS && (!chunk.registers.is_empty() || chunk.n_locals <= 3) {
            if method {
                let this_slot = unsafe { *slots };
                if this_slot.tag == TAG_STR_CONST
                    || (!proto.is_arrow
                        && !proto.strict
                        && !matches!(this_slot.tag, TAG_OBJ | TAG_UNDEF | TAG_NULL))
                {
                    return 0;
                }
            }
            if arg_slots.iter().any(|a| a.tag == TAG_STR_CONST) {
                return 0;
            }
            if chunk.jit.bump()
                && let Some(compiled) = chunk.jit.get_or_compile(chunk)
                && compiled.promoted_globals.is_empty()
            {
                let mut regs = core::mem::MaybeUninit::<[u64; FAST_LOCALS]>::uninit();
                let mut tags = core::mem::MaybeUninit::<[u8; FAST_LOCALS]>::uninit();
                let mut dirty = core::mem::MaybeUninit::<[u8; FAST_LOCALS]>::uninit();
                let regs = unsafe {
                    let p = regs.as_mut_ptr() as *mut u64;
                    core::slice::from_raw_parts_mut(p, n_locals)
                };
                let tags = unsafe {
                    let p = tags.as_mut_ptr() as *mut u8;
                    let s = core::slice::from_raw_parts_mut(p, n_locals);
                    s.fill(TAG_UNDEF);
                    s
                };
                let dirty = unsafe {
                    let p = dirty.as_mut_ptr() as *mut u8;
                    let s = core::slice::from_raw_parts_mut(p, n_locals);
                    s.fill(0);
                    s
                };
                for &tdz in &chunk.let_slots {
                    if (tdz as usize) < n_locals {
                        tags[tdz as usize] = TAG_OTHER;
                    }
                }
                let first = if proto.is_arrow { 0 } else { 3 };
                let n_params = (argc as usize).min(chunk.n_params as usize);
                for (i, arg) in arg_slots.iter().take(n_params).enumerate() {
                    let slot = first + i;
                    if slot < n_locals {
                        regs[slot] = arg.bits;
                        tags[slot] = arg.tag;
                    }
                }
                let (this_bits, this_tag) = if proto.is_arrow {
                    (0, TAG_OTHER)
                } else if method {
                    let s = unsafe { *slots };
                    if !proto.strict && matches!(s.tag, TAG_UNDEF | TAG_NULL) {
                        engine.jit_global_this_encoded()
                    } else {
                        (s.bits, s.tag)
                    }
                } else if proto.strict {
                    (0, TAG_UNDEF)
                } else {
                    engine.jit_global_this_encoded()
                };

                ctx.steps_left -= 8;
                let before_steps = ctx.steps_left;
                let mut spill = core::mem::MaybeUninit::<[JitVal; MAX_SPILL]>::uninit();
                let mut sub = JitContext {
                    regs: regs.as_mut_ptr(),
                    tags: tags.as_mut_ptr(),
                    consts: compiled.consts.as_ptr(),
                    dirty: dirty.as_mut_ptr(),
                    spill: spill.as_mut_ptr() as *mut JitVal,
                    helpers: &HELPERS,
                    steps_left: before_steps,
                    exit_ip: 0,
                    ret_bits: 0,
                    this_bits,
                    exit_depth: 0,
                    status: STATUS_DEOPT,
                    ret_tag: TAG_UNDEF,
                    this_tag,
                    engine: ctx.engine,
                    chunk: Rc::as_ptr(chunk),
                    env: parent_env_ptr,
                    env_rc: None,
                    hops_bias: 1,
                    call_depth: ctx.call_depth + 1,
                    pending_val: None,
                    pending_err: None,
                };
                engine.jit_enter_call();
                run_code(compiled, compiled.entry_offset, &mut sub);
                ctx.steps_left = sub.steps_left;

                if sub.status == STATUS_RETURN {
                    engine.jit_leave_call();
                    if sub.ret_tag == TAG_STR_CONST {
                        ctx.pending_val = Some(decode_value(chunk, sub.ret_bits, sub.ret_tag));
                        return 0xff;
                    }
                    unsafe { *out_bits = sub.ret_bits };
                    return u32::from(sub.ret_tag);
                }
                if sub.status == STATUS_DEOPT && sub.pending_err.is_none() {
                    chunk.jit.note_deopt();
                }

                let caller_chunk = unsafe { &*ctx.chunk };
                let this_val = if method {
                    let s = unsafe { *slots };
                    decode_value(caller_chunk, s.bits, s.tag)
                } else {
                    crate::value::Value::Undefined
                };
                let mut args_vec = Vec::with_capacity(n_params);
                for arg in arg_slots.iter().take(n_params) {
                    args_vec.push(decode_value(caller_chunk, arg.bits, arg.tag));
                }
                let spilled_slice = unsafe {
                    core::slice::from_raw_parts(
                        spill.as_ptr() as *const JitVal,
                        sub.exit_depth as usize,
                    )
                };
                let mut spilled = Vec::with_capacity(sub.exit_depth as usize + 1);
                for item in spilled_slice {
                    spilled.push(decode_value(chunk, item.bits, item.tag));
                }
                if let Some(v) = sub.pending_val.take() {
                    spilled.push(v);
                }
                engine.jit_sync_steps_left(sub.steps_left);
                let result = if let Some(err) = sub.pending_err.take() {
                    Err(err)
                } else {
                    let (_, parent_env, home) = engine
                        .jit_simple_closure(callee_id)
                        .expect("closure kept alive while jit_depth > 0");
                    engine.jit_finish_deopt_call(
                        chunk.clone(),
                        parent_env,
                        home,
                        proto.is_arrow,
                        proto.strict,
                        this_val,
                        args_vec,
                        &regs[..n_locals],
                        &tags[..n_locals],
                        &dirty[..n_locals],
                        sub.exit_ip,
                        spilled,
                    )
                };
                engine.jit_leave_call();
                ctx.steps_left = engine.jit_steps_left();
                match result {
                    Ok(val) => {
                        let (bits, tag) = encode_value(&val);
                        if tag != TAG_OTHER {
                            unsafe { *out_bits = bits };
                            return u32::from(tag);
                        }
                        ctx.pending_val = Some(val);
                        return 0xff;
                    }
                    Err(err) => {
                        ctx.pending_err = Some(err);
                        return 0xff;
                    }
                }
            }
        }
        return 0;
    }

    // Fast path 2: pure stateless native (e.g. Math.sqrt, Math.floor, Array.prototype.push, etc.)
    if let Some(native_fn) = engine.jit_plain_native(callee_id) {
        if arg_slots.iter().any(|s| s.tag == TAG_OTHER) {
            return 0;
        }
        let caller_chunk = unsafe { &*ctx.chunk };
        let this_val = if method {
            let s = unsafe { *slots };
            if s.tag == TAG_OTHER {
                return 0;
            }
            decode_value(caller_chunk, s.bits, s.tag)
        } else {
            crate::value::Value::Undefined
        };
        let mut args_stack = [const { crate::value::Value::Undefined }; 8];
        if arg_slots.len() <= args_stack.len() {
            for (i, s) in arg_slots.iter().enumerate() {
                args_stack[i] = decode_value(caller_chunk, s.bits, s.tag);
            }
            let args_slice = &args_stack[..arg_slots.len()];
            match engine.jit_call_native(native_fn, this_val, args_slice) {
                Ok(val) => {
                    let (bits, tag) = encode_value(&val);
                    if tag != TAG_OTHER {
                        unsafe { *out_bits = bits };
                        return u32::from(tag);
                    }
                    ctx.pending_val = Some(val);
                    return 0xff;
                }
                Err(err) => {
                    ctx.pending_err = Some(err);
                    return 0xff;
                }
            }
        }
    }

    0
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn run_code(compiled: &compile::CompiledChunk, offset: usize, ctx: &mut JitContext) {
    type EntryFn = extern "C" fn(*mut JitContext, *const u8);
    let prologue: EntryFn = unsafe { core::mem::transmute(compiled.code.entry(0)) };
    let target = compiled.code.entry(offset);
    prologue(ctx as *mut JitContext, target);
}

// ------------------------------------------------------- VM entry points

/// Attempts On-Stack Replacement (OSR) at a backward-jump loop header `target_ip`.
#[cfg(target_arch = "x86_64")]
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

    frame.jit_pack_regs(&mut regs[..n_locals], &mut tags[..n_locals]);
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
        let Some(val) = engine.jit_cached_global(&site.hit) else {
            return Ok(None);
        };
        let (bits, tag) = encode_value(val);
        regs[n_locals + i] = bits;
        tags[n_locals + i] = tag;
    }
    let (this_bits, this_tag) = frame.jit_this_encoded();
    let env_ptr = frame.jit_env_ptr();
    let env_rc = Some(frame.jit_env_rc());
    let mut spill = core::mem::MaybeUninit::<[JitVal; MAX_SPILL]>::uninit();
    let steps_before = engine.jit_steps_left();
    if steps_before <= 0 {
        return Ok(None);
    }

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
        engine: engine as *mut Engine,
        chunk: Rc::as_ptr(&chunk),
        env: env_ptr,
        env_rc,
        hops_bias: 0,
        call_depth: 0,
        pending_val: None,
        pending_err: None,
    };

    engine.jit_enter_call();
    run_code(compiled, osr_off, &mut ctx);
    engine.jit_leave_call();

    engine.jit_sync_steps_left(ctx.steps_left);
    frame.jit_unpack_regs(&regs[..n_locals], &tags[..n_locals], &dirty[..n_locals]);
    // Flush dirty promoted globals back to global_object!
    for (i, &(const_idx, _)) in compiled.promoted_globals.iter().enumerate() {
        if dirty[n_locals + i] != 0
            && let Some(site) = chunk.hits.get(const_idx as usize)
        {
            let val = decode_value(&chunk, regs[n_locals + i], tags[n_locals + i]);
            let ok = engine.jit_write_global(&site.hit, &val);
            debug_assert!(ok);
        }
    }

    let spilled_slice = unsafe {
        core::slice::from_raw_parts(spill.as_ptr() as *const JitVal, ctx.exit_depth as usize)
    };
    match ctx.status {
        STATUS_RETURN => Ok(Some(Exit::Return(decode_value(
            &chunk,
            ctx.ret_bits,
            ctx.ret_tag,
        )))),
        STATUS_STEP_LIMIT => {
            frame.jit_restore_state(ctx.exit_ip, spilled_slice, None);
            engine.jit_check_steps()?;
            Ok(None)
        }
        _ => {
            if ctx.pending_err.is_none() && !engine.jit_gc_needed() {
                chunk.jit.note_deopt();
            }
            frame.jit_restore_state(ctx.exit_ip, spilled_slice, ctx.pending_val.take());
            if let Some(err) = ctx.pending_err.take() {
                return Err(err);
            }
            Ok(None)
        }
    }
}

/// Attempts to execute a hot simple function call directly in native x86-64
/// without allocating a [`Frame`] or [`ScopeEnv`].
#[cfg(target_arch = "x86_64")]
pub(crate) fn try_call_simple(
    engine: &mut Engine,
    caller: &mut Frame,
    count: u8,
    method: bool,
) -> Result<bool, Unwind> {
    if !engine.jit_can_nest(MAX_JIT_CALL_DEPTH as usize) {
        return Ok(false);
    }
    let Some((callee_id, at)) = caller.jit_peek_call(count, method) else {
        return Ok(false);
    };
    let Some((proto_ptr, parent_env_ptr)) = engine.jit_simple_closure_raw(callee_id) else {
        return Ok(false);
    };
    let proto = unsafe { &*proto_ptr };
    let chunk = &proto.chunk;
    let n_locals = chunk.n_locals as usize;
    if n_locals > FAST_LOCALS || (chunk.registers.is_empty() && n_locals > 3) {
        return Ok(false);
    }
    if method && !proto.is_arrow && !proto.strict && !caller.jit_receiver_is_object_or_nullish(at) {
        return Ok(false);
    }
    if !chunk.jit.bump() {
        return Ok(false);
    }
    let Some(compiled) = chunk.jit.get_or_compile(chunk) else {
        return Ok(false);
    };
    if !compiled.promoted_globals.is_empty() {
        return Ok(false);
    }
    let steps_before = engine.jit_steps_left();
    if steps_before <= 16 {
        return Ok(false);
    }

    let mut regs = core::mem::MaybeUninit::<[u64; FAST_LOCALS]>::uninit();
    let mut tags = core::mem::MaybeUninit::<[u8; FAST_LOCALS]>::uninit();
    let mut dirty = core::mem::MaybeUninit::<[u8; FAST_LOCALS]>::uninit();
    let regs = unsafe { core::slice::from_raw_parts_mut(regs.as_mut_ptr() as *mut u64, n_locals) };
    let tags = unsafe {
        let s = core::slice::from_raw_parts_mut(tags.as_mut_ptr() as *mut u8, n_locals);
        s.fill(TAG_UNDEF);
        s
    };
    let dirty = unsafe {
        let s = core::slice::from_raw_parts_mut(dirty.as_mut_ptr() as *mut u8, n_locals);
        s.fill(0);
        s
    };
    for &tdz in &chunk.let_slots {
        if (tdz as usize) < n_locals {
            tags[tdz as usize] = TAG_OTHER;
        }
    }
    let first = if proto.is_arrow { 0 } else { 3 };
    let n_params = usize::from(count).min(chunk.n_params as usize);
    let args_packed = caller.jit_pack_call_args(at, first, n_params, regs, tags);
    if !args_packed {
        return Ok(false);
    }
    let (this_bits, this_tag) = if proto.is_arrow {
        (0, TAG_OTHER)
    } else if method {
        let (bits, tag) = caller.jit_receiver_encoded(at);
        if !proto.strict && matches!(tag, TAG_UNDEF | TAG_NULL) {
            engine.jit_global_this_encoded()
        } else {
            (bits, tag)
        }
    } else if proto.strict {
        (0, TAG_UNDEF)
    } else {
        engine.jit_global_this_encoded()
    };

    let mut spill = core::mem::MaybeUninit::<[JitVal; MAX_SPILL]>::uninit();
    let mut ctx = JitContext {
        regs: regs.as_mut_ptr(),
        tags: tags.as_mut_ptr(),
        consts: compiled.consts.as_ptr(),
        dirty: dirty.as_mut_ptr(),
        spill: spill.as_mut_ptr() as *mut JitVal,
        helpers: &HELPERS,
        steps_left: steps_before - 8,
        exit_ip: 0,
        ret_bits: 0,
        this_bits,
        exit_depth: 0,
        status: STATUS_DEOPT,
        ret_tag: TAG_UNDEF,
        this_tag,
        engine: engine as *mut Engine,
        chunk: Rc::as_ptr(chunk),
        env: parent_env_ptr,
        env_rc: None,
        hops_bias: 1,
        call_depth: 0,
        pending_val: None,
        pending_err: None,
    };

    engine.jit_enter_call();
    run_code(compiled, compiled.entry_offset, &mut ctx);

    engine.jit_sync_steps_left(ctx.steps_left);

    if ctx.status == STATUS_RETURN {
        engine.jit_leave_call();
        let result = decode_value(chunk, ctx.ret_bits, ctx.ret_tag);
        caller.jit_finish_call(at, method, result);
        return Ok(true);
    }
    if ctx.status == STATUS_DEOPT && ctx.pending_err.is_none() {
        chunk.jit.note_deopt();
    }

    let (this_val, args_vec) = caller.jit_take_call(at, n_params, method);
    let spilled_slice = unsafe {
        core::slice::from_raw_parts(spill.as_ptr() as *const JitVal, ctx.exit_depth as usize)
    };
    let mut spilled = Vec::with_capacity(ctx.exit_depth as usize + 1);
    for item in spilled_slice {
        spilled.push(decode_value(chunk, item.bits, item.tag));
    }
    if let Some(v) = ctx.pending_val.take() {
        spilled.push(v);
    }
    let result = if let Some(err) = ctx.pending_err.take() {
        Err(err)
    } else if ctx.status == STATUS_STEP_LIMIT
        && let Err(err) = engine.jit_check_steps()
    {
        Err(err)
    } else {
        let (_, parent_env, home) = engine
            .jit_simple_closure(callee_id)
            .expect("closure kept alive while jit_depth > 0");
        engine.jit_finish_deopt_call(
            chunk.clone(),
            parent_env,
            home,
            proto.is_arrow,
            proto.strict,
            this_val,
            args_vec,
            &regs[..n_locals],
            &tags[..n_locals],
            &dirty[..n_locals],
            ctx.exit_ip,
            spilled,
        )
    };
    engine.jit_leave_call();
    let value = result?;
    caller.jit_push(value);
    Ok(true)
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn try_osr(
    _engine: &mut Engine,
    _frame: &mut Frame,
    _target_ip: usize,
) -> Result<Option<Exit>, Unwind> {
    Ok(None)
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn try_call_simple(
    _engine: &mut Engine,
    _caller: &mut Frame,
    _count: u8,
    _method: bool,
) -> Result<bool, Unwind> {
    Ok(false)
}
