//! Bytecode-to-x86-64 baseline JIT compiler.
//!
//! Compiles hot [`Chunk`]s (both functions and top-level scripts) directly to
//! native x86-64 + SSE2 machine code. Every virtual operand stack slot and
//! local register carries a 64-bit payload alongside a 1-byte type tag.
//! Intra-block type tracking eliminates redundant numeric tag checks, `Op::Mod`
//! uses an inline x86-64 `idiv` fast path for exact 32-bit integers, and any
//! unsupported opcode, type mismatch, or step-budget exhaustion jumps cleanly
//! to the shared deoptimization epilogue with exact bytecode `ip` and stack
//! depth.

use alloc::vec;
use alloc::vec::Vec;
use core::mem::offset_of;

use crate::bytecode::{Chunk, Constant, FunctionProto, Op};
use crate::jit::asm::{Asm, Cond, Label, REG_CACHE, Reg, SLOT_CACHE, Xmm};
use crate::jit::direct::{MAKES, METHOD, NOT_THIS_WAY, PLAIN};
use crate::jit::mem::CodeBuf;
use crate::jit::{
    JitContext, JitHelpers, JitSlot, JitVal, STATUS_DEOPT, STATUS_RETURN, STATUS_STEP_LIMIT,
    TAG_BOOL, TAG_NULL, TAG_NUM, TAG_OBJ, TAG_OTHER, TAG_STR_CONST, TAG_UNDEF,
};
use crate::value::layout::{self, Words, flag, kind};
use crate::value::{ALL, Proto, Site};

/// Maximum locals / virtual stack depth handled by the baseline JIT.
const MAX_JIT_LOCALS: usize = 256;
const MAX_JIT_STACK: usize = 96;
/// Maximum bytecode length compiled in one chunk (bounds compile time & code size).
const MAX_JIT_OPS: usize = 4096;

/// What is asked of texts so often that they are looked at first.
const TEXT_METHODS: &[&str] = &[
    "charAt",
    "charCodeAt",
    "codePointAt",
    "endsWith",
    "indexOf",
    "match",
    "replace",
    "slice",
    "split",
    "startsWith",
    "substring",
    "toLowerCase",
    "toString",
    "toUpperCase",
    "trim",
];

/// Compiled native code for one [`Chunk`].
pub struct CompiledChunk {
    pub code: CodeBuf,
    /// Constant `f64` table mirroring `chunk.constants` (0.0 for non-numbers).
    pub consts: Vec<f64>,
    /// Byte offset inside `code` for bytecode `ip = 0` (after prologue).
    pub entry_offset: usize,
    /// `(bytecode_ip, code_offset)` pairs for OSR loop-header entries at stack depth 0.
    pub osr_entries: Vec<(usize, usize)>,
    /// Global constant indices promoted to shadow registers `n_locals + i`
    /// (only populated for call-free chunks so globals cannot be aliased).
    pub promoted_globals: Vec<(u32, bool)>,
    /// Some of its variables are in an environment that a call has to make.
    pub needs_env: bool,
    pub words: Words,
    /// By instruction, what is open there: an index into `states`. Empty when
    /// nothing ever is.
    state_at: Vec<u16>,
    states: Vec<State>,
}

/// Something open around an instruction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Guard {
    /// A handler: where it goes, whether it is a `finally`, and the depth of the
    /// stack and of the loop environments where it was set.
    Handler {
        target: u32,
        finally: bool,
        depth: u16,
        loops: u16,
    },
    /// A `finally` block that was reached without an abrupt completion.
    Finally,
}

/// The handlers open at an instruction, outermost first, and how many loop
/// environments are entered.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct State {
    pub guards: Vec<Guard>,
    pub loops: u16,
}

impl State {
    /// The state after `op`, found at stack depth `d`. `None` if it does not
    /// match what is open.
    fn after(&self, op: Op, d: usize) -> Option<State> {
        let mut next = self.clone();
        let handler = |target, finally| Guard::Handler {
            target,
            finally,
            depth: d as u16,
            loops: self.loops,
        };
        match op {
            Op::PushHandler(target) => next.guards.push(handler(target, false)),
            Op::PushFinally(target) => next.guards.push(handler(target, true)),
            Op::PopHandler | Op::PopHandlers(_) | Op::FinallyBegin => {
                let count = match op {
                    Op::PopHandlers(count) => count,
                    _ => 1,
                };
                for _ in 0..count {
                    let last = |g: &Guard| matches!(g, Guard::Handler { .. });
                    let at = next.guards.iter().rposition(last)?;
                    next.guards.remove(at);
                }
                if op == Op::FinallyBegin {
                    next.guards.push(Guard::Finally);
                }
            }
            Op::FinallyComplete => {
                let at = next.guards.iter().rposition(|g| *g == Guard::Finally)?;
                next.guards.remove(at);
            }
            Op::LoopEnter(_) => next.loops += 1,
            Op::LoopExit => next.loops = next.loops.checked_sub(1)?,
            _ => {}
        }
        Some(next)
    }
}

impl CompiledChunk {
    /// What is open at the instruction `ip`; `None` for nothing.
    pub fn state(&self, ip: usize) -> Option<&State> {
        self.states.get(usize::from(*self.state_at.get(ip)?))
    }

    #[inline(always)]
    pub fn osr_offset(&self, ip: usize) -> Option<usize> {
        self.osr_entries
            .binary_search_by_key(&ip, |&(k, _)| k)
            .ok()
            .map(|i| self.osr_entries[i].1)
    }
}

/// Static CFG analysis result for a [`Chunk`].
struct Cfg {
    depths: Vec<Option<usize>>,
    is_target: Vec<bool>,
    is_loop_header: Vec<bool>,
    max_stack: usize,
    state_at: Vec<u16>,
    states: Vec<State>,
}

fn jump_target(next_ip: usize, offset: i32) -> Option<usize> {
    next_ip.checked_add_signed(offset as isize)
}

/// The operators to compile for any type after a value that is not a number made
/// the instruction at `ip` give up.
pub fn operators_at(chunk: &Chunk, ip: usize) -> Vec<u32> {
    let Some(op) = chunk.code.get(ip) else {
        return Vec::new();
    };
    let at = ip as u32;
    match op {
        Op::RegConst(..) => vec![at, at + 2],
        Op::RegOperand(_) | Op::ConstOperand(_) => vec![at, at + 1],
        // What a global kept in a register is fused with.
        Op::GetGlobal(_)
            if matches!(
                chunk.code.get(ip + 1),
                Some(Op::ConstOperand(_) | Op::ToNumeric)
            ) =>
        {
            vec![at + 1, at + 2]
        }
        Op::Bump(..) | Op::Neg | Op::Pos | Op::BitNot | Op::Inc | Op::Dec | Op::ToNumeric => {
            vec![at]
        }
        op if is_jit_binary(*op) => vec![at],
        _ => Vec::new(),
    }
}

/// How many values an instruction without code of its own takes from the stack
/// and leaves on it, if the interpreter can run it by itself.
fn effect(op: Op) -> Option<(usize, usize)> {
    Some(match op {
        Op::SuperCtor | Op::NewPrivate(_) => (0, 1),
        Op::Typeof
        | Op::ToText
        | Op::IterNew
        | Op::ForInKeys
        | Op::InitFields
        | Op::DefineClass(false)
        | Op::HidePrivate
        | Op::PassArgs(_)
        | Op::InitPrivate
        | Op::DestructureOpen => (1, 1),
        Op::MakeRegExp
        | Op::ObjectAssign
        | Op::ArrayPushSpread
        | Op::CallSpread
        | Op::NewSpread
        | Op::SuperGet
        | Op::DefineClass(true)
        | Op::TagStrings
        | Op::SuperCall => (2, 1),
        Op::DefineMethod(_)
        | Op::DefineGetter(_)
        | Op::DefineSetter(_)
        | Op::CallMethodSpread
        | Op::SuperSet(_) => (3, 1),
        Op::New(argc) => (usize::from(argc) + 1, 1),
        _ => return None,
    })
}

/// Whether the instruction works on the environment of the running function.
fn uses_env(op: &Op) -> bool {
    matches!(
        op,
        Op::GetLocal(_)
            | Op::SetLocal(_)
            | Op::MakeClosure(_)
            | Op::LoopEnter(_)
            | Op::LoopNext(_)
            | Op::LoopExit
            | Op::IterNext(..)
            | Op::ForInNext(..)
            | Op::IterClose(..)
            | Op::ToKeyFor(_)
            | Op::SuperCtor
            | Op::SuperGet
            | Op::SuperSet(_)
            | Op::SuperCall
            | Op::InitFields
            | Op::InitPrivate
    )
}

/// Computes static stack depth at every reachable bytecode `ip`.
fn analyze_cfg(chunk: &Chunk, wide: &[u32]) -> Option<Cfg> {
    let n = chunk.code.len();
    if n == 0 || n > MAX_JIT_OPS || chunk.n_locals as usize > MAX_JIT_LOCALS {
        return None;
    }

    let mut is_target = vec![false; n];
    let mut is_loop_header = vec![false; n];
    let mut has_back_edge = false;

    for (ip, op) in chunk.code.iter().enumerate() {
        let next = ip + 1;
        match *op {
            Op::Jump(off)
            | Op::JumpIfFalse(off)
            | Op::JumpIfTrue(off)
            | Op::JumpIfNullish(off)
            | Op::TagCached(off)
            | Op::IterNext(_, off)
            | Op::ForInNext(_, off) => {
                if let Some(t) = jump_target(next, off)
                    && t < n
                {
                    is_target[t] = true;
                    if off < 0 {
                        is_loop_header[t] = true;
                        has_back_edge = true;
                    }
                }
            }
            Op::PushHandler(t) | Op::PushFinally(t) => {
                if (t as usize) < n {
                    is_target[t as usize] = true;
                }
            }
            _ => {}
        }
    }

    if !has_back_edge && !chunk.runs_through {
        return None;
    }

    let mut depths: Vec<Option<usize>> = vec![None; n];
    let mut worklist: Vec<(usize, usize, u16)> = Vec::with_capacity(32);
    worklist.push((0, 0, 0));
    let mut states = vec![State::default()];
    let mut state_at = vec![0u16; n];
    let mut max_stack = 0usize;

    let mut run_worklist = |worklist: &mut Vec<(usize, usize, u16)>,
                            depths: &mut [Option<usize>]|
     -> Option<()> {
        while let Some((mut ip, mut d, mut state)) = worklist.pop() {
            loop {
                if ip >= n {
                    break;
                }
                if d > MAX_JIT_STACK {
                    return None;
                }
                if let Some(prev) = depths[ip] {
                    if prev != d || state_at[ip] != state {
                        return None;
                    }
                    break;
                }
                depths[ip] = Some(d);
                state_at[ip] = state;
                if d > max_stack {
                    max_stack = d;
                }

                let op = chunk.code[ip];
                match op {
                    Op::GetReg(s)
                    | Op::SetReg(s)
                    | Op::PopReg(s)
                    | Op::Bump(s, _, _)
                    | Op::RegConst(s, _)
                    | Op::RegOperand(s) => {
                        if s >= chunk.n_locals {
                            return None;
                        }
                    }
                    Op::RegReg(a, b) => {
                        if a >= chunk.n_locals || b >= chunk.n_locals {
                            return None;
                        }
                    }
                    _ => {}
                }
                // An operator that takes any type is compiled by itself.
                let narrow = !wide.contains(&(ip as u32));
                let can_fuse1 = ip + 1 < n && !is_target[ip + 1];
                let can_fuse2 = can_fuse1 && ip + 2 < n && !is_target[ip + 2];

                match op {
                    Op::Const(idx) => {
                        if !matches!(chunk.constants.get(idx as usize), Some(Constant::Number(_))) {
                            // Still advance stack depth so loops after string/fn constants are reached!
                            d += 1;
                            ip += 1;
                            continue;
                        }
                        d += 1;
                        ip += 1;
                    }
                    Op::Undefined | Op::Null | Op::True | Op::False | Op::This => {
                        d += 1;
                        ip += 1;
                    }
                    Op::Pop => {
                        d = d.checked_sub(1)?;
                        ip += 1;
                    }
                    Op::Dup => {
                        if d == 0 {
                            return None;
                        }
                        d += 1;
                        ip += 1;
                    }
                    Op::Swap => {
                        if d < 2 {
                            return None;
                        }
                        ip += 1;
                    }
                    Op::GetReg(_)
                    | Op::GetLocal(_)
                    | Op::GetOuter(_, _)
                    | Op::GetGlobal(_)
                    | Op::GetGlobalOrUndefined(_)
                    | Op::ResolveGlobal(_) => {
                        d += 1;
                        ip += 1;
                    }
                    Op::SetReg(_)
                    | Op::SetLocal(_)
                    | Op::SetOuter(_, _)
                    | Op::SetGlobal(_)
                    | Op::SetGlobalStrict(_)
                    | Op::DefineGlobal(_) => {
                        if d == 0 {
                            return None;
                        }
                        ip += 1;
                    }
                    Op::DeclareGlobal(_, _)
                    | Op::GlobalTdz(_)
                    | Op::TdzCheck(_)
                    | Op::LoopNext(_)
                    | Op::IterClose(_, _) => {
                        ip += 1;
                    }
                    Op::LoopEnter(_)
                    | Op::LoopExit
                    | Op::PushHandler(_)
                    | Op::PushFinally(_)
                    | Op::PopHandler
                    | Op::PopHandlers(_)
                    | Op::FinallyBegin
                    | Op::FinallyComplete => {
                        let next = states[usize::from(state)].after(op, d)?;
                        let known = states.iter().position(|s| *s == next);
                        state = known.unwrap_or_else(|| {
                            states.push(next);
                            states.len() - 1
                        }) as u16;
                        ip += 1;
                    }
                    // The strings of the template, if it ran before.
                    Op::TagCached(off) => {
                        worklist.push((jump_target(ip + 1, off)?, d + 1, state));
                        ip += 1;
                    }
                    Op::CheckResolved(_) => {
                        if d < 2 {
                            return None;
                        }
                        d -= 1;
                        ip += 1;
                    }
                    Op::ObjectSet => {
                        if d < 3 {
                            return None;
                        }
                        d -= 2;
                        ip += 1;
                    }
                    Op::PopReg(_) if can_fuse1 => {
                        d = d.checked_sub(1)?;
                        ip += 2;
                    }
                    Op::PopReg(_) => {
                        if d == 0 {
                            return None;
                        }
                        ip += 1;
                    }
                    Op::Bump(_, _, skip) => {
                        let next_ip = ip + 1 + skip as usize;
                        if !narrow || next_ip > n || (ip + 1..next_ip).any(|k| is_target[k]) {
                            d += 1;
                            ip += 1;
                        } else {
                            ip = next_ip;
                        }
                    }
                    Op::RegReg(_, _) if can_fuse1 => {
                        d += 2;
                        ip += 2;
                    }
                    Op::RegReg(_, _) => {
                        d += 1;
                        ip += 1;
                    }
                    Op::RegConst(_, idx)
                        if narrow
                            && can_fuse2
                            && matches!(
                                chunk.constants.get(idx as usize),
                                Some(Constant::Number(_))
                            )
                            && is_jit_binary(chunk.code[ip + 2]) =>
                    {
                        d += 1;
                        ip += 3;
                    }
                    Op::RegConst(_, _) => {
                        d += 1;
                        ip += 1;
                    }
                    Op::RegOperand(_)
                        if narrow && can_fuse1 && is_jit_binary(chunk.code[ip + 1]) =>
                    {
                        if d == 0 {
                            return None;
                        }
                        ip += 2;
                    }
                    Op::RegOperand(_) => {
                        d += 1;
                        ip += 1;
                    }
                    Op::ConstOperand(idx)
                        if narrow
                            && can_fuse1
                            && matches!(
                                chunk.constants.get(idx as usize),
                                Some(Constant::Number(_))
                            )
                            && is_jit_binary(chunk.code[ip + 1]) =>
                    {
                        if d == 0 {
                            return None;
                        }
                        ip += 2;
                    }
                    Op::ConstOperand(_) => {
                        d += 1;
                        ip += 1;
                    }
                    Op::GetField(_) if can_fuse1 => {
                        if d == 0 {
                            return None;
                        }
                        ip += 2;
                    }
                    Op::SetField(_, _) => {
                        if d < 2 {
                            return None;
                        }
                        d -= 1;
                        ip += 1;
                    }
                    Op::GetProp | Op::GetArg => {
                        if d < 2 {
                            return None;
                        }
                        d -= 1;
                        ip += 1;
                    }
                    Op::SetProp | Op::SetPropStrict => {
                        if d < 3 {
                            return None;
                        }
                        d -= 2;
                        ip += 1;
                    }
                    Op::NewArray | Op::NewObject | Op::MakeClosure(_) => {
                        d += 1;
                        ip += 1;
                    }
                    Op::ArrayPush | Op::ObjectProto => {
                        if d < 2 {
                            return None;
                        }
                        d -= 1;
                        ip += 1;
                    }
                    Op::ArrayHole => {
                        if d == 0 {
                            return None;
                        }
                        ip += 1;
                    }
                    Op::Call(argc) => {
                        let need = argc as usize + 1;
                        if d < need {
                            return None;
                        }
                        d = d - need + 1;
                        ip += 1;
                    }
                    Op::CallMethod(argc) => {
                        let need = argc as usize + 2;
                        if d < need {
                            return None;
                        }
                        d = d - need + 1;
                        ip += 1;
                    }
                    Op::Add
                    | Op::Sub
                    | Op::Mul
                    | Op::Div
                    | Op::Mod
                    | Op::Pow
                    | Op::BitAnd
                    | Op::BitOr
                    | Op::BitXor
                    | Op::Shl
                    | Op::Shr
                    | Op::UShr
                    | Op::Lt
                    | Op::Gt
                    | Op::Le
                    | Op::Ge
                    | Op::Eq
                    | Op::Ne
                    | Op::StrictEq
                    | Op::StrictNe
                    | Op::In
                    | Op::Instanceof
                    | Op::Delete(_) => {
                        if d < 2 {
                            return None;
                        }
                        d -= 1;
                        ip += 1;
                    }
                    Op::Neg
                    | Op::Pos
                    | Op::BitNot
                    | Op::Not
                    | Op::Inc
                    | Op::Dec
                    | Op::ToNumeric
                    | Op::Void
                    | Op::ToKey
                    | Op::ToKeyFor(_)
                    | Op::IterStep(_)
                    | Op::IterRest(_) => {
                        if d == 0 {
                            return None;
                        }
                        ip += 1;
                    }
                    Op::Jump(off) => {
                        let t = jump_target(ip + 1, off)?;
                        ip = t;
                    }
                    Op::JumpIfFalse(off) | Op::JumpIfTrue(off) | Op::JumpIfNullish(off) => {
                        if d == 0 {
                            return None;
                        }
                        let t = jump_target(ip + 1, off)?;
                        worklist.push((t, d, state));
                        ip += 1;
                    }
                    Op::Return | Op::TailReturn => {
                        if d == 0 {
                            return None;
                        }
                        break;
                    }
                    Op::Uninit => {
                        d += 1;
                        ip += 1;
                    }
                    Op::IterNext(_, off) | Op::ForInNext(_, off) => {
                        worklist.push((jump_target(ip + 1, off)?, d, state));
                        d += 1;
                        ip += 1;
                    }
                    _ => {
                        let Some((takes, leaves)) = effect(op) else {
                            break;
                        };
                        d = d.checked_sub(takes)? + leaves;
                        ip += 1;
                    }
                }
            }
        }
        Some(())
    };

    run_worklist(&mut worklist, &mut depths)?;
    // Also seed any unreached loop headers at depth 0 for OSR (e.g. loops after
    // class/destructuring setup in top-level scripts).
    for (h, &is_hdr) in is_loop_header.iter().enumerate() {
        if is_hdr && depths[h].is_none() {
            let mut probe = vec![(h, 0usize, 0u16)];
            let mut snapshot = depths.clone();
            if run_worklist(&mut probe, &mut snapshot).is_some() {
                depths = snapshot;
            }
        }
    }

    max_stack = (max_stack + 2).min(MAX_JIT_STACK);
    Some(Cfg {
        depths,
        is_target,
        is_loop_header,
        max_stack,
        state_at: if states.len() > 1 {
            state_at
        } else {
            Vec::new()
        },
        states,
    })
}

fn is_jit_binary(op: Op) -> bool {
    matches!(
        op,
        Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Pow
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
            | Op::UShr
            | Op::Lt
            | Op::Gt
            | Op::Le
            | Op::Ge
            | Op::Eq
            | Op::Ne
            | Op::StrictEq
            | Op::StrictNe
    )
}

/// Compiles `chunk` to native x86-64 machine code wrapped in a W^X [`CodeBuf`].
/// Operators in `wide` take any type instead of only numbers.
pub fn compile_chunk(chunk: &Chunk, wide: &[u32]) -> Option<CompiledChunk> {
    let cfg = analyze_cfg(chunk, wide)?;
    let consts: Vec<f64> = chunk
        .constants
        .iter()
        .map(|c| match c {
            Constant::Number(n) => *n,
            _ => 0.0,
        })
        .collect();

    // Only promote globals when NO loop-reachable code can call arbitrary JS.
    // Setup code before the first loop header (e.g. `var t = new Int32Array(1000)`)
    // runs before OSR entry and does not prevent promoting loop globals!
    let first_loop = cfg.is_loop_header.iter().position(|&b| b);
    let scan_from = first_loop.unwrap_or(0);
    let has_calls = !wide.is_empty()
        || chunk.code[scan_from..].iter().enumerate().any(|(off, op)| {
            cfg.depths[scan_from + off].is_some()
                && matches!(
                    op,
                    Op::Call(_)
                        | Op::CallMethod(_)
                        | Op::CallSpread
                        | Op::CallMethodSpread
                        | Op::New(_)
                        | Op::NewSpread
                        | Op::SuperCall
                        | Op::Yield
                        | Op::YieldStar
                        | Op::AsyncYieldStar
                        | Op::Await
                )
        });
    let mut promoted_globals: Vec<(u32, bool)> = Vec::new();
    if !has_calls && first_loop.is_some() {
        for (ip, op) in chunk.code.iter().enumerate().skip(scan_from) {
            if cfg.depths[ip].is_none() {
                continue;
            }
            let (idx, is_write) = match *op {
                Op::GetGlobal(idx) => (idx, false),
                Op::SetGlobal(idx) | Op::SetGlobalStrict(idx) | Op::DefineGlobal(idx) => {
                    (idx, true)
                }
                _ => continue,
            };
            if let Some(entry) = promoted_globals.iter_mut().find(|(k, _)| *k == idx) {
                entry.1 |= is_write;
            } else if promoted_globals.len() < 32
                && (chunk.n_locals as usize + promoted_globals.len()) < MAX_JIT_LOCALS
            {
                promoted_globals.push((idx, is_write));
            }
        }
    }

    let needs_env = chunk.code.iter().any(uses_env);
    let mut c = Compiler::new(chunk, &cfg, &promoted_globals, wide);
    c.own_env = needs_env;
    c.scope = layout::scope_words();
    c.array = layout::array_words();
    c.words = layout::vec_words();
    c.emit_all()?;
    let entry_offset = c.entry_offset;
    let osr_entries = c.osr_entries;
    let bytes = c.asm.finish()?;
    let code = CodeBuf::from_bytes(&bytes)?;
    Some(CompiledChunk {
        code,
        consts,
        entry_offset,
        osr_entries,
        promoted_globals,
        needs_env,
        words: layout::vec_words(),
        state_at: cfg.state_at,
        states: cfg.states,
    })
}

/// The x86 form of what `asm_a64.rs` has other instructions for.
#[cfg(not(target_arch = "aarch64"))]
impl Asm {
    /// The integer part of `src` if it is an `i32`; anything otherwise, so that
    /// only a caller that converts it back and compares can use it.
    fn truncate32(&mut self, dst: Reg, src: Xmm) {
        self.cvttsd2si32(dst, src);
    }

    /// `dst += src * by`, an address and a `src` whose upper half is clear;
    /// `src` is lost.
    fn add_scaled(&mut self, dst: Reg, src: Reg, by: u32) {
        self.scale32(src, by);
        self.add_ptr(dst, src);
    }

    /// `ToInt32(src)` in `dst`, and to `done`; goes on if it takes more work.
    fn to_int32(&mut self, dst: Reg, src: Xmm, done: Label) {
        self.cvttsd2si32(dst, src);
        self.cmp32_r_imm(dst, i32::MIN);
        self.jcc(Cond::Ne, done);
    }

    /// `R8 = Rax % divisor`, both 32 bits, not negative: by multiplying with
    /// the reciprocal, ~6 cycles instead of the ~35 of `idiv`. Changes `Rax`,
    /// `Rcx` and `Rdx`.
    fn rem_const(&mut self, dst: Reg, src: Reg, divisor: i32) {
        debug_assert!(dst == Reg::R8 && src == Reg::Rax);
        // Exact quotient q = (a * ceil(2^64 / d)) >> 64 for all 0 <= a <= i32::MAX.
        let magic = (1u128 << 64).div_ceil(divisor as u128) as u64;
        self.mov_rr(dst, src);
        self.mov_r_imm64(Reg::Rcx, magic);
        self.mul64(Reg::Rcx); // RDX = q
        self.imul32_r_r_imm32(Reg::Rdx, Reg::Rdx, divisor);
        self.sub32_rr(dst, Reg::Rdx); // a - q * d
    }

    /// Loads a constant. Changes `Rax`.
    fn mov_x_f64(&mut self, dst: Xmm, value: f64) {
        self.mov_r_imm64(Reg::Rax, value.to_bits());
        self.movq_x_r(dst, Reg::Rax);
    }
}

struct DeoptStub {
    label: Label,
    ip: usize,
    depth: usize,
    status: u32,
}

/// The interpreter's way for an instruction whose own code could not do it.
struct SlowStub {
    label: Label,
    ip: usize,
    depth: usize,
    takes: usize,
    next_ip: usize,
    /// Where the result is in its slot, whatever its type.
    resume: Label,
}

struct Compiler<'a> {
    chunk: &'a Chunk,
    cfg: &'a Cfg,
    asm: Asm,
    op_labels: Vec<Label>,
    deopts: Vec<DeoptStub>,
    epilogue: Label,
    deopt_common: Label,
    /// Total bytes reserved below `RBP` (always `16k + 8` so `RSP` is 16-byte aligned).
    sub_rsp: i32,
    /// Negative offset from `RBP` where virtual stack slot 0 lives (`[rbp + stack_base]`).
    stack_base: i32,
    entry_offset: usize,
    osr_entries: Vec<(usize, usize)>,
    /// Intra-block known tags (`0` = unknown, `TAG_NUM` = known f64, `TAG_BOOL` = known bool).
    slot_tag_known: [u8; MAX_JIT_STACK + 4],
    /// Intra-block known tags for uncaptured `frame.regs` slots (never aliased by calls!).
    reg_tag_known: [u8; MAX_JIT_LOCALS],
    /// Write-through SSE2 cache for virtual stack slots `0..4` (`Xmm4..Xmm7`).
    /// Memory always holds the authoritative value (deopt-safe), while loads read
    /// straight from the register to avoid x86-64 store-to-load forwarding stalls.
    slot_xmm_valid: [bool; 4],
    /// Write-through SSE2 cache for hot numeric locals/promoted globals (`Xmm8..Xmm15`).
    reg_xmm_slot: [Option<u16>; 8],
    promoted_globals: &'a [(u32, bool)],
    wide: &'a [u32],
    slow: Vec<SlowStub>,
    /// Calls make an environment, the innermost one here.
    own_env: bool,
    scope: Words,
    array: Words,
    words: Words,
}

impl<'a> Compiler<'a> {
    fn new(
        chunk: &'a Chunk,
        cfg: &'a Cfg,
        promoted_globals: &'a [(u32, bool)],
        wide: &'a [u32],
    ) -> Compiler<'a> {
        let mut asm = Asm::new();
        let op_labels = (0..chunk.code.len()).map(|_| asm.fresh_label()).collect();
        let epilogue = asm.fresh_label();
        let deopt_common = asm.label();
        let raw = (cfg.max_stack * 16 + 32) as i32;
        let sub_rsp = raw + 8;
        let stack_base = -raw;
        Compiler {
            chunk,
            cfg,
            asm,
            op_labels,
            deopts: Vec::new(),
            epilogue,
            deopt_common,
            sub_rsp,
            stack_base,
            entry_offset: 0,
            osr_entries: Vec::new(),
            slot_tag_known: [0; MAX_JIT_STACK + 4],
            reg_tag_known: [0; MAX_JIT_LOCALS],
            slot_xmm_valid: [false; 4],
            reg_xmm_slot: [None; 8],
            promoted_globals,
            wide,
            slow: Vec::new(),
            own_env: true,
            scope: Words::default(),
            array: Words::default(),
            words: Words::default(),
        }
    }

    // ---- The heap, read in place. `RAX`, `RCX`, `RDX`, `RSI`, `RDI` and the
    // first two XMM registers are free for it.

    /// `into` = the address of the object `id`, which is lost.
    fn emit_object(&mut self, into: Reg, id: Reg) {
        self.asm
            .mov_r_ptr(into, Reg::Rbx, offset_of!(JitContext, objects) as i32);
        self.asm.mov_r_ptr(into, into, 0);
        self.asm.add_scaled(into, id, layout::OBJECT_SIZE as u32);
    }

    /// Goes to `other` unless the slot holds an object; its id to `into`.
    fn emit_id(&mut self, slot: usize, into: Reg, other: Label) {
        if self.slot_tag_known[slot] != TAG_OBJ {
            self.asm
                .cmp8_mem_imm(Reg::Rbp, self.slot_tag(slot), TAG_OBJ);
            self.asm.jcc(Cond::Ne, other);
        }
        self.asm.mov32_r_mem(into, Reg::Rbp, self.slot_bits(slot));
    }

    /// Copies the value at `RDX + at` to `slot`; those that are counted or need
    /// a look go to `other`, `undefined` too unless `any`.
    fn emit_load(&mut self, at: usize, slot: usize, any: bool, other: Label) {
        let payload = (at + layout::PAYLOAD) as i32;
        let [object, truth, rest, store] = core::array::from_fn(|_| self.asm.label());
        self.asm.movzx8_r_mem(Reg::Rax, Reg::Rdx, at as i32);
        self.asm.cmp32_r_imm(Reg::Rax, TAG_NUM.into());
        self.asm.jcc(Cond::Ne, object);
        self.asm.movsd_x_mem(Xmm::Xmm0, Reg::Rdx, payload);
        self.asm
            .movsd_mem_x(Reg::Rbp, self.slot_bits(slot), Xmm::Xmm0);
        self.asm.jmp(store);
        self.asm.bind(object);
        self.asm.cmp32_r_imm(Reg::Rax, TAG_OBJ.into());
        self.asm.jcc(Cond::Ne, truth);
        self.asm.mov32_r_mem(Reg::Rcx, Reg::Rdx, payload);
        self.asm.cmp32_r_imm(Reg::Rcx, ALL as i32);
        self.asm.jcc(Cond::E, other);
        self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(slot), Reg::Rcx);
        self.asm.jmp(store);
        self.asm.bind(truth);
        self.asm.cmp32_r_imm(Reg::Rax, TAG_BOOL.into());
        self.asm.jcc(Cond::Ne, rest);
        self.asm.movzx8_r_mem(Reg::Rcx, Reg::Rdx, payload);
        self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(slot), Reg::Rcx);
        self.asm.jmp(store);
        self.asm.bind(rest);
        // `null`, and before it `undefined`: nothing else is above a truth value
        // and not counted.
        let least = if any { TAG_UNDEF } else { TAG_NULL };
        self.asm.cmp32_r_imm(Reg::Rax, least.into());
        self.asm.jcc(Cond::B, other);
        self.asm.cmp32_r_imm(Reg::Rax, TAG_NULL.into());
        self.asm.jcc(Cond::A, other);
        self.asm.mov_mem_imm32(Reg::Rbp, self.slot_bits(slot), 0);
        self.asm.bind(store);
        self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(slot), Reg::Rax);
    }

    /// Writes `slot` over the value at `RDX`; to `other` if either is counted,
    /// or what is there is a hole or an accessor and not `fresh`.
    fn emit_store(&mut self, slot: usize, fresh: bool, other: Label) {
        self.asm.movzx8_r_mem(Reg::Rax, Reg::Rdx, 0);
        self.asm.cmp32_r_imm(Reg::Rax, TAG_NULL.into());
        self.asm.jcc(Cond::A, other);
        if !fresh {
            self.asm.cmp32_r_imm(Reg::Rax, TAG_OTHER.into());
            self.asm.jcc(Cond::E, other);
        }
        self.asm
            .movzx8_r_mem(Reg::Rax, Reg::Rbp, self.slot_tag(slot));
        self.asm.cmp32_r_imm(Reg::Rax, TAG_NULL.into());
        self.asm.jcc(Cond::A, other);
        self.asm.cmp32_r_imm(Reg::Rax, TAG_OTHER.into());
        self.asm.jcc(Cond::E, other);
        self.asm
            .movsd_x_mem(Xmm::Xmm0, Reg::Rbp, self.slot_bits(slot));
        self.asm
            .movsd_mem_x(Reg::Rdx, layout::PAYLOAD as i32, Xmm::Xmm0);
        self.asm.mov8_mem_r(Reg::Rdx, 0, Reg::Rax);
    }

    /// `RDX` = the address of a variable `hops` environments up.
    fn emit_variable(&mut self, hops: u16, slot: u16, other: Label) {
        let up = hops - u16::from(!self.own_env);
        self.asm
            .mov_r_ptr(Reg::Rdx, Reg::Rbx, offset_of!(JitContext, env) as i32);
        self.asm.test_rr(Reg::Rdx, Reg::Rdx);
        self.asm.jcc(Cond::E, other);
        // The parents are counted pointers: what they hold is further on.
        let mut at = 0;
        for _ in 0..up {
            self.asm
                .mov_r_ptr(Reg::Rdx, Reg::Rdx, (at + layout::SCOPE_PARENT) as i32);
            self.asm.test_rr(Reg::Rdx, Reg::Rdx);
            self.asm.jcc(Cond::E, other);
            at = layout::COUNTED;
        }
        self.asm.mov32_r_imm(Reg::Rcx, slot.into());
        self.asm
            .mov32_r_mem(Reg::Rax, Reg::Rdx, (at + layout::SCOPE_START) as i32);
        self.asm.sub32_rr(Reg::Rcx, Reg::Rax);
        self.asm
            .mov32_r_mem(Reg::Rax, Reg::Rdx, (at + self.scope.len) as i32);
        self.asm.cmp32_rr(Reg::Rcx, Reg::Rax);
        self.asm.jcc(Cond::Ae, other);
        self.asm
            .mov_r_ptr(Reg::Rdx, Reg::Rdx, (at + self.scope.pointer) as i32);
        self.asm
            .add_scaled(Reg::Rdx, Reg::Rcx, layout::VALUE_SIZE as u32);
    }

    /// `RDX` = the address of the value of a field of the object in `slot`, if
    /// it is where it was the last time; it was found `depth` prototypes up.
    fn emit_field(&mut self, slot: usize, site: &Site, depth: u32, write: bool, other: Label) {
        self.emit_id(slot, Reg::Rcx, other);
        self.emit_object(Reg::Rdx, Reg::Rcx);
        if !write {
            // Those of a function are apart.
            let [plain, native, found] = core::array::from_fn(|_| self.asm.label());
            self.asm.cmp8_mem_imm(Reg::Rdx, 0, kind::FUNCTION);
            self.asm.jcc(Cond::Ne, native);
            self.asm
                .mov_r_ptr(Reg::Rdx, Reg::Rdx, layout::FIELDS as i32);
            self.asm.jmp(found);
            self.asm.bind(native);
            self.asm.cmp8_mem_imm(Reg::Rdx, 0, kind::NATIVE);
            self.asm.jcc(Cond::Ne, plain);
            self.asm
                .mov_r_ptr(Reg::Rdx, Reg::Rdx, layout::NATIVE_FIELDS as i32);
            self.asm.bind(found);
            self.asm.test_rr(Reg::Rdx, Reg::Rdx);
            self.asm.jcc(Cond::E, other);
            self.asm.sub_r_imm32(Reg::Rdx, layout::FIELDS_AT as i32);
            let known = self.asm.label();
            self.emit_site(site, depth, write, Some((plain, known)), other);
            return;
        }
        self.emit_site(site, depth, write, None, other);
    }

    /// Puts the method of texts that `site` found over the text in `slot` and
    /// goes on at `done`; an object goes on here, anything else at `other`.
    fn emit_text_method(
        &mut self,
        slot: usize,
        site: &Site,
        depth: u32,
        other: Label,
        done: Label,
    ) {
        let [text, object] = core::array::from_fn(|_| self.asm.label());
        self.asm
            .movzx8_r_mem(Reg::Rax, Reg::Rbp, self.slot_tag(slot));
        self.asm.cmp32_r_imm(Reg::Rax, TAG_STR_CONST.into());
        self.asm.jcc(Cond::B, object);
        self.asm.jcc(Cond::E, text);
        // Held: a text or a `BigInt`.
        self.asm
            .mov32_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(slot));
        self.asm
            .mov_r_ptr(Reg::Rdx, Reg::Rbx, offset_of!(JitContext, held) as i32);
        let list = self.words.pointer as i32 - self.words.len as i32;
        self.asm.mov_r_ptr(Reg::Rdx, Reg::Rdx, list);
        self.asm.scale32(Reg::Rcx, layout::VALUE_SIZE as u32);
        self.asm.add_ptr(Reg::Rdx, Reg::Rcx);
        self.asm.cmp8_mem_imm(Reg::Rdx, 0, layout::tag::TEXT);
        self.asm.jcc(Cond::Ne, other);
        self.asm.bind(text);
        self.asm.mov32_r_imm(Reg::Rcx, Proto::String.id());
        self.emit_object(Reg::Rdx, Reg::Rcx);
        self.emit_site(site, depth, false, None, other);
        self.emit_load(layout::VALUES, slot, false, other);
        self.asm.jmp(done);
        self.asm.bind(object);
    }

    /// The same for a name of the global object.
    fn emit_global(&mut self, site: &Site, other: Label) {
        self.asm
            .mov32_r_mem(Reg::Rcx, Reg::Rbx, offset_of!(JitContext, global) as i32);
        self.emit_object(Reg::Rdx, Reg::Rcx);
        // No `let` or `const` was added that could hide it.
        self.asm
            .mov_r_address(Reg::Rdi, core::ptr::from_ref(site) as usize);
        self.asm
            .mov_r_ptr(Reg::Rcx, Reg::Rbx, offset_of!(JitContext, stamp) as i32);
        self.asm.mov32_r_mem(Reg::Rcx, Reg::Rcx, 0);
        self.asm
            .mov32_r_mem(Reg::Rax, Reg::Rdi, layout::SITE_STAMP as i32);
        self.asm.cmp32_rr(Reg::Rcx, Reg::Rax);
        self.asm.jcc(Cond::Ne, other);
        self.emit_site(site, 0, false, None, other);
    }

    /// The same for the object at `RDX`. With two labels, it is the names of a
    /// function that are there; at the first one goes on what is no function.
    fn emit_site(
        &mut self,
        site: &Site,
        depth: u32,
        write: bool,
        function: Option<(Label, Label)>,
        other: Label,
    ) {
        if let Some((plain, known)) = function {
            self.asm.jmp(known);
            self.asm.bind(plain);
            self.asm.cmp8_mem_imm(Reg::Rdx, 0, kind::PLAIN);
            self.asm.jcc(Cond::Ne, other);
            self.asm.bind(known);
        }
        self.asm
            .mov_r_address(Reg::Rdi, core::ptr::from_ref(site) as usize);
        self.asm
            .cmp8_mem_imm(Reg::Rdi, layout::SITE_DEPTH as i32, depth as u8);
        self.asm.jcc(Cond::Ne, other);
        if write {
            self.asm
                .cmp8_mem_imm(Reg::Rdi, layout::SITE_WRITABLE as i32, 1);
            self.asm.jcc(Cond::Ne, other);
        }
        let mut shape = layout::SITE_SHAPE;
        for hop in 0..=depth as usize {
            if hop > 0 || function.is_none() {
                self.asm.cmp8_mem_imm(Reg::Rdx, 0, kind::PLAIN);
                self.asm.jcc(Cond::Ne, other);
            }
            self.asm
                .mov32_r_mem(Reg::Rcx, Reg::Rdx, layout::SHAPE as i32);
            self.asm.mov32_r_mem(Reg::Rax, Reg::Rdi, shape as i32);
            self.asm.cmp32_rr(Reg::Rcx, Reg::Rax);
            self.asm.jcc(Cond::Ne, other);
            if hop == depth as usize {
                break;
            }
            // The prototype it has, which has to be the one it had.
            let next = layout::SITE_HOPS + hop * 8;
            self.asm
                .mov32_r_mem(Reg::Rcx, Reg::Rdx, layout::PROTOTYPE as i32);
            self.asm.mov32_r_mem(Reg::Rax, Reg::Rdi, next as i32);
            self.asm.cmp32_rr(Reg::Rcx, Reg::Rax);
            self.asm.jcc(Cond::Ne, other);
            self.emit_object(Reg::Rdx, Reg::Rcx);
            shape = next + 4;
        }
        self.asm.mov_r_ptr(Reg::Rdx, Reg::Rdx, layout::SLOTS as i32);
        self.asm
            .mov32_r_mem(Reg::Rcx, Reg::Rdi, layout::SITE_SLOT as i32);
        self.asm
            .add_scaled(Reg::Rdx, Reg::Rcx, layout::VALUE_SIZE as u32);
    }

    /// `RDX` = the address of an element of the array in `slot`, its index in
    /// the next one, if nothing in `not` is said of the array.
    fn emit_element(&mut self, slot: usize, not: u8, other: Label) {
        if self.slot_tag_known[slot + 1] != TAG_NUM {
            self.asm
                .cmp8_mem_imm(Reg::Rbp, self.slot_tag(slot + 1), TAG_NUM);
            self.asm.jcc(Cond::Ne, other);
        }
        self.asm
            .movsd_x_mem(Xmm::Xmm0, Reg::Rbp, self.slot_bits(slot + 1));
        self.asm.truncate32(Reg::Rsi, Xmm::Xmm0);
        self.asm.cvtsi2sd32(Xmm::Xmm1, Reg::Rsi);
        self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
        self.asm.jcc(Cond::P, other);
        self.asm.jcc(Cond::Ne, other);
        self.emit_id(slot, Reg::Rcx, other);
        self.emit_flags(not, other);
        self.emit_object(Reg::Rdx, Reg::Rcx);
        self.asm.cmp8_mem_imm(Reg::Rdx, 0, kind::ARRAY);
        self.asm.jcc(Cond::Ne, other);
        self.asm
            .mov32_r_mem(Reg::Rax, Reg::Rdx, self.array.len as i32);
        self.asm.cmp32_rr(Reg::Rsi, Reg::Rax);
        self.asm.jcc(Cond::Ae, other);
        self.asm
            .mov_r_ptr(Reg::Rdx, Reg::Rdx, self.array.pointer as i32);
        self.asm
            .add_scaled(Reg::Rdx, Reg::Rsi, layout::VALUE_SIZE as u32);
    }

    /// Puts over the value in `slot` whether its type is (or is not) `name` and
    /// goes on at `done`; what takes a closer look goes to `other`.
    fn emit_typeof_is(&mut self, slot: usize, name: &str, same: bool, done: Label, other: Label) {
        let tag = match name {
            "number" => TAG_NUM,
            "boolean" => TAG_BOOL,
            "undefined" => TAG_UNDEF,
            "string" => TAG_STR_CONST,
            "object" => TAG_NULL,
            "function" => TAG_OTHER,
            _ => return,
        };
        let [yes, no, rest] = core::array::from_fn(|_| self.asm.label());
        self.asm
            .movzx8_r_mem(Reg::Rax, Reg::Rbp, self.slot_tag(slot));
        self.asm.cmp32_r_imm(Reg::Rax, TAG_STR_CONST.into());
        self.asm.jcc(Cond::A, other);
        if let "object" | "function" = name {
            self.asm.cmp32_r_imm(Reg::Rax, TAG_OBJ.into());
            self.asm.jcc(Cond::Ne, rest);
            self.asm
                .mov32_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(slot));
            self.emit_object(Reg::Rdx, Reg::Rcx);
            self.asm.movzx8_r_mem(Reg::Rax, Reg::Rdx, 0);
            self.asm.cmp32_r_imm(Reg::Rax, kind::NATIVE.into());
            self.asm.jcc(Cond::A, other);
            self.asm.cmp32_r_imm(Reg::Rax, kind::FUNCTION.into());
            let [function, object] = if name == "function" {
                [yes, no]
            } else {
                [no, yes]
            };
            self.asm.jcc(Cond::Ae, function);
            self.asm.jmp(object);
            self.asm.bind(rest);
        }
        if name != "function" {
            self.asm.cmp32_r_imm(Reg::Rax, tag.into());
            self.asm.jcc(Cond::E, yes);
        }
        for (label, found) in [(no, false), (yes, true)] {
            self.asm.bind(label);
            self.store_const_tag_slot(slot, i32::from(found == same), TAG_BOOL);
            self.asm.jmp(done);
        }
    }

    /// Puts the length of the array in `slot` over it and goes on at `done`;
    /// anything else goes on here.
    fn emit_length(&mut self, slot: usize, done: Label) {
        let other = self.asm.label();
        self.emit_id(slot, Reg::Rcx, other);
        self.emit_flags(flag::NAMED, other);
        self.emit_object(Reg::Rdx, Reg::Rcx);
        self.asm.cmp8_mem_imm(Reg::Rdx, 0, kind::ARRAY);
        self.asm.jcc(Cond::Ne, other);
        self.asm
            .mov32_r_mem(Reg::Rax, Reg::Rdx, self.array.len as i32);
        self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::Rax);
        self.asm
            .movsd_mem_x(Reg::Rbp, self.slot_bits(slot), Xmm::Xmm0);
        self.asm
            .mov8_mem_imm(Reg::Rbp, self.slot_tag(slot), TAG_NUM);
        self.asm.jmp(done);
        self.asm.bind(other);
    }

    /// Goes to `other` if any of `not` is said of the object in `RCX`.
    fn emit_flags(&mut self, not: u8, other: Label) {
        self.asm
            .mov_r_ptr(Reg::Rax, Reg::Rbx, offset_of!(JitContext, flags) as i32);
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rax, 0);
        self.asm.add_ptr(Reg::Rax, Reg::Rcx);
        self.asm.movzx8_r_mem(Reg::Rax, Reg::Rax, 0);
        self.asm.mov32_r_imm(Reg::Rdi, not.into());
        self.asm.and32_rr(Reg::Rax, Reg::Rdi);
        self.asm.test32_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::Ne, other);
    }

    /// Calls the function in `callee`, its id in `RCX`, as `direct` says; to
    /// `other` if it cannot be called so.
    fn emit_direct(&mut self, (callee, argc, how): (usize, u8, u32), other: Label) {
        self.emit_object(Reg::Rdi, Reg::Rcx);
        self.asm.cmp8_mem_imm(Reg::Rdi, 0, kind::FUNCTION);
        self.asm.jcc(Cond::Ne, other);
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rdi, layout::CODE as i32);
        let chunk = layout::COUNTED + offset_of!(FunctionProto, chunk);
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rax, chunk as i32);
        let direct = layout::COUNTED + offset_of!(Chunk, jit) + JitSlot::DIRECT;
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rax, direct as i32);
        self.asm.test_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::E, other);
        self.asm
            .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(callee));
        self.asm.mov32_r_imm(Reg::Rdx, argc.into());
        self.asm.mov32_r_imm(Reg::Rcx, how);
        self.asm.call_r(Reg::Rax);
        self.invalidate_all_xmm();
    }

    /// Has the interpreter run the instruction at `ip`, which takes the top
    /// `takes` values of the `depth` on the stack: its result is left in their
    /// place. `over` is where an iteration goes when it ends.
    fn emit_interpret(
        &mut self,
        (ip, next_ip): (usize, usize),
        depth: usize,
        takes: usize,
        over: Option<Label>,
    ) {
        let base = depth - takes;
        let before = self.deopt_label(ip, depth, STATUS_DEOPT);
        let after = self.deopt_label(next_ip, base, STATUS_DEOPT);
        self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
        self.asm.mov32_r_imm(Reg::Rsi, ip as u32);
        self.asm.mov32_r_imm(Reg::Rdx, (takes | depth << 8) as u32);
        self.asm.lea_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(base));
        self.asm.lea_r_mem(Reg::R8, Reg::Rbp, self.scratch_out());
        self.call_helper(offset_of!(JitHelpers, interpret) as i32);
        self.asm.test32_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::E, before);
        self.asm.cmp32_r_imm(Reg::Rax, 0xff);
        self.asm.jcc(Cond::E, after);
        if let Some(over) = over {
            self.asm.cmp32_r_imm(Reg::Rax, 0xfe);
            self.asm.jcc(Cond::E, over);
        }
        self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
        self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(base), Reg::Rcx);
        self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(base), Reg::Rax);
    }

    /// Where to jump when the code of the instruction at `ip` cannot do it, and
    /// the place just after that code, to be bound there: from it on nothing is
    /// known of the result.
    fn slow_label(&mut self, ip: usize, next_ip: usize, depth: usize, takes: usize) -> [Label; 2] {
        let (label, resume) = (self.asm.fresh_label(), self.asm.fresh_label());
        self.slow.push(SlowStub {
            label,
            ip,
            depth,
            takes,
            next_ip,
            resume,
        });
        [label, resume]
    }

    /// The operator at `ip` for values of any type: numbers here, the rest as
    /// the interpreter does.
    fn emit_wide(&mut self, op: Op, ip: usize, d: usize) {
        let takes = if is_jit_binary(op) { 2 } else { 1 };
        self.invalidate_all_xmm();
        let base = d - takes;
        let [slow, resume] = self.slow_label(ip, ip + 1, d, takes);
        for slot in base..d {
            self.asm
                .cmp8_mem_imm(Reg::Rbp, self.slot_tag(slot), TAG_NUM);
            self.asm.jcc(Cond::Ne, slow);
        }
        self.asm
            .movsd_x_mem(Xmm::Xmm0, Reg::Rbp, self.slot_bits(base));
        match op {
            Op::Pos | Op::ToNumeric => {}
            Op::Inc | Op::Dec => {
                let delta = if op == Op::Inc { 1.0 } else { -1.0 };
                self.asm.mov_x_f64(Xmm::Xmm1, delta);
                self.asm.addsd(Xmm::Xmm0, Xmm::Xmm1);
                self.store_num_slot(base, Xmm::Xmm0);
            }
            Op::Neg => {
                self.asm.movq_r_x(Reg::Rax, Xmm::Xmm0);
                self.asm.mov_r_imm64(Reg::Rcx, 1u64 << 63);
                self.asm.xor_rr(Reg::Rax, Reg::Rcx);
                self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(base), Reg::Rax);
            }
            Op::BitNot => {
                self.emit_to_int32(Reg::Rax, Xmm::Xmm0);
                self.asm.not32_r(Reg::Rax);
                self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::Rax);
                self.store_num_slot(base, Xmm::Xmm0);
            }
            _ => {
                self.asm
                    .movsd_x_mem(Xmm::Xmm1, Reg::Rbp, self.slot_bits(base + 1));
                self.emit_binary_nums(op, base);
            }
        }
        self.asm.bind(resume);
        self.slot_tag_known[base..d].fill(0);
        if is_cmp_op(op) {
            self.slot_tag_known[base] = TAG_BOOL;
        }
        self.invalidate_all_xmm();
    }

    #[inline(always)]
    fn slot_xmm(slot: usize) -> Option<Xmm> {
        SLOT_CACHE.get(slot).copied()
    }

    #[inline(always)]
    fn reg_xmm(reg_slot: u16) -> (usize, Xmm) {
        let bank = reg_slot as usize % REG_CACHE.len();
        (bank, REG_CACHE[bank])
    }

    #[inline(always)]
    fn invalidate_slot_xmm(&mut self, slot: usize) {
        if slot < 4 {
            self.slot_xmm_valid[slot] = false;
        }
    }

    #[inline(always)]
    fn invalidate_reg_xmm(&mut self, reg_slot: u16) {
        let (bank, _) = Self::reg_xmm(reg_slot);
        if self.reg_xmm_slot[bank] == Some(reg_slot) {
            self.reg_xmm_slot[bank] = None;
        }
    }

    fn invalidate_all_xmm(&mut self) {
        self.slot_xmm_valid = [false; 4];
        self.reg_xmm_slot = [None; 8];
    }

    fn promoted_slot(&self, const_idx: u32) -> Option<u16> {
        self.promoted_globals
            .iter()
            .position(|&(k, _)| k == const_idx)
            .map(|i| self.chunk.n_locals + i as u16)
    }

    fn reset_known(&mut self) {
        self.slot_tag_known.fill(0);
        self.reg_tag_known.fill(0);
        self.invalidate_all_xmm();
    }

    #[inline(always)]
    fn slot_bits(&self, slot: usize) -> i32 {
        self.stack_base + (slot as i32) * 16
    }

    #[inline(always)]
    fn slot_tag(&self, slot: usize) -> i32 {
        self.stack_base + (slot as i32) * 16 + 8
    }

    #[inline(always)]
    fn scratch_out(&self) -> i32 {
        -16
    }

    fn deopt_label(&mut self, ip: usize, depth: usize, status: u32) -> Label {
        let label = self.asm.fresh_label();
        self.deopts.push(DeoptStub {
            label,
            ip,
            depth,
            status,
        });
        label
    }

    fn emit_deopt(&mut self, ip: usize, depth: usize) {
        let lbl = self.deopt_label(ip, depth, STATUS_DEOPT);
        self.asm.jmp(lbl);
    }

    fn load_num_slot(&mut self, dst: Xmm, slot: usize, fail: Label) {
        if self.slot_tag_known[slot] == TAG_NUM
            && let Some(cached) = Self::slot_xmm(slot)
            && self.slot_xmm_valid[slot]
        {
            if dst != cached {
                self.asm.movsd_xx(dst, cached);
            }
            return;
        }
        if self.slot_tag_known[slot] != TAG_NUM {
            self.asm
                .cmp8_mem_imm(Reg::Rbp, self.slot_tag(slot), TAG_NUM);
            self.asm.jcc(Cond::Ne, fail);
            self.slot_tag_known[slot] = TAG_NUM;
        }
        self.asm.movsd_x_mem(dst, Reg::Rbp, self.slot_bits(slot));
        if let Some(cached) = Self::slot_xmm(slot) {
            self.asm.movsd_xx(cached, dst);
            self.slot_xmm_valid[slot] = true;
        }
    }

    fn store_num_slot(&mut self, slot: usize, src: Xmm) {
        self.asm.movsd_mem_x(Reg::Rbp, self.slot_bits(slot), src);
        self.asm
            .mov8_mem_imm(Reg::Rbp, self.slot_tag(slot), TAG_NUM);
        self.slot_tag_known[slot] = TAG_NUM;
        if let Some(cached) = Self::slot_xmm(slot) {
            if cached != src {
                self.asm.movsd_xx(cached, src);
            }
            self.slot_xmm_valid[slot] = true;
        }
    }

    fn store_const_tag_slot(&mut self, slot: usize, imm: i32, tag: u8) {
        self.asm.mov_mem_imm32(Reg::Rbp, self.slot_bits(slot), imm);
        self.asm.mov8_mem_imm(Reg::Rbp, self.slot_tag(slot), tag);
        self.slot_tag_known[slot] = tag;
        self.invalidate_slot_xmm(slot);
    }

    fn load_reg_num(&mut self, dst: Xmm, reg_slot: u16, fail: Label) {
        let idx = reg_slot as usize;
        let (bank, cached) = Self::reg_xmm(reg_slot);
        if self.reg_tag_known[idx] == TAG_NUM && self.reg_xmm_slot[bank] == Some(reg_slot) {
            if dst != cached {
                self.asm.movsd_xx(dst, cached);
            }
            return;
        }
        if self.reg_tag_known[idx] != TAG_NUM {
            self.asm.cmp8_mem_imm(Reg::R13, reg_slot as i32, TAG_NUM);
            self.asm.jcc(Cond::Ne, fail);
            self.reg_tag_known[idx] = TAG_NUM;
        }
        self.asm.movsd_x_mem(dst, Reg::R12, (reg_slot as i32) * 8);
        self.asm.movsd_xx(cached, dst);
        self.reg_xmm_slot[bank] = Some(reg_slot);
    }

    fn store_reg_num(&mut self, reg_slot: u16, src: Xmm) {
        let idx = reg_slot as usize;
        self.asm.movsd_mem_x(Reg::R12, (reg_slot as i32) * 8, src);
        self.asm.mov8_mem_imm(Reg::R13, reg_slot as i32, TAG_NUM);
        self.asm.mov8_mem_imm(Reg::R15, reg_slot as i32, 1);
        self.reg_tag_known[idx] = TAG_NUM;
        let (bank, cached) = Self::reg_xmm(reg_slot);
        if cached != src {
            self.asm.movsd_xx(cached, src);
        }
        self.reg_xmm_slot[bank] = Some(reg_slot);
    }

    fn call_helper(&mut self, helper_off: i32) {
        self.asm
            .mov_r_ptr(Reg::Rax, Reg::Rbx, offset_of!(JitContext, helpers) as i32);
        self.asm.mov_r_ptr(Reg::Rax, Reg::Rax, helper_off);
        self.asm.call_r(Reg::Rax);
        // System V ABI clobbers all XMM registers across calls.
        self.invalidate_all_xmm();
    }

    /// `Xmm0 = helper(Xmm0, b)`, for the helpers that take and give `f64` bits.
    fn call_float_helper(&mut self, helper_off: usize) {
        self.asm.movq_r_x(Reg::Rdi, Xmm::Xmm0);
        self.asm.movq_r_x(Reg::Rsi, Xmm::Xmm1);
        self.call_helper(helper_off as i32);
        self.asm.movq_x_r(Xmm::Xmm0, Reg::Rax);
    }

    /// Converts `src` (`f64`) to exact ECMA-262 `i32` in `dst`.
    fn emit_to_int32(&mut self, dst: Reg, src: Xmm) {
        let done = self.asm.label();
        self.asm.to_int32(dst, src, done);
        self.asm.movsd_mem_x(Reg::Rbp, -32, Xmm::Xmm1);
        if dst != Reg::Rax {
            self.asm.mov32_mem_r(Reg::Rbp, -24, Reg::Rax);
        }
        self.asm.movq_r_x(Reg::Rdi, src);
        self.call_helper(offset_of!(JitHelpers, int32) as i32);
        if dst != Reg::Rax {
            self.asm.mov_rr(dst, Reg::Rax);
            self.asm.mov32_r_mem(Reg::Rax, Reg::Rbp, -24);
        }
        self.asm.movsd_x_mem(Xmm::Xmm1, Reg::Rbp, -32);
        self.asm.bind(done);
    }

    /// Constant positive integer divisor `2 <= d <= i32::MAX` fast path. Falls back to `helper_modulo` for
    /// negative, `-0.0`, fractional, NaN, or out-of-range dividends.
    fn emit_mod_const(&mut self, divisor: i32, dst_slot: usize) {
        debug_assert!(divisor >= 2);
        let slow = self.asm.label();
        let done = self.asm.label();
        let a_nonzero = self.asm.label();

        self.asm.truncate32(Reg::Rax, Xmm::Xmm0);
        // Reject a < 0; what is no integer in range differs when converted back.
        self.asm.test32_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::L, slow);
        // Verify exact integer: cvtsi2sd(eax) == xmm0
        self.asm.cvtsi2sd32(Xmm::Xmm2, Reg::Rax);
        self.asm.ucomisd(Xmm::Xmm2, Xmm::Xmm0);
        self.asm.jcc(Cond::P, slow);
        self.asm.jcc(Cond::Ne, slow);
        // If a == 0, check sign bit to preserve -0.0 % d === -0.0
        self.asm.test32_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::Ne, a_nonzero);
        self.asm.movq_r_x(Reg::Rdx, Xmm::Xmm0);
        self.asm.test_rr(Reg::Rdx, Reg::Rdx);
        self.asm.jcc(Cond::L, slow);
        self.asm.bind(a_nonzero);

        self.asm.rem_const(Reg::R8, Reg::Rax, divisor);
        self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::R8);
        self.asm.jmp(done);

        self.asm.bind(slow);
        self.asm.mov_x_f64(Xmm::Xmm1, f64::from(divisor));
        self.call_float_helper(offset_of!(JitHelpers, modulo));

        self.asm.bind(done);
        self.store_num_slot(dst_slot, Xmm::Xmm0);
    }

    fn const_pos_i32(&self, idx: u32) -> Option<i32> {
        if let Some(Constant::Number(v)) = self.chunk.constants.get(idx as usize)
            && *v >= 2.0
            && *v <= f64::from(i32::MAX)
        {
            let i = *v as i32;
            if f64::from(i) == *v {
                return Some(i);
            }
        }
        None
    }

    /// Inline x86-64 `idiv` fast path for `Xmm0 % Xmm1` when both operands are
    /// exact 32-bit signed integers (with `b != 0`, `a != i32::MIN`, and exact
    /// IEEE-754 `-0.0` preservation when `a < 0 && rem == 0` or `a == -0.0`).
    fn emit_mod_nums(&mut self, dst_slot: usize) {
        let slow = self.asm.label();
        let done = self.asm.label();

        // Fast check: convert a -> eax, b -> ecx and verify exact round-trip!
        self.asm.truncate32(Reg::Rax, Xmm::Xmm0);
        self.asm.truncate32(Reg::Rcx, Xmm::Xmm1);
        // Reject b == 0, b == i32::MIN, a == i32::MIN
        self.asm.test32_rr(Reg::Rcx, Reg::Rcx);
        self.asm.jcc(Cond::E, slow);
        self.asm.cmp32_r_imm(Reg::Rax, i32::MIN);
        self.asm.jcc(Cond::E, slow);
        self.asm.cmp32_r_imm(Reg::Rcx, i32::MIN);
        self.asm.jcc(Cond::E, slow);
        // Verify exact integers: cvtsi2sd(eax) == xmm0 and cvtsi2sd(ecx) == xmm1
        self.asm.cvtsi2sd32(Xmm::Xmm2, Reg::Rax);
        self.asm.ucomisd(Xmm::Xmm2, Xmm::Xmm0);
        self.asm.jcc(Cond::P, slow);
        self.asm.jcc(Cond::Ne, slow);
        self.asm.cvtsi2sd32(Xmm::Xmm3, Reg::Rcx);
        self.asm.ucomisd(Xmm::Xmm3, Xmm::Xmm1);
        self.asm.jcc(Cond::P, slow);
        self.asm.jcc(Cond::Ne, slow);
        // If a == 0, check for -0.0 (bit 63 set) -> slow path preserves -0.0!
        let a_nonzero = self.asm.label();
        self.asm.test32_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::Ne, a_nonzero);
        self.asm.movq_r_x(Reg::Rdx, Xmm::Xmm0);
        self.asm.test_rr(Reg::Rdx, Reg::Rdx);
        self.asm.jcc(Cond::L, slow); // sign bit set => -0.0
        self.asm.bind(a_nonzero);
        // Save a's sign in R8 before idiv clobbers RAX/RDX
        self.asm.mov_rr(Reg::R8, Reg::Rax);
        self.asm.cdq();
        self.asm.idiv32(Reg::Rcx); // remainder in EDX
        // If remainder == 0 and original a < 0, JS requires -0.0 -> slow path!
        let rem_ok = self.asm.label();
        self.asm.test32_rr(Reg::Rdx, Reg::Rdx);
        self.asm.jcc(Cond::Ne, rem_ok);
        self.asm.test32_rr(Reg::R8, Reg::R8);
        self.asm.jcc(Cond::L, slow);
        self.asm.bind(rem_ok);
        self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::Rdx);
        self.asm.jmp(done);

        self.asm.bind(slow);
        self.call_float_helper(offset_of!(JitHelpers, modulo));

        self.asm.bind(done);
        self.store_num_slot(dst_slot, Xmm::Xmm0);
    }

    fn emit_binary_nums(&mut self, op: Op, dst_slot: usize) {
        match op {
            Op::Add => {
                self.asm.addsd(Xmm::Xmm0, Xmm::Xmm1);
                self.store_num_slot(dst_slot, Xmm::Xmm0);
            }
            Op::Sub => {
                self.asm.subsd(Xmm::Xmm0, Xmm::Xmm1);
                self.store_num_slot(dst_slot, Xmm::Xmm0);
            }
            Op::Mul => {
                self.asm.mulsd(Xmm::Xmm0, Xmm::Xmm1);
                self.store_num_slot(dst_slot, Xmm::Xmm0);
            }
            Op::Div => {
                self.asm.divsd(Xmm::Xmm0, Xmm::Xmm1);
                self.store_num_slot(dst_slot, Xmm::Xmm0);
            }
            Op::Mod => {
                self.emit_mod_nums(dst_slot);
            }
            Op::Pow => {
                self.call_float_helper(offset_of!(JitHelpers, pow));
                self.store_num_slot(dst_slot, Xmm::Xmm0);
            }
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::UShr => {
                self.emit_to_int32(Reg::Rax, Xmm::Xmm0);
                self.emit_to_int32(Reg::Rcx, Xmm::Xmm1);
                match op {
                    Op::BitAnd => {
                        self.asm.and32_rr(Reg::Rax, Reg::Rcx);
                        self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::Rax);
                    }
                    Op::BitOr => {
                        self.asm.or32_rr(Reg::Rax, Reg::Rcx);
                        self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::Rax);
                    }
                    Op::BitXor => {
                        self.asm.xor32_rr(Reg::Rax, Reg::Rcx);
                        self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::Rax);
                    }
                    Op::Shl => {
                        self.asm.shl32_cl(Reg::Rax);
                        self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::Rax);
                    }
                    Op::Shr => {
                        self.asm.sar32_cl(Reg::Rax);
                        self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::Rax);
                    }
                    Op::UShr => {
                        self.asm.shr32_cl(Reg::Rax);
                        self.asm.cvtsi2sd64(Xmm::Xmm0, Reg::Rax);
                    }
                    _ => unreachable!(),
                }
                self.store_num_slot(dst_slot, Xmm::Xmm0);
            }
            Op::Lt | Op::Gt | Op::Le | Op::Ge | Op::Eq | Op::Ne | Op::StrictEq | Op::StrictNe => {
                let is_true = self.asm.label();
                let done = self.asm.label();
                self.emit_num_cmp_branch(op, is_true, true);
                self.store_const_tag_slot(dst_slot, 0, TAG_BOOL);
                self.asm.jmp(done);
                self.asm.bind(is_true);
                self.store_const_tag_slot(dst_slot, 1, TAG_BOOL);
                self.asm.bind(done);
            }
            _ => unreachable!(),
        }
    }

    fn emit_num_cmp_branch(&mut self, op: Op, target: Label, want_true: bool) {
        match (op, want_true) {
            (Op::Gt, true) => {
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.jcc(Cond::A, target);
            }
            (Op::Gt, false) => {
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.jcc(Cond::Be, target);
            }
            (Op::Ge, true) => {
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.jcc(Cond::Ae, target);
            }
            (Op::Ge, false) => {
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.jcc(Cond::B, target);
            }
            (Op::Lt, true) => {
                self.asm.ucomisd(Xmm::Xmm1, Xmm::Xmm0);
                self.asm.jcc(Cond::A, target);
            }
            (Op::Lt, false) => {
                self.asm.ucomisd(Xmm::Xmm1, Xmm::Xmm0);
                self.asm.jcc(Cond::Be, target);
            }
            (Op::Le, true) => {
                self.asm.ucomisd(Xmm::Xmm1, Xmm::Xmm0);
                self.asm.jcc(Cond::Ae, target);
            }
            (Op::Le, false) => {
                self.asm.ucomisd(Xmm::Xmm1, Xmm::Xmm0);
                self.asm.jcc(Cond::B, target);
            }
            (Op::Eq | Op::StrictEq, true) => {
                let skip = self.asm.label();
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.jcc(Cond::P, skip);
                self.asm.jcc(Cond::E, target);
                self.asm.bind(skip);
            }
            (Op::Eq | Op::StrictEq, false) => {
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.jcc(Cond::P, target);
                self.asm.jcc(Cond::Ne, target);
            }
            (Op::Ne | Op::StrictNe, true) => {
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.jcc(Cond::P, target);
                self.asm.jcc(Cond::Ne, target);
            }
            (Op::Ne | Op::StrictNe, false) => {
                let skip = self.asm.label();
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.jcc(Cond::P, skip);
                self.asm.jcc(Cond::E, target);
                self.asm.bind(skip);
            }
            _ => unreachable!(),
        }
    }

    fn emit_truthy_branch(&mut self, slot: usize, target: Label, jump_if_false: bool, fail: Label) {
        if self.slot_tag_known[slot] == TAG_BOOL {
            self.asm
                .mov32_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(slot));
            self.asm.test32_rr(Reg::Rcx, Reg::Rcx);
            self.asm
                .jcc(if jump_if_false { Cond::E } else { Cond::Ne }, target);
            return;
        }
        let check_num = self.asm.label();
        let check_undef = self.asm.label();
        let check_obj = self.asm.label();
        let done = self.asm.label();

        self.asm
            .movzx8_r_mem(Reg::Rax, Reg::Rbp, self.slot_tag(slot));
        self.asm.cmp32_r_imm(Reg::Rax, TAG_BOOL as i32);
        self.asm.jcc(Cond::Ne, check_num);
        self.asm
            .mov32_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(slot));
        self.asm.test32_rr(Reg::Rcx, Reg::Rcx);
        self.asm
            .jcc(if jump_if_false { Cond::E } else { Cond::Ne }, target);
        self.asm.jmp(done);

        self.asm.bind(check_num);
        self.asm.cmp32_r_imm(Reg::Rax, TAG_NUM as i32);
        self.asm.jcc(Cond::Ne, check_undef);
        self.asm
            .movsd_x_mem(Xmm::Xmm0, Reg::Rbp, self.slot_bits(slot));
        self.asm.xorpd(Xmm::Xmm1, Xmm::Xmm1);
        self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
        if jump_if_false {
            self.asm.jcc(Cond::P, target);
            self.asm.jcc(Cond::E, target);
        } else {
            self.asm.jcc(Cond::P, done);
            self.asm.jcc(Cond::Ne, target);
        }
        self.asm.jmp(done);

        self.asm.bind(check_undef);
        self.asm.cmp32_r_imm(Reg::Rax, TAG_UNDEF as i32);
        self.asm
            .jcc(Cond::E, if jump_if_false { target } else { done });
        self.asm.cmp32_r_imm(Reg::Rax, TAG_NULL as i32);
        self.asm
            .jcc(Cond::E, if jump_if_false { target } else { done });

        self.asm.bind(check_obj);
        let held = self.asm.label();
        self.asm.cmp32_r_imm(Reg::Rax, TAG_OBJ as i32);
        self.asm.jcc(Cond::Ne, held);
        self.asm.jmp(if jump_if_false { done } else { target });

        // A text, or something rarer.
        self.asm.bind(held);
        self.asm.test32_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::E, fail);
        self.asm.mov_rr(Reg::Rdx, Reg::Rax);
        self.asm.mov_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(slot));
        self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
        self.call_helper(offset_of!(JitHelpers, truthy) as i32);
        self.asm.cmp32_r_imm(Reg::Rax, 1);
        self.asm
            .jcc(if jump_if_false { Cond::E } else { Cond::Ne }, target);

        self.asm.bind(done);
    }

    fn emit_back_edge_check(&mut self, offset: i32, target_ip: usize, depth: usize) {
        if offset < 0 {
            let cost = offset.unsigned_abs() as i32;
            let step_exit = self.deopt_label(target_ip, depth, STATUS_STEP_LIMIT);
            self.asm
                .sub_mem_imm32(Reg::Rbx, offset_of!(JitContext, steps_left) as i32, cost);
            self.asm.jcc(Cond::Le, step_exit);
        }
    }

    fn emit_all(&mut self) -> Option<()> {
        // ---- Shared prologue at offset 0: `extern "C" fn(ctx: *mut JitContext, target: *const u8)`
        self.asm.push(Reg::Rbp);
        self.asm.push(Reg::Rbx);
        self.asm.push(Reg::R12);
        self.asm.push(Reg::R13);
        self.asm.push(Reg::R14);
        self.asm.push(Reg::R15);
        self.asm.mov_rr(Reg::Rbp, Reg::Rsp);
        self.asm.sub_r_imm32(Reg::Rsp, self.sub_rsp);

        self.asm.mov_rr(Reg::Rbx, Reg::Rdi);
        self.asm
            .mov_r_ptr(Reg::R12, Reg::Rbx, offset_of!(JitContext, regs) as i32);
        self.asm
            .mov_r_ptr(Reg::R13, Reg::Rbx, offset_of!(JitContext, tags) as i32);
        self.asm
            .mov_r_ptr(Reg::R14, Reg::Rbx, offset_of!(JitContext, consts) as i32);
        self.asm
            .mov_r_ptr(Reg::R15, Reg::Rbx, offset_of!(JitContext, dirty) as i32);
        self.asm.jmp_r(Reg::Rsi);

        let n = self.chunk.code.len();
        let mut ip = 0;
        while ip < n {
            // Nothing gets there.
            let Some(d) = self.cfg.depths[ip] else {
                ip += 1;
                continue;
            };
            if self.cfg.is_target[ip] || ip == 0 {
                self.reset_known();
            }
            self.asm.bind(self.op_labels[ip]);
            if ip == 0 {
                self.entry_offset = self.asm.offset();
            }
            if self.cfg.is_loop_header[ip] && self.cfg.depths[ip] == Some(0) {
                self.osr_entries.push((ip, self.asm.offset()));
            }

            let op = self.chunk.code[ip];
            let can_fuse1 = ip + 1 < n && !self.cfg.is_target[ip + 1];
            let can_fuse2 = can_fuse1 && ip + 2 < n && !self.cfg.is_target[ip + 2];
            let narrow = !self.wide.contains(&(ip as u32));
            let operator = is_jit_binary(op)
                || matches!(
                    op,
                    Op::Neg | Op::Pos | Op::BitNot | Op::Inc | Op::Dec | Op::ToNumeric
                );
            let equality = matches!(op, Op::Eq | Op::Ne | Op::StrictEq | Op::StrictNe);
            if !narrow && operator && !equality {
                self.emit_wide(op, ip, d);
                ip += 1;
                continue;
            }

            match op {
                Op::Const(idx) => {
                    match self.chunk.constants.get(idx as usize) {
                        Some(Constant::Number(_)) => {
                            self.asm.movsd_x_mem(Xmm::Xmm0, Reg::R14, (idx as i32) * 8);
                            self.store_num_slot(d, Xmm::Xmm0);
                        }
                        Some(Constant::Str(_)) => {
                            let text = &raw const self.chunk.constants[idx as usize];
                            self.asm.mov_r_address(Reg::Rax, text as usize);
                            self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rax);
                            self.asm
                                .mov8_mem_imm(Reg::Rbp, self.slot_tag(d), TAG_STR_CONST);
                            self.slot_tag_known[d] = TAG_STR_CONST;
                            self.invalidate_slot_xmm(d);
                        }
                        _ => {
                            self.emit_deopt(ip, d);
                        }
                    }
                    ip += 1;
                }
                Op::Undefined => {
                    self.store_const_tag_slot(d, 0, TAG_UNDEF);
                    ip += 1;
                }
                Op::Null => {
                    self.store_const_tag_slot(d, 0, TAG_NULL);
                    ip += 1;
                }
                Op::True => {
                    self.store_const_tag_slot(d, 1, TAG_BOOL);
                    ip += 1;
                }
                Op::False => {
                    self.store_const_tag_slot(d, 0, TAG_BOOL);
                    ip += 1;
                }
                Op::This => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.asm.movzx8_r_mem(
                        Reg::Rax,
                        Reg::Rbx,
                        offset_of!(JitContext, this_tag) as i32,
                    );
                    self.asm.cmp32_r_imm(Reg::Rax, TAG_OTHER as i32);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(
                        Reg::Rcx,
                        Reg::Rbx,
                        offset_of!(JitContext, this_bits) as i32,
                    );
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rcx);
                    self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(d), Reg::Rax);
                    self.slot_tag_known[d] = 0;
                    self.invalidate_slot_xmm(d);
                    ip += 1;
                }
                Op::Pop => {
                    self.slot_tag_known[d - 1] = 0;
                    self.invalidate_slot_xmm(d - 1);
                    ip += 1;
                }
                Op::Dup => {
                    self.asm
                        .mov_r_mem(Reg::Rax, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm
                        .movzx8_r_mem(Reg::Rcx, Reg::Rbp, self.slot_tag(d - 1));
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rax);
                    self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(d), Reg::Rcx);
                    self.slot_tag_known[d] = self.slot_tag_known[d - 1];
                    self.invalidate_slot_xmm(d);
                    ip += 1;
                }
                Op::Swap => {
                    let (a, b) = (d - 2, d - 1);
                    self.asm.mov_r_mem(Reg::Rax, Reg::Rbp, self.slot_bits(a));
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(b));
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(a), Reg::Rcx);
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(b), Reg::Rax);
                    self.asm.movzx8_r_mem(Reg::Rax, Reg::Rbp, self.slot_tag(a));
                    self.asm.movzx8_r_mem(Reg::Rcx, Reg::Rbp, self.slot_tag(b));
                    self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(a), Reg::Rcx);
                    self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(b), Reg::Rax);
                    self.slot_tag_known.swap(a, b);
                    self.invalidate_slot_xmm(a);
                    self.invalidate_slot_xmm(b);
                    ip += 1;
                }
                Op::GetReg(slot) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.emit_get_reg(slot, d, fail);
                    ip += 1;
                }
                Op::SetReg(slot) => {
                    self.emit_set_reg(slot, d - 1);
                    ip += 1;
                }
                Op::PopReg(slot) if can_fuse1 => {
                    self.emit_set_reg(slot, d - 1);
                    self.slot_tag_known[d - 1] = 0;
                    ip += 2;
                }
                Op::PopReg(slot) => {
                    self.emit_set_reg(slot, d - 1);
                    ip += 1;
                }
                Op::RegReg(first, second) if can_fuse1 => {
                    let fail1 = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.emit_get_reg(first, d, fail1);
                    let fail2 = self.deopt_label(ip + 1, d + 1, STATUS_DEOPT);
                    self.emit_get_reg(second, d + 1, fail2);
                    ip += 2;
                }
                Op::RegReg(first, _) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.emit_get_reg(first, d, fail);
                    ip += 1;
                }
                Op::Bump(slot, step, skip) => {
                    let next_ip = ip + 1 + skip as usize;
                    if narrow && next_ip <= n && !(ip + 1..next_ip).any(|k| self.cfg.is_target[k]) {
                        let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                        self.load_reg_num(Xmm::Xmm0, slot, fail);
                        self.asm.mov_x_f64(Xmm::Xmm1, f64::from(step));
                        self.asm.addsd(Xmm::Xmm0, Xmm::Xmm1);
                        self.store_reg_num(slot, Xmm::Xmm0);
                        ip = next_ip;
                    } else {
                        let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                        self.emit_get_reg(slot, d, fail);
                        ip += 1;
                    }
                }
                Op::RegConst(slot, idx)
                    if narrow
                        && can_fuse2
                        && matches!(
                            self.chunk.constants.get(idx as usize),
                            Some(Constant::Number(_))
                        )
                        && is_jit_binary(self.chunk.code[ip + 2]) =>
                {
                    let bin = self.chunk.code[ip + 2];
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.load_reg_num(Xmm::Xmm0, slot, fail);
                    self.asm.movsd_x_mem(Xmm::Xmm1, Reg::R14, (idx as i32) * 8);
                    if is_cmp_op(bin)
                        && ip + 3 < n
                        && !self.cfg.is_target[ip + 3]
                        && let Op::JumpIfFalse(off) = self.chunk.code[ip + 3]
                    {
                        let target_ip = jump_target(ip + 4, off)?;
                        let taken = self.asm.label();
                        let fallthrough = self.asm.label();
                        self.emit_num_cmp_branch(bin, taken, false);
                        if ip + 4 < n
                            && !self.cfg.is_target[ip + 4]
                            && self.chunk.code[ip + 4] == Op::Pop
                        {
                            self.asm.jmp(fallthrough);
                            self.asm.bind(taken);
                            self.store_const_tag_slot(d, 0, TAG_BOOL);
                            self.emit_back_edge_check(off, target_ip, d + 1);
                            self.asm.jmp(self.op_labels[target_ip]);
                            self.asm.bind(fallthrough);
                            self.slot_tag_known[d] = 0;
                            ip += 5;
                        } else {
                            self.store_const_tag_slot(d, 1, TAG_BOOL);
                            self.asm.jmp(fallthrough);
                            self.asm.bind(taken);
                            self.store_const_tag_slot(d, 0, TAG_BOOL);
                            self.emit_back_edge_check(off, target_ip, d + 1);
                            self.asm.jmp(self.op_labels[target_ip]);
                            self.asm.bind(fallthrough);
                            self.slot_tag_known[d] = TAG_BOOL;
                            ip += 4;
                        }
                    } else if bin == Op::Mod
                        && let Some(divisor) = self.const_pos_i32(idx)
                    {
                        self.emit_mod_const(divisor, d);
                        ip += 3;
                    } else {
                        self.emit_binary_nums(bin, d);
                        ip += 3;
                    }
                }
                Op::RegConst(slot, _) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.emit_get_reg(slot, d, fail);
                    ip += 1;
                }
                Op::RegOperand(slot)
                    if narrow && can_fuse1 && is_jit_binary(self.chunk.code[ip + 1]) =>
                {
                    let bin = self.chunk.code[ip + 1];
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.load_num_slot(Xmm::Xmm0, d - 1, fail);
                    self.load_reg_num(Xmm::Xmm1, slot, fail);
                    if is_cmp_op(bin)
                        && ip + 2 < n
                        && !self.cfg.is_target[ip + 2]
                        && let Op::JumpIfFalse(off) = self.chunk.code[ip + 2]
                    {
                        let target_ip = jump_target(ip + 3, off)?;
                        let taken = self.asm.label();
                        let fallthrough = self.asm.label();
                        self.emit_num_cmp_branch(bin, taken, false);
                        if ip + 3 < n
                            && !self.cfg.is_target[ip + 3]
                            && self.chunk.code[ip + 3] == Op::Pop
                        {
                            self.asm.jmp(fallthrough);
                            self.asm.bind(taken);
                            self.store_const_tag_slot(d - 1, 0, TAG_BOOL);
                            self.emit_back_edge_check(off, target_ip, d);
                            self.asm.jmp(self.op_labels[target_ip]);
                            self.asm.bind(fallthrough);
                            self.slot_tag_known[d - 1] = 0;
                            ip += 4;
                        } else {
                            self.store_const_tag_slot(d - 1, 1, TAG_BOOL);
                            self.asm.jmp(fallthrough);
                            self.asm.bind(taken);
                            self.store_const_tag_slot(d - 1, 0, TAG_BOOL);
                            self.emit_back_edge_check(off, target_ip, d);
                            self.asm.jmp(self.op_labels[target_ip]);
                            self.asm.bind(fallthrough);
                            self.slot_tag_known[d - 1] = TAG_BOOL;
                            ip += 3;
                        }
                    } else {
                        self.emit_binary_nums(bin, d - 1);
                        ip += 2;
                    }
                }
                Op::RegOperand(slot) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.emit_get_reg(slot, d, fail);
                    ip += 1;
                }
                Op::ConstOperand(idx)
                    if narrow
                        && can_fuse1
                        && matches!(
                            self.chunk.constants.get(idx as usize),
                            Some(Constant::Number(_))
                        )
                        && is_jit_binary(self.chunk.code[ip + 1]) =>
                {
                    let bin = self.chunk.code[ip + 1];
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.load_num_slot(Xmm::Xmm0, d - 1, fail);
                    self.asm.movsd_x_mem(Xmm::Xmm1, Reg::R14, (idx as i32) * 8);
                    if is_cmp_op(bin)
                        && ip + 2 < n
                        && !self.cfg.is_target[ip + 2]
                        && let Op::JumpIfFalse(off) = self.chunk.code[ip + 2]
                    {
                        let target_ip = jump_target(ip + 3, off)?;
                        let taken = self.asm.label();
                        let fallthrough = self.asm.label();
                        self.emit_num_cmp_branch(bin, taken, false);
                        if ip + 3 < n
                            && !self.cfg.is_target[ip + 3]
                            && self.chunk.code[ip + 3] == Op::Pop
                        {
                            self.asm.jmp(fallthrough);
                            self.asm.bind(taken);
                            self.store_const_tag_slot(d - 1, 0, TAG_BOOL);
                            self.emit_back_edge_check(off, target_ip, d);
                            self.asm.jmp(self.op_labels[target_ip]);
                            self.asm.bind(fallthrough);
                            self.slot_tag_known[d - 1] = 0;
                            ip += 4;
                        } else {
                            self.store_const_tag_slot(d - 1, 1, TAG_BOOL);
                            self.asm.jmp(fallthrough);
                            self.asm.bind(taken);
                            self.store_const_tag_slot(d - 1, 0, TAG_BOOL);
                            self.emit_back_edge_check(off, target_ip, d);
                            self.asm.jmp(self.op_labels[target_ip]);
                            self.asm.bind(fallthrough);
                            self.slot_tag_known[d - 1] = TAG_BOOL;
                            ip += 3;
                        }
                    } else if bin == Op::Mod
                        && let Some(divisor) = self.const_pos_i32(idx)
                    {
                        self.emit_mod_const(divisor, d - 1);
                        ip += 2;
                    } else {
                        self.emit_binary_nums(bin, d - 1);
                        ip += 2;
                    }
                }
                Op::ConstOperand(idx) => {
                    if matches!(
                        self.chunk.constants.get(idx as usize),
                        Some(Constant::Number(_))
                    ) {
                        self.asm.movsd_x_mem(Xmm::Xmm0, Reg::R14, (idx as i32) * 8);
                        self.store_num_slot(d, Xmm::Xmm0);
                    } else {
                        self.emit_deopt(ip, d);
                    }
                    ip += 1;
                }
                Op::GetLocal(slot) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    let [call, done] = [self.asm.label(), self.asm.label()];
                    self.emit_variable(0, slot, call);
                    self.emit_load(0, d, true, call);
                    self.asm.jmp(done);
                    self.asm.bind(call);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, 0);
                    self.asm.mov32_r_imm(Reg::Rdx, u32::from(slot));
                    self.asm.lea_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, get_env) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rcx);
                    self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(d), Reg::Rax);
                    self.asm.bind(done);
                    self.slot_tag_known[d] = 0;
                    ip += 1;
                }
                Op::SetLocal(slot) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    let [call, done] = [self.asm.label(), self.asm.label()];
                    self.emit_variable(0, slot, call);
                    self.emit_store(d - 1, true, call);
                    self.asm.jmp(done);
                    self.asm.bind(call);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, 0);
                    self.asm.mov32_r_imm(Reg::Rdx, u32::from(slot));
                    self.asm
                        .lea_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(d - 1));
                    self.call_helper(offset_of!(JitHelpers, set_env) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.bind(done);
                    ip += 1;
                }
                Op::GetOuter(hops, slot) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    let [call, done] = [self.asm.label(), self.asm.label()];
                    self.emit_variable(hops, slot, call);
                    self.emit_load(0, d, true, call);
                    self.asm.jmp(done);
                    self.asm.bind(call);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, u32::from(hops));
                    self.asm.mov32_r_imm(Reg::Rdx, u32::from(slot));
                    self.asm.lea_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, get_env) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rcx);
                    self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(d), Reg::Rax);
                    self.asm.bind(done);
                    self.slot_tag_known[d] = 0;
                    ip += 1;
                }
                Op::SetOuter(hops, slot) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    let [call, done] = [self.asm.label(), self.asm.label()];
                    self.emit_variable(hops, slot, call);
                    self.emit_store(d - 1, true, call);
                    self.asm.jmp(done);
                    self.asm.bind(call);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, u32::from(hops));
                    self.asm.mov32_r_imm(Reg::Rdx, u32::from(slot));
                    self.asm
                        .lea_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(d - 1));
                    self.call_helper(offset_of!(JitHelpers, set_env) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.bind(done);
                    ip += 1;
                }
                Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::Pow
                | Op::BitAnd
                | Op::BitOr
                | Op::BitXor
                | Op::Shl
                | Op::Shr
                | Op::UShr
                | Op::Lt
                | Op::Gt
                | Op::Le
                | Op::Ge => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.load_num_slot(Xmm::Xmm0, d - 2, fail);
                    self.load_num_slot(Xmm::Xmm1, d - 1, fail);
                    if is_cmp_op(op)
                        && ip + 1 < n
                        && !self.cfg.is_target[ip + 1]
                        && let Op::JumpIfFalse(off) = self.chunk.code[ip + 1]
                    {
                        let target_ip = jump_target(ip + 2, off)?;
                        let taken = self.asm.label();
                        let fallthrough = self.asm.label();
                        self.emit_num_cmp_branch(op, taken, false);
                        if ip + 2 < n
                            && !self.cfg.is_target[ip + 2]
                            && self.chunk.code[ip + 2] == Op::Pop
                        {
                            self.asm.jmp(fallthrough);
                            self.asm.bind(taken);
                            self.store_const_tag_slot(d - 2, 0, TAG_BOOL);
                            self.emit_back_edge_check(off, target_ip, d - 1);
                            self.asm.jmp(self.op_labels[target_ip]);
                            self.asm.bind(fallthrough);
                            self.slot_tag_known[d - 2] = 0;
                            self.slot_tag_known[d - 1] = 0;
                            ip += 3;
                        } else {
                            self.store_const_tag_slot(d - 2, 1, TAG_BOOL);
                            self.asm.jmp(fallthrough);
                            self.asm.bind(taken);
                            self.store_const_tag_slot(d - 2, 0, TAG_BOOL);
                            self.emit_back_edge_check(off, target_ip, d - 1);
                            self.asm.jmp(self.op_labels[target_ip]);
                            self.asm.bind(fallthrough);
                            self.slot_tag_known[d - 2] = TAG_BOOL;
                            self.slot_tag_known[d - 1] = 0;
                            ip += 2;
                        }
                    } else {
                        self.emit_binary_nums(op, d - 2);
                        self.slot_tag_known[d - 1] = 0;
                        ip += 1;
                    }
                }
                Op::StrictEq | Op::StrictNe | Op::Eq | Op::Ne => {
                    let [slow, resume] = self.slow_label(ip, ip + 1, d, 2);
                    self.emit_equality(op, d - 2, d - 1, slow);
                    self.asm.bind(resume);
                    self.invalidate_all_xmm();
                    self.slot_tag_known[d - 2] = TAG_BOOL;
                    self.slot_tag_known[d - 1] = 0;
                    ip += 1;
                }
                Op::Neg => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    if self.slot_tag_known[d - 1] != TAG_NUM {
                        self.asm
                            .cmp8_mem_imm(Reg::Rbp, self.slot_tag(d - 1), TAG_NUM);
                        self.asm.jcc(Cond::Ne, fail);
                        self.slot_tag_known[d - 1] = TAG_NUM;
                    }
                    self.asm
                        .mov_r_mem(Reg::Rax, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm.mov_r_imm64(Reg::Rcx, 1u64 << 63);
                    self.asm.xor_rr(Reg::Rax, Reg::Rcx);
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 1), Reg::Rax);
                    self.invalidate_slot_xmm(d - 1);
                    ip += 1;
                }
                Op::Pos | Op::ToNumeric => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    if self.slot_tag_known[d - 1] != TAG_NUM {
                        self.asm
                            .cmp8_mem_imm(Reg::Rbp, self.slot_tag(d - 1), TAG_NUM);
                        self.asm.jcc(Cond::Ne, fail);
                        self.slot_tag_known[d - 1] = TAG_NUM;
                    }
                    ip += 1;
                }
                Op::Void => {
                    self.store_const_tag_slot(d - 1, 0, TAG_UNDEF);
                    ip += 1;
                }
                Op::Inc | Op::Dec => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.load_num_slot(Xmm::Xmm0, d - 1, fail);
                    let delta = if op == Op::Inc { 1.0 } else { -1.0 };
                    self.asm.mov_x_f64(Xmm::Xmm1, delta);
                    self.asm.addsd(Xmm::Xmm0, Xmm::Xmm1);
                    self.store_num_slot(d - 1, Xmm::Xmm0);
                    ip += 1;
                }
                Op::BitNot => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.load_num_slot(Xmm::Xmm0, d - 1, fail);
                    self.emit_to_int32(Reg::Rax, Xmm::Xmm0);
                    self.asm.not32_r(Reg::Rax);
                    self.asm.cvtsi2sd32(Xmm::Xmm0, Reg::Rax);
                    self.store_num_slot(d - 1, Xmm::Xmm0);
                    ip += 1;
                }
                Op::Not => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    let was_falsy = self.asm.label();
                    let done = self.asm.label();
                    self.emit_truthy_branch(d - 1, was_falsy, true, fail);
                    self.store_const_tag_slot(d - 1, 0, TAG_BOOL);
                    self.asm.jmp(done);
                    self.asm.bind(was_falsy);
                    self.store_const_tag_slot(d - 1, 1, TAG_BOOL);
                    self.asm.bind(done);
                    ip += 1;
                }
                Op::Jump(off) => {
                    let target_ip = jump_target(ip + 1, off)?;
                    self.emit_back_edge_check(off, target_ip, d);
                    self.asm.jmp(self.op_labels[target_ip]);
                    ip += 1;
                }
                Op::JumpIfFalse(off) => {
                    let target_ip = jump_target(ip + 1, off)?;
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    if off < 0 {
                        let taken = self.asm.label();
                        let skip = self.asm.label();
                        self.emit_truthy_branch(d - 1, taken, true, fail);
                        self.asm.jmp(skip);
                        self.asm.bind(taken);
                        self.emit_back_edge_check(off, target_ip, d);
                        self.asm.jmp(self.op_labels[target_ip]);
                        self.asm.bind(skip);
                    } else {
                        self.emit_truthy_branch(d - 1, self.op_labels[target_ip], true, fail);
                    }
                    ip += 1;
                }
                Op::JumpIfTrue(off) => {
                    let target_ip = jump_target(ip + 1, off)?;
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    if off < 0 {
                        let taken = self.asm.label();
                        let skip = self.asm.label();
                        self.emit_truthy_branch(d - 1, taken, false, fail);
                        self.asm.jmp(skip);
                        self.asm.bind(taken);
                        self.emit_back_edge_check(off, target_ip, d);
                        self.asm.jmp(self.op_labels[target_ip]);
                        self.asm.bind(skip);
                    } else {
                        self.emit_truthy_branch(d - 1, self.op_labels[target_ip], false, fail);
                    }
                    ip += 1;
                }
                Op::JumpIfNullish(off) => {
                    let target_ip = jump_target(ip + 1, off)?;
                    self.asm
                        .movzx8_r_mem(Reg::Rax, Reg::Rbp, self.slot_tag(d - 1));
                    self.asm.cmp32_r_imm(Reg::Rax, TAG_UNDEF as i32);
                    self.asm.jcc(Cond::E, self.op_labels[target_ip]);
                    self.asm.cmp32_r_imm(Reg::Rax, TAG_NULL as i32);
                    self.asm.jcc(Cond::E, self.op_labels[target_ip]);
                    ip += 1;
                }
                Op::GetField(idx) if can_fuse1 => {
                    let [fail, resume] = self.slow_label(ip, ip + 2, d, 1);
                    let after = self.deopt_label(ip + 2, d - 1, STATUS_DEOPT);
                    let done = self.asm.label();
                    // The globals kept in registers are not in their object.
                    if self.promoted_globals.is_empty()
                        && let Some(site) = self.chunk.hits.get(idx as usize)
                    {
                        let call = self.asm.label();
                        let name = self.chunk.constants.get(idx as usize);
                        if matches!(name, Some(Constant::Str(name)) if &**name == "length") {
                            self.emit_length(d - 1, done);
                        }
                        let depth = site.hit.get().depth;
                        if matches!(name, Some(Constant::Str(name)) if TEXT_METHODS.contains(&&**name))
                        {
                            self.emit_text_method(d - 1, site, depth, call, done);
                        }
                        self.emit_field(d - 1, site, depth, false, call);
                        self.emit_load(layout::VALUES, d - 1, false, call);
                        self.asm.jmp(done);
                        self.asm.bind(call);
                    }
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .mov_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm
                        .movzx8_r_mem(Reg::Rdx, Reg::Rbp, self.slot_tag(d - 1));
                    self.asm.mov32_r_imm(Reg::Rcx, idx);
                    self.asm.lea_r_mem(Reg::R8, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, get_field) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    // A getter that ran, and what comes next is not for here.
                    self.asm.cmp32_r_imm(Reg::Rax, 0xff);
                    self.asm.jcc(Cond::E, after);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 1), Reg::Rcx);
                    self.asm
                        .mov8_mem_r(Reg::Rbp, self.slot_tag(d - 1), Reg::Rax);
                    self.asm.bind(done);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 1] = 0;
                    ip += 2;
                }
                Op::SetField(idx, strict) => {
                    let [fail, resume] = self.slow_label(ip, ip + 1, d, 2);
                    let done = self.asm.label();
                    if self.promoted_globals.is_empty()
                        && let Some(site) = self.chunk.hits.get(idx as usize)
                    {
                        let call = self.asm.label();
                        self.emit_field(d - 2, site, 0, true, call);
                        self.asm.add_r_imm32(Reg::Rdx, layout::VALUES as i32);
                        self.emit_store(d - 1, false, call);
                        self.asm.jmp(done);
                        self.asm.bind(call);
                    }
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 2));
                    self.asm.mov32_r_imm(Reg::Rdx, idx);
                    self.asm.mov32_r_imm(Reg::Rcx, u32::from(strict));
                    self.call_helper(offset_of!(JitHelpers, set_field) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.bind(done);
                    self.asm
                        .mov_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm
                        .movzx8_r_mem(Reg::Rdx, Reg::Rbp, self.slot_tag(d - 1));
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 2), Reg::Rcx);
                    self.asm
                        .mov8_mem_r(Reg::Rbp, self.slot_tag(d - 2), Reg::Rdx);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 2] = lasting(self.slot_tag_known[d - 1]);
                    self.slot_tag_known[d - 1] = 0;
                    ip += 1;
                }
                Op::GetProp | Op::GetArg => {
                    let [fail, resume] = self.slow_label(ip, ip + 1, d, 2);
                    if op == Op::GetArg {
                        self.asm
                            .cmp8_mem_imm(Reg::Rbp, self.slot_tag(d - 1), TAG_NUM);
                        self.asm.jcc(Cond::Ne, fail);
                    }
                    let [call, done] = [self.asm.label(), self.asm.label()];
                    self.emit_element(d - 2, flag::NAMED | flag::MAPPED, call);
                    self.emit_load(0, d - 2, true, call);
                    self.asm.jmp(done);
                    self.asm.bind(call);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 2));
                    self.asm.lea_r_mem(Reg::Rdx, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, get_prop) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 2), Reg::Rcx);
                    self.asm
                        .mov8_mem_r(Reg::Rbp, self.slot_tag(d - 2), Reg::Rax);
                    self.asm.bind(done);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 2] = 0;
                    self.slot_tag_known[d - 1] = 0;
                    ip += 1;
                }
                Op::SetProp | Op::SetPropStrict => {
                    let [fail, resume] = self.slow_label(ip, ip + 1, d, 3);
                    let [call, done] = [self.asm.label(), self.asm.label()];
                    self.emit_element(d - 3, flag::NAMED | flag::SEALED | flag::MAPPED, call);
                    self.emit_store(d - 1, false, call);
                    self.asm.jmp(done);
                    self.asm.bind(call);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 3));
                    self.asm
                        .mov32_r_imm(Reg::Rdx, u32::from(op == Op::SetPropStrict));
                    self.call_helper(offset_of!(JitHelpers, set_prop) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.bind(done);
                    self.asm
                        .mov_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm
                        .movzx8_r_mem(Reg::Rdx, Reg::Rbp, self.slot_tag(d - 1));
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 3), Reg::Rcx);
                    self.asm
                        .mov8_mem_r(Reg::Rbp, self.slot_tag(d - 3), Reg::Rdx);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 3] = lasting(self.slot_tag_known[d - 1]);
                    self.slot_tag_known[d - 2] = 0;
                    self.slot_tag_known[d - 1] = 0;
                    ip += 1;
                }
                Op::GetGlobal(idx) => {
                    if let Some(slot) = self.promoted_slot(idx) {
                        // Fuse `GetGlobal(p), ToNumeric, Inc/Dec, SetGlobal(p)|DefineGlobal(p), Pop`
                        if ip + 4 < n
                            && !self.cfg.is_target[ip + 1]
                            && !self.cfg.is_target[ip + 2]
                            && !self.cfg.is_target[ip + 3]
                            && !self.cfg.is_target[ip + 4]
                            && self.chunk.code[ip + 1] == Op::ToNumeric
                            && matches!(self.chunk.code[ip + 2], Op::Inc | Op::Dec)
                            && matches!(
                                self.chunk.code[ip + 3],
                                Op::SetGlobal(k) | Op::SetGlobalStrict(k) | Op::DefineGlobal(k)
                                    if k == idx
                            )
                            && self.chunk.code[ip + 4] == Op::Pop
                        {
                            let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                            self.load_reg_num(Xmm::Xmm0, slot, fail);
                            let delta = if self.chunk.code[ip + 2] == Op::Inc {
                                1.0
                            } else {
                                -1.0
                            };
                            self.asm.mov_x_f64(Xmm::Xmm1, delta);
                            self.asm.addsd(Xmm::Xmm0, Xmm::Xmm1);
                            self.store_reg_num(slot, Xmm::Xmm0);
                            ip += 5;
                            continue;
                        }
                        // Fuse `GetGlobal(p), ConstOperand(c), binop (+ JumpIfFalse + Pop)`
                        if can_fuse2
                            && let Op::ConstOperand(cidx) = self.chunk.code[ip + 1]
                            && matches!(
                                self.chunk.constants.get(cidx as usize),
                                Some(Constant::Number(_))
                            )
                            && is_jit_binary(self.chunk.code[ip + 2])
                        {
                            let bin = self.chunk.code[ip + 2];
                            let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                            self.load_reg_num(Xmm::Xmm0, slot, fail);
                            self.asm.movsd_x_mem(Xmm::Xmm1, Reg::R14, (cidx as i32) * 8);
                            if is_cmp_op(bin)
                                && ip + 3 < n
                                && !self.cfg.is_target[ip + 3]
                                && let Op::JumpIfFalse(off) = self.chunk.code[ip + 3]
                            {
                                let target_ip = jump_target(ip + 4, off)?;
                                let taken = self.asm.label();
                                let fallthrough = self.asm.label();
                                self.emit_num_cmp_branch(bin, taken, false);
                                if ip + 4 < n
                                    && !self.cfg.is_target[ip + 4]
                                    && self.chunk.code[ip + 4] == Op::Pop
                                {
                                    self.asm.jmp(fallthrough);
                                    self.asm.bind(taken);
                                    self.store_const_tag_slot(d, 0, TAG_BOOL);
                                    self.emit_back_edge_check(off, target_ip, d + 1);
                                    self.asm.jmp(self.op_labels[target_ip]);
                                    self.asm.bind(fallthrough);
                                    self.slot_tag_known[d] = 0;
                                    ip += 5;
                                } else {
                                    self.store_const_tag_slot(d, 1, TAG_BOOL);
                                    self.asm.jmp(fallthrough);
                                    self.asm.bind(taken);
                                    self.store_const_tag_slot(d, 0, TAG_BOOL);
                                    self.emit_back_edge_check(off, target_ip, d + 1);
                                    self.asm.jmp(self.op_labels[target_ip]);
                                    self.asm.bind(fallthrough);
                                    self.slot_tag_known[d] = TAG_BOOL;
                                    ip += 4;
                                }
                            } else if bin == Op::Mod
                                && let Some(divisor) = self.const_pos_i32(cidx)
                            {
                                self.emit_mod_const(divisor, d);
                                ip += 3;
                            } else {
                                self.emit_binary_nums(bin, d);
                                ip += 3;
                            }
                            continue;
                        }
                        let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                        self.emit_get_reg(slot, d, fail);
                    } else {
                        let [fail, resume] = self.slow_label(ip, ip + 1, d, 0);
                        let [call, done] = [self.asm.label(), self.asm.label()];
                        if let Some(site) = self.chunk.hits.get(idx as usize) {
                            self.emit_global(site, call);
                            self.emit_load(layout::VALUES, d, false, call);
                            self.asm.jmp(done);
                        }
                        self.asm.bind(call);
                        self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                        self.asm.mov32_r_imm(Reg::Rsi, idx);
                        self.asm.lea_r_mem(Reg::Rdx, Reg::Rbp, self.scratch_out());
                        self.call_helper(offset_of!(JitHelpers, get_global) as i32);
                        self.asm.test32_rr(Reg::Rax, Reg::Rax);
                        self.asm.jcc(Cond::E, fail);
                        self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                        self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rcx);
                        self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(d), Reg::Rax);
                        self.asm.bind(resume);
                        self.asm.bind(done);
                        self.slot_tag_known[d] = 0;
                    }
                    ip += 1;
                }
                Op::GetGlobalOrUndefined(idx) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    if let Some(slot) = self.promoted_slot(idx) {
                        self.emit_get_reg(slot, d, fail);
                    } else {
                        let [fail, resume] = self.slow_label(ip, ip + 1, d, 0);
                        self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                        self.asm.mov32_r_imm(Reg::Rsi, idx);
                        self.asm.lea_r_mem(Reg::Rdx, Reg::Rbp, self.scratch_out());
                        self.call_helper(offset_of!(JitHelpers, get_global_or_undef) as i32);
                        self.asm.test32_rr(Reg::Rax, Reg::Rax);
                        self.asm.jcc(Cond::E, fail);
                        self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                        self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rcx);
                        self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(d), Reg::Rax);
                        self.asm.bind(resume);
                        self.slot_tag_known[d] = 0;
                    }
                    ip += 1;
                }
                Op::ResolveGlobal(idx) => {
                    if self.promoted_slot(idx).is_some() {
                        self.store_const_tag_slot(d, 1, TAG_BOOL);
                    } else {
                        let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                        self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                        self.asm.mov32_r_imm(Reg::Rsi, idx);
                        self.call_helper(offset_of!(JitHelpers, resolve_global) as i32);
                        self.asm.test32_rr(Reg::Rax, Reg::Rax);
                        self.asm.jcc(Cond::E, fail);
                        self.asm.sub_r_imm32(Reg::Rax, 1);
                        self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rax);
                        self.asm.mov8_mem_imm(Reg::Rbp, self.slot_tag(d), TAG_BOOL);
                        self.slot_tag_known[d] = TAG_BOOL;
                    }
                    ip += 1;
                }
                Op::CheckResolved(_) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.asm
                        .cmp8_mem_imm(Reg::Rbp, self.slot_tag(d - 2), TAG_BOOL);
                    self.asm.jcc(Cond::Ne, fail);
                    self.asm
                        .mov32_r_mem(Reg::Rax, Reg::Rbp, self.slot_bits(d - 2));
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm
                        .mov_r_mem(Reg::Rax, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm
                        .movzx8_r_mem(Reg::Rcx, Reg::Rbp, self.slot_tag(d - 1));
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 2), Reg::Rax);
                    self.asm
                        .mov8_mem_r(Reg::Rbp, self.slot_tag(d - 2), Reg::Rcx);
                    self.slot_tag_known[d - 2] = self.slot_tag_known[d - 1];
                    self.slot_tag_known[d - 1] = 0;
                    self.invalidate_slot_xmm(d - 2);
                    self.invalidate_slot_xmm(d - 1);
                    ip += 1;
                }
                Op::SetGlobal(idx) | Op::SetGlobalStrict(idx) | Op::DefineGlobal(idx) => {
                    if let Some(slot) = self.promoted_slot(idx) {
                        self.emit_set_reg(slot, d - 1);
                        if can_fuse1 && self.chunk.code[ip + 1] == Op::Pop {
                            self.slot_tag_known[d - 1] = 0;
                            self.invalidate_slot_xmm(d - 1);
                            ip += 2;
                            continue;
                        }
                    } else {
                        let [fail, resume] = self.slow_label(ip, ip + 1, d, 1);
                        self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                        self.asm.mov32_r_imm(Reg::Rsi, idx);
                        self.asm
                            .lea_r_mem(Reg::Rdx, Reg::Rbp, self.slot_bits(d - 1));
                        self.call_helper(offset_of!(JitHelpers, set_global) as i32);
                        self.asm.test32_rr(Reg::Rax, Reg::Rax);
                        self.asm.jcc(Cond::E, fail);
                        self.asm.bind(resume);
                        self.slot_tag_known[d - 1] = lasting(self.slot_tag_known[d - 1]);
                    }
                    ip += 1;
                }
                Op::NewArray => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, 0);
                    self.asm.lea_r_mem(Reg::Rdx, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, alloc_obj) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rcx);
                    self.asm.mov8_mem_imm(Reg::Rbp, self.slot_tag(d), TAG_OBJ);
                    self.slot_tag_known[d] = TAG_OBJ;
                    ip += 1;
                }
                Op::NewObject => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, 1);
                    self.asm.lea_r_mem(Reg::Rdx, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, alloc_obj) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rcx);
                    self.asm.mov8_mem_imm(Reg::Rbp, self.slot_tag(d), TAG_OBJ);
                    self.slot_tag_known[d] = TAG_OBJ;
                    ip += 1;
                }
                Op::ArrayPush => {
                    let [fail, resume] = self.slow_label(ip, ip + 1, d, 2);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 2));
                    self.call_helper(offset_of!(JitHelpers, array_push) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 1] = 0;
                    ip += 1;
                }
                Op::ArrayHole => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 1));
                    self.call_helper(offset_of!(JitHelpers, array_hole) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    ip += 1;
                }
                Op::ObjectSet => {
                    let [fail, resume] = self.slow_label(ip, ip + 1, d, 3);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 3));
                    self.call_helper(offset_of!(JitHelpers, object_set) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 2] = 0;
                    self.slot_tag_known[d - 1] = 0;
                    ip += 1;
                }
                Op::ObjectProto => {
                    let [fail, resume] = self.slow_label(ip, ip + 1, d, 2);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 2));
                    self.call_helper(offset_of!(JitHelpers, object_proto) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 1] = 0;
                    ip += 1;
                }
                Op::IterClose(hops, slot) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, u32::from(hops));
                    self.asm.mov32_r_imm(Reg::Rdx, u32::from(slot));
                    self.call_helper(offset_of!(JitHelpers, iter_close) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    ip += 1;
                }
                Op::DestructureOpen => {
                    let [fail, resume] = self.slow_label(ip, ip + 1, d, 1);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm.lea_r_mem(Reg::Rdx, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, destructure_open) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 1), Reg::Rcx);
                    self.asm
                        .mov8_mem_r(Reg::Rbp, self.slot_tag(d - 1), Reg::Rax);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 1] = TAG_OBJ;
                    ip += 1;
                }
                Op::IterStep(at) => {
                    let [fail, resume] = self.slow_label(ip, ip + 1, d, 1);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm.mov32_r_imm(Reg::Rdx, at);
                    self.asm.lea_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, iter_step) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 1), Reg::Rcx);
                    self.asm
                        .mov8_mem_r(Reg::Rbp, self.slot_tag(d - 1), Reg::Rax);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 1] = 0;
                    ip += 1;
                }
                Op::IterRest(at) => {
                    let [fail, resume] = self.slow_label(ip, ip + 1, d, 1);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm.mov32_r_imm(Reg::Rdx, at);
                    self.asm.lea_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, iter_rest) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 1), Reg::Rcx);
                    self.asm
                        .mov8_mem_r(Reg::Rbp, self.slot_tag(d - 1), Reg::Rax);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 1] = TAG_OBJ;
                    ip += 1;
                }
                Op::ToKey | Op::ToKeyFor(_) => {
                    if !matches!(
                        self.slot_tag_known[d - 1],
                        TAG_NUM | TAG_STR_CONST | TAG_BOOL
                    ) {
                        let [slow, resume] = self.slow_label(ip, ip + 1, d, 1);
                        self.asm
                            .cmp8_mem_imm(Reg::Rbp, self.slot_tag(d - 1), TAG_OBJ);
                        self.asm.jcc(Cond::E, slow);
                        self.asm.bind(resume);
                        self.slot_tag_known[d - 1] = 0;
                        self.invalidate_all_xmm();
                    }
                    ip += 1;
                }
                Op::In | Op::Instanceof | Op::Delete(_) => {
                    let [fail_before, resume] = self.slow_label(ip, ip + 1, d, 2);
                    let fail_after = self.deopt_label(ip + 1, d - 2, STATUS_DEOPT);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .lea_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 2));
                    match op {
                        Op::In => {
                            self.call_helper(offset_of!(JitHelpers, in_op) as i32);
                        }
                        Op::Instanceof => {
                            self.call_helper(offset_of!(JitHelpers, instanceof_op) as i32);
                        }
                        Op::Delete(strict) => {
                            self.asm.mov32_r_imm(Reg::Rdx, u32::from(strict));
                            self.call_helper(offset_of!(JitHelpers, delete_op) as i32);
                        }
                        _ => unreachable!(),
                    }
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail_before);
                    self.asm.cmp32_r_imm(Reg::Rax, 0xff);
                    self.asm.jcc(Cond::E, fail_after);
                    self.asm.sub_r_imm32(Reg::Rax, 1);
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 2), Reg::Rax);
                    self.asm
                        .mov8_mem_imm(Reg::Rbp, self.slot_tag(d - 2), TAG_BOOL);
                    self.asm.bind(resume);
                    self.slot_tag_known[d - 2] = TAG_BOOL;
                    self.slot_tag_known[d - 1] = 0;
                    ip += 1;
                }
                Op::MakeClosure(idx) => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, idx);
                    self.asm.lea_r_mem(Reg::Rdx, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, make_closure) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(d), Reg::Rcx);
                    self.asm.mov8_mem_imm(Reg::Rbp, self.slot_tag(d), TAG_OBJ);
                    self.slot_tag_known[d] = TAG_OBJ;
                    ip += 1;
                }
                Op::New(argc) => {
                    let base = d - usize::from(argc) - 1;
                    let [slow, resume] = self.slow_label(ip, ip + 1, d, usize::from(argc) + 1);
                    let after = self.deopt_label(ip + 1, base, STATUS_DEOPT);
                    let [given, done] = [self.asm.label(), self.asm.label()];
                    let result = offset_of!(JitContext, ret_bits) as i32;
                    self.emit_id(base, Reg::Rsi, slow);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.call_helper(offset_of!(JitHelpers, construct) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, slow);
                    self.asm.movsd_x_mem(Xmm::Xmm0, Reg::Rbx, result);
                    self.asm
                        .movsd_mem_x(Reg::Rbp, self.scratch_out(), Xmm::Xmm0);
                    self.asm
                        .mov32_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(base));
                    self.emit_direct((base, argc, MAKES), slow);
                    self.asm.cmp32_r_imm(Reg::Rax, NOT_THIS_WAY);
                    self.asm.jcc(Cond::E, slow);
                    self.asm.cmp32_r_imm(Reg::Rax, 0xff);
                    self.asm.jcc(Cond::E, after);
                    self.asm.cmp32_r_imm(Reg::Rax, TAG_OBJ.into());
                    self.asm.jcc(Cond::E, given);
                    self.asm
                        .movsd_x_mem(Xmm::Xmm0, Reg::Rbp, self.scratch_out());
                    self.asm.jmp(done);
                    self.asm.bind(given);
                    self.asm.movsd_x_mem(Xmm::Xmm0, Reg::Rbx, result);
                    self.asm.bind(done);
                    self.asm
                        .movsd_mem_x(Reg::Rbp, self.slot_bits(base), Xmm::Xmm0);
                    self.asm
                        .mov8_mem_imm(Reg::Rbp, self.slot_tag(base), TAG_OBJ);
                    self.asm.bind(resume);
                    self.slot_tag_known[base..d].fill(0);
                    ip += 1;
                }
                Op::Call(argc) | Op::CallMethod(argc) => {
                    let is_method = matches!(op, Op::CallMethod(_));
                    let total = argc as usize + 1 + usize::from(is_method);
                    let base = d - total;
                    let [fail_before, resume] = self.slow_label(ip, ip + 1, d, total);
                    let fail_after = self.deopt_label(ip + 1, base, STATUS_DEOPT);
                    let [call, done] = [self.asm.label(), self.asm.label()];
                    let callee = base + usize::from(is_method);
                    self.emit_id(callee, Reg::Rcx, call);
                    let how = if is_method { METHOD } else { PLAIN };
                    self.emit_direct((callee, argc, how), call);
                    self.asm.cmp32_r_imm(Reg::Rax, NOT_THIS_WAY);
                    self.asm.jcc(Cond::E, call);
                    self.asm.cmp32_r_imm(Reg::Rax, 0xff);
                    self.asm.jcc(Cond::E, fail_after);
                    self.asm.movsd_x_mem(
                        Xmm::Xmm0,
                        Reg::Rbx,
                        offset_of!(JitContext, ret_bits) as i32,
                    );
                    self.asm
                        .movsd_mem_x(Reg::Rbp, self.slot_bits(base), Xmm::Xmm0);
                    self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(base), Reg::Rax);
                    self.asm.jmp(done);
                    self.asm.bind(call);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, u32::from(argc));
                    self.asm.mov32_r_imm(Reg::Rdx, u32::from(is_method));
                    self.asm.lea_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(base));
                    self.asm.lea_r_mem(Reg::R8, Reg::Rbp, self.scratch_out());
                    self.call_helper(offset_of!(JitHelpers, call) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail_before);
                    self.asm.cmp32_r_imm(Reg::Rax, 0xff);
                    self.asm.jcc(Cond::E, fail_after);
                    self.asm.mov_r_mem(Reg::Rcx, Reg::Rbp, self.scratch_out());
                    self.asm.mov_mem_r(Reg::Rbp, self.slot_bits(base), Reg::Rcx);
                    self.asm.mov8_mem_r(Reg::Rbp, self.slot_tag(base), Reg::Rax);
                    self.asm.bind(done);
                    self.asm.bind(resume);
                    for s in base..d {
                        self.slot_tag_known[s] = 0;
                    }
                    ip += 1;
                }
                Op::Return | Op::TailReturn => {
                    self.asm
                        .mov_r_mem(Reg::Rax, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm
                        .movzx8_r_mem(Reg::Rcx, Reg::Rbp, self.slot_tag(d - 1));
                    self.asm
                        .mov_mem_r(Reg::Rbx, offset_of!(JitContext, ret_bits) as i32, Reg::Rax);
                    self.asm
                        .mov8_mem_r(Reg::Rbx, offset_of!(JitContext, ret_tag) as i32, Reg::Rcx);
                    self.asm.mov32_mem_imm(
                        Reg::Rbx,
                        offset_of!(JitContext, status) as i32,
                        STATUS_RETURN,
                    );
                    self.asm.jmp(self.epilogue);
                    ip += 1;
                }
                // `typeof x === 'text'` makes no text.
                Op::Typeof
                    if can_fuse2
                        && let Op::Const(name) = self.chunk.code[ip + 1]
                        && matches!(
                            self.chunk.constants.get(name as usize),
                            Some(Constant::Str(_))
                        )
                        && let Op::Eq | Op::Ne | Op::StrictEq | Op::StrictNe =
                            self.chunk.code[ip + 2] =>
                {
                    let same = matches!(self.chunk.code[ip + 2], Op::Eq | Op::StrictEq);
                    let [call, done] = [self.asm.label(), self.asm.label()];
                    if let Some(Constant::Str(name)) = self.chunk.constants.get(name as usize) {
                        self.emit_typeof_is(d - 1, name, same, done, call);
                    }
                    self.asm.bind(call);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm
                        .mov_r_mem(Reg::Rsi, Reg::Rbp, self.slot_bits(d - 1));
                    self.asm
                        .movzx8_r_mem(Reg::Rdx, Reg::Rbp, self.slot_tag(d - 1));
                    self.asm.mov32_r_imm(Reg::Rcx, name);
                    self.call_helper(offset_of!(JitHelpers, typeof_is) as i32);
                    if same {
                        self.asm.sub_r_imm32(Reg::Rax, 1);
                    } else {
                        // 1 and 2 to 1 and 0.
                        self.asm.mov32_r_imm(Reg::Rcx, 3);
                        self.asm.xor_rr(Reg::Rax, Reg::Rcx);
                        self.asm.sub_r_imm32(Reg::Rax, 1);
                    }
                    self.asm
                        .mov_mem_r(Reg::Rbp, self.slot_bits(d - 1), Reg::Rax);
                    self.asm
                        .mov8_mem_imm(Reg::Rbp, self.slot_tag(d - 1), TAG_BOOL);
                    self.asm.bind(done);
                    self.slot_tag_known[d - 1] = TAG_BOOL;
                    ip += 3;
                }
                // A variable without a value never gets on this stack.
                Op::TdzCheck(_) => ip += 1,
                Op::Uninit => {
                    self.store_const_tag_slot(d, 0, TAG_OTHER);
                    ip += 1;
                }
                // What is open where is known beforehand.
                Op::PushHandler(_)
                | Op::PushFinally(_)
                | Op::PopHandler
                | Op::PopHandlers(_)
                | Op::FinallyBegin
                | Op::FinallyComplete => ip += 1,
                Op::TagCached(off) => {
                    let target_ip = jump_target(ip + 1, off)?;
                    let first = self.asm.label();
                    self.emit_interpret((ip, ip + 1), d, 0, Some(first));
                    self.asm.jmp(self.op_labels[target_ip]);
                    self.asm.bind(first);
                    ip += 1;
                }
                Op::LoopEnter(_) | Op::LoopNext(_) | Op::LoopExit => {
                    let fail = self.deopt_label(ip, d, STATUS_DEOPT);
                    self.asm.mov_rr(Reg::Rdi, Reg::Rbx);
                    self.asm.mov32_r_imm(Reg::Rsi, ip as u32);
                    self.call_helper(offset_of!(JitHelpers, loop_env) as i32);
                    self.asm.test32_rr(Reg::Rax, Reg::Rax);
                    self.asm.jcc(Cond::E, fail);
                    ip += 1;
                }
                Op::IterNext(_, off) | Op::ForInNext(_, off) => {
                    let target_ip = jump_target(ip + 1, off)?;
                    let over = self.op_labels[target_ip];
                    self.emit_interpret((ip, ip + 1), d, 0, Some(over));
                    self.slot_tag_known[d] = 0;
                    ip += 1;
                }
                _ => {
                    if let Some((takes, leaves)) = effect(op) {
                        self.emit_interpret((ip, ip + 1), d, takes, None);
                        for slot in d - takes..d - takes + leaves {
                            self.slot_tag_known[slot] = 0;
                        }
                    } else {
                        self.emit_deopt(ip, d);
                    }
                    ip += 1;
                }
            }
        }

        // ---- What the interpreter does for the code above
        for stub in core::mem::take(&mut self.slow) {
            self.asm.bind(stub.label);
            let ips = (stub.ip, stub.next_ip);
            self.emit_interpret(ips, stub.depth, stub.takes, None);
            self.asm.jmp(stub.resume);
        }

        // ---- Deopt stubs
        let stubs = core::mem::take(&mut self.deopts);
        for stub in stubs {
            self.asm.bind(stub.label);
            self.asm.mov32_r_imm(Reg::Rax, stub.ip as u32);
            self.asm.mov32_r_imm(Reg::Rcx, stub.depth as u32);
            self.asm.mov32_r_imm(Reg::Rdx, stub.status);
            self.asm.jmp(self.deopt_common);
        }

        // ---- Shared deopt spill + exit
        self.asm.bind(self.deopt_common);
        self.asm
            .mov32_mem_r(Reg::Rbx, offset_of!(JitContext, exit_ip) as i32, Reg::Rax);
        self.asm.mov32_mem_r(
            Reg::Rbx,
            offset_of!(JitContext, exit_depth) as i32,
            Reg::Rcx,
        );
        self.asm
            .mov32_mem_r(Reg::Rbx, offset_of!(JitContext, status) as i32, Reg::Rdx);
        let copy_loop = self.asm.label();
        let copy_done = self.asm.label();
        self.asm.test32_rr(Reg::Rcx, Reg::Rcx);
        self.asm.jcc(Cond::E, copy_done);
        self.asm.lea_r_mem(Reg::Rsi, Reg::Rbp, self.stack_base);
        self.asm
            .mov_r_ptr(Reg::Rdi, Reg::Rbx, offset_of!(JitContext, spill) as i32);
        self.asm.bind(copy_loop);
        self.asm.mov_r_mem(Reg::R8, Reg::Rsi, 0);
        self.asm.mov_mem_r(Reg::Rdi, 0, Reg::R8);
        self.asm.mov_r_mem(Reg::R8, Reg::Rsi, 8);
        self.asm.mov_mem_r(Reg::Rdi, 8, Reg::R8);
        self.asm
            .add_r_imm32(Reg::Rsi, core::mem::size_of::<JitVal>() as i32);
        self.asm
            .add_r_imm32(Reg::Rdi, core::mem::size_of::<JitVal>() as i32);
        self.asm.sub_r_imm32(Reg::Rcx, 1);
        self.asm.jcc(Cond::Ne, copy_loop);
        self.asm.bind(copy_done);

        // ---- Shared epilogue
        self.asm.bind(self.epilogue);
        self.asm.mov_rr(Reg::Rsp, Reg::Rbp);
        self.asm.pop(Reg::R15);
        self.asm.pop(Reg::R14);
        self.asm.pop(Reg::R13);
        self.asm.pop(Reg::R12);
        self.asm.pop(Reg::Rbx);
        self.asm.pop(Reg::Rbp);
        self.asm.ret();

        self.osr_entries.sort_unstable_by_key(|&(ip, _)| ip);
        Some(())
    }

    fn emit_get_reg(&mut self, reg_slot: u16, dst_slot: usize, fail: Label) {
        let idx = reg_slot as usize;
        let (bank, rxmm) = Self::reg_xmm(reg_slot);
        if self.reg_tag_known[idx] == TAG_NUM && self.reg_xmm_slot[bank] == Some(reg_slot) {
            self.store_num_slot(dst_slot, rxmm);
            return;
        }
        if self.reg_tag_known[idx] != 0 {
            let tag = self.reg_tag_known[idx];
            self.asm
                .mov_r_mem(Reg::Rcx, Reg::R12, (reg_slot as i32) * 8);
            self.asm
                .mov_mem_r(Reg::Rbp, self.slot_bits(dst_slot), Reg::Rcx);
            self.asm
                .mov8_mem_imm(Reg::Rbp, self.slot_tag(dst_slot), tag);
            self.slot_tag_known[dst_slot] = tag;
            self.invalidate_slot_xmm(dst_slot);
            return;
        }
        self.asm.movzx8_r_mem(Reg::Rax, Reg::R13, reg_slot as i32);
        self.asm.cmp32_r_imm(Reg::Rax, TAG_OTHER as i32);
        self.asm.jcc(Cond::E, fail);
        self.asm
            .mov_r_mem(Reg::Rcx, Reg::R12, (reg_slot as i32) * 8);
        self.asm
            .mov_mem_r(Reg::Rbp, self.slot_bits(dst_slot), Reg::Rcx);
        self.asm
            .mov8_mem_r(Reg::Rbp, self.slot_tag(dst_slot), Reg::Rax);
        self.slot_tag_known[dst_slot] = 0;
        self.invalidate_slot_xmm(dst_slot);
    }

    fn emit_set_reg(&mut self, reg_slot: u16, src_slot: usize) {
        if self.slot_tag_known[src_slot] == TAG_NUM
            && let Some(sxmm) = Self::slot_xmm(src_slot)
            && self.slot_xmm_valid[src_slot]
        {
            self.store_reg_num(reg_slot, sxmm);
            return;
        }
        self.asm
            .mov_r_mem(Reg::Rax, Reg::Rbp, self.slot_bits(src_slot));
        self.asm
            .movzx8_r_mem(Reg::Rcx, Reg::Rbp, self.slot_tag(src_slot));
        self.asm
            .mov_mem_r(Reg::R12, (reg_slot as i32) * 8, Reg::Rax);
        self.asm.mov8_mem_r(Reg::R13, reg_slot as i32, Reg::Rcx);
        self.asm.mov8_mem_imm(Reg::R15, reg_slot as i32, 1);
        self.reg_tag_known[reg_slot as usize] = self.slot_tag_known[src_slot];
        self.invalidate_reg_xmm(reg_slot);
    }

    fn emit_equality(&mut self, op: Op, slot_a: usize, slot_b: usize, fail: Label) {
        let is_strict = matches!(op, Op::StrictEq | Op::StrictNe);
        let negate = matches!(op, Op::StrictNe | Op::Ne);
        let not_both_num = self.asm.label();
        let same_non_num = self.asm.label();
        let diff_tags = self.asm.label();
        let ret_true = self.asm.label();
        let ret_false = self.asm.label();
        let done = self.asm.label();

        self.asm
            .movzx8_r_mem(Reg::Rax, Reg::Rbp, self.slot_tag(slot_a));
        self.asm
            .movzx8_r_mem(Reg::Rcx, Reg::Rbp, self.slot_tag(slot_b));
        self.asm.test32_rr(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::E, fail);
        self.asm.test32_rr(Reg::Rcx, Reg::Rcx);
        self.asm.jcc(Cond::E, fail);
        // Texts, constant or held.
        self.asm.cmp32_r_imm(Reg::Rax, TAG_STR_CONST as i32);
        self.asm.jcc(Cond::Ae, fail);
        self.asm.cmp32_r_imm(Reg::Rcx, TAG_STR_CONST as i32);
        self.asm.jcc(Cond::Ae, fail);

        self.asm.cmp_rr(Reg::Rax, Reg::Rcx);
        self.asm.jcc(Cond::Ne, diff_tags);

        self.asm.cmp32_r_imm(Reg::Rax, TAG_NUM as i32);
        self.asm.jcc(Cond::Ne, same_non_num);
        self.asm
            .movsd_x_mem(Xmm::Xmm0, Reg::Rbp, self.slot_bits(slot_a));
        self.asm
            .movsd_x_mem(Xmm::Xmm1, Reg::Rbp, self.slot_bits(slot_b));
        self.emit_num_cmp_branch(op, ret_true, true);
        self.asm.jmp(ret_false);

        self.asm.bind(same_non_num);
        // There is only one `undefined` and one `null`, whatever their bits; those
        // of the others are 32.
        self.asm.cmp32_r_imm(Reg::Rax, TAG_UNDEF as i32);
        self.asm
            .jcc(Cond::Ae, if negate { ret_false } else { ret_true });
        self.asm
            .mov32_r_mem(Reg::Rax, Reg::Rbp, self.slot_bits(slot_a));
        self.asm
            .mov32_r_mem(Reg::Rcx, Reg::Rbp, self.slot_bits(slot_b));
        self.asm.cmp_rr(Reg::Rax, Reg::Rcx);
        self.asm
            .jcc(if negate { Cond::Ne } else { Cond::E }, ret_true);
        self.asm.jmp(ret_false);

        self.asm.bind(diff_tags);
        if is_strict {
            self.asm.jmp(if negate { ret_true } else { ret_false });
        } else {
            // `undefined` and `null` equal each other and nothing else here.
            let [equal, other] = if negate {
                [ret_false, ret_true]
            } else {
                [ret_true, ret_false]
            };
            self.asm.cmp32_r_imm(Reg::Rcx, TAG_UNDEF as i32);
            self.asm.jcc(Cond::B, not_both_num);
            self.asm.cmp32_r_imm(Reg::Rax, TAG_UNDEF as i32);
            self.asm.jcc(Cond::Ae, equal);
            self.asm.jmp(other);
            self.asm.bind(not_both_num);
            self.asm.cmp32_r_imm(Reg::Rax, TAG_UNDEF as i32);
            self.asm.jcc(Cond::Ae, other);
            self.asm.jmp(fail);
        }

        self.asm.bind(ret_true);
        self.store_const_tag_slot(slot_a, 1, TAG_BOOL);
        self.asm.jmp(done);

        self.asm.bind(ret_false);
        self.store_const_tag_slot(slot_a, 0, TAG_BOOL);
        self.asm.bind(done);
    }
}

/// What is known of a value after the interpreter may have handed it back: a
/// constant text then is one like any other.
fn lasting(tag: u8) -> u8 {
    if tag == TAG_STR_CONST { 0 } else { tag }
}

fn is_cmp_op(op: Op) -> bool {
    matches!(
        op,
        Op::Lt | Op::Gt | Op::Le | Op::Ge | Op::Eq | Op::Ne | Op::StrictEq | Op::StrictNe
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compiler, parser};

    #[test]
    fn compiles_hot_benchmarks_with_osr() {
        for (name, src) in [
            (
                "loop",
                "var s=0; for(var i=0;i<2000000;i++){s=(s+i*3)%1000003}",
            ),
            (
                "indexing",
                "var a=[1,2,3,4,5,6,7,8],s=0; for(var i=0;i<600000;i++){a[i&7]=i; s+=a[(i+1)&7]+a.length}",
            ),
            (
                "typed",
                "var t=new Int32Array(1000),s=0; for(var k=0;k<300;k++){for(var i=0;i<t.length;i++){t[i]=i; s+=t[i]+t.byteLength}}",
            ),
            (
                "properties",
                "var o={a:1,b:2,c:3,d:4},s=0; for(var i=0;i<600000;i++){o.a=i; s+=o.a+o.b+o.c+o.d}",
            ),
            (
                "calls",
                "function add(a,b){return a+b} var s=0; for(var i=0;i<600000;i++){s=add(s,i)}",
            ),
            (
                "methods",
                "function P(x){this.x=x} P.prototype.get=function(){return this.x}; var p=new P(1),s=0; for(var i=0;i<600000;i++){s+=p.get()+p.x}",
            ),
            (
                "destructuring",
                "var s=0,p=[1,2]; for(var i=0;i<200000;i++){var [a,b]=p; [a,b]=[b,a]; s+=a-b}",
            ),
            (
                "objects",
                "var keep=[]; for(var i=0;i<300000;i++){var o={x:i,y:i+1,z:[i]}; if(i%10==0)keep.push(o)} keep.length",
            ),
        ] {
            let program = parser::parse(src).unwrap();
            let chunk = compiler::Compiler::compile_program(&program, 0).unwrap();
            let compiled = compile_chunk(&chunk, &[]).expect(name);
            assert!(
                !compiled.osr_entries.is_empty(),
                "{name} should produce at least one OSR entry"
            );
            if matches!(name, "loop" | "indexing" | "typed" | "properties") {
                assert!(
                    !compiled.promoted_globals.is_empty(),
                    "{name} should promote loop globals"
                );
            }
        }
    }
}
