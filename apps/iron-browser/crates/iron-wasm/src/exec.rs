//! The interpreter. Wasm calls push a [`Frame`]; they never recurse natively.

use crate::code::{Code, Op, run_simple};
use crate::runtime::{Body, Inst, grow_memory};
use crate::{Func, PAGE, Store, Trap, Val, ValType, simd};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::RefCell;

/// The value stack and the high halves of the vectors in it, which stays
/// empty until a function that holds vectors runs.
#[derive(Default)]
pub(crate) struct Stacks {
    pub lo: Vec<u64>,
    hi: Vec<u64>,
}

/// A suspended caller.
pub(crate) struct Frame {
    inst: u32,
    code: Rc<Code>,
    pc: usize,
    base: usize,
}

/// Why the inner loop gave up its borrow of the memory.
enum Exit {
    Done,
    /// The running function now belongs to another instance.
    Switch,
    /// Call the host function `f` with arguments at stack slot `base`.
    Host {
        f: u32,
        base: usize,
    },
}

/// Start and end of `len` items at `at`, if inside `size`.
fn span(at: u64, len: u64, size: usize, trap: Trap) -> Result<core::ops::Range<usize>, Trap> {
    let (at, len) = (at as u32 as u64, len as u32 as u64);
    if at + len > size as u64 {
        return Err(trap);
    }
    Ok(at as usize..(at + len) as usize)
}

impl Store {
    #[inline]
    fn tick(&mut self, n: u64) -> Result<(), Trap> {
        let old = self.fuel;
        let Some(new) = old.checked_sub(n) else {
            self.fuel = 0;
            return Err(Trap::Interrupted);
        };
        self.fuel = new;
        if old >> 16 != new >> 16
            && let Some(hook) = &mut self.interrupt
            && hook()
        {
            return Err(Trap::Interrupted);
        }
        Ok(())
    }

    /// Grows the stack for a frame at `base` and clears its declared locals.
    fn enter(&mut self, stacks: &mut Stacks, code: &Code, base: usize) -> Result<(), Trap> {
        let end = base + code.frame as usize;
        if end > self.limits.stack_slots || self.frames.len() >= self.limits.call_depth {
            return Err(Trap::StackExhausted);
        }
        let locals = base + code.params as usize..base + code.locals as usize;
        grow_stack(&mut stacks.lo, end)?;
        stacks.lo[locals.clone()].fill(0);
        if code.simd {
            grow_stack(&mut stacks.hi, end)?;
            stacks.hi[locals].fill(0);
        }
        self.tick(1)
    }

    /// Runs function `f`: arguments, then results, at stack slot `base`.
    pub(crate) fn invoke(&mut self, f: u32, base: usize, cx: &mut dyn Any) -> Result<(), Trap> {
        let (inst, code) = match &self.funcs[f as usize].body {
            Body::Wasm { inst, code } => (*inst, code.clone()),
            Body::Host(_) => return self.call_host(f, base, self.sp.max(base), cx),
        };
        let floor = self.frames.len();
        let sp = self.sp;
        let mut now = Frame {
            inst,
            code,
            pc: 0,
            base,
        };
        let mut stack = core::mem::take(&mut self.stack);
        let result = self.enter(&mut stack, &now.code, base).and_then(|()| {
            loop {
                match self.run(&mut stack, &mut now, floor)? {
                    Exit::Done => return Ok(()),
                    Exit::Switch => {}
                    Exit::Host { f, base } => {
                        self.stack = core::mem::take(&mut stack);
                        let top = now.base + now.code.frame as usize;
                        let result = self.call_host(f, base, top, cx);
                        stack = core::mem::take(&mut self.stack);
                        result?;
                    }
                }
            }
        });
        self.stack = stack;
        self.sp = sp;
        self.frames.truncate(floor);
        result
    }

    /// `top` is the first slot that calls made by the host function may use.
    fn call_host(&mut self, f: u32, base: usize, top: usize, cx: &mut dyn Any) -> Result<(), Trap> {
        let data = &self.funcs[f as usize];
        let Body::Host(host) = &data.body else {
            unreachable!("only host functions get here");
        };
        let host = host.clone();
        let ty = &self.types[data.ty as usize];
        let args: Vec<Val> = ty
            .params
            .iter()
            .zip(&self.stack.lo[base..])
            .map(|(&t, &v)| Val::from_bits(t, v))
            .collect();
        if ty
            .params
            .iter()
            .chain(&ty.results)
            .any(|&t| t == ValType::V128)
        {
            return Err(Trap::VectorBoundary);
        }
        let mut out: Vec<Val> = ty.results.iter().map(|&t| Val::from_bits(t, 0)).collect();
        if self.reentry >= self.limits.reentry {
            return Err(Trap::StackExhausted);
        }
        self.tick(1)?;
        let sp = self.sp;
        self.sp = top.max(base + args.len());
        self.reentry += 1;
        let result = host(self, cx, &args, &mut out);
        self.reentry -= 1;
        self.sp = sp;
        result.map_err(Trap::Host)?;
        let end = base + out.len();
        if self.stack.lo.len() < end {
            self.stack.lo.resize(end, 0);
        }
        let types = &self.types[self.funcs[f as usize].ty as usize].results;
        for ((slot, v), &t) in self.stack.lo[base..].iter_mut().zip(&out).zip(types) {
            let foreign =
                matches!(v, Val::FuncRef(Some(Func(i))) if *i as usize >= self.funcs.len());
            if v.ty() != t || foreign {
                return Err(Trap::Host(crate::HostError(alloc::boxed::Box::new(
                    "host function returned a value of the wrong type",
                ))));
            }
            *slot = v.bits();
        }
        Ok(())
    }

    fn run(&mut self, stack: &mut Stacks, now: &mut Frame, floor: usize) -> Result<Exit, Trap> {
        let inst: Rc<Inst> = self.instances[now.inst as usize].clone();
        let (cell, max) = match inst.memories.first() {
            Some(&m) => {
                let m = &self.memories[m as usize];
                (m.data.clone(), m.max)
            }
            None => (Rc::new(RefCell::new(Vec::new())), Some(0)),
        };
        // Fails only if the embedder kept a borrow of the memory.
        let mut mem = cell.try_borrow_mut().map_err(|_| Trap::MemoryOutOfBounds)?;
        let mem: &mut Vec<u8> = &mut mem;

        'frame: loop {
            let code = now.code.clone();
            let ops = &code.ops[..];
            let base = now.base;
            let mut pc = now.pc;
            let r = &mut stack.lo[base..base + code.frame as usize];
            let h: &mut [u64] = if code.simd {
                &mut stack.hi[base..base + code.frame as usize]
            } else {
                &mut []
            };

            macro_rules! call {
                ($f:expr, $off:expr) => {{
                    let f: u32 = $f;
                    let at = base + $off as usize;
                    now.pc = pc;
                    match &self.funcs[f as usize].body {
                        Body::Host(_) => return Ok(Exit::Host { f, base: at }),
                        Body::Wasm { inst: callee, code } => {
                            let (callee, code) = (*callee, code.clone());
                            self.enter(stack, &code, at)?;
                            let next = Frame {
                                inst: callee,
                                code,
                                pc: 0,
                                base: at,
                            };
                            let same = callee == now.inst;
                            self.frames.push(core::mem::replace(now, next));
                            if same {
                                continue 'frame;
                            }
                            return Ok(Exit::Switch);
                        }
                    }
                }};
            }

            loop {
                let op = ops[pc];
                pc += 1;
                match op {
                    Op::Unreachable => return Err(Trap::Unreachable),
                    Op::Jump { to } => {
                        if (to as usize) < pc {
                            self.tick(1)?;
                        }
                        pc = to as usize;
                    }
                    Op::JumpIf { c, to } => {
                        if r[c as usize] as u32 != 0 {
                            if (to as usize) < pc {
                                self.tick(1)?;
                            }
                            pc = to as usize;
                        }
                    }
                    Op::JumpIfNot { c, to } => {
                        if r[c as usize] as u32 == 0 {
                            pc = to as usize;
                        }
                    }
                    Op::BrTable { c, n } => pc += (r[c as usize] as u32).min(n) as usize,
                    Op::Return { s, n } => {
                        let s = s as usize;
                        r.copy_within(s..s + n as usize, 0);
                        if self.frames.len() == floor {
                            return Ok(Exit::Done);
                        }
                        let caller = self.frames.pop().expect("above the floor");
                        let same = caller.inst == now.inst;
                        *now = caller;
                        if same {
                            continue 'frame;
                        }
                        return Ok(Exit::Switch);
                    }
                    Op::Call { f, base: off } => call!(inst.funcs[f as usize], off),
                    Op::CallIndirect {
                        ty,
                        table,
                        base: off,
                    } => {
                        let want = inst.types[ty as usize];
                        let params = self.types[want as usize].params.len();
                        let i = r[off as usize + params] as u32;
                        let table = &self.tables[inst.tables[table as usize] as usize];
                        let entry = *table.items.get(i as usize).ok_or(Trap::TableOutOfBounds)?;
                        let f = entry.checked_sub(1).ok_or(Trap::UninitializedElement)? as u32;
                        if self.funcs[f as usize].ty != want {
                            return Err(Trap::SignatureMismatch);
                        }
                        call!(f, off)
                    }
                    Op::Copy { d, s } => r[d as usize] = r[s as usize],
                    Op::CopyN { d, s, n } => {
                        let s = s as usize;
                        r.copy_within(s..s + n as usize, d as usize);
                    }
                    Op::Const { d, v } => r[d as usize] = v,
                    Op::I32AddImm { d, a, imm } => {
                        r[d as usize] = u64::from((r[a as usize] as u32).wrapping_add(imm));
                    }
                    Op::Select { d, b, c } => {
                        if r[c as usize] as u32 == 0 {
                            r[d as usize] = r[b as usize];
                        }
                    }
                    Op::GlobalGet { d, g } => {
                        r[d as usize] = self.globals[inst.globals[g as usize] as usize].1;
                    }
                    Op::GlobalSet { g, s } => {
                        self.globals[inst.globals[g as usize] as usize].1 = r[s as usize];
                    }
                    Op::RefFunc { d, f } => r[d as usize] = u64::from(inst.funcs[f as usize]) + 1,
                    Op::MemorySize { d } => r[d as usize] = (mem.len() / PAGE) as u64,
                    Op::MemoryGrow { d } => {
                        let delta = r[d as usize] as u32;
                        // Other memories cannot change while this one is borrowed.
                        let spare = self.spare_pages().saturating_sub((mem.len() / PAGE) as u32);
                        let old = (delta <= spare)
                            .then(|| grow_memory(mem, delta, max, self.limits.memory_pages))
                            .flatten();
                        r[d as usize] = u64::from(old.unwrap_or(u32::MAX));
                    }
                    Op::MemoryFill { base: a } => {
                        let [d, v, n] = args(r, a);
                        let range = span(d, n, mem.len(), Trap::MemoryOutOfBounds)?;
                        self.tick(range.len() as u64 >> 10)?;
                        mem[range].fill(v as u8);
                    }
                    Op::MemoryCopy { base: a } => {
                        let [d, s, n] = args(r, a);
                        let from = span(s, n, mem.len(), Trap::MemoryOutOfBounds)?;
                        let to = span(d, n, mem.len(), Trap::MemoryOutOfBounds)?;
                        self.tick(from.len() as u64 >> 10)?;
                        mem.copy_within(from, to.start);
                    }
                    Op::MemoryInit { seg, base: a } => {
                        let [d, s, n] = args(r, a);
                        let seg = seg as usize;
                        let data: &[u8] = if inst.data_dropped[seg].get() {
                            &[]
                        } else {
                            &inst.module.0.data[seg].items
                        };
                        let from = span(s, n, data.len(), Trap::MemoryOutOfBounds)?;
                        let to = span(d, n, mem.len(), Trap::MemoryOutOfBounds)?;
                        self.tick(from.len() as u64 >> 10)?;
                        mem[to].copy_from_slice(&data[from]);
                    }
                    Op::DataDrop { seg } => inst.data_dropped[seg as usize].set(true),
                    Op::TableGet { t, d } => {
                        let t = &self.tables[inst.tables[t as usize] as usize];
                        let i = r[d as usize] as u32 as usize;
                        r[d as usize] = *t.items.get(i).ok_or(Trap::TableOutOfBounds)?;
                    }
                    Op::TableSet { t, base: a } => {
                        let t = &mut self.tables[inst.tables[t as usize] as usize];
                        let i = r[a as usize] as u32 as usize;
                        *t.items.get_mut(i).ok_or(Trap::TableOutOfBounds)? = r[a as usize + 1];
                    }
                    Op::TableSize { t, d } => {
                        let t = &self.tables[inst.tables[t as usize] as usize];
                        r[d as usize] = t.items.len() as u64;
                    }
                    Op::TableGrow { t, base: a } => {
                        let init = r[a as usize];
                        let delta = r[a as usize + 1] as u32;
                        self.tick(u64::from(delta.min(self.limits.table_elements)))?;
                        let old = self.grow_table(inst.tables[t as usize], delta, init);
                        r[a as usize] = u64::from(old.unwrap_or(u32::MAX));
                    }
                    Op::TableFill { t, base: a } => {
                        let [d, v, n] = args(r, a);
                        let t = inst.tables[t as usize] as usize;
                        let range = span(d, n, self.tables[t].items.len(), Trap::TableOutOfBounds)?;
                        self.tick(range.len() as u64)?;
                        self.tables[t].items[range].fill(v);
                    }
                    Op::TableCopy { dt, st, base: a } => {
                        let [d, s, n] = args(r, a);
                        let dt = inst.tables[dt as usize] as usize;
                        let st = inst.tables[st as usize] as usize;
                        let from = span(s, n, self.tables[st].items.len(), Trap::TableOutOfBounds)?;
                        let to = span(d, n, self.tables[dt].items.len(), Trap::TableOutOfBounds)?;
                        self.tick(from.len() as u64)?;
                        if dt == st {
                            self.tables[dt].items.copy_within(from, to.start);
                        } else {
                            for (to, from) in to.zip(from) {
                                self.tables[dt].items[to] = self.tables[st].items[from];
                            }
                        }
                    }
                    Op::TableInit { seg, t, base: a } => {
                        let [d, s, n] = args(r, a);
                        let t = inst.tables[t as usize] as usize;
                        let seg = seg as usize;
                        let items = if inst.elem_dropped[seg].get() {
                            &[]
                        } else {
                            &inst.module.0.elems[seg].1.items[..]
                        };
                        let from = span(s, n, items.len(), Trap::TableOutOfBounds)?;
                        let to = span(d, n, self.tables[t].items.len(), Trap::TableOutOfBounds)?;
                        self.tick(from.len() as u64)?;
                        for (to, &c) in to.zip(&items[from]) {
                            self.tables[t].items[to] = self.constant(&inst, c);
                        }
                    }
                    Op::ElemDrop { seg } => inst.elem_dropped[seg as usize].set(true),
                    Op::V { n, d, a, b } => {
                        let mut mask = 0;
                        if n == 13 {
                            if let [Op::Const { v: lo, .. }, Op::Const { v: hi, .. }] =
                                ops[pc..pc + 2]
                            {
                                mask = u128::from(lo) | u128::from(hi) << 64;
                            }
                            pc += 2;
                        }
                        simd::run(n, d, a, b, r, h, mem, mask)?;
                    }
                    Op::ConstHi { d, v } => h[d as usize] = v,
                    Op::GlobalGetHi { d, g } => {
                        h[d as usize] = self.globals[inst.globals[g as usize] as usize].2;
                    }
                    Op::GlobalSetHi { g, s } => {
                        self.globals[inst.globals[g as usize] as usize].2 = h[s as usize];
                    }
                    Op::VCopy { d, s } => {
                        r[d as usize] = r[s as usize];
                        h[d as usize] = h[s as usize];
                    }
                    Op::VCopyN { d, s, n } => {
                        let s = s as usize;
                        r.copy_within(s..s + n as usize, d as usize);
                        h.copy_within(s..s + n as usize, d as usize);
                    }
                    Op::VSelect { d, b, c } => {
                        if r[c as usize] as u32 == 0 {
                            r[d as usize] = r[b as usize];
                            h[d as usize] = h[b as usize];
                        }
                    }
                    Op::VReturn { s, n } => {
                        let s = s as usize;
                        r.copy_within(s..s + n as usize, 0);
                        h.copy_within(s..s + n as usize, 0);
                        if self.frames.len() == floor {
                            return Ok(Exit::Done);
                        }
                        let caller = self.frames.pop().expect("above the floor");
                        let same = caller.inst == now.inst;
                        *now = caller;
                        if same {
                            continue 'frame;
                        }
                        return Ok(Exit::Switch);
                    }
                    other => run_simple(other, r, mem)?,
                }
            }
        }
    }
}

fn grow_stack(stack: &mut Vec<u64>, end: usize) -> Result<(), Trap> {
    if stack.len() < end {
        stack
            .try_reserve(end - stack.len())
            .map_err(|_| Trap::StackExhausted)?;
        stack.resize(end, 0);
    }
    Ok(())
}

/// The three operands of a bulk instruction.
fn args(r: &[u64], at: u32) -> [u64; 3] {
    let at = at as usize;
    [r[at], r[at + 1], r[at + 2]]
}
