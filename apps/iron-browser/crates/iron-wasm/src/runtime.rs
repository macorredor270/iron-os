//! The store: everything with identity at run time, and the embedder's API.

use crate::decode::{Const, MAX_TABLE};
use crate::{
    Error, ExternType, FuncType, GlobalType, HostError, MemoryType, Module, PAGE, SizeLimits,
    TableType, Trap, Val, ValType,
};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::{Cell, RefCell};

type Bytes = Rc<RefCell<Vec<u8>>>;

/// A host function: arguments in, results written over defaults of the
/// declared types. It may call back into the store. The second argument is the
/// context given to [`Store::call_with`].
pub type HostFn = dyn Fn(&mut Store, &mut dyn Any, &[Val], &mut [Val]) -> Result<(), HostError>;

macro_rules! handle {
    ($($n:ident),*) => {$(
        /// Handle into the [`Store`] that created it.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub struct $n(pub(crate) u32);
    )*};
}
handle!(Func, Table, Memory, Global, Instance);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Extern {
    Func(Func),
    Table(Table),
    Memory(Memory),
    Global(Global),
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Nested wasm calls.
    pub call_depth: usize,
    /// 64-bit slots shared by all frames.
    pub stack_slots: usize,
    /// Nested calls from host functions back into the store.
    pub reentry: usize,
    /// Pages per memory (64 KiB each).
    pub memory_pages: u32,
    pub table_elements: u32,
    /// Pages of all memories together, instances, and tables of one store.
    pub total_pages: u32,
    pub instances: usize,
    pub tables: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            call_depth: 10_000,
            stack_slots: 1 << 20,
            reentry: 32,
            memory_pages: 16384,
            table_elements: 1_000_000,
            total_pages: 32768,
            instances: 1000,
            tables: 1000,
        }
    }
}

#[derive(Clone)]
pub(crate) enum Body {
    Wasm {
        inst: u32,
        code: Rc<crate::code::Code>,
    },
    Host(Rc<HostFn>),
}
pub(crate) struct FuncData {
    pub ty: u32,
    pub body: Body,
}
pub(crate) struct MemData {
    pub data: Bytes,
    pub max: Option<u32>,
}
pub(crate) struct TableData {
    pub elem: ValType,
    pub items: Vec<u64>,
    pub max: Option<u32>,
}
/// An instance: the store indices behind each module index.
pub(crate) struct Inst {
    pub module: Module,
    pub types: Vec<u32>,
    pub funcs: Vec<u32>,
    pub tables: Vec<u32>,
    pub memories: Vec<u32>,
    pub globals: Vec<u32>,
    pub elem_dropped: Vec<Cell<bool>>,
    pub data_dropped: Vec<Cell<bool>>,
}

pub struct Store {
    pub(crate) limits: Limits,
    pub(crate) types: Vec<FuncType>,
    type_ids: BTreeMap<FuncType, u32>,
    pub(crate) funcs: Vec<FuncData>,
    pub(crate) memories: Vec<MemData>,
    pub(crate) tables: Vec<TableData>,
    /// Type, low half and, for vectors, high half.
    pub(crate) globals: Vec<(GlobalType, u64, u64)>,
    pub(crate) instances: Vec<Rc<Inst>>,
    pub(crate) stack: crate::exec::Stacks,
    /// First free stack slot, for calls made by host functions.
    pub(crate) sp: usize,
    pub(crate) frames: Vec<crate::exec::Frame>,
    pub(crate) reentry: usize,
    pub(crate) fuel: u64,
    pub(crate) interrupt: Option<Box<dyn FnMut() -> bool>>,
}

impl Default for Store {
    fn default() -> Store {
        Store::new(Limits::default())
    }
}

fn link<T>(message: &str) -> Result<T, Error> {
    Err(Error::Link(message.into()))
}

/// Whether limits `(size, max)` satisfy an import's requirement.
fn fits(size: u32, max: Option<u32>, want: SizeLimits) -> bool {
    size >= want.min && want.max.is_none_or(|w| max.is_some_and(|m| m <= w))
}

impl Store {
    pub fn new(limits: Limits) -> Store {
        Store {
            limits,
            types: Vec::new(),
            type_ids: BTreeMap::new(),
            funcs: Vec::new(),
            memories: Vec::new(),
            tables: Vec::new(),
            globals: Vec::new(),
            instances: Vec::new(),
            stack: Default::default(),
            sp: 0,
            frames: Vec::new(),
            reentry: 0,
            fuel: 1 << 32,
            interrupt: None,
        }
    }

    /// Sets the remaining budget: one unit per call or loop iteration, plus one
    /// per KiB or element moved by bulk instructions. The default is 2^32; an
    /// embedder should refill it for every task it runs.
    pub fn set_fuel(&mut self, fuel: u64) {
        self.fuel = fuel;
    }
    pub fn fuel(&self) -> u64 {
        self.fuel
    }
    /// A hook polled every 65536 fuel units; returning `true` traps.
    pub fn set_interrupt(&mut self, hook: Option<Box<dyn FnMut() -> bool>>) {
        self.interrupt = hook;
    }

    fn type_id(&mut self, ty: &FuncType) -> u32 {
        if let Some(&id) = self.type_ids.get(ty) {
            return id;
        }
        let id = self.types.len() as u32;
        self.types.push(ty.clone());
        self.type_ids.insert(ty.clone(), id);
        id
    }

    pub fn func(&mut self, ty: FuncType, f: Rc<HostFn>) -> Func {
        let ty = self.type_id(&ty);
        self.funcs.push(FuncData {
            ty,
            body: Body::Host(f),
        });
        Func(self.funcs.len() as u32 - 1)
    }

    pub fn func_type(&self, f: Func) -> &FuncType {
        &self.types[self.funcs[f.0 as usize].ty as usize]
    }

    /// Whether a value can live in this store.
    fn owns(&self, v: Val) -> bool {
        !matches!(v, Val::FuncRef(Some(f)) if f.0 as usize >= self.funcs.len())
    }

    pub fn call(&mut self, f: Func, args: &[Val]) -> Result<Vec<Val>, Error> {
        self.call_with(f, args, &mut ())
    }

    /// [`Store::call`], handing `context` to every host function it reaches.
    pub fn call_with(
        &mut self,
        f: Func,
        args: &[Val],
        context: &mut dyn Any,
    ) -> Result<Vec<Val>, Error> {
        let Some(data) = self.funcs.get(f.0 as usize) else {
            return link("unknown function");
        };
        let ty = self.types[data.ty as usize].clone();
        if args.len() != ty.params.len()
            || args
                .iter()
                .zip(&ty.params)
                .any(|(a, &t)| a.ty() != t || !self.owns(*a))
        {
            return link("argument types do not match the function");
        }
        if ty
            .params
            .iter()
            .chain(&ty.results)
            .any(|&t| t == ValType::V128)
        {
            return Err(Trap::VectorBoundary.into());
        }
        let base = self.sp;
        let end = base + args.len().max(ty.results.len());
        if end > self.limits.stack_slots {
            return Err(Trap::StackExhausted.into());
        }
        if self.stack.lo.len() < end {
            self.stack.lo.resize(end, 0);
        }
        for (slot, a) in self.stack.lo[base..].iter_mut().zip(args) {
            *slot = a.bits();
        }
        self.invoke(f.0, base, context)?;
        let out = ty.results.iter().zip(&self.stack.lo[base..]);
        Ok(out.map(|(&t, &v)| Val::from_bits(t, v)).collect())
    }

    pub fn memory(&mut self, ty: MemoryType) -> Result<Memory, Error> {
        if ty.min > self.limits.memory_pages || ty.max.is_some_and(|m| m < ty.min) {
            return link("memory size exceeds the limit");
        }
        if ty.min > self.spare_pages() {
            return link("too much memory in use");
        }
        let mut data = Vec::new();
        let len = ty.min as usize * PAGE;
        if data.try_reserve_exact(len).is_err() {
            return link("out of memory");
        }
        data.resize(len, 0);
        self.memories.push(MemData {
            data: Rc::new(RefCell::new(data)),
            max: ty.max,
        });
        Ok(Memory(self.memories.len() as u32 - 1))
    }
    /// Pages the store may still allocate.
    pub(crate) fn spare_pages(&self) -> u32 {
        let used: usize = self
            .memories
            .iter()
            .map(|m| m.data.try_borrow().map_or(0, |d| d.len() / PAGE))
            .sum();
        self.limits.total_pages.saturating_sub(used as u32)
    }
    /// The bytes themselves. Do not hold a borrow across a call into the store.
    pub fn memory_data(&self, m: Memory) -> Rc<RefCell<Vec<u8>>> {
        self.memories[m.0 as usize].data.clone()
    }
    /// Size in pages.
    pub fn memory_size(&self, m: Memory) -> u32 {
        (self.memories[m.0 as usize].data.borrow().len() / PAGE) as u32
    }
    /// Returns the old size in pages, or `None` if the memory cannot grow.
    pub fn memory_grow(&mut self, m: Memory, delta: u32) -> Option<u32> {
        let spare = self.spare_pages();
        let mem = &self.memories[m.0 as usize];
        let mut data = mem.data.try_borrow_mut().ok()?;
        if delta > spare {
            return None;
        }
        grow_memory(&mut data, delta, mem.max, self.limits.memory_pages)
    }

    pub fn table(&mut self, ty: TableType, init: Val) -> Result<Table, Error> {
        if init.ty() != ty.elem || !self.owns(init) {
            return link("table initial value has the wrong type");
        }
        let SizeLimits { min, max } = ty.limits;
        if min > self.limits.table_elements.min(MAX_TABLE) || max.is_some_and(|m| m < min) {
            return link("table size exceeds the limit");
        }
        if self.tables.len() >= self.limits.tables {
            return link("too many tables");
        }
        let mut items = Vec::new();
        if items.try_reserve_exact(min as usize).is_err() {
            return link("out of memory");
        }
        items.resize(min as usize, init.bits());
        self.tables.push(TableData {
            elem: ty.elem,
            items,
            max,
        });
        Ok(Table(self.tables.len() as u32 - 1))
    }
    pub fn table_elem(&self, t: Table) -> ValType {
        self.tables[t.0 as usize].elem
    }
    pub fn global_type(&self, g: Global) -> GlobalType {
        self.globals[g.0 as usize].0
    }
    pub fn table_size(&self, t: Table) -> u32 {
        self.tables[t.0 as usize].items.len() as u32
    }
    pub fn table_get(&self, t: Table, i: u32) -> Option<Val> {
        let t = &self.tables[t.0 as usize];
        t.items.get(i as usize).map(|&v| Val::from_bits(t.elem, v))
    }
    pub fn table_set(&mut self, t: Table, i: u32, v: Val) -> Result<(), Error> {
        let owned = self.owns(v);
        let t = &mut self.tables[t.0 as usize];
        if !owned || v.ty() != t.elem {
            return link("value has the wrong type for the table");
        }
        *t.items.get_mut(i as usize).ok_or(Trap::TableOutOfBounds)? = v.bits();
        Ok(())
    }
    /// Returns the old size, or `None` if the table cannot grow.
    pub fn table_grow(&mut self, t: Table, delta: u32, init: Val) -> Option<u32> {
        if !self.owns(init) || self.tables[t.0 as usize].elem != init.ty() {
            return None;
        }
        self.grow_table(t.0, delta, init.bits())
    }
    pub(crate) fn grow_table(&mut self, t: u32, delta: u32, init: u64) -> Option<u32> {
        let limit = self.limits.table_elements.min(MAX_TABLE);
        let t = &mut self.tables[t as usize];
        let old = t.items.len() as u32;
        let new = old.checked_add(delta)?;
        if new > limit.min(t.max.unwrap_or(u32::MAX)) {
            return None;
        }
        t.items.try_reserve(delta as usize).ok()?;
        t.items.resize(new as usize, init);
        Some(old)
    }

    pub fn global(&mut self, ty: GlobalType, v: Val) -> Result<Global, Error> {
        if v.ty() != ty.ty || !self.owns(v) {
            return link("global value has the wrong type");
        }
        self.globals.push((ty, v.bits(), high(v)));
        Ok(Global(self.globals.len() as u32 - 1))
    }
    pub fn global_get(&self, g: Global) -> Val {
        let (ty, v, hi) = self.globals[g.0 as usize];
        match ty.ty {
            ValType::V128 => Val::V128(u128::from(v) | u128::from(hi) << 64),
            t => Val::from_bits(t, v),
        }
    }
    pub fn global_set(&mut self, g: Global, v: Val) -> Result<(), Error> {
        let owned = self.owns(v);
        let (ty, slot, hi) = &mut self.globals[g.0 as usize];
        if !owned || !ty.mutable || v.ty() != ty.ty {
            return link("global is immutable or the type differs");
        }
        *slot = v.bits();
        *hi = high(v);
        Ok(())
    }

    pub fn export(&self, i: Instance, name: &str) -> Option<Extern> {
        self.exports(i).find(|e| e.0 == name).map(|e| e.1)
    }
    pub fn exports(&self, i: Instance) -> impl Iterator<Item = (&str, Extern)> {
        let inst = &self.instances[i.0 as usize];
        inst.module.exports().iter().map(|e| {
            let at = e.index as usize;
            let value = match e.ty {
                ExternType::Func(_) => Extern::Func(Func(inst.funcs[at])),
                ExternType::Table(_) => Extern::Table(Table(inst.tables[at])),
                ExternType::Memory(_) => Extern::Memory(Memory(inst.memories[at])),
                ExternType::Global(_) => Extern::Global(Global(inst.globals[at])),
            };
            (e.name.as_str(), value)
        })
    }

    fn check_import(&self, want: &ExternType, got: Extern) -> Option<u32> {
        match (want, got) {
            (ExternType::Func(t), Extern::Func(f)) => {
                let data = self.funcs.get(f.0 as usize)?;
                (self.types[data.ty as usize] == **t).then_some(f.0)
            }
            (ExternType::Table(t), Extern::Table(h)) => {
                let d = self.tables.get(h.0 as usize)?;
                (d.elem == t.elem && fits(d.items.len() as u32, d.max, t.limits)).then_some(h.0)
            }
            (ExternType::Memory(t), Extern::Memory(h)) => {
                let d = self.memories.get(h.0 as usize)?;
                fits((d.data.borrow().len() / PAGE) as u32, d.max, *t).then_some(h.0)
            }
            (ExternType::Global(t), Extern::Global(h)) => {
                (self.globals.get(h.0 as usize)?.0 == *t).then_some(h.0)
            }
            _ => None,
        }
    }

    pub(crate) fn constant(&self, inst: &Inst, c: Const) -> u64 {
        match c {
            Const::Bits(v) => v,
            Const::Global(g) => self.globals[inst.globals[g as usize] as usize].1,
            Const::Func(f) => u64::from(inst.funcs[f as usize]) + 1,
            Const::V128(v) => v as u64,
        }
    }

    fn constant_high(&self, inst: &Inst, c: Const) -> u64 {
        match c {
            Const::Global(g) => self.globals[inst.globals[g as usize] as usize].2,
            Const::V128(v) => (v >> 64) as u64,
            _ => 0,
        }
    }

    /// Instantiates with `imports` in the order of [`Module::imports`], then
    /// runs the start function. As the specification says, a trap leaves the
    /// writes already made to imported tables and memories.
    pub fn instantiate(&mut self, module: &Module, imports: &[Extern]) -> Result<Instance, Error> {
        self.instantiate_with(module, imports, &mut ())
    }

    /// [`Store::instantiate`] with a context for the start function.
    pub fn instantiate_with(
        &mut self,
        module: &Module,
        imports: &[Extern],
        context: &mut dyn Any,
    ) -> Result<Instance, Error> {
        let m = &module.0;
        if imports.len() != m.imports.len() {
            return link("wrong number of imports");
        }
        if self.instances.len() >= self.limits.instances {
            return link("too many instances");
        }
        let mut inst = Inst {
            module: module.clone(),
            types: m.types.iter().map(|t| self.type_id(t)).collect(),
            funcs: Vec::new(),
            tables: Vec::new(),
            memories: Vec::new(),
            globals: Vec::new(),
            elem_dropped: m.elems.iter().map(|_| Cell::new(false)).collect(),
            data_dropped: m.data.iter().map(|_| Cell::new(false)).collect(),
        };
        for (import, &got) in m.imports.iter().zip(imports) {
            let Some(id) = self.check_import(&import.ty, got) else {
                return Err(Error::Link(format!(
                    "incompatible import {}.{}",
                    import.module, import.name
                )));
            };
            match got {
                Extern::Func(_) => inst.funcs.push(id),
                Extern::Table(_) => inst.tables.push(id),
                Extern::Memory(_) => inst.memories.push(id),
                Extern::Global(_) => inst.globals.push(id),
            }
        }
        // Allocations that can fail come before anything refers to the instance.
        for &t in &m.tables[inst.tables.len()..] {
            let init = match t.elem {
                ValType::ExternRef => Val::ExternRef(None),
                _ => Val::FuncRef(None),
            };
            inst.tables.push(self.table(t, init)?.0);
        }
        for &t in &m.memories[inst.memories.len()..] {
            inst.memories.push(self.memory(t)?.0);
        }
        let id = self.instances.len() as u32;
        for (i, code) in m.code.iter().enumerate() {
            let ty = inst.types[m.funcs[m.imported_funcs() + i] as usize];
            let body = Body::Wasm {
                inst: id,
                code: code.clone(),
            };
            inst.funcs.push(self.funcs.len() as u32);
            self.funcs.push(FuncData { ty, body });
        }
        let imported = inst.globals.len();
        for (&ty, &init) in m.globals[imported..].iter().zip(&m.global_init) {
            let v = self.constant(&inst, init);
            let hi = self.constant_high(&inst, init);
            inst.globals.push(self.globals.len() as u32);
            self.globals.push((ty, v, hi));
        }
        let inst = Rc::new(inst);
        self.instances.push(inst.clone());

        for (i, (_, seg)) in m.elems.iter().enumerate() {
            if let Some((t, offset)) = seg.active {
                let at = self.constant(&inst, offset) as u32 as usize;
                let values: Vec<u64> = seg.items.iter().map(|&c| self.constant(&inst, c)).collect();
                let table = &mut self.tables[inst.tables[t as usize] as usize];
                table
                    .items
                    .get_mut(at..)
                    .and_then(|s| s.get_mut(..values.len()))
                    .ok_or(Trap::TableOutOfBounds)?
                    .copy_from_slice(&values);
            }
            if seg.active.is_some() || seg.declared {
                inst.elem_dropped[i].set(true);
            }
        }
        for (i, seg) in m.data.iter().enumerate() {
            if let Some((mem, offset)) = seg.active {
                let at = self.constant(&inst, offset) as u32 as usize;
                let data = &self.memories[inst.memories[mem as usize] as usize].data;
                data.try_borrow_mut()
                    .map_err(|_| Trap::MemoryOutOfBounds)?
                    .get_mut(at..)
                    .and_then(|s| s.get_mut(..seg.items.len()))
                    .ok_or(Trap::MemoryOutOfBounds)?
                    .copy_from_slice(&seg.items);
                inst.data_dropped[i].set(true);
            }
        }
        if let Some(f) = m.start {
            self.call_with(Func(inst.funcs[f as usize]), &[], context)?;
        }
        Ok(Instance(id))
    }
}

fn high(v: Val) -> u64 {
    match v {
        Val::V128(v) => (v >> 64) as u64,
        _ => 0,
    }
}

pub(crate) fn grow_memory(
    data: &mut Vec<u8>,
    delta: u32,
    max: Option<u32>,
    limit: u32,
) -> Option<u32> {
    let old = (data.len() / PAGE) as u32;
    let new = old.checked_add(delta)?;
    if new > max.unwrap_or(65536).min(limit).min(65536) {
        return None;
    }
    let extra = (delta as usize).checked_mul(PAGE)?;
    // Amortised reservation first, so repeated small grows do not copy each time.
    if data.try_reserve(extra).is_err() {
        data.try_reserve_exact(extra).ok()?;
    }
    data.resize(data.len() + extra, 0);
    Some(old)
}
