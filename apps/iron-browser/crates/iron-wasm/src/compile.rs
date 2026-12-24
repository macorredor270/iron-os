//! Validator (the algorithm of the specification's appendix) that emits
//! register code as it goes.

use crate::ValType::{self, ExternRef, FuncRef, I32};
use crate::code::{Code, Op, Simple, simple};
use crate::decode::{Inner, Reader, Result};
use crate::simd::{self, Shape};
use alloc::vec::Vec;

const MAX_HEIGHT: usize = 1 << 16;
const MAX_DEPTH: usize = 1 << 14;
const MAX_TARGETS: usize = 65536;
/// Unmaterialised operands tolerated before `local.set` flushes them all.
const MAX_LAZY: usize = 16;

#[derive(Clone, Copy)]
enum BlockType {
    Empty,
    Value(ValType),
    Type(u32),
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Func,
    Block,
    Loop,
    If,
    Else,
}

struct Frame {
    kind: Kind,
    ty: BlockType,
    height: usize,
    /// The operand stack is polymorphic (validation).
    unreachable: bool,
    /// No code was live when the block began (code generation).
    born_dead: bool,
    start: u32,
    /// Forward jumps to the end of this block.
    fixups: Vec<usize>,
    else_fix: Option<usize>,
}

/// An operand: its type (`None` if unknown) and the slot that holds it, which
/// is a local until something forces it into its own stack slot.
#[derive(Clone, Copy)]
struct Operand {
    ty: Option<ValType>,
    slot: u32,
}

struct Compiler<'m> {
    m: &'m Inner,
    locals: Vec<ValType>,
    stack: Vec<Operand>,
    frames: Vec<Frame>,
    ops: Vec<Op>,
    dead: bool,
    /// Operands below this index are all in their own slots.
    flushed: usize,
    /// Latest position something jumps to; ops before it are not rewritten.
    label: usize,
    max: usize,
    /// Operands moved for block and call signatures, to bound compile time.
    work: usize,
    simd: bool,
}

fn types(m: &Inner, t: BlockType, results: bool) -> &[ValType] {
    match t {
        BlockType::Empty => &[],
        BlockType::Value(v) if results => match v {
            ValType::I32 => &[ValType::I32],
            ValType::I64 => &[ValType::I64],
            ValType::F32 => &[ValType::F32],
            ValType::F64 => &[ValType::F64],
            ValType::V128 => &[ValType::V128],
            FuncRef => &[FuncRef],
            ExternRef => &[ExternRef],
        },
        BlockType::Value(_) => &[],
        BlockType::Type(i) => {
            let f = &m.types[i as usize];
            if results { &f.results } else { &f.params }
        }
    }
}

impl<'m> Compiler<'m> {
    fn home(&self, index: usize) -> u32 {
        (self.locals.len() + index) as u32
    }

    fn emit(&mut self, op: Op) {
        if !self.dead {
            self.ops.push(op);
        }
    }

    fn push_at(&mut self, r: &Reader, ty: Option<ValType>, slot: u32) -> Result<()> {
        if self.stack.len() >= MAX_HEIGHT {
            return r.err("operand stack too deep");
        }
        self.simd |= ty == Some(ValType::V128);
        self.stack.push(Operand { ty, slot });
        self.max = self.max.max(self.stack.len());
        Ok(())
    }

    /// Pushes a value that lives in its own slot and returns that slot.
    fn push(&mut self, r: &Reader, ty: ValType) -> Result<u32> {
        let slot = self.home(self.stack.len());
        if self.flushed == self.stack.len() {
            self.flushed += 1;
        }
        self.push_at(r, Some(ty), slot)?;
        Ok(slot)
    }

    fn pop_any(&mut self, r: &Reader) -> Result<Operand> {
        let f = self.frames.last().expect("a frame while compiling");
        if self.stack.len() == f.height {
            if f.unreachable {
                return Ok(Operand {
                    ty: None,
                    slot: self.home(self.stack.len()),
                });
            }
            return r.err("operand stack underflow");
        }
        let v = self.stack.pop().expect("above frame height");
        self.flushed = self.flushed.min(self.stack.len());
        Ok(v)
    }

    fn pop(&mut self, r: &Reader, want: ValType) -> Result<u32> {
        let v = self.pop_any(r)?;
        if v.ty.is_some_and(|t| t != want) {
            return r.err("type mismatch");
        }
        Ok(v.slot)
    }

    fn pop_list(&mut self, r: &Reader, list: &[ValType]) -> Result<()> {
        self.work += list.len();
        for &t in list.iter().rev() {
            self.pop(r, t)?;
        }
        Ok(())
    }

    fn push_list(&mut self, r: &Reader, list: &[ValType]) -> Result<()> {
        for &t in list {
            self.push(r, t)?;
        }
        Ok(())
    }

    /// Moves every pending local alias into its stack slot.
    fn flush(&mut self) {
        for i in self.flushed..self.stack.len() {
            let home = self.home(i);
            let s = self.stack[i].slot;
            if s != home {
                self.emit(Op::Copy { d: home, s });
                self.stack[i].slot = home;
            }
        }
        self.flushed = self.stack.len();
    }

    /// Flushes and pops `list`, returning the slot of its first value.
    fn take(&mut self, r: &Reader, list: &[ValType]) -> Result<u32> {
        self.flush();
        self.pop_list(r, list)?;
        Ok(self.home(self.stack.len()))
    }

    fn set_unreachable(&mut self) {
        let f = self.frames.last_mut().expect("a frame while compiling");
        f.unreachable = true;
        self.stack.truncate(f.height);
        self.flushed = self.flushed.min(self.stack.len());
        self.dead = true;
    }

    fn label_types(&self, r: &Reader, depth: u32) -> Result<(usize, &'m [ValType])> {
        let Some(i) = self.frames.len().checked_sub(depth as usize + 1) else {
            return r.err("unknown label");
        };
        let f = &self.frames[i];
        Ok((i, types(self.m, f.ty, f.kind != Kind::Loop)))
    }

    /// Moves the top values into the label's slots and jumps. Operands must be
    /// flushed. The stack is left unchanged.
    fn jump(&mut self, frame: usize, arity: usize) {
        let height = self.frames[frame].height;
        if !self.dead && arity != 0 {
            let s = self.home(self.stack.len().saturating_sub(arity));
            let d = self.home(height);
            if s != d {
                self.emit(Op::CopyN {
                    d,
                    s,
                    n: arity as u32,
                });
            }
        }
        if self.dead {
            return;
        }
        let f = &mut self.frames[frame];
        if f.kind == Kind::Loop {
            let to = f.start;
            self.emit(Op::Jump { to });
        } else {
            f.fixups.push(self.ops.len());
            self.emit(Op::Jump { to: 0 });
        }
    }

    fn patch(&mut self, at: usize) {
        let here = self.ops.len() as u32;
        self.label = self.ops.len();
        if let Op::Jump { to } | Op::JumpIf { to, .. } | Op::JumpIfNot { to, .. } =
            &mut self.ops[at]
        {
            *to = here;
        }
    }

    fn block_type(&self, r: &mut Reader) -> Result<BlockType> {
        match r.bytes.get(r.pos) {
            Some(0x40) => {
                r.pos += 1;
                Ok(BlockType::Empty)
            }
            Some(0x6f | 0x70 | 0x7b..=0x7f) => Ok(BlockType::Value(r.valtype()?)),
            _ => match u32::try_from(r.s33()?) {
                Ok(i) if (i as usize) < self.m.types.len() => Ok(BlockType::Type(i)),
                _ => r.err("unknown block type"),
            },
        }
    }

    fn open(
        &mut self,
        r: &Reader,
        kind: Kind,
        ty: BlockType,
        else_fix: Option<usize>,
    ) -> Result<()> {
        if self.frames.len() >= MAX_DEPTH {
            return r.err("blocks nested too deeply");
        }
        let params = types(self.m, ty, false);
        self.pop_list(r, params)?;
        let height = self.stack.len();
        let start = self.ops.len() as u32;
        if kind == Kind::Loop {
            self.label = self.ops.len();
        }
        self.frames.push(Frame {
            kind,
            ty,
            height,
            unreachable: false,
            born_dead: self.dead,
            start,
            fixups: Vec::new(),
            else_fix,
        });
        self.push_list(r, params)
    }

    /// Checks that the block ends with exactly its results, in their slots.
    fn close(&mut self, r: &Reader) -> Result<()> {
        let f = self.frames.last().expect("a frame while compiling");
        let (ty, height) = (f.ty, f.height);
        self.flush();
        self.pop_list(r, types(self.m, ty, true))?;
        if self.stack.len() != height {
            return r.err("values left on the stack at end of block");
        }
        Ok(())
    }

    fn end(&mut self, r: &Reader) -> Result<()> {
        self.close(r)?;
        let mut f = self.frames.pop().expect("a frame while compiling");
        let results = types(self.m, f.ty, true);
        if f.kind == Kind::If && types(self.m, f.ty, false) != results {
            return r.err("if without else must not change the stack");
        }
        let mut live = !self.dead;
        if let Some(at) = f.else_fix.filter(|_| !f.born_dead) {
            self.patch(at);
            live = true;
        }
        for &at in &f.fixups {
            self.patch(at);
            live = true;
        }
        f.fixups.clear();
        self.dead = !live;
        self.push_list(r, results)?;
        if f.kind == Kind::Func {
            let s = self.home(f.height);
            self.emit(Op::Return {
                s,
                n: results.len() as u32,
            });
        }
        Ok(())
    }

    fn local(&self, r: &mut Reader) -> Result<(u32, ValType)> {
        let i = r.u32()?;
        match self.locals.get(i as usize) {
            Some(&t) => Ok((i, t)),
            None => r.err("unknown local"),
        }
    }

    fn set_local(&mut self, r: &Reader, index: u32, ty: ValType) -> Result<()> {
        let value = self.pop(r, ty)?;
        if self.stack.len() - self.flushed > MAX_LAZY {
            self.flush();
        }
        // Earlier reads of this local must keep the old value.
        for i in self.flushed..self.stack.len() {
            if self.stack[i].slot == index {
                let d = self.home(i);
                self.emit(Op::Copy { d, s: index });
                self.stack[i].slot = d;
            }
        }
        if self.dead || value == index {
            return Ok(());
        }
        // Write straight into the local when the last op produced the value.
        let is_temp = value as usize >= self.locals.len();
        if is_temp
            && self.ops.len() > self.label
            && let Some(d) = self.ops.last_mut().and_then(Op::dest_mut)
            && *d == value
        {
            *d = index;
            return Ok(());
        }
        self.emit(Op::Copy { d: index, s: value });
        Ok(())
    }

    fn memory(&self, r: &Reader) -> Result<()> {
        if self.m.memories.is_empty() {
            return r.err("unknown memory");
        }
        Ok(())
    }

    fn zero_byte(&self, r: &mut Reader) -> Result<()> {
        if r.byte()? != 0 {
            return r.err("zero byte expected");
        }
        Ok(())
    }

    fn table(&self, r: &mut Reader) -> Result<(u32, ValType)> {
        let t = r.u32()?;
        match self.m.tables.get(t as usize) {
            Some(tt) => Ok((t, tt.elem)),
            None => r.err("unknown table"),
        }
    }

    fn data_index(&self, r: &mut Reader) -> Result<u32> {
        let i = r.u32()?;
        match self.m.data_count {
            Some(n) if i < n => Ok(i),
            _ => r.err("unknown data segment"),
        }
    }

    fn elem_index(&self, r: &mut Reader) -> Result<(u32, ValType)> {
        let i = r.u32()?;
        match self.m.elems.get(i as usize) {
            Some(e) => Ok((i, e.0)),
            None => r.err("unknown element segment"),
        }
    }

    fn call(&mut self, r: &Reader, ty: u32, op: impl FnOnce(u32) -> Op) -> Result<()> {
        let f = &self.m.types[ty as usize];
        let base = self.take(r, &f.params)?;
        self.emit(op(base));
        self.push_list(r, &f.results)
    }

    fn instruction(&mut self, r: &mut Reader) -> Result<()> {
        let opcode = r.byte()?;
        match opcode {
            0x00 => {
                self.emit(Op::Unreachable);
                self.set_unreachable();
            }
            0x01 => {}
            0x02 | 0x03 => {
                let ty = self.block_type(r)?;
                self.flush();
                let kind = if opcode == 2 { Kind::Block } else { Kind::Loop };
                self.open(r, kind, ty, None)?;
            }
            0x04 => {
                let ty = self.block_type(r)?;
                let c = self.pop(r, I32)?;
                self.flush();
                let at = self.ops.len();
                let dead = self.dead;
                self.emit(Op::JumpIfNot { c, to: 0 });
                self.open(r, Kind::If, ty, (!dead).then_some(at))?;
            }
            0x05 => {
                if self.frames.last().is_none_or(|f| f.kind != Kind::If) {
                    return r.err("else without if");
                }
                self.close(r)?;
                let mut f = self.frames.pop().expect("checked above");
                if !self.dead {
                    f.fixups.push(self.ops.len());
                    self.emit(Op::Jump { to: 0 });
                }
                if let Some(at) = f.else_fix.take() {
                    self.patch(at);
                }
                self.dead = f.born_dead;
                f.kind = Kind::Else;
                f.unreachable = false;
                let params = types(self.m, f.ty, false);
                self.frames.push(f);
                self.push_list(r, params)?;
            }
            0x0b => self.end(r)?,
            0x0c => {
                let depth = r.u32()?;
                let (i, ts) = self.label_types(r, depth)?;
                self.flush();
                // Type check without disturbing where the values are.
                self.pop_list(r, ts)?;
                self.push_list(r, ts)?;
                self.jump(i, ts.len());
                self.set_unreachable();
            }
            0x0d => {
                let depth = r.u32()?;
                let c = self.pop(r, I32)?;
                let (i, ts) = self.label_types(r, depth)?;
                self.flush();
                self.pop_list(r, ts)?;
                self.push_list(r, ts)?;
                let height = self.frames[i].height;
                let in_place = ts.is_empty() || self.stack.len() == height + ts.len();
                if self.dead {
                } else if in_place {
                    let f = &mut self.frames[i];
                    if f.kind != Kind::Loop {
                        f.fixups.push(self.ops.len());
                    }
                    let to = f.start;
                    self.emit(Op::JumpIf { c, to });
                } else {
                    let skip = self.ops.len();
                    self.emit(Op::JumpIfNot { c, to: 0 });
                    self.jump(i, ts.len());
                    self.patch(skip);
                }
            }
            0x0e => {
                let n = r.count()?;
                if n > MAX_TARGETS {
                    return r.err("br_table too large");
                }
                let labels = (0..=n).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
                let c = self.pop(r, I32)?;
                self.flush();
                let arity = self.label_types(r, labels[n])?.1.len();
                let table = self.ops.len() + 1;
                let dead = self.dead;
                self.emit(Op::BrTable { c, n: n as u32 });
                for _ in 0..=n {
                    self.emit(Op::Jump { to: 0 });
                }
                for (k, &depth) in labels.iter().enumerate() {
                    let (i, ts) = self.label_types(r, depth)?;
                    if ts.len() != arity {
                        return r.err("br_table arity mismatch");
                    }
                    // Check against the actual operand types, then restore them.
                    let height = self.frames.last().map_or(0, |f| f.height);
                    let keep = self.stack.len().saturating_sub(arity).max(height);
                    let saved: Vec<Operand> = self.stack[keep..].to_vec();
                    self.pop_list(r, ts)?;
                    self.stack.extend(saved);
                    if !dead {
                        self.patch(table + k);
                        self.jump(i, arity);
                    }
                }
                self.set_unreachable();
            }
            0x0f => {
                let ts = types(self.m, self.frames[0].ty, true);
                let s = self.take(r, ts)?;
                self.emit(Op::Return {
                    s,
                    n: ts.len() as u32,
                });
                self.set_unreachable();
            }
            0x10 => {
                let f = r.u32()?;
                let Some(&ty) = self.m.funcs.get(f as usize) else {
                    return r.err("unknown function");
                };
                self.call(r, ty, |base| Op::Call { f, base })?;
            }
            0x11 => {
                let ty = r.u32()?;
                let (table, elem) = self.table(r)?;
                if ty as usize >= self.m.types.len() || elem != FuncRef {
                    return r.err("invalid call_indirect");
                }
                let c = self.pop(r, I32)?;
                self.flush();
                // The index belongs right after the arguments.
                let top = self.home(self.stack.len());
                if c != top {
                    self.emit(Op::Copy { d: top, s: c });
                }
                self.call(r, ty, |base| Op::CallIndirect { ty, table, base })?;
            }
            0x1a => {
                self.pop_any(r)?;
            }
            0x1b | 0x1c => {
                let mut want = None;
                if opcode == 0x1c {
                    if r.u32()? != 1 {
                        return r.err("invalid select arity");
                    }
                    want = Some(r.valtype()?);
                }
                let c = self.pop(r, I32)?;
                let b = self.pop_any(r)?;
                self.flush();
                let a = self.pop_any(r)?;
                let ty = match want {
                    Some(t) => {
                        if a.ty.is_some_and(|x| x != t) || b.ty.is_some_and(|x| x != t) {
                            return r.err("type mismatch");
                        }
                        Some(t)
                    }
                    None => {
                        let t = a.ty.or(b.ty);
                        if matches!(t, Some(FuncRef | ExternRef))
                            || a.ty.zip(b.ty).is_some_and(|(x, y)| x != y)
                        {
                            return r.err("type mismatch");
                        }
                        t
                    }
                };
                let d = self.home(self.stack.len());
                self.emit(Op::Select { d, b: b.slot, c });
                self.push_at(r, ty, d)?;
            }
            0x20 => {
                let (i, t) = self.local(r)?;
                self.push_at(r, Some(t), i)?;
            }
            0x21 => {
                let (i, t) = self.local(r)?;
                self.set_local(r, i, t)?;
            }
            0x22 => {
                let (i, t) = self.local(r)?;
                self.set_local(r, i, t)?;
                self.push_at(r, Some(t), i)?;
            }
            0x23 | 0x24 => {
                let g = r.u32()?;
                let Some(&t) = self.m.globals.get(g as usize) else {
                    return r.err("unknown global");
                };
                if opcode == 0x23 {
                    let d = self.push(r, t.ty)?;
                    self.emit(Op::GlobalGet { d, g });
                    if t.ty == ValType::V128 {
                        self.emit(Op::GlobalGetHi { d, g });
                    }
                } else {
                    if !t.mutable {
                        return r.err("global is immutable");
                    }
                    let s = self.pop(r, t.ty)?;
                    self.emit(Op::GlobalSet { g, s });
                    if t.ty == ValType::V128 {
                        self.emit(Op::GlobalSetHi { g, s });
                    }
                }
            }
            0x25 => {
                let (t, elem) = self.table(r)?;
                let d = self.take(r, &[I32])?;
                self.emit(Op::TableGet { t, d });
                self.push(r, elem)?;
            }
            0x26 => {
                let (t, elem) = self.table(r)?;
                let base = self.take(r, &[I32, elem])?;
                self.emit(Op::TableSet { t, base });
            }
            0x3f | 0x40 => {
                self.zero_byte(r)?;
                self.memory(r)?;
                if opcode == 0x3f {
                    let d = self.push(r, I32)?;
                    self.emit(Op::MemorySize { d });
                } else {
                    let d = self.take(r, &[I32])?;
                    self.emit(Op::MemoryGrow { d });
                    self.push(r, I32)?;
                }
            }
            0x41..=0x44 => {
                let (t, v) = match opcode {
                    0x41 => (I32, u64::from(r.i32()? as u32)),
                    0x42 => (ValType::I64, r.i64()? as u64),
                    0x43 => (ValType::F32, r.f32()?),
                    _ => (ValType::F64, r.f64()?),
                };
                let d = self.push(r, t)?;
                self.emit(Op::Const { d, v });
            }
            0xd0 => {
                let t = r.reftype()?;
                let d = self.push(r, t)?;
                self.emit(Op::Const { d, v: 0 });
            }
            0xd1 => {
                let v = self.pop_any(r)?;
                if !matches!(v.ty, None | Some(FuncRef | ExternRef)) {
                    return r.err("reference expected");
                }
                let d = self.push(r, I32)?;
                self.emit(Op::I64Eqz { d, a: v.slot });
            }
            0xd2 => {
                let f = r.u32()?;
                if !self.m.declared.get(f as usize).is_some_and(|&d| d) {
                    return r.err("undeclared function reference");
                }
                let d = self.push(r, FuncRef)?;
                self.emit(Op::RefFunc { d, f });
            }
            0xfc => self.prefixed(r)?,
            0xfd => self.vector(r)?,
            _ => self.plain(r, u32::from(opcode))?,
        }
        Ok(())
    }

    fn plain(&mut self, r: &mut Reader, code: u32) -> Result<()> {
        let Some(kind) = simple(code) else {
            return r.err("unsupported opcode");
        };
        match kind {
            Simple::Un(i, o, make) => {
                let a = self.pop(r, i)?;
                let d = self.push(r, o)?;
                self.emit(make(d, a));
            }
            Simple::Bin(i, o, make) => {
                let b = self.pop(r, i)?;
                let a = self.pop(r, i)?;
                let d = self.push(r, o)?;
                // `x + constant` and `x - constant` are very common.
                if matches!(code, 0x6a | 0x6b)
                    && !self.dead
                    && self.ops.len() > self.label
                    && let Some(&Op::Const { d: cd, v }) = self.ops.last()
                    && cd == b
                    && b as usize >= self.locals.len()
                {
                    let imm = if code == 0x6a {
                        v as u32
                    } else {
                        (v as u32).wrapping_neg()
                    };
                    self.ops.pop();
                    self.emit(Op::I32AddImm { d, a, imm });
                } else {
                    self.emit(make(d, a, b));
                }
            }
            Simple::Load(t, width, make) => {
                let off = self.memarg(r, width)?;
                let a = self.pop(r, I32)?;
                let d = self.push(r, t)?;
                self.emit(make(d, a, off));
            }
            Simple::Store(t, width, make) => {
                let off = self.memarg(r, width)?;
                let v = self.pop(r, t)?;
                let a = self.pop(r, I32)?;
                self.emit(make(a, v, off));
            }
        }
        Ok(())
    }

    fn lane(&self, r: &mut Reader, lanes: u8) -> Result<u32> {
        let lane = r.byte()?;
        if lane >= lanes {
            return r.err("invalid lane index");
        }
        Ok(lane.into())
    }

    fn vector(&mut self, r: &mut Reader) -> Result<()> {
        use ValType::V128;
        let sub = r.u32()?;
        let Some(shape) = simd::shape(sub) else {
            return r.err("unsupported vector opcode");
        };
        let n = sub as u8;
        match shape {
            Shape::Const => {
                let v = r.v128()?;
                let d = self.push(r, V128)?;
                self.emit(Op::Const { d, v: v as u64 });
                self.emit(Op::ConstHi {
                    d,
                    v: (v >> 64) as u64,
                });
            }
            Shape::Shuffle => {
                let mask = r.v128()?;
                if mask.to_le_bytes().iter().any(|&i| i >= 32) {
                    return r.err("invalid lane index");
                }
                let y = self.pop(r, V128)?;
                let a = self.pop(r, V128)?;
                let d = self.push(r, V128)?;
                self.emit(Op::V { n, d, a, b: y });
                // The mask, which the interpreter reads and skips.
                for half in [mask as u64, (mask >> 64) as u64] {
                    self.emit(Op::Const {
                        d: u32::MAX,
                        v: half,
                    });
                }
            }
            Shape::Unary | Shape::Test => {
                let a = self.pop(r, V128)?;
                let out = if matches!(shape, Shape::Test) {
                    I32
                } else {
                    V128
                };
                let d = self.push(r, out)?;
                self.emit(Op::V { n, d, a, b: 0 });
            }
            Shape::Splat(t) => {
                let a = self.pop(r, t)?;
                let d = self.push(r, V128)?;
                self.emit(Op::V { n, d, a, b: 0 });
            }
            Shape::Extract(t, lanes) => {
                let b = self.lane(r, lanes)?;
                let a = self.pop(r, V128)?;
                let d = self.push(r, t)?;
                self.emit(Op::V { n, d, a, b });
            }
            Shape::Binary | Shape::Shift => {
                let second = if matches!(shape, Shape::Shift) {
                    I32
                } else {
                    V128
                };
                let b = self.pop(r, second)?;
                let a = self.pop(r, V128)?;
                let d = self.push(r, V128)?;
                self.emit(Op::V { n, d, a, b });
            }
            Shape::Replace(t, lanes) => {
                let b = self.lane(r, lanes)?;
                let d = self.take(r, &[V128, t])?;
                self.emit(Op::V { n, d, a: d + 1, b });
                self.push(r, V128)?;
            }
            Shape::Ternary => {
                let d = self.take(r, &[V128; 3])?;
                self.emit(Op::V {
                    n,
                    d,
                    a: d + 1,
                    b: d + 2,
                });
                self.push(r, V128)?;
            }
            Shape::Load(width) => {
                let b = self.memarg(r, width)?;
                let a = self.pop(r, I32)?;
                let d = self.push(r, V128)?;
                self.emit(Op::V { n, d, a, b });
            }
            Shape::Store => {
                let b = self.memarg(r, 16)?;
                let a = self.pop(r, V128)?;
                let d = self.pop(r, I32)?;
                self.emit(Op::V { n, d, a, b });
            }
            Shape::LoadLane(width) | Shape::StoreLane(width) => {
                let a = self.memarg(r, width)?;
                let b = self.lane(r, (16 / width) as u8)?;
                let d = self.take(r, &[I32, V128])?;
                self.emit(Op::V { n, d, a, b });
                if matches!(shape, Shape::LoadLane(_)) {
                    self.push(r, V128)?;
                }
            }
        }
        Ok(())
    }

    fn memarg(&self, r: &mut Reader, width: u32) -> Result<u32> {
        self.memory(r)?;
        if r.u32()? > width.trailing_zeros() {
            return r.err("alignment larger than natural");
        }
        r.u32()
    }

    fn prefixed(&mut self, r: &mut Reader) -> Result<()> {
        let sub = r.u32()?;
        match sub {
            0..=7 => self.plain(r, 0x100 + sub)?,
            8 => {
                let seg = self.data_index(r)?;
                self.zero_byte(r)?;
                self.memory(r)?;
                let base = self.take(r, &[I32; 3])?;
                self.emit(Op::MemoryInit { seg, base });
            }
            9 => {
                let seg = self.data_index(r)?;
                self.emit(Op::DataDrop { seg });
            }
            10 | 11 => {
                self.zero_byte(r)?;
                if sub == 10 {
                    self.zero_byte(r)?;
                }
                self.memory(r)?;
                let base = self.take(r, &[I32; 3])?;
                self.emit(if sub == 10 {
                    Op::MemoryCopy { base }
                } else {
                    Op::MemoryFill { base }
                });
            }
            12 => {
                let (seg, et) = self.elem_index(r)?;
                let (t, elem) = self.table(r)?;
                if et != elem {
                    return r.err("type mismatch");
                }
                let base = self.take(r, &[I32; 3])?;
                self.emit(Op::TableInit { seg, t, base });
            }
            13 => {
                let (seg, _) = self.elem_index(r)?;
                self.emit(Op::ElemDrop { seg });
            }
            14 => {
                let (dt, de) = self.table(r)?;
                let (st, se) = self.table(r)?;
                if de != se {
                    return r.err("type mismatch");
                }
                let base = self.take(r, &[I32; 3])?;
                self.emit(Op::TableCopy { dt, st, base });
            }
            15 => {
                let (t, elem) = self.table(r)?;
                let base = self.take(r, &[elem, I32])?;
                self.emit(Op::TableGrow { t, base });
                self.push(r, I32)?;
            }
            16 => {
                let (t, _) = self.table(r)?;
                let d = self.push(r, I32)?;
                self.emit(Op::TableSize { t, d });
            }
            17 => {
                let (t, elem) = self.table(r)?;
                let base = self.take(r, &[I32, elem, I32])?;
                self.emit(Op::TableFill { t, base });
            }
            _ => return r.err("unsupported opcode"),
        }
        Ok(())
    }
}

/// Validates and compiles one function body.
pub(crate) fn function(m: &Inner, ty: u32, locals: Vec<ValType>, r: &mut Reader) -> Result<Code> {
    let params = m.types[ty as usize].params.len() as u32;
    let mut c = Compiler {
        m,
        locals,
        stack: Vec::new(),
        frames: Vec::new(),
        ops: Vec::new(),
        dead: false,
        flushed: 0,
        label: 0,
        max: 0,
        work: 0,
        simd: false,
    };
    c.simd =
        c.locals.contains(&ValType::V128) || m.types[ty as usize].results.contains(&ValType::V128);
    c.frames.push(Frame {
        kind: Kind::Func,
        ty: BlockType::Type(ty),
        height: 0,
        unreachable: false,
        born_dead: false,
        start: 0,
        fixups: Vec::new(),
        else_fix: None,
    });
    while !c.frames.is_empty() {
        c.instruction(r)?;
        // Branch moves make code larger than its source, but only linearly.
        if c.ops.len() > 4 * r.bytes.len() + 16 || c.work > 64 * r.bytes.len() + 100_000 {
            return r.err("function too complex");
        }
    }
    if !r.done() {
        return r.err("junk after function body");
    }
    let results = m.types[ty as usize].results.len();
    let locals = c.locals.len() as u32;
    let frame = locals + c.max.max(results) as u32 + 1;
    if c.simd {
        for op in &mut c.ops {
            *op = match *op {
                Op::Copy { d, s } => Op::VCopy { d, s },
                Op::CopyN { d, s, n } => Op::VCopyN { d, s, n },
                Op::Return { s, n } => Op::VReturn { s, n },
                Op::Select { d, b, c } => Op::VSelect { d, b, c },
                other => other,
            };
        }
    }
    Ok(Code {
        ops: c.ops,
        params,
        locals,
        frame,
        simd: c.simd,
    })
}
