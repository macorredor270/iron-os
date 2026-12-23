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

pub mod ast;
pub mod bigint;
pub mod bytecode;
pub mod compiler;
pub mod lexer;
pub mod math;
pub mod parser;
mod proxy;
pub mod regex;
pub mod stdlib;
pub mod typed;
pub mod value;
pub mod vm;

use alloc::string::String;

/// Error produced by any stage of the engine.
///
/// `line` and `column` are 1-based and point at the source text that caused
/// the error. The engine never panics on bad input: every failure is one of
/// these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsError {
    pub message: String,
    pub line: u32,
    pub column: u32,
}

impl JsError {
    pub fn new(message: impl Into<String>, line: u32, column: u32) -> JsError {
        JsError {
            message: message.into(),
            line,
            column,
        }
    }
}

impl core::fmt::Display for JsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "SyntaxError: {} ({}:{})",
            self.message, self.line, self.column
        )
    }
}
pub use value::{Attr, Heap, Object, PlainObject, Value};
pub use vm::{Engine, Limits, NativeFn};
