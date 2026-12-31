//! Recursive-descent parser: tokens in, [`crate::ast::Program`] out.
//!
//! Expressions use precedence climbing; statements are plain recursive
//! descent. The lexer is asked for tokens a few at a time; those ahead of the
//! current one wait in a buffer, which is what makes arrow functions cheap to
//! detect: look for the `)` of a `(` and for a `=>` after it.
//!
//! Automatic semicolon insertion is applied where ECMAScript applies it: a
//! line terminator before the next token ends a statement, and the restricted
//! productions (`return`, `throw`, `break`, `continue`, postfix `++`/`--` and
//! the `=>` of an arrow) refuse to take an argument or continue across a line
//! break.
//!
//! Most functions of a page never run. One that is long enough is only skimmed
//! the first time: the grammar and the early errors are checked and the names
//! it uses noted, but no tree is built. Its code is read again on its first
//! call ([`parse_later`]), and then the functions inside it are jumped over,
//! as [`Later`] says where they end.
//!
//! When anything is wrong, the whole script is read once more with none of
//! this, so that the error is the one a plain reading finds first.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use crate::JsError;
use crate::ast::*;
use crate::lexer::{self, Keyword, Lexer, Punct, Token, TokenKind};
use crate::names::{self, Name, NameMap, Names};

/// Parse a whole script.
pub fn parse(src: &str) -> Result<Program, JsError> {
    parse_from(src, crate::stack_floor(crate::MAX_NEST_BYTES))
}

/// [`parse`], for source met while a script runs: `stack` is its floor.
pub(crate) fn parse_from(src: &str, stack: usize) -> Result<Program, JsError> {
    read(src, &mut Names::new(), Reading::First, |parser| {
        parser.stack = stack;
        parser.directive(0);
        let program = parser.parse_program()?;
        if !parser.private_uses.is_empty() {
            return Err(parser.error("this private name is not declared"));
        }
        Ok(program)
    })
}

/// Has `parse` read `src`, and once more from the start if it fails.
fn read<T>(
    src: &str,
    names: &mut Names,
    reading: Reading,
    parse: impl Fn(&mut Parser) -> Result<T, JsError>,
) -> Result<T, JsError> {
    let source: Rc<str> = Rc::from(src);
    let all = 0..src.len();
    let mut parser = Parser::over(source.clone(), all.clone(), core::mem::take(names), reading);
    if let Ok(tree) = parse(&mut parser)
        && parser.lex_error.is_none()
    {
        return Ok(tree);
    }
    let mut kept = core::mem::take(&mut parser.names);
    if kept.is_empty() {
        // They went with a tree that came to nothing.
        kept = Names::new();
    }
    let mut parser = Parser::over(source, all, kept, Reading::Exact);
    // Something that is no token counts before any mistake with the others.
    while !parser.ended {
        parser.fill();
    }
    let result = match parser.lex_error.take() {
        Some(error) => Err(error),
        None => parse(&mut parser),
    };
    *names = parser.names;
    result
}

/// The function `index` of `script`, which was read once already as part of
/// the whole of `source`.
pub(crate) fn parse_later(
    source: &Rc<str>,
    script: &Rc<Script>,
    index: u32,
    strict: bool,
    stack: usize,
) -> Result<Function, JsError> {
    let row = script.later.borrow().functions[index as usize];
    let span = row.params_at as usize..row.end as usize;
    let names = script.names.take();
    // The lexer stops where the function does; positions stay those of `source`.
    let mut parser = Parser::over(source.clone(), span, names, Reading::Again);
    parser.later = script.later.take();
    parser.stack = stack;
    parser.strict = strict;
    // The first time around told whether these may be here.
    (parser.is_module, parser.new_target) = (true, true);
    (parser.super_call, parser.super_property) = (true, true);
    (parser.awaiting, parser.generator) = (row.awaiting, row.in_generator);
    parser.classify();
    let parts = match row.kind {
        LaterKind::Arrow => parser.arrow_parts(row.is_async),
        _ => parser.function_parts(row.is_generator, row.is_async),
    };
    script.names.replace(core::mem::take(&mut parser.names));
    script.later.replace(core::mem::take(&mut parser.later));
    let (params, body) = parts?;
    Ok(Function {
        span: row.start as usize..row.end as usize,
        name: row.name,
        params,
        body,
        is_arrow: row.kind == LaterKind::Arrow,
        is_async: row.is_async,
        is_generator: row.is_generator,
        lazy: None,
    })
}

/// Shorter functions are compiled with the code around them.
const LAZY_BYTES: u32 = 200;
/// Tokens asked of the lexer at a time.
const BATCH: usize = 32;

const NOT_A_PATTERN: &str = "this object literal is only right as a pattern";

/// How a text is read.
#[derive(Clone, Copy, PartialEq)]
enum Reading {
    /// Functions that can wait are skimmed.
    First,
    /// Those are jumped over.
    Again,
    /// None waits, as in `eval` code, which sees the names around it.
    Whole,
    /// The same, taking no short cut to an answer.
    Exact,
}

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

/// Direct `eval` code: the class around it may declare its private names and
/// allow its `super(…)`.
pub(crate) fn parse_eval(
    src: &str,
    context: EvalContext,
    declared: &dyn Fn(&str) -> bool,
) -> Result<Program, JsError> {
    parse_eval_with(src, &mut Names::new(), context, declared)
}

/// [`parse_eval`], going on with the names of a script: they go to the tree.
pub(crate) fn parse_eval_with(
    src: &str,
    names: &mut Names,
    context: EvalContext,
    declared: &dyn Fn(&str) -> bool,
) -> Result<Program, JsError> {
    read(src, names, Reading::Whole, |parser| {
        parser.strict = context.strict;
        parser.new_target = context.new_target;
        parser.super_property = context.super_property;
        parser.super_call = context.super_call;
        parser.field_value = context.field;
        if context.stack != 0 {
            parser.stack = context.stack;
        }
        parser.directive(0);
        let mut program = parser.parse_program()?;
        let names = program.script.names.take();
        let known = |name: &Name| declared(names.str(*name));
        let missing = !parser.private_uses.iter().all(known);
        program.script = Rc::new(Script {
            names: names.into(),
            ..Script::default()
        });
        if missing {
            return Err(parser.error("this private name is not declared"));
        }
        Ok(program)
    })
}

pub struct Parser {
    source: Rc<str>,
    /// The part of it that is read.
    from: usize,
    end: usize,
    reading: Reading,
    names: Names,
    later: Later,
    lexer: lexer::State,
    /// What the lexer met instead of a token: the tokens end there.
    lex_error: Option<JsError>,
    ended: bool,
    /// Tokens from the lexer, those before `at` already used.
    tokens: Vec<Token>,
    at: usize,
    /// The number of the current token.
    pos: usize,
    /// Where the token before the current one ends.
    prev_end: u32,
    /// Inside a function that will be read again: no tree is built.
    skim: bool,
    /// The names used by the functions being skimmed, those of the innermost
    /// last, and in which of them each was noted last.
    used: Vec<Name>,
    noted: Vec<u32>,
    noting: u32,
    notes: u32,
    /// The code here uses `arguments`, `super` or `new.target`, which an arrow
    /// has from the function around it.
    tied: bool,
    /// An object literal since the start of the current expression that is
    /// only right as a pattern.
    only_pattern: bool,
    /// The token that starts a parenthesised expression, or follows a `!`: a
    /// function there is likely to be called where it stands.
    grouped: usize,
    /// Classes around with private names that got another key.
    renames: usize,
    /// The first `#` from some byte on, once looked for.
    next_hash: usize,
    /// For telling a name given twice, by name.
    marks: Vec<u32>,
    /// Room for lists of names, taken and given back.
    room: Vec<Name>,
    mark: u32,
    /// Where the stack was at the start, and how long a chain has grown.
    stack: usize,
    links: usize,
    /// Where each direct `eval(` is.
    evals: Vec<usize>,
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
    private_uses: Vec<Name>,
    /// The private names of each class around the current token.
    private_scopes: Vec<Vec<Name>>,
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
    targets: Vec<(Option<Name>, bool)>,
    /// Where the class or object member being parsed starts.
    member: u32,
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

/// A function's parameters and body, as read or as noted for later.
struct Parts {
    params: Vec<Pattern>,
    body: FunctionBody,
    lazy: Option<u32>,
    /// How many parameters, and whether the last collects the rest.
    count: usize,
    rest: bool,
    /// It says `"use strict"`.
    is_strict: bool,
}

/// What comes before a function's parameters.
#[derive(Clone, Copy)]
struct Head {
    start: u32,
    kind: LaterKind,
    name: Option<Name>,
    is_async: bool,
    is_generator: bool,
    /// Likely to be called where it stands.
    at_once: bool,
}

impl Parts {
    fn read(params: Vec<Pattern>, body: FunctionBody) -> Parts {
        Parts {
            count: params.len(),
            rest: matches!(params.last(), Some(Pattern::Rest(_))),
            is_strict: matches!(&body, FunctionBody::Block(body)
                if crate::compiler::has_use_strict(body)),
            params,
            body,
            lazy: None,
        }
    }
}

impl Parser {
    /// A parser for the bytes `span` of `source`; it is shared, not copied.
    fn over(source: Rc<str>, span: Range<usize>, names: Names, reading: Reading) -> Parser {
        let mut parser = Parser {
            lexer: Lexer::starting_at(&source, span.start),
            source,
            from: span.start,
            end: span.end,
            reading,
            names,
            later: Later::default(),
            lex_error: None,
            ended: false,
            tokens: Vec::with_capacity(BATCH * 2),
            at: 0,
            pos: 0,
            prev_end: span.start as u32,
            skim: false,
            used: Vec::new(),
            noted: Vec::new(),
            noting: 0,
            notes: 0,
            tied: false,
            only_pattern: false,
            grouped: usize::MAX,
            renames: 0,
            next_hash: 0,
            marks: Vec::new(),
            room: Vec::new(),
            mark: 0,
            stack: crate::stack_floor(crate::MAX_NEST_BYTES),
            links: 0,
            evals: Vec::new(),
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
        parser.fill();
        parser
    }

    /// Asks the lexer for more tokens, after those not used yet.
    #[inline(never)]
    fn fill(&mut self) {
        if self.ended {
            return;
        }
        if self.at == self.tokens.len() || self.at > 1024 {
            self.tokens.drain(..self.at);
            self.at = 0;
        }
        let mut lexer = Lexer::resume(&self.source[..self.end], &mut self.lexer);
        for _ in 0..BATCH {
            let token = lexer.next_token(&mut self.names).unwrap_or_else(|error| {
                self.lex_error = Some(error);
                Token::EOF
            });
            self.tokens.push(token);
            if token.is_eof() {
                self.ended = true;
                break;
            }
        }
        self.lexer = lexer.pause();
    }

    /// Scans a directive prologue starting `at` tokens ahead; an unescaped
    /// `"use strict"` / `'use strict'` statement makes what follows strict.
    fn directive(&mut self, at: usize) {
        let mut i = at;
        loop {
            let token = self.at(i);
            if token.kind != TokenKind::Str {
                break;
            }
            let next = self.at(i + 1);
            let semi = next.kind == TokenKind::Punct(Punct::Semicolon);
            let ends = semi
                || next.is_eof()
                || next.kind == TokenKind::Punct(Punct::RBrace)
                || next.nl_before;
            if !ends {
                break;
            }
            if matches!(self.written(&token), "\"use strict\"" | "'use strict'") {
                self.strict = true;
                return;
            }
            i += if semi { 2 } else { 1 };
        }
    }

    /// Turns a `yield` or `await` that has just become current into a name
    /// where the context makes it one, and back where it does not.
    #[inline]
    fn classify(&mut self) {
        let kind = self.tokens[self.at].kind;
        let keyword = match kind {
            TokenKind::Keyword(k @ (Keyword::Yield | Keyword::Await)) => k,
            TokenKind::Ident(names::YIELD) | TokenKind::Reserved(names::YIELD) => Keyword::Yield,
            TokenKind::Ident(names::AWAIT) | TokenKind::Reserved(names::AWAIT) => Keyword::Await,
            _ => return,
        };
        self.classify_as(kind, keyword);
    }

    #[inline(never)]
    fn classify_as(&mut self, kind: TokenKind, keyword: Keyword) {
        let is_name = match keyword {
            Keyword::Yield => !self.generator && !self.strict,
            _ => match self.awaiting {
                Await::Keyword => false,
                Await::Name => true,
                // Only where no operand can follow.
                Await::TopLevel => matches!(
                    self.at(1).kind,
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
        if !is_name && matches!(kind, TokenKind::Reserved(_)) {
            return;
        }
        self.tokens[self.at].kind = if is_name {
            TokenKind::Ident(keyword.name())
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

    /// Whether the parameters from the current `(` on `await` or `yield`, which
    /// they may not.
    // shortcut: not looked into when a function inside them might do either.
    fn params_pause(&mut self, generator: bool, is_async: bool) -> bool {
        if !generator && !is_async {
            return false;
        }
        let (mut depth, mut pauses) = (0usize, false);
        for ahead in 0.. {
            match self.at(ahead).kind {
                TokenKind::Punct(Punct::LParen) => depth += 1,
                TokenKind::Punct(Punct::RParen) if depth <= 1 => break,
                TokenKind::Punct(Punct::RParen) => depth -= 1,
                TokenKind::Keyword(Keyword::Function) | TokenKind::Ident(names::ASYNC) => {
                    return false;
                }
                TokenKind::Keyword(Keyword::Await) => pauses |= is_async,
                TokenKind::Keyword(Keyword::Yield) => pauses |= generator,
                TokenKind::Eof => break,
                _ => {}
            }
        }
        pauses
    }

    fn function_parts(
        &mut self,
        generator: bool,
        is_async: bool,
    ) -> Result<(Vec<Pattern>, FunctionBody), JsError> {
        let awaiting = if is_async {
            Await::Keyword
        } else {
            Await::Name
        };
        let field = core::mem::replace(&mut self.field_value, false);
        let static_block = core::mem::replace(&mut self.static_block, false);
        let targets = core::mem::take(&mut self.targets);
        let parts = self.within(generator, awaiting, |parser| {
            let pauses = parser.params_pause(generator, is_async);
            let params = parser.parse_params()?;
            if pauses {
                return Err(parser.error("parameters can neither `await` nor `yield`"));
            }
            parser.directive(1);
            let body = parser.parse_body()?;
            parser.check_params(&params, &body, false)?;
            Ok((params, FunctionBody::Block(body)))
        });
        self.field_value = field;
        self.static_block = static_block;
        self.targets = targets;
        parts
    }

    /// The parameters and the body of the function `head` starts, read with
    /// `parse` or left for later.
    fn function(
        &mut self,
        head: Head,
        parse: impl Fn(&mut Self) -> Result<(Vec<Pattern>, FunctionBody), JsError>,
    ) -> Result<Parts, JsError> {
        if self.reading == Reading::Again
            && let Some(index) = self.later.at(head.start)
        {
            let row = self.later.functions[index as usize];
            self.jump(row.end);
            return Ok(Parts {
                params: Vec::new(),
                body: FunctionBody::Block(Vec::new()),
                lazy: Some(index),
                count: usize::from(row.n_params),
                rest: false,
                is_strict: row.is_strict,
            });
        }
        let is_arrow = head.kind == LaterKind::Arrow;
        let outer = (self.tied, self.only_pattern);
        (self.tied, self.only_pattern) = (false, false);
        // Each call has variables of its own, whatever loop makes it.
        let loops = core::mem::take(&mut self.loops);
        let waits = self.reading == Reading::First
            && !head.at_once
            && self.renames == 0
            && (self.skim || !self.is_short(head.start, is_arrow));
        let parts = if waits {
            self.skim_function(head, &parse)
        } else {
            parse(self).and_then(|(params, body)| {
                self.check_literals()?;
                Ok(Parts::read(params, body))
            })
        };
        self.tied = outer.0 || is_arrow && self.tied;
        self.only_pattern = outer.1;
        self.loops = loops;
        parts
    }

    /// The compiler refuses these, but it does not get to see a skimmed one.
    fn check_literals(&self) -> Result<(), JsError> {
        match self.skim && self.only_pattern {
            true => Err(self.error(NOT_A_PATTERN)),
            false => Ok(()),
        }
    }

    /// Reads a function without keeping it, if it turns out that it can wait.
    fn skim_function(
        &mut self,
        head: Head,
        parse: &dyn Fn(&mut Self) -> Result<(Vec<Pattern>, FunctionBody), JsError>,
    ) -> Result<Parts, JsError> {
        let row = self.later.functions.len();
        let params_at = self.peek().start;
        let before = (
            self.later.uses.len(),
            self.used.len(),
            self.evals.len(),
            self.private_uses.len(),
            self.functions,
        );
        let mut later = LaterFunction {
            start: head.start,
            end: 0,
            params_at,
            name: head.name,
            uses: (0, 0),
            n_params: 0,
            length: 0,
            kind: LaterKind::Never,
            is_async: head.is_async,
            is_generator: head.is_generator,
            is_strict: false,
            awaiting: self.awaiting,
            in_generator: self.generator,
        };
        self.later.functions.push(later);
        self.notes += 1;
        let noting = core::mem::replace(&mut self.noting, self.notes);
        let outer = core::mem::replace(&mut self.skim, true);
        let read = parse(self);
        self.skim = outer;
        self.noting = noting;
        let (params, body) = read?;
        if self.only_pattern {
            return Err(self.error(NOT_A_PATTERN));
        }
        later.end = self.prev_end;
        let is_arrow = head.kind == LaterKind::Arrow;
        let can_wait = later.end - later.start >= LAZY_BYTES
            && self.evals.len() == before.2
            // What an arrow has from the function around it would have to be
            // found again; a class's static block has rules of its own.
            && !(is_arrow && (self.tied || self.static_block))
            && !matches!(head.name, Some(names::YIELD | names::AWAIT))
            && params.len() <= usize::from(u16::MAX);
        let mut parts = Parts::read(params, body);
        if can_wait {
            let defaults = |p: &Pattern| matches!(p, Pattern::Default { .. } | Pattern::Rest(_));
            later.n_params = parts.count as u16;
            later.length = (parts.params.iter().position(defaults)).unwrap_or(parts.count) as u16;
            later.is_strict = parts.is_strict;
            later.kind = head.kind;
            let uses = self.later.uses.len() as u32;
            self.later.uses.extend(self.used.drain(before.1..));
            later.uses = (uses, self.later.uses.len() as u32);
            self.later.functions[row] = later;
            parts.params = Vec::new();
            parts.body = FunctionBody::Block(Vec::new());
            parts.lazy = Some(row as u32);
        } else if outer {
            // Read again with the function around it. Its names are that one's.
            if row + 1 == self.later.functions.len() {
                self.later.functions.pop();
            }
        } else {
            // It is needed now: once more, with a tree.
            self.later.functions.truncate(row);
            self.later.uses.truncate(before.0);
            self.used.truncate(before.1);
            self.evals.truncate(before.2);
            self.private_uses.truncate(before.3);
            self.functions = before.4;
            let start = Lexer::starting_at(&self.source, params_at as usize);
            let after = (
                core::mem::replace(&mut self.lexer, start),
                core::mem::take(&mut self.tokens),
                core::mem::replace(&mut self.at, 0),
                core::mem::replace(&mut self.end, later.end as usize),
                core::mem::replace(&mut self.ended, false),
            );
            self.fill();
            self.classify();
            let read = parse(self);
            (self.lexer, self.tokens, self.at, self.end, self.ended) = after;
            let (params, body) = read?;
            parts = Parts::read(params, body);
        }
        Ok(parts)
    }

    /// Whether the function whose parameters start here, and which starts at
    /// byte `start`, is too short to be left for later.
    fn is_short(&mut self, start: u32, is_arrow: bool) -> bool {
        let mut depth = 0usize;
        // An arrow may end where an expression does.
        let mut in_expression = false;
        for ahead in 0.. {
            let token = self.at(ahead);
            if token.end.saturating_sub(start) >= LAZY_BYTES {
                return false;
            }
            match token.kind {
                TokenKind::Eof => return true,
                TokenKind::Punct(punct) => match punct {
                    Punct::LParen | Punct::LBrace | Punct::LBracket => depth += 1,
                    Punct::RParen | Punct::RBrace | Punct::RBracket => {
                        if depth == 0 {
                            return true;
                        }
                        depth -= 1;
                        if depth == 0 && punct == Punct::RBrace && !in_expression {
                            return true;
                        }
                    }
                    Punct::Comma | Punct::Semicolon if depth == 0 => return true,
                    Punct::Arrow if is_arrow && depth == 0 && !in_expression => {
                        in_expression = self.at(ahead + 1).kind != TokenKind::Punct(Punct::LBrace);
                    }
                    _ => {}
                },
                TokenKind::Template {
                    head: true,
                    tail: false,
                } => depth += 1,
                TokenKind::Template {
                    head: false,
                    tail: true,
                } => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        true
    }

    /// Goes on after byte `end`, where a function that waits ends.
    fn jump(&mut self, end: u32) {
        self.prev_end = end;
        self.pos += 1;
        let ahead = &self.tokens[self.at..];
        match ahead
            .iter()
            .position(|token| token.start >= end || token.is_eof())
        {
            Some(ahead) => self.at += ahead,
            None => {
                self.lexer.leave(ahead, end as usize);
                self.tokens.clear();
                self.at = 0;
                self.fill();
            }
        }
        self.classify();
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
            script: self.script(),
        })
    }

    /// What is known of the script, for whoever compiles it.
    fn script(&mut self) -> Rc<Script> {
        self.later.functions.shrink_to_fit();
        self.later.uses.shrink_to_fit();
        Rc::new(Script {
            names: core::mem::take(&mut self.names).into(),
            later: core::mem::take(&mut self.later).into(),
        })
    }

    // ---------------------------------------------------------------- helpers

    #[inline]
    fn peek(&self) -> &Token {
        &self.tokens[self.at]
    }

    /// The token `ahead` of the current one.
    #[inline]
    fn at(&mut self, ahead: usize) -> Token {
        while self.at + ahead >= self.tokens.len() {
            if self.ended {
                return self.tokens[self.tokens.len() - 1];
            }
            self.fill();
        }
        self.tokens[self.at + ahead]
    }

    #[inline]
    fn current_kind(&self) -> TokenKind {
        self.peek().kind
    }

    /// The source of a token.
    fn written(&self, token: &Token) -> &str {
        &self.source[token.start as usize..token.end as usize]
    }

    #[inline]
    fn bump(&mut self) {
        if self.skim {
            match self.peek().kind {
                TokenKind::Ident(name) => self.note(name),
                TokenKind::Keyword(k @ (Keyword::Let | Keyword::Yield | Keyword::Await)) => {
                    self.note(k.name());
                }
                // `import.meta` and `import()` read names of the module's own.
                TokenKind::Keyword(Keyword::Import) => {
                    self.note(names::META);
                    self.note(names::IMPORT_CALL);
                }
                _ => {}
            }
        }
        self.bump_key();
    }

    /// [`Self::bump`] over a token that is only the name of a property.
    #[inline]
    fn bump_key(&mut self) {
        let token = self.peek();
        if token.is_eof() {
            return;
        }
        self.prev_end = token.end;
        self.at += 1;
        self.pos += 1;
        if self.at == self.tokens.len() {
            self.fill();
        }
        self.classify();
    }

    /// The function being skimmed uses `name`.
    #[inline]
    fn note(&mut self, name: Name) {
        self.tied |= name == names::ARGUMENTS;
        let index = name.index();
        if index >= self.noted.len() {
            self.noted.resize(self.names.len().max(index + 1), 0);
        }
        if self.noted[index] != self.noting {
            self.noted[index] = self.noting;
            self.used.push(name);
        }
    }

    /// Whether it is the first time since [`Self::new_marks`] that `name` comes.
    fn is_new(&mut self, name: Name) -> bool {
        let index = name.index();
        if index >= self.marks.len() {
            self.marks.resize(self.names.len().max(index + 1), 0);
        }
        core::mem::replace(&mut self.marks[index], self.mark) != self.mark
    }

    fn is_marked(&self, name: Name) -> bool {
        self.marks.get(name.index()) == Some(&self.mark)
    }

    fn new_marks(&mut self) {
        self.mark += 1;
    }

    #[cold]
    fn error(&self, message: &str) -> JsError {
        let (line, column) = lexer::position(&self.source, self.from, self.peek().start as usize);
        JsError::new(message, line, column)
    }

    #[inline]
    fn at_punct(&self, punct: Punct) -> bool {
        self.peek().kind == TokenKind::Punct(punct)
    }

    #[inline]
    fn eat_punct(&mut self, punct: Punct) -> bool {
        let found = self.at_punct(punct);
        if found {
            self.bump_key();
        }
        found
    }

    #[inline]
    fn expect_punct(&mut self, punct: Punct) -> Result<(), JsError> {
        if self.eat_punct(punct) {
            Ok(())
        } else {
            Err(self.error(&alloc::format!("expected `{}`", punct.as_str())))
        }
    }

    #[inline]
    fn at_kw(&self, keyword: Keyword) -> bool {
        self.peek().kind == TokenKind::Keyword(keyword)
    }

    fn eat_kw(&mut self, keyword: Keyword) -> bool {
        let found = self.at_kw(keyword);
        if found {
            self.bump();
        }
        found
    }

    fn expect_kw(&mut self, keyword: Keyword) -> Result<(), JsError> {
        if self.eat_kw(keyword) {
            Ok(())
        } else {
            Err(self.error(&alloc::format!("expected `{}`", keyword.as_str())))
        }
    }

    /// Whether the current token is the word `name`.
    #[inline]
    fn at_ident(&self, name: Name) -> bool {
        self.is_word(self.peek(), name)
    }

    #[inline]
    fn is_word(&self, token: &Token, name: Name) -> bool {
        // Spelled with escapes it is only a name, never a contextual keyword.
        token.kind == TokenKind::Ident(name)
            && (token.end - token.start) as usize == self.names.str(name).len()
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
    fn expect_property_name(&mut self) -> Result<Name, JsError> {
        let name = match self.current_kind() {
            TokenKind::Ident(name) | TokenKind::Reserved(name) => name,
            TokenKind::Keyword(keyword) => keyword.name(),
            _ => return Err(self.error("expected a property name")),
        };
        if name.is_private() {
            // It is looked for in the classes around, as a variable is.
            self.bump();
            self.private_uses.push(name);
        } else {
            self.bump_key();
        }
        Ok(name)
    }

    /// The value of the current string literal.
    fn string(&mut self) -> Name {
        let token = *self.peek();
        let text = &self.source[token.start as usize..token.end as usize];
        if token.plain {
            self.names.intern(&text[1..text.len() - 1])
        } else {
            self.names.intern(&lexer::string(text))
        }
    }

    /// An expression, unless nobody will look at it.
    #[inline]
    fn node(&self, make: impl FnOnce() -> Expr) -> Expr {
        if self.skim {
            Expr::Skimmed(Skimmed::Value)
        } else {
            make()
        }
    }

    // ------------------------------------------------------------- statements

    fn parse_statement(&mut self) -> Result<Stmt, JsError> {
        self.descend()?;
        let statement = self.parse_statement_here()?;
        Ok(match self.skim {
            true => skimmed(statement),
            false => statement,
        })
    }

    fn parse_statement_here(&mut self) -> Result<Stmt, JsError> {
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
                let function = self.parse_function_decl(self.peek().start, false)?;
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
                self.check_jump(label, false)?;
                self.expect_semicolon()?;
                Ok(Stmt::Break(label))
            }
            TokenKind::Keyword(Keyword::Continue) => {
                self.bump();
                let label = self.parse_optional_label();
                self.check_jump(label, true)?;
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
                if self.at_ident(names::ASYNC)
                    && !self.at(1).nl_before
                    && matches!(self.at(1).kind, TokenKind::Keyword(Keyword::Function))
                {
                    let start = self.peek().start;
                    self.bump_key();
                    let function = self.parse_function_decl(start, true)?;
                    return Ok(Stmt::Function(Box::new(function)));
                }
                // `label: statement`
                if matches!(self.at(1).kind, TokenKind::Punct(Punct::Colon)) {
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
                    self.targets.push((Some(name), looping));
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

    fn parse_optional_label(&mut self) -> Option<Name> {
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
    fn check_declarations(
        &mut self,
        lists: &[&[Stmt]],
        function_scope: bool,
    ) -> Result<(), JsError> {
        // Whether it declares a lexical name, and a plain function, which sloppy
        // blocks repeat.
        let kind = |statement: &Stmt| match statement {
            Stmt::Var(d) => (d.kind != VarKind::Var, false),
            Stmt::Class(_) => (true, false),
            Stmt::Function(f) => (!function_scope, !f.is_async && !f.is_generator),
            _ => (false, false),
        };
        let all = || lists.iter().flat_map(|list| list.iter());
        // Most scopes have nothing that could clash.
        if !all().any(|statement| kind(statement).0) {
            return Ok(());
        }
        let mut found = core::mem::take(&mut self.room);
        found.clear();
        for only_plain in [true, false] {
            // Plain functions first: only the others may not come again.
            if only_plain && self.strict {
                continue;
            }
            for statement in all() {
                let (is_lexical, plain) = kind(statement);
                if is_lexical && (plain && !self.strict) == only_plain {
                    declared_in(statement, &mut found);
                }
            }
            if only_plain {
                found.sort_unstable();
                found.dedup();
            }
        }
        self.new_marks();
        for &name in &found {
            // The parser's own names come more than once.
            if !self.names.str(name).starts_with('@') && !self.is_new(name) {
                return Err(self.error("this name is already declared"));
            }
        }
        let mut vars = found;
        vars.clear();
        for statement in all().filter(|statement| !kind(statement).0) {
            match statement {
                Stmt::Function(f) => vars.extend(f.name),
                other => var_names(other, &mut vars),
            }
        }
        if vars.iter().any(|&name| self.is_marked(name)) {
            return Err(self.error("this name is already declared"));
        }
        self.room = vars;
        Ok(())
    }

    /// The early errors of a parameter list. `unique` for arrows and methods.
    fn check_params(
        &mut self,
        params: &[Pattern],
        body: &[Stmt],
        unique: bool,
    ) -> Result<(), JsError> {
        let simple = params.iter().all(|p| matches!(p, Pattern::Ident(_)));
        let directive = crate::compiler::has_use_strict(body);
        if directive && !simple {
            return Err(self.error("\"use strict\" needs a simple parameter list"));
        }
        if params.is_empty() {
            return Ok(());
        }
        let mut found = core::mem::take(&mut self.room);
        found.clear();
        params.iter().for_each(|p| bound(p, &mut found));
        if self.strict || directive {
            let kept =
                |n: &Name| n.is_strict_reserved() || matches!(*n, names::EVAL | names::ARGUMENTS);
            if found.iter().any(kept) {
                return Err(self.error("invalid parameter name in strict mode"));
            }
        }
        self.new_marks();
        let repeated = found
            .iter()
            .fold(false, |repeated, &name| !self.is_new(name) || repeated);
        if repeated && (unique || !simple || self.strict || directive) {
            return Err(self.error("duplicate parameter name"));
        }
        found.clear();
        for statement in body.iter().filter(|s| is_lexical(s)) {
            declared_in(statement, &mut found);
        }
        if found.iter().any(|&name| self.is_marked(name)) {
            return Err(self.error("a parameter is declared again"));
        }
        self.room = found;
        Ok(())
    }

    fn parse_braces(&mut self) -> Result<Vec<Stmt>, JsError> {
        self.allowing_in(|parser| {
            parser.expect_punct(Punct::LBrace)?;
            let mut body = Vec::new();
            let mut first = true;
            while !parser.at_punct(Punct::RBrace) {
                if parser.peek().is_eof() {
                    return Err(parser.error("unterminated block"));
                }
                if let Some(is_async) = parser.at_using() {
                    body.extend(parser.parse_using(is_async)?);
                    break;
                }
                let statement = parser.parse_statement()?;
                // Only the first can be `"use strict"`.
                if parser.skim && matches!(statement, Stmt::Empty | Stmt::Expr(_)) {
                    if first && !matches!(statement, Stmt::Empty) {
                        body.push(statement);
                    }
                } else {
                    body.push(statement);
                }
                first = false;
            }
            parser.expect_punct(Punct::RBrace)?;
            Ok(body)
        })
    }

    /// Whether `using x` or `await using x` starts here; `true` for the latter.
    fn at_using(&mut self) -> Option<bool> {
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
                pattern: Pattern::Ident(name),
                init: Some(value),
            });
            decls.push(self.used_binding(name));
            if !self.eat_punct(Punct::Comma) {
                return Ok(decls);
            }
        }
    }

    /// `using` binds plain names only, and not `let`.
    fn using_name(&mut self) -> Result<Name, JsError> {
        match self.parse_binding_target()? {
            Pattern::Ident(name) if name != names::LET => Ok(name),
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
    fn is_using(&mut self, ahead: usize) -> bool {
        let token = self.at(ahead);
        self.is_word(&token, names::USING)
    }

    /// `using x of` or `await using x of` as the head of a loop. `using of`
    /// alone is the name `using`.
    fn at_using_of(&mut self) -> Option<bool> {
        let is_async = self.at_kw(Keyword::Await);
        let at = usize::from(is_async);
        let of = TokenKind::Ident(names::OF);
        (self.is_using(at)
            && matches!(self.at(at + 1).kind, TokenKind::Ident(_))
            && !self.at(at + 1).nl_before
            && self.at(at + 2).kind == of
            && (is_async || self.at(at + 1).kind != of))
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
        if self.skim {
            let arms = arms.into_iter().map(|arm| arm.1);
            return Ok(block_of_vars(arms.chain(last)));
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
            self.only_pattern = false;
            (None, Some(target))
        };
        if !self.at_ident(names::OF) {
            return Err(self.error("expected `of`"));
        }
        self.bump();
        let source = self.parse_assignment()?;
        self.expect_punct(Punct::RParen)?;
        let body = self.parse_loop_body()?;

        let iterator = || Expr::Ident(names::ITERATOR);
        let step = || Expr::Ident(names::STEP);
        let open = || Expr::Ident(names::OPEN);
        let set = |target, value| Expr::Assign {
            op: AssignOp::Assign,
            target: Box::new(target),
            value: Box::new(value),
        };
        let declare = |kind, name: Name, init| {
            Stmt::Var(VarDecl {
                kind,
                decls: vec![Declarator {
                    pattern: Pattern::Ident(name),
                    init,
                }],
            })
        };
        let next = Expr::Call {
            callee: Box::new(property(iterator(), names::NEXT)),
            args: Vec::new(),
            optional: false,
        };
        let advance = Expr::Sequence(vec![
            set(open(), Expr::Bool(false)),
            set(step(), Expr::Await(Box::new(next))),
        ]);
        let value = Expr::Await(Box::new(property(step(), names::VALUE)));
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
                names::ITERATOR,
                Some(call(names::ASYNC_ITERATOR, vec![source])),
            ),
            declare(VarKind::Let, names::STEP, None),
            declare(VarKind::Let, names::OPEN, None),
            Stmt::Try {
                block: vec![Stmt::While {
                    test: Expr::Unary {
                        op: UnaryOp::Not,
                        arg: Box::new(property(advance, names::DONE)),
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
                        names::ASYNC_CLOSE,
                        vec![iterator()],
                    ))))),
                    alternate: None,
                }]),
            },
        ]))
    }

    fn check_head(&mut self, pattern: &Pattern, body: &Stmt) -> Result<(), JsError> {
        let (mut names, mut vars) = (Vec::new(), Vec::new());
        bound(pattern, &mut names);
        var_names(body, &mut vars);
        self.new_marks();
        if names.iter().any(|&name| !self.is_new(name))
            || vars.iter().any(|&name| self.is_marked(name))
        {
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
    fn refuse_declaration(&mut self) -> Result<(), JsError> {
        let declaration = match self.peek().kind {
            TokenKind::Keyword(Keyword::Const | Keyword::Class) => true,
            TokenKind::Keyword(Keyword::Let) => match self.at(1).kind {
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
    fn check_name(&self, name: Name, binding: bool) -> Result<(), JsError> {
        let reserved =
            name.is_strict_reserved() || binding && matches!(name, names::EVAL | names::ARGUMENTS);
        if self.strict && reserved {
            return Err(self.error("this name is reserved in strict mode"));
        }
        Ok(())
    }

    /// `{ if }` is not a shorthand for anything.
    fn check_shorthand(&self, name: Name) -> Result<(), JsError> {
        let contextual = matches!(name, names::AWAIT | names::LET | names::YIELD);
        if Keyword::of(name).is_some() && !contextual {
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
            self.check_head(&Pattern::Ident(name), &body)?;
            let held = Stmt::Var(VarDecl {
                kind: VarKind::Const,
                decls: vec![self.used_binding(name)],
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
            if self.at_kw(Keyword::In) || self.at_ident(names::OF) {
                let of = self.at_ident(names::OF);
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
            if self.at_kw(Keyword::In) || self.at_ident(names::OF) {
                let of = self.at_ident(names::OF);
                self.check_target(&expr)?;
                self.only_pattern = false;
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
                let mut found = Vec::new();
                bound(pattern, &mut found);
                self.new_marks();
                let mut clash = found.iter().any(|&name| !self.is_new(name));
                found.clear();
                let taken = |s: &&Stmt| matches!(s, Stmt::Function(_)) || is_lexical(s);
                for statement in body.iter().filter(taken) {
                    declared_in(statement, &mut found);
                }
                clash |= found.iter().any(|&name| self.is_marked(name));
                if clash {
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
                            init: Some(ident(names::CAUGHT)),
                        }],
                    });
                    CatchHandler {
                        param: Some(Pattern::Ident(names::CAUGHT)),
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
                match self.parse_statement()? {
                    Stmt::Empty => {}
                    statement => body.push(statement),
                }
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
    /// Whether it did.
    fn shadow_private_names(&mut self) -> bool {
        let mut depth = 0usize;
        let mut declared = Vec::new();
        let mut before = TokenKind::Punct(Punct::LBrace);
        let mut end = 0;
        // Up to the last `#` there is, if there is any.
        loop {
            let token = self.at(end);
            if !self.hash_after(token.start) {
                break;
            }
            match token.kind {
                TokenKind::Punct(Punct::LBrace) => depth += 1,
                TokenKind::Punct(Punct::RBrace) if depth == 0 => break,
                TokenKind::Punct(Punct::RBrace) => depth -= 1,
                TokenKind::Eof => break,
                TokenKind::Ident(name)
                    if depth == 0
                        && name.is_private()
                        && !matches!(before, TokenKind::Punct(Punct::Dot | Punct::OptChain))
                        && !declared.contains(&name) =>
                {
                    declared.push(name);
                }
                _ => {}
            }
            before = token.kind;
            end += 1;
        }
        let level = self.private_scopes.len();
        let mut renames = false;
        for name in &mut declared {
            if !self.private_scopes.iter().any(|outer| outer.contains(name)) {
                continue;
            }
            renames = true;
            let renamed = alloc::format!("{}#{level}", self.names.str(*name));
            let renamed = self.names.intern(&renamed);
            for token in &mut self.tokens[self.at..][..end] {
                if token.kind == TokenKind::Ident(*name) {
                    token.kind = TokenKind::Ident(renamed);
                }
            }
            *name = renamed;
        }
        self.private_scopes.push(declared);
        renames
    }

    /// Whether the text goes on with a `#` somewhere after byte `at`.
    fn hash_after(&mut self, at: u32) -> bool {
        let at = at as usize;
        if self.next_hash < at || self.next_hash == 0 {
            let found = self.source.as_bytes()[at..self.end]
                .iter()
                .position(|&b| b == b'#');
            self.next_hash = found.map_or(usize::MAX, |found| at + found);
        }
        self.next_hash != usize::MAX
    }

    fn parse_class(&mut self, is_declaration: bool) -> Result<Class, JsError> {
        let start = self.peek().start;
        // All of a class is strict code, its name and heritage included.
        let strict = core::mem::replace(&mut self.strict, true);
        self.bump();
        self.functions += 1;
        let name = if let TokenKind::Ident(n) = self.current_kind() {
            self.check_name(n, true)?;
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
        let renames = self.shadow_private_names();
        self.renames += usize::from(renames);
        // The heritage does not see this class's names.
        let uses = self.private_uses.len();
        let derived = super_class.is_some();
        let mut members = Vec::new();
        // Private names declared, and whether an accessor may still pair.
        let mut private: NameMap<Option<(MethodKind, bool)>> = NameMap::default();
        let mut constructed = false;
        while !self.at_punct(Punct::RBrace) {
            if self.eat_punct(Punct::Semicolon) {
                continue;
            }
            if self.peek().is_eof() {
                return Err(self.error("unterminated class body"));
            }
            if self.at_ident(names::STATIC)
                && matches!(self.at(1).kind, TokenKind::Punct(Punct::LBrace))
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
                    parser.check_literals()?;
                    parser.check_declarations(&[&body], true)
                })?;
                (self.returns, self.static_block, self.field_value) = outer;
                self.leave_function(context);
                self.targets = targets;
                if !self.skim {
                    members.push(class_initialiser(true, PropKey::Ident(names::EMPTY), body));
                }
                continue;
            }
            let mut is_static = false;
            self.member = self.peek().start;
            if self.at_ident(names::STATIC)
                && !self.at(1).nl_before
                && (self.key_follows() || matches!(self.at(1).kind, TokenKind::Punct(Punct::Star)))
            {
                self.bump();
                is_static = true;
                self.member = self.peek().start;
            }
            let is_async = self.at_ident(names::ASYNC)
                && !self.at(1).nl_before
                && (self.key_follows() || matches!(self.at(1).kind, TokenKind::Punct(Punct::Star)));
            if is_async {
                self.bump();
            }
            let is_generator = self.eat_punct(Punct::Star);
            let mut kind = MethodKind::Method;
            if (self.at_ident(names::GET) || self.at_ident(names::SET)) && self.key_follows() {
                kind = if self.at_ident(names::GET) {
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
                let special = *n == names::CONSTRUCTOR;
                let constructor = special && !is_static && !field;
                let bad = (special && field)
                    || (constructor && (kind != MethodKind::Method || is_async || is_generator))
                    || (constructor && constructed)
                    || (*n == names::PROTOTYPE && is_static)
                    || self.names.str(*n) == "@@#constructor";
                constructed |= constructor;
                if bad {
                    return Err(self.error("this class element is not allowed"));
                }
            }
            if let PropKey::Ident(n) = &key
                && n.is_private()
            {
                let accessor =
                    matches!(kind, MethodKind::Get | MethodKind::Set).then_some((kind, is_static));
                if let Some(before) = private.insert(*n, accessor) {
                    let paired = matches!((&before, &accessor),
                        (Some((a, s)), Some((b, t))) if a != b && s == t);
                    if !paired {
                        return Err(self.error("this private name is already declared"));
                    }
                    private.insert(*n, None);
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
                    Expr::Ident(names::UNDEFINED)
                };
                // shortcut: `accessor x` (decorators proposal) stays two fields.
                if !matches!(&key, PropKey::Ident(n) if *n == names::ACCESSOR)
                    && !self.at_punct(Punct::Semicolon)
                    && !self.at_punct(Punct::RBrace)
                    && !self.peek().nl_before
                {
                    return Err(self.error("expected `;` after a field"));
                }
                // Of a skimmed initialiser nothing is asked.
                if self.skim {
                    self.check_literals()?;
                    continue;
                }
                let value_key = match &key {
                    PropKey::Computed(expr) => PropKey::Computed(expr.clone()),
                    PropKey::Ident(name) => PropKey::Ident(*name),
                    PropKey::Str(text) => PropKey::Str(*text),
                    PropKey::Number(n) => PropKey::Number(*n),
                };
                let property = match value_key {
                    // Computed, so that defining a private field is not
                    // taken for a write to one that must already be there.
                    PropKey::Ident(name) if name.is_private() => {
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
            let constructor = !is_static && matches!(&key, PropKey::Ident(names::CONSTRUCTOR));
            let outer = core::mem::replace(&mut self.super_call, derived && constructor);
            let function = self.parse_method_function(kind, is_async, is_generator, constructor);
            self.super_call = outer;
            let function = function?;
            if self.skim {
                continue;
            }
            if constructor {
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
            .extend(outside.into_iter().filter(|n| !private.contains(*n)));
        self.private_scopes.pop();
        self.renames -= usize::from(renames);
        self.strict = strict;
        self.expect_punct(Punct::RBrace)?;
        Ok(Class {
            span: self.span_from(start),
            name,
            super_class,
            members,
        })
    }

    /// Whether the token after this one starts a property key.
    fn key_follows(&mut self) -> bool {
        matches!(
            self.at(1).kind,
            TokenKind::Ident(_)
                | TokenKind::Keyword(_)
                | TokenKind::Str
                | TokenKind::Number
                | TokenKind::BigInt
                | TokenKind::Punct(Punct::LBracket)
        )
    }

    /// `#x` names a class member, not a property of a literal or a pattern.
    fn check_not_private(&self, key: &PropKey) -> Result<(), JsError> {
        match key {
            PropKey::Ident(n) if n.is_private() => {
                Err(self.error("a private name is not allowed here"))
            }
            _ => Ok(()),
        }
    }

    fn parse_property_key(&mut self) -> Result<PropKey, JsError> {
        let kind = self.current_kind();
        match kind {
            TokenKind::Ident(name) | TokenKind::Reserved(name) => {
                self.bump_key();
                Ok(PropKey::Ident(name))
            }
            TokenKind::Keyword(keyword) => {
                self.bump_key();
                Ok(PropKey::Ident(keyword.name()))
            }
            TokenKind::Str => {
                let value = self.string();
                self.bump_key();
                Ok(PropKey::Str(value))
            }
            TokenKind::Number => {
                let value = lexer::number(self.written(self.peek()));
                self.bump_key();
                Ok(PropKey::Number(value))
            }
            TokenKind::BigInt => {
                let big = lexer::big_int(self.written(self.peek()));
                self.bump_key();
                let digits = big.map(|big| crate::bigint::to_radix(&big, 10));
                Ok(PropKey::Str(self.names.intern(&digits.unwrap_or_default())))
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

    /// The source from byte `start` up to here.
    fn span_from(&self, start: u32) -> Range<usize> {
        start as usize..self.prev_end.max(start) as usize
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

    fn parse_function_decl(&mut self, start: u32, is_async: bool) -> Result<Function, JsError> {
        self.expect_kw(Keyword::Function)?;
        let is_generator = self.eat_punct(Punct::Star);
        let TokenKind::Ident(name) = self.current_kind() else {
            return Err(self.error("a function declaration needs a name"));
        };
        self.bump();
        self.check_name(name, true)?;
        self.rest_of_function(start, Some(name), is_async, is_generator, false)
    }

    /// The function whose `function` is the current token; `start` is where
    /// its `async` is, or the same.
    fn parse_function_expr(
        &mut self,
        start: u32,
        is_async: bool,
        at_once: bool,
    ) -> Result<Function, JsError> {
        self.expect_kw(Keyword::Function)?;
        let is_generator = self.eat_punct(Punct::Star);
        let name = if let TokenKind::Ident(n) = self.current_kind() {
            self.bump();
            Some(n)
        } else if !is_generator && !self.strict && self.at_kw(Keyword::Yield) {
            // A plain function expression names itself, outside any generator.
            self.bump();
            Some(names::YIELD)
        } else {
            None
        };
        if let Some(name) = name {
            self.check_name(name, true)?;
            if is_generator && name == names::YIELD {
                return Err(self.error("`yield` cannot name a generator"));
            }
            if is_async && name == names::AWAIT {
                return Err(self.error("`await` cannot name an async function"));
            }
        }
        self.rest_of_function(start, name, is_async, is_generator, at_once)
    }

    fn rest_of_function(
        &mut self,
        start: u32,
        name: Option<Name>,
        is_async: bool,
        is_generator: bool,
        at_once: bool,
    ) -> Result<Function, JsError> {
        self.functions += 1;
        let outer = self.enter_function(false);
        let head = Head {
            start,
            kind: LaterKind::Function,
            name,
            is_async,
            is_generator,
            at_once,
        };
        let parts = self.function(head, |parser| parser.function_parts(is_generator, is_async));
        self.leave_function(outer);
        let parts = parts?;
        if let Some(name) = name
            && parts.is_strict
        {
            let outer = core::mem::replace(&mut self.strict, true);
            let checked = self.check_name(name, true);
            self.strict = outer;
            checked?;
        }
        Ok(self.finished(head, parts))
    }

    fn finished(&self, head: Head, parts: Parts) -> Function {
        Function {
            span: self.span_from(head.start),
            name: head.name,
            params: parts.params,
            body: parts.body,
            is_arrow: head.kind == LaterKind::Arrow,
            is_async: head.is_async,
            is_generator: head.is_generator,
            lazy: parts.lazy,
        }
    }

    fn check_jump(&self, label: Option<Name>, is_continue: bool) -> Result<(), JsError> {
        let found = self.targets.iter().any(|(name, looping)| match label {
            Some(label) => *name == Some(label) && (*looping || !is_continue),
            None => name.is_none() && (*looping || !is_continue),
        });
        match found {
            true => Ok(()),
            false => Err(self.error("`break` or `continue` with nowhere to go")),
        }
    }

    /// A method of a class or an object, from its `(`.
    fn parse_method_function(
        &mut self,
        kind: MethodKind,
        is_async: bool,
        is_generator: bool,
        constructor: bool,
    ) -> Result<Function, JsError> {
        self.functions += 1;
        let call = self.super_call;
        let outer = self.enter_function(true);
        self.super_call = call;
        let head = Head {
            start: self.member,
            kind: LaterKind::Method,
            name: None,
            is_async,
            is_generator,
            // It runs along with the class around it.
            at_once: constructor,
        };
        let parts = self.function(head, |parser| {
            let (params, body) = parser.function_parts(is_generator, is_async)?;
            if let FunctionBody::Block(body) = &body {
                parser.check_params(&params, body, true)?;
            }
            Ok((params, body))
        });
        self.leave_function(outer);
        let parts = parts?;
        if kind == MethodKind::Get && parts.count > 0 {
            return Err(self.error("getter takes no parameters"));
        }
        if kind == MethodKind::Set && (parts.count != 1 || parts.rest) {
            return Err(self.error("setter takes one parameter"));
        }
        Ok(self.finished(head, parts))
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

    /// Whether the `)` matching the `(` that is `ahead` has a `=>` after it, on
    /// its line.
    fn arrow_follows(&mut self, ahead: usize) -> bool {
        let first = self.at(ahead + 1);
        if self.reading != Reading::Exact {
            // Most parentheses do not start as a parameter list does.
            let may = match first.kind {
                TokenKind::Punct(
                    Punct::RParen | Punct::LBrace | Punct::LBracket | Punct::Ellipsis,
                ) => true,
                TokenKind::Ident(_)
                | TokenKind::Reserved(_)
                | TokenKind::Keyword(Keyword::Yield | Keyword::Await | Keyword::Let) => {
                    matches!(
                        self.at(ahead + 2).kind,
                        TokenKind::Punct(Punct::RParen | Punct::Comma | Punct::Assign)
                    )
                }
                _ => false,
            };
            if !may {
                return false;
            }
        }
        let close = ahead + self.partner(ahead);
        let next = self.at(close + 1);
        next.kind == TokenKind::Punct(Punct::Arrow) && !next.nl_before
    }

    /// How far the `)` of the `(` that is `ahead` is from it; 0 if it has none.
    fn partner(&mut self, ahead: usize) -> usize {
        let mut open = Vec::new();
        for at in ahead.. {
            let token = self.at(at);
            match token.kind {
                // One that was looked at before.
                TokenKind::Punct(Punct::LParen) if token.partner > 0 && at == ahead => {
                    return token.partner as usize;
                }
                TokenKind::Punct(Punct::LParen) => open.push(at),
                TokenKind::Punct(Punct::RParen) => {
                    if let Some(from) = open.pop() {
                        self.tokens[self.at + from].partner = (at - from) as u32;
                    }
                    if open.is_empty() {
                        return at - ahead;
                    }
                }
                TokenKind::Eof => break,
                _ => {}
            }
        }
        0
    }

    /// The parameters and the body of an arrow function.
    fn arrow_parts(&mut self, is_async: bool) -> Result<(Vec<Pattern>, FunctionBody), JsError> {
        let params = if let TokenKind::Ident(name) = self.current_kind() {
            self.bump_key();
            vec![Pattern::Ident(name)]
        } else {
            self.parse_params()?
        };
        self.expect_punct(Punct::Arrow)?;
        let body = self.parse_arrow_body(is_async)?;
        match &body {
            FunctionBody::Block(body) => self.check_params(&params, body, true)?,
            FunctionBody::Expr(_) => self.check_params(&params, &[], true)?,
        }
        Ok((params, body))
    }

    /// Recognise an arrow function at the current position, or leave it there.
    fn try_parse_arrow(&mut self) -> Result<Option<Expr>, JsError> {
        let is_async = match self.current_kind() {
            TokenKind::Punct(Punct::LParen) => {
                if !self.arrow_follows(0) {
                    return Ok(None);
                }
                false
            }
            TokenKind::Ident(name) => {
                let next = self.at(1);
                let arrow = TokenKind::Punct(Punct::Arrow);
                // `x => …`, `async x => …` and `async (…) => …`
                if next.kind == arrow && !next.nl_before {
                    false
                } else if name == names::ASYNC
                    && !next.nl_before
                    && match next.kind {
                        TokenKind::Ident(_) => {
                            let after = self.at(2);
                            after.kind == arrow && !after.nl_before
                        }
                        TokenKind::Punct(Punct::LParen) => {
                            self.at_ident(names::ASYNC) && self.arrow_follows(1)
                        }
                        _ => false,
                    }
                {
                    true
                } else {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        };
        let head = Head {
            start: self.peek().start,
            kind: LaterKind::Arrow,
            name: None,
            is_async,
            is_generator: false,
            at_once: self.grouped == self.pos,
        };
        if is_async {
            self.bump_key();
        }
        self.functions += 1;
        let parts = self.function(head, |parser| parser.arrow_parts(is_async))?;
        let function = self.finished(head, parts);
        Ok(Some(self.node(|| Expr::Function(Box::new(function)))))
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
                self.check_name(name, true)?;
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
                        if self.eat_punct(Punct::Colon) {
                            let value = self.parse_binding_pattern()?;
                            props.push(ObjectPatternProp::Key { key, value });
                        } else if let PropKey::Ident(name) = key {
                            let default = if self.eat_punct(Punct::Assign) {
                                Some(Box::new(self.parse_assignment()?))
                            } else {
                                None
                            };
                            self.check_shorthand(name)?;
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
        if self.skim {
            while self.eat_punct(Punct::Comma) {
                self.parse_assignment()?;
            }
            return Ok(Expr::Skimmed(Skimmed::Value));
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
        let pattern = core::mem::take(&mut self.only_pattern);
        let expr = self.parse_assignment_here();
        self.links = self.links.max(outer);
        self.only_pattern |= pattern;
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
            // What the literals inside a pattern have is right there.
            self.only_pattern &= !(op == AssignOp::Assign && left.is_destructuring_target());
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
            if self.skim {
                return Ok(Expr::Skimmed(match op {
                    AssignOp::Assign => Skimmed::Assigned,
                    _ => Skimmed::Value,
                }));
            }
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
            Expr::Ident(names::EVAL | names::ARGUMENTS) if self.strict => {
                Err(self.error("`eval` and `arguments` cannot be assigned"))
            }
            Expr::Ident(_) | Expr::Member { .. } => Ok(()),
            Expr::Skimmed(
                Skimmed::Member
                | Skimmed::PrivateMember
                | Skimmed::Assigned
                | Skimmed::Literal(true),
            ) => Ok(()),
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
                            self.check_target(&Expr::Ident(*name))?;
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

    /// Whether [`Self::check_target`] would take `item` as the element of a
    /// pattern, the last one or not.
    fn is_element(&self, item: &Expr, spread: bool, last: bool) -> bool {
        let defaults = matches!(item, Expr::Skimmed(Skimmed::Assigned) | Expr::Assign { .. });
        !(spread && (defaults || !last)) && self.check_quietly(item)
    }

    fn check_quietly(&self, item: &Expr) -> bool {
        match item {
            Expr::Ident(name) => !(self.strict && matches!(*name, names::EVAL | names::ARGUMENTS)),
            Expr::Skimmed(what) => !matches!(
                what,
                Skimmed::Value | Skimmed::Logical(_) | Skimmed::Literal(false)
            ),
            _ => false,
        }
    }

    fn assign_op(&self) -> Option<AssignOp> {
        let punct = match self.peek().kind {
            TokenKind::Punct(p) => p,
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
        if !self.at_punct(Punct::Question) {
            return Ok(last);
        }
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
        if self.skim {
            return Ok(Expr::Skimmed(Skimmed::Value));
        }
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
        match self.peek().kind {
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
            let nullish = op == BinaryOp::Nullish;
            let short = matches!(op, BinaryOp::LogicalAnd | BinaryOp::LogicalOr);
            if (nullish || short) && !left_paren && is_logical(&left, short) {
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
            if nullish && !right_paren && is_logical(&right, false) {
                return Err(self.error("cannot mix `??` with `&&` or `||` without parentheses"));
            }
            self.link()?;
            left = if self.skim {
                Expr::Skimmed(match nullish || short {
                    true => Skimmed::Logical(op),
                    false => Skimmed::Value,
                })
            } else {
                Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                }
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
        if self.strict && matches!(expr, Expr::Ident(names::EVAL | names::ARGUMENTS)) {
            return Err(self.error("strict code cannot modify `eval` or `arguments`"));
        }
        Ok(())
    }

    fn parse_unary(&mut self) -> Result<Expr, JsError> {
        self.descend()?;
        let op = match self.peek().kind {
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
            if op == UnaryOp::Not {
                self.grouped = self.pos;
            }
            let arg = self.parse_unary()?;
            if self.at_punct(Punct::StarStar) {
                return Err(self.error("unary expression cannot be the base of `**`"));
            }
            if op == UnaryOp::Delete && self.strict && matches!(arg, Expr::Ident(_)) {
                return Err(self.error("strict code cannot delete a name"));
            }
            if op == UnaryOp::Delete
                && (matches!(&arg, Expr::Member { property: MemberProperty::Named(n), .. }
                    if n.is_private())
                    || matches!(arg, Expr::Skimmed(Skimmed::PrivateMember)))
            {
                return Err(self.error("a private member cannot be deleted"));
            }
            self.last_was_paren = false;
            return Ok(self.node(|| Expr::Unary {
                op,
                arg: Box::new(arg),
            }));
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
            return Ok(self.node(|| Expr::Update {
                op,
                prefix: true,
                arg: Box::new(arg),
            }));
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
            return Ok(self.node(|| Expr::Await(Box::new(arg))));
        }
        self.parse_postfix()
    }

    /// `object.name`; `object` is `expr` in `expr?.name`, too.
    fn member(&self, object: Expr, property: MemberProperty, optional: bool) -> Expr {
        if self.skim {
            let private = matches!(property, MemberProperty::Named(name) if name.is_private());
            return Expr::Skimmed(match private {
                true => Skimmed::PrivateMember,
                false => Skimmed::Member,
            });
        }
        Expr::Member {
            object: Box::new(object),
            property,
            optional,
        }
    }

    /// `object[index]`.
    fn element(&self, object: Expr, index: Expr, optional: bool) -> Expr {
        if self.skim {
            return Expr::Skimmed(Skimmed::Member);
        }
        self.member(object, MemberProperty::Computed(Box::new(index)), optional)
    }

    fn parse_postfix(&mut self) -> Result<Expr, JsError> {
        let mut expr = self.parse_primary()?;
        let mut chain = false;
        loop {
            self.link()?;
            if self.at_punct(Punct::Dot) {
                self.bump();
                let name = self.expect_property_name()?;
                expr = self.member(expr, MemberProperty::Named(name), false);
            } else if self.at_punct(Punct::LBracket) {
                self.bump();
                let index = self.parse_expression()?;
                self.expect_punct(Punct::RBracket)?;
                expr = self.element(expr, index, false);
            } else if self.at_punct(Punct::LParen) {
                if matches!(expr, Expr::Ident(names::EVAL)) {
                    self.evals.push(self.peek().start as usize);
                }
                let args = self.parse_arguments()?;
                expr = self.node(|| Expr::Call {
                    callee: Box::new(expr),
                    args,
                    optional: false,
                });
            } else if self.at_punct(Punct::OptChain) {
                self.bump();
                chain = true;
                if self.at_punct(Punct::LParen) {
                    let args = self.parse_arguments()?;
                    expr = self.node(|| Expr::Call {
                        callee: Box::new(expr),
                        args,
                        optional: true,
                    });
                } else if self.at_punct(Punct::LBracket) {
                    self.bump();
                    let index = self.parse_expression()?;
                    self.expect_punct(Punct::RBracket)?;
                    expr = self.element(expr, index, true);
                } else {
                    let name = self.expect_property_name()?;
                    expr = self.member(expr, MemberProperty::Named(name), true);
                }
            } else if matches!(self.peek().kind, TokenKind::Template { head: true, .. }) {
                if chain {
                    return Err(self.error("tagged template cannot follow an optional chain"));
                }
                let template = self.parse_template(true)?;
                self.last_was_paren = false;
                expr = self.node(|| Expr::TaggedTemplate {
                    tag: Box::new(expr),
                    template: Box::new(template),
                });
            } else if self.at_punct(Punct::Inc) && !self.peek().nl_before {
                self.bump();
                if chain {
                    return Err(self.error("invalid left side of `++`"));
                }
                self.check_update_target(&expr)?;
                self.last_was_paren = false;
                expr = self.node(|| Expr::Update {
                    op: UpdateOp::Inc,
                    prefix: false,
                    arg: Box::new(expr),
                });
            } else if self.at_punct(Punct::Dec) && !self.peek().nl_before {
                self.bump();
                if chain {
                    return Err(self.error("invalid left side of `--`"));
                }
                self.check_update_target(&expr)?;
                self.last_was_paren = false;
                expr = self.node(|| Expr::Update {
                    op: UpdateOp::Dec,
                    prefix: false,
                    arg: Box::new(expr),
                });
            } else {
                break;
            }
            self.last_was_paren = false;
        }
        self.links -= 1;
        Ok(if chain {
            self.node(|| Expr::Chain(Box::new(expr)))
        } else {
            expr
        })
    }

    fn parse_arguments(&mut self) -> Result<Vec<Argument>, JsError> {
        self.allowing_in(|parser| {
            parser.expect_punct(Punct::LParen)?;
            let mut args = Vec::new();
            while !parser.at_punct(Punct::RParen) {
                let is_spread = parser.eat_punct(Punct::Ellipsis);
                let value = parser.parse_assignment()?;
                if !parser.skim {
                    args.push(if is_spread {
                        Argument::Spread(value)
                    } else {
                        Argument::Expr(value)
                    });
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
        let token = *self.peek();
        if self.strict && matches!(token.kind, TokenKind::Number | TokenKind::Str) {
            let text = self.written(&token);
            let bytes = text.as_bytes();
            if match token.kind {
                TokenKind::Number => {
                    bytes[0] == b'0' && bytes.get(1).is_some_and(u8::is_ascii_digit)
                }
                _ => !token.plain && bad_escape(text),
            } {
                return Err(self.error("strict code has no octal literals or escapes"));
            }
        }
        match token.kind {
            TokenKind::Number => {
                let expr = self.node(|| Expr::Number(lexer::number(self.written(&token))));
                self.bump_key();
                Ok(expr)
            }
            TokenKind::BigInt => {
                let value = lexer::big_int(self.written(&token));
                self.bump_key();
                Ok(value.map_or(Expr::Null, |value| self.node(|| Expr::BigInt(value))))
            }
            TokenKind::Str => {
                // The text of `"use strict"` is asked for even when skimming.
                let short = token.end - token.start == 12;
                let expr = if self.skim && token.plain && !short {
                    Expr::Skimmed(Skimmed::Value)
                } else {
                    match self.string() {
                        name if self.skim && name != names::USE_STRICT => {
                            Expr::Skimmed(Skimmed::Value)
                        }
                        name => Expr::Str(name),
                    }
                };
                self.bump_key();
                Ok(expr)
            }
            TokenKind::Regex => {
                self.bump_key();
                let (pattern, flags) =
                    lexer::regex(&self.source[token.start as usize..token.end as usize]);
                // The second time it is known to be right.
                if self.reading != Reading::Again
                    && let Err(why) = crate::regex::Regex::within(pattern, flags, self.stack)
                {
                    return Err(self.error(&why));
                }
                if self.skim {
                    return Ok(Expr::Skimmed(Skimmed::Value));
                }
                Ok(Expr::Regex {
                    pattern: self.names.intern(pattern),
                    flags: self.names.intern(flags),
                })
            }
            TokenKind::Template { .. } => {
                let template = self.parse_template(false)?;
                Ok(self.node(|| Expr::Template(Box::new(template))))
            }
            TokenKind::Ident(name) => {
                self.check_name(name, false)?;
                if self.field_value && name == names::ARGUMENTS {
                    return Err(self.error("`arguments` in a field initialiser"));
                }
                let is_async = self.at_ident(names::ASYNC) && !self.at(1).nl_before;
                let at_once = self.grouped == self.pos;
                self.bump();
                if is_async && self.at_kw(Keyword::Function) {
                    let function = self.parse_function_expr(token.start, true, at_once)?;
                    return Ok(self.node(|| Expr::Function(Box::new(function))));
                }
                // `#name in obj` asks for the private member itself.
                if name.is_private() && self.at_kw(Keyword::In) {
                    return Ok(self.node(|| Expr::Str(name)));
                }
                Ok(Expr::Ident(name))
            }
            TokenKind::Keyword(Keyword::This) => {
                self.bump_key();
                if self.skim {
                    self.note(names::THIS);
                }
                Ok(self.node(|| Expr::This))
            }
            TokenKind::Keyword(Keyword::Super) => {
                self.bump_key();
                self.tied = true;
                if self.at_punct(Punct::LParen) && !self.super_call {
                    return Err(self.error("`super()` outside a derived constructor"));
                }
                if !self.at_punct(Punct::LParen) && !self.super_property {
                    return Err(self.error("`super` outside a method"));
                }
                if self.at_punct(Punct::Dot)
                    && matches!(self.at(1).kind, TokenKind::Ident(n) if n.is_private())
                {
                    return Err(self.error("`super` has no private members"));
                }
                Ok(self.node(|| Expr::Super))
            }
            TokenKind::Keyword(Keyword::True) => {
                self.bump();
                Ok(self.node(|| Expr::Bool(true)))
            }
            TokenKind::Keyword(Keyword::False) => {
                self.bump();
                Ok(self.node(|| Expr::Bool(false)))
            }
            TokenKind::Keyword(Keyword::Null) => {
                self.bump();
                Ok(self.node(|| Expr::Null))
            }
            TokenKind::Keyword(Keyword::Function) => {
                let at_once = self.grouped == self.pos;
                let function = self.parse_function_expr(token.start, false, at_once)?;
                Ok(self.node(|| Expr::Function(Box::new(function))))
            }
            TokenKind::Keyword(Keyword::Class) => {
                let class = self.parse_class(false)?;
                Ok(self.node(|| Expr::Class(Box::new(class))))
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
                    let values = self.parse_assignment()?;
                    return Ok(self.node(|| Expr::YieldStar(Box::new(values))));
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
                        Some(self.parse_assignment()?)
                    };
                Ok(self.node(|| Expr::Yield(argument.map(Box::new))))
            }
            TokenKind::Keyword(Keyword::Import) => {
                self.bump();
                // `import.meta`, `import.source(…)`, `import.defer(…)`, `import(…)`.
                let mut phase = None;
                if self.eat_punct(Punct::Dot) {
                    if self.at_ident(names::META_WORD) {
                        if !self.is_module {
                            return Err(self.error("`import.meta` is only valid in a module"));
                        }
                        self.bump();
                        return Ok(Expr::Ident(names::META));
                    }
                    if self.at_ident(names::SOURCE) {
                        phase = Some(names::SOURCE);
                    } else if self.at_ident(names::DEFER) {
                        phase = Some(names::DEFER);
                    } else {
                        return Err(self.error("expected `import.meta`"));
                    }
                    self.bump();
                }
                self.expect_punct(Punct::LParen)?;
                let mut args = alloc::vec![self.allowing_in(Self::parse_assignment)?];
                if phase != Some(names::SOURCE)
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
                        args.push(Expr::Ident(names::UNDEFINED));
                    }
                    args.push(Expr::Str(phase));
                }
                Ok(self.node(|| call(names::IMPORT_CALL, args)))
            }
            TokenKind::Keyword(k) => {
                Err(self.error(&alloc::format!("unexpected keyword `{}`", k.as_str())))
            }
            TokenKind::Punct(Punct::LParen) => {
                self.bump();
                self.grouped = self.pos;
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
                || !matches!(self.at(2).kind, TokenKind::Ident(names::META_WORD)))
        {
            return Err(self.error("`import()` cannot be constructed"));
        }
        if self.eat_punct(Punct::Dot) {
            let unescaped_target = self.at_ident(names::TARGET);
            self.expect_property_name()?;
            if !unescaped_target {
                return Err(self.error("expected `new.target`"));
            }
            if !self.new_target {
                return Err(self.error("`new.target` outside a function"));
            }
            self.tied = true;
            return Ok(self.node(|| Expr::NewTarget));
        }
        let mut callee = self.parse_primary()?;
        loop {
            self.link()?;
            if self.at_punct(Punct::Dot) {
                self.bump();
                let name = self.expect_property_name()?;
                callee = self.member(callee, MemberProperty::Named(name), false);
            } else if self.at_punct(Punct::LBracket) {
                self.bump();
                let index = self.parse_expression()?;
                self.expect_punct(Punct::RBracket)?;
                callee = self.element(callee, index, false);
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
        Ok(self.node(|| Expr::New {
            callee: Box::new(callee),
            args,
        }))
    }

    fn parse_array_literal(&mut self) -> Result<Expr, JsError> {
        self.expect_punct(Punct::LBracket)?;
        let mut elements = Vec::new();
        let mut rest_comma = false;
        let mut pattern = true;
        while !self.at_punct(Punct::RBracket) {
            if self.at_punct(Punct::Comma) {
                self.bump();
                if !self.skim {
                    elements.push(None);
                }
                continue;
            }
            let is_spread = self.eat_punct(Punct::Ellipsis);
            let element = self.parse_assignment()?;
            if self.skim {
                // A comma after the last one is judged on its own, below.
                let last = self.at_punct(Punct::RBracket)
                    || self.at(1).kind == TokenKind::Punct(Punct::RBracket);
                pattern = pattern && self.is_element(&element, is_spread, last);
            } else if is_spread {
                elements.push(Some(Expr::Spread(Box::new(element))));
            } else {
                elements.push(Some(element));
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
        Ok(match self.skim {
            true => Expr::Skimmed(Skimmed::Literal(pattern)),
            false => Expr::Array(elements),
        })
    }

    fn parse_object_literal(&mut self) -> Result<Expr, JsError> {
        self.expect_punct(Punct::LBrace)?;
        let mut props = Vec::new();
        let mut rest_comma = false;
        let (mut pattern, mut has_proto) = (true, false);
        while !self.at_punct(Punct::RBrace) {
            let is_spread = self.eat_punct(Punct::Ellipsis);
            if is_spread {
                let source = self.parse_assignment()?;
                if self.skim {
                    let last = self.at_punct(Punct::RBrace)
                        || self.at(1).kind == TokenKind::Punct(Punct::RBrace);
                    let simple = matches!(source, Expr::Ident(_)) || source.is_simple_target();
                    pattern = pattern && simple && self.is_element(&source, true, last);
                } else {
                    props.push(ObjectProp::Spread(source));
                }
            } else {
                self.member = self.peek().start;
                let is_generator = self.eat_punct(Punct::Star);
                let mut kind = MethodKind::Method;
                let mut is_async = false;
                if self.at_ident(names::GET) || self.at_ident(names::SET) {
                    if self.key_follows() {
                        kind = if self.at_ident(names::GET) {
                            MethodKind::Get
                        } else {
                            MethodKind::Set
                        };
                        self.bump();
                    }
                } else if self.at_ident(names::ASYNC)
                    && !self.at(1).nl_before
                    && (self.key_follows()
                        || matches!(self.at(1).kind, TokenKind::Punct(Punct::Star)))
                {
                    is_async = true;
                    self.bump();
                }
                let is_generator = is_generator || (is_async && self.eat_punct(Punct::Star));
                let key = self.parse_property_key()?;
                if matches!(&key, PropKey::Ident(name) if name.is_private()) {
                    return Err(self.error("a private name is not allowed here"));
                }
                if self.at_punct(Punct::LParen) {
                    let function =
                        self.parse_method_function(kind, is_async, is_generator, false)?;
                    pattern = false;
                    if !self.skim {
                        props.push(ObjectProp::Method {
                            kind,
                            key,
                            function: Box::new(function),
                        });
                    }
                } else if self.eat_punct(Punct::Colon) {
                    let value = self.parse_assignment()?;
                    if self.skim {
                        pattern = pattern && self.is_element(&value, false, true);
                        let proto = matches!(
                            key,
                            PropKey::Ident(names::PROTO) | PropKey::Str(names::PROTO)
                        );
                        self.only_pattern |= proto && has_proto;
                        has_proto |= proto;
                    } else {
                        props.push(ObjectProp::KeyValue { key, value });
                    }
                } else if let PropKey::Ident(name) = key {
                    if is_async || kind != MethodKind::Method {
                        return Err(self.error("expected `:` or `(`"));
                    }
                    // `({ name = value } = …)`; not valid as a plain literal.
                    if self.eat_punct(Punct::Assign) {
                        let value = self.parse_assignment()?;
                        if self.skim {
                            self.note(name);
                            self.only_pattern = true;
                            pattern = pattern && self.check_quietly(&Expr::Ident(name));
                        } else {
                            let value = Expr::Assign {
                                op: AssignOp::Assign,
                                target: Box::new(Expr::Ident(name)),
                                value: Box::new(value),
                            };
                            props.push(ObjectProp::CoverInit { name, value });
                        }
                    } else {
                        self.check_shorthand(name)?;
                        if self.skim {
                            self.note(name);
                            pattern = pattern && self.check_quietly(&Expr::Ident(name));
                        } else {
                            props.push(ObjectProp::Shorthand(name));
                        }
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
        Ok(match self.skim {
            true => Expr::Skimmed(Skimmed::Literal(pattern)),
            false => Expr::Object(props),
        })
    }

    /// Only one with a tag, which gets the text as well, may have escapes that
    /// are none.
    fn parse_template(&mut self, tagged: bool) -> Result<TemplateLiteral, JsError> {
        let mut quasis = Vec::new();
        let mut raws = Vec::new();
        let mut expressions = Vec::new();
        let mut bad = false;
        loop {
            let token = *self.peek();
            let TokenKind::Template { tail, .. } = token.kind else {
                return Err(self.error("expected a template chunk"));
            };
            self.bump_key();
            let text = &self.source[token.start as usize..token.end as usize];
            let text = lexer::template_text(text, tail);
            if !token.plain {
                let raw = text.replace("\r\n", "\n");
                bad |= bad_escape(&raw);
                if !self.skim {
                    quasis.push(self.names.intern(&lexer::template(text)));
                    raws.push(self.names.intern(&raw));
                }
            } else if !self.skim {
                quasis.push(self.names.intern(text));
                raws.push(quasis[quasis.len() - 1]);
            }
            if tail {
                break;
            }
            let value = self.parse_expression()?;
            if !self.skim {
                expressions.push(value);
            }
        }
        if bad && !tagged {
            return Err(self.error("invalid escape in a template"));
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

/// `statement` without what only matters to who runs it: what is left tells
/// which names it declares.
fn skimmed(statement: Stmt) -> Stmt {
    match statement {
        Stmt::Var(_) | Stmt::Function(_) | Stmt::Class(_) | Stmt::Empty => statement,
        Stmt::Expr(Expr::Str(names::USE_STRICT)) => statement,
        Stmt::Block(body) | Stmt::FreshBlock(body) => block_of_vars(body),
        // Where a label may be, a function may not.
        Stmt::Labeled { .. } => statement,
        Stmt::If {
            consequent,
            alternate,
            ..
        } => block_of_vars([*consequent].into_iter().chain(alternate.map(|s| *s))),
        Stmt::For { init, body, .. } => {
            let head = init.map(|init| *init);
            block_of_vars(head.and_then(head_vars).into_iter().chain([*body]))
        }
        Stmt::ForInOf { left, body, .. } => {
            block_of_vars(head_vars(*left).into_iter().chain([*body]))
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::With { body, .. } => {
            block_of_vars([*body])
        }
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => {
            let handler = handler.map(|handler| handler.body);
            let all = [Some(block), handler, finalizer];
            block_of_vars(all.into_iter().flatten().flatten())
        }
        Stmt::Switch { cases, .. } => block_of_vars(cases.into_iter().flat_map(|case| case.body)),
        _ => Stmt::Empty,
    }
}

fn head_vars(init: ForInit) -> Option<Stmt> {
    match init {
        ForInit::Var(declaration) => Some(Stmt::Var(declaration)),
        ForInit::Expr(_) => None,
    }
}

/// Those of `parts`, skimmed already, that declare a `var`.
fn block_of_vars(parts: impl IntoIterator<Item = Stmt>) -> Stmt {
    fn has_vars(statement: &Stmt) -> bool {
        match statement {
            Stmt::Var(declaration) => declaration.kind == VarKind::Var,
            Stmt::Block(_) => true,
            Stmt::Labeled { body, .. } => has_vars(body),
            _ => false,
        }
    }
    let parts: Vec<Stmt> = parts.into_iter().filter(has_vars).collect();
    if parts.is_empty() {
        Stmt::Empty
    } else {
        Stmt::Block(parts)
    }
}

/// Whether `expr` is `&&` or `||`, or with `nullish` whether it is `??`.
fn is_logical(expr: &Expr, nullish: bool) -> bool {
    let (Expr::Binary { op, .. } | Expr::Skimmed(Skimmed::Logical(op))) = expr else {
        return false;
    };
    match op {
        BinaryOp::Nullish => nullish,
        BinaryOp::LogicalAnd | BinaryOp::LogicalOr => !nullish,
        _ => false,
    }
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
    pub script: Rc<Script>,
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
    pub imports: BTreeMap<String, (usize, Option<String>)>,
    /// The same for the compiler, which reads the exporter at every use, so
    /// bindings are live.
    pub bindings: NameMap<(usize, Option<Name>)>,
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
    requests: Vec<Name>,
    eager: Vec<bool>,
    imports: NameMap<(usize, Option<Name>)>,
    exports: Vec<(Name, Expr)>,
    stars: Vec<usize>,
    indirect: Vec<(Name, usize, Option<Name>)>,
}

impl Links {
    fn request_with(&mut self, specifier: Name, eager: bool) -> usize {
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

    fn request(&mut self, specifier: Name) -> usize {
        self.request_with(specifier, true)
    }
}

fn ident(name: Name) -> Expr {
    Expr::Ident(name)
}

fn call(name: Name, args: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(ident(name)),
        args: args.into_iter().map(Argument::Expr).collect(),
        optional: false,
    }
}

/// Where the factory keeps the namespace object of a request.
pub(crate) fn whole(index: usize) -> Expr {
    Expr::Member {
        object: Box::new(ident(names::MODULES)),
        property: MemberProperty::Computed(Box::new(Expr::Number(-(index as f64) - 1.0))),
        optional: false,
    }
}

/// Where the factory keeps the deferred namespace object of a request.
pub(crate) fn deferred_whole(index: usize, names: &mut Names) -> Expr {
    Expr::Member {
        object: Box::new(ident(names::MODULES)),
        property: MemberProperty::Computed(Box::new(Expr::Str(
            names.intern(&alloc::format!("d{index}")),
        ))),
        optional: false,
    }
}

/// `@@m[index]`, where the factory keeps the bindings of each request.
pub(crate) fn namespace(index: usize) -> Expr {
    Expr::Member {
        object: Box::new(ident(names::MODULES)),
        property: MemberProperty::Computed(Box::new(Expr::Number(index as f64))),
        optional: false,
    }
}

fn call_on(object: Name, method: Name, args: Vec<Expr>) -> Expr {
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
            pattern: Pattern::Ident(names::HELD),
            init: Some(call(names::USING_CALL, vec![Expr::Bool(is_async)])),
        }],
    })
}

impl Parser {
    /// Hands the binding `name` to that stack.
    fn used_binding(&mut self, name: Name) -> Declarator {
        let used = alloc::format!("@@used:{}", self.names.str(name));
        Declarator {
            pattern: Pattern::Ident(self.names.intern(&used)),
            init: Some(call_on(names::HELD, names::USE, vec![ident(name)])),
        }
    }
}

fn done(is_async: bool) -> Expr {
    let done = call_on(names::HELD, names::DONE, Vec::new());
    if is_async {
        Expr::Await(Box::new(done))
    } else {
        done
    }
}

/// `block`, releasing afterwards what it has taken, however it ends.
fn releasing(is_async: bool, block: Vec<Stmt>) -> Vec<Stmt> {
    let failure = ident(names::FAILURE);
    vec![
        holder(is_async),
        Stmt::Try {
            block,
            handler: Some(CatchHandler {
                param: Some(Pattern::Ident(names::FAILURE)),
                body: vec![Stmt::Expr(call_on(names::HELD, names::FAIL, vec![failure]))],
            }),
            finalizer: Some(vec![Stmt::Expr(done(is_async))]),
        },
    ]
}

pub(crate) fn property(object: Expr, name: Name) -> Expr {
    Expr::Member {
        object: Box::new(object),
        property: MemberProperty::Named(name),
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
    read(src, &mut Names::new(), Reading::First, module_of)
}

fn module_of(parser: &mut Parser) -> Result<Module, JsError> {
    (parser.strict, parser.is_module, parser.awaiting) = (true, true, Await::Keyword);
    parser.classify();
    let mut links = Links::default();
    let mut body = Vec::new();
    let mut releases = None;
    while !parser.peek().is_eof() {
        let next = parser.at(1).kind;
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
    let mut found = Vec::new();
    for with_functions in [true, false] {
        found.clear();
        parser.new_marks();
        for statement in &body {
            let function = matches!(statement, Stmt::Function(_));
            if function == with_functions {
                declared_in(statement, &mut found);
            }
        }
        if with_functions && found.iter().any(|&name| !parser.is_new(name)) {
            return Err(parser.error("a module declares this name twice"));
        }
    }
    // The functions again, now against all the others.
    found.iter().for_each(|&name| {
        parser.is_new(name);
    });
    let functions = body.iter().filter(|s| matches!(s, Stmt::Function(_)));
    if functions
        .flat_map(declared_names)
        .any(|name| parser.is_marked(name))
    {
        return Err(parser.error("a module declares this name twice"));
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
        if !names.insert(*name) {
            return Err(parser.error("duplicate export"));
        }
        if indirect.iter().any(|(n, ..)| n == name) {
            continue;
        }
        match value {
            Expr::Ident(binding) => match links.imports.get(*binding) {
                Some((index, imported)) => indirect.push((*name, *index, *imported)),
                None if declared.contains(binding) => local.push(*name),
                None => return Err(parser.error("export of an undeclared name")),
            },
            _ => local.push(*name),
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
            names::EXPORT_CALL,
            alloc::vec![Expr::Str(name), Expr::Function(Box::new(getter))],
        )));
    }
    for (index, specifier) in links.requests.iter().enumerate() {
        let required = call(names::REQUIRE, alloc::vec![Expr::Str(*specifier)]);
        prologue.push(assign(namespace(index), required));
        // `import * as` and `export * as` want the namespace object itself.
        if links.imports.iter().any(|i| *i.1 == (index, None))
            || indirect.iter().any(|i| i.1 == index && i.2.is_none())
        {
            let args = alloc::vec![Expr::Str(*specifier), Expr::Number(1.0)];
            prologue.push(assign(whole(index), call(names::REQUIRE, args)));
        }
        // `import defer * as` wants the deferred namespace object.
        if links
            .imports
            .iter()
            .any(|(_, i)| *i == (index, Some(names::DEFER_NAMESPACE)))
            || indirect
                .iter()
                .any(|i| i.1 == index && i.2 == Some(names::DEFER_NAMESPACE))
        {
            let args = alloc::vec![Expr::Str(*specifier), Expr::Number(2.0)];
            prologue.push(assign(
                deferred_whole(index, &mut parser.names),
                call(names::REQUIRE, args),
            ));
        }
    }
    for &index in &links.stars {
        prologue.push(Stmt::Expr(call(names::STAR, alloc::vec![namespace(index)])));
    }
    // Linking ends here; sync modules pause via `yield;` so `import defer` can
    // run them synchronously on first access, while TLA modules await a gate.
    if parser.saw_await {
        let gate = call(names::REQUIRE, Vec::new());
        prologue.push(Stmt::Expr(Expr::Await(Box::new(gate))));
    } else {
        prologue.push(Stmt::Expr(Expr::Yield(None)));
    }
    prologue.append(&mut body);
    let params = [
        names::EXPORT_CALL,
        names::REQUIRE,
        names::STAR,
        names::META,
        names::IMPORT_CALL,
        names::MODULES,
    ];
    let text = |name: &Name| String::from(parser.names.str(*name));
    let texts = |names: &[Name]| names.iter().map(text).collect();
    let imports = links.imports.iter();
    let (imports, requests, local) = (
        imports.map(|(name, (index, export))| (text(&name), (*index, export.as_ref().map(text)))),
        texts(&links.requests),
        texts(&local),
    );
    let imports = imports.collect();
    let indirect = indirect.iter();
    let indirect =
        indirect.map(|(name, index, from)| (text(name), *index, from.as_ref().map(text)));
    let indirect = indirect.collect();
    Ok(Module {
        source: parser.source.clone(),
        script: parser.script(),
        bindings: links.imports,
        function: Function {
            span: 0..0,
            name: None,
            params: params.iter().map(|p| Pattern::Ident(*p)).collect(),
            body: FunctionBody::Block(prologue),
            is_arrow: false,
            is_async: parser.saw_await,
            is_generator: !parser.saw_await,
            lazy: None,
        },
        requests,
        eager: links.eager,
        is_async: parser.saw_await,
        imports,
        indirect,
        stars: links.stars,
        local,
    })
}

impl Parser {
    /// An import or export name: an identifier, keyword or string.
    fn module_name(&mut self) -> Result<Name, JsError> {
        let name = match self.current_kind() {
            TokenKind::Ident(name) => name,
            TokenKind::Str => self.string(),
            TokenKind::Keyword(keyword) => keyword.name(),
            _ => return Err(self.error("expected a name")),
        };
        self.bump();
        Ok(name)
    }

    fn module_specifier(&mut self) -> Result<Name, JsError> {
        if self.current_kind() != TokenKind::Str {
            return Err(self.error("expected a module specifier"));
        }
        let specifier = self.string();
        self.bump();
        let with = matches!(self.peek().kind, TokenKind::Keyword(Keyword::With));
        if !(with && !self.at(1).nl_before) {
            return Ok(specifier);
        }
        self.bump();
        self.expect_punct(Punct::LBrace)?;
        let mut json = false;
        while !self.eat_punct(Punct::RBrace) {
            let key = self.module_name()?;
            self.expect_punct(Punct::Colon)?;
            if key != names::TYPE
                || self.current_kind() != TokenKind::Str
                || self.string() != names::JSON
            {
                return Err(self.error("unsupported import attribute"));
            }
            self.bump();
            json = true;
            self.eat_punct(Punct::Comma);
        }
        // The type travels with the request: it names a different module.
        Ok(if json {
            let typed = alloc::format!("{}\0json", self.names.str(specifier));
            self.names.intern(&typed)
        } else {
            specifier
        })
    }

    fn expect_from(&mut self) -> Result<Name, JsError> {
        if !self.at_ident(names::FROM) {
            return Err(self.error("expected `from`"));
        }
        self.bump();
        self.module_specifier()
    }

    /// `{ a, b as c }` as (first name, second name).
    fn module_list(&mut self) -> Result<Vec<(Name, Name)>, JsError> {
        self.expect_punct(Punct::LBrace)?;
        let mut list = Vec::new();
        while !self.eat_punct(Punct::RBrace) {
            let first = self.module_name()?;
            let second = if self.at_ident(names::AS) {
                self.bump();
                self.module_name()?
            } else {
                first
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
        if matches!(self.peek().kind, TokenKind::Str) {
            let specifier = self.module_specifier()?;
            links.request(specifier);
            return self.expect_semicolon();
        }
        // `import defer * as ns from "..."` (no LineTerminator between `defer` and `*`).
        if self.at_ident(names::DEFER) && matches!(self.at(1).kind, TokenKind::Punct(Punct::Star)) {
            if self.at(1).nl_before {
                return Err(self.error("line break after `import defer`"));
            }
            self.bump();
            self.bump();
            if !self.at_ident(names::AS) {
                return Err(self.error("expected `as`"));
            }
            self.bump();
            let local = self.module_name()?;
            let specifier = self.expect_from()?;
            let index = links.request_with(specifier, false);
            links
                .imports
                .insert(local, (index, Some(names::DEFER_NAMESPACE)));
            return self.expect_semicolon();
        }
        let mut bindings = Vec::new();
        if matches!(self.peek().kind, TokenKind::Ident(_)) {
            bindings.push((self.module_name()?, Some(names::DEFAULT)));
            self.eat_punct(Punct::Comma);
        }
        if self.eat_punct(Punct::Star) {
            if !self.at_ident(names::AS) {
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
            let alias = if self.at_ident(names::AS) {
                self.bump();
                Some(self.module_name()?)
            } else {
                None
            };
            let specifier = self.expect_from()?;
            let index = links.request(specifier);
            match alias {
                Some(alias) => {
                    links.indirect.push((alias, index, None));
                    links.exports.push((alias, whole(index)));
                }
                None => links.stars.push(index),
            }
            return self.expect_semicolon();
        }
        if self.at_punct(Punct::LBrace) {
            let list = self.module_list()?;
            let from = if self.at_ident(names::FROM) {
                let specifier = self.expect_from()?;
                Some(links.request(specifier))
            } else {
                None
            };
            for (local, exported) in list {
                let value = match from {
                    Some(index) => {
                        links.indirect.push((exported, index, Some(local)));
                        property(namespace(index), local)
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
                    self.at(i).kind,
                    TokenKind::Keyword(Keyword::Function | Keyword::Class)
                ) && matches!(
                    (&self.at(i + 1).kind, &self.at(i + 2).kind),
                    (TokenKind::Ident(_), _) | (TokenKind::Punct(Punct::Star), TokenKind::Ident(_))
                ) && (i == 0 || (i == 1 && self.at_ident(names::ASYNC)))
            });
            if named {
                let statement = self.parse_statement()?;
                let name = declared_names(&statement).pop().unwrap_or(names::EMPTY);
                links.exports.push((names::DEFAULT, Expr::Ident(name)));
                body.push(statement);
                return Ok(());
            }
            // An anonymous function or class is a declaration too: no `;`.
            let declaration = matches!(
                self.current_kind(),
                TokenKind::Keyword(Keyword::Function | Keyword::Class)
            ) || self.at_ident(names::ASYNC)
                && matches!(self.at(1).kind, TokenKind::Keyword(Keyword::Function));
            // `*default*` is the binding the specification names it by.
            let slot = names::STAR_DEFAULT;
            links.exports.push((names::DEFAULT, Expr::Ident(slot)));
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
            links.exports.push((name, Expr::Ident(name)));
        }
        body.push(statement);
        Ok(())
    }
}

/// The names a pattern binds.
pub(crate) fn bound(p: &Pattern, out: &mut Vec<Name>) {
    match p {
        Pattern::Ident(name) => out.push(*name),
        Pattern::Array(items) => items.iter().flatten().for_each(|p| bound(p, out)),
        Pattern::Object(props) => props.iter().for_each(|prop| match prop {
            ObjectPatternProp::Key { value, .. } => bound(value, out),
            ObjectPatternProp::Rest(name) | ObjectPatternProp::Shorthand { name, .. } => {
                out.push(*name)
            }
        }),
        Pattern::Rest(inner) => bound(inner, out),
        Pattern::Default { target, .. } => bound(target, out),
    }
}

/// What `statement` declares with `var`, however deep.
fn var_names(statement: &Stmt, out: &mut Vec<Name>) {
    let declared = |d: &VarDecl, out: &mut Vec<Name>| {
        if d.kind == VarKind::Var {
            d.decls.iter().for_each(|d| bound(&d.pattern, out));
        }
    };
    let all = |list: &[Stmt], out: &mut Vec<Name>| list.iter().for_each(|s| var_names(s, out));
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
pub(crate) fn declared_names(statement: &Stmt) -> Vec<Name> {
    let mut out = Vec::new();
    declared_in(statement, &mut out);
    out
}

/// The same, added to `out`.
pub(crate) fn declared_in(statement: &Stmt, out: &mut Vec<Name>) {
    match statement {
        Stmt::Var(decl) => decl.decls.iter().for_each(|d| bound(&d.pattern, out)),
        Stmt::Function(f) => out.extend(f.name),
        Stmt::Class(c) => out.extend(c.name),
        _ => {}
    }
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

    /// The name `text` in a script that has only that one.
    fn name(text: &str) -> Name {
        Names::new().intern(text)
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
                assert_eq!(*target, Expr::Ident(name("A")));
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
                assert_eq!(function.name, Some(name("named")));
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
                assert_eq!(class.name, Some(name("A")));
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
            Stmt::Labeled { label, .. } => assert_eq!(*label, name("outer")),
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
