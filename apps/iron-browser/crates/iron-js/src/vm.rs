//! Stack virtual machine and the public engine entry point.
//!
//! What a call needs lives in a [`Frame`], which a generator or an async
//! function keeps while it is paused. Calls between JavaScript functions stack
//! frames in a list; only built-ins that call back recurse in Rust. A `throw`
//! lands in the innermost handler of the running frame, and without one it goes
//! to the caller.
//!
//! Two limits keep hostile scripts in check: a step budget and a call-depth
//! limit. Neither can be disabled from JavaScript.

use crate::units::Text;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;

use crate::JsError;
use crate::bytecode::{Chunk, Constant, LoopEnv, Op, PREFIXES};
use crate::jit::Tried;
use crate::known::Known;
use crate::math;
use crate::units;
use crate::value::{
    ALL, Attr, Fields, Heap, IterState, Link, MAX_ARRAY, ObjId, Object, Part, Proto, ScopeEnv,
    Slot, Value, index_text, int32, loose_equals, strict_equals,
};

/// Steps a call costs.
const CALL_COST: u64 = 8;

/// Most finished frames kept for the next calls.
const SPARE_FRAMES: usize = 32;

/// Resource limits of an [`Engine`].
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_steps: u64,
    pub max_memory: usize,
    /// Stack the engine may be using, counted from where the script started,
    /// before it refuses nested source. The host's thread has to hold it.
    pub stack_bytes: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_steps: 5_000_000,
            max_memory: 100_000,
            stack_bytes: crate::MAX_NEST_BYTES,
        }
    }
}

/// Native function callable from JavaScript.
pub type NativeFn = fn(&mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError>;

#[derive(Clone, Debug)]
struct Handler {
    target: usize,
    stack_len: usize,
    is_finally: bool,
    env: Rc<ScopeEnv>,
    completions: usize,
}

/// An abrupt completion travelling through `finally` blocks.
#[derive(Clone, Debug)]
enum Completion {
    Return(Value),
    Throw(Value),
}

impl Completion {
    fn value(&self) -> &Value {
        match self {
            Completion::Return(value) | Completion::Throw(value) => value,
        }
    }
}

/// What a `yield*` is paused for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Wait {
    /// A synchronous generator, at a `yield`.
    Sync,
    /// An asynchronous one, at a `yield`.
    Yielded,
    /// The answer of `next` or `throw`.
    Next,
    /// The answer of `return`.
    Return,
    /// The value being returned.
    Value,
}

/// How an asynchronous `yield*` is left.
enum Ended {
    With(Resume),
    Failed(Unwind),
}

impl From<Unwind> for Ended {
    fn from(unwind: Unwind) -> Ended {
        Ended::Failed(unwind)
    }
}

/// One activation of a function: everything needed to go on running it.
#[derive(Debug)]
pub struct Frame {
    chunk: Rc<Chunk>,
    env: Rc<ScopeEnv>,
    ip: usize,
    stack: Vec<Value>,
    /// The locals nothing captures, by slot number.
    regs: Vec<Value>,
    handlers: Vec<Handler>,
    /// What the `finally` block about to start has to continue with.
    pending: Option<Completion>,
    /// The same for the `finally` blocks being run, innermost last.
    // shortcut: `break` out of a `finally` leaves its entry behind.
    completions: Vec<Option<Completion>>,
    /// The iterator `yield*` forwards to, and its `next`.
    /// The iterator `yield*` forwards to, its `next` and a [`Wait`].
    delegate: Option<(Value, Value, Wait)>,
    /// `await` pauses it.
    is_async: bool,
    /// Set by `new`: where `this` is, the result unless it returns an object.
    construct: Option<Rc<ScopeEnv>>,
    /// That constructor extends a class: it may return no primitive.
    derived: bool,
}

impl Frame {
    fn new(chunk: Rc<Chunk>, env: Rc<ScopeEnv>, is_async: bool) -> Frame {
        Frame {
            chunk,
            env,
            ip: 0,
            stack: Vec::new(),
            regs: Vec::new(),
            handlers: Vec::new(),
            pending: None,
            completions: Vec::new(),
            delegate: None,
            is_async,
            construct: None,
            derived: false,
        }
    }

    #[inline(always)]
    fn push(&mut self, value: Value) {
        self.stack.push(value);
    }

    fn pop(&mut self) -> Value {
        self.stack.pop().unwrap_or(Value::Undefined)
    }

    fn reg(&self, slot: u16) -> &Value {
        self.regs.get(slot as usize).unwrap_or(&Value::Undefined)
    }

    fn set_reg(&mut self, slot: u16, value: Value) {
        if let Some(register) = self.regs.get_mut(slot as usize) {
            *register = value;
        }
    }

    /// Writes over the value on top, which must exist.
    #[inline(always)]
    fn replace_top(&mut self, value: Value) {
        if let Some(top) = self.stack.last_mut() {
            *top = value;
        }
    }

    fn top(&self) -> Value {
        self.stack.last().cloned().unwrap_or(Value::Undefined)
    }

    fn top_object(&self) -> Result<ObjId, Unwind> {
        match self.stack.last() {
            Some(Value::Object(id)) => Ok(*id),
            _ => Err(broken("object expected")),
        }
    }

    /// The last `count` values, in order.
    fn take(&mut self, count: usize) -> Vec<Value> {
        self.stack.split_off(self.stack.len().saturating_sub(count))
    }

    /// What the call results in when the body returned `value`.
    /// Does the value of the call it is making go straight back to its caller?
    fn returns_at_once(&self) -> bool {
        let mut ip = self.ip;
        while let Some(&Op::Jump(offset)) = self.chunk.code.get(ip) {
            ip = (ip + 1).wrapping_add_signed(offset as isize);
        }
        matches!(self.chunk.code.get(ip), Some(Op::TailReturn))
            && self.construct.is_none()
            && self.handlers.is_empty()
    }

    fn finish(&self, value: Value) -> Result<Value, Unwind> {
        match &self.construct {
            Some(_) if self.derived && !matches!(value, Value::Object(_) | Value::Undefined) => {
                Err(type_error(
                    "a derived constructor may only return an object or undefined",
                ))
            }
            Some(env) if !matches!(value, Value::Object(_)) => match env.get(0) {
                Value::Tdz => Err(reference_error("the constructor did not call super()")),
                this => Ok(this),
            },
            _ => Ok(value),
        }
    }

    fn push_handler(&mut self, target: u32, is_finally: bool) {
        self.handlers.push(Handler {
            target: target as usize,
            stack_len: self.stack.len(),
            is_finally,
            env: self.env.clone(),
            completions: self.completions.len(),
        });
    }

    fn enter(&mut self, handler: Handler) {
        self.stack.truncate(handler.stack_len);
        self.completions.truncate(handler.completions);
        self.env = handler.env;
        self.ip = handler.target;
    }

    /// Hands a thrown value to the innermost handler, or back.
    fn catch(&mut self, value: Value) -> Option<Value> {
        let Some(handler) = self.handlers.pop() else {
            return Some(value);
        };
        let is_finally = handler.is_finally;
        self.enter(handler);
        if is_finally {
            self.pending = Some(Completion::Throw(value));
        } else {
            self.stack.push(value);
        }
        None
    }

    /// Returns `value`; `None` when a `finally` block has to run first.
    fn leave(&mut self, value: Value) -> Option<Exit> {
        let Some(position) = self.handlers.iter().rposition(|handler| handler.is_finally) else {
            return Some(Exit::Return(value));
        };
        self.handlers.truncate(position + 1);
        if let Some(handler) = self.handlers.pop() {
            self.enter(handler);
        }
        self.pending = Some(Completion::Return(value));
        None
    }

    fn slot(&self, hops: u16, slot: u16) -> Value {
        match outer_env(&self.env, hops) {
            Some(env) => env.get(slot),
            None => Value::Undefined,
        }
    }

    #[cfg(jit)]
    pub(crate) fn jit_can_osr(&self) -> bool {
        self.stack.is_empty()
            && (self.regs.len() == self.chunk.n_locals as usize
                || (self.regs.is_empty() && self.chunk.registers.is_empty()))
    }

    #[cfg(jit)]
    pub(crate) fn jit_this_encoded(&self, held: &mut Vec<Value>) -> (u64, u8) {
        crate::jit::encode(held, &self.env.of_call().get(0))
    }

    /// Whether the handlers open here are those that compiled code knows of.
    #[cfg(jit)]
    pub(crate) fn jit_guards_are(&self, state: Option<&crate::jit::State>) -> bool {
        use crate::jit::Guard;
        let expected = state.map_or(&[][..], |state| &state.guards);
        self.completions.is_empty()
            && self.pending.is_none()
            && self.handlers.len() == expected.len()
            && (self.handlers.iter().zip(expected)).all(|(open, guard)| {
                matches!(guard, Guard::Handler { target, .. } if *target as usize == open.target)
            })
    }

    /// Opens the handlers of the place where compiled code stopped.
    #[cfg(jit)]
    pub(crate) fn jit_open_guards(&mut self, state: Option<&crate::jit::State>) {
        use crate::jit::Guard;
        self.handlers.clear();
        self.completions.clear();
        let Some(state) = state else { return };
        for guard in &state.guards {
            match *guard {
                Guard::Handler {
                    target,
                    finally,
                    depth,
                    loops,
                } => {
                    let mut env = self.env.clone();
                    for _ in loops..state.loops {
                        if let Some(parent) = env.parent.clone() {
                            env = parent;
                        }
                    }
                    self.handlers.push(Handler {
                        target: target as usize,
                        stack_len: depth as usize,
                        is_finally: finally,
                        env,
                        completions: self.completions.len(),
                    });
                }
                Guard::Finally => self.completions.push(None),
            }
        }
    }

    #[cfg(jit)]
    pub(crate) fn jit_set_env(&mut self, env: Rc<ScopeEnv>) {
        self.env = env;
    }

    /// It is a call by `new`.
    #[cfg(jit)]
    pub(crate) fn jit_makes(&mut self) {
        self.construct = Some(self.env.clone());
    }

    #[cfg(jit)]
    pub(crate) fn jit_env_ptr(&self, parent: bool) -> *const ScopeEnv {
        match (parent, &self.env.parent) {
            (false, _) => Rc::as_ptr(&self.env),
            (true, Some(env)) => Rc::as_ptr(env),
            (true, None) => core::ptr::null(),
        }
    }

    #[cfg(jit)]
    pub(crate) fn jit_env_rc(&self) -> Rc<ScopeEnv> {
        self.env.clone()
    }

    #[cfg(jit)]
    pub(crate) fn jit_receiver_encoded(&self, held: &mut Vec<Value>, at: usize) -> (u64, u8) {
        match self.stack.get(at.wrapping_sub(1)) {
            Some(v) => crate::jit::encode(held, v),
            None => (0, crate::jit::TAG_UNDEF),
        }
    }

    #[cfg(jit)]
    pub(crate) fn chunk_rc(&self) -> Rc<Chunk> {
        self.chunk.clone()
    }

    #[cfg(jit)]
    pub(crate) fn jit_pack_regs(&self, held: &mut Vec<Value>, regs: &mut [u64], tags: &mut [u8]) {
        for (i, val) in self.regs.iter().enumerate() {
            let (bits, tag) = crate::jit::encode(held, val);
            regs[i] = bits;
            tags[i] = tag;
        }
    }

    #[cfg(jit)]
    pub(crate) fn jit_unpack_regs(
        &mut self,
        held: &[Value],
        regs: &[u64],
        tags: &[u8],
        dirty: &[u8],
    ) {
        for (i, &changed) in dirty.iter().enumerate() {
            if changed != 0
                && let Some(slot) = self.regs.get_mut(i)
            {
                *slot = crate::jit::decode(held, &self.chunk, regs[i], tags[i]);
            }
        }
    }

    #[cfg(jit)]
    pub(crate) fn jit_restore_state(
        &mut self,
        held: &[Value],
        exit_ip: usize,
        spilled: &[crate::jit::JitVal],
        extra: Option<Value>,
    ) {
        self.ip = exit_ip;
        for item in spilled {
            let value = crate::jit::decode(held, &self.chunk, item.bits, item.tag);
            self.stack.push(value);
        }
        if let Some(val) = extra {
            self.stack.push(val);
        }
    }

    #[cfg(jit)]
    pub(crate) fn jit_peek_call(&self, count: u8, method: bool) -> Option<(ObjId, usize)> {
        let at = self.stack.len().checked_sub(usize::from(count) + 1)?;
        if method && at == 0 {
            return None;
        }
        match self.stack.get(at) {
            Some(Value::Object(id)) => Some((*id, at)),
            _ => None,
        }
    }

    /// The arguments of the call [`Frame::jit_peek_call`] found.
    #[cfg(jit)]
    pub(crate) fn jit_call_args(&self, at: usize) -> &[Value] {
        self.stack.get(at + 1..).unwrap_or(&[])
    }

    #[cfg(jit)]
    pub(crate) fn jit_receiver_is_object_or_nullish(&self, at: usize) -> bool {
        matches!(
            self.stack.get(at.wrapping_sub(1)),
            Some(Value::Object(_) | Value::Undefined | Value::Null)
        )
    }

    #[cfg(jit)]
    pub(crate) fn jit_pack_call_args(
        &self,
        held: &mut Vec<Value>,
        at: usize,
        args: &mut [(u64, u8)],
    ) -> bool {
        args.iter_mut().enumerate().all(|(i, arg)| {
            let value = self.stack.get(at + 1 + i).unwrap_or(&Value::Undefined);
            *arg = crate::jit::encode(held, value);
            arg.1 != crate::jit::TAG_OTHER
        })
    }

    #[cfg(jit)]
    pub(crate) fn jit_finish_call(&mut self, at: usize, method: bool, result: Option<Value>) {
        self.stack.truncate(at - usize::from(method));
        self.stack.extend(result);
    }

    fn trace(&self, values: &mut dyn FnMut(&Value), envs: &mut Vec<Rc<ScopeEnv>>) {
        self.stack.iter().chain(&self.regs).for_each(&mut *values);
        envs.push(self.env.clone());
        envs.extend(self.construct.clone());
        envs.extend(self.handlers.iter().map(|handler| handler.env.clone()));
        for completion in self.completions.iter().flatten().chain(&self.pending) {
            values(completion.value());
        }
        if let Some((iterator, next, _)) = &self.delegate {
            values(iterator);
            values(next);
        }
    }
}

/// Why a frame stopped running.
pub(crate) enum Exit {
    /// Nothing stops it: go on with the next instruction.
    Next,
    Return(Value),
    Yield(Value),
    /// Until this promise settles.
    Await(ObjId),
    /// Until this call returns.
    Call(Box<Frame>),
    /// The same, for calls that one another made: the last one runs.
    Calls(Vec<Box<Frame>>),
    /// Until the collector has looked at the frames.
    Safepoint,
}

/// The texts `typeof` gives.
const TYPES: [(&str, Known); 7] = [
    ("undefined", Known::Undefined),
    ("object", Known::Object),
    ("boolean", Known::Boolean),
    ("number", Known::Number),
    ("string", Known::String),
    ("function", Known::Function),
    ("symbol", Known::Symbol),
];

/// What a paused frame goes on with.
#[derive(Clone, Debug)]
pub enum Resume {
    Next(Value),
    Throw(Value),
    Return(Value),
}

/// A generator, or an async function that is waiting.
#[derive(Debug)]
pub struct Coroutine {
    /// `None` while it runs and once it has ended.
    frame: Option<Box<Frame>>,
    /// It is running, or waiting for a promise.
    running: bool,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Generator,
    /// With the promise of its result.
    AsyncFunction(ObjId),
    /// With the calls waiting for their turn, and the promises they returned.
    AsyncGenerator(VecDeque<(Resume, ObjId)>),
}

impl Coroutine {
    pub(crate) fn trace(&self, values: &mut dyn FnMut(&Value), envs: &mut Vec<Rc<ScopeEnv>>) {
        if let Some(frame) = &self.frame {
            frame.trace(values, envs);
        }
        match &self.kind {
            Kind::Generator => {}
            Kind::AsyncFunction(promise) => values(&Value::Object(*promise)),
            Kind::AsyncGenerator(requests) => {
                for (input, promise) in requests {
                    let (Resume::Next(value) | Resume::Throw(value) | Resume::Return(value)) =
                        input;
                    values(value);
                    values(&Value::Object(*promise));
                }
            }
        }
    }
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
const MAX_MODULES: usize = 2048;
const MAX_MODULE_BYTES: usize = 32 * 1024 * 1024;

/// JavaScript calls inside each other.
const MAX_FRAMES: usize = 10_000;
/// How far the engine recurses in Rust, bounded by the host's stack: three for
/// each run of the machine and one for each built-in. The smallest stack holds
/// this much; past it the stack left decides.
const MAX_DEPTH: usize = 180;
/// What has to be left of the stack to go deeper than that.
const STACK_LEFT: usize = 256 * 1024;

/// Where a script came from. Its text is held so that no other takes its
/// place in memory.
struct Origin {
    address: Rc<str>,
    _text: Rc<str>,
}

/// A JavaScript engine with its own heap and globals.
pub struct Engine {
    pub(crate) heap: Heap,
    /// `let`, `const` and classes at the top level of scripts.
    lexicals: BTreeMap<String, Value>,
    /// The names scripts declared with `var` or `function`.
    script_vars: alloc::collections::BTreeSet<String>,
    /// Counts the declarations that may hide a global an instruction cached.
    pub(crate) lexical_stamp: u32,
    /// `Array.prototype.pop` and `push`, by their number of arguments.
    array_methods: [Option<ObjId>; 2],
    /// Every other global is a property of this object.
    global_object: ObjId,
    /// `this` at the top level of a script and in sloppy functions.
    global_this: Value,
    pub(crate) limits: Limits,
    /// Values the host holds across collections.
    pinned: Vec<Value>,
    /// `Array` and its `@@species` getter, as built in.
    pub(crate) array_species: (ObjId, ObjId),
    /// `Array.prototype.slice`.
    pub(crate) array_slice: ObjId,
    /// The texts of [`crate::known::Known`].
    pub(crate) known: Vec<Text>,
    /// Texts of one ASCII character, once each was asked for.
    units: Vec<Option<Text>>,
    /// The typed array an array method was just called on for.
    pub(crate) typed_this: Option<ObjId>,
    /// Everything written with `console.log`.
    logs: Vec<String>,
    /// Callbacks waiting to run after the current script.
    microtasks: VecDeque<Microtask>,
    /// Timers waiting for the host to let time pass.
    timers: Vec<Timer>,
    /// Id handed to the next timer.
    next_timer_id: u32,
    /// Host clock in milliseconds; without one every timer is due.
    clock: Option<fn() -> u64>,
    pub(crate) steps: u64,
    pub(crate) wasm: Option<alloc::boxed::Box<crate::wasm::State>>,
    /// Live objects that make the next round of timers collect first.
    collect_at: usize,
    /// The next `run` is one whose Rust callers hold no value the collector
    /// cannot see, so it may collect while the script runs.
    safe: bool,
    /// The innermost `run` is such a one.
    pub(crate) collectable: bool,
    /// What the host job being run holds in Rust locals.
    job: Vec<Value>,
    /// The time while it is held, and how often a script looked at it.
    held: Option<(u64, u32)>,
    /// How far the time of scripts is ahead of the host's.
    ahead: u64,
    /// Empty stacks of finished calls, to save asking for memory in each one.
    stacks: Vec<Vec<Value>>,
    /// Finished calls whose scope no closure kept, ready to be used again:
    /// a call then asks for no memory beyond its arguments.
    // Boxed as calls hand them out, so that reuse moves no frame.
    #[allow(clippy::vec_box)]
    spare: Vec<Box<Frame>>,
    /// What a spare frame holds instead of a scope something else kept.
    no_env: Rc<ScopeEnv>,
    /// Modules compiled and their source bytes. Kept here so no script can
    /// reset them.
    modules: (usize, usize),
    pub(crate) modules_host: Option<crate::module::Modules>,
    /// Nesting in Rust, and calls in progress.
    /// The stack floor of the outermost run.
    stack: usize,
    depth: usize,
    pub(crate) jit_depth: usize,
    /// The runs of compiled code, each with how long the trace was: its last
    /// one is where the run started.
    #[cfg(jit)]
    pub(crate) jit_runs: Vec<(usize, *const crate::jit::JitContext)>,
    /// See [`crate::jit::door`].
    #[cfg(jit)]
    jit_door: Option<Option<crate::jit::CodeBuf>>,
    /// Values of compiled code that do not fit in a word.
    #[cfg(jit)]
    pub(crate) jit_held: Vec<Value>,
    /// The text that [`crate::jit`] is adding to.
    #[cfg(jit)]
    pub(crate) jit_grown: Value,
    /// Spare operand stacks, frames and environments for compiled code.
    #[cfg(jit)]
    pub(crate) jit_stacks: Vec<Vec<Value>>,
    #[cfg(jit)]
    jit_spare: Option<Box<Frame>>,
    #[cfg(jit)]
    jit_envs: Vec<Rc<ScopeEnv>>,
    /// Monotonic counter for per-class-evaluation private brand keys.
    next_private: u64,
    /// Their code, for `Error.stack`.
    trace: Vec<Rc<Chunk>>,
    /// The address of each script, by that of its text.
    origins: BTreeMap<usize, Origin>,
    /// The address of the script about to be compiled.
    next_origin: Option<Rc<str>>,
    /// `call` and `apply`, which run without nesting.
    call_id: ObjId,
    /// `String.prototype.charCodeAt` and `Array.prototype.push`.
    #[cfg(jit)]
    pub(crate) code_at_id: ObjId,
    #[cfg(jit)]
    pub(crate) push_id: ObjId,
    apply_id: ObjId,
    /// The built-in `Function.prototype[Symbol.hasInstance]`.
    has_instance_id: ObjId,
    /// `new.target` of the native being called, for it to read first thing.
    pub(crate) new_target: Option<ObjId>,
    /// The strings of the tagged templates that ran, by where they are.
    templates: BTreeMap<(usize, usize), (Rc<Chunk>, Value)>,
    /// Arrays being joined, so one inside itself ends.
    pub(crate) joining: Vec<ObjId>,
    /// Counter for unique symbols.
    pub(crate) next_symbol: u32,
    /// `Symbol.for` registry, by description.
    pub(crate) symbol_registry: Vec<(String, ObjId)>,
    /// Host state natives reach through `host`/`host_mut` (the browser keeps
    /// its DOM here while page scripts run).
    host: Option<Box<dyn Any>>,
    /// Last property read, so "undefined is not a function" can name it.
    last_prop: Option<Text>,
    /// Last global read, for "cannot read `x` of undefined" reports.
    last_global: Option<Text>,
    /// Reads that found nothing, newest last, with the object they were made
    /// on: a page that swallows its error hides which API was missing.
    missing: VecDeque<(Option<Value>, Text)>,
    /// The last exception a `catch` swallowed, for host reports: a page that
    /// fails inside its own `try` ends up reporting a secondary error from the
    /// handler instead.
    last_caught: Option<Value>,
    /// See [`Engine::chars_of`].
    last_text: Option<(Text, Rc<[char]>)>,
    pub(crate) legacy: crate::strings::Legacy,
    /// Compiled patterns by source and flags: a literal in a loop is compiled once.
    regexes: BTreeMap<(String, String), Rc<crate::regex::Regex>>,
}

impl Engine {
    pub fn new(limits: Limits) -> Engine {
        let mut heap = Heap::new();
        let global_object = heap.alloc_plain();
        let mut engine = Engine {
            heap,
            lexicals: BTreeMap::new(),
            script_vars: Default::default(),
            lexical_stamp: 0,
            array_methods: [None; 2],
            global_object,
            global_this: Value::Object(global_object),
            limits,
            pinned: Vec::new(),
            array_species: Default::default(),
            array_slice: ObjId::MAX,
            known: crate::known::texts(),
            units: vec![None; 128],
            typed_this: None,
            logs: Vec::new(),
            microtasks: VecDeque::new(),
            timers: Vec::new(),
            next_timer_id: 1,
            clock: None,
            steps: 0,
            wasm: None,
            collect_at: 0,
            safe: false,
            collectable: false,
            job: Vec::new(),
            held: None,
            ahead: 0,
            stacks: Vec::new(),
            spare: Vec::new(),
            no_env: ScopeEnv::new(0, 0, None, &[]),
            modules: (0, 0),
            modules_host: None,
            stack: 0,
            depth: 0,
            jit_depth: 0,
            #[cfg(jit)]
            jit_runs: Vec::new(),
            #[cfg(jit)]
            jit_door: None,
            #[cfg(jit)]
            jit_held: Vec::new(),
            #[cfg(jit)]
            jit_grown: Value::Undefined,
            #[cfg(jit)]
            jit_stacks: Vec::new(),
            #[cfg(jit)]
            jit_spare: None,
            #[cfg(jit)]
            jit_envs: Vec::new(),
            next_private: 0,
            trace: Vec::new(),
            origins: BTreeMap::new(),
            next_origin: None,
            call_id: ObjId::MAX,
            #[cfg(jit)]
            code_at_id: ObjId::MAX,
            #[cfg(jit)]
            push_id: ObjId::MAX,
            apply_id: ObjId::MAX,
            has_instance_id: ObjId::MAX,
            new_target: None,
            templates: BTreeMap::new(),
            joining: Vec::new(),
            next_symbol: 1,
            symbol_registry: Vec::new(),
            host: None,
            last_prop: None,
            last_global: None,
            missing: VecDeque::new(),
            last_caught: None,
            last_text: None,
            legacy: Default::default(),
            regexes: BTreeMap::new(),
        };
        engine.set_global_value("globalThis", Value::Object(global_object));
        install_core(&mut engine);
        crate::stdlib::install_stdlib(&mut engine);
        crate::builtin::install_sections(&mut engine);
        // Runs under a budget of its own, whatever the page's limits are.
        let limits = engine.limits;
        engine.limits = Limits {
            max_steps: 20_000,
            max_memory: usize::MAX,
            stack_bytes: limits.stack_bytes,
        };
        if let Err(error) = engine.eval(include_str!("prelude.js")) {
            debug_assert!(false, "prelude.js: {error}");
            engine.push_log(alloc::format!("error: prelude.js: {error}"));
        }
        crate::wasm::install(&mut engine);
        #[cfg(jit)]
        {
            let id = |of: Proto, name| match engine.heap.get_property(of.id(), name) {
                Value::Object(id) => id,
                _ => ObjId::MAX,
            };
            let ids = (id(Proto::String, "charCodeAt"), id(Proto::Array, "push"));
            (engine.code_at_id, engine.push_id) = ids;
        }
        engine.array_methods =
            ["pop", "push"].map(
                |name| match engine.heap.get_property(Proto::Array.id(), name) {
                    Value::Object(id) => Some(id),
                    _ => None,
                },
            );
        engine.limits = limits;
        engine
    }

    pub(crate) fn global_object(&self) -> ObjId {
        self.global_object
    }

    /// Store a global from a native or the host.
    pub fn set_global_value(&mut self, name: &str, value: Value) {
        self.lexicals.remove(name);
        self.heap
            .define(self.global_object, name, value, Attr::hidden());
    }

    /// What `this` is at the top level of the next scripts (the page's
    /// `window`, as in a browser).
    pub fn set_global_this(&mut self, value: Value) {
        self.global_this = value;
    }

    /// The last exception a page handler swallowed, if any.
    pub fn take_last_caught(&mut self) -> Option<String> {
        self.last_caught
            .take()
            .map(|value| value.to_js_string(&self.heap))
    }

    /// Reads that found nothing since the last [`Engine::eval`].
    pub fn take_missing(&mut self) -> Vec<String> {
        core::mem::take(&mut self.missing)
            .into_iter()
            .map(|(object, name)| match object {
                Some(object) => alloc::format!("{}.{name}", object.to_js_string(&self.heap)),
                None => alloc::format!("global `{name}`"),
            })
            .collect()
    }

    fn push_missing(&mut self, object: Option<Value>, name: Text) {
        if self.missing.len() >= 8 {
            self.missing.pop_front();
        }
        self.missing.push_back((object, name));
    }

    /// Makes `object` the global object: the globals become properties of it.
    pub fn link_global_object(&mut self, object: &Value) {
        let Value::Object(object) = object else {
            return;
        };
        let object = *object;
        let mut names = self.heap.own_names(self.global_object, true);
        // Hidden from listings, but compiled code looks them up by name.
        names.extend(
            [
                "$iron_async_iterator",
                "$iron_async_close",
                "$iron_eval",
                "$iron_eval_in",
                "$iron_eval_vars",
            ]
            .map(Text::from),
        );
        for name in names {
            if self.heap.attributes(object, &name).is_none() {
                // A lazy built-in moves as the accessor it still is.
                if let Some((_, Slot::Accessor(Some(getter)))) =
                    self.heap.find(self.global_object, &name)
                {
                    self.heap
                        .define_accessor(object, &name, getter, true, Attr::hidden());
                    let setter = self.heap.setter(self.global_object, &name);
                    if let Some(setter) = setter {
                        self.heap
                            .define_accessor(object, &name, setter, false, Attr::hidden());
                    }
                    continue;
                }
                let value = self.heap.get_property(self.global_object, &name);
                self.heap.define(object, &name, value, Attr::hidden());
            }
        }
        self.global_object = object;
        self.global_this = Value::Object(object);
        for name in ["window", "globalThis", "self"] {
            self.set_global_value(name, Value::Object(object));
        }
    }

    /// Read a global, `undefined` when it does not exist.
    pub fn global_value(&self, name: &str) -> Value {
        match self.lexicals.get(name) {
            Some(value) => value.clone(),
            None => self.heap.get_property(self.global_object, name),
        }
    }

    /// Call a function value from a native, mapping unwinds to errors.
    pub fn call_function(
        &mut self,
        callee: Value,
        this: Value,
        args: Vec<Value>,
    ) -> Result<Value, JsError> {
        // Called by the host: a new task, with a budget of its own.
        if self.depth == 0 {
            self.steps = 0;
        }
        self.call_value(callee, this, args)
            .map_err(|unwind| self.js_error(unwind))
    }

    /// A whole task of the host's: the call and then its microtasks, collecting
    /// as it goes. The caller must hold no object the engine cannot reach.
    pub fn call_task(&mut self, callee: Value, args: Vec<Value>) -> Result<Value, JsError> {
        self.safe = self.depth == 0 && self.plain_closure(&callee);
        let called = self.call_function(callee, Value::Undefined, args);
        self.safe = false;
        let held = self.job.len();
        self.job.extend(called.as_ref().ok().cloned());
        let after = self.run_microtasks();
        self.job.truncate(held);
        called.and_then(|value| after.map(|()| value))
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

    /// The value a `catch` would get.
    fn thrown(&mut self, unwind: Unwind) -> Value {
        match unwind {
            Unwind::Throw(value) => value,
            Unwind::Error(error) => self.error_object_for(&error),
        }
    }

    /// Install the host clock, in milliseconds. Without one, every timer is
    /// considered due as soon as the host asks for them.
    pub fn set_clock(&mut self, clock: fn() -> u64) {
        self.clock = Some(clock);
    }

    /// Time stands still for scripts, apart from [`Engine::advance_clock`],
    /// until [`Engine::release_clock`].
    pub fn hold_clock(&mut self) {
        self.held = self.clock.map(|clock| (clock() + self.ahead, 0));
    }

    pub fn advance_clock(&mut self, by: u64) {
        if let Some((held, _)) = &mut self.held {
            *held += by;
        }
    }

    /// Follows the host's clock again, without going back.
    pub fn release_clock(&mut self) {
        if let Some((held, _)) = self.held.take() {
            self.ahead = held.saturating_sub(self.now_ms());
        }
    }

    /// The time a script sees.
    pub(crate) fn script_ms(&mut self) -> f64 {
        let ms = match &mut self.held {
            Some((held, looks)) => {
                // A script that waits by looking at the clock has to finish.
                *looks = looks.wrapping_add(1);
                *held += u64::from(*looks % 1000 == 0);
                *held
            }
            None => self.now_ms() + self.ahead,
        };
        ms as f64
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
        if self.depth == 0 && self.heap.live_len() > self.collect_at {
            self.collect();
        }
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
        // No longer among the timers, and not all called yet.
        let held = self.job.len();
        for timer in &ready {
            self.job.push(timer.callback.clone());
            self.job.extend(timer.args.iter().cloned());
        }
        for mut timer in ready {
            let args = core::mem::take(&mut timer.args);
            self.safe = self.plain_closure(&timer.callback);
            let called = self.call_function(timer.callback.clone(), Value::Undefined, args);
            self.safe = false;
            if let Err(error) = called {
                self.job.truncate(held);
                return Err(error);
            }
            self.run_microtasks()?;
            if let Some(step) = timer.every {
                timer.due = self.now_ms().saturating_add(step);
                self.timers.push(timer);
            }
        }
        self.job.truncate(held);
        Ok(ran)
    }

    /// Whether calling `callee` goes straight to `run`, with nothing kept
    /// aside: not a native, proxy, bound, async or generator function.
    fn plain_closure(&self, callee: &Value) -> bool {
        matches!(callee, Value::Object(id) if matches!(
            self.heap.get(*id),
            Some(Object::Function { proto, .. }) if !proto.is_async && !proto.is_generator
        ))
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
        self.safe = true;
        let run = self.run_global(source);
        self.safe = false;
        match run {
            Ok(value) => {
                let held = self.job.len();
                self.job.push(value.clone());
                let ran = self.run_microtasks();
                self.job.truncate(held);
                ran?;
                if self.heap.live_len() > self.collect_at {
                    self.sweep_keeping(&value);
                }
                Ok(value)
            }
            Err(unwind) => Err(self.js_error(unwind)),
        }
    }

    /// [`Self::eval`] for a script that came from `address`: its `import()` and
    /// its errors say so.
    pub fn eval_from(&mut self, source: &str, address: &str) -> Result<Value, JsError> {
        self.next_origin = Some(Rc::from(address));
        self.eval(source)
    }

    pub(crate) fn set_next_origin(&mut self, address: Option<Rc<str>>) {
        self.next_origin = address;
    }

    /// Remembers where `text` came from, if that was said.
    fn note_origin(&mut self, text: &Rc<str>) -> usize {
        let at = text.as_ptr() as usize;
        // A page that makes functions without end does not fill the memory.
        if let Some(address) = self.next_origin.take()
            && self.origins.len() < 8192
        {
            let _text = text.clone();
            self.origins.insert(at, Origin { address, _text });
        }
        at
    }

    /// The functions that are running, newest first.
    fn running(&self) -> impl Iterator<Item = &Chunk> {
        #[cfg(jit)]
        let mut runs = self.jit_runs.iter().rev().peekable();
        // Compiled code may be all there is: a timer calls it with no trace.
        (0..=self.trace.len()).rev().flat_map(move |at| {
            let mut list: Vec<&Chunk> = Vec::new();
            #[cfg(jit)]
            while let Some((_, ctx)) = runs.next_if(|(len, _)| *len == at) {
                // SAFETY: a run takes itself off before its context goes.
                let run = unsafe { &**ctx };
                list.extend(run.chunks());
                list.pop();
            }
            list.extend(at.checked_sub(1).map(|at| &*self.trace[at]));
            list
        })
    }

    /// Where the innermost running script that came from somewhere did.
    pub fn origin(&self) -> Option<Rc<str>> {
        let mut scripts = self.running().map(|chunk| chunk.script);
        scripts.find_map(|script| Some(self.origins.get(&script)?.address.clone()))
    }

    /// Another script of the same page, run from a native: it shares the global
    /// declarations, and no step reset, microtasks or sweep.
    pub fn eval_script(&mut self, source: &str) -> Result<Value, JsError> {
        self.nest(1).map_err(|unwind| self.js_error(unwind))?;
        let run = self.run_global(source);
        self.depth -= 1;
        run.map_err(|unwind| self.js_error(unwind))
    }

    /// An indirect `eval`: global scope, inside the running script, so no
    /// step reset, microtasks or sweep.
    pub(crate) fn eval_nested(&mut self, source: &str) -> Result<Value, JsError> {
        let stack = self.stack_base();
        // `new Function` belongs to whoever calls it.
        let origin = self.origin();
        let program = crate::parser::parse_from(source, stack)?;
        let mut chunk =
            crate::compiler::Compiler::compile_eval(&program, None, false, false, stack, false)?;
        self.next_origin = origin;
        chunk.script = self.note_origin(&program.source);
        drop(program);
        self.run_chunk(chunk)
            .map_err(|unwind| self.js_error(unwind))
    }

    /// A direct `eval`, which sees the names of the object `scope` first.
    // shortcut: its own top-level declarations become globals.
    pub(crate) fn eval_in(&mut self, source: &str, scope: Value) -> Result<Value, JsError> {
        const SCOPE: &str = "$iron_scope";
        let has = |name: &str| match &scope {
            Value::Object(id) => self.heap.attributes(*id, name).is_some(),
            _ => false,
        };
        // The `this` getter was made by the code around: its environment is
        // where `super` starts from.
        let around = match &scope {
            Value::Object(id) => match self.heap.getter(*id, "this") {
                Some(Value::Object(getter)) => match self.heap.get(getter) {
                    Some(Object::Function { env, .. }) => env.clone(),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let stack = self.stack_base();
        let context = crate::parser::EvalContext {
            stack,
            strict: has("@strict"),
            new_target: has("new.target"),
            super_property: around.as_ref().is_some_and(|env| home_env(env).is_ok()),
            super_call: has("@super"),
            field: has("@field"),
        };
        let program = crate::parser::parse_eval(source, context, &|name| {
            has(&alloc::format!("@private{}", &name[2..]))
        })?;
        let strict = has("@strict") || crate::compiler::has_use_strict(&program.body);
        let outer_vars = has("@vars") && !strict;
        let chunk = crate::compiler::Compiler::compile_eval(
            &program,
            Some(SCOPE),
            strict,
            has("@arguments"),
            stack,
            outer_vars,
        )?;
        let mut names = if strict {
            Vec::new()
        } else {
            crate::compiler::Compiler::var_names_of(&program)
        };
        if names.iter().any(|name| has(&alloc::format!("@lex {name}"))) {
            let message = "SyntaxError: eval cannot redeclare a lexical name";
            return Err(JsError::new(String::from(message), 0, 0));
        }
        if !outer_vars {
            names.clear();
        }
        drop(program);
        if has("@vars") {
            self.eval_vars(&scope, names)
                .map_err(|unwind| self.js_error(unwind))?;
        }
        self.set_global_value(SCOPE, scope);
        let env = ScopeEnv::new(0, chunk.n_locals, around, &chunk.let_slots);
        self.run_in(chunk, env)
            .map_err(|unwind| self.js_error(unwind))
    }

    /// Puts the names a function's `eval`s have added on `scope`, and adds
    /// `names` to them.
    fn eval_vars(&mut self, scope: &Value, names: Vec<String>) -> Result<(), Unwind> {
        let vars = self.get_property(scope, "@vars")?;
        let names = names.into_iter().map(|name| Value::Str(name.into()));
        let names = Value::Object(self.heap.alloc_array(names.collect()));
        let helper = self.global_value("$iron_eval_vars");
        self.call_value(
            helper,
            Value::Undefined,
            alloc::vec![scope.clone(), vars, names],
        )?;
        Ok(())
    }

    /// [`Self::compile_module`] for a module that came from `address`.
    pub fn compile_module_from(
        &mut self,
        source: &str,
        address: &str,
    ) -> Result<(Value, Vec<String>, bool), JsError> {
        self.next_origin = Some(Rc::from(address));
        self.compile_module(source)
    }

    /// Compile an ES module to its factory function (see
    /// [`crate::parser::Module`]) and list what it imports. The factory is not
    /// rooted: store it before the next `eval`.
    pub fn compile_module(&mut self, source: &str) -> Result<(Value, Vec<String>, bool), JsError> {
        let (mut factory, links) = self.compile_linked(source)?;
        // A module that never waits is a generator, for `import defer`. A
        // host's linker gets the promise it expects.
        if !links.is_async {
            self.pin(factory.clone());
            let adapt = "(function (f) { return async function (e, r, s, m, i, x) {\
                         const g = f(e, r, s, m, i, x); g.next(); await r(); g.next() } })";
            let adapter = self
                .run_global(adapt)
                .map_err(|unwind| self.js_error(unwind))?;
            factory = self.call_function(adapter, Value::Undefined, alloc::vec![factory])?;
        }
        Ok((factory, links.requests, links.is_async))
    }

    /// [`Engine::compile_module`] with everything a linker resolves names by.
    pub(crate) fn compile_linked(
        &mut self,
        source: &str,
    ) -> Result<(Value, crate::parser::Linkage), JsError> {
        let (count, bytes) = (
            self.modules.0 + 1,
            self.modules.1.saturating_add(source.len()),
        );
        if count > MAX_MODULES || bytes > MAX_MODULE_BYTES {
            return Err(JsError::new(String::from("too many modules"), 0, 0));
        }
        self.modules = (count, bytes);
        let module = crate::parser::parse_module(source)?;
        let links = crate::parser::Linkage {
            requests: module.requests.clone(),
            eager: module.eager.clone(),
            is_async: module.is_async,
            imports: module.imports.clone(),
            indirect: module.indirect.clone(),
            stars: module.stars.clone(),
            local: module.local.clone(),
        };
        let text = module.source.clone();
        let mut chunk = crate::compiler::Compiler::compile_module(module)?;
        chunk.script = self.note_origin(&text);
        self.steps = 0;
        match self.run_chunk(chunk) {
            Ok(factory) => Ok((factory, links)),
            Err(unwind) => Err(self.js_error(unwind)),
        }
    }

    /// The stack floor of the running script, or of one starting here.
    fn stack_base(&self) -> usize {
        if self.depth == 0 {
            crate::stack_floor(self.limits.stack_bytes)
        } else {
            self.stack
        }
    }

    fn run_global(&mut self, source: &str) -> Result<Value, Unwind> {
        let stack = self.stack_base();
        // The tree is freed before the script runs.
        let chunk = {
            let program = crate::parser::parse_from(source, stack).map_err(Unwind::Error)?;
            let mut chunk = crate::compiler::Compiler::compile_program(&program, stack)
                .map_err(Unwind::Error)?;
            chunk.script = self.note_origin(&program.source);
            self.declare_script(&program)?;
            chunk
        };
        self.run_chunk(chunk)
    }

    /// The standard's GlobalDeclarationInstantiation: a script whose names
    /// clash with what is there declares nothing and does not run.
    fn declare_script(&mut self, program: &crate::ast::Program) -> Result<(), Unwind> {
        let taken = self.lexicals.keys().cloned().collect();
        let [lexical, vars, functions] = crate::compiler::Compiler::script_names(program, taken);
        let global = self.global_object;
        let clash = |name: &String| {
            broken(&alloc::format!(
                "SyntaxError: `{name}` has already been declared"
            ))
        };
        for name in &lexical {
            if self.lexicals.contains_key(name)
                || self.script_vars.contains(name)
                || matches!(self.heap.attributes(global, name), Some(a) if !a.configurable)
            {
                return Err(clash(name));
            }
        }
        if let Some(name) = vars.iter().find(|name| self.lexicals.contains_key(*name)) {
            return Err(clash(name));
        }
        let open = self.extensible(global)?;
        let refused = vars
            .iter()
            .find(|name| match self.heap.attributes(global, name) {
                None => !open,
                Some(a) => {
                    functions.contains(name) && !a.configurable && !(a.writable && a.enumerable)
                }
            });
        if let Some(name) = refused {
            let message = alloc::format!("cannot declare the global `{name}`");
            return Err(type_error(&message));
        }
        self.script_vars.extend(vars);
        Ok(())
    }

    fn run_chunk(&mut self, chunk: Chunk) -> Result<Value, Unwind> {
        let env = ScopeEnv::new(0, chunk.n_locals, None, &chunk.let_slots);
        self.run_in(chunk, env)
    }

    fn run_in(&mut self, chunk: Chunk, env: Rc<ScopeEnv>) -> Result<Value, Unwind> {
        env.set(0, self.global_this.clone());
        match self.run(&mut Frame::new(Rc::new(chunk), env, false))? {
            Exit::Return(value) => Ok(value),
            _ => Err(broken("a script cannot pause")),
        }
    }

    /// Objects still allocated. Useful after [`Engine::collect`].
    pub fn live_objects(&self) -> usize {
        self.heap.live_len()
    }

    /// Free every object the script left unreachable. Run automatically after
    /// a script once the heap has grown enough; safe to call between scripts.
    /// Collects at a host's task boundary, where nothing runs and all it keeps
    /// is reachable or pinned. No script collects while it runs, so without
    /// this the garbage of a resting page's tasks reaches the memory limit.
    pub fn collect_if_due(&mut self) {
        if self.depth == 0 && self.heap.live_len() > self.collect_at {
            self.collect();
        }
    }

    pub fn collect(&mut self) -> usize {
        self.sweep_keeping(&Value::Undefined)
    }

    /// Collects, keeping globals, pinned values, pending timers, queued promise
    /// work and `value`.
    fn sweep_keeping(&mut self, value: &Value) -> usize {
        self.sweep_from(value, Vec::new(), Vec::new())
    }

    /// Whether the running script should stop for a collection.
    #[inline]
    fn due(&self) -> bool {
        self.collectable
            && self.jit_depth == 0
            && (cfg!(feature = "gc-stress") || self.heap.live_len() > self.collect_at)
    }

    /// Collects in the middle of a script, between two instructions.
    #[cold]
    #[inline(never)]
    fn safepoint(&mut self, base: &Frame, calls: &[Box<Frame>]) {
        let (mut values, mut envs) = (Vec::new(), Vec::new());
        for frame in core::iter::once(base).chain(calls.iter().map(|frame| &**frame)) {
            frame.trace(&mut |value| values.push(value.clone()), &mut envs);
        }
        values.extend(self.missing.iter().filter_map(|(object, _)| object.clone()));
        self.sweep_from(&Value::Undefined, values, envs);
        // Close to the memory limit, do not collect at every step.
        self.collect_at = self.collect_at.max(self.heap.live_len() + 10_000);
    }

    fn sweep_from(&mut self, value: &Value, more: Vec<Value>, envs: Vec<Rc<ScopeEnv>>) -> usize {
        let mut roots: Vec<Value> = self.lexicals.values().cloned().collect();
        roots.extend([
            value.clone(),
            self.global_this.clone(),
            Value::Object(self.global_object),
        ]);
        roots.extend(self.pinned.iter().chain(&self.last_caught).cloned());
        // Kept, so that no other function takes their place.
        roots.extend(
            self.array_methods
                .iter()
                .flatten()
                .map(|id| Value::Object(*id)),
        );
        roots.extend(self.templates.values().map(|(_, strings)| strings.clone()));
        roots.extend(
            self.symbol_registry
                .iter()
                .map(|(_, id)| Value::Object(*id)),
        );
        for timer in &self.timers {
            roots.push(timer.callback.clone());
            roots.extend(timer.args.iter().cloned());
        }
        for task in &self.microtasks {
            roots.push(task.callback.clone());
            roots.push(task.value.clone());
            roots.extend(task.child.map(Value::Object));
        }
        if let Some(wasm) = &self.wasm {
            wasm.roots(&mut roots);
        }
        roots.extend(more);
        roots.extend(self.job.iter().cloned());
        let collected = self.heap.collect_from(&roots, envs);
        crate::wasm::sweep(self);
        // Below the memory limit, so garbage alone never reaches it.
        self.collect_at = (self.heap.live_len() * 2 + 10_000).min(self.limits.max_memory / 4 * 3);
        collected
    }

    /// Hold a value across collections, e.g. an object a native keeps.
    pub fn pin(&mut self, value: Value) {
        self.pinned.push(value);
    }

    /// Run the promise callbacks queued by the script, in order.
    pub fn run_microtasks(&mut self) -> Result<(), JsError> {
        let mut budget = 200_000usize;
        while let Some(task) = self.microtasks.pop_front() {
            if budget == 0 {
                return Err(JsError::new("microtask loop", 0, 0));
            }
            budget -= 1;
            if let Value::Object(id) = task.callback
                && matches!(self.heap.get(id), Some(Object::Coroutine { .. }))
            {
                let input = match task.catching {
                    true => Resume::Throw(task.value),
                    false => Resume::Next(task.value),
                };
                self.job.push(Value::Object(id));
                self.safe = true;
                let woken = self.wake(id, input);
                self.safe = false;
                self.job.pop();
                woken.map_err(|unwind| self.js_error(unwind))?;
                continue;
            }
            // `then` only runs its callback on fulfilment; `catch` only on
            // rejection. In every other case the state flows to the child.
            let should_call = task.catching == (task.state == 2.0);
            if !should_call || task.callback.is_nullish() {
                if let Some(child) = task.child {
                    self.settle_promise(child, task.state, task.value);
                }
                continue;
            }
            let held = self.job.len();
            self.job.extend(task.child.map(Value::Object));
            self.safe = self.plain_closure(&task.callback);
            let called = self.call_value(task.callback, Value::Undefined, vec![task.value]);
            self.safe = false;
            self.job.truncate(held);
            match called {
                Ok(value) => {
                    if let Some(child) = task.child {
                        self.settle_with_value(child, value);
                    }
                }
                Err(unwind) => match task.child {
                    Some(child) if !is_fatal_limit(&unwind) => {
                        let value = self.thrown(unwind);
                        self.settle_promise(child, 2.0, value);
                    }
                    _ => return Err(self.js_error(unwind)),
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
        self.microtasks.push_back(Microtask {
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
            // A promise given a `then` of its own is waited for through it.
            && (self.heap.get_property(*source, "$plain") != Value::Undefined
                || self
                    .get_property(&value, "then")
                    .is_ok_and(|then| then == self.heap.get_property(Proto::Promise.id(), "$then")))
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
            let reaction = vec![Value::Undefined, Value::Object(child), Value::Bool(false)];
            self.add_reaction(*source, reaction);
            return;
        }
        // Any object with a `then` method is waited for, like a promise.
        if matches!(value, Value::Object(_)) {
            match self.get_known(&value, Known::Then) {
                Ok(then) if then.typeof_str(&self.heap) == "function" => {
                    let job = crate::stdlib::thenable_job(self, then);
                    return self.queue_microtask(job, value, Some(child), 1.0, false);
                }
                Ok(_) => {}
                Err(unwind) => {
                    let error = self.thrown(unwind);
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
        if state == 2.0 && !matches!(self.heap.get_property(id, "$cb"), Value::Object(_)) {
            self.note_rejection(id);
        }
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

    /// Rejected with nobody listening, for [`Engine::take_unhandled`]. A
    /// global array keeps them alive.
    fn note_rejection(&mut self, id: ObjId) {
        let list = match self.global_value("$iron_rejected") {
            Value::Object(list) => list,
            _ => {
                let list = self.heap.alloc_array(Vec::new());
                self.set_global_value("$iron_rejected", Value::Object(list));
                list
            }
        };
        if let Some(list) = self.heap.array_mut(list)
            && list.len() < 256
        {
            list.push(Value::Object(id));
        }
    }

    /// Somebody now listens to the rejected promise `id`.
    pub(crate) fn rejection_handled(&mut self, id: ObjId) {
        self.heap
            .set_hidden_property(id, "$handled", Value::Bool(true));
        if self.heap.get_property(id, "$reported").truthy() {
            self.note_rejection(id);
        }
    }

    /// The rejections to tell the host about, after the microtasks ran: each
    /// with its reason, and `true` when one told before has been handled since.
    pub fn take_unhandled(&mut self) -> Vec<(Value, Value, bool)> {
        let mut out = Vec::new();
        let Value::Object(list) = self.global_value("$iron_rejected") else {
            return out;
        };
        let noted = match self.heap.array_mut(list) {
            Some(list) if !list.is_empty() => core::mem::take(list),
            _ => return out,
        };
        for promise in noted {
            let Value::Object(id) = promise else { continue };
            let handled = self.heap.get_property(id, "$handled").truthy();
            if handled != self.heap.get_property(id, "$reported").truthy() {
                continue;
            }
            if !handled {
                self.heap
                    .set_hidden_property(id, "$reported", Value::Bool(true));
            }
            let reason = self.heap.get_property(id, "$value");
            out.push((promise, reason, handled));
        }
        out
    }

    pub(crate) fn global_object_id(&self) -> ObjId {
        self.global_object
    }

    /// Register a global native function, e.g. `console.log`.
    pub fn define_native(&mut self, name: &str, function: NativeFn) {
        let id = self.heap.alloc_native(name, function);
        self.set_global_value(name, Value::Object(id));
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
            let label = match name.strip_prefix("@@") {
                Some(sym) => alloc::format!("get [Symbol.{sym}]"),
                None => alloc::format!("get {name}"),
            };
            let accessor = self.heap.alloc_native(&label, function);
            self.heap
                .define_accessor(*id, name, Value::Object(accessor), true, Attr::hidden());
        }
    }

    /// Add a native setter for a host object property.
    pub fn define_setter(&mut self, object: &Value, name: &str, function: NativeFn) {
        if let Value::Object(id) = object {
            let label = match name.strip_prefix("@@") {
                Some(sym) => alloc::format!("set [Symbol.{sym}]"),
                None => alloc::format!("set {name}"),
            };
            let accessor = self.heap.alloc_native(&label, function);
            self.heap
                .define_accessor(*id, name, Value::Object(accessor), false, Attr::hidden());
        }
    }

    /// Add a native method to a host object, e.g. `document.getElementById`.
    pub fn define_method(&mut self, object: &Value, name: &str, function: NativeFn) {
        if let Value::Object(id) = object {
            let label = match name.strip_prefix("@@") {
                Some(sym) => alloc::format!("[Symbol.{sym}]"),
                None => String::from(name),
            };
            let method = self.heap.alloc_native(&label, function);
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
            self.heap.handles.insert(*id, handle);
        }
    }

    /// The handle stored by [`Engine::set_host_handle`], if any: the object's
    /// own, or else that of the nearest prototype.
    pub fn host_handle(&self, object: &Value) -> Option<u64> {
        let Value::Object(id) = object else {
            return None;
        };
        self.heap
            .chain(*id)
            .find_map(|owner| self.heap.handles.get(&owner).copied())
    }

    // --------------------------------------------------------------- running

    /// Counts what is about to nest in the Rust stack, which has to hold it.
    fn nest(&mut self, units: usize) -> Result<(), Unwind> {
        if self.depth + units > MAX_DEPTH
            && crate::stack_mark().saturating_sub(self.stack) < STACK_LEFT
        {
            return Err(stack_overflow());
        }
        self.depth += units;
        Ok(())
    }

    /// Spends one step of the budget.
    pub(crate) fn count(&mut self) -> Result<(), Unwind> {
        self.steps += 1;
        if self.steps > self.limits.max_steps {
            return Err(broken("execution step limit exceeded"));
        }
        Ok(())
    }

    /// Spends the cost of a stretch of code at once: a loop going round, or a
    /// function being entered. Straight-line code is bounded by its length.
    fn charge(&mut self, cost: u64) -> Result<(), Unwind> {
        self.steps = self.steps.saturating_add(cost);
        if self.steps > self.limits.max_steps {
            return Err(broken("execution step limit exceeded"));
        }
        Ok(())
    }

    /// Takes a jump; going backwards costs what will run again.
    fn jump(&mut self, frame: &mut Frame, offset: i32) -> Result<(), Unwind> {
        if offset < 0 {
            self.charge(u64::from(offset.unsigned_abs()))?;
        }
        frame.ip = jump_target(frame.ip, offset)?;
        Ok(())
    }

    fn check_memory(&self) -> Result<(), Unwind> {
        if self.heap.live_len() > self.limits.max_memory {
            return Err(broken("memory limit exceeded"));
        }
        Ok(())
    }

    /// Delivers a comparison: a branch waiting for it takes it without going
    /// through the stack.
    #[inline(always)]
    fn branch(&mut self, chunk: &Chunk, frame: &mut Frame, truth: bool) -> Result<(), Unwind> {
        if let Some(&Op::JumpIfFalse(offset)) = chunk.code.get(frame.ip) {
            if truth && matches!(chunk.code.get(frame.ip + 1), Some(Op::Pop)) {
                frame.ip += 2;
                return Ok(());
            }
            if !truth {
                frame.ip += 1;
                frame.push(Value::Bool(false));
                return self.jump(frame, offset);
            }
        }
        frame.push(Value::Bool(truth));
        Ok(())
    }

    /// Pushes a register, which may still be in its dead zone.
    #[inline(always)]
    fn push_reg(&mut self, chunk: &Chunk, frame: &mut Frame, slot: u16) -> Result<(), Unwind> {
        match frame.reg(slot) {
            &Value::Number(number) => frame.push(Value::Number(number)),
            value => {
                let value = value.clone();
                self.check_tdz(chunk, frame.ip, &value)?;
                frame.push(value);
            }
        }
        Ok(())
    }

    /// An arithmetic operator on anything but two numbers.
    #[cold]
    #[inline(never)]
    fn operator(&mut self, frame: &mut Frame, op: Op) -> Result<(), Unwind> {
        let (right, left) = (frame.pop(), frame.pop());
        let value = self.binary(op, left, right)?;
        frame.push(value);
        Ok(())
    }

    /// Runs `base` until it stops, with the calls it makes.
    fn run(&mut self, base: &mut Frame) -> Result<Exit, Unwind> {
        if self.depth == 0 {
            self.stack = crate::stack_floor(self.limits.stack_bytes);
        }
        self.nest(3)?;
        let frames = self.trace.len();
        self.trace.push(base.chunk.clone());
        let safe = core::mem::take(&mut self.safe) && self.depth == 3;
        let outer = core::mem::replace(&mut self.collectable, safe);
        let exit = self.run_frames(base);
        self.collectable = outer;
        self.trace.truncate(frames);
        self.depth -= 3;
        exit
    }

    #[allow(clippy::vec_box)] // Frames move between here and coroutines.
    fn run_frames(&mut self, base: &mut Frame) -> Result<Exit, Unwind> {
        let mut calls: Vec<Box<Frame>> = Vec::new();
        loop {
            let frame = calls.last_mut().map_or(&mut *base, |frame| &mut **frame);
            let unwind = match self.dispatch(frame) {
                Ok(Exit::Call(next)) => {
                    // A proper tail call: its caller has nothing left to do.
                    if calls.last().is_some_and(|caller| caller.returns_at_once()) {
                        self.trace.pop();
                        if let Some(done) = calls.pop() {
                            let _ = self.finish(done, Value::Undefined);
                        }
                    }
                    if self.trace.len() < MAX_FRAMES {
                        self.trace.push(next.chunk.clone());
                        calls.push(next);
                        if self.due() {
                            self.safepoint(base, &calls);
                        }
                        continue;
                    }
                    stack_overflow()
                }
                Ok(Exit::Return(value)) if !calls.is_empty() => {
                    self.trace.pop();
                    let result = calls
                        .pop()
                        .map_or(Ok(Value::Undefined), |f| self.finish(f, value));
                    match result {
                        Ok(value) => {
                            calls
                                .last_mut()
                                .map_or(&mut *base, |frame| &mut **frame)
                                .push(value);
                            continue;
                        }
                        Err(unwind) => unwind,
                    }
                }
                Ok(Exit::Calls(next)) => {
                    if self.trace.len() + next.len() <= MAX_FRAMES {
                        self.trace
                            .extend(next.iter().map(|frame| frame.chunk.clone()));
                        calls.extend(next);
                        if self.due() {
                            self.safepoint(base, &calls);
                        }
                        continue;
                    }
                    stack_overflow()
                }
                Ok(Exit::Safepoint) => {
                    self.safepoint(base, &calls);
                    continue;
                }
                Ok(exit) => return Ok(exit),
                Err(unwind) => unwind,
            };
            if is_fatal_limit(&unwind) {
                return Err(unwind);
            }
            let mut value = self.thrown(unwind);
            self.last_caught = Some(value.clone());
            loop {
                let frame = calls.last_mut().map_or(&mut *base, |frame| &mut **frame);
                let Some(uncaught) = frame.catch(value) else {
                    break;
                };
                value = uncaught;
                if calls.pop().is_none() {
                    self.last_caught = None;
                    return Err(Unwind::Throw(value));
                }
                self.trace.pop();
            }
        }
    }

    /// Runs `frame` until it returns, pauses or calls a function.
    ///
    /// Only what loops are made of is matched here: every other arm in this
    /// function costs the hot ones registers.
    fn dispatch(&mut self, frame: &mut Frame) -> Result<Exit, Unwind> {
        let chunk = frame.chunk.clone();
        loop {
            // Matched in place: copying it out would unpack every operand.
            let Some(at) = chunk.code.get(frame.ip) else {
                return Err(broken("execution ran past the end of the code"));
            };
            frame.ip += 1;
            match *at {
                Op::Const(index) => frame.push(match chunk.constants.get(index as usize) {
                    Some(Constant::Number(number)) => Value::Number(*number),
                    Some(Constant::Str(text)) => Value::Str(text.clone()),
                    Some(Constant::BigInt(number)) => crate::bigint::value(number.clone()),
                    _ => return Err(broken("invalid constant")),
                }),
                Op::Pop => {
                    frame.pop();
                }
                Op::GetReg(slot) => self.push_reg(&chunk, frame, slot)?,
                Op::SetReg(slot) => {
                    if let (Some(top), Some(register)) =
                        (frame.stack.last(), frame.regs.get_mut(slot as usize))
                    {
                        match (register, top) {
                            (Value::Number(old), Value::Number(new)) => *old = *new,
                            (register, top) => *register = top.clone(),
                        }
                    }
                }
                Op::PopReg(slot) => {
                    frame.ip += 1;
                    if let (Some(&Value::Number(new)), Some(Value::Number(old))) =
                        (frame.stack.last(), frame.regs.get_mut(slot as usize))
                    {
                        *old = new;
                        frame.stack.truncate(frame.stack.len() - 1);
                    } else {
                        let value = frame.pop();
                        frame.set_reg(slot, value);
                    }
                }
                Op::Bump(slot, step, skip) => {
                    if let Some(Value::Number(number)) = frame.regs.get_mut(slot as usize) {
                        *number += f64::from(step);
                        frame.ip += skip as usize;
                    } else {
                        self.push_reg(&chunk, frame, slot)?;
                    }
                }
                Op::RegConst(slot, index) => {
                    if let Some(&Value::Number(a)) = frame.regs.get(slot as usize)
                        && let Some(&Constant::Number(b)) = chunk.constants.get(index as usize)
                        && let Some(&next) = chunk.code.get(frame.ip + 1)
                    {
                        frame.ip += 2;
                        match compare_numbers(next, a, b) {
                            Some(truth) => self.branch(&chunk, frame, truth)?,
                            None => frame.push(Value::Number(arithmetic(next, a, b))),
                        }
                    } else {
                        self.push_reg(&chunk, frame, slot)?;
                    }
                }
                Op::RegOperand(slot) => {
                    if let Some(&Value::Number(b)) = frame.regs.get(slot as usize)
                        && let Some(Value::Number(a)) = frame.stack.last_mut()
                        && let Some(&next) = chunk.code.get(frame.ip)
                    {
                        frame.ip += 1;
                        match compare_numbers(next, *a, b) {
                            Some(truth) => {
                                frame.stack.truncate(frame.stack.len() - 1);
                                self.branch(&chunk, frame, truth)?;
                            }
                            None => *a = arithmetic(next, *a, b),
                        }
                    } else {
                        self.push_reg(&chunk, frame, slot)?;
                    }
                }
                Op::ConstOperand(index) => {
                    let Some(&Constant::Number(b)) = chunk.constants.get(index as usize) else {
                        return Err(broken("invalid constant"));
                    };
                    if let Some(Value::Number(a)) = frame.stack.last_mut()
                        && let Some(&next) = chunk.code.get(frame.ip)
                    {
                        frame.ip += 1;
                        match compare_numbers(next, *a, b) {
                            Some(truth) => {
                                frame.stack.truncate(frame.stack.len() - 1);
                                self.branch(&chunk, frame, truth)?;
                            }
                            None => *a = arithmetic(next, *a, b),
                        }
                    } else {
                        frame.push(Value::Number(b));
                    }
                }
                Op::RegReg(first, second) => {
                    self.push_reg(&chunk, frame, first)?;
                    frame.ip += 1;
                    self.push_reg(&chunk, frame, second)?;
                }
                // -------------------------------------------------- jumps
                Op::Jump(offset) => {
                    self.jump(frame, offset)?;
                    if offset < 0 {
                        if self.due() {
                            return Ok(Exit::Safepoint);
                        }
                        if let Some(exit) = crate::jit::try_osr(self, frame, frame.ip)? {
                            return Ok(exit);
                        }
                    }
                }
                Op::JumpIfFalse(offset) => {
                    if !frame.stack.last().is_some_and(Value::truthy) {
                        self.jump(frame, offset)?;
                    }
                }
                // ------------------------------------------------- operators
                Op::Add => {
                    if let [.., Value::Number(left), Value::Number(b)] = &mut frame.stack[..] {
                        let (a, b) = (*left, *b);
                        *left = a + b;
                        frame.stack.truncate(frame.stack.len() - 1);
                    } else {
                        self.operator(frame, Op::Add)?;
                    }
                }
                Op::Sub => {
                    if let [.., Value::Number(left), Value::Number(b)] = &mut frame.stack[..] {
                        let (a, b) = (*left, *b);
                        *left = a - b;
                        frame.stack.truncate(frame.stack.len() - 1);
                    } else {
                        self.operator(frame, Op::Sub)?;
                    }
                }
                Op::Mul => {
                    if let [.., Value::Number(left), Value::Number(b)] = &mut frame.stack[..] {
                        let (a, b) = (*left, *b);
                        *left = a * b;
                        frame.stack.truncate(frame.stack.len() - 1);
                    } else {
                        self.operator(frame, Op::Mul)?;
                    }
                }
                Op::Div => {
                    if let [.., Value::Number(left), Value::Number(b)] = &mut frame.stack[..] {
                        let (a, b) = (*left, *b);
                        *left = a / b;
                        frame.stack.truncate(frame.stack.len() - 1);
                    } else {
                        self.operator(frame, Op::Div)?;
                    }
                }
                Op::Mod => {
                    if let [.., Value::Number(left), Value::Number(b)] = &mut frame.stack[..] {
                        let (a, b) = (*left, *b);
                        *left = math::modulo(a, b);
                        frame.stack.truncate(frame.stack.len() - 1);
                    } else {
                        self.operator(frame, Op::Mod)?;
                    }
                }
                Op::Lt | Op::Gt | Op::Le | Op::Ge => {
                    if let [.., Value::Number(a), Value::Number(b)] = frame.stack[..]
                        && let Some(truth) = compare_numbers(*at, a, b)
                    {
                        frame.stack.truncate(frame.stack.len() - 2);
                        self.branch(&chunk, frame, truth)?;
                    } else {
                        let (right, left) = (frame.pop(), frame.pop());
                        let value = self.compare(*at, left, right)?;
                        frame.push(Value::Bool(value));
                    }
                }
                Op::GetGlobal(index) => {
                    if let Some(site) = chunk.hits.get(index as usize)
                        && let Some(value) = self.heap.cached_global(
                            self.global_object,
                            &site.hit,
                            self.lexical_stamp,
                        )
                        && let Some(Constant::Str(name)) = chunk.constants.get(index as usize)
                    {
                        frame.push(value.clone());
                        self.last_global = Some(name.clone());
                        self.last_prop = None;
                    } else {
                        self.get_global(&chunk, frame, index)?;
                    }
                }
                Op::SetGlobal(index) => {
                    if !matches!(
                        (chunk.hits.get(index as usize), frame.stack.last()),
                        (Some(site), Some(value))
                            if self.heap.write_global(
                                self.global_object,
                                &site.hit,
                                self.lexical_stamp,
                                value,
                            )
                    ) {
                        self.put_global(&chunk, frame, index)?;
                    }
                }
                Op::SetGlobalStrict(index) => {
                    if !matches!(
                        (chunk.hits.get(index as usize), frame.stack.last()),
                        (Some(site), Some(value))
                            if self.heap.write_global(
                                self.global_object,
                                &site.hit,
                                self.lexical_stamp,
                                value,
                            )
                    ) {
                        self.must_resolve(&chunk, index)?;
                        self.put_global(&chunk, frame, index)?;
                    }
                }
                Op::GetField(index) => {
                    frame.ip += 1;
                    if let Some(&Value::Object(id)) = frame.stack.last()
                        && let (Some(Constant::Str(name)), Some(site)) = (
                            chunk.constants.get(index as usize),
                            chunk.hits.get(index as usize),
                        )
                        && let Some(value) = self.heap.field(id, name, site)
                    {
                        // `name_callee` finds the name if this cannot be called.
                        self.last_prop = None;
                        if matches!(value, Value::Undefined) {
                            self.push_missing(Some(Value::Object(id)), name.clone());
                        }
                        frame.replace_top(value);
                    } else {
                        self.get_field(&chunk, frame, index)?;
                    }
                }
                Op::SetField(index, strict) => {
                    if let [.., Value::Object(id), value] = &frame.stack[..]
                        && let (Some(Constant::Str(name)), Some(site)) = (
                            chunk.constants.get(index as usize),
                            chunk.hits.get(index as usize),
                        )
                        && self.heap.set_field(*id, name, site, value)
                    {
                        let value = frame.pop();
                        frame.replace_top(value);
                    } else {
                        self.put_field(&chunk, frame, index, strict)?;
                    }
                }
                Op::GetProp => self.get_prop(frame)?,
                Op::SetProp | Op::SetPropStrict => {
                    self.put_prop(frame, matches!(*at, Op::SetPropStrict))?
                }
                Op::GetOuter(hops, slot) => {
                    let value = frame.slot(hops, slot);
                    self.check_tdz(&chunk, frame.ip, &value)?;
                    frame.push(value);
                }
                Op::SetOuter(hops, slot) => {
                    if let Some(env) = outer_env(&frame.env, hops) {
                        env.set(slot, frame.top());
                    }
                }
                Op::This => frame.push(frame.env.get(0)),
                Op::Undefined => frame.push(Value::Undefined),
                Op::GetLocal(slot) => {
                    let value = frame.env.get(slot);
                    self.check_tdz(&chunk, frame.ip, &value)?;
                    frame.push(value);
                }
                Op::SetLocal(slot) => frame.env.set(slot, frame.top()),
                Op::ToNumeric if matches!(frame.stack.last(), Some(Value::Number(_))) => {}
                Op::Inc | Op::Dec if matches!(frame.stack.last(), Some(Value::Number(_))) => {
                    if let Some(Value::Number(number)) = frame.stack.last_mut() {
                        *number += if *at == Op::Inc { 1.0 } else { -1.0 };
                    }
                }
                Op::Not => {
                    let truth = frame.stack.last().is_some_and(Value::truthy);
                    frame.replace_top(Value::Bool(!truth));
                }
                Op::StrictEq | Op::StrictNe => {
                    let right = frame.pop();
                    let equal = frame
                        .stack
                        .last()
                        .is_some_and(|left| strict_equals(left, &right));
                    let truth = equal == (*at == Op::StrictEq);
                    frame.replace_top(Value::Bool(truth));
                }
                Op::JumpIfTrue(offset) => {
                    if frame.stack.last().is_some_and(Value::truthy) {
                        self.jump(frame, offset)?;
                        if offset < 0 && self.due() {
                            return Ok(Exit::Safepoint);
                        }
                    }
                }
                Op::Dup => frame.push(frame.top()),
                Op::Call(count) => {
                    match crate::jit::try_call_simple(self, frame, count, false)? {
                        Tried::No => {}
                        Tried::Done => continue,
                        Tried::Frames(frames) => return Ok(Exit::Calls(frames)),
                    }
                    if let Some(next) = self.call_simple(frame, count, false)? {
                        return Ok(Exit::Call(next));
                    }
                    if !self.call_native(frame, count, false)? {
                        let args = self.arguments_from(frame, count);
                        let callee = frame.pop();
                        if let Some(call) = self.enter(frame, callee, Value::Undefined, args)? {
                            return Ok(call);
                        }
                    }
                }
                Op::CallMethod(count) => {
                    if let Some(call) = self.call_method(&chunk, frame, count)? {
                        return Ok(call);
                    }
                }
                Op::Return | Op::TailReturn => return Ok(Exit::Return(frame.pop())),
                _ => match self.rare(&chunk, frame, at)? {
                    // Forgetting a unit variant skips the call that would drop it.
                    next @ Exit::Next => core::mem::forget(next),
                    exit => return Ok(exit),
                },
            }
        }
    }

    /// The call on top of `frame`, if it is to a native without state of its
    /// own: it reads its arguments where they are, on the operand stack.
    fn call_native(&mut self, frame: &mut Frame, count: u8, method: bool) -> Result<bool, Unwind> {
        let Some(at) = frame.stack.len().checked_sub(usize::from(count) + 1) else {
            return Ok(false);
        };
        let Value::Object(id) = frame.stack[at] else {
            return Ok(false);
        };
        let Some(Object::Native {
            function, props, ..
        }) = self.heap.get(id)
        else {
            return Ok(false);
        };
        // Bound functions, `call`, `apply` and natives that receive
        // themselves are `begin`'s.
        // Bound functions, and those that settle a promise, are the call they
        // stand for.
        let stands_for = props.iter().any(|(name, ..)| name.starts_with('$'));
        if id == self.call_id || id == self.apply_id || stands_for {
            return Ok(false);
        }
        let function = *function;
        let from = at - usize::from(method);
        let this = match frame.stack.get(from) {
            Some(this) if method => this.clone(),
            _ => Value::Undefined,
        };
        let result = self.native(function, this, &frame.stack[at + 1..], None)?;
        frame.stack.truncate(from);
        frame.push(result);
        Ok(true)
    }

    /// `CallMethod`, out of the dispatch loop: its error path weighs on it.
    #[inline(never)]
    fn call_method(
        &mut self,
        chunk: &Chunk,
        frame: &mut Frame,
        count: u8,
    ) -> Result<Option<Exit>, Unwind> {
        if count <= 1 && self.dense_call(frame, count)? {
            return Ok(None);
        }
        match crate::jit::try_call_simple(self, frame, count, true)? {
            Tried::No => {}
            Tried::Done => return Ok(None),
            Tried::Frames(frames) => return Ok(Some(Exit::Calls(frames))),
        }
        if let Some(next) = self.call_simple(frame, count, true)? {
            return Ok(Some(Exit::Call(next)));
        }
        if self.call_native(frame, count, true)? {
            return Ok(None);
        }
        let mut count = count;
        if let Some(left) = self.forwarded(frame, count)? {
            count = left;
            if let Some(next) = self.call_simple(frame, count, true)? {
                return Ok(Some(Exit::Call(next)));
            }
        }
        let args = self.arguments_from(frame, count);
        let (callee, this) = (frame.pop(), frame.pop());
        let (at, held) = (frame.ip - 1, callee.clone());
        self.enter(frame, callee, this, args)
            .map_err(|unwind| self.name_callee(unwind, &held, chunk, at))
    }

    /// Turns `f.call(t, …)` and `f.apply(t, list)` on top of `frame`'s stack
    /// into the method call `t.f(…)` they stand for, so that it moves straight
    /// into its frame. Returns the arguments it then has, if it did.
    fn forwarded(&mut self, frame: &mut Frame, count: u8) -> Result<Option<u8>, Unwind> {
        let Some(at) = frame.stack.len().checked_sub(usize::from(count) + 1) else {
            return Ok(None);
        };
        let Some([Value::Object(target), Value::Object(id)]) = at
            .checked_sub(1)
            .and_then(|from| frame.stack.get(from..=at))
        else {
            return Ok(None);
        };
        let (target, id) = (*target, *id);
        if (id != self.call_id && id != self.apply_id)
            || !matches!(self.heap.get(target), Some(Object::Function { .. }))
        {
            return Ok(None);
        }
        let mut count = count;
        if id == self.apply_id && count > 1 {
            // Only a list that can be read without running anything.
            let spread = match &frame.stack[at + 2] {
                Value::Undefined | Value::Null => Vec::new(),
                &Value::Object(list) => match self.heap.dense(list) {
                    Some(items) if items.len() < 255 && !items.contains(&Value::Tdz) => {
                        items.clone()
                    }
                    _ => return Ok(None),
                },
                _ => return Ok(None),
            };
            frame.stack.truncate(at + 2);
            count = 1 + spread.len() as u8;
            frame.stack.extend(spread);
        }
        self.count()?;
        let this = if count == 0 {
            Value::Undefined
        } else {
            count -= 1;
            frame.stack.remove(at + 1)
        };
        frame.stack[at] = core::mem::replace(&mut frame.stack[at - 1], this);
        Ok(Some(count))
    }

    #[inline(never)]
    fn get_global(&mut self, chunk: &Chunk, frame: &mut Frame, index: u32) -> Result<(), Unwind> {
        let name = text(chunk, index)?;
        let Some(value) = self.global(&name)? else {
            self.push_missing(None, name.clone());
            let message = alloc::format!("{name} is not defined");
            return Err(reference_error(&message));
        };
        self.cache_global(chunk, index, &name);
        self.last_global = Some(name);
        self.last_prop = None;
        frame.push(value);
        Ok(())
    }

    #[inline(never)]
    fn is_resolvable(&mut self, name: &str) -> Result<bool, Unwind> {
        // `find` first, so that writing to an accessor does not run its getter.
        Ok(self.heap.find(self.global_object, name).is_some() || self.global(name)?.is_some())
    }

    /// Strict code creates no global by writing to it.
    fn must_resolve(&mut self, chunk: &Chunk, index: u32) -> Result<(), Unwind> {
        let name = text(chunk, index)?;
        if self.is_resolvable(&name)? {
            return Ok(());
        }
        Err(reference_error(&alloc::format!("{name} is not defined")))
    }

    fn put_global(&mut self, chunk: &Chunk, frame: &mut Frame, index: u32) -> Result<(), Unwind> {
        let name = text(chunk, index)?;
        let value = frame.top();
        match self.lexicals.get(&*name) {
            Some(Value::Tdz) => return Err(uninitialised(&name)),
            None if self.heap.fast_set(self.global_object, &name, &value) => {}
            _ => self.set_global(&name, value)?,
        }
        self.cache_global(chunk, index, &name);
        Ok(())
    }

    #[inline(never)]
    fn get_field(&mut self, chunk: &Chunk, frame: &mut Frame, index: u32) -> Result<(), Unwind> {
        let object = frame.pop();
        let key = Value::Str(text(chunk, index)?);
        let value = self.member(&object, &key)?;
        frame.push(value);
        Ok(())
    }

    #[inline(never)]
    fn put_field(
        &mut self,
        chunk: &Chunk,
        frame: &mut Frame,
        index: u32,
        strict: bool,
    ) -> Result<(), Unwind> {
        let (value, object) = (frame.pop(), frame.pop());
        let name = text(chunk, index)?;
        if let Value::Object(id) = object
            && let Some(setter) = self.heap.fast_setter(id, &name)
        {
            self.call_value(setter, object, vec![value.clone()])?;
        } else if !self.set_property(&object, &name, value.clone())? && strict {
            return Err(type_error(&alloc::format!(
                "cannot assign to read-only property `{}`",
                &*name
            )));
        }
        frame.push(value);
        Ok(())
    }

    #[inline(always)]
    fn get_prop(&mut self, frame: &mut Frame) -> Result<(), Unwind> {
        let (key, object) = (frame.pop(), frame.pop());
        let value = self.member(&object, &key)?;
        frame.push(value);
        Ok(())
    }

    #[inline(always)]
    fn put_prop(&mut self, frame: &mut Frame, strict: bool) -> Result<(), Unwind> {
        let (value, key, object) = (frame.pop(), frame.pop(), frame.pop());
        let done = self.set_member(&object, &key, value.clone())?;
        if !done && strict {
            return Err(type_error(&alloc::format!(
                "cannot assign to read-only property `{}`",
                key.to_property_key(&self.heap)
            )));
        }
        frame.push(value);
        Ok(())
    }

    /// The instructions outside the hot loop.
    #[inline(never)]
    fn rare(&mut self, chunk: &Rc<Chunk>, frame: &mut Frame, at: &Op) -> Result<Exit, Unwind> {
        match *at {
            Op::GetArg => {
                let key = frame.stack.len().wrapping_sub(1);
                if let Some(at) = key.checked_sub(1)
                    && !matches!(frame.stack[key], Value::Number(_))
                    && let Value::Object(list) = frame.stack[at]
                {
                    // Lists have more names than `arguments` does.
                    self.heap.make_arguments(list);
                }
                self.get_prop(frame)?;
            }
            Op::PassArgs(first) => {
                if let [.., function, method, list] = &frame.stack[..]
                    && first
                {
                    self.pass_arguments(first, [function, method, list]);
                } else if let [.., function, method, _, list] = &frame.stack[..] {
                    self.pass_arguments(first, [function, method, list]);
                }
            }
            Op::Null => frame.push(Value::Null),
            Op::True => frame.push(Value::Bool(true)),
            Op::False => frame.push(Value::Bool(false)),
            Op::Swap => {
                let (upper, lower) = (frame.pop(), frame.pop());
                frame.push(upper);
                frame.push(lower);
            }

            // ------------------------------------------------- variables
            Op::Uninit => frame.stack.push(Value::Tdz),
            Op::TdzCheck(index) => {
                if matches!(frame.stack.last(), Some(Value::Tdz)) {
                    return Err(uninitialised(&text(chunk, index)?));
                }
            }
            Op::ConstAssign => return Err(type_error("Assignment to constant variable.")),
            Op::GetGlobalOrUndefined(index) => {
                let name = text(chunk, index)?;
                let value = self.global(&name)?.unwrap_or(Value::Undefined);
                frame.push(value);
            }
            Op::DefineGlobal(index) => self.set_global(&text(chunk, index)?, frame.top())?,
            Op::GlobalTdz(index) => {
                self.lexical_stamp += 1;
                self.lexicals
                    .entry(String::from(&*text(chunk, index)?))
                    .or_insert(Value::Tdz);
            }
            Op::DeclareGlobal(index, from_eval) => {
                let name = text(chunk, index)?;
                let global = self.global_object;
                if !self.lexicals.contains_key(&*name)
                    && self.heap.attributes(global, &name).is_none()
                {
                    // A `var` of a script cannot be deleted.
                    let attr = Attr {
                        configurable: from_eval,
                        ..Attr::data()
                    };
                    self.heap.define(global, &name, Value::Undefined, attr);
                }
            }
            Op::LoopEnter(index) => {
                frame.env = loop_env(chunk, index, frame.env.clone())?.0;
            }
            Op::LoopNext(index) => {
                let Some(parent) = frame.env.parent.clone() else {
                    return Err(broken("no loop to go on with"));
                };
                let (env, spec) = loop_env(chunk, index, parent)?;
                for (new, old) in &spec.copy {
                    env.set(*new, frame.env.get(*old));
                }
                frame.env = env;
            }
            Op::LoopExit => {
                if let Some(parent) = frame.env.parent.clone() {
                    frame.env = parent;
                }
            }

            // ------------------------------------------------ properties
            Op::Delete(strict) => {
                let (key, object) = (frame.pop(), frame.pop());
                let done = match object {
                    Value::Object(id) => {
                        let key = self.key_of(&key)?;
                        self.delete(id, &key)?
                    }
                    _ if object.is_nullish() => {
                        return Err(type_error("cannot delete a property of nothing"));
                    }
                    _ => true,
                };
                if strict && !done {
                    return Err(type_error("this property cannot be deleted"));
                }
                frame.push(Value::Bool(done));
            }
            Op::In => {
                let (object, key) = (frame.pop(), frame.pop());
                let Value::Object(id) = object else {
                    return Err(type_error("the right side of `in` is not an object"));
                };
                let key = self.key_of(&key)?;
                let found = self.has(id, &key)?;
                frame.push(Value::Bool(found));
            }
            Op::ToObject => {
                let value = frame.pop();
                let id = crate::object::to_object(self, &value).map_err(Unwind::Error)?;
                frame.push(Value::Object(id));
            }
            Op::WithHas => {
                let (object, key) = (frame.pop(), frame.pop());
                let Value::Object(id) = object else {
                    return Err(type_error("with target is not an object"));
                };
                let key = self.key_of(&key)?;
                let mut found = self.has(id, &key)?;
                if found {
                    let unscopables = self.get_property(&Value::Object(id), "@@unscopables")?;
                    if self.is_object(&unscopables)
                        && self.get_property(&unscopables, &key)?.truthy()
                    {
                        found = false;
                    }
                }
                frame.push(Value::Bool(found));
            }
            Op::WithGet(strict) => {
                let (key, object) = (frame.pop(), frame.pop());
                let Value::Object(id) = object else {
                    return Err(type_error("with target is not an object"));
                };
                let key = self.key_of(&key)?;
                if !self.has(id, &key)? {
                    if strict {
                        return Err(reference_error(&alloc::format!("{key} is not defined")));
                    }
                    frame.push(Value::Undefined);
                } else {
                    let value = self.get_through(id, &key, &Value::Object(id))?;
                    frame.push(value);
                }
            }
            Op::WithSet(strict) => {
                let (value, key, object) = (frame.pop(), frame.pop(), frame.pop());
                let Value::Object(id) = object else {
                    return Err(type_error("with target is not an object"));
                };
                let key = self.key_of(&key)?;
                if !self.has(id, &key)? && strict {
                    return Err(reference_error(&alloc::format!("{key} is not defined")));
                }
                if !self.set_through(id, &key, value.clone(), &Value::Object(id))? && strict {
                    return Err(type_error("cannot assign to read-only property"));
                }
                frame.push(value);
            }
            Op::NewArray => {
                self.check_memory()?;
                frame.push(Value::Object(self.heap.alloc_array(Vec::new())));
            }
            Op::ArrayPush => {
                let value = frame.pop();
                self.extend_array(frame, vec![value])?;
            }
            Op::ArrayHole => self.extend_array(frame, vec![Value::Tdz])?,
            Op::ArrayPushSpread => {
                let source = frame.pop();
                let items = self.iterate(&source)?;
                self.extend_array(frame, items)?;
            }
            Op::NewObject => {
                self.check_memory()?;
                frame.push(Value::Object(self.heap.alloc_plain()));
            }
            Op::ObjectSet => {
                let (value, key) = (frame.pop(), frame.pop());
                let key = self.key_of(&key)?;
                let object = frame.top_object()?;
                self.heap.define_text(object, &key, value, Attr::data());
            }
            Op::ObjectProto => {
                let prototype = frame.pop();
                let object = frame.top_object()?;
                match prototype {
                    Value::Object(prototype)
                        if !matches!(self.heap.get(prototype), Some(Object::Symbol { .. })) =>
                    {
                        self.heap.set_prototype(object, prototype)
                    }
                    Value::Null => self.heap.set_prototype(object, None),
                    _ => {}
                }
            }
            Op::ObjectAssign => {
                let source = frame.pop();
                let object = frame.top_object()?;
                self.copy_properties(object, &source)?;
            }
            Op::NameFunction(prefix) => {
                let prefix = PREFIXES.get(prefix as usize).copied().unwrap_or("");
                let (function, key) = (frame.pop(), frame.pop());
                let key = self.to_primitive(&key, Hint::Text)?;
                let symbol = match &key {
                    Value::Object(id) => match self.heap.get(*id) {
                        Some(Object::Symbol { description, .. }) => Some(description.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                let name = match symbol {
                    Some(None) => String::from(prefix),
                    Some(Some(text)) => alloc::format!("{prefix}[{text}]"),
                    None => alloc::format!("{prefix}{}", key.to_property_key(&self.heap)),
                };
                if let Value::Object(id) = function {
                    self.heap.define(
                        id,
                        "name",
                        Value::str(&name),
                        Attr {
                            writable: false,
                            ..Attr::hidden()
                        },
                    );
                }
                frame.push(key);
                frame.push(function);
            }
            Op::DefineMethod(enumerable)
            | Op::DefineGetter(enumerable)
            | Op::DefineSetter(enumerable) => {
                let (function, key) = (frame.pop(), frame.pop());
                let key = self.key_of(&key)?;
                let object = frame.top_object()?;
                if let Value::Object(function) = function
                    && let Some(Object::Function { home, .. }) = self.heap.get_mut(function)
                {
                    *home = object.into();
                }
                let attr = Attr {
                    enumerable,
                    // A private method cannot be replaced.
                    writable: !(matches!(*at, Op::DefineMethod(_)) && key.starts_with("@@#")),
                    ..Attr::hidden()
                };
                match *at {
                    Op::DefineMethod(_) => self.heap.define(object, &key, function, attr),
                    _ => {
                        let getter = matches!(*at, Op::DefineGetter(_));
                        self.heap
                            .define_accessor(object, &key, function, getter, attr);
                    }
                }
            }
            Op::MakeRegExp => {
                let (flags, pattern) = (frame.pop(), frame.pop());
                let (Value::Str(pattern), Value::Str(flags)) = (pattern, flags) else {
                    return Err(broken("invalid regular expression"));
                };
                let regex = self.make_regex(&pattern, &flags)?;
                frame.push(regex);
            }
            Op::TagCached(offset) => {
                let after = jump_target(frame.ip, offset)?;
                let place = (Rc::as_ptr(chunk) as usize, after);
                if let Some((_, strings)) = self.templates.get(&place) {
                    frame.push(strings.clone());
                    frame.ip = after;
                }
            }
            Op::TagStrings => {
                let raw = frame.pop();
                let strings = frame.top_object()?;
                self.heap.set_hidden_property(strings, "raw", raw.clone());
                if let Value::Object(raw) = raw {
                    self.heap.freeze_array(raw);
                }
                self.heap.freeze_array(strings);
                let place = (Rc::as_ptr(chunk) as usize, frame.ip);
                self.templates
                    .insert(place, (chunk.clone(), Value::Object(strings)));
            }

            // ----------------------------------------- functions, classes
            Op::MakeClosure(index) => {
                self.check_memory()?;
                let Some(Constant::Function(proto)) = chunk.constants.get(index as usize) else {
                    return Err(broken("invalid function"));
                };
                let id = self.heap.alloc(Object::Function {
                    proto: proto.clone(),
                    env: Some(frame.env.clone()),
                    home: Link::NONE,
                    props: Fields::default(),
                });
                frame.push(Value::Object(id));
            }
            Op::CallSpread => {
                let args = self.spread(frame);
                let callee = frame.pop();
                if let Some(call) = self.enter(frame, callee, Value::Undefined, args)? {
                    return Ok(call);
                }
            }
            Op::CallMethodSpread => {
                let args = self.spread(frame);
                let (callee, this) = (frame.pop(), frame.pop());
                if let Some(call) = self.enter(frame, callee, this, args)? {
                    return Ok(call);
                }
            }
            Op::New(_) | Op::NewSpread => {
                let args = match *at {
                    Op::New(count) => frame.take(count as usize),
                    _ => self.spread(frame),
                };
                match self.begin_construct(frame.pop(), args, None)? {
                    Called::Done(value) => frame.push(value),
                    Called::Frame(next) => return Ok(Exit::Call(next)),
                }
            }
            Op::DefineClass(derived) => {
                let parent = derived.then(|| frame.pop());
                let class = frame.top_object()?;
                self.define_class(class, parent)?;
            }
            Op::HidePrivate => {
                let class = frame.top_object()?;
                if let Value::Object(prototype) = self.heap.get_property(class, "prototype") {
                    let kept = self.heap.alloc_plain();
                    self.heap.move_private(prototype, kept);
                    self.heap
                        .set_hidden_property(prototype, "$private", Value::Object(kept));
                }
            }
            Op::NewPrivate(index) => {
                let name = text(chunk, index)?;
                self.next_private += 1;
                let suffix = name.strip_prefix("@@#").unwrap_or(&name);
                let branded = alloc::format!("@@#{}:{suffix}", self.next_private);
                frame.push(Value::str(&branded));
            }
            Op::InitPrivate => {
                let (_, home) = home_env(&frame.env)?;
                self.give_private(home, &frame.top())?;
            }
            Op::InitFields => {
                let this = frame.pop();
                let (_, home) = home_env(&frame.env)?;
                let fields = self.heap.get_property(home, "$fields");
                let result = self.call_value(fields, this, Vec::new())?;
                frame.push(result);
            }
            Op::SuperCtor => {
                let (_, home) = home_env(&frame.env)?;
                let parent = match self.heap.get_property(home, "constructor") {
                    Value::Object(class) => self.heap.prototype(class),
                    _ => None,
                };
                frame.push(parent.map_or(Value::Null, Value::Object));
            }
            Op::SuperCall => {
                let args = self.spread(frame);
                let parent = frame.pop();
                let (env, _) = home_env(&frame.env)?;
                let this = self.construct_with(parent, args, env.get(2))?;
                if env.get(0) != Value::Tdz {
                    return Err(reference_error("super() called twice"));
                }
                env.set(0, this.clone());
                frame.push(this);
            }
            Op::SuperGet => {
                let (key, this) = (frame.pop(), frame.pop());
                let (_, home) = home_env(&frame.env)?;
                let Some(parent) = self.heap.prototype(home) else {
                    return Err(type_error("cannot read a property of null"));
                };
                let key = match key {
                    Value::Str(name) => name,
                    key => self.key_of(&key)?,
                };
                let value = self.get_through(parent, &key, &this)?;
                frame.push(value);
            }
            Op::SuperSet(strict) => {
                let (value, key, this) = (frame.pop(), frame.pop(), frame.pop());
                let (_, home) = home_env(&frame.env)?;
                let Some(parent) = self.heap.prototype(home) else {
                    return Err(type_error("cannot set a property of null"));
                };
                let key = self.key_of(&key)?;
                if !self.set_through(parent, &key, value.clone(), &this)? && strict {
                    return Err(type_error("cannot assign to read-only property"));
                }
                frame.push(value);
            }

            Op::JumpIfNullish(offset) => {
                if frame.stack.last().is_none_or(Value::is_nullish) {
                    self.jump(frame, offset)?;
                }
            }
            Op::Throw => return Err(Unwind::Throw(frame.pop())),
            Op::PushHandler(target) => frame.push_handler(target, false),
            Op::PushFinally(target) => frame.push_handler(target, true),
            Op::PopHandler => {
                frame.handlers.pop();
            }
            Op::PopHandlers(count) => {
                let left = frame.handlers.len().saturating_sub(count as usize);
                frame.handlers.truncate(left);
            }
            Op::FinallyBegin => {
                let pending = frame.pending.take();
                // Reached without a jump, its handler is still there.
                if pending.is_none() {
                    frame.handlers.pop();
                }
                frame.completions.push(pending);
            }
            Op::FinallyComplete => match frame.completions.pop().flatten() {
                Some(Completion::Throw(value)) => return Err(Unwind::Throw(value)),
                Some(Completion::Return(value)) => {
                    if let Some(exit) = frame.leave(value) {
                        return Ok(exit);
                    }
                }
                None => {}
            },

            // ------------------------------------------------- iteration
            Op::IterNew => {
                let source = frame.pop();
                let iterator = self.make_iter(&source)?;
                frame.push(Value::Object(iterator));
            }
            Op::ForInKeys => {
                let source = frame.pop();
                let keys = self.for_in_keys(&source)?;
                let keys: Vec<Value> = keys.iter().map(|key| Value::str(key)).collect();
                frame.push(self.iterator_over(keys));
            }
            Op::IterNext(slot, offset) | Op::ForInNext(slot, offset) => {
                let Value::Object(iterator) = frame.env.get(slot) else {
                    return Err(broken("no iterator"));
                };
                match self.iterator_next(iterator) {
                    Ok(Some(value)) => frame.push(value),
                    Ok(None) => frame.ip = jump_target(frame.ip, offset)?,
                    Err(error) => {
                        // An iterator whose `next` throws is not returned.
                        self.finish_iterator(iterator);
                        return Err(error);
                    }
                }
            }
            Op::IterClose(hops, slot) => {
                if let Value::Object(iterator) = frame.slot(hops, slot) {
                    self.iterator_close(iterator)?;
                }
            }
            Op::IterAbort(slot) => {
                let thrown = frame.pop();
                if let Value::Object(iterator) = frame.env.get(slot) {
                    let _ = self.iterator_close(iterator);
                }
                return Err(Unwind::Throw(thrown));
            }
            Op::ResolveGlobal(index) => {
                let name = text(chunk, index)?;
                let found = self.is_resolvable(&name)?;
                frame.push(Value::Bool(found));
            }
            Op::CheckResolved(index) => {
                let value = frame.pop();
                if frame.pop() != Value::Bool(true) {
                    let name = text(chunk, index)?;
                    return Err(reference_error(&alloc::format!("{name} is not defined")));
                }
                frame.push(value);
            }
            Op::DestructureOpen => {
                let source = frame.pop();
                let steps = self.destructure_open(source)?;
                frame.push(steps);
            }
            Op::IterStep(at) => {
                let Value::Object(steps) = frame.pop() else {
                    return Err(broken("no iterator"));
                };
                let value = match self.heap.get(steps) {
                    Some(Object::Array(elements)) => elements.get(at as usize).map(Value::filled),
                    _ => self.iterator_step(steps)?,
                };
                frame.push(value.unwrap_or(Value::Undefined));
            }
            Op::IterRest(at) => {
                let Value::Object(steps) = frame.pop() else {
                    return Err(broken("no iterator"));
                };
                let items = match self.heap.array_elements(steps) {
                    Some(mut elements) => elements.split_off(elements.len().min(at as usize)),
                    None => {
                        let mut items = Vec::new();
                        while let Some(value) = self.iterator_step(steps)? {
                            self.count()?;
                            items.push(value);
                        }
                        items
                    }
                };
                frame.push(Value::Object(self.heap.alloc_array(items)));
            }

            // --------------------------------------------------- pausing
            Op::Yield => return Ok(Exit::Yield(frame.pop())),
            Op::YieldStar => {
                let source = frame.pop();
                let iterator = self.open_iterator(&source)?;
                let next = self.get_known(&iterator, Known::Next)?;
                let first = Resume::Next(Value::Undefined);
                match self.step_delegate(&iterator, &next, first)? {
                    Delegated::Yield(value) => {
                        frame.delegate = Some((iterator, next, Wait::Sync));
                        return Ok(Exit::Yield(value));
                    }
                    Delegated::Done(
                        Resume::Next(value) | Resume::Return(value) | Resume::Throw(value),
                    ) => frame.push(value),
                }
            }
            Op::AsyncYieldStar => {
                let iterator = frame.pop();
                let next = self.get_known(&iterator, Known::Next)?;
                let result =
                    self.call_value(next.clone(), iterator.clone(), vec![Value::Undefined])?;
                frame.delegate = Some((iterator, next, Wait::Next));
                return Ok(Exit::Await(self.promise_of(result)));
            }
            Op::ToKeyFor(slot) => {
                if matches!(frame.top(), Value::Object(_)) {
                    if frame.env.get(slot).is_nullish() {
                        return Err(type_error("cannot read a property of null or undefined"));
                    }
                    let key = frame.pop();
                    let key = self.key_of(&key)?;
                    frame.push(Value::str(&key));
                }
            }
            Op::ToKey => {
                if let Value::Object(id) = frame.top()
                    && !matches!(self.heap.get(id), Some(Object::Symbol { .. }))
                {
                    let key = frame.pop();
                    let prim = self.to_primitive(&key, Hint::Text)?;
                    let converted = match &prim {
                        Value::Object(sym)
                            if matches!(self.heap.get(*sym), Some(Object::Symbol { .. })) =>
                        {
                            prim
                        }
                        _ => Value::Str(prim.to_property_key(&self.heap)),
                    };
                    frame.push(converted);
                }
            }
            Op::Await => {
                let value = frame.pop();
                if frame.is_async {
                    return Ok(Exit::Await(self.promise_of(value)));
                }
                let value = self.await_value(value)?;
                frame.push(value);
            }

            Op::Pow | Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::UShr => {
                if let [.., Value::Number(left), Value::Number(b)] = &mut frame.stack[..] {
                    *left = arithmetic(*at, *left, *b);
                    frame.stack.truncate(frame.stack.len() - 1);
                } else {
                    self.operator(frame, *at)?;
                }
            }
            Op::Eq | Op::Ne => {
                let (right, left) = (frame.pop(), frame.pop());
                let equal = self.equals(left, right)?;
                frame.push(Value::Bool(equal == (*at == Op::Eq)));
            }
            Op::Instanceof => {
                let (right, left) = (frame.pop(), frame.pop());
                let value = self.is_instance_of(&left, &right)?;
                frame.push(Value::Bool(value));
            }
            Op::Inc | Op::Dec => {
                let step: i32 = if *at == Op::Inc { 1 } else { -1 };
                let value = frame.pop();
                let value = match self.numeric(value)? {
                    Value::BigInt(number) => crate::bigint::value(crate::bigint::binary(
                        &Op::Add,
                        &number,
                        &i128::from(step).into(),
                    )?),
                    Value::Number(number) => Value::Number(number + f64::from(step)),
                    other => other,
                };
                frame.push(value);
            }
            Op::Neg | Op::BitNot | Op::Pos | Op::ToNumeric => {
                let value = frame.pop();
                let value = match (*at, self.numeric(value)?) {
                    (Op::ToNumeric, value) => value,
                    (Op::Pos, Value::BigInt(_)) => {
                        return Err(type_error("cannot convert a BigInt to a number"));
                    }
                    (Op::Neg, Value::Number(number)) => Value::Number(-number),
                    (Op::BitNot, Value::Number(number)) => Value::Number(f64::from(!int32(number))),
                    (Op::Neg, Value::BigInt(number)) => {
                        crate::bigint::value(crate::bigint::binary(&Op::Sub, &0.into(), &number)?)
                    }
                    (Op::BitNot, Value::BigInt(number)) => {
                        // -1 - n
                        let not = crate::bigint::binary(&Op::Sub, &(-1).into(), &number)?;
                        crate::bigint::value(not)
                    }
                    (_, value) => value,
                };
                frame.push(value);
            }
            Op::ToText => {
                let value = frame.pop();
                let value = match value {
                    Value::Str(_) => value,
                    _ => Value::str(&self.text_of(&value)?),
                };
                frame.push(value);
            }
            Op::Typeof => {
                let value = frame.pop();
                let text = self.typeof_text(&value);
                frame.push(Value::Str(text));
            }
            Op::Void => {
                frame.pop();
                frame.push(Value::Undefined);
            }
            // Matched by `dispatch`.
            _ => return Err(broken("instruction out of place")),
        }
        Ok(Exit::Next)
    }

    fn check_tdz(&self, chunk: &Chunk, ip: usize, value: &Value) -> Result<(), Unwind> {
        // `TdzCheck` knows the name.
        if matches!(value, Value::Tdz) && !matches!(chunk.code.get(ip), Some(Op::TdzCheck(_))) {
            return Err(reference_error(
                "`this` before super(), or a variable before its declaration",
            ));
        }
        Ok(())
    }

    fn extend_array(&mut self, frame: &Frame, items: Vec<Value>) -> Result<(), Unwind> {
        let array = frame.top_object()?;
        if let Some(elements) = self.heap.array_mut(array) {
            elements.extend(items);
        }
        Ok(())
    }

    /// The arguments a call left in one array.
    fn spread(&mut self, frame: &mut Frame) -> Vec<Value> {
        match frame.pop() {
            Value::Object(id) => self
                .heap
                .array_mut(id)
                .map(core::mem::take)
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    // --------------------------------------------------------------- globals

    fn cache_global(&self, chunk: &Chunk, index: u32, name: &Text) {
        if let Some(site) = chunk.hits.get(index as usize)
            && !self.lexicals.contains_key(&**name)
        {
            self.heap
                .learn_global(self.global_object, name, &site.hit, self.lexical_stamp);
        }
    }

    /// The value of a global; `None` when nothing declares it.
    fn global(&mut self, name: &str) -> Result<Option<Value>, Unwind> {
        match self.lexicals.get(name) {
            Some(Value::Tdz) => return Err(uninitialised(name)),
            Some(value) => return Ok(Some(value.clone())),
            None => {}
        }
        match self.heap.find(self.global_object, name) {
            Some((_, Slot::Data(value))) => Ok(Some(value)),
            Some((_, Slot::Accessor(Some(getter)))) => {
                let global = Value::Object(self.global_object);
                self.call_value(getter, global, Vec::new()).map(Some)
            }
            Some(_) => Ok(Some(Value::Undefined)),
            None => Ok(None),
        }
    }

    // shortcut: a new name in strict mode creates the global too.
    fn set_global(&mut self, name: &str, value: Value) -> Result<(), Unwind> {
        if let Some(slot) = self.lexicals.get_mut(name) {
            *slot = value;
            return Ok(());
        }
        let global = self.global_object;
        if self.heap.overwrite(global, name, &value) {
            return Ok(());
        }
        let done = self.set_property(&Value::Object(global), name, value.clone())?;
        // `var parent = …`: a page's own variable hides what only reads.
        if !done && matches!(self.heap.find(global, name), Some((_, Slot::Accessor(_)))) {
            self.heap.define(global, name, value, Attr::data());
        }
        Ok(())
    }

    // ------------------------------------------------------------ properties

    /// `object[key]`, as the program wrote it.
    fn member(&mut self, object: &Value, key: &Value) -> Result<Value, Unwind> {
        if let (Value::Object(id), Value::Number(number)) = (object, key)
            && let Some(Object::Array(elements)) = self.heap.get(*id)
            && let Some(value) = elements.get(*number as usize)
            && *number as usize as f64 == *number
            && !matches!(value, Value::Tdz)
            && !self.heap.is_mapped(*id)
        {
            return Ok(value.clone());
        }
        if let Value::Str(name) = key
            && let Some(found) = match object {
                Value::Object(id) => self.heap.fast_get(*id, name),
                // A method of a primitive string.
                Value::Str(_) if name.starts_with(|c: char| c.is_ascii_lowercase()) => {
                    match &**name {
                        "length" => None,
                        _ => self.heap.fast_get(Proto::String.id(), name),
                    }
                }
                _ => None,
            }
        {
            let value = match found {
                Slot::Data(value) => value,
                Slot::Accessor(Some(getter)) => {
                    self.call_value(getter, object.clone(), Vec::new())?
                }
                Slot::Accessor(None) => Value::Undefined,
            };
            if value == Value::Undefined {
                self.push_missing(Some(object.clone()), name.clone());
            }
            self.last_prop = Some(name.clone());
            return Ok(value);
        }
        let name = match key {
            Value::Str(name) => name.clone(),
            _ if object.is_nullish() => key.to_property_key(&self.heap),
            _ => self.key_of(key)?,
        };
        let value = self.get_property(object, &name)?;
        if value == Value::Undefined {
            self.push_missing(Some(object.clone()), name.clone());
        }
        self.last_prop = Some(name);
        Ok(value)
    }

    fn set_member(&mut self, object: &Value, key: &Value, value: Value) -> Result<bool, Unwind> {
        if let (Value::Object(id), Value::Number(number)) = (object, key)
            && *number as usize as f64 == *number
            && !self.heap.is_sealed(*id)
            && !self.heap.is_mapped(*id)
            && let Some(elements) = self.heap.array_mut(*id)
        {
            let index = *number as usize;
            // A hole may hide a setter, here or up the prototypes.
            if let Some(slot) = elements
                .get_mut(index)
                .filter(|slot| !matches!(slot, Value::Tdz))
            {
                *slot = value;
                return Ok(true);
            }
            if index == elements.len() {
                elements.push(value);
                return Ok(true);
            }
        }
        if let Value::Str(name) = key {
            if let Value::Object(id) = object
                && self.heap.fast_set(*id, name, &value)
            {
                return Ok(true);
            }
            return self.set_property(object, name, value);
        }
        let key = self.key_of(key)?;
        self.set_property(object, &key, value)
    }

    /// [`Engine::read_text`] for built-ins.
    pub(crate) fn read_plain(&mut self, object: &Value, key: &Text) -> Result<Value, JsError> {
        self.read_text(object, key)
            .map_err(|unwind| self.js_error(unwind))
    }

    /// [`Engine::get_property`], through the cache when it can.
    pub(crate) fn read_text(&mut self, object: &Value, key: &Text) -> Result<Value, Unwind> {
        if let Value::Object(id) = object {
            match self.heap.fast_get(*id, key) {
                Some(Slot::Data(value)) => return Ok(value),
                Some(Slot::Accessor(Some(getter))) => {
                    return self.call_value(getter, object.clone(), Vec::new());
                }
                _ => {}
            }
        }
        self.get_property(object, key)
    }

    pub(crate) fn get_property(&mut self, object: &Value, key: &str) -> Result<Value, Unwind> {
        let start = match object {
            Value::Undefined | Value::Null | Value::Tdz => {
                let origin = match &self.last_global {
                    Some(name) => alloc::format!(" (global `{name}`)"),
                    None => String::new(),
                };
                return Err(type_error(&alloc::format!(
                    "cannot read `{key}` of {}{origin}",
                    object.to_js_string(&self.heap)
                )));
            }
            Value::Str(text) => {
                if key == "length" {
                    let count = text.units_len();
                    return Ok(Value::Number(count as f64));
                }
                if let Some(index) = crate::value::array_index(key) {
                    let found = self.char_at(text, index);
                    return Ok(found.map_or(Value::Undefined, |c| Value::Str(self.unit_text(c))));
                }
                Proto::String.id()
            }
            Value::Number(_) => Proto::Number.id(),
            Value::Bool(_) => Proto::Boolean.id(),
            Value::BigInt(_) => Proto::BigInt.id(),
            Value::Object(id) => *id,
        };
        self.get_through(start, key, object)
    }

    /// What `typeof value` gives.
    pub(crate) fn typeof_text(&self, value: &Value) -> Text {
        let name = value.typeof_str(&self.heap);
        let known = TYPES.iter().position(|&(known, _)| known == name);
        known.map_or_else(
            || Text::from(name),
            |at| self.known[TYPES[at].1 as usize].clone(),
        )
    }

    /// A text of one unit; those of ASCII are made once.
    pub(crate) fn unit_text(&mut self, unit: char) -> Text {
        let Some(kept) = self.units.get_mut(unit as usize) else {
            return Text::from(&*unit.encode_utf8(&mut [0; 4]));
        };
        kept.get_or_insert_with(|| Text::from(&*unit.encode_utf8(&mut [0; 4])))
            .clone()
    }

    /// An operator on numbers, and on primitives it makes numbers or texts of.
    #[cfg(jit)]
    pub(crate) fn jit_binary(
        &mut self,
        op: Op,
        left: Value,
        right: Value,
    ) -> Result<Value, Unwind> {
        self.binary(op, left, right)
    }

    /// Whether the next value of an iterator comes from a list or an array.
    #[cfg(jit)]
    pub(crate) fn jit_plain_iterator(&self, id: ObjId) -> bool {
        match self.heap.get(id) {
            Some(Object::Iterator(IterState::Items(_) | IterState::Done)) => true,
            Some(Object::Iterator(IterState::Array(array, ..))) => {
                matches!(self.heap.get(*array), Some(Object::Array(_)))
            }
            _ => false,
        }
    }

    /// The characters of a text. The last one is kept: loops ask for the same.
    pub(crate) fn chars_of(&mut self, text: &Text) -> Rc<[char]> {
        if let Some((last, chars)) = &self.last_text
            && Text::ptr_eq(last, text)
        {
            return chars.clone();
        }
        let chars: Rc<[char]> = if text.is_ascii() {
            text.bytes().map(char::from).collect()
        } else {
            units::units(text).collect()
        };
        if text.len() > 64 {
            self.last_text = Some((text.clone(), chars.clone()));
        }
        chars
    }

    pub(crate) fn char_at(&self, text: &Text, index: usize) -> Option<char> {
        text.unit_at(index)
    }

    /// Reads `key` from `id` and its prototypes; getters see `receiver`.
    pub(crate) fn get_through(
        &mut self,
        id: ObjId,
        key: &str,
        receiver: &Value,
    ) -> Result<Value, Unwind> {
        if key == "prototype" {
            self.ensure_prototype(id);
        }
        if let Some(value) = crate::typed::get_element(self, id, key)? {
            return Ok(value);
        }
        match self.heap.find(id, key) {
            Some((_, Slot::Data(value))) => Ok(value),
            Some((_, Slot::Accessor(Some(getter)))) => {
                self.call_value(getter, receiver.clone(), Vec::new())
            }
            // A private accessor with no getter cannot be read.
            Some(_) if key.starts_with("@@#") => Err(type_error("no private getter")),
            Some(_) => Ok(Value::Undefined),
            None => match self.last_proxy(id).filter(|_| !key.starts_with("@@#")) {
                Some(proxy) => {
                    self.nest(1)?;
                    let value = self.get_from(proxy, key, receiver);
                    self.depth -= 1;
                    value
                }
                // Private members are only there on the objects of their class.
                None if key.starts_with("@@#") => {
                    Err(type_error("private member is not declared on this object"))
                }
                None => Ok(Value::Undefined),
            },
        }
    }

    /// The private methods of the class whose prototype is `home`, to `this`.
    #[inline(never)]
    fn give_private(&mut self, home: ObjId, this: &Value) -> Result<(), Unwind> {
        if let Some(Slot::Data(Value::Object(kept))) = self.heap.own(home, "$private")
            && let &Value::Object(this) = this
            && !self.heap.copy_private(kept, this)
        {
            return Err(type_error("private methods are already there"));
        }
        Ok(())
    }

    /// The proxy a prototype chain ends in, which answers for the rest.
    pub(crate) fn last_proxy(&self, id: ObjId) -> Option<ObjId> {
        let last = self.heap.chain(id).last()?;
        self.proxy(last).map(|_| last)
    }

    /// Any property, running its getter, for built-ins and the host.
    pub fn read(&mut self, object: &Value, key: &str) -> Result<Value, JsError> {
        self.get_property(object, key)
            .map_err(|unwind| self.js_error(unwind))
    }

    /// False when the property could not be written.
    pub(crate) fn set_property(
        &mut self,
        object: &Value,
        key: &str,
        value: Value,
    ) -> Result<bool, Unwind> {
        match object {
            Value::Object(id) => self.set_through(*id, key, value, object),
            Value::Undefined | Value::Null | Value::Tdz => Err(type_error(&alloc::format!(
                "cannot set `{key}` of {}",
                object.to_js_string(&self.heap)
            ))),
            _ => Ok(false),
        }
    }

    /// What may be assigned to the `length` of an array. Kept out of line: it
    /// is rare, and writing a property is hot.
    #[cold]
    #[inline(never)]
    fn check_length(&mut self, value: &Value) -> Result<(), Unwind> {
        let length = self.number_of(value)?;
        if !(0.0..=4294967295.0).contains(&length) || length % 1.0 != 0.0 {
            return Err(range_error("Invalid array length"));
        }
        Ok(())
    }

    /// Writes `key` of `receiver`, unless `id` or a prototype decides otherwise.
    pub(crate) fn set_through(
        &mut self,
        id: ObjId,
        key: &str,
        value: Value,
        receiver: &Value,
    ) -> Result<bool, Unwind> {
        if key == "prototype" {
            self.ensure_prototype(id);
        }
        if key == "length" && self.heap.is_array(id) {
            self.check_length(&value)?;
        }
        if let Some(done) = crate::typed::set_element(self, id, key, &value, receiver)? {
            return Ok(done);
        }
        match self.heap.find(id, key) {
            Some((owner, Slot::Accessor(_))) => {
                let Some(setter) = self.heap.setter(owner, key) else {
                    return Ok(false);
                };
                self.call_value(setter, receiver.clone(), vec![value])?;
                return Ok(true);
            }
            Some((owner, _)) if !self.heap.is_writable(owner, key) => return Ok(false),
            Some(_) => {}
            None => {
                if let Some(proxy) = self.last_proxy(id).filter(|_| !key.starts_with("@@#")) {
                    self.nest(1)?;
                    let done = self.set_on(proxy, key, value, receiver);
                    self.depth -= 1;
                    return done;
                }
            }
        }
        let &Value::Object(own) = receiver else {
            return Ok(false);
        };
        if own != id {
            if self.proxy(own).is_some() {
                return self.define_value(own, key, value);
            }
            if self.heap.is_accessor(own, key) {
                return Ok(false);
            }
        }
        if !self.heap.is_writable(own, key) {
            return Ok(false);
        }
        self.heap.set_property(own, key, value);
        Ok(true)
    }

    /// Functions get their `prototype` the first time someone looks at it.
    pub(crate) fn ensure_prototype(&mut self, id: ObjId) {
        let Some(Object::Function {
            proto, home, props, ..
        }) = self.heap.get(id)
        else {
            return;
        };
        let generator = proto.is_generator;
        if props.get("prototype").is_some()
            || (!generator && (proto.is_arrow || proto.is_async || home.is_some()))
        {
            return;
        }
        let parent = match (generator, proto.is_async) {
            (true, true) => Proto::AsyncGenerator,
            (true, false) => Proto::Generator,
            _ => Proto::Object,
        };
        let prototype = self.heap.alloc_plain();
        self.heap.set_prototype(prototype, parent.id());
        if !generator {
            self.heap
                .set_hidden_property(prototype, "constructor", Value::Object(id));
        }
        let attr = Attr {
            configurable: false,
            ..Attr::hidden()
        };
        self.heap
            .define(id, "prototype", Value::Object(prototype), attr);
    }

    /// `{...source}`: its own enumerable properties, read through getters.
    pub(crate) fn copy_properties(&mut self, target: ObjId, source: &Value) -> Result<(), Unwind> {
        let keys = match source {
            Value::Object(id) => {
                let mut keys = self.enumerable_keys(*id)?;
                keys.extend(self.heap.own_symbols(*id, false));
                keys
            }
            Value::Str(text) => (0..units::count(text)).map(index_text).collect(),
            _ => return Ok(()),
        };
        for key in keys {
            let value = self.read_text(source, &key)?;
            self.heap.define_text(target, &key, value, Attr::data());
        }
        Ok(())
    }

    /// `Object.keys`, for built-ins.
    pub(crate) fn keys_of(&mut self, id: ObjId) -> Result<Vec<Text>, JsError> {
        self.enumerable_keys(id)
            .map_err(|unwind| self.js_error(unwind))
    }

    /// What `for…in` visits: own keys, then those the prototypes add.
    fn for_in_keys(&mut self, source: &Value) -> Result<Vec<Text>, Unwind> {
        let id = match source {
            Value::Object(id) => *id,
            Value::Str(text) => {
                return Ok((0..units::count(text)).map(index_text).collect());
            }
            _ => return Ok(Vec::new()),
        };
        let owners: Vec<ObjId> = self.heap.chain(id).collect();
        let mut keys = self.enumerable_keys(id)?;
        for (index, owner) in owners.iter().enumerate().skip(1) {
            for key in self.enumerable_keys(*owner)? {
                let hidden = |earlier: &ObjId| self.heap.attributes(*earlier, &key).is_some();
                if !owners[..index].iter().any(hidden) {
                    keys.push(key);
                }
            }
        }
        Ok(keys)
    }

    // ----------------------------------------------------------------- calls

    /// The arguments on top of the stack, in a vector an earlier call left.
    fn arguments_from(&mut self, frame: &mut Frame, count: u8) -> Vec<Value> {
        let mut args = self.stacks.pop().unwrap_or_default();
        let at = frame.stack.len().saturating_sub(count as usize);
        args.extend(frame.stack.drain(at..));
        args
    }

    /// The arguments of a call a built-in makes, in such a vector too.
    pub(crate) fn passing<const N: usize>(&mut self, values: [Value; N]) -> Vec<Value> {
        let mut args = self.stacks.pop().unwrap_or_default();
        args.extend(values);
        args
    }

    fn recycle(&mut self, mut vector: Vec<Value>) {
        if self.stacks.len() < SPARE_FRAMES && vector.capacity() <= 16 {
            vector.clear();
            self.stacks.push(vector);
        }
    }

    /// Calls from the running frame: what it returns is a frame to run first.
    fn enter(
        &mut self,
        frame: &mut Frame,
        callee: Value,
        this: Value,
        args: Vec<Value>,
    ) -> Result<Option<Exit>, Unwind> {
        Ok(match self.begin(callee, this, args)? {
            Called::Done(value) => {
                frame.push(value);
                None
            }
            Called::Frame(next) => Some(Exit::Call(next)),
        })
    }

    pub(crate) fn call_value(
        &mut self,
        callee: Value,
        this: Value,
        args: Vec<Value>,
    ) -> Result<Value, Unwind> {
        // The first function of a task is interpreted: it may collect.
        if !self.safe
            && let Value::Object(id) = callee
            && let Some(result) = self.jit_from_native(id, &this, &args, false)
        {
            self.recycle(args);
            return result;
        }
        match self.begin(callee, this, args)? {
            Called::Done(value) => Ok(value),
            Called::Frame(frame) => self.complete(frame),
        }
    }

    /// What a call results in; its stack serves the next one.
    #[allow(clippy::boxed_local)] // Unboxing would copy the whole frame.
    fn finish(&mut self, mut frame: Box<Frame>, value: Value) -> Result<Value, Unwind> {
        let result = frame.finish(value);
        frame.construct = None;
        frame.derived = false;
        if self.spare.len() < SPARE_FRAMES && frame.stack.capacity() <= 256 {
            // A closure or generator that still holds the scope keeps it.
            match Rc::get_mut(&mut frame.env) {
                Some(env) => env.release(),
                None => frame.env = self.no_env.clone(),
            }
            frame.stack.clear();
            frame.regs.clear();
            frame.handlers.clear();
            frame.completions.clear();
            frame.pending = None;
            frame.delegate = None;
            self.spare.push(frame);
        }
        result
    }

    fn complete(&mut self, mut frame: Box<Frame>) -> Result<Value, Unwind> {
        match self.run(&mut frame)? {
            Exit::Return(value) => self.finish(frame, value),
            _ => Err(broken("this function cannot pause")),
        }
    }

    /// The error of a method call, with the property it read: the text is
    /// looked for in the code only once the call has failed.
    #[cold]
    fn name_callee(&mut self, unwind: Unwind, callee: &Value, chunk: &Chunk, at: usize) -> Unwind {
        if self.last_prop.is_some() || callee.typeof_str(&self.heap) == "function" {
            return unwind;
        }
        let mut nested = 0;
        for at in (1..at).rev() {
            match chunk.code[at] {
                Op::CallMethod(_) | Op::CallMethodSpread => nested += 1,
                Op::GetField(index) if chunk.code[at - 1] == Op::Dup => {
                    if nested == 0 {
                        self.last_prop = text(chunk, index).ok();
                        break;
                    }
                    nested -= 1;
                }
                _ => {}
            }
        }
        self.not_callable(callee, "a function")
    }

    /// `push` and `pop` of a plain array, without the arguments of a call;
    /// false for anything else.
    fn dense_call(&mut self, frame: &mut Frame, count: u8) -> Result<bool, Unwind> {
        let Some(at) = frame.stack.len().checked_sub(usize::from(count) + 2) else {
            return Ok(false);
        };
        let (Value::Object(array), Value::Object(callee)) =
            (&frame.stack[at], &frame.stack[at + 1])
        else {
            return Ok(false);
        };
        let array = *array;
        if Some(*callee) != self.array_methods[usize::from(count)] {
            return Ok(false);
        }
        let Some(elements) = self.heap.dense(array) else {
            return Ok(false);
        };
        let result = if count == 1 {
            if elements.len() >= MAX_ARRAY {
                return Ok(false);
            }
            elements.extend(frame.stack.pop());
            Value::Number(elements.len() as f64)
        } else if elements.last() == Some(&Value::Tdz) {
            // The hole shows what a prototype has there.
            return Ok(false);
        } else {
            elements.pop().unwrap_or(Value::Undefined)
        };
        self.count()?;
        frame.stack.truncate(at);
        frame.push(result);
        Ok(true)
    }

    fn not_callable(&self, callee: &Value, what: &str) -> Unwind {
        let detail = match (&self.last_prop, &self.last_global) {
            (Some(property), Some(global)) => {
                alloc::format!(" (property `{property}` of global `{global}`)")
            }
            (Some(property), None) => alloc::format!(" (property `{property}`)"),
            _ => String::new(),
        };
        type_error(&alloc::format!(
            "{} is not {what}{detail}",
            callee.to_js_string(&self.heap)
        ))
    }

    /// The target of a bound function, its `this`, and its arguments before
    /// `args`.
    fn unbind(&self, id: ObjId, args: &mut Vec<Value>) -> Option<(Value, Value)> {
        let Some(Object::Native { props, .. }) = self.heap.get(id) else {
            return None;
        };
        let field = |key| props.get(key).map(|(_, value, _)| value.clone());
        let Value::Object(first) = field("$args")? else {
            return None;
        };
        args.splice(0..0, self.heap.array_elements(first).unwrap_or_default());
        Some((field("$target")?, field("$this")?))
    }

    /// Calls a function, up to running its body.
    fn begin(
        &mut self,
        mut callee: Value,
        mut this: Value,
        mut args: Vec<Value>,
    ) -> Result<Called, Unwind> {
        loop {
            let Value::Object(id) = callee else {
                return Err(self.not_callable(&callee, "a function"));
            };
            // `f.call(…)`, `f.apply(…)` and bound functions are the call they
            // stand for, so they do not nest.
            if id == self.call_id || id == self.apply_id {
                self.count()?;
                callee = this;
                this = args.first().cloned().unwrap_or(Value::Undefined);
                args = if id == self.call_id {
                    args.drain(1.min(args.len())..).collect()
                } else {
                    match args.get(1) {
                        Some(list) if !list.is_nullish() => self.list(list.clone())?,
                        _ => Vec::new(),
                    }
                };
                continue;
            }
            let (function, stateful) = match self.heap.get(id) {
                Some(Object::Function { proto, .. }) => {
                    let proto = proto.clone();
                    if proto.is_class {
                        return Err(type_error(&alloc::format!(
                            "class constructor {} cannot be called without `new`",
                            proto.chunk.name.as_deref().unwrap_or("")
                        )));
                    }
                    let mut frame = self.activate(id, this, args, None)?;
                    return if proto.is_generator {
                        self.run(&mut frame)?;
                        let generator = self.make_generator(id, frame, proto.is_async)?;
                        Ok(Called::Done(generator))
                    } else if proto.is_async {
                        self.start_async(frame).map(Called::Done)
                    } else {
                        Ok(Called::Frame(frame))
                    };
                }
                Some(Object::Native {
                    function, props, ..
                }) => {
                    if props.get("$args").is_some()
                        && let Some((target, bound_this)) = self.unbind(id, &mut args)
                    {
                        self.count()?;
                        (callee, this) = (target, bound_this);
                        continue;
                    }
                    // A native with state of its own receives itself; one
                    // without must see `toString.call(null)` as it is.
                    let own = props;
                    // Its state is in `$` names; a redefined `length` is none.
                    let stateful = own.get("$target").is_some()
                        || (this.is_nullish()
                            && own.iter().any(|(name, ..)| name.starts_with('$')));
                    (*function, stateful)
                }
                Some(Object::Proxy { .. }) => {
                    self.nest(1)?;
                    let result = self.call_proxy(id, this, args);
                    self.depth -= 1;
                    return result.map(Called::Done);
                }
                _ => return Err(self.not_callable(&callee, "a function")),
            };
            let this = if stateful { Value::Object(id) } else { this };
            let result = self.native(function, this, &args, None).map(Called::Done);
            self.recycle(args);
            return result;
        }
    }

    fn native(
        &mut self,
        function: NativeFn,
        this: Value,
        args: &[Value],
        new_target: Option<ObjId>,
    ) -> Result<Value, Unwind> {
        self.nest(1)?;
        self.new_target = new_target;
        let result = function(self, this, args);
        self.depth -= 1;
        Ok(result?)
    }

    /// The call on top of `caller`, if it is to a closure that needs nothing
    /// but its parameters: they move straight from one frame to the other.
    fn call_simple(
        &mut self,
        caller: &mut Frame,
        count: u8,
        method: bool,
    ) -> Result<Option<Box<Frame>>, Unwind> {
        let Some(at) = caller.stack.len().checked_sub(count as usize + 1) else {
            return Ok(None);
        };
        let Some(&Value::Object(id)) = caller.stack.get(at) else {
            return Ok(None);
        };
        let Some(Object::Function {
            proto, env, home, ..
        }) = self.heap.get(id)
        else {
            return Ok(None);
        };
        let chunk = &proto.chunk;
        if !chunk.simple || proto.is_class || proto.rest.is_some() || proto.itself.is_some() {
            return Ok(None);
        }
        let (chunk, parent, home) = (chunk.clone(), env.clone(), home.get());
        let (arrow, strict) = (proto.is_arrow, proto.strict);
        // Sloppy code sees a primitive receiver wrapped, which `activate` does.
        if method
            && !arrow
            && !strict
            && !matches!(
                caller.stack.get(at.wrapping_sub(1)),
                Some(Value::Object(_) | Value::Undefined | Value::Null)
            )
        {
            return Ok(None);
        }
        self.charge(CALL_COST)?;
        let mut frame = self.frame_for(&chunk, parent, false);
        let env = &frame.env;
        env.home.set(home);
        {
            let mut values = env.values.borrow_mut();
            let mut first = 0;
            if !arrow {
                first = 3;
                let this = match caller.stack.get(at.wrapping_sub(1)) {
                    Some(this) if method => this.clone(),
                    _ => Value::Undefined,
                };
                if let Some(slot) = values.first_mut() {
                    *slot = if this.is_nullish() && !strict {
                        self.global_this.clone()
                    } else {
                        this
                    };
                }
            }
            // Popped one by one: a `drain` costs more than the moves it makes.
            let params = usize::from(count).min(chunk.n_params as usize);
            caller.stack.truncate(at + 1 + params);
            for index in (first..first + params).rev() {
                if let (Some(value), Some(slot)) = (caller.stack.pop(), values.get_mut(index)) {
                    *slot = value;
                }
            }
        }
        caller.stack.truncate(at - usize::from(method));
        self.enter_registers(&mut frame);
        Ok(Some(frame))
    }

    #[cfg(jit)]
    pub(crate) fn jit_can_nest(&self, max_jit_depth: usize) -> bool {
        self.jit_depth < max_jit_depth && self.trace.len() < MAX_FRAMES
    }

    /// Whether what runs now is the interpreter's own loop, which can take over
    /// calls that compiled code leaves.
    #[cfg(jit)]
    pub(crate) fn jit_lends(&self) -> bool {
        self.jit_depth == 0
    }

    #[cfg(jit)]
    pub(crate) fn jit_enter_call(&mut self) {
        self.jit_depth += 1;
    }

    #[cfg(jit)]
    pub(crate) fn jit_leave_call(&mut self) {
        self.jit_depth = self.jit_depth.saturating_sub(1);
    }

    /// Among the running functions, for the stack of an error.
    #[cfg(jit)]
    #[inline(always)]
    pub(crate) fn jit_begin(&mut self, chunk: &Rc<Chunk>, ctx: *const crate::jit::JitContext) {
        self.trace.push(chunk.clone());
        self.jit_goes_on(ctx);
    }

    #[cfg(jit)]
    pub(crate) fn jit_goes_on(&mut self, ctx: *const crate::jit::JitContext) {
        self.jit_runs.push((self.trace.len(), ctx));
    }

    #[cfg(jit)]
    #[inline(always)]
    pub(crate) fn jit_end(&mut self) {
        self.jit_runs.pop();
        self.trace.pop();
    }

    #[cfg(jit)]
    pub(crate) fn jit_steps_left(&self) -> i64 {
        self.limits
            .max_steps
            .saturating_sub(self.steps)
            .min(i64::MAX as u64) as i64
    }

    #[cfg(jit)]
    pub(crate) fn jit_sync_steps_left(&mut self, steps_left: i64) {
        if self.limits.max_steps > i64::MAX as u64 {
            return;
        }
        if steps_left <= 0 {
            self.steps = self.limits.max_steps.saturating_add(1);
        } else {
            let new_steps = self.limits.max_steps.saturating_sub(steps_left as u64);
            if new_steps > self.steps {
                self.steps = new_steps;
            }
        }
    }

    #[cfg(jit)]
    pub(crate) fn jit_check_steps(&mut self) -> Result<(), Unwind> {
        if self.steps > self.limits.max_steps {
            return Err(broken("execution step limit exceeded"));
        }
        Ok(())
    }

    #[cfg(jit)]
    pub(crate) fn jit_cached_global(
        &self,
        hit: &core::cell::Cell<crate::value::Hit>,
    ) -> Option<&Value> {
        self.heap
            .cached_global(self.global_object, hit, self.lexical_stamp)
    }

    #[cfg(jit)]
    pub(crate) fn jit_write_global(
        &mut self,
        hit: &core::cell::Cell<crate::value::Hit>,
        value: &Value,
    ) -> bool {
        self.heap
            .write_global(self.global_object, hit, self.lexical_stamp, value)
    }

    #[cfg(jit)]
    pub(crate) fn jit_global_is_writable(&self, hit: &core::cell::Cell<crate::value::Hit>) -> bool {
        self.heap
            .global_slot_writable(self.global_object, hit, self.lexical_stamp)
    }

    #[cfg(jit)]
    pub(crate) fn jit_global_object_id(&self) -> ObjId {
        self.global_object
    }

    #[cfg(jit)]
    pub(crate) fn jit_warm_global(&mut self, chunk: &Chunk, index: u32) {
        if let Some(Constant::Str(name)) = chunk.constants.get(index as usize)
            && !self.lexicals.contains_key(&**name)
        {
            self.cache_global(chunk, index, name);
        }
    }

    #[cfg(jit)]
    pub(crate) fn jit_global_this_encoded(&mut self) -> (u64, u8) {
        crate::jit::encode(&mut self.jit_held, &self.global_this)
    }

    #[cfg(jit)]
    pub(crate) fn jit_gc_needed(&self) -> bool {
        self.collectable && (cfg!(feature = "gc-stress") || self.heap.live_len() > self.collect_at)
    }

    #[cfg(jit)]
    pub(crate) fn jit_can_alloc(&self) -> bool {
        self.heap.live_len() < self.limits.max_memory && !self.jit_gc_needed()
    }

    #[cfg(jit)]
    pub(crate) fn jit_note_missing(&mut self, id: ObjId, name: Text) {
        self.push_missing(Some(Value::Object(id)), name);
    }

    #[cfg(jit)]
    pub(crate) fn jit_proto(&self, id: ObjId) -> Option<Rc<crate::bytecode::FunctionProto>> {
        match self.heap.get(id)? {
            Object::Function { proto, .. } => Some(proto.clone()),
            _ => None,
        }
    }

    /// The way from Rust into compiled functions; `None` if there is none.
    #[cfg(jit)]
    #[inline]
    pub(crate) fn jit_door(&mut self) -> Option<*const u8> {
        let door = self.jit_door.get_or_insert_with(crate::jit::door);
        door.as_ref().map(|code| code.entry(0))
    }

    #[cfg(jit)]
    pub(crate) fn jit_simple_closure_raw(
        &self,
        id: ObjId,
    ) -> Option<(*const crate::bytecode::FunctionProto, *const ScopeEnv)> {
        let Some(Object::Function { proto, env, .. }) = self.heap.get(id) else {
            return None;
        };
        if !proto.chunk.runs_through || proto.is_class || proto.lazy.is_some() {
            return None;
        }
        Some((
            Rc::as_ptr(proto),
            env.as_deref().map_or(core::ptr::null(), |e| e),
        ))
    }

    /// What `new` gives to the function `id`.
    #[cfg(jit)]
    pub(crate) fn jit_new_object(&mut self, id: ObjId) -> Option<ObjId> {
        let callee = Value::Object(id);
        if !self.jit_can_alloc() || !self.is_constructor(&callee) {
            return None;
        }
        if let Some(prototype) = self.heap.maker(id) {
            return Some(self.heap.alloc_with(prototype));
        }
        let prototype = match self.get_known(&callee, Known::Prototype).ok()? {
            Value::Object(id) if !matches!(self.heap.get(id), Some(Object::Symbol { .. })) => id,
            _ => Proto::Object.id(),
        };
        Some(self.heap.alloc_with(prototype))
    }

    /// Runs the getter that a read of compiled code met.
    #[cfg(jit)]
    pub(crate) fn jit_getter(&mut self, getter: Value, this: Value) -> Result<Value, Unwind> {
        let prev = core::mem::replace(&mut self.collectable, false);
        let res = self.call_value(getter, this, Vec::new());
        self.collectable = prev;
        res
    }

    /// Any read of a property, which may run any code.
    #[cfg(jit)]
    pub(crate) fn jit_member(&mut self, id: ObjId, name: Text) -> Result<Value, Unwind> {
        let prev = core::mem::replace(&mut self.collectable, false);
        let res = self.member(&Value::Object(id), &Value::Str(name));
        self.collectable = prev;
        res
    }

    #[cfg(jit)]
    pub(crate) fn jit_iterator_close(&mut self, id: ObjId) -> Result<(), Unwind> {
        let prev = core::mem::replace(&mut self.collectable, false);
        let res = self.iterator_close(id);
        self.collectable = prev;
        res
    }

    /// The `prototype` of a function, made if it was not needed before.
    #[cfg(jit)]
    pub(crate) fn jit_prototype_of(&mut self, id: ObjId) -> Option<Value> {
        let function = matches!(
            self.heap.get(id)?,
            Object::Function { .. } | Object::Native { .. }
        );
        let function = function.then_some(Value::Object(id))?;
        self.get_known(&function, Known::Prototype).ok()
    }

    /// The same for `new`: a function or a class that extends nothing.
    #[cfg(jit)]
    pub(crate) fn jit_constructor_raw(
        &self,
        id: ObjId,
    ) -> Option<(*const crate::bytecode::FunctionProto, *const ScopeEnv)> {
        let Some(Object::Function { proto, env, .. }) = self.heap.get(id) else {
            return None;
        };
        if !proto.chunk.runs_through || proto.is_derived || proto.is_arrow || proto.lazy.is_some() {
            return None;
        }
        Some((
            Rc::as_ptr(proto),
            env.as_deref().map_or(core::ptr::null(), |e| e),
        ))
    }

    #[cfg(jit)]
    pub(crate) fn jit_destructure_fast(&self, id: ObjId) -> bool {
        self.heap.steps_as_built()
            && matches!(self.heap.get(id), Some(Object::Array(_)))
            && self.is_plain_list(id)
    }

    #[cfg(jit)]
    pub(crate) fn jit_make_closure(
        &mut self,
        proto: &Rc<crate::bytecode::FunctionProto>,
        env: Rc<ScopeEnv>,
    ) -> ObjId {
        self.heap.alloc(Object::Function {
            proto: proto.clone(),
            env: Some(env),
            home: Link::NONE,
            props: Fields::default(),
        })
    }

    #[cfg(jit)]
    pub(crate) fn jit_define_prop(&mut self, obj: ObjId, key: &Text, value: Value) {
        self.heap.define_text(obj, key, value, Attr::data());
    }

    #[cfg(jit)]
    pub(crate) fn jit_global_exists(&self, name: &str) -> Option<bool> {
        if self.lexicals.contains_key(name) {
            return Some(true);
        }
        if matches!(
            self.heap.get(self.global_object),
            Some(Object::Proxy { .. })
        ) {
            return None;
        }
        Some(self.heap.find(self.global_object, name).is_some())
    }

    #[cfg(jit)]
    pub(crate) fn jit_has_prop(&mut self, id: ObjId, key: &str) -> Result<bool, Unwind> {
        let prev = self.collectable;
        self.collectable = false;
        let res = self.has(id, key);
        self.collectable = prev;
        res
    }

    #[cfg(jit)]
    pub(crate) fn jit_delete_prop(&mut self, id: ObjId, key: &str) -> Result<bool, Unwind> {
        let prev = self.collectable;
        self.collectable = false;
        let res = self.delete(id, key);
        self.collectable = prev;
        res
    }

    #[cfg(jit)]
    pub(crate) fn jit_instanceof(&mut self, left: &Value, right: &Value) -> Result<bool, Unwind> {
        let prev = self.collectable;
        self.collectable = false;
        let res = self.is_instance_of(left, right);
        self.collectable = prev;
        res
    }

    /// Whether `id` is `Function.prototype.apply`; `None` if it is not `call`
    /// either.
    #[cfg(jit)]
    pub(crate) fn jit_forwards(&self, id: ObjId) -> Option<bool> {
        (id == self.call_id || id == self.apply_id).then_some(id == self.apply_id)
    }

    #[cfg(jit)]
    pub(crate) fn jit_plain_native(&self, id: ObjId) -> Option<NativeFn> {
        let Some(Object::Native {
            function, props, ..
        }) = self.heap.get(id)
        else {
            return None;
        };
        // Bound functions, and those that settle a promise, are the call they
        // stand for.
        let stands_for = props.iter().any(|(name, ..)| name.starts_with('$'));
        if id == self.call_id || id == self.apply_id || stands_for {
            return None;
        }
        Some(*function)
    }

    #[cfg(jit)]
    pub(crate) fn jit_call_native(
        &mut self,
        function: NativeFn,
        this: Value,
        args: &[Value],
    ) -> Result<Value, Unwind> {
        let prev = self.collectable;
        self.collectable = false;
        let res = self.native(function, this, args, None);
        self.collectable = prev;
        res
    }

    /// Compiled code called by a built-in, which may hold what no collection
    /// would see.
    fn jit_from_native(
        &mut self,
        id: ObjId,
        this: &Value,
        args: &[Value],
        made: bool,
    ) -> Option<Result<Value, Unwind>> {
        let outer = core::mem::replace(&mut self.collectable, false);
        let result = crate::jit::try_call(self, id, this, args, made);
        self.collectable = outer;
        result
    }

    /// The environment of a call to the closure `id`, its slots empty.
    #[cfg(jit)]
    pub(crate) fn jit_env(&mut self, id: ObjId, chunk: &Chunk) -> Rc<ScopeEnv> {
        let (parent, home) = match self.heap.get(id) {
            Some(Object::Function { env, home, .. }) => (env.clone(), home.get()),
            _ => (None, None),
        };
        let mut env = self.jit_envs.pop();
        let env = match env.as_mut().and_then(Rc::get_mut) {
            Some(spare) => {
                spare.reuse(chunk.n_locals, parent, &chunk.let_slots);
                env.unwrap_or_else(|| self.no_env.clone())
            }
            None => ScopeEnv::new(0, chunk.n_locals, parent, &chunk.let_slots),
        };
        env.home.set(home);
        env
    }

    /// Keeps the environment of a call that ended, if nothing else does.
    #[cfg(jit)]
    pub(crate) fn jit_drop_env(&mut self, mut env: Rc<ScopeEnv>) {
        if self.jit_envs.len() < SPARE_FRAMES
            && let Some(spare) = Rc::get_mut(&mut env)
        {
            spare.release();
            self.jit_envs.push(env);
        }
    }

    /// The frame of a call to the closure `id` that compiled code left at `ip`. Without an environment of its own, one is made.
    #[cfg(jit)]
    pub(crate) fn jit_frame(
        &mut self,
        id: ObjId,
        (env, this): (Option<Rc<ScopeEnv>>, Value),
        registers: Vec<Value>,
        (ip, state): (usize, Option<&crate::jit::State>),
        stack: Vec<Value>,
    ) -> Result<Box<Frame>, Unwind> {
        let Some(Object::Function { proto, .. }) = self.heap.get(id) else {
            return Err(broken("a function went away while it ran"));
        };
        let (chunk, arrow) = (proto.chunk.clone(), proto.is_arrow);
        let env = env.unwrap_or_else(|| {
            let env = self.jit_env(id, &chunk);
            if !arrow {
                env.set(0, this);
            }
            for (slot, value) in registers.iter().enumerate().skip((!arrow).into()) {
                // The other slots of a function without closures are parameters.
                if chunk.registers.binary_search(&(slot as u16)).is_err()
                    && !matches!(value, Value::Undefined | Value::Tdz)
                {
                    env.set(slot as u16, value.clone());
                }
            }
            env
        });
        let mut frame = match self.spare.pop() {
            Some(mut frame) => {
                frame.chunk = chunk;
                frame.env = env;
                frame.is_async = false;
                frame
            }
            None => Box::new(Frame::new(chunk, env, false)),
        };
        if !frame.chunk.registers.is_empty() {
            frame.regs = registers;
        }
        frame.ip = ip;
        frame.stack = stack;
        frame.jit_open_guards(state);
        Ok(frame)
    }

    /// Goes on in the interpreter with such a call.
    #[cfg(jit)]
    pub(crate) fn jit_resume(
        &mut self,
        mut frame: Box<Frame>,
        thrown: Option<Unwind>,
    ) -> Result<Value, Unwind> {
        if let Some(unwind) = thrown {
            if is_fatal_limit(&unwind) {
                return Err(unwind);
            }
            let value = self.thrown(unwind);
            self.last_caught = Some(value.clone());
            if let Some(uncaught) = frame.catch(value) {
                self.last_caught = None;
                return Err(Unwind::Throw(uncaught));
            }
        }
        let prev = core::mem::replace(&mut self.collectable, false);
        let run = self.run(&mut frame);
        self.collectable = prev;
        match run? {
            Exit::Return(value) => self.finish(frame, value),
            _ => Err(broken("a simple function cannot pause")),
        }
    }

    /// Runs the instruction at `ip` on `stack` for compiled code: its result, or
    /// nothing at the end of an iteration.
    #[cfg(jit)]
    pub(crate) fn jit_interpret(
        &mut self,
        chunk: *const Chunk,
        ip: usize,
        env: Option<Rc<ScopeEnv>>,
        stack: Vec<Value>,
        lent: Option<&mut Vec<Box<Frame>>>,
    ) -> Result<Option<Value>, Unwind> {
        // The caller's frame or closure has the chunk.
        let chunk = unsafe {
            Rc::increment_strong_count(chunk);
            Rc::from_raw(chunk)
        };
        let env = env.unwrap_or_else(|| self.no_env.clone());
        let mut frame = match self.jit_spare.take() {
            Some(mut frame) => {
                frame.chunk = chunk.clone();
                frame.env = env;
                frame
            }
            None => Box::new(Frame::new(chunk.clone(), env, false)),
        };
        frame.ip = ip + 1;
        frame.stack = stack;
        let prev = core::mem::replace(&mut self.collectable, false);
        if matches!(chunk.code[ip], Op::Call(_) | Op::CallMethod(_)) {
            // Compiled code does not say what it read: an error looks in the code.
            (self.last_prop, self.last_global) = (None, None);
        }
        let mut done = self.jit_step(&chunk, &mut frame, &chunk.code[ip]);
        if let Ok(Exit::Call(next)) = done {
            done = match lent {
                Some(lent)
                    if matches!(chunk.code[ip], Op::Call(_) | Op::CallMethod(_) | Op::New(_))
                        && next.chunk.jit.lend() =>
                {
                    lent.push(next);
                    Ok(Exit::Next)
                }
                _ => self.complete(next).map(|value| {
                    frame.push(value);
                    Exit::Next
                }),
            };
        }
        self.collectable = prev;
        let value = frame.stack.pop();
        let mut stack = core::mem::take(&mut frame.stack);
        stack.clear();
        if self.jit_stacks.len() < 8 {
            self.jit_stacks.push(stack);
        }
        frame.env = self.no_env.clone();
        self.jit_spare = Some(frame);
        match done? {
            Exit::Next => Ok(value),
            _ => Err(broken("compiled code cannot pause")),
        }
    }

    /// One instruction that neither jumps nor touches a register.
    #[cfg(jit)]
    fn jit_step(&mut self, chunk: &Rc<Chunk>, frame: &mut Frame, at: &Op) -> Result<Exit, Unwind> {
        match *at {
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod => self.operator(frame, *at)?,
            Op::Lt | Op::Gt | Op::Le | Op::Ge => {
                let (right, left) = (frame.pop(), frame.pop());
                let value = self.compare(*at, left, right)?;
                frame.push(Value::Bool(value));
            }
            Op::GetProp => self.get_prop(frame)?,
            Op::SetProp | Op::SetPropStrict => {
                self.put_prop(frame, matches!(*at, Op::SetPropStrict))?
            }
            Op::GetField(index) => {
                frame.ip += 1;
                self.get_field(chunk, frame, index)?
            }
            Op::SetField(index, strict) => self.put_field(chunk, frame, index, strict)?,
            Op::GetGlobal(index) => self.get_global(chunk, frame, index)?,
            Op::SetGlobal(index) => self.put_global(chunk, frame, index)?,
            Op::SetGlobalStrict(index) => {
                self.must_resolve(chunk, index)?;
                self.put_global(chunk, frame, index)?;
            }
            Op::Call(count) => {
                let args = self.arguments_from(frame, count);
                let callee = frame.pop();
                if let Some(call) = self.enter(frame, callee, Value::Undefined, args)? {
                    return Ok(call);
                }
            }
            Op::CallMethod(count) => {
                if let Some(call) = self.call_method(chunk, frame, count)? {
                    return Ok(call);
                }
            }
            _ => return self.rare(chunk, frame, at),
        }
        Ok(Exit::Next)
    }

    /// The environment after a loop instruction run in `env`.
    #[cfg(jit)]
    pub(crate) fn jit_loop_env(
        chunk: &Chunk,
        ip: usize,
        env: &Rc<ScopeEnv>,
    ) -> Option<Rc<ScopeEnv>> {
        match *chunk.code.get(ip)? {
            Op::LoopEnter(index) => Some(loop_env(chunk, index, env.clone()).ok()?.0),
            Op::LoopNext(index) => {
                let (next, spec) = loop_env(chunk, index, env.parent.clone()?).ok()?;
                for (new, old) in &spec.copy {
                    next.set(*new, env.get(*old));
                }
                Some(next)
            }
            Op::LoopExit => env.parent.clone(),
            _ => None,
        }
    }

    /// A frame for `chunk`, a spare one if there is any.
    #[inline(always)]
    fn frame_for(
        &mut self,
        chunk: &Rc<Chunk>,
        parent: Option<Rc<ScopeEnv>>,
        is_async: bool,
    ) -> Box<Frame> {
        match self.spare.pop() {
            Some(mut frame) => {
                match Rc::get_mut(&mut frame.env) {
                    Some(env) => env.reuse(chunk.n_locals, parent, &chunk.let_slots),
                    None => {
                        frame.env = ScopeEnv::new(0, chunk.n_locals, parent, &chunk.let_slots);
                    }
                }
                frame.chunk = chunk.clone();
                frame.ip = 0;
                frame.is_async = is_async;
                frame
            }
            None => {
                let env = ScopeEnv::new(0, chunk.n_locals, parent, &chunk.let_slots);
                Box::new(Frame::new(chunk.clone(), env, is_async))
            }
        }
    }

    /// Moves the locals nothing captures out of the environment, and gives the
    /// frame a stack.
    #[inline(always)]
    fn enter_registers(&mut self, frame: &mut Frame) {
        let chunk = &frame.chunk;
        if !chunk.registers.is_empty() {
            frame
                .regs
                .resize_with(chunk.n_locals as usize, || Value::Undefined);
            let mut values = frame.env.values.borrow_mut();
            for &slot in &chunk.registers {
                if let Some(value) = values.get_mut(slot as usize) {
                    core::mem::swap(value, &mut frame.regs[slot as usize]);
                }
            }
        }
        if frame.stack.capacity() == 0 {
            frame.stack = self.stacks.pop().unwrap_or_default();
        }
    }

    /// What `arguments` starts as in a call to the closure `id`.
    fn arguments_object(
        &mut self,
        id: ObjId,
        proto: &crate::bytecode::FunctionProto,
        args: Vec<Value>,
    ) -> Result<ObjId, Unwind> {
        if proto.lists_arguments {
            return Ok(self.heap.alloc_array(args));
        }
        let list = self.heap.alloc_arguments(args);
        if proto.strict {
            self.poison_callee(list)?;
        } else {
            self.heap
                .set_hidden_property(list, "callee", Value::Object(id));
        }
        Ok(list)
    }

    /// The rest parameter and `arguments` of a call to the closure `id`, which
    /// got `args`.
    #[cfg(jit)]
    pub(crate) fn jit_lists(
        &mut self,
        id: ObjId,
        proto: &crate::bytecode::FunctionProto,
        args: Vec<Value>,
    ) -> Result<[Option<ObjId>; 2], Unwind> {
        let rest = proto.rest.map(|from| {
            let extra = args.get(usize::from(from)..).unwrap_or(&[]).to_vec();
            self.heap.alloc_array(extra)
        });
        let list = match proto.uses_arguments && !proto.is_arrow {
            true => Some(self.arguments_object(id, proto, args)?),
            false => None,
        };
        Ok([rest, list])
    }

    /// [`Op::PassArgs`]: `list` as an argument of `method`, called on `function`.
    pub(crate) fn pass_arguments(&mut self, first: bool, [function, method, list]: [&Value; 3]) {
        let &Value::Object(list) = list else {
            return;
        };
        let known = match (method, function) {
            (&Value::Object(method), _) if !first => method == self.apply_id,
            (&Value::Object(method), &Value::Object(function)) if method == self.call_id => {
                self.array_slice == function
            }
            _ => false,
        };
        // shortcut: without the `callee` it would have had from the start.
        if !known && self.heap.is_array(list) {
            self.heap.make_arguments(list);
        }
    }

    /// The frame of a call to the closure `id`.
    fn activate(
        &mut self,
        id: ObjId,
        this: Value,
        mut args: Vec<Value>,
        new_target: Option<ObjId>,
    ) -> Result<Box<Frame>, Unwind> {
        let Some(Object::Function {
            proto, env, home, ..
        }) = self.heap.get(id)
        else {
            return Err(type_error("not a function"));
        };
        let (mut proto, parent, home) = (proto.clone(), env.clone(), home.get());
        if let Some(lazy) = &proto.lazy {
            let full = match lazy.compiled.get() {
                Some(full) => full.clone(),
                None => {
                    let stack = self.stack_base();
                    let full = crate::compiler::Compiler::compile_deferred(&proto, lazy, stack)
                        .map_err(Unwind::Error)?;
                    lazy.compiled.get_or_init(|| Rc::new(full)).clone()
                }
            };
            if let Some(Object::Function { proto, .. }) = self.heap.get_mut(id) {
                *proto = full.clone();
            }
            proto = full;
        }
        let chunk = proto.chunk.clone();
        self.charge(CALL_COST)?;
        let mut frame = self.frame_for(&chunk, parent, proto.is_async);
        let env = &frame.env;
        env.home.set(home);
        // One borrow serves the whole set-up.
        let mut values = env.values.borrow_mut();
        let mut set = |slot: u16, value| {
            if let Some(target) = values.get_mut(slot as usize) {
                *target = value;
            }
        };
        let mut slot = 0;
        if !proto.is_arrow {
            // Sloppy code sees an object: the global one, or a wrapper.
            let this = match this {
                Value::Object(_) => this,
                _ if proto.strict => this,
                Value::Undefined | Value::Null => self.global_this.clone(),
                _ => Value::Object(crate::object::to_object(self, &this)?),
            };
            set(0, this);
            if proto.uses_arguments {
                let list = self.arguments_object(id, &proto, args.clone())?;
                if !proto.mapped_params.is_empty() {
                    let count = args.len().min(proto.mapped_params.len());
                    self.heap.set_arguments_map(
                        list,
                        env.clone(),
                        proto.mapped_params[..count].to_vec(),
                    );
                }
                set(1, Value::Object(list));
            }
            set(2, new_target.map_or(Value::Undefined, Value::Object));
            slot = 3;
        }
        if let Some(rest) = proto.rest {
            let extra = args.split_off(args.len().min(rest as usize));
            let extra = self.heap.alloc_array(extra);
            set(slot + rest, Value::Object(extra));
        }
        for value in args.drain(..).take(chunk.n_params as usize) {
            set(slot, value);
            slot += 1;
        }
        self.recycle(args);
        if let Some(itself) = proto.itself {
            set(itself, Value::Object(id));
        }
        drop(values);
        self.enter_registers(&mut frame);
        Ok(frame)
    }

    pub(crate) fn is_constructor(&self, value: &Value) -> bool {
        let Value::Object(id) = value else {
            return false;
        };
        match self.heap.get(*id) {
            // A built-in class is a native with a `prototype` (`Proxy` has
            // none); a bound function is what its target is.
            Some(Object::Native { name, props, .. }) => match props.get("$target") {
                Some((_, target, _)) => self.is_constructor(target),
                None => props.get("prototype").is_some() || &**name == "Proxy",
            },
            Some(Object::Function { proto, home, .. }) => {
                proto.is_class
                    || !(proto.is_arrow || proto.is_generator || proto.is_async || home.is_some())
            }
            Some(Object::Proxy { target, .. }) => self.is_constructor(&Value::Object(*target)),
            _ => false,
        }
    }

    pub(crate) fn construct(&mut self, callee: Value, args: Vec<Value>) -> Result<Value, Unwind> {
        self.construct_with(callee, args, Value::Undefined)
    }

    /// `new callee(…args)` with another `new.target`, unless it is undefined.
    pub(crate) fn construct_with(
        &mut self,
        callee: Value,
        args: Vec<Value>,
        new_target: Value,
    ) -> Result<Value, Unwind> {
        let new_target = match new_target {
            Value::Object(id) => Some(id),
            _ => None,
        };
        match self.begin_construct(callee, args, new_target)? {
            Called::Done(value) => Ok(value),
            Called::Frame(frame) => self.complete(frame),
        }
    }

    fn begin_construct(
        &mut self,
        mut callee: Value,
        mut args: Vec<Value>,
        mut new_target: Option<ObjId>,
    ) -> Result<Called, Unwind> {
        self.check_memory()?;
        loop {
            let id = match callee {
                Value::Object(id) if self.is_constructor(&callee) => id,
                _ => return Err(self.not_callable(&callee, "a constructor")),
            };
            if let Some((target, _)) = self.unbind(id, &mut args) {
                self.count()?;
                new_target = new_target.filter(|other| *other != id);
                callee = target;
                continue;
            }
            let target = new_target.unwrap_or(id);
            if self.proxy(id).is_some() {
                self.nest(1)?;
                let result = self.construct_proxy(id, args, target);
                self.depth -= 1;
                return result.map(Called::Done);
            }
            if matches!(self.heap.get(id), Some(Object::Function { proto, .. }) if proto.is_derived)
            {
                // `super()` makes the object.
                let mut frame = self.activate(id, Value::Tdz, args, Some(target))?;
                frame.construct = Some(frame.env.clone());
                frame.derived = true;
                return Ok(Called::Frame(frame));
            }
            let custom_proto = match self.get_known(&Value::Object(target), Known::Prototype)? {
                Value::Object(prototype)
                    if !matches!(self.heap.get(prototype), Some(Object::Symbol { .. })) =>
                {
                    Some(prototype)
                }
                _ => None,
            };
            let prototype = custom_proto.unwrap_or_else(|| Proto::Object.id());
            let object = self.heap.alloc_plain();
            self.heap.set_prototype(object, prototype);
            let this = Value::Object(object);
            let Some(Object::Native { function, .. }) = self.heap.get(id) else {
                if target == id
                    && let Some(result) = self.jit_from_native(id, &this, &args, true)
                {
                    self.recycle(args);
                    return result.map(Called::Done);
                }
                let mut frame = self.activate(id, this, args, Some(target))?;
                frame.construct = Some(frame.env.clone());
                return Ok(Called::Frame(frame));
            };
            let made = self.native(*function, this.clone(), &args, Some(target))?;
            return Ok(Called::Done(match made {
                Value::Object(made) => {
                    // `class List extends Array`: what `Array` made is a List.
                    if target != id
                        && made != object
                        && let Some(prototype) = custom_proto
                    {
                        self.heap.set_prototype(made, prototype);
                    }
                    Value::Object(made)
                }
                _ => this,
            }));
        }
    }

    /// Links a class with its prototype object and the class it extends.
    fn define_class(&mut self, class: ObjId, parent: Option<Value>) -> Result<(), Unwind> {
        let above = match &parent {
            None => Some(Proto::Object.id()),
            Some(Value::Null) => None,
            Some(parent) => {
                if !self.is_constructor(parent) {
                    return Err(self.not_callable(parent, "a class to extend"));
                }
                match self.get_known(parent, Known::Prototype)? {
                    Value::Object(prototype) => Some(prototype),
                    Value::Null => None,
                    _ => return Err(type_error("the parent class has no valid prototype")),
                }
            }
        };
        if let Some(Value::Object(parent)) = parent {
            self.heap.set_prototype(class, parent);
        }
        let prototype = self.heap.alloc_plain();
        self.heap.set_prototype(prototype, above);
        self.heap
            .set_hidden_property(prototype, "constructor", Value::Object(class));
        let fixed = Attr {
            enumerable: false,
            ..Attr::frozen()
        };
        self.heap
            .define(class, "prototype", Value::Object(prototype), fixed);
        if let Some(Object::Function { home, .. }) = self.heap.get_mut(class) {
            *home = prototype.into();
        }
        Ok(())
    }

    // ------------------------------------------------ generators and `await`

    fn make_generator(
        &mut self,
        function: ObjId,
        frame: Box<Frame>,
        is_async: bool,
    ) -> Result<Value, Unwind> {
        self.check_memory()?;
        let (kind, default) = if is_async {
            let requests = VecDeque::new();
            (Kind::AsyncGenerator(requests), Proto::AsyncGenerator)
        } else {
            (Kind::Generator, Proto::Generator)
        };
        let proto = match self.get_known(&Value::Object(function), Known::Prototype)? {
            Value::Object(prototype) => prototype,
            _ => default.id(),
        };
        Ok(Value::Object(self.alloc_coroutine(frame, kind, proto)))
    }

    fn alloc_coroutine(&mut self, frame: Box<Frame>, kind: Kind, proto: ObjId) -> ObjId {
        self.heap.alloc(Object::Coroutine {
            state: Box::new(Coroutine {
                frame: Some(frame),
                running: false,
                kind,
            }),
            proto,
        })
    }

    fn coroutine(&mut self, id: ObjId) -> Option<&mut Coroutine> {
        match self.heap.get_mut(id) {
            Some(Object::Coroutine { state, .. }) => Some(state),
            _ => None,
        }
    }

    /// Goes on with a paused frame.
    fn resume(&mut self, frame: &mut Frame, mut input: Resume) -> Result<Exit, Unwind> {
        // What delegation calls runs while nothing shows `frame`.
        let safe = core::mem::take(&mut self.safe);
        if let Some((iterator, next, wait)) = frame.delegate.clone()
            && wait != Wait::Sync
        {
            match self.step_async_delegate(&iterator, &next, wait, input) {
                Ok((exit, wait)) => {
                    frame.delegate = Some((iterator, next, wait));
                    return Ok(exit);
                }
                Err(Ended::With(result)) => input = result,
                Err(Ended::Failed(unwind)) if is_fatal_limit(&unwind) => return Err(unwind),
                Err(Ended::Failed(unwind)) => input = Resume::Throw(self.thrown(unwind)),
            }
            frame.delegate = None;
        }
        if let Some((iterator, next, _)) = frame.delegate.clone() {
            match self.step_delegate(&iterator, &next, input) {
                Ok(Delegated::Yield(value)) => return Ok(Exit::Yield(value)),
                Ok(Delegated::Done(result)) => input = result,
                Err(unwind) if is_fatal_limit(&unwind) => return Err(unwind),
                Err(unwind) => input = Resume::Throw(self.thrown(unwind)),
            }
            frame.delegate = None;
        }
        match input {
            // The first value sent has no `yield` to come out of.
            Resume::Next(value) => {
                if frame.ip > 0 {
                    frame.push(value);
                }
            }
            Resume::Throw(value) => {
                if let Some(value) = frame.catch(value) {
                    return Err(Unwind::Throw(value));
                }
            }
            Resume::Return(value) => {
                if let Some(exit) = frame.leave(value) {
                    return Ok(exit);
                }
            }
        }
        self.safe = safe;
        self.run(frame)
    }

    /// Passes to the iterator of a `yield*` what the generator received.
    fn step_delegate(
        &mut self,
        iterator: &Value,
        next: &Value,
        input: Resume,
    ) -> Result<Delegated, Unwind> {
        let (method, value, returning) = match input {
            Resume::Next(value) => (next.clone(), value, false),
            Resume::Throw(value) => {
                let method = self.get_property(iterator, "throw")?;
                if method.is_nullish() {
                    self.close(iterator)?;
                    return Err(type_error("the iterator has no `throw`"));
                }
                (method, value, false)
            }
            Resume::Return(value) => {
                let method = self.get_known(iterator, Known::Return)?;
                if method.is_nullish() {
                    return Ok(Delegated::Done(Resume::Return(value)));
                }
                (method, value, true)
            }
        };
        let result = self.call_value(method, iterator.clone(), vec![value])?;
        let (value, done) = self.open_result(&result)?;
        Ok(match (done, returning) {
            (false, _) => Delegated::Yield(value),
            (true, false) => Delegated::Done(Resume::Next(value)),
            (true, true) => Delegated::Done(Resume::Return(value)),
        })
    }

    /// One turn of an asynchronous `yield*`: pause again, or end it.
    fn step_async_delegate(
        &mut self,
        iterator: &Value,
        next: &Value,
        wait: Wait,
        input: Resume,
    ) -> Result<(Exit, Wait), Ended> {
        let (method, value, then) = match (wait, input) {
            (Wait::Yielded, Resume::Next(value)) => (next.clone(), value, Wait::Next),
            (Wait::Yielded, Resume::Throw(value)) => {
                let method = self.get_property(iterator, "throw")?;
                if method.is_nullish() {
                    self.close(iterator)?;
                    return Err(type_error("the iterator has no `throw`").into());
                }
                (method, value, Wait::Next)
            }
            (Wait::Yielded, Resume::Return(value)) => {
                let method = self.get_known(iterator, Known::Return)?;
                if method.is_nullish() {
                    let value = Exit::Await(self.promise_of(value));
                    return Ok((value, Wait::Value));
                }
                (method, value, Wait::Return)
            }
            (Wait::Value, Resume::Next(value)) => return Err(Ended::With(Resume::Return(value))),
            (_, Resume::Next(result)) => {
                let (value, done) = self.open_result(&result)?;
                return match done {
                    false => Ok((Exit::Yield(value), Wait::Yielded)),
                    true if wait == Wait::Return => Err(Ended::With(Resume::Return(value))),
                    true => Err(Ended::With(Resume::Next(value))),
                };
            }
            (_, other) => return Err(Ended::With(other)),
        };
        let result = self.call_value(method, iterator.clone(), vec![value])?;
        Ok((Exit::Await(self.promise_of(result)), then))
    }

    /// The value of an iterator's answer, and whether it is the last.
    fn open_result(&mut self, result: &Value) -> Result<(Value, bool), Unwind> {
        if !self.is_object(result) {
            return Err(type_error("the iterator's answer is not an object"));
        }
        let done = self.get_known(result, Known::Done)?.truthy();
        Ok((self.get_known(result, Known::Value)?, done))
    }

    /// Runs a generator to its next `yield`; true when it ended.
    fn generator_step(&mut self, id: ObjId, input: Resume) -> Result<(Value, bool), Unwind> {
        let Some(state) = self.coroutine(id) else {
            return Err(type_error("this is not a generator"));
        };
        if state.running {
            return Err(type_error("the generator is already running"));
        }
        let Some(mut frame) = state.frame.take() else {
            return match input {
                Resume::Next(_) => Ok((Value::Undefined, true)),
                Resume::Return(value) => Ok((value, true)),
                Resume::Throw(value) => Err(Unwind::Throw(value)),
            };
        };
        state.running = true;
        let exit = self.resume(&mut frame, input);
        let Some(state) = self.coroutine(id) else {
            return Err(broken("the generator is gone"));
        };
        state.running = false;
        match exit? {
            Exit::Yield(value) => {
                state.frame = Some(frame);
                Ok((value, false))
            }
            Exit::Return(value) => Ok((value, true)),
            _ => Err(broken("a generator cannot wait")),
        }
    }

    /// Runs an async function to its first `await` and returns its promise.
    fn start_async(&mut self, mut frame: Box<Frame>) -> Result<Value, Unwind> {
        self.check_memory()?;
        let promise = self.promise_object(0.0, Value::Undefined);
        let exit = self.run(&mut frame);
        if let Ok(Exit::Await(on)) = exit {
            let kind = Kind::AsyncFunction(promise);
            let id = self.alloc_coroutine(frame, kind, Proto::Object.id());
            self.resume_after(on, id);
        } else {
            self.finish_async(promise, exit)?;
        }
        Ok(Value::Object(promise))
    }

    /// Settles the promise of an async function that ended.
    fn finish_async(&mut self, promise: ObjId, exit: Result<Exit, Unwind>) -> Result<(), Unwind> {
        match exit {
            Ok(Exit::Return(value)) => self.settle_with_value(promise, value),
            Ok(_) => return Err(broken("an async function cannot yield")),
            Err(unwind) if is_fatal_limit(&unwind) => return Err(unwind),
            Err(unwind) => {
                let value = self.thrown(unwind);
                self.settle_promise(promise, 2.0, value);
            }
        }
        Ok(())
    }

    /// Goes on with the coroutine `id` once `promise` settles.
    fn resume_after(&mut self, promise: ObjId, id: ObjId) {
        let waiting = Value::Object(id);
        match self.heap.get_property(promise, "$state") {
            Value::Number(state) if state != 0.0 => {
                if state == 2.0 {
                    self.rejection_handled(promise);
                }
                let value = self.heap.get_property(promise, "$value");
                self.queue_microtask(waiting, value, None, state, state == 2.0);
            }
            _ => self.add_reaction(
                promise,
                vec![
                    waiting.clone(),
                    Value::Undefined,
                    Value::Bool(false),
                    waiting,
                ],
            ),
        }
    }

    /// Adds `[callback, child, catching, on failure]` to a pending promise.
    fn add_reaction(&mut self, promise: ObjId, reaction: Vec<Value>) {
        let reaction = Value::Object(self.heap.alloc_array(reaction));
        if let Value::Object(list) = self.heap.get_property(promise, "$cb")
            && let Some(list) = self.heap.array_mut(list)
        {
            list.push(reaction);
            return;
        }
        let list = self.heap.alloc_array(vec![reaction]);
        self.heap
            .set_hidden_property(promise, "$cb", Value::Object(list));
    }

    /// The promise a coroutine waited for has settled.
    fn wake(&mut self, id: ObjId, input: Resume) -> Result<(), Unwind> {
        self.advance(id, input)?;
        self.pump(id)
    }

    /// Runs an async function or generator until it waits, yields or ends.
    fn advance(&mut self, id: ObjId, input: Resume) -> Result<(), Unwind> {
        let Some(state) = self.coroutine(id) else {
            return Ok(());
        };
        let Some(mut frame) = state.frame.take() else {
            return Ok(());
        };
        state.running = true;
        let function = match state.kind {
            Kind::AsyncFunction(promise) => Some(promise),
            _ => None,
        };
        let exit = self.resume(&mut frame, input);
        let paused = matches!(exit, Ok(Exit::Await(_) | Exit::Yield(_)));
        if let Some(state) = self.coroutine(id) {
            state.running = matches!(exit, Ok(Exit::Await(_)));
            if paused {
                state.frame = Some(frame);
            }
        }
        if let Ok(Exit::Await(on)) = exit {
            self.resume_after(on, id);
            return Ok(());
        }
        if let Some(promise) = function {
            return self.finish_async(promise, exit);
        }
        match exit {
            Ok(Exit::Yield(value)) => self.answer(id, Ok((value, false))),
            Ok(Exit::Return(value)) => self.answer(id, Ok((value, true))),
            Ok(_) => return Err(broken("an async generator stopped halfway")),
            Err(unwind) if is_fatal_limit(&unwind) => return Err(unwind),
            Err(unwind) => {
                let value = self.thrown(unwind);
                self.answer(id, Err(value));
            }
        }
        Ok(())
    }

    /// Settles the oldest request of an async generator.
    fn answer(&mut self, id: ObjId, result: Result<(Value, bool), Value>) {
        let Some(Coroutine {
            kind: Kind::AsyncGenerator(requests),
            ..
        }) = self.coroutine(id)
        else {
            return;
        };
        let Some((_, promise)) = requests.pop_front() else {
            return;
        };
        match result {
            Ok((value, done)) => {
                let result = self.iterator_result(value, done);
                self.settle_promise(promise, 1.0, result);
            }
            Err(value) => self.settle_promise(promise, 2.0, value),
        }
    }

    /// Serves the requests of an async generator until one has to wait.
    fn pump(&mut self, id: ObjId) -> Result<(), Unwind> {
        loop {
            let Some(state) = self.coroutine(id) else {
                return Ok(());
            };
            let Kind::AsyncGenerator(requests) = &state.kind else {
                return Ok(());
            };
            if state.running {
                return Ok(());
            }
            let Some((input, _)) = requests.front().cloned() else {
                return Ok(());
            };
            self.count()?;
            if self
                .coroutine(id)
                .is_some_and(|state| state.frame.is_some())
            {
                self.advance(id, input)?;
                continue;
            }
            self.answer(
                id,
                match input {
                    Resume::Next(_) => Ok((Value::Undefined, true)),
                    Resume::Return(value) => Ok((value, true)),
                    Resume::Throw(value) => Err(value),
                },
            );
        }
    }

    /// `next`, `return` and `throw` of both kinds of generator.
    fn generator_method(&mut self, this: &Value, input: Resume) -> Result<Value, Unwind> {
        let Value::Object(id) = *this else {
            return Err(type_error("this is not a generator"));
        };
        let promise = match self.coroutine(id).map(|state| &state.kind) {
            Some(Kind::AsyncGenerator(_)) => self.promise_object(0.0, Value::Undefined),
            _ => {
                let (value, done) = self.generator_step(id, input)?;
                return Ok(self.iterator_result(value, done));
            }
        };
        if let Some(Coroutine {
            kind: Kind::AsyncGenerator(requests),
            ..
        }) = self.coroutine(id)
        {
            requests.push_back((input, promise));
        }
        self.pump(id)?;
        Ok(Value::Object(promise))
    }

    fn iterator_result(&mut self, value: Value, done: bool) -> Value {
        self.object(&[("value", value), ("done", Value::Bool(done))])
    }

    /// A promise: waiting (`0.0`), fulfilled (`1.0`) or rejected (`2.0`).
    pub(crate) fn promise_object(&mut self, state: f64, value: Value) -> ObjId {
        let id = self.heap.alloc_plain();
        self.heap.set_prototype(id, Proto::Promise.id());
        self.heap
            .set_hidden_property(id, "$state", Value::Number(state));
        self.heap.set_hidden_property(id, "$value", value);
        if state == 2.0 {
            self.note_rejection(id);
        }
        id
    }

    /// `value` if it is a promise, or one that settles with it.
    fn promise_of(&mut self, value: Value) -> ObjId {
        if let Value::Object(id) = value
            && matches!(self.heap.get_property(id, "$state"), Value::Number(_))
        {
            return id;
        }
        let promise = self.promise_object(0.0, Value::Undefined);
        self.settle_with_value(promise, value);
        promise
    }

    /// `await` where nothing can pause: runs the queue until `value` settles.
    fn await_value(&mut self, value: Value) -> Result<Value, Unwind> {
        let id = self.promise_of(value);
        for _ in 0..1000 {
            match self.heap.get_property(id, "$state") {
                Value::Number(1.0) => break,
                Value::Number(2.0) => {
                    return Err(Unwind::Throw(self.heap.get_property(id, "$value")));
                }
                _ if self.microtasks.is_empty() => return Ok(Value::Object(id)),
                _ => self.run_microtasks()?,
            }
        }
        Ok(self.heap.get_property(id, "$value"))
    }

    // ------------------------------------------------------------- iteration

    /// `source[Symbol.iterator]()`.
    fn open_iterator(&mut self, source: &Value) -> Result<Value, Unwind> {
        let method = match source {
            Value::Undefined | Value::Null => Value::Undefined,
            _ => self.get_known(source, Known::Iterator)?,
        };
        if method.is_nullish() {
            return Err(type_error(&alloc::format!(
                "{} is not iterable",
                source.to_js_string(&self.heap)
            )));
        }
        let iterator = self.call_value(method, source.clone(), Vec::new())?;
        if !self.is_object(&iterator) {
            return Err(type_error("Symbol.iterator did not return an object"));
        }
        Ok(iterator)
    }

    /// The state of an iteration over `source`.
    pub(crate) fn make_iter(&mut self, source: &Value) -> Result<ObjId, Unwind> {
        self.check_memory()?;
        if let Value::Str(text) = source {
            let items: Vec<Value> = text.chars().map(character).collect();
            let state = IterState::Items(Box::new(items.into_iter()));
            return Ok(self.heap.alloc(Object::Iterator(state)));
        }
        if let Value::Object(id) = source
            && matches!(self.heap.get(*id), Some(Object::Array(_)))
            && self.is_plain_list(*id)
        {
            let state = IterState::Array(*id, 0, Part::Values);
            return Ok(self.heap.alloc(Object::Iterator(state)));
        }
        let iterator = match source {
            Value::Object(id) if self.is_built_in_iterator(*id) => source.clone(),
            _ => self.open_iterator(source)?,
        };
        let state = match iterator {
            Value::Object(id) if self.is_built_in_iterator(id) => {
                if self.coroutine(id).is_none() {
                    return Ok(id);
                }
                IterState::Generator(id)
            }
            _ => {
                let next = self.get_known(&iterator, Known::Next)?;
                IterState::Object(Box::new((iterator, next)))
            }
        };
        Ok(self.heap.alloc(Object::Iterator(state)))
    }

    /// Whether the array has no `@@iterator` of its own but the built-in one.
    fn keeps_iterator(&self, id: ObjId) -> bool {
        self.heap.attributes(id, "@@iterator").is_none()
            || self.heap.get_property(id, "@@iterator")
                == self.heap.get_property(Proto::Array.id(), "$!values")
    }

    /// Whether the engine can step it without going through its `next`.
    fn is_built_in_iterator(&self, id: ObjId) -> bool {
        match self.heap.get(id) {
            Some(Object::Iterator(_)) => true,
            Some(Object::Coroutine { state, .. }) => matches!(state.kind, Kind::Generator),
            _ => false,
        }
    }

    /// The next value of an iteration; `None` at its end.
    pub(crate) fn iterator_next(&mut self, id: ObjId) -> Result<Option<Value>, Unwind> {
        let Some(Object::Iterator(state)) = self.heap.get_mut(id) else {
            return Err(type_error("this is not an iterator"));
        };
        let next = match state {
            IterState::Done => return Ok(None),
            IterState::Items(items) => items.next(),
            IterState::Array(array, index, part) => {
                let (array, position, part) = (*array, *index, *part);
                *index += 1;
                let found = match self.heap.get(array) {
                    Some(Object::Array(elements)) => elements.get(position).map(Value::filled),
                    Some(Object::Typed(view)) if view.kind != crate::typed::Kind::View => {
                        // A view its buffer no longer holds throws.
                        let source = Value::Object(array);
                        crate::typed::attached_view(self, &source)?.get(position)
                    }
                    // A proxy or an array-like goes through its properties.
                    Some(_) => {
                        let source = Value::Object(array);
                        if position >= crate::array::length_of(self, &source)? {
                            None
                        } else if part == Part::Keys {
                            // The key alone runs no getter.
                            Some(Value::Undefined)
                        } else {
                            let key = alloc::format!("{position}");
                            Some(self.get_property(&source, &key)?)
                        }
                    }
                    None => None,
                };
                let at = Value::Number(position as f64);
                found.map(|value| match part {
                    Part::Values => value,
                    Part::Keys => at,
                    Part::Pairs => Value::Object(self.heap.alloc_array(vec![at, value])),
                })
            }
            IterState::Entries(collection, place, part) => {
                let (collection, start, part) = (*collection, *place, *part);
                let found = match self.heap.get(collection) {
                    Some(Object::Collection { entries, .. }) => entries.from(start),
                    _ => None,
                };
                match found {
                    Some((after, key, value)) => {
                        if let Some(Object::Iterator(IterState::Entries(_, place, _))) =
                            self.heap.get_mut(id)
                        {
                            *place = after;
                        }
                        Some(match part {
                            Part::Keys => key,
                            Part::Values => value,
                            Part::Pairs => Value::Object(self.heap.alloc_array(vec![key, value])),
                        })
                    }
                    None => None,
                }
            }
            IterState::Generator(generator) => {
                let generator = *generator;
                let input = Resume::Next(Value::Undefined);
                let (value, done) = self.generator_step(generator, input)?;
                (!done).then_some(value)
            }
            IterState::Object(parts) => {
                let (iterator, next) = (**parts).clone();
                let result = self.call_value(next, iterator, Vec::new())?;
                let (value, done) = self.open_result(&result)?;
                (!done).then_some(value)
            }
        };
        if next.is_none()
            && let Some(Object::Iterator(state)) = self.heap.get_mut(id)
        {
            *state = IterState::Done;
        }
        Ok(next)
    }

    /// `iterator_next`, and a `next` that throws is not followed by `return`.
    fn iterator_step(&mut self, id: ObjId) -> Result<Option<Value>, Unwind> {
        let next = self.iterator_next(id);
        if next.is_err() {
            self.finish_iterator(id);
        }
        next
    }

    fn destructure_open(&mut self, source: Value) -> Result<Value, Unwind> {
        if !self.heap.steps_as_built() {
            // A page's own `next` is called, for arrays and all.
            let iterator = self.open_iterator(&source)?;
            let next = self.get_known(&iterator, Known::Next)?;
            let state = IterState::Object(Box::new((iterator, next)));
            return Ok(Value::Object(self.heap.alloc(Object::Iterator(state))));
        }
        if let Value::Object(id) = source
            && matches!(self.heap.get(id), Some(Object::Array(_)))
            && self.is_plain_list(id)
        {
            return Ok(source);
        }
        Ok(Value::Object(self.make_iter(&source)?))
    }

    /// Whether an array is iterated by the built-in, unchanged.
    fn is_plain_list(&self, id: ObjId) -> bool {
        if !self.heap.has_extras(id) && matches!(self.heap.get(id), Some(Object::Array(_))) {
            return self.heap.iterates_as_built();
        }
        (self.heap.prototype(id) == Some(Proto::Array.id()) || self.heap.is_arguments(id))
            && self.heap.iterates_as_built()
            && self.keeps_iterator(id)
    }

    /// Tells an iteration that nobody will ask for more.
    fn finish_iterator(&mut self, id: ObjId) {
        if let Some(Object::Iterator(state)) = self.heap.get_mut(id) {
            *state = IterState::Done;
        }
    }

    fn iterator_close(&mut self, id: ObjId) -> Result<(), Unwind> {
        let iterator = match self.heap.get(id) {
            Some(Object::Iterator(IterState::Generator(generator))) => {
                let input = Resume::Return(Value::Undefined);
                return self.generator_step(*generator, input).map(|_| ());
            }
            Some(Object::Iterator(IterState::Object(parts))) => parts.0.clone(),
            _ => return Ok(()),
        };
        // Once: a `return()` that throws must not be called again.
        self.finish_iterator(id);
        self.close(&iterator)
    }

    fn close(&mut self, iterator: &Value) -> Result<(), Unwind> {
        let method = self.get_known(iterator, Known::Return)?;
        if !method.is_nullish() {
            let result = self.call_value(method, iterator.clone(), Vec::new())?;
            if !matches!(result, Value::Object(_)) {
                return Err(type_error("iterator.return() must give an object"));
            }
        }
        Ok(())
    }

    /// Every value of an iterable.
    pub(crate) fn iterate(&mut self, source: &Value) -> Result<Vec<Value>, Unwind> {
        let iterator = self.make_iter(source)?;
        if let Some(Object::Iterator(IterState::Array(array, 0, Part::Values))) =
            self.heap.get(iterator)
            // A view out of bounds is left to the steps, which throw.
            && !matches!(self.heap.get(*array), Some(Object::Typed(view))
                if crate::typed::attached_view(self, &Value::Object(*array)).is_err()
                    && view.kind != crate::typed::Kind::View)
            && let Some(elements) = self.heap.array_elements(*array)
        {
            return Ok(elements);
        }
        let mut items = Vec::new();
        while let Some(value) = self.iterator_next(iterator)? {
            self.count()?;
            items.push(value);
        }
        Ok(items)
    }

    /// `iterate` for built-ins, which report a `JsError`.
    pub(crate) fn iterate_values(&mut self, source: &Value) -> Result<Vec<Value>, JsError> {
        self.iterate(source).map_err(|unwind| self.js_error(unwind))
    }

    /// Hands each value of `source` to `each` as it comes; an error there
    /// closes the iterator, so an endless one is left too.
    pub(crate) fn each_value(
        &mut self,
        source: &Value,
        mut each: impl FnMut(&mut Engine, Value) -> Result<(), JsError>,
    ) -> Result<(), JsError> {
        let iterator = self.make_iter(source).map_err(|u| self.js_error(u))?;
        // Reachable while `each` runs page code.
        self.pin(Value::Object(iterator));
        let pinned = self.pinned.len();
        let done = loop {
            let step = self.count().and_then(|()| self.iterator_next(iterator));
            let value = match step {
                Ok(Some(value)) => value,
                Ok(None) => break Ok(()),
                Err(unwind) => break Err(self.js_error(unwind)),
            };
            if let Err(error) = each(self, value) {
                // The first error is the one reported.
                let _ = self.iterator_close(iterator);
                break Err(error);
            }
        };
        self.pinned.remove(pinned - 1);
        done
    }

    /// An iterator over `items`, as `values()` and the like return.
    pub(crate) fn iterator_over(&mut self, items: Vec<Value>) -> Value {
        let state = IterState::Items(Box::new(items.into_iter()));
        Value::Object(self.heap.alloc(Object::Iterator(state)))
    }

    // ------------------------------------------------- conversions, operators

    /// The language's `ToPrimitive`: runs the page's own `Symbol.toPrimitive`,
    /// `toString` or `valueOf`. Symbols are primitives and come back as they are.
    #[allow(clippy::wrong_self_convention)] // The name in the standard.
    pub(crate) fn to_primitive(&mut self, value: &Value, hint: Hint) -> Result<Value, Unwind> {
        if !self.is_object(value) {
            return Ok(value.clone());
        }
        let exotic = self.get_known(value, Known::ToPrimitive)?;
        if !exotic.is_nullish() {
            let name = match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::Text => "string",
            };
            let result = self.call_value(exotic, value.clone(), vec![Value::str(name)])?;
            if !self.is_object(&result) {
                return Ok(result);
            }
            return Err(type_error("cannot convert object to primitive value"));
        }
        let is_date = matches!(value, Value::Object(id)
            if matches!(self.heap.get(*id), Some(Object::Date { .. })));
        let text_first = matches!(hint, Hint::Text) || (is_date && matches!(hint, Hint::Default));
        self.ordinary_to_primitive(value, text_first)
    }

    /// `OrdinaryToPrimitive`: `toString` and `valueOf`, in the order asked for.
    pub(crate) fn ordinary_to_primitive(
        &mut self,
        value: &Value,
        text_first: bool,
    ) -> Result<Value, Unwind> {
        let methods = if text_first {
            ["toString", "valueOf"]
        } else {
            ["valueOf", "toString"]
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

    pub(crate) fn is_symbol(&self, value: &Value) -> bool {
        matches!(value, Value::Object(id)
            if matches!(self.heap.get(*id), Some(Object::Symbol { .. })))
    }

    /// An object in the language's sense: symbols live in the heap but are not.
    pub(crate) fn is_object(&self, value: &Value) -> bool {
        matches!(value, Value::Object(_)) && !self.is_symbol(value)
    }

    /// `ToPrimitive` without a preference, for built-ins.
    pub(crate) fn primitive_of(&mut self, value: &Value) -> Result<Value, JsError> {
        self.to_primitive(value, Hint::Default)
            .map_err(|unwind| self.js_error(unwind))
    }

    /// `ToString`, for operators and built-ins.
    pub(crate) fn text_of(&mut self, value: &Value) -> Result<Text, JsError> {
        if let Value::Str(text) = value {
            return Ok(text.clone());
        }
        let value = self
            .to_primitive(value, Hint::Text)
            .map_err(|unwind| self.js_error(unwind))?;
        if self.is_symbol(&value) {
            let message = "TypeError: cannot convert a Symbol to a string";
            return Err(JsError::new(message, 0, 0));
        }
        Ok(match value {
            Value::Str(text) => text,
            value => value.to_js_string(&self.heap).into(),
        })
    }

    /// `ToNumber`, for operators and built-ins.
    pub(crate) fn number_of(&mut self, value: &Value) -> Result<f64, JsError> {
        if let Value::Number(number) = value {
            return Ok(*number);
        }
        let value = self
            .numeric(value.clone())
            .map_err(|unwind| self.js_error(unwind))?;
        value.to_number(&self.heap)
    }

    /// `ToNumeric`: a number or a BigInt.
    fn numeric(&mut self, value: Value) -> Result<Value, Unwind> {
        if matches!(value, Value::Number(_) | Value::BigInt(_)) {
            return Ok(value);
        }
        let value = self.to_primitive(&value, Hint::Number)?;
        if self.is_symbol(&value) {
            return Err(type_error("cannot convert a Symbol to a number"));
        }
        if matches!(value, Value::BigInt(_)) {
            return Ok(value);
        }
        Ok(Value::Number(value.to_number(&self.heap)?))
    }

    /// The property name a value stands for.
    pub(crate) fn key_of(&mut self, value: &Value) -> Result<Text, Unwind> {
        if let Value::Str(text) = value {
            return Ok(text.clone());
        }
        Ok(self
            .to_primitive(value, Hint::Text)?
            .to_property_key(&self.heap))
    }

    /// Only an own, writable data property: nothing runs when it is written.
    #[cfg(jit)]
    pub(crate) fn release_property(&mut self, object: ObjId, name: &str, old: &Text) -> bool {
        let held = matches!(
            self.heap.own(object, name),
            Some(Slot::Data(Value::Str(text))) if Text::ptr_eq(&text, old)
        ) && self.heap.is_writable(object, name);
        if held {
            self.heap.set_property(object, name, Value::Undefined);
        }
        held
    }

    fn binary(&mut self, op: Op, left: Value, right: Value) -> Result<Value, Unwind> {
        if let (Value::Number(a), Value::Number(b)) = (&left, &right) {
            return Ok(Value::Number(arithmetic(op, *a, *b)));
        }
        let (left, right) = if op == Op::Add {
            // Moved, not copied: the text of `left` must keep a single owner.
            let left = match left {
                Value::Object(_) => self.to_primitive(&left, Hint::Default)?,
                primitive => primitive,
            };
            let right = self.to_primitive(&right, Hint::Default)?;
            if matches!(left, Value::Str(_)) || matches!(right, Value::Str(_)) {
                let left = match left {
                    Value::Str(text) => text,
                    other => self.text_of(&other)?.into(),
                };
                let right = match right {
                    Value::Str(text) => text,
                    other => self.text_of(&other)?.into(),
                };
                let Some(joined) = left.join(&right) else {
                    return Err(Unwind::Error(JsError::new(
                        "RangeError: Invalid string length",
                        0,
                        0,
                    )));
                };
                return Ok(Value::Str(joined));
            }
            (left, right)
        } else {
            (left, right)
        };
        let left = self.numeric(left)?;
        let right = self.numeric(right)?;
        match (&left, &right) {
            (Value::Number(a), Value::Number(b)) => Ok(Value::Number(arithmetic(op, *a, *b))),
            (Value::BigInt(a), Value::BigInt(b)) => {
                Ok(crate::bigint::value(crate::bigint::binary(&op, a, b)?))
            }
            _ => Err(type_error("cannot mix BigInt and other types")),
        }
    }

    fn compare(&mut self, op: Op, left: Value, right: Value) -> Result<bool, Unwind> {
        use core::cmp::Ordering::{Equal, Greater, Less};
        let order = if let (Value::Number(a), Value::Number(b)) = (&left, &right) {
            a.partial_cmp(b)
        } else {
            let left = self.to_primitive(&left, Hint::Number)?;
            let right = self.to_primitive(&right, Hint::Number)?;
            match (&left, &right) {
                (Value::Str(a), Value::Str(b)) => Some(a.cmp(b)),
                (Value::BigInt(_), Value::Str(_)) | (Value::Str(_), Value::BigInt(_)) => {
                    crate::value::big_order(&left, &right, &self.heap)?
                }
                _ => {
                    let left = self.numeric(left)?;
                    let right = self.numeric(right)?;
                    match (&left, &right) {
                        (Value::Number(a), Value::Number(b)) => a.partial_cmp(b),
                        _ => crate::value::big_order(&left, &right, &self.heap)?,
                    }
                }
            }
        };
        Ok(match op {
            Op::Lt => order == Some(Less),
            Op::Gt => order == Some(Greater),
            Op::Le => matches!(order, Some(Less | Equal)),
            _ => matches!(order, Some(Greater | Equal)),
        })
    }

    /// `a == b`, running the conversions of the page.
    fn equals(&mut self, mut left: Value, mut right: Value) -> Result<bool, Unwind> {
        let nullish = |value: &Value| value.is_nullish() || matches!(value, Value::Object(ALL));
        if nullish(&left) || nullish(&right) {
            return Ok(nullish(&left) && nullish(&right));
        }
        match (self.is_object(&left), self.is_object(&right)) {
            (true, false) => left = self.to_primitive(&left, Hint::Default)?,
            (false, true) => right = self.to_primitive(&right, Hint::Default)?,
            _ => {}
        }
        if self.is_symbol(&left) || self.is_symbol(&right) {
            return Ok(strict_equals(&left, &right));
        }
        Ok(loose_equals(&left, &right, &self.heap)?)
    }

    /// `left instanceof right`.
    pub(crate) fn is_instance_of(&mut self, left: &Value, right: &Value) -> Result<bool, Unwind> {
        if !self.is_object(right) {
            return Err(type_error(
                "the right side of `instanceof` is not an object",
            ));
        }
        let custom = self.get_known(right, Known::HasInstance)?;
        // shortcut: `Function.prototype` is not callable here, though the standard's is.
        if custom.is_nullish() || *right == Value::Object(Proto::Function.id()) {
            if right.typeof_str(&self.heap) != "function" {
                return Err(self.not_callable(right, "a function"));
            }
        } else if !matches!(custom, Value::Object(id) if id == self.has_instance_id) {
            return Ok(self
                .call_value(custom, right.clone(), vec![left.clone()])?
                .truthy());
        }
        self.ordinary_has_instance(right, left)
    }

    /// The standard's `OrdinaryHasInstance`: the prototype chain alone.
    fn ordinary_has_instance(&mut self, class: &Value, left: &Value) -> Result<bool, Unwind> {
        if class.typeof_str(&self.heap) != "function" {
            return Ok(false);
        }
        let mut target = class.clone();
        let mut bound = false;
        while let Value::Object(id) = target
            && let Some((inner, _)) = self.unbind(id, &mut Vec::new())
        {
            target = inner;
            bound = true;
        }
        if bound {
            // Not bound any more, so this goes one level deep.
            return self.is_instance_of(left, &target);
        }
        let Value::Object(object) = *left else {
            return Ok(false);
        };
        if !self.is_object(left) {
            return Ok(false);
        }
        let prototype = self.get_known(class, Known::Prototype)?;
        let Value::Object(target) = prototype else {
            return Err(type_error("the class has no valid prototype"));
        };
        if !self.is_object(&prototype) {
            return Err(type_error("the class has no valid prototype"));
        }
        let mut current = self.prototype_of(object)?;
        for _ in 0..1000 {
            match current {
                Value::Object(id) if id == target => return Ok(true),
                Value::Object(id) => current = self.prototype_of(id)?,
                _ => break,
            }
        }
        Ok(false)
    }

    /// Compiles a regular expression, reporting the usual `SyntaxError`.
    pub fn make_regex(&mut self, pattern: &str, flags: &str) -> Result<Value, JsError> {
        let regex = self.compiled_regex(pattern, flags)?;
        let id = self.heap.alloc(Object::RegExp {
            regex,
            last_index: Value::Number(0.0),
            fixed: false,
        });
        Ok(Value::Object(id))
    }

    pub(crate) fn compiled_regex(
        &mut self,
        pattern: &str,
        flags: &str,
    ) -> Result<Rc<crate::regex::Regex>, JsError> {
        let key = (String::from(pattern), String::from(flags));
        if let Some(known) = self.regexes.get(&key) {
            return Ok(known.clone());
        }
        let regex = crate::regex::Regex::within(pattern, flags, self.stack_base())
            .map_err(|message| JsError::new(message, 0, 0))?;
        // shortcut: forgets everything when full; an LRU if a page needs more.
        if self.regexes.len() >= 64 {
            self.regexes.clear();
        }
        let regex = Rc::new(regex);
        self.regexes.insert(key, regex.clone());
        Ok(regex)
    }

    // ---------------------------------------------------------------- errors

    /// The `Error` object of an engine error, whose message may name its class.
    pub(crate) fn error_object_for(&mut self, error: &JsError) -> Value {
        if let Some(value) = &error.thrown {
            return value.clone();
        }
        let known = [
            "TypeError",
            "RangeError",
            "ReferenceError",
            "SyntaxError",
            "URIError",
            "Error",
        ];
        if let Some((name, message)) = error.message.split_once(": ")
            && known.contains(&name)
        {
            return self.error_object(name, message);
        }
        // Without a class, only the lexer and the parser know the line.
        let name = if error.line > 0 {
            "SyntaxError"
        } else {
            "Error"
        };
        self.error_object(name, &error.message)
    }

    /// The calls being run, newest first, as `Error.stack` lists them.
    // shortcut: positions are byte offsets of where each function starts, not
    // of the call; needs a table from instructions to source.
    pub(crate) fn call_trace(&self) -> String {
        let mut out = String::new();
        for chunk in self.running().take(10) {
            let name = chunk.name.as_deref().unwrap_or("<anonymous>");
            out.push_str(&alloc::format!(
                "\n    at {name} ({}:1:{})",
                self.origins
                    .get(&chunk.script)
                    .map_or("<anonymous>", |origin| &origin.address),
                chunk.at + 1
            ));
        }
        out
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
    /// A function, or the coroutine to go on with.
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

/// What a call led to.
enum Called {
    Done(Value),
    /// The body of a function, ready to run.
    Frame(Box<Frame>),
}

/// What the iterator of a `yield*` answered.
enum Delegated {
    Yield(Value),
    /// It ended: how the generator goes on.
    Done(Resume),
}

fn generator_next(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    engine
        .generator_method(&this, Resume::Next(value))
        .map_err(|unwind| engine.js_error(unwind))
}

fn generator_return(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    engine
        .generator_method(&this, Resume::Return(value))
        .map_err(|unwind| engine.js_error(unwind))
}

fn generator_throw(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    engine
        .generator_method(&this, Resume::Throw(value))
        .map_err(|unwind| engine.js_error(unwind))
}

/// `next` of what `values()`, `entries()` and the like return.
fn list_next(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    let next = match this {
        Value::Object(id) => engine.iterator_next(id),
        _ => Err(type_error("this is not an iterator")),
    };
    let next = next.map_err(|unwind| engine.js_error(unwind))?;
    let done = next.is_none();
    Ok(engine.iterator_result(next.unwrap_or(Value::Undefined), done))
}

fn itself(_: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    Ok(this)
}

/// `call` and `apply`, which [`Engine::begin`] turns into the call they make.
fn forwarded(_: &mut Engine, _: Value, _: &[Value]) -> Result<Value, JsError> {
    Err(JsError::new("TypeError: not a constructor", 0, 0))
}

/// `Function.prototype[Symbol.hasInstance]`.
fn has_instance(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    let value = args.first().cloned().unwrap_or(Value::Undefined);
    let found = engine.ordinary_has_instance(&this, &value);
    found
        .map(Value::Bool)
        .map_err(|unwind| engine.js_error(unwind))
}

/// The function `bind` returns, which [`Engine::begin`] never calls either.
pub(crate) fn bind(engine: &mut Engine, this: Value, args: &[Value]) -> Result<Value, JsError> {
    if this.typeof_str(&engine.heap) != "function" {
        return Err(JsError::new("TypeError: bind needs a function", 0, 0));
    }
    let name = match engine.read(&this, "name")? {
        Value::Str(name) => name.to_string(),
        _ => String::new(),
    };
    let bound = engine
        .heap
        .alloc_native(&alloc::format!("bound {name}"), forwarded);
    let rest = engine
        .heap
        .alloc_array(args.get(1..).unwrap_or(&[]).to_vec());
    let receiver = args.first().cloned().unwrap_or(Value::Undefined);
    let target = this.clone();
    for (key, value) in [
        ("$target", this),
        ("$this", receiver),
        ("$args", Value::Object(rest)),
    ] {
        engine.heap.set_hidden_property(bound, key, value);
    }
    let Value::Object(target) = &target else {
        return Ok(Value::Object(bound));
    };
    // Only a `length` of its own counts, as a whole number.
    let length = match engine.heap.attributes(*target, "length") {
        Some(_) => engine.heap.get_property(*target, "length"),
        None => Value::Undefined,
    };
    let given = args.len().saturating_sub(1) as f64;
    let left = match length {
        Value::Number(length) => (crate::math::trunc(length) - given).max(0.0),
        _ => 0.0,
    };
    engine
        .heap
        .set_hidden_property(bound, "$length", Value::Number(left));
    Ok(Value::Object(bound))
}

/// `caller` and `arguments` of functions: nothing for plain sloppy code, as
/// old pages expect, and a `TypeError` for every other function.
fn restricted(engine: &mut Engine, this: Value, _: &[Value]) -> Result<Value, JsError> {
    if let Value::Object(id) = this
        && let Some(Object::Function { proto, .. }) = engine.heap.get(id)
        && !proto.strict
        && !proto.is_arrow
    {
        return Ok(Value::Undefined);
    }
    Err(JsError::new(
        "TypeError: `caller` and `arguments` are not available",
        0,
        0,
    ))
}

impl Engine {
    /// `callee` of a strict function's `arguments`: reading or writing it
    /// throws, through the one %ThrowTypeError% of the engine.
    fn poison_callee(&mut self, list: ObjId) -> Result<(), Unwind> {
        let thrower = self
            .heap
            .get_property(Proto::Function.id(), "$ThrowTypeError");
        // Frozen at first use: one sealed object slows every property added,
        // which start-up should not pay.
        // shortcut: until then a page could add to it through `caller`.
        if let Value::Object(id) = thrower {
            self.prevent_extensions(id)?;
        }
        let attr = Attr {
            configurable: false,
            ..Attr::hidden()
        };
        for getter in [true, false] {
            self.heap
                .define_accessor(list, "callee", thrower.clone(), getter, attr);
        }
        Ok(())
    }
}

/// The methods the machine itself depends on.
fn install_core(engine: &mut Engine) {
    engine
        .heap
        .set_prototype(Proto::Generator.id(), Proto::Iterator.id());
    engine
        .heap
        .set_prototype(Proto::ListIterator.id(), Proto::Iterator.id());
    let methods: [(Proto, &str, NativeFn); 11] = [
        (Proto::Function, "call", forwarded),
        (Proto::Function, "apply", forwarded),
        (Proto::Function, "bind", bind),
        (Proto::ListIterator, "next", list_next),
        (Proto::Iterator, "@@iterator", itself),
        (Proto::Generator, "next", generator_next),
        (Proto::Generator, "return", generator_return),
        (Proto::Generator, "throw", generator_throw),
        (Proto::AsyncGenerator, "next", generator_next),
        (Proto::AsyncGenerator, "return", generator_return),
        (Proto::AsyncGenerator, "throw", generator_throw),
    ];
    for (proto, name, function) in methods {
        engine.define_method(&Value::Object(proto.id()), name, function);
    }
    let method = engine
        .heap
        .alloc_native("[Symbol.hasInstance]", has_instance);
    let value = Value::Object(method);
    let attr = Attr {
        enumerable: false,
        ..Attr::frozen()
    };
    engine
        .heap
        .define(Proto::Function.id(), "@@hasInstance", value, attr);
    engine.has_instance_id = method;
    crate::stdlib::constant(engine, method, "length", Value::Number(1.0));
    // %ThrowTypeError%: one frozen function, here and on strict `arguments`.
    let id = engine.heap.alloc_native("", restricted);
    crate::stdlib::constant(engine, id, "length", Value::Number(0.0));
    crate::stdlib::constant(engine, id, "name", Value::str(""));
    let thrower = Value::Object(id);
    engine
        .heap
        .set_hidden_property(Proto::Function.id(), "$ThrowTypeError", thrower.clone());
    for name in ["caller", "arguments"] {
        for getter in [true, false] {
            let id = Proto::Function.id();
            engine
                .heap
                .define_accessor(id, name, thrower.clone(), getter, Attr::hidden());
        }
    }
    let lists = Proto::ListIterator.id();
    let next = engine.heap.get_property(lists, "next");
    engine.heap.set_hidden_property(lists, "$!next", next);
    for proto in [Proto::Generator, Proto::AsyncGenerator] {
        crate::stdlib::set_length(engine, proto.id(), &["next"], 1);
    }
    for (proto, tag) in [
        (Proto::Generator, "Generator"),
        (Proto::AsyncGenerator, "AsyncGenerator"),
    ] {
        let attr = Attr {
            writable: false,
            ..Attr::hidden()
        };
        engine
            .heap
            .define(proto.id(), "@@toStringTag", Value::str(tag), attr);
    }
    // Their functions' `prototype` objects have these two above them.
    for (kind, objects, tag) in [
        (
            Proto::GeneratorFunction,
            Proto::Generator,
            "GeneratorFunction",
        ),
        (
            Proto::AsyncGeneratorFunction,
            Proto::AsyncGenerator,
            "AsyncGeneratorFunction",
        ),
    ] {
        let attr = Attr {
            writable: false,
            ..Attr::hidden()
        };
        let heap = &mut engine.heap;
        heap.set_prototype(kind.id(), Proto::Function.id());
        heap.define(kind.id(), "prototype", Value::Object(objects.id()), attr);
        heap.define(objects.id(), "constructor", Value::Object(kind.id()), attr);
        heap.define(kind.id(), "@@toStringTag", Value::str(tag), attr);
    }
    let id = |name| match engine.heap.get_property(Proto::Function.id(), name) {
        Value::Object(id) => id,
        _ => ObjId::MAX,
    };
    (engine.call_id, engine.apply_id) = (id("call"), id("apply"));
}

/// Limits that must stop the script even from inside a `try/catch`: letting a
/// handler swallow them would turn a hostile loop into a hang.
fn is_fatal_limit(unwind: &Unwind) -> bool {
    matches!(unwind, Unwind::Error(error) if is_fatal(error))
}

fn is_fatal(error: &JsError) -> bool {
    error.thrown.is_none()
        && ["step limit", "memory limit", "microtask loop"]
            .iter()
            .any(|limit| error.message.contains(limit))
}

fn broken(message: &str) -> Unwind {
    Unwind::Error(JsError::new(message, 0, 0))
}

pub(crate) fn type_error(message: &str) -> Unwind {
    broken(&alloc::format!("TypeError: {message}"))
}

fn reference_error(message: &str) -> Unwind {
    broken(&alloc::format!("ReferenceError: {message}"))
}

fn uninitialised(name: &str) -> Unwind {
    reference_error(&alloc::format!(
        "Cannot access '{name}' before initialization"
    ))
}

fn stack_overflow() -> Unwind {
    broken("RangeError: Maximum call stack size exceeded")
}

fn character(c: char) -> Value {
    Value::str(c.encode_utf8(&mut [0; 4]))
}

fn text(chunk: &Chunk, index: u32) -> Result<Text, Unwind> {
    match chunk.constants.get(index as usize) {
        Some(Constant::Str(text)) => Ok(text.clone()),
        _ => Err(broken("string constant expected")),
    }
}

fn outer_env(env: &Rc<ScopeEnv>, hops: u16) -> Option<&Rc<ScopeEnv>> {
    let mut current = env;
    for _ in 0..hops {
        current = current.parent.as_ref()?;
    }
    Some(current)
}

/// The environment of the method around the running code, and its object.
fn home_env(env: &Rc<ScopeEnv>) -> Result<(Rc<ScopeEnv>, ObjId), Unwind> {
    let mut current = Some(env);
    while let Some(env) = current {
        if let Some(home) = env.home.get() {
            return Ok((env.clone(), home));
        }
        current = env.parent.as_ref();
    }
    Err(broken("SyntaxError: `super` outside a method"))
}

fn loop_env(
    chunk: &Chunk,
    index: u32,
    parent: Rc<ScopeEnv>,
) -> Result<(Rc<ScopeEnv>, &LoopEnv), Unwind> {
    let Some(spec) = chunk.loop_envs.get(index as usize) else {
        return Err(broken("invalid loop"));
    };
    let env = ScopeEnv::new(spec.start, spec.end, Some(parent), &chunk.let_slots);
    Ok((env, spec))
}

fn jump_target(ip: usize, offset: i32) -> Result<usize, Unwind> {
    ip.checked_add_signed(offset as isize)
        .ok_or_else(|| broken("jump before the start of the code"))
}

/// What the comparison `op` says of two numbers; `None` for other operators.
#[inline(always)]
fn compare_numbers(op: Op, a: f64, b: f64) -> Option<bool> {
    Some(match op {
        Op::Lt => a < b,
        Op::Gt => a > b,
        Op::Le => a <= b,
        Op::Ge => a >= b,
        Op::StrictEq | Op::Eq => a == b,
        Op::StrictNe | Op::Ne => a != b,
        _ => return None,
    })
}

#[inline(always)]
fn arithmetic(op: Op, a: f64, b: f64) -> f64 {
    let shift = || int32(b) as u32 & 31;
    match op {
        Op::Add => a + b,
        Op::Sub => a - b,
        Op::Mul => a * b,
        Op::Div => a / b,
        Op::Mod => math::modulo(a, b),
        Op::Pow => math::pow(a, b),
        Op::BitAnd => f64::from(int32(a) & int32(b)),
        Op::BitOr => f64::from(int32(a) | int32(b)),
        Op::BitXor => f64::from(int32(a) ^ int32(b)),
        Op::Shl => f64::from(int32(a) << shift()),
        Op::Shr => f64::from(int32(a) >> shift()),
        _ => f64::from(int32(a) as u32 >> shift()),
    }
}

fn range_error(message: &str) -> Unwind {
    JsError::new(alloc::format!("RangeError: {message}"), 0, 0).into()
}
