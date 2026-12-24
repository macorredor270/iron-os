//! IRON Browser's WebAssembly engine: decoder, validator and interpreter.
//!
//! Core specification: MVP, sign extension, non-trapping float conversion,
//! multi-value, bulk memory, reference types and mutable globals. fixed-width SIMD. **Threads, exceptions, GC, tail calls, relaxed SIMD and
//! memory64 are not implemented** and such modules fail to validate.
//!
//! [`Module::parse`] validates once and compiles to register code with
//! resolved branch targets; [`Store`] owns everything that has identity at run
//! time (functions, memories, tables, globals, instances) and hands out small
//! `Copy` handles. Execution never recurses on the native stack, except when a
//! host function calls back into the store, which is bounded by
//! [`Limits::reentry`].
//!
//! # Binding to the JavaScript API
//!
//! | JavaScript | this crate |
//! |---|---|
//! | `WebAssembly.validate(bytes)` | `Module::parse(bytes).is_ok()` |
//! | `new WebAssembly.Module(bytes)` | [`Module::parse`]; `Error::Compile` is `CompileError` |
//! | `Module.imports/exports/customSections` | [`Module::imports`], [`Module::exports`], [`Module::custom_sections`] |
//! | `new WebAssembly.Instance(m, imports)` | resolve each [`Module::imports`] entry to an [`Extern`], then [`Store::instantiate`]; `Error::Link` is `LinkError` |
//! | `WebAssembly.instantiate(bytes, imports)` | `parse` then `instantiate`, wrapped in a promise |
//! | a JS function as import | [`Store::func`]; throw by returning [`HostError`] holding the JS value |
//! | calling an exported function | [`Store::call`] |
//! | `new WebAssembly.Memory` / `.grow` / `.buffer` | [`Store::memory`] / [`Store::memory_grow`] / [`Store::memory_data`] |
//! | `new WebAssembly.Table` / `get`/`set`/`grow` | [`Store::table`] / [`Store::table_get`] / [`Store::table_set`] / [`Store::table_grow`] |
//! | `new WebAssembly.Global` / `.value` | [`Store::global`] / [`Store::global_get`] / [`Store::global_set`] |
//! | `RuntimeError` | `Error::Trap`, message from `Display`. [`Trap::StackExhausted`] is a `RangeError` in other browsers |
//!
//! A memory's bytes are an `Rc<RefCell<Vec<u8>>>`, the same type as iron-js
//! `ArrayBuffer` storage, so `.buffer` can share it without copying. Do not
//! hold a borrow while calling into the store. After a grow (by either side,
//! detectable through the length) the binding must detach the old buffer object.
//! `externref` is an opaque `u32` chosen by the embedder; the binding keeps the
//! map from number to JS value, and the engine never frees them. Arithmetic
//! never needs `BigInt` except `i64` values, which arrive as [`Val::I64`].
//! A store only grows: drop it to reclaim its instances.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod code;
mod compile;
mod decode;
mod exec;
mod float;
mod runtime;
mod simd;

pub use decode::{
    Export, ExternType, GlobalType, Import, Limits as SizeLimits, MemoryType, Module, TableType,
};
pub use runtime::{Extern, Func, Global, HostFn, Instance, Limits, Memory, Store, Table};

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;
use core::fmt;

/// Bytes in one memory page.
pub const PAGE: usize = 65536;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
    FuncRef,
    ExternRef,
    V128,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FuncType {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Val {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    FuncRef(Option<Func>),
    ExternRef(Option<u32>),
    /// Only globals can hand one to the embedder.
    V128(u128),
}

impl Val {
    pub fn ty(&self) -> ValType {
        match self {
            Val::I32(_) => ValType::I32,
            Val::I64(_) => ValType::I64,
            Val::F32(_) => ValType::F32,
            Val::F64(_) => ValType::F64,
            Val::FuncRef(_) => ValType::FuncRef,
            Val::ExternRef(_) => ValType::ExternRef,
            Val::V128(_) => ValType::V128,
        }
    }

    // A slot of zero is the default of every type, null references included.
    pub(crate) fn bits(self) -> u64 {
        match self {
            Val::I32(v) => u64::from(v as u32),
            Val::I64(v) => v as u64,
            Val::F32(v) => u64::from(v.to_bits()),
            Val::F64(v) => v.to_bits(),
            Val::FuncRef(f) => f.map_or(0, |f| u64::from(f.0) + 1),
            Val::ExternRef(r) => r.map_or(0, |r| u64::from(r) + 1),
            Val::V128(v) => v as u64,
        }
    }

    pub(crate) fn from_bits(ty: ValType, v: u64) -> Val {
        let r = v.checked_sub(1).map(|i| i as u32);
        match ty {
            ValType::I32 => Val::I32(v as i32),
            ValType::I64 => Val::I64(v as i64),
            ValType::F32 => Val::F32(f32::from_bits(v as u32)),
            ValType::F64 => Val::F64(f64::from_bits(v)),
            ValType::FuncRef => Val::FuncRef(r.map(Func)),
            ValType::ExternRef => Val::ExternRef(r),
            ValType::V128 => Val::V128(v.into()),
        }
    }
}

/// An error raised by a host function, carried unchanged to the caller.
pub struct HostError(pub Box<dyn Any>);

impl fmt::Debug for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HostError")
    }
}

#[derive(Debug)]
pub enum Trap {
    Unreachable,
    MemoryOutOfBounds,
    TableOutOfBounds,
    UninitializedElement,
    SignatureMismatch,
    DivideByZero,
    IntegerOverflow,
    InvalidConversion,
    StackExhausted,
    /// The fuel ran out or the interrupt hook asked to stop.
    Interrupted,
    /// A `v128` cannot pass between wasm and the embedder.
    VectorBoundary,
    Host(HostError),
}

impl fmt::Display for Trap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Trap::Unreachable => "unreachable",
            Trap::MemoryOutOfBounds => "memory access out of bounds",
            Trap::TableOutOfBounds => "table index is out of bounds",
            Trap::UninitializedElement => "uninitialized table element",
            Trap::SignatureMismatch => "indirect call signature mismatch",
            Trap::DivideByZero => "integer divide by zero",
            Trap::IntegerOverflow => "integer overflow",
            Trap::InvalidConversion => "invalid conversion to integer",
            Trap::StackExhausted => "call stack exhausted",
            Trap::Interrupted => "execution interrupted",
            Trap::VectorBoundary => "v128 cannot cross the host boundary",
            Trap::Host(_) => "host function failed",
        })
    }
}

#[derive(Debug)]
pub enum Error {
    /// Malformed or invalid module, with the byte offset where it was found.
    Compile {
        message: &'static str,
        offset: usize,
    },
    /// Imports do not match, or a limit of the store was exceeded.
    Link(String),
    Trap(Trap),
}

impl From<Trap> for Error {
    fn from(t: Trap) -> Error {
        Error::Trap(t)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Compile { message, offset } => write!(f, "{message} at offset {offset}"),
            Error::Link(m) => f.write_str(m),
            Error::Trap(t) => t.fmt(f),
        }
    }
}
