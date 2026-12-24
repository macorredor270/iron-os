//! Commands the shell runs itself.

use super::expand::number;
use super::parser::{assignment, is_name};
use super::{Flow, Shell, TRAPPED, Value, diagnostic, write};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use iron_rt::sys;

pub const BUILTINS: [&str; 35] = [
    ".", ":", "[", "alias", "bg", "break", "cd", "command", "continue", "declare", "echo", "eval",
    "exec", "exit", "export", "false", "fg", "help", "jobs", "local", "printf", "pwd", "read",
    "return", "set", "shift", "source", "test", "trap", "true", "type", "typeset", "unalias",
    "unset", "wait",
];

pub fn is_builtin(name: &str) -> bool {
    BUILTINS.contains(&name)
}

const SIGNALS: [(&str, usize); 8] = [
    ("EXIT", 0),
    ("HUP", 1),
    ("INT", 2),
    ("QUIT", 3),
    ("USR1", 10),
    ("USR2", 12),
    ("PIPE", 13),
    ("TERM", 15),
];

/// Decodes backslash escapes; false when `\c` asks to stop printing.
fn unescape(text: &str, out: &mut Vec<u8>) -> bool {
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
fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn pad(out: &mut Vec<u8>, text: &str, width: usize, left: bool, zero: bool) {
    let fill = width.saturating_sub(text.chars().count());
    let sign = usize::from(!left && zero && text.starts_with('-'));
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
            if !unescape(&literal, out) {
                return ok;
            }
            literal.clear();
            let mut argument = || {
                let value = args.get(next).cloned().unwrap_or_default();
                next += 1;
                value
            };
            let (mut left, mut zero) = (false, false);
            while let Some(&flag @ ('-' | '0' | '+' | ' ' | '#')) = chars.peek() {
                left |= flag == '-';
                zero |= flag == '0';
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
            let value = argument();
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
            let text = match conversion {
                'd' | 'i' => integer().to_string(),
                'u' => (integer() as u64).to_string(),
                'x' => format!("{:x}", integer()),
                'X' => format!("{:X}", integer()),
                'o' => format!("{:o}", integer()),
                'c' => value.chars().take(1).collect(),
                's' => value.chars().take(precision).collect(),
                'q' => quoted(&value),
                'b' => {
                    if !unescape(&value, out) {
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
        if !unescape(&literal, out) || next >= args.len() || next == before {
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
        _ => false,
    }
}

const BINARY: [&str; 13] = [
    "=", "==", "!=", "<", ">", "-eq", "-ne", "-lt", "-le", "-gt", "-ge", "-nt", "-ot",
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
            value |= self.and()?;
        }
        Ok(value)
    }

    fn and(&mut self) -> Result<bool, String> {
        let mut value = self.primary()?;
        while self.is(self.and) {
            self.at += 1;
            value &= self.primary()?;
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
            return compare(left, &op.text, right);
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
                op => file_test(op, value),
            }
        } else {
            self.at += 1;
            !left.text.is_empty()
        };
        self.depth -= 1;
        Ok(value)
    }
}

fn compare(left: &Operand, op: &str, right: &Operand) -> Result<bool, String> {
    let (a, b) = (left.text.as_str(), right.text.as_str());
    let same = || match &right.pattern {
        Some(pattern) => super::expand::matches(pattern, a),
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
        _ => modified(a) < modified(b),
    })
}

fn evaluate(operands: &[Operand], and: &str, or: &str) -> Result<bool, String> {
    if operands.is_empty() {
        return Ok(false);
    }
    let mut test = Test {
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
            let (text, pattern) = if bare {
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
        evaluate(&operands, "&&", "||")
    }

    pub fn builtin(&mut self, args: &[String], declarations: &[String]) {
        let name = args[0].as_str();
        let rest = &args[1..];
        let first = rest.first().map(String::as_str);
        let mut status = 0;
        match name {
            ":" | "true" => {}
            "false" => status = 1,
            "cd" => status = self.change_directory(first),
            "pwd" => write(1, &format!("{}\n", super::cwd())),
            "exit" => {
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
                    newline &= unescape(&joined, &mut out);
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
                status = match evaluate(&operands, "-a", "-o") {
                    Ok(truth) => i32::from(!truth),
                    Err(error) => {
                        diagnostic(&error);
                        2
                    }
                };
            }
            "export" | "local" | "declare" | "typeset" => {
                status = self.declare(name, rest, declarations);
            }
            "unset" => {
                let functions = first == Some("-f");
                for target in rest.iter().filter(|a| !a.starts_with('-')) {
                    if functions {
                        self.functions.remove(target);
                    } else if let Some((array, index)) =
                        target.strip_suffix(']').and_then(|t| t.split_once('['))
                    {
                        if let Ok(index) = self.arithmetic(index)
                            && let Some(variable) = self.variables.get_mut(array)
                            && let Value::Array(elements) = &mut variable.value
                        {
                            elements.remove(&index);
                        }
                    } else if self.variables.remove(target).is_none() {
                        self.functions.remove(target);
                    }
                }
            }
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
                    "Builtins: {}\nbash-style syntax: functions, $(...), ${{v...}}, $((...)), [[ ]], (( )), arrays, here-documents, globs and braces.\nLine editor: arrows, Tab, Ctrl-A/E/K/U/W/Y/L/R, Right accepts a suggestion.\nCtrl-C interrupts and Ctrl-Z suspends the foreground process group; use fg/bg to resume jobs.\n",
                    BUILTINS.join(" ")
                ),
            ),
            _ => status = 127,
        }
        self.status = status;
    }

    /// `type` and `command -v`.
    fn describe(&mut self, names: &[String], brief: bool) -> i32 {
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

    fn change_directory(&mut self, to: Option<&str>) -> i32 {
        let destination = match to {
            None => self.get("HOME").unwrap_or_else(|| "/".to_string()),
            Some("-") => {
                let old = self.get("OLDPWD").unwrap_or_else(super::cwd);
                write(1, &format!("{old}\n"));
                old
            }
            Some(path) => path.to_string(),
        };
        let old = super::cwd();
        if let Err(error) = sys::chdir(&destination) {
            diagnostic(&format!("cd: {destination}: {}", sys::strerror(error)));
            return 1;
        }
        let _ = self.set("OLDPWD", &old);
        let _ = self.set("PWD", &super::cwd());
        0
    }

    fn declare(&mut self, command: &str, args: &[String], declarations: &[String]) -> i32 {
        let array = args.iter().any(|a| a == "-a");
        if args.iter().any(|a| a == "-A") {
            diagnostic("declare: associative arrays are not supported");
            return 2;
        }
        let local = command != "export" && !self.locals.is_empty();
        if command == "local" && !local {
            diagnostic("local: only inside a function");
            return 1;
        }
        let names = args
            .iter()
            .filter(|a| !a.starts_with('-'))
            .chain(declarations);
        let mut status = 0;
        let mut any = false;
        for item in names {
            any = true;
            let name = assignment(item).map_or(item.as_str(), |a| a.0);
            if !is_name(name) {
                diagnostic(&format!("{command}: {item}: not a valid name"));
                status = 1;
                continue;
            }
            // The value may refer to the variable being shadowed.
            let old = self.variables.get(name).cloned();
            if assignment(item).is_some()
                && let Err(error) = self.assign(item)
            {
                diagnostic(&error);
                status = 1;
            }
            if local
                && let Some(frame) = self.locals.last_mut()
                && !frame.iter().any(|(n, _)| n == name)
            {
                frame.push((name.to_string(), old));
                if assignment(item).is_none() {
                    self.variables.remove(name);
                }
            }
            if array && assignment(item).is_none() {
                self.declare_array(name);
            }
            if command == "export" {
                self.export(name);
            }
        }
        if !any && command == "export" {
            for entry in self.environment() {
                write(1, &format!("export {entry}\n"));
            }
        }
        status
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
                    'u' => self.options.nounset = on,
                    'x' => self.options.xtrace = on,
                    'o' => {
                        let option = args.get(at).map(String::as_str);
                        at += 1;
                        match option {
                            Some("pipefail") => self.options.pipefail = on,
                            Some("errexit") => self.options.errexit = on,
                            Some("nounset") => self.options.nounset = on,
                            Some("xtrace") => self.options.xtrace = on,
                            _ => {
                                diagnostic("set: unknown option name");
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

    fn read(&mut self, args: &[String]) -> i32 {
        let (mut raw, mut array, mut limit) = (false, None, usize::MAX);
        let mut at = 0;
        while let Some(flag) = args.get(at).filter(|a| a.starts_with('-') && a.len() > 1) {
            at += 1;
            if flag == "--" {
                break;
            }
            for (index, option) in flag.char_indices().skip(1) {
                if option == 'r' {
                    raw = true;
                    continue;
                }
                if !matches!(option, 'p' | 'a' | 'n') {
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
                    'n' => limit = value.parse().unwrap_or(1),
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
        while line.len() < limit.min(1 << 20) {
            match sys::read(0, &mut one) {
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
            } else if byte == b'\n' {
                status = 0;
                break;
            } else {
                line.push((byte, false));
            }
        }
        if limit != usize::MAX && !line.is_empty() {
            status = 0;
        }
        let ifs = self.get("IFS").unwrap_or_else(|| " \t\n".to_string());
        let separates = |c: &(u8, bool)| !c.1 && ifs.as_bytes().contains(&c.0);
        let blank = |c: &(u8, bool)| separates(c) && c.0.is_ascii_whitespace();
        let text = |part: &[(u8, bool)]| {
            String::from_utf8_lossy(&part.iter().map(|c| c.0).collect::<Vec<_>>()).into_owned()
        };
        let mut names: Vec<String> = args.get(at..).unwrap_or(&[]).to_vec();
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
            if signal != 0 {
                super::install_signal(signal, action.as_deref());
            }
        }
        status
    }

    fn selected_job(&self, argument: Option<&str>) -> Option<usize> {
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
