//! Binary format reader and module structure.

use crate::code::Code;
use crate::{Error, FuncType, ValType};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

pub(crate) const MAX_MODULE: usize = 64 << 20;
const MAX_ITEMS: usize = 100_000;
const MAX_ARITY: usize = 1000;
const MAX_LOCALS: u64 = 50_000;
const MAX_TOTAL_LOCALS: u64 = 10_000_000;
const MAX_TABLES: usize = 100;
pub(crate) const MAX_TABLE: u32 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub min: u32,
    pub max: Option<u32>,
}
/// Sizes in 64 KiB pages.
pub type MemoryType = Limits;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableType {
    pub elem: ValType,
    pub limits: Limits,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalType {
    pub ty: ValType,
    pub mutable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternType {
    Func(Rc<FuncType>),
    Table(TableType),
    Memory(MemoryType),
    Global(GlobalType),
}

#[derive(Clone, Debug)]
pub struct Import {
    pub module: String,
    pub name: String,
    pub ty: ExternType,
}
#[derive(Clone, Debug)]
pub struct Export {
    pub name: String,
    pub ty: ExternType,
    pub(crate) index: u32,
}

#[derive(Clone, Copy)]
pub(crate) enum Const {
    Bits(u64),
    V128(u128),
    Global(u32),
    Func(u32),
}
pub(crate) struct Segment<T> {
    /// Table or memory index and offset; `None` for passive segments.
    pub active: Option<(u32, Const)>,
    pub declared: bool,
    pub items: T,
}

/// A validated, compiled module. Cheap to clone and independent of any store.
#[derive(Clone)]
pub struct Module(pub(crate) Rc<Inner>);

#[derive(Default)]
pub(crate) struct Inner {
    /// Shared so that many imports of one large type stay small.
    pub types: Vec<Rc<FuncType>>,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
    /// Type index of every function, imported ones first.
    pub funcs: Vec<u32>,
    pub tables: Vec<TableType>,
    pub memories: Vec<MemoryType>,
    pub globals: Vec<GlobalType>,
    pub global_init: Vec<Const>,
    pub elems: Vec<(ValType, Segment<Vec<Const>>)>,
    pub data: Vec<Segment<Rc<[u8]>>>,
    pub data_count: Option<u32>,
    /// Functions that `ref.func` may name inside code.
    pub declared: Vec<bool>,
    pub code: Vec<Rc<Code>>,
    pub start: Option<u32>,
    pub customs: Vec<(String, Vec<u8>)>,
}

impl Inner {
    pub fn imported_funcs(&self) -> usize {
        self.funcs.len() - self.code.len()
    }
}

pub(crate) struct Reader<'a> {
    pub bytes: &'a [u8],
    pub pos: usize,
    /// Offset of `bytes` in the module, for error messages.
    pub base: usize,
}

pub(crate) type Result<T> = core::result::Result<T, Error>;

impl<'a> Reader<'a> {
    pub fn err<T>(&self, message: &'static str) -> Result<T> {
        Err(Error::Compile {
            message,
            offset: self.base + self.pos,
        })
    }
    pub fn done(&self) -> bool {
        self.pos >= self.bytes.len()
    }
    pub fn byte(&mut self) -> Result<u8> {
        let Some(&b) = self.bytes.get(self.pos) else {
            return self.err("unexpected end");
        };
        self.pos += 1;
        Ok(b)
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.bytes.len() - self.pos {
            return self.err("unexpected end");
        }
        let s = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }
    fn leb(&mut self, bits: u32, signed: bool) -> Result<u64> {
        let mut value = 0u64;
        let mut shift = 0;
        loop {
            let b = self.byte()?;
            value |= u64::from(b & 0x7f) << shift;
            if shift + 7 >= bits {
                // Last byte: the unused bits must be the sign extension.
                let used = bits - shift;
                let top = (b & 0x7f) >> (used - u32::from(signed));
                let ones = if signed { 0x7f >> (used - 1) } else { 0 };
                if b & 0x80 != 0 || (top != 0 && top != ones) {
                    return self.err("integer too large");
                }
            }
            shift += 7;
            if b & 0x80 == 0 {
                if signed && shift < 64 && b & 0x40 != 0 {
                    value |= !0 << shift;
                }
                return Ok(value);
            }
        }
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(self.leb(32, false)? as u32)
    }
    pub fn i32(&mut self) -> Result<i32> {
        Ok(self.leb(32, true)? as i32)
    }
    pub fn s33(&mut self) -> Result<i64> {
        Ok(self.leb(33, true)? as i64)
    }
    pub fn i64(&mut self) -> Result<i64> {
        Ok(self.leb(64, true)? as i64)
    }
    pub fn f32(&mut self) -> Result<u64> {
        let b = self.take(4)?;
        Ok(u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
    }
    pub fn f64(&mut self) -> Result<u64> {
        let lo = self.f32()?;
        Ok(lo | self.f32()? << 32)
    }
    pub fn v128(&mut self) -> Result<u128> {
        let lo = self.f64()?;
        Ok(u128::from(lo) | u128::from(self.f64()?) << 64)
    }
    /// A vector length. Every element takes at least one byte.
    pub fn count(&mut self) -> Result<usize> {
        let n = self.u32()? as usize;
        if n > MAX_ITEMS || n > self.bytes.len() - self.pos {
            return self.err("too many items");
        }
        Ok(n)
    }
    fn name(&mut self) -> Result<String> {
        let n = self.u32()? as usize;
        match core::str::from_utf8(self.take(n)?) {
            Ok(s) => Ok(s.into()),
            Err(_) => self.err("invalid UTF-8"),
        }
    }
    pub fn valtype(&mut self) -> Result<ValType> {
        Ok(match self.byte()? {
            0x7f => ValType::I32,
            0x7e => ValType::I64,
            0x7d => ValType::F32,
            0x7c => ValType::F64,
            0x7b => ValType::V128,
            0x70 => ValType::FuncRef,
            0x6f => ValType::ExternRef,
            _ => return self.err("unsupported value type"),
        })
    }
    pub fn reftype(&mut self) -> Result<ValType> {
        match self.valtype()? {
            t @ (ValType::FuncRef | ValType::ExternRef) => Ok(t),
            _ => self.err("reference type expected"),
        }
    }
    fn limits(&mut self, bound: u32) -> Result<Limits> {
        let flag = self.byte()?;
        if flag > 1 {
            return self.err("unsupported limits");
        }
        let min = self.u32()?;
        let max = if flag == 1 { Some(self.u32()?) } else { None };
        if min > bound || max.is_some_and(|m| m > bound || m < min) {
            return self.err("invalid limits");
        }
        Ok(Limits { min, max })
    }
    fn table_type(&mut self) -> Result<TableType> {
        let elem = self.reftype()?;
        let limits = self.limits(u32::MAX)?;
        Ok(TableType { elem, limits })
    }
    fn global_type(&mut self) -> Result<GlobalType> {
        let ty = self.valtype()?;
        match self.byte()? {
            m @ (0 | 1) => Ok(GlobalType {
                ty,
                mutable: m == 1,
            }),
            _ => self.err("invalid mutability"),
        }
    }
    /// A constant expression of type `want`.
    fn const_expr(&mut self, m: &mut Inner, want: ValType) -> Result<Const> {
        let (value, ty) = match self.byte()? {
            0x41 => (Const::Bits(u64::from(self.i32()? as u32)), ValType::I32),
            0x42 => (Const::Bits(self.i64()? as u64), ValType::I64),
            0x43 => (Const::Bits(self.f32()?), ValType::F32),
            0x44 => (Const::Bits(self.f64()?), ValType::F64),
            0xfd => {
                if self.u32()? != 12 {
                    return self.err("constant expression required");
                }
                (Const::V128(self.v128()?), ValType::V128)
            }
            0xd0 => (Const::Bits(0), self.reftype()?),
            0xd2 => {
                let f = self.u32()?;
                self.declare(m, f)?;
                (Const::Func(f), ValType::FuncRef)
            }
            0x23 => {
                let g = self.u32()?;
                let imported = m.globals.len() - m.global_init.len();
                match m.globals.get(g as usize) {
                    Some(t) if (g as usize) < imported && !t.mutable => (Const::Global(g), t.ty),
                    _ => return self.err("invalid global in constant expression"),
                }
            }
            _ => return self.err("constant expression required"),
        };
        if ty != want || self.byte()? != 0x0b {
            return self.err("type mismatch in constant expression");
        }
        Ok(value)
    }
    fn declare(&self, m: &mut Inner, f: u32) -> Result<()> {
        if f as usize >= m.funcs.len() {
            return self.err("unknown function");
        }
        m.declared.resize(m.funcs.len(), false);
        m.declared[f as usize] = true;
        Ok(())
    }
}

impl Module {
    pub fn imports(&self) -> &[Import] {
        &self.0.imports
    }
    pub fn exports(&self) -> &[Export] {
        &self.0.exports
    }
    /// Contents of the custom sections with this name.
    pub fn custom_sections<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a [u8]> {
        self.0
            .customs
            .iter()
            .filter(move |c| c.0 == name)
            .map(|c| &c.1[..])
    }

    /// Decodes, validates and compiles a binary module.
    pub fn parse(bytes: &[u8]) -> Result<Module> {
        let mut r = Reader {
            bytes,
            pos: 0,
            base: 0,
        };
        if bytes.len() > MAX_MODULE {
            return r.err("module too large");
        }
        if r.take(8)? != b"\0asm\x01\0\0\0" {
            return r.err("bad magic or version");
        }
        let mut m = Inner::default();
        let mut last = 0;
        let mut defined = 0;
        let mut bodies = false;
        while !r.done() {
            let id = r.byte()?;
            let size = r.u32()? as usize;
            let base = r.pos;
            let mut s = Reader {
                bytes: r.take(size)?,
                pos: 0,
                base,
            };
            if id == 0 {
                let name = s.name()?;
                m.customs.push((name, s.bytes[s.pos..].to_vec()));
                continue;
            }
            // DataCount (12) sits between Element (9) and Code (10).
            let order = match id {
                1..=9 => id * 2,
                12 => 19,
                10 | 11 => id * 2,
                _ => return s.err("unknown section"),
            };
            if order <= last {
                return s.err("section out of order");
            }
            last = order;
            match id {
                1 => {
                    for _ in 0..s.count()? {
                        if s.byte()? != 0x60 {
                            return s.err("function type expected");
                        }
                        let mut list = || -> Result<Vec<ValType>> {
                            let n = s.count()?;
                            if n > MAX_ARITY {
                                return s.err("too many parameters or results");
                            }
                            (0..n).map(|_| s.valtype()).collect()
                        };
                        let params = list()?;
                        let results = list()?;
                        m.types.push(Rc::new(FuncType { params, results }));
                    }
                }
                2 => {
                    for _ in 0..s.count()? {
                        let module = s.name()?;
                        let name = s.name()?;
                        let ty = match s.byte()? {
                            0 => {
                                let t = s.u32()?;
                                let Some(f) = m.types.get(t as usize) else {
                                    return s.err("unknown type");
                                };
                                m.funcs.push(t);
                                ExternType::Func(f.clone())
                            }
                            1 => {
                                let t = s.table_type()?;
                                m.tables.push(t);
                                ExternType::Table(t)
                            }
                            2 => {
                                let t = s.limits(65536)?;
                                m.memories.push(t);
                                ExternType::Memory(t)
                            }
                            3 => {
                                let t = s.global_type()?;
                                m.globals.push(t);
                                ExternType::Global(t)
                            }
                            _ => return s.err("unknown import kind"),
                        };
                        m.imports.push(Import { module, name, ty });
                    }
                }
                3 => {
                    defined = s.count()?;
                    for _ in 0..defined {
                        let t = s.u32()?;
                        if t as usize >= m.types.len() {
                            return s.err("unknown type");
                        }
                        m.funcs.push(t);
                    }
                }
                4 => {
                    for _ in 0..s.count()? {
                        let t = s.table_type()?;
                        m.tables.push(t);
                    }
                }
                5 => {
                    for _ in 0..s.count()? {
                        let t = s.limits(65536)?;
                        m.memories.push(t);
                    }
                }
                6 => {
                    for _ in 0..s.count()? {
                        let t = s.global_type()?;
                        let init = s.const_expr(&mut m, t.ty)?;
                        m.globals.push(t);
                        m.global_init.push(init);
                    }
                }
                7 => {
                    let mut names = alloc::collections::BTreeSet::new();
                    for _ in 0..s.count()? {
                        let name = s.name()?;
                        let kind = s.byte()?;
                        let index = s.u32()?;
                        let i = index as usize;
                        let ty = match kind {
                            0 => m
                                .funcs
                                .get(i)
                                .map(|&t| ExternType::Func(m.types[t as usize].clone())),
                            1 => m.tables.get(i).map(|&t| ExternType::Table(t)),
                            2 => m.memories.get(i).map(|&t| ExternType::Memory(t)),
                            3 => m.globals.get(i).map(|&t| ExternType::Global(t)),
                            _ => None,
                        };
                        let Some(ty) = ty else {
                            return s.err("unknown export");
                        };
                        if kind == 0 {
                            s.declare(&mut m, index)?;
                        }
                        if !names.insert(name.clone()) {
                            return s.err("duplicate export name");
                        }
                        m.exports.push(Export { name, ty, index });
                    }
                }
                8 => {
                    let f = s.u32()?;
                    let ok = m.funcs.get(f as usize).is_some_and(|&t| {
                        let t = &m.types[t as usize];
                        t.params.is_empty() && t.results.is_empty()
                    });
                    if !ok {
                        return s.err("invalid start function");
                    }
                    m.start = Some(f);
                }
                9 => {
                    for _ in 0..s.count()? {
                        let flags = s.u32()?;
                        if flags > 7 {
                            return s.err("invalid element segment");
                        }
                        let active = if flags & 1 == 0 {
                            let table = if flags & 2 != 0 { s.u32()? } else { 0 };
                            Some((table, s.const_expr(&mut m, ValType::I32)?))
                        } else {
                            None
                        };
                        let exprs = flags & 4 != 0;
                        let mut ty = ValType::FuncRef;
                        if flags & 3 != 0 {
                            if exprs {
                                ty = s.reftype()?;
                            } else if s.byte()? != 0 {
                                return s.err("invalid element kind");
                            }
                        }
                        if let Some((t, _)) = active
                            && m.tables.get(t as usize).is_none_or(|t| t.elem != ty)
                        {
                            return s.err("unknown table or type mismatch");
                        }
                        let n = s.count()?;
                        let mut items = Vec::with_capacity(n);
                        for _ in 0..n {
                            items.push(if exprs {
                                s.const_expr(&mut m, ty)?
                            } else {
                                let f = s.u32()?;
                                s.declare(&mut m, f)?;
                                Const::Func(f)
                            });
                        }
                        let declared = flags & 3 == 3;
                        m.elems.push((
                            ty,
                            Segment {
                                active,
                                declared,
                                items,
                            },
                        ));
                    }
                }
                12 => m.data_count = Some(s.u32()?),
                10 => {
                    if s.count()? != defined {
                        return s.err("function and code section lengths differ");
                    }
                    bodies = true;
                    let first = m.funcs.len() - defined;
                    m.declared.resize(m.funcs.len(), false);
                    let mut all_locals = 0;
                    for i in 0..defined {
                        let size = s.u32()? as usize;
                        let base = s.base + s.pos;
                        let mut b = Reader {
                            bytes: s.take(size)?,
                            pos: 0,
                            base,
                        };
                        let ty = m.funcs[first + i];
                        let mut locals = m.types[ty as usize].params.clone();
                        let mut total = locals.len() as u64;
                        for _ in 0..b.count()? {
                            let n = b.u32()?;
                            total += u64::from(n);
                            if total > MAX_LOCALS {
                                return b.err("too many locals");
                            }
                            let t = b.valtype()?;
                            locals.resize(total as usize, t);
                        }
                        all_locals += total;
                        if all_locals > MAX_TOTAL_LOCALS {
                            return b.err("too many locals in the module");
                        }
                        let code = crate::compile::function(&m, ty, locals, &mut b)?;
                        m.code.push(Rc::new(code));
                    }
                }
                _ => {
                    for _ in 0..s.count()? {
                        let flags = s.u32()?;
                        let active = match flags {
                            0 | 2 => {
                                let mem = if flags == 2 { s.u32()? } else { 0 };
                                if mem as usize >= m.memories.len() {
                                    return s.err("unknown memory");
                                }
                                Some((mem, s.const_expr(&mut m, ValType::I32)?))
                            }
                            1 => None,
                            _ => return s.err("invalid data segment"),
                        };
                        let n = s.u32()? as usize;
                        let items = s.take(n)?.into();
                        m.data.push(Segment {
                            active,
                            declared: false,
                            items,
                        });
                    }
                }
            }
            if !s.done() {
                return s.err("section size mismatch");
            }
        }
        if m.tables.len() > MAX_TABLES {
            return r.err("too many tables");
        }
        if m.memories.len() > 1 {
            return r.err("multiple memories");
        }
        if defined != 0 && !bodies {
            return r.err("missing code section");
        }
        if m.data_count.is_some_and(|n| n as usize != m.data.len()) {
            return r.err("data count mismatch");
        }
        Ok(Module(Rc::new(m)))
    }
}
