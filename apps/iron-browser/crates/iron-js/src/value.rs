//! Values, objects and conversions.
//!
//! Objects live in a [`Heap`] and are referenced by a small integer handle, not
//! by `Rc` cycles. That is deliberate: the mark-sweep collector of the next
//! level walks these handles, and nothing in this module needs to change when
//! it arrives.
//!
//! Closures keep their defining scope alive through [`ScopeEnv`], an environment
//! chain. Every function call creates one, so an inner function can write to an
//! outer variable and the change survives the return of the outer function.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::JsError;
use crate::bytecode::FunctionProto;

/// Handle of an object in the heap.
pub type ObjId = u32;

/// A JavaScript value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Undefined,
    /// Slot of a `let`/`const` that has not been initialised yet (TDZ).
    Tdz,
    Null,
    Bool(bool),
    Number(f64),
    BigInt(Rc<i128>),
    Str(Rc<str>),
    Object(ObjId),
}

/// Environment of one function activation.
#[derive(Debug)]
pub struct ScopeEnv {
    pub values: RefCell<Vec<Value>>,
    pub parent: Option<Rc<ScopeEnv>>,
}

impl ScopeEnv {
    pub fn new(len: usize, parent: Option<Rc<ScopeEnv>>) -> Rc<ScopeEnv> {
        Rc::new(ScopeEnv {
            values: RefCell::new(alloc::vec![Value::Undefined; len]),
            parent,
        })
    }

    /// An environment where the given slots start in the temporal dead zone.
    pub fn with_tdz(len: usize, parent: Option<Rc<ScopeEnv>>, tdz: &[u16]) -> Rc<ScopeEnv> {
        let mut values = alloc::vec![Value::Undefined; len];
        for slot in tdz {
            if let Some(value) = values.get_mut(*slot as usize) {
                *value = Value::Tdz;
            }
        }
        Rc::new(ScopeEnv {
            values: RefCell::new(values),
            parent,
        })
    }
}

/// Properties of an ordinary object.
/// Whether an own property can be written, listed or removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attr {
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

impl Attr {
    /// What an ordinary assignment or object literal produces.
    pub const fn data() -> Attr {
        Attr {
            writable: true,
            enumerable: true,
            configurable: true,
        }
    }

    /// A property that is reachable but does not show up in `for…in` or keys.
    pub const fn hidden() -> Attr {
        Attr {
            writable: true,
            enumerable: false,
            configurable: true,
        }
    }

    /// A read-only property that cannot be removed.
    pub const fn frozen() -> Attr {
        Attr {
            writable: false,
            enumerable: true,
            configurable: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlainObject {
    pub props: Vec<(String, Value, Attr)>,
    pub prototype: Option<ObjId>,
    /// `get name()` accessors, called when the property is read.
    pub getters: Vec<(String, Value)>,
    /// `set name(v)` accessors, called when the property is written.
    pub setters: Vec<(String, Value)>,
}

impl PlainObject {
    pub fn new() -> PlainObject {
        PlainObject {
            props: Vec::new(),
            prototype: None,
            getters: Vec::new(),
            setters: Vec::new(),
        }
    }
}

impl Default for PlainObject {
    fn default() -> Self {
        Self::new()
    }
}

/// A heap object.
#[derive(Debug)]
pub enum Object {
    Plain(PlainObject),
    Array(Vec<Value>),
    /// An `ArrayBuffer`.
    Buffer {
        data: crate::typed::Bytes,
        proto: ObjId,
    },
    /// A typed array or `DataView` over a buffer.
    Typed(Box<crate::typed::Typed>),
    /// Compilation unit plus the environment it closed over.
    Function {
        proto: Rc<FunctionProto>,
        env: Option<Rc<ScopeEnv>>,
        /// Own properties: `prototype`, or a bound function's target.
        props: Vec<(String, Value, Attr)>,
    },
    Error {
        name: String,
        message: String,
    },
    /// A `Date`, holding milliseconds since the epoch.
    Date {
        time: f64,
    },
    /// A compiled regular expression, with its `lastIndex`.
    RegExp {
        regex: alloc::rc::Rc<crate::regex::Regex>,
        last_index: usize,
    },
    /// A `Symbol`: a unique property key, optionally registered with
    /// `Symbol.for`.
    Symbol {
        key: String,
        description: String,
    },
    /// `new Proxy(target, handler)`; a revoked one has no handler.
    Proxy {
        target: ObjId,
        handler: Option<ObjId>,
        depth: u8,
    },
    Native {
        name: String,
        function: crate::vm::NativeFn,
        /// Own properties, e.g. `Promise.resolve`.
        props: Vec<(String, Value, Attr)>,
    },
}

/// Heap of objects referenced by [`ObjId`].
#[derive(Debug, Default)]
pub struct Heap {
    /// Bytes ever given to array buffers.
    pub(crate) buffer_bytes: usize,
    pub(crate) objects: Vec<Option<Object>>,
    /// Objects that take no new properties.
    pub(crate) sealed: alloc::collections::BTreeSet<ObjId>,
    /// Slots freed by the collector, ready to be handed out again.
    free: Vec<ObjId>,
    /// Natives handed out as array methods, kept alive by the collector.
    array_methods: Vec<(String, ObjId)>,
    /// Natives handed out as string methods.
    string_methods: Vec<(String, ObjId)>,
    /// Natives handed out as number methods.
    number_methods: Vec<(String, ObjId)>,
    /// Natives handed out as function methods.
    function_methods: Vec<(String, ObjId)>,
    /// Natives handed out as regular-expression methods.
    regex_methods: Vec<(String, ObjId)>,
    /// Natives handed out as `Date` methods.
    date_methods: Vec<(String, ObjId)>,
    /// `valueOf`/`toString` handed out to primitive wrappers.
    wrapper_methods: Vec<(String, ObjId)>,
}

impl Heap {
    pub fn new() -> Heap {
        let mut heap = Heap {
            buffer_bytes: 0,
            objects: Vec::new(),
            free: Vec::new(),
            sealed: Default::default(),
            array_methods: Vec::new(),
            string_methods: Vec::new(),
            number_methods: Vec::new(),
            function_methods: Vec::new(),
            regex_methods: Vec::new(),
            date_methods: Vec::new(),
            wrapper_methods: Vec::new(),
        };
        for (name, function) in crate::stdlib::date_methods() {
            let id = heap.alloc(Object::Native {
                name: String::from(*name),
                function: *function,
                props: Vec::new(),
            });
            heap.date_methods.push((String::from(*name), id));
        }
        for (name, function) in crate::stdlib::wrapper_methods() {
            let id = heap.alloc(Object::Native {
                name: String::from(*name),
                function: *function,
                props: Vec::new(),
            });
            heap.wrapper_methods.push((String::from(*name), id));
        }
        for (name, function) in crate::stdlib::regex_methods() {
            let id = heap.alloc(Object::Native {
                name: String::from(*name),
                function: *function,
                props: Vec::new(),
            });
            heap.regex_methods.push((String::from(*name), id));
        }
        for (name, function) in crate::stdlib::array_methods() {
            let id = heap.alloc(Object::Native {
                name: String::from(*name),
                function: *function,
                props: Vec::new(),
            });
            heap.array_methods.push((String::from(*name), id));
        }
        for (name, function) in crate::stdlib::string_methods() {
            let id = heap.alloc(Object::Native {
                name: String::from(*name),
                function: *function,
                props: Vec::new(),
            });
            heap.string_methods.push((String::from(*name), id));
        }
        for (name, function) in crate::stdlib::function_methods() {
            let id = heap.alloc(Object::Native {
                name: String::from(*name),
                function: *function,
                props: Vec::new(),
            });
            heap.function_methods.push((String::from(*name), id));
        }
        for (name, function) in crate::stdlib::number_methods() {
            let id = heap.alloc(Object::Native {
                name: String::from(*name),
                function: *function,
                props: Vec::new(),
            });
            heap.number_methods.push((String::from(*name), id));
        }
        heap
    }

    /// Cached native method for arrays, if the standard library has it.
    pub fn date_method(&self, name: &str) -> Option<Value> {
        self.date_methods
            .iter()
            .find(|(method, _)| method == name)
            .map(|(_, id)| Value::Object(*id))
    }

    pub fn wrapper_method(&self, name: &str) -> Option<Value> {
        self.wrapper_methods
            .iter()
            .find(|(method, _)| method == name)
            .map(|(_, id)| Value::Object(*id))
    }

    /// The primitive a `new String`/`new Number`/`new Boolean` wraps.
    pub fn primitive_of(&self, id: ObjId) -> Option<Value> {
        match self.get(id) {
            Some(Object::Plain(plain)) => plain
                .props
                .iter()
                .find(|(name, ..)| name == "$prim")
                .map(|(_, value, _)| value.clone()),
            _ => None,
        }
    }

    /// Install an internal property that never shows up in enumerations.
    pub fn set_hidden_property(&mut self, id: ObjId, key: &str, value: Value) {
        if let Some(Object::Plain(plain)) = self.get_mut(id) {
            if let Some((_, slot, attr)) = plain.props.iter_mut().find(|(name, ..)| name == key) {
                *slot = value;
                *attr = Attr::hidden();
            } else {
                plain.props.push((String::from(key), value, Attr::hidden()));
            }
        }
    }

    pub fn regex_method(&self, name: &str) -> Option<Value> {
        self.regex_methods
            .iter()
            .find(|(method, _)| method == name)
            .map(|(_, id)| Value::Object(*id))
    }

    pub fn array_method(&self, name: &str) -> Option<Value> {
        self.array_methods
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, id)| Value::Object(*id))
    }

    /// Cached native method for strings.
    pub fn string_method(&self, name: &str) -> Option<Value> {
        self.string_methods
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, id)| Value::Object(*id))
    }

    /// Cached native method for functions.
    pub fn function_method(&self, name: &str) -> Option<Value> {
        self.function_methods
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, id)| Value::Object(*id))
    }

    /// Cached native method for numbers.
    pub fn number_method(&self, name: &str) -> Option<Value> {
        self.number_methods
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, id)| Value::Object(*id))
    }

    fn set_typed(&mut self, id: ObjId, key: &str, value: Value) {
        if let Some(index) = array_index(key)
            && let Some(Object::Typed(view)) = self.get(id)
        {
            // shortcut: a value of the wrong type is dropped, not thrown.
            let _ = view.set(index, &value, self);
        } else if let Some(Object::Typed(view)) = self.get_mut(id) {
            view.props.retain(|(own, _)| own != key);
            view.props.push((String::from(key), value));
        }
    }

    /// The raw elements of an array, for the standard library.
    pub fn array_mut(&mut self, id: ObjId) -> Option<&mut Vec<Value>> {
        match self.get_mut(id) {
            Some(Object::Array(elements)) => Some(elements),
            _ => None,
        }
    }

    pub fn alloc(&mut self, object: Object) -> ObjId {
        if let Some(id) = self.free.pop() {
            self.sealed.remove(&id);
            self.objects[id as usize] = Some(object);
            return id;
        }
        self.objects.push(Some(object));
        (self.objects.len() - 1) as ObjId
    }

    /// Objects still alive, i.e. slots that are not holes.
    pub fn live_len(&self) -> usize {
        self.objects.iter().filter(|slot| slot.is_some()).count()
    }

    /// Mark and sweep. `roots` are the values the host still needs; everything
    /// reachable from them survives, the rest is freed and its slot reused.
    pub fn collect(&mut self, roots: &[Value]) -> usize {
        let mut marks = alloc::vec![false; self.objects.len()];
        let mut work: Vec<ObjId> = Vec::new();
        let mut envs: Vec<Rc<ScopeEnv>> = Vec::new();
        for value in roots {
            if let Value::Object(id) = value {
                work.push(*id);
            }
        }
        // The method cache is permanent: those natives are always roots.
        for (_, id) in self
            .array_methods
            .iter()
            .chain(self.string_methods.iter())
            .chain(self.number_methods.iter())
            .chain(self.function_methods.iter())
            .chain(self.regex_methods.iter())
            .chain(self.date_methods.iter())
            .chain(self.wrapper_methods.iter())
        {
            work.push(*id);
        }
        loop {
            while let Some(id) = work.pop() {
                let index = id as usize;
                if index >= marks.len() || marks[index] {
                    continue;
                }
                marks[index] = true;
                match &self.objects[index] {
                    Some(Object::Plain(plain)) => {
                        for (_, value, _) in &plain.props {
                            if let Value::Object(child) = value {
                                work.push(*child);
                            }
                        }
                        // Accessors are values too: a getter left unmarked
                        // would be freed and its slot reused, so reading the
                        // property later would call whatever object took it.
                        for (_, value) in plain.getters.iter().chain(plain.setters.iter()) {
                            if let Value::Object(child) = value {
                                work.push(*child);
                            }
                        }
                        if let Some(proto) = plain.prototype {
                            work.push(proto);
                        }
                    }
                    Some(Object::Array(elements)) => {
                        for value in elements {
                            if let Value::Object(child) = value {
                                work.push(*child);
                            }
                        }
                    }
                    Some(Object::Function {
                        env: Some(env),
                        props,
                        ..
                    }) => {
                        envs.push(env.clone());
                        for (_, value, _) in props {
                            if let Value::Object(child) = value {
                                work.push(*child);
                            }
                        }
                    }
                    Some(Object::Function { props, .. }) => {
                        for (_, value, _) in props {
                            if let Value::Object(child) = value {
                                work.push(*child);
                            }
                        }
                    }
                    Some(Object::Buffer { proto, .. }) => work.push(*proto),
                    Some(Object::Proxy {
                        target, handler, ..
                    }) => work.extend([Some(*target), *handler].into_iter().flatten()),
                    Some(Object::Typed(view)) => {
                        work.extend([view.buffer, view.proto]);
                        for (_, value) in &view.props {
                            if let Value::Object(child) = value {
                                work.push(*child);
                            }
                        }
                    }
                    Some(Object::Native { props, .. }) => {
                        for (_, value, _) in props {
                            if let Value::Object(child) = value {
                                work.push(*child);
                            }
                        }
                    }
                    _ => {}
                }
            }
            match envs.pop() {
                Some(env) => {
                    for value in env.values.borrow().iter() {
                        if let Value::Object(id) = value {
                            work.push(*id);
                        }
                    }
                    if let Some(parent) = &env.parent {
                        envs.push(parent.clone());
                    }
                }
                None => break,
            }
        }

        let mut collected = 0;
        for (index, slot) in self.objects.iter_mut().enumerate() {
            if slot.is_some() && !marks[index] {
                *slot = None;
                self.free.push(index as ObjId);
                collected += 1;
            }
        }
        collected
    }

    pub fn get(&self, id: ObjId) -> Option<&Object> {
        self.objects.get(id as usize).and_then(|slot| slot.as_ref())
    }

    pub fn get_mut(&mut self, id: ObjId) -> Option<&mut Object> {
        self.objects
            .get_mut(id as usize)
            .and_then(|slot| slot.as_mut())
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    pub fn alloc_plain(&mut self) -> ObjId {
        self.alloc(Object::Plain(PlainObject::new()))
    }

    /// Install a `get`/`set` accessor on a plain object.
    pub fn define_accessor(&mut self, id: ObjId, key: &str, function: Value, getter: bool) {
        if let Some(Object::Plain(object)) = self
            .objects
            .get_mut(id as usize)
            .and_then(|slot| slot.as_mut())
        {
            let list = if getter {
                &mut object.getters
            } else {
                &mut object.setters
            };
            if let Some((_, slot)) = list.iter_mut().find(|(name, _)| name == key) {
                *slot = function;
            } else {
                list.push((String::from(key), function));
            }
        }
    }

    pub fn getter(&self, id: ObjId, key: &str) -> Option<Value> {
        match self.get(id) {
            Some(Object::Plain(object)) => object
                .getters
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, function)| function.clone()),
            _ => None,
        }
    }

    pub fn setter(&self, id: ObjId, key: &str) -> Option<Value> {
        match self.get(id) {
            Some(Object::Plain(object)) => object
                .setters
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, function)| function.clone()),
            _ => None,
        }
    }

    /// Whether an ordinary assignment would be kept.
    pub fn is_writable(&self, id: ObjId, key: &str) -> bool {
        match self.get(id) {
            Some(Object::Plain(object)) => match object.props.iter().find(|(name, ..)| name == key)
            {
                Some((_, _, attr)) => attr.writable,
                None => true,
            },
            _ => true,
        }
    }

    /// Give a plain object a prototype, for `new F()`.
    pub fn set_prototype(&mut self, id: ObjId, prototype: ObjId) {
        if let Some(Object::Plain(object)) = self
            .objects
            .get_mut(id as usize)
            .and_then(|slot| slot.as_mut())
        {
            object.prototype = Some(prototype);
        }
    }

    pub fn alloc_array(&mut self, elements: Vec<Value>) -> ObjId {
        self.alloc(Object::Array(elements))
    }

    /// Read `object[key]`, following the prototype chain of plain objects.
    pub fn get_property(&self, id: ObjId, key: &str) -> Value {
        let mut current = Some(id);
        let mut depth = 0;
        while let Some(object_id) = current {
            depth += 1;
            if depth > 1000 {
                break;
            }
            match self.get(object_id) {
                Some(Object::Plain(plain)) => {
                    if let Some((_, value, _)) = plain.props.iter().find(|(name, ..)| name == key) {
                        return value.clone();
                    }
                    // Only once the prototype chain has nothing of its own.
                    if plain.prototype.is_none() && (key == "toString" || key == "hasOwnProperty") {
                        return self.wrapper_method("@@object").unwrap_or(Value::Undefined);
                    }
                    if let Some(primitive) = plain.props.iter().find(|(name, ..)| name == "$prim") {
                        match &primitive.1 {
                            Value::Str(text) => {
                                if key == "length" {
                                    return Value::Number(text.chars().count() as f64);
                                }
                                if key == "valueOf" || key == "toString" {
                                    return self.wrapper_method(key).unwrap_or(Value::Undefined);
                                }
                                if let Some(index) = array_index(key) {
                                    return text
                                        .chars()
                                        .nth(index)
                                        .map(|character| {
                                            Value::Str(Rc::from(character.to_string().as_str()))
                                        })
                                        .unwrap_or(Value::Undefined);
                                }
                                if let Some(method) = self.string_method(key) {
                                    return method;
                                }
                            }
                            Value::Number(_) => {
                                if key == "valueOf" || key == "toString" {
                                    return self.wrapper_method(key).unwrap_or(Value::Undefined);
                                }
                                if let Some(method) = self.number_method(key) {
                                    return method;
                                }
                            }
                            Value::Bool(_) if (key == "valueOf" || key == "toString") => {
                                return self.wrapper_method(key).unwrap_or(Value::Undefined);
                            }
                            _ => {}
                        }
                    }
                    current = plain.prototype;
                }
                Some(Object::Buffer { data, proto }) => {
                    if key == "byteLength" {
                        return Value::Number(data.borrow().len() as f64);
                    }
                    current = Some(*proto);
                }
                Some(Object::Typed(view)) => {
                    let view_only = view.kind == crate::typed::Kind::View;
                    match key {
                        "length" if !view_only => return Value::Number(view.len as f64),
                        "byteLength" => {
                            return Value::Number((view.len * view.kind.size()) as f64);
                        }
                        "byteOffset" => return Value::Number(view.offset as f64),
                        "buffer" => return Value::Object(view.buffer),
                        _ => {}
                    }
                    if !view_only && let Some(index) = array_index(key) {
                        return view.get(index).unwrap_or(Value::Undefined);
                    }
                    if let Some((_, value)) = view.props.iter().find(|(own, _)| own == key) {
                        return value.clone();
                    }
                    if !view_only
                        && crate::typed::SHARED.contains(&key)
                        && let Some(method) = self.array_method(key)
                    {
                        return method;
                    }
                    current = Some(view.proto);
                }
                Some(Object::Array(elements)) => {
                    if key == "length" {
                        return Value::Number(elements.len() as f64);
                    }
                    if let Some(index) = array_index(key) {
                        return elements.get(index).cloned().unwrap_or(Value::Undefined);
                    }
                    if let Some(method) = self.array_method(key) {
                        return method;
                    }
                    return Value::Undefined;
                }
                Some(Object::Function { proto, props, .. }) => {
                    if let Some((_, value, _)) = props.iter().find(|(own, ..)| own == key) {
                        return value.clone();
                    }
                    if let Some(method) = self.function_method(key) {
                        return method;
                    }
                    return match key {
                        "length" => Value::Number(proto.chunk.n_params as f64),
                        "name" => match &proto.chunk.name {
                            Some(name) => Value::Str(Rc::from(name.as_str())),
                            None => Value::Str(Rc::from("")),
                        },
                        _ => Value::Undefined,
                    };
                }
                Some(Object::Symbol { description, .. }) => {
                    return match key {
                        "description" => Value::Str(Rc::from(description.as_str())),
                        "toString" => self.function_method("toString").unwrap_or(Value::Undefined),
                        _ => Value::Undefined,
                    };
                }
                Some(Object::Date { time }) => {
                    return match key {
                        "getTime" | "valueOf" | "getUTCFullYear" | "getFullYear"
                        | "getUTCMonth" | "getMonth" | "getUTCDate" | "getDate" | "getUTCDay"
                        | "getDay" | "getUTCHours" | "getHours" | "getUTCMinutes"
                        | "getMinutes" | "getUTCSeconds" | "getSeconds" | "getUTCMilliseconds"
                        | "getMilliseconds" | "toISOString" | "toJSON" | "toString" => {
                            let _ = time;
                            self.date_method(key).unwrap_or(Value::Undefined)
                        }
                        _ => Value::Undefined,
                    };
                }
                Some(Object::RegExp { regex, last_index }) => {
                    return match key {
                        "source" => Value::Str(Rc::from(regex.source())),
                        "flags" => Value::Str(Rc::from(regex.flags())),
                        "global" => Value::Bool(regex.is_global()),
                        "sticky" => Value::Bool(regex.is_sticky()),
                        "ignoreCase" => Value::Bool(regex.is_case_insensitive()),
                        "lastIndex" => Value::Number(*last_index as f64),
                        other => self.regex_method(other).unwrap_or(Value::Undefined),
                    };
                }
                Some(Object::Error { name, message }) => {
                    return match key {
                        "name" => Value::Str(Rc::from(name.as_str())),
                        "message" => Value::Str(Rc::from(message.as_str())),
                        _ => Value::Undefined,
                    };
                }
                Some(Object::Native { name, props, .. }) => {
                    if let Some((_, value, _)) = props.iter().find(|(own, ..)| own == key) {
                        return value.clone();
                    }
                    return match key {
                        "name" => Value::Str(Rc::from(name.as_str())),
                        _ => Value::Undefined,
                    };
                }
                // Traps need the engine; see `Engine::get_property`.
                Some(Object::Proxy { .. }) => return Value::Undefined,
                None => return Value::Undefined,
            }
        }
        Value::Undefined
    }

    /// Write `object[key] = value`.
    pub fn set_property(&mut self, id: ObjId, key: &str, value: Value) {
        if self.sealed.contains(&id) && self.attributes(id, key).is_none() {
            return;
        }
        if matches!(self.get(id), Some(Object::Typed(_))) {
            self.set_typed(id, key, value);
            return;
        }
        match self.get_mut(id) {
            Some(Object::Symbol { .. } | Object::Proxy { .. }) => {}
            Some(Object::Date { .. } | Object::Buffer { .. } | Object::Typed(_)) => {}
            Some(Object::RegExp { last_index, .. }) => {
                if key == "lastIndex"
                    && let Value::Number(number) = value
                {
                    *last_index = if number < 0.0 { 0 } else { number as usize };
                }
            }
            Some(Object::Plain(plain)) => {
                if let Some((_, slot, attr)) = plain.props.iter_mut().find(|(name, ..)| name == key)
                {
                    if attr.writable {
                        *slot = value;
                    }
                } else {
                    plain.props.push((String::from(key), value, Attr::data()));
                }
            }
            Some(Object::Array(elements)) => {
                if key == "length" {
                    if let Value::Number(length) = value {
                        let length = if length.is_nan() || length < 0.0 {
                            0
                        } else {
                            length as usize
                        };
                        elements.resize(length, Value::Undefined);
                    }
                    return;
                }
                if let Some(index) = array_index(key) {
                    if index >= elements.len() {
                        elements.resize(index + 1, Value::Undefined);
                    }
                    elements[index] = value;
                }
            }
            Some(Object::Native { props, .. }) => {
                if let Some((_, slot, attr)) = props.iter_mut().find(|(name, ..)| name == key) {
                    if attr.writable {
                        *slot = value;
                    }
                } else {
                    props.push((String::from(key), value, Attr::data()));
                }
            }
            Some(Object::Function { props, .. }) => {
                if let Some((_, slot, attr)) = props.iter_mut().find(|(own, ..)| own == key) {
                    if attr.writable {
                        *slot = value;
                    }
                } else {
                    props.push((String::from(key), value, Attr::data()));
                }
            }
            // `Error#name` and `Error#message` are ordinary writable own
            // properties in JavaScript, and pages rely on that (a host can
            // report a `NotSupportedError` by renaming an `Error`).
            Some(Object::Error { name, message }) => match (key, value) {
                ("name", Value::Str(text)) => *name = String::from(&*text),
                ("message", Value::Str(text)) => *message = String::from(&*text),
                _ => {}
            },
            None => {}
        }
    }

    /// Change the attributes of an existing own property.
    pub fn set_attributes(&mut self, id: ObjId, key: &str, attr: Attr) -> bool {
        match self.get_mut(id) {
            Some(Object::Plain(plain)) => {
                if let Some((_, _, slot)) = plain.props.iter_mut().find(|(name, ..)| name == key) {
                    *slot = attr;
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Attributes of an own property, if it has one.
    pub fn attributes(&self, id: ObjId, key: &str) -> Option<Attr> {
        match self.get(id) {
            Some(Object::Plain(plain)) => plain
                .props
                .iter()
                .find(|(name, ..)| name == key)
                .map(|(_, _, attr)| *attr),
            _ => None,
        }
    }

    pub fn delete_property(&mut self, id: ObjId, key: &str) -> bool {
        match self.get_mut(id) {
            Some(Object::Plain(plain)) => {
                let removable = plain
                    .props
                    .iter()
                    .find(|(name, ..)| name == key)
                    .map(|(_, _, attr)| attr.configurable)
                    .unwrap_or(false);
                if !removable {
                    return false;
                }
                let before = plain.props.len();
                plain.props.retain(|(name, ..)| name != key);
                plain.props.len() != before
            }
            Some(Object::Array(elements)) => {
                if let Some(index) = array_index(key)
                    && index < elements.len()
                {
                    elements[index] = Value::Undefined;
                }
                true
            }
            _ => true,
        }
    }

    /// Own enumerable keys, in insertion order (array indices included).
    pub fn own_keys(&self, id: ObjId) -> Vec<String> {
        match self.get(id) {
            Some(Object::Plain(plain)) => plain
                .props
                .iter()
                .filter(|(_, _, attr)| attr.enumerable)
                .map(|(key, _, _)| key.clone())
                // Symbol keys (and other internal "@@" keys) never show up in
                // `for…in` or `Object.keys`.
                .filter(|key| !key.starts_with("@@"))
                .collect(),
            Some(Object::Array(elements)) => {
                (0..elements.len()).map(|index| index.to_string()).collect()
            }
            Some(Object::Typed(view)) if view.kind != crate::typed::Kind::View => {
                (0..view.len).map(|index| index.to_string()).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Elements of an array, for spread and iteration.
    pub fn array_elements(&self, id: ObjId) -> Option<Vec<Value>> {
        match self.get(id) {
            Some(Object::Array(elements)) => Some(elements.clone()),
            Some(Object::Typed(view)) if view.kind != crate::typed::Kind::View => {
                Some(view.values())
            }
            _ => None,
        }
    }
}

/// `"12"` is an array index; `"1.2"`, `"-1"` and `"01"` are not.
pub fn array_index(key: &str) -> Option<usize> {
    if key.is_empty() || key.len() > 10 {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    let mut value = 0usize;
    for c in key.chars() {
        if !c.is_ascii_digit() {
            return None;
        }
        value = value * 10 + (c as u8 - b'0') as usize;
    }
    Some(value)
}

impl Value {
    pub fn str(value: &str) -> Value {
        Value::Str(Rc::from(value))
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Null | Value::Undefined)
    }

    pub fn truthy(&self) -> bool {
        match self {
            Value::Undefined | Value::Null | Value::Tdz => false,
            Value::Bool(value) => *value,
            Value::Number(value) => *value != 0.0 && !value.is_nan(),
            Value::BigInt(value) => **value != 0,
            Value::Str(value) => !value.is_empty(),
            Value::Object(_) => true,
        }
    }

    /// `typeof`, as the language defines it.
    pub fn typeof_str(&self, heap: &Heap) -> &'static str {
        match self {
            Value::Undefined | Value::Tdz => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::BigInt(_) => "bigint",
            Value::Str(_) => "string",
            Value::Object(id) => match heap.get(*id) {
                Some(Object::Function { .. }) | Some(Object::Native { .. }) => "function",
                Some(Object::Proxy { target, .. }) => Value::Object(*target).typeof_str(heap),
                Some(Object::Symbol { .. }) => "symbol",
                _ => "object",
            },
        }
    }

    pub fn to_number(&self, heap: &Heap) -> Result<f64, JsError> {
        match self {
            Value::Undefined | Value::Tdz => Ok(f64::NAN),
            Value::Null => Ok(0.0),
            Value::Bool(value) => Ok(if *value { 1.0 } else { 0.0 }),
            Value::Number(value) => Ok(*value),
            Value::BigInt(_) => Err(JsError::new(
                "TypeError: cannot convert a BigInt to a number",
                0,
                0,
            )),
            Value::Str(value) => Ok(string_to_number(value)),
            Value::Object(id) => match heap.get(*id) {
                Some(Object::Date { time }) => Ok(*time),
                Some(Object::Array(elements)) => match elements.len() {
                    0 => Ok(0.0),
                    1 => elements[0].to_number(heap),
                    _ => Ok(f64::NAN),
                },
                Some(_) => match heap.primitive_of(*id) {
                    Some(primitive) => primitive.to_number(heap),
                    None => Ok(f64::NAN),
                },
                None => Ok(f64::NAN),
            },
        }
    }

    pub fn to_js_string(&self, heap: &Heap) -> String {
        match self {
            Value::Undefined | Value::Tdz => String::from("undefined"),
            Value::Null => String::from("null"),
            Value::Bool(value) => String::from(if *value { "true" } else { "false" }),
            Value::Number(value) => number_to_string(*value),
            Value::BigInt(value) => value.to_string(),
            Value::Str(value) => value.to_string(),
            Value::Object(id) => match heap.get(*id) {
                Some(Object::Symbol { description, .. }) => {
                    alloc::format!("Symbol({description})")
                }
                Some(Object::RegExp { regex, .. }) => {
                    crate::regex::describe(regex.source(), regex.flags())
                }
                Some(Object::Date { time }) => crate::stdlib::date_iso(*time),
                Some(Object::Plain(plain)) => {
                    match plain.props.iter().find(|(name, ..)| name == "$prim") {
                        Some((_, primitive, _)) => primitive.to_js_string(heap),
                        None => String::from("[object Object]"),
                    }
                }
                Some(Object::Array(elements)) => {
                    let mut out = String::new();
                    for (index, element) in elements.iter().enumerate() {
                        if index > 0 {
                            out.push(',');
                        }
                        if !element.is_nullish() {
                            out.push_str(&element.to_js_string(heap));
                        }
                    }
                    out
                }
                Some(Object::Typed(view)) if view.kind != crate::typed::Kind::View => {
                    crate::typed::to_text(view, heap)
                }
                Some(Object::Function { proto, .. }) => {
                    let name = proto.chunk.name.clone().unwrap_or_default();
                    alloc::format!("function {}() {{ [native code] }}", name)
                }
                Some(Object::Error { name, message }) => {
                    if message.is_empty() {
                        name.clone()
                    } else {
                        alloc::format!("{}: {}", name, message)
                    }
                }
                Some(Object::Native { name, .. }) => {
                    alloc::format!("function {}() {{ [native code] }}", name)
                }
                _ => String::from("[object Object]"),
            },
        }
    }

    pub fn to_int32(&self, heap: &Heap) -> i32 {
        match self.to_number(heap) {
            Ok(number) => {
                if !number.is_finite() {
                    0
                } else {
                    let truncated = crate::math::trunc(number);
                    let modulo = truncated % 4294967296.0;
                    if modulo >= 2147483648.0 {
                        (modulo - 4294967296.0) as i32
                    } else if modulo < -2147483648.0 {
                        (modulo + 4294967296.0) as i32
                    } else {
                        modulo as i32
                    }
                }
            }
            Err(_) => 0,
        }
    }

    pub fn to_uint32(&self, heap: &Heap) -> u32 {
        self.to_int32(heap) as u32
    }

    /// Property key used by `object[key]`.
    pub fn to_property_key(&self, heap: &Heap) -> String {
        match self {
            Value::Number(value) => number_to_string(*value),
            Value::Str(value) => value.to_string(),
            Value::Object(id) => match heap.get(*id) {
                Some(Object::Symbol { key, .. }) => key.clone(),
                _ => self.to_js_string(heap),
            },
            other => other.to_js_string(heap),
        }
    }
}

/// Shortest representation of a number, following the language rules where
/// they differ from Rust's (`-0`, `Infinity`, exponent form).
pub fn number_to_string(value: f64) -> String {
    if value.is_nan() {
        return String::from("NaN");
    }
    if value == f64::INFINITY {
        return String::from("Infinity");
    }
    if value == f64::NEG_INFINITY {
        return String::from("-Infinity");
    }
    if value == 0.0 {
        return String::from("0");
    }
    let magnitude = if value < 0.0 { -value } else { value };
    if magnitude >= 1.0e21 || magnitude < 1.0e-6 {
        let formatted = alloc::format!("{:e}", value);
        if let Some(position) = formatted.find('e') {
            let (mantissa, exponent) = formatted.split_at(position);
            let exponent = &exponent[1..];
            if exponent.starts_with('-') {
                return alloc::format!("{}e{}", mantissa, exponent);
            }
            return alloc::format!("{}e+{}", mantissa, exponent);
        }
        return formatted;
    }
    alloc::format!("{}", value)
}

/// `Number(string)` semantics, including the radix prefixes.
pub fn string_to_number(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    let (sign, rest) = if let Some(rest) = trimmed.strip_prefix('-') {
        (-1.0, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (1.0, rest)
    } else {
        (1.0, trimmed)
    };
    if rest.eq_ignore_ascii_case("infinity") {
        return sign * f64::INFINITY;
    }
    for (prefix, radix) in [
        ("0x", 16u32),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = rest.strip_prefix(prefix) {
            return sign * parse_radix(digits, radix);
        }
    }
    parse_decimal(rest) * sign
}

fn parse_radix(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() {
        return f64::NAN;
    }
    let mut value = 0.0f64;
    for c in digits.chars() {
        let digit = match c.to_digit(radix) {
            Some(digit) => digit,
            None => return f64::NAN,
        };
        value = value * radix as f64 + digit as f64;
    }
    value
}

fn parse_decimal(text: &str) -> f64 {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    let mut value = 0.0f64;
    let mut digits = 0usize;
    let mut fraction_digits = 0i32;
    let mut seen_dot = false;

    while index < bytes.len() {
        let c = bytes[index] as char;
        if c.is_ascii_digit() {
            value = value * 10.0 + (c as u8 - b'0') as f64;
            digits += 1;
            if seen_dot {
                fraction_digits += 1;
            }
            index += 1;
        } else if c == '.' && !seen_dot {
            seen_dot = true;
            index += 1;
        } else {
            break;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    let mut exponent = 0i32;
    if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
        index += 1;
        let mut negative = false;
        if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
            negative = bytes[index] == b'-';
            index += 1;
        }
        let mut exponent_digits = 0usize;
        while index < bytes.len() {
            let c = bytes[index] as char;
            if !c.is_ascii_digit() {
                break;
            }
            exponent = (exponent * 10 + (c as u8 - b'0') as i32).min(1_000_000);
            exponent_digits += 1;
            index += 1;
        }
        if exponent_digits == 0 {
            return f64::NAN;
        }
        if negative {
            exponent = -exponent;
        }
    }
    if index != bytes.len() {
        return f64::NAN;
    }
    scale_by_power_of_ten(value, exponent - fraction_digits)
}

fn scale_by_power_of_ten(value: f64, exponent: i32) -> f64 {
    if exponent == 0 || value == 0.0 {
        return value;
    }
    let negative = exponent < 0;
    let mut remaining = if negative { -exponent } else { exponent };
    let mut factor = 10.0f64;
    let mut scale = 1.0f64;
    while remaining > 0 {
        if remaining & 1 == 1 {
            scale *= factor;
        }
        factor *= factor;
        remaining >>= 1;
    }
    if negative {
        value / scale
    } else {
        value * scale
    }
}

/// How two values order when at least one is a BigInt; `None` if they do not
/// (`NaN`, or text that is not an integer).
pub(crate) fn big_order(
    left: &Value,
    right: &Value,
    heap: &Heap,
) -> Result<Option<core::cmp::Ordering>, JsError> {
    use crate::bigint::{compare_number, parse};
    Ok(match (left, right) {
        (Value::BigInt(a), Value::BigInt(b)) => Some(a.cmp(b)),
        (Value::BigInt(a), Value::Str(_) | Value::Object(_)) => {
            parse(&right.to_js_string(heap)).map(|b| (**a).cmp(&b))
        }
        (Value::BigInt(a), _) => compare_number(**a, right.to_number(heap)?),
        (_, Value::BigInt(_)) => big_order(right, left, heap)?.map(|order| order.reverse()),
        _ => None,
    })
}

/// `a === b`.
pub fn strict_equals(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Undefined, Value::Undefined) => true,
        (Value::Null, Value::Null) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a == b,
        (Value::BigInt(a), Value::BigInt(b)) => a == b,
        (Value::Str(a), Value::Str(b)) => a == b,
        (Value::Object(a), Value::Object(b)) => a == b,
        _ => false,
    }
}

/// `a == b`, with the coercions the language performs.
pub fn loose_equals(left: &Value, right: &Value, heap: &Heap) -> Result<bool, JsError> {
    match (left, right) {
        (Value::BigInt(_), Value::Undefined | Value::Null)
        | (Value::Undefined | Value::Null, Value::BigInt(_)) => Ok(false),
        (Value::BigInt(_), _) | (_, Value::BigInt(_)) => {
            Ok(big_order(left, right, heap)?.is_some_and(|order| order.is_eq()))
        }
        (Value::Undefined, Value::Undefined) => Ok(true),
        (Value::Null, Value::Null) => Ok(true),
        (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => Ok(true),
        (Value::Number(_), Value::Number(_))
        | (Value::Str(_), Value::Str(_))
        | (Value::Bool(_), Value::Bool(_))
        | (Value::Object(_), Value::Object(_)) => Ok(strict_equals(left, right)),
        (Value::Bool(_), _) => loose_equals(&Value::Number(left.to_number(heap)?), right, heap),
        (_, Value::Bool(_)) => loose_equals(left, &Value::Number(right.to_number(heap)?), heap),
        (Value::Number(_), Value::Str(_)) => {
            Ok(strict_equals(left, &Value::Number(right.to_number(heap)?)))
        }
        (Value::Str(_), Value::Number(_)) => {
            Ok(strict_equals(&Value::Number(left.to_number(heap)?), right))
        }
        // An object becomes a primitive (its text, for arrays and plain
        // objects) and the comparison starts again.
        (Value::Object(_), _) => loose_equals(
            &Value::Str(Rc::from(left.to_js_string(heap).as_str())),
            right,
            heap,
        ),
        (_, Value::Object(_)) => loose_equals(
            left,
            &Value::Str(Rc::from(right.to_js_string(heap).as_str())),
            heap,
        ),
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn number_formatting() {
        assert_eq!(number_to_string(0.0), "0");
        assert_eq!(number_to_string(-0.0), "0");
        assert_eq!(number_to_string(42.0), "42");
        assert_eq!(number_to_string(-3.5), "-3.5");
        assert_eq!(number_to_string(0.1), "0.1");
        assert_eq!(number_to_string(f64::NAN), "NaN");
        assert_eq!(number_to_string(f64::INFINITY), "Infinity");
        assert_eq!(number_to_string(1.0e21), "1e+21");
        assert_eq!(number_to_string(1.0e-7), "1e-7");
    }

    #[test]
    fn string_to_number_rules() {
        assert_eq!(string_to_number(""), 0.0);
        assert_eq!(string_to_number("   "), 0.0);
        assert_eq!(string_to_number("42"), 42.0);
        assert_eq!(string_to_number(" -3.5 "), -3.5);
        assert_eq!(string_to_number("0x10"), 16.0);
        assert_eq!(string_to_number("0b101"), 5.0);
        assert_eq!(string_to_number("0o17"), 15.0);
        assert_eq!(string_to_number("Infinity"), f64::INFINITY);
        assert_eq!(string_to_number("-Infinity"), f64::NEG_INFINITY);
        assert!(string_to_number("abc").is_nan());
        assert!(string_to_number("12px").is_nan());
        assert!(string_to_number("0x").is_nan());
    }

    #[test]
    fn truthiness() {
        assert!(!Value::Undefined.truthy());
        assert!(!Value::Null.truthy());
        assert!(!Value::Number(0.0).truthy());
        assert!(!Value::Number(f64::NAN).truthy());
        assert!(!Value::str("").truthy());
        assert!(Value::str("0").truthy());
        assert!(Value::Number(-1.0).truthy());
    }

    #[test]
    fn object_properties_and_prototypes() {
        let mut heap = Heap::new();
        let prototype = heap.alloc_plain();
        heap.set_property(prototype, "inherited", Value::Number(7.0));
        let object = heap.alloc_plain();
        if let Some(Object::Plain(plain)) = heap.get_mut(object) {
            plain.prototype = Some(prototype);
        }
        heap.set_property(object, "own", Value::Number(1.0));
        assert_eq!(heap.get_property(object, "own"), Value::Number(1.0));
        assert_eq!(heap.get_property(object, "inherited"), Value::Number(7.0));
        assert_eq!(heap.get_property(object, "missing"), Value::Undefined);
        assert_eq!(heap.own_keys(object), vec![String::from("own")]);
    }

    #[test]
    fn arrays_grow_and_report_length() {
        let mut heap = Heap::new();
        let array = heap.alloc_array(vec![Value::Number(1.0), Value::Number(2.0)]);
        assert_eq!(heap.get_property(array, "length"), Value::Number(2.0));
        heap.set_property(array, "4", Value::str("x"));
        assert_eq!(heap.get_property(array, "length"), Value::Number(5.0));
        assert_eq!(heap.get_property(array, "3"), Value::Undefined);
        assert_eq!(heap.get_property(array, "4"), Value::str("x"));
        heap.set_property(array, "length", Value::Number(1.0));
        assert_eq!(heap.get_property(array, "length"), Value::Number(1.0));
    }

    #[test]
    fn strict_and_loose_equality() {
        let heap = Heap::new();
        assert!(strict_equals(&Value::Number(1.0), &Value::Number(1.0)));
        assert!(!strict_equals(&Value::Number(1.0), &Value::str("1")));
        assert!(!strict_equals(&Value::Number(0.0), &Value::Bool(false)));
        assert!(loose_equals(&Value::Number(1.0), &Value::str("1"), &heap).unwrap());
        assert!(loose_equals(&Value::Null, &Value::Undefined, &heap).unwrap());
        assert!(!loose_equals(&Value::Null, &Value::Number(0.0), &heap).unwrap());
        // NaN is not equal to itself.
        assert!(!strict_equals(
            &Value::Number(f64::NAN),
            &Value::Number(f64::NAN)
        ));
    }

    #[test]
    fn stringification() {
        let mut heap = Heap::new();
        assert_eq!(Value::Null.to_js_string(&heap), "null");
        assert_eq!(Value::Undefined.to_js_string(&heap), "undefined");
        assert_eq!(Value::Bool(true).to_js_string(&heap), "true");
        let array = heap.alloc_array(vec![
            Value::Number(1.0),
            Value::Undefined,
            Value::Null,
            Value::str("x"),
        ]);
        assert_eq!(Value::Object(array).to_js_string(&heap), "1,,,x");
    }
}
