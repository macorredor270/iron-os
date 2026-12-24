//! `Temporal`, ISO 8601 calendar only.

use crate::value::Value;
use crate::vm::Engine;

/// The instant a Temporal value stands for, in milliseconds.
pub(crate) fn epoch_ms(_: &Engine, _: &Value) -> Option<f64> {
    None
}
