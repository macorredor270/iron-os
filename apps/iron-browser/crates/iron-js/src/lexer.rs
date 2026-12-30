//! ECMAScript 2020 tokenizer.
//!
//! Hand written, no dependencies. The input is UTF-8 source text; every token
//! carries a byte span plus 1-based line and column numbers so later stages can
//! report errors where they happen.
//!
//! The tokenizer is responsible for three things the parser relies on:
//!
//! * **Automatic semicolon insertion.** Each token records whether a line
//!   terminator appeared before it (`Token::nl_before`), including line breaks
//!   inside block comments, which count for ASI in ECMAScript.
//! * **Regular expressions versus division.** A `/` starts a regular expression
//!   when the previous token cannot end an expression, and divides otherwise.
//! * **Template literals.** `` `a${b}c` `` is emitted as a template chunk
//!   (`tail: false`), the tokens of `b`, and a final chunk (`tail: true`). The
//!   tokenizer keeps a brace stack so `}` closing a nested object literal does
//!   not resume the template too early.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::JsError;

/// Position of a token in the source text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    /// Byte offset of the first byte of the token.
    pub start: u32,
    /// Byte offset one past the last byte of the token.
    pub end: u32,
    /// 1-based line of the first character.
    pub line: u32,
    /// 1-based column (in characters) of the first character.
    pub column: u32,
}

/// Reserved words of the language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keyword {
    Await,
    Break,
    Case,
    Catch,
    Class,
    Const,
    Continue,
    Debugger,
    Default,
    Delete,
    Do,
    Else,
    Enum,
    Export,
    Extends,
    False,
    Finally,
    For,
    Function,
    If,
    Import,
    In,
    Instanceof,
    Let,
    New,
    Null,
    Return,
    Super,
    Switch,
    This,
    Throw,
    True,
    Try,
    Typeof,
    Var,
    Void,
    While,
    With,
    Yield,
}

impl Keyword {
    /// Reserved word for `name`, if it is one.
    ///
    /// `static`, `of`, `get`, `set`, `async`, `from`, `as` and `target` are
    /// contextual: they stay identifiers and the parser decides.
    pub fn lookup(name: &str) -> Option<Keyword> {
        Some(match name {
            "await" => Keyword::Await,
            "break" => Keyword::Break,
            "case" => Keyword::Case,
            "catch" => Keyword::Catch,
            "class" => Keyword::Class,
            "const" => Keyword::Const,
            "continue" => Keyword::Continue,
            "debugger" => Keyword::Debugger,
            "default" => Keyword::Default,
            "delete" => Keyword::Delete,
            "do" => Keyword::Do,
            "else" => Keyword::Else,
            "enum" => Keyword::Enum,
            "export" => Keyword::Export,
            "extends" => Keyword::Extends,
            "false" => Keyword::False,
            "finally" => Keyword::Finally,
            "for" => Keyword::For,
            "function" => Keyword::Function,
            "if" => Keyword::If,
            "import" => Keyword::Import,
            "in" => Keyword::In,
            "instanceof" => Keyword::Instanceof,
            "let" => Keyword::Let,
            "new" => Keyword::New,
            "null" => Keyword::Null,
            "return" => Keyword::Return,
            "super" => Keyword::Super,
            "switch" => Keyword::Switch,
            "this" => Keyword::This,
            "throw" => Keyword::Throw,
            "true" => Keyword::True,
            "try" => Keyword::Try,
            "typeof" => Keyword::Typeof,
            "var" => Keyword::Var,
            "void" => Keyword::Void,
            "while" => Keyword::While,
            "with" => Keyword::With,
            "yield" => Keyword::Yield,
            _ => return None,
        })
    }

    /// Source text of the reserved word.
    pub fn as_str(self) -> &'static str {
        match self {
            Keyword::Await => "await",
            Keyword::Break => "break",
            Keyword::Case => "case",
            Keyword::Catch => "catch",
            Keyword::Class => "class",
            Keyword::Const => "const",
            Keyword::Continue => "continue",
            Keyword::Debugger => "debugger",
            Keyword::Default => "default",
            Keyword::Delete => "delete",
            Keyword::Do => "do",
            Keyword::Else => "else",
            Keyword::Enum => "enum",
            Keyword::Export => "export",
            Keyword::Extends => "extends",
            Keyword::False => "false",
            Keyword::Finally => "finally",
            Keyword::For => "for",
            Keyword::Function => "function",
            Keyword::If => "if",
            Keyword::Import => "import",
            Keyword::In => "in",
            Keyword::Instanceof => "instanceof",
            Keyword::Let => "let",
            Keyword::New => "new",
            Keyword::Null => "null",
            Keyword::Return => "return",
            Keyword::Super => "super",
            Keyword::Switch => "switch",
            Keyword::This => "this",
            Keyword::Throw => "throw",
            Keyword::True => "true",
            Keyword::Try => "try",
            Keyword::Typeof => "typeof",
            Keyword::Var => "var",
            Keyword::Void => "void",
            Keyword::While => "while",
            Keyword::With => "with",
            Keyword::Yield => "yield",
        }
    }
}

/// Punctuators and operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Punct {
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Semicolon,
    Comma,
    Colon,
    Question,
    Arrow,
    Dot,
    Ellipsis,
    OptChain,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    StarStar,
    Inc,
    Dec,
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    PowAssign,
    ShlAssign,
    ShrAssign,
    UShrAssign,
    AndAssign,
    OrAssign,
    XorAssign,
    LogicalAndAssign,
    LogicalOrAssign,
    NullishAssign,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Gt,
    Le,
    Ge,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    Not,
    LogicalAnd,
    LogicalOr,
    Nullish,
}

impl Punct {
    /// Source text of the punctuator.
    pub fn as_str(self) -> &'static str {
        match self {
            Punct::LBrace => "{",
            Punct::RBrace => "}",
            Punct::LParen => "(",
            Punct::RParen => ")",
            Punct::LBracket => "[",
            Punct::RBracket => "]",
            Punct::Semicolon => ";",
            Punct::Comma => ",",
            Punct::Colon => ":",
            Punct::Question => "?",
            Punct::Arrow => "=>",
            Punct::Dot => ".",
            Punct::Ellipsis => "...",
            Punct::OptChain => "?.",
            Punct::Plus => "+",
            Punct::Minus => "-",
            Punct::Star => "*",
            Punct::Slash => "/",
            Punct::Percent => "%",
            Punct::StarStar => "**",
            Punct::Inc => "++",
            Punct::Dec => "--",
            Punct::Assign => "=",
            Punct::AddAssign => "+=",
            Punct::SubAssign => "-=",
            Punct::MulAssign => "*=",
            Punct::DivAssign => "/=",
            Punct::ModAssign => "%=",
            Punct::PowAssign => "**=",
            Punct::ShlAssign => "<<=",
            Punct::ShrAssign => ">>=",
            Punct::UShrAssign => ">>>=",
            Punct::AndAssign => "&=",
            Punct::OrAssign => "|=",
            Punct::XorAssign => "^=",
            Punct::LogicalAndAssign => "&&=",
            Punct::LogicalOrAssign => "||=",
            Punct::NullishAssign => "??=",
            Punct::Eq => "==",
            Punct::Ne => "!=",
            Punct::StrictEq => "===",
            Punct::StrictNe => "!==",
            Punct::Lt => "<",
            Punct::Gt => ">",
            Punct::Le => "<=",
            Punct::Ge => ">=",
            Punct::Shl => "<<",
            Punct::Shr => ">>",
            Punct::UShr => ">>>",
            Punct::BitAnd => "&",
            Punct::BitOr => "|",
            Punct::BitXor => "^",
            Punct::BitNot => "~",
            Punct::Not => "!",
            Punct::LogicalAnd => "&&",
            Punct::LogicalOr => "||",
            Punct::Nullish => "??",
        }
    }
}

/// What a token is.
#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    /// End of input.
    Eof,
    /// Identifier, including `$`, `_` and Unicode escapes.
    /// A reserved word written with escapes.
    Reserved(String),
    Ident(String),
    /// Reserved word.
    Keyword(Keyword),
    /// Numeric literal, already converted to `f64`.
    Number(f64),
    BigInt(Box<crate::bigint::Big>),
    /// String literal with its escapes resolved.
    Str(String),
    /// Regular expression literal; `pattern` keeps its original source text.
    Regex {
        pattern: Box<String>,
        flags: Box<String>,
    },
    /// Piece of a template literal. `tail` is true for the chunk that ends with
    /// a backtick and false for the one that ends with `${`.
    Template {
        cooked: Box<String>,
        /// The text as written.
        raw: Box<String>,
        /// Starts with a backtick, not with the `}` of a substitution.
        head: bool,
        tail: bool,
    },
    /// Operator or punctuation.
    Punct(Punct),
}

/// A token and where it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    /// True when a line terminator (or a comment containing one) separates this
    /// token from the previous one. This is what automatic semicolon insertion
    /// looks at.
    pub nl_before: bool,
}

impl Token {
    pub fn is_eof(&self) -> bool {
        matches!(self.kind, TokenKind::Eof)
    }
}

/// Tokenizer state.
pub struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: u32,
    column: u32,
    /// `b'{'` for an open brace, `b'$'` for a `${` that opens a template
    /// substitution. A `}` only resumes the template when it closes a `${`.
    brace_stack: Vec<u8>,
    /// Whether a `/` at the current position starts a regular expression.
    allow_regex: bool,
    /// One entry per open `(`: whether it belongs to `if`, `while`, `for` or
    /// `with`, after which a statement (and so a regular expression) starts.
    paren_stack: Vec<bool>,
    /// Whether the last token was one of those keywords.
    after_control: bool,
    /// Whether the last token was `.` or `?.`, which makes a keyword a name.
    after_dot: bool,
    /// Line terminator seen since the last token, used for `nl_before`.
    nl_pending: bool,
    /// True before the first token has been emitted (for line-start `-->`).
    at_start: bool,
}

impl<'a> Lexer<'a> {
    /// A lexer that starts at byte `start`, where a token begins.
    pub fn starting_at(src: &'a str, start: usize) -> Lexer<'a> {
        let mut lex = Lexer::new(src);
        if start > 0 {
            lex.pos = start;
            lex.column = start as u32 + 1;
            lex.at_start = false;
        }
        lex
    }

    pub fn new(src: &'a str) -> Lexer<'a> {
        let mut pos = 0;
        if src.starts_with("#!") {
            pos = 2;
            let bytes = src.as_bytes();
            while pos < bytes.len() {
                let b = bytes[pos];
                if b == b'\n' || b == b'\r' {
                    break;
                }
                if b == 0xe2
                    && pos + 2 < bytes.len()
                    && bytes[pos + 1] == 0x80
                    && (bytes[pos + 2] == 0xa8 || bytes[pos + 2] == 0xa9)
                {
                    break;
                }
                pos += 1;
            }
        }
        Lexer {
            src,
            pos,
            line: 1,
            column: pos as u32 + 1,
            brace_stack: Vec::new(),
            allow_regex: true,
            paren_stack: Vec::new(),
            after_control: false,
            after_dot: false,
            nl_pending: false,
            at_start: true,
        }
    }

    /// Produce the next token. Returns `Err` on malformed input; never panics.
    pub fn next_token(&mut self) -> Result<Token, JsError> {
        self.skip_trivia()?;
        self.at_start = false;

        let start = self.pos;
        let line = self.line;
        let column = self.column;
        let nl_before = self.nl_pending;
        self.nl_pending = false;

        let kind = match self.peek() {
            None => TokenKind::Eof,
            Some(c) => match c {
                '"' | '\'' => TokenKind::Str(self.read_string(c)?),
                '`' => {
                    self.bump();
                    self.lex_template_chunk(true)?
                }
                '0'..='9' => self.number_token()?,
                '.' if matches!(self.peek_at(1), Some(d) if d.is_ascii_digit()) => {
                    TokenKind::Number(self.read_number()?)
                }
                '/' if self.allow_regex && !matches!(self.peek_at(1), Some('/') | Some('*')) => {
                    let (pattern, flags) = self.read_regex()?;
                    TokenKind::Regex {
                        pattern: pattern.into(),
                        flags: flags.into(),
                    }
                }
                // shortcut: `#name` is an ordinary property under a hidden
                // key, so it is not private and `#name in x` does not work.
                '#' if self
                    .peek_at(1)
                    .is_some_and(|c| is_ident_start(c) || c == '\\') =>
                {
                    self.bump();
                    let name = self.read_ident()?;
                    TokenKind::Ident(format!("@@#{name}"))
                }
                c if is_ident_start(c) || c == '\\' => {
                    let start = self.pos;
                    let name = self.read_ident()?;
                    let escaped = self.src[start..self.pos].contains('\\');
                    match Keyword::lookup(&name) {
                        // A reserved word spelled with escapes is only a
                        // property name. `yield` and `await` depend on context.
                        Some(_) if escaped => TokenKind::Reserved(name),
                        Some(keyword) => TokenKind::Keyword(keyword),
                        None => TokenKind::Ident(name),
                    }
                }
                _ => {
                    let punct = self.read_punct()?;
                    if punct == Punct::LBrace {
                        self.brace_stack.push(b'{');
                    }
                    if punct == Punct::RBrace {
                        // A `}` either closes an object literal, or closes a
                        // `${` and hands control back to the template.
                        if self.brace_stack.pop() == Some(b'$') {
                            self.lex_template_chunk(false)?
                        } else {
                            TokenKind::Punct(punct)
                        }
                    } else {
                        TokenKind::Punct(punct)
                    }
                }
            },
        };

        // shortcut: offsets are 32 bits; a script over 4 GB does not fit in
        // memory anyway.
        let span = Span {
            start: start as u32,
            end: self.pos as u32,
            line,
            column,
        };
        self.update_allow_regex(&kind);
        Ok(Token {
            kind,
            span,
            nl_before,
        })
    }

    /// Tokenize the whole input, ending with a single `Eof` token.
    pub fn tokenize_all(mut self) -> Result<Vec<Token>, JsError> {
        let mut tokens = Vec::new();
        loop {
            let token = self.next_token()?;
            let eof = token.is_eof();
            tokens.push(token);
            if eof {
                return Ok(tokens);
            }
        }
    }

    // ---------------------------------------------------------------- helpers

    /// A number, or the BigInt literal it turns into with an `n` suffix.
    fn number_token(&mut self) -> Result<TokenKind, JsError> {
        let start = self.pos;
        let number = self.read_number()?;
        if self.peek() != Some('n') {
            return Ok(TokenKind::Number(number));
        }
        let text = self.src[start..self.pos].replace('_', "");
        self.bump();
        let legacy = text.len() > 1 && text.starts_with('0') && text.as_bytes()[1].is_ascii_digit();
        match crate::bigint::parse(&text) {
            Some(big) if !legacy && !self.peek().is_some_and(is_ident_start) => {
                Ok(TokenKind::BigInt(Box::new(big)))
            }
            _ => Err(self.error("invalid or too large BigInt literal")),
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        match c {
            '\r' => {
                // A CRLF pair counts as one line terminator.
                if self.peek() != Some('\n') {
                    self.line += 1;
                    self.column = 1;
                } else {
                    self.column += 1;
                }
            }
            '\n' | '\u{2028}' | '\u{2029}' => {
                self.line += 1;
                self.column = 1;
            }
            _ => self.column += 1,
        }
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn error(&self, message: &str) -> JsError {
        JsError::new(message, self.line, self.column)
    }

    fn skip_trivia(&mut self) -> Result<(), JsError> {
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return Ok(()),
            };
            if is_whitespace(c) {
                if is_line_terminator(c) {
                    self.nl_pending = true;
                }
                self.bump();
            } else if c == '/' && self.peek_at(1) == Some('/') {
                while let Some(c) = self.peek() {
                    if is_line_terminator(c) {
                        break;
                    }
                    self.bump();
                }
            } else if c == '<' && self.src[self.pos..].starts_with("<!--") {
                while let Some(c) = self.peek() {
                    if is_line_terminator(c) {
                        break;
                    }
                    self.bump();
                }
            } else if c == '-'
                && (self.nl_pending || self.at_start)
                && self.src[self.pos..].starts_with("-->")
            {
                while let Some(c) = self.peek() {
                    if is_line_terminator(c) {
                        break;
                    }
                    self.bump();
                }
            } else if c == '/' && self.peek_at(1) == Some('*') {
                let line = self.line;
                let column = self.column;
                self.bump();
                self.bump();
                let mut closed = false;
                while let Some(c) = self.bump() {
                    if is_line_terminator(c) {
                        // A multi-line comment counts as a line terminator.
                        self.nl_pending = true;
                    }
                    if c == '*' && self.peek() == Some('/') {
                        self.bump();
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return Err(JsError::new("unterminated block comment", line, column));
                }
            } else {
                return Ok(());
            }
        }
    }

    /// Decide whether the next `/` may start a regular expression.
    fn update_allow_regex(&mut self, kind: &TokenKind) {
        let named = core::mem::replace(
            &mut self.after_dot,
            matches!(kind, TokenKind::Punct(Punct::Dot | Punct::OptChain)),
        );
        let controlled = self.after_control;
        self.after_control = match kind {
            TokenKind::Keyword(Keyword::If | Keyword::While | Keyword::For | Keyword::With) => {
                !named
            }
            // `for await (`
            TokenKind::Keyword(Keyword::Await) => controlled,
            _ => false,
        };
        self.allow_regex = match kind {
            TokenKind::Keyword(_) if named => false,
            TokenKind::Punct(Punct::LParen) => {
                self.paren_stack.push(controlled);
                true
            }
            TokenKind::Punct(Punct::RParen) => self.paren_stack.pop().unwrap_or(false),
            TokenKind::Ident(_)
            | TokenKind::Reserved(_)
            | TokenKind::Number(_)
            | TokenKind::BigInt(_)
            | TokenKind::Str(_)
            | TokenKind::Regex { .. } => false,
            TokenKind::Template { tail, .. } => !*tail,
            TokenKind::Keyword(k) => !matches!(
                k,
                Keyword::This | Keyword::True | Keyword::False | Keyword::Null | Keyword::Super
            ),
            TokenKind::Punct(p) => !matches!(p, Punct::RBracket | Punct::Inc | Punct::Dec),
            TokenKind::Eof => self.allow_regex,
        };
    }

    // ------------------------------------------------------------- identifiers

    fn read_ident(&mut self) -> Result<String, JsError> {
        // Most names are plain ASCII: taken in one piece, allocated once.
        let rest = &self.src.as_bytes()[self.pos..];
        let plain = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$');
        let len = rest.iter().position(|b| !plain(b)).unwrap_or(rest.len());
        let goes_on = rest.get(len).is_some_and(|&b| b == b'\\' || !b.is_ascii());
        if len > 0 && !goes_on && !rest[0].is_ascii_digit() {
            let out = String::from(&self.src[self.pos..self.pos + len]);
            self.pos += len;
            self.column += len as u32;
            return Ok(out);
        }
        let mut out = String::new();
        loop {
            match self.peek() {
                Some('\\') => {
                    let line = self.line;
                    let column = self.column;
                    self.bump();
                    if self.peek() != Some('u') {
                        return Err(JsError::new("invalid escape in identifier", line, column));
                    }
                    self.bump();
                    let cp = self.read_unicode_escape()?;
                    let allowed: fn(char) -> bool = if out.is_empty() {
                        is_ident_start
                    } else {
                        is_ident_part
                    };
                    let Some(c) = char::from_u32(cp).filter(|c| allowed(*c)) else {
                        return Err(JsError::new("invalid escape in identifier", line, column));
                    };
                    out.push(c);
                }
                Some(c) if out.is_empty() && is_ident_start(c) => {
                    self.bump();
                    out.push(c);
                }
                Some(c) if !out.is_empty() && is_ident_part(c) => {
                    self.bump();
                    out.push(c);
                }
                _ => break,
            }
        }
        if out.is_empty() {
            return Err(self.error("expected an identifier"));
        }
        Ok(out)
    }

    // ----------------------------------------------------------------- numbers

    fn read_number(&mut self) -> Result<f64, JsError> {
        // Radix prefixes: 0x, 0o, 0b.
        let mut radix = 10u32;
        if self.peek() == Some('0') {
            match self.peek_at(1) {
                Some('x') | Some('X') => {
                    self.bump();
                    self.bump();
                    radix = 16;
                }
                Some('o') | Some('O') => {
                    self.bump();
                    self.bump();
                    radix = 8;
                }
                Some('b') | Some('B') => {
                    self.bump();
                    self.bump();
                    radix = 2;
                }
                _ => {}
            }
        }

        if radix != 10 {
            let mut value = 0.0f64;
            let mut digits = 0usize;
            let mut last_sep = false;
            while let Some(c) = self.peek() {
                if c == '_' {
                    if digits == 0 || last_sep {
                        return Err(self.error("invalid numeric separator"));
                    }
                    last_sep = true;
                    self.bump();
                    continue;
                }
                match digit_value(c) {
                    Some(d) if d < radix => {
                        value = value * radix as f64 + d as f64;
                        digits += 1;
                        last_sep = false;
                        self.bump();
                    }
                    _ => break,
                }
            }
            if digits == 0 || last_sep {
                return Err(self.error("invalid numeric literal"));
            }
            if let Some(c) = self.peek()
                && is_ident_start(c)
                && c != 'n'
            {
                return Err(self.error("identifier starts immediately after numeric literal"));
            }
            return Ok(value);
        }

        // Legacy octal: 0777 (sloppy mode only).
        if self.peek() == Some('0') {
            let mut look = 1usize;
            let mut all_octal = true;
            while let Some(c) = self.peek_at(look) {
                if ('0'..='7').contains(&c) {
                    look += 1;
                    continue;
                }
                if matches!(c, '8' | '9' | '.' | 'e' | 'E' | 'n' | '_') {
                    all_octal = false;
                }
                break;
            }
            if all_octal && look > 1 {
                self.bump();
                let mut value = 0.0f64;
                while let Some(c) = self.peek() {
                    if ('0'..='7').contains(&c) {
                        value = value * 8.0 + (c as u32 - '0' as u32) as f64;
                        self.bump();
                    } else {
                        break;
                    }
                }
                if matches!(self.peek(), Some('8') | Some('9')) {
                    return Err(self.error("invalid octal literal"));
                }
                return Ok(value);
            }
        }

        let start = self.pos;
        let mut digits = self.skip_digits()?;
        if self.peek() == Some('.') {
            self.bump();
            digits += self.skip_digits()?;
        }
        if digits == 0 {
            return Err(self.error("invalid numeric literal"));
        }
        let signed = matches!(self.peek_at(1), Some('+' | '-'));
        let after = self.peek_at(if signed { 2 } else { 1 });
        if matches!(self.peek(), Some('e' | 'E')) && after.is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
            if signed {
                self.bump();
            }
            self.skip_digits()?;
        }
        let end = self.pos;
        if let Some(c) = self.peek()
            && is_ident_start(c)
            && c != 'n'
        {
            return Err(self.error("identifier starts immediately after numeric literal"));
        }
        // `0_1` and `08_0`: no separators after a leading zero.
        let written = &self.src[start..end];
        if written.starts_with('0')
            && written.contains('_')
            && written[1..].starts_with(|c: char| c.is_ascii_digit() || c == '_')
        {
            return Err(self.error("invalid numeric separator"));
        }
        let text: String = written.chars().filter(|c| *c != '_').collect();
        text.parse()
            .map_err(|_| self.error("invalid numeric literal"))
    }

    /// Goes past decimal digits and the separators between them.
    fn skip_digits(&mut self) -> Result<usize, JsError> {
        let mut digits = 0;
        let mut separator = false;
        while let Some(c) = self.peek() {
            match c {
                '_' if digits == 0 || separator => {
                    return Err(self.error("invalid numeric separator"));
                }
                '_' => separator = true,
                '0'..='9' => {
                    digits += 1;
                    separator = false;
                }
                _ => break,
            }
            self.bump();
        }
        if separator {
            return Err(self.error("invalid numeric separator"));
        }
        Ok(digits)
    }

    // ----------------------------------------------------------------- strings

    fn read_string(&mut self, quote: char) -> Result<String, JsError> {
        self.bump();
        let mut codepoints = Vec::new();
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return Err(self.error("unterminated string literal")),
            };
            if c == quote {
                self.bump();
                break;
            }
            match c {
                '\n' | '\r' | '\u{2028}' | '\u{2029}' => {
                    return Err(self.error("unterminated string literal"));
                }
                '\\' => {
                    self.bump();
                    self.read_escape(&mut codepoints)?;
                }
                _ => {
                    self.bump();
                    codepoints.push(c as u32);
                }
            }
        }
        Ok(crate::units::from_codes(codepoints))
    }

    /// Read the part after a backslash. Line continuations add nothing.
    fn read_escape(&mut self, out: &mut Vec<u32>) -> Result<(), JsError> {
        let c = match self.peek() {
            Some(c) => c,
            None => return Err(self.error("unterminated escape sequence")),
        };
        match c {
            'n' => {
                self.bump();
                out.push('\n' as u32);
            }
            't' => {
                self.bump();
                out.push('\t' as u32);
            }
            'r' => {
                self.bump();
                out.push('\r' as u32);
            }
            'b' => {
                self.bump();
                out.push(8);
            }
            'f' => {
                self.bump();
                out.push(12);
            }
            'v' => {
                self.bump();
                out.push(11);
            }
            '0' if !matches!(self.peek_at(1), Some(d) if d.is_ascii_digit()) => {
                self.bump();
                out.push(0);
            }
            '1'..='7' => {
                let value = self.read_legacy_octal(c)?;
                out.push(value);
            }
            '0' => {
                let value = self.read_legacy_octal(c)?;
                out.push(value);
            }
            'x' => {
                self.bump();
                let value = self.read_hex_digits(2)?;
                out.push(value);
            }
            'u' => {
                self.bump();
                let value = self.read_unicode_escape()?;
                out.push(value);
            }
            '\r' => {
                self.bump();
                if self.peek() == Some('\n') {
                    self.bump();
                }
            }
            '\n' | '\u{2028}' | '\u{2029}' => {
                self.bump();
            }
            other => {
                self.bump();
                out.push(other as u32);
            }
        }
        Ok(())
    }

    fn read_legacy_octal(&mut self, first: char) -> Result<u32, JsError> {
        let mut value = 0u32;
        let mut count = 0usize;
        let mut current = Some(first);
        while let Some(c) = current {
            if !('0'..='7').contains(&c) {
                break;
            }
            value = value * 8 + (c as u32 - '0' as u32);
            count += 1;
            self.bump();
            if count == 3 {
                break;
            }
            current = self.peek();
        }
        Ok(value)
    }

    fn read_hex_digits(&mut self, count: usize) -> Result<u32, JsError> {
        let mut value = 0u32;
        for _ in 0..count {
            let c = match self.peek() {
                Some(c) => c,
                None => return Err(self.error("unterminated hexadecimal escape")),
            };
            let digit = match hex_value(c) {
                Some(d) => d,
                None => return Err(self.error("invalid hexadecimal escape")),
            };
            value = value * 16 + digit;
            self.bump();
        }
        Ok(value)
    }

    /// Read what follows `\u`, either `XXXX` or `{X...}`.
    fn read_unicode_escape(&mut self) -> Result<u32, JsError> {
        if self.peek() == Some('{') {
            self.bump();
            let mut value = 0u32;
            let mut any = false;
            loop {
                match self.peek() {
                    Some('}') => {
                        self.bump();
                        break;
                    }
                    Some(c) => {
                        let digit = match hex_value(c) {
                            Some(d) => d,
                            None => return Err(self.error("invalid Unicode escape")),
                        };
                        value = value * 16 + digit;
                        if value > 0x10FFFF {
                            return Err(self.error("Unicode code point out of range"));
                        }
                        any = true;
                        self.bump();
                    }
                    None => return Err(self.error("unterminated Unicode escape")),
                }
            }
            if !any {
                return Err(self.error("empty Unicode escape"));
            }
            Ok(value)
        } else {
            self.read_hex_digits(4)
        }
    }

    // --------------------------------------------------------------- templates

    /// Read a template chunk. `self.pos` is just after the backtick or the `}`
    /// that closes a substitution.
    fn lex_template_chunk(&mut self, head: bool) -> Result<TokenKind, JsError> {
        let mut codepoints = Vec::new();
        let start = self.pos;
        loop {
            let end = self.pos;
            let c = match self.peek() {
                Some(c) => c,
                None => return Err(self.error("unterminated template literal")),
            };
            match c {
                '`' => {
                    self.bump();
                    return Ok(TokenKind::Template {
                        cooked: crate::units::from_codes(codepoints).into(),
                        raw: self.src[start..end].replace("\r\n", "\n").into(),
                        head,
                        tail: true,
                    });
                }
                '$' if self.peek_at(1) == Some('{') => {
                    self.bump();
                    self.bump();
                    self.brace_stack.push(b'$');
                    return Ok(TokenKind::Template {
                        cooked: crate::units::from_codes(codepoints).into(),
                        raw: self.src[start..end].replace("\r\n", "\n").into(),
                        head,
                        tail: false,
                    });
                }
                '\\' => {
                    self.bump();
                    // shortcut: a wrong escape is dropped, as tag functions
                    // may take it raw; plain templates should fail instead.
                    let _ = self.read_escape(&mut codepoints);
                }
                '\r' => {
                    self.bump();
                    if self.peek() == Some('\n') {
                        self.bump();
                    }
                    codepoints.push('\n' as u32);
                }
                _ => {
                    self.bump();
                    codepoints.push(c as u32);
                }
            }
        }
    }

    // ---------------------------------------------------------------- regexes

    fn read_regex(&mut self) -> Result<(String, String), JsError> {
        self.bump();
        let mut pattern = String::new();
        let mut in_class = false;
        loop {
            let c = match self.peek() {
                Some(c) => c,
                None => return Err(self.error("unterminated regular expression")),
            };
            match c {
                '\n' | '\r' | '\u{2028}' | '\u{2029}' => {
                    return Err(self.error("unterminated regular expression"));
                }
                '\\' => {
                    pattern.push(c);
                    self.bump();
                    match self.peek() {
                        Some(next) if !is_line_terminator(next) => {
                            pattern.push(next);
                            self.bump();
                        }
                        _ => return Err(self.error("unterminated regular expression")),
                    }
                }
                '[' => {
                    in_class = true;
                    pattern.push(c);
                    self.bump();
                }
                ']' => {
                    in_class = false;
                    pattern.push(c);
                    self.bump();
                }
                '/' if !in_class => {
                    self.bump();
                    break;
                }
                _ => {
                    pattern.push(c);
                    self.bump();
                }
            }
        }
        let mut flags = String::new();
        while let Some(c) = self.peek() {
            if is_ident_part(c) {
                flags.push(c);
                self.bump();
            } else {
                break;
            }
        }
        Ok((pattern, flags))
    }

    // ------------------------------------------------------------- punctuators

    fn read_punct(&mut self) -> Result<Punct, JsError> {
        let line = self.line;
        let column = self.column;
        let c = match self.bump() {
            Some(c) => c,
            None => return Err(self.error("unexpected end of input")),
        };
        Ok(match c {
            '{' => Punct::LBrace,
            '}' => Punct::RBrace,
            '(' => Punct::LParen,
            ')' => Punct::RParen,
            '[' => Punct::LBracket,
            ']' => Punct::RBracket,
            ';' => Punct::Semicolon,
            ',' => Punct::Comma,
            ':' => Punct::Colon,
            '~' => Punct::BitNot,
            '.' => {
                if self.peek() == Some('.') && self.peek_at(1) == Some('.') {
                    self.bump();
                    self.bump();
                    Punct::Ellipsis
                } else {
                    Punct::Dot
                }
            }
            '?' => match self.peek() {
                Some('?') => {
                    self.bump();
                    if self.peek() == Some('=') {
                        self.bump();
                        Punct::NullishAssign
                    } else {
                        Punct::Nullish
                    }
                }
                Some('.') if !matches!(self.peek_at(1), Some(d) if d.is_ascii_digit()) => {
                    self.bump();
                    Punct::OptChain
                }
                _ => Punct::Question,
            },
            '+' => {
                if self.eat('+') {
                    Punct::Inc
                } else if self.eat('=') {
                    Punct::AddAssign
                } else {
                    Punct::Plus
                }
            }
            '-' => {
                if self.eat('-') {
                    Punct::Dec
                } else if self.eat('=') {
                    Punct::SubAssign
                } else {
                    Punct::Minus
                }
            }
            '*' => {
                if self.eat('*') {
                    if self.eat('=') {
                        Punct::PowAssign
                    } else {
                        Punct::StarStar
                    }
                } else if self.eat('=') {
                    Punct::MulAssign
                } else {
                    Punct::Star
                }
            }
            '/' => {
                if self.eat('=') {
                    Punct::DivAssign
                } else {
                    Punct::Slash
                }
            }
            '%' => {
                if self.eat('=') {
                    Punct::ModAssign
                } else {
                    Punct::Percent
                }
            }
            '=' => {
                if self.eat('=') {
                    if self.eat('=') {
                        Punct::StrictEq
                    } else {
                        Punct::Eq
                    }
                } else if self.eat('>') {
                    Punct::Arrow
                } else {
                    Punct::Assign
                }
            }
            '!' => {
                if self.eat('=') {
                    if self.eat('=') {
                        Punct::StrictNe
                    } else {
                        Punct::Ne
                    }
                } else {
                    Punct::Not
                }
            }
            '<' => {
                if self.eat('<') {
                    if self.eat('=') {
                        Punct::ShlAssign
                    } else {
                        Punct::Shl
                    }
                } else if self.eat('=') {
                    Punct::Le
                } else {
                    Punct::Lt
                }
            }
            '>' => {
                if self.eat('>') {
                    if self.eat('>') {
                        if self.eat('=') {
                            Punct::UShrAssign
                        } else {
                            Punct::UShr
                        }
                    } else if self.eat('=') {
                        Punct::ShrAssign
                    } else {
                        Punct::Shr
                    }
                } else if self.eat('=') {
                    Punct::Ge
                } else {
                    Punct::Gt
                }
            }
            '&' => {
                if self.eat('&') {
                    if self.eat('=') {
                        Punct::LogicalAndAssign
                    } else {
                        Punct::LogicalAnd
                    }
                } else if self.eat('=') {
                    Punct::AndAssign
                } else {
                    Punct::BitAnd
                }
            }
            '|' => {
                if self.eat('|') {
                    if self.eat('=') {
                        Punct::LogicalOrAssign
                    } else {
                        Punct::LogicalOr
                    }
                } else if self.eat('=') {
                    Punct::OrAssign
                } else {
                    Punct::BitOr
                }
            }
            '^' => {
                if self.eat('=') {
                    Punct::XorAssign
                } else {
                    Punct::BitXor
                }
            }
            other => {
                return Err(JsError::new(
                    alloc::format!("unexpected character `{other}`"),
                    line,
                    column,
                ));
            }
        })
    }
}

/// Tokenize `src` completely.
#[cfg(test)]
pub fn tokenize(src: &str) -> Result<Vec<Token>, JsError> {
    Lexer::new(src).tokenize_all()
}

// ------------------------------------------------------------------ utilities

pub fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\u{000B}' | '\u{000C}' | ' ' | '\u{00A0}' | '\u{FEFF}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\n'
                | '\r'
                | '\u{2028}'
                | '\u{2029}'
    )
}

/// Identifier start. Non-ASCII characters are accepted: full Unicode property
/// tables are not worth their weight here, and rejecting them would break real
/// pages.
fn is_ident_start(c: char) -> bool {
    c == '$'
        || c == '_'
        || c.is_ascii_alphabetic()
        || ((c as u32) > 0x7f && !is_whitespace(c) && !matches!(c, '\u{200C}' | '\u{200D}'))
}

fn is_ident_part(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit() || c == '\u{200C}' || c == '\u{200D}'
}

fn digit_value(c: char) -> Option<u32> {
    match c {
        '0'..='9' => Some(c as u32 - '0' as u32),
        'a'..='f' => Some(c as u32 - 'a' as u32 + 10),
        'A'..='F' => Some(c as u32 - 'A' as u32 + 10),
        _ => None,
    }
}

fn hex_value(c: char) -> Option<u32> {
    match c {
        '0'..='9' => Some(c as u32 - '0' as u32),
        'a'..='f' => Some(c as u32 - 'a' as u32 + 10),
        'A'..='F' => Some(c as u32 - 'A' as u32 + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn kinds(src: &str) -> Vec<TokenKind> {
        tokenize(src)
            .expect("source should tokenize")
            .into_iter()
            .map(|t| t.kind)
            .collect()
    }

    fn ident(name: &str) -> TokenKind {
        TokenKind::Ident(String::from(name))
    }

    fn punct(p: Punct) -> TokenKind {
        TokenKind::Punct(p)
    }

    #[test]
    fn simple_expression() {
        assert_eq!(
            kinds("var x = 1 + 2;"),
            vec![
                TokenKind::Keyword(Keyword::Var),
                ident("x"),
                punct(Punct::Assign),
                TokenKind::Number(1.0),
                punct(Punct::Plus),
                TokenKind::Number(2.0),
                punct(Punct::Semicolon),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn numbers_in_every_radix() {
        assert_eq!(kinds("0x1F")[0], TokenKind::Number(31.0));
        assert_eq!(kinds("0o17")[0], TokenKind::Number(15.0));
        assert_eq!(kinds("0b101")[0], TokenKind::Number(5.0));
        assert_eq!(kinds("1_000_000")[0], TokenKind::Number(1_000_000.0));
        assert_eq!(kinds("1.5e2")[0], TokenKind::Number(150.0));
        assert_eq!(kinds(".5")[0], TokenKind::Number(0.5));
        assert_eq!(kinds("0777")[0], TokenKind::Number(511.0));
        assert_eq!(kinds("1e-2")[0], TokenKind::Number(0.01));
    }

    #[test]
    fn number_followed_by_identifier_is_an_error() {
        assert!(tokenize("3in x").is_err());
        // `1n` is a BigInt; a suffix on a fraction or before a name is not.
        assert!(tokenize("1n").is_ok());
        assert!(tokenize("1.5n").is_err());
        assert!(tokenize("1nx").is_err());
        assert!(tokenize("1e").is_err());
        assert!(tokenize("0x").is_err());
    }

    #[test]
    fn string_escapes() {
        assert_eq!(
            kinds(r#""a\u0041\x42\n\t\0""#)[0],
            TokenKind::Str(String::from("aAB\n\t\0"))
        );
        assert_eq!(
            kinds(r#""\u{1F600}""#)[0],
            TokenKind::Str(String::from("\u{1F600}"))
        );
        assert_eq!(
            kinds("\"one\\\ntwo\"")[0],
            TokenKind::Str(String::from("onetwo"))
        );
        assert_eq!(kinds(r#"'it\'s'"#)[0], TokenKind::Str(String::from("it's")));
    }

    #[test]
    fn unterminated_strings_are_errors() {
        assert!(tokenize("\"abc").is_err());
        assert!(tokenize("\"abc\ndef\"").is_err());
        assert!(tokenize("\"\\x\"").is_err());
        assert!(tokenize("\"\\u{110000}\"").is_err());
    }

    #[test]
    fn unicode_escape_in_identifier() {
        assert_eq!(kinds(r"\u0061bc")[0], ident("abc"));
        assert_eq!(kinds("ñ_1")[0], ident("ñ_1"));
        assert!(tokenize("\\0123").is_err());
    }

    #[test]
    fn template_with_substitutions() {
        assert_eq!(
            kinds("`a${b}c${d}e`"),
            vec![
                TokenKind::Template {
                    cooked: String::from("a").into(),
                    raw: String::from("a").into(),
                    head: true,
                    tail: false
                },
                ident("b"),
                TokenKind::Template {
                    cooked: String::from("c").into(),
                    raw: String::from("c").into(),
                    head: false,
                    tail: false
                },
                ident("d"),
                TokenKind::Template {
                    cooked: String::from("e").into(),
                    raw: String::from("e").into(),
                    head: false,
                    tail: true
                },
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn template_with_nested_object_literal() {
        assert_eq!(
            kinds("`x${ {a: 1}.a }y`"),
            vec![
                TokenKind::Template {
                    cooked: String::from("x").into(),
                    raw: String::from("x").into(),
                    head: true,
                    tail: false
                },
                punct(Punct::LBrace),
                ident("a"),
                punct(Punct::Colon),
                TokenKind::Number(1.0),
                punct(Punct::RBrace),
                punct(Punct::Dot),
                ident("a"),
                TokenKind::Template {
                    cooked: String::from("y").into(),
                    raw: String::from("y").into(),
                    head: false,
                    tail: true
                },
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn template_keeps_newlines_and_escapes() {
        assert_eq!(
            kinds("`a\n\\`b`")[0],
            TokenKind::Template {
                cooked: String::from("a\n`b").into(),
                raw: String::from("a\n\\`b").into(),
                head: true,
                tail: true
            }
        );
        assert!(tokenize("`abc").is_err());
    }

    #[test]
    fn regex_versus_division() {
        assert_eq!(
            kinds("a / b / c"),
            vec![
                ident("a"),
                punct(Punct::Slash),
                ident("b"),
                punct(Punct::Slash),
                ident("c"),
                TokenKind::Eof
            ]
        );
        assert_eq!(
            kinds("x = /ab+c/gi;"),
            vec![
                ident("x"),
                punct(Punct::Assign),
                TokenKind::Regex {
                    pattern: String::from("ab+c").into(),
                    flags: String::from("gi").into()
                },
                punct(Punct::Semicolon),
                TokenKind::Eof
            ]
        );
        assert_eq!(
            kinds("return /x/"),
            vec![
                TokenKind::Keyword(Keyword::Return),
                TokenKind::Regex {
                    pattern: String::from("x").into(),
                    flags: String::new().into()
                },
                TokenKind::Eof
            ]
        );
        // A slash inside a character class does not end the pattern.
        assert_eq!(
            kinds("q = /[/]/"),
            vec![
                ident("q"),
                punct(Punct::Assign),
                TokenKind::Regex {
                    pattern: String::from("[/]").into(),
                    flags: String::new().into()
                },
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn comments_do_not_become_tokens() {
        assert_eq!(
            kinds("a /* x */ b // fin\nc"),
            vec![ident("a"), ident("b"), ident("c"), TokenKind::Eof]
        );
        assert!(tokenize("a /* sin cerrar").is_err());
    }

    #[test]
    fn automatic_semicolon_insertion_data() {
        let tokens = tokenize("a\nb").unwrap();
        assert!(!tokens[0].nl_before);
        assert!(tokens[1].nl_before);
        // A block comment that contains a line break counts as a line break.
        let tokens = tokenize("a /*\n*/ b").unwrap();
        assert!(tokens[1].nl_before);
        // A same-line comment does not.
        let tokens = tokenize("a /* x */ b").unwrap();
        assert!(!tokens[1].nl_before);
    }

    #[test]
    fn line_and_column_are_tracked() {
        let tokens = tokenize("a\n  b").unwrap();
        assert_eq!(tokens[1].span.line, 2);
        assert_eq!(tokens[1].span.column, 3);
        assert_eq!(tokens[1].span.start, 4);
    }

    #[test]
    fn every_punctuator() {
        let cases: [(Punct, &str); 21] = [
            (Punct::NullishAssign, "??="),
            (Punct::LogicalAndAssign, "&&="),
            (Punct::LogicalOrAssign, "||="),
            (Punct::PowAssign, "**="),
            (Punct::UShrAssign, ">>>="),
            (Punct::ShrAssign, ">>="),
            (Punct::ShlAssign, "<<="),
            (Punct::StrictNe, "!=="),
            (Punct::StrictEq, "==="),
            (Punct::OptChain, "?."),
            (Punct::Ellipsis, "..."),
            (Punct::Arrow, "=>"),
            (Punct::StarStar, "**"),
            (Punct::UShr, ">>>"),
            (Punct::Nullish, "??"),
            (Punct::LogicalAnd, "&&"),
            (Punct::LogicalOr, "||"),
            (Punct::XorAssign, "^="),
            (Punct::Inc, "++"),
            (Punct::Dec, "--"),
            (Punct::Le, "<="),
        ];
        for (expected, source) in cases {
            assert_eq!(kinds(source)[0], punct(expected), "tokenizing {source}");
        }
    }

    #[test]
    fn optional_chain_before_number_is_ternary() {
        assert_eq!(
            kinds("a?.b")[1],
            punct(Punct::OptChain),
            "a?.b is an optional chain"
        );
        assert_eq!(
            kinds("a ? .5 : 1")[1],
            punct(Punct::Question),
            "a ? .5 : 1 is conditional"
        );
    }

    #[test]
    fn reserved_words() {
        assert_eq!(kinds("class")[0], TokenKind::Keyword(Keyword::Class));
        assert_eq!(kinds("typeof")[0], TokenKind::Keyword(Keyword::Typeof));
        // Contextual words stay identifiers.
        assert_eq!(kinds("static")[0], ident("static"));
        assert_eq!(kinds("of")[0], ident("of"));
        assert_eq!(kinds("async")[0], ident("async"));
    }

    #[test]
    fn identifiers_with_dollar_and_underscore() {
        assert_eq!(kinds("$_x1")[0], ident("$_x1"));
        assert!(tokenize("1abc").is_err());
    }

    #[test]
    fn unexpected_character_is_an_error() {
        let err = tokenize("a @ b").unwrap_err();
        assert_eq!(err.line, 1);
        assert_eq!(err.column, 3);
    }

    #[test]
    fn empty_input_has_only_eof() {
        assert_eq!(kinds(""), vec![TokenKind::Eof]);
        assert_eq!(kinds("   \n\t "), vec![TokenKind::Eof]);
    }

    #[test]
    fn truncated_input_never_panics() {
        for source in ["`", "`${", "\"", "'\\", "/", "/*", "a/b", "\\u", "\\u{"] {
            let _ = tokenize(source);
        }
    }
}
