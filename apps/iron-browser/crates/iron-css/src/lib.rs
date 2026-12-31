//! IRON Browser CSS: style sheet parser, selectors, cascade and computed
//! styles. `#![no_std]` + `alloc`; lengths are integers, so that layout is
//! bit-identical on every architecture.
//!
//! - [`parse_stylesheet`] reads nested rules, `@media`, `@container`,
//!   `@supports`, `@layer`, `@scope`, `@keyframes` and `@property`;
//! - [`cascade`] gives every element its [`ComputedStyle`], with custom
//!   properties, `calc()` and every colour space worked out;
//! - [`animate`] and [`transition`] move a style along in time.
//!
//! Each `shortcut:` comment marks what is simplified and why.

#![no_std]

extern crate alloc;

mod animation;
mod apply;
mod background;
mod cascade;
mod color;
mod counters;
mod effects;
pub use effects::{Blend, ClipPath, Effects, Filter, parse_filters};
mod grid;
mod hints;
mod links;
mod media;
mod mix;
mod restyle;
mod selector;
mod sheet;
mod style;
mod syntax;
#[cfg(test)]
mod tests;
mod values;
mod vars;

pub use animation::{Easing, Keyframes, Resolve, Timing, animate, needs_layout, transition};
pub use background::{BackgroundImage, BackgroundLayer, BackgroundSize, Gradient, Layers, Shape};
pub use cascade::{
    ADOPTS, RuleCache, StyleMap, cascade, cascade_after, cascade_cached, cascade_of, cascade_sized,
    cascade_with, collect_author_css,
};
pub use color::{Color, parse_color};
pub use grid::{MAX_AREA_NAMES, MAX_AREAS, MAX_TRACKS};
pub use links::{Import, relocate};
pub use media::{Condition, Environment, parse_media_list};
pub use selector::{Selector, parse_selector, parse_selector_list};
pub use sheet::{
    Declaration, FontFace, MAX_RULES, MAX_SHEET, PageSheets, Rule, SheetChange, Stylesheet,
    parse_declarations, parse_stylesheet, supports, supports_declaration,
};
pub use style::*;
pub use values::{Length, parse_number};

/// What elements look like before any author style.
pub const USER_AGENT_CSS: &str = include_str!("user_agent.css");
