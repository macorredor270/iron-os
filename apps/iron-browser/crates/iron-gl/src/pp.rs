//! Tokens and the preprocessor of GLSL ES 1.00.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Ident,
    Number,
    Punct,
    End,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Kind,
    pub text: String,
    pub line: u32,
    /// Macro expansion: this name must not be expanded again.
    painted: bool,
}

const MAX_SOURCE: usize = 256 << 10;
const MAX_TOKENS: usize = 200_000;
const MAX_NESTING: u32 = 64;

const PUNCT: [&str; 45] = [
    "<<=", ">>=", "++", "--", "<=", ">=", "==", "!=", "&&", "||", "^^", "+=", "-=", "*=", "/=",
    "%=", "&=", "|=", "^=", "<<", ">>", "(", ")", "[", "]", "{", "}", ".", ",", ";", "?", ":", "+",
    "-", "*", "/", "%", "<", ">", "=", "!", "&", "|", "^", "~",
];

fn error(line: u32, message: &str) -> String {
    format!("ERROR: 0:{line}: {message}\n")
}

fn token(kind: Kind, text: &str, line: u32) -> Token {
    Token {
        kind,
        text: text.to_string(),
        line,
        painted: false,
    }
}

fn lex_line(text: &str, line: u32, out: &mut Vec<Token>) -> Result<(), String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < bytes.len() && word(bytes[i]) {
                i += 1;
            }
            out.push(token(Kind::Ident, &text[start..i], line));
        } else if c.is_ascii_digit()
            || (c == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            let start = i;
            while i < bytes.len() {
                let d = bytes[i];
                let exponent_sign = (d == b'+' || d == b'-')
                    && matches!(bytes[i - 1], b'e' | b'E')
                    && !text[start..].starts_with("0x")
                    && !text[start..].starts_with("0X");
                if word(d) || d == b'.' || exponent_sign {
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(token(Kind::Number, &text[start..i], line));
        } else if let Some(p) = PUNCT.iter().find(|p| bytes[i..].starts_with(p.as_bytes())) {
            out.push(token(Kind::Punct, p, line));
            i += p.len();
        } else {
            return Err(error(line, "invalid character"));
        }
    }
    Ok(())
}

/// Comments become spaces; their newlines stay, for line numbers.
fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek() == Some(&'/') {
            for d in chars.by_ref() {
                if d == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            out.push(' ');
            let mut star = false;
            for d in chars.by_ref() {
                if star && d == '/' {
                    break;
                }
                star = d == '*';
                if d == '\n' {
                    out.push('\n');
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[derive(Clone)]
struct Macro {
    params: Option<Vec<String>>,
    body: Vec<Token>,
}

struct Pre {
    macros: BTreeMap<String, Macro>,
    out: Vec<Token>,
    /// Tokens produced by expansion so far, to stop macro bombs.
    spent: usize,
}

impl Pre {
    fn expand(&mut self, input: &[Token], out: &mut Vec<Token>, depth: u32) -> Result<(), String> {
        let mut i = 0;
        while i < input.len() {
            let t = &input[i];
            i += 1;
            self.spent += 1;
            if self.spent > MAX_TOKENS * 4 || out.len() > MAX_TOKENS {
                return Err(error(t.line, "too many tokens"));
            }
            if t.kind != Kind::Ident || t.painted {
                out.push(t.clone());
                continue;
            }
            if t.text == "__LINE__" {
                out.push(token(Kind::Number, &t.line.to_string(), t.line));
                continue;
            }
            let Some(m) = self.macros.get(&t.text).cloned() else {
                out.push(t.clone());
                continue;
            };
            if depth >= MAX_NESTING {
                return Err(error(t.line, "macro expansion too deep"));
            }
            let mut body = Vec::new();
            if let Some(params) = &m.params {
                if input.get(i).is_none_or(|n| n.text != "(") {
                    out.push(t.clone());
                    continue;
                }
                i += 1;
                let mut args: Vec<Vec<Token>> = alloc::vec![Vec::new()];
                let mut level = 0;
                loop {
                    let Some(a) = input.get(i) else {
                        return Err(error(t.line, "unterminated macro call"));
                    };
                    i += 1;
                    match a.text.as_str() {
                        "(" => level += 1,
                        ")" if level == 0 => break,
                        ")" => level -= 1,
                        "," if level == 0 => {
                            args.push(Vec::new());
                            continue;
                        }
                        _ => {}
                    }
                    if let Some(last) = args.last_mut() {
                        last.push(a.clone());
                    }
                }
                if params.is_empty() && args.len() == 1 && args[0].is_empty() {
                    args.clear();
                }
                if args.len() != params.len() {
                    return Err(error(t.line, "wrong number of macro arguments"));
                }
                let mut ready = Vec::with_capacity(args.len());
                for a in &args {
                    let mut e = Vec::new();
                    self.expand(a, &mut e, depth + 1)?;
                    ready.push(e);
                }
                for b in &m.body {
                    match params
                        .iter()
                        .position(|p| b.kind == Kind::Ident && *p == b.text)
                    {
                        Some(n) => body.extend(ready[n].iter().cloned()),
                        None => body.push(b.clone()),
                    }
                    if body.len() > MAX_TOKENS {
                        return Err(error(t.line, "too many tokens"));
                    }
                }
            } else {
                body = m.body.clone();
            }
            for b in &mut body {
                b.line = t.line;
                if b.text == t.text {
                    b.painted = true;
                }
            }
            self.expand(&body, out, depth + 1)?;
        }
        Ok(())
    }

    fn define(&mut self, rest: &[Token], raw: &str, line: u32) -> Result<(), String> {
        let Some(name) = rest.first().filter(|t| t.kind == Kind::Ident) else {
            return Err(error(line, "#define needs a name"));
        };
        if name.text.starts_with("GL_") || name.text.contains("__") {
            return Err(error(line, "reserved macro name"));
        }
        // Function-like only when the parenthesis touches the name.
        let after = raw
            .find(&name.text)
            .map_or("", |p| &raw[p + name.text.len()..]);
        let mut at = 1;
        let mut params = None;
        if after.starts_with('(') {
            let mut list = Vec::new();
            at = 2;
            loop {
                match rest.get(at) {
                    Some(t) if t.text == ")" => break,
                    Some(t) if t.text == "," => {}
                    Some(t) if t.kind == Kind::Ident => list.push(t.text.clone()),
                    _ => return Err(error(line, "bad macro parameters")),
                }
                at += 1;
            }
            at += 1;
            params = Some(list);
        }
        let body = rest.get(at..).unwrap_or(&[]).to_vec();
        self.macros
            .insert(name.text.clone(), Macro { params, body });
        Ok(())
    }

    fn condition(&mut self, rest: &[Token], line: u32) -> Result<i64, String> {
        // `defined` is resolved before macros expand.
        let mut resolved = Vec::new();
        let mut i = 0;
        while i < rest.len() {
            if rest[i].text == "defined" {
                let paren = rest.get(i + 1).is_some_and(|t| t.text == "(");
                let at = i + if paren { 2 } else { 1 };
                let Some(name) = rest.get(at) else {
                    return Err(error(line, "defined needs a name"));
                };
                let known = self.macros.contains_key(&name.text);
                resolved.push(token(Kind::Number, if known { "1" } else { "0" }, line));
                i = at + if paren { 2 } else { 1 };
            } else {
                resolved.push(rest[i].clone());
                i += 1;
            }
        }
        let mut expanded = Vec::new();
        self.expand(&resolved, &mut expanded, 0)?;
        let mut at = 0;
        let value = eval(&expanded, &mut at, 0, 0).ok_or_else(|| error(line, "bad #if"))?;
        if at != expanded.len() {
            return Err(error(line, "bad #if"));
        }
        Ok(value)
    }
}

/// The integer constant expression of `#if`, by precedence climbing.
fn eval(t: &[Token], at: &mut usize, min: u8, depth: u32) -> Option<i64> {
    if depth > MAX_NESTING {
        return None;
    }
    let first = t.get(*at)?;
    *at += 1;
    let mut left = match (first.kind, first.text.as_str()) {
        (Kind::Number, s) => parse_int(s)?,
        // An unknown name is 0.
        (Kind::Ident, _) => 0,
        (_, "(") => {
            let v = eval(t, at, 0, depth + 1)?;
            if t.get(*at)?.text != ")" {
                return None;
            }
            *at += 1;
            v
        }
        (_, "!") => i64::from(eval(t, at, 11, depth + 1)? == 0),
        (_, "-") => eval(t, at, 11, depth + 1)?.wrapping_neg(),
        (_, "+") => eval(t, at, 11, depth + 1)?,
        (_, "~") => !eval(t, at, 11, depth + 1)?,
        _ => return None,
    };
    while let Some(op) = t.get(*at) {
        let power = match op.text.as_str() {
            "||" => 1,
            "&&" => 2,
            "|" => 3,
            "^" => 4,
            "&" => 5,
            "==" | "!=" => 6,
            "<" | ">" | "<=" | ">=" => 7,
            "<<" | ">>" => 8,
            "+" | "-" => 9,
            "*" | "/" | "%" => 10,
            _ => break,
        };
        if power <= min {
            break;
        }
        *at += 1;
        let right = eval(t, at, power, depth + 1)?;
        left = match op.text.as_str() {
            "||" => i64::from(left != 0 || right != 0),
            "&&" => i64::from(left != 0 && right != 0),
            "|" => left | right,
            "^" => left ^ right,
            "&" => left & right,
            "==" => i64::from(left == right),
            "!=" => i64::from(left != right),
            "<" => i64::from(left < right),
            ">" => i64::from(left > right),
            "<=" => i64::from(left <= right),
            ">=" => i64::from(left >= right),
            "<<" => left.wrapping_shl(right as u32),
            ">>" => left.wrapping_shr(right as u32),
            "+" => left.wrapping_add(right),
            "-" => left.wrapping_sub(right),
            "*" => left.wrapping_mul(right),
            "/" => left.checked_div(right)?,
            _ => left.checked_rem(right)?,
        };
    }
    Some(left)
}

/// Decimal, octal or hexadecimal.
pub fn parse_int(s: &str) -> Option<i64> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()
    } else if s.len() > 1 && s.starts_with('0') {
        i64::from_str_radix(&s[1..], 8).ok()
    } else {
        s.parse().ok()
    }
}

/// The tokens the parser reads, ending with `Kind::End`. `derivatives` says
/// whether `OES_standard_derivatives` is enabled on the context; the second
/// result, whether the shader turned it on.
pub fn preprocess(source: &str, derivatives: bool) -> Result<(Vec<Token>, bool), String> {
    if source.len() > MAX_SOURCE {
        return Err(error(1, "shader source too long"));
    }
    let text = strip_comments(source);
    let mut pre = Pre {
        macros: BTreeMap::new(),
        out: Vec::new(),
        spent: 0,
    };
    let mut builtin = |name: &str, value: &str| {
        pre.macros.insert(
            name.to_string(),
            Macro {
                params: None,
                body: alloc::vec![token(Kind::Number, value, 0)],
            },
        );
    };
    builtin("GL_ES", "1");
    builtin("__VERSION__", "100");
    builtin("GL_FRAGMENT_PRECISION_HIGH", "1");
    if derivatives {
        builtin("GL_OES_standard_derivatives", "1");
    }
    let mut enabled = false;
    // One entry per open `#if`: (this branch is live, some branch was taken).
    let mut stack: Vec<(bool, bool)> = Vec::new();
    let mut pending: Vec<Token> = Vec::new();
    let mut shift: i64 = 0;
    let mut last = 1;
    for (number, raw) in text.lines().enumerate() {
        let line = (number as i64 + 1 + shift).clamp(0, i64::from(u32::MAX)) as u32;
        last = line;
        let live = stack.iter().all(|s| s.0);
        let Some(directive) = raw.trim_start().strip_prefix('#') else {
            if live {
                lex_line(raw, line, &mut pending)?;
                if pending.len() > MAX_TOKENS {
                    return Err(error(line, "too many tokens"));
                }
            }
            continue;
        };
        let directive = directive.trim_start();
        let name_len = directive
            .bytes()
            .take_while(u8::is_ascii_alphabetic)
            .count();
        let (name, raw_rest) = directive.split_at(name_len);
        let mut rest = Vec::new();
        if live || matches!(name, "elif") {
            if name != "error" {
                lex_line(raw_rest, line, &mut rest)?;
            }
            // Macro arguments may span lines, but not directives.
            let mut out = core::mem::take(&mut pre.out);
            pre.expand(&pending, &mut out, 0)?;
            pre.out = out;
            pending.clear();
        }
        match name {
            "if" | "ifdef" | "ifndef" => {
                if stack.len() >= MAX_NESTING as usize {
                    return Err(error(line, "#if nested too deep"));
                }
                let taken = live
                    && match name {
                        "if" => pre.condition(&rest, line)? != 0,
                        _ => {
                            let Some(t) = rest.first() else {
                                return Err(error(line, "#ifdef needs a name"));
                            };
                            pre.macros.contains_key(&t.text) == (name == "ifdef")
                        }
                    };
                // Inside a dead region no branch may wake up.
                stack.push((taken, taken || !live));
            }
            "elif" | "else" => {
                let Some(&(_, done)) = stack.last() else {
                    return Err(error(line, "#else without #if"));
                };
                let taken = !done && (name == "else" || pre.condition(&rest, line)? != 0);
                if let Some(top) = stack.last_mut() {
                    *top = (taken, done || taken);
                }
            }
            "endif" => {
                if stack.pop().is_none() {
                    return Err(error(line, "#endif without #if"));
                }
            }
            _ if !live => {}
            "define" => pre.define(&rest, raw_rest, line)?,
            "undef" => {
                if let Some(t) = rest.first() {
                    pre.macros.remove(&t.text);
                }
            }
            "error" => return Err(error(line, &format!("#error {}", raw_rest.trim()))),
            "pragma" | "" => {}
            "version" => {
                if rest.first().is_none_or(|t| t.text != "100") {
                    return Err(error(line, "version not supported"));
                }
            }
            "extension" => {
                let name = rest.first().map_or("", |t| t.text.as_str());
                let behaviour = rest.last().map_or("", |t| t.text.as_str());
                let known = derivatives && name == "GL_OES_standard_derivatives";
                if known {
                    enabled = behaviour != "disable";
                } else if behaviour == "require" {
                    return Err(error(line, "extension not supported"));
                }
            }
            "line" => {
                if let Some(n) = rest.first().and_then(|t| parse_int(&t.text)) {
                    shift = n.clamp(0, 1 << 30) - (number as i64 + 2);
                }
            }
            _ => return Err(error(line, "unknown directive")),
        }
    }
    if !stack.is_empty() {
        return Err(error(last, "missing #endif"));
    }
    let mut out = core::mem::take(&mut pre.out);
    pre.expand(&pending, &mut out, 0)?;
    out.push(token(Kind::End, "", last));
    Ok((out, enabled))
}
