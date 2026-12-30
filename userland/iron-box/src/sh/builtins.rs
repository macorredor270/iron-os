//! Commands the shell runs itself.

use super::expand::number;
use super::extra::{escaped, float};
use super::parser::{assignment, is_name};
use super::{Assigned, Flow, Shell, TRAPPED, Value, diagnostic, write};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use iron_rt::sys;

pub const BUILTINS: [&str; 52] = [
    ".",
    ":",
    "[",
    "alias",
    "bg",
    "break",
    "builtin",
    "cd",
    "command",
    "continue",
    "declare",
    "dirs",
    "disown",
    "echo",
    "eval",
    "exec",
    "exit",
    "export",
    "false",
    "fg",
    "getopts",
    "hash",
    "help",
    "jobs",
    "kill",
    "let",
    "local",
    "logout",
    "mapfile",
    "popd",
    "printf",
    "pushd",
    "pwd",
    "read",
    "readarray",
    "readonly",
    "return",
    "set",
    "shift",
    "shopt",
    "source",
    "test",
    "times",
    "trap",
    "true",
    "type",
    "typeset",
    "unalias",
    "unset",
    "wait",
    "umask",
    "caller",
];

pub fn is_builtin(name: &str) -> bool {
    BUILTINS.contains(&name)
}

/// Numbers for the traps that are not signals.
pub const ERR: usize = 100;
pub const RETURN: usize = 101;

const SIGNALS: [(&str, usize); 16] = [
    ("EXIT", 0),
    ("HUP", 1),
    ("INT", 2),
    ("QUIT", 3),
    ("USR1", 10),
    ("USR2", 12),
    ("PIPE", 13),
    ("ALRM", 14),
    ("TERM", 15),
    ("CHLD", 17),
    ("CONT", 18),
    ("TSTP", 20),
    ("WINCH", 28),
    ("ERR", ERR),
    ("RETURN", RETURN),
    ("TTIN", 21),
];

/// Decodes backslash escapes; false when `\c` asks to stop printing.
///
/// With `ansi`, the rules of `$'...'` and of the format of `printf`.
pub fn unescape(text: &str, out: &mut Vec<u8>, ansi: bool) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(mut ch) = chars.next() {
        if ch == '\\' {
            ch = match chars.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some('r') => '\r',
                Some('a') => '\x07',
                Some('b') => '\x08',
                Some('f') => '\x0c',
                Some('v') => '\x0b',
                Some('e' | 'E') => '\x1b',
                Some('\\') => '\\',
                Some('c') => return false,
                Some(quote @ ('\'' | '"' | '?')) if ansi => quote,
                Some(digit @ '0'..='7') if ansi => {
                    let mut value = digit as u32 - '0' as u32;
                    for _ in 0..2 {
                        let Some(digit) = chars.peek().and_then(|c| c.to_digit(8)) else {
                            break;
                        };
                        value = value * 8 + digit;
                        chars.next();
                    }
                    out.push(value as u8);
                    continue;
                }
                Some(kind @ ('u' | 'U')) => {
                    let mut value = 0;
                    for _ in 0..if kind == 'u' { 4 } else { 8 } {
                        let Some(digit) = chars.peek().and_then(|c| c.to_digit(16)) else {
                            break;
                        };
                        value = value * 16 + digit;
                        chars.next();
                    }
                    char::from_u32(value).unwrap_or('\u{fffd}')
                }
                Some(kind @ ('0' | 'x')) => {
                    let (radix, length) = if kind == 'x' { (16, 2) } else { (8, 3) };
                    let mut value = 0;
                    for _ in 0..length {
                        let Some(digit) = chars.peek().and_then(|c| c.to_digit(radix)) else {
                            break;
                        };
                        value = value * radix + digit;
                        chars.next();
                    }
                    out.push(value as u8);
                    continue;
                }
                Some(other) => {
                    out.push(b'\\');
                    other
                }
                None => '\\',
            };
        }
        out.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
    }
    true
}

/// Single-quotes a value so that it can be read back.
pub fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn pad(out: &mut Vec<u8>, text: &str, width: usize, left: bool, zero: bool) {
    let fill = width.saturating_sub(text.chars().count());
    let sign = usize::from(!left && zero && text.starts_with(['-', '+', ' ']));
    if !left {
        out.extend_from_slice(&text.as_bytes()[..sign]);
        out.resize(out.len() + fill, if zero { b'0' } else { b' ' });
    }
    out.extend_from_slice(&text.as_bytes()[sign..]);
    if left {
        out.resize(out.len() + fill, b' ');
    }
}

/// `printf`; the format repeats while arguments remain.
fn format_text(format: &str, args: &[String], out: &mut Vec<u8>) -> bool {
    let mut ok = true;
    let mut next = 0;
    loop {
        let before = next;
        let mut chars = format.chars().peekable();
        let mut literal = String::new();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                literal.push(ch);
                literal.extend(chars.next());
                continue;
            }
            if ch != '%' {
                literal.push(ch);
                continue;
            }
            if !unescape(&literal, out, true) {
                return ok;
            }
            literal.clear();
            let mut argument = || {
                let value = args.get(next).cloned().unwrap_or_default();
                next += 1;
                value
            };
            let (mut left, mut zero, mut plus, mut alternate) = (false, false, "", false);
            while let Some(&flag @ ('-' | '0' | '+' | ' ' | '#')) = chars.peek() {
                left |= flag == '-';
                zero |= flag == '0';
                alternate |= flag == '#';
                match flag {
                    '+' => plus = "+",
                    ' ' if plus.is_empty() => plus = " ",
                    _ => {}
                }
                chars.next();
            }
            let mut digits = |chars: &mut core::iter::Peekable<core::str::Chars>| {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    return argument().parse().unwrap_or(0).min(4096);
                }
                let mut value = 0usize;
                while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
                    value = (value * 10 + d as usize).min(4096);
                    chars.next();
                }
                value
            };
            let width = digits(&mut chars);
            let mut precision = usize::MAX;
            if chars.peek() == Some(&'.') {
                chars.next();
                precision = digits(&mut chars);
            }
            let Some(conversion) = chars.next() else {
                out.push(b'%');
                break;
            };
            if conversion == '%' {
                out.push(b'%');
                continue;
            }
            // `%(format)T`: a date; -1 or nothing is now.
            if conversion == '(' {
                let format: String = chars.by_ref().take_while(|c| *c != ')').collect();
                chars.next();
                let given = args.get(next).and_then(|v| number(v)).filter(|n| *n >= 0);
                next += 1;
                let seconds = given.unwrap_or_else(crate::cmd::system::now);
                let format = if format.is_empty() {
                    "%H:%M:%S"
                } else {
                    &format
                };
                let text = crate::cmd::system::format_date(seconds, format);
                pad(out, &text, width, left, false);
                continue;
            }
            let value = argument();
            if matches!(conversion, 'e' | 'E' | 'f' | 'F' | 'g' | 'G') {
                let mut text = float(&value, conversion, precision, alternate);
                if text.is_none() {
                    if !value.is_empty() {
                        diagnostic(&format!("printf: {value}: invalid number"));
                        ok = false;
                    }
                    text = float("0", conversion, precision, alternate);
                }
                let mut text = text.unwrap_or_default();
                if !text.starts_with('-') {
                    text.insert_str(0, plus);
                }
                pad(out, &text, width, left, zero);
                continue;
            }
            let mut integer = || {
                if let Some(c) = value.strip_prefix(['\'', '"']) {
                    return c.chars().next().map_or(0, |c| c as i64);
                }
                number(&value).unwrap_or_else(|| {
                    if !value.is_empty() {
                        diagnostic(&format!("printf: {value}: invalid number"));
                        ok = false;
                    }
                    0
                })
            };
            let digits = |text: String| {
                let sign = usize::from(text.starts_with('-'));
                let short = precision.min(4096).saturating_sub(text.len() - sign);
                if precision == usize::MAX || short == 0 {
                    return text;
                }
                format!("{}{}{}", &text[..sign], "0".repeat(short), &text[sign..])
            };
            let text = match conversion {
                'd' | 'i' => {
                    let n = integer();
                    let text = digits(n.to_string());
                    if n < 0 { text } else { format!("{plus}{text}") }
                }
                'u' => digits((integer() as u64).to_string()),
                'x' => {
                    let n = integer();
                    let text = digits(format!("{:x}", n));
                    if alternate && n != 0 {
                        format!("0x{text}")
                    } else {
                        text
                    }
                }
                'X' => {
                    let n = integer();
                    let text = digits(format!("{:X}", n));
                    if alternate && n != 0 {
                        format!("0X{text}")
                    } else {
                        text
                    }
                }
                'o' => {
                    let n = integer();
                    let text = digits(format!("{:o}", n));
                    if alternate && n != 0 {
                        format!("0{text}")
                    } else {
                        text
                    }
                }
                'c' => value.chars().take(1).collect(),
                's' => value.chars().take(precision).collect(),
                'q' => escaped(&value),
                'b' => {
                    if !unescape(&value, out, false) {
                        return ok;
                    }
                    continue;
                }
                _ => {
                    diagnostic("printf: unsupported conversion");
                    return false;
                }
            };
            pad(
                out,
                &text,
                width,
                left,
                zero && !matches!(conversion, 's' | 'c'),
            );
        }
        if !unescape(&literal, out, true) || next >= args.len() || next == before {
            return ok;
        }
    }
}

/// An operand of `test` or `[[`: `pattern` is set only for `[[`.
struct Operand {
    text: String,
    pattern: Option<String>,
    /// Written literally, so it may be an operator.
    bare: bool,
}

struct Test<'a> {
    shell: &'a mut Shell,
    /// `[[`: operands of `-eq` and the like are arithmetic.
    double: bool,
    /// False where `&&` or `||` has already decided.
    live: bool,
    operands: &'a [Operand],
    at: usize,
    and: &'a str,
    or: &'a str,
    depth: usize,
}

fn file_test(op: &str, path: &str) -> bool {
    let link = matches!(op, "-L" | "-h");
    let Ok(stat) = sys::fstatat(sys::AT_FDCWD, path, !link) else {
        return false;
    };
    let kind = stat.mode & 0o170_000;
    match op {
        "-e" | "-a" => true,
        "-f" => kind == 0o100_000,
        "-d" => kind == 0o040_000,
        "-L" | "-h" => kind == 0o120_000,
        "-p" => kind == 0o010_000,
        "-S" => kind == 0o140_000,
        "-c" => kind == 0o020_000,
        "-b" => kind == 0o060_000,
        "-s" => stat.size > 0,
        // shortcut: permission bits only; needs `faccessat` to honour owner and group.
        "-r" => stat.mode & 0o444 != 0,
        "-w" => stat.mode & 0o222 != 0,
        "-x" => stat.mode & 0o111 != 0,
        "-u" => stat.mode & 0o4000 != 0,
        "-g" => stat.mode & 0o2000 != 0,
        "-k" => stat.mode & 0o1000 != 0,
        "-O" => stat.uid == sys::geteuid(),
        "-G" => stat.gid == sys::getgid(),
        _ => false,
    }
}

const BINARY: [&str; 15] = [
    "=", "==", "!=", "<", ">", "-eq", "-ne", "-lt", "-le", "-gt", "-ge", "-nt", "-ot", "-ef", "=~",
];

impl Test<'_> {
    fn is(&self, word: &str) -> bool {
        self.operands
            .get(self.at)
            .is_some_and(|o| o.bare && o.text == word)
    }

    fn or(&mut self) -> Result<bool, String> {
        let mut value = self.and()?;
        while self.is(self.or) {
            self.at += 1;
            let live = self.live;
            self.live &= !value;
            value |= self.and()?;
            self.live = live;
        }
        Ok(value)
    }

    fn and(&mut self) -> Result<bool, String> {
        let mut value = self.primary()?;
        while self.is(self.and) {
            self.at += 1;
            let live = self.live;
            self.live &= value;
            value &= self.primary()?;
            self.live = live;
        }
        Ok(value)
    }

    fn primary(&mut self) -> Result<bool, String> {
        let operands = self.operands;
        let left = operands.get(self.at).ok_or("test: argument expected")?;
        let binary = operands
            .get(self.at + 1)
            .filter(|o| o.bare && BINARY.contains(&o.text.as_str()));
        if let (Some(op), Some(right)) = (binary, operands.get(self.at + 2)) {
            self.at += 3;
            return if self.live {
                self.compare(left, &op.text, right)
            } else {
                Ok(false)
            };
        }
        self.depth += 1;
        if self.depth > 64 {
            return Err("test: expression too deep".to_string());
        }
        let has_next = self.at + 1 < operands.len();
        let value = if self.is("!") && has_next {
            self.at += 1;
            !self.primary()?
        } else if self.is("(") && has_next {
            self.at += 1;
            let value = self.or()?;
            if !self.is(")") {
                return Err("test: expected ')'".to_string());
            }
            self.at += 1;
            value
        } else if left.bare && has_next && left.text.len() == 2 && left.text.starts_with('-') {
            let value = &operands[self.at + 1].text;
            self.at += 2;
            match left.text.as_str() {
                "-n" => !value.is_empty(),
                "-z" => value.is_empty(),
                "-t" => value.parse().is_ok_and(sys::is_tty),
                "-v" => match super::extra::split_reference(value) {
                    Some((name, Some("@" | "*"))) => {
                        self.shell.elements(name).is_some_and(|e| !e.is_empty())
                    }
                    Some((name, Some(subscript))) => {
                        let key = self.shell.key(name, subscript)?;
                        self.shell.element(name, &key).is_some()
                    }
                    _ => self.shell.get(value).is_some(),
                },
                "-o" => self.shell.option(value) == Some(true),
                "-R" => self.shell.variables.get(value).is_some_and(|v| v.reference),
                op => file_test(op, value),
            }
        } else {
            self.at += 1;
            !left.text.is_empty()
        };
        self.depth -= 1;
        Ok(value)
    }

    fn compare(&mut self, left: &Operand, op: &str, right: &Operand) -> Result<bool, String> {
        if op == "=~" {
            return self.shell.regex_match(&left.text, &right.text);
        }
        if self.double && op.len() == 3 && !matches!(op, "-nt" | "-ot" | "-ef") {
            let value = |shell: &mut Shell, o: &Operand| {
                Ok::<_, String>(Operand {
                    text: shell.arithmetic(&o.text)?.to_string(),
                    pattern: None,
                    bare: false,
                })
            };
            let (a, b) = (value(self.shell, left)?, value(self.shell, right)?);
            return compare(&a, op, &b);
        }
        compare(left, op, right)
    }
}

fn compare(left: &Operand, op: &str, right: &Operand) -> Result<bool, String> {
    let (a, b) = (left.text.as_str(), right.text.as_str());
    let same = || match &right.pattern {
        Some(pattern) => super::expand::match_name(pattern, a),
        None => a == b,
    };
    let numbers = || {
        let parse = |s: &str| number(s).ok_or_else(|| format!("test: {s}: integer expected"));
        Ok::<_, String>((parse(a)?, parse(b)?))
    };
    let modified = |path: &str| {
        sys::fstatat(sys::AT_FDCWD, path, true)
            .ok()
            .map(|s| (s.mtime_sec, s.mtime_nsec))
    };
    Ok(match op {
        "=" | "==" => same(),
        "!=" => !same(),
        "<" => a < b,
        ">" => a > b,
        "-eq" => numbers()?.0 == numbers()?.1,
        "-ne" => numbers()?.0 != numbers()?.1,
        "-lt" => numbers()?.0 < numbers()?.1,
        "-le" => numbers()?.0 <= numbers()?.1,
        "-gt" => numbers()?.0 > numbers()?.1,
        "-ge" => numbers()?.0 >= numbers()?.1,
        "-nt" => modified(a) > modified(b),
        "-ef" => {
            let id = |path: &str| {
                sys::fstatat(sys::AT_FDCWD, path, true)
                    .ok()
                    .map(|s| (s.ino, s.size, s.mtime_sec, s.mtime_nsec))
            };
            id(a).is_some() && id(a) == id(b)
        }
        _ => modified(a) < modified(b),
    })
}

fn evaluate(shell: &mut Shell, operands: &[Operand], and: &str, or: &str) -> Result<bool, String> {
    if operands.is_empty() {
        return Ok(false);
    }
    let mut test = Test {
        shell,
        double: and == "&&",
        live: true,
        operands,
        at: 0,
        and,
        or,
        depth: 0,
    };
    let value = test.or()?;
    if test.at != operands.len() {
        return Err("test: too many arguments".to_string());
    }
    Ok(value)
}

impl Shell {
    /// `text =~ regex`; the groups go to `BASH_REMATCH`.
    fn regex_match(&mut self, text: &str, regex: &str) -> Result<bool, String> {
        let icase = super::shopt(super::NOCASEMATCH);
        let regex = crate::cmd::regex::Regex::new(regex.as_bytes(), true, icase)
            .ok_or_else(|| format!("[[: {regex}: invalid regular expression"))?;
        let found = regex.find(text.as_bytes(), 0);
        let mut groups: Vec<String> = Vec::new();
        if let Some(captures) = &found {
            // Groups that took no part are empty, up to the last that did.
            let last = captures.iter().rposition(Option::is_some).unwrap_or(0);
            for capture in &captures[..=last] {
                let (from, to) = capture.unwrap_or((0, 0));
                groups.push(String::from_utf8_lossy(&text.as_bytes()[from..to]).into_owned());
            }
        }
        self.set_array("BASH_REMATCH", groups);
        Ok(found.is_some())
    }

    /// `[[ ... ]]`.
    pub fn condition(&mut self, words: &[String]) -> Result<bool, String> {
        let mut operands: Vec<Operand> = Vec::new();
        for word in words {
            let bare = matches!(word.as_str(), "!" | "(" | ")" | "&&" | "||")
                || BINARY.contains(&word.as_str())
                || (word.len() == 2 && word.starts_with('-'));
            let after_match = operands
                .last()
                .is_some_and(|o| o.bare && matches!(o.text.as_str(), "==" | "=" | "!="));
            let after_regex = operands.last().is_some_and(|o| o.bare && o.text == "=~");
            let bare = bare && !after_regex;
            let (text, pattern) = if after_regex {
                (self.regex(word)?, None)
            } else if bare {
                (word.clone(), None)
            } else if after_match {
                (String::new(), Some(self.pattern(word)?))
            } else {
                (self.single(word)?, None)
            };
            operands.push(Operand {
                text,
                pattern,
                bare,
            });
        }
        evaluate(self, &operands, "&&", "||")
    }

    pub fn builtin(&mut self, args: &[String], declarations: &[String]) {
        let name = args[0].as_str();
        let rest = &args[1..];
        let first = rest.first().map(String::as_str);
        let mut status = 0;
        match name {
            ":" | "true" => {}
            "false" => status = 1,
            "cd" => status = self.change_directory(rest),
            "pwd" => write(1, &format!("{}\n", super::cwd())),
            "exit" | "logout" => {
                let code = first.and_then(number).map_or(self.status, |c| c as i32);
                self.exit(code & 0xff);
            }
            "return" => {
                status = first.and_then(number).map_or(self.status, |c| c as i32) & 0xff;
                self.flow = Some(Flow::Return);
            }
            "break" | "continue" => {
                let levels = first.and_then(number).unwrap_or(1).max(1) as usize;
                if self.loops == 0 {
                    diagnostic(&format!("{name}: not in a loop"));
                } else {
                    let levels = levels.min(self.loops);
                    self.flow = Some(if name == "break" {
                        Flow::Break(levels)
                    } else {
                        Flow::Continue(levels)
                    });
                }
            }
            "shift" => {
                let count = first.and_then(number).unwrap_or(1).max(0) as usize;
                if count > self.positional.len() {
                    status = 1;
                } else {
                    self.positional.drain(..count);
                }
            }
            "echo" => {
                let mut newline = true;
                let mut escapes = false;
                let mut start = 0;
                while let Some(flag) = rest.get(start).and_then(|a| a.strip_prefix('-')) {
                    if flag.is_empty() || !flag.bytes().all(|b| b"neE".contains(&b)) {
                        break;
                    }
                    newline &= !flag.contains('n');
                    escapes |= flag.contains('e');
                    start += 1;
                }
                let joined = rest[start..].join(" ");
                let mut out = Vec::new();
                if escapes {
                    newline &= unescape(&joined, &mut out, false);
                } else {
                    out.extend_from_slice(joined.as_bytes());
                }
                if newline {
                    out.push(b'\n');
                }
                status = i32::from(sys::write_all(1, &out).is_err());
            }
            "printf" => {
                let (variable, rest) = match rest {
                    [flag, name, tail @ ..] if flag == "-v" => (Some(name), tail),
                    _ => (None, rest),
                };
                let rest = match rest {
                    [dashes, tail @ ..] if dashes == "--" => tail,
                    _ => rest,
                };
                let Some((format, values)) = rest.split_first() else {
                    diagnostic("printf: missing format");
                    self.status = 2;
                    return;
                };
                let mut out = Vec::new();
                status = i32::from(!format_text(format, values, &mut out));
                match variable {
                    Some(name) => {
                        if let Err(error) = self.set(name, &String::from_utf8_lossy(&out)) {
                            diagnostic(&error);
                            status = 1;
                        }
                    }
                    None => status |= i32::from(sys::write_all(1, &out).is_err()),
                }
            }
            "test" | "[" => {
                let mut words = rest;
                if name == "[" {
                    match rest.split_last() {
                        Some((last, head)) if last == "]" => words = head,
                        _ => {
                            diagnostic("[: missing ']'");
                            self.status = 2;
                            return;
                        }
                    }
                }
                let operands: Vec<Operand> = words
                    .iter()
                    .map(|text| Operand {
                        text: text.clone(),
                        pattern: None,
                        bare: true,
                    })
                    .collect();
                status = match evaluate(self, &operands, "-a", "-o") {
                    Ok(truth) => i32::from(!truth),
                    Err(error) => {
                        diagnostic(&error);
                        2
                    }
                };
            }
            "export" | "local" | "declare" | "typeset" | "readonly" => {
                status = self.declare(name, rest, declarations);
            }
            "unset" => status = self.unset(rest),
            "set" => status = self.set_options(rest),
            "read" => status = self.read(rest),
            "eval" => return self.nested(&rest.join(" ")),
            "source" | "." => {
                let Some(path) = first else {
                    diagnostic("source: expected a script path");
                    self.status = 2;
                    return;
                };
                let found = path.contains('/') || sys::fstatat(sys::AT_FDCWD, path, true).is_ok();
                let path = if found {
                    path.to_string()
                } else {
                    self.search(path).unwrap_or_else(|| path.to_string())
                };
                match super::read_script(&path) {
                    Ok(text) => {
                        let saved = (rest.len() > 1)
                            .then(|| core::mem::replace(&mut self.positional, rest[1..].to_vec()));
                        self.nested(&text);
                        if self.flow == Some(Flow::Return) {
                            self.flow = None;
                        }
                        if let Some(saved) = saved {
                            self.positional = saved;
                        }
                        return;
                    }
                    Err(error) => {
                        diagnostic(&format!("source: {path}: {}", sys::strerror(error)));
                        status = 1;
                    }
                }
            }
            "exec" => {
                if !rest.is_empty() {
                    self.exec(rest);
                }
            }
            "command" => {
                if let Some("-v" | "-V") = first {
                    status = self.describe(&rest[1..], first == Some("-v"));
                } else if !rest.is_empty() {
                    if is_builtin(&rest[0]) {
                        return self.builtin(rest, declarations);
                    }
                    // Re-run without functions; quoting keeps the words as data.
                    let functions = core::mem::take(&mut self.functions);
                    let words: Vec<String> = rest.iter().map(|a| quoted(a)).collect();
                    self.nested(&words.join(" "));
                    self.functions = functions;
                    return;
                }
            }
            "builtin" => {
                if rest.is_empty() {
                    return;
                }
                if is_builtin(&rest[0]) {
                    return self.builtin(rest, declarations);
                }
                diagnostic(&format!("builtin: {}: not a shell builtin", rest[0]));
                status = 1;
            }
            "getopts" => status = self.getopts(rest),
            "mapfile" | "readarray" => status = self.mapfile(rest),
            "pushd" | "popd" | "dirs" => status = self.directories(name, rest),
            "shopt" => status = self.shopt(rest),
            "let" => status = self.let_(rest),
            "kill" => status = self.kill(rest),
            "times" => self.times(),
            // Paths are looked up every time, so there is nothing to forget.
            "hash" => {
                for name in rest.iter().filter(|n| !n.starts_with('-')) {
                    if self.search(name).is_none() {
                        diagnostic(&format!("hash: {name}: not found"));
                        status = 1;
                    }
                }
            }
            "caller" => match self.calls.last() {
                Some(function) => write(1, &format!("0 {function} {}\n", self.name)),
                None => status = 1,
            },
            "umask" => status = self.umask(first),
            "disown" => match self.selected_job(first) {
                Some(index) => {
                    self.jobs.remove(index);
                }
                None => {
                    diagnostic("disown: no such job");
                    status = 1;
                }
            },
            "type" => status = self.describe(rest, false),
            "alias" => {
                if rest.is_empty() {
                    for (name, value) in &self.aliases {
                        write(1, &format!("alias {name}={}\n", quoted(value)));
                    }
                }
                for item in rest {
                    if let Some((name, value)) = item.split_once('=') {
                        self.aliases.insert(name.to_string(), value.to_string());
                    } else if let Some(value) = self.aliases.get(item) {
                        write(1, &format!("alias {item}={}\n", quoted(value)));
                    } else {
                        diagnostic(&format!("alias: {item}: not found"));
                        status = 1;
                    }
                }
            }
            "unalias" => {
                for item in rest {
                    if item == "-a" {
                        self.aliases.clear();
                    } else {
                        status |= i32::from(self.aliases.remove(item).is_none());
                    }
                }
            }
            "trap" => status = self.trap(rest),
            "wait" => status = self.wait(rest),
            "jobs" => {
                self.reap();
                for job in &self.jobs {
                    let state = if job.stopped { "Stopped" } else { "Running" };
                    write(
                        1,
                        &format!("[{}] {state:<7} {} {}\n", job.id, job.pgid, job.command),
                    );
                }
            }
            "bg" => match self.selected_job(first) {
                Some(index) => {
                    let job = &mut self.jobs[index];
                    // A stop event can arrive between the last WNOHANG poll and
                    // this builtin; SIGCONT is harmless for a running group.
                    match sys::kill(-(job.pgid as isize), sys::SIGCONT) {
                        Ok(()) => {
                            job.stopped = false;
                            write(1, &format!("[{}] {} &\n", job.id, job.command));
                        }
                        Err(error) => {
                            diagnostic(&format!("bg: {}", sys::strerror(error)));
                            status = 1;
                        }
                    }
                }
                None => {
                    diagnostic("bg: no such job");
                    status = 1;
                }
            },
            "fg" => match self.selected_job(first) {
                Some(index) => match self.foreground(index) {
                    Ok(()) => status = self.status,
                    Err(error) => {
                        diagnostic(&format!("fg: {}", sys::strerror(error)));
                        status = 1;
                    }
                },
                None => {
                    diagnostic("fg: no such job");
                    status = 1;
                }
            },
            "help" => write(
                1,
                &format!(
                    "Builtins: {}\nbash-style syntax: functions, $(...), <(...), ${{v...}}, $((...)), [[ ]], (( )), select, arrays (also with names: declare -A), here-documents, globs (also @(a|b) and **) and braces.\nLine editor: arrows, Tab, Ctrl-A/E/K/U/W/Y/L/R, Right accepts a suggestion.\nCtrl-C interrupts and Ctrl-Z suspends the foreground process group; use fg/bg to resume jobs.\n",
                    BUILTINS.join(" ")
                ),
            ),
            _ => status = 127,
        }
        self.status = status;
    }

    /// `type` and `command -v`.
    fn describe(&mut self, names: &[String], brief: bool) -> i32 {
        // `-t`: one word; `-p`: only the path; `-a`: every meaning.
        let flags: String = names
            .iter()
            .take_while(|n| n.starts_with('-') && n.len() > 1)
            .flat_map(|n| n.chars().skip(1))
            .collect();
        let count = names
            .iter()
            .take_while(|n| n.starts_with('-') && n.len() > 1)
            .count();
        let names = &names[count..];
        if flags.contains(['t', 'p', 'P']) {
            let mut status = 0;
            for name in names {
                let path = self
                    .search(name)
                    .filter(|p| sys::fstatat(sys::AT_FDCWD, p, true).is_ok());
                let kind = match () {
                    () if flags.contains('P') => "file",
                    () if self.aliases.contains_key(name) => "alias",
                    () if super::parser::is_keyword(name) => "keyword",
                    () if self.functions.contains_key(name) => "function",
                    () if is_builtin(name) => "builtin",
                    () => "file",
                };
                match (flags.contains('t'), kind, path) {
                    (_, "file", None) => status = 1,
                    (true, kind, _) => write(1, &format!("{kind}\n")),
                    (false, "file", Some(path)) => write(1, &format!("{path}\n")),
                    _ => {}
                }
            }
            return status;
        }
        let mut status = 0;
        for name in names {
            let found = if let Some(value) = self.aliases.get(name) {
                Some((value.clone(), format!("{name} is aliased to '{value}'")))
            } else if self.functions.contains_key(name) {
                Some((name.clone(), format!("{name} is a function")))
            } else if is_builtin(name) {
                Some((name.clone(), format!("{name} is a shell builtin")))
            } else {
                self.search(name)
                    .filter(|p| sys::fstatat(sys::AT_FDCWD, p, true).is_ok())
                    .map(|p| (p.clone(), format!("{name} is {p}")))
            };
            match found {
                Some((short, long)) => {
                    write(1, &format!("{}\n", if brief { short } else { long }));
                }
                None => {
                    if !brief {
                        diagnostic(&format!("type: {name}: not found"));
                    }
                    status = 1;
                }
            }
        }
        status
    }

    pub fn change_directory(&mut self, args: &[String]) -> i32 {
        let to = args
            .iter()
            .find(|a| !matches!(a.as_str(), "-L" | "-P" | "--"))
            .map(String::as_str);
        let destination = match to {
            None => self.get("HOME").unwrap_or_else(|| "/".to_string()),
            Some("-") => {
                let Some(old) = self.get("OLDPWD") else {
                    diagnostic("cd: OLDPWD not set");
                    return 1;
                };
                write(1, &format!("{old}\n"));
                old
            }
            Some(path) => path.to_string(),
        };
        let old = super::cwd();
        let mut result = sys::chdir(&destination);
        // A relative name is also looked for below each folder of `CDPATH`.
        if result.is_err()
            && !destination.starts_with(['/', '.'])
            && let Some(folders) = self.get("CDPATH")
        {
            for folder in folders.split(':').filter(|f| !f.is_empty()) {
                let path = format!("{}/{destination}", folder.trim_end_matches('/'));
                if sys::chdir(&path).is_ok() {
                    write(1, &format!("{}\n", super::cwd()));
                    result = Ok(());
                    break;
                }
            }
        }
        if let Err(error) = result {
            diagnostic(&format!("cd: {destination}: {}", sys::strerror(error)));
            return 1;
        }
        let _ = self.set("OLDPWD", &old);
        let _ = self.set("PWD", &super::cwd());
        0
    }

    fn umask(&mut self, value: Option<&str>) -> i32 {
        let old = sys::umask(0o22);
        let mut new = old;
        let mut status = 0;
        match value {
            None => write(1, &format!("{old:04o}\n")),
            Some("-S") => {
                let part = |shift: u32| -> String {
                    [(4, 'r'), (2, 'w'), (1, 'x')]
                        .iter()
                        .filter(|(bit, _)| old >> shift & bit == 0)
                        .map(|(_, c)| *c)
                        .collect()
                };
                write(1, &format!("u={},g={},o={}\n", part(6), part(3), part(0)));
            }
            Some(text) => match u32::from_str_radix(text, 8) {
                Ok(mode) if mode <= 0o777 => new = mode,
                _ => {
                    diagnostic(&format!("umask: {text}: octal number expected"));
                    status = 1;
                }
            },
        }
        sys::umask(new);
        status
    }

    fn declare(&mut self, command: &str, args: &[String], declarations: &[String]) -> i32 {
        let mut flags: Vec<(char, bool)> = Vec::new();
        let mut names: Vec<&String> = Vec::new();
        for arg in args {
            let on = arg.starts_with('-');
            if names.is_empty() && arg.len() > 1 && (on || arg.starts_with('+')) {
                flags.extend(arg.chars().skip(1).filter(|c| *c != '-').map(|c| (c, on)));
            } else {
                names.push(arg);
            }
        }
        names.extend(declarations);
        if let Some((flag, _)) = flags.iter().find(|f| !"aAfFgilnprtux".contains(f.0)) {
            diagnostic(&format!("{command}: -{flag}: invalid option"));
            return 2;
        }
        let has = |flag: char| flags.contains(&(flag, true));
        if has('f') || has('F') {
            let mut status = 0;
            if names.is_empty() {
                for name in self.functions.keys() {
                    write(1, &format!("declare -f {name}\n"));
                }
            }
            for name in names {
                if self.functions.contains_key(name.as_str()) {
                    write(1, &format!("{name}\n"));
                } else {
                    status = 1;
                }
            }
            return status;
        }
        if command == "local" && self.locals.is_empty() {
            diagnostic("local: only inside a function");
            return 1;
        }
        let global = matches!(command, "export" | "readonly") || has('g');
        let local = !global && !self.locals.is_empty();
        let shows = has('p') && !(matches!(command, "export" | "readonly") && !names.is_empty());
        if names.is_empty() || shows {
            let every = names.is_empty();
            let list: Vec<String> = if every {
                self.variables.keys().cloned().collect()
            } else {
                names.into_iter().cloned().collect()
            };
            let mut status = 0;
            for name in list {
                let Some(text) = self.declaration(&name) else {
                    diagnostic(&format!("{command}: {name}: not found"));
                    status = 1;
                    continue;
                };
                let variable = &self.variables[&name];
                let wanted = match command {
                    "export" => variable.exported,
                    "readonly" => variable.readonly,
                    _ => {
                        (!has('x') || variable.exported)
                            && (!has('r') || variable.readonly)
                            && (!has('i') || variable.integer)
                            && (!has('a') || matches!(variable.value, Value::Array(_)))
                            && (!has('A') || matches!(variable.value, Value::Map(_)))
                    }
                };
                if !every || wanted {
                    write(1, &format!("{text}\n"));
                }
            }
            return status;
        }
        let mut status = 0;
        for item in names {
            let name = assignment(item).map_or(item.as_str(), |a| a.0);
            if !is_name(name) {
                diagnostic(&format!("{command}: {item}: not a valid name"));
                status = 1;
                continue;
            }
            // Expanded first: the value may refer to the variable being shadowed.
            let value: Option<Assigned> = match assignment(item).map(|_| self.evaluate(item)) {
                Some(Ok(value)) => Some(value),
                Some(Err(error)) => {
                    diagnostic(&error);
                    status = 1;
                    continue;
                }
                None => None,
            };
            if local
                && let Some(frame) = self.locals.last_mut()
                && !frame.iter().any(|(n, _)| n == name)
            {
                frame.push((name.to_string(), self.variables.remove(name)));
            }
            let marks = has('a') || has('A') || flags.iter().any(|f| "ilnrux".contains(f.0));
            if marks || value.is_some() {
                let map = has('A');
                let new = !self.variables.contains_key(name);
                let variable = self.variables.entry(name.to_string()).or_default();
                if map && !matches!(variable.value, Value::Map(_)) {
                    variable.value = Value::Map(Default::default());
                } else if has('a') && new {
                    variable.value = Value::Array(Default::default());
                }
                for &(flag, on) in &flags {
                    match flag {
                        'i' => variable.integer = on,
                        'n' if !on => variable.reference = false,
                        'u' => variable.upper = on.then_some(true),
                        'l' => variable.upper = on.then_some(false),
                        'x' => variable.exported = on,
                        _ => {}
                    }
                }
                if has('a') {
                    self.declare_array(name);
                }
            }
            if let Some(value) = value {
                let stored = if has('n') {
                    match value {
                        Assigned::One(None, target) => self.set(name, &target),
                        _ => Err(format!("{name}: reference variable cannot be an array")),
                    }
                } else {
                    self.store(item, value)
                };
                if let Err(error) = stored {
                    diagnostic(&error);
                    status = 1;
                }
            }
            if let Some(variable) = self.variables.get_mut(name) {
                variable.reference |= has('n');
                variable.readonly |= has('r') || command == "readonly";
            } else if command == "readonly" {
                self.variables.entry(name.to_string()).or_default().readonly = true;
            }
            if command == "export" {
                match flags.contains(&('n', true)) {
                    true => {
                        if let Some(variable) = self.variables.get_mut(name) {
                            variable.exported = false;
                            variable.reference = false;
                        }
                    }
                    false => self.export(name),
                }
            }
        }
        status
    }

    /// An option of `set -o` by name.
    fn option_slot(&mut self, name: &str) -> Option<&mut bool> {
        let options = &mut self.options;
        Some(match name {
            "allexport" => &mut options.allexport,
            "errexit" => &mut options.errexit,
            "noclobber" => &mut options.noclobber,
            "noexec" => &mut options.noexec,
            "noglob" => &mut options.noglob,
            "nounset" => &mut options.nounset,
            "pipefail" => &mut options.pipefail,
            "xtrace" => &mut options.xtrace,
            _ => return None,
        })
    }

    pub fn option(&mut self, name: &str) -> Option<bool> {
        self.option_slot(name).map(|slot| *slot)
    }

    pub fn set_options(&mut self, args: &[String]) -> i32 {
        if args.is_empty() {
            for (name, variable) in &self.variables {
                if let Value::Scalar(value) = &variable.value {
                    write(1, &format!("{name}={}\n", quoted(value)));
                }
            }
            return 0;
        }
        let mut at = 0;
        while let Some(arg) = args.get(at) {
            at += 1;
            if arg == "--" {
                self.positional = args[at..].to_vec();
                return 0;
            }
            let on = arg.starts_with('-');
            if !on && !arg.starts_with('+') {
                self.positional = args[at - 1..].to_vec();
                return 0;
            }
            for flag in arg.chars().skip(1) {
                match flag {
                    'e' => self.options.errexit = on,
                    'a' => self.options.allexport = on,
                    'f' => self.options.noglob = on,
                    'n' => self.options.noexec = on,
                    'C' => self.options.noclobber = on,
                    // What the shell always does.
                    'h' | 'B' | 'E' | 'T' | 'b' if on => {}
                    'u' => self.options.nounset = on,
                    'x' => self.options.xtrace = on,
                    'o' => {
                        let option = args.get(at).map(String::as_str);
                        at += 1;
                        let Some(option) = option else {
                            for name in [
                                "allexport",
                                "errexit",
                                "noclobber",
                                "noexec",
                                "noglob",
                                "nounset",
                                "pipefail",
                                "xtrace",
                            ] {
                                let state = match self.option(name) {
                                    Some(true) => "on",
                                    _ => "off",
                                };
                                write(1, &format!("{name:<15}\t{state}\n"));
                            }
                            return 0;
                        };
                        match self.option_slot(option) {
                            Some(slot) => *slot = on,
                            None if matches!(option, "braceexpand" | "hashall" | "errtrace")
                                && on => {}
                            None => {
                                diagnostic(&format!("set: {option}: unknown option name"));
                                return 2;
                            }
                        }
                    }
                    _ => {
                        diagnostic(&format!("set: -{flag}: unsupported option"));
                        return 2;
                    }
                }
            }
        }
        0
    }

    pub fn read(&mut self, args: &[String]) -> i32 {
        let (mut raw, mut array, mut limit) = (false, None, usize::MAX);
        let (mut silent, mut exact, mut delimiter, mut fd) = (false, false, b'\n', 0);
        let mut deadline = None;
        let mut at = 0;
        while let Some(flag) = args.get(at).filter(|a| a.starts_with('-') && a.len() > 1) {
            at += 1;
            if flag == "--" {
                break;
            }
            for (index, option) in flag.char_indices().skip(1) {
                if matches!(option, 'r' | 's' | 'e') {
                    raw |= option == 'r';
                    silent |= option == 's';
                    continue;
                }
                if !matches!(option, 'p' | 'a' | 'n' | 'N' | 'd' | 'u' | 't' | 'i') {
                    diagnostic(&format!("read: -{option}: unsupported option"));
                    return 2;
                }
                // The value is the rest of this word or the next argument.
                let mut value = &flag[index + 1..];
                if value.is_empty() {
                    value = args.get(at).map_or("", |a| a.as_str());
                    at += 1;
                }
                match option {
                    'a' => array = Some(value.to_string()),
                    'n' | 'N' => {
                        limit = value.parse().unwrap_or(1);
                        exact = option == 'N';
                    }
                    'd' => delimiter = value.bytes().next().unwrap_or(0),
                    'u' => fd = value.parse().unwrap_or(0),
                    'i' => {}
                    't' => {
                        let Ok(seconds) = value.parse::<f64>() else {
                            diagnostic(&format!("read: {value}: invalid timeout"));
                            return 2;
                        };
                        let now = crate::cmd::system::monotonic_ms();
                        deadline = Some(now + (seconds.max(0.0) * 1000.0) as u64);
                    }
                    _ if sys::is_tty(0) => {
                        write(2, value);
                    }
                    _ => {}
                }
                break;
            }
        }
        // Each byte with whether a backslash protects it from splitting.
        let mut line: Vec<(u8, bool)> = Vec::new();
        let mut escaped = false;
        let mut status = 1;
        let mut one = [0u8; 1];
        // `-s`: what is typed does not show.
        const ECHO: u32 = 8;
        let modes = if silent {
            sys::tcgetattr(fd).ok()
        } else {
            None
        };
        if let Some(modes) = &modes {
            let mut hidden = *modes;
            hidden.lflag &= !ECHO;
            let _ = sys::tcsetattr(fd, &hidden);
        }
        while line.len() < limit.min(1 << 20) {
            if let Some(deadline) = deadline {
                let left = deadline.saturating_sub(crate::cmd::system::monotonic_ms());
                let mut poll = [sys::PollFd {
                    fd: fd as i32,
                    events: sys::POLLIN,
                    revents: 0,
                }];
                match sys::ppoll(&mut poll, Some(left)) {
                    Ok(0) => {
                        status = 142;
                        break;
                    }
                    Err(sys::EINTR) if TRAPPED.load(Ordering::SeqCst) == 0 => continue,
                    _ => {}
                }
            }
            match sys::read(fd, &mut one) {
                Ok(1) => {}
                Err(sys::EINTR) if TRAPPED.load(Ordering::SeqCst) == 0 => continue,
                _ => break,
            }
            let byte = one[0];
            if escaped {
                escaped = false;
                if byte != b'\n' {
                    line.push((byte, true));
                }
            } else if byte == b'\\' && !raw {
                escaped = true;
            } else if byte == delimiter && !exact {
                status = 0;
                break;
            } else {
                line.push((byte, false));
            }
        }
        if let Some(modes) = &modes {
            let _ = sys::tcsetattr(fd, modes);
        }
        if limit != usize::MAX && line.len() >= limit {
            status = 0;
        }
        let ifs = self.get("IFS").unwrap_or_else(|| " \t\n".to_string());
        let separates = |c: &(u8, bool)| !c.1 && ifs.as_bytes().contains(&c.0);
        let blank = |c: &(u8, bool)| separates(c) && c.0.is_ascii_whitespace();
        let text = |part: &[(u8, bool)]| {
            String::from_utf8_lossy(&part.iter().map(|c| c.0).collect::<Vec<_>>()).into_owned()
        };
        let mut names: Vec<String> = args.get(at..).unwrap_or(&[]).to_vec();
        // `-N` gives the text as it came.
        if exact && let [name] = &names[..] {
            return match self.set(name, &text(&line)) {
                Ok(()) => status,
                Err(_) => 2,
            };
        }
        if names.is_empty() && array.is_none() {
            return match self.set("REPLY", &text(&line)) {
                Ok(()) => status,
                Err(_) => 2,
            };
        }
        let mut rest: &[(u8, bool)] = &line;
        while rest.first().is_some_and(blank) {
            rest = &rest[1..];
        }
        while rest.last().is_some_and(blank) {
            rest = &rest[..rest.len() - 1];
        }
        let mut fields = Vec::new();
        while !rest.is_empty() && (array.is_some() || fields.len() + 1 < names.len()) {
            let end = rest.iter().position(separates).unwrap_or(rest.len());
            fields.push(text(&rest[..end]));
            rest = &rest[end..];
            while rest.first().is_some_and(blank) {
                rest = &rest[1..];
            }
            if rest.first().is_some_and(separates) {
                rest = &rest[1..];
            }
            while rest.first().is_some_and(blank) {
                rest = &rest[1..];
            }
        }
        if let Some(name) = array.take() {
            self.set_array(&name, fields);
            return status;
        }
        fields.push(text(rest));
        fields.resize(names.len(), String::new());
        for (name, value) in names.drain(..).zip(fields) {
            if let Err(error) = self.set(&name, &value) {
                diagnostic(&error);
                return 2;
            }
        }
        status
    }

    fn trap(&mut self, args: &[String]) -> i32 {
        let args = match args {
            [dashes, tail @ ..] if dashes == "--" => tail,
            _ => args,
        };
        let (action, names) = match args {
            [] => {
                for (signal, action) in &self.traps {
                    if let Some((name, _)) = SIGNALS.iter().find(|s| s.1 == *signal) {
                        write(1, &format!("trap -- {} {name}\n", quoted(action)));
                    }
                }
                return 0;
            }
            [only] => (None, core::slice::from_ref(only)),
            [action, names @ ..] => ((action != "-").then(|| action.clone()), names),
        };
        let mut status = 0;
        for name in names {
            let upper = name.to_uppercase();
            let short = upper.strip_prefix("SIG").unwrap_or(&upper);
            let found = SIGNALS
                .iter()
                .find(|s| s.0 == short || short.parse() == Ok(s.1));
            let Some(&(_, signal)) = found else {
                diagnostic(&format!("trap: {name}: unknown signal"));
                status = 1;
                continue;
            };
            match &action {
                Some(action) => {
                    self.traps.insert(signal, action.clone());
                }
                None => {
                    self.traps.remove(&signal);
                }
            }
            if (1..ERR).contains(&signal) {
                super::install_signal(signal, action.as_deref());
            }
        }
        status
    }

    pub fn selected_job(&self, argument: Option<&str>) -> Option<usize> {
        let Some(argument) = argument else {
            return self.jobs.len().checked_sub(1);
        };
        let id = argument.trim_start_matches('%').parse::<usize>().ok()?;
        self.jobs.iter().position(|job| job.id == id)
    }

    fn wait(&mut self, args: &[String]) -> i32 {
        if args.is_empty() {
            while let Some(index) = self.jobs.iter().position(|job| !job.stopped) {
                self.wait_for(index);
                if TRAPPED.load(Ordering::SeqCst) != 0 {
                    return 130;
                }
            }
            return 0;
        }
        let mut status = 0;
        for argument in args {
            let index = if argument.starts_with('%') {
                self.selected_job(Some(argument))
            } else {
                let pid = argument.parse::<isize>().ok();
                self.jobs.iter().position(|job| Some(job.last) == pid)
            };
            status = match index {
                Some(index) => self.wait_for(index),
                None => self
                    .done
                    .iter()
                    .find(|done| argument.parse() == Ok(done.0))
                    .map_or(127, |done| done.1),
            };
        }
        status
    }
}
