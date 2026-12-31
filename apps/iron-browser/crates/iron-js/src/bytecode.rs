//! Bytecode produced by [`crate::compiler`] and executed by [`crate::vm`].
//!
//! Instructions are an enum instead of packed bytes: it keeps the compiler and
//! the machine readable and costs nothing that matters here, since the engine
//! is written for clarity and correctness first. Every jump is relative and
//! counted in instructions, not bytes.

use crate::ast::Script;
use crate::names::{Name, NameMap, Names};
use crate::units::Text;
use crate::value::Site;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::OnceCell;
use core::ops::Range;

/// What [`Op::NameFunction`] puts before a name.
pub const PREFIXES: [&str; 3] = ["", "get ", "set "];

// Every instruction is copied to be run.
const _: () = assert!(core::mem::size_of::<Op>() <= 8);

/// One instruction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    /// `++` and `--`, which keep a BigInt a BigInt.
    Inc,
    Dec,
    /// A template literal's `ToString`.
    ToText,
    /// The old value of `x++`: a number, or a BigInt as it is.
    ToNumeric,
    // ---- constants and stack
    Const(u32),
    Undefined,
    Null,
    True,
    False,
    Pop,
    Dup,
    /// `[a, b] -> [b, a]`
    Swap,

    // ---- variables
    /// Local slot of the running frame.
    GetLocal(u16),
    SetLocal(u16),
    /// A local nothing captures: it lives in the frame, not in an environment.
    GetReg(u16),
    SetReg(u16),
    /// `GetOuter(hops, slot)`: variable of an enclosing function, `hops` frames
    /// up and `slot` inside that environment.
    GetOuter(u16, u16),
    SetOuter(u16, u16),
    /// Global by name (constant index).
    GetGlobal(u32),
    SetGlobal(u32),
    /// The same in strict code, where the name must exist.
    SetGlobalStrict(u32),
    /// Pushes whether the global exists, before the value for it is made.
    ResolveGlobal(u32),
    /// Drops that answer from under the value, or throws if it was no.
    CheckResolved(u32),
    DefineGlobal(u32),
    /// A script-level `var`: exists as `undefined` until it gets a value;
    /// one from `eval` can be deleted.
    DeclareGlobal(u32, bool),

    // ---- functions and objects
    /// Build a closure from a function prototype constant, capturing the
    /// current environment.
    MakeClosure(u32),
    This,
    /// `[object, key] -> [value]`
    GetProp,
    /// [`Op::GetProp`] of the function's `arguments`, which may still be the
    /// plain list the call made.
    GetArg,
    /// `arguments` as the last argument so far of `f.apply(x, …)` or, if set,
    /// the first of `f.call(…)`: anything that could tell it from a plain list
    /// gets the real object.
    PassArgs(bool),
    /// `[object, key, value] -> [value]`
    SetProp,
    /// Converts top of stack via `ToObject` (for `with`).
    ToObject,
    /// `[key, object] -> [bool]`: `HasBinding` for a `with` object (checks `@@unscopables`).
    WithHas,
    /// `[object, key] -> [value]`: `GetBindingValue` for a `with` object (flag = strict).
    WithGet(bool),
    /// `[object, key, value] -> [value]`: `SetMutableBinding` for a `with` object (flag = strict).
    WithSet(bool),
    /// Push a new empty array.
    NewArray,
    /// `[array, value] -> [array]`
    ArrayPush,
    /// Lengthen the array at the top with a hole.
    ArrayHole,
    /// `[array, source] -> [array]`: append every element of `source`.
    ArrayPushSpread,
    /// Push a new empty object.
    NewObject,
    /// Builds a regular expression from the top two strings (pattern, flags).
    MakeRegExp,
    /// Registers a `finally` block: the target runs when an abrupt completion
    /// (throw, `return`, `generator.return`) leaves the block.
    PushFinally(u32),
    /// `yield*`: delegates to another iterable.
    YieldStar,
    /// Entry of a `finally` block: drops the handler it is running for.
    FinallyBegin,
    /// End of a `finally` block: continues whatever completion started it.
    FinallyComplete,
    /// Drops the top `n` handlers, for `break`/`continue` leaving a `try`.
    PopHandlers(u16),
    /// `[object, key, value] -> [object]`
    ObjectSet,
    /// A script-level `let`/`const` starts in the TDZ. Defines the global as
    /// `Tdz` unless it already exists.
    GlobalTdz(u32),
    /// Throw a `ReferenceError` if the value on top is an uninitialised
    /// `let`/`const` slot; the operand is the name for the message.
    TdzCheck(u32),
    /// Pushes the mark of a binding not initialised yet.
    Uninit,
    /// An assignment to a `const`: throws.
    ConstAssign,
    /// Suspend the running generator, yielding the value on top.
    Yield,
    /// `[iterator] -> [result]`: `yield*` in an async generator.
    AsyncYieldStar,
    /// An object used as a key becomes its string.
    ToKey,
    /// `ToKey` for a member whose object is in that local: `null` and
    /// `undefined` are refused before the key is converted.
    ToKeyFor(u16),
    /// `await`: unwrap a promise (its value, or its rejection as a throw).
    Await,
    /// Enter the iteration environment described by the constant table.
    LoopEnter(u32),
    /// Start the next iteration in a fresh environment seeded from this one.
    LoopNext(u32),
    /// Leave the current iteration environment.
    LoopExit,
    /// `[this, key] -> [value]`: read `super[key]` for the method being run.
    SuperGet,
    /// `[this, key, value] -> [value]`: `super[key] = value` (flag = strict).
    SuperSet(bool),
    /// Push the constructor `super(…)` calls.
    SuperCtor,
    /// `[constructor, arguments] -> [this]`: run `super(…)`.
    SuperCall,
    /// `[this] -> [result]`: run the field initialisers of the constructor's
    /// class.
    InitFields,
    /// Give the object on top the private methods of the class being built.
    InitPrivate,
    /// `[class, parent?] -> [class]`: link a class to its parent, if it has
    /// one, and to its prototype.
    DefineClass(bool),
    /// Take the private methods of the class on top off its prototype, to be
    /// given to each object instead.
    HidePrivate,
    /// Allocate a fresh per-class-evaluation private key string `"@@#<id>:<name>"`.
    NewPrivate(u32),
    /// Push the strings of a tagged template and jump over their creation, if
    /// this one ran before.
    TagCached(i32),
    /// `[strings, raw strings] -> [strings]`: the first argument of a tag.
    TagStrings,
    /// `[object, prototype] -> [object]`: `{ __proto__: … }`.
    ObjectProto,
    /// `[object, key, function] -> [object]`: a method, enumerable in object
    /// literals and not in classes.
    DefineMethod(bool),
    /// Name the function on top after the computed key below it, with a prefix
    /// from [`PREFIXES`] (an index, so that an instruction stays small).
    NameFunction(u8),
    /// What an array pattern steps: the array itself while nothing can tell,
    /// else an iterator.
    DestructureOpen,
    /// Pops that and pushes element `n`, or the next value.
    IterStep(u32),
    /// The same for a rest element: an array of everything from `n` on.
    IterRest(u32),
    // ---- fused sequences, see `Chunk::fuse`. Each replaces only the first
    // instruction of its sequence and leaves the rest in place, so jumps into
    // it still work and a value that is not a number takes the plain path.
    /// `Const(name), GetProp`, with the cache of `Chunk::hits`.
    GetField(u32),
    /// `[object, value] -> [value]`: write the property a constant names; the
    /// flag is strict mode.
    SetField(u32, bool),
    /// `GetReg, Const(number), <operator>`
    RegConst(u16, u32),
    /// `GetReg, GetReg`
    RegReg(u16, u16),
    /// `GetReg, <operator>`: the register is the right operand.
    RegOperand(u16),
    /// `Const(number), <operator>`
    ConstOperand(u32),
    /// `SetReg, Pop`
    PopReg(u16),
    /// `x++` or `--x` as a statement: the register, the step and how many
    /// instructions of the sequence to skip.
    Bump(u16, i8, u8),
    /// Ends the iterator of a loop left early: `hops` environments up.
    IterClose(u16, u16),
    /// A throw left the `for…of` whose iterator is in this slot: ends it and
    /// throws on, whatever `return()` does.
    IterAbort(u16),
    /// Read a global, `undefined` when there is none (`typeof x`).
    GetGlobalOrUndefined(u32),
    /// Like `SetProp`, but a read-only property is an error (strict mode).
    SetPropStrict,
    /// Pop a function and a key, install it as that property's getter.
    DefineGetter(bool),
    /// Same, as a setter.
    DefineSetter(bool),
    /// `[object, source] -> [object]`: copy own enumerable properties.
    ObjectAssign,

    // ---- calls and construction
    /// `[callee, args…] -> [result]`, `this` is undefined.
    Call(u8),
    /// `[this, callee, args…] -> [result]`
    CallMethod(u8),
    /// `[callee, array] -> [result]`, for calls with spreads.
    CallSpread,
    /// `[this, callee, array] -> [result]`
    CallMethodSpread,
    /// `[callee, args…] -> [object]`
    New(u8),
    NewSpread,
    Return,
    /// `return f()` in strict code: the call may take this frame's place.
    TailReturn,
    Throw,

    // ---- control flow
    Jump(i32),
    JumpIfFalse(i32),
    JumpIfTrue(i32),
    JumpIfNullish(i32),
    /// Install an exception handler at the given instruction.
    PushHandler(u32),
    PopHandler,

    // ---- loops
    /// `[iterable] -> [iterator state]`
    IterNew,
    /// Pushes the next value of the iterator, or jumps when it is exhausted.
    IterNext(u16, i32),
    /// `[object] -> [keys array, index]`
    ForInKeys,
    /// Pushes the next key of the `for-in` state, or jumps when exhausted.
    ForInNext(u16, i32),

    // ---- arithmetic and comparison
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    Neg,
    Pos,
    BitNot,
    Not,
    Typeof,
    Void,
    /// The flag is strict mode, where a refusal throws.
    Delete(bool),
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Gt,
    Le,
    Ge,
    In,
    Instanceof,
}

impl Op {
    /// A binary operator with a fast path for two numbers.
    fn takes_numbers(self) -> bool {
        matches!(
            self,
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
                | Op::StrictEq
                | Op::StrictNe
                | Op::Eq
                | Op::Ne
        )
    }

    fn step(self) -> i8 {
        match self {
            Op::Inc => 1,
            Op::Dec => -1,
            _ => 0,
        }
    }
}

/// A constant of a chunk.
#[derive(Clone, Debug, PartialEq)]
pub enum Constant {
    BigInt(crate::bigint::Big),
    Number(f64),
    Str(Text),
    Function(Rc<FunctionProto>),
}

/// A function body ready to be turned into a closure.
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionProto {
    pub chunk: Rc<Chunk>,
    /// The script it comes from, and where in it.
    pub source: Rc<str>,
    pub span: Range<usize>,
    pub is_arrow: bool,
    pub is_generator: bool,
    pub is_async: bool,
    /// Only `new` may call it.
    pub is_class: bool,
    /// A class that extends another: `this` exists once `super()` returns.
    pub is_derived: bool,
    /// Strict functions get `this` as it was passed.
    pub strict: bool,
    /// The body reads `arguments`, which is built only then.
    pub uses_arguments: bool,
    /// All it does with them is what a plain list can answer.
    pub lists_arguments: bool,
    /// What `length` says.
    pub length: u16,
    /// Which parameter collects the remaining arguments.
    pub rest: Option<u16>,
    /// The slot that holds the function itself, for its own name.
    pub itself: Option<u16>,
    /// Mapped parameter slots for sloppy `arguments` (`None` = shadowed duplicate).
    pub mapped_params: Vec<Option<u16>>,
    /// Set while the body is not compiled: `chunk` then only says which names
    /// around it the body may reach.
    pub lazy: Option<Rc<Lazy>>,
}

/// What compiling a function on its first call needs.
#[derive(Debug, PartialEq)]
pub struct Lazy {
    /// Its script, and which of the functions that wait there it is.
    pub script: Rc<Script>,
    pub index: u32,
    /// The names around it that it may use.
    pub names: Vec<Captured>,
    pub imports: Rc<NameMap<(usize, Option<Name>)>>,
    pub name: Option<Name>,
    /// A declaration: its name is bound around it, not inside.
    pub is_declaration: bool,
    /// Whether the code around it is strict.
    pub strict: bool,
    pub compiled: core::cell::OnceCell<Rc<FunctionProto>>,
}

/// A variable around a function that is not compiled yet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Captured {
    pub name: Name,
    /// Environments up from the function's own; 0 for a constant of the script,
    /// which is a global.
    pub hops: u16,
    pub slot: u16,
    pub is_let: bool,
    pub is_const: bool,
}

/// Environment a `for (let …)` head creates for each iteration.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopEnv {
    /// First slot of the iteration environment.
    pub start: u16,
    /// The slot after its last one.
    pub end: u16,
    /// (slot in the new environment, slot in the previous one).
    pub copy: Vec<(u16, u16)>,
}

/// Compiled function or script.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Chunk {
    pub code: Vec<Op>,
    pub constants: Vec<Constant>,
    /// One entry per loop that needs a fresh environment each iteration.
    pub loop_envs: Vec<LoopEnv>,
    /// Slots reserved in the frame environment, parameters included.
    pub n_locals: u16,
    pub n_params: u16,
    /// Set for a function a call only has to hand its parameters.
    pub simple: bool,
    /// Set for a function that compiled code can run: it never pauses, and no
    /// parameter is also an element of `arguments`.
    pub(crate) runs_through: bool,
    outer: OnceCell<Box<[(u16, u16, bool)]>>,
    pub name: Option<String>,
    /// Where the function starts in its script, in bytes.
    pub at: usize,
    /// The address of that script's text, by which the engine knows where it
    /// came from.
    pub(crate) script: usize,
    /// Slots that hold `let`/`const` bindings, which start in the TDZ.
    pub let_slots: Vec<u16>,
    /// Slots that move to the frame's registers, as nothing captures them.
    pub registers: Vec<u16>,
    /// Where each constant, as a property name, was last found.
    pub(crate) hits: Vec<Site>,
    /// Native x86-64 baseline JIT cache and hotness counter.
    pub(crate) jit: crate::jit::JitSlot,
    /// Where each string constant is.
    strings: NameMap<u32>,
    /// Where each number constant is, by its bits: `-0` is not `0`.
    numbers: BTreeMap<u64, u32>,
}

impl Chunk {
    pub fn new(name: Option<String>) -> Chunk {
        Chunk {
            name,
            ..Chunk::default()
        }
    }

    pub fn push(&mut self, op: Op) -> usize {
        self.code.push(op);
        self.code.len() - 1
    }

    /// Turns the locals of a function that only its own code reads into
    /// registers. `this` and `new.target` stay where they are, and so does whatever a nested
    /// function, a loop environment or an iterator instruction names.
    pub fn allocate_registers(&mut self, mapped_params: &[Option<u16>], is_arrow: bool) {
        let mut captured = vec![false; self.n_locals as usize];
        let mut keep = |slot: u16| {
            if let Some(flag) = captured.get_mut(slot as usize) {
                *flag = true;
            }
        };
        // `this` and `new.target`, which `super` reads from the environment: an
        // arrow function has parameters there.
        if !is_arrow {
            [0, 2].into_iter().for_each(&mut keep);
        }
        for slot in mapped_params.iter().flatten() {
            keep(*slot);
        }
        for spec in &self.loop_envs {
            (spec.start..spec.end).for_each(&mut keep);
            for (new, old) in &spec.copy {
                keep(*new);
                keep(*old);
            }
        }
        for op in &self.code {
            match *op {
                Op::GetOuter(_, slot)
                | Op::SetOuter(_, slot)
                | Op::IterClose(_, slot)
                | Op::IterNext(slot, _)
                | Op::IterAbort(slot)
                | Op::ForInNext(slot, _)
                | Op::ToKeyFor(slot) => keep(slot),
                _ => {}
            }
        }
        for inside in self.inside() {
            inside.outer().iter().for_each(|&(_, slot, _)| keep(slot));
        }
        self.registers = (0..self.n_locals)
            .filter(|slot| !captured[*slot as usize])
            .collect();
        for op in &mut self.code {
            match *op {
                Op::GetLocal(slot) if captured.get(slot as usize) == Some(&false) => {
                    *op = Op::GetReg(slot);
                }
                Op::SetLocal(slot) if captured.get(slot as usize) == Some(&false) => {
                    *op = Op::SetReg(slot);
                }
                _ => {}
            }
        }
    }

    /// Whether the function, or one inside it, may write one of its parameters
    /// or `arguments`. Before [`Chunk::allocate_registers`].
    pub(crate) fn writes_arguments(&self, params: &[Option<u16>]) -> bool {
        let given = |slot: u16| slot == 1 || params.contains(&Some(slot));
        let mut written = self
            .code
            .iter()
            .any(|op| matches!(*op, Op::SetLocal(slot) if given(slot)));
        for inside in self.inside() {
            // A function not compiled yet only tells what it names.
            let mut names = inside.outer().iter();
            written |= names.any(|&(_, slot, writes)| given(slot) && (slot != 1 || writes));
        }
        written
    }

    /// The functions made in this one.
    fn inside(&self) -> impl Iterator<Item = &Chunk> {
        self.constants.iter().filter_map(|constant| match constant {
            Constant::Function(proto) => Some(&*proto.chunk),
            _ => None,
        })
    }

    /// What this function and those inside it name outside of it: how many
    /// environments up at least (loop environments only add hops), the slot,
    /// and whether something writes it. Kept, as each function around asks.
    fn outer(&self) -> &[(u16, u16, bool)] {
        self.outer.get_or_init(|| {
            let mut found: Vec<_> = (self.code.iter())
                .filter_map(|op| match *op {
                    Op::GetOuter(hops, slot) => Some((hops, slot, false)),
                    Op::SetOuter(hops, slot) | Op::IterClose(hops, slot) => {
                        Some((hops, slot, true))
                    }
                    _ => None,
                })
                .filter(|(hops, ..)| *hops > 0)
                .collect();
            for inside in self.inside() {
                let further = inside.outer().iter().filter(|(hops, ..)| *hops > 1);
                found.extend(further.map(|&(hops, slot, writes)| (hops - 1, slot, writes)));
            }
            found.sort_unstable();
            found.dedup();
            found.into()
        })
    }

    /// Fuses the common sequences into one instruction.
    pub fn fuse(&mut self) {
        // Compiled: nothing is looked up again, and every script's chunks stay.
        (self.strings, self.numbers) = Default::default();
        self.code.shrink_to_fit();
        self.constants.shrink_to_fit();
        self.hits = alloc::vec![Site::default(); self.constants.len()];
        for at in 0..self.code.len() {
            let number = |index: u32| {
                matches!(
                    self.constants.get(index as usize),
                    Some(Constant::Number(_))
                )
            };
            let operator = |op: Option<&Op>| op.is_some_and(|op| op.takes_numbers());
            let rest = &self.code[at + 1..];
            let fused = match self.code[at] {
                Op::GetReg(slot) => match (rest.first(), rest.get(1)) {
                    (Some(&Op::Const(index)), next) if number(index) && operator(next) => {
                        Op::RegConst(slot, index)
                    }
                    (Some(&Op::ToNumeric), _) => match *rest {
                        [_, Op::Dup, step, Op::SetReg(to), Op::Pop, Op::Pop, ..]
                            if to == slot && step.step() != 0 =>
                        {
                            Op::Bump(slot, step.step(), 6)
                        }
                        [_, step, Op::SetReg(to), Op::Pop, ..]
                            if to == slot && step.step() != 0 =>
                        {
                            Op::Bump(slot, step.step(), 4)
                        }
                        _ => continue,
                    },
                    (next, _) if operator(next) => Op::RegOperand(slot),
                    // Not when the second starts a sequence of its own.
                    (Some(&Op::GetReg(other)), next)
                        if !matches!(next, Some(Op::Const(_) | Op::ToNumeric))
                            && !operator(next) =>
                    {
                        Op::RegReg(slot, other)
                    }
                    _ => continue,
                },
                Op::Const(index)
                    if rest.first() == Some(&Op::GetProp)
                        && matches!(self.constants.get(index as usize), Some(Constant::Str(_))) =>
                {
                    Op::GetField(index)
                }
                Op::Const(index) if number(index) && operator(rest.first()) => {
                    Op::ConstOperand(index)
                }
                Op::SetReg(slot) if rest.first() == Some(&Op::Pop) => Op::PopReg(slot),
                _ => continue,
            };
            self.code[at] = fused;
        }
    }

    pub fn len(&self) -> usize {
        self.code.len()
    }

    pub fn is_empty(&self) -> bool {
        self.code.is_empty()
    }

    pub fn big_int(&mut self, value: crate::bigint::Big) -> u32 {
        self.constants.push(Constant::BigInt(value));
        (self.constants.len() - 1) as u32
    }

    /// Add a numeric constant, reusing an existing one.
    pub fn number(&mut self, value: f64) -> u32 {
        let next = self.constants.len() as u32;
        let index = *self.numbers.entry(value.to_bits()).or_insert(next);
        if index == next {
            self.constants.push(Constant::Number(value));
        }
        index
    }

    /// Add a string constant, reusing an existing one.
    pub fn string(&mut self, value: Name, names: &mut Names) -> u32 {
        let next = self.constants.len() as u32;
        let index = *self.strings.entry(value, next);
        if index == next {
            self.constants.push(Constant::Str(names.text(value)));
        }
        index
    }

    pub fn function(&mut self, proto: FunctionProto) -> u32 {
        self.constants.push(Constant::Function(Rc::new(proto)));
        (self.constants.len() - 1) as u32
    }

    /// Patch a jump operand once its target is known.
    pub fn patch_jump(&mut self, at: usize) {
        let target = self.code.len();
        let offset = target as i32 - (at as i32 + 1);
        match &mut self.code[at] {
            Op::Jump(operand)
            | Op::TagCached(operand)
            | Op::JumpIfFalse(operand)
            | Op::JumpIfTrue(operand)
            | Op::JumpIfNullish(operand)
            | Op::IterNext(_, operand)
            | Op::ForInNext(_, operand) => *operand = offset,
            _ => {}
        }
    }

    /// Emit a jump that will be patched later, returning its position.
    pub fn emit_jump(&mut self, op: Op) -> usize {
        self.push(op)
    }

    /// Jump back from the current position to `target`.
    pub fn emit_loop(&mut self, target: usize) {
        let offset = target as i32 - (self.code.len() as i32 + 1);
        self.push(Op::Jump(offset));
    }
}

/// The four values a register-like stack slot can hold during compilation.
pub const MAX_LOCALS: u16 = u16::MAX;
