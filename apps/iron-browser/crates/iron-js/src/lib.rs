//! IRON Browser JavaScript engine (plan phase B4), written from scratch:
//! `#![no_std]` + `alloc`, no third-party code, no code adapted from other
//! engines.
//!
//! Work is closed level by level (see `COORDINACION.md`, section 1). Level 1
//! is the tokenizer in [`lexer`]; the parser, the bytecode compiler, the stack
//! virtual machine, the object model and the standard library come after it.

#![no_std]

extern crate alloc;

#[cfg(test)]
extern crate std;

mod array;
pub mod ast;
mod atomics;
pub mod bigint;
mod builtin;
pub mod bytecode;
mod calls;
mod collections;
pub mod compiler;
mod date;
mod intl;
mod jit;
mod json;
pub mod known;
mod lexer;
pub mod math;
pub mod module;
pub mod names;
mod number;
mod object;
pub mod parser;
mod proxy;
pub mod regex;
mod regex_data;
mod slots;
pub mod stdlib;
mod strings;
mod table;
mod temporal;
pub mod typed;
pub mod units;
pub mod value;
pub mod vm;
mod wasm;
pub mod zone;

use alloc::string::String;

/// Error produced by any stage of the engine.
///
/// `line` and `column` are 1-based and point at the source text that caused
/// the error. The engine never panics on bad input: every failure is one of
/// these.
#[derive(Clone, Debug, PartialEq)]
pub struct JsError {
    pub message: String,
    pub line: u32,
    pub column: u32,
    /// What a script threw, when that is where this comes from.
    pub thrown: Option<value::Value>,
}

impl JsError {
    pub fn new(message: impl Into<String>, line: u32, column: u32) -> JsError {
        JsError {
            message: message.into(),
            line,
            column,
            thrown: None,
        }
    }
}

impl core::fmt::Display for JsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // A runtime error says its own name.
        let named = self
            .message
            .split_once(": ")
            .is_some_and(|(name, _)| name.ends_with("Error") && !name.contains(' '));
        let kind = if named { "" } else { "SyntaxError: " };
        write!(f, "{kind}{} ({}:{})", self.message, self.line, self.column)
    }
}
pub use value::{Attr, Heap, Object, PlainObject, Value};
pub use vm::{Engine, Limits, NativeFn};

/// The default [`Limits::stack_bytes`]: IRON OS gives a program 1 MiB, and the
/// rest of it is the host's.
pub(crate) const MAX_NEST_BYTES: usize = 768 * 1024;
/// Operators and member accesses in a row: they cost the parser no stack, but
/// make a tree that deep, which is walked and dropped by recursion.
pub(crate) const MAX_CHAIN: usize = 5000;
/// Stack one link of such a chain takes when its tree is walked or dropped.
const LINK_BYTES: usize = if cfg!(debug_assertions) { 512 } else { 128 };
pub(crate) const TOO_DEEP: &str = "SyntaxError: code is nested too deeply";

/// The lowest address the stack may reach, `bytes` below here.
pub(crate) fn stack_floor(bytes: usize) -> usize {
    stack_mark().saturating_sub(bytes)
}

/// Whether a chain of `links` can be walked without going below `floor`.
pub(crate) fn chain_fits(links: usize, floor: usize) -> bool {
    links <= MAX_CHAIN && stack_mark().saturating_sub(links * LINK_BYTES) >= floor
}

/// Roughly where the stack is now.
#[inline(never)]
pub(crate) fn stack_mark() -> usize {
    let here = 0u8;
    core::ptr::from_ref(core::hint::black_box(&here)) as usize
}
