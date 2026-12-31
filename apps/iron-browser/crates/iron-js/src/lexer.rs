//! ECMAScript 2020 tokenizer.
//!
//! Hand written, no dependencies. The input is UTF-8 source text, read byte by
//! byte and token by token as the parser asks. A token is small and owns
//! nothing: identifiers are [`Name`]s, and the value of a literal is worked out
//! from its text when the parser wants it. Lines and columns are counted only
//! for an error.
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

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::JsError;
use crate::names::{Name, Names};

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
    /// The reserved word `name` is, if it is one.
    ///
    /// `static`, `of`, `get`, `set`, `async`, `from`, `as` and `target` are
    /// contextual: they stay identifiers and the parser decides.
    pub fn of(name: Name) -> Option<Keyword> {
        KEYWORDS.get(name.keyword()? as usize).copied()
    }

    /// Its name, for where it is a property.
    pub fn name(self) -> Name {
        Name::known(self as u32)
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

/// All of them, in the order of the first [`Names`].
const KEYWORDS: [Keyword; 39] = [
    Keyword::Await,
    Keyword::Break,
    Keyword::Case,
    Keyword::Catch,
    Keyword::Class,
    Keyword::Const,
    Keyword::Continue,
    Keyword::Debugger,
    Keyword::Default,
    Keyword::Delete,
    Keyword::Do,
    Keyword::Else,
    Keyword::Enum,
    Keyword::Export,
    Keyword::Extends,
    Keyword::False,
    Keyword::Finally,
    Keyword::For,
    Keyword::Function,
    Keyword::If,
    Keyword::Import,
    Keyword::In,
    Keyword::Instanceof,
    Keyword::Let,
    Keyword::New,
    Keyword::Null,
    Keyword::Return,
    Keyword::Super,
    Keyword::Switch,
    Keyword::This,
    Keyword::Throw,
    Keyword::True,
    Keyword::Try,
    Keyword::Typeof,
    Keyword::Var,
    Keyword::Void,
    Keyword::While,
    Keyword::With,
    Keyword::Yield,
];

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
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TokenKind {
    /// End of input.
    Eof,
    /// A reserved word written with escapes.
    Reserved(Name),
    /// Identifier, including `$`, `_` and Unicode escapes.
    Ident(Name),
    /// Reserved word.
    Keyword(Keyword),
    /// Numeric literal, see [`number`].
    Number,
    /// See [`big_int`].
    BigInt,
    /// String literal, see [`string`].
    Str,
    /// Regular expression literal, see [`regex`].
    Regex,
    /// Piece of a template literal, see [`template`].
    Template {
        /// Starts with a backtick, not with the `}` of a substitution.
        head: bool,
        /// Ends with a backtick, not with `${`.
        tail: bool,
    },
    /// Operator or punctuation.
    Punct(Punct),
}

/// A token and where it came from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    /// Byte offsets of its first byte and of the one after its last.
    pub start: u32,
    pub end: u32,
    /// For a `(`, how many tokens ahead its `)` is, once somebody has looked.
    pub partner: u32,
    /// True when a line terminator (or a comment containing one) separates this
    /// token from the previous one. This is what automatic semicolon insertion
    /// looks at.
    pub nl_before: bool,
    /// The value of a string or template is its text as written.
    pub plain: bool,
}

impl Token {
    pub const EOF: Token = Token {
        kind: TokenKind::Eof,
        start: 0,
        end: 0,
        partner: 0,
        nl_before: false,
        plain: true,
    };

    pub fn is_eof(&self) -> bool {
        matches!(self.kind, TokenKind::Eof)
    }
}

/// Tokenizer state.
pub struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    /// Where it started, from which lines and columns are counted.
    from: usize,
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
    /// Nobody will read the errors.
    quiet: bool,
}

/// What a lexer knows besides its text, to go on later from where it was.
#[derive(Default)]
pub struct State {
    pos: usize,
    from: usize,
    brace_stack: Vec<u8>,
    allow_regex: bool,
    paren_stack: Vec<bool>,
    after_control: bool,
    after_dot: bool,
    nl_pending: bool,
    at_start: bool,
}

impl State {
    /// Goes on after byte `end`, the last of a function, from somewhere in it.
    /// `inside` are the tokens since its parameters.
    pub fn leave(&mut self, inside: &[Token], end: usize) {
        let (mut braces, mut parens) = (0, 0);
        for token in inside {
            match token.kind {
                TokenKind::Punct(Punct::LBrace)
                | TokenKind::Template {
                    head: true,
                    tail: false,
                } => braces += 1,
                TokenKind::Punct(Punct::RBrace)
                | TokenKind::Template {
                    head: false,
                    tail: true,
                } => braces -= 1,
                TokenKind::Punct(Punct::LParen) => parens += 1,
                TokenKind::Punct(Punct::RParen) => parens -= 1,
                _ => {}
            }
        }
        let depth = |open: usize, inside: i32| open.saturating_sub(inside.max(0) as usize);
        let braces = depth(self.brace_stack.len(), braces);
        let parens = depth(self.paren_stack.len(), parens);
        self.brace_stack.truncate(braces);
        self.paren_stack.truncate(parens);
        self.pos = end;
        self.allow_regex = true;
        (self.after_control, self.after_dot, self.nl_pending) = (false, false, false);
    }
}

/// Bytes an identifier may go on with, without looking any closer.
const fn plain_part(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// The bytes that are a token whatever comes after them.
static SINGLE: [Option<Punct>; 256] = {
    let mut table = [None; 256];
    table[b'{' as usize] = Some(Punct::LBrace);
    table[b'}' as usize] = Some(Punct::RBrace);
    table[b'(' as usize] = Some(Punct::LParen);
    table[b')' as usize] = Some(Punct::RParen);
    table[b'[' as usize] = Some(Punct::LBracket);
    table[b']' as usize] = Some(Punct::RBracket);
    table[b';' as usize] = Some(Punct::Semicolon);
    table[b',' as usize] = Some(Punct::Comma);
    table[b':' as usize] = Some(Punct::Colon);
    table[b'~' as usize] = Some(Punct::BitNot);
    table
};

static PLAIN_PART: [bool; 256] = {
    let mut table = [false; 256];
    let mut at = 0;
    while at < 256 {
        table[at] = plain_part(at as u8);
        at += 1;
    }
    table
};

impl<'a> Lexer<'a> {
    /// The state of a lexer at byte `start` of `src`, where a token begins.
    pub fn starting_at(src: &'a str, start: usize) -> State {
        let from = if start > 0 { start } else { hashbang(src) };
        State {
            pos: from,
            from,
            allow_regex: true,
            at_start: start == 0,
            ..State::default()
        }
    }

    pub fn resume(src: &'a str, state: &mut State) -> Lexer<'a> {
        let state = core::mem::take(state);
        Lexer {
            src,
            pos: state.pos,
            from: state.from,
            brace_stack: state.brace_stack,
            allow_regex: state.allow_regex,
            paren_stack: state.paren_stack,
            after_control: state.after_control,
            after_dot: state.after_dot,
            nl_pending: state.nl_pending,
            at_start: state.at_start,
            quiet: false,
        }
    }

    pub fn pause(self) -> State {
        State {
            pos: self.pos,
            from: self.from,
            brace_stack: self.brace_stack,
            allow_regex: self.allow_regex,
            paren_stack: self.paren_stack,
            after_control: self.after_control,
            after_dot: self.after_dot,
            nl_pending: self.nl_pending,
            at_start: self.at_start,
        }
    }

    /// A lexer over the text of one token.
    fn over(token: &'a str) -> Lexer<'a> {
        let mut state = State {
            allow_regex: true,
            ..State::default()
        };
        let mut lexer = Lexer::resume(token, &mut state);
        lexer.quiet = true;
        lexer
    }

    fn byte(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn byte_at(&self, n: usize) -> Option<u8> {
        self.src.as_bytes().get(self.pos + n).copied()
    }

    /// Produce the next token. Returns `Err` on malformed input; never panics.
    #[inline]
    pub fn next_token(&mut self, names: &mut Names) -> Result<Token, JsError> {
        self.skip_trivia()?;
        self.at_start = false;

        let start = self.pos;
        let nl_before = core::mem::take(&mut self.nl_pending);
        let mut plain = true;

        let kind = match self.byte() {
            None => TokenKind::Eof,
            Some(b) => match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' | b'\\' | 0x80.. => self.word(names)?,
                b'"' | b'\'' => {
                    plain = self.skip_string(b)?;
                    TokenKind::Str
                }
                b'`' => {
                    self.pos += 1;
                    self.skip_template_chunk(true, &mut plain)?
                }
                b'0'..=b'9' => self.number_token()?,
                b'.' if self.byte_at(1).is_some_and(|d| d.is_ascii_digit()) => {
                    self.read_number()?;
                    TokenKind::Number
                }
                b'/' if self.allow_regex && !matches!(self.byte_at(1), Some(b'/' | b'*')) => {
                    self.read_regex()?;
                    TokenKind::Regex
                }
                // shortcut: `#name` is an ordinary property under a hidden
                // key, so it is not private and `#name in x` does not work.
                b'#' if self
                    .peek_at(1)
                    .is_some_and(|c| is_ident_start(c) || c == '\\') =>
                {
                    self.pos += 1;
                    let name = self.read_ident()?;
                    TokenKind::Ident(names.intern(&format!("@@#{name}")))
                }
                _ => {
                    let punct = match SINGLE[usize::from(b)] {
                        Some(punct) => {
                            self.pos += 1;
                            punct
                        }
                        None => self.read_punct()?,
                    };
                    match punct {
                        Punct::LBrace => self.brace_stack.push(b'{'),
                        // A `}` either closes an object literal, or closes a
                        // `${` and hands control back to the template.
                        Punct::RBrace if self.brace_stack.pop() == Some(b'$') => {
                            let kind = self.skip_template_chunk(false, &mut plain)?;
                            return Ok(self.token(kind, start, nl_before, plain));
                        }
                        _ => {}
                    }
                    TokenKind::Punct(punct)
                }
            },
        };
        Ok(self.token(kind, start, nl_before, plain))
    }

    #[inline]
    fn token(&mut self, kind: TokenKind, start: usize, nl_before: bool, plain: bool) -> Token {
        self.update_allow_regex(kind);
        // shortcut: offsets are 32 bits; a script over 4 GB does not fit in
        // memory anyway.
        Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            partner: 0,
            nl_before,
            plain,
        }
    }

    /// An identifier or a reserved word.
    #[inline]
    fn word(&mut self, names: &mut Names) -> Result<TokenKind, JsError> {
        // Most names are plain ASCII: taken in one piece.
        let rest = &self.src.as_bytes()[self.pos..];
        let len = rest
            .iter()
            .position(|&b| !PLAIN_PART[usize::from(b)])
            .unwrap_or(rest.len());
        if !rest.get(len).is_some_and(|&b| b == b'\\' || !b.is_ascii()) {
            let name = names.intern(&self.src[self.pos..self.pos + len]);
            self.pos += len;
            return Ok(match Keyword::of(name) {
                Some(keyword) => TokenKind::Keyword(keyword),
                None => TokenKind::Ident(name),
            });
        }
        // Some space that is not ASCII ends a name too, or nothing starts here.
        if len == 0 && !self.peek().is_some_and(|c| is_ident_start(c) || c == '\\') {
            return self.read_punct().map(TokenKind::Punct);
        }
        let start = self.pos;
        let name = names.intern(&self.read_ident()?);
        let escaped = self.src[start..self.pos].contains('\\');
        Ok(match Keyword::of(name) {
            // A reserved word spelled with escapes is only a property name.
            // `yield` and `await` depend on context.
            Some(_) if escaped => TokenKind::Reserved(name),
            Some(keyword) => TokenKind::Keyword(keyword),
            None => TokenKind::Ident(name),
        })
    }

    // ---------------------------------------------------------------- helpers

    /// Goes past a number, or the BigInt literal it is with an `n` suffix.
    #[inline]
    fn number_token(&mut self) -> Result<TokenKind, JsError> {
        // A short run of digits, with nothing after it that could matter.
        let rest = &self.src.as_bytes()[self.pos..];
        let len = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let ends = !rest
            .get(len)
            .is_some_and(|&b| PLAIN_PART[usize::from(b)] || matches!(b, b'.' | b'\\' | 0x80..));
        if ends && (rest[0] != b'0' || len == 1) {
            self.pos += len;
            return Ok(TokenKind::Number);
        }
        let start = self.pos;
        self.read_number()?;
        if self.peek() != Some('n') {
            return Ok(TokenKind::Number);
        }
        self.bump();
        let text = &self.src[start..self.pos];
        let legacy = text.len() > 2 && text.starts_with('0') && text.as_bytes()[1].is_ascii_digit();
        match big_int(text) {
            Some(_) if !legacy && !self.peek().is_some_and(is_ident_start) => Ok(TokenKind::BigInt),
            _ => Err(self.error("invalid or too large BigInt literal")),
        }
    }

    fn peek(&self) -> Option<char> {
        match self.byte()? {
            b if b.is_ascii() => Some(b as char),
            _ => self.src[self.pos..].chars().next(),
        }
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, b: u8) -> bool {
        let found = self.byte() == Some(b);
        self.pos += usize::from(found);
        found
    }

    #[cold]
    fn error(&self, message: &str) -> JsError {
        self.error_at(message, self.pos)
    }

    #[cold]
    fn error_at(&self, message: &str, at: usize) -> JsError {
        if self.quiet {
            return JsError::new(String::new(), 0, 0);
        }
        let (line, column) = place(self.src, self.from, at);
        JsError::new(message, line, column)
    }

    /// Goes up to the end of the line.
    fn skip_line(&mut self) {
        let bytes = self.src.as_bytes();
        while let Some(&b) = bytes.get(self.pos) {
            if matches!(b, b'\n' | b'\r') || is_separator(bytes, self.pos) {
                break;
            }
            self.pos += 1;
        }
    }

    #[inline]
    fn skip_trivia(&mut self) -> Result<(), JsError> {
        loop {
            match self.byte() {
                Some(b' ' | b'\t' | 0x0b | 0x0c) => self.pos += 1,
                Some(b'\n' | b'\r') => {
                    self.nl_pending = true;
                    self.pos += 1;
                }
                Some(b'/') => match self.byte_at(1) {
                    Some(b'/') => self.skip_line(),
                    Some(b'*') => self.skip_block_comment()?,
                    _ => return Ok(()),
                },
                Some(b'<') if self.src[self.pos..].starts_with("<!--") => self.skip_line(),
                Some(b'-')
                    if (self.nl_pending || self.at_start)
                        && self.src[self.pos..].starts_with("-->") =>
                {
                    self.skip_line();
                }
                Some(0x80..) => match self.peek() {
                    Some(c) if is_whitespace(c) => {
                        self.nl_pending |= is_line_terminator(c);
                        self.pos += c.len_utf8();
                    }
                    _ => return Ok(()),
                },
                _ => return Ok(()),
            }
        }
    }

    fn skip_block_comment(&mut self) -> Result<(), JsError> {
        let start = self.pos;
        let bytes = self.src.as_bytes();
        let mut at = start + 2;
        loop {
            match bytes.get(at) {
                None => return Err(self.error_at("unterminated block comment", start)),
                Some(b'*') if bytes.get(at + 1) == Some(&b'/') => break,
                // A multi-line comment counts as a line terminator.
                Some(b'\n' | b'\r') => self.nl_pending = true,
                Some(0xe2) if is_separator(bytes, at) => self.nl_pending = true,
                _ => {}
            }
            at += 1;
        }
        self.pos = at + 2;
        Ok(())
    }

    /// Decide whether the next `/` may start a regular expression.
    #[inline]
    fn update_allow_regex(&mut self, kind: TokenKind) {
        let named = core::mem::replace(
            &mut self.after_dot,
            matches!(kind, TokenKind::Punct(Punct::Dot | Punct::OptChain)),
        );
        let controlled = core::mem::take(&mut self.after_control);
        self.allow_regex = match kind {
            TokenKind::Keyword(k) => {
                self.after_control = match k {
                    Keyword::If | Keyword::While | Keyword::For | Keyword::With => !named,
                    // `for await (`
                    Keyword::Await => controlled,
                    _ => false,
                };
                !named
                    && !matches!(
                        k,
                        Keyword::This
                            | Keyword::True
                            | Keyword::False
                            | Keyword::Null
                            | Keyword::Super
                    )
            }
            TokenKind::Punct(p) => match p {
                Punct::LParen => {
                    self.paren_stack.push(controlled);
                    true
                }
                Punct::RParen => self.paren_stack.pop().unwrap_or(false),
                Punct::RBracket | Punct::Inc | Punct::Dec => false,
                _ => true,
            },
            TokenKind::Template { tail, .. } => !tail,
            TokenKind::Eof => self.allow_regex,
            _ => false,
        };
    }

    // ------------------------------------------------------------- identifiers

    fn read_ident(&mut self) -> Result<String, JsError> {
        let mut out = String::new();
        loop {
            match self.peek() {
                Some('\\') => {
                    let start = self.pos;
                    self.bump();
                    if self.peek() != Some('u') {
                        return Err(self.error_at("invalid escape in identifier", start));
                    }
                    self.bump();
                    let cp = self.read_unicode_escape()?;
                    let allowed: fn(char) -> bool = if out.is_empty() {
                        is_ident_start
                    } else {
                        is_ident_part
                    };
                    let Some(c) = char::from_u32(cp).filter(|c| allowed(*c)) else {
                        return Err(self.error_at("invalid escape in identifier", start));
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

    /// Goes past a string literal. Whether its value is the text between the
    /// quotes.
    #[inline]
    fn skip_string(&mut self, quote: u8) -> Result<bool, JsError> {
        let bytes = self.src.as_bytes();
        let (mut plain, mut dropped) = (true, String::new());
        let mut at = self.pos + 1;
        while let Some(&b) = bytes.get(at) {
            if b == quote {
                self.pos = at + 1;
                return Ok(plain);
            }
            if b == b'\\' {
                plain = false;
                self.pos = at + 1;
                self.read_escape(&mut dropped)?;
                dropped.clear();
                at = self.pos;
                continue;
            }
            if matches!(b, b'\n' | b'\r') || is_separator(bytes, at) {
                break;
            }
            // Half of a pair, which may meet the other.
            plain &= b != 0xf4;
            at += 1;
        }
        Err(self.error_at("unterminated string literal", at))
    }

    /// The value of the rest of the text, that of a string or a template.
    fn read_value(&mut self) -> String {
        let mut out = String::with_capacity(self.src.len());
        loop {
            let rest = &self.src[self.pos..];
            let run = rest.bytes().position(|b| matches!(b, b'\\' | b'\r'));
            out.push_str(&rest[..run.unwrap_or(rest.len())]);
            let Some(run) = run else {
                return crate::units::joined(&out).unwrap_or(out);
            };
            self.pos += run + 1;
            if rest.as_bytes()[run] == b'\\' {
                // shortcut: a wrong escape is dropped, as tag functions
                // may take it raw; plain templates should fail instead.
                let _ = self.read_escape(&mut out);
            } else {
                // Only in a template, which has its lines end in one way.
                self.eat(b'\n');
                out.push('\n');
            }
        }
    }

    /// Read the part after a backslash. Line continuations add nothing.
    fn read_escape(&mut self, out: &mut String) -> Result<(), JsError> {
        let c = match self.peek() {
            Some(c) => c,
            None => return Err(self.error("unterminated escape sequence")),
        };
        match c {
            'n' => {
                self.bump();
                out.push('\n');
            }
            't' => {
                self.bump();
                out.push('\t');
            }
            'r' => {
                self.bump();
                out.push('\r');
            }
            'b' => {
                self.bump();
                out.push('\u{8}');
            }
            'f' => {
                self.bump();
                out.push('\u{c}');
            }
            'v' => {
                self.bump();
                out.push('\u{b}');
            }
            '0' if !matches!(self.peek_at(1), Some(d) if d.is_ascii_digit()) => {
                self.bump();
                out.push('\0');
            }
            '1'..='7' => {
                let value = self.read_legacy_octal(c)?;
                out.push(crate::units::from_code(value));
            }
            '0' => {
                let value = self.read_legacy_octal(c)?;
                out.push(crate::units::from_code(value));
            }
            'x' => {
                self.bump();
                let value = self.read_hex_digits(2)?;
                out.push(crate::units::from_code(value));
            }
            'u' => {
                self.bump();
                let value = self.read_unicode_escape()?;
                out.push(crate::units::from_code(value));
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
                out.push(other);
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

    /// Goes past a template chunk. `self.pos` is just after the backtick or the
    /// `}` that closes a substitution.
    fn skip_template_chunk(&mut self, head: bool, plain: &mut bool) -> Result<TokenKind, JsError> {
        let mut dropped = String::new();
        loop {
            match self.byte() {
                None => return Err(self.error("unterminated template literal")),
                Some(b'`') => {
                    self.pos += 1;
                    return Ok(TokenKind::Template { head, tail: true });
                }
                Some(b'$') if self.byte_at(1) == Some(b'{') => {
                    self.pos += 2;
                    self.brace_stack.push(b'$');
                    return Ok(TokenKind::Template { head, tail: false });
                }
                Some(b'\\') => {
                    *plain = false;
                    self.pos += 1;
                    // A wrong one is judged by who takes the value.
                    let quiet = core::mem::replace(&mut self.quiet, true);
                    let _ = self.read_escape(&mut dropped);
                    self.quiet = quiet;
                    dropped.clear();
                }
                Some(b) => {
                    *plain &= !matches!(b, b'\r' | 0xf4);
                    self.pos += 1;
                }
            }
        }
    }

    // ---------------------------------------------------------------- regexes

    /// Goes past a regular expression; the byte after its pattern.
    fn read_regex(&mut self) -> Result<usize, JsError> {
        self.bump();
        let mut in_class = false;
        let end = loop {
            let at = self.pos;
            match self.bump() {
                Some('\\') if self.peek().is_some_and(|c| !is_line_terminator(c)) => {
                    self.bump();
                }
                Some('\\') => return Err(self.error("unterminated regular expression")),
                Some(c) if !is_line_terminator(c) => match c {
                    '[' => in_class = true,
                    ']' => in_class = false,
                    '/' if !in_class => break at,
                    _ => {}
                },
                _ => return Err(self.error_at("unterminated regular expression", at)),
            }
        };
        while self.peek().is_some_and(is_ident_part) {
            self.bump();
        }
        Ok(end)
    }

    // ------------------------------------------------------------- punctuators

    /// One that is not in [`SINGLE`].
    fn read_punct(&mut self) -> Result<Punct, JsError> {
        let start = self.pos;
        let Some(b) = self.byte() else {
            return Err(self.error("unexpected end of input"));
        };
        self.pos += 1;
        Ok(match b {
            b'.' => {
                if self.byte() == Some(b'.') && self.byte_at(1) == Some(b'.') {
                    self.pos += 2;
                    Punct::Ellipsis
                } else {
                    Punct::Dot
                }
            }
            b'?' => match self.byte() {
                Some(b'?') => {
                    self.pos += 1;
                    if self.eat(b'=') {
                        Punct::NullishAssign
                    } else {
                        Punct::Nullish
                    }
                }
                Some(b'.') if !self.byte_at(1).is_some_and(|d| d.is_ascii_digit()) => {
                    self.pos += 1;
                    Punct::OptChain
                }
                _ => Punct::Question,
            },
            b'+' => {
                if self.eat(b'+') {
                    Punct::Inc
                } else if self.eat(b'=') {
                    Punct::AddAssign
                } else {
                    Punct::Plus
                }
            }
            b'-' => {
                if self.eat(b'-') {
                    Punct::Dec
                } else if self.eat(b'=') {
                    Punct::SubAssign
                } else {
                    Punct::Minus
                }
            }
            b'*' => {
                if self.eat(b'*') {
                    if self.eat(b'=') {
                        Punct::PowAssign
                    } else {
                        Punct::StarStar
                    }
                } else if self.eat(b'=') {
                    Punct::MulAssign
                } else {
                    Punct::Star
                }
            }
            b'/' => {
                if self.eat(b'=') {
                    Punct::DivAssign
                } else {
                    Punct::Slash
                }
            }
            b'%' => {
                if self.eat(b'=') {
                    Punct::ModAssign
                } else {
                    Punct::Percent
                }
            }
            b'=' => {
                if self.eat(b'=') {
                    if self.eat(b'=') {
                        Punct::StrictEq
                    } else {
                        Punct::Eq
                    }
                } else if self.eat(b'>') {
                    Punct::Arrow
                } else {
                    Punct::Assign
                }
            }
            b'!' => {
                if self.eat(b'=') {
                    if self.eat(b'=') {
                        Punct::StrictNe
                    } else {
                        Punct::Ne
                    }
                } else {
                    Punct::Not
                }
            }
            b'<' => {
                if self.eat(b'<') {
                    if self.eat(b'=') {
                        Punct::ShlAssign
                    } else {
                        Punct::Shl
                    }
                } else if self.eat(b'=') {
                    Punct::Le
                } else {
                    Punct::Lt
                }
            }
            b'>' => {
                if self.eat(b'>') {
                    if self.eat(b'>') {
                        if self.eat(b'=') {
                            Punct::UShrAssign
                        } else {
                            Punct::UShr
                        }
                    } else if self.eat(b'=') {
                        Punct::ShrAssign
                    } else {
                        Punct::Shr
                    }
                } else if self.eat(b'=') {
                    Punct::Ge
                } else {
                    Punct::Gt
                }
            }
            b'&' => {
                if self.eat(b'&') {
                    if self.eat(b'=') {
                        Punct::LogicalAndAssign
                    } else {
                        Punct::LogicalAnd
                    }
                } else if self.eat(b'=') {
                    Punct::AndAssign
                } else {
                    Punct::BitAnd
                }
            }
            b'|' => {
                if self.eat(b'|') {
                    if self.eat(b'=') {
                        Punct::LogicalOrAssign
                    } else {
                        Punct::LogicalOr
                    }
                } else if self.eat(b'=') {
                    Punct::OrAssign
                } else {
                    Punct::BitOr
                }
            }
            b'^' => {
                if self.eat(b'=') {
                    Punct::XorAssign
                } else {
                    Punct::BitXor
                }
            }
            _ => {
                self.pos = start;
                let other = self.peek().unwrap_or_default();
                return Err(self.error(&format!("unexpected character `{other}`")));
            }
        })
    }
}

/// Where the text of a script starts, after its `#!` line.
fn hashbang(src: &str) -> usize {
    if !src.starts_with("#!") {
        return 0;
    }
    let bytes = src.as_bytes();
    let ends = |&at: &usize| matches!(bytes[at], b'\n' | b'\r') || is_separator(bytes, at);
    (2..bytes.len()).find(ends).unwrap_or(bytes.len())
}

/// Whether U+2028 or U+2029, which end a line, is at byte `at`.
fn is_separator(bytes: &[u8], at: usize) -> bool {
    bytes[at] == 0xe2 && matches!(bytes.get(at + 1..at + 3), Some([0x80, 0xa8 | 0xa9]))
}

/// The line and the column, both from 1, of byte `at`. The text before `from`
/// was not read: it counts as columns of the first line.
#[cold]
fn place(src: &str, from: usize, at: usize) -> (u32, u32) {
    let (mut line, mut column) = (1, from as u32 + 1);
    let mut chars = src[from..at.max(from)].chars().peekable();
    while let Some(c) = chars.next() {
        // A CRLF pair counts as one line terminator.
        let half = c == '\r'
            && (src.as_bytes().get(at) == Some(&b'\n') && chars.peek().is_none()
                || chars.peek() == Some(&'\n'));
        if is_line_terminator(c) && !half {
            (line, column) = (line + 1, 1);
        } else {
            column += 1;
        }
    }
    (line, column)
}

/// [`place`] of a token in the script or function whose text starts at `from`.
#[cold]
pub fn position(src: &str, from: usize, at: usize) -> (u32, u32) {
    place(src, if from > 0 { from } else { hashbang(src) }, at)
}

/// The value of a numeric literal.
pub fn number(text: &str) -> f64 {
    let digits = text.as_bytes();
    if digits.len() < 16
        && digits.iter().all(u8::is_ascii_digit)
        && (digits[0] != b'0' || digits.len() == 1)
    {
        let value = digits.iter().fold(0, |n, b| n * 10 + u64::from(b - b'0'));
        return value as f64;
    }
    Lexer::over(text).read_number().unwrap_or(f64::NAN)
}

/// The value of a BigInt literal with its `n`, unless it is too large.
pub fn big_int(text: &str) -> Option<crate::bigint::Big> {
    crate::bigint::parse(&text[..text.len() - 1].replace('_', ""))
}

/// The value of a string literal with its quotes.
pub fn string(text: &str) -> String {
    Lexer::over(&text[1..text.len() - 1]).read_value()
}

/// The pattern and the flags of a regular expression literal.
pub fn regex(text: &str) -> (&str, &str) {
    let end = Lexer::over(text).read_regex().unwrap_or(text.len() - 1);
    (&text[1..end], &text[end + 1..])
}

/// The text of a template chunk without its delimiters.
pub fn template_text(text: &str, tail: bool) -> &str {
    &text[1..text.len() - if tail { 1 } else { 2 }]
}

/// The value of that text.
pub fn template(text: &str) -> String {
    Lexer::over(text).read_value()
}

/// Tokenize `src` completely.
#[cfg(test)]
fn tokenize(src: &str, names: &mut Names) -> Result<Vec<Token>, JsError> {
    let mut lexer = Lexer::resume(src, &mut Lexer::starting_at(src, 0));
    let mut tokens = Vec::new();
    loop {
        tokens.push(lexer.next_token(names)?);
        if tokens.last().is_some_and(Token::is_eof) {
            return Ok(tokens);
        }
    }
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

    /// The tokens of a text, with the names and values they stand for.
    #[derive(Debug, PartialEq)]
    enum Shown {
        Eof,
        Ident(String),
        Keyword(Keyword),
        Number(f64),
        Str(String),
        Regex(String, String),
        Template {
            cooked: String,
            raw: String,
            head: bool,
            tail: bool,
        },
        Punct(Punct),
        Other,
    }

    fn tokenize(src: &str) -> Result<Vec<Token>, JsError> {
        super::tokenize(src, &mut Names::new())
    }

    fn kinds(src: &str) -> Vec<Shown> {
        let mut names = Names::new();
        let tokens = super::tokenize(src, &mut names).expect("source should tokenize");
        let show = |token: Token| {
            let text = &src[token.start as usize..token.end as usize];
            match token.kind {
                TokenKind::Eof => Shown::Eof,
                TokenKind::Ident(name) => Shown::Ident(names.str(name).into()),
                TokenKind::Keyword(keyword) => Shown::Keyword(keyword),
                TokenKind::Number => Shown::Number(number(text)),
                TokenKind::Str => {
                    let value = string(text);
                    assert!(!token.plain || value == text[1..text.len() - 1]);
                    Shown::Str(value)
                }
                TokenKind::Regex => {
                    let (pattern, flags) = regex(text);
                    Shown::Regex(pattern.into(), flags.into())
                }
                TokenKind::Template { head, tail } => {
                    let text = template_text(text, tail);
                    let cooked = template(text);
                    assert!(!token.plain || cooked == text);
                    Shown::Template {
                        cooked,
                        raw: text.into(),
                        head,
                        tail,
                    }
                }
                TokenKind::Punct(p) => Shown::Punct(p),
                TokenKind::Reserved(_) | TokenKind::BigInt => Shown::Other,
            }
        };
        tokens.into_iter().map(show).collect()
    }

    fn ident(name: &str) -> Shown {
        Shown::Ident(name.into())
    }

    fn punct(p: Punct) -> Shown {
        Shown::Punct(p)
    }

    #[test]
    fn simple_expression() {
        assert_eq!(
            kinds("var x = 1 + 2;"),
            vec![
                Shown::Keyword(Keyword::Var),
                ident("x"),
                punct(Punct::Assign),
                Shown::Number(1.0),
                punct(Punct::Plus),
                Shown::Number(2.0),
                punct(Punct::Semicolon),
                Shown::Eof,
            ]
        );
    }

    #[test]
    fn numbers_in_every_radix() {
        assert_eq!(kinds("0x1F")[0], Shown::Number(31.0));
        assert_eq!(kinds("0o17")[0], Shown::Number(15.0));
        assert_eq!(kinds("0b101")[0], Shown::Number(5.0));
        assert_eq!(kinds("1_000_000")[0], Shown::Number(1_000_000.0));
        assert_eq!(kinds("1.5e2")[0], Shown::Number(150.0));
        assert_eq!(kinds(".5")[0], Shown::Number(0.5));
        assert_eq!(kinds("0777")[0], Shown::Number(511.0));
        assert_eq!(kinds("1e-2")[0], Shown::Number(0.01));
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
            Shown::Str(String::from("aAB\n\t\0"))
        );
        assert_eq!(
            kinds(r#""\u{1F600}""#)[0],
            Shown::Str(String::from("\u{1F600}"))
        );
        assert_eq!(
            kinds("\"one\\\ntwo\"")[0],
            Shown::Str(String::from("onetwo"))
        );
        assert_eq!(kinds(r#"'it\'s'"#)[0], Shown::Str(String::from("it's")));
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
                Shown::Template {
                    cooked: String::from("a"),
                    raw: String::from("a"),
                    head: true,
                    tail: false
                },
                ident("b"),
                Shown::Template {
                    cooked: String::from("c"),
                    raw: String::from("c"),
                    head: false,
                    tail: false
                },
                ident("d"),
                Shown::Template {
                    cooked: String::from("e"),
                    raw: String::from("e"),
                    head: false,
                    tail: true
                },
                Shown::Eof,
            ]
        );
    }

    #[test]
    fn template_with_nested_object_literal() {
        assert_eq!(
            kinds("`x${ {a: 1}.a }y`"),
            vec![
                Shown::Template {
                    cooked: String::from("x"),
                    raw: String::from("x"),
                    head: true,
                    tail: false
                },
                punct(Punct::LBrace),
                ident("a"),
                punct(Punct::Colon),
                Shown::Number(1.0),
                punct(Punct::RBrace),
                punct(Punct::Dot),
                ident("a"),
                Shown::Template {
                    cooked: String::from("y"),
                    raw: String::from("y"),
                    head: false,
                    tail: true
                },
                Shown::Eof,
            ]
        );
    }

    #[test]
    fn template_keeps_newlines_and_escapes() {
        assert_eq!(
            kinds("`a\n\\`b`")[0],
            Shown::Template {
                cooked: String::from("a\n`b"),
                raw: String::from("a\n\\`b"),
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
                Shown::Eof
            ]
        );
        assert_eq!(
            kinds("x = /ab+c/gi;"),
            vec![
                ident("x"),
                punct(Punct::Assign),
                Shown::Regex(String::from("ab+c"), String::from("gi")),
                punct(Punct::Semicolon),
                Shown::Eof
            ]
        );
        assert_eq!(
            kinds("return /x/"),
            vec![
                Shown::Keyword(Keyword::Return),
                Shown::Regex(String::from("x"), String::new()),
                Shown::Eof
            ]
        );
        // A slash inside a character class does not end the pattern.
        assert_eq!(
            kinds("q = /[/]/"),
            vec![
                ident("q"),
                punct(Punct::Assign),
                Shown::Regex(String::from("[/]"), String::new()),
                Shown::Eof
            ]
        );
    }

    #[test]
    fn comments_do_not_become_tokens() {
        assert_eq!(
            kinds("a /* x */ b // fin\nc"),
            vec![ident("a"), ident("b"), ident("c"), Shown::Eof]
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
    fn lines_and_columns_are_counted() {
        let error = |src: &str| {
            let error = tokenize(src).unwrap_err();
            (error.line, error.column)
        };
        assert_eq!(position("a\n  b", 0, 4), (2, 3));
        assert_eq!(position("a\r\nñ b", 0, 6), (2, 3));
        assert_eq!(position("a\r\nb", 0, 2), (1, 3));
        assert_eq!(position("#!x\nb", 0, 4), (2, 1));
        assert_eq!(position("ab cd", 3, 4), (1, 5));
        assert_eq!(error("a\n /* b"), (2, 2));
        assert_eq!(error("x = 'a\n'"), (1, 7));
    }

    #[test]
    fn every_reserved_word_has_its_name() {
        let mut names = Names::new();
        for keyword in KEYWORDS {
            assert_eq!(names.intern(keyword.as_str()), keyword.name());
            assert_eq!(Keyword::of(keyword.name()), Some(keyword));
        }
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
        assert_eq!(kinds("class")[0], Shown::Keyword(Keyword::Class));
        assert_eq!(kinds("typeof")[0], Shown::Keyword(Keyword::Typeof));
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
        assert_eq!(kinds(""), vec![Shown::Eof]);
        assert_eq!(kinds("   \n\t "), vec![Shown::Eof]);
    }

    #[test]
    fn truncated_input_never_panics() {
        for source in ["`", "`${", "\"", "'\\", "/", "/*", "a/b", "\\u", "\\u{"] {
            let _ = tokenize(source);
        }
    }
}
