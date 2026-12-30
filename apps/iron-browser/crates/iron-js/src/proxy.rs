//! The object internal methods, `Proxy` (every trap, with the usual
//! invariants) and `Reflect`.

use alloc::string::String;
use alloc::vec::Vec;

use crate::JsError;
use crate::value::{Attr, Heap, ObjId, Object, Proto, Value};
use crate::vm::{Engine, NativeFn, Unwind, type_error};

/// Longest chain of proxies of proxies, so forwarding cannot exhaust the stack.
const MAX_DEPTH: u8 = 32;

type Res<T> = Result<T, Unwind>;

#[derive(Default)]
pub(crate) struct Desc {
    value: Option<Value>,
    pub(crate) get: Option<Value>,
    pub(crate) set: Option<Value>,
    pub(crate) writable: Option<bool>,
    pub(crate) enumerable: Option<bool>,
    pub(crate) configurable: Option<bool>,
}

/// The descriptor that an object literal without getters describes: what nearly
/// every definition is given.
fn plain_desc(heap: &Heap, object: ObjId) -> Option<Desc> {
    let mut desc = Desc::default();
    for (name, value, _) in heap.literal(object)? {
        if matches!(value, Value::Tdz) {
            return None;
        }
        let value = value.clone();
        match &**name {
            "value" => desc.value = Some(value),
            "get" => desc.get = Some(value),
            "set" => desc.set = Some(value),
            "writable" => desc.writable = Some(value.truthy()),
            "enumerable" => desc.enumerable = Some(value.truthy()),
            "configurable" => desc.configurable = Some(value.truthy()),
            _ => {}
        }
    }
    // The rest may come from a prototype.
    let all = desc.get.is_some() || desc.set.is_some();
    let all = all != (desc.value.is_some() || desc.writable.is_some());
    let inherited = |name: &str| heap.own(Proto::Object.id(), name).is_some();
    let names = [
        "value",
        "get",
        "set",
        "writable",
        "enumerable",
        "configurable",
    ];
    (all && !names.into_iter().any(inherited)).then_some(desc)
}

fn broken(trap: &str) -> Unwind {
    type_error(&alloc::format!("proxy `{trap}` broke an invariant"))
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.to_bits() == b.to_bits(),
        _ => a == b,
    }
}

impl Engine {
    pub(crate) fn proxy(&self, id: ObjId) -> Option<(ObjId, Option<ObjId>)> {
        match self.heap().get(id) {
            Some(Object::Proxy {
                target, handler, ..
            }) => Some((*target, *handler)),
            _ => None,
        }
    }

    /// The target, the handler and its trap, when the handler has one.
    fn trap(&mut self, id: ObjId, name: &str) -> Res<Option<(ObjId, Value, Option<Value>)>> {
        let Some((target, handler)) = self.proxy(id) else {
            return Ok(None);
        };
        let Some(handler) = handler else {
            return Err(type_error("the proxy was revoked"));
        };
        let handler = Value::Object(handler);
        let trap = self.get_property(&handler, name)?;
        let trap = (!trap.is_nullish()).then_some(trap);
        Ok(Some((target, handler, trap)))
    }

    fn ensure_own_prototype(&mut self, id: ObjId, key: &str) {
        if key == "prototype" {
            self.ensure_prototype(id);
        }
    }

    /// A property name as the page sees it: text, or its symbol.
    pub(crate) fn key_value(&mut self, key: &str) -> Value {
        if !key.starts_with("@@") {
            return Value::str(key);
        }
        let is = |id: ObjId, heap: &Heap| matches!(heap.peek(id), Some(Object::Symbol { key: own, .. }) if **own == *key);
        // A collected symbol's slot may hold something else by now: check.
        if let Some(&id) = self.heap().symbols.get(key)
            && is(id, self.heap())
        {
            return Value::Object(id);
        }
        let count = self.heap().len() as ObjId;
        let id = (0..count).find(|&id| is(id, self.heap()));
        let id = id.unwrap_or_else(|| {
            let (key, description) = (key.into(), Some(String::new()));
            self.heap_mut().alloc(Object::Symbol { key, description })
        });
        self.heap_mut().symbols.insert(key.into(), id);
        Value::Object(id)
    }

    /// Defines a plain value on a proxy, as an assignment through it does.
    pub(crate) fn define_value(&mut self, id: ObjId, key: &str, value: Value) -> Res<bool> {
        let mut fields = alloc::vec![("value", value)];
        if self.own_descriptor(id, key)?.is_none() {
            let on = Value::Bool(true);
            fields.extend([
                ("writable", on.clone()),
                ("enumerable", on.clone()),
                ("configurable", on),
            ]);
        }
        let descriptor = self.object(&fields);
        match descriptor {
            Value::Object(descriptor) => self.define(id, key, descriptor),
            _ => Ok(false),
        }
    }

    pub(crate) fn own_descriptor(&mut self, id: ObjId, key: &str) -> Res<Option<Desc>> {
        if let Err(error) = crate::builtin::materialize(self, id, key) {
            return Err(error.into());
        }
        let Some((target, handler, trap)) = self.trap(id, "getOwnPropertyDescriptor")? else {
            self.ensure_own_prototype(id, key);
            let Some(attr) = self.heap().attributes(id, key) else {
                return Ok(None);
            };
            let (get, set) = (self.heap().getter(id, key), self.heap().setter(id, key));
            let mut desc = Desc {
                enumerable: Some(attr.enumerable),
                configurable: Some(attr.configurable),
                ..Desc::default()
            };
            if self.heap().is_accessor(id, key) {
                desc.get = Some(get.unwrap_or(Value::Undefined));
                desc.set = Some(set.unwrap_or(Value::Undefined));
            } else {
                desc.value = Some(self.heap().get_property(id, key));
                desc.writable = Some(attr.writable);
            }
            return Ok(Some(desc));
        };
        let Some(trap) = trap else {
            return self.own_descriptor(target, key);
        };
        let args = alloc::vec![Value::Object(target), self.key_value(key)];
        let result = self.call_value(trap, handler, args)?;
        let found = match result {
            Value::Undefined => None,
            Value::Object(object) => Some(self.read_desc(object)?),
            _ => return Err(broken("getOwnPropertyDescriptor")),
        };
        let real = self.own_descriptor(target, key)?;
        let fixed = real.as_ref().is_some_and(|d| d.configurable == Some(false));
        let bad = match &found {
            None => fixed || (real.is_some() && !self.extensible(target)?),
            Some(found) => {
                (real.is_none() && !self.extensible(target)?)
                    || (found.configurable != Some(true) && !fixed)
            }
        };
        if bad {
            return Err(broken("getOwnPropertyDescriptor"));
        }
        Ok(found)
    }

    fn read_desc(&mut self, object: ObjId) -> Res<Desc> {
        if let Some(desc) = plain_desc(self.heap(), object) {
            return Ok(desc);
        }
        let value = Value::Object(object);
        let field = |engine: &mut Engine, name: &str| -> Res<Option<Value>> {
            if engine.has(object, name)? {
                engine.get_property(&value, name).map(Some)
            } else {
                Ok(None)
            }
        };
        let desc = Desc {
            value: field(self, "value")?,
            get: field(self, "get")?,
            set: field(self, "set")?,
            writable: field(self, "writable")?.map(|v| v.truthy()),
            enumerable: field(self, "enumerable")?.map(|v| v.truthy()),
            configurable: field(self, "configurable")?.map(|v| v.truthy()),
        };
        if (desc.get.is_some() || desc.set.is_some())
            && (desc.value.is_some() || desc.writable.is_some())
        {
            return Err(type_error(
                "a property cannot have both accessors and a value",
            ));
        }
        Ok(desc)
    }

    fn desc_object(&mut self, desc: Desc) -> Value {
        let object = self.create_object();
        let flags = [
            ("writable", desc.writable),
            ("enumerable", desc.enumerable),
            ("configurable", desc.configurable),
        ];
        for (name, value) in [("value", desc.value), ("get", desc.get), ("set", desc.set)] {
            if let Some(value) = value {
                self.set_property_value(&object, name, value);
            }
        }
        for (name, flag) in flags {
            if let Some(flag) = flag {
                self.set_property_value(&object, name, Value::Bool(flag));
            }
        }
        object
    }

    pub(crate) fn define(&mut self, id: ObjId, key: &str, attributes: ObjId) -> Res<bool> {
        if let Err(error) = crate::builtin::materialize(self, id, key) {
            return Err(error.into());
        }
        let mut desc = self.read_desc(attributes)?;
        let Some((target, handler, trap)) = self.trap(id, "defineProperty")? else {
            self.ensure_own_prototype(id, key);
            // ArraySetLength: the new length is converted twice, before any refusal.
            let array = self.heap().is_array(id);
            let mut requested = None;
            if array
                && key == "length"
                && let Some(value) = &desc.value
            {
                let first = self.number_of(value)?;
                let length = self.number_of(value)?;
                if first != length || !(0.0..=4294967295.0).contains(&length) || length % 1.0 != 0.0
                {
                    return Err(
                        crate::JsError::new("RangeError: Invalid array length", 0, 0).into(),
                    );
                }
                desc.value = Some(Value::Number(length));
                requested = Some(length);
            }
            let plain = desc.get.is_none()
                && desc.set.is_none()
                && ![desc.configurable, desc.enumerable, desc.writable].contains(&Some(false));
            match crate::typed::define_element(self, id, key, plain, desc.value.as_ref()) {
                Ok(Some(done)) => return Ok(done),
                Ok(None) => {}
                Err(error) => return Err(error.into()),
            }
            let mapped_idx =
                crate::value::array_index(key).filter(|&i| self.heap().mapped_get(id, i).is_some());
            if let Some(idx) = mapped_idx {
                self.heap_mut().mapped_sync_slot(id, key, idx);
            }
            let current = self.heap().attributes(id, key);
            let exists = current.is_some();
            let was_accessor = self.heap().is_accessor(id, key);
            // An accessor that stays the same is no redefinition.
            let (same_get, same_set) = match current {
                Some(attr) if !attr.configurable && was_accessor => {
                    let found = self.own_descriptor(id, key)?;
                    let same_as = |new: &Option<Value>, old: Option<&Value>| {
                        new.is_some() && new.as_ref() == old
                    };
                    (
                        same_as(&desc.get, found.as_ref().and_then(|f| f.get.as_ref())),
                        same_as(&desc.set, found.as_ref().and_then(|f| f.set.as_ref())),
                    )
                }
                _ => (false, false),
            };
            let past_fixed_length = array
                && crate::value::array_index(key).is_some_and(|index| {
                    self.heap()
                        .attributes(id, "length")
                        .is_some_and(|attr| !attr.writable)
                        && matches!(self.heap().get_property(id, "length"),
                            Value::Number(length) if index as f64 >= length)
                });
            let refused = past_fixed_length
                || match current {
                    Some(attr) if !attr.configurable => {
                        desc.configurable == Some(true)
                            || desc.enumerable.is_some_and(|new| new != attr.enumerable)
                            || (desc.get.is_some() && !same_get)
                            || (desc.set.is_some() && !same_set)
                            || (was_accessor && (desc.value.is_some() || desc.writable.is_some()))
                            || (!was_accessor
                                && !attr.writable
                                && (desc.writable == Some(true)
                                    || desc.value.as_ref().is_some_and(|v| {
                                        !same(v, &self.heap().get_property(id, key))
                                    })))
                    }
                    _ => !exists && !self.extensible(id)?,
                };
            if refused {
                return Ok(false);
            }
            let keep = |new: Option<bool>, old: fn(Attr) -> bool| {
                new.unwrap_or_else(|| current.is_some_and(old))
            };
            let attr = Attr {
                writable: keep(desc.writable, |a| a.writable) && !was_accessor
                    || desc.writable == Some(true),
                enumerable: keep(desc.enumerable, |a| a.enumerable),
                configurable: keep(desc.configurable, |a| a.configurable),
            };
            let mut installed = false;
            for (function, getter) in [(desc.get, true), (desc.set, false)] {
                match function {
                    None => {}
                    Some(function)
                        if function == Value::Undefined
                            || function.typeof_str(self.heap()) == "function" =>
                    {
                        self.heap_mut()
                            .define_accessor(id, key, function, getter, attr);
                        installed = true;
                    }
                    Some(_) => return Err(type_error("a getter or setter must be a function")),
                }
            }
            if installed || (was_accessor && desc.value.is_none() && desc.writable.is_none()) {
                self.heap_mut().set_attributes(id, key, attr);
                if let Some(idx) = mapped_idx {
                    self.heap_mut().mapped_unmap(id, idx);
                }
                return Ok(true);
            }
            let has_array_storage = matches!(self.heap().get(id), Some(Object::Array(_)));
            if let Some(value) = desc.value {
                if let Some(idx) = mapped_idx {
                    self.heap_mut().mapped_set(id, idx, value.clone());
                }
                self.heap_mut().define(id, key, value, attr);
                if let Some(idx) = mapped_idx
                    && !attr.writable
                {
                    self.heap_mut().mapped_unmap(id, idx);
                }
                if key == "length" && !attr.writable && array {
                    self.heap_mut().fix_length(id);
                }
                // A kept element stops the array from shrinking further.
                if let Some(length) = requested
                    && matches!(self.heap().get_property(id, "length"),
                        Value::Number(now) if now > length)
                {
                    return Ok(false);
                }
            } else if !exists || was_accessor {
                self.heap_mut().define(id, key, Value::Undefined, attr);
            } else {
                // An array or `arguments` element has no attributes until it is kept by name.
                if !self.heap_mut().set_attributes(id, key, attr)
                    && has_array_storage
                    && key != "length"
                {
                    let value = self.heap().get_property(id, key);
                    self.heap_mut().define(id, key, value, attr);
                }
                if let Some(idx) = mapped_idx
                    && !attr.writable
                {
                    self.heap_mut().mapped_unmap(id, idx);
                }
                if key == "length" && !attr.writable && array {
                    self.heap_mut().fix_length(id);
                }
            }
            return Ok(true);
        };
        let Some(trap) = trap else {
            return self.define(target, key, attributes);
        };
        let args = alloc::vec![
            Value::Object(target),
            self.key_value(key),
            Value::Object(attributes)
        ];
        if !self.call_value(trap, handler, args)?.truthy() {
            return Ok(false);
        }
        let real = self.own_descriptor(target, key)?;
        let fixing = desc.configurable == Some(false);
        let bad = match real {
            None => fixing || !self.extensible(target)?,
            Some(real) => fixing && real.configurable == Some(true),
        };
        if bad {
            return Err(broken("defineProperty"));
        }
        Ok(true)
    }

    pub(crate) fn has(&mut self, id: ObjId, key: &str) -> Res<bool> {
        // A proxy has no private members of its class, and forwards none.
        let private = key.starts_with("@@#");
        if private && self.proxy(id).is_some() {
            return Ok(self.heap().find(id, key).is_some());
        }
        let Some((target, handler, trap)) = self.trap(id, "has")? else {
            self.ensure_own_prototype(id, key);
            if let Some(found) = crate::typed::has_element(self, id, key)? {
                return Ok(found);
            }
            if self.heap().find(id, key).is_some() {
                return Ok(true);
            }
            return match self.last_proxy(id).filter(|_| !private) {
                Some(proxy) => self.has(proxy, key),
                None => Ok(false),
            };
        };
        let Some(trap) = trap else {
            return self.has(target, key);
        };
        let args = alloc::vec![Value::Object(target), self.key_value(key)];
        let found = self.call_value(trap, handler, args)?.truthy();
        if !found
            && let Some(real) = self.own_descriptor(target, key)?
            && (real.configurable == Some(false) || !self.extensible(target)?)
        {
            return Err(broken("has"));
        }
        Ok(found)
    }

    pub(crate) fn get_from(&mut self, id: ObjId, key: &str, receiver: &Value) -> Res<Value> {
        let Some((target, handler, trap)) = self.trap(id, "get")? else {
            return self.get_through(id, key, receiver);
        };
        let Some(trap) = trap else {
            return self.get_from(target, key, receiver);
        };
        let args = alloc::vec![Value::Object(target), self.key_value(key), receiver.clone()];
        let value = self.call_value(trap, handler, args)?;
        if let Some(real) = self.own_descriptor(target, key)?
            && real.configurable == Some(false)
        {
            let frozen = real.writable == Some(false)
                && real.value.as_ref().is_some_and(|v| !same(v, &value));
            let no_getter = real.value.is_none() && real.get.is_none();
            if frozen || (no_getter && value != Value::Undefined) {
                return Err(broken("get"));
            }
        }
        Ok(value)
    }

    pub(crate) fn set_on(
        &mut self,
        id: ObjId,
        key: &str,
        value: Value,
        receiver: &Value,
    ) -> Res<bool> {
        let Some((target, handler, trap)) = self.trap(id, "set")? else {
            return self.set_through(id, key, value, receiver);
        };
        let Some(trap) = trap else {
            return self.set_on(target, key, value, receiver);
        };
        let args = alloc::vec![
            Value::Object(target),
            self.key_value(key),
            value.clone(),
            receiver.clone()
        ];
        if !self.call_value(trap, handler, args)?.truthy() {
            return Ok(false);
        }
        if let Some(real) = self.own_descriptor(target, key)?
            && real.configurable == Some(false)
            && ((real.writable == Some(false)
                && real.value.as_ref().is_some_and(|v| !same(v, &value)))
                || (real.value.is_none() && real.set.is_none()))
        {
            return Err(broken("set"));
        }
        Ok(true)
    }

    pub(crate) fn delete(&mut self, id: ObjId, key: &str) -> Res<bool> {
        let Some((target, handler, trap)) = self.trap(id, "deleteProperty")? else {
            self.ensure_own_prototype(id, key);
            return Ok(self.heap_mut().delete_property(id, key));
        };
        let Some(trap) = trap else {
            return self.delete(target, key);
        };
        let args = alloc::vec![Value::Object(target), self.key_value(key)];
        let done = self.call_value(trap, handler, args)?.truthy();
        if done
            && let Some(real) = self.own_descriptor(target, key)?
            && (real.configurable == Some(false) || !self.extensible(target)?)
        {
            return Err(broken("deleteProperty"));
        }
        Ok(done)
    }

    /// Every own key, enumerable or not: names first, then symbols.
    pub(crate) fn all_keys(&mut self, id: ObjId) -> Res<Vec<String>> {
        let Some((target, handler, trap)) = self.trap(id, "ownKeys")? else {
            self.ensure_prototype(id);
            let mut keys = self.heap().own_names(id, true);
            keys.extend(self.heap().own_symbols(id, true));
            return Ok(keys);
        };
        let Some(trap) = trap else {
            return self.all_keys(target);
        };
        let result = self.call_value(trap, handler, alloc::vec![Value::Object(target)])?;
        let mut keys = Vec::new();
        for value in self.list(result)? {
            let key = value.to_property_key(self.heap());
            if !matches!(value, Value::Str(_)) && !key.starts_with("@@") || keys.contains(&key) {
                return Err(broken("ownKeys"));
            }
            keys.push(key);
        }
        let real = self.all_keys(target)?;
        let open = self.extensible(target)?;
        for key in &real {
            let fixed = !open
                || self
                    .own_descriptor(target, key)?
                    .is_some_and(|d| d.configurable == Some(false));
            if fixed && !keys.contains(key) {
                return Err(broken("ownKeys"));
            }
        }
        if !open && keys.len() != real.len() {
            return Err(broken("ownKeys"));
        }
        Ok(keys)
    }

    /// `Object.keys`: the enumerable ones.
    pub(crate) fn enumerable_keys(&mut self, id: ObjId) -> Res<Vec<String>> {
        if self.proxy(id).is_none() {
            return Ok(self.heap().own_keys(id));
        }
        let mut keys = self.all_keys(id)?;
        let mut kept = Vec::new();
        for key in keys.drain(..) {
            if !key.starts_with("@@")
                && self
                    .own_descriptor(id, &key)?
                    .is_some_and(|d| d.enumerable == Some(true))
            {
                kept.push(key);
            }
        }
        Ok(kept)
    }

    pub(crate) fn prototype_of(&mut self, id: ObjId) -> Res<Value> {
        let Some((target, handler, trap)) = self.trap(id, "getPrototypeOf")? else {
            let prototype = self.heap().prototype(id);
            return Ok(prototype.map_or(Value::Null, Value::Object));
        };
        let Some(trap) = trap else {
            return self.prototype_of(target);
        };
        let proto = self.call_value(trap, handler, alloc::vec![Value::Object(target)])?;
        if !matches!(proto, Value::Object(_) | Value::Null)
            || (!self.extensible(target)? && proto != self.prototype_of(target)?)
        {
            return Err(broken("getPrototypeOf"));
        }
        Ok(proto)
    }

    pub(crate) fn set_prototype_of(&mut self, id: ObjId, proto: Value) -> Res<bool> {
        let Some((target, handler, trap)) = self.trap(id, "setPrototypeOf")? else {
            if self.prototype_of(id)? == proto {
                return Ok(true);
            }
            if id == crate::value::Proto::Object.id() {
                return Ok(false);
            }
            if !self.extensible(id)? {
                return Ok(false);
            }
            let next = match proto {
                Value::Object(next)
                    if !matches!(self.heap().get(next), Some(Object::Symbol { .. })) =>
                {
                    Some(next)
                }
                Value::Null => None,
                _ => return Err(type_error("a prototype is an object or null")),
            };
            if next.is_some_and(|next| self.heap().chain(next).any(|other| other == id)) {
                return Ok(false);
            }
            self.heap_mut().set_prototype(id, next);
            return Ok(true);
        };
        let Some(trap) = trap else {
            return self.set_prototype_of(target, proto);
        };
        let args = alloc::vec![Value::Object(target), proto.clone()];
        if !self.call_value(trap, handler, args)?.truthy() {
            return Ok(false);
        }
        if !self.extensible(target)? && proto != self.prototype_of(target)? {
            return Err(broken("setPrototypeOf"));
        }
        Ok(true)
    }

    pub(crate) fn extensible(&mut self, id: ObjId) -> Res<bool> {
        let Some((target, handler, trap)) = self.trap(id, "isExtensible")? else {
            return Ok(!self.heap().sealed.contains(&id));
        };
        let real = self.extensible(target)?;
        if let Some(trap) = trap
            && self
                .call_value(trap, handler, alloc::vec![Value::Object(target)])?
                .truthy()
                != real
        {
            return Err(broken("isExtensible"));
        }
        Ok(real)
    }

    pub(crate) fn prevent_extensions(&mut self, id: ObjId) -> Res<bool> {
        let Some((target, handler, trap)) = self.trap(id, "preventExtensions")? else {
            self.heap_mut().sealed.insert(id);
            return Ok(true);
        };
        let Some(trap) = trap else {
            return self.prevent_extensions(target);
        };
        let done = self
            .call_value(trap, handler, alloc::vec![Value::Object(target)])?
            .truthy();
        if done && self.extensible(target)? {
            return Err(broken("preventExtensions"));
        }
        Ok(done)
    }

    pub(crate) fn call_proxy(&mut self, id: ObjId, this: Value, args: Vec<Value>) -> Res<Value> {
        let Some((target, handler, trap)) = self.trap(id, "apply")? else {
            return Err(type_error("not a function"));
        };
        let Some(trap) = trap else {
            return self.call_value(Value::Object(target), this, args);
        };
        let list = self.array(args);
        self.call_value(
            trap,
            handler,
            alloc::vec![Value::Object(target), this, list],
        )
    }

    pub(crate) fn construct_proxy(
        &mut self,
        id: ObjId,
        args: Vec<Value>,
        new_target: ObjId,
    ) -> Res<Value> {
        let Some((target, handler, trap)) = self.trap(id, "construct")? else {
            return Err(type_error("not a constructor"));
        };
        let Some(trap) = trap else {
            let new_target = if new_target == id { target } else { new_target };
            return self.construct_with(Value::Object(target), args, Value::Object(new_target));
        };
        let list = self.array(args);
        let call = alloc::vec![Value::Object(target), list, Value::Object(new_target)];
        match self.call_value(trap, handler, call)? {
            object @ Value::Object(id)
                if !matches!(self.heap().get(id), Some(Object::Symbol { .. })) =>
            {
                Ok(object)
            }
            _ => Err(broken("construct")),
        }
    }

    fn array(&mut self, values: Vec<Value>) -> Value {
        Value::Object(self.heap_mut().alloc_array(values))
    }

    /// The items of an array or array-like.
    pub(crate) fn list(&mut self, value: Value) -> Res<Vec<Value>> {
        let Value::Object(id) = value else {
            return Err(type_error("expected an array-like object"));
        };
        if let Some(items) = self.heap().array_elements(id) {
            return Ok(items);
        }
        let length = match self.get_property(&value, "length")? {
            Value::Number(n) if (0.0..=100_000.0).contains(&n) => n as usize,
            _ => return Err(type_error("unsupported array-like")),
        };
        (0..length)
            .map(|i| self.get_property(&value, &alloc::format!("{i}")))
            .collect()
    }
}

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).cloned().unwrap_or(Value::Undefined)
}

fn object(args: &[Value], index: usize) -> Res<ObjId> {
    match args.get(index) {
        Some(Value::Object(id)) => Ok(*id),
        _ => Err(type_error("expected an object")),
    }
}

fn key(engine: &mut Engine, args: &[Value]) -> Res<String> {
    engine.key_of(&arg(args, 1))
}

/// Texts have properties too: `Object.keys("ab")`.
pub(crate) fn names_of(engine: &mut Engine, value: &Value, hidden: bool) -> Res<Vec<String>> {
    Ok(match value {
        Value::Object(id) if hidden => engine
            .all_keys(*id)?
            .into_iter()
            .filter(|key| !key.starts_with("@@"))
            .collect(),
        Value::Object(id) => engine.enumerable_keys(*id)?,
        Value::Undefined | Value::Null => return Err(type_error("expected an object")),
        Value::Str(text) => (0..crate::units::count(text))
            .map(|index| alloc::format!("{index}"))
            .chain(hidden.then(|| String::from("length")))
            .collect(),
        _ => Vec::new(),
    })
}

/// Declares natives whose body works with [`Unwind`] errors.
macro_rules! natives {
    ($($name:ident($engine:ident, $this:pat_param, $args:ident) $body:block)*) => {$(
        fn $name(
            $engine: &mut Engine,
            $this: Value,
            $args: &[Value],
        ) -> Result<Value, JsError> {
            #[allow(clippy::redundant_closure_call)] // So that `?` works in the body.
            let result: Res<Value> = (|| $body)();
            result.map_err(|unwind| $engine.js_error(unwind))
        }
    )*};
}

natives! {
    new_proxy(engine, _, args) {
        let (target, handler) = (object(args, 0)?, object(args, 1)?);
        let depth = match engine.heap().get(target) {
            Some(Object::Proxy { depth, .. }) => depth.saturating_add(1),
            _ => 1,
        };
        if depth > MAX_DEPTH {
            return Err(type_error("too many nested proxies"));
        }
        let proxy = Object::Proxy { target, handler: Some(handler), depth };
        Ok(Value::Object(engine.heap_mut().alloc(proxy)))
    }
    revocable(engine, this, args) {
        let proxy = new_proxy(engine, this, args)?;
        let result = engine.create_object();
        let revoke = engine.heap_mut().alloc_native("revoke", revoke);
        let revoke = Value::Object(revoke);
        engine.set_property_value(&revoke, "proxy", proxy.clone());
        engine.set_property_value(&result, "proxy", proxy);
        engine.set_property_value(&result, "revoke", revoke);
        Ok(result)
    }
    // `this` is the function itself, or the record it was called on.
    revoke(engine, this, _args) {
        if let Value::Object(id) = engine.get_property(&this, "proxy")?
            && let Some(Object::Proxy { handler, .. }) = engine.heap_mut().get_mut(id)
        {
            *handler = None;
        }
        Ok(Value::Undefined)
    }
    reflect_get(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args)?);
        let receiver = args.get(2).cloned().unwrap_or(Value::Object(id));
        engine.get_from(id, &key, &receiver)
    }
    reflect_set(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args)?);
        let receiver = args.get(3).cloned().unwrap_or(Value::Object(id));
        engine.set_on(id, &key, arg(args, 2), &receiver).map(Value::Bool)
    }
    reflect_has(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args)?);
        engine.has(id, &key).map(Value::Bool)
    }
    reflect_delete(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args)?);
        engine.delete(id, &key).map(Value::Bool)
    }
    reflect_own_keys(engine, _, args) {
        let id = object(args, 0)?;
        let keys = engine.all_keys(id)?;
        let keys = keys.iter().map(|key| engine.key_value(key)).collect();
        Ok(engine.array(keys))
    }
    reflect_define(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args)?);
        engine.define(id, &key, object(args, 2)?).map(Value::Bool)
    }
    object_define(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args)?);
        if !engine.define(id, &key, object(args, 2)?)? {
            return Err(type_error(&alloc::format!("cannot redefine `{key}`")));
        }
        Ok(Value::Object(id))
    }
    descriptor(engine, _, args) {
        let Ok(id) = object(args, 0) else {
            return Ok(Value::Undefined);
        };
        let key = key(engine, args)?;
        Ok(match engine.own_descriptor(id, &key)? {
            Some(found) => engine.desc_object(found),
            None => Value::Undefined,
        })
    }
    get_prototype(engine, _, args) {
        match object(args, 0) {
            Ok(id) => engine.prototype_of(id),
            Err(_) => Ok(Value::Null),
        }
    }
    reflect_set_prototype(engine, _, args) {
        let id = object(args, 0)?;
        engine.set_prototype_of(id, arg(args, 1)).map(Value::Bool)
    }
    object_set_prototype(engine, _, args) {
        if let Ok(id) = object(args, 0)
            && !engine.set_prototype_of(id, arg(args, 1))?
        {
            return Err(type_error("cannot set the prototype"));
        }
        Ok(arg(args, 0))
    }
    is_extensible(engine, _, args) {
        match object(args, 0) {
            Ok(id) => engine.extensible(id).map(Value::Bool),
            Err(_) => Ok(Value::Bool(false)),
        }
    }
    reflect_prevent(engine, _, args) {
        let id = object(args, 0)?;
        engine.prevent_extensions(id).map(Value::Bool)
    }
    object_prevent(engine, _, args) {
        if let Ok(id) = object(args, 0)
            && !engine.prevent_extensions(id)?
        {
            return Err(type_error("cannot prevent extensions"));
        }
        Ok(arg(args, 0))
    }
    freeze(engine, _, args) {
        lock(engine, arg(args, 0), true)
    }
    seal(engine, _, args) {
        lock(engine, arg(args, 0), false)
    }
    is_frozen(engine, _, args) {
        is_locked(engine, &arg(args, 0), true).map(Value::Bool)
    }
    is_sealed(engine, _, args) {
        is_locked(engine, &arg(args, 0), false).map(Value::Bool)
    }
    define_all(engine, _, args) {
        let id = object(args, 0)?;
        define_each(engine, id, &arg(args, 1))?;
        Ok(Value::Object(id))
    }
    create(engine, _, args) {
        let prototype = match arg(args, 0) {
            Value::Object(prototype) => Some(prototype),
            Value::Null => None,
            _ => return Err(type_error("a prototype is an object or null")),
        };
        let id = engine.heap_mut().alloc_plain();
        engine.heap_mut().set_prototype(id, prototype);
        if !matches!(arg(args, 1), Value::Undefined) {
            define_each(engine, id, &arg(args, 1))?;
        }
        Ok(Value::Object(id))
    }
    descriptors(engine, _, args) {
        let result = engine.create_object();
        if let (Ok(id), Value::Object(into)) = (object(args, 0), &result) {
            for key in engine.all_keys(id)? {
                if let Some(found) = engine.own_descriptor(id, &key)? {
                    let found = engine.desc_object(found);
                    engine.heap_mut().define(*into, &key, found, Attr::data());
                }
            }
        }
        Ok(result)
    }
    own_symbols(engine, _, args) {
        let keys = match object(args, 0) {
            Ok(id) => engine.all_keys(id)?,
            Err(_) => Vec::new(),
        };
        let symbols = keys.iter().filter(|key| key.starts_with("@@"));
        let symbols = symbols.map(|key| engine.key_value(key)).collect();
        Ok(engine.array(symbols))
    }
    keys(engine, _, args) {
        let keys = names_of(engine, &arg(args, 0), false)?;
        let keys = keys.iter().map(|key| Value::str(key)).collect();
        Ok(engine.array(keys))
    }
    own_names(engine, _, args) {
        let keys = names_of(engine, &arg(args, 0), true)?;
        let keys = keys.iter().map(|key| Value::str(key)).collect();
        Ok(engine.array(keys))
    }
    reflect_apply(engine, _, args) {
        let list = engine.list(arg(args, 2))?;
        engine.call_value(arg(args, 0), arg(args, 1), list)
    }
    reflect_construct(engine, _, args) {
        let list = engine.list(arg(args, 1))?;
        let callee = arg(args, 0);
        let new_target = arg(args, 2);
        if new_target != Value::Undefined && !engine.is_constructor(&new_target) {
            return Err(type_error("new.target is not a constructor"));
        }
        engine.construct_with(callee, list, new_target)
    }
}

/// `Object.freeze` and `Object.seal`.
fn lock(engine: &mut Engine, value: Value, freeze: bool) -> Res<Value> {
    let Value::Object(id) = value else {
        return Ok(value);
    };
    if !engine.prevent_extensions(id)? {
        return Err(type_error("cannot lock the object"));
    }
    let is_proxy = engine.proxy(id).is_some();
    for key in engine.all_keys(id)? {
        if !is_proxy {
            if let Some(attr) = engine.heap().attributes(id, &key) {
                let attr = Attr {
                    writable: attr.writable && !freeze,
                    configurable: false,
                    ..attr
                };
                engine.heap_mut().set_attributes(id, &key, attr);
            }
            continue;
        }
        let mut flags = alloc::vec![("configurable", Value::Bool(false))];
        let is_data = engine
            .own_descriptor(id, &key)?
            .is_some_and(|desc| desc.value.is_some());
        if freeze && is_data {
            flags.push(("writable", Value::Bool(false)));
        }
        if let Value::Object(descriptor) = engine.object(&flags) {
            engine.define(id, &key, descriptor)?;
        }
    }
    // shortcut: the elements of a sealed array can still be deleted.
    if freeze && matches!(engine.heap().get(id), Some(Object::Array(_))) {
        engine.heap_mut().mapped_sync_and_unmap_all(id);
        engine.heap_mut().freeze_array(id);
    }
    Ok(value)
}

fn is_locked(engine: &mut Engine, value: &Value, frozen: bool) -> Res<bool> {
    let &Value::Object(id) = value else {
        return Ok(true);
    };
    if engine.extensible(id)? {
        return Ok(false);
    }
    if engine.heap().is_frozen_array(id) {
        return Ok(true);
    }
    for key in engine.all_keys(id)? {
        if let Some(desc) = engine.own_descriptor(id, &key)?
            && (desc.configurable == Some(true) || (frozen && desc.writable == Some(true)))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Defines on `id` the descriptors found in `source`.
fn define_each(engine: &mut Engine, id: ObjId, source: &Value) -> Res<()> {
    let from = crate::object::to_object(engine, source)?;
    let source = &Value::Object(from);
    for key in engine.all_keys(from)? {
        let listed = engine.own_descriptor(from, &key)?;
        if listed.is_none_or(|desc| desc.enumerable != Some(true)) {
            continue;
        }
        let found = engine.get_property(source, &key)?;
        let Value::Object(attributes) = found else {
            return Err(type_error("a property descriptor is an object"));
        };
        if engine.is_symbol(&found) {
            return Err(type_error("a property descriptor is an object"));
        }
        if !engine.define(id, &key, attributes)? {
            return Err(type_error(&alloc::format!("cannot redefine `{key}`")));
        }
    }
    Ok(())
}

/// Adds `Proxy` and `Reflect`, and routes the matching `Object` statics through
/// the internal methods so that they consult traps.
pub(crate) fn install(engine: &mut Engine, object_object: &Value) {
    let statics: [(&str, NativeFn); 16] = [
        ("keys", keys),
        ("getOwnPropertyNames", own_names),
        ("defineProperty", object_define),
        ("getOwnPropertyDescriptor", descriptor),
        ("getPrototypeOf", get_prototype),
        ("setPrototypeOf", object_set_prototype),
        ("preventExtensions", object_prevent),
        ("isExtensible", is_extensible),
        ("freeze", freeze),
        ("seal", seal),
        ("isFrozen", is_frozen),
        ("isSealed", is_sealed),
        ("create", create),
        ("defineProperties", define_all),
        ("getOwnPropertyDescriptors", descriptors),
        ("getOwnPropertySymbols", own_symbols),
    ];
    for (name, function) in statics {
        engine.define_method(object_object, name, function);
    }
    engine.define_native("Proxy", new_proxy);
    let proxy = engine.global_value("Proxy");
    engine.define_method(&proxy, "revocable", revocable);
    let reflect = engine.create_object();
    engine.set_global_value("Reflect", reflect.clone());
    let methods: [(&str, NativeFn); 13] = [
        ("apply", reflect_apply),
        ("construct", reflect_construct),
        ("defineProperty", reflect_define),
        ("deleteProperty", reflect_delete),
        ("get", reflect_get),
        ("getOwnPropertyDescriptor", descriptor),
        ("getPrototypeOf", get_prototype),
        ("has", reflect_has),
        ("isExtensible", is_extensible),
        ("ownKeys", reflect_own_keys),
        ("preventExtensions", reflect_prevent),
        ("set", reflect_set),
        ("setPrototypeOf", reflect_set_prototype),
    ];
    for (name, function) in methods {
        engine.define_method(&reflect, name, function);
    }
}
