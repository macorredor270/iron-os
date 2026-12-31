//! The property names the engine itself reads. Each is one text made once, so
//! that these reads go through the same cache as those of the program.

use crate::JsError;
use crate::units::Text;
use crate::value::{Slot, Value};
use crate::vm::{Engine, Unwind};
use alloc::vec::Vec;

macro_rules! known {
    ($($name:ident = $text:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub(crate) enum Known {
            $($name,)*
        }

        const TEXTS: &[&str] = &[$($text,)*];
    };
}

known! {
    Constructor = "constructor",
    Species = "@@species",
    Spreadable = "@@isConcatSpreadable",
    HasInstance = "@@hasInstance",
    Prototype = "prototype",
    Then = "then",
    Next = "next",
    Done = "done",
    Value = "value",
    Return = "return",
    Iterator = "@@iterator",
    ToPrimitive = "@@toPrimitive",
    ToStringTag = "@@toStringTag",
    ToJson = "toJSON",
    Length = "length",
    ToString = "toString",
    Flags = "flags",
    Source = "source",
    Match = "@@match",
    MatchAll = "@@matchAll",
    Replace = "@@replace",
    Search = "@@search",
    Split = "@@split",
    Exec = "exec",
    Index = "index",
    Input = "input",
    Groups = "groups",
    Undefined = "undefined",
    Object = "object",
    Boolean = "boolean",
    Number = "number",
    String = "string",
    Function = "function",
    Symbol = "symbol",
}

/// The texts of every [`Known`], in order.
pub(crate) fn texts() -> Vec<Text> {
    TEXTS.iter().map(|&text| Text::from(text)).collect()
}

impl Engine {
    /// `object[key]`, running its getter.
    pub(crate) fn get_known(&mut self, object: &Value, key: Known) -> Result<Value, Unwind> {
        let name = self.known[key as usize].clone();
        if let &Value::Object(id) = object {
            if key == Known::Prototype {
                self.ensure_prototype(id);
            }
            match self.heap_mut().fast_get(id, &name) {
                Some(Slot::Data(value)) => return Ok(value),
                Some(Slot::Accessor(None)) => return Ok(Value::Undefined),
                Some(Slot::Accessor(Some(getter))) => {
                    return self.call_value(getter, object.clone(), Vec::new());
                }
                None => {}
            }
        }
        self.get_property(object, &name)
    }

    /// [`Engine::get_known`] for built-ins.
    pub(crate) fn read_known(&mut self, object: &Value, key: Known) -> Result<Value, JsError> {
        self.get_known(object, key)
            .map_err(|unwind| self.js_error(unwind))
    }

    /// What a plain read of a built-in object finds, without running anything.
    pub(crate) fn known_slot(&mut self, id: crate::value::ObjId, key: Known) -> Option<Slot> {
        let name = self.known[key as usize].clone();
        self.heap_mut().fast_get(id, &name)
    }
}
