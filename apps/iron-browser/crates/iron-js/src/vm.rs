//! Stack virtual machine and the public engine entry point.
//!
//! Each frame keeps its own operand stack and environment, so a call is a
//! recursion in Rust rather than a manual frame array. Exception handlers are a
//! stack of `(instruction, stack length)` pairs: a `throw` unwinds the innermost
//! handler of the current frame, and if there is none the frame returns the
//! thrown value to its caller.
//!
//! Two limits keep hostile scripts in check: a step budget and a call-depth
//! limit. Neither can be disabled from JavaScript.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;

use crate::JsError;
use crate::bytecode::{Chunk, Constant, Op};
use crate::math;
use crate::value::{
    Attr, Heap, ObjId, Object, PlainObject, ScopeEnv, Value, loose_equals, strict_equals,
};

/// Resource limits of an [`Engine`].
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_steps: u64,
    pub max_memory: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_steps: 5_000_000,
            max_memory: 100_000,
        }
    }
}

/// Native function callable from JavaScript.
pub type NativeFn = fn(&mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError>;

/// Why a frame stopped before producing a value.
/// A generator body paused at `ip`.
struct GeneratorState {
    chunk: Rc<Chunk>,
    env: Rc<ScopeEnv>,
    ip: usize,
    stack: Vec<Value>,
    handlers: Vec<Handler>,
    /// `yield*` is currently delegating to this iterator.
    delegate: Option<Value>,
    /// Completion that was in progress when the generator was suspended.
    completion: Option<Completion>,
}

#[derive(Clone, Debug)]
struct Handler {
    target: usize,
    stack_len: usize,
    is_finally: bool,
}

/// An abrupt completion travelling through `finally` blocks.
#[derive(Clone, Debug)]
enum Completion {
    Return(Value),
    Throw(Value),
}

pub(crate) enum Unwind {
    /// A JavaScript `throw`.
    Throw(Value),
    /// A problem of the engine itself (syntax, limits, misuse of an opcode).
    Error(JsError),
}

impl From<JsError> for Unwind {
    fn from(error: JsError) -> Unwind {
        match error.thrown {
            Some(value) => Unwind::Throw(value),
            None => Unwind::Error(error),
        }
    }
}

/// Most modules one engine compiles, and their total source.
const MAX_MODULES: usize = 64;
const MAX_MODULE_BYTES: usize = 8 * 1024 * 1024;

/// A JavaScript engine with its own heap and globals.
pub struct Engine {
    pub(crate) heap: Heap,
    globals: Vec<(String, Value)>,
    /// `this` at the top level of a script: the page's `window` when the host
    /// provides one, `undefined` otherwise.
    global_this: Value,
    natives: Vec<(String, NativeFn)>,
    limits: Limits,
    /// Values the host holds across collections.
    pinned: Vec<Value>,
    /// Everything written with `console.log`.
    logs: Vec<String>,
    /// Callbacks waiting to run after the current script.
    microtasks: Vec<Microtask>,
    /// Promise whose executor is running, so `resolve`/`reject` know it.
    /// Timers waiting for the host to let time pass.
    timers: Vec<Timer>,
    /// Id handed to the next timer.
    next_timer_id: u32,
    /// Host clock in milliseconds; without one every timer is due.
    clock: Option<fn() -> u64>,
    steps: u64,
    /// Modules compiled and their source bytes. Kept here so no script can
    /// reset them.
    modules: (usize, usize),
    depth: usize,
    max_depth: usize,
    /// Paused generator bodies, by index.
    generators: Vec<Option<GeneratorState>>,
    /// State saved by the last `yield` for `resume_generator`.
    generator_state: Option<GeneratorState>,
    /// Value the last `yield` produced.
    yielded: Option<Value>,
    /// Completion a `finally` block is unwinding.
    pending_completion: Option<Completion>,
    /// Value `next(value)` sends into a suspended `yield`.
    pending_send: Option<Value>,
    /// Set while an async function's own frame runs, the one `await` can pause.
    suspendable: bool,
    /// The promise the frame just paused on.
    awaiting: Option<ObjId>,
    /// Counter for unique symbols.
    pub(crate) next_symbol: u32,
    /// `Symbol.for` registry, by description.
    pub(crate) symbol_registry: Vec<(String, ObjId)>,
    /// Host state natives reach through `host`/`host_mut` (the browser keeps
    /// its DOM here while page scripts run).
    host: Option<Box<dyn Any>>,
    /// Last property read, so "undefined is not a function" can name it.
    last_prop: Option<String>,
    /// Last global read, for "cannot read `x` of undefined" reports.
    last_global: Option<String>,
    /// Reads that produced `undefined`, newest last (diagnostics: a page that
    /// swallows its error hides which API was missing).
    missing: Vec<String>,
    /// Message of the last exception a `catch` swallowed, for host reports:
    /// a page that fails inside its own `try` ends up reporting a secondary
    /// error from the handler instead.
    last_caught: Option<String>,
}

impl Engine {
    pub fn new(limits: Limits) -> Engine {
        let mut engine = Engine {
            heap: Heap::new(),
            globals: Vec::new(),
            global_this: Value::Undefined,
            natives: Vec::new(),
            limits,
            pinned: Vec::new(),
            logs: Vec::new(),
            microtasks: Vec::new(),
            timers: Vec::new(),
            next_timer_id: 1,
            clock: None,
            steps: 0,
            modules: (0, 0),
            depth: 0,
            // The interpreter recurses in Rust, one frame per JavaScript call,
            // so this limit is bounded by the host stack as well. A page that
            // needs more can run the engine on a thread with a bigger stack.
            max_depth: 60,
            generators: Vec::new(),
            generator_state: None,
            yielded: None,
            pending_completion: None,
            pending_send: None,
            suspendable: false,
            awaiting: None,
            next_symbol: 1,
            symbol_registry: Vec::new(),
            host: None,
            last_prop: None,
            last_global: None,
            missing: Vec::new(),
            last_caught: None,
        };
        crate::stdlib::install_stdlib(&mut engine);
        // Runs under a budget of its own, whatever the page's limits are.
        let limits = engine.limits;
        engine.limits = Limits {
            max_steps: 10_000,
            max_memory: usize::MAX,
        };
        if let Err(error) = engine.eval(include_str!("prelude.js")) {
            debug_assert!(false, "prelude.js: {error}");
            engine.push_log(alloc::format!("error: prelude.js: {error}"));
        }
        engine.limits = limits;
        engine
    }

    /// Store a global from a native or the host.
    pub fn set_global_value(&mut self, name: &str, value: Value) {
        self.set_global(name, value);
    }

    /// What `this` is at the top level of the next scripts (the page's
    /// `window`, as in a browser).
    pub fn set_global_this(&mut self, value: Value) {
        self.global_this = value;
    }

    /// The last exception a page handler swallowed, if any.
    pub fn take_last_caught(&mut self) -> Option<String> {
        self.last_caught.take()
    }

    /// Reads that produced `undefined` since the last [`Engine::eval`].
    pub fn take_missing(&mut self) -> Vec<String> {
        core::mem::take(&mut self.missing)
    }

    fn push_missing(&mut self, text: String) {
        if self.missing.len() >= 8 {
            self.missing.remove(0);
        }
        self.missing.push(text);
    }

    /// Makes `object` the global object: every existing global becomes a
    /// property of it, later globals are mirrored too, and `window.foo = 1`
    /// is visible as a bare `foo` (read through [`Engine::global`]).
    pub fn link_global_object(&mut self, object: &Value) {
        let Value::Object(object) = object else {
            return;
        };
        let object = *object;
        let globals = self.globals.clone();
        for (name, value) in globals {
            self.heap.set_property(object, &name, value);
        }
        self.heap
            .set_property(object, "window", Value::Object(object));
        self.heap
            .set_property(object, "globalThis", Value::Object(object));
        self.heap
            .set_property(object, "self", Value::Object(object));
        self.set_global("window", Value::Object(object));
        self.set_global("globalThis", Value::Object(object));
        self.set_global("self", Value::Object(object));
        self.global_this = Value::Object(object);
    }

    /// Read a global, `undefined` when it does not exist.
    pub fn global_value(&self, name: &str) -> Value {
        self.globals
            .iter()
            .find(|(existing, _)| existing == name)
            .map(|(_, value)| value.clone())
            .unwrap_or(Value::Undefined)
    }

    /// Call a function value from a native, mapping unwinds to errors.
    pub fn call_function(
        &mut self,
        callee: Value,
        this: Value,
        args: Vec<Value>,
    ) -> Result<Value, JsError> {
        self.call_value(callee, this, args)
            .map_err(|unwind| self.js_error(unwind))
    }

    pub(crate) fn js_error(&self, unwind: Unwind) -> JsError {
        match unwind {
            Unwind::Throw(value) => JsError {
                thrown: Some(value.clone()),
                ..JsError::new(value.to_js_string(&self.heap), 0, 0)
            },
            Unwind::Error(error) => error,
        }
    }

    /// Install the host clock, in milliseconds. Without one, every timer is
    /// considered due as soon as the host asks for them.
    pub fn set_clock(&mut self, clock: fn() -> u64) {
        self.clock = Some(clock);
    }

    /// Milliseconds since the host set its clock started.
    pub fn now_ms(&self) -> u64 {
        match self.clock {
            Some(clock) => clock(),
            None => 0,
        }
    }

    /// Register a timer and return its id.
    pub fn add_timer(&mut self, callback: Value, args: Vec<Value>, delay: u64, every: bool) -> f64 {
        let id = self.next_timer_id as f64;
        self.next_timer_id = self.next_timer_id.wrapping_add(1);
        let due = self.now_ms().saturating_add(delay);
        self.timers.push(Timer {
            id,
            callback,
            args,
            due,
            every: if every { Some(delay.max(1)) } else { None },
        });
        id
    }

    /// Cancel a timer by id, as `clearTimeout`/`clearInterval` do.
    pub fn clear_timer(&mut self, id: f64) {
        self.timers.retain(|timer| timer.id != id);
    }

    /// Run every timer whose time has come. Returns how many callbacks ran.
    /// Each call runs one round: an interval set here does not fire again
    /// until the host asks for the next round.
    pub fn run_timers(&mut self) -> Result<usize, JsError> {
        let now = self.now_ms();
        let has_clock = self.clock.is_some();
        let mut due: Vec<usize> = self
            .timers
            .iter()
            .enumerate()
            .filter(|(_, timer)| !has_clock || timer.due <= now)
            .map(|(index, _)| index)
            .collect();
        // Take the latest first so the earlier indexes stay valid.
        due.sort_unstable();
        let mut ready = Vec::with_capacity(due.len());
        for index in due.into_iter().rev() {
            ready.push(self.timers.remove(index));
        }
        ready.reverse();
        ready.sort_by_key(|timer| timer.due);
        let ran = ready.len();
        for mut timer in ready {
            let args = core::mem::take(&mut timer.args);
            self.call_function(timer.callback.clone(), Value::Undefined, args)?;
            self.run_microtasks()?;
            if let Some(step) = timer.every {
                timer.due = self.now_ms().saturating_add(step);
                self.timers.push(timer);
            }
        }
        Ok(ran)
    }

    /// Record a line of `console.log` output.
    pub fn push_log(&mut self, line: String) {
        self.logs.push(line);
    }

    /// Lines captured so far.
    pub fn logs(&self) -> &[String] {
        &self.logs
    }

    /// Take the captured lines, leaving the buffer empty.
    pub fn take_logs(&mut self) -> Vec<String> {
        core::mem::take(&mut self.logs)
    }

    /// Compile and run `source` in the global scope.
    pub fn eval(&mut self, source: &str) -> Result<Value, JsError> {
        self.steps = 0;
        self.missing.clear();
        match self.run_global(source) {
            Ok(value) => {
                self.run_microtasks()?;
                self.sweep_keeping(&value);
                Ok(value)
            }
            Err(Unwind::Throw(value)) => {
                let message = value.to_js_string(&self.heap);
                Err(JsError::new(message, 0, 0))
            }
            Err(Unwind::Error(error)) => Err(error),
        }
    }

    /// The `eval` builtin: global scope, inside the running script, so no
    /// step reset, microtasks or sweep.
    // shortcut: always an indirect eval (no access to the caller's locals);
    // needs compiler support if a page depends on direct eval.
    pub(crate) fn eval_nested(&mut self, source: &str) -> Result<Value, JsError> {
        self.run_global(source).map_err(|unwind| match unwind {
            Unwind::Throw(value) => JsError::new(value.to_js_string(&self.heap), 0, 0),
            Unwind::Error(error) => error,
        })
    }

    /// Compile an ES module to its factory function (see
    /// [`crate::parser::Module`]) and list what it imports. The factory is not
    /// rooted: store it before the next `eval`.
    pub fn compile_module(&mut self, source: &str) -> Result<(Value, Vec<String>, bool), JsError> {
        let (count, bytes) = (
            self.modules.0 + 1,
            self.modules.1.saturating_add(source.len()),
        );
        if count > MAX_MODULES || bytes > MAX_MODULE_BYTES {
            return Err(JsError::new(String::from("too many modules"), 0, 0));
        }
        self.modules = (count, bytes);
        let module = crate::parser::parse_module(source)?;
        let requests = module.requests.clone();
        let is_async = module.is_async;
        let chunk = crate::compiler::Compiler::compile_module(module)?;
        self.steps = 0;
        match self.run_chunk(chunk) {
            Ok(factory) => Ok((factory, requests, is_async)),
            Err(Unwind::Throw(value)) => Err(JsError::new(value.to_js_string(&self.heap), 0, 0)),
            Err(Unwind::Error(error)) => Err(error),
        }
    }

    fn run_global(&mut self, source: &str) -> Result<Value, Unwind> {
        let program = crate::parser::parse(source).map_err(Unwind::Error)?;
        let chunk = crate::compiler::Compiler::compile_program(&program).map_err(Unwind::Error)?;
        self.run_chunk(chunk)
    }

    fn run_chunk(&mut self, chunk: crate::bytecode::Chunk) -> Result<Value, Unwind> {
        let env = ScopeEnv::with_tdz(chunk.n_locals as usize, None, &chunk.let_slots);
        {
            let mut values = env.values.borrow_mut();
            if values.is_empty() {
                values.push(self.global_this.clone());
            } else {
                values[0] = self.global_this.clone();
            }
        }
        self.execute(&Rc::new(chunk), env)
    }

    /// Objects still allocated. Useful after [`Engine::collect`].
    pub fn live_objects(&self) -> usize {
        self.heap.live_len()
    }

    /// Free every object the script left unreachable. Run automatically after
    /// each script; safe to call between scripts.
    pub fn collect(&mut self) -> usize {
        let roots = self.roots(None);
        self.heap.collect(&roots)
    }

    /// Everything the collector must keep: globals, pinned values, pending
    /// timers, queued promise work and (optionally) the script's result.
    fn roots(&self, extra: Option<&Value>) -> Vec<Value> {
        let mut roots: Vec<Value> = self
            .globals
            .iter()
            .map(|(_, value)| value.clone())
            .collect();
        roots.push(self.global_this.clone());
        roots.extend(self.pinned.iter().cloned());
        for timer in &self.timers {
            roots.push(timer.callback.clone());
            roots.extend(timer.args.iter().cloned());
        }
        for task in &self.microtasks {
            roots.push(task.callback.clone());
            roots.push(task.value.clone());
            roots.extend(task.child.map(Value::Object));
        }
        if let Some(value) = extra {
            roots.push(value.clone());
        }
        for state in self.generators.iter().flatten() {
            roots.extend(state.stack.iter().cloned());
            roots.extend(state.env.values.borrow().iter().cloned());
        }
        if let Some(value) = &self.yielded {
            roots.push(value.clone());
        }
        roots
    }

    /// Hold a value across collections, e.g. an object a native keeps.
    pub fn pin(&mut self, value: Value) {
        self.pinned.push(value);
    }

    fn sweep_keeping(&mut self, value: &Value) {
        let roots = self.roots(Some(value));
        self.heap.collect(&roots);
    }

    /// Run the promise callbacks queued by the script, in order.
    pub fn run_microtasks(&mut self) -> Result<(), JsError> {
        let mut budget = 10_000usize;
        while !self.microtasks.is_empty() {
            if budget == 0 {
                return Err(JsError::new("microtask loop", 0, 0));
            }
            budget -= 1;
            let task = self.microtasks.remove(0);
            // `then` only runs its callback on fulfilment; `catch` only on
            // rejection. In every other case the state flows to the child.
            let should_call = if task.catching {
                task.state == 2.0
            } else {
                task.state == 1.0
            };
            if !should_call || task.callback.is_nullish() {
                if let Some(child) = task.child {
                    self.settle_promise(child, task.state, task.value);
                }
                continue;
            }
            let receiver = match &task.callback {
                Value::Object(id) if self.heap.get_property(*id, "$pass_this").truthy() => {
                    task.callback.clone()
                }
                _ => Value::Undefined,
            };
            match self.call_function(task.callback, receiver, alloc::vec![task.value]) {
                Ok(value) => {
                    if let Some(child) = task.child {
                        self.settle_with_value(child, value);
                    }
                }
                Err(error) => match task.child {
                    Some(child) => {
                        let value = self.error_object_for(&error);
                        self.settle_promise(child, 2.0, value);
                    }
                    None => return Err(error),
                },
            }
        }
        Ok(())
    }

    /// Queue a promise callback for after the current script.
    pub(crate) fn queue_microtask(
        &mut self,
        callback: Value,
        value: Value,
        child: Option<ObjId>,
        state: f64,
        catching: bool,
    ) {
        self.microtasks.push(Microtask {
            callback,
            value,
            child,
            state,
            catching,
        });
    }

    /// Fulfil `child` with `value`, adopting it when it is a promise.
    ///
    /// A `then` callback that returns a promise must chain: the child settles
    /// with the returned promise's outcome, not with the promise object.
    pub(crate) fn settle_with_value(&mut self, child: ObjId, value: Value) {
        if value == Value::Object(child) {
            let error = self.error_object("TypeError", "a promise cannot resolve to itself");
            return self.settle_promise(child, 2.0, error);
        }
        if let Value::Object(source) = &value
            && let Value::Number(state) = self.heap.get_property(*source, "$state")
        {
            let settled = self.heap.get_property(*source, "$value");
            if state == 1.0 {
                return self.settle_promise(child, 1.0, settled);
            }
            if state == 2.0 {
                return self.settle_promise(child, 2.0, settled);
            }
            // Still pending: forward its outcome to `child`. A nullish
            // callback only passes the state and value along.
            let pair = self.heap_mut().alloc_array(vec![
                Value::Undefined,
                Value::Object(child),
                Value::Bool(false),
            ]);
            let list = match self.heap().get_property(*source, "$cb") {
                Value::Object(list) if matches!(self.heap().get(list), Some(Object::Array(_))) => {
                    list
                }
                _ => {
                    let list = self.heap_mut().alloc_array(Vec::new());
                    self.heap_mut()
                        .set_hidden_property(*source, "$cb", Value::Object(list));
                    list
                }
            };
            let mut entries = self.heap().array_elements(list).unwrap_or_default();
            entries.push(Value::Object(pair));
            if let Some(slot) = self.heap_mut().array_mut(list) {
                *slot = entries;
            }
            return;
        }
        // Any object with a `then` method is waited for, like a promise.
        if matches!(value, Value::Object(_)) {
            match self.get_property(&value, "then") {
                Ok(then) if then.typeof_str(&self.heap) == "function" => {
                    let job = crate::stdlib::thenable_job(self, then);
                    return self.queue_microtask(job, value, Some(child), 1.0, false);
                }
                Ok(_) => {}
                Err(unwind) => {
                    let error = self.js_error(unwind);
                    let error = self.error_object_for(&error);
                    return self.settle_promise(child, 2.0, error);
                }
            }
        }
        self.settle_promise(child, 1.0, value);
    }

    /// Record that `id` is fulfilled (`1.0`) or rejected (`2.0`).
    /// The first outcome stays.
    pub fn settle_promise(&mut self, id: ObjId, state: f64, value: Value) {
        if matches!(self.heap.get_property(id, "$state"), Value::Number(s) if s != 0.0) {
            return;
        }
        self.heap_mut()
            .set_property(id, "$state", Value::Number(state));
        self.heap_mut().set_property(id, "$value", value.clone());
        // Callbacks attached while the promise was still pending run now.
        if let Value::Object(list) = self.heap().get_property(id, "$cb") {
            let entries = self.heap().array_elements(list).unwrap_or_default();
            for entry in entries {
                if let Value::Object(pair) = entry {
                    let callback = self.heap().get_property(pair, "0");
                    let child = match self.heap().get_property(pair, "1") {
                        Value::Object(child) => Some(child),
                        _ => None,
                    };
                    let catching = self.heap().get_property(pair, "2").truthy();
                    let failed = self.heap().get_property(pair, "3");
                    if state == 2.0 && matches!(failed, Value::Object(_)) {
                        self.queue_microtask(failed, value.clone(), child, state, true);
                        continue;
                    }
                    self.queue_microtask(callback, value.clone(), child, state, catching);
                }
            }
            if let Some(slot) = self.heap_mut().array_mut(list) {
                slot.clear();
            }
        }
    }

    /// Register a global native function, e.g. `console.log`.
    pub fn define_native(&mut self, name: &str, function: NativeFn) {
        self.natives.retain(|(existing, _)| existing != name);
        self.natives.push((String::from(name), function));
    }

    /// Heap access for native functions.
    pub fn heap(&self) -> &Heap {
        &self.heap
    }

    pub fn heap_mut(&mut self) -> &mut Heap {
        &mut self.heap
    }

    /// Create a plain object with the given properties.
    pub fn object(&mut self, properties: &[(&str, Value)]) -> Value {
        let id = self.heap.alloc_plain();
        for (name, value) in properties {
            self.heap.set_property(id, name, value.clone());
        }
        Value::Object(id)
    }

    // ------------------------------------------------------- host bindings

    /// A fresh plain object, for host objects such as `document`.
    pub fn create_object(&mut self) -> Value {
        Value::Object(self.heap.alloc_plain())
    }

    /// Give the engine a host value natives can reach with [`Engine::host_mut`].
    /// The browser stores its DOM here while a page's scripts run.
    pub fn set_host<T: Any>(&mut self, host: T) {
        self.host = Some(Box::new(host));
    }

    /// The host value, if it has the requested type.
    pub fn host<T: Any>(&self) -> Option<&T> {
        self.host.as_ref().and_then(|host| host.downcast_ref::<T>())
    }

    /// Mutable host value, for natives that change it.
    pub fn host_mut<T: Any>(&mut self) -> Option<&mut T> {
        self.host.as_mut().and_then(|host| host.downcast_mut::<T>())
    }

    /// Take the host value back out, leaving the engine without one.
    pub fn take_host<T: Any>(&mut self) -> Option<T> {
        self.host
            .take()
            .and_then(|host| host.downcast::<T>().ok())
            .map(|host| *host)
    }

    /// Add a native getter for a host object property (`el.textContent`).
    pub fn define_getter(&mut self, object: &Value, name: &str, function: NativeFn) {
        if let Value::Object(id) = object {
            let accessor = self.heap.alloc(Object::Native {
                name: String::from(name),
                function,
                props: Vec::new(),
            });
            self.heap
                .define_accessor(*id, name, Value::Object(accessor), true);
        }
    }

    /// Add a native setter for a host object property.
    pub fn define_setter(&mut self, object: &Value, name: &str, function: NativeFn) {
        if let Value::Object(id) = object {
            let accessor = self.heap.alloc(Object::Native {
                name: String::from(name),
                function,
                props: Vec::new(),
            });
            self.heap
                .define_accessor(*id, name, Value::Object(accessor), false);
        }
    }

    /// Add a native method to a host object, e.g. `document.getElementById`.
    pub fn define_method(&mut self, object: &Value, name: &str, function: NativeFn) {
        if let Value::Object(id) = object {
            let method = self.heap.alloc(Object::Native {
                name: String::from(name),
                function,
                props: Vec::new(),
            });
            self.heap.set_property(*id, name, Value::Object(method));
            self.heap.set_attributes(*id, name, Attr::hidden());
        }
    }

    /// Set a property on a host object.
    pub fn set_property_value(&mut self, object: &Value, name: &str, value: Value) {
        if let Value::Object(id) = object {
            self.heap.set_property(*id, name, value);
        }
    }

    /// Attach an opaque host handle (a DOM node id, for example) to an object.
    /// It is hidden from `for…in` and `Object.keys`.
    pub fn set_host_handle(&mut self, object: &Value, handle: u64) {
        if let Value::Object(id) = object {
            self.heap
                .set_property(*id, "$iron", Value::Number(handle as f64));
            // Read-only and hidden: page code must not be able to forge a
            // host handle and make a native index the wrong object.
            self.heap.set_attributes(
                *id,
                "$iron",
                Attr {
                    writable: false,
                    enumerable: false,
                    configurable: false,
                },
            );
        }
    }

    /// The handle stored by [`Engine::set_host_handle`], if any.
    pub fn host_handle(&self, object: &Value) -> Option<u64> {
        match object {
            Value::Object(id) => match self.heap.get_property(*id, "$iron") {
                Value::Number(handle) => Some(handle as u64),
                _ => None,
            },
            _ => None,
        }
    }

    // ------------------------------------------------------------------ running

    fn execute(&mut self, chunk: &Rc<Chunk>, env: Rc<ScopeEnv>) -> Result<Value, Unwind> {
        self.execute_from(chunk, env, 0, Vec::new(), Vec::new())
    }

    fn execute_from(
        &mut self,
        chunk: &Rc<Chunk>,
        env: Rc<ScopeEnv>,
        ip: usize,
        stack: Vec<Value>,
        handlers: Vec<Handler>,
    ) -> Result<Value, Unwind> {
        self.depth += 1;
        if self.depth > self.max_depth {
            self.depth -= 1;
            return Err(Unwind::Error(JsError::new(
                "maximum call stack size exceeded",
                0,
                0,
            )));
        }
        let result = self.run(chunk, env, ip, stack, handlers);
        self.depth -= 1;
        result
    }

    fn run(
        &mut self,
        chunk: &Rc<Chunk>,
        mut env: Rc<ScopeEnv>,
        mut ip: usize,
        mut stack: Vec<Value>,
        mut handlers: Vec<Handler>,
    ) -> Result<Value, Unwind> {
        macro_rules! pop {
            () => {
                stack.pop().unwrap_or(Value::Undefined)
            };
        }
        macro_rules! binary_numbers {
            ($op:expr, $name:expr) => {{
                let right = pop!();
                let left = pop!();
                let a = left.to_number(&self.heap)?;
                let b = right.to_number(&self.heap)?;
                stack.push(Value::Number($op(a, b)));
            }};
        }

        loop {
            self.steps += 1;
            if self.steps > self.limits.max_steps {
                return Err(Unwind::Error(JsError::new(
                    "execution step limit exceeded",
                    0,
                    0,
                )));
            }
            let op = match chunk.code.get(ip) {
                Some(op) => op.clone(),
                None => return Ok(pop!()),
            };
            ip += 1;

            let outcome: Result<Option<Value>, Unwind> = (|| {
                match op {
                    Op::Const(index) => {
                        let value = match chunk.constants.get(index as usize) {
                            Some(Constant::Number(number)) => Value::Number(*number),
                            Some(Constant::BigInt(number)) => crate::bigint::value(*number),
                            Some(Constant::Str(text)) => Value::Str(Rc::from(text.as_str())),
                            Some(Constant::Function(_)) => {
                                return Err(Unwind::Error(JsError::new(
                                    "function constant used as a value",
                                    0,
                                    0,
                                )));
                            }
                            None => {
                                return Err(Unwind::Error(JsError::new(
                                    "constant index out of range",
                                    0,
                                    0,
                                )));
                            }
                        };
                        stack.push(value);
                    }
                    Op::Undefined => stack.push(Value::Undefined),
                    Op::Null => stack.push(Value::Null),
                    Op::True => stack.push(Value::Bool(true)),
                    Op::False => stack.push(Value::Bool(false)),
                    Op::Pop => {
                        pop!();
                    }
                    Op::Dup => {
                        let value = stack.last().cloned().unwrap_or(Value::Undefined);
                        stack.push(value);
                    }
                    Op::Swap => {
                        let length = stack.len();
                        if length >= 2 {
                            stack.swap(length - 1, length - 2);
                        }
                    }
                    Op::GetLocal(slot) => {
                        let values = env.values.borrow();
                        stack.push(
                            values
                                .get(slot as usize)
                                .cloned()
                                .unwrap_or(Value::Undefined),
                        );
                    }
                    Op::SetLocal(slot) => {
                        let value = pop!();
                        if let Some(target) = env.values.borrow_mut().get_mut(slot as usize) {
                            *target = value.clone();
                        }
                        stack.push(value);
                    }
                    Op::GetOuter(hops, slot) => match outer_env(&env, hops) {
                        Some(target) => {
                            let values = target.values.borrow();
                            stack.push(
                                values
                                    .get(slot as usize)
                                    .cloned()
                                    .unwrap_or(Value::Undefined),
                            );
                        }
                        None => stack.push(Value::Undefined),
                    },
                    Op::SetOuter(hops, slot) => {
                        let value = pop!();
                        if let Some(target) = outer_env(&env, hops)
                            && let Some(slot) = target.values.borrow_mut().get_mut(slot as usize)
                        {
                            *slot = value.clone();
                        }
                        stack.push(value);
                    }
                    Op::GetGlobal(index) => {
                        let name = constant_string(chunk, index)?;
                        self.last_global = Some(name.clone());
                        let value = self.global(&name);
                        if value == Value::Undefined {
                            self.push_missing(alloc::format!("global `{name}`"));
                        }
                        stack.push(value);
                    }
                    Op::SetGlobal(index) | Op::DefineGlobal(index) => {
                        let name = constant_string(chunk, index)?;
                        let value = pop!();
                        self.set_global(&name, value.clone());
                        stack.push(value);
                    }
                    Op::MakeClosure(index) => {
                        let proto = match chunk.constants.get(index as usize) {
                            Some(Constant::Function(proto)) => proto.clone(),
                            _ => {
                                return Err(Unwind::Error(JsError::new(
                                    "closure without a function prototype",
                                    0,
                                    0,
                                )));
                            }
                        };
                        self.check_memory()?;
                        let id = self.heap.alloc(Object::Function {
                            proto: Rc::from(proto),
                            env: Some(env.clone()),
                            props: Vec::new(),
                        });
                        // Every function owns a `prototype` object that `new`
                        // uses and that methods can be attached to.
                        let prototype = self.heap.alloc_plain();
                        self.heap
                            .set_property(prototype, "constructor", Value::Object(id));
                        self.heap
                            .set_property(id, "prototype", Value::Object(prototype));
                        stack.push(Value::Object(id));
                    }
                    Op::This => {
                        let values = env.values.borrow();
                        stack.push(values.first().cloned().unwrap_or(Value::Undefined));
                    }
                    Op::GetProp => {
                        let key = pop!();
                        let object = pop!();
                        let key = self.key_of(&key)?;
                        self.last_prop = Some(key.clone());
                        let value = self.get_property(&object, &key)?;
                        if value == Value::Undefined {
                            let base = object.to_js_string(&self.heap);
                            self.push_missing(alloc::format!("{base}.{key}"));
                        }
                        stack.push(value);
                    }
                    Op::SetProp => {
                        let value = pop!();
                        let key = pop!();
                        let object = pop!();
                        let key = self.key_of(&key)?;
                        self.set_property(&object, &key, value.clone())?;
                        stack.push(value);
                    }
                    Op::NewArray => {
                        self.check_memory()?;
                        let id = self.heap.alloc_array(Vec::new());
                        stack.push(Value::Object(id));
                    }
                    Op::ArrayPush => {
                        let value = pop!();
                        let array = pop!();
                        if let Value::Object(id) = array {
                            if let Some(Object::Array(elements)) = self.heap.get_mut(id) {
                                elements.push(value);
                            }
                            stack.push(Value::Object(id));
                        } else {
                            stack.push(array);
                        }
                    }
                    Op::ArrayPushSpread => {
                        let source = pop!();
                        let array = pop!();
                        if let Value::Object(id) = array {
                            let items = self.iterate(&source)?;
                            if let Some(Object::Array(elements)) = self.heap.get_mut(id) {
                                elements.extend(items);
                            }
                            stack.push(Value::Object(id));
                        } else {
                            stack.push(array);
                        }
                    }
                    Op::NewObject => {
                        self.check_memory()?;
                        let id = self.heap.alloc_plain();
                        stack.push(Value::Object(id));
                    }
                    Op::MakeRegExp => {
                        self.check_memory()?;
                        let flags = pop!();
                        let pattern = pop!();
                        let regex = self.make_regex(
                            &pattern.to_js_string(&self.heap),
                            &flags.to_js_string(&self.heap),
                        )?;
                        stack.push(regex);
                    }
                    Op::ObjectSet => {
                        let value = pop!();
                        let key = pop!();
                        let object = pop!();
                        if let Value::Object(id) = object {
                            let key = self.key_of(&key)?;
                            self.heap.set_property(id, &key, value);
                            stack.push(Value::Object(id));
                        } else {
                            stack.push(object);
                        }
                    }
                    Op::ObjectAssign => {
                        let source = pop!();
                        let object = pop!();
                        if let Value::Object(target) = object {
                            let keys = self.own_key_values(&source);
                            for (key, value) in keys {
                                self.heap.set_property(target, &key, value);
                            }
                            stack.push(Value::Object(target));
                        } else {
                            stack.push(object);
                        }
                    }
                    Op::Call(count) => {
                        let args = take_args(&mut stack, count as usize);
                        let callee = pop!();
                        let result = self.call_value(callee, Value::Undefined, args)?;
                        stack.push(result);
                    }
                    Op::CallMethod(count) => {
                        let args = take_args(&mut stack, count as usize);
                        let callee = pop!();
                        let this = pop!();
                        let result = self.call_value(callee, this, args)?;
                        stack.push(result);
                    }
                    Op::CallSpread(plain, spread) => {
                        let args =
                            self.take_spread_args(&mut stack, plain as usize, spread as usize)?;
                        let callee = pop!();
                        let result = self.call_value(callee, Value::Undefined, args)?;
                        stack.push(result);
                    }
                    Op::CallMethodSpread(plain, spread) => {
                        let args =
                            self.take_spread_args(&mut stack, plain as usize, spread as usize)?;
                        let callee = pop!();
                        let this = pop!();
                        let result = self.call_value(callee, this, args)?;
                        stack.push(result);
                    }
                    Op::New(count) => {
                        let args = take_args(&mut stack, count as usize);
                        let callee = pop!();
                        let result = self.construct(callee, args)?;
                        stack.push(result);
                    }
                    Op::NewSpread(plain, spread) => {
                        let args =
                            self.take_spread_args(&mut stack, plain as usize, spread as usize)?;
                        let callee = pop!();
                        let result = self.construct(callee, args)?;
                        stack.push(result);
                    }
                    Op::Return => {
                        let value = pop!();
                        if let Some(position) =
                            handlers.iter().rposition(|handler| handler.is_finally)
                        {
                            let target = handlers[position].target;
                            let height = handlers[position].stack_len;
                            handlers.truncate(position);
                            stack.truncate(height);
                            self.pending_completion = Some(Completion::Return(value));
                            ip = target;
                        } else {
                            return Ok(Some(value));
                        }
                    }
                    Op::Throw => return Err(Unwind::Throw(pop!())),
                    Op::Jump(offset) => {
                        ip = jump_target(ip, offset)?;
                    }
                    Op::JumpIfFalse(offset) => {
                        let value = stack.last().cloned().unwrap_or(Value::Undefined);
                        if !value.truthy() {
                            ip = jump_target(ip, offset)?;
                        }
                    }
                    Op::JumpIfTrue(offset) => {
                        let value = stack.last().cloned().unwrap_or(Value::Undefined);
                        if value.truthy() {
                            ip = jump_target(ip, offset)?;
                        }
                    }
                    Op::JumpIfNullish(offset) => {
                        let value = stack.last().cloned().unwrap_or(Value::Undefined);
                        if value.is_nullish() {
                            ip = jump_target(ip, offset)?;
                        }
                    }
                    Op::PushHandler(target) => handlers.push(Handler {
                        target: target as usize,
                        stack_len: stack.len(),
                        is_finally: false,
                    }),
                    Op::PushFinally(target) => handlers.push(Handler {
                        target: target as usize,
                        stack_len: stack.len(),
                        is_finally: true,
                    }),
                    Op::PopHandler => {
                        handlers.pop();
                    }
                    Op::PopHandlers(count) => {
                        let keep = handlers.len().saturating_sub(count as usize);
                        handlers.truncate(keep);
                    }
                    Op::FinallyBegin => {
                        if let Some(handler) = handlers.last()
                            && handler.is_finally
                            && handler.target + 1 == ip
                        {
                            handlers.pop();
                        }
                    }
                    Op::FinallyComplete => match self.pending_completion.take() {
                        None => {}
                        Some(Completion::Throw(value)) => return Err(Unwind::Throw(value)),
                        Some(Completion::Return(value)) => {
                            if let Some(position) =
                                handlers.iter().rposition(|handler| handler.is_finally)
                            {
                                let target = handlers[position].target;
                                let height = handlers[position].stack_len;
                                handlers.truncate(position);
                                stack.truncate(height);
                                self.pending_completion = Some(Completion::Return(value));
                                ip = target;
                            } else {
                                return Ok(Some(value));
                            }
                        }
                    },
                    Op::IterNew => {
                        let source = pop!();
                        let items = self.iterate(&source)?;
                        let state = self.make_iterator(items)?;
                        stack.push(state);
                    }
                    Op::ForInKeys => {
                        let source = pop!();
                        let keys = match source {
                            Value::Object(id) => self.heap.own_keys(id),
                            _ => Vec::new(),
                        };
                        let items: Vec<Value> = keys
                            .into_iter()
                            .map(|key| Value::Str(Rc::from(key.as_str())))
                            .collect();
                        let state = self.make_iterator(items)?;
                        stack.push(state);
                    }
                    Op::IterNext(slot, offset) | Op::ForInNext(slot, offset) => {
                        let state = env
                            .values
                            .borrow()
                            .get(slot as usize)
                            .cloned()
                            .unwrap_or(Value::Undefined);
                        match self.iterator_next(&state) {
                            Some(value) => stack.push(value),
                            None => ip = jump_target(ip, offset)?,
                        }
                    }
                    Op::Inc | Op::Dec => {
                        let by = if matches!(op, Op::Inc) {
                            Op::Add
                        } else {
                            Op::Sub
                        };
                        let value = pop!();
                        stack.push(match value {
                            Value::BigInt(n) => {
                                crate::bigint::value(crate::bigint::binary(&by, *n, 1)?)
                            }
                            other => {
                                let n = other.to_number(&self.heap)?;
                                let one = if matches!(by, Op::Add) { 1.0 } else { -1.0 };
                                Value::Number(n + one)
                            }
                        });
                    }
                    // Objects become primitives first; then the same operator
                    // runs again.
                    Op::Add
                    | Op::Sub
                    | Op::Mul
                    | Op::Div
                    | Op::Mod
                    | Op::Pow
                    | Op::BitAnd
                    | Op::BitOr
                    | Op::BitXor
                    | Op::Shl
                    | Op::Shr
                    | Op::UShr
                    | Op::Lt
                    | Op::Gt
                    | Op::Le
                    | Op::Ge
                        if stack.iter().rev().take(2).any(|v| self.is_object(v)) =>
                    {
                        let hint = if matches!(op, Op::Add) {
                            Hint::Default
                        } else {
                            Hint::Number
                        };
                        let (right, left) = (pop!(), pop!());
                        let left = self.to_primitive(&left, hint)?;
                        let right = self.to_primitive(&right, hint)?;
                        stack.push(left);
                        stack.push(right);
                        ip -= 1;
                    }
                    Op::Eq | Op::Ne
                        if matches!(stack.as_slice(), [.., left, right]
                            if self.is_object(left) != self.is_object(right)
                                && !left.is_nullish()
                                && !right.is_nullish()) =>
                    {
                        let (right, left) = (pop!(), pop!());
                        let left = self.to_primitive(&left, Hint::Default)?;
                        let right = self.to_primitive(&right, Hint::Default)?;
                        stack.push(left);
                        stack.push(right);
                        ip -= 1;
                    }
                    Op::Neg | Op::Pos | Op::BitNot | Op::ToNumeric
                        if stack.last().is_some_and(|v| self.is_object(v)) =>
                    {
                        let value = pop!();
                        let value = self.to_primitive(&value, Hint::Number)?;
                        stack.push(value);
                        ip -= 1;
                    }
                    Op::ToNumeric => {
                        let value = pop!();
                        stack.push(match value {
                            Value::BigInt(_) => value,
                            other => Value::Number(other.to_number(&self.heap)?),
                        });
                    }
                    Op::ToText => {
                        let value = pop!();
                        let text = self.text_of(&value)?;
                        stack.push(Value::str(&text));
                    }
                    Op::Add
                    | Op::Sub
                    | Op::Mul
                    | Op::Div
                    | Op::Mod
                    | Op::Pow
                    | Op::BitAnd
                    | Op::BitOr
                    | Op::BitXor
                    | Op::Shl
                    | Op::Shr
                    | Op::UShr
                        if stack
                            .iter()
                            .rev()
                            .take(2)
                            .any(|v| matches!(v, Value::BigInt(_))) =>
                    {
                        let right = pop!();
                        let left = pop!();
                        let value = match (&left, &right) {
                            (Value::BigInt(a), Value::BigInt(b)) => {
                                crate::bigint::value(crate::bigint::binary(&op, **a, **b)?)
                            }
                            // `1n + "a"` concatenates.
                            (Value::Str(_) | Value::Object(_), _)
                            | (_, Value::Str(_) | Value::Object(_))
                                if matches!(op, Op::Add) =>
                            {
                                self.add(left, right)?
                            }
                            _ => return Err(type_error("cannot mix BigInt and other types")),
                        };
                        stack.push(value);
                    }
                    Op::Neg | Op::BitNot if matches!(stack.last(), Some(Value::BigInt(_))) => {
                        if let Value::BigInt(n) = pop!() {
                            let result = if matches!(op, Op::Neg) {
                                n.checked_neg()
                            } else {
                                Some(!*n)
                            };
                            let Some(result) = result else {
                                return Err(type_error("BigInt too large"));
                            };
                            stack.push(crate::bigint::value(result));
                        }
                    }
                    Op::Add => {
                        let right = pop!();
                        let left = pop!();
                        let value = self.add(left, right)?;
                        stack.push(value);
                    }
                    Op::Sub => binary_numbers!(|a: f64, b: f64| a - b, "sub"),
                    Op::Mul => binary_numbers!(|a: f64, b: f64| a * b, "mul"),
                    Op::Div => binary_numbers!(|a: f64, b: f64| a / b, "div"),
                    Op::Mod => binary_numbers!(|a: f64, b: f64| math::modulo(a, b), "mod"),
                    Op::Pow => binary_numbers!(|a: f64, b: f64| math::pow(a, b), "pow"),
                    Op::BitAnd => {
                        let right = pop!();
                        let left = pop!();
                        stack.push(Value::Number(
                            (left.to_int32(&self.heap) & right.to_int32(&self.heap)) as f64,
                        ));
                    }
                    Op::BitOr => {
                        let right = pop!();
                        let left = pop!();
                        stack.push(Value::Number(
                            (left.to_int32(&self.heap) | right.to_int32(&self.heap)) as f64,
                        ));
                    }
                    Op::BitXor => {
                        let right = pop!();
                        let left = pop!();
                        stack.push(Value::Number(
                            (left.to_int32(&self.heap) ^ right.to_int32(&self.heap)) as f64,
                        ));
                    }
                    Op::Shl => {
                        let right = pop!();
                        let left = pop!();
                        let shift = right.to_uint32(&self.heap) & 31;
                        stack.push(Value::Number((left.to_int32(&self.heap) << shift) as f64));
                    }
                    Op::Shr => {
                        let right = pop!();
                        let left = pop!();
                        let shift = right.to_uint32(&self.heap) & 31;
                        stack.push(Value::Number((left.to_int32(&self.heap) >> shift) as f64));
                    }
                    Op::UShr => {
                        let right = pop!();
                        let left = pop!();
                        let shift = right.to_uint32(&self.heap) & 31;
                        stack.push(Value::Number((left.to_uint32(&self.heap) >> shift) as f64));
                    }
                    Op::Neg => {
                        let value = pop!();
                        stack.push(Value::Number(-value.to_number(&self.heap)?));
                    }
                    Op::Pos => {
                        let value = pop!();
                        stack.push(Value::Number(value.to_number(&self.heap)?));
                    }
                    Op::BitNot => {
                        let value = pop!();
                        stack.push(Value::Number((!value.to_int32(&self.heap)) as f64));
                    }
                    Op::Not => {
                        let value = pop!();
                        stack.push(Value::Bool(!value.truthy()));
                    }
                    Op::Typeof => {
                        let value = pop!();
                        stack.push(Value::str(value.typeof_str(&self.heap)));
                    }
                    Op::Void => {
                        pop!();
                        stack.push(Value::Undefined);
                    }
                    Op::Delete => {
                        let key = pop!();
                        let object = pop!();
                        let key = self.key_of(&key)?;
                        let result = match object {
                            Value::Object(id) => self.delete(id, &key)?,
                            _ => true,
                        };
                        stack.push(Value::Bool(result));
                    }
                    Op::Eq => {
                        let right = pop!();
                        let left = pop!();
                        stack.push(Value::Bool(loose_equals(&left, &right, &self.heap)?));
                    }
                    Op::Ne => {
                        let right = pop!();
                        let left = pop!();
                        stack.push(Value::Bool(!loose_equals(&left, &right, &self.heap)?));
                    }
                    Op::StrictEq => {
                        let right = pop!();
                        let left = pop!();
                        stack.push(Value::Bool(strict_equals(&left, &right)));
                    }
                    Op::StrictNe => {
                        let right = pop!();
                        let left = pop!();
                        stack.push(Value::Bool(!strict_equals(&left, &right)));
                    }
                    Op::Lt => self.compare(&mut stack, CompareKind::Lt)?,
                    Op::Gt => self.compare(&mut stack, CompareKind::Gt)?,
                    Op::Le => self.compare(&mut stack, CompareKind::Le)?,
                    Op::Ge => self.compare(&mut stack, CompareKind::Ge)?,
                    Op::In => {
                        let right = pop!();
                        let left = pop!();
                        let key = self.key_of(&left)?;
                        let result = match right {
                            Value::Object(id) => self.has(id, &key)?,
                            _ => false,
                        };
                        stack.push(Value::Bool(result));
                    }
                    Op::SetPropStrict => {
                        let value = pop!();
                        let key = pop!();
                        let key = self.key_of(&key)?;
                        let object = pop!();
                        if let Value::Object(id) = object
                            && !self.heap.is_writable(id, &key)
                        {
                            let message =
                                alloc::format!("cannot assign to read-only property `{key}`");
                            return Err(Unwind::Throw(self.error_object("TypeError", &message)));
                        }
                        self.set_property(&object, &key, value)?;
                    }
                    Op::GlobalTdz(index) => {
                        let name = constant_string(chunk, index)?;
                        if !self.globals.iter().any(|(own, _)| own == &name) {
                            self.set_global(&name, Value::Tdz);
                        }
                    }
                    Op::TdzCheck(index) => {
                        if matches!(stack.last(), Some(Value::Tdz)) {
                            let name = constant_string(chunk, index)?;
                            let message =
                                alloc::format!("cannot access `{name}` before initialization");
                            return Err(Unwind::Throw(
                                self.error_object("ReferenceError", &message),
                            ));
                        }
                    }
                    Op::LoopEnter(index) => {
                        let spec = match chunk.loop_envs.get(index as usize) {
                            Some(spec) => spec.clone(),
                            None => {
                                return Err(Unwind::Error(JsError::new(
                                    "loop environment out of range",
                                    0,
                                    0,
                                )));
                            }
                        };
                        env = ScopeEnv::with_tdz(
                            spec.size as usize,
                            Some(env.clone()),
                            &chunk.let_slots,
                        );
                    }
                    Op::LoopNext(index) => {
                        let spec = match chunk.loop_envs.get(index as usize) {
                            Some(spec) => spec.clone(),
                            None => {
                                return Err(Unwind::Error(JsError::new(
                                    "loop environment out of range",
                                    0,
                                    0,
                                )));
                            }
                        };
                        let next = ScopeEnv::with_tdz(
                            spec.size as usize,
                            env.parent.clone(),
                            &chunk.let_slots,
                        );
                        {
                            let previous = env.values.borrow();
                            let mut fresh = next.values.borrow_mut();
                            for (child, parent) in &spec.copy {
                                if let (Some(value), Some(slot)) = (
                                    previous.get(*parent as usize),
                                    fresh.get_mut(*child as usize),
                                ) {
                                    *slot = value.clone();
                                }
                            }
                        }
                        env = next;
                    }
                    Op::LoopExit => {
                        if let Some(parent) = env.parent.clone() {
                            env = parent;
                        }
                    }
                    Op::Yield => {
                        let value = pop!();
                        self.generator_state = Some(GeneratorState {
                            chunk: chunk.clone(),
                            env: env.clone(),
                            ip,
                            stack: core::mem::take(&mut stack),
                            handlers: core::mem::take(&mut handlers),
                            delegate: None,
                            completion: self.pending_completion.take(),
                        });
                        self.yielded = Some(value);
                        return Ok(Some(Value::Undefined));
                    }
                    Op::Await => {
                        let value = pop!();
                        if self.suspendable {
                            // Anything else pauses too, as a settled promise.
                            let promise = match value {
                                Value::Object(id)
                                    if matches!(
                                        self.heap.get_property(id, "$state"),
                                        Value::Number(_)
                                    ) =>
                                {
                                    id
                                }
                                value => {
                                    let Value::Object(id) =
                                        self.promise_object(0.0, Value::Undefined)
                                    else {
                                        unreachable!("promise_object builds an object")
                                    };
                                    self.settle_with_value(id, value);
                                    id
                                }
                            };
                            self.awaiting = Some(promise);
                            self.generator_state = Some(GeneratorState {
                                chunk: chunk.clone(),
                                env: env.clone(),
                                ip,
                                stack: core::mem::take(&mut stack),
                                handlers: core::mem::take(&mut handlers),
                                delegate: None,
                                completion: self.pending_completion.take(),
                            });
                            return Ok(Some(Value::Undefined));
                        }
                        stack.push(self.await_value(value)?);
                    }
                    Op::YieldStar => {
                        let source = pop!();
                        let items = self.iterate(&source)?;
                        let iterator = self.make_iterator(items)?;
                        if let Some(value) = self.iterator_next(&iterator) {
                            self.generator_state = Some(GeneratorState {
                                chunk: chunk.clone(),
                                env: env.clone(),
                                ip,
                                stack: core::mem::take(&mut stack),
                                handlers: core::mem::take(&mut handlers),
                                delegate: Some(iterator),
                                completion: self.pending_completion.take(),
                            });
                            self.yielded = Some(value);
                            return Ok(Some(Value::Undefined));
                        }
                        stack.push(Value::Undefined);
                    }
                    Op::SuperBase => {
                        let this = pop!();
                        let base = self.super_base(&this).map(Value::Object);
                        stack.push(base.unwrap_or(Value::Undefined));
                    }
                    Op::SuperGet => {
                        let key = pop!();
                        let key = self.key_of(&key)?;
                        let receiver = pop!();
                        let value = match self.super_base(&receiver) {
                            Some(base) => {
                                if let Some(getter) = self.heap.getter(base, &key) {
                                    self.call_function(getter, receiver, Vec::new())
                                        .map_err(Unwind::Error)?
                                } else {
                                    self.heap.get_property(base, &key)
                                }
                            }
                            None => Value::Undefined,
                        };
                        stack.push(value);
                    }
                    Op::SuperCall(count) => {
                        let count = count as usize;
                        let at = stack.len().saturating_sub(count);
                        let args = stack.split_off(at);
                        let callee = pop!();
                        let this = pop!();
                        let value = self.call_value(callee, this, args)?;
                        stack.push(value);
                    }
                    Op::ClassExtend => {
                        let parent = pop!();
                        let class = stack.last().cloned().unwrap_or(Value::Undefined);
                        if let (Value::Object(class), Value::Object(parent)) = (class, parent) {
                            let parent_prototype = self.heap.get_property(parent, "prototype");
                            let class_prototype = self.heap.get_property(class, "prototype");
                            if let (
                                Value::Object(class_prototype),
                                Value::Object(parent_prototype),
                            ) = (class_prototype, parent_prototype)
                            {
                                self.heap.set_prototype(class_prototype, parent_prototype);
                            }
                        }
                    }
                    Op::DefineGetter => self.take_accessor(true, &mut stack)?,
                    Op::DefineSetter => self.take_accessor(false, &mut stack)?,
                    Op::Instanceof => {
                        let right = pop!();
                        let left = pop!();
                        let result = self.is_instance_of(&left, &right);
                        stack.push(Value::Bool(result));
                    }
                }
                Ok(None)
            })();

            match outcome {
                Ok(Some(value)) => return Ok(value),
                Ok(None) => {}
                Err(unwind) => match unwind {
                    // A JavaScript `throw` and an engine failure are both
                    // catchable: the second one becomes a real `Error` object
                    // so `try { … } catch (error) { error.message }` works.
                    Unwind::Throw(value) if !handlers.is_empty() => {
                        self.last_caught = Some(value.to_js_string(&self.heap));
                        let handler = handlers.pop().expect("handler");
                        stack.truncate(handler.stack_len);
                        if handler.is_finally {
                            self.pending_completion = Some(Completion::Throw(value));
                        } else {
                            stack.push(value);
                        }
                        ip = handler.target;
                    }
                    Unwind::Error(error) if !handlers.is_empty() && !is_fatal_limit(&error) => {
                        self.last_caught = Some(error.message.clone());
                        let value = self.error_object_for(&error);
                        let handler = handlers.pop().expect("handler");
                        stack.truncate(handler.stack_len);
                        if handler.is_finally {
                            self.pending_completion = Some(Completion::Throw(value));
                        } else {
                            stack.push(value);
                        }
                        ip = handler.target;
                    }
                    other => return Err(other),
                },
            }
        }
    }

    // ---------------------------------------------------------------- helpers

    /// Build an `Error` object for the host, choosing the constructor name
    /// from the message when it is obvious.
    pub(crate) fn error_object_for(&mut self, error: &JsError) -> Value {
        if let Some(value) = &error.thrown {
            return value.clone();
        }
        // A callback that threw a real error object arrives here as
        // `"TypeError: …"`: keep its constructor and its clean message.
        for name in [
            "TypeError",
            "RangeError",
            "ReferenceError",
            "SyntaxError",
            "URIError",
            "Error",
        ] {
            let prefix = alloc::format!("{name}: ");
            if let Some(message) = error.message.strip_prefix(&prefix) {
                let message = String::from(message);
                return self.error_object(name, &message);
            }
        }
        let name = if error.message.contains("call stack") {
            "RangeError"
        } else if error.message.contains("is not a function")
            || error.message.starts_with("cannot ")
            || error.message.contains("not a promise")
        {
            "TypeError"
        } else {
            "Error"
        };
        let message = error.message.clone();
        self.error_object(name, &message)
    }

    pub(crate) fn error_object(&mut self, name: &str, message: &str) -> Value {
        let id = self.heap.alloc_plain();
        if let Value::Object(constructor) = self.global_value(name)
            && let Value::Object(prototype) = self.heap.get_property(constructor, "prototype")
        {
            self.heap.set_prototype(id, prototype);
        }
        crate::stdlib::init_error(self, id, Some(message));
        Value::Object(id)
    }

    /// A promise settled as fulfilled (`1.0`) or rejected (`2.0`).
    fn promise_object(&mut self, state: f64, value: Value) -> Value {
        let id = self.heap.alloc_plain();
        if let Value::Object(promise) = self.global("Promise")
            && let Value::Object(prototype) = self.heap.get_property(promise, "prototype")
        {
            self.heap.set_prototype(id, prototype);
        }
        self.heap
            .set_hidden_property(id, "$state", Value::Number(state));
        self.heap.set_hidden_property(id, "$value", value);
        Value::Object(id)
    }

    /// `await value`: unwrap a promise, throwing its rejection. When the
    /// promise is still waiting, its callbacks are run first; a promise that
    /// only the host could settle is returned as it is (the engine cannot
    /// suspend a whole frame yet).
    fn await_value(&mut self, value: Value) -> Result<Value, Unwind> {
        let id = match &value {
            Value::Object(id)
                if matches!(self.heap.get_property(*id, "$state"), Value::Number(_)) =>
            {
                *id
            }
            _ => return Ok(value),
        };
        let mut rounds = 0usize;
        loop {
            let state = match self.heap.get_property(id, "$state") {
                Value::Number(state) => state,
                _ => return Ok(value),
            };
            match state {
                1.0 => return Ok(self.heap.get_property(id, "$value")),
                2.0 => return Err(Unwind::Throw(self.heap.get_property(id, "$value"))),
                _ => {
                    if self.microtasks.is_empty() || rounds >= 1000 {
                        return Ok(value);
                    }
                    rounds += 1;
                    self.run_microtasks().map_err(Unwind::Error)?;
                }
            }
        }
    }

    fn answer_generator(
        &mut self,
        generator: &Value,
        result: Result<Value, JsError>,
    ) -> Result<Value, JsError> {
        let is_async = matches!(generator, Value::Object(id)
            if self.heap.get_property(*id, "$async") == Value::Bool(true));
        if !is_async {
            return result;
        }
        Ok(match result {
            Ok(value) => self.promise_object(1.0, value),
            Err(error) => {
                let value = self.error_object_for(&error);
                self.promise_object(2.0, value)
            }
        })
    }

    fn make_generator(&mut self, index: usize) -> Value {
        let object = self.heap.alloc_plain();
        self.heap
            .set_property(object, "$gen", Value::Number(index as f64));
        let next = self.heap.alloc(crate::value::Object::Native {
            name: String::from("next"),
            function: generator_next,
            props: Vec::new(),
        });
        self.heap.set_property(object, "next", Value::Object(next));
        let ret = self.heap.alloc(crate::value::Object::Native {
            name: String::from("return"),
            function: generator_return,
            props: Vec::new(),
        });
        self.heap.set_property(object, "return", Value::Object(ret));
        let throw = self.heap.alloc(crate::value::Object::Native {
            name: String::from("throw"),
            function: generator_throw,
            props: Vec::new(),
        });
        self.heap
            .set_property(object, "throw", Value::Object(throw));
        Value::Object(object)
    }

    fn iterator_result(&mut self, value: Value, done: bool) -> Value {
        let object = self.heap.alloc_plain();
        self.heap.set_property(object, "value", value);
        self.heap.set_property(object, "done", Value::Bool(done));
        Value::Object(object)
    }

    /// Run a paused generator up to its next `yield` (or its end) and build
    /// the `{ value, done }` object `next()` returns.
    pub fn resume_generator(&mut self, index: usize) -> Result<Value, JsError> {
        let mut state = match self.generators.get_mut(index).and_then(|slot| slot.take()) {
            Some(state) => state,
            None => return Ok(self.iterator_result(Value::Undefined, true)),
        };
        self.yielded = None;
        self.generator_state = None;
        self.pending_completion = state.completion.take();
        if let Some(delegate) = state.delegate.take() {
            if let Some(value) = self.iterator_next(&delegate) {
                state.delegate = Some(delegate);
                if let Some(slot) = self.generators.get_mut(index) {
                    *slot = Some(state);
                }
                return Ok(self.iterator_result(value, false));
            }
            state.stack.push(Value::Undefined);
        }
        if let Some(sent) = self.pending_send.take() {
            state.stack.push(sent);
        }
        let chunk = state.chunk.clone();
        let env = state.env.clone();
        let outer = core::mem::replace(&mut self.suspendable, false);
        let result = self.execute_from(&chunk, env, state.ip, state.stack, state.handlers);
        self.suspendable = outer;
        let outcome = result.map_err(|unwind| self.js_error(unwind));
        match outcome {
            Ok(value) => {
                if let Some(yielded) = self.yielded.take() {
                    if let Some(paused) = self.generator_state.take()
                        && let Some(slot) = self.generators.get_mut(index)
                    {
                        *slot = Some(paused);
                    }
                    Ok(self.iterator_result(yielded, false))
                } else {
                    Ok(self.iterator_result(value, true))
                }
            }
            Err(error) => Err(error),
        }
    }

    /// `generator.return(value)`: closes the generator, running `finally`
    /// blocks on the way out.
    pub fn generator_return(&mut self, index: usize, value: Value) -> Result<Value, JsError> {
        let state = match self.generators.get_mut(index).and_then(|slot| slot.take()) {
            Some(state) => state,
            None => return Ok(self.iterator_result(value, true)),
        };
        self.yielded = None;
        self.generator_state = None;
        let Some(position) = state
            .handlers
            .iter()
            .rposition(|handler| handler.is_finally)
        else {
            return Ok(self.iterator_result(value, true));
        };
        let target = state.handlers[position].target;
        let height = state.handlers[position].stack_len;
        let mut handlers = state.handlers;
        handlers.truncate(position);
        let mut stack = state.stack;
        stack.truncate(height);
        self.pending_completion = Some(Completion::Return(value));
        let result = self.execute_from(&state.chunk, state.env, target, stack, handlers);
        let outcome = result.map_err(|unwind| self.js_error(unwind));
        match outcome {
            Ok(result) => {
                if let Some(yielded) = self.yielded.take() {
                    if let Some(paused) = self.generator_state.take()
                        && let Some(slot) = self.generators.get_mut(index)
                    {
                        *slot = Some(paused);
                    }
                    Ok(self.iterator_result(yielded, false))
                } else {
                    self.pending_completion = None;
                    Ok(self.iterator_result(result, true))
                }
            }
            Err(error) => {
                self.pending_completion = None;
                Err(error)
            }
        }
    }

    /// `generator.throw(value)`: throws at the suspension point.
    pub fn generator_throw(&mut self, index: usize, value: Value) -> Result<Value, JsError> {
        let state = match self.generators.get_mut(index).and_then(|slot| slot.take()) {
            Some(state) => state,
            None => return Err(JsError::new(value.to_js_string(&self.heap), 0, 0)),
        };
        self.yielded = None;
        self.generator_state = None;
        let mut state = state;
        let Some(handler) = state.handlers.pop() else {
            return Err(JsError::new(value.to_js_string(&self.heap), 0, 0));
        };
        state.stack.truncate(handler.stack_len);
        if handler.is_finally {
            self.pending_completion = Some(Completion::Throw(value));
        } else {
            state.stack.push(value);
        }
        let outer = core::mem::replace(&mut self.suspendable, false);
        let result = self.execute_from(
            &state.chunk,
            state.env,
            handler.target,
            state.stack,
            state.handlers,
        );
        self.suspendable = outer;
        let outcome = result.map_err(|unwind| self.js_error(unwind));
        match outcome {
            Ok(result) => {
                if let Some(yielded) = self.yielded.take() {
                    if let Some(paused) = self.generator_state.take()
                        && let Some(slot) = self.generators.get_mut(index)
                    {
                        *slot = Some(paused);
                    }
                    Ok(self.iterator_result(yielded, false))
                } else {
                    self.pending_completion = None;
                    Ok(self.iterator_result(result, true))
                }
            }
            Err(error) => {
                self.pending_completion = None;
                Err(error)
            }
        }
    }

    /// Resumes paused frame `index` once `promise` settles; `result` is the
    /// async function's own promise.
    fn resume_after(&mut self, promise: ObjId, index: usize, result: ObjId) -> Result<(), Unwind> {
        let mut callbacks = Vec::new();
        for function in [resume_fulfilled as NativeFn, resume_rejected] {
            let native = self.heap.alloc(crate::value::Object::Native {
                name: String::from("resume"),
                function,
                props: Vec::new(),
            });
            self.heap
                .set_property(native, "$i", Value::Number(index as f64));
            self.heap.set_property(native, "$p", Value::Object(result));
            callbacks.push(Value::Object(native));
        }
        crate::stdlib::promise_then(self, Value::Object(promise), &callbacks)
            .map(drop)
            .map_err(Unwind::Error)
    }

    fn resume_async(&mut self, index: usize, result: ObjId, input: Value, thrown: bool) {
        let Some(mut state) = self.generators.get_mut(index).and_then(|slot| slot.take()) else {
            return;
        };
        let mut ip = state.ip;
        self.pending_completion = state.completion.take();
        if !thrown {
            state.stack.push(input);
        } else if let Some(handler) = state.handlers.pop() {
            state.stack.truncate(handler.stack_len);
            if handler.is_finally {
                self.pending_completion = Some(Completion::Throw(input));
            } else {
                state.stack.push(input);
            }
            ip = handler.target;
        } else {
            return self.settle_promise(result, 2.0, input);
        }
        let outer = core::mem::replace(&mut self.suspendable, true);
        let outcome = self.execute_from(&state.chunk, state.env, ip, state.stack, state.handlers);
        self.suspendable = outer;
        let outcome = match self.awaiting.take() {
            Some(waiting) => {
                if let Some(slot) = self.generators.get_mut(index) {
                    *slot = self.generator_state.take();
                }
                match self.resume_after(waiting, index, result) {
                    Ok(()) => return,
                    Err(unwind) => Err(unwind),
                }
            }
            None => outcome,
        };
        match outcome {
            Ok(value) => self.settle_with_value(result, value),
            Err(Unwind::Throw(value)) => self.settle_promise(result, 2.0, value),
            Err(Unwind::Error(error)) => {
                let value = self.error_object_for(&error);
                self.settle_promise(result, 2.0, value)
            }
        }
    }

    /// `next`, `return` and `throw` of an `async function*` answer in promises.
    // shortcut: `await` inside one drains the queue instead of pausing, and a
    // yielded promise is left to `for await` to unwrap; needs a request queue.
    fn make_async_generator(&mut self, generator: &Value) {
        if let Value::Object(id) = generator {
            self.heap.set_property(*id, "$async", Value::Bool(true));
            let itself = self.heap.alloc(crate::value::Object::Native {
                name: String::from("@@asyncIterator"),
                function: |_, this, _| Ok(this),
                props: Vec::new(),
            });
            self.heap
                .set_property(*id, "@@asyncIterator", Value::Object(itself));
        }
    }

    /// The parent prototype of `this` (`super`).
    fn super_base(&self, this: &Value) -> Option<crate::value::ObjId> {
        let id = match this {
            Value::Object(id) => *id,
            _ => return None,
        };
        let own = match self.heap.get(id) {
            Some(crate::value::Object::Plain(plain)) => plain.prototype?,
            _ => return None,
        };
        match self.heap.get(own) {
            Some(crate::value::Object::Plain(plain)) => plain.prototype,
            _ => None,
        }
    }

    /// Pop a function and a key and install them as an accessor on the
    /// object still on the stack.
    fn take_accessor(&mut self, getter: bool, stack: &mut Vec<Value>) -> Result<(), Unwind> {
        let function = match stack.pop() {
            Some(function) => function,
            None => return Err(type_error("missing accessor function")),
        };
        let key = match stack.pop() {
            Some(Value::Str(text)) => text.to_string(),
            Some(other) => self.key_of(&other)?,
            None => return Err(type_error("missing accessor key")),
        };
        let object = match stack.last() {
            Some(Value::Object(id)) => *id,
            _ => return Err(type_error("cannot define an accessor on a non-object")),
        };
        self.heap.define_accessor(object, &key, function, getter);
        Ok(())
    }

    /// State object walked by `IterNext` and `ForInNext`.
    fn make_iterator(&mut self, items: Vec<Value>) -> Result<Value, Unwind> {
        self.check_memory()?;
        let items_id = self.heap.alloc_array(items);
        let state = self.heap.alloc(Object::Plain(PlainObject {
            props: vec![
                (
                    String::from("$items"),
                    Value::Object(items_id),
                    Attr::hidden(),
                ),
                (String::from("$index"), Value::Number(0.0), Attr::hidden()),
            ],
            prototype: None,
            getters: Vec::new(),
            setters: Vec::new(),
        }));
        Ok(Value::Object(state))
    }

    fn check_memory(&mut self) -> Result<(), Unwind> {
        if self.heap.len() > self.limits.max_memory {
            return Err(Unwind::Error(JsError::new("memory limit exceeded", 0, 0)));
        }
        Ok(())
    }

    fn global(&mut self, name: &str) -> Value {
        if let Some((_, value)) = self.globals.iter().find(|(existing, _)| existing == name) {
            return value.clone();
        }
        // `window` is the global object in a browser: `window.foo = 1` and a
        // bare `foo` are the same binding. The host aliases them by putting
        // its `window` object here; read through it when the flat table has
        // no entry.
        let window = self
            .globals
            .iter()
            .find(|(existing, _)| existing == "window")
            .and_then(|(_, value)| match value {
                Value::Object(id) => Some(*id),
                _ => None,
            });
        if let Some(window) = window
            && name != "window"
        {
            let value = self.heap.get_property(window, name);
            if value != Value::Undefined {
                return value;
            }
        }
        if let Some((_, function)) = self.natives.iter().find(|(existing, _)| existing == name) {
            let function = *function;
            let id = self.heap.alloc(Object::Native {
                name: String::from(name),
                function,
                props: Vec::new(),
            });
            return Value::Object(id);
        }
        Value::Undefined
    }

    fn set_global(&mut self, name: &str, value: Value) {
        if let Some((_, slot)) = self
            .globals
            .iter_mut()
            .find(|(existing, _)| existing == name)
        {
            *slot = value.clone();
        } else {
            self.globals.push((String::from(name), value.clone()));
        }
        // Keep `window` in step with the flat table so `window.name` answers
        // even for globals defined after the object was linked.
        if let Some(window) = self.window_id()
            && name != "window"
        {
            self.heap.set_property(window, name, value);
        }
    }

    /// ` (property `x` of global `Y`)` for call errors, when it is known.
    fn call_detail(&self) -> alloc::string::String {
        match (&self.last_prop, &self.last_global) {
            (Some(property), Some(global)) => {
                alloc::format!(" (property `{property}` of global `{global}`)")
            }
            (Some(property), None) => alloc::format!(" (property `{property}`)"),
            _ => alloc::string::String::new(),
        }
    }

    /// The `Object.prototype` object the host installed, if any.
    fn object_prototype(&self) -> Option<ObjId> {
        let Value::Object(object) = self.global_value("Object") else {
            return None;
        };
        match self.heap.get_property(object, "prototype") {
            Value::Object(id) => Some(id),
            _ => None,
        }
    }

    fn window_id(&self) -> Option<ObjId> {
        self.globals
            .iter()
            .find(|(name, _)| name == "window")
            .and_then(|(_, value)| match value {
                Value::Object(id) => Some(*id),
                _ => None,
            })
    }

    pub(crate) fn get_property(&mut self, object: &Value, key: &str) -> Result<Value, Unwind> {
        if let Value::Object(id) = object
            && self.proxy(*id).is_some()
        {
            return self.get_from(*id, key, object);
        }
        match object {
            Value::Undefined | Value::Null => {
                let origin = match &self.last_global {
                    Some(name) => alloc::format!(" (global `{name}`)"),
                    None => String::new(),
                };
                Err(type_error(&alloc::format!(
                    "cannot read `{}` of {}{origin}",
                    key,
                    object.to_js_string(&self.heap)
                )))
            }
            Value::Str(text) => {
                if key == "length" {
                    return Ok(Value::Number(text.chars().count() as f64));
                }
                if let Some(index) = crate::value::array_index(key) {
                    return Ok(text
                        .chars()
                        .nth(index)
                        .map(|c| Value::str(&c.to_string()))
                        .unwrap_or(Value::Undefined));
                }
                if let Some(method) = self.heap.string_method(key) {
                    return Ok(method);
                }
                Ok(Value::Undefined)
            }
            Value::Number(_) => Ok(self.heap.number_method(key).unwrap_or(Value::Undefined)),
            Value::BigInt(_) => {
                let Value::Object(function) = self.global_value("BigInt") else {
                    return Ok(Value::Undefined);
                };
                Ok(match self.heap.get_property(function, "prototype") {
                    Value::Object(prototype) => self.heap.get_property(prototype, key),
                    _ => Value::Undefined,
                })
            }
            Value::Object(id) => {
                // Accessors live on the object or anywhere up its chain.
                let mut current = Some(*id);
                while let Some(object_id) = current {
                    if let Some(getter) = self.heap.getter(object_id, key) {
                        return self
                            .call_function(getter, object.clone(), Vec::new())
                            .map_err(Unwind::Error);
                    }
                    current = match self.heap.get(object_id) {
                        Some(crate::value::Object::Plain(plain)) => plain.prototype,
                        _ => None,
                    };
                }
                let mut value = self.heap.get_property(*id, key);
                // Every object answers `Object.prototype`'s methods
                // (`hasOwnProperty`, `toString`, `valueOf`). Pages call them
                // on functions and on objects built without a prototype.
                if value == Value::Undefined
                    && let Some(prototype) = self.object_prototype()
                {
                    value = self.heap.get_property(prototype, key);
                }
                // `Function.prototype.call/apply/bind`, shared by natives and
                // closures. Pages (and Google's loader) rely on them.
                if value == Value::Undefined
                    && let Some(function) = function_method(key)
                {
                    let callable = matches!(
                        self.heap.get(*id),
                        Some(crate::value::Object::Function { .. })
                            | Some(crate::value::Object::Native { .. })
                    );
                    if callable {
                        let method = self.heap.alloc(crate::value::Object::Native {
                            name: String::from(key),
                            function,
                            props: Vec::new(),
                        });
                        return Ok(Value::Object(method));
                    }
                }
                Ok(value)
            }
            _ => Ok(Value::Undefined),
        }
    }

    fn set_property(&mut self, object: &Value, key: &str, value: Value) -> Result<(), Unwind> {
        match object {
            Value::Undefined | Value::Null => Err(type_error(&alloc::format!(
                "cannot set `{}` of {}",
                key,
                object.to_js_string(&self.heap)
            ))),
            Value::Object(id) if self.proxy(*id).is_some() => {
                self.set_on(*id, key, value, object)?;
                Ok(())
            }
            Value::Object(id) => {
                if let Some(setter) = self.heap.setter(*id, key) {
                    self.call_function(setter, object.clone(), alloc::vec![value])
                        .map_err(Unwind::Error)?;
                    return Ok(());
                }
                self.heap.set_property(*id, key, value);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn add(&mut self, left: Value, right: Value) -> Result<Value, Unwind> {
        let left_primitive = self.to_primitive(&left, Hint::Default)?;
        let right_primitive = self.to_primitive(&right, Hint::Default)?;
        if matches!(left_primitive, Value::Str(_)) || matches!(right_primitive, Value::Str(_)) {
            let mut text = left_primitive.to_js_string(&self.heap);
            text.push_str(&right_primitive.to_js_string(&self.heap));
            return Ok(Value::Str(Rc::from(text.as_str())));
        }
        Ok(Value::Number(
            left_primitive.to_number(&self.heap)? + right_primitive.to_number(&self.heap)?,
        ))
    }

    /// The language's `ToPrimitive`: runs the page's own `Symbol.toPrimitive`,
    /// `toString` or `valueOf`. Symbols are primitives and come back as they are.
    pub(crate) fn to_primitive(&mut self, value: &Value, hint: Hint) -> Result<Value, Unwind> {
        if !self.is_object(value) {
            return Ok(value.clone());
        }
        let exotic = self.get_property(value, "@@toPrimitive")?;
        if !exotic.is_nullish() {
            let name = match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::Text => "string",
            };
            let result = self.call_value(exotic, value.clone(), alloc::vec![Value::str(name)])?;
            if !self.is_object(&result) {
                return Ok(result);
            }
            return Err(type_error("cannot convert object to primitive value"));
        }
        let is_date = matches!(value, Value::Object(id)
            if matches!(self.heap.get(*id), Some(Object::Date { .. })));
        let methods = match hint {
            Hint::Text => ["toString", "valueOf"],
            Hint::Default if is_date => ["toString", "valueOf"],
            _ => ["valueOf", "toString"],
        };
        for name in methods {
            let method = self.get_property(value, name)?;
            if method.typeof_str(&self.heap) != "function" {
                continue;
            }
            let result = self.call_value(method, value.clone(), Vec::new())?;
            if !self.is_object(&result) {
                return Ok(result);
            }
        }
        Err(type_error("cannot convert object to primitive value"))
    }

    /// An object in the language's sense: symbols live in the heap but are not.
    fn is_object(&self, value: &Value) -> bool {
        matches!(value, Value::Object(id)
            if !matches!(self.heap.get(*id), Some(Object::Symbol { .. })))
    }

    /// `ToPrimitive` without a preference, for built-ins.
    pub(crate) fn primitive_of(&mut self, value: &Value) -> Result<Value, JsError> {
        self.to_primitive(value, Hint::Default)
            .map_err(|unwind| self.js_error(unwind))
    }

    /// `ToString`, for operators and built-ins.
    pub(crate) fn text_of(&mut self, value: &Value) -> Result<String, JsError> {
        if let Value::Object(_) = value {
            let primitive = self
                .to_primitive(value, Hint::Text)
                .map_err(|unwind| self.js_error(unwind))?;
            return Ok(primitive.to_js_string(&self.heap));
        }
        Ok(value.to_js_string(&self.heap))
    }

    /// `ToNumber`, for operators and built-ins.
    pub(crate) fn number_of(&mut self, value: &Value) -> Result<f64, JsError> {
        if let Value::Object(_) = value {
            let primitive = self
                .to_primitive(value, Hint::Number)
                .map_err(|unwind| self.js_error(unwind))?;
            return primitive.to_number(&self.heap);
        }
        value.to_number(&self.heap)
    }

    /// The property name a value stands for.
    fn key_of(&mut self, value: &Value) -> Result<String, Unwind> {
        if self.is_object(value) {
            return Ok(self
                .to_primitive(value, Hint::Text)?
                .to_property_key(&self.heap));
        }
        Ok(value.to_property_key(&self.heap))
    }

    fn compare(&mut self, stack: &mut Vec<Value>, kind: CompareKind) -> Result<(), Unwind> {
        let right = stack.pop().unwrap_or(Value::Undefined);
        let left = stack.pop().unwrap_or(Value::Undefined);
        let result = match (&left, &right) {
            (Value::Str(a), Value::Str(b)) => match kind {
                CompareKind::Lt => a < b,
                CompareKind::Gt => a > b,
                CompareKind::Le => a <= b,
                CompareKind::Ge => a >= b,
            },
            (Value::BigInt(_), _) | (_, Value::BigInt(_)) => {
                let order = crate::value::big_order(&left, &right, &self.heap)?;
                order.is_some_and(|order| match kind {
                    CompareKind::Lt => order.is_lt(),
                    CompareKind::Gt => order.is_gt(),
                    CompareKind::Le => order.is_le(),
                    CompareKind::Ge => order.is_ge(),
                })
            }
            _ => {
                let a = left.to_number(&self.heap)?;
                let b = right.to_number(&self.heap)?;
                match kind {
                    CompareKind::Lt => a < b,
                    CompareKind::Gt => a > b,
                    CompareKind::Le => a <= b,
                    CompareKind::Ge => a >= b,
                }
            }
        };
        stack.push(Value::Bool(result));
        Ok(())
    }

    fn own_key_values(&self, source: &Value) -> Vec<(String, Value)> {
        match source {
            Value::Object(id) => {
                let keys = self.heap.own_keys(*id);
                keys.into_iter()
                    .map(|key| {
                        let value = self.heap.get_property(*id, &key);
                        (key, value)
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Elements of anything `for…of` and spread can walk.
    /// Compiles a regular expression, reporting the usual `SyntaxError`.
    pub fn make_regex(&mut self, pattern: &str, flags: &str) -> Result<Value, JsError> {
        let regex = crate::regex::Regex::new(pattern, flags)
            .map_err(|message| JsError::new(message, 0, 0))?;
        let id = self.heap.alloc(crate::value::Object::RegExp {
            regex: alloc::rc::Rc::new(regex),
            last_index: 0,
        });
        Ok(Value::Object(id))
    }

    pub(crate) fn iterate(&mut self, source: &Value) -> Result<Vec<Value>, Unwind> {
        match source {
            Value::Object(id) => {
                if let Some(elements) = self.heap.array_elements(*id) {
                    return Ok(elements);
                }
                if let Value::Number(index) = self.heap.get_property(*id, "$gen") {
                    return self.drain_generator(index as usize);
                }
                let method = self.get_property(source, "@@iterator")?;
                if !matches!(method, Value::Undefined | Value::Null) {
                    let iterator = self.call_value(method, source.clone(), Vec::new())?;
                    return self.drain_iterator(iterator);
                }
                Err(type_error("value is not iterable"))
            }
            Value::Str(text) => Ok(text.chars().map(|c| Value::str(&c.to_string())).collect()),
            _ => Err(type_error("value is not iterable")),
        }
    }

    /// `iterate` for built-ins, which report a `JsError`.
    pub(crate) fn iterate_values(&mut self, source: &Value) -> Result<Vec<Value>, JsError> {
        self.iterate(source).map_err(|unwind| match unwind {
            Unwind::Throw(value) => JsError::new(value.to_js_string(&self.heap), 0, 0),
            Unwind::Error(error) => error,
        })
    }

    /// A getter on the object or up its chain, without calling it.
    pub(crate) fn has_accessor(&self, id: ObjId, key: &str) -> bool {
        let mut current = Some(id);
        while let Some(id) = current {
            if self.heap.getter(id, key).is_some() {
                return true;
            }
            current = match self.heap.get(id) {
                Some(crate::value::Object::Plain(plain)) => plain.prototype,
                _ => None,
            };
        }
        false
    }

    fn drain_generator(&mut self, index: usize) -> Result<Vec<Value>, Unwind> {
        let mut items = Vec::new();
        loop {
            let result = self.resume_generator(index).map_err(Unwind::Error)?;
            let id = match result {
                Value::Object(id) => id,
                _ => break,
            };
            let done = self.heap.get_property(id, "done").truthy();
            let value = self.heap.get_property(id, "value");
            if done {
                break;
            }
            items.push(value);
            if items.len() >= self.limits.max_memory {
                return Err(Unwind::Error(JsError::new(
                    "generator produced too many values",
                    0,
                    0,
                )));
            }
        }
        Ok(items)
    }

    fn drain_iterator(&mut self, iterator: Value) -> Result<Vec<Value>, Unwind> {
        let next = self.get_property(&iterator, "next")?;
        let mut items = Vec::new();
        loop {
            let result = self.call_value(next.clone(), iterator.clone(), Vec::new())?;
            let id = match result {
                Value::Object(id) => id,
                _ => break,
            };
            let done = self.heap.get_property(id, "done").truthy();
            let value = self.heap.get_property(id, "value");
            if done {
                break;
            }
            items.push(value);
            if items.len() >= self.limits.max_memory {
                return Err(Unwind::Error(JsError::new(
                    "iterator produced too many values",
                    0,
                    0,
                )));
            }
        }
        Ok(items)
    }

    pub(crate) fn iterator_next(&mut self, state: &Value) -> Option<Value> {
        let id = match state {
            Value::Object(id) => *id,
            _ => return None,
        };
        let items = match self.heap.get_property(id, "$items") {
            Value::Object(items) => items,
            _ => return None,
        };
        let index = match self.heap.get_property(id, "$index") {
            Value::Number(index) => index as usize,
            _ => return None,
        };
        let element = self.heap.get_property(items, &index.to_string());
        if matches!(element, Value::Undefined) {
            // Distinguish a genuine `undefined` element from the end.
            let length = match self.heap.get_property(items, "length") {
                Value::Number(length) => length as usize,
                _ => 0,
            };
            if index >= length {
                return None;
            }
        }
        self.heap
            .set_property(id, "$index", Value::Number((index + 1) as f64));
        Some(element)
    }

    fn take_spread_args(
        &mut self,
        stack: &mut Vec<Value>,
        plain: usize,
        spread: usize,
    ) -> Result<Vec<Value>, Unwind> {
        let mut sources: Vec<Value> = Vec::new();
        for _ in 0..spread {
            sources.push(stack.pop().unwrap_or(Value::Undefined));
        }
        sources.reverse();
        let mut args: Vec<Value> = Vec::new();
        let mut plain_values: Vec<Value> = Vec::new();
        for _ in 0..plain {
            plain_values.push(stack.pop().unwrap_or(Value::Undefined));
        }
        plain_values.reverse();
        let mut plain_iter = plain_values.into_iter();
        // Arguments are laid out as plain values first, then spreads.
        for _ in 0..plain {
            if let Some(value) = plain_iter.next() {
                args.push(value);
            }
        }
        for source in sources {
            args.extend(self.iterate(&source)?);
        }
        Ok(args)
    }

    pub(crate) fn call_value(
        &mut self,
        callee: Value,
        this: Value,
        args: Vec<Value>,
    ) -> Result<Value, Unwind> {
        self.call_value_inner(callee, this, args)
    }

    fn call_value_inner(
        &mut self,
        callee: Value,
        this: Value,
        args: Vec<Value>,
    ) -> Result<Value, Unwind> {
        let id = match callee {
            Value::Object(id) => id,
            _ => {
                return Err(type_error(&alloc::format!(
                    "{} is not a function{}",
                    callee.to_js_string(&self.heap),
                    self.call_detail()
                )));
            }
        };
        if self.proxy(id).is_some() {
            return self.call_proxy(id, this, args);
        }
        match self.heap.get(id) {
            Some(Object::Native {
                function, props, ..
            }) => {
                let function = *function;
                // With no state to carry, `toString.call(null)` must see null.
                let stateful = !props.is_empty();
                // A native called on its own receives itself as `this`, so a
                // built-in like `resolve` can carry state in its own props.
                let itself = props.iter().any(|(key, ..)| key == "$target");
                let this = if (this.is_nullish() && stateful) || itself {
                    Value::Object(id)
                } else {
                    this
                };
                match function(self, this, &args) {
                    Ok(value) => Ok(value),
                    Err(error) => Err(error.into()),
                }
            }
            Some(Object::Function { proto, env, .. }) => {
                let proto = proto.clone();
                // A plain call in sloppy mode receives the global object as
                // `this`; page libraries rely on it (`this.gbar_`).
                let this = if this.is_nullish() && !proto.is_arrow {
                    self.global_this.clone()
                } else {
                    this
                };
                let parent = env.clone();
                let frame_env = ScopeEnv::with_tdz(
                    proto.chunk.n_locals as usize,
                    parent,
                    &proto.chunk.let_slots,
                );
                {
                    // Slot 0 is `this`, slot 1 `arguments`, then the
                    // parameters and finally the function's own name. An arrow
                    // has none of those and starts at 0.
                    let base = if proto.is_arrow { 0 } else { 2 };
                    let mut values = frame_env.values.borrow_mut();
                    if !proto.is_arrow {
                        if let Some(slot) = values.first_mut() {
                            *slot = this;
                        }
                        if let Some(slot) = values.get_mut(1) {
                            let list = self.heap.alloc_array(args.clone());
                            *slot = Value::Object(list);
                        }
                    }
                    for (index, argument) in args.iter().enumerate() {
                        if index + base < values.len() {
                            values[index + base] = argument.clone();
                        }
                    }
                    if proto.chunk.name.is_some() {
                        let name_slot = base + proto.chunk.n_params as usize;
                        if let Some(slot) = values.get_mut(name_slot) {
                            *slot = Value::Object(id);
                        }
                    }
                }
                let chunk = Rc::new(proto.chunk.clone());
                if proto.is_generator {
                    // Calling a generator only builds it; the body starts on
                    // the first `next()`.
                    let index = self.generators.len();
                    self.generators.push(Some(GeneratorState {
                        chunk,
                        env: frame_env,
                        ip: 0,
                        stack: Vec::new(),
                        handlers: Vec::new(),
                        delegate: None,
                        completion: None,
                    }));
                    let generator = self.make_generator(index);
                    if proto.is_async {
                        self.make_async_generator(&generator);
                    }
                    return Ok(generator);
                }
                let outer = core::mem::replace(&mut self.suspendable, proto.is_async);
                let outcome = self.execute(&chunk, frame_env);
                self.suspendable = outer;
                if !proto.is_async {
                    return outcome;
                }
                if let Some(waiting) = self.awaiting.take() {
                    let index = self.generators.len();
                    let state = self.generator_state.take();
                    self.generators.push(state);
                    let Value::Object(result) = self.promise_object(0.0, Value::Undefined) else {
                        return outcome;
                    };
                    self.resume_after(waiting, index, result)?;
                    return Ok(Value::Object(result));
                }
                // An async function never unwinds: a throw rejects its promise.
                match outcome {
                    Ok(Value::Object(value))
                        if matches!(self.heap.get_property(value, "$state"), Value::Number(_)) =>
                    {
                        Ok(Value::Object(value))
                    }
                    Ok(value) => Ok(self.promise_object(1.0, value)),
                    Err(Unwind::Throw(value)) => Ok(self.promise_object(2.0, value)),
                    Err(Unwind::Error(error)) => {
                        let value = self.error_object_for(&error);
                        Ok(self.promise_object(2.0, value))
                    }
                }
            }
            _ => Err(type_error(&alloc::format!(
                "{} is not a function{}",
                callee.to_js_string(&self.heap),
                self.call_detail()
            ))),
        }
    }

    /// `left instanceof right`, walking the prototype chain of `left`.
    pub(crate) fn is_instance_of(&self, left: &Value, right: &Value) -> bool {
        use crate::value::Object;
        let id = match right {
            Value::Object(id) => *id,
            _ => return false,
        };
        // Binary objects keep their prototype outside a plain object.
        if let Value::Object(left) = left
            && let Some(Object::Typed(view)) = self.heap.get(*left)
        {
            let wanted = self.heap.get_property(id, "prototype");
            return matches!(wanted, Value::Object(p) if p == view.proto);
        }
        if let Value::Object(left) = left
            && let Some(Object::Buffer { proto, .. }) = self.heap.get(*left)
        {
            let wanted = self.heap.get_property(id, "prototype");
            return matches!(wanted, Value::Object(p) if p == *proto);
        }
        if let Some(Object::Native { name, .. }) = self.heap.get(id) {
            if name == "Array" {
                if let Value::Object(left) = left {
                    return matches!(self.heap.get(*left), Some(Object::Array(_)));
                }
                return false;
            }
            if name == "Object" {
                return matches!(
                    left,
                    Value::Object(left) if !matches!(
                        self.heap.get(*left),
                        Some(Object::Symbol { .. })
                    )
                );
            }
            if name == "Function" {
                return matches!(
                    left,
                    Value::Object(left)
                        if matches!(
                            self.heap.get(*left),
                            Some(Object::Function { .. }) | Some(Object::Native { .. })
                        )
                );
            }
        }
        if let Value::Str(name) = self.heap.get_property(id, "name") {
            match name.as_ref() {
                "Object" => {
                    return matches!(
                        left,
                        Value::Object(left)
                            if !matches!(self.heap.get(*left), Some(Object::Symbol { .. }))
                    );
                }
                "Function" => {
                    return matches!(
                        left,
                        Value::Object(left)
                            if matches!(
                                self.heap.get(*left),
                                Some(Object::Function { .. }) | Some(Object::Native { .. })
                            )
                    );
                }
                _ => {}
            }
        }
        let target = match self.heap.get_property(id, "prototype") {
            Value::Object(target) => target,
            _ => return false,
        };
        let mut current = match left {
            Value::Object(left) => match self.heap.get(*left) {
                Some(Object::Plain(object)) => object.prototype,
                _ => None,
            },
            _ => None,
        };
        while let Some(prototype) = current {
            if prototype == target {
                return true;
            }
            current = match self.heap.get(prototype) {
                Some(Object::Plain(object)) => object.prototype,
                _ => None,
            };
        }
        false
    }

    pub(crate) fn construct(&mut self, callee: Value, args: Vec<Value>) -> Result<Value, Unwind> {
        self.check_memory()?;
        if let Value::Object(id) = callee
            && self.proxy(id).is_some()
        {
            return self.construct_proxy(id, args);
        }
        let prototype = match &callee {
            Value::Object(id) => match self.heap.get_property(*id, "prototype") {
                Value::Object(prototype) => Some(prototype),
                _ => None,
            },
            _ => None,
        };
        let object = self.heap.alloc_plain();
        if let Some(prototype) = prototype {
            self.heap.set_prototype(object, prototype);
        }
        let result = self.call_value(callee, Value::Object(object), args)?;
        match result {
            Value::Object(_) => Ok(result),
            _ => Ok(Value::Object(object)),
        }
    }
}

/// A `setTimeout`/`setInterval` callback waiting for time to pass.
struct Timer {
    id: f64,
    callback: Value,
    args: Vec<Value>,
    due: u64,
    /// `Some` for `setInterval`.
    every: Option<u64>,
}

/// A promise callback waiting for the script to finish.
struct Microtask {
    callback: Value,
    value: Value,
    child: Option<ObjId>,
    /// `1.0` fulfilled, `2.0` rejected.
    state: f64,
    /// `true` for `catch`, `false` for `then`.
    catching: bool,
}

/// What an object is about to be used as.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Hint {
    Default,
    Number,
    Text,
}

#[derive(Clone, Copy)]
enum CompareKind {
    Lt,
    Gt,
    Le,
    Ge,
}

fn function_method(key: &str) -> Option<NativeFn> {
    match key {
        "call" => Some(function_call),
        "apply" => Some(function_apply),
        "bind" => Some(function_bind),
        _ => None,
    }
}

fn function_call(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
    let rest = args.get(1..).unwrap_or(&[]).to_vec();
    crate::stdlib::call_on(engine, this, this_arg, rest)
}

fn function_apply(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let this_arg = args.first().cloned().unwrap_or(Value::Undefined);
    let rest = args
        .get(1)
        .map_or_else(Vec::new, |list| crate::stdlib::list_of(engine, list));
    crate::stdlib::call_on(engine, this, this_arg, rest)
}

fn function_bind(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let bound = engine.heap_mut().alloc(crate::value::Object::Native {
        name: String::from("bound"),
        function: bound_function,
        props: Vec::new(),
    });
    engine.heap_mut().set_property(bound, "$target", this);
    engine.heap_mut().set_property(
        bound,
        "$this",
        args.first().cloned().unwrap_or(Value::Undefined),
    );
    let rest = args.get(1..).unwrap_or(&[]).to_vec();
    let list = engine.heap_mut().alloc_array(rest);
    engine
        .heap_mut()
        .set_property(bound, "$args", Value::Object(list));
    Ok(Value::Object(bound))
}

fn bound_function(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let Value::Object(id) = this else {
        return Ok(Value::Undefined);
    };
    let target = engine.heap().get_property(id, "$target");
    let this_arg = engine.heap().get_property(id, "$this");
    let mut combined = match engine.heap().get_property(id, "$args") {
        Value::Object(args_id) => engine.heap().array_elements(args_id).unwrap_or_default(),
        _ => Vec::new(),
    };
    combined.extend(args.iter().cloned());
    engine.call_function(target, this_arg, combined)
}

fn generator_index(engine: &Engine, this: &Value) -> Result<usize, JsError> {
    match this {
        Value::Object(id) => match engine.heap().get_property(*id, "$gen") {
            Value::Number(index) => Ok(index as usize),
            _ => Err(JsError::new("method called on a non-generator", 0, 0)),
        },
        _ => Err(JsError::new("method called on a non-generator", 0, 0)),
    }
}

fn generator_return(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let index = generator_index(engine, &this)?;
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    let result = engine.generator_return(index, value);
    engine.answer_generator(&this, result)
}

fn generator_throw(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let index = generator_index(engine, &this)?;
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    let result = engine.generator_throw(index, value);
    engine.answer_generator(&this, result)
}

fn resume(engine: &mut Engine, this: Value, args: &[Value], thrown: bool) {
    let Value::Object(native) = this else {
        return;
    };
    let (Value::Number(index), Value::Object(result)) = (
        engine.heap.get_property(native, "$i"),
        engine.heap.get_property(native, "$p"),
    ) else {
        return;
    };
    let input = args.first().cloned().unwrap_or(Value::Undefined);
    engine.resume_async(index as usize, result, input, thrown);
}

fn resume_fulfilled(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    resume(engine, this, args, false);
    Ok(Value::Undefined)
}

fn resume_rejected(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    resume(engine, this, args, true);
    Ok(Value::Undefined)
}

fn generator_next(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let index = match this {
        Value::Object(id) => match engine.heap().get_property(id, "$gen") {
            Value::Number(index) => index as usize,
            _ => return Err(JsError::new("next on a non-generator", 0, 0)),
        },
        _ => return Err(JsError::new("next on a non-generator", 0, 0)),
    };
    engine.pending_send = Some(args.first().cloned().unwrap_or(Value::Undefined));
    let result = engine.resume_generator(index);
    engine.answer_generator(&this, result)
}

/// Limits that must stop the script even from inside a `try/catch`: letting a
/// handler swallow them would turn a hostile loop into a hang.
fn is_fatal_limit(error: &JsError) -> bool {
    error.message.contains("step limit")
        || error.message.contains("memory limit")
        || error.message.contains("microtask loop")
}

pub(crate) fn type_error(message: &str) -> Unwind {
    Unwind::Error(JsError::new(alloc::format!("TypeError: {message}"), 0, 0))
}

fn constant_string(chunk: &Chunk, index: u32) -> Result<String, Unwind> {
    match chunk.constants.get(index as usize) {
        Some(Constant::Str(text)) => Ok(text.clone()),
        _ => Err(Unwind::Error(JsError::new(
            "string constant expected",
            0,
            0,
        ))),
    }
}

fn outer_env(env: &Rc<ScopeEnv>, hops: u16) -> Option<Rc<ScopeEnv>> {
    let mut current = env.clone();
    let mut remaining = hops;
    while remaining > 0 {
        current = current.parent.clone()?;
        remaining -= 1;
    }
    Some(current)
}

fn jump_target(ip: usize, offset: i32) -> Result<usize, Unwind> {
    let target = ip as i64 + offset as i64;
    if target < 0 {
        return Err(Unwind::Error(JsError::new(
            "jump before the start of the chunk",
            0,
            0,
        )));
    }
    Ok(target as usize)
}

fn take_args(stack: &mut Vec<Value>, count: usize) -> Vec<Value> {
    let length = stack.len();
    let start = length - count.min(length);
    stack.split_off(start)
}
