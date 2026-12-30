//! awk: the POSIX language, with the string, time, bit and sorting functions
//! of gawk that scripts use.

use super::math;
use super::system::{environment, exec, exit_code, format_date, now, parse_date};

use super::regex::Regex;
use super::*;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Re(String),
    Name(String),
    /// A name immediately followed by `(`: a user function call.
    Call(String),
    Op(&'static str),
    Newline,
    End,
}

const OPS: [&str; 41] = [
    "**=", "**", "+=", "-=", "*=", "/=", "%=", "^=", "==", "<=", ">=", "!=", "&&", "||", "++",
    "--", ">>", "!~", "{", "}", "(", ")", "[", "]", ";", ",", "+", "-", "*", "/", "%", "^", "!",
    ">", "<", "|", "?", ":", "~", "$", "=",
];

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let s = src.as_bytes();
    let mut tokens: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        match c {
            b' ' | b'\t' | b'\r' => i += 1,
            b'\\' if s.get(i + 1) == Some(&b'\n') => i += 2,
            b'#' => {
                while i < s.len() && s[i] != b'\n' {
                    i += 1;
                }
            }
            b'\n' => {
                tokens.push(Tok::Newline);
                i += 1;
            }
            b'"' => {
                let mut value = Vec::new();
                i += 1;
                loop {
                    match s.get(i) {
                        None | Some(b'\n') => return Err("cadena sin cerrar".into()),
                        Some(b'"') => break,
                        Some(b'\\') => {
                            i += 1;
                            let byte = match s.get(i) {
                                Some(b'n') => b'\n',
                                Some(b't') => b'\t',
                                Some(b'r') => b'\r',
                                Some(b'a') => 7,
                                Some(b'b') => 8,
                                Some(b'v') => 11,
                                Some(b'f') => 12,
                                Some(&d @ b'0'..=b'7') => {
                                    let mut code = u32::from(d - b'0');
                                    while let Some(&d @ b'0'..=b'7') = s.get(i + 1)
                                        && code < 32
                                    {
                                        code = code * 8 + u32::from(d - b'0');
                                        i += 1;
                                    }
                                    code as u8
                                }
                                // `"\."` is a pattern written as text.
                                Some(
                                    &c @ (b'.' | b'+' | b'*' | b'?' | b'[' | b']' | b'(' | b')'
                                    | b'|' | b'^' | b'$' | b'{' | b'}' | b'&'),
                                ) => {
                                    value.push(b'\\');
                                    c
                                }
                                Some(b'\n') => {
                                    i += 1;
                                    continue;
                                }
                                Some(&other) => other,
                                None => return Err("cadena sin cerrar".into()),
                            };
                            value.push(byte);
                        }
                        Some(&b) => value.push(b),
                    }
                    i += 1;
                }
                tokens.push(Tok::Str(text(&value)));
                i += 1;
            }
            // `/` starts a regex unless a value precedes it.
            b'/' if !matches!(
                tokens.last(),
                Some(Tok::Num(_) | Tok::Str(_) | Tok::Name(_) | Tok::Op(")" | "]" | "$"))
            ) =>
            {
                let mut value = Vec::new();
                i += 1;
                loop {
                    match s.get(i) {
                        None | Some(b'\n') => return Err("expresión regular sin cerrar".into()),
                        Some(b'/') => break,
                        Some(b'\\') if s.get(i + 1) == Some(&b'/') => {
                            value.push(b'/');
                            i += 1;
                        }
                        Some(b'\\') if i + 1 < s.len() => {
                            value.extend_from_slice(&s[i..i + 2]);
                            i += 1;
                        }
                        Some(&b) => value.push(b),
                    }
                    i += 1;
                }
                tokens.push(Tok::Re(text(&value)));
                i += 1;
            }
            _ if c.is_ascii_digit()
                || (c == b'.' && s.get(i + 1).is_some_and(u8::is_ascii_digit)) =>
            {
                let (value, used) = number_prefix(&s[i..]);
                tokens.push(Tok::Num(value));
                i += used;
            }
            _ if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while s
                    .get(i)
                    .is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_')
                {
                    i += 1;
                }
                let name = String::from(&src[start..i]);
                tokens.push(if s.get(i) == Some(&b'(') {
                    Tok::Call(name)
                } else {
                    Tok::Name(name)
                });
            }
            _ => {
                let op = OPS
                    .iter()
                    .find(|op| s[i..].starts_with(op.as_bytes()))
                    .ok_or_else(|| format!("carácter no válido: {}", c as char))?;
                tokens.push(Tok::Op(match *op {
                    "**" => "^",
                    "**=" => "^=",
                    op => op,
                }));
                i += op.len();
            }
        }
    }
    tokens.push(Tok::End);
    Ok(tokens)
}

/// The number at the start of `s` and how many bytes it takes.
fn number_prefix(s: &[u8]) -> (f64, usize) {
    let digits = |mut i: usize| {
        while s.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        i
    };
    let sign = usize::from(matches!(s.first(), Some(b'+' | b'-')));
    let mut end = digits(sign);
    let mut any = end > sign;
    if s.get(end) == Some(&b'.') {
        let after = digits(end + 1);
        any |= after > end + 1;
        end = after;
    }
    if !any {
        return (0.0, 0);
    }
    if matches!(s.get(end), Some(b'e' | b'E')) {
        let start = end + 1 + usize::from(matches!(s.get(end + 1), Some(b'+' | b'-')));
        let after = digits(start);
        if after > start {
            end = after;
        }
    }
    (text(&s[..end]).parse().unwrap_or(0.0), end)
}

enum Expr {
    Num(f64),
    Str(String),
    Regex(String),
    Var(String),
    Field(Box<Expr>),
    Index(String, Vec<Expr>),
    Assign(Box<Expr>, &'static str, Box<Expr>),
    Incr(Box<Expr>, f64, bool),
    Unary(&'static str, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    Match(Box<Expr>, Box<Expr>, bool),
    In(Vec<Expr>, String),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    /// Target, and where from: a file, or (`true`) a command.
    Getline(Option<Box<Expr>>, Option<(bool, Box<Expr>)>),
}

enum Stmt {
    Expr(Expr),
    /// The target has its operator: `>`, `>>` or `|`.
    Print(bool, Vec<Expr>, Option<(Expr, &'static str)>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    /// Condition (none is true), body, step; `true` tests after the body.
    Loop(Option<Expr>, Box<Stmt>, Option<Box<Stmt>>, bool),
    ForIn(String, String, Box<Stmt>),
    Block(Vec<Stmt>),
    Delete(String, Vec<Expr>),
    Break,
    Continue,
    Next,
    NextFile,
    Exit(Option<Expr>),
    Return(Option<Expr>),
}

enum Pattern {
    Begin,
    End,
    Always,
    When(Expr),
    Range(Expr, Expr),
}

pub struct Program {
    rules: Vec<(Pattern, Option<Stmt>)>,
    functions: BTreeMap<String, (Vec<String>, Rc<Stmt>)>,
}

struct Parser {
    tokens: Vec<Tok>,
    at: usize,
    /// Inside `print` arguments, where `>` redirects.
    no_gt: bool,
}

type Parsed<T> = Result<T, String>;

/// Binary operator levels, loosest first.
const LEVELS: [&[&str]; 8] = [
    &["||"],
    &["&&"],
    &["in"],
    &["~", "!~"],
    &["<", "<=", ">", ">=", "==", "!="],
    &["cat"],
    &["+", "-"],
    &["*", "/", "%"],
];

impl Parser {
    fn peek(&self) -> &Tok {
        &self.tokens[self.at]
    }
    fn advance(&mut self) -> Tok {
        let t = self.tokens[self.at].clone();
        self.at = (self.at + 1).min(self.tokens.len() - 1);
        t
    }
    fn is(&self, op: &str) -> bool {
        matches!(self.peek(), Tok::Op(o) if *o == op)
    }
    fn eat(&mut self, op: &str) -> bool {
        let yes = self.is(op);
        if yes {
            self.advance();
        }
        yes
    }
    fn need(&mut self, op: &str) -> Parsed<()> {
        if self.eat(op) {
            Ok(())
        } else {
            Err(format!("se esperaba '{op}'"))
        }
    }
    fn newlines(&mut self) {
        while *self.peek() == Tok::Newline {
            self.advance();
        }
    }
    fn terminators(&mut self) {
        while *self.peek() == Tok::Newline || self.is(";") {
            self.advance();
        }
    }
    fn name(&mut self) -> Parsed<String> {
        match self.advance() {
            Tok::Name(n) | Tok::Call(n) => Ok(n),
            _ => Err("se esperaba un nombre".into()),
        }
    }
    fn word(&mut self, word: &str) -> bool {
        let yes = matches!(self.peek(), Tok::Name(n) | Tok::Call(n) if n == word);
        if yes {
            self.advance();
        }
        yes
    }

    fn program(&mut self) -> Parsed<Program> {
        let mut program = Program {
            rules: Vec::new(),
            functions: BTreeMap::new(),
        };
        loop {
            self.terminators();
            if *self.peek() == Tok::End {
                return Ok(program);
            }
            if self.word("function") || self.word("func") {
                let name = self.name()?;
                self.need("(")?;
                let mut params = Vec::new();
                while !self.eat(")") {
                    params.push(self.name()?);
                    self.eat(",");
                }
                self.newlines();
                let body = self.block()?;
                program.functions.insert(name, (params, Rc::new(body)));
                continue;
            }
            let pattern = if self.word("BEGIN") {
                Pattern::Begin
            } else if self.word("END") {
                Pattern::End
            } else if self.is("{") {
                Pattern::Always
            } else {
                let first = self.expr()?;
                if self.eat(",") {
                    self.newlines();
                    Pattern::Range(first, self.expr()?)
                } else {
                    Pattern::When(first)
                }
            };
            let action = if self.is("{") {
                Some(self.block()?)
            } else if matches!(pattern, Pattern::Begin | Pattern::End) {
                return Err("BEGIN y END necesitan una acción".into());
            } else {
                None
            };
            program.rules.push((pattern, action));
        }
    }
    fn block(&mut self) -> Parsed<Stmt> {
        self.need("{")?;
        let mut body = Vec::new();
        loop {
            self.terminators();
            if self.eat("}") {
                return Ok(Stmt::Block(body));
            }
            body.push(self.statement()?);
        }
    }
    fn end_of_statement(&self) -> bool {
        matches!(self.peek(), Tok::Newline | Tok::End) || self.is(";") || self.is("}")
    }
    fn body(&mut self) -> Parsed<Box<Stmt>> {
        self.newlines();
        if self.is(";") {
            return Ok(Box::new(Stmt::Block(Vec::new())));
        }
        Ok(Box::new(self.statement()?))
    }
    fn condition(&mut self) -> Parsed<Expr> {
        self.need("(")?;
        let e = self.expr()?;
        self.need(")")?;
        Ok(e)
    }
    fn statement(&mut self) -> Parsed<Stmt> {
        if self.is("{") {
            return self.block();
        }
        if self.word("if") {
            let condition = self.condition()?;
            let then = self.body()?;
            let save = self.at;
            self.terminators();
            let other = if self.word("else") {
                Some(self.body()?)
            } else {
                self.at = save;
                None
            };
            return Ok(Stmt::If(condition, then, other));
        }
        if self.word("while") {
            let condition = self.condition()?;
            return Ok(Stmt::Loop(Some(condition), self.body()?, None, false));
        }
        if self.word("do") {
            let body = self.body()?;
            self.terminators();
            if !self.word("while") {
                return Err("falta while".into());
            }
            return Ok(Stmt::Loop(Some(self.condition()?), body, None, true));
        }
        if self.word("for") {
            self.need("(")?;
            // `for (name in array)`
            if let (Tok::Name(k), Some(Tok::Name(word))) =
                (self.peek().clone(), self.tokens.get(self.at + 1))
                && word == "in"
                && matches!(self.tokens.get(self.at + 3), Some(Tok::Op(")")))
            {
                self.at += 2;
                let array = self.name()?;
                self.need(")")?;
                return Ok(Stmt::ForIn(k, array, self.body()?));
            }
            let init = if self.is(";") {
                None
            } else {
                Some(self.simple()?)
            };
            self.need(";")?;
            self.newlines();
            let condition = if self.is(";") {
                None
            } else {
                Some(self.expr()?)
            };
            self.need(";")?;
            self.newlines();
            let step = if self.is(")") {
                None
            } else {
                Some(Box::new(self.simple()?))
            };
            self.need(")")?;
            let looped = Stmt::Loop(condition, self.body()?, step, false);
            return Ok(match init {
                Some(init) => Stmt::Block(vec![init, looped]),
                None => looped,
            });
        }
        if self.word("break") {
            return Ok(Stmt::Break);
        }
        if self.word("continue") {
            return Ok(Stmt::Continue);
        }
        if self.word("next") {
            return Ok(Stmt::Next);
        }
        if self.word("nextfile") {
            return Ok(Stmt::NextFile);
        }
        let exit = self.word("exit");
        if exit || self.word("return") {
            let value = if self.end_of_statement() {
                None
            } else {
                Some(self.expr()?)
            };
            return Ok(if exit {
                Stmt::Exit(value)
            } else {
                Stmt::Return(value)
            });
        }
        self.simple()
    }
    fn simple(&mut self) -> Parsed<Stmt> {
        if self.word("delete") {
            let array = self.name()?;
            let mut keys = Vec::new();
            if self.eat("[") {
                keys = self.list("]")?;
            }
            return Ok(Stmt::Delete(array, keys));
        }
        let formatted = self.word("printf");
        if formatted || self.word("print") {
            let parens = self.is("(");
            let save = self.at;
            let mut args = Vec::new();
            // `print(a, b) > f` uses the parentheses for the list.
            if parens {
                self.advance();
                let list = self.list(")");
                match list {
                    Ok(list)
                        if self.end_of_statement()
                            || self.is(">")
                            || self.is(">>")
                            || self.is("|") =>
                    {
                        args = list;
                    }
                    _ => self.at = save,
                }
            }
            if args.is_empty() {
                self.no_gt = true;
                while !self.end_of_statement() && !self.is(">") && !self.is(">>") && !self.is("|") {
                    args.push(self.expr()?);
                    if !self.eat(",") {
                        break;
                    }
                    self.newlines();
                }
                self.no_gt = false;
            }
            let mut target = None;
            for how in [">", ">>", "|"] {
                if self.eat(how) {
                    target = Some((self.expr()?, how));
                    break;
                }
            }
            if formatted && args.is_empty() {
                return Err("printf necesita un formato".into());
            }
            return Ok(Stmt::Print(formatted, args, target));
        }
        Ok(Stmt::Expr(self.expr()?))
    }
    /// Comma-separated expressions up to `close`.
    fn list(&mut self, close: &str) -> Parsed<Vec<Expr>> {
        let outer = core::mem::replace(&mut self.no_gt, false);
        let mut items = Vec::new();
        self.newlines();
        while !self.eat(close) {
            items.push(self.expr()?);
            if !self.eat(",") {
                self.need(close)?;
                break;
            }
            self.newlines();
        }
        self.no_gt = outer;
        Ok(items)
    }
    fn expr(&mut self) -> Parsed<Expr> {
        let left = self.ternary()?;
        let op = match self.peek() {
            Tok::Op(o @ ("=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=")) => *o,
            _ => return Ok(left),
        };
        if !matches!(left, Expr::Var(_) | Expr::Field(_) | Expr::Index(..)) {
            return Err("asignación a algo que no es una variable".into());
        }
        self.advance();
        Ok(Expr::Assign(Box::new(left), op, Box::new(self.expr()?)))
    }
    fn ternary(&mut self) -> Parsed<Expr> {
        let condition = self.binary(0)?;
        if !self.eat("?") {
            return Ok(condition);
        }
        self.newlines();
        let yes = self.expr()?;
        self.need(":")?;
        self.newlines();
        let no = self.expr()?;
        Ok(Expr::Cond(Box::new(condition), Box::new(yes), Box::new(no)))
    }
    fn starts_value(&self) -> bool {
        match self.peek() {
            Tok::Num(_) | Tok::Str(_) | Tok::Call(_) => true,
            Tok::Name(n) => n != "in",
            Tok::Op(o) => matches!(*o, "(" | "$" | "!" | "++" | "--"),
            _ => false,
        }
    }
    fn binary(&mut self, level: usize) -> Parsed<Expr> {
        let Some(ops) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut left = self.binary(level + 1)?;
        loop {
            // `command | getline`
            if ops[0] == "<"
                && self.is("|")
                && matches!(self.tokens.get(self.at + 1), Some(Tok::Name(n)) if n == "getline")
            {
                self.at += 2;
                let target = self.getline_target()?;
                left = Expr::Getline(target, Some((true, Box::new(left))));
                continue;
            }
            let op = match self.peek() {
                Tok::Name(n) if n == "in" && ops[0] == "in" => "in",
                Tok::Op(o) if ops.contains(o) && !(self.no_gt && *o == ">") => *o,
                _ if ops[0] == "cat" && self.starts_value() => "cat",
                _ => return Ok(left),
            };
            if op != "cat" {
                self.advance();
            }
            if op == "||" || op == "&&" {
                self.newlines();
            }
            if op == "in" {
                left = Expr::In(vec![left], self.name()?);
                continue;
            }
            let right = Box::new(self.binary(level + 1)?);
            left = match op {
                "~" | "!~" => Expr::Match(Box::new(left), right, op == "!~"),
                _ => Expr::Binary(op, Box::new(left), right),
            };
        }
    }
    fn unary(&mut self) -> Parsed<Expr> {
        for op in ["!", "-", "+"] {
            if self.eat(op) {
                return Ok(Expr::Unary(op, Box::new(self.unary()?)));
            }
        }
        let base = self.postfix()?;
        if self.eat("^") {
            let exponent = self.unary()?;
            return Ok(Expr::Binary("^", Box::new(base), Box::new(exponent)));
        }
        Ok(base)
    }
    fn postfix(&mut self) -> Parsed<Expr> {
        for (op, step) in [("++", 1.0), ("--", -1.0)] {
            if self.eat(op) {
                return Ok(Expr::Incr(Box::new(self.postfix()?), step, false));
            }
        }
        let value = self.primary()?;
        if matches!(value, Expr::Var(_) | Expr::Field(_) | Expr::Index(..)) {
            for (op, step) in [("++", 1.0), ("--", -1.0)] {
                if self.eat(op) {
                    return Ok(Expr::Incr(Box::new(value), step, true));
                }
            }
        }
        Ok(value)
    }
    fn getline_target(&mut self) -> Parsed<Option<Box<Expr>>> {
        let var = matches!(self.peek(), Tok::Name(n) if n != "in") || self.is("$");
        Ok(if var {
            Some(Box::new(self.primary()?))
        } else {
            None
        })
    }
    fn primary(&mut self) -> Parsed<Expr> {
        Ok(match self.advance() {
            Tok::Num(n) => Expr::Num(n),
            Tok::Str(s) => Expr::Str(s),
            Tok::Re(r) => Expr::Regex(r),
            Tok::Op("$") => Expr::Field(Box::new(self.primary()?)),
            Tok::Op("(") => {
                let mut items = self.list(")")?;
                if items.len() > 1 && self.word("in") {
                    Expr::In(items, self.name()?)
                } else if items.len() == 1 {
                    items.pop().ok_or("expresión vacía")?
                } else {
                    return Err("paréntesis no válidos".into());
                }
            }
            Tok::Name(n) if n == "getline" => {
                let target = self.getline_target()?;
                let source = if self.eat("<") {
                    Some((false, Box::new(self.primary()?)))
                } else {
                    None
                };
                Expr::Getline(target, source)
            }
            Tok::Name(n) if n == "length" => Expr::Call(n, Vec::new()),
            Tok::Name(n) => {
                if self.eat("[") {
                    Expr::Index(n, self.list("]")?)
                } else {
                    Expr::Var(n)
                }
            }
            Tok::Call(n) => {
                self.need("(")?;
                Expr::Call(n, self.list(")")?)
            }
            t => return Err(format!("error de sintaxis cerca de {t:?}")),
        })
    }
}

pub fn parse(source: &str) -> Result<Program, String> {
    Parser {
        tokens: lex(source)?,
        at: 0,
        no_gt: false,
    }
    .program()
}

#[derive(Clone, Default)]
enum Value {
    #[default]
    Unset,
    Num(f64),
    Str(String),
    /// Input text: compares as a number when it looks like one.
    Input(String),
}

/// `%g` with `precision` significant digits.
pub fn general(n: f64, precision: usize) -> String {
    if !n.is_finite() {
        return format!("{n}").to_ascii_lowercase();
    }
    let precision = precision.max(1);
    let sci = format!("{n:.*e}", precision - 1);
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trim = |s: &str| {
        if s.contains('.') {
            String::from(s.trim_end_matches('0').trim_end_matches('.'))
        } else {
            String::from(s)
        }
    };
    if exponent < -4 || exponent >= precision as i32 {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trim(mantissa), exponent.unsigned_abs())
    } else {
        trim(&format!(
            "{n:.*}",
            (precision as i32 - 1 - exponent) as usize
        ))
    }
}

fn number_text(n: f64) -> String {
    if n % 1.0 == 0.0 && n.abs() < 9.0e15 {
        (n as i64).to_string()
    } else {
        general(n, 6)
    }
}

impl Value {
    fn num(&self) -> f64 {
        match self {
            Value::Unset => 0.0,
            Value::Num(n) => *n,
            Value::Str(s) | Value::Input(s) => number_prefix(s.trim_start().as_bytes()).0,
        }
    }
    fn text(&self) -> String {
        match self {
            Value::Unset => String::new(),
            Value::Num(n) => number_text(*n),
            Value::Str(s) | Value::Input(s) => s.clone(),
        }
    }
    fn looks_numeric(&self) -> bool {
        match self {
            Value::Unset | Value::Num(_) => true,
            Value::Str(_) => false,
            Value::Input(s) => {
                let s = s.trim();
                !s.is_empty() && number_prefix(s.as_bytes()).1 == s.len()
            }
        }
    }
    fn truth(&self) -> bool {
        match self {
            Value::Unset => false,
            Value::Num(n) => *n != 0.0,
            v @ Value::Input(s) if v.looks_numeric() => v.num() != 0.0 && !s.is_empty(),
            Value::Str(s) | Value::Input(s) => !s.is_empty(),
        }
    }
}

enum Signal {
    Break,
    Continue,
    Next,
    NextFile,
    Exit,
    Return(Value),
    Error(String),
}

type Eval = Result<Value, Signal>;
type Flow = Result<(), Signal>;

fn error<T>(message: impl Into<String>) -> Result<T, Signal> {
    Err(Signal::Error(message.into()))
}

#[derive(Clone)]
struct Local {
    value: Value,
    array: Option<usize>,
}

/// Where records come from.
pub trait Records {
    fn next_record(&mut self, awk: &mut State) -> Option<String>;
    /// `nextfile`
    fn skip_file(&mut self) {}
}

/// How `RS` parts the input.
#[derive(Clone, PartialEq)]
enum Separator {
    Byte(u8),
    /// Empty `RS`: records end at blank lines.
    Paragraph,
    Regex(String),
}

impl State {
    fn separator(&self) -> Separator {
        match self.globals.get("RS").map(Value::text) {
            None => Separator::Byte(b'\n'),
            Some(s) if s.is_empty() => Separator::Paragraph,
            Some(s) if s.len() == 1 => Separator::Byte(s.as_bytes()[0]),
            Some(s) => Separator::Regex(s),
        }
    }
}

/// An open input, with what a regex separator has read ahead.
struct Source {
    input: Input,
    ahead: Vec<u8>,
}

impl Source {
    fn new(input: Input) -> Source {
        Source {
            input,
            ahead: Vec::new(),
        }
    }
    fn next(&mut self, separator: &Separator) -> Option<String> {
        let mut line = Vec::new();
        match separator {
            _ if !self.ahead.is_empty() && !matches!(separator, Separator::Regex(_)) => {
                // `RS` changed from a regex: finish what was read ahead.
                Some(text(&core::mem::take(&mut self.ahead)))
            }
            Separator::Byte(byte) => {
                let found = self.input.until(*byte, &mut line);
                found.then(|| text(&line))
            }
            Separator::Paragraph => {
                let mut record = Vec::new();
                while self.input.line(&mut line) || !self.input.peek().is_empty() {
                    if line.is_empty() {
                        if record.is_empty() {
                            continue;
                        }
                        break;
                    }
                    if !record.is_empty() {
                        record.push(b'\n');
                    }
                    record.extend_from_slice(&line);
                }
                (!record.is_empty()).then(|| text(&record))
            }
            Separator::Regex(pattern) => {
                let regex = Regex::new(pattern.as_bytes(), true, false)?;
                let mut ended = false;
                loop {
                    let found = regex.find(&self.ahead, 0).and_then(|c| c[0]);
                    // A match at the end could grow with more input.
                    if let Some((from, to)) = found
                        && to > from
                        && (to < self.ahead.len() || ended)
                    {
                        let record = text(&self.ahead[..from]);
                        self.ahead.drain(..to);
                        return Some(record);
                    }
                    if ended {
                        let rest = core::mem::take(&mut self.ahead);
                        return (!rest.is_empty()).then(|| text(&rest));
                    }
                    match self.input.chunk() {
                        Some(chunk) => self.ahead.extend_from_slice(chunk),
                        None => ended = true,
                    }
                }
            }
        }
    }
}

/// Starts `sh -c command` with `fd` of the pipe on our side.
fn start(command: &str, reads: bool) -> Result<(usize, isize), i64> {
    let (read, write) = sys::pipe2(O_CLOEXEC)?;
    let (ours, theirs) = if reads { (read, write) } else { (write, read) };
    match sys::fork()? {
        0 => {
            let _ = sys::dup2(theirs, usize::from(reads));
            sys::exit_group(exec("awk", &["sh", "-c", command], &environment()))
        }
        pid => {
            let _ = sys::close(theirs);
            Ok((ours, pid))
        }
    }
}

/// Waits for `pid` and gives its exit status.
fn finish(pid: isize) -> i32 {
    loop {
        match sys::waitpid(pid, 0) {
            Ok((_, status)) => return exit_code(status),
            Err(sys::EINTR) => {}
            Err(_) => return -1,
        }
    }
}

/// Keys as people expect them: numbers in order, then the rest.
fn ordered(array: &BTreeMap<String, Value>) -> Vec<String> {
    let mut keys: Vec<(Option<i64>, &String)> = array.keys().map(|k| (k.parse().ok(), k)).collect();
    keys.sort_by_key(|(n, k)| (n.is_none(), *n, *k));
    keys.into_iter().map(|(_, k)| k.clone()).collect()
}

#[derive(Default)]
pub struct State {
    globals: BTreeMap<String, Value>,
    global_arrays: BTreeMap<String, usize>,
    arrays: Vec<BTreeMap<String, Value>>,
    record: String,
    fields: Vec<String>,
}

impl State {
    pub fn set(&mut self, name: &str, value: &str) {
        self.globals.insert(name.into(), Value::Input(value.into()));
    }
    fn get(&self, name: &str) -> Value {
        self.globals.get(name).cloned().unwrap_or_default()
    }
    fn bump(&mut self, name: &str) {
        let n = self.get(name).num() + 1.0;
        self.globals.insert(name.into(), Value::Num(n));
    }
}

struct Awk<'a> {
    program: &'a Program,
    state: State,
    frames: Vec<BTreeMap<String, Local>>,
    regexes: BTreeMap<String, Rc<Regex>>,
    records: &'a mut dyn Records,
    sink: &'a mut dyn FnMut(&[u8]) -> Result<(), i64>,
    out: Vec<u8>,
    files: BTreeMap<String, usize>,
    /// Commands of `print |`: descriptor and process.
    pipes: BTreeMap<String, (usize, isize)>,
    /// Sources of `getline <file` and `command | getline`.
    inputs: BTreeMap<String, (Source, Option<isize>)>,
    seed: u64,
    old_seed: f64,
    status: i32,
}

impl Awk<'_> {
    fn regex(&mut self, pattern: &str) -> Result<Rc<Regex>, Signal> {
        if let Some(r) = self.regexes.get(pattern) {
            return Ok(r.clone());
        }
        let Some(re) = Regex::new(pattern.as_bytes(), true, false) else {
            return error(format!("expresión regular no válida: {pattern}"));
        };
        let re = Rc::new(re);
        if self.regexes.len() < 256 {
            self.regexes.insert(pattern.into(), re.clone());
        }
        Ok(re)
    }
    /// A literal regex stays a pattern; anything else is evaluated.
    fn pattern(&mut self, e: &Expr) -> Result<Rc<Regex>, Signal> {
        match e {
            Expr::Regex(r) => self.regex(r),
            _ => {
                let s = self.eval(e)?.text();
                self.regex(&s)
            }
        }
    }
    fn split(&mut self, text_: &str, separator: &str) -> Result<Vec<String>, Signal> {
        if text_.is_empty() {
            return Ok(Vec::new());
        }
        if separator == " " {
            return Ok(text_.split_ascii_whitespace().map(String::from).collect());
        }
        if separator.is_empty() {
            return Ok(text_.chars().map(String::from).collect());
        }
        if separator.len() == 1 {
            return Ok(text_.split(separator).map(String::from).collect());
        }
        let re = self.regex(separator)?;
        let bytes = text_.as_bytes();
        let (mut parts, mut start, mut at) = (Vec::new(), 0, 0);
        while at < bytes.len() {
            match re.find(bytes, at).and_then(|c| c[0]) {
                Some((s, e)) if e > s => {
                    parts.push(text(&bytes[start..s]));
                    (start, at) = (e, e);
                }
                Some((s, _)) => at = s + 1,
                None => break,
            }
        }
        parts.push(text(&bytes[start..]));
        Ok(parts)
    }
    fn set_record(&mut self, record: String) -> Flow {
        let separator = self
            .state
            .globals
            .get("FS")
            .map_or_else(|| " ".into(), Value::text);
        // Between blank-line records a newline parts fields too.
        let separator = if separator != " " && self.state.separator() == Separator::Paragraph {
            match separator.as_str() {
                one if one.len() == 1 => format!("[\n{one}]"),
                many => format!("({many})|\n"),
            }
        } else {
            separator
        };
        self.state.fields = self.split(&record, &separator)?;
        self.state.record = record;
        let count = self.state.fields.len();
        self.state
            .globals
            .insert("NF".into(), Value::Num(count as f64));
        Ok(())
    }
    fn rebuild(&mut self) {
        let separator = self
            .state
            .globals
            .get("OFS")
            .map_or_else(|| " ".into(), Value::text);
        self.state.record = self.state.fields.join(&separator);
        let count = self.state.fields.len();
        self.state
            .globals
            .insert("NF".into(), Value::Num(count as f64));
    }
    fn array(&mut self, name: &str) -> usize {
        let new = self.state.arrays.len();
        if let Some(local) = self.frames.last_mut().and_then(|f| f.get_mut(name)) {
            if let Some(id) = local.array {
                return id;
            }
            local.array = Some(new);
        } else if let Some(&id) = self.state.global_arrays.get(name) {
            return id;
        } else {
            self.state.global_arrays.insert(name.into(), new);
        }
        self.state.arrays.push(BTreeMap::new());
        new
    }
    fn key(&mut self, parts: &[Expr]) -> Result<String, Signal> {
        let mut keys = Vec::new();
        for p in parts {
            keys.push(self.eval(p)?.text());
        }
        if keys.len() == 1 {
            return Ok(keys.remove(0));
        }
        let separator = self.state.globals.get("SUBSEP");
        Ok(keys.join(&separator.map_or_else(|| "\x1c".into(), Value::text)))
    }
    fn variable(&self, name: &str) -> Value {
        match self.frames.last().and_then(|f| f.get(name)) {
            Some(local) => local.value.clone(),
            None => self.state.get(name),
        }
    }
    /// An assignable place with its subscripts already evaluated.
    fn place(&mut self, e: &Expr) -> Result<Place, Signal> {
        Ok(match e {
            Expr::Var(n) => Place::Var(n.clone()),
            Expr::Field(index) => {
                let n = self.eval(index)?.num();
                if !(0.0..=100_000.0).contains(&n) {
                    return error("número de campo no válido");
                }
                Place::Field(n as usize)
            }
            Expr::Index(name, parts) => {
                let key = self.key(parts)?;
                Place::Element(self.array(name), key)
            }
            _ => return error("no se puede asignar"),
        })
    }
    fn load(&mut self, place: &Place) -> Value {
        match place {
            Place::Var(n) => self.variable(n),
            Place::Field(0) => Value::Input(self.state.record.clone()),
            Place::Field(n) => match self.state.fields.get(n - 1) {
                Some(f) => Value::Input(f.clone()),
                None => Value::Unset,
            },
            Place::Element(a, k) => self.state.arrays[*a].entry(k.clone()).or_default().clone(),
        }
    }
    fn store(&mut self, place: &Place, value: Value) -> Flow {
        match place {
            Place::Var(n) => {
                if let Some(local) = self.frames.last_mut().and_then(|f| f.get_mut(n)) {
                    local.value = value;
                } else {
                    if n == "NF" {
                        let count = value.num().clamp(0.0, 100_000.0) as usize;
                        self.state.fields.resize(count, String::new());
                        self.rebuild();
                    }
                    self.state.globals.insert(n.clone(), value);
                }
            }
            Place::Field(0) => self.set_record(value.text())?,
            Place::Field(n) => {
                if *n > self.state.fields.len() {
                    self.state.fields.resize(*n, String::new());
                }
                self.state.fields[n - 1] = value.text();
                self.rebuild();
            }
            Place::Element(a, k) => {
                self.state.arrays[*a].insert(k.clone(), value);
            }
        }
        Ok(())
    }
    fn arithmetic(op: &str, a: f64, b: f64) -> Result<f64, Signal> {
        Ok(match op {
            "+" => a + b,
            "-" => a - b,
            "*" => a * b,
            "/" | "%" if b == 0.0 => return error("división por cero"),
            "/" => a / b,
            "%" => a % b,
            _ => math::pow(a, b),
        })
    }
    fn eval(&mut self, e: &Expr) -> Eval {
        Ok(match e {
            Expr::Num(n) => Value::Num(*n),
            Expr::Str(s) => Value::Str(s.clone()),
            Expr::Regex(r) => {
                let re = self.regex(r)?;
                truth(re.find(self.state.record.as_bytes(), 0).is_some())
            }
            Expr::Var(_) | Expr::Field(_) | Expr::Index(..) => {
                let place = self.place(e)?;
                self.load(&place)
            }
            Expr::Assign(target, op, source) => {
                let value = self.eval(source)?;
                let place = self.place(target)?;
                let value = if *op == "=" {
                    value
                } else {
                    let old = self.load(&place).num();
                    Value::Num(Self::arithmetic(&op[..1], old, value.num())?)
                };
                self.store(&place, value.clone())?;
                value
            }
            Expr::Incr(target, step, post) => {
                let place = self.place(target)?;
                let old = self.load(&place).num();
                self.store(&place, Value::Num(old + step))?;
                Value::Num(if *post { old } else { old + step })
            }
            Expr::Unary(op, x) => {
                let v = self.eval(x)?;
                match *op {
                    "!" => truth(!v.truth()),
                    "-" => Value::Num(-v.num()),
                    _ => Value::Num(v.num()),
                }
            }
            Expr::Binary(op, x, y) => {
                let left = self.eval(x)?;
                match *op {
                    "&&" => return Ok(truth(left.truth() && self.eval(y)?.truth())),
                    "||" => return Ok(truth(left.truth() || self.eval(y)?.truth())),
                    _ => {}
                }
                let right = self.eval(y)?;
                match *op {
                    "cat" => Value::Str(left.text() + &right.text()),
                    "+" | "-" | "*" | "/" | "%" | "^" => {
                        Value::Num(Self::arithmetic(op, left.num(), right.num())?)
                    }
                    _ => {
                        let order = if left.looks_numeric() && right.looks_numeric() {
                            left.num().total_cmp(&right.num())
                        } else {
                            left.text().cmp(&right.text())
                        };
                        truth(match *op {
                            "==" => order.is_eq(),
                            "!=" => order.is_ne(),
                            "<" => order.is_lt(),
                            "<=" => order.is_le(),
                            ">" => order.is_gt(),
                            _ => order.is_ge(),
                        })
                    }
                }
            }
            Expr::Match(x, y, negate) => {
                let s = self.eval(x)?.text();
                let re = self.pattern(y)?;
                truth(re.find(s.as_bytes(), 0).is_some() != *negate)
            }
            Expr::In(parts, array) => {
                let key = self.key(parts)?;
                let id = self.array(array);
                truth(self.state.arrays[id].contains_key(&key))
            }
            Expr::Cond(c, yes, no) => {
                if self.eval(c)?.truth() {
                    self.eval(yes)?
                } else {
                    self.eval(no)?
                }
            }
            Expr::Getline(target, source) => {
                let separator = self.state.separator();
                let record = match source {
                    None => {
                        let record = self.records.next_record(&mut self.state);
                        if record.is_some() {
                            self.state.bump("NR");
                            self.state.bump("FNR");
                        }
                        record
                    }
                    Some((command, from)) => {
                        let name = self.eval(from)?.text();
                        if !self.inputs.contains_key(&name) {
                            let opened = if *command {
                                self.flush()?;
                                start(&name, true).map(|(fd, pid)| (Input::from_fd(fd), Some(pid)))
                            } else {
                                Input::open(&name).map(|input| (input, None))
                            };
                            let Ok((input, pid)) = opened else {
                                return Ok(Value::Num(-1.0));
                            };
                            self.inputs.insert(name.clone(), (Source::new(input), pid));
                        }
                        let record = self
                            .inputs
                            .get_mut(&name)
                            .and_then(|(source, _)| source.next(&separator));
                        if record.is_some() && *command {
                            self.state.bump("NR");
                        }
                        record
                    }
                };
                let Some(record) = record else {
                    return Ok(Value::Num(0.0));
                };
                match target {
                    Some(t) => {
                        let place = self.place(t)?;
                        self.store(&place, Value::Input(record))?;
                    }
                    None => self.set_record(record)?,
                }
                Value::Num(1.0)
            }
            Expr::Call(name, args) => self.call(name, args)?,
        })
    }
    fn call(&mut self, name: &str, args: &[Expr]) -> Eval {
        let program = self.program;
        if let Some((params, body)) = program.functions.get(name) {
            if self.frames.len() >= 100 {
                return error("demasiada recursión");
            }
            if args.len() > params.len() {
                return error(format!("{name}: sobran argumentos"));
            }
            let mut frame = BTreeMap::new();
            for (i, param) in params.iter().enumerate() {
                let local = match args.get(i) {
                    // A bare name that is not a scalar is passed as an array.
                    Some(Expr::Var(v)) if matches!(self.variable(v), Value::Unset) => Local {
                        value: Value::Unset,
                        array: Some(self.array(v)),
                    },
                    Some(arg) => Local {
                        value: self.eval(arg)?,
                        array: None,
                    },
                    None => Local {
                        value: Value::Unset,
                        array: None,
                    },
                };
                frame.insert(param.clone(), local);
            }
            self.frames.push(frame);
            let result = self.run(body);
            self.frames.pop();
            return match result {
                Ok(()) => Ok(Value::Unset),
                Err(Signal::Return(v)) => Ok(v),
                Err(other) => Err(other),
            };
        }
        let arity = |n: core::ops::RangeInclusive<usize>| {
            if n.contains(&args.len()) {
                Ok(())
            } else {
                error(format!("{name}: número de argumentos no válido"))
            }
        };
        Ok(match name {
            "length" => {
                arity(0..=1)?;
                let n = match args.first() {
                    Some(Expr::Var(v))
                        if self.state.global_arrays.contains_key(v)
                            || self
                                .frames
                                .last()
                                .is_some_and(|f| f.get(v).is_some_and(|l| l.array.is_some())) =>
                    {
                        let id = self.array(v);
                        self.state.arrays[id].len()
                    }
                    Some(x) => self.eval(x)?.text().chars().count(),
                    None => self.state.record.chars().count(),
                };
                Value::Num(n as f64)
            }
            "substr" => {
                arity(2..=3)?;
                let s = self.eval(&args[0])?.text();
                let start = self.eval(&args[1])?.num() as i64;
                let length = match args.get(2) {
                    Some(x) => self.eval(x)?.num() as i64,
                    None => i64::MAX,
                };
                let end = start.saturating_add(length.max(0));
                let from = start.max(1);
                let take = end.saturating_sub(from).max(0) as usize;
                Value::Str(s.chars().skip(from as usize - 1).take(take).collect())
            }
            "index" => {
                arity(2..=2)?;
                let s = self.eval(&args[0])?.text();
                let part = self.eval(&args[1])?.text();
                let at = s.find(&part).map_or(0, |i| s[..i].chars().count() + 1);
                Value::Num(at as f64)
            }
            "split" => {
                arity(2..=3)?;
                let s = self.eval(&args[0])?.text();
                let Expr::Var(array) = &args[1] else {
                    return error("split necesita un array");
                };
                let separator = match args.get(2) {
                    Some(Expr::Regex(r)) => r.clone(),
                    Some(x) => self.eval(x)?.text(),
                    None => self
                        .state
                        .globals
                        .get("FS")
                        .map_or_else(|| " ".into(), Value::text),
                };
                let parts = self.split(&s, &separator)?;
                let count = parts.len();
                let id = self.array(array);
                self.state.arrays[id] = parts
                    .into_iter()
                    .enumerate()
                    .map(|(i, p)| ((i + 1).to_string(), Value::Input(p)))
                    .collect();
                Value::Num(count as f64)
            }
            "sub" | "gsub" => {
                arity(2..=3)?;
                let re = self.pattern(&args[0])?;
                let replacement = self.eval(&args[1])?.text();
                let place = match args.get(2) {
                    Some(x) => self.place(x)?,
                    None => Place::Field(0),
                };
                let old = self.load(&place).text();
                let (new, count) =
                    replace(&re, old.as_bytes(), replacement.as_bytes(), name == "gsub");
                if count > 0 {
                    self.store(&place, Value::Str(text(&new)))?;
                }
                Value::Num(count as f64)
            }
            "match" => {
                arity(2..=2)?;
                let s = self.eval(&args[0])?.text();
                let re = self.pattern(&args[1])?;
                let found = re.find(s.as_bytes(), 0).and_then(|c| c[0]);
                let chars = |end: usize| text(&s.as_bytes()[..end]).chars().count();
                let (start, length) = match found {
                    Some((from, to)) => (chars(from) + 1, (chars(to) - chars(from)) as f64),
                    None => (0, -1.0),
                };
                self.state
                    .globals
                    .insert("RSTART".into(), Value::Num(start as f64));
                self.state
                    .globals
                    .insert("RLENGTH".into(), Value::Num(length));
                Value::Num(start as f64)
            }
            "sprintf" => {
                arity(1..=64)?;
                let values = self.values(args)?;
                Value::Str(self.format(&values)?)
            }
            "toupper" | "tolower" => {
                arity(1..=1)?;
                let s = self.eval(&args[0])?.text();
                Value::Str(if name == "toupper" {
                    s.to_uppercase()
                } else {
                    s.to_lowercase()
                })
            }
            "int" => {
                arity(1..=1)?;
                let n = self.eval(&args[0])?.num();
                Value::Num(n - n % 1.0)
            }
            "close" => {
                arity(1..=2)?;
                let name = self.eval(&args[0])?.text();
                Value::Num(f64::from(self.close(&name)))
            }
            "fflush" => {
                arity(0..=1)?;
                self.flush()?;
                Value::Num(0.0)
            }
            "system" => {
                arity(1..=1)?;
                let command = self.eval(&args[0])?.text();
                self.flush()?;
                let pid = match sys::fork() {
                    Ok(0) => sys::exit_group(exec("awk", &["sh", "-c", &command], &environment())),
                    Ok(pid) => pid,
                    Err(e) => return error(format!("system: {}", sys::strerror(e))),
                };
                Value::Num(f64::from(finish(pid)))
            }
            "sin" | "cos" | "exp" | "log" | "sqrt" => {
                arity(1..=1)?;
                let x = self.eval(&args[0])?.num();
                Value::Num(match name {
                    "sin" => math::sin_cos(x).0,
                    "cos" => math::sin_cos(x).1,
                    "exp" => math::exp(x),
                    "log" => math::ln(x),
                    _ => math::sqrt(x),
                })
            }
            "atan2" => {
                arity(2..=2)?;
                let y = self.eval(&args[0])?.num();
                Value::Num(math::atan2(y, self.eval(&args[1])?.num()))
            }
            "rand" => {
                arity(0..=0)?;
                self.seed ^= self.seed << 13;
                self.seed ^= self.seed >> 7;
                self.seed ^= self.seed << 17;
                Value::Num((self.seed >> 11) as f64 / (1u64 << 53) as f64)
            }
            "srand" => {
                arity(0..=1)?;
                let seed = match args.first() {
                    Some(x) => self.eval(x)?.num(),
                    None => now() as f64,
                };
                self.seed = (seed.to_bits() ^ 0x9e37_79b9_7f4a_7c15)
                    .wrapping_mul(0x2545_f491_4f6c_dd1d)
                    | 1;
                Value::Num(core::mem::replace(&mut self.old_seed, seed))
            }
            "systime" => {
                arity(0..=0)?;
                Value::Num(now() as f64)
            }
            "strftime" => {
                arity(0..=3)?;
                let values = self.values(args)?;
                let format = values
                    .first()
                    .map_or_else(|| "%a %b %e %H:%M:%S UTC %Y".into(), Value::text);
                let when = values.get(1).map_or_else(now, |v| v.num() as i64);
                Value::Str(format_date(when, &format))
            }
            "mktime" => {
                arity(1..=1)?;
                let s = self.eval(&args[0])?.text();
                let p: Vec<i64> = s
                    .split_whitespace()
                    .filter_map(|w| w.parse().ok())
                    .collect();
                let when = match p[..] {
                    [y, mo, d, h, m, s, ..] => {
                        parse_date(&format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}"))
                    }
                    _ => None,
                };
                Value::Num(when.unwrap_or(-1) as f64)
            }
            "strtonum" => {
                arity(1..=1)?;
                let value = self.eval(&args[0])?;
                let s = value.text();
                let s = s.trim();
                let n = if let Some(hex) = s.strip_prefix("0x").or(s.strip_prefix("0X")) {
                    let end = hex
                        .find(|c: char| !c.is_ascii_hexdigit())
                        .unwrap_or(hex.len());
                    i64::from_str_radix(&hex[..end], 16).unwrap_or(0) as f64
                } else if s.len() > 1 && s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
                {
                    i64::from_str_radix(s, 8).unwrap_or(0) as f64
                } else {
                    value.num()
                };
                Value::Num(n)
            }
            "and" | "or" | "xor" | "lshift" | "rshift" => {
                arity(2..=2)?;
                let x = self.eval(&args[0])?.num() as u64;
                let y = self.eval(&args[1])?.num() as u64;
                Value::Num(match name {
                    "and" => x & y,
                    "or" => x | y,
                    "xor" => x ^ y,
                    "lshift" => x.checked_shl(y as u32).unwrap_or(0),
                    _ => x.checked_shr(y as u32).unwrap_or(0),
                } as f64)
            }
            "compl" => {
                arity(1..=1)?;
                Value::Num((!(self.eval(&args[0])?.num() as u64) & ((1 << 53) - 1)) as f64)
            }
            "gensub" => {
                arity(3..=4)?;
                let re = self.pattern(&args[0])?;
                let to = self.eval(&args[1])?.text();
                let how = self.eval(&args[2])?;
                let s = match args.get(3) {
                    Some(x) => self.eval(x)?.text(),
                    None => self.state.record.clone(),
                };
                let which = if how.text().starts_with(['g', 'G']) {
                    0
                } else {
                    how.num().max(1.0) as usize
                };
                Value::Str(gensub(&re, s.as_bytes(), to.as_bytes(), which))
            }
            "asort" | "asorti" => {
                arity(1..=2)?;
                let Expr::Var(source) = &args[0] else {
                    return error(format!("{name} necesita un array"));
                };
                let from = self.array(source);
                let to = match args.get(1) {
                    Some(Expr::Var(target)) => self.array(target),
                    _ => from,
                };
                let mut values: Vec<Value> = if name == "asort" {
                    self.state.arrays[from].values().cloned().collect()
                } else {
                    let keys = self.state.arrays[from].keys();
                    keys.map(|k| Value::Str(k.clone())).collect()
                };
                values.sort_by(|a, b| match (a.looks_numeric(), b.looks_numeric()) {
                    (true, true) => a.num().total_cmp(&b.num()),
                    (true, false) => core::cmp::Ordering::Less,
                    (false, true) => core::cmp::Ordering::Greater,
                    _ => a.text().cmp(&b.text()),
                });
                let count = values.len();
                self.state.arrays[to] = (1..=count).map(|i| i.to_string()).zip(values).collect();
                Value::Num(count as f64)
            }
            _ => return error(format!("función desconocida: {name}")),
        })
    }
    /// Closes a file or command; its status, or -1 when it was not open.
    fn close(&mut self, name: &str) -> i32 {
        if let Some(fd) = self.files.remove(name) {
            return if fd <= 2 || sys::close(fd).is_ok() {
                0
            } else {
                -1
            };
        }
        if let Some((fd, pid)) = self.pipes.remove(name) {
            let _ = sys::close(fd);
            return finish(pid);
        }
        match self.inputs.remove(name) {
            Some((source, pid)) => {
                drop(source);
                pid.map_or(0, finish)
            }
            None => -1,
        }
    }
    fn values(&mut self, args: &[Expr]) -> Result<Vec<Value>, Signal> {
        args.iter().map(|a| self.eval(a)).collect()
    }
    fn format(&mut self, values: &[Value]) -> Result<String, Signal> {
        let format = values.first().map(Value::text).unwrap_or_default();
        let mut rest = values.iter().skip(1);
        let mut out = String::new();
        let mut chars = format.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            if chars.peek() == Some(&'%') {
                chars.next();
                out.push('%');
                continue;
            }
            let (mut left, mut zero, mut plus) = (false, false, "");
            let mut alternate = false;
            while let Some(&f @ ('-' | '0' | '+' | ' ' | '#')) = chars.peek() {
                left |= f == '-';
                zero |= f == '0';
                match f {
                    '+' => plus = "+",
                    ' ' if plus.is_empty() => plus = " ",
                    '#' => alternate = true,
                    _ => {}
                }
                chars.next();
            }
            let mut size = |chars: &mut core::iter::Peekable<core::str::Chars>| {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    let n = rest.next().map_or(0.0, Value::num);
                    return (n.abs().min(4096.0) as usize, n < 0.0);
                }
                let mut n = 0;
                while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
                    n = (n * 10 + d as usize).min(4096);
                    chars.next();
                }
                (n, false)
            };
            let (width, negative) = size(&mut chars);
            left |= negative;
            let precision = if chars.peek() == Some(&'.') {
                chars.next();
                Some(size(&mut chars).0.min(512))
            } else {
                None
            };
            let Some(kind) = chars.next() else {
                return error("formato incompleto");
            };
            let value = rest.next().cloned().unwrap_or_default();
            let n = value.num();
            let mut piece = match kind {
                's' => value
                    .text()
                    .chars()
                    .take(precision.unwrap_or(usize::MAX))
                    .collect(),
                'c' => match &value {
                    Value::Num(n) => char::from_u32(*n as u32)
                        .map(String::from)
                        .unwrap_or_default(),
                    v => v.text().chars().take(1).collect(),
                },
                'd' | 'i' if n.abs() < 9.0e18 => (n as i64).to_string(),
                'd' | 'i' => format!("{:.0}", n - n % 1.0),
                'u' => (n as i64 as u64).to_string(),
                'x' => format!("{}{:x}", if alternate { "0x" } else { "" }, n as i64),
                'X' => format!("{:X}", n as i64),
                'o' => format!("{:o}", n as i64),
                'f' | 'F' => format!("{n:.*}", precision.unwrap_or(6)),
                'e' | 'E' => {
                    let s = format!("{n:.*e}", precision.unwrap_or(6));
                    let (m, x) = s.split_once('e').unwrap_or((&s, "0"));
                    let x: i32 = x.parse().unwrap_or(0);
                    format!(
                        "{m}e{}{:02}",
                        if x < 0 { '-' } else { '+' },
                        x.unsigned_abs()
                    )
                }
                'g' | 'G' => general(n, precision.unwrap_or(6)),
                other => return error(format!("formato no admitido: %{other}")),
            };
            if matches!(kind, 'E' | 'G') {
                piece = piece.to_uppercase();
            }
            if matches!(kind, 'd' | 'i' | 'u' | 'x' | 'X' | 'o')
                && let Some(precision) = precision
            {
                let sign = usize::from(piece.starts_with('-'));
                let short = precision.saturating_sub(piece.len() - sign);
                piece.insert_str(sign, &"0".repeat(short));
            }
            if matches!(kind, 'd' | 'i' | 'f' | 'F' | 'e' | 'E' | 'g' | 'G') && n >= 0.0 {
                piece.insert_str(0, plus);
            }
            let pad = width.saturating_sub(piece.chars().count());
            if left {
                out.push_str(&piece);
                out.extend(core::iter::repeat_n(' ', pad));
            } else if zero && !matches!(kind, 's' | 'c') {
                let sign = usize::from(piece.starts_with(['-', '+', ' ']));
                out.push_str(&piece[..sign]);
                out.extend(core::iter::repeat_n('0', pad));
                out.push_str(&piece[sign..]);
            } else {
                out.extend(core::iter::repeat_n(' ', pad));
                out.push_str(&piece);
            }
        }
        Ok(out)
    }
    fn flush(&mut self) -> Flow {
        let result = (self.sink)(&self.out);
        self.out.clear();
        result.or_else(|e| error(format!("stdout: {}", sys::strerror(e))))
    }
    fn print(
        &mut self,
        formatted: bool,
        args: &[Expr],
        target: &Option<(Expr, &'static str)>,
    ) -> Flow {
        let values = self.values(args)?;
        let line = if formatted {
            self.format(&values)?
        } else {
            // `OFMT` shows the numbers that are not whole.
            let format = self.state.globals.get("OFMT").map(Value::text);
            let mut parts: Vec<String> = Vec::new();
            for value in &values {
                parts.push(match (value, &format) {
                    (Value::Num(n), Some(format)) if n % 1.0 != 0.0 => {
                        self.format(&[Value::Str(format.clone()), value.clone()])?
                    }
                    _ => value.text(),
                });
            }
            let separator = |name, default: &str| {
                self.state
                    .globals
                    .get(name)
                    .map_or_else(|| default.into(), Value::text)
            };
            let mut line = if values.is_empty() {
                self.state.record.clone()
            } else {
                parts.join(&separator("OFS", " "))
            };
            line.push_str(&separator("ORS", "\n"));
            line
        };
        let Some((file, how)) = target else {
            self.out.extend_from_slice(line.as_bytes());
            if self.out.len() >= 8192 {
                self.flush()?;
            }
            return Ok(());
        };
        let name = self.eval(file)?.text();
        if *how == "|" {
            let fd = match self.pipes.get(&name) {
                Some((fd, _)) => *fd,
                None => {
                    self.flush()?;
                    let pipe = start(&name, false)
                        .or_else(|e| error(format!("{name}: {}", sys::strerror(e))))?;
                    self.pipes.insert(name.clone(), pipe);
                    pipe.0
                }
            };
            // A command that stops reading, such as `head`, is not an error.
            return match sys::write_all(fd, line.as_bytes()) {
                Ok(()) | Err(sys::EPIPE) => Ok(()),
                Err(e) => error(format!("{name}: {}", sys::strerror(e))),
            };
        }
        let fd = match self.files.get(&name) {
            Some(&fd) => fd,
            None => {
                let opened = match name.as_str() {
                    "/dev/stderr" => Ok(2),
                    "/dev/stdout" => Ok(1),
                    path => {
                        let how = if *how == ">>" { sys::O_APPEND } else { O_TRUNC };
                        sys::openat(AT_FDCWD, path, O_WRONLY | O_CREAT | how, 0o666)
                    }
                };
                match opened {
                    Ok(fd) => {
                        self.files.insert(name.clone(), fd);
                        fd
                    }
                    Err(e) => return error(format!("{name}: {}", sys::strerror(e))),
                }
            }
        };
        if fd <= 2 {
            self.flush()?;
        }
        sys::write_all(fd, line.as_bytes())
            .or_else(|e| error(format!("{name}: {}", sys::strerror(e))))
    }
    fn run(&mut self, s: &Stmt) -> Flow {
        match s {
            Stmt::Expr(e) => {
                self.eval(e)?;
            }
            Stmt::Print(formatted, args, target) => self.print(*formatted, args, target)?,
            Stmt::If(c, then, other) => {
                if self.eval(c)?.truth() {
                    self.run(then)?;
                } else if let Some(other) = other {
                    self.run(other)?;
                }
            }
            Stmt::Loop(condition, body, step, body_first) => {
                let mut first = *body_first;
                loop {
                    if !first
                        && let Some(c) = condition
                        && !self.eval(c)?.truth()
                    {
                        break;
                    }
                    first = false;
                    match self.run(body) {
                        Ok(()) | Err(Signal::Continue) => {}
                        Err(Signal::Break) => break,
                        Err(other) => return Err(other),
                    }
                    if let Some(step) = step {
                        self.run(step)?;
                    }
                }
            }
            Stmt::ForIn(name, array, body) => {
                let id = self.array(array);
                let keys = ordered(&self.state.arrays[id]);
                for key in keys {
                    self.store(&Place::Var(name.clone()), Value::Input(key))?;
                    match self.run(body) {
                        Ok(()) | Err(Signal::Continue) => {}
                        Err(Signal::Break) => break,
                        Err(other) => return Err(other),
                    }
                }
            }
            Stmt::Block(body) => {
                for s in body {
                    self.run(s)?;
                }
            }
            Stmt::Delete(array, parts) => {
                let id = self.array(array);
                if parts.is_empty() {
                    self.state.arrays[id].clear();
                } else {
                    let key = self.key(parts)?;
                    self.state.arrays[id].remove(&key);
                }
            }
            Stmt::Break => return Err(Signal::Break),
            Stmt::Continue => return Err(Signal::Continue),
            Stmt::Next => return Err(Signal::Next),
            Stmt::NextFile => return Err(Signal::NextFile),
            Stmt::Exit(code) => {
                if let Some(code) = code {
                    self.status = self.eval(code)?.num() as i32;
                }
                return Err(Signal::Exit);
            }
            Stmt::Return(value) => {
                let value = match value {
                    Some(e) => self.eval(e)?,
                    None => Value::Unset,
                };
                return Err(Signal::Return(value));
            }
        }
        Ok(())
    }
    /// BEGIN, then every record, then END.
    fn execute(&mut self) -> Flow {
        let program = self.program;
        let mut active = vec![false; program.rules.len()];
        let special = |awk: &mut Self, end: bool| -> Flow {
            for (pattern, action) in &program.rules {
                let wanted = match pattern {
                    Pattern::Begin => !end,
                    Pattern::End => end,
                    _ => false,
                };
                if wanted && let Some(action) = action {
                    awk.run(action)?;
                }
            }
            Ok(())
        };
        let mut main = |awk: &mut Self| -> Flow {
            special(awk, false)?;
            // A program with only BEGIN reads nothing.
            if program.rules.iter().all(|r| matches!(r.0, Pattern::Begin)) {
                return Ok(());
            }
            while let Some(record) = awk.records.next_record(&mut awk.state) {
                awk.state.bump("NR");
                awk.state.bump("FNR");
                awk.set_record(record)?;
                for (i, (pattern, action)) in program.rules.iter().enumerate() {
                    let selected = match pattern {
                        Pattern::Begin | Pattern::End => false,
                        Pattern::Always => true,
                        Pattern::When(e) => awk.eval(e)?.truth(),
                        Pattern::Range(from, to) => {
                            let inside = active[i] || awk.eval(from)?.truth();
                            if inside {
                                active[i] = !awk.eval(to)?.truth();
                            }
                            inside
                        }
                    };
                    if !selected {
                        continue;
                    }
                    let result = match action {
                        Some(action) => awk.run(action),
                        None => awk.print(false, &[], &None),
                    };
                    match result {
                        Err(Signal::Next) => break,
                        Err(Signal::NextFile) => {
                            awk.records.skip_file();
                            break;
                        }
                        other => other?,
                    }
                }
            }
            Ok(())
        };
        match main(self) {
            Ok(()) | Err(Signal::Exit) => {}
            Err(e) => return Err(e),
        }
        match special(self, true) {
            Err(Signal::Exit) => Ok(()),
            other => other,
        }
    }
}

enum Place {
    Var(String),
    Field(usize),
    Element(usize, String),
}

fn truth(yes: bool) -> Value {
    Value::Num(if yes { 1.0 } else { 0.0 })
}

/// `sub`/`gsub`: `&` is the match, `\&` a literal ampersand.
fn replace(re: &Regex, s: &[u8], to: &[u8], global: bool) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let (mut copied, mut at, mut count, mut previous) = (0, 0, 0, None);
    while at <= s.len() {
        let Some((from, end)) = re.find(s, at).and_then(|c| c[0]) else {
            break;
        };
        if !(from == end && previous == Some(from)) {
            out.extend_from_slice(&s[copied..from]);
            let mut i = 0;
            while i < to.len() {
                match to[i] {
                    b'&' => out.extend_from_slice(&s[from..end]),
                    b'\\' if to.get(i + 1) == Some(&b'&') => {
                        out.push(b'&');
                        i += 1;
                    }
                    c => out.push(c),
                }
                i += 1;
            }
            (copied, previous) = (end, Some(end));
            count += 1;
            if !global {
                break;
            }
        }
        at = if end > from { end } else { end + 1 };
    }
    out.extend_from_slice(&s[copied..]);
    (out, count)
}

/// `gensub`: replaces match number `which` (0 is all); `\\1` is a group.
fn gensub(re: &Regex, s: &[u8], to: &[u8], which: usize) -> String {
    let mut out = Vec::new();
    let (mut copied, mut at, mut count) = (0, 0, 0);
    while at <= s.len() {
        let Some(caps) = re.find(s, at) else { break };
        let Some((from, end)) = caps[0] else { break };
        count += 1;
        if which == 0 || which == count {
            out.extend_from_slice(&s[copied..from]);
            let mut i = 0;
            while i < to.len() {
                match (to[i], to.get(i + 1)) {
                    (b'\\', Some(d @ b'0'..=b'9')) => {
                        if let Some((a, b)) = caps[usize::from(d - b'0')] {
                            out.extend_from_slice(&s[a..b]);
                        }
                        i += 1;
                    }
                    (b'\\', Some(&c)) => {
                        out.push(c);
                        i += 1;
                    }
                    (b'&', _) => out.extend_from_slice(&s[from..end]),
                    (c, _) => out.push(c),
                }
                i += 1;
            }
            copied = end;
            if which != 0 {
                break;
            }
        }
        at = if end > from { end } else { end + 1 };
    }
    out.extend_from_slice(&s[copied..]);
    text(&out)
}

/// Runs a parsed program; returns the exit status or a message.
pub fn execute(
    program: &Program,
    state: State,
    records: &mut dyn Records,
    sink: &mut dyn FnMut(&[u8]) -> Result<(), i64>,
) -> Result<i32, String> {
    let mut awk = Awk {
        program,
        state,
        frames: Vec::new(),
        regexes: BTreeMap::new(),
        records,
        sink,
        out: Vec::new(),
        files: BTreeMap::new(),
        pipes: BTreeMap::new(),
        inputs: BTreeMap::new(),
        seed: 0x2545_f491_4f6c_dd1d,
        old_seed: 0.0,
        status: 0,
    };
    let result = awk.execute().and_then(|()| awk.flush());
    let failure = match result {
        Ok(()) => None,
        Err(Signal::Error(m)) => Some(m),
        Err(_) => Some("break, continue, next o return fuera de sitio".into()),
    };
    if failure.is_some() {
        let _ = awk.flush();
    }
    let open: Vec<String> = awk
        .files
        .keys()
        .chain(awk.inputs.keys())
        .chain(awk.pipes.keys())
        .cloned()
        .collect();
    for name in open {
        awk.close(&name);
    }
    failure.map_or(Ok(awk.status), Err)
}

/// File operands, with `name=value` assignments applied in order.
struct Operands<'a> {
    cmd: &'a str,
    list: Vec<&'a str>,
    at: usize,
    current: Option<Source>,
    used_input: bool,
    failed: bool,
}

fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
    valid.then_some((name, value))
}

impl Records for Operands<'_> {
    fn skip_file(&mut self) {
        self.current = None;
    }
    fn next_record(&mut self, state: &mut State) -> Option<String> {
        let separator = state.separator();
        loop {
            if let Some(source) = &mut self.current {
                if let Some(record) = source.next(&separator) {
                    return Some(record);
                }
                if source.input.error != 0 {
                    fail(self.cmd, "lectura", source.input.error);
                    self.failed = true;
                }
                self.current = None;
            }
            let path = match self.list.get(self.at) {
                Some(&word) => {
                    self.at += 1;
                    if let Some((name, value)) = assignment(word) {
                        state.set(name, value);
                        continue;
                    }
                    word
                }
                None if !self.used_input => "-",
                None => return None,
            };
            self.used_input = true;
            match Input::open(path) {
                Ok(input) => {
                    self.current = Some(Source::new(input));
                    state.set("FILENAME", path);
                    state.globals.insert("FNR".into(), Value::Num(0.0));
                }
                Err(e) => {
                    fail(self.cmd, path, e);
                    self.failed = true;
                }
            }
        }
    }
}

pub fn awk(a: &[&str]) -> i32 {
    let o = match Opts::parse(a, "+F:v:f:") {
        Ok(o) => o,
        Err(code) => return code,
    };
    let mut files = o.args.clone();
    let source = if o.has(b'f') {
        let mut source = String::new();
        for path in o.all(b'f') {
            match read_all(path) {
                Ok(data) => source += &text(&data),
                Err(e) => return fail(a[0], path, e).max(2),
            }
            source.push('\n');
        }
        source
    } else if files.is_empty() {
        warn(a[0], "falta el programa");
        return 2;
    } else {
        String::from(files.remove(0))
    };
    let program = match parse(&source) {
        Ok(p) => p,
        Err(m) => {
            warn(a[0], &m);
            return 2;
        }
    };
    let mut state = State::default();
    if let Some(separator) = o.get(b'F') {
        state.set("FS", if separator == "\\t" { "\t" } else { separator });
    }
    for word in o.all(b'v') {
        let Some((name, value)) = assignment(word) else {
            warn(a[0], &format!("-v no válido: {word}"));
            return 2;
        };
        let mut plain = Vec::new();
        crate::sh::unescape(value, &mut plain);
        state.set(name, &text(&plain));
    }
    let environ = environment()
        .iter()
        .filter_map(|entry| entry.split_once('='))
        .map(|(name, value)| (String::from(name), Value::Input(value.into())))
        .collect();
    let argv: BTreeMap<String, Value> = core::iter::once("awk")
        .chain(files.iter().copied())
        .enumerate()
        .map(|(i, word)| (i.to_string(), Value::Input(word.into())))
        .collect();
    state
        .globals
        .insert("ARGC".into(), Value::Num(argv.len() as f64));
    state.set("SUBSEP", "\x1c");
    state.global_arrays.insert("ENVIRON".into(), 0);
    state.global_arrays.insert("ARGV".into(), 1);
    state.arrays = vec![environ, argv];
    // Assignments alone as operands still mean standard input.
    let used_input = files.iter().any(|w| assignment(w).is_none());
    let mut records = Operands {
        cmd: a[0],
        list: files,
        at: 0,
        current: None,
        used_input,
        failed: false,
    };
    let result = execute(&program, state, &mut records, &mut |data| {
        sys::write_all(1, data)
    });
    match result {
        Ok(status) if records.failed && status == 0 => 2,
        Ok(status) => status,
        Err(m) => {
            warn(a[0], &m);
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lines(Vec<&'static str>);
    impl Records for Lines {
        fn next_record(&mut self, _: &mut State) -> Option<String> {
            (!self.0.is_empty()).then(|| self.0.remove(0).into())
        }
    }

    #[test]
    fn programs() {
        for (source, want) in [
            ("{ print $2, $1 }", "1 a\n2 b\n3 a\n"),
            (
                "{ s[$1] += $2 } END { for (k in s) printf \"%s=%d;\", k, s[k] }",
                "a=4;b=2;",
            ),
            ("NR == 2, NR == 2", "b 2\n"),
            ("/^a/ { n++ } END { print n+0, NR }", "2 3\n"),
            ("$2 > 1 { $1 = toupper($1); print }", "B 2\nA 3\n"),
            (
                "function f(n) { return n < 2 ? 1 : n * f(n - 1) } BEGIN { print f(5), 2^10, 7/2 }",
                "120 1024 3.5\n",
            ),
            (
                "BEGIN { n = split(\"x:y:z\", p, \":\"); s = \"aaa\"; gsub(/a/, \"<&>\", s); \
                 printf(\"%d %s %s|%-3s|%05.1f\\n\", n, p[3], substr(s, 1, 3), \"q\", 2.25) }",
                "3 z <a>|q  |002.2\n",
            ),
            (
                "BEGIN { for (i = 0; i < 5; i++) { if (i == 3) break; printf i } exit; } END { print \".\" }",
                "012.\n",
            ),
            (
                "{ if (match($0, /[0-9]+/)) t = t substr($0, RSTART, RLENGTH) } END { print t }",
                "123\n",
            ),
        ] {
            let program = parse(source).unwrap();
            let mut records = Lines(vec!["a 1", "b 2", "a 3"]);
            let mut got = Vec::new();
            execute(&program, State::default(), &mut records, &mut |d| {
                got.extend_from_slice(d);
                Ok(())
            })
            .unwrap();
            assert_eq!(text(&got), want, "{source}");
        }
        assert!(parse("BEGIN { print (").is_err());
    }
}
