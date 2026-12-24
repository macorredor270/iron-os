//! The syntax tree of GLSL ES 1.00.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::pp::{Kind, Token, parse_int};

#[derive(Debug)]
pub struct Expr {
    pub line: u32,
    pub node: Node,
}

#[derive(Debug)]
pub enum Node {
    Float(f32),
    Int(i64),
    Bool(bool),
    Name(String),
    /// `-`, `!` or `+`.
    Unary(&'static str, Box<Expr>),
    /// `++`/`--`: the step, and whether the old value is the result.
    Step(f32, bool, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    /// `=` (empty operator) or `+=` and friends.
    Assign(&'static str, Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    /// A function or a constructor.
    Call(String, Vec<Expr>),
    Index(Box<Expr>, Box<Expr>),
    Field(Box<Expr>, String),
    Comma(Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Qualifier {
    None,
    Const,
    Attribute,
    Uniform,
    Varying,
}

#[derive(Debug)]
pub struct TypeSpec {
    pub name: String,
    /// `struct Name { ... }` written in place.
    pub fields: Option<Vec<Declaration>>,
}

#[derive(Debug)]
pub struct Declaration {
    pub line: u32,
    pub qualifier: Qualifier,
    /// Has `highp`, `mediump` or `lowp`.
    pub precise: bool,
    pub ty: TypeSpec,
    pub names: Vec<Declarator>,
}

#[derive(Debug)]
pub struct Declarator {
    pub line: u32,
    pub name: String,
    pub size: Option<Expr>,
    pub init: Option<Expr>,
}

#[derive(Debug)]
pub struct Param {
    pub ty: String,
    pub name: String,
    pub size: Option<Expr>,
    pub copy_in: bool,
    pub copy_out: bool,
}

#[derive(Debug)]
pub struct Function {
    pub line: u32,
    pub ret: String,
    pub name: String,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
}

#[derive(Debug)]
pub enum Stmt {
    Declare(Declaration),
    Expr(Expr),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    /// `for` and `while`; `do` when the last field is true.
    Loop(
        Option<Box<Stmt>>,
        Option<Expr>,
        Option<Expr>,
        Box<Stmt>,
        bool,
    ),
    Block(Vec<Stmt>),
    Break(u32),
    Continue(u32),
    Return(u32, Option<Expr>),
    Discard(u32),
    Empty,
}

#[derive(Debug)]
pub enum Item {
    Global(Declaration),
    Function(Function),
    /// `precision mediump float;`: the type it names.
    Precision(String),
}

const TYPES: [&str; 17] = [
    "void",
    "float",
    "int",
    "bool",
    "vec2",
    "vec3",
    "vec4",
    "ivec2",
    "ivec3",
    "ivec4",
    "bvec2",
    "bvec3",
    "bvec4",
    "mat2",
    "mat3",
    "mat4",
    "sampler2D",
];

const RESERVED: [&str; 26] = [
    "attribute",
    "const",
    "uniform",
    "varying",
    "break",
    "continue",
    "do",
    "for",
    "while",
    "if",
    "else",
    "in",
    "out",
    "inout",
    "discard",
    "return",
    "struct",
    "true",
    "false",
    "lowp",
    "mediump",
    "highp",
    "precision",
    "invariant",
    "switch",
    "sampler3D",
];

/// Deeper trees than this are refused: they would overflow the stack.
const MAX_DEPTH: u32 = 128;

type Result<T> = core::result::Result<T, String>;

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    depth: u32,
    structs: BTreeSet<String>,
}

impl Parser {
    fn peek(&self) -> &Token {
        // The list ends with `End`, which is never passed.
        &self.tokens[self.at.min(self.tokens.len() - 1)]
    }

    fn text(&self) -> &str {
        &self.peek().text
    }

    fn line(&self) -> u32 {
        self.peek().line
    }

    fn error<T>(&self, message: &str) -> Result<T> {
        let t = self.peek();
        let near = if t.kind == Kind::End { "end" } else { &t.text };
        Err(format!("ERROR: 0:{}: '{near}' : {message}\n", t.line))
    }

    fn advance(&mut self) -> String {
        let t = self.text().to_string();
        self.at += 1;
        t
    }

    fn eat(&mut self, text: &str) -> bool {
        let found = self.text() == text;
        if found {
            self.at += 1;
        }
        found
    }

    fn expect(&mut self, text: &str) -> Result<()> {
        if self.eat(text) {
            Ok(())
        } else {
            self.error(&format!("syntax error, expected '{text}'"))
        }
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return self.error("nested too deep");
        }
        Ok(())
    }

    fn name(&mut self) -> Result<String> {
        let t = self.peek();
        if t.kind != Kind::Ident || self.is_type(&t.text) || RESERVED.contains(&t.text.as_str()) {
            return self.error("syntax error, expected a name");
        }
        if t.text.starts_with("gl_") || t.text.contains("__") {
            return self.error("reserved name");
        }
        Ok(self.advance())
    }

    fn is_type(&self, word: &str) -> bool {
        TYPES.contains(&word) || word == "samplerCube" || self.structs.contains(word)
    }

    fn precision(&mut self) -> bool {
        let found = matches!(self.text(), "lowp" | "mediump" | "highp");
        if found {
            self.at += 1;
        }
        found
    }

    fn starts_declaration(&self) -> bool {
        match self.text() {
            "const" | "lowp" | "mediump" | "highp" | "struct" | "invariant" => true,
            word => {
                self.is_type(word)
                    && self
                        .tokens
                        .get(self.at + 1)
                        .is_some_and(|t| t.kind == Kind::Ident)
            }
        }
    }

    fn type_spec(&mut self) -> Result<TypeSpec> {
        if self.eat("struct") {
            self.enter()?;
            let name = if self.text() == "{" {
                String::new()
            } else {
                self.name()?
            };
            self.expect("{")?;
            let mut fields = Vec::new();
            while !self.eat("}") {
                let d = self.declaration()?;
                if d.qualifier != Qualifier::None || d.names.iter().any(|n| n.init.is_some()) {
                    return self.error("not allowed in a struct");
                }
                fields.push(d);
            }
            if fields.is_empty() {
                return self.error("empty struct");
            }
            self.depth -= 1;
            if !name.is_empty() {
                self.structs.insert(name.clone());
            }
            return Ok(TypeSpec {
                name,
                fields: Some(fields),
            });
        }
        if !self.is_type(self.text()) {
            return self.error("syntax error, expected a type");
        }
        Ok(TypeSpec {
            name: self.advance(),
            fields: None,
        })
    }

    fn array_size(&mut self) -> Result<Option<Expr>> {
        if !self.eat("[") {
            return Ok(None);
        }
        let size = self.ternary()?;
        self.expect("]")?;
        Ok(Some(size))
    }

    /// Qualifiers, type, names and `;`.
    fn declaration(&mut self) -> Result<Declaration> {
        let line = self.line();
        let invariant = self.eat("invariant");
        let qualifier = match self.text() {
            "const" => Qualifier::Const,
            "attribute" => Qualifier::Attribute,
            "uniform" => Qualifier::Uniform,
            "varying" => Qualifier::Varying,
            _ => Qualifier::None,
        };
        if qualifier != Qualifier::None {
            self.at += 1;
        }
        // `invariant gl_Position;`
        if invariant && qualifier == Qualifier::None {
            while self.peek().kind == Kind::Ident || self.text() == "," {
                self.at += 1;
            }
            self.expect(";")?;
            return Ok(Declaration {
                line,
                qualifier,
                precise: false,
                ty: TypeSpec {
                    name: "void".into(),
                    fields: None,
                },
                names: Vec::new(),
            });
        }
        let precise = self.precision();
        let ty = self.type_spec()?;
        let mut names = Vec::new();
        while !self.eat(";") {
            if !names.is_empty() {
                self.expect(",")?;
            }
            let line = self.line();
            let name = self.name()?;
            let size = self.array_size()?;
            let init = if self.eat("=") {
                Some(self.assignment()?)
            } else {
                None
            };
            names.push(Declarator {
                line,
                name,
                size,
                init,
            });
        }
        Ok(Declaration {
            line,
            qualifier,
            precise,
            ty,
            names,
        })
    }

    fn expression(&mut self) -> Result<Expr> {
        let mut e = self.assignment()?;
        let base = self.depth;
        while self.text() == "," {
            self.enter()?;
            let line = self.line();
            self.at += 1;
            let right = self.assignment()?;
            e = Expr {
                line,
                node: Node::Comma(Box::new(e), Box::new(right)),
            };
        }
        self.depth = base;
        Ok(e)
    }

    fn assignment(&mut self) -> Result<Expr> {
        let left = self.ternary()?;
        let op = match self.text() {
            "=" => "",
            "+=" => "+",
            "-=" => "-",
            "*=" => "*",
            "/=" => "/",
            _ => return Ok(left),
        };
        let line = self.line();
        self.at += 1;
        self.enter()?;
        let right = self.assignment()?;
        self.depth -= 1;
        Ok(Expr {
            line,
            node: Node::Assign(op, Box::new(left), Box::new(right)),
        })
    }

    fn ternary(&mut self) -> Result<Expr> {
        let c = self.binary(0)?;
        if self.text() != "?" {
            return Ok(c);
        }
        let line = self.line();
        self.at += 1;
        self.enter()?;
        let a = self.expression()?;
        self.expect(":")?;
        let b = self.assignment()?;
        self.depth -= 1;
        Ok(Expr {
            line,
            node: Node::Cond(Box::new(c), Box::new(a), Box::new(b)),
        })
    }

    fn binary(&mut self, min: u8) -> Result<Expr> {
        let mut left = self.unary()?;
        let base = self.depth;
        loop {
            let (op, power) = match self.text() {
                "||" => ("||", 1),
                "^^" => ("^^", 2),
                "&&" => ("&&", 3),
                "==" => ("==", 4),
                "!=" => ("!=", 4),
                "<" => ("<", 5),
                ">" => (">", 5),
                "<=" => ("<=", 5),
                ">=" => (">=", 5),
                "+" => ("+", 6),
                "-" => ("-", 6),
                "*" => ("*", 7),
                "/" => ("/", 7),
                "%" | "<<" | ">>" | "&" | "|" | "^" => return self.error("reserved operator"),
                _ => break,
            };
            if power <= min {
                break;
            }
            self.enter()?;
            let line = self.line();
            self.at += 1;
            let right = self.binary(power)?;
            left = Expr {
                line,
                node: Node::Binary(op, Box::new(left), Box::new(right)),
            };
        }
        self.depth = base;
        Ok(left)
    }

    fn unary(&mut self) -> Result<Expr> {
        let line = self.line();
        let op = match self.text() {
            "-" => "-",
            "+" => "+",
            "!" => "!",
            "++" => "++",
            "--" => "--",
            "~" => return self.error("reserved operator"),
            _ => return self.postfix(),
        };
        self.at += 1;
        self.enter()?;
        let inner = Box::new(self.unary()?);
        self.depth -= 1;
        let node = match op {
            "++" => Node::Step(1.0, false, inner),
            "--" => Node::Step(-1.0, false, inner),
            _ => Node::Unary(op, inner),
        };
        Ok(Expr { line, node })
    }

    fn postfix(&mut self) -> Result<Expr> {
        let mut e = self.primary()?;
        let base = self.depth;
        loop {
            let line = self.line();
            let node = match self.text() {
                "[" => {
                    self.at += 1;
                    let index = self.expression()?;
                    self.expect("]")?;
                    Node::Index(Box::new(e), Box::new(index))
                }
                "." => {
                    self.at += 1;
                    if self.peek().kind != Kind::Ident {
                        return self.error("expected a field");
                    }
                    Node::Field(Box::new(e), self.advance())
                }
                "++" => {
                    self.at += 1;
                    Node::Step(1.0, true, Box::new(e))
                }
                "--" => {
                    self.at += 1;
                    Node::Step(-1.0, true, Box::new(e))
                }
                _ => break,
            };
            self.enter()?;
            e = Expr { line, node };
        }
        self.depth = base;
        Ok(e)
    }

    fn primary(&mut self) -> Result<Expr> {
        let line = self.line();
        let kind = self.peek().kind;
        let node = match kind {
            Kind::Number => {
                let text = self.advance();
                let hex = text.starts_with("0x") || text.starts_with("0X");
                if !hex && text.contains(['.', 'e', 'E']) {
                    match text.parse() {
                        Ok(v) => Node::Float(v),
                        Err(_) => return self.error("bad number"),
                    }
                } else {
                    match parse_int(&text) {
                        Some(v) if v <= i64::from(u32::MAX) => Node::Int(v),
                        _ => return self.error("bad integer"),
                    }
                }
            }
            Kind::Ident => match self.text() {
                "true" => {
                    self.at += 1;
                    Node::Bool(true)
                }
                "false" => {
                    self.at += 1;
                    Node::Bool(false)
                }
                word if RESERVED.contains(&word) => return self.error("syntax error"),
                _ => {
                    let name = self.advance();
                    if self.eat("(") {
                        self.enter()?;
                        let mut args = Vec::new();
                        if !self.eat("void") {
                            while self.text() != ")" {
                                args.push(self.assignment()?);
                                if !self.eat(",") {
                                    break;
                                }
                            }
                        }
                        self.expect(")")?;
                        self.depth -= 1;
                        Node::Call(name, args)
                    } else {
                        Node::Name(name)
                    }
                }
            },
            _ => {
                if !self.eat("(") {
                    return self.error("syntax error");
                }
                self.enter()?;
                let e = self.expression()?;
                self.expect(")")?;
                self.depth -= 1;
                return Ok(e);
            }
        };
        Ok(Expr { line, node })
    }

    fn block(&mut self) -> Result<Vec<Stmt>> {
        self.expect("{")?;
        let mut list = Vec::new();
        while !self.eat("}") {
            list.push(self.statement()?);
        }
        Ok(list)
    }

    fn statement(&mut self) -> Result<Stmt> {
        self.enter()?;
        let line = self.line();
        let s = match self.text() {
            "{" => Stmt::Block(self.block()?),
            ";" => {
                self.at += 1;
                Stmt::Empty
            }
            "if" => {
                self.at += 1;
                self.expect("(")?;
                let c = self.expression()?;
                self.expect(")")?;
                let then = Box::new(self.statement()?);
                let other = if self.eat("else") {
                    Some(Box::new(self.statement()?))
                } else {
                    None
                };
                Stmt::If(c, then, other)
            }
            "for" => {
                self.at += 1;
                self.expect("(")?;
                let init = Box::new(self.statement()?);
                let c = if self.text() == ";" {
                    None
                } else {
                    Some(self.expression()?)
                };
                self.expect(";")?;
                let step = if self.text() == ")" {
                    None
                } else {
                    Some(self.expression()?)
                };
                self.expect(")")?;
                let body = Box::new(self.statement()?);
                Stmt::Loop(Some(init), c, step, body, false)
            }
            "while" => {
                self.at += 1;
                self.expect("(")?;
                let c = self.expression()?;
                self.expect(")")?;
                Stmt::Loop(None, Some(c), None, Box::new(self.statement()?), false)
            }
            "do" => {
                self.at += 1;
                let body = Box::new(self.statement()?);
                self.expect("while")?;
                self.expect("(")?;
                let c = self.expression()?;
                self.expect(")")?;
                self.expect(";")?;
                Stmt::Loop(None, Some(c), None, body, true)
            }
            "break" | "continue" | "discard" => {
                let word = self.advance();
                self.expect(";")?;
                match word.as_str() {
                    "break" => Stmt::Break(line),
                    "continue" => Stmt::Continue(line),
                    _ => Stmt::Discard(line),
                }
            }
            "return" => {
                self.at += 1;
                let value = if self.text() == ";" {
                    None
                } else {
                    Some(self.expression()?)
                };
                self.expect(";")?;
                Stmt::Return(line, value)
            }
            "precision" => {
                self.precision_statement()?;
                Stmt::Empty
            }
            _ if self.starts_declaration() => Stmt::Declare(self.declaration()?),
            _ => {
                let e = self.expression()?;
                self.expect(";")?;
                Stmt::Expr(e)
            }
        };
        self.depth -= 1;
        Ok(s)
    }

    fn precision_statement(&mut self) -> Result<String> {
        self.expect("precision")?;
        if !self.precision() {
            return self.error("expected a precision");
        }
        let ty = self.type_spec()?.name;
        self.expect(";")?;
        Ok(ty)
    }

    fn function(&mut self, ret: String) -> Result<Option<Function>> {
        let line = self.line();
        let name = self.name()?;
        self.expect("(")?;
        let mut params = Vec::new();
        if !(self.text() == "void" && self.tokens.get(self.at + 1).is_some_and(|t| t.text == ")")) {
            while self.text() != ")" {
                let constant = self.eat("const");
                let (copy_in, copy_out) = match self.text() {
                    "out" => (false, true),
                    "inout" => (true, true),
                    _ => (true, false),
                };
                if matches!(self.text(), "in" | "out" | "inout") {
                    self.at += 1;
                }
                if constant && copy_out {
                    return self.error("const out parameter");
                }
                self.precision();
                let ty = self.type_spec()?;
                if ty.fields.is_some() {
                    return self.error("struct definition in a parameter");
                }
                let mut size = self.array_size()?;
                let name = if matches!(self.text(), "," | ")") {
                    String::new()
                } else {
                    self.name()?
                };
                if size.is_none() {
                    size = self.array_size()?;
                }
                params.push(Param {
                    ty: ty.name,
                    name,
                    size,
                    copy_in,
                    copy_out,
                });
                if !self.eat(",") {
                    break;
                }
            }
        } else {
            self.at += 1;
        }
        self.expect(")")?;
        // A prototype: definitions are collected before any body compiles.
        if self.eat(";") {
            return Ok(None);
        }
        let body = self.block()?;
        Ok(Some(Function {
            line,
            ret,
            name,
            params,
            body,
        }))
    }
}

pub fn parse(tokens: Vec<Token>) -> Result<Vec<Item>> {
    let mut p = Parser {
        tokens,
        at: 0,
        depth: 0,
        structs: BTreeSet::new(),
    };
    let mut items = Vec::new();
    while p.peek().kind != Kind::End {
        if p.eat(";") {
            continue;
        }
        if p.text() == "precision" {
            items.push(Item::Precision(p.precision_statement()?));
            continue;
        }
        // A function: an optional precision, a type, a name and `(`.
        let skip = usize::from(matches!(p.text(), "lowp" | "mediump" | "highp"));
        let is_function = p.tokens.get(p.at + skip + 2).is_some_and(|t| t.text == "(")
            && p.tokens
                .get(p.at + skip)
                .is_some_and(|t| p.is_type(&t.text));
        if is_function {
            p.precision();
            let ret = p.type_spec()?.name;
            if let Some(f) = p.function(ret)? {
                items.push(Item::Function(f));
            }
        } else {
            items.push(Item::Global(p.declaration()?));
        }
    }
    Ok(items)
}
