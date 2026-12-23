//! The object internal methods, `Proxy` (every trap, with the usual
//! invariants) and `Reflect`.
// shortcut: symbol keys reach traps as strings and are not listed by `ownKeys`;
// a proxy used as a prototype, `for-in`, `Object.values/entries/assign` and
// JSON.stringify do not consult traps yet.

use alloc::string::String;
use alloc::vec::Vec;

use crate::JsError;
use crate::value::{Attr, ObjId, Object, Value};
use crate::vm::{Engine, NativeFn, Unwind, type_error};

/// Longest chain of proxies of proxies, so forwarding cannot exhaust the stack.
const MAX_DEPTH: u8 = 32;

type Res<T> = Result<T, Unwind>;

#[derive(Default)]
struct Desc {
    value: Option<Value>,
    get: Option<Value>,
    set: Option<Value>,
    writable: Option<bool>,
    enumerable: Option<bool>,
    configurable: Option<bool>,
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

    fn own_descriptor(&mut self, id: ObjId, key: &str) -> Res<Option<Desc>> {
        let Some((target, handler, trap)) = self.trap(id, "getOwnPropertyDescriptor")? else {
            let (get, set) = (self.heap().getter(id, key), self.heap().setter(id, key));
            let attr = self.heap().attributes(id, key);
            let mut desc = Desc {
                enumerable: Some(attr.is_none_or(|a| a.enumerable)),
                configurable: Some(attr.is_none_or(|a| a.configurable)),
                ..Desc::default()
            };
            if get.is_some() || set.is_some() {
                (desc.get, desc.set) = (get, set);
            } else if attr.is_some() || self.all_keys(id)?.iter().any(|own| own == key) {
                desc.value = Some(self.heap().get_property(id, key));
                desc.writable = Some(attr.is_none_or(|a| a.writable));
            } else {
                return Ok(None);
            }
            return Ok(Some(desc));
        };
        let Some(trap) = trap else {
            return self.own_descriptor(target, key);
        };
        let args = alloc::vec![Value::Object(target), Value::str(key)];
        let result = self.call_value(trap, handler, args)?;
        let found = match result {
            Value::Undefined => None,
            Value::Object(object) => Some(self.to_desc(object)?),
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

    fn to_desc(&mut self, object: ObjId) -> Res<Desc> {
        let value = Value::Object(object);
        let field = |engine: &mut Engine, name: &str| -> Res<Option<Value>> {
            if engine.has(object, name)? {
                engine.get_property(&value, name).map(Some)
            } else {
                Ok(None)
            }
        };
        Ok(Desc {
            value: field(self, "value")?,
            get: field(self, "get")?,
            set: field(self, "set")?,
            writable: field(self, "writable")?.map(|v| v.truthy()),
            enumerable: field(self, "enumerable")?.map(|v| v.truthy()),
            configurable: field(self, "configurable")?.map(|v| v.truthy()),
        })
    }

    fn from_desc(&mut self, desc: Desc) -> Value {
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

    fn define(&mut self, id: ObjId, key: &str, attributes: ObjId) -> Res<bool> {
        let desc = self.to_desc(attributes)?;
        let Some((target, handler, trap)) = self.trap(id, "defineProperty")? else {
            let current = self.heap().attributes(id, key);
            let exists = current.is_some() || self.own_descriptor(id, key)?.is_some();
            let refused = match current {
                Some(attr) if !attr.configurable => {
                    desc.configurable == Some(true)
                        || desc.get.is_some()
                        || desc.set.is_some()
                        || (!attr.writable
                            && (desc.writable == Some(true)
                                || desc
                                    .value
                                    .as_ref()
                                    .is_some_and(|v| !same(v, &self.heap().get_property(id, key)))))
                }
                _ => !exists && !self.extensible(id)?,
            };
            if refused {
                return Ok(false);
            }
            if desc.get.is_some() || desc.set.is_some() {
                for (function, getter) in [(desc.get, true), (desc.set, false)] {
                    if let Some(function @ Value::Object(_)) = function {
                        self.heap_mut().define_accessor(id, key, function, getter);
                    }
                }
                return Ok(true);
            }
            let keep = |new: Option<bool>, old: fn(Attr) -> bool| {
                new.unwrap_or_else(|| current.map(old).unwrap_or(exists))
            };
            let attr = Attr {
                writable: keep(desc.writable, |a| a.writable),
                enumerable: keep(desc.enumerable, |a| a.enumerable),
                configurable: keep(desc.configurable, |a| a.configurable),
            };
            if let Some(value) = desc.value {
                // Writable for the write itself; the real flags follow.
                self.heap_mut().set_attributes(id, key, Attr::data());
                self.heap_mut().set_property(id, key, value);
            } else if !exists {
                self.heap_mut().set_property(id, key, Value::Undefined);
            }
            self.heap_mut().set_attributes(id, key, attr);
            return Ok(true);
        };
        let Some(trap) = trap else {
            return self.define(target, key, attributes);
        };
        let args = alloc::vec![
            Value::Object(target),
            Value::str(key),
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
        let Some((target, handler, trap)) = self.trap(id, "has")? else {
            return Ok(
                !matches!(self.heap().get_property(id, key), Value::Undefined)
                    || self.heap().own_keys(id).iter().any(|name| name == key)
                    || self.has_accessor(id, key)
                    || self.heap().attributes(id, key).is_some(),
            );
        };
        let Some(trap) = trap else {
            return self.has(target, key);
        };
        let args = alloc::vec![Value::Object(target), Value::str(key)];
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
            if let Some(getter) = self.heap().getter(id, key) {
                return self.call_value(getter, receiver.clone(), Vec::new());
            }
            return self.get_property(&Value::Object(id), key);
        };
        let Some(trap) = trap else {
            return self.get_from(target, key, receiver);
        };
        let args = alloc::vec![Value::Object(target), Value::str(key), receiver.clone()];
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
            if let Some(setter) = self.heap().setter(id, key) {
                self.call_value(setter, receiver.clone(), alloc::vec![value])?;
                return Ok(true);
            }
            if self.heap().attributes(id, key).is_some_and(|a| !a.writable) {
                return Ok(false);
            }
            let &Value::Object(own) = receiver else {
                return Ok(false);
            };
            if own != id && self.proxy(own).is_some() {
                let descriptor = self.create_object();
                self.set_property_value(&descriptor, "value", value);
                let Value::Object(descriptor) = descriptor else {
                    return Ok(false);
                };
                return self.define(own, key, descriptor);
            }
            if self.own_descriptor(own, key)?.is_none() && !self.extensible(own)? {
                return Ok(false);
            }
            self.heap_mut().set_property(own, key, value);
            return Ok(true);
        };
        let Some(trap) = trap else {
            return self.set_on(target, key, value, receiver);
        };
        let args = alloc::vec![
            Value::Object(target),
            Value::str(key),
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
            return Ok(self.heap_mut().delete_property(id, key));
        };
        let Some(trap) = trap else {
            return self.delete(target, key);
        };
        let args = alloc::vec![Value::Object(target), Value::str(key)];
        let done = self.call_value(trap, handler, args)?.truthy();
        if done
            && let Some(real) = self.own_descriptor(target, key)?
            && (real.configurable == Some(false) || !self.extensible(target)?)
        {
            return Err(broken("deleteProperty"));
        }
        Ok(done)
    }

    /// Every own string key, enumerable or not.
    pub(crate) fn all_keys(&mut self, id: ObjId) -> Res<Vec<String>> {
        let Some((target, handler, trap)) = self.trap(id, "ownKeys")? else {
            let mut keys: Vec<String> = match self.heap().get(id) {
                Some(Object::Plain(plain)) => plain
                    .props
                    .iter()
                    .map(|p| &p.0)
                    .chain(plain.getters.iter().map(|g| &g.0))
                    .chain(plain.setters.iter().map(|s| &s.0))
                    .filter(|key| !key.starts_with("@@"))
                    .cloned()
                    .collect(),
                Some(Object::Array(_)) => {
                    let mut keys = self.heap().own_keys(id);
                    keys.push(String::from("length"));
                    keys
                }
                _ => self.heap().own_keys(id),
            };
            let mut seen = alloc::collections::BTreeSet::new();
            keys.retain(|key| seen.insert(key.clone()));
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
            if self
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
            return Ok(match self.heap().get(id) {
                Some(Object::Plain(plain)) => plain.prototype.map_or(Value::Null, Value::Object),
                _ => Value::Null,
            });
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
            let Value::Object(mut next) = proto else {
                // shortcut: a null prototype cannot be installed yet.
                return Ok(false);
            };
            if !self.extensible(id)? {
                return Ok(false);
            }
            for _ in 0..1000 {
                if next == id {
                    return Ok(false);
                }
                match self.heap().get(next) {
                    Some(Object::Plain(plain)) if plain.prototype.is_some() => {
                        next = plain.prototype.unwrap_or(id);
                    }
                    _ => break,
                }
            }
            if let Value::Object(proto) = proto {
                self.heap_mut().set_prototype(id, proto);
            }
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

    pub(crate) fn construct_proxy(&mut self, id: ObjId, args: Vec<Value>) -> Res<Value> {
        let Some((target, handler, trap)) = self.trap(id, "construct")? else {
            return Err(type_error("not a constructor"));
        };
        let Some(trap) = trap else {
            return self.construct(Value::Object(target), args);
        };
        let list = self.array(args);
        let call = alloc::vec![Value::Object(target), list, Value::Object(id)];
        match self.call_value(trap, handler, call)? {
            object @ Value::Object(_) => Ok(object),
            _ => Err(broken("construct")),
        }
    }

    fn array(&mut self, values: Vec<Value>) -> Value {
        Value::Object(self.heap_mut().alloc_array(values))
    }

    /// The items of an array or array-like.
    fn list(&mut self, value: Value) -> Res<Vec<Value>> {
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

fn key(engine: &Engine, args: &[Value]) -> String {
    arg(args, 1).to_property_key(engine.heap())
}

/// Declares natives whose body works with [`Unwind`] errors.
macro_rules! natives {
    ($($name:ident($engine:ident, $this:pat_param, $args:ident) $body:block)*) => {$(
        fn $name(
            $engine: &mut Engine,
            $this: Value,
            $args: &[Value],
        ) -> Result<Value, JsError> {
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
        let proxy = new_proxy(engine, this, args).map_err(Unwind::Error)?;
        let result = engine.create_object();
        let revoke = engine.heap_mut().alloc(Object::Native {
            name: String::from("revoke"),
            function: revoke,
            props: Vec::new(),
        });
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
        let (id, key) = (object(args, 0)?, key(engine, args));
        let receiver = args.get(2).cloned().unwrap_or(Value::Object(id));
        engine.get_from(id, &key, &receiver)
    }
    reflect_set(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args));
        let receiver = args.get(3).cloned().unwrap_or(Value::Object(id));
        engine.set_on(id, &key, arg(args, 2), &receiver).map(Value::Bool)
    }
    reflect_has(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args));
        engine.has(id, &key).map(Value::Bool)
    }
    reflect_delete(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args));
        engine.delete(id, &key).map(Value::Bool)
    }
    reflect_own_keys(engine, _, args) {
        let id = object(args, 0)?;
        let keys = engine.all_keys(id)?.iter().map(|k| Value::str(k)).collect();
        Ok(engine.array(keys))
    }
    reflect_define(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args));
        engine.define(id, &key, object(args, 2)?).map(Value::Bool)
    }
    object_define(engine, _, args) {
        let (id, key) = (object(args, 0)?, key(engine, args));
        if !engine.define(id, &key, object(args, 2)?)? {
            return Err(type_error(&alloc::format!("cannot redefine `{key}`")));
        }
        Ok(Value::Object(id))
    }
    descriptor(engine, _, args) {
        let Ok(id) = object(args, 0) else {
            return Ok(Value::Undefined);
        };
        let key = key(engine, args);
        Ok(match engine.own_descriptor(id, &key)? {
            Some(found) => engine.from_desc(found),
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
            && engine.proxy(id).is_some()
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
        let Ok(id) = object(args, 0) else {
            return Ok(arg(args, 0));
        };
        if !engine.prevent_extensions(id)? {
            return Err(type_error("cannot freeze"));
        }
        for key in engine.all_keys(id)? {
            if engine.proxy(id).is_none() {
                engine.heap_mut().set_attributes(id, &key, Attr::frozen());
                continue;
            }
            let descriptor = engine.create_object();
            engine.set_property_value(&descriptor, "writable", Value::Bool(false));
            engine.set_property_value(&descriptor, "configurable", Value::Bool(false));
            if let Value::Object(descriptor) = descriptor {
                engine.define(id, &key, descriptor)?;
            }
        }
        Ok(Value::Object(id))
    }
    keys(engine, _, args) {
        let keys = match object(args, 0) {
            Ok(id) => engine.enumerable_keys(id)?,
            Err(_) => Vec::new(),
        };
        let keys = keys.iter().map(|k| Value::str(k)).collect();
        Ok(engine.array(keys))
    }
    own_names(engine, _, args) {
        let keys = match object(args, 0) {
            Ok(id) => engine.all_keys(id)?,
            Err(_) => Vec::new(),
        };
        let keys = keys.iter().map(|k| Value::str(k)).collect();
        Ok(engine.array(keys))
    }
    reflect_apply(engine, _, args) {
        let list = engine.list(arg(args, 2))?;
        engine.call_value(arg(args, 0), arg(args, 1), list)
    }
    reflect_construct(engine, _, args) {
        let list = engine.list(arg(args, 1))?;
        let callee = arg(args, 0);
        let new_target = args.get(2).cloned();
        let result = engine.construct(callee, list)?;
        if let (Value::Object(id), Some(new_target)) = (&result, new_target)
            && let Value::Object(prototype) = engine.get_property(&new_target, "prototype")?
        {
            engine.heap_mut().set_prototype(*id, prototype);
        }
        Ok(result)
    }
}

/// Adds `Proxy` and `Reflect`, and routes the matching `Object` statics through
/// the internal methods so that they consult traps.
pub(crate) fn install(engine: &mut Engine, object_object: &Value) {
    let statics: [(&str, NativeFn); 9] = [
        ("keys", keys),
        ("getOwnPropertyNames", own_names),
        ("defineProperty", object_define),
        ("getOwnPropertyDescriptor", descriptor),
        ("getPrototypeOf", get_prototype),
        ("setPrototypeOf", object_set_prototype),
        ("preventExtensions", object_prevent),
        ("isExtensible", is_extensible),
        ("freeze", freeze),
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
