//! Abstract syntax tree produced by [`crate::parser`].
//!
//! The tree keeps source order and does not resolve names: that is the job of
//! the compiler. Patterns appear both in binding positions (`let [a, b] = …`)
//! and in destructuring assignment targets (`[a, b] = …`), so there is one
//! `Pattern` type instead of two diverging ones.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

/// A whole script.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub body: Vec<Stmt>,
    /// What it was parsed from, for the text of its functions.
    pub source: Rc<str>,
    /// Where each direct `eval(` is in the source.
    pub evals: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Declarator {
    pub pattern: Pattern,
    pub init: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VarDecl {
    pub kind: VarKind,
    pub decls: Vec<Declarator>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Block(Vec<Stmt>),
    /// A block inside a loop whose `let`s a closure may capture: they are new
    /// each time it runs.
    FreshBlock(Vec<Stmt>),
    Empty,
    Debugger,
    Expr(Expr),
    Var(VarDecl),
    Function(Box<Function>),
    Class(Box<Class>),
    If {
        test: Expr,
        consequent: Box<Stmt>,
        alternate: Option<Box<Stmt>>,
    },
    For {
        // Boxed, as the other large parts: every statement is as big as the
        // largest, and a page has millions.
        init: Option<Box<ForInit>>,
        test: Option<Box<Expr>>,
        update: Option<Box<Expr>>,
        body: Box<Stmt>,
        /// Whether any function is written inside the loop.
        closures: bool,
    },
    /// `for (x in y)` or `for (x of y)`.
    ForInOf {
        left: Box<ForInit>,
        right: Box<Expr>,
        of: bool,
        body: Box<Stmt>,
        closures: bool,
    },
    While {
        test: Expr,
        body: Box<Stmt>,
    },
    DoWhile {
        body: Box<Stmt>,
        test: Expr,
    },
    Return(Option<Expr>),
    Break(Option<String>),
    Continue(Option<String>),
    Throw(Expr),
    Try {
        block: Vec<Stmt>,
        handler: Option<CatchHandler>,
        finalizer: Option<Vec<Stmt>>,
    },
    Switch {
        discriminant: Expr,
        cases: Vec<SwitchCase>,
    },
    Labeled {
        label: String,
        body: Box<Stmt>,
    },
    With {
        object: Expr,
        body: Box<Stmt>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ForInit {
    Var(VarDecl),
    Expr(Expr),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CatchHandler {
    pub param: Option<Pattern>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwitchCase {
    /// `None` for `default:`.
    pub test: Option<Expr>,
    pub body: Vec<Stmt>,
}

/// Function declaration, function expression, arrow function or method. One
/// type for all four keeps the compiler from having four near-identical paths.
#[derive(Clone, Debug, PartialEq)]
pub struct Function {
    /// Where it is in the source, in bytes; empty for those nobody wrote.
    pub span: Range<usize>,
    pub name: Option<String>,
    pub params: Vec<Pattern>,
    pub body: FunctionBody,
    pub is_arrow: bool,
    pub is_async: bool,
    pub is_generator: bool,
    /// Every name written in it, when its code can wait for the first call:
    /// more than it takes from around it, never less.
    pub lazy: Option<Rc<[Rc<str>]>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FunctionBody {
    /// `{ … }`
    Block(Vec<Stmt>),
    /// `x => expr`
    Expr(Box<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Class {
    pub span: Range<usize>,
    pub name: Option<String>,
    pub super_class: Option<Box<Expr>>,
    pub members: Vec<ClassMember>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Get,
    Set,
    Constructor,
    /// An instance field: the body assigns it to `this`.
    Field,
    /// A static field or `static {}` block, run once with the class as `this`.
    Static,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClassMember {
    pub is_static: bool,
    pub kind: MethodKind,
    pub key: PropKey,
    pub function: Box<Function>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PropKey {
    Ident(String),
    Str(String),
    Number(f64),
    Computed(Box<Expr>),
}

/// Binding pattern or destructuring assignment target.
#[derive(Clone, Debug, PartialEq)]
pub enum Pattern {
    Ident(String),
    /// `None` is an elision: `[a, , b]`.
    Array(Vec<Option<Pattern>>),
    Object(Vec<ObjectPatternProp>),
    Rest(Box<Pattern>),
    /// `pattern = default`
    Default {
        target: Box<Pattern>,
        value: Box<Expr>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ObjectPatternProp {
    Key {
        key: PropKey,
        value: Pattern,
    },
    Shorthand {
        name: String,
        default: Option<Box<Expr>>,
    },
    Rest(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ObjectProp {
    KeyValue {
        key: PropKey,
        value: Expr,
    },
    /// `{ name = default }`: valid only as an assignment destructuring pattern.
    CoverInit {
        name: String,
        value: Expr,
    },
    Shorthand(String),
    Method {
        kind: MethodKind,
        key: PropKey,
        function: Box<Function>,
    },
    Spread(Expr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOp {
    Minus,
    Plus,
    Not,
    BitNot,
    Typeof,
    Void,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateOp {
    Inc,
    Dec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
    LogicalAnd,
    LogicalOr,
    Nullish,
    In,
    Instanceof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    LogicalAnd,
    LogicalOr,
    Nullish,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MemberProperty {
    Named(String),
    Computed(Box<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Argument {
    Expr(Expr),
    Spread(Expr),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TemplateLiteral {
    /// `quasis.len() == expressions.len() + 1`.
    pub quasis: Vec<String>,
    /// The same texts as written, for tag functions.
    pub raws: Vec<String>,
    pub expressions: Vec<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Number(f64),
    BigInt(crate::bigint::Big),
    Str(String),
    Bool(bool),
    Null,
    Regex {
        pattern: String,
        flags: String,
    },
    Ident(String),
    This,
    Super,
    /// `new.target`.
    NewTarget,
    /// `a?.b.c`: a nullish `a` ends the whole chain.
    Chain(Box<Expr>),
    /// `None` is an elision: `[1, , 3]`.
    Array(Vec<Option<Expr>>),
    Object(Vec<ObjectProp>),
    Function(Box<Function>),
    Class(Box<Class>),
    Unary {
        op: UnaryOp,
        arg: Box<Expr>,
    },
    Update {
        op: UpdateOp,
        prefix: bool,
        arg: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Assign {
        op: AssignOp,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    Conditional {
        test: Box<Expr>,
        consequent: Box<Expr>,
        alternate: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Argument>,
        optional: bool,
    },
    New {
        callee: Box<Expr>,
        args: Vec<Argument>,
    },
    Member {
        object: Box<Expr>,
        property: MemberProperty,
        optional: bool,
    },
    Sequence(Vec<Expr>),
    Template(Box<TemplateLiteral>),
    TaggedTemplate {
        tag: Box<Expr>,
        template: Box<TemplateLiteral>,
    },
    Spread(Box<Expr>),
    Await(Box<Expr>),
    Yield(Option<Box<Expr>>),
    /// `yield* iterable`.
    YieldStar(Box<Expr>),
}

impl Expr {
    /// Whether the expression can be the left side of `=` without being a
    /// destructuring pattern.
    pub fn is_simple_target(&self) -> bool {
        matches!(self, Expr::Ident(name) if name != "@@meta") || matches!(self, Expr::Member { .. })
    }

    /// Whether the expression can be destructured into a pattern.
    pub fn is_destructuring_target(&self) -> bool {
        matches!(self, Expr::Array(_) | Expr::Object(_))
    }
}
