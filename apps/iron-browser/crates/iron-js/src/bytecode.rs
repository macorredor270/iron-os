//! Bytecode produced by [`crate::compiler`] and executed by [`crate::vm`].
//!
//! Instructions are an enum instead of packed bytes: it keeps the compiler and
//! the machine readable and costs nothing that matters here, since the engine
//! is written for clarity and correctness first. Every jump is relative and
//! counted in instructions, not bytes.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

/// One instruction.
#[derive(Clone, Debug, PartialEq)]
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
    /// `GetOuter(hops, slot)`: variable of an enclosing function, `hops` frames
    /// up and `slot` inside that environment.
    GetOuter(u16, u16),
    SetOuter(u16, u16),
    /// Global by name (constant index).
    GetGlobal(u32),
    SetGlobal(u32),
    DefineGlobal(u32),

    // ---- functions and objects
    /// Build a closure from a function prototype constant, capturing the
    /// current environment.
    MakeClosure(u32),
    This,
    /// `[obj, key] -> [value]`
    GetProp,
    /// `[obj, key, value] -> [value]`
    SetProp,
    /// Push a new empty array.
    NewArray,
    /// `[array, value] -> [array]`
    ArrayPush,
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
    /// Suspend the running generator, yielding the value on top.
    Yield,
    /// `await`: unwrap a promise (its value, or its rejection as a throw).
    Await,
    /// Enter the iteration environment described by the constant table.
    LoopEnter(u32),
    /// Start the next iteration in a fresh environment seeded from this one.
    LoopNext(u32),
    /// Leave the current iteration environment.
    LoopExit,
    /// Push the parent prototype (`super`).
    SuperBase,
    /// Pop a key and read it from the parent prototype with `this` as receiver.
    SuperGet,
    /// Call the parent constructor: `super(...)` with `n` plain arguments.
    SuperCall(u8),
    /// Make the class object on the stack inherit from the parent on top.
    ClassExtend,
    /// Like `SetProp`, but a read-only property is an error (strict mode).
    SetPropStrict,
    /// Pop a function and a key, install it as that property's getter.
    DefineGetter,
    /// Same, as a setter.
    DefineSetter,
    /// `[object, source] -> [object]`: copy own enumerable properties.
    ObjectAssign,

    // ---- calls and construction
    /// `[callee, args…] -> [result]`, `this` is undefined.
    Call(u8),
    /// `[this, callee, args…] -> [result]`
    CallMethod(u8),
    /// Same as [`Op::Call`], but with `plain` fixed arguments followed by
    /// `spread` arrays (`plain + spread` values on the stack).
    CallSpread(u8, u8),
    /// Same as [`Op::CallMethod`], with spreads.
    CallMethodSpread(u8, u8),
    /// `[callee, args…] -> [object]`
    New(u8),
    NewSpread(u8, u8),
    Return,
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
    Delete,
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

/// A constant of a chunk.
#[derive(Clone, Debug, PartialEq)]
pub enum Constant {
    BigInt(i128),
    Number(f64),
    Str(String),
    Function(Box<FunctionProto>),
}

/// A function body ready to be turned into a closure.
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionProto {
    pub chunk: Chunk,
    pub is_arrow: bool,
    pub is_generator: bool,
    pub is_async: bool,
}

/// Environment a `for (let …)` head creates for each iteration.
#[derive(Clone, Debug, PartialEq)]
pub struct LoopEnv {
    /// Slots the iteration environment reserves.
    pub size: u16,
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
    pub name: Option<String>,
    /// Slots that hold `let`/`const` bindings, which start in the TDZ.
    pub let_slots: Vec<u16>,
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

    pub fn len(&self) -> usize {
        self.code.len()
    }

    pub fn is_empty(&self) -> bool {
        self.code.is_empty()
    }

    /// Add a numeric constant, reusing an existing one.
    pub fn big_int(&mut self, value: i128) -> u32 {
        self.constants.push(Constant::BigInt(value));
        (self.constants.len() - 1) as u32
    }

    pub fn number(&mut self, value: f64) -> u32 {
        for (index, constant) in self.constants.iter().enumerate() {
            if let Constant::Number(existing) = constant
                && *existing == value
            {
                return index as u32;
            }
        }
        self.constants.push(Constant::Number(value));
        (self.constants.len() - 1) as u32
    }

    /// Add a string constant, reusing an existing one.
    pub fn string(&mut self, value: &str) -> u32 {
        for (index, constant) in self.constants.iter().enumerate() {
            if let Constant::Str(existing) = constant
                && existing == value
            {
                return index as u32;
            }
        }
        self.constants.push(Constant::Str(String::from(value)));
        (self.constants.len() - 1) as u32
    }

    pub fn function(&mut self, proto: FunctionProto) -> u32 {
        self.constants.push(Constant::Function(Box::new(proto)));
        (self.constants.len() - 1) as u32
    }

    /// Patch a jump operand once its target is known.
    pub fn patch_jump(&mut self, at: usize) {
        let target = self.code.len();
        let offset = target as i32 - (at as i32 + 1);
        match &mut self.code[at] {
            Op::Jump(operand)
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
