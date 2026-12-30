//! Builtins that need more than a few lines: options, lists, jobs and time.

use super::expand::number;
use super::parser::is_name;
use super::run::exit_status;
use super::{Key, SHOPT, SHOPT_NAMES, Shell, Value, Variable, diagnostic, write};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use iron_rt::sys;

/// Text between double quotes that reads back as itself.
fn double_quoted(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        if matches!(ch, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn flags_of(variable: &Variable) -> String {
    let flags = [
        (matches!(variable.value, Value::Array(_)), 'a'),
        (matches!(variable.value, Value::Map(_)), 'A'),
        (variable.integer, 'i'),
        (variable.reference, 'n'),
        (variable.readonly, 'r'),
        (variable.exported, 'x'),
        (variable.upper == Some(false), 'l'),
        (variable.upper == Some(true), 'u'),
    ];
    flags.iter().filter(|f| f.0).map(|f| f.1).collect()
}

impl Shell {
    /// `declare -p`: a command that would make the variable again.
    pub fn declaration(&self, name: &str) -> Option<String> {
        let variable = self.variables.get(name)?;
        let flags = flags_of(variable);
        let flags = if flags.is_empty() { "-" } else { &flags };
        let value = match &variable.value {
            Value::Scalar(value) => double_quoted(value),
            Value::Array(elements) => {
                let items: Vec<String> = elements
                    .iter()
                    .map(|(k, v)| format!("[{k}]={}", double_quoted(v)))
                    .collect();
                format!("({})", items.join(" "))
            }
            Value::Map(elements) => {
                let items: String = elements
                    .iter()
                    .map(|(k, v)| {
                        let plain = k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
                        let key = if plain { k.clone() } else { double_quoted(k) };
                        format!("[{key}]={} ", double_quoted(v))
                    })
                    .collect();
                format!("({items})")
            }
        };
        Some(format!("declare -{flags} {name}={value}"))
    }

    /// `getopts letters name [arguments]`: one option per call.
    pub fn getopts(&mut self, args: &[String]) -> i32 {
        let [letters, name, given @ ..] = args else {
            diagnostic("getopts: usage: getopts letters name [argument...]");
            return 2;
        };
        let words = if given.is_empty() {
            self.positional.clone()
        } else {
            given.to_vec()
        };
        let mut index = self
            .get("OPTIND")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1)
            .max(1);
        if index != self.option_index {
            self.option_at = 0;
        }
        let (quiet, letters) = match letters.strip_prefix(':') {
            Some(rest) => (true, rest),
            None => (false, letters.as_str()),
        };
        let mut argument = None;
        let mut status = 0;
        let mut found = '?';
        let word: Vec<char> = words
            .get(index - 1)
            .map_or(Vec::new(), |w| w.chars().collect());
        if self.option_at == 0 && (word.len() < 2 || word[0] != '-') {
            status = 1;
        } else if self.option_at == 0 && word == ['-', '-'] {
            index += 1;
            status = 1;
        } else {
            self.option_at = self.option_at.max(1);
            let letter = word.get(self.option_at).copied().unwrap_or('?');
            self.option_at += 1;
            let place = letters.find(letter).filter(|_| letter != ':');
            let takes = place.is_some_and(|p| letters[p + letter.len_utf8()..].starts_with(':'));
            let ends = self.option_at >= word.len();
            if place.is_none() {
                if quiet {
                    argument = Some(letter.to_string());
                } else {
                    diagnostic(&format!("illegal option -- {letter}"));
                }
            } else {
                found = letter;
            }
            if takes {
                if !ends {
                    argument = Some(word[self.option_at..].iter().collect());
                } else if let Some(next) = words.get(index) {
                    argument = Some(next.clone());
                    index += 1;
                } else {
                    // The argument is missing.
                    found = if quiet { ':' } else { '?' };
                    if quiet {
                        argument = Some(letter.to_string());
                    } else {
                        diagnostic(&format!("option requires an argument -- {letter}"));
                    }
                }
            }
            if takes || ends {
                index += 1;
                self.option_at = 0;
            }
        }
        self.option_index = index;
        let _ = self.set("OPTIND", &index.to_string());
        match argument {
            Some(value) => {
                let _ = self.set("OPTARG", &value);
            }
            None => {
                self.variables.remove("OPTARG");
            }
        }
        if let Err(error) = self.set(name, &found.to_string()) {
            diagnostic(&error);
            return 2;
        }
        status
    }

    /// `mapfile` / `readarray`: the lines of standard input into an array.
    pub fn mapfile(&mut self, args: &[String]) -> i32 {
        let (mut trim, mut delimiter, mut most, mut skip) = (false, b'\n', usize::MAX, 0usize);
        let (mut origin, mut fd) = (None, 0usize);
        let mut at = 0;
        while let Some(flag) = args.get(at).filter(|a| a.len() > 1 && a.starts_with('-')) {
            at += 1;
            if flag == "--" {
                break;
            }
            for (i, option) in flag.char_indices().skip(1) {
                if option == 't' {
                    trim = true;
                    continue;
                }
                let mut value = &flag[i + 1..];
                if value.is_empty() {
                    value = args.get(at).map_or("", String::as_str);
                    at += 1;
                }
                let count = value.parse::<usize>();
                match (option, count) {
                    ('d', _) => delimiter = value.bytes().next().unwrap_or(0),
                    ('n', Ok(n)) => most = if n == 0 { usize::MAX } else { n },
                    ('s', Ok(n)) => skip = n,
                    ('O', Ok(n)) => origin = Some(n as i64),
                    ('u', Ok(n)) => fd = n,
                    _ => {
                        diagnostic(&format!("mapfile: -{option}: bad option or value"));
                        return 2;
                    }
                }
                break;
            }
        }
        let name = args.get(at).map_or("MAPFILE", String::as_str).to_string();
        let mut lines = Vec::new();
        let mut line: Vec<u8> = Vec::new();
        // With a limit the rest of the input must stay unread for the next command.
        let mut chunk = alloc::vec![0u8; if most == usize::MAX { 4096 } else { 1 }];
        'input: while lines.len() < most.saturating_add(skip) {
            let count = match sys::read(fd, &mut chunk) {
                Ok(0) => break,
                Ok(count) => count,
                Err(sys::EINTR) => continue,
                Err(error) => {
                    diagnostic(&format!("mapfile: {}", sys::strerror(error)));
                    return 1;
                }
            };
            for &byte in &chunk[..count] {
                if byte != delimiter || !trim {
                    line.push(byte);
                }
                if byte == delimiter {
                    lines.push(String::from_utf8_lossy(&line).into_owned());
                    line.clear();
                    if lines.len() >= 1 << 20 {
                        break 'input;
                    }
                }
            }
        }
        if !line.is_empty() {
            lines.push(String::from_utf8_lossy(&line).into_owned());
        }
        let lines: Vec<String> = lines.into_iter().skip(skip).take(most).collect();
        match origin {
            None => self.set_array(&name, lines),
            Some(first) => {
                for (i, line) in (first..).zip(lines) {
                    if let Err(error) = self.set_element(&name, Key::Index(i), &line, false) {
                        diagnostic(&error);
                        return 1;
                    }
                }
            }
        }
        0
    }

    /// `pushd`, `popd` and `dirs`.
    pub fn directories(&mut self, command: &str, args: &[String]) -> i32 {
        let argument = args.iter().find(|a| *a != "-n").map(String::as_str);
        let old = super::cwd();
        match (command, argument) {
            ("pushd", None) => {
                let Some(top) = self.directories.pop() else {
                    diagnostic("pushd: no other directory");
                    return 1;
                };
                if self.change_directory(&[top.clone()]) != 0 {
                    self.directories.push(top);
                    return 1;
                }
                self.directories.push(old);
            }
            ("pushd", Some(path)) => {
                if self.change_directory(&[path.to_string()]) != 0 {
                    return 1;
                }
                self.directories.push(old);
            }
            ("popd", _) => {
                let Some(top) = self.directories.pop() else {
                    diagnostic("popd: directory stack empty");
                    return 1;
                };
                if self.change_directory(&[top]) != 0 {
                    return 1;
                }
            }
            (_, Some("-c")) => {
                self.directories.clear();
                return 0;
            }
            _ => {}
        }
        let home = self.get("HOME").unwrap_or_default();
        let mut stack = alloc::vec![super::cwd()];
        stack.extend(self.directories.iter().rev().cloned());
        let long = argument == Some("-l");
        for path in &mut stack {
            if !long
                && home.len() > 1
                && let Some(rest) = path.strip_prefix(&home)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                *path = format!("~{rest}");
            }
        }
        let lines = matches!(argument, Some("-p" | "-v"));
        write(1, &stack.join(if lines { "\n" } else { " " }));
        write(1, "\n");
        0
    }

    pub fn shopt(&mut self, args: &[String]) -> i32 {
        let mut action = None;
        let mut quiet = false;
        let mut names = Vec::new();
        for arg in args {
            match arg.as_str() {
                "-s" => action = Some(true),
                "-u" => action = Some(false),
                "-q" => quiet = true,
                "-p" => {}
                name => names.push(name),
            }
        }
        let mut status = 0;
        if names.is_empty() {
            names = SHOPT_NAMES
                .iter()
                .enumerate()
                .filter(|(i, _)| action.is_none_or(|a| SHOPT[*i].load(Ordering::Relaxed) == a))
                .map(|(_, name)| *name)
                .collect();
            action = None;
        }
        for name in names {
            let Some(index) = SHOPT_NAMES.iter().position(|n| *n == name) else {
                diagnostic(&format!("shopt: {name}: invalid shell option name"));
                status = 1;
                continue;
            };
            match action {
                Some(on) => SHOPT[index].store(on, Ordering::Relaxed),
                None => {
                    let on = SHOPT[index].load(Ordering::Relaxed);
                    if !quiet {
                        write(
                            1,
                            &format!("{name:<15}\t{}\n", if on { "on" } else { "off" }),
                        );
                    }
                    status |= i32::from(!on && args.iter().any(|a| a == name));
                }
            }
        }
        status
    }

    /// `kill [-signal] pid|%job...`
    pub fn kill(&mut self, args: &[String]) -> i32 {
        const NAMES: [&str; 32] = [
            "EXIT", "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "BUS", "FPE", "KILL", "USR1",
            "SEGV", "USR2", "PIPE", "ALRM", "TERM", "STKFLT", "CHLD", "CONT", "STOP", "TSTP",
            "TTIN", "TTOU", "URG", "XCPU", "XFSZ", "VTALRM", "PROF", "WINCH", "IO", "PWR", "SYS",
        ];
        let parse = |text: &str| {
            let upper = text.to_uppercase();
            let short = upper.strip_prefix("SIG").unwrap_or(&upper);
            short
                .parse::<usize>()
                .ok()
                .filter(|n| *n <= 64)
                .or_else(|| NAMES.iter().position(|n| *n == short))
        };
        let mut signal = 15;
        let mut targets = args;
        match args {
            [flag] if flag == "-l" || flag == "-L" => {
                write(1, &format!("{}\n", NAMES[1..].join(" ")));
                return 0;
            }
            [flag, rest @ ..] if flag == "-l" => {
                for word in rest {
                    let answer = match word.parse::<usize>() {
                        Ok(n) => NAMES.get(if n > 128 { n - 128 } else { n }).copied(),
                        Err(_) => None,
                    };
                    match (answer, parse(word)) {
                        (Some(name), _) => write(1, &format!("{name}\n")),
                        (None, Some(n)) => write(1, &format!("{n}\n")),
                        _ => return 1,
                    }
                }
                return 0;
            }
            [flag, rest @ ..] if flag.starts_with('-') && flag.len() > 1 && flag != "--" => {
                let (name, rest) = match (flag.as_str(), rest) {
                    ("-s" | "-n", [name, rest @ ..]) => (name.as_str(), rest),
                    _ => (&flag[1..], rest),
                };
                let Some(number) = parse(name) else {
                    diagnostic(&format!("kill: {name}: invalid signal"));
                    return 1;
                };
                (signal, targets) = (number, rest);
            }
            _ => {}
        }
        if targets.first().is_some_and(|t| t == "--") {
            targets = &targets[1..];
        }
        if targets.is_empty() {
            diagnostic("kill: usage: kill [-signal] pid | %job ...");
            return 2;
        }
        let mut status = 0;
        for target in targets {
            let pids: Vec<isize> = if target.starts_with('%') {
                match self.selected_job(Some(target)) {
                    Some(index) if self.jobs[index].pgid != 0 => {
                        alloc::vec![-(self.jobs[index].pgid as isize)]
                    }
                    Some(index) => self.jobs[index].pids.clone(),
                    None => Vec::new(),
                }
            } else {
                target.parse().ok().into_iter().collect()
            };
            if pids.is_empty() {
                diagnostic(&format!("kill: {target}: no such process or job"));
                status = 1;
            }
            for pid in pids {
                if let Err(error) = sys::kill(pid, signal) {
                    diagnostic(&format!("kill: ({pid}) - {}", sys::strerror(error)));
                    status = 1;
                }
            }
        }
        status
    }

    /// Names of variables that start with `prefix`.
    pub fn names_from(&self, prefix: &str) -> Vec<String> {
        self.variables
            .keys()
            .filter(|n| n.starts_with(prefix))
            .cloned()
            .collect()
    }

    pub fn unset(&mut self, args: &[String]) -> i32 {
        let has = |flag: &str| {
            args.iter()
                .take_while(|a| a.starts_with('-'))
                .any(|a| a == flag)
        };
        let (functions, variables, reference) = (has("-f"), has("-v"), has("-n"));
        let mut status = 0;
        for target in args.iter().skip_while(|a| a.starts_with('-')) {
            if functions {
                self.functions.remove(target);
                continue;
            }
            let (name, subscript) = match target.strip_suffix(']').and_then(|t| t.split_once('[')) {
                Some((name, subscript)) => (name, Some(subscript)),
                None => (target.as_str(), None),
            };
            let name = if reference {
                name.to_string()
            } else {
                self.target(name).to_string()
            };
            if self.variables.get(&name).is_some_and(|v| v.readonly) {
                diagnostic(&format!("unset: {name}: cannot unset: readonly variable"));
                status = 1;
                continue;
            }
            match subscript {
                Some("@" | "*") => {
                    self.variables.remove(&name);
                }
                Some(subscript) => {
                    let key = self.key(&name, subscript);
                    match (key, self.variables.get_mut(&name).map(|v| &mut v.value)) {
                        (Ok(Key::Index(i)), Some(Value::Array(elements))) => {
                            let last = elements.keys().next_back().map_or(0, |l| l + 1);
                            elements.remove(&if i < 0 { last + i } else { i });
                        }
                        (Ok(Key::Name(k)), Some(Value::Map(elements))) => {
                            elements.remove(&k);
                        }
                        _ => {}
                    }
                }
                None => {
                    if self.variables.remove(&name).is_none() && !variables {
                        self.functions.remove(&name);
                    }
                }
            }
        }
        status
    }

    /// User and system milliseconds used by this shell and its finished children.
    fn cpu_times(&self) -> (u64, u64) {
        let (mut user, mut system) = (0, 0);
        for who in [0, -1] {
            let mut usage = [0usize; 18];
            if sys::getrusage(who, &mut usage) >= 0 {
                user += usage[0] as u64 * 1000 + usage[1] as u64 / 1000;
                system += usage[2] as u64 * 1000 + usage[3] as u64 / 1000;
            }
        }
        (user, system)
    }

    /// `time command`.
    pub fn timed(&mut self, node: &super::Node, posix: bool) {
        let start = crate::cmd::system::monotonic_ms();
        let before = self.cpu_times();
        self.run(node);
        let real = crate::cmd::system::monotonic_ms().saturating_sub(start);
        let after = self.cpu_times();
        let mut out = String::new();
        for (name, ms) in [
            ("real", real),
            ("user", after.0.saturating_sub(before.0)),
            ("sys", after.1.saturating_sub(before.1)),
        ] {
            if posix {
                out.push_str(&format!("{name} {}.{:02}\n", ms / 1000, ms % 1000 / 10));
            } else {
                out.push_str(&format!(
                    "\n{name}\t{}m{}.{:03}s",
                    ms / 60_000,
                    ms / 1000 % 60,
                    ms % 1000
                ));
            }
        }
        write(2, &out);
        if !posix {
            write(2, "\n");
        }
    }

    pub fn times(&self) {
        let (user, system) = self.cpu_times();
        for _ in 0..2 {
            let show = |ms: u64| format!("{}m{}.{:03}s", ms / 60_000, ms / 1000 % 60, ms % 1000);
            write(1, &format!("{} {}\n", show(user), show(system)));
        }
    }

    /// Runs `source` with one end of a pipe; returns the path of the other end.
    pub fn process_substitution(&mut self, source: &str, reads: bool) -> Result<String, String> {
        let failed = |e: i64| sys::strerror(e).to_string();
        let (read, write_end) = sys::pipe2(0).map_err(failed)?;
        let (ours, theirs) = if reads {
            (read, write_end)
        } else {
            (write_end, read)
        };
        match sys::fork().map_err(failed)? {
            0 => {
                // A grandchild does the work, so nobody has to wait for it.
                if matches!(sys::fork(), Ok(0)) {
                    let _ = sys::close(ours);
                    let _ = sys::dup2(theirs, usize::from(reads));
                    let _ = sys::close(theirs);
                    for fd in core::mem::take(&mut self.extras) {
                        let _ = sys::close(fd);
                    }
                    self.enter_child();
                    self.source(source);
                    self.exit(self.status);
                }
                sys::exit_group(0);
            }
            pid => {
                let _ = sys::waitpid(pid, 0);
            }
        }
        let _ = sys::close(theirs);
        // Out of the way of the numbers that scripts use.
        let high = sys::fcntl(ours, 0, 60).map_err(failed)?;
        let _ = sys::close(ours);
        self.extras.push(high);
        Ok(format!("/dev/fd/{high}"))
    }

    pub fn close_extras(&mut self, keep: usize) {
        while self.extras.len() > keep {
            if let Some(fd) = self.extras.pop() {
                let _ = sys::close(fd);
            }
        }
    }

    /// The menu of `select`, on standard error.
    pub fn menu(values: &[String]) {
        let width = values.len().to_string().len();
        for (i, value) in values.iter().enumerate() {
            write(2, &format!("{:>width$}) {value}\n", i + 1));
        }
    }

    /// Variables that the shell computes when they are read.
    pub fn dynamic(&self, name: &str) -> Option<String> {
        let now = || sys::clock_gettime(0).map_or((0, 0), |t| (t.sec as i64, t.nsec as i64));
        Some(match name {
            "RANDOM" => (super::random() & 0x7fff).to_string(),
            "SRANDOM" => super::random().to_string(),
            "SECONDS" => {
                let ms = crate::cmd::system::monotonic_ms() as i64 - self.started;
                (ms / 1000).to_string()
            }
            "EPOCHSECONDS" => now().0.to_string(),
            "EPOCHREALTIME" => format!("{}.{:06}", now().0, now().1 / 1000),
            "PPID" => sys::getppid().to_string(),
            "BASHPID" => sys::getpid().to_string(),
            "UID" => sys::getuid().to_string(),
            "EUID" => sys::geteuid().to_string(),
            "OSTYPE" => String::from("linux-gnu"),
            "BASH_VERSION" => String::from("5.2.0(1)-iron"),
            "HOSTNAME" => match sys::uname() {
                Ok(name) => sys::UtsName::field_str(&name.nodename).to_string(),
                Err(_) => return None,
            },
            "FUNCNAME" => self.calls.last()?.clone(),
            "PIPESTATUS" => self.pipe.first().unwrap_or(&0).to_string(),
            "DIRSTACK" => super::cwd(),
            _ => return None,
        })
    }

    /// The same for arrays.
    pub fn dynamic_list(&self, name: &str) -> Option<Vec<String>> {
        match name {
            "PIPESTATUS" => Some(self.pipe.iter().map(i32::to_string).collect()),
            "FUNCNAME" => Some(self.calls.iter().rev().cloned().collect()),
            "DIRSTACK" => {
                let mut stack = alloc::vec![super::cwd()];
                stack.extend(self.directories.iter().rev().cloned());
                Some(stack)
            }
            _ => None,
        }
    }

    /// Waits for `pid` and gives its exit status.
    pub fn child_status(pid: isize) -> i32 {
        loop {
            match sys::waitpid(pid, 0) {
                Ok((_, status)) => return exit_status(status),
                Err(sys::EINTR) => {}
                Err(_) => return 1,
            }
        }
    }

    pub fn let_(&mut self, args: &[String]) -> i32 {
        let mut last = 0;
        for arg in args {
            match self.arithmetic(arg) {
                Ok(value) => last = value,
                Err(error) => {
                    diagnostic(&format!("let: {error}"));
                    return 1;
                }
            }
        }
        i32::from(last == 0)
    }
}

/// `%q`: backslashes where the shell needs them.
pub fn escaped(value: &str) -> String {
    if value.is_empty() {
        return String::from("''");
    }
    if value.chars().any(char::is_control) {
        let mut out = String::from("$'");
        for ch in value.chars() {
            match ch {
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                '\x1b' => out.push_str("\\E"),
                '\'' | '\\' => {
                    out.push('\\');
                    out.push(ch);
                }
                c if c.is_control() => out.push_str(&format!("\\{:03o}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('\'');
        return out;
    }
    let mut out = String::new();
    for (i, ch) in value.chars().enumerate() {
        if " '\"\\|&;()<>!{}*[]?^$`,".contains(ch) || (i == 0 && matches!(ch, '#' | '~')) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// The `%e`, `%f` and `%g` conversions of `printf`.
pub fn float(value: &str, conversion: char, precision: usize, alternate: bool) -> Option<String> {
    let value = value.trim();
    let n: f64 = match number(value) {
        Some(n) => n as f64,
        None => value.parse().ok()?,
    };
    if !n.is_finite() {
        return Some(format!("{n}").to_lowercase());
    }
    let precision = if precision == usize::MAX {
        6
    } else {
        precision
    };
    let text = match conversion.to_ascii_lowercase() {
        'f' => format!("{n:.precision$}"),
        'e' => {
            let text = format!("{n:.precision$e}");
            let (mantissa, exponent) = text.split_once('e')?;
            let exponent: i32 = exponent.parse().ok()?;
            let sign = if exponent < 0 { '-' } else { '+' };
            format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs())
        }
        _ => crate::cmd::awk::general(n, precision),
    };
    let dot = if alternate && !text.contains('.') {
        "."
    } else {
        ""
    };
    let text = text + dot;
    Some(if conversion.is_ascii_uppercase() {
        text.to_uppercase()
    } else {
        text
    })
}

/// `name[subscript]`, or a plain name.
pub fn split_reference(text: &str) -> Option<(&str, Option<&str>)> {
    match text.strip_suffix(']').and_then(|t| t.split_once('[')) {
        Some((name, subscript)) => is_name(name).then_some((name, Some(subscript))),
        None => {
            let special = text.len() == 1 && "@*#?$!-".contains(text);
            let position = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
            (is_name(text) || special || position).then_some((text, None))
        }
    }
}
