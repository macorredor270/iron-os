//! Shell grammar. Words are kept as source text (quotes and `$` untouched) and
//! expanded when the command runs, so an expansion result is never parsed.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

pub const INCOMPLETE: &str = "incomplete command";
const MAX_NESTING: usize = 100;

type Result<T> = core::result::Result<T, &'static str>;

#[derive(Debug)]
pub struct Redir {
    pub fd: usize,
    pub op: &'static str,
    /// Target word; for here-documents the delimiter.
    pub target: String,
    /// Here-document body and whether it is expanded.
    pub body: Option<(Rc<RefCell<String>>, bool)>,
}

#[derive(Debug)]
pub enum Node {
    Simple {
        assigns: Vec<String>,
        words: Vec<String>,
        redirs: Vec<Redir>,
    },
    Pipeline(Vec<Node>),
    Not(Box<Node>),
    /// `left && right` when the flag is set, else `left || right`.
    AndOr(Box<Node>, bool, Box<Node>),
    Seq(Vec<Node>),
    Background(Box<Node>),
    Subshell(Box<Node>),
    If {
        arms: Vec<(Node, Node)>,
        otherwise: Option<Box<Node>>,
    },
    Loop {
        condition: Box<Node>,
        body: Box<Node>,
        until: bool,
    },
    For {
        name: String,
        words: Option<Vec<String>>,
        body: Box<Node>,
    },
    ArithFor {
        init: String,
        condition: String,
        step: String,
        body: Box<Node>,
    },
    /// `select name in words`.
    Select {
        name: String,
        words: Option<Vec<String>>,
        body: Box<Node>,
    },
    /// `time`, and whether it had `-p`.
    Time(Box<Node>, bool),
    /// Each arm: patterns, body, and what ends it: `;;`, `;&` (go into the next
    /// arm) or `;;&` (go on testing).
    Case {
        word: String,
        arms: Vec<(Vec<String>, Node, &'static str)>,
    },
    Function {
        name: String,
        body: Rc<Node>,
    },
    Arith(String),
    /// The words between `[[` and `]]`.
    Cond(Vec<String>),
    Redirected(Box<Node>, Vec<Redir>),
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Op(&'static str),
    /// Redirection operator with its explicit file descriptor.
    Redir(Option<usize>, &'static str),
    Eof,
}

const REDIRECTIONS: [&str; 12] = [
    "<>", "<<<", "<<-", "&>>", "<<", ">>", "<&", ">&", "&>", ">|", "<", ">",
];
const OPERATORS: [&str; 11] = ["||", "&&", ";;&", ";;", ";&", "|&", "|", "&", ";", "(", ")"];

pub fn is_keyword(word: &str) -> bool {
    [
        "if", "then", "elif", "else", "fi", "for", "select", "while", "until", "do", "done",
        "case", "esac", "in", "function", "time", "[[", "]]", "{", "}", "!",
    ]
    .contains(&word)
}

pub fn is_name(text: &str) -> bool {
    !text.is_empty()
        && !text.as_bytes()[0].is_ascii_digit()
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Splits `name=value`, `name+=value` and `name[i]=value` words.
pub fn assignment(word: &str) -> Option<(&str, Option<&str>, bool, &str)> {
    let end = word
        .bytes()
        .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))?;
    let (name, mut rest) = word.split_at(end);
    if !is_name(name) {
        return None;
    }
    let mut subscript = None;
    if let Some(inner) = rest.strip_prefix('[') {
        // `a[b[1]]` and `a["x]"]`.
        let (mut depth, mut quote) = (0, 0);
        let close = inner.bytes().position(|b| {
            match b {
                b'\'' | b'"' if quote == 0 => quote = b,
                _ if quote != 0 => quote *= u8::from(b != quote),
                b'[' => depth += 1,
                b']' if depth == 0 => return true,
                b']' => depth -= 1,
                _ => {}
            }
            false
        })?;
        subscript = Some(&inner[..close]);
        rest = &inner[close + 1..];
    }
    let append = rest.starts_with('+');
    let value = rest[usize::from(append)..].strip_prefix('=')?;
    Some((name, subscript, append, value))
}

pub struct Parser<'a> {
    src: String,
    pos: usize,
    peeked: Option<(Tok, usize)>,
    heredocs: Vec<(Rc<RefCell<String>>, String, bool)>,
    depth: usize,
    aliases: &'a BTreeMap<String, String>,
}

impl<'a> Parser<'a> {
    pub fn new(src: &str, aliases: &'a BTreeMap<String, String>) -> Parser<'a> {
        Parser {
            src: src.to_string(),
            pos: 0,
            peeked: None,
            heredocs: Vec::new(),
            depth: 0,
            aliases,
        }
    }

    /// Source that has not been parsed yet.
    pub fn remaining(&self) -> String {
        self.rest().to_string()
    }

    fn byte(&self, at: usize) -> u8 {
        self.src.as_bytes().get(at).copied().unwrap_or(0)
    }

    fn rest(&self) -> &str {
        &self.src[self.pos..]
    }

    fn advance_char(&mut self) {
        self.pos += self.rest().chars().next().map_or(0, char::len_utf8);
    }

    // ----- lexer -----

    fn skip_single(&mut self) -> Result<()> {
        let end = self.rest().find('\'').ok_or(INCOMPLETE)?;
        self.pos += end + 1;
        Ok(())
    }

    /// Skips to just after the closing `end` of a quoted or braced region.
    fn skip_until(&mut self, end: u8) -> Result<()> {
        loop {
            if self.pos >= self.src.len() {
                return Err(INCOMPLETE);
            }
            match self.byte(self.pos) {
                b'\\' => {
                    self.pos += 1;
                    self.advance_char();
                }
                b if b == end => {
                    self.pos += 1;
                    return Ok(());
                }
                b'$' => self.skip_dollar()?,
                b'`' => {
                    self.pos += 1;
                    self.skip_until(b'`')?;
                }
                b'"' if end == b'}' => {
                    self.pos += 1;
                    self.skip_until(b'"')?;
                }
                b'\'' if end == b'}' => {
                    self.pos += 1;
                    self.skip_single()?;
                }
                _ => self.advance_char(),
            }
        }
    }

    /// At `((`: skips the arithmetic and returns its text.
    fn skip_arithmetic(&mut self) -> Result<String> {
        self.pos += 2;
        let start = self.pos;
        let mut depth = 0usize;
        while self.pos < self.src.len() {
            match self.byte(self.pos) {
                b'(' => depth += 1,
                b')' if depth > 0 => depth -= 1,
                b')' if self.byte(self.pos + 1) == b')' => {
                    let text = self.src[start..self.pos].to_string();
                    self.pos += 2;
                    return Ok(text);
                }
                _ => {}
            }
            self.pos += 1;
        }
        Err(INCOMPLETE)
    }

    fn skip_dollar(&mut self) -> Result<()> {
        self.pos += 1;
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err("expansion nested too deeply");
        }
        if self.rest().starts_with("((") {
            self.skip_arithmetic()?;
        } else if self.byte(self.pos) == b'(' {
            self.skip_commands()?;
        } else if self.byte(self.pos) == b'{' {
            self.pos += 1;
            self.skip_until(b'}')?;
        }
        self.depth -= 1;
        Ok(())
    }

    /// At the `(` of `$(` or `<(`: skips to after its `)`.
    fn skip_commands(&mut self) -> Result<()> {
        // Parsing the commands is the only reliable way to find the `)`.
        self.pos += 1;
        let peeked = self.peeked.take();
        let heredocs = core::mem::take(&mut self.heredocs);
        self.list(&[")"])?;
        self.expect_op(")")?;
        self.peeked = peeked;
        self.heredocs = heredocs;
        Ok(())
    }

    /// `$'...'`, where a backslash also protects the quote.
    fn skip_ansi(&mut self) -> Result<()> {
        self.pos += 2;
        while self.pos < self.src.len() {
            match self.byte(self.pos) {
                b'\\' => {
                    self.pos += 1;
                    self.advance_char();
                }
                b'\'' => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => self.advance_char(),
            }
        }
        Err(INCOMPLETE)
    }

    /// `[...]` in a pattern, which may hold parentheses; a lone `[` is a letter.
    fn skip_bracket(&mut self) {
        let rest = &self.rest()[1..];
        let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
        let first = line.len() - line.trim_start_matches(['^', '!']).len();
        let mut at = first + usize::from(line[first..].starts_with(']'));
        while let Some(offset) = line[at..].find([']', '[', ' ']) {
            at += offset + 1;
            match line.as_bytes()[at - 1] {
                b']' => {
                    self.pos += at + 1;
                    return;
                }
                b'[' if line[at..].starts_with(':') => match line[at..].find(":]") {
                    Some(end) => at += end + 2,
                    None => break,
                },
                b' ' => break,
                _ => {}
            }
        }
        self.pos += 1;
    }

    /// After the `(` of a pattern group: skips to after its `)`.
    fn skip_group(&mut self) -> Result<()> {
        while self.pos < self.src.len() {
            match self.byte(self.pos) {
                b')' => {
                    self.pos += 1;
                    return Ok(());
                }
                b'(' => {
                    self.pos += 1;
                    self.depth += 1;
                    if self.depth > MAX_NESTING {
                        return Err("pattern nested too deeply");
                    }
                    self.skip_group()?;
                    self.depth -= 1;
                }
                b'[' => self.skip_bracket(),
                b'\\' => {
                    self.pos += 1;
                    self.advance_char();
                }
                b'\'' => {
                    self.pos += 1;
                    self.skip_single()?;
                }
                b'"' => {
                    self.pos += 1;
                    self.skip_until(b'"')?;
                }
                b'$' => self.skip_dollar()?,
                _ => self.advance_char(),
            }
        }
        Err(INCOMPLETE)
    }

    /// The regular expression after `=~`: blanks end it only outside groups.
    fn regex(&mut self) -> Result<String> {
        while matches!(self.byte(self.pos), b' ' | b'\t' | b'\n') {
            self.pos += 1;
        }
        let start = self.pos;
        while self.pos < self.src.len() {
            match self.byte(self.pos) {
                b' ' | b'\t' | b'\n' => break,
                b'(' => {
                    self.pos += 1;
                    self.skip_group()?;
                }
                b'[' => self.skip_bracket(),
                b'\\' => {
                    self.pos += 1;
                    self.advance_char();
                }
                b'\'' => {
                    self.pos += 1;
                    self.skip_single()?;
                }
                b'"' => {
                    self.pos += 1;
                    self.skip_until(b'"')?;
                }
                b'$' => self.skip_dollar()?,
                _ => self.advance_char(),
            }
        }
        Ok(self.src[start..self.pos].to_string())
    }

    /// Whether the `(` here opens a pattern group such as `@(a|b)`.
    fn opens_group(&self, start: usize) -> bool {
        let head = &self.src[start..self.pos];
        if !head.ends_with(['?', '*', '+', '@', '!']) || head.ends_with("$?") {
            return false;
        }
        // `!(` where a command starts is a negated subshell.
        let before = self.src[..start].trim_end_matches([' ', '\t']);
        let word = before.rsplit([' ', '\t', '\n', ';']).next().unwrap_or("");
        head != "!"
            || !(before.is_empty()
                || before.ends_with(['\n', ';', '|', '&', '(', '{'])
                || ["if", "while", "until", "then", "do", "else", "elif", "!"].contains(&word))
    }

    fn word(&mut self) -> Result<String> {
        let start = self.pos;
        while self.pos < self.src.len() {
            match self.byte(self.pos) {
                b'<' | b'>' if self.byte(self.pos + 1) == b'(' => {
                    self.pos += 1;
                    self.skip_commands()?;
                }
                b'(' if self.opens_group(start) => {
                    self.pos += 1;
                    self.skip_group()?;
                }
                b'$' if self.byte(self.pos + 1) == b'\'' => self.skip_ansi()?,
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' | b')' => break,
                b'(' => {
                    // `name=(...)` is one word.
                    let head = &self.src[start..self.pos];
                    if !assignment(head).is_some_and(|(_, _, _, v)| v.is_empty()) {
                        break;
                    }
                    self.pos += 1;
                    loop {
                        match self.next_token()?.0 {
                            Tok::Op(")") => break,
                            Tok::Word(_) | Tok::Op("\n") => {}
                            Tok::Eof => return Err(INCOMPLETE),
                            _ => return Err("unexpected operator in an array"),
                        }
                    }
                    break;
                }
                b'\\' => {
                    self.pos += 1;
                    if self.pos >= self.src.len() {
                        return Err(INCOMPLETE);
                    }
                    self.advance_char();
                }
                b'\'' => {
                    self.pos += 1;
                    self.skip_single()?;
                }
                quote @ (b'"' | b'`') => {
                    self.pos += 1;
                    self.skip_until(quote)?;
                }
                b'$' => self.skip_dollar()?,
                _ => self.advance_char(),
            }
        }
        Ok(self.src[start..self.pos].replace("\\\n", ""))
    }

    fn read_heredocs(&mut self) -> Result<()> {
        for (body, delimiter, strip) in core::mem::take(&mut self.heredocs) {
            loop {
                if self.pos >= self.src.len() {
                    return Err(INCOMPLETE);
                }
                let rest = self.rest();
                let length = rest.find('\n').map_or(rest.len(), |i| i + 1);
                let mut line = &rest[..length];
                if strip {
                    line = line.trim_start_matches('\t');
                }
                let done = line.trim_end_matches('\n') == delimiter;
                if !done {
                    body.borrow_mut().push_str(line);
                }
                self.pos += length;
                if done {
                    break;
                }
            }
        }
        Ok(())
    }

    fn next_token(&mut self) -> Result<(Tok, usize)> {
        loop {
            if self.rest().starts_with("\\\n") {
                self.pos += 2;
            } else if matches!(self.byte(self.pos), b' ' | b'\t' | b'\r') {
                self.pos += 1;
            } else if self.byte(self.pos) == b'#' {
                self.pos += self.rest().find('\n').unwrap_or(self.rest().len());
            } else {
                break;
            }
        }
        let start = self.pos;
        if self.pos >= self.src.len() {
            if !self.heredocs.is_empty() {
                return Err(INCOMPLETE);
            }
            return Ok((Tok::Eof, start));
        }
        if self.byte(self.pos) == b'\n' {
            self.pos += 1;
            self.read_heredocs()?;
            return Ok((Tok::Op("\n"), start));
        }
        if self.rest().starts_with("<(") || self.rest().starts_with(">(") {
            return Ok((Tok::Word(self.word()?), start));
        }
        let digits = self.rest().bytes().take_while(u8::is_ascii_digit).count();
        let fd = (matches!(digits, 1..=3) && matches!(self.byte(self.pos + digits), b'<' | b'>'))
            .then(|| self.rest()[..digits].parse().unwrap_or(0));
        if fd.is_some() {
            self.pos += digits;
        }
        if let Some(op) = REDIRECTIONS.iter().find(|op| self.rest().starts_with(**op)) {
            self.pos += op.len();
            return Ok((Tok::Redir(fd, op), start));
        }
        if let Some(op) = OPERATORS.iter().find(|op| self.rest().starts_with(**op)) {
            self.pos += op.len();
            return Ok((Tok::Op(op), start));
        }
        Ok((Tok::Word(self.word()?), start))
    }

    fn peek(&mut self) -> Result<&Tok> {
        if self.peeked.is_none() {
            self.peeked = Some(self.next_token()?);
        }
        match &self.peeked {
            Some((token, _)) => Ok(token),
            None => Err(INCOMPLETE),
        }
    }

    fn take(&mut self) -> Result<Tok> {
        match self.peeked.take() {
            Some((token, _)) => Ok(token),
            None => Ok(self.next_token()?.0),
        }
    }

    fn at_op(&mut self, op: &str) -> Result<bool> {
        Ok(matches!(self.peek()?, Tok::Op(o) if *o == op))
    }

    fn at_word(&mut self, word: &str) -> Result<bool> {
        Ok(matches!(self.peek()?, Tok::Word(w) if w == word))
    }

    fn eat_op(&mut self, op: &str) -> Result<bool> {
        let found = self.at_op(op)?;
        if found {
            self.take()?;
        }
        Ok(found)
    }

    fn expect_op(&mut self, op: &str) -> Result<()> {
        if self.eat_op(op)? {
            Ok(())
        } else if *self.peek()? == Tok::Eof {
            Err(INCOMPLETE)
        } else {
            Err("syntax error: unexpected token")
        }
    }

    fn expect_word(&mut self, word: &str) -> Result<()> {
        self.newlines()?;
        match self.take()? {
            Tok::Word(w) if w == word => Ok(()),
            Tok::Eof => Err(INCOMPLETE),
            _ => Err("syntax error: expected a reserved word"),
        }
    }

    fn take_word(&mut self) -> Result<String> {
        match self.take()? {
            Tok::Word(word) => Ok(word),
            Tok::Eof => Err(INCOMPLETE),
            _ => Err("syntax error: expected a word"),
        }
    }

    fn newlines(&mut self) -> Result<()> {
        while self.eat_op("\n")? {}
        Ok(())
    }

    /// The words of the inside of an array literal.
    pub fn words(mut self) -> Result<Vec<String>> {
        let mut words = Vec::new();
        loop {
            match self.take()? {
                Tok::Word(word) => words.push(word),
                Tok::Eof => return Ok(words),
                _ => {}
            }
        }
    }

    // ----- grammar -----

    /// The commands up to the next newline, so that each line runs before the
    /// following one is parsed (aliases take effect). `None` at the end.
    pub fn line(&mut self) -> Result<Option<Node>> {
        self.newlines()?;
        if *self.peek()? == Tok::Eof {
            return Ok(None);
        }
        let mut items = Vec::new();
        loop {
            items.push(self.item()?);
            if self.eat_op("\n")? || *self.peek()? == Tok::Eof {
                return Ok(Some(Node::Seq(items)));
            }
            // `(` may only follow a separator: `a; (b)`, never `a (b)`.
            let unexpected = match self.peek()? {
                Tok::Op(")" | ";;" | ";&" | ";;&") => true,
                Tok::Op("(") => {
                    let start = self.peeked.as_ref().map_or(0, |(_, start)| *start);
                    !self.src[..start].trim_end().ends_with([';', '&'])
                }
                _ => false,
            };
            if unexpected {
                return Err("syntax error: unexpected token");
            }
        }
    }

    /// One and-or list with its `;` or `&`.
    fn item(&mut self) -> Result<Node> {
        let mut node = self.pipeline()?;
        loop {
            let and = self.at_op("&&")?;
            if !and && !self.at_op("||")? {
                break;
            }
            self.take()?;
            self.newlines()?;
            node = Node::AndOr(Box::new(node), and, Box::new(self.pipeline()?));
        }
        if self.eat_op("&")? {
            node = Node::Background(Box::new(node));
        } else {
            self.eat_op(";")?;
        }
        Ok(node)
    }

    /// A compound list, ending before one of `stops` (words or operators).
    fn list(&mut self, stops: &[&str]) -> Result<Node> {
        let mut items = Vec::new();
        loop {
            self.newlines()?;
            let stop = match self.peek()? {
                Tok::Eof => return Err(INCOMPLETE),
                Tok::Word(word) => stops.contains(&word.as_str()),
                Tok::Op(op) => stops.contains(op),
                Tok::Redir(..) => false,
            };
            if stop {
                return Ok(Node::Seq(items));
            }
            items.push(self.item()?);
        }
    }

    fn pipeline(&mut self) -> Result<Node> {
        if self.at_word("!")? {
            self.take()?;
            return Ok(Node::Not(Box::new(self.pipeline()?)));
        }
        if self.at_word("time")? {
            self.take()?;
            let posix = self.at_word("-p")?;
            if posix {
                self.take()?;
            }
            if matches!(self.peek()?, Tok::Eof | Tok::Op("\n" | ";")) {
                return Ok(Node::Time(Box::new(Node::Seq(Vec::new())), posix));
            }
            return Ok(Node::Time(Box::new(self.pipeline()?), posix));
        }
        let mut commands = alloc::vec![self.command()?];
        loop {
            // `|&` also sends the errors.
            if self.eat_op("|&")? {
                let errors = Redir {
                    fd: 2,
                    op: ">&",
                    target: "1".to_string(),
                    body: None,
                };
                match commands.pop() {
                    Some(Node::Simple {
                        assigns,
                        words,
                        mut redirs,
                    }) => {
                        redirs.push(errors);
                        commands.push(Node::Simple {
                            assigns,
                            words,
                            redirs,
                        });
                    }
                    Some(node) => {
                        commands.push(Node::Redirected(Box::new(node), alloc::vec![errors]));
                    }
                    None => {}
                }
            } else if !self.eat_op("|")? {
                break;
            }
            self.newlines()?;
            commands.push(self.command()?);
        }
        Ok(match commands.len() {
            1 => commands.remove(0),
            _ => Node::Pipeline(commands),
        })
    }

    fn redirection(&mut self, fd: Option<usize>, op: &'static str) -> Result<Redir> {
        let target = self.take_word()?;
        let fd = fd.unwrap_or(usize::from(!op.starts_with('<')));
        let mut redir = Redir {
            fd,
            op,
            target,
            body: None,
        };
        if op == "<<" || op == "<<-" {
            let quoted = redir.target.contains(['\'', '"', '\\']);
            let delimiter = redir.target.replace(['\'', '"', '\\'], "");
            let body = Rc::new(RefCell::new(String::new()));
            self.heredocs.push((body.clone(), delimiter, op == "<<-"));
            redir.body = Some((body, !quoted));
        }
        Ok(redir)
    }

    fn redirections(&mut self) -> Result<Vec<Redir>> {
        let mut redirs = Vec::new();
        while let Tok::Redir(fd, op) = *self.peek()? {
            self.take()?;
            redirs.push(self.redirection(fd, op)?);
        }
        Ok(redirs)
    }

    fn alias(&mut self) -> Result<()> {
        // Each name is replaced once, which stops recursive aliases.
        let mut expanded = BTreeSet::new();
        loop {
            self.peek()?;
            let Some((Tok::Word(word), start)) = &self.peeked else {
                return Ok(());
            };
            let Some(value) = self.aliases.get(word) else {
                return Ok(());
            };
            if !expanded.insert(word.clone()) || self.src.len() > 1 << 20 {
                return Ok(());
            }
            let start = *start;
            self.src.replace_range(start..self.pos, value);
            self.pos = start;
            self.peeked = None;
        }
    }

    fn command(&mut self) -> Result<Node> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err("commands nested too deeply");
        }
        let node = self.compound_or_simple();
        self.depth -= 1;
        node
    }

    fn compound_or_simple(&mut self) -> Result<Node> {
        self.alias()?;
        let node = match self.peek()?.clone() {
            Tok::Eof => return Err(INCOMPLETE),
            Tok::Op("(") => {
                self.take()?;
                if self.byte(self.pos) == b'(' {
                    self.pos -= 1;
                    Node::Arith(self.skip_arithmetic()?)
                } else {
                    let body = self.list(&[")"])?;
                    self.expect_op(")")?;
                    Node::Subshell(Box::new(body))
                }
            }
            Tok::Op(_) => return Err("syntax error: unexpected operator"),
            Tok::Redir(..) => return self.simple(),
            Tok::Word(word) => match word.as_str() {
                "{" => {
                    self.take()?;
                    let body = self.list(&["}"])?;
                    self.expect_word("}")?;
                    body
                }
                "if" => self.if_command()?,
                "while" | "until" => {
                    self.take()?;
                    let condition = Box::new(self.list(&["do"])?);
                    Node::Loop {
                        condition,
                        body: self.do_group()?,
                        until: word == "until",
                    }
                }
                "for" | "select" => self.for_command(word == "select")?,
                "case" => self.case_command()?,
                "function" => {
                    self.take()?;
                    let name = self.take_word()?;
                    if self.eat_op("(")? {
                        self.expect_op(")")?;
                    }
                    self.function(name)?
                }
                "[[" => {
                    self.take()?;
                    let mut words = Vec::new();
                    loop {
                        match self.take()? {
                            Tok::Word(w) if w == "]]" => break,
                            Tok::Word(w) => {
                                let regex = w == "=~";
                                words.push(w);
                                if regex {
                                    words.push(self.regex()?);
                                }
                            }
                            Tok::Op("\n") => {}
                            Tok::Op(op) => words.push(op.to_string()),
                            Tok::Redir(_, op) => words.push(op.to_string()),
                            Tok::Eof => return Err(INCOMPLETE),
                        }
                    }
                    Node::Cond(words)
                }
                "then" | "elif" | "else" | "fi" | "do" | "done" | "esac" | "in" | "}" => {
                    return Err("syntax error: unexpected reserved word");
                }
                _ => return self.simple(),
            },
        };
        let redirs = self.redirections()?;
        Ok(if redirs.is_empty() {
            node
        } else {
            Node::Redirected(Box::new(node), redirs)
        })
    }

    fn simple(&mut self) -> Result<Node> {
        let mut assigns = Vec::new();
        let mut words: Vec<String> = Vec::new();
        let mut redirs = Vec::new();
        loop {
            match self.peek()?.clone() {
                Tok::Word(word) => {
                    self.take()?;
                    if words.is_empty() && assignment(&word).is_some() {
                        assigns.push(word);
                        continue;
                    }
                    words.push(word);
                    if words.len() == 1 && assigns.is_empty() && self.eat_op("(")? {
                        self.expect_op(")")?;
                        let name = words.remove(0);
                        return self.function(name);
                    }
                }
                Tok::Redir(fd, op) => {
                    self.take()?;
                    redirs.push(self.redirection(fd, op)?);
                }
                _ => break,
            }
        }
        if assigns.is_empty() && words.is_empty() && redirs.is_empty() {
            return Err("syntax error: expected a command");
        }
        Ok(Node::Simple {
            assigns,
            words,
            redirs,
        })
    }

    fn function(&mut self, name: String) -> Result<Node> {
        if name.contains(['$', '\'', '"', '\\', '`', '=']) {
            return Err("syntax error: bad function name");
        }
        self.newlines()?;
        Ok(Node::Function {
            name,
            body: Rc::new(self.command()?),
        })
    }

    fn do_group(&mut self) -> Result<Box<Node>> {
        self.expect_word("do")?;
        let body = self.list(&["done"])?;
        self.expect_word("done")?;
        Ok(Box::new(body))
    }

    fn if_command(&mut self) -> Result<Node> {
        let mut arms = Vec::new();
        let mut otherwise = None;
        loop {
            self.take()?; // `if` or `elif`
            let condition = self.list(&["then"])?;
            self.expect_word("then")?;
            arms.push((condition, self.list(&["elif", "else", "fi"])?));
            if !self.at_word("elif")? {
                break;
            }
        }
        if self.at_word("else")? {
            self.take()?;
            otherwise = Some(Box::new(self.list(&["fi"])?));
        }
        self.expect_word("fi")?;
        Ok(Node::If { arms, otherwise })
    }

    fn for_command(&mut self, select: bool) -> Result<Node> {
        self.take()?;
        if !select && self.eat_op("(")? {
            if self.byte(self.pos) != b'(' {
                return Err("syntax error: expected '((' after for");
            }
            self.pos -= 1;
            let header = self.skip_arithmetic()?;
            let mut parts = header.split(';').map(str::to_string);
            let (Some(init), Some(condition), Some(step), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err("syntax error: expected for ((init; condition; step))");
            };
            self.eat_op(";")?;
            self.newlines()?;
            return Ok(Node::ArithFor {
                init,
                condition,
                step,
                body: self.do_group()?,
            });
        }
        let name = self.take_word()?;
        if !is_name(&name) {
            return Err("syntax error: expected a variable name after 'for'");
        }
        self.newlines()?;
        let mut words = None;
        if self.at_word("in")? {
            self.take()?;
            let mut list = Vec::new();
            while let Tok::Word(_) = self.peek()? {
                list.push(self.take_word()?);
            }
            words = Some(list);
        }
        self.eat_op(";")?;
        self.newlines()?;
        let body = self.do_group()?;
        Ok(if select {
            Node::Select { name, words, body }
        } else {
            Node::For { name, words, body }
        })
    }

    fn case_command(&mut self) -> Result<Node> {
        self.take()?;
        let word = self.take_word()?;
        self.expect_word("in")?;
        let mut arms = Vec::new();
        loop {
            self.newlines()?;
            if self.at_word("esac")? {
                self.take()?;
                return Ok(Node::Case { word, arms });
            }
            self.eat_op("(")?;
            let mut patterns = alloc::vec![self.take_word()?];
            while self.eat_op("|")? {
                patterns.push(self.take_word()?);
            }
            self.expect_op(")")?;
            let body = self.list(&[";;", ";&", ";;&", "esac"])?;
            let mut end = ";;";
            for operator in [";;&", ";&", ";;"] {
                if self.eat_op(operator)? {
                    end = operator;
                    break;
                }
            }
            arms.push((patterns, body, end));
        }
    }
}

/// Checks that `text` is complete and well formed.
/// Length in bytes of `commands)`, the text after `$(`. Only the grammar knows
/// which `)` closes it (`case` patterns have unmatched ones).
pub fn substitution_end(src: &str) -> Option<usize> {
    let aliases = BTreeMap::new();
    let mut parser = Parser::new(src, &aliases);
    parser.list(&[")"]).ok()?;
    parser.expect_op(")").ok()?;
    Some(parser.pos)
}

pub fn check(text: &str, aliases: &BTreeMap<String, String>) -> Result<()> {
    let mut parser = Parser::new(text, aliases);
    while parser.line()?.is_some() {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completeness() {
        let none = BTreeMap::new();
        for text in [
            "if true",
            "f() {",
            "echo \"a",
            "cat <<E\nx\n",
            "echo $(ls",
            "a |",
            "(x",
        ] {
            assert_eq!(check(text, &none), Err(INCOMPLETE), "{text}");
        }
        for text in [
            "case $x in a|b) ;; esac",
            "echo $(case a in a) echo ;; esac)",
            "a=(1 2) b; [[ a < b ]] && (( 1 ))",
        ] {
            assert_eq!(check(text, &none), Ok(()), "{text}");
        }
        assert!(check("fi", &none).is_err());
    }
}
