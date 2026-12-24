//! A software WebGL 1: a GLSL ES 1.00 compiler, a register machine that runs
//! shaders eight lanes at a time, and a tiled rasteriser. Hostile input gets
//! a GL error or a lost frame, never a panic or unbounded memory.
#![no_std]
#![forbid(unsafe_code)]
// `!(x > 0.0)` is how NaN takes the safe branch, and lanes and components are
// walked by index across several arrays at once.
#![allow(clippy::neg_cmp_op_on_partial_ord, clippy::needless_range_loop)]

extern crate alloc;

mod compile;
mod gl;
mod math;
mod parse;
mod pp;
mod raster;
mod texture;
mod vm;

pub use compile::{Base, Shader, Type, Var};
pub use gl::{
    Attributes, Context, INVALID_ENUM, INVALID_OPERATION, INVALID_VALUE, Kind, MAX_SIZE,
    OUT_OF_MEMORY,
};
pub use texture::{pack, pixel_size};
pub use vm::{LANES, NoTextures, Reg, Stack, Textures, run};

use alloc::string::String;

/// Compiles GLSL ES 1.00; the error is the info log. `derivatives` is whether
/// `OES_standard_derivatives` is enabled.
pub fn compile_shader(source: &str, fragment: bool, derivatives: bool) -> Result<Shader, String> {
    let (tokens, enabled) = pp::preprocess(source, derivatives)?;
    compile::compile(&parse::parse(tokens)?, fragment, enabled)
}
