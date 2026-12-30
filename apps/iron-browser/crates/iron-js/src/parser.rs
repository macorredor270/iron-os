//! Recursive-descent parser: tokens in, [`crate::ast::Program`] out.
//!
//! Expressions use precedence climbing; statements are plain recursive
//! descent. The parser owns the token vector produced by the lexer, which is
//! what makes arrow functions cheap to detect: try to read `( … ) =>`, and if
//! the arrow is not there, rewind and parse a parenthesised expression.
//!
//! Automatic semicolon insertion is applied where ECMAScript applies it: a
//! line terminator before the next token ends a statement, and the restricted
//! productions (`return`, `throw`, `break`, `continue`, postfix `++`/`--` and
//! the `=>` of an arrow) refuse to take an argument or continue across a line
//! break.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use crate::JsError;
use crate::ast::*;
use crate::lexer::{Keyword, Punct, Token, TokenKind};

/// Parse a whole script.
pub fn parse(src: &str) -> Result<Program, JsError> {
    parse_from(src, crate::stack_floor(crate::MAX_NEST_BYTES))
}

/// [`parse`], for source met while a script runs: `stack` is its floor.
pub(crate) fn parse_from(src: &str, stack: usize) -> Result<Program, JsError> {
    let mut parser = Parser::new(src)?;
    parser.stack = stack;
    parser.shed = Some(usize::MAX);
    parser.directive(0);
    let program = parser.parse_program()?;
    if !parser.private_uses.is_empty() {
        return Err(parser.error("this private name is not declared"));
    }
    Ok(program)
}

/// The function written at `span` of `source`, which parsed once already as
/// part of the whole script.
pub(crate) fn parse_lazy(
    source: &Rc<str>,
    span: Range<usize>,
    strict: bool,
    stack: usize,
) -> Result<Function, JsError> {
    // The lexer stops where the function does; spans stay those of `source`.
    let mut parser = Parser::over(source.clone(), span.start..span.end)?;
    parser.stack = stack;
    parser.strict = strict;
    parser.shed = Some(span.start);
    // The first time around told whether `import.meta` may be here.
    parser.is_module = true;
    let is_async = parser.at_ident("async");
    if is_async {
        parser.bump();
    }
    parser.parse_function_expr(is_async)
}

#[derive(Default)]
struct Interned(BTreeSet<Rc<str>>);

impl Interned {
    fn of(&mut self, name: &str) -> Rc<str> {
        if let Some(found) = self.0.get(name) {
            return found.clone();
        }
        let new: Rc<str> = Rc::from(name);
        self.0.insert(new.clone());
        new
    }
}

/// Shorter functions are compiled with the code around them.
const LAZY_BYTES: usize = 200;

/// Direct `eval` code: the class around it may declare its private names and
/// allow its `super(…)`.
/// What the code around a direct `eval` lets its source say.
#[derive(Clone, Copy, Default)]
pub(crate) struct EvalContext {
    /// The running script's stack floor; 0 means the default.
    pub stack: usize,
    pub strict: bool,
    pub new_target: bool,
    pub super_property: bool,
    pub super_call: bool,
    pub field: bool,
}

pub(crate) fn parse_eval(
    src: &str,
    context: EvalContext,
    declared: &dyn Fn(&str) -> bool,
) -> Result<Program, JsError> {
    let mut parser = Parser::new(src)?;
    parser.strict = context.strict;
    parser.new_target = context.new_target;
    parser.super_property = context.super_property;
    parser.super_call = context.super_call;
    parser.field_value = context.field;
    if context.stack != 0 {
        parser.stack = context.stack;
    }
    parser.directive(0);
    let program = parser.parse_program()?;
    if !parser.private_uses.iter().all(|name| declared(name)) {
        return Err(parser.error("this private name is not declared"));
    }
    Ok(program)
}

pub struct Parser {
    source: Rc<str>,
    tokens: Vec<Token>,
    pos: usize,
    /// Functions `lazy_names` has read: their tokens and the names in them.
    scanned: Vec<(usize, usize, Rc<[Rc<str>]>)>,
    /// Set for scripts: a function that can wait loses its body once parsed,
    /// except the one starting at this byte.
    shed: Option<usize>,
    /// One copy of each of those names.
    interned: Interned,
    /// Where the stack was at the start, and how long a chain has grown.
    stack: usize,
    links: usize,
    /// Where each direct `eval(` is.
    evals: Vec<usize>,
    /// Each `(` token and its `)`, in the order the `(` come.
    parens: Vec<(usize, usize)>,
    /// Set while parsing the init of a `for` head, where `in` is not an
    /// operator but the separator of `for-in`.
    no_in: bool,
    /// Inside a function body, where `return` is allowed.
    returns: bool,
    /// Inside a class static block, where `await` is not to be had.
    static_block: bool,
    /// Inside a field initialiser, where `arguments` is an early error.
    field_value: bool,
    /// Private names used and not yet found declared by a class around.
    private_uses: Vec<String>,
    /// The private names of each class around the current token.
    private_scopes: Vec<BTreeSet<String>>,
    /// Where an assignment expression last began with `yield`.
    yield_at: usize,
    /// Whether `super(…)` is allowed: in a derived constructor and its arrows.
    super_call: bool,
    /// Whether `super.x` and `new.target` are allowed here.
    super_property: bool,
    new_target: bool,
    /// Set by any `await`. A module that has one is evaluated as asynchronous.
    // shortcut: an `await` inside a function counts too, which only lets later
    // siblings not queue behind that module; track function depth if it matters.
    saw_await: bool,
    /// Functions and classes parsed so far.
    functions: usize,
    /// Loops around the current position.
    loops: usize,
    /// What `break` and `continue` may name here: each enclosing loop
    /// (`None`, true), `switch` (`None`, false) and label (is it a loop's).
    targets: Vec<(Option<String>, bool)>,
    /// The first token of the class or object member being parsed.
    member: usize,
    /// Where `yield` is a keyword: in a generator, or in strict code.
    generator: bool,
    strict: bool,
    /// Parsing an ES module (allows `import.meta`).
    is_module: bool,
    /// True right after `parse_primary` finished a parenthesized `(expr)`.
    last_was_paren: bool,
    /// True right after an array/object literal ended with a comma after `...rest`.
    rest_trailing_comma: bool,
    /// Whether `await` is an operator or a name here.
    awaiting: Await,
}

#[derive(Clone, Copy, PartialEq)]
enum Await {
    /// The top of a script, where both are accepted.
    TopLevel,
    Name,
    Keyword,
}

impl Parser {
    pub fn new(src: &str) -> Result<Parser, JsError> {
        Parser::over(Rc::from(src), 0..src.len())
    }

    /// A parser for the bytes `span` of `source`; it is shared, not copied.
    fn over(source: Rc<str>, span: Range<usize>) -> Result<Parser, JsError> {
        let upto = &source[..span.end];
        let tokens = crate::lexer::Lexer::starting_at(upto, span.start).tokenize_all()?;
        let (mut parens, mut open) = (Vec::new(), Vec::new());
        for (i, token) in tokens.iter().enumerate() {
            match token.kind {
                TokenKind::Punct(Punct::LParen) => {
                    open.push(parens.len());
                    parens.push((i, i));
                }
                TokenKind::Punct(Punct::RParen) => {
                    if let Some(pair) = open.pop() {
                        parens[pair].1 = i;
                    }
                }
                _ => {}
            }
        }
        let mut parser = Parser {
            stack: crate::stack_floor(crate::MAX_NEST_BYTES),
            links: 0,
            evals: Vec::new(),
            parens,
            source,
            tokens,
            pos: 0,
            scanned: Vec::new(),
            shed: None,
            interned: Interned::default(),
            no_in: false,
            returns: false,
            static_block: false,
            field_value: false,
            private_uses: Vec::new(),
            private_scopes: Vec::new(),
            yield_at: usize::MAX,
            super_call: false,
            super_property: false,
            new_target: false,
            saw_await: false,
            functions: 0,
            loops: 0,
            targets: Vec::new(),
            member: 0,
            generator: false,
            strict: false,
            is_module: false,
            last_was_paren: false,
            rest_trailing_comma: false,
            awaiting: Await::TopLevel,
        };
        parser.directive(0);
        Ok(parser)
    }

    /// Scans a directive prologue starting at `self.pos + at`; an unescaped
    /// `"use strict"` / `'use strict'` statement makes what follows strict.
    fn directive(&mut self, at: usize) {
        let mut i = at;
        loop {
            let tok = self.at(i);
            let TokenKind::Str(_) = tok.kind else {
                break;
            };
            let next = self.at(i + 1);
            let semi = matches!(next.kind, TokenKind::Punct(Punct::Semicolon));
            let ends = semi
                || next.is_eof()
                || matches!(next.kind, TokenKind::Punct(Punct::RBrace))
                || next.nl_before;
            if !ends {
                break;
            }
            let raw = &self.source[tok.span.start as usize..tok.span.end as usize];
            if raw == "\"use strict\"" || raw == "'use strict'" {
                self.strict = true;
                return;
            }
            i += if semi { 2 } else { 1 };
        }
    }

    /// Turns a `yield` or `await` that has just become current into a name
    /// where the context makes it one, and back where it does not.
    fn classify(&mut self) {
        let Some(token) = self.tokens.get(self.pos) else {
            return;
        };
        let keyword = match &token.kind {
            TokenKind::Keyword(k @ (Keyword::Yield | Keyword::Await)) => *k,
            TokenKind::Ident(name) if name == "yield" => Keyword::Yield,
            TokenKind::Ident(name) if name == "await" => Keyword::Await,
            TokenKind::Reserved(name) if name == "yield" => Keyword::Yield,
            TokenKind::Reserved(name) if name == "await" => Keyword::Await,
            _ => return,
        };
        let is_name = match keyword {
            Keyword::Yield => !self.generator && !self.strict,
            _ => match self.awaiting {
                Await::Keyword => false,
                Await::Name => true,
                // Only where no operand can follow.
                Await::TopLevel => matches!(
                    &self.at(1).kind,
                    TokenKind::Punct(
                        Punct::Assign
                            | Punct::Semicolon
                            | Punct::RParen
                            | Punct::Comma
                            | Punct::Dot
                            | Punct::Colon
                            | Punct::RBracket
                    )
                ),
            },
        };
        // Spelled with escapes it is a name or nothing.
        if !is_name && matches!(token.kind, TokenKind::Reserved(_)) {
            return;
        }
        self.tokens[self.pos].kind = if is_name {
            TokenKind::Ident(String::from(if keyword == Keyword::Yield {
                "yield"
            } else {
                "await"
            }))
        } else {
            TokenKind::Keyword(keyword)
        };
    }

    /// Parses a function's parameters and body in its own context.
    fn within<T>(
        &mut self,
        generator: bool,
        awaiting: Await,
        parse: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let outer = (self.generator, self.awaiting, self.strict);
        (self.generator, self.awaiting) = (generator, awaiting);
        self.classify();
        let result = parse(self);
        (self.generator, self.awaiting, self.strict) = outer;
        self.classify();
        result
    }

    /// The parameters from token `start` may not `await` or `yield`.
    // shortcut: not looked into when a function inside them might do either.
    fn check_no_pause(&self, start: usize, generator: bool, is_async: bool) -> Result<(), JsError> {
        let params = &self.tokens[start..self.pos];
        let nested = |kind: &TokenKind| {
            matches!(kind, TokenKind::Keyword(Keyword::Function))
                || matches!(kind, TokenKind::Ident(name) if name == "async")
        };
        let pauses = |kind: &TokenKind| {
            is_async && matches!(kind, TokenKind::Keyword(Keyword::Await))
                || generator && matches!(kind, TokenKind::Keyword(Keyword::Yield))
        };
        if params.iter().any(|t| pauses(&t.kind)) && !params.iter().any(|t| nested(&t.kind)) {
            return Err(self.error("parameters can neither `await` nor `yield`"));
        }
        Ok(())
    }

    fn function_parts(
        &mut self,
        generator: bool,
        is_async: bool,
    ) -> Result<(Vec<Pattern>, Vec<Stmt>), JsError> {
        let awaiting = if is_async {
            Await::Keyword
        } else {
            Await::Name
        };
        let field = core::mem::replace(&mut self.field_value, false);
        let static_block = core::mem::replace(&mut self.static_block, false);
        let targets = core::mem::take(&mut self.targets);
        let parts = self.within(generator, awaiting, |parser| {
            let start = parser.pos;
            let params = parser.parse_params()?;
            parser.check_no_pause(start, generator, is_async)?;
            parser.directive(1);
            let body = parser.parse_body()?;
            parser.check_params(&params, &body, false)?;
            Ok((params, body))
        });
        self.field_value = field;
        self.static_block = static_block;
        self.targets = targets;
        parts
    }

    pub fn parse_program(&mut self) -> Result<Program, JsError> {
        let mut body = Vec::new();
        while !self.peek().is_eof() {
            body.push(self.parse_statement()?);
        }
        self.check_declarations(&[&body], true)?;
        Ok(Program {
            evals: core::mem::take(&mut self.evals),
            body,
            source: self.source.clone(),
        })
    }

    // ---------------------------------------------------------------- helpers

    fn peek(&self) -> &Token {
        let index = self.pos.min(self.tokens.len() - 1);
        &self.tokens[index]
    }

    fn at(&self, offset: usize) -> &Token {
        let index = (self.pos + offset).min(self.tokens.len() - 1);
        &self.tokens[index]
    }

    fn current_kind(&self) -> TokenKind {
        self.peek().kind.clone()
    }

    fn bump(&mut self) {
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
            self.classify();
        }
    }

    fn error(&self, message: &str) -> JsError {
        let token = self.peek();
        JsError::new(message, token.span.line, token.span.column)
    }

    fn at_punct(&self, punct: Punct) -> bool {
        matches!(&self.peek().kind, TokenKind::Punct(p) if *p == punct)
    }

    fn eat_punct(&mut self, punct: Punct) -> bool {
        if self.at_punct(punct) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_punct(&mut self, punct: Punct) -> Result<(), JsError> {
        if self.eat_punct(punct) {
            Ok(())
        } else {
            Err(self.error(&alloc::format!("expected `{}`", punct.as_str())))
        }
    }

    fn at_kw(&self, keyword: Keyword) -> bool {
        matches!(&self.peek().kind, TokenKind::Keyword(k) if *k == keyword)
    }

    fn eat_kw(&mut self, keyword: Keyword) -> bool {
        if self.at_kw(keyword) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, keyword: Keyword) -> Result<(), JsError> {
        if self.eat_kw(keyword) {
            Ok(())
        } else {
            Err(self.error(&alloc::format!("expected `{}`", keyword.as_str())))
        }
    }

    fn at_ident(&self, name: &str) -> bool {
        // Spelled with escapes it is only a name, never a contextual keyword.
        let span = &self.peek().span;
        matches!(&self.peek().kind, TokenKind::Ident(n) if n == name)
            && (span.end - span.start) as usize == name.len()
    }

    /// The token that ends a statement by itself: `;`, `}`, end of input, or a
    /// line terminator before the next token.
    fn at_statement_end(&self) -> bool {
        self.peek().is_eof() || self.peek().nl_before || self.at_punct(Punct::RBrace)
    }

    fn expect_semicolon(&mut self) -> Result<(), JsError> {
        if self.eat_punct(Punct::Semicolon) {
            return Ok(());
        }
        if self.at_statement_end() {
            return Ok(());
        }
        Err(self.error("expected `;`"))
    }

    /// Identifier or reserved word, for property names after `.` and for keys
    /// that may be keywords (`{ default: 1 }`).
    fn expect_property_name(&mut self) -> Result<String, JsError> {
        let kind = self.current_kind();
        match kind {
            TokenKind::Ident(name) | TokenKind::Reserved(name) => {
                self.bump();
                if name.starts_with("@@#") {
                    self.private_uses.push(name.clone());
                }
                Ok(name)
            }
            TokenKind::Keyword(keyword) => {
                self.bump();
                Ok(String::from(keyword.as_str()))
            }
            _ => Err(self.error("expected a property name")),
        }
    }

    // ------------------------------------------------------------- statements

    fn parse_statement(&mut self) -> Result<Stmt, JsError> {
        self.descend()?;
        if self.at_punct(Punct::LBrace) {
            return self.parse_nested_block();
        }
        if self.at_punct(Punct::Semicolon) {
            self.bump();
            return Ok(Stmt::Empty);
        }

        match self.current_kind() {
            TokenKind::Keyword(Keyword::Var) => self.parse_var_statement(VarKind::Var),
            TokenKind::Keyword(Keyword::Let) => self.parse_var_statement(VarKind::Let),
            TokenKind::Keyword(Keyword::Const) => self.parse_var_statement(VarKind::Const),
            TokenKind::Keyword(Keyword::Function) => {
                let function = self.parse_function_decl(false)?;
                Ok(Stmt::Function(Box::new(function)))
            }
            TokenKind::Keyword(Keyword::Class) => {
                let class = self.parse_class(true)?;
                Ok(Stmt::Class(Box::new(class)))
            }
            TokenKind::Keyword(Keyword::If) => self.parse_if(),
            TokenKind::Keyword(Keyword::For) => self.parse_for(),
            TokenKind::Keyword(Keyword::While) => {
                self.bump();
                self.expect_punct(Punct::LParen)?;
                let test = self.parse_expression()?;
                self.expect_punct(Punct::RParen)?;
                let body = self.parse_loop_body()?;
                Ok(Stmt::While {
                    test,
                    body: Box::new(body),
                })
            }
            TokenKind::Keyword(Keyword::Do) => {
                self.bump();
                let body = self.parse_loop_body()?;
                self.expect_kw(Keyword::While)?;
                self.expect_punct(Punct::LParen)?;
                let test = self.parse_expression()?;
                self.expect_punct(Punct::RParen)?;
                // The semicolon after `do … while (…)` is always optional.
                self.eat_punct(Punct::Semicolon);
                Ok(Stmt::DoWhile {
                    body: Box::new(body),
                    test,
                })
            }
            TokenKind::Keyword(Keyword::Return) => {
                if !self.returns {
                    return Err(self.error("`return` is only valid in a function"));
                }
                self.bump();
                let argument = if self.at_statement_end() || self.at_punct(Punct::Semicolon) {
                    None
                } else {
                    Some(self.parse_expression()?)
                };
                self.expect_semicolon()?;
                Ok(Stmt::Return(argument))
            }
            TokenKind::Keyword(Keyword::Throw) => {
                self.bump();
                if self.peek().nl_before {
                    return Err(self.error("line break after `throw`"));
                }
                let argument = self.parse_expression()?;
                self.expect_semicolon()?;
                Ok(Stmt::Throw(argument))
            }
            TokenKind::Keyword(Keyword::Break) => {
                self.bump();
                let label = self.parse_optional_label();
                self.check_jump(label.as_deref(), false)?;
                self.expect_semicolon()?;
                Ok(Stmt::Break(label))
            }
            TokenKind::Keyword(Keyword::Continue) => {
                self.bump();
                let label = self.parse_optional_label();
                self.check_jump(label.as_deref(), true)?;
                self.expect_semicolon()?;
                Ok(Stmt::Continue(label))
            }
            TokenKind::Keyword(Keyword::Try) => self.parse_try(),
            TokenKind::Keyword(Keyword::Switch) => self.parse_switch(),
            TokenKind::Keyword(Keyword::With) => {
                if self.strict {
                    return Err(self.error("strict code has no `with`"));
                }
                self.bump();
                self.expect_punct(Punct::LParen)?;
                let object = self.parse_expression()?;
                self.expect_punct(Punct::RParen)?;
                let body = self.parse_repeated_body()?;
                Ok(Stmt::With {
                    object,
                    body: Box::new(body),
                })
            }
            TokenKind::Keyword(Keyword::Debugger) => {
                self.bump();
                self.expect_semicolon()?;
                Ok(Stmt::Debugger)
            }
            // `import(x)` and `import.meta` are expressions, below.
            TokenKind::Keyword(Keyword::Import)
                if !matches!(
                    self.at(1).kind,
                    TokenKind::Punct(Punct::LParen | Punct::Dot)
                ) =>
            {
                Err(self.error("`import` declarations only work in modules"))
            }
            TokenKind::Keyword(Keyword::Export) => {
                Err(self.error("`export` only works in modules"))
            }
            TokenKind::Ident(name) => {
                // `async function` declaration.
                let raw_stmt_ident =
                    &self.source[self.peek().span.start as usize..self.peek().span.end as usize];
                if raw_stmt_ident == "async"
                    && !self.at(1).nl_before
                    && matches!(&self.at(1).kind, TokenKind::Keyword(Keyword::Function))
                {
                    self.bump();
                    let function = self.parse_function_decl(true)?;
                    return Ok(Stmt::Function(Box::new(function)));
                }
                // `label: statement`
                if matches!(&self.at(1).kind, TokenKind::Punct(Punct::Colon)) {
                    self.bump();
                    self.bump();
                    // `continue` may name it if a loop follows, past other labels.
                    let mut at = 0;
                    while matches!(self.at(at).kind, TokenKind::Ident(_))
                        && matches!(self.at(at + 1).kind, TokenKind::Punct(Punct::Colon))
                    {
                        at += 2;
                    }
                    let looping = matches!(
                        self.at(at).kind,
                        TokenKind::Keyword(Keyword::For | Keyword::While | Keyword::Do)
                    );
                    self.refuse_declaration()?;
                    self.targets.push((Some(name.clone()), looping));
                    let body = self.parse_statement();
                    self.targets.pop();
                    let body = body?;
                    if matches!(&body, Stmt::Function(f)
                        if self.strict || f.is_async || f.is_generator)
                    {
                        return Err(self.error("a label cannot name a function in strict mode"));
                    }
                    return Ok(Stmt::Labeled {
                        label: name,
                        body: Box::new(body),
                    });
                }
                self.parse_expr_statement()
            }
            _ => self.parse_expr_statement(),
        }
    }

    fn parse_optional_label(&mut self) -> Option<String> {
        if self.peek().nl_before {
            return None;
        }
        if let TokenKind::Ident(name) = self.current_kind() {
            self.bump();
            Some(name)
        } else {
            None
        }
    }

    fn parse_expr_statement(&mut self) -> Result<Stmt, JsError> {
        let expr = self.parse_expression()?;
        self.expect_semicolon()?;
        Ok(Stmt::Expr(expr))
    }

    /// Block contents, without the braces.
    /// Parses with `in` allowed. `no_in` only forbids the operator at the top
    /// level of a `for` initialiser; function bodies, call arguments and
    /// parenthesised expressions are separate contexts.
    fn allowing_in<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> Result<T, JsError>,
    ) -> Result<T, JsError> {
        let saved = self.no_in;
        self.no_in = false;
        let result = parse(self);
        self.no_in = saved;
        result
    }

    /// A block whose variables are new in each pass of a loop around it, which
    /// only matters if functions keep them.
    fn parse_nested_block(&mut self) -> Result<Stmt, JsError> {
        let before = self.functions;
        let body = self.parse_block()?;
        Ok(if self.loops > 0 && self.functions > before {
            fresh_block(body)
        } else {
            Stmt::Block(body)
        })
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, JsError> {
        let body = self.parse_braces()?;
        self.check_declarations(&[&body], false)?;
        Ok(body)
    }

    /// A function's body, where functions are declared like `var`s.
    fn parse_body(&mut self) -> Result<Vec<Stmt>, JsError> {
        let returns = core::mem::replace(&mut self.returns, true);
        // Still marked: an arrow's body, where `await` is a name again.
        let body = if core::mem::take(&mut self.static_block) {
            let body = self.within(false, Await::Name, Self::parse_braces);
            self.static_block = true;
            body
        } else {
            self.parse_braces()
        };
        self.returns = returns;
        let body = body?;
        self.check_declarations(&[&body], true)?;
        Ok(body)
    }

    /// No lexical name twice in a scope, nor also declared with `var`.
    fn check_declarations(&self, lists: &[&[Stmt]], function_scope: bool) -> Result<(), JsError> {
        // Name to whether it is a plain function, which sloppy blocks repeat.
        let mut lexical: BTreeMap<String, bool> = BTreeMap::new();
        let mut vars = Vec::new();
        for statement in lists.iter().flat_map(|list| list.iter()) {
            let (is_lexical, plain) = match statement {
                Stmt::Var(d) => (d.kind != VarKind::Var, false),
                Stmt::Class(_) => (true, false),
                Stmt::Function(f) => (!function_scope, !f.is_async && !f.is_generator),
                _ => (false, false),
            };
            if !is_lexical {
                match statement {
                    Stmt::Function(f) => vars.extend(f.name.clone()),
                    other => var_names(other, &mut vars),
                }
                continue;
            }
            for name in declared_names(statement) {
                if name.starts_with('@') {
                    continue;
                }
                if let Some(was_plain) = lexical.insert(name, plain)
                    && !(was_plain && plain && !self.strict)
                {
                    return Err(self.error("this name is already declared"));
                }
            }
        }
        if vars.iter().any(|name| lexical.contains_key(name)) {
            return Err(self.error("this name is already declared"));
        }
        Ok(())
    }

    /// The early errors of a parameter list. `unique` for arrows and methods.
    fn check_params(&self, params: &[Pattern], body: &[Stmt], unique: bool) -> Result<(), JsError> {
        let simple = params.iter().all(|p| matches!(p, Pattern::Ident(_)));
        let directive = crate::compiler::has_use_strict(body);
        if directive && !simple {
            return Err(self.error("\"use strict\" needs a simple parameter list"));
        }
        let mut names = Vec::new();
        params.iter().for_each(|p| bound(p, &mut names));
        if self.strict || directive {
            for n in &names {
                if matches!(
                    n.as_str(),
                    "eval"
                        | "arguments"
                        | "implements"
                        | "interface"
                        | "let"
                        | "package"
                        | "private"
                        | "protected"
                        | "public"
                        | "static"
                        | "yield"
                ) {
                    return Err(self.error("invalid parameter name in strict mode"));
                }
            }
        }
        let mut seen = BTreeSet::new();
        let repeated = !names.iter().all(|n| seen.insert(n.as_str()));
        if repeated && (unique || !simple || self.strict || directive) {
            return Err(self.error("duplicate parameter name"));
        }
        let lexical = body.iter().any(|s| {
            let declares =
                matches!(s, Stmt::Class(_)) || matches!(s, Stmt::Var(d) if d.kind != VarKind::Var);
            declares && declared_names(s).iter().any(|n| seen.contains(n.as_str()))
        });
        if lexical {
            return Err(self.error("a parameter is declared again"));
        }
        Ok(())
    }

    fn parse_braces(&mut self) -> Result<Vec<Stmt>, JsError> {
        self.allowing_in(|parser| {
            parser.expect_punct(Punct::LBrace)?;
            let mut body = Vec::new();
            while !parser.at_punct(Punct::RBrace) {
                if parser.peek().is_eof() {
                    return Err(parser.error("unterminated block"));
                }
                if let Some(is_async) = parser.at_using() {
                    body.extend(parser.parse_using(is_async)?);
                    break;
                }
                body.push(parser.parse_statement()?);
            }
            parser.expect_punct(Punct::RBrace)?;
            Ok(body)
        })
    }

    /// Whether `using x` or `await using x` starts here; `true` for the latter.
    fn at_using(&self) -> Option<bool> {
        let is_async = self.at_kw(Keyword::Await);
        let at = usize::from(is_async);
        let name = self.at(at + 1);
        (self.is_using(at)
            && matches!(name.kind, TokenKind::Ident(_))
            && !name.nl_before
            && matches!(self.at(at + 2).kind, TokenKind::Punct(Punct::Assign)))
        .then_some(is_async)
    }

    /// `using x = value, …`: each binding, followed by one that hands it to
    /// the helper of the prelude which will release it.
    fn parse_using_decls(&mut self, is_async: bool) -> Result<Vec<Declarator>, JsError> {
        if is_async {
            self.bump();
            self.saw_await = true;
        }
        self.bump();
        let mut decls = Vec::new();
        loop {
            let name = self.using_name()?;
            self.expect_punct(Punct::Assign)?;
            let value = self.parse_assignment_no_in()?;
            decls.push(Declarator {
                pattern: Pattern::Ident(name.clone()),
                init: Some(value),
            });
            decls.push(used(&name));
            if !self.eat_punct(Punct::Comma) {
                return Ok(decls);
            }
        }
    }

    /// `using` binds plain names only, and not `let`.
    fn using_name(&mut self) -> Result<String, JsError> {
        match self.parse_binding_target()? {
            Pattern::Ident(name) if name != "let" => Ok(name),
            _ => Err(self.error("`using` needs a name")),
        }
    }

    /// `using x = value` and the rest of its block, as a `try` that releases
    /// what was taken.
    fn parse_using(&mut self, is_async: bool) -> Result<Vec<Stmt>, JsError> {
        let decls = self.parse_using_decls(is_async)?;
        self.expect_semicolon()?;
        let mut block = vec![Stmt::Var(VarDecl {
            kind: VarKind::Const,
            decls,
        })];
        while !self.at_punct(Punct::RBrace) && !self.peek().is_eof() {
            if let Some(nested) = self.at_using() {
                block.push(Stmt::Block(self.parse_using(nested)?));
                break;
            }
            block.push(self.parse_statement()?);
        }
        Ok(releasing(is_async, block))
    }

    /// The word `using` itself: one spelled with escapes is only a name.
    fn is_using(&self, offset: usize) -> bool {
        let token = self.at(offset);
        matches!(&token.kind, TokenKind::Ident(w) if w == "using")
            && token.span.end - token.span.start == 5
    }

    /// `using x of` or `await using x of` as the head of a loop. `using of`
    /// alone is the name `using`.
    fn at_using_of(&self) -> Option<bool> {
        let is_async = self.at_kw(Keyword::Await);
        let at = usize::from(is_async);
        let word = |offset: usize, text: &str| matches!(&self.at(offset).kind, TokenKind::Ident(w) if w == text);
        (self.is_using(at)
            && matches!(self.at(at + 1).kind, TokenKind::Ident(_))
            && !self.at(at + 1).nl_before
            && word(at + 2, "of")
            && (is_async || !word(at + 1, "of")))
        .then_some(is_async)
    }

    fn parse_var_statement(&mut self, kind: VarKind) -> Result<Stmt, JsError> {
        self.bump();
        let decls = self.parse_declarators(kind, false)?;
        self.expect_semicolon()?;
        Ok(Stmt::Var(VarDecl { kind, decls }))
    }

    fn parse_declarators(
        &mut self,
        kind: VarKind,
        allow_no_init: bool,
    ) -> Result<Vec<Declarator>, JsError> {
        let mut decls = Vec::new();
        loop {
            let pattern = self.parse_binding_target()?;
            let init = if self.eat_punct(Punct::Assign) {
                Some(self.parse_assignment()?)
            } else {
                if kind == VarKind::Const && !allow_no_init {
                    return Err(self.error("`const` needs an initialiser"));
                }
                None
            };
            decls.push(Declarator { pattern, init });
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        Ok(decls)
    }

    /// An `else if` chain is read and built in loops, so its length costs no stack.
    /// A function as the whole clause of an `if` is in a block of its own
    /// (annex B.3.4).
    fn parse_if_clause(&mut self) -> Result<Stmt, JsError> {
        self.refuse_declaration()?;
        Ok(match self.parse_statement()? {
            // Only a plain function, and only in sloppy code.
            Stmt::Function(f) if self.strict || f.is_async || f.is_generator => {
                return Err(self.error("a function declaration cannot be here"));
            }
            function @ Stmt::Function(_) => Stmt::Block(alloc::vec![function]),
            other => {
                let mut inner = &other;
                while let Stmt::Labeled { body, .. } = inner {
                    if matches!(**body, Stmt::Function(_)) {
                        return Err(self.error("a labelled function cannot be here"));
                    }
                    inner = body;
                }
                other
            }
        })
    }

    fn parse_if(&mut self) -> Result<Stmt, JsError> {
        let mut arms = Vec::new();
        let mut last = None;
        loop {
            self.bump();
            self.expect_punct(Punct::LParen)?;
            let test = self.parse_expression()?;
            self.expect_punct(Punct::RParen)?;
            arms.push((test, self.parse_if_clause()?));
            if !crate::chain_fits(arms.len(), self.stack) {
                return Err(self.error(crate::TOO_DEEP));
            }
            if !self.eat_kw(Keyword::Else) {
                break;
            }
            if !self.at_kw(Keyword::If) {
                last = Some(self.parse_if_clause()?);
                break;
            }
        }
        while let Some((test, consequent)) = arms.pop() {
            last = Some(Stmt::If {
                test,
                consequent: Box::new(consequent),
                alternate: last.map(Box::new),
            });
        }
        Ok(last.unwrap_or(Stmt::Empty))
    }

    /// `for await (x of y)`, rewritten as a loop over `await iterator.next()`.
    /// Leaving early closes the iterator, which `@@open` tells.
    fn parse_for_await(&mut self) -> Result<Stmt, JsError> {
        self.bump();
        let before = self.functions;
        self.saw_await = true;
        self.expect_punct(Punct::LParen)?;
        let kind = match self.current_kind() {
            TokenKind::Keyword(Keyword::Var) => Some(VarKind::Var),
            TokenKind::Keyword(Keyword::Let) => Some(VarKind::Let),
            TokenKind::Keyword(Keyword::Const) => Some(VarKind::Const),
            _ => None,
        };
        let (pattern, target) = if kind.is_some() {
            self.bump();
            (Some(self.parse_binding_target()?), None)
        } else {
            let target = self.parse_postfix()?;
            self.check_target(&target)?;
            (None, Some(target))
        };
        if !self.at_ident("of") {
            return Err(self.error("expected `of`"));
        }
        self.bump();
        let source = self.parse_assignment()?;
        self.expect_punct(Punct::RParen)?;
        let body = self.parse_loop_body()?;

        let iterator = || Expr::Ident(String::from("@@it"));
        let step = || Expr::Ident(String::from("@@step"));
        let open = || Expr::Ident(String::from("@@open"));
        let set = |target, value| Expr::Assign {
            op: AssignOp::Assign,
            target: Box::new(target),
            value: Box::new(value),
        };
        let declare = |kind, name: &str, init| {
            Stmt::Var(VarDecl {
                kind,
                decls: vec![Declarator {
                    pattern: Pattern::Ident(String::from(name)),
                    init,
                }],
            })
        };
        let next = Expr::Call {
            callee: Box::new(property(iterator(), "next")),
            args: Vec::new(),
            optional: false,
        };
        let advance = Expr::Sequence(vec![
            set(open(), Expr::Bool(false)),
            set(step(), Expr::Await(Box::new(next))),
        ]);
        let value = Expr::Await(Box::new(property(step(), "value")));
        let bind = match (kind, pattern, target) {
            (Some(kind), Some(pattern), _) => Stmt::Var(VarDecl {
                kind,
                decls: vec![Declarator {
                    pattern,
                    init: Some(value),
                }],
            }),
            (_, _, Some(target)) => assign(target, value),
            _ => return Err(self.error("expected a binding")),
        };
        let started = Stmt::Expr(set(open(), Expr::Bool(true)));
        Ok(Stmt::Block(vec![
            declare(
                VarKind::Const,
                "@@it",
                Some(call("$iron_async_iterator", vec![source])),
            ),
            declare(VarKind::Let, "@@step", None),
            declare(VarKind::Let, "@@open", None),
            Stmt::Try {
                block: vec![Stmt::While {
                    test: Expr::Unary {
                        op: UnaryOp::Not,
                        arg: Box::new(property(advance, "done")),
                    },
                    body: Box::new(if self.functions > before {
                        fresh_block(vec![started, bind, body])
                    } else {
                        Stmt::Block(vec![started, bind, body])
                    }),
                }],
                handler: None,
                finalizer: Some(vec![Stmt::If {
                    test: open(),
                    consequent: Box::new(Stmt::Expr(Expr::Await(Box::new(call(
                        "$iron_async_close",
                        vec![iterator()],
                    ))))),
                    alternate: None,
                }]),
            },
        ]))
    }

    fn check_head(&self, pattern: &Pattern, body: &Stmt) -> Result<(), JsError> {
        let (mut names, mut vars) = (Vec::new(), Vec::new());
        bound(pattern, &mut names);
        var_names(body, &mut vars);
        let twice = (1..names.len()).any(|at| names[at..].contains(&names[at - 1]));
        if twice || vars.iter().any(|name| names.contains(name)) {
            return Err(self.error("this name is already declared"));
        }
        Ok(())
    }

    fn parse_loop_body(&mut self) -> Result<Stmt, JsError> {
        self.targets.push((None, true));
        let body = self.parse_repeated_body();
        self.targets.pop();
        body
    }

    /// Where only a statement may be, no `const`, `class` or `let` binding.
    /// `let` alone, or before a line break, is an expression.
    fn refuse_declaration(&self) -> Result<(), JsError> {
        let declaration = match &self.peek().kind {
            TokenKind::Keyword(Keyword::Const | Keyword::Class) => true,
            TokenKind::Keyword(Keyword::Let) => match &self.at(1).kind {
                TokenKind::Punct(Punct::LBracket) => true,
                TokenKind::Ident(_) | TokenKind::Punct(Punct::LBrace) => !self.at(1).nl_before,
                _ => false,
            },
            _ => false,
        };
        if declaration {
            return Err(self.error("a declaration cannot be here"));
        }
        Ok(())
    }

    /// The body of a loop or of `with`.
    fn parse_repeated_body(&mut self) -> Result<Stmt, JsError> {
        self.refuse_declaration()?;
        self.loops += 1;
        let body = self.parse_statement();
        self.loops -= 1;
        let body = body?;
        if matches!(body, Stmt::Function(_)) {
            return Err(self.error("a loop body cannot be a function"));
        }
        let mut inner = &body;
        while let Stmt::Labeled { body, .. } = inner {
            inner = body;
            if matches!(inner, Stmt::Function(_)) {
                return Err(self.error("a loop body cannot be a function"));
            }
        }
        Ok(body)
    }

    /// Words strict mode keeps, and the two names it will not bind.
    fn check_name(&self, name: &str, binding: bool) -> Result<(), JsError> {
        let reserved = matches!(
            name,
            "implements"
                | "interface"
                | "package"
                | "private"
                | "protected"
                | "public"
                | "static"
                | "yield"
                | "let"
        ) || binding && matches!(name, "eval" | "arguments");
        if self.strict && reserved {
            return Err(self.error("this name is reserved in strict mode"));
        }
        Ok(())
    }

    /// `{ if }` is not a shorthand for anything.
    fn check_shorthand(&self, name: &str) -> Result<(), JsError> {
        let reserved = [
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "debugger",
            "default",
            "delete",
            "do",
            "else",
            "enum",
            "export",
            "extends",
            "false",
            "finally",
            "for",
            "function",
            "if",
            "import",
            "in",
            "instanceof",
            "new",
            "null",
            "return",
            "super",
            "switch",
            "this",
            "throw",
            "true",
            "try",
            "typeof",
            "var",
            "void",
            "while",
            "with",
        ];
        if reserved.contains(&name) {
            return Err(self.error("a reserved word needs a `:`"));
        }
        self.check_name(name, false)
    }

    fn parse_for(&mut self) -> Result<Stmt, JsError> {
        self.bump();
        let before = self.functions;
        if self.at_kw(Keyword::Await) {
            return self.parse_for_await();
        }
        self.expect_punct(Punct::LParen)?;

        // `for (;;)`
        if self.eat_punct(Punct::Semicolon) {
            let test = if self.at_punct(Punct::Semicolon) {
                None
            } else {
                Some(self.parse_expression()?)
            };
            self.expect_punct(Punct::Semicolon)?;
            let update = if self.at_punct(Punct::RParen) {
                None
            } else {
                Some(self.parse_expression()?)
            };
            self.expect_punct(Punct::RParen)?;
            let body = self.parse_loop_body()?;
            return Ok(Stmt::For {
                init: None,
                test: test.map(Box::new),
                update: update.map(Box::new),
                body: Box::new(body),
                closures: self.functions > before,
            });
        }

        if let Some(is_async) = self.at_using_of() {
            if is_async {
                self.bump();
                self.saw_await = true;
            }
            self.bump();
            let name = self.using_name()?;
            self.bump();
            let right = self.parse_assignment()?;
            self.expect_punct(Punct::RParen)?;
            let body = self.parse_loop_body()?;
            self.check_head(&Pattern::Ident(name.clone()), &body)?;
            let held = Stmt::Var(VarDecl {
                kind: VarKind::Const,
                decls: vec![used(&name)],
            });
            return Ok(Stmt::ForInOf {
                left: Box::new(ForInit::Var(VarDecl {
                    kind: VarKind::Const,
                    decls: vec![Declarator {
                        pattern: Pattern::Ident(name),
                        init: None,
                    }],
                })),
                right: Box::new(right),
                of: true,
                body: Box::new(Stmt::Block(releasing(is_async, vec![held, body]))),
                closures: self.functions > before,
            });
        }
        if let Some(is_async) = self.at_using() {
            let decls = self.parse_using_decls(is_async)?;
            self.expect_punct(Punct::Semicolon)?;
            let test = if self.at_punct(Punct::Semicolon) {
                None
            } else {
                Some(Box::new(self.parse_expression()?))
            };
            self.expect_punct(Punct::Semicolon)?;
            let update = if self.at_punct(Punct::RParen) {
                None
            } else {
                Some(Box::new(self.parse_expression()?))
            };
            self.expect_punct(Punct::RParen)?;
            let body = Box::new(self.parse_loop_body()?);
            // shortcut: `continue label` cannot name this loop, which is
            // wrapped in the block that releases.
            let held = Stmt::Var(VarDecl {
                kind: VarKind::Const,
                decls,
            });
            let looped = Stmt::For {
                init: None,
                test,
                update,
                body,
                closures: self.functions > before,
            };
            return Ok(Stmt::Block(releasing(is_async, vec![held, looped])));
        }

        let declaration_kind = match self.current_kind() {
            TokenKind::Keyword(Keyword::Var) => Some(VarKind::Var),
            TokenKind::Keyword(Keyword::Let) => Some(VarKind::Let),
            TokenKind::Keyword(Keyword::Const) => Some(VarKind::Const),
            _ => None,
        };

        let init = if let Some(kind) = declaration_kind {
            self.bump();
            let first = self.parse_binding_target()?;
            let first_init = if self.eat_punct(Punct::Assign) {
                Some(self.parse_assignment_no_in()?)
            } else {
                None
            };
            let first_decl = Declarator {
                pattern: first,
                init: first_init,
            };
            if self.at_kw(Keyword::In) || self.at_ident("of") {
                let of = self.at_ident("of");
                if first_decl.init.is_some()
                    && (of
                        || kind != VarKind::Var
                        || self.strict
                        || !matches!(first_decl.pattern, Pattern::Ident(_)))
                {
                    return Err(self.error("this loop's binding takes no value"));
                }
                self.bump();
                let right = if of {
                    self.parse_assignment()?
                } else {
                    self.parse_expression()?
                };
                self.expect_punct(Punct::RParen)?;
                let body = self.parse_loop_body()?;
                if kind != VarKind::Var {
                    self.check_head(&first_decl.pattern, &body)?;
                }
                return Ok(Stmt::ForInOf {
                    left: Box::new(ForInit::Var(VarDecl {
                        kind,
                        decls: vec![first_decl],
                    })),
                    right: Box::new(right),
                    of,
                    body: Box::new(body),
                    closures: self.functions > before,
                });
            }
            let mut decls = vec![first_decl];
            while self.eat_punct(Punct::Comma) {
                let pattern = self.parse_binding_target()?;
                let init = if self.eat_punct(Punct::Assign) {
                    Some(self.parse_assignment_no_in()?)
                } else {
                    if kind == VarKind::Const {
                        return Err(self.error("`const` needs an initialiser"));
                    }
                    None
                };
                decls.push(Declarator { pattern, init });
            }
            ForInit::Var(VarDecl { kind, decls })
        } else {
            let expr = self.parse_expression_no_in()?;
            if self.at_kw(Keyword::In) || self.at_ident("of") {
                let of = self.at_ident("of");
                self.check_target(&expr)?;
                self.bump();
                let right = if of {
                    self.parse_assignment()?
                } else {
                    self.parse_expression()?
                };
                self.expect_punct(Punct::RParen)?;
                let body = self.parse_loop_body()?;
                return Ok(Stmt::ForInOf {
                    left: Box::new(ForInit::Expr(expr)),
                    right: Box::new(right),
                    of,
                    body: Box::new(body),
                    closures: self.functions > before,
                });
            }
            ForInit::Expr(expr)
        };

        self.expect_punct(Punct::Semicolon)?;
        let test = if self.at_punct(Punct::Semicolon) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect_punct(Punct::Semicolon)?;
        let update = if self.at_punct(Punct::RParen) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect_punct(Punct::RParen)?;
        let body = self.parse_loop_body()?;
        if let ForInit::Var(declaration) = &init
            && declaration.kind != VarKind::Var
        {
            for declarator in &declaration.decls {
                self.check_head(&declarator.pattern, &body)?;
            }
        }
        Ok(Stmt::For {
            init: Some(Box::new(init)),
            test: test.map(Box::new),
            update: update.map(Box::new),
            body: Box::new(body),
            closures: self.functions > before,
        })
    }

    fn parse_try(&mut self) -> Result<Stmt, JsError> {
        self.bump();
        let block = vec![self.parse_nested_block()?];
        let before = self.functions;
        let handler = if self.eat_kw(Keyword::Catch) {
            let param = if self.eat_punct(Punct::LParen) {
                let pattern = self.parse_binding_target()?;
                self.expect_punct(Punct::RParen)?;
                Some(pattern)
            } else {
                None
            };
            let body = self.parse_block()?;
            if let Some(pattern) = &param {
                let mut names = Vec::new();
                bound(pattern, &mut names);
                let lexical = |s: &Stmt| {
                    matches!(s, Stmt::Function(_) | Stmt::Class(_))
                        || matches!(s, Stmt::Var(d) if d.kind != VarKind::Var)
                };
                let taken: Vec<String> = body
                    .iter()
                    .filter(|s| lexical(s))
                    .flat_map(declared_names)
                    .collect();
                let twice = |(i, n): (usize, &String)| names[..i].contains(n) || taken.contains(n);
                if names.iter().enumerate().any(twice) {
                    return Err(self.error("this name is already declared"));
                }
            }
            Some(match param {
                // Each pass of a loop needs its own variable.
                Some(pattern) if self.loops > 0 && self.functions > before => {
                    let bind = Stmt::Var(VarDecl {
                        kind: VarKind::Let,
                        decls: vec![Declarator {
                            pattern,
                            init: Some(ident("@@caught")),
                        }],
                    });
                    CatchHandler {
                        param: Some(Pattern::Ident(String::from("@@caught"))),
                        body: vec![Stmt::FreshBlock(vec![bind, Stmt::Block(body)])],
                    }
                }
                None if self.loops > 0 && self.functions > before => CatchHandler {
                    param: None,
                    body: vec![fresh_block(body)],
                },
                param => CatchHandler { param, body },
            })
        } else {
            None
        };
        let finalizer = if self.eat_kw(Keyword::Finally) {
            Some(vec![self.parse_nested_block()?])
        } else {
            None
        };
        if handler.is_none() && finalizer.is_none() {
            return Err(self.error("`try` needs `catch` or `finally`"));
        }
        Ok(Stmt::Try {
            block,
            handler,
            finalizer,
        })
    }

    fn parse_switch(&mut self) -> Result<Stmt, JsError> {
        self.bump();
        self.expect_punct(Punct::LParen)?;
        let discriminant = self.parse_expression()?;
        self.expect_punct(Punct::RParen)?;
        self.expect_punct(Punct::LBrace)?;
        let before = self.functions;
        let mut cases = Vec::new();
        self.targets.push((None, false));
        while !self.at_punct(Punct::RBrace) {
            let test = if self.eat_kw(Keyword::Case) {
                Some(self.parse_expression()?)
            } else if self.eat_kw(Keyword::Default) {
                None
            } else {
                return Err(self.error("expected `case` or `default`"));
            };
            self.expect_punct(Punct::Colon)?;
            let mut body = Vec::new();
            while !self.at_punct(Punct::RBrace)
                && !self.at_kw(Keyword::Case)
                && !self.at_kw(Keyword::Default)
            {
                if self.peek().is_eof() {
                    return Err(self.error("unterminated `switch`"));
                }
                body.push(self.parse_statement()?);
            }
            cases.push(SwitchCase { test, body });
        }
        self.targets.pop();
        self.expect_punct(Punct::RBrace)?;
        let lists: Vec<&[Stmt]> = cases.iter().map(|c| c.body.as_slice()).collect();
        self.check_declarations(&lists, false)?;
        let fresh = self.loops > 0
            && self.functions > before
            && cases.iter().any(|case| case.body.iter().any(is_lexical));
        let switch = Stmt::Switch {
            discriminant,
            cases,
        };
        Ok(if fresh {
            Stmt::FreshBlock(vec![switch])
        } else {
            switch
        })
    }

    // ------------------------------------------------------------------ classes

    /// Gives a class body's private names that an enclosing class also has
    /// keys of their own, before the body is parsed.
    // shortcut: one key per class in the source, not per evaluation, and a
    // shadowed name inside a template or a direct eval keeps the outer key.
    fn shadow_private_names(&mut self) {
        let mut depth = 0usize;
        let mut declared = BTreeSet::new();
        let mut end = self.pos;
        while let Some(token) = self.tokens.get(end) {
            match &token.kind {
                TokenKind::Punct(Punct::LBrace) => depth += 1,
                TokenKind::Punct(Punct::RBrace) if depth == 0 => break,
                TokenKind::Punct(Punct::RBrace) => depth -= 1,
                TokenKind::Ident(name)
                    if depth == 0
                        && name.starts_with("@@#")
                        && !matches!(
                            self.tokens[end - 1].kind,
                            TokenKind::Punct(Punct::Dot | Punct::OptChain)
                        ) =>
                {
                    declared.insert(name.clone());
                }
                _ => {}
            }
            end += 1;
        }
        let level = self.private_scopes.len();
        let mut own = BTreeSet::new();
        for name in declared {
            if !self
                .private_scopes
                .iter()
                .any(|outer| outer.contains(&name))
            {
                own.insert(name);
                continue;
            }
            let renamed = alloc::format!("{name}#{level}");
            for token in &mut self.tokens[self.pos..end] {
                if matches!(&token.kind, TokenKind::Ident(n) if *n == name) {
                    token.kind = TokenKind::Ident(renamed.clone());
                }
            }
            own.insert(renamed);
        }
        self.private_scopes.push(own);
    }

    fn parse_class(&mut self, is_declaration: bool) -> Result<Class, JsError> {
        let start = self.pos;
        // All of a class is strict code, its name and heritage included.
        let strict = core::mem::replace(&mut self.strict, true);
        self.bump();
        self.functions += 1;
        let name = if let TokenKind::Ident(n) = self.current_kind() {
            self.check_name(&n, true)?;
            self.bump();
            Some(n)
        } else {
            None
        };
        if is_declaration && name.is_none() {
            return Err(self.error("a class declaration needs a name"));
        }
        let super_class = if self.eat_kw(Keyword::Extends) {
            Some(Box::new(self.parse_binary(1)?))
        } else {
            None
        };
        self.expect_punct(Punct::LBrace)?;
        self.shadow_private_names();
        // The heritage does not see this class's names.
        let uses = self.private_uses.len();
        let derived = super_class.is_some();
        let mut members = Vec::new();
        // Private names declared, and whether an accessor may still pair.
        let mut private: BTreeMap<String, Option<(MethodKind, bool)>> = BTreeMap::new();
        let mut constructed = false;
        while !self.at_punct(Punct::RBrace) {
            if self.eat_punct(Punct::Semicolon) {
                continue;
            }
            if self.peek().is_eof() {
                return Err(self.error("unterminated class body"));
            }
            if self.at_ident("static")
                && matches!(&self.at(1).kind, TokenKind::Punct(Punct::LBrace))
            {
                self.bump();
                self.expect_punct(Punct::LBrace)?;
                let mut body = Vec::new();
                let context = self.enter_function(true);
                let targets = core::mem::take(&mut self.targets);
                let outer = (self.returns, self.static_block, self.field_value);
                (self.returns, self.static_block, self.field_value) = (false, true, true);
                self.within(false, Await::Keyword, |parser| {
                    while !parser.eat_punct(Punct::RBrace) {
                        if parser.peek().is_eof() {
                            return Err(parser.error("unterminated static block"));
                        }
                        body.push(parser.parse_statement()?);
                    }
                    parser.check_declarations(&[&body], true)
                })?;
                (self.returns, self.static_block, self.field_value) = outer;
                self.leave_function(context);
                self.targets = targets;
                members.push(class_initialiser(true, PropKey::Ident(String::new()), body));
                continue;
            }
            let mut is_static = false;
            self.member = self.pos;
            if self.at_ident("static")
                && !self.at(1).nl_before
                && (self.starts_property_key(1)
                    || matches!(&self.at(1).kind, TokenKind::Punct(Punct::Star)))
            {
                self.bump();
                is_static = true;
                self.member = self.pos;
            }
            let is_async = self.at_ident("async")
                && !self.at(1).nl_before
                && (self.starts_property_key(1)
                    || matches!(&self.at(1).kind, TokenKind::Punct(Punct::Star)));
            if is_async {
                self.bump();
            }
            let is_generator = self.eat_punct(Punct::Star);
            let mut kind = MethodKind::Method;
            if (self.at_ident("get") || self.at_ident("set")) && self.starts_property_key(1) {
                kind = if self.at_ident("get") {
                    MethodKind::Get
                } else {
                    MethodKind::Set
                };
                self.bump();
            }
            let key = self.parse_property_key()?;
            let field = kind == MethodKind::Method
                && !is_async
                && !is_generator
                && !self.at_punct(Punct::LParen);
            if let PropKey::Ident(n) | PropKey::Str(n) = &key {
                let special = n == "constructor";
                let constructor = special && !is_static && !field;
                let bad = (special && field)
                    || (constructor && (kind != MethodKind::Method || is_async || is_generator))
                    || (constructor && constructed)
                    || (n == "prototype" && is_static)
                    || n == "@@#constructor";
                constructed |= constructor;
                if bad {
                    return Err(self.error("this class element is not allowed"));
                }
            }
            if let PropKey::Ident(n) = &key
                && n.starts_with("@@#")
            {
                let accessor =
                    matches!(kind, MethodKind::Get | MethodKind::Set).then_some((kind, is_static));
                if let Some(before) = private.insert(n.clone(), accessor) {
                    let paired = matches!((&before, &accessor),
                        (Some((a, s)), Some((b, t))) if a != b && s == t);
                    if !paired {
                        return Err(self.error("this private name is already declared"));
                    }
                    private.insert(n.clone(), None);
                }
            }
            if kind == MethodKind::Method
                && !is_async
                && !is_generator
                && !self.at_punct(Punct::LParen)
            {
                let value = if self.eat_punct(Punct::Assign) {
                    let outer = core::mem::replace(&mut self.field_value, true);
                    let context = self.enter_function(true);
                    let value = self.parse_assignment();
                    self.leave_function(context);
                    self.field_value = outer;
                    value?
                } else {
                    Expr::Ident(String::from("undefined"))
                };
                // shortcut: `accessor x` (decorators proposal) stays two fields.
                if !matches!(&key, PropKey::Ident(n) if n == "accessor")
                    && !self.at_punct(Punct::Semicolon)
                    && !self.at_punct(Punct::RBrace)
                    && !self.peek().nl_before
                {
                    return Err(self.error("expected `;` after a field"));
                }
                let property = match key.clone() {
                    // Computed, so that defining a private field is not
                    // taken for a write to one that must already be there.
                    PropKey::Ident(name) if name.starts_with("@@#") => {
                        MemberProperty::Computed(Box::new(Expr::Str(name)))
                    }
                    PropKey::Ident(name) => MemberProperty::Named(name),
                    PropKey::Str(text) => MemberProperty::Computed(Box::new(Expr::Str(text))),
                    PropKey::Number(n) => MemberProperty::Computed(Box::new(Expr::Number(n))),
                    // shortcut: a computed field name is evaluated per object.
                    PropKey::Computed(expr) => MemberProperty::Computed(expr),
                };
                let assign = Stmt::Expr(Expr::Assign {
                    op: AssignOp::Assign,
                    target: Box::new(Expr::Member {
                        object: Box::new(Expr::This),
                        property,
                        optional: false,
                    }),
                    value: Box::new(value),
                });
                members.push(class_initialiser(is_static, key, alloc::vec![assign]));
                continue;
            }
            let constructor = !is_static && matches!(&key, PropKey::Ident(n) if n == "constructor");
            let outer = core::mem::replace(&mut self.super_call, derived && constructor);
            let function = self.parse_method_function(is_async, is_generator);
            self.super_call = outer;
            let function = function?;
            if kind == MethodKind::Get && !function.params.is_empty() {
                return Err(self.error("getter takes no parameters"));
            }
            if kind == MethodKind::Set
                && (function.params.len() != 1
                    || matches!(function.params.first(), Some(Pattern::Rest(_))))
            {
                return Err(self.error("setter takes one parameter"));
            }
            if !is_static
                && let PropKey::Ident(ref n) = key
                && n == "constructor"
            {
                kind = MethodKind::Constructor;
            }
            members.push(ClassMember {
                is_static,
                kind,
                key,
                function: Box::new(function),
            });
        }
        let outside = self.private_uses.split_off(uses);
        self.private_uses
            .extend(outside.into_iter().filter(|n| !private.contains_key(n)));
        self.private_scopes.pop();
        self.strict = strict;
        self.expect_punct(Punct::RBrace)?;
        Ok(Class {
            span: self.span_from(start),
            name,
            super_class,
            members,
        })
    }

    fn starts_property_key(&self, offset: usize) -> bool {
        matches!(
            &self.at(offset).kind,
            TokenKind::Ident(_)
                | TokenKind::Keyword(_)
                | TokenKind::Str(_)
                | TokenKind::Number(_)
                | TokenKind::BigInt(_)
                | TokenKind::Punct(Punct::LBracket)
        )
    }

    /// `#x` names a class member, not a property of a literal or a pattern.
    fn check_not_private(&self, key: &PropKey) -> Result<(), JsError> {
        match key {
            PropKey::Ident(n) if n.starts_with("@@#") => {
                Err(self.error("a private name is not allowed here"))
            }
            _ => Ok(()),
        }
    }

    fn parse_property_key(&mut self) -> Result<PropKey, JsError> {
        let kind = self.current_kind();
        match kind {
            TokenKind::Ident(name) | TokenKind::Reserved(name) => {
                self.bump();
                Ok(PropKey::Ident(name))
            }
            TokenKind::Keyword(keyword) => {
                self.bump();
                Ok(PropKey::Ident(String::from(keyword.as_str())))
            }
            TokenKind::Str(value) => {
                self.bump();
                Ok(PropKey::Str(value))
            }
            TokenKind::Number(value) => {
                self.bump();
                Ok(PropKey::Number(value))
            }
            TokenKind::BigInt(big) => {
                self.bump();
                Ok(PropKey::Str(crate::bigint::to_radix(&big, 10)))
            }
            TokenKind::Punct(Punct::LBracket) => {
                self.bump();
                let expr = self.parse_assignment()?;
                self.expect_punct(Punct::RBracket)?;
                Ok(PropKey::Computed(Box::new(expr)))
            }
            _ => Err(self.error("expected a property key")),
        }
    }

    // ---------------------------------------------------------------- functions

    /// The source from token `start` up to here.
    fn span_from(&self, start: usize) -> Range<usize> {
        let end = self.pos.saturating_sub(1).max(start);
        self.tokens[start].span.start as usize..self.tokens[end].span.end as usize
    }

    /// A function that is not an arrow has its own `super` and `new.target`.
    fn enter_function(&mut self, method: bool) -> (bool, bool, bool) {
        (
            core::mem::replace(&mut self.super_call, false),
            core::mem::replace(&mut self.super_property, method),
            core::mem::replace(&mut self.new_target, true),
        )
    }

    fn leave_function(&mut self, outer: (bool, bool, bool)) {
        (self.super_call, self.super_property, self.new_target) = outer;
    }

    fn parse_function_decl(&mut self, is_async: bool) -> Result<Function, JsError> {
        let start = self.pos - usize::from(is_async);
        self.expect_kw(Keyword::Function)?;
        self.functions += 1;
        let is_generator = self.eat_punct(Punct::Star);
        let name = if let TokenKind::Ident(n) = self.current_kind() {
            self.bump();
            n
        } else {
            return Err(self.error("a function declaration needs a name"));
        };
        self.check_name(&name, true)?;
        let outer = self.enter_function(false);
        let parts = self.function_parts(is_generator, is_async);
        self.leave_function(outer);
        let (params, body) = parts?;
        if crate::compiler::has_use_strict(&body) {
            let prev = core::mem::replace(&mut self.strict, true);
            let res = self.check_name(&name, true);
            self.strict = prev;
            res?;
        }
        let lazy = self.lazy_names(start);
        let body = self.shed(start, lazy.is_some(), Some(&name), body);
        Ok(Function {
            span: self.span_from(start),
            name: Some(name),
            params,
            body: FunctionBody::Block(body),
            is_arrow: false,
            is_async,
            is_generator,
            lazy,
        })
    }

    fn parse_function_expr(&mut self, is_async: bool) -> Result<Function, JsError> {
        let start = self.pos - usize::from(is_async);
        self.expect_kw(Keyword::Function)?;
        self.functions += 1;
        let is_generator = self.eat_punct(Punct::Star);
        let name = if let TokenKind::Ident(n) = self.current_kind() {
            self.bump();
            Some(n)
        } else if !is_generator && !self.strict && self.at_kw(Keyword::Yield) {
            // A plain function expression names itself, outside any generator.
            self.bump();
            Some(String::from("yield"))
        } else {
            None
        };
        if let Some(name) = &name {
            self.check_name(name, true)?;
            if is_generator && name == "yield" {
                return Err(self.error("`yield` cannot name a generator"));
            }
            if is_async && name == "await" {
                return Err(self.error("`await` cannot name an async function"));
            }
        }
        let outer = self.enter_function(false);
        let parts = self.function_parts(is_generator, is_async);
        self.leave_function(outer);
        let (params, body) = parts?;
        if let Some(name) = &name
            && crate::compiler::has_use_strict(&body)
        {
            let prev = core::mem::replace(&mut self.strict, true);
            let res = self.check_name(name, true);
            self.strict = prev;
            res?;
        }
        let lazy = self.lazy_names(start);
        let body = self.shed(start, lazy.is_some(), name.as_ref(), body);
        Ok(Function {
            span: self.span_from(start),
            name,
            params,
            body: FunctionBody::Block(body),
            is_arrow: false,
            is_async,
            is_generator,
            lazy,
        })
    }

    /// The names in the function whose first token is `start`, if it may be
    /// compiled on its first call: long enough to be worth it, not called where
    /// it stands, and with nothing that needs the code around it (`eval`,
    /// private names).
    fn lazy_names(&mut self, start: usize) -> Option<Rc<[Rc<str>]>> {
        let span = self.span_from(start);
        let called_at_once = start.checked_sub(1).is_some_and(|i| {
            matches!(
                self.tokens[i].kind,
                TokenKind::Punct(Punct::LParen | Punct::Not)
            )
        });
        if span.len() < LAZY_BYTES
            || called_at_once
            || self.evals.iter().any(|at| span.contains(at))
            || self.source[span.clone()].contains('#')
        {
            return None;
        }
        // The functions inside that were scanned already are not scanned again.
        let mut inside = Vec::new();
        while self.scanned.last().is_some_and(|child| child.0 >= start) {
            inside.extend(self.scanned.pop());
        }
        inside.sort_unstable_by_key(|child| child.0);
        let mut names = BTreeSet::new();
        let mut children = inside.iter().peekable();
        let mut at = start;
        while at < self.pos {
            if let Some(child) = children.next_if(|child| child.0 <= at) {
                names.extend(child.2.iter().cloned());
                at = at.max(child.1);
                continue;
            }
            match &self.tokens[at].kind {
                TokenKind::Ident(name) => {
                    names.insert(self.interned.of(name));
                }
                TokenKind::Keyword(Keyword::Let) => {
                    names.insert(self.interned.of("let"));
                }
                TokenKind::Keyword(Keyword::Yield) => {
                    names.insert(self.interned.of("yield"));
                }
                TokenKind::Keyword(Keyword::Await) => {
                    names.insert(self.interned.of("await"));
                }
                // `import.meta` and `import()` read names of the module's own.
                TokenKind::Keyword(Keyword::Import) => {
                    names.insert(self.interned.of("@@meta"));
                    names.insert(self.interned.of("@@import"));
                }
                _ => {}
            }
            at += 1;
        }
        let names: Rc<[Rc<str>]> = names.into_iter().collect();
        self.scanned.push((start, self.pos, names.clone()));
        Some(names)
    }

    fn check_jump(&self, label: Option<&str>, is_continue: bool) -> Result<(), JsError> {
        let found = self.targets.iter().any(|(name, looping)| match label {
            Some(label) => name.as_deref() == Some(label) && (*looping || !is_continue),
            None => name.is_none() && (*looping || !is_continue),
        });
        match found {
            true => Ok(()),
            false => Err(self.error("`break` or `continue` with nowhere to go")),
        }
    }

    /// Drops the statements of a function that will be parsed again on its
    /// first call, keeping what says whether it is strict.
    fn shed(
        &self,
        start: usize,
        lazy: bool,
        name: Option<&String>,
        mut body: Vec<Stmt>,
    ) -> Vec<Stmt> {
        let start = self.span_from(start).start;
        if lazy
            && self.shed.is_some_and(|keep| keep != start)
            && !matches!(name.map(String::as_str), Some("yield" | "await"))
        {
            body.truncate(usize::from(crate::compiler::has_use_strict(&body)));
            body.shrink_to_fit();
        }
        body
    }

    fn parse_method_function(
        &mut self,
        is_async: bool,
        is_generator: bool,
    ) -> Result<Function, JsError> {
        let start = self.member;
        self.functions += 1;
        let call = self.super_call;
        let outer = self.enter_function(true);
        self.super_call = call;
        let parts = self.function_parts(is_generator, is_async);
        self.leave_function(outer);
        let (params, body) = parts?;
        self.check_params(&params, &body, true)?;
        Ok(Function {
            span: self.span_from(start),
            name: None,
            params,
            body: FunctionBody::Block(body),
            is_arrow: false,
            is_async,
            is_generator,
            lazy: None,
        })
    }

    fn parse_params(&mut self) -> Result<Vec<Pattern>, JsError> {
        self.expect_punct(Punct::LParen)?;
        let mut params = Vec::new();
        while !self.at_punct(Punct::RParen) {
            if self.eat_punct(Punct::Ellipsis) {
                params.push(Pattern::Rest(Box::new(self.parse_binding_target()?)));
                if self.at_punct(Punct::Comma) {
                    return Err(self.error("a rest parameter comes last"));
                }
            } else {
                params.push(self.parse_binding_pattern()?);
            }
            if !self.eat_punct(Punct::Comma) {
                break;
            }
        }
        self.expect_punct(Punct::RParen)?;
        Ok(params)
    }

    fn parse_arrow_body(&mut self, is_async: bool) -> Result<FunctionBody, JsError> {
        self.functions += 1;
        let awaiting = if is_async {
            Await::Keyword
        } else {
            self.awaiting
        };
        let targets = core::mem::take(&mut self.targets);
        let body = self.within(self.generator, awaiting, |parser| {
            if parser.at_punct(Punct::LBrace) {
                parser.directive(1);
                Ok(FunctionBody::Block(parser.parse_body()?))
            } else {
                Ok(FunctionBody::Expr(Box::new(parser.parse_assignment()?)))
            }
        });
        self.targets = targets;
        body
    }

    /// Whether the `)` matching the `(` here has a `=>` after it, on its line.
    fn arrow_follows(&self) -> bool {
        let Ok(pair) = self.parens.binary_search_by_key(&self.pos, |pair| pair.0) else {
            return false;
        };
        self.tokens
            .get(self.parens[pair].1 + 1)
            .is_some_and(|next| {
                matches!(next.kind, TokenKind::Punct(Punct::Arrow)) && !next.nl_before
            })
    }

    /// Recognise an arrow function at the current position, or leave it there.
    fn try_parse_arrow(&mut self) -> Result<Option<Expr>, JsError> {
        let start = self.pos;

        if let TokenKind::Ident(name) = self.current_kind() {
            // `x => …`
            if matches!(&self.at(1).kind, TokenKind::Punct(Punct::Arrow)) && !self.at(1).nl_before {
                self.pos += 2;
                let params = vec![Pattern::Ident(name)];
                let body = self.parse_arrow_body(false)?;
                if let FunctionBody::Block(stmts) = &body {
                    self.check_params(&params, stmts, true)?;
                } else {
                    self.check_params(&params, &[], true)?;
                }
                return Ok(Some(Expr::Function(Box::new(Function {
                    span: self.span_from(start),
                    name: None,
                    params,
                    body,
                    is_arrow: true,
                    is_async: false,
                    is_generator: false,
                    lazy: None,
                }))));
            }
            // `async x => …`
            if name == "async"
                && !self.at(1).nl_before
                && let TokenKind::Ident(param) = self.at(1).kind.clone()
                && matches!(&self.at(2).kind, TokenKind::Punct(Punct::Arrow))
                && !self.at(2).nl_before
            {
                self.pos += 3;
                let body = self.parse_arrow_body(true)?;
                return Ok(Some(Expr::Function(Box::new(Function {
                    span: self.span_from(start),
                    name: None,
                    params: vec![Pattern::Ident(param)],
                    body,
                    is_arrow: true,
                    is_async: true,
                    is_generator: false,
                    lazy: None,
                }))));
            }
        }

        // `( … ) => …` and `async ( … ) => …`
        let mut is_async = false;
        if self.at_ident("async")
            && !self.at(1).nl_before
            && matches!(&self.at(1).kind, TokenKind::Punct(Punct::LParen))
        {
            is_async = true;
            self.bump();
        }
        if self.at_punct(Punct::LParen) && self.arrow_follows() {
            let params = self.parse_params()?;
            self.bump();
            let body = self.parse_arrow_body(is_async)?;
            if let FunctionBody::Block(statements) = &body {
                self.check_params(&params, statements, true)?;
            } else {
                self.check_params(&params, &[], true)?;
            }
            return Ok(Some(Expr::Function(Box::new(Function {
                span: self.span_from(start),
                name: None,
                params,
                body,
                is_arrow: true,
                is_async,
                is_generator: false,
                lazy: None,
            }))));
        }

        self.pos = start;
        Ok(None)
    }

    // ----------------------------------------------------------------- patterns

    fn parse_binding_pattern(&mut self) -> Result<Pattern, JsError> {
        let mut pattern = self.parse_binding_target()?;
        if self.eat_punct(Punct::Assign) {
            let value = self.parse_assignment()?;
            pattern = Pattern::Default {
                target: Box::new(pattern),
                value: Box::new(value),
            };
        }
        Ok(pattern)
    }

    fn parse_binding_target(&mut self) -> Result<Pattern, JsError> {
        self.descend()?;
        match self.current_kind() {
            TokenKind::Ident(name) => {
                self.check_name(&name, true)?;
                self.bump();
                Ok(Pattern::Ident(name))
            }
            TokenKind::Punct(Punct::LBracket) => {
                self.bump();
                let mut elements = Vec::new();
                while !self.at_punct(Punct::RBracket) {
                    if self.at_punct(Punct::Comma) {
                        self.bump();
                        elements.push(None);
                        continue;
                    }
                    if self.eat_punct(Punct::Ellipsis) {
                        elements.push(Some(Pattern::Rest(Box::new(self.parse_binding_target()?))));
                        if !self.at_punct(Punct::RBracket) {
                            return Err(self.error("a rest element comes last"));
                        }
                    } else {
                        elements.push(Some(self.parse_binding_pattern()?));
                    }
                    if !self.eat_punct(Punct::Comma) {
                        break;
                    }
                }
                self.expect_punct(Punct::RBracket)?;
                Ok(Pattern::Array(elements))
            }
            TokenKind::Punct(Punct::LBrace) => {
                self.bump();
                let mut props = Vec::new();
                while !self.at_punct(Punct::RBrace) {
                    if self.eat_punct(Punct::Ellipsis) {
                        if let TokenKind::Ident(name) = self.current_kind() {
                            self.bump();
                            props.push(ObjectPatternProp::Rest(name));
                            if !self.at_punct(Punct::RBrace) {
                                return Err(self.error("a rest element comes last"));
                            }
                        } else {
                            return Err(self.error("a rest pattern needs a name"));
                        }
                    } else {
                        let key = self.parse_property_key()?;
                        self.check_not_private(&key)?;
                        self.check_not_private(&key)?;
                        if self.eat_punct(Punct::Colon) {
                            let value = self.parse_binding_pattern()?;
                            props.push(ObjectPatternProp::Key { key, value });
                        } else if let PropKey::Ident(name) = key {
                            let default = if self.eat_punct(Punct::Assign) {
                                Some(Box::new(self.parse_assignment()?))
                            } else {
                                None
                            };
                            self.check_shorthand(&name)?;
                            props.push(ObjectPatternProp::Shorthand { name, default });
                        } else {
                            return Err(self.error("expected `:` in object pattern"));
                        }
                    }
                    if !self.eat_punct(Punct::Comma) {
                        break;
                    }
                }
                self.expect_punct(Punct::RBrace)?;
                Ok(Pattern::Object(props))
            }
            _ => Err(self.error("expected a binding pattern")),
        }
    }

    // -------------------------------------------------------------- expressions

    fn parse_expression(&mut self) -> Result<Expr, JsError> {
        let first = self.parse_assignment()?;
        if !self.at_punct(Punct::Comma) {
            return Ok(first);
        }
        let mut expressions = vec![first];
        while self.eat_punct(Punct::Comma) {
            expressions.push(self.parse_assignment()?);
        }
        Ok(Expr::Sequence(expressions))
    }

    fn parse_expression_no_in(&mut self) -> Result<Expr, JsError> {
        let saved = self.no_in;
        self.no_in = true;
        let result = self.parse_expression();
        self.no_in = saved;
        result
    }

    fn parse_assignment_no_in(&mut self) -> Result<Expr, JsError> {
        let saved = self.no_in;
        self.no_in = true;
        let result = self.parse_assignment();
        self.no_in = saved;
        result
    }

    /// Refuses source that would overflow the stack.
    fn descend(&self) -> Result<(), JsError> {
        if crate::stack_mark() < self.stack {
            return Err(self.error(crate::TOO_DEEP));
        }
        Ok(())
    }

    /// One more node over the last one, in a loop.
    fn link(&mut self) -> Result<(), JsError> {
        self.links += 1;
        if !crate::chain_fits(self.links, self.stack) {
            return Err(self.error(crate::TOO_DEEP));
        }
        Ok(())
    }

    fn parse_assignment(&mut self) -> Result<Expr, JsError> {
        if matches!(self.peek().kind, TokenKind::Keyword(Keyword::Yield)) {
            self.yield_at = self.pos;
        }
        self.descend()?;
        // `links` ends as the longest chain inside, not the sum of them.
        let outer = core::mem::take(&mut self.links);
        let expr = self.parse_assignment_here();
        self.links = self.links.max(outer);
        expr
    }

    fn parse_assignment_here(&mut self) -> Result<Expr, JsError> {
        if let Some(arrow) = self.try_parse_arrow()? {
            return Ok(arrow);
        }
        let left = self.parse_conditional()?;
        self.finish_assignment(left)
    }

    fn finish_assignment(&mut self, left: Expr) -> Result<Expr, JsError> {
        let left_paren = self.last_was_paren;
        let rest_comma = self.rest_trailing_comma;
        if let Some(op) = self.assign_op() {
            self.bump();
            let value = self.parse_assignment()?;
            if op != AssignOp::Assign && !left.is_simple_target() {
                return Err(self.error("invalid assignment target"));
            }
            if op == AssignOp::Assign && !left.is_simple_target() && !left.is_destructuring_target()
            {
                return Err(self.error("invalid assignment target"));
            }
            if left.is_destructuring_target() && (left_paren || rest_comma) {
                return Err(self.error("invalid destructuring assignment target"));
            }
            self.check_target(&left)?;
            self.last_was_paren = false;
            self.rest_trailing_comma = false;
            return Ok(Expr::Assign {
                op,
                target: Box::new(left),
                value: Box::new(value),
            });
        }
        Ok(left)
    }

    /// What may be assigned to, down through a destructuring pattern.
    fn check_target(&self, target: &Expr) -> Result<(), JsError> {
        match target {
            Expr::Ident(name) if self.strict && (name == "eval" || name == "arguments") => {
                Err(self.error("`eval` and `arguments` cannot be assigned"))
            }
            Expr::Ident(_) | Expr::Member { .. } => Ok(()),
            Expr::Assign {
                op: AssignOp::Assign,
                target,
                ..
            } => self.check_target(target),
            Expr::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    match item {
                        Some(Expr::Spread(e)) if i + 1 == items.len() => {
                            if matches!(**e, Expr::Assign { .. }) {
                                return Err(self.error("a rest element has no default"));
                            }
                            self.check_target(e)?;
                        }
                        Some(Expr::Spread(_)) => {
                            return Err(self.error("a rest element comes last"));
                        }
                        Some(e) => self.check_target(e)?,
                        None => {}
                    }
                }
                Ok(())
            }
            Expr::Object(props) => {
                for (i, prop) in props.iter().enumerate() {
                    match prop {
                        ObjectProp::KeyValue { value, .. }
                        | ObjectProp::CoverInit { value, .. } => self.check_target(value)?,
                        ObjectProp::Shorthand(name) => {
                            self.check_target(&Expr::Ident(name.clone()))?;
                        }
                        ObjectProp::Spread(e)
                            if i + 1 == props.len()
                                && matches!(e, Expr::Ident(_) | Expr::Member { .. }) =>
                        {
                            self.check_target(e)?;
                        }
                        _ => return Err(self.error("invalid destructuring target")),
                    }
                }
                Ok(())
            }
            _ => Err(self.error("invalid assignment target")),
        }
    }

    fn assign_op(&self) -> Option<AssignOp> {
        let punct = match &self.peek().kind {
            TokenKind::Punct(p) => *p,
            _ => return None,
        };
        Some(match punct {
            Punct::Assign => AssignOp::Assign,
            Punct::AddAssign => AssignOp::Add,
            Punct::SubAssign => AssignOp::Sub,
            Punct::MulAssign => AssignOp::Mul,
            Punct::DivAssign => AssignOp::Div,
            Punct::ModAssign => AssignOp::Mod,
            Punct::PowAssign => AssignOp::Pow,
            Punct::ShlAssign => AssignOp::Shl,
            Punct::ShrAssign => AssignOp::Shr,
            Punct::UShrAssign => AssignOp::UShr,
            Punct::AndAssign => AssignOp::BitAnd,
            Punct::OrAssign => AssignOp::BitOr,
            Punct::XorAssign => AssignOp::BitXor,
            Punct::LogicalAndAssign => AssignOp::LogicalAnd,
            Punct::LogicalOrAssign => AssignOp::LogicalOr,
            Punct::NullishAssign => AssignOp::Nullish,
            _ => return None,
        })
    }

    /// `a ? b : c ? d : e` is read and built in loops, like `else if`.
    fn parse_conditional(&mut self) -> Result<Expr, JsError> {
        // The arms are siblings in height: each test starts counting afresh.
        let before = self.links;
        let mut last = self.parse_binary(1)?;
        let mut peak = self.links;
        let mut arms = Vec::new();
        while self.eat_punct(Punct::Question) {
            if !crate::chain_fits(arms.len() + 1, self.stack) {
                return Err(self.error(crate::TOO_DEEP));
            }
            self.links = before;
            let consequent = self.parse_assignment()?;
            self.expect_punct(Punct::Colon)?;
            arms.push((last, consequent));
            if let Some(arrow) = self.try_parse_arrow()? {
                last = arrow;
                break;
            }
            if matches!(self.peek().kind, TokenKind::Keyword(Keyword::Yield)) {
                self.yield_at = self.pos;
            }
            last = self.parse_binary(1)?;
            peak = peak.max(self.links);
            if !self.at_punct(Punct::Question) {
                last = self.finish_assignment(last)?;
                break;
            }
        }
        self.links = self.links.max(peak);
        while let Some((test, consequent)) = arms.pop() {
            last = Expr::Conditional {
                test: Box::new(test),
                consequent: Box::new(consequent),
                alternate: Box::new(last),
            };
        }
        Ok(last)
    }

    fn binary_op(&self) -> Option<(u8, bool, BinaryOp)> {
        match &self.peek().kind {
            TokenKind::Punct(p) => Some(match p {
                Punct::Nullish => (1, false, BinaryOp::Nullish),
                Punct::LogicalOr => (2, false, BinaryOp::LogicalOr),
                Punct::LogicalAnd => (3, false, BinaryOp::LogicalAnd),
                Punct::BitOr => (4, false, BinaryOp::BitOr),
                Punct::BitXor => (5, false, BinaryOp::BitXor),
                Punct::BitAnd => (6, false, BinaryOp::BitAnd),
                Punct::Eq => (7, false, BinaryOp::Eq),
                Punct::Ne => (7, false, BinaryOp::Ne),
                Punct::StrictEq => (7, false, BinaryOp::StrictEq),
                Punct::StrictNe => (7, false, BinaryOp::StrictNe),
                Punct::Lt => (8, false, BinaryOp::Lt),
                Punct::Gt => (8, false, BinaryOp::Gt),
                Punct::Le => (8, false, BinaryOp::Le),
                Punct::Ge => (8, false, BinaryOp::Ge),
                Punct::Shl => (9, false, BinaryOp::Shl),
                Punct::Shr => (9, false, BinaryOp::Shr),
                Punct::UShr => (9, false, BinaryOp::UShr),
                Punct::Plus => (10, false, BinaryOp::Add),
                Punct::Minus => (10, false, BinaryOp::Sub),
                Punct::Star => (11, false, BinaryOp::Mul),
                Punct::Slash => (11, false, BinaryOp::Div),
                Punct::Percent => (11, false, BinaryOp::Mod),
                Punct::StarStar => (12, true, BinaryOp::Pow),
                _ => return None,
            }),
            TokenKind::Keyword(Keyword::In) if !self.no_in => Some((8, false, BinaryOp::In)),
            TokenKind::Keyword(Keyword::Instanceof) => Some((8, false, BinaryOp::Instanceof)),
            _ => None,
        }
    }

    fn parse_binary(&mut self, min_precedence: u8) -> Result<Expr, JsError> {
        let mut left = self.parse_unary()?;
        let mut left_paren = self.last_was_paren;
        while let Some((precedence, right_associative, op)) = self.binary_op() {
            if precedence < min_precedence {
                break;
            }
            if op == BinaryOp::Nullish
                && !left_paren
                && matches!(
                    left,
                    Expr::Binary {
                        op: BinaryOp::LogicalAnd | BinaryOp::LogicalOr,
                        ..
                    }
                )
            {
                return Err(self.error("cannot mix `??` with `&&` or `||` without parentheses"));
            }
            if matches!(op, BinaryOp::LogicalAnd | BinaryOp::LogicalOr)
                && !left_paren
                && matches!(
                    left,
                    Expr::Binary {
                        op: BinaryOp::Nullish,
                        ..
                    }
                )
            {
                return Err(self.error("cannot mix `??` with `&&` or `||` without parentheses"));
            }
            self.bump();
            let next_minimum = if right_associative {
                precedence
            } else {
                precedence + 1
            };
            let right = self.parse_binary(next_minimum)?;
            let right_paren = self.last_was_paren;
            if op == BinaryOp::Nullish
                && !right_paren
                && matches!(
                    right,
                    Expr::Binary {
                        op: BinaryOp::LogicalAnd | BinaryOp::LogicalOr,
                        ..
                    }
                )
            {
                return Err(self.error("cannot mix `??` with `&&` or `||` without parentheses"));
            }
            self.link()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
            left_paren = false;
            self.last_was_paren = false;
        }
        Ok(left)
    }

    fn check_update_target(&self, expr: &Expr) -> Result<(), JsError> {
        if !expr.is_simple_target() {
            return Err(self.error("invalid left side of `++`/`--`"));
        }
        if self.strict && matches!(expr, Expr::Ident(n) if n == "eval" || n == "arguments") {
            return Err(self.error("strict code cannot modify `eval` or `arguments`"));
        }
        Ok(())
    }

    fn parse_unary(&mut self) -> Result<Expr, JsError> {
        self.descend()?;
        let op = match &self.peek().kind {
            TokenKind::Punct(Punct::Not) => Some(UnaryOp::Not),
            TokenKind::Punct(Punct::BitNot) => Some(UnaryOp::BitNot),
            TokenKind::Punct(Punct::Plus) => Some(UnaryOp::Plus),
            TokenKind::Punct(Punct::Minus) => Some(UnaryOp::Minus),
            TokenKind::Keyword(Keyword::Typeof) => Some(UnaryOp::Typeof),
            TokenKind::Keyword(Keyword::Void) => Some(UnaryOp::Void),
            TokenKind::Keyword(Keyword::Delete) => Some(UnaryOp::Delete),
            _ => None,
        };
        if let Some(op) = op {
            self.bump();
            let arg = self.parse_unary()?;
            if self.at_punct(Punct::StarStar) {
                return Err(self.error("unary expression cannot be the base of `**`"));
            }
            if op == UnaryOp::Delete && self.strict && matches!(arg, Expr::Ident(_)) {
                return Err(self.error("strict code cannot delete a name"));
            }
            if op == UnaryOp::Delete
                && matches!(&arg, Expr::Member { property: MemberProperty::Named(n), .. }
                    if n.starts_with("@@#"))
            {
                return Err(self.error("a private member cannot be deleted"));
            }
            self.last_was_paren = false;
            return Ok(Expr::Unary {
                op,
                arg: Box::new(arg),
            });
        }
        if self.at_punct(Punct::Inc) || self.at_punct(Punct::Dec) {
            let op = if self.at_punct(Punct::Inc) {
                UpdateOp::Inc
            } else {
                UpdateOp::Dec
            };
            self.bump();
            let arg = self.parse_unary()?;
            self.check_update_target(&arg)?;
            self.last_was_paren = false;
            return Ok(Expr::Update {
                op,
                prefix: true,
                arg: Box::new(arg),
            });
        }
        if self.at_kw(Keyword::Await) {
            if self.static_block {
                return Err(self.error("`await` is not allowed in a static block"));
            }
            self.bump();
            self.saw_await = true;
            let arg = self.parse_unary()?;
            if self.at_punct(Punct::StarStar) {
                return Err(self.error("`await` cannot be the base of `**`"));
            }
            self.last_was_paren = false;
            return Ok(Expr::Await(Box::new(arg)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, JsError> {
        let mut expr = self.parse_primary()?;
        let mut chain = false;
        loop {
            self.link()?;
            if self.at_punct(Punct::Dot) {
                self.bump();
                let name = self.expect_property_name()?;
                expr = Expr::Member {
                    object: Box::new(expr),
                    property: MemberProperty::Named(name),
                    optional: false,
                };
            } else if self.at_punct(Punct::LBracket) {
                self.bump();
                let index = self.parse_expression()?;
                self.expect_punct(Punct::RBracket)?;
                expr = Expr::Member {
                    object: Box::new(expr),
                    property: MemberProperty::Computed(Box::new(index)),
                    optional: false,
                };
            } else if self.at_punct(Punct::LParen) {
                if matches!(&expr, Expr::Ident(name) if name == "eval") {
                    self.evals.push(self.peek().span.start as usize);
                }
                let args = self.parse_arguments()?;
                expr = Expr::Call {
                    callee: Box::new(expr),
                    args,
                    optional: false,
                };
            } else if self.at_punct(Punct::OptChain) {
                self.bump();
                chain = true;
                if self.at_punct(Punct::LParen) {
                    let args = self.parse_arguments()?;
                    expr = Expr::Call {
                        callee: Box::new(expr),
                        args,
                        optional: true,
                    };
                } else if self.at_punct(Punct::LBracket) {
                    self.bump();
                    let index = self.parse_expression()?;
                    self.expect_punct(Punct::RBracket)?;
                    expr = Expr::Member {
                        object: Box::new(expr),
                        property: MemberProperty::Computed(Box::new(index)),
                        optional: true,
                    };
                } else {
                    let name = self.expect_property_name()?;
                    expr = Expr::Member {
                        object: Box::new(expr),
                        property: MemberProperty::Named(name),
                        optional: true,
                    };
                }
            } else if matches!(&self.peek().kind, TokenKind::Template { head: true, .. }) {
                if chain {
                    return Err(self.error("tagged template cannot follow an optional chain"));
                }
                let template = self.parse_template()?;
                self.last_was_paren = false;
                expr = Expr::TaggedTemplate {
                    tag: Box::new(expr),
                    template: Box::new(template),
                };
            } else if self.at_punct(Punct::Inc) && !self.peek().nl_before {
                self.bump();
                if chain {
                    return Err(self.error("invalid left side of `++`"));
                }
                self.check_update_target(&expr)?;
                self.last_was_paren = false;
                expr = Expr::Update {
                    op: UpdateOp::Inc,
                    prefix: false,
                    arg: Box::new(expr),
                };
            } else if self.at_punct(Punct::Dec) && !self.peek().nl_before {
                self.bump();
                if chain {
                    return Err(self.error("invalid left side of `--`"));
                }
                self.check_update_target(&expr)?;
                self.last_was_paren = false;
                expr = Expr::Update {
                    op: UpdateOp::Dec,
                    prefix: false,
                    arg: Box::new(expr),
                };
            } else {
                break;
            }
            self.last_was_paren = false;
        }
        self.links -= 1;
        Ok(if chain {
            Expr::Chain(Box::new(expr))
        } else {
            expr
        })
    }

    fn parse_arguments(&mut self) -> Result<Vec<Argument>, JsError> {
        self.allowing_in(|parser| {
            parser.expect_punct(Punct::LParen)?;
            let mut args = Vec::new();
            while !parser.at_punct(Punct::RParen) {
                if parser.eat_punct(Punct::Ellipsis) {
                    args.push(Argument::Spread(parser.parse_assignment()?));
                } else {
                    args.push(Argument::Expr(parser.parse_assignment()?));
                }
                if !parser.eat_punct(Punct::Comma) {
                    break;
                }
            }
            parser.expect_punct(Punct::RParen)?;
            Ok(args)
        })
    }

    fn parse_primary(&mut self) -> Result<Expr, JsError> {
        self.last_was_paren = false;
        self.rest_trailing_comma = false;
        if self.strict {
            let token = self.peek();
            let text = &self.source[token.span.start as usize..token.span.end as usize];
            let bytes = text.as_bytes();
            if match token.kind {
                TokenKind::Number(_) => {
                    bytes.first() == Some(&b'0') && bytes.get(1).is_some_and(u8::is_ascii_digit)
                }
                TokenKind::Str(_) => bad_escape(text),
                _ => false,
            } {
                return Err(self.error("strict code has no octal literals or escapes"));
            }
        }
        let kind = self.current_kind();
        match kind {
            TokenKind::Number(value) => {
                self.bump();
                Ok(Expr::Number(value))
            }
            TokenKind::BigInt(value) => {
                self.bump();
                Ok(Expr::BigInt(*value))
            }
            TokenKind::Str(value) => {
                self.bump();
                Ok(Expr::Str(value))
            }
            TokenKind::Regex { pattern, flags } => {
                let (pattern, flags) = (*pattern, *flags);
                self.bump();
                if let Err(why) = crate::regex::Regex::within(&pattern, &flags, self.stack) {
                    return Err(self.error(&why));
                }
                Ok(Expr::Regex { pattern, flags })
            }
            TokenKind::Template { .. } => {
                let template = self.parse_template()?;
                // Only a tag may be given what has no value.
                if template.raws.iter().any(|raw| bad_escape(raw)) {
                    return Err(self.error("invalid escape in a template"));
                }
                Ok(Expr::Template(Box::new(template)))
            }
            TokenKind::Ident(name) => {
                self.check_name(&name, false)?;
                if self.field_value && name == "arguments" {
                    return Err(self.error("`arguments` in a field initialiser"));
                }
                let line_break = self.at(1).nl_before;
                let raw_ident =
                    &self.source[self.peek().span.start as usize..self.peek().span.end as usize];
                let unescaped_async = raw_ident == "async";
                self.bump();
                if unescaped_async && !line_break && self.at_kw(Keyword::Function) {
                    let function = self.parse_function_expr(true)?;
                    return Ok(Expr::Function(Box::new(function)));
                }
                // `#name in obj` asks for the private member itself.
                if name.starts_with("@@#") && self.at_kw(Keyword::In) {
                    return Ok(Expr::Str(name));
                }
                Ok(Expr::Ident(name))
            }
            TokenKind::Keyword(Keyword::This) => {
                self.bump();
                Ok(Expr::This)
            }
            TokenKind::Keyword(Keyword::Super) => {
                self.bump();
                if self.at_punct(Punct::LParen) && !self.super_call {
                    return Err(self.error("`super()` outside a derived constructor"));
                }
                if !self.at_punct(Punct::LParen) && !self.super_property {
                    return Err(self.error("`super` outside a method"));
                }
                if self.at_punct(Punct::Dot)
                    && matches!(&self.at(1).kind, TokenKind::Ident(n) if n.starts_with("@@#"))
                {
                    return Err(self.error("`super` has no private members"));
                }
                Ok(Expr::Super)
            }
            TokenKind::Keyword(Keyword::True) => {
                self.bump();
                Ok(Expr::Bool(true))
            }
            TokenKind::Keyword(Keyword::False) => {
                self.bump();
                Ok(Expr::Bool(false))
            }
            TokenKind::Keyword(Keyword::Null) => {
                self.bump();
                Ok(Expr::Null)
            }
            TokenKind::Keyword(Keyword::Function) => {
                let function = self.parse_function_expr(false)?;
                Ok(Expr::Function(Box::new(function)))
            }
            TokenKind::Keyword(Keyword::Class) => {
                let class = self.parse_class(false)?;
                Ok(Expr::Class(Box::new(class)))
            }
            TokenKind::Keyword(Keyword::New) => self.parse_new(),
            TokenKind::Keyword(Keyword::Yield) => {
                // `yield` is a whole assignment expression, never an operand.
                if !self.generator || self.yield_at != self.pos {
                    return Err(self.error("`yield` is reserved here"));
                }
                self.bump();
                if self.at_punct(Punct::Star) && self.peek().nl_before {
                    return Err(self.error("`*` cannot start a line after `yield`"));
                }
                if self.eat_punct(Punct::Star) {
                    return Ok(Expr::YieldStar(Box::new(self.parse_assignment()?)));
                }
                // Nothing that can only close or separate starts an argument.
                let closed = [
                    Punct::Semicolon,
                    Punct::RParen,
                    Punct::RBracket,
                    Punct::Comma,
                    Punct::Colon,
                ];
                let argument =
                    if self.at_statement_end() || closed.iter().any(|&p| self.at_punct(p)) {
                        None
                    } else {
                        Some(Box::new(self.parse_assignment()?))
                    };
                Ok(Expr::Yield(argument))
            }
            TokenKind::Keyword(Keyword::Import) => {
                self.bump();
                // `import.meta`, `import.source(…)`, `import.defer(…)`, `import(…)`.
                let mut phase: Option<&str> = None;
                if self.eat_punct(Punct::Dot) {
                    if self.at_ident("meta") {
                        let raw_meta = &self.source
                            [self.peek().span.start as usize..self.peek().span.end as usize];
                        if raw_meta != "meta" || !self.is_module {
                            return Err(self.error("`import.meta` is only valid in a module"));
                        }
                        self.bump();
                        return Ok(Expr::Ident(String::from("@@meta")));
                    }
                    if self.at_ident("source") {
                        phase = Some("source");
                    } else if self.at_ident("defer") {
                        phase = Some("defer");
                    } else {
                        return Err(self.error("expected `import.meta`"));
                    }
                    self.bump();
                }
                self.expect_punct(Punct::LParen)?;
                let mut args = alloc::vec![self.allowing_in(Self::parse_assignment)?];
                if phase != Some("source")
                    && self.eat_punct(Punct::Comma)
                    && !self.at_punct(Punct::RParen)
                {
                    // The options object; the loader checks its `with`.
                    args.push(self.allowing_in(Self::parse_assignment)?);
                    self.eat_punct(Punct::Comma);
                }
                self.expect_punct(Punct::RParen)?;
                if let Some(phase) = phase {
                    if args.len() < 2 {
                        args.push(Expr::Ident(String::from("undefined")));
                    }
                    args.push(Expr::Str(String::from(phase)));
                }
                Ok(call("@@import", args))
            }
            TokenKind::Keyword(k) => {
                Err(self.error(&alloc::format!("unexpected keyword `{}`", k.as_str())))
            }
            TokenKind::Punct(Punct::LParen) => {
                self.bump();
                let expr = self.allowing_in(|parser| parser.parse_expression())?;
                self.expect_punct(Punct::RParen)?;
                self.last_was_paren = true;
                self.rest_trailing_comma = false;
                Ok(expr)
            }
            TokenKind::Punct(Punct::LBracket) => {
                self.allowing_in(|parser| parser.parse_array_literal())
            }
            TokenKind::Punct(Punct::LBrace) => {
                self.allowing_in(|parser| parser.parse_object_literal())
            }
            _ => Err(self.error("unexpected token")),
        }
    }

    fn parse_new(&mut self) -> Result<Expr, JsError> {
        self.descend()?;
        self.bump();
        if matches!(self.peek().kind, TokenKind::Keyword(Keyword::Import))
            && (matches!(self.at(1).kind, TokenKind::Punct(Punct::LParen))
                || !matches!(&self.at(2).kind, TokenKind::Ident(n) if n == "meta"))
        {
            return Err(self.error("`import()` cannot be constructed"));
        }
        if self.eat_punct(Punct::Dot) {
            let unescaped_target = &self.source
                [self.peek().span.start as usize..self.peek().span.end as usize]
                == "target";
            if self.expect_property_name()? != "target" || !unescaped_target {
                return Err(self.error("expected `new.target`"));
            }
            if !self.new_target {
                return Err(self.error("`new.target` outside a function"));
            }
            return Ok(Expr::NewTarget);
        }
        let mut callee = self.parse_primary()?;
        loop {
            self.link()?;
            if self.at_punct(Punct::Dot) {
                self.bump();
                let name = self.expect_property_name()?;
                callee = Expr::Member {
                    object: Box::new(callee),
                    property: MemberProperty::Named(name),
                    optional: false,
                };
            } else if self.at_punct(Punct::LBracket) {
                self.bump();
                let index = self.parse_expression()?;
                self.expect_punct(Punct::RBracket)?;
                callee = Expr::Member {
                    object: Box::new(callee),
                    property: MemberProperty::Computed(Box::new(index)),
                    optional: false,
                };
            } else {
                break;
            }
        }
        self.links -= 1;
        let args = if self.at_punct(Punct::LParen) {
            self.parse_arguments()?
        } else {
            Vec::new()
        };
        Ok(Expr::New {
            callee: Box::new(callee),
            args,
        })
    }

    fn parse_array_literal(&mut self) -> Result<Expr, JsError> {
        self.expect_punct(Punct::LBracket)?;
        let mut elements = Vec::new();
        let mut rest_comma = false;
        while !self.at_punct(Punct::RBracket) {
            if self.at_punct(Punct::Comma) {
                self.bump();
                elements.push(None);
                continue;
            }
            let is_spread = self.eat_punct(Punct::Ellipsis);
            if is_spread {
                elements.push(Some(Expr::Spread(Box::new(self.parse_assignment()?))));
            } else {
                elements.push(Some(self.parse_assignment()?));
            }
            if !self.eat_punct(Punct::Comma) {
                rest_comma = false;
                break;
            }
            if is_spread {
                rest_comma = true;
            }
        }
        self.expect_punct(Punct::RBracket)?;
        self.rest_trailing_comma = rest_comma;
        Ok(Expr::Array(elements))
    }

    fn parse_object_literal(&mut self) -> Result<Expr, JsError> {
        self.expect_punct(Punct::LBrace)?;
        let mut props = Vec::new();
        let mut rest_comma = false;
        while !self.at_punct(Punct::RBrace) {
            let is_spread = self.eat_punct(Punct::Ellipsis);
            if is_spread {
                props.push(ObjectProp::Spread(self.parse_assignment()?));
            } else {
                self.member = self.pos;
                let is_generator = self.eat_punct(Punct::Star);
                let mut kind = MethodKind::Method;
                let mut is_async = false;
                if self.at_ident("get") || self.at_ident("set") {
                    if self.starts_property_key(1) {
                        kind = if self.at_ident("get") {
                            MethodKind::Get
                        } else {
                            MethodKind::Set
                        };
                        self.bump();
                    }
                } else if self.at_ident("async")
                    && !self.at(1).nl_before
                    && (self.starts_property_key(1)
                        || matches!(&self.at(1).kind, TokenKind::Punct(Punct::Star)))
                {
                    is_async = true;
                    self.bump();
                }
                let is_generator = is_generator || (is_async && self.eat_punct(Punct::Star));
                let key = self.parse_property_key()?;
                if matches!(&key, PropKey::Ident(name) if name.starts_with("@@#")) {
                    return Err(self.error("a private name is not allowed here"));
                }
                if self.at_punct(Punct::LParen) {
                    let function = self.parse_method_function(is_async, is_generator)?;
                    if kind == MethodKind::Get && !function.params.is_empty() {
                        return Err(self.error("getter takes no parameters"));
                    }
                    if kind == MethodKind::Set
                        && (function.params.len() != 1
                            || matches!(function.params.first(), Some(Pattern::Rest(_))))
                    {
                        return Err(self.error("setter takes one parameter"));
                    }
                    props.push(ObjectProp::Method {
                        kind,
                        key,
                        function: Box::new(function),
                    });
                } else if self.eat_punct(Punct::Colon) {
                    let value = self.parse_assignment()?;
                    props.push(ObjectProp::KeyValue { key, value });
                } else if let PropKey::Ident(name) = key {
                    if is_async || kind != MethodKind::Method {
                        return Err(self.error("expected `:` or `(`"));
                    }
                    // `({ name = value } = …)`; not valid as a plain literal.
                    if self.eat_punct(Punct::Assign) {
                        let value = assign(Expr::Ident(name.clone()), self.parse_assignment()?);
                        let Stmt::Expr(value) = value else {
                            return Err(self.error("expected a default value"));
                        };
                        props.push(ObjectProp::CoverInit { name, value });
                    } else {
                        self.check_shorthand(&name)?;
                        props.push(ObjectProp::Shorthand(name));
                    }
                } else {
                    return Err(self.error("expected `:`"));
                }
            }
            if !self.eat_punct(Punct::Comma) {
                rest_comma = false;
                break;
            }
            if is_spread {
                rest_comma = true;
            }
        }
        self.expect_punct(Punct::RBrace)?;
        self.rest_trailing_comma = rest_comma;
        Ok(Expr::Object(props))
    }

    fn parse_template(&mut self) -> Result<TemplateLiteral, JsError> {
        let mut quasis = Vec::new();
        let mut raws = Vec::new();
        let mut expressions = Vec::new();
        loop {
            let (cooked, raw, tail) = match self.current_kind() {
                TokenKind::Template {
                    cooked, raw, tail, ..
                } => (cooked, raw, tail),
                _ => return Err(self.error("expected a template chunk")),
            };
            self.bump();
            quasis.push((*cooked).clone());
            raws.push((*raw).clone());
            if tail {
                break;
            }
            expressions.push(self.parse_expression()?);
        }
        Ok(TemplateLiteral {
            quasis,
            raws,
            expressions,
        })
    }
}

/// An octal escape, or `\x` and `\u` without their digits.
fn bad_escape(text: &str) -> bool {
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            continue;
        }
        let escaped = chars.next();
        let digits = chars.clone();
        let hex = |n: usize| {
            digits
                .clone()
                .take(n)
                .filter(char::is_ascii_hexdigit)
                .count()
                == n
        };
        let bad = match escaped {
            Some('1'..='9') => true,
            Some('0') => chars.clone().next().is_some_and(|c| c.is_ascii_digit()),
            Some('x') => !hex(2),
            Some('u') => match chars.clone().next() {
                Some('{') => {
                    chars.next();
                    let mut val: u32 = 0;
                    let mut count = 0usize;
                    let mut closed = false;
                    for h in chars.by_ref() {
                        if h == '}' {
                            closed = true;
                            break;
                        }
                        let Some(d) = h.to_digit(16) else {
                            return true;
                        };
                        count += 1;
                        val = val.saturating_mul(16).saturating_add(d);
                    }
                    !closed || count == 0 || val > 0x10_FFFF
                }
                _ => !hex(4),
            },
            _ => false,
        };
        if bad {
            return true;
        }
    }
    false
}

/// A block of a loop that contains functions.
fn fresh_block(body: Vec<Stmt>) -> Stmt {
    if body.iter().any(is_lexical) {
        Stmt::FreshBlock(body)
    } else {
        Stmt::Block(body)
    }
}

fn is_lexical(statement: &Stmt) -> bool {
    matches!(statement, Stmt::Class(_))
        || matches!(statement, Stmt::Var(declaration) if declaration.kind != VarKind::Var)
}

/// A field or static block, kept as a function so that `this` binds.
fn class_initialiser(is_static: bool, key: PropKey, body: Vec<Stmt>) -> ClassMember {
    ClassMember {
        is_static,
        kind: if is_static {
            MethodKind::Static
        } else {
            MethodKind::Field
        },
        key,
        function: Box::new(Function {
            span: 0..0,
            name: None,
            params: Vec::new(),
            body: FunctionBody::Block(body),
            is_arrow: false,
            is_async: false,
            is_generator: false,
            lazy: None,
        }),
    }
}

// ------------------------------------------------------------------- modules

/// A module, as the function that evaluates it.
pub struct Module {
    pub source: Rc<str>,
    /// `async (__export, __require, __star, @@meta, @@import, @@m) => …`
    pub function: Function,
    /// Specifiers, in the order they are imported.
    pub requests: Vec<String>,
    /// Whether each request is imported eagerly (`false` = only via `import defer`).
    pub eager: Vec<bool>,
    /// Whether it may suspend, see `Parser::saw_await`.
    pub is_async: bool,
    /// Imported binding to (request, export name; `None` is the namespace,
    /// `Some(DEFER_NS)` is a deferred namespace).
    /// The compiler reads the exporter at every use, so bindings are live.
    pub imports: BTreeMap<String, (usize, Option<String>)>,
    /// Re-exports: (export name, request, its name; `None` is the namespace).
    pub indirect: Vec<(String, usize, Option<String>)>,
    /// Requests of `export * from`.
    pub stars: Vec<usize>,
    /// Names this module exports from its own bindings.
    pub local: Vec<String>,
}

/// Sentinel export name for `import defer * as ns` bindings.
pub(crate) const DEFER_NS: &str = "\0defer";

/// What a [`Module`] tells its linker.
pub(crate) struct Linkage {
    pub requests: Vec<String>,
    pub eager: Vec<bool>,
    pub is_async: bool,
    pub imports: BTreeMap<String, (usize, Option<String>)>,
    pub indirect: Vec<(String, usize, Option<String>)>,
    pub stars: Vec<usize>,
    pub local: Vec<String>,
}

#[derive(Default)]
struct Links {
    requests: Vec<String>,
    eager: Vec<bool>,
    imports: BTreeMap<String, (usize, Option<String>)>,
    exports: Vec<(String, Expr)>,
    stars: Vec<usize>,
    indirect: Vec<(String, usize, Option<String>)>,
}

impl Links {
    fn request_with(&mut self, specifier: String, eager: bool) -> usize {
        match self.requests.iter().position(|r| *r == specifier) {
            Some(index) => {
                self.eager[index] |= eager;
                index
            }
            None => {
                self.requests.push(specifier);
                self.eager.push(eager);
                self.requests.len() - 1
            }
        }
    }

    fn request(&mut self, specifier: String) -> usize {
        self.request_with(specifier, true)
    }
}

fn ident(name: &str) -> Expr {
    Expr::Ident(String::from(name))
}

fn call(name: &str, args: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(ident(name)),
        args: args.into_iter().map(Argument::Expr).collect(),
        optional: false,
    }
}

/// Where the factory keeps the namespace object of a request.
pub(crate) fn whole(index: usize) -> Expr {
    Expr::Member {
        object: Box::new(ident("@@m")),
        property: MemberProperty::Computed(Box::new(Expr::Number(-(index as f64) - 1.0))),
        optional: false,
    }
}

/// Where the factory keeps the deferred namespace object of a request.
pub(crate) fn deferred_whole(index: usize) -> Expr {
    Expr::Member {
        object: Box::new(ident("@@m")),
        property: MemberProperty::Computed(Box::new(Expr::Str(alloc::format!("d{index}")))),
        optional: false,
    }
}

/// `@@m[index]`, where the factory keeps the bindings of each request.
pub(crate) fn namespace(index: usize) -> Expr {
    Expr::Member {
        object: Box::new(ident("@@m")),
        property: MemberProperty::Computed(Box::new(Expr::Number(index as f64))),
        optional: false,
    }
}

fn call_on(object: &str, method: &str, args: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(property(ident(object), method)),
        args: args.into_iter().map(Argument::Expr).collect(),
        optional: false,
    }
}

/// The stack a block with `using` declarations releases at its end.
fn holder(is_async: bool) -> Stmt {
    Stmt::Var(VarDecl {
        kind: VarKind::Const,
        decls: vec![Declarator {
            pattern: Pattern::Ident(String::from("@@held")),
            init: Some(call("@@using", vec![Expr::Bool(is_async)])),
        }],
    })
}

/// Hands the binding `name` to that stack.
fn used(name: &str) -> Declarator {
    Declarator {
        pattern: Pattern::Ident(alloc::format!("@@used:{name}")),
        init: Some(call_on("@@held", "use", vec![ident(name)])),
    }
}

fn done(is_async: bool) -> Expr {
    let done = call_on("@@held", "done", Vec::new());
    if is_async {
        Expr::Await(Box::new(done))
    } else {
        done
    }
}

/// `block`, releasing afterwards what it has taken, however it ends.
fn releasing(is_async: bool, block: Vec<Stmt>) -> Vec<Stmt> {
    let failure = ident("@@failure");
    vec![
        holder(is_async),
        Stmt::Try {
            block,
            handler: Some(CatchHandler {
                param: Some(Pattern::Ident(String::from("@@failure"))),
                body: vec![Stmt::Expr(call_on("@@held", "fail", vec![failure]))],
            }),
            finalizer: Some(vec![Stmt::Expr(done(is_async))]),
        },
    ]
}

pub(crate) fn property(object: Expr, name: &str) -> Expr {
    Expr::Member {
        object: Box::new(object),
        property: MemberProperty::Named(String::from(name)),
        optional: false,
    }
}

fn assign(target: Expr, value: Expr) -> Stmt {
    Stmt::Expr(Expr::Assign {
        op: AssignOp::Assign,
        target: Box::new(target),
        value: Box::new(value),
    })
}

pub fn parse_module(src: &str) -> Result<Module, JsError> {
    let mut parser = Parser::new(src)?;
    (parser.strict, parser.is_module, parser.awaiting) = (true, true, Await::Keyword);
    parser.classify();
    let mut links = Links::default();
    let mut body = Vec::new();
    let mut releases = None;
    while !parser.peek().is_eof() {
        let next = &parser.at(1).kind;
        match parser.current_kind() {
            TokenKind::Keyword(Keyword::Import)
                if !matches!(next, TokenKind::Punct(Punct::LParen | Punct::Dot)) =>
            {
                parser.parse_import(&mut links)?;
            }
            TokenKind::Keyword(Keyword::Export) => parser.parse_export(&mut links, &mut body)?,
            _ => match parser.at_using() {
                // shortcut: nothing is released when the module throws.
                Some(is_async) => {
                    let decls = parser.parse_using_decls(is_async)?;
                    parser.expect_semicolon()?;
                    // Where the stack goes, and whether any needs awaiting.
                    let (at, awaited) = releases.unwrap_or((body.len(), false));
                    releases = Some((at, awaited || is_async));
                    body.push(Stmt::Var(VarDecl {
                        kind: VarKind::Const,
                        decls,
                    }));
                }
                None => body.push(parser.parse_statement()?),
            },
        }
    }
    if let Some((at, is_async)) = releases {
        body.insert(at, holder(is_async));
        body.push(Stmt::Expr(done(is_async)));
    }
    // At a module's top level a function is a lexical declaration.
    let mut seen = BTreeMap::new();
    for statement in &body {
        let function = matches!(statement, Stmt::Function(_));
        for name in declared_names(statement) {
            if seen
                .insert(name, function)
                .is_some_and(|was| was || function)
            {
                return Err(parser.error("a module declares this name twice"));
            }
        }
    }
    // Exports first, so that a module in a cycle already sees them; then the
    // dependencies, in order.
    let mut prologue = Vec::new();
    let mut names = BTreeSet::new();
    let mut local = Vec::new();
    let mut declared = BTreeSet::new();
    // A `var` counts from inside any block.
    let mut nested = Vec::new();
    for statement in &body {
        declared.extend(declared_names(statement));
        var_names(statement, &mut nested);
    }
    declared.extend(nested);
    let mut indirect = links.indirect;
    for (name, value) in &links.exports {
        if !names.insert(name.clone()) {
            return Err(parser.error("duplicate export"));
        }
        if indirect.iter().any(|(n, ..)| n == name) {
            continue;
        }
        match value {
            Expr::Ident(binding) => match links.imports.get(binding) {
                Some((index, imported)) => indirect.push((name.clone(), *index, imported.clone())),
                None if declared.contains(binding) => local.push(name.clone()),
                None => return Err(parser.error("export of an undeclared name")),
            },
            _ => local.push(name.clone()),
        }
    }
    for (name, value) in links.exports {
        let getter = Function {
            span: 0..0,
            name: None,
            params: Vec::new(),
            body: FunctionBody::Expr(Box::new(value)),
            is_arrow: true,
            is_async: false,
            is_generator: false,
            lazy: None,
        };
        prologue.push(Stmt::Expr(call(
            "__export",
            alloc::vec![Expr::Str(name), Expr::Function(Box::new(getter))],
        )));
    }
    for (index, specifier) in links.requests.iter().enumerate() {
        let required = call("__require", alloc::vec![Expr::Str(specifier.clone())]);
        prologue.push(assign(namespace(index), required));
        // `import * as` and `export * as` want the namespace object itself.
        if links.imports.values().any(|i| *i == (index, None))
            || indirect.iter().any(|i| i.1 == index && i.2.is_none())
        {
            let args = alloc::vec![Expr::Str(specifier.clone()), Expr::Number(1.0)];
            prologue.push(assign(whole(index), call("__require", args)));
        }
        // `import defer * as` wants the deferred namespace object.
        if links
            .imports
            .values()
            .any(|i| i.0 == index && i.1.as_deref() == Some(DEFER_NS))
            || indirect
                .iter()
                .any(|i| i.1 == index && i.2.as_deref() == Some(DEFER_NS))
        {
            let args = alloc::vec![Expr::Str(specifier.clone()), Expr::Number(2.0)];
            prologue.push(assign(deferred_whole(index), call("__require", args)));
        }
    }
    for &index in &links.stars {
        prologue.push(Stmt::Expr(call("__star", alloc::vec![namespace(index)])));
    }
    // Linking ends here; sync modules pause via `yield;` so `import defer` can
    // run them synchronously on first access, while TLA modules await a gate.
    if parser.saw_await {
        let gate = call("__require", Vec::new());
        prologue.push(Stmt::Expr(Expr::Await(Box::new(gate))));
    } else {
        prologue.push(Stmt::Expr(Expr::Yield(None)));
    }
    prologue.append(&mut body);
    let params = [
        "__export",
        "__require",
        "__star",
        "@@meta",
        "@@import",
        "@@m",
    ];
    Ok(Module {
        source: parser.source,
        function: Function {
            span: 0..0,
            name: None,
            params: params
                .iter()
                .map(|p| Pattern::Ident(String::from(*p)))
                .collect(),
            body: FunctionBody::Block(prologue),
            is_arrow: false,
            is_async: parser.saw_await,
            is_generator: !parser.saw_await,
            lazy: None,
        },
        requests: links.requests,
        eager: links.eager,
        is_async: parser.saw_await,
        imports: links.imports,
        indirect,
        stars: links.stars,
        local,
    })
}

impl Parser {
    /// An import or export name: an identifier, keyword or string.
    fn module_name(&mut self) -> Result<String, JsError> {
        let name = match self.current_kind() {
            TokenKind::Ident(name) | TokenKind::Str(name) => name,
            TokenKind::Keyword(keyword) => String::from(keyword.as_str()),
            _ => return Err(self.error("expected a name")),
        };
        self.bump();
        Ok(name)
    }

    fn module_specifier(&mut self) -> Result<String, JsError> {
        let TokenKind::Str(specifier) = self.current_kind() else {
            return Err(self.error("expected a module specifier"));
        };
        self.bump();
        let with = matches!(self.peek().kind, TokenKind::Keyword(Keyword::With));
        if !(with && !self.at(1).nl_before) {
            return Ok(specifier);
        }
        self.bump();
        self.expect_punct(Punct::LBrace)?;
        let mut json = false;
        while !self.eat_punct(Punct::RBrace) {
            let key = match self.current_kind() {
                TokenKind::Str(key) => {
                    self.bump();
                    key
                }
                _ => self.module_name()?,
            };
            self.expect_punct(Punct::Colon)?;
            if key != "type"
                || !matches!(&self.peek().kind, TokenKind::Str(value) if value == "json")
            {
                return Err(self.error("unsupported import attribute"));
            }
            self.bump();
            json = true;
            self.eat_punct(Punct::Comma);
        }
        // The type travels with the request: it names a different module.
        Ok(if json {
            alloc::format!("{specifier}\0json")
        } else {
            specifier
        })
    }

    fn expect_from(&mut self) -> Result<String, JsError> {
        if !self.at_ident("from") {
            return Err(self.error("expected `from`"));
        }
        self.bump();
        self.module_specifier()
    }

    /// `{ a, b as c }` as (first name, second name).
    fn module_list(&mut self) -> Result<Vec<(String, String)>, JsError> {
        self.expect_punct(Punct::LBrace)?;
        let mut list = Vec::new();
        while !self.eat_punct(Punct::RBrace) {
            let first = self.module_name()?;
            let second = if self.at_ident("as") {
                self.bump();
                self.module_name()?
            } else {
                first.clone()
            };
            list.push((first, second));
            if !self.eat_punct(Punct::Comma) {
                self.expect_punct(Punct::RBrace)?;
                break;
            }
        }
        Ok(list)
    }

    fn parse_import(&mut self, links: &mut Links) -> Result<(), JsError> {
        self.bump();
        if matches!(self.peek().kind, TokenKind::Str(_)) {
            let specifier = self.module_specifier()?;
            links.request(specifier);
            return self.expect_semicolon();
        }
        // `import defer * as ns from "..."` (no LineTerminator between `defer` and `*`).
        if self.at_ident("defer") && matches!(self.at(1).kind, TokenKind::Punct(Punct::Star)) {
            if self.at(1).nl_before {
                return Err(self.error("line break after `import defer`"));
            }
            self.bump();
            self.bump();
            if !self.at_ident("as") {
                return Err(self.error("expected `as`"));
            }
            self.bump();
            let local = self.module_name()?;
            let specifier = self.expect_from()?;
            let index = links.request_with(specifier, false);
            links
                .imports
                .insert(local, (index, Some(String::from(DEFER_NS))));
            return self.expect_semicolon();
        }
        let mut bindings = Vec::new();
        if matches!(self.peek().kind, TokenKind::Ident(_)) {
            bindings.push((self.module_name()?, Some(String::from("default"))));
            self.eat_punct(Punct::Comma);
        }
        if self.eat_punct(Punct::Star) {
            if !self.at_ident("as") {
                return Err(self.error("expected `as`"));
            }
            self.bump();
            bindings.push((self.module_name()?, None));
        } else if self.at_punct(Punct::LBrace) {
            for (imported, local) in self.module_list()? {
                bindings.push((local, Some(imported)));
            }
        }
        let specifier = self.expect_from()?;
        let index = links.request(specifier);
        for (local, imported) in bindings {
            links.imports.insert(local, (index, imported));
        }
        self.expect_semicolon()
    }

    fn parse_export(&mut self, links: &mut Links, body: &mut Vec<Stmt>) -> Result<(), JsError> {
        self.bump();
        if self.eat_punct(Punct::Star) {
            let alias = if self.at_ident("as") {
                self.bump();
                Some(self.module_name()?)
            } else {
                None
            };
            let specifier = self.expect_from()?;
            let index = links.request(specifier);
            match alias {
                Some(alias) => {
                    links.indirect.push((alias.clone(), index, None));
                    links.exports.push((alias, whole(index)));
                }
                None => links.stars.push(index),
            }
            return self.expect_semicolon();
        }
        if self.at_punct(Punct::LBrace) {
            let list = self.module_list()?;
            let from = if self.at_ident("from") {
                let specifier = self.expect_from()?;
                Some(links.request(specifier))
            } else {
                None
            };
            for (local, exported) in list {
                let value = match from {
                    Some(index) => {
                        links
                            .indirect
                            .push((exported.clone(), index, Some(local.clone())));
                        property(namespace(index), &local)
                    }
                    None => Expr::Ident(local),
                };
                links.exports.push((exported, value));
            }
            return self.expect_semicolon();
        }
        if self.eat_kw(Keyword::Default) {
            // A named function or class stays a declaration (hoisted, and
            // visible by name); anything else is a value.
            let named = (0..4).any(|i| {
                matches!(
                    &self.at(i).kind,
                    TokenKind::Keyword(Keyword::Function | Keyword::Class)
                ) && matches!(
                    (&self.at(i + 1).kind, &self.at(i + 2).kind),
                    (TokenKind::Ident(_), _) | (TokenKind::Punct(Punct::Star), TokenKind::Ident(_))
                ) && (i == 0 || (i == 1 && self.at_ident("async")))
            });
            if named {
                let statement = self.parse_statement()?;
                let name = declared_names(&statement).pop().unwrap_or_default();
                links
                    .exports
                    .push((String::from("default"), Expr::Ident(name)));
                body.push(statement);
                return Ok(());
            }
            // An anonymous function or class is a declaration too: no `;`.
            let declaration = matches!(
                self.current_kind(),
                TokenKind::Keyword(Keyword::Function | Keyword::Class)
            ) || self.at_ident("async")
                && matches!(self.at(1).kind, TokenKind::Keyword(Keyword::Function));
            // `*default*` is the binding the specification names it by.
            let slot = String::from("*default*");
            links
                .exports
                .push((String::from("default"), Expr::Ident(slot.clone())));
            body.push(match self.parse_assignment()? {
                Expr::Function(mut f) if declaration && f.name.is_none() => {
                    f.name = Some(slot);
                    Stmt::Function(f)
                }
                value => Stmt::Var(VarDecl {
                    kind: VarKind::Const,
                    decls: alloc::vec![Declarator {
                        pattern: Pattern::Ident(slot),
                        init: Some(value),
                    }],
                }),
            });
            if declaration {
                self.eat_punct(Punct::Semicolon);
                return Ok(());
            }
            return self.expect_semicolon();
        }
        let statement = self.parse_statement()?;
        for name in declared_names(&statement) {
            links.exports.push((name.clone(), Expr::Ident(name)));
        }
        body.push(statement);
        Ok(())
    }
}

/// The names a pattern binds.
pub(crate) fn bound(p: &Pattern, out: &mut Vec<String>) {
    match p {
        Pattern::Ident(name) => out.push(name.clone()),
        Pattern::Array(items) => items.iter().flatten().for_each(|p| bound(p, out)),
        Pattern::Object(props) => props.iter().for_each(|prop| match prop {
            ObjectPatternProp::Key { value, .. } => bound(value, out),
            ObjectPatternProp::Rest(name) | ObjectPatternProp::Shorthand { name, .. } => {
                out.push(name.clone())
            }
        }),
        Pattern::Rest(inner) => bound(inner, out),
        Pattern::Default { target, .. } => bound(target, out),
    }
}

/// What `statement` declares with `var`, however deep.
fn var_names(statement: &Stmt, out: &mut Vec<String>) {
    let declared = |d: &VarDecl, out: &mut Vec<String>| {
        if d.kind == VarKind::Var {
            d.decls.iter().for_each(|d| bound(&d.pattern, out));
        }
    };
    let all = |list: &[Stmt], out: &mut Vec<String>| list.iter().for_each(|s| var_names(s, out));
    match statement {
        Stmt::Var(d) => declared(d, out),
        Stmt::Block(list) | Stmt::FreshBlock(list) => all(list, out),
        Stmt::If {
            consequent,
            alternate,
            ..
        } => {
            var_names(consequent, out);
            if let Some(alternate) = alternate {
                var_names(alternate, out);
            }
        }
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(d)) = init.as_deref() {
                declared(d, out);
            }
            var_names(body, out);
        }
        Stmt::ForInOf { left, body, .. } => {
            if let ForInit::Var(d) = &**left {
                declared(d, out);
            }
            var_names(body, out);
        }
        Stmt::While { body, .. }
        | Stmt::DoWhile { body, .. }
        | Stmt::Labeled { body, .. }
        | Stmt::With { body, .. } => var_names(body, out),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            all(block, out);
            if let Some(handler) = handler {
                all(&handler.body, out);
            }
            if let Some(finalizer) = finalizer {
                all(finalizer, out);
            }
        }
        Stmt::Switch { cases, .. } => cases.iter().for_each(|c| all(&c.body, out)),
        _ => {}
    }
}

/// Names an `export <declaration>` introduces.
pub(crate) fn declared_names(statement: &Stmt) -> Vec<String> {
    let mut out = Vec::new();
    match statement {
        Stmt::Var(decl) => decl.decls.iter().for_each(|d| bound(&d.pattern, &mut out)),
        Stmt::Function(f) => out.extend(f.name.clone()),
        Stmt::Class(c) => out.extend(c.name.clone()),
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(src: &str) -> Program {
        match parse(src) {
            Ok(program) => program,
            Err(error) => panic!("expected a parse, got `{}`", error.message),
        }
    }

    fn fails(src: &str) {
        assert!(parse(src).is_err(), "`{src}` should not parse");
    }

    fn first_expr(src: &str) -> Expr {
        match ok(src).body.into_iter().next() {
            Some(Stmt::Expr(expr)) => expr,
            _ => panic!("expected an expression statement"),
        }
    }

    #[test]
    fn multiplication_binds_tighter_than_addition() {
        match first_expr("1 + 2 * 3") {
            Expr::Binary {
                op: BinaryOp::Add,
                left,
                right,
            } => {
                assert_eq!(*left, Expr::Number(1.0));
                match *right {
                    Expr::Binary {
                        op: BinaryOp::Mul, ..
                    } => {}
                    _ => panic!("right side should be a multiplication"),
                }
            }
            _ => panic!("top level should be an addition"),
        }
    }

    #[test]
    fn power_is_right_associative_and_minus_is_not() {
        match first_expr("2 ** 3 ** 4") {
            Expr::Binary {
                op: BinaryOp::Pow,
                right,
                ..
            } => match *right {
                Expr::Binary {
                    op: BinaryOp::Pow, ..
                } => {}
                _ => panic!("right side should be a power"),
            },
            _ => panic!("top level should be a power"),
        }
        match first_expr("1 - 2 - 3") {
            Expr::Binary {
                op: BinaryOp::Sub,
                left,
                ..
            } => match *left {
                Expr::Binary {
                    op: BinaryOp::Sub, ..
                } => {}
                _ => panic!("left side should be a subtraction"),
            },
            _ => panic!("top level should be a subtraction"),
        }
    }

    #[test]
    fn assignment_is_right_associative() {
        match first_expr("a = b = c") {
            Expr::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } => {
                assert_eq!(*target, Expr::Ident(String::from("a")));
                match *value {
                    Expr::Assign { .. } => {}
                    _ => panic!("value should be another assignment"),
                }
            }
            _ => panic!("expected an assignment"),
        }
    }

    #[test]
    fn automatic_semicolon_insertion() {
        assert_eq!(ok("a\nb").body.len(), 2);
        assert_eq!(ok("a;b").body.len(), 2);
        fails("a b");

        // Postfix operators do not continue across a line break.
        let program = ok("a\n++b");
        assert_eq!(program.body.len(), 2);
        match &program.body[1] {
            Stmt::Expr(Expr::Update { prefix, .. }) => assert!(*prefix),
            _ => panic!("second statement should be a prefix update"),
        }
    }

    #[test]
    fn return_does_not_cross_a_line_break() {
        let program = ok("function f() { return\n1 }");
        match &program.body[0] {
            Stmt::Function(function) => match &function.body {
                FunctionBody::Block(body) => {
                    assert_eq!(body.len(), 2);
                    match &body[0] {
                        Stmt::Return(None) => {}
                        _ => panic!("`return` should have no argument"),
                    }
                }
                _ => panic!("expected a block body"),
            },
            _ => panic!("expected a function"),
        }
    }

    #[test]
    fn variable_declarations_with_destructuring() {
        let program = ok("let {a, b: c = 2, ...rest} = source, [x, , y] = list;");
        match &program.body[0] {
            Stmt::Var(decl) => {
                assert_eq!(decl.kind, VarKind::Let);
                assert_eq!(decl.decls.len(), 2);
                match &decl.decls[0].pattern {
                    Pattern::Object(props) => assert_eq!(props.len(), 3),
                    _ => panic!("expected an object pattern"),
                }
                match &decl.decls[1].pattern {
                    Pattern::Array(items) => {
                        assert_eq!(items.len(), 3);
                        assert!(items[1].is_none());
                    }
                    _ => panic!("expected an array pattern"),
                }
            }
            _ => panic!("expected a declaration"),
        }
        fails("const x;");
    }

    #[test]
    fn arrow_functions() {
        match first_expr("x => x + 1") {
            Expr::Function(function) => {
                assert!(function.is_arrow);
                assert_eq!(function.params.len(), 1);
            }
            _ => panic!("expected an arrow"),
        }
        match first_expr("(a, b) => a + b") {
            Expr::Function(function) => {
                assert!(function.is_arrow);
                assert_eq!(function.params.len(), 2);
            }
            _ => panic!("expected an arrow"),
        }
        match first_expr("() => ({ a: 1 })") {
            Expr::Function(function) => match function.body {
                FunctionBody::Expr(expr) => match *expr {
                    Expr::Object(_) => {}
                    _ => panic!("arrow body should be an object literal"),
                },
                _ => panic!("expected an expression body"),
            },
            _ => panic!("expected an arrow"),
        }
        match first_expr("async (x) => x") {
            Expr::Function(function) => assert!(function.is_async && function.is_arrow),
            _ => panic!("expected an async arrow"),
        }
        // A parenthesised expression is not an arrow.
        assert_eq!(first_expr("(1 + 2)"), first_expr("1 + 2"));
    }

    #[test]
    fn function_expressions_and_methods() {
        match first_expr("(function named(a) { return a })") {
            Expr::Function(function) => {
                assert_eq!(function.name, Some(String::from("named")));
                assert!(!function.is_arrow);
            }
            _ => panic!("expected a function expression"),
        }
        match first_expr("({ m(a) { return a }, get g() { return 1 }, set s(v) {} })") {
            Expr::Object(props) => {
                assert_eq!(props.len(), 3);
                match &props[0] {
                    ObjectProp::Method {
                        kind: MethodKind::Method,
                        ..
                    } => {}
                    _ => panic!("expected a method"),
                }
                match &props[1] {
                    ObjectProp::Method {
                        kind: MethodKind::Get,
                        ..
                    } => {}
                    _ => panic!("expected a getter"),
                }
            }
            _ => panic!("expected an object literal"),
        }
    }

    #[test]
    fn object_literal_keys() {
        match first_expr("({ a: 1, b, [c]: 2, 'd': 3, 4: 'e', ...rest })") {
            Expr::Object(props) => {
                assert_eq!(props.len(), 6);
                match &props[2] {
                    ObjectProp::KeyValue {
                        key: PropKey::Computed(_),
                        ..
                    } => {}
                    _ => panic!("expected a computed key"),
                }
                match &props[5] {
                    ObjectProp::Spread(_) => {}
                    _ => panic!("expected a spread"),
                }
            }
            _ => panic!("expected an object literal"),
        }
    }

    #[test]
    fn classes() {
        let program = ok(
            "class A extends B { constructor(x) { this.x = x } static make() {} get value() { return 1 } }",
        );
        match &program.body[0] {
            Stmt::Class(class) => {
                assert_eq!(class.name, Some(String::from("A")));
                assert!(class.super_class.is_some());
                assert_eq!(class.members.len(), 3);
                assert_eq!(class.members[0].kind, MethodKind::Constructor);
                assert!(class.members[1].is_static);
                assert_eq!(class.members[2].kind, MethodKind::Get);
            }
            _ => panic!("expected a class"),
        }
        fails("class {}");
    }

    #[test]
    fn template_literals() {
        match first_expr("`a${b + 1}c${d}`") {
            Expr::Template(template) => {
                assert_eq!(template.quasis.len(), 3);
                assert_eq!(template.expressions.len(), 2);
            }
            _ => panic!("expected a template"),
        }
        match first_expr("tag`x${y}`") {
            Expr::TaggedTemplate { .. } => {}
            _ => panic!("expected a tagged template"),
        }
    }

    #[test]
    fn loops() {
        let program = ok(
            "for (let i = 0; i < 3; i++) { total += i } for (const x of list) {} for (k in obj) {} while (a) {} do {} while (b);",
        );
        assert_eq!(program.body.len(), 5);
        match &program.body[0] {
            Stmt::For { init, .. } => {
                assert!(matches!(init.as_deref(), Some(ForInit::Var(_))));
            }
            _ => panic!("expected a classic for"),
        }
        match &program.body[1] {
            Stmt::ForInOf { of, .. } => assert!(*of),
            _ => panic!("expected for-of"),
        }
        match &program.body[2] {
            Stmt::ForInOf { of, .. } => assert!(!*of),
            _ => panic!("expected for-in"),
        }
    }

    #[test]
    fn switch_try_and_labels() {
        ok("switch (x) { case 1: y(); break; default: z() }");
        ok("try { a() } catch (e) { b(e) } finally { c() }");
        ok("try { a() } catch { b() }");
        let program = ok("outer: for (;;) { break outer }");
        match &program.body[0] {
            Stmt::Labeled { label, .. } => assert_eq!(label, "outer"),
            _ => panic!("expected a labelled statement"),
        }
        fails("try { a() }");
    }

    #[test]
    fn optional_chain_nullish_and_calls() {
        // The chain as a whole is what `?.` cuts short.
        match first_expr("a?.b?.(1) ?? c") {
            Expr::Binary {
                op: BinaryOp::Nullish,
                left,
                ..
            } => match *left {
                Expr::Chain(inner) => {
                    assert!(matches!(*inner, Expr::Call { optional: true, .. }));
                }
                _ => panic!("expected an optional call"),
            },
            _ => panic!("expected a nullish expression"),
        }
    }

    #[test]
    fn new_expressions() {
        match first_expr("new Foo(1, 2)") {
            Expr::New { args, .. } => assert_eq!(args.len(), 2),
            _ => panic!("expected a new expression"),
        }
        match first_expr("new a.b.C()") {
            Expr::New { callee, .. } => match *callee {
                Expr::Member { .. } => {}
                _ => panic!("callee should be a member expression"),
            },
            _ => panic!("expected a new expression"),
        }
    }

    #[test]
    fn sequence_and_conditional() {
        match first_expr("a, b, c") {
            Expr::Sequence(items) => assert_eq!(items.len(), 3),
            _ => panic!("expected a sequence"),
        }
        match first_expr("a ? b : c ? d : e") {
            Expr::Conditional { alternate, .. } => match *alternate {
                Expr::Conditional { .. } => {}
                _ => panic!("conditional should nest on the right"),
            },
            _ => panic!("expected a conditional"),
        }
    }

    #[test]
    fn unary_operators() {
        match first_expr("typeof a === 'string'") {
            Expr::Binary {
                op: BinaryOp::StrictEq,
                left,
                ..
            } => match *left {
                Expr::Unary {
                    op: UnaryOp::Typeof,
                    ..
                } => {}
                _ => panic!("left side should be typeof"),
            },
            _ => panic!("expected a comparison"),
        }
        match first_expr("!a") {
            Expr::Unary {
                op: UnaryOp::Not, ..
            } => {}
            _ => panic!("expected a negation"),
        }
    }

    #[test]
    fn bad_input_is_rejected() {
        for source in [
            "let 1 = 2",
            "if (",
            "a +",
            "1 = 2",
            "a.b = 1 +++",
            "({",
            "function () {}",
            "`abc",
            "class A { m( }",
            "for (;;",
            "try {}",
            "switch (x) { foo: }",
            "a => =>",
            "const { = 1 }",
        ] {
            fails(source);
        }
    }

    #[test]
    fn empty_program_and_comments() {
        assert!(ok("").body.is_empty());
        assert!(ok("// nothing\n/* here */").body.is_empty());
    }
}
