//! The `WebAssembly` JavaScript API over `iron-wasm`. The classes are in
//! `wasm.js`; this is what they cannot do themselves.

use crate::JsError;
use crate::bigint;
use crate::value::{Object, Value};
use crate::vm::{Engine, Hint, NativeFn};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::any::Any;
use core::cell::RefCell;
use iron_wasm as wasm;
use wasm::{Extern, ExternType, Func, FuncType, Memory, PAGE, Trap, Val, ValType};

type ObjId = u32;
type Res = Result<Value, JsError>;

/// Fuel units (calls and loop turns) worth one step of the script budget.
const FUEL_PER_STEP: u64 = 16;
const MAX_EXTERNREFS: usize = 100_000;
/// Indices of `State::ctors`.
const COMPILE: usize = 0;
const LINK: usize = 1;
const RUNTIME: usize = 2;
const MEMORY: usize = 3;
const TABLE: usize = 4;
const GLOBAL: usize = 5;

enum Kind {
    Module(wasm::Module),
    Extern(Extern),
}

#[derive(Default)]
pub(crate) struct State {
    store: wasm::Store,
    /// The fuel given to the running call.
    mark: u64,
    ctors: Vec<Value>,
    /// What each wrapper object stands for.
    kinds: BTreeMap<ObjId, Kind>,
    /// The one JS object of each exported thing; kept alive as long as the page.
    wrappers: BTreeMap<Extern, ObjId>,
    functions: BTreeMap<ObjId, Func>,
    exported: Vec<Func>,
    /// The `ArrayBuffer` of each memory and the length it was made for.
    buffers: BTreeMap<Memory, (ObjId, usize)>,
    externrefs: Vec<Value>,
    externref_ids: BTreeMap<ObjId, u32>,
    /// JS functions the store calls.
    imported: Vec<Value>,
}

impl State {
    pub(crate) fn roots(&self, roots: &mut Vec<Value>) {
        roots.extend(self.ctors.iter().cloned());
        roots.extend(self.wrappers.values().map(|&id| Value::Object(id)));
        roots.extend(self.buffers.values().map(|b| Value::Object(b.0)));
        roots.extend(self.externrefs.iter().cloned());
        roots.extend(self.imported.iter().cloned());
    }
}

/// Forgets modules whose object was just collected.
pub(crate) fn sweep(engine: &mut Engine) {
    if let Some(state) = &mut engine.wasm {
        let heap = &engine.heap;
        state
            .kinds
            .retain(|&id, _| matches!(heap.objects.get(id as usize), Some(Some(_))));
    }
}

fn state(engine: &mut Engine) -> &mut State {
    engine.wasm.get_or_insert_default()
}

pub(crate) fn install(engine: &mut Engine) {
    let limits = wasm::Limits {
        memory_pages: 8192,
        total_pages: 8192,
        instances: 256,
        tables: 256,
        ..wasm::Limits::default()
    };
    state(engine).store = wasm::Store::new(limits);
    let natives: [(&str, NativeFn); 16] = [
        ("init", init),
        ("validate", validate),
        ("module", module),
        ("exports", exports),
        ("imports", imports),
        ("sections", sections),
        ("instantiate", instantiate),
        ("memory", memory),
        ("memoryGrow", memory_grow),
        ("memoryBuffer", memory_buffer),
        ("table", table),
        ("tableGet", table_get),
        ("tableSet", table_set),
        ("tableGrow", table_grow),
        ("tableLength", table_length),
        ("global", global),
    ];
    let object = engine.create_object();
    for (name, function) in natives {
        engine.define_method(&object, name, function);
    }
    engine.define_method(&object, "globalGet", global_get);
    engine.define_method(&object, "globalSet", global_set);
    engine.set_global_value("$iron_wasm", object);
    if let Err(error) = engine.eval(include_str!("wasm.js")) {
        debug_assert!(false, "wasm.js: {error}");
    }
}

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Undefined)
}

/// An integer `wasm.js` has already checked.
fn uint(args: &[Value], i: usize) -> u32 {
    match args.get(i) {
        Some(&Value::Number(n)) => n as u32,
        _ => 0,
    }
}

fn text(engine: &Engine, args: &[Value], i: usize) -> String {
    arg(args, i).to_js_string(&engine.heap)
}

fn type_error(message: &str) -> JsError {
    JsError::new(format!("TypeError: {message}"), 0, 0)
}
fn range_error(message: &str) -> JsError {
    JsError::new(format!("RangeError: {message}"), 0, 0)
}

/// An instance of one of the three `WebAssembly` error classes.
fn error(engine: &mut Engine, class: usize, message: &str) -> JsError {
    let name = ["CompileError", "LinkError", "RuntimeError"][class];
    let object = engine.error_object("Error", message);
    let ctor = state(engine).ctors.get(class).cloned();
    if let (Value::Object(id), Some(Value::Object(ctor))) = (&object, ctor)
        && let Value::Object(prototype) = engine.heap.get_property(ctor, "prototype")
    {
        engine.heap.set_prototype(*id, prototype);
    }
    JsError {
        thrown: Some(object),
        ..JsError::new(format!("{name}: {message}"), 0, 0)
    }
}

fn failure(engine: &mut Engine, e: wasm::Error) -> JsError {
    match e {
        wasm::Error::Compile { .. } => error(engine, COMPILE, &e.to_string()),
        wasm::Error::Link(message) => error(engine, LINK, &message),
        wasm::Error::Trap(t @ Trap::VectorBoundary) => type_error(&t.to_string()),
        wasm::Error::Trap(Trap::Host(e)) => match e.0.downcast::<JsError>() {
            Ok(e) => *e,
            Err(_) => type_error("a host function failed"),
        },
        // The same error as a script that runs too long, which no `catch` stops.
        wasm::Error::Trap(Trap::Interrupted) => JsError::new("execution step limit exceeded", 0, 0),
        wasm::Error::Trap(Trap::StackExhausted) => range_error("Maximum call stack size exceeded"),
        wasm::Error::Trap(t) => error(engine, RUNTIME, &t.to_string()),
    }
}

// ------------------------------------------------------------ running code

/// Gives the store what is left of the script budget of this task.
fn refill(engine: &mut Engine) {
    let left = engine.limits.max_steps.saturating_sub(engine.steps);
    let state = state(engine);
    state.mark = left.saturating_mul(FUEL_PER_STEP);
    state.store.set_fuel(state.mark);
}

fn charge(engine: &mut Engine) {
    let state = state(engine);
    let used = state.mark.saturating_sub(state.store.fuel()) / FUEL_PER_STEP;
    engine.steps = engine.steps.saturating_add(used);
}

/// Runs wasm with the store taken out of the engine, so that imports can get
/// the engine as context and put the store back while JS runs.
fn enter<R>(engine: &mut Engine, run: impl FnOnce(&mut wasm::Store, &mut dyn Any) -> R) -> R {
    refill(engine);
    let mut store = core::mem::take(&mut state(engine).store);
    let result = run(&mut store, engine);
    state(engine).store = store;
    charge(engine);
    detach_grown(engine);
    result
}

/// Detaches the buffers of memories that have grown, with their views.
fn detach_grown(engine: &mut Engine) {
    let state = state(engine);
    let mut stale = Vec::new();
    state.buffers.retain(|&memory, &mut (id, len)| {
        let same = state.store.memory_size(memory) as usize * PAGE == len;
        if !same {
            stale.push(id);
        }
        same
    });
    for buffer in stale {
        let empty = Rc::new(RefCell::new(Vec::new()));
        if let Some(Object::Buffer { data, .. }) = engine.heap.get_mut(buffer) {
            *data = empty.clone();
        }
        engine
            .heap
            .set_hidden_property(buffer, "$detached", Value::Bool(true));
        // shortcut: walks the whole heap, as growing is rare.
        for slot in engine.heap.objects.iter_mut() {
            if let Some(Object::Typed(view)) = slot
                && view.buffer == buffer
            {
                view.data = empty.clone();
                view.len = 0;
            }
        }
    }
}

/// The body of every exported function; `this` is its number.
fn call_export(engine: &mut Engine, this: Value, args: &[Value]) -> Res {
    let Value::Number(n) = this else {
        return Err(type_error("not a WebAssembly function"));
    };
    let state = state(engine);
    let Some(&f) = state.exported.get(n as usize) else {
        return Err(type_error("not a WebAssembly function"));
    };
    let ty = state.store.func_type(f).clone();
    let mut values = Vec::with_capacity(ty.params.len());
    for (i, &t) in ty.params.iter().enumerate() {
        values.push(to_val(engine, &arg(args, i), t)?);
    }
    let out = enter(engine, |store, cx| store.call_with(f, &values, cx))
        .map_err(|e| failure(engine, e))?;
    Ok(match out[..] {
        [] => Value::Undefined,
        [v] => from_val(engine, v),
        _ => {
            let list = out.iter().map(|&v| from_val(engine, v)).collect();
            Value::Object(engine.heap.alloc_array(list))
        }
    })
}

/// A host function that calls `target`.
fn import_function(target: Value, ty: FuncType) -> Rc<wasm::HostFn> {
    Rc::new(move |store, cx, args, out| {
        let Some(engine) = cx.downcast_mut::<Engine>() else {
            return Err(wasm::HostError(Box::new(())));
        };
        core::mem::swap(store, &mut state(engine).store);
        charge(engine);
        detach_grown(engine);
        let result = call_import(engine, &target, &ty, args, out);
        refill(engine);
        core::mem::swap(store, &mut state(engine).store);
        result.map_err(|e| wasm::HostError(Box::new(e)))
    })
}

fn call_import(
    engine: &mut Engine,
    target: &Value,
    ty: &FuncType,
    args: &[Val],
    out: &mut [Val],
) -> Result<(), JsError> {
    let args = args.iter().map(|&v| from_val(engine, v)).collect();
    let result = engine.call_function(target.clone(), Value::Undefined, args)?;
    match ty.results[..] {
        [] => {}
        [t] => out[0] = to_val(engine, &result, t)?,
        _ => {
            let list = engine.iterate_values(&result)?;
            if list.len() != out.len() {
                return Err(type_error("wrong number of results"));
            }
            for ((slot, value), &t) in out.iter_mut().zip(&list).zip(&ty.results) {
                *slot = to_val(engine, value, t)?;
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ values

fn primitive(engine: &mut Engine, value: &Value) -> Res {
    engine
        .to_primitive(value, Hint::Number)
        .map_err(|unwind| engine.js_error(unwind))
}

fn number(engine: &mut Engine, value: &Value) -> Result<f64, JsError> {
    primitive(engine, value)?.to_number(&engine.heap)
}

fn to_val(engine: &mut Engine, value: &Value, ty: ValType) -> Result<Val, JsError> {
    Ok(match ty {
        ValType::I32 => {
            let n = number(engine, value)?;
            // ToInt32; NaN and the infinities give zero.
            let n = if n.is_finite() { n % 4294967296.0 } else { 0.0 };
            Val::I32(n as i64 as i32)
        }
        ValType::I64 => {
            let value = primitive(engine, value)?;
            if matches!(value, Value::Number(_)) {
                return Err(type_error("cannot convert a number to a BigInt"));
            }
            Val::I64(bigint::to_big(&engine.heap, &value)?.low_u64() as i64)
        }
        ValType::F32 => Val::F32(number(engine, value)? as f32),
        ValType::F64 => Val::F64(number(engine, value)?),
        ValType::V128 => return Err(type_error("v128 cannot come from JavaScript")),
        ValType::FuncRef => match value {
            Value::Null => Val::FuncRef(None),
            Value::Object(id) if state(engine).functions.contains_key(id) => {
                Val::FuncRef(state(engine).functions.get(id).copied())
            }
            _ => return Err(type_error("not a WebAssembly function or null")),
        },
        ValType::ExternRef => Val::ExternRef(match value {
            Value::Null => None,
            _ => Some(externref(engine, value)?),
        }),
    })
}

fn externref(engine: &mut Engine, value: &Value) -> Result<u32, JsError> {
    let state = state(engine);
    if let Value::Object(id) = value
        && let Some(&n) = state.externref_ids.get(id)
    {
        return Ok(n);
    }
    // Primitives that repeat, such as `undefined`, share an entry.
    if !matches!(value, Value::Object(_))
        && let Some(n) = state.externrefs.iter().take(64).position(|v| v == value)
    {
        return Ok(n as u32);
    }
    // shortcut: never freed while the page lives; refcount if pages need more.
    if state.externrefs.len() >= MAX_EXTERNREFS {
        return Err(range_error("too many external references"));
    }
    let n = state.externrefs.len() as u32;
    state.externrefs.push(value.clone());
    if let Value::Object(id) = value {
        state.externref_ids.insert(*id, n);
    }
    Ok(n)
}

fn from_val(engine: &mut Engine, value: Val) -> Value {
    match value {
        Val::I32(v) => Value::Number(v.into()),
        Val::I64(v) => bigint::value(i128::from(v)),
        Val::F32(v) => Value::Number(v.into()),
        Val::F64(v) => Value::Number(v),
        // Refused before it gets here.
        Val::V128(_) => Value::Undefined,
        Val::FuncRef(None) | Val::ExternRef(None) => Value::Null,
        Val::FuncRef(Some(f)) => wrap(engine, Extern::Func(f)),
        Val::ExternRef(Some(n)) => arg(&state(engine).externrefs, n as usize),
    }
}

/// The JS object of an exported thing, always the same one.
fn wrap(engine: &mut Engine, item: Extern) -> Value {
    if let Some(&id) = state(engine).wrappers.get(&item) {
        return Value::Object(id);
    }
    let id = match item {
        Extern::Func(f) => function_object(engine, f),
        _ => {
            let class = match item {
                Extern::Memory(_) => MEMORY,
                Extern::Table(_) => TABLE,
                _ => GLOBAL,
            };
            let id = engine.heap.alloc_plain();
            if let Some(&Value::Object(ctor)) = state(engine).ctors.get(class)
                && let Value::Object(prototype) = engine.heap.get_property(ctor, "prototype")
            {
                engine.heap.set_prototype(id, prototype);
            }
            state(engine).kinds.insert(id, Kind::Extern(item));
            id
        }
    };
    state(engine).wrappers.insert(item, id);
    Value::Object(id)
}

/// `call_export` bound to the number of `f`, as natives carry no data.
fn function_object(engine: &mut Engine, f: Func) -> ObjId {
    let state = state(engine);
    let n = state.exported.len();
    state.exported.push(f);
    let arity = state.store.func_type(f).params.len();
    let name = n.to_string();
    let target = Value::Object(engine.heap.alloc_native(&name, call_export));
    let id = match crate::vm::bind(engine, target, &[Value::Number(n as f64)]) {
        Ok(Value::Object(id)) => id,
        _ => engine.heap.alloc_plain(),
    };
    if let Some(Object::Native { name: own, .. }) = engine.heap.get_mut(id) {
        *own = name.into();
    }
    engine
        .heap
        .set_hidden_property(id, "$length", Value::Number(arity as f64));
    self::state(engine).functions.insert(id, f);
    id
}

fn this_extern(engine: &mut Engine, args: &[Value]) -> Option<Extern> {
    let Value::Object(id) = arg(args, 0) else {
        return None;
    };
    match state(engine).kinds.get(&id) {
        Some(Kind::Extern(item)) => Some(*item),
        _ => None,
    }
}

macro_rules! receiver {
    ($engine:ident, $args:ident, $variant:ident) => {
        match this_extern($engine, $args) {
            Some(Extern::$variant(handle)) => handle,
            _ => {
                return Err(type_error(concat!(
                    "not a WebAssembly.",
                    stringify!($variant)
                )));
            }
        }
    };
}

/// Makes the object `wasm.js` is constructing stand for `item`.
fn adopt(engine: &mut Engine, args: &[Value], item: Extern) {
    if let Value::Object(id) = arg(args, 0) {
        let state = state(engine);
        state.kinds.insert(id, Kind::Extern(item));
        state.wrappers.insert(item, id);
    }
}

// ----------------------------------------------------------------- natives

fn init(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    state(engine).ctors = args.to_vec();
    Ok(Value::Undefined)
}

/// The bytes of an `ArrayBuffer`, typed array or `DataView`.
fn bytes(engine: &Engine, value: &Value) -> Result<Vec<u8>, JsError> {
    if let Value::Object(id) = value {
        match engine.heap.get(*id) {
            Some(Object::Buffer { data, .. }) => return Ok(data.borrow().clone()),
            Some(Object::Typed(view)) => {
                let len = view.len * view.kind.size();
                let data = view.data.borrow();
                let window = data.get(view.offset..view.offset + len);
                return Ok(window.unwrap_or_default().to_vec());
            }
            _ => {}
        }
    }
    Err(type_error("a BufferSource is needed"))
}

fn validate(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let bytes = bytes(engine, &arg(args, 0))?;
    Ok(Value::Bool(wasm::Module::parse(&bytes).is_ok()))
}

fn module(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let bytes = bytes(engine, &arg(args, 1))?;
    let module = wasm::Module::parse(&bytes).map_err(|e| failure(engine, e))?;
    if let Value::Object(id) = arg(args, 0) {
        state(engine).kinds.insert(id, Kind::Module(module));
    }
    Ok(Value::Undefined)
}

fn module_of(engine: &mut Engine, value: &Value) -> Result<wasm::Module, JsError> {
    if let Value::Object(id) = value
        && let Some(Kind::Module(m)) = state(engine).kinds.get(id)
    {
        return Ok(m.clone());
    }
    Err(type_error("not a WebAssembly.Module"))
}

fn kind_name(ty: &ExternType) -> &'static str {
    match ty {
        ExternType::Func(_) => "function",
        ExternType::Table(_) => "table",
        ExternType::Memory(_) => "memory",
        ExternType::Global(_) => "global",
    }
}

fn exports(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let module = module_of(engine, &arg(args, 0))?;
    let mut list = Vec::new();
    for e in module.exports() {
        let kind = Value::str(kind_name(&e.ty));
        list.push(engine.object(&[("name", Value::str(&e.name)), ("kind", kind)]));
    }
    Ok(Value::Object(engine.heap.alloc_array(list)))
}

fn imports(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let module = module_of(engine, &arg(args, 0))?;
    let mut list = Vec::new();
    for i in module.imports() {
        list.push(engine.object(&[
            ("module", Value::str(&i.module)),
            ("name", Value::str(&i.name)),
            ("kind", Value::str(kind_name(&i.ty))),
        ]));
    }
    Ok(Value::Object(engine.heap.alloc_array(list)))
}

fn sections(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let module = module_of(engine, &arg(args, 0))?;
    let name = text(engine, args, 1);
    let mut list = Vec::new();
    for section in module.custom_sections(&name) {
        let (id, _) = crate::typed::new_buffer(engine, section.to_vec())?;
        list.push(Value::Object(id));
    }
    Ok(Value::Object(engine.heap.alloc_array(list)))
}

fn resolve(engine: &mut Engine, import: &wasm::Import, value: Value) -> Result<Extern, JsError> {
    let id = match value {
        Value::Object(id) => Some(id),
        _ => None,
    };
    let state = state(engine);
    let known = id.and_then(|id| match state.kinds.get(&id) {
        Some(Kind::Extern(item)) => Some(*item),
        _ => state.functions.get(&id).map(|&f| Extern::Func(f)),
    });
    let wrong = |engine: &mut Engine| {
        let message = format!("incompatible import {}.{}", import.module, import.name);
        error(engine, LINK, &message)
    };
    match &import.ty {
        ExternType::Func(ty) => {
            if let Some(item @ Extern::Func(_)) = known {
                return Ok(item);
            }
            if value.typeof_str(&engine.heap) != "function" {
                return Err(wrong(engine));
            }
            let host = import_function(value.clone(), (**ty).clone());
            let state = self::state(engine);
            state.imported.push(value);
            Ok(Extern::Func(state.store.func((**ty).clone(), host)))
        }
        ExternType::Global(ty) => {
            if let Some(item) = known {
                return Ok(item);
            }
            // A plain number or BigInt makes a constant global.
            let fits = match value {
                Value::Number(_) => ty.ty != ValType::I64,
                Value::BigInt(_) => ty.ty == ValType::I64,
                _ => false,
            };
            if ty.mutable || !fits {
                return Err(wrong(engine));
            }
            let v = to_val(engine, &value, ty.ty)?;
            let made = self::state(engine).store.global(*ty, v);
            Ok(Extern::Global(made.map_err(|e| failure(engine, e))?))
        }
        _ => known.ok_or_else(|| wrong(engine)),
    }
}

/// `(module, importObject)`, giving the exports object.
fn instantiate(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let module = module_of(engine, &arg(args, 0))?;
    let object = arg(args, 1);
    let mut externs = Vec::new();
    for import in module.imports() {
        if !matches!(object, Value::Object(_)) {
            return Err(type_error("an import object is needed"));
        }
        let space = engine.read(&object, &import.module)?;
        if !matches!(space, Value::Object(_)) {
            return Err(type_error("an import module is not an object"));
        }
        let value = engine.read(&space, &import.name)?;
        externs.push(resolve(engine, import, value)?);
    }
    let instance = enter(engine, |store, cx| {
        store.instantiate_with(&module, &externs, cx)
    })
    .map_err(|e| failure(engine, e))?;
    let items: Vec<(String, Extern)> = state(engine)
        .store
        .exports(instance)
        .map(|(name, item)| (name.to_string(), item))
        .collect();
    let out = engine.create_object();
    for (name, item) in items {
        let value = wrap(engine, item);
        engine.set_property_value(&out, &name, value);
    }
    Ok(out)
}

fn size_limits(args: &[Value], at: usize) -> wasm::SizeLimits {
    wasm::SizeLimits {
        min: uint(args, at),
        max: (arg(args, at + 1) != Value::Undefined).then(|| uint(args, at + 1)),
    }
}

fn memory(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let limits = size_limits(args, 1);
    if limits.min > 65536 || limits.max.is_some_and(|m| m > 65536 || m < limits.min) {
        return Err(range_error("invalid memory size"));
    }
    let made = state(engine).store.memory(limits);
    let made = made.map_err(|_| range_error("could not allocate memory"))?;
    adopt(engine, args, Extern::Memory(made));
    Ok(Value::Undefined)
}

fn memory_grow(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let memory = receiver!(engine, args, Memory);
    let old = state(engine).store.memory_grow(memory, uint(args, 1));
    let old = old.ok_or_else(|| range_error("could not grow memory"))?;
    // `grow(0)` detaches too.
    if let Some(entry) = state(engine).buffers.get_mut(&memory) {
        entry.1 = usize::MAX;
    }
    detach_grown(engine);
    Ok(Value::Number(old.into()))
}

fn memory_buffer(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let memory = receiver!(engine, args, Memory);
    detach_grown(engine);
    if let Some(&(id, _)) = state(engine).buffers.get(&memory) {
        return Ok(Value::Object(id));
    }
    let data = state(engine).store.memory_data(memory);
    let len = data.borrow().len();
    let proto = match engine.global_value("ArrayBuffer") {
        Value::Object(ctor) => engine.heap.get_property(ctor, "prototype"),
        _ => Value::Undefined,
    };
    let Value::Object(proto) = proto else {
        return Err(type_error("ArrayBuffer is missing"));
    };
    let id = engine.heap.alloc(Object::Buffer { data, proto });
    engine
        .heap
        .set_hidden_property(id, "$wasm", Value::Bool(true));
    state(engine).buffers.insert(memory, (id, len));
    Ok(Value::Object(id))
}

fn value_type(name: &str) -> Option<ValType> {
    Some(match name {
        "i32" => ValType::I32,
        "i64" => ValType::I64,
        "f32" => ValType::F32,
        "f64" => ValType::F64,
        "anyfunc" | "funcref" => ValType::FuncRef,
        "externref" => ValType::ExternRef,
        _ => return None,
    })
}

/// A table element: the argument if it was passed, else the default.
fn element(engine: &mut Engine, args: &[Value], at: usize, ty: ValType) -> Result<Val, JsError> {
    let given = arg(args, at + 1) == Value::Bool(true);
    match ty {
        _ if given => to_val(engine, &arg(args, at), ty),
        ValType::ExternRef => to_val(engine, &Value::Undefined, ty),
        _ => Ok(Val::FuncRef(None)),
    }
}

fn table(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let Some(elem @ (ValType::FuncRef | ValType::ExternRef)) = value_type(&text(engine, args, 1))
    else {
        return Err(type_error("invalid table element type"));
    };
    let limits = size_limits(args, 2);
    let init = element(engine, args, 4, elem)?;
    let made = state(engine)
        .store
        .table(wasm::TableType { elem, limits }, init);
    let made = made.map_err(|_| range_error("invalid table size"))?;
    adopt(engine, args, Extern::Table(made));
    Ok(Value::Undefined)
}

fn table_get(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let table = receiver!(engine, args, Table);
    let value = state(engine).store.table_get(table, uint(args, 1));
    let value = value.ok_or_else(|| range_error("table index is out of bounds"))?;
    Ok(from_val(engine, value))
}

fn table_set(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let table = receiver!(engine, args, Table);
    let ty = state(engine).store.table_elem(table);
    let value = element(engine, args, 2, ty)?;
    let set = state(engine).store.table_set(table, uint(args, 1), value);
    set.map_err(|_| range_error("table index is out of bounds"))?;
    Ok(Value::Undefined)
}

fn table_grow(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let table = receiver!(engine, args, Table);
    let ty = state(engine).store.table_elem(table);
    let value = element(engine, args, 2, ty)?;
    let old = state(engine).store.table_grow(table, uint(args, 1), value);
    let old = old.ok_or_else(|| range_error("could not grow table"))?;
    Ok(Value::Number(old.into()))
}

fn table_length(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let table = receiver!(engine, args, Table);
    Ok(Value::Number(state(engine).store.table_size(table).into()))
}

fn global(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let Some(ty) = value_type(&text(engine, args, 1)) else {
        return Err(type_error("invalid global type"));
    };
    let mutable = arg(args, 2) == Value::Bool(true);
    let value = match (arg(args, 3), ty) {
        (Value::Undefined, ValType::I32) => Val::I32(0),
        (Value::Undefined, ValType::I64) => Val::I64(0),
        (Value::Undefined, ValType::F32) => Val::F32(0.0),
        (Value::Undefined, ValType::F64) => Val::F64(0.0),
        (Value::Undefined, ValType::FuncRef) => Val::FuncRef(None),
        (value, _) => to_val(engine, &value, ty)?,
    };
    let made = state(engine)
        .store
        .global(wasm::GlobalType { ty, mutable }, value);
    let made = made.map_err(|e| failure(engine, e))?;
    adopt(engine, args, Extern::Global(made));
    Ok(Value::Undefined)
}

fn global_get(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let global = receiver!(engine, args, Global);
    let value = state(engine).store.global_get(global);
    if matches!(value, Val::V128(_)) {
        return Err(type_error("v128 cannot go to JavaScript"));
    }
    Ok(from_val(engine, value))
}

fn global_set(engine: &mut Engine, _: Value, args: &[Value]) -> Res {
    let global = receiver!(engine, args, Global);
    let ty = state(engine).store.global_type(global);
    if !ty.mutable {
        return Err(type_error("the global is immutable"));
    }
    let value = to_val(engine, &arg(args, 1), ty.ty)?;
    let set = state(engine).store.global_set(global, value);
    set.map_err(|e| failure(engine, e))?;
    Ok(Value::Undefined)
}
