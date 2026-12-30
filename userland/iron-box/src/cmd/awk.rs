//! An awk subset: patterns and ranges, fields, variables, arrays, functions,
//! `print`/`printf` (also to files) and the common string functions.
// Not here: pipes, `getline` from files or commands, `RS`, and math beyond `int`.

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

const OPS: [&str; 39] = [
    "+=", "-=", "*=", "/=", "%=", "^=", "==", "<=", ">=", "!=", "&&", "||", "++", "--", ">>", "!~",
    "{", "}", "(", ")", "[", "]", ";", ",", "+", "-", "*", "/", "%", "^", "!", ">", "<", "|", "?",
    ":", "~", "$", "=",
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
                            value.push(match s.get(i) {
                                Some(b'n') => b'\n',
                                Some(b't') => b'\t',
                                Some(b'r') => b'\r',
                                Some(&other) => other,
                                None => return Err("cadena sin cerrar".into()),
                            });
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
                tokens.push(Tok::Op(op));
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
    Getline(Option<Box<Expr>>),
}

enum Stmt {
    Expr(Expr),
    Print(bool, Vec<Expr>, Option<(Expr, bool)>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    /// Condition (none is true), body, step; `true` tests after the body.
    Loop(Option<Expr>, Box<Stmt>, Option<Box<Stmt>>, bool),
    ForIn(String, String, Box<Stmt>),
    Block(Vec<Stmt>),
    Delete(String, Vec<Expr>),
    Break,
    Continue,
    Next,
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
            if self.word("function") {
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
                    Ok(list) if self.end_of_statement() || self.is(">") || self.is(">>") => {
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
            if self.is("|") {
                return Err("las tuberías no están admitidas".into());
            }
            let append = self.is(">>");
            let target = if self.eat(">") || self.eat(">>") {
                Some((self.expr()?, append))
            } else {
                None
            };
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
                if self.is("<") {
                    return Err("getline desde archivo no admitido".into());
                }
                let var = matches!(self.peek(), Tok::Name(_)) || self.is("$");
                Expr::Getline(if var {
                    Some(Box::new(self.primary()?))
                } else {
                    None
                })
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
        Ok(keys.join("\x1c"))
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
            _ => {
                if b % 1.0 != 0.0 || b.abs() > 1024.0 {
                    return error("^ solo admite exponentes enteros pequeños");
                }
                let mut result = 1.0;
                for _ in 0..b.abs() as u32 {
                    result *= a;
                }
                if b < 0.0 { 1.0 / result } else { result }
            }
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
            Expr::Getline(target) => {
                let Some(record) = self.records.next_record(&mut self.state) else {
                    return Ok(Value::Num(0.0));
                };
                self.state.bump("NR");
                self.state.bump("FNR");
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
                arity(1..=1)?;
                let file = self.eval(&args[0])?.text();
                match self.files.remove(&file) {
                    Some(fd) => Value::Num(if sys::close(fd).is_ok() { 0.0 } else { -1.0 }),
                    None => Value::Num(-1.0),
                }
            }
            _ => return error(format!("función desconocida: {name}")),
        })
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
            let (mut left, mut zero, mut plus) = (false, false, false);
            while let Some(&f @ ('-' | '0' | '+')) = chars.peek() {
                left |= f == '-';
                zero |= f == '0';
                plus |= f == '+';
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
                'd' | 'i' => (n as i64).to_string(),
                'x' => format!("{:x}", n as i64),
                'X' => format!("{:X}", n as i64),
                'o' => format!("{:o}", n as i64),
                'f' => format!("{n:.*}", precision.unwrap_or(6)),
                'e' => {
                    let s = format!("{n:.*e}", precision.unwrap_or(6));
                    let (m, x) = s.split_once('e').unwrap_or((&s, "0"));
                    let x: i32 = x.parse().unwrap_or(0);
                    format!(
                        "{m}e{}{:02}",
                        if x < 0 { '-' } else { '+' },
                        x.unsigned_abs()
                    )
                }
                'g' => general(n, precision.unwrap_or(6)),
                other => return error(format!("formato no admitido: %{other}")),
            };
            if plus && matches!(kind, 'd' | 'i' | 'f' | 'e' | 'g') && n >= 0.0 {
                piece.insert(0, '+');
            }
            let pad = width.saturating_sub(piece.chars().count());
            if left {
                out.push_str(&piece);
                out.extend(core::iter::repeat_n(' ', pad));
            } else if zero && !matches!(kind, 's' | 'c') {
                let sign = usize::from(piece.starts_with(['-', '+']));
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
    fn print(&mut self, formatted: bool, args: &[Expr], target: &Option<(Expr, bool)>) -> Flow {
        let values = self.values(args)?;
        let line = if formatted {
            self.format(&values)?
        } else {
            let separator = |name, default: &str| {
                self.state
                    .globals
                    .get(name)
                    .map_or_else(|| default.into(), Value::text)
            };
            let mut line = if values.is_empty() {
                self.state.record.clone()
            } else {
                let parts: Vec<String> = values.iter().map(Value::text).collect();
                parts.join(&separator("OFS", " "))
            };
            line.push_str(&separator("ORS", "\n"));
            line
        };
        let Some((file, append)) = target else {
            self.out.extend_from_slice(line.as_bytes());
            if self.out.len() >= 8192 {
                self.flush()?;
            }
            return Ok(());
        };
        let name = self.eval(file)?.text();
        let fd = match self.files.get(&name) {
            Some(&fd) => fd,
            None => {
                let opened = match name.as_str() {
                    "/dev/stderr" => Ok(2),
                    "/dev/stdout" => Ok(1),
                    path => {
                        let how = if *append { sys::O_APPEND } else { O_TRUNC };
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
                let keys: Vec<String> = self.state.arrays[id].keys().cloned().collect();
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
    for (_, fd) in core::mem::take(&mut awk.files) {
        if fd > 2 {
            let _ = sys::close(fd);
        }
    }
    failure.map_or(Ok(awk.status), Err)
}

/// File operands, with `name=value` assignments applied in order.
struct Operands<'a> {
    cmd: &'a str,
    list: Vec<&'a str>,
    at: usize,
    current: Option<Input>,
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
    fn next_record(&mut self, state: &mut State) -> Option<String> {
        let mut line = Vec::new();
        loop {
            if let Some(input) = &mut self.current {
                if input.line(&mut line) {
                    return Some(text(&line));
                }
                if input.error != 0 {
                    fail(self.cmd, "lectura", input.error);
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
                    self.current = Some(input);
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
    let source = if let Some(path) = o.get(b'f') {
        match read_all(path) {
            Ok(data) => text(&data),
            Err(e) => return fail(a[0], path, e),
        }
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
        state.set(name, value);
    }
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
