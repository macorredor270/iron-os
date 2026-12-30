//! The IRON OS shell (`/bin/sh`): POSIX syntax with the usual bash additions.

mod builtins;
mod editor;
mod expand;
mod extra;
mod parser;
mod run;
#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod tests;

use crate::cmd::{fetch, live, system};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use iron_rt::sys;
use parser::{INCOMPLETE, Node, assignment};

/// Signals received and not yet handled, one bit per signal number.
static TRAPPED: AtomicUsize = AtomicUsize::new(0);

/// Backslash escapes as in `$'...'`, for the tools that share them.
pub fn unescape(text: &str, out: &mut Vec<u8>) {
    builtins::unescape(text, out, true);
}

const MAX_SCRIPT_BYTES: usize = 1 << 20;
/// Commands slower than this show their time in the prompt.
const SLOW_MS: u64 = 2000;

extern "C" fn on_signal(signal: usize) {
    TRAPPED.fetch_or(1 << signal, Ordering::SeqCst);
}

/// `trap` actions: a handler, ignore (empty), or back to the default.
fn install_signal(signal: usize, action: Option<&str>) {
    let handler = match action {
        Some("") => 1,
        Some(_) => on_signal as *const () as usize,
        None if signal == 2 => on_signal as *const () as usize,
        None => 0,
    };
    let _ = sys::sigaction(signal, handler, 0);
}

/// Options of `shopt`, in the order of `SHOPT`.
const SHOPT_NAMES: [&str; 8] = [
    "dotglob",
    "extglob",
    "failglob",
    "globstar",
    "nocaseglob",
    "nocasematch",
    "nullglob",
    "lastpipe",
];
static SHOPT: [AtomicBool; 8] = [
    AtomicBool::new(false),
    // Extended patterns are always understood.
    AtomicBool::new(true),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];
const DOTGLOB: usize = 0;
const FAILGLOB: usize = 2;
const GLOBSTAR: usize = 3;
const NOCASEGLOB: usize = 4;
const NOCASEMATCH: usize = 5;
const NULLGLOB: usize = 6;

fn shopt(index: usize) -> bool {
    SHOPT[index].load(Ordering::Relaxed)
}

static SEED: AtomicU32 = AtomicU32::new(0);

/// `$RANDOM`: xorshift, seeded from the clock and the process.
fn random() -> u32 {
    let mut x = SEED.load(Ordering::Relaxed);
    if x == 0 {
        let nanoseconds = sys::clock_gettime(1).map_or(1, |t| t.nsec as u32);
        x = (nanoseconds ^ (sys::getpid() as u32).wrapping_mul(0x9e37_79b9)) | 1;
    }
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    SEED.store(x, Ordering::Relaxed);
    x >> 1
}

#[derive(Clone)]
enum Value {
    Scalar(String),
    Array(BTreeMap<i64, String>),
    /// `declare -A`.
    Map(BTreeMap<String, String>),
}

impl Default for Value {
    fn default() -> Value {
        Value::Scalar(String::new())
    }
}

/// The subscript of an array element.
#[derive(Clone)]
enum Key {
    Index(i64),
    Name(String),
}

#[derive(Clone, Default)]
struct Variable {
    value: Value,
    exported: bool,
    readonly: bool,
    /// `declare -i`: values are arithmetic.
    integer: bool,
    /// `declare -n`: the value is the name of another variable.
    reference: bool,
    /// `declare -u` and `declare -l`.
    upper: Option<bool>,
}

/// An assignment whose words have been expanded.
enum Assigned {
    One(Option<String>, String),
    /// The elements of `(...)` with the subscripts that were given.
    List(Vec<(Option<String>, String)>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Flow {
    Break(usize),
    Continue(usize),
    Return,
    /// An error that ends the current command (and a script).
    Abort,
    Exit,
}

#[derive(Default)]
struct Options {
    errexit: bool,
    nounset: bool,
    xtrace: bool,
    pipefail: bool,
    noglob: bool,
    noclobber: bool,
    allexport: bool,
    noexec: bool,
}

struct Job {
    id: usize,
    pgid: usize,
    pids: Vec<isize>,
    /// The last process of the pipeline, whose status is the job's.
    last: isize,
    command: String,
    stopped: bool,
    status: i32,
    /// Status of the last process that failed, for `pipefail`.
    failure: i32,
    /// Every process and its status, for `PIPESTATUS`.
    order: Vec<(isize, i32)>,
    terminal_modes: Option<sys::Termios>,
}

#[derive(Default)]
struct Shell {
    variables: BTreeMap<String, Variable>,
    functions: BTreeMap<String, Rc<Node>>,
    aliases: BTreeMap<String, String>,
    traps: BTreeMap<usize, String>,
    locals: Vec<Vec<(String, Option<Variable>)>>,
    positional: Vec<String>,
    name: String,
    status: i32,
    substituted: Option<i32>,
    last_background: usize,
    options: Options,
    flow: Option<Flow>,
    /// Non-zero where a failure must not trigger `set -e`.
    guard: usize,
    loops: usize,
    depth: usize,
    jobs: Vec<Job>,
    done: Vec<(isize, i32)>,
    pgid: usize,
    /// `$$`; subshells keep the value of the shell that forked them.
    pid: usize,
    modes: Option<sys::Termios>,
    job_control: bool,
    interactive: bool,
    /// The next simple command may replace this process.
    exec_here: bool,
    background: bool,
    /// Descriptors of `<(...)` that the running command uses.
    extras: Vec<usize>,
    /// The stack of `pushd`, without the current directory.
    directories: Vec<String>,
    /// Status of each command of the last pipeline.
    pipe: Vec<i32>,
    /// Functions being run, for `FUNCNAME`.
    calls: Vec<String>,
    /// `getopts`: position inside the current word, and `OPTIND` as it left it.
    option_at: usize,
    option_index: usize,
    /// Monotonic milliseconds from which `SECONDS` counts.
    started: i64,
    trapping: bool,
}

fn write(fd: usize, text: &str) {
    let _ = sys::write_all(fd, text.as_bytes());
}

fn diagnostic(text: &str) {
    write(2, "iron-shell: ");
    write(2, &editor::escape(text));
    write(2, "\n");
}

impl Shell {
    fn get(&self, name: &str) -> Option<String> {
        match name {
            "?" => return Some(self.status.to_string()),
            "$" => return Some(self.pid.to_string()),
            "#" => return Some(self.positional.len().to_string()),
            "!" => return Some(self.last_background.to_string()),
            "0" => return Some(self.name.clone()),
            "-" => {
                let flags = [
                    (self.options.errexit, 'e'),
                    (self.options.nounset, 'u'),
                    (self.options.xtrace, 'x'),
                    (self.interactive, 'i'),
                ];
                return Some(flags.iter().filter(|f| f.0).map(|f| f.1).collect());
            }
            _ => {}
        }
        if let Ok(position) = name.parse::<usize>() {
            return self.positional.get(position.checked_sub(1)?).cloned();
        }
        let name = self.target(name);
        let Some(variable) = self.variables.get(name) else {
            if let Some((array, Some(subscript))) = extra::split_reference(name) {
                let key = match self.variables.get(array).map(|v| &v.value) {
                    Some(Value::Map(_)) => Key::Name(subscript.to_string()),
                    _ => Key::Index(subscript.parse().ok()?),
                };
                return self.element(array, &key);
            }
            return self.dynamic(name);
        };
        match &variable.value {
            Value::Scalar(value) => Some(value.clone()),
            Value::Array(elements) => elements.get(&0).cloned(),
            Value::Map(elements) => elements.get("0").cloned(),
        }
    }

    /// The variable a name stands for, following `declare -n`.
    fn target<'a>(&'a self, name: &'a str) -> &'a str {
        let mut name = name;
        for _ in 0..8 {
            match self.variables.get(name) {
                Some(variable) if variable.reference => match &variable.value {
                    Value::Scalar(other) if !other.is_empty() => name = other,
                    _ => break,
                },
                _ => break,
            }
        }
        name
    }

    /// What a variable makes of a value: `declare -i`, `-u`, `-l`, `-r`.
    fn convert(&mut self, name: &str, value: &str) -> Result<String, String> {
        let Some(variable) = self.variables.get(name) else {
            return Ok(value.to_string());
        };
        if variable.readonly {
            return Err(format!("{name}: readonly variable"));
        }
        Ok(match (variable.integer, variable.upper) {
            (true, _) => self.arithmetic(value)?.to_string(),
            (_, Some(true)) => value.to_uppercase(),
            (_, Some(false)) => value.to_lowercase(),
            _ => value.to_string(),
        })
    }

    /// Sets a variable, or one element when the name has a subscript.
    fn set(&mut self, name: &str, value: &str) -> Result<(), String> {
        let name = self.target(name).to_string();
        if let Some((array, Some(subscript))) = extra::split_reference(&name) {
            let key = self.key(array, subscript)?;
            return self.set_element(array, key, value, false);
        }
        if !parser::is_name(&name) {
            return Err(format!("{name}: not a valid name"));
        }
        if name == "SECONDS" || name == "RANDOM" {
            let number: i64 = value.parse().unwrap_or(0);
            if name == "RANDOM" {
                SEED.store(number as u32, Ordering::Relaxed);
            } else {
                self.started = system::monotonic_ms() as i64 - number.saturating_mul(1000);
            }
            return Ok(());
        }
        let value = self.convert(&name, value)?;
        let export = self.options.allexport;
        let variable = self.variables.entry(name).or_default();
        variable.exported |= export;
        match &mut variable.value {
            Value::Scalar(old) => *old = value,
            Value::Array(elements) => {
                elements.insert(0, value);
            }
            Value::Map(elements) => {
                elements.insert("0".to_string(), value);
            }
        }
        Ok(())
    }

    fn export(&mut self, name: &str) {
        self.variables.entry(name.to_string()).or_default().exported = true;
    }

    fn environment(&self) -> Vec<String> {
        self.variables
            .iter()
            .filter(|(_, v)| v.exported)
            .filter_map(|(name, v)| match &v.value {
                Value::Scalar(value) => Some(format!("{name}={value}")),
                _ => None,
            })
            .collect()
    }

    fn elements(&self, name: &str) -> Option<Vec<(String, String)>> {
        let name = self.target(name);
        let Some(variable) = self.variables.get(name) else {
            let list = self.dynamic_list(name)?.into_iter().enumerate();
            return Some(list.map(|(i, v)| (i.to_string(), v)).collect());
        };
        Some(match &variable.value {
            Value::Scalar(value) => alloc::vec![("0".to_string(), value.clone())],
            Value::Array(elements) => elements
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            Value::Map(elements) => elements
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        })
    }

    /// The key a subscript means: text for `declare -A`, else arithmetic.
    fn key(&mut self, name: &str, subscript: &str) -> Result<Key, String> {
        let value = self.variables.get(self.target(name)).map(|v| &v.value);
        if matches!(value, Some(Value::Map(_))) {
            Ok(Key::Name(self.single(subscript)?))
        } else {
            Ok(Key::Index(self.arithmetic(subscript)?))
        }
    }

    /// An array index; negative ones count from the end.
    fn index(&self, name: &str, index: i64) -> i64 {
        match self.variables.get(name).map(|v| &v.value) {
            Some(Value::Array(e)) if index < 0 => e
                .keys()
                .next_back()
                .map_or(index, |last| last.saturating_add(1).saturating_add(index)),
            _ => index,
        }
    }

    fn element(&self, name: &str, key: &Key) -> Option<String> {
        let name = self.target(name);
        let Some(variable) = self.variables.get(name) else {
            let Key::Index(index) = key else { return None };
            let mut list = self.dynamic_list(name)?;
            let index = usize::try_from(*index).ok().filter(|i| *i < list.len())?;
            return Some(list.swap_remove(index));
        };
        match (&variable.value, key) {
            (Value::Scalar(value), Key::Index(0 | -1)) => Some(value.clone()),
            (Value::Array(elements), Key::Index(index)) => {
                elements.get(&self.index(name, *index)).cloned()
            }
            (Value::Map(elements), Key::Name(key)) => elements.get(key).cloned(),
            _ => None,
        }
    }

    fn declare_array(&mut self, name: &str) {
        let name = self.target(name).to_string();
        let new = !self.variables.contains_key(&name);
        let variable = self.variables.entry(name).or_default();
        if new {
            variable.value = Value::Array(BTreeMap::new());
        } else if let Value::Scalar(old) = &variable.value {
            let elements = [(0, old.clone())].into_iter().collect();
            variable.value = Value::Array(elements);
        }
    }

    fn set_element(
        &mut self,
        name: &str,
        key: Key,
        value: &str,
        append: bool,
    ) -> Result<(), String> {
        let name = self.target(name).to_string();
        self.declare_array(&name);
        let integer = self.variables.get(&name).is_some_and(|v| v.integer);
        let mut value = value.to_string();
        if append && let Some(old) = self.element(&name, &key) {
            value = if integer {
                format!("{old}+({value})")
            } else {
                old + &value
            };
        }
        let value = self.convert(&name, &value)?;
        let key = match key {
            Key::Index(index) => Key::Index(self.index(&name, index)),
            key => key,
        };
        match (self.variables.get_mut(&name).map(|v| &mut v.value), key) {
            (Some(Value::Array(elements)), Key::Index(index)) if index >= 0 => {
                elements.insert(index, value);
            }
            (Some(Value::Map(elements)), Key::Name(key)) => {
                elements.insert(key, value);
            }
            (Some(Value::Map(elements)), Key::Index(index)) => {
                elements.insert(index.to_string(), value);
            }
            _ => return Err(format!("{name}: bad array subscript")),
        }
        Ok(())
    }

    fn set_array(&mut self, name: &str, values: Vec<String>) {
        let name = self.target(name).to_string();
        self.variables.entry(name).or_default().value = Value::Array((0..).zip(values).collect());
    }

    /// Performs one `name=value`, `name+=value`, `name[i]=value` or array word.
    fn assign(&mut self, word: &str) -> Result<(), String> {
        let value = self.evaluate(word)?;
        self.store(word, value)
    }

    /// Expands the right side of an assignment without performing it.
    fn evaluate(&mut self, word: &str) -> Result<Assigned, String> {
        let (_, subscript, _, value) =
            assignment(word).ok_or_else(|| format!("{word}: bad assignment"))?;
        let Some(inner) = value.strip_prefix('(').and_then(|v| v.strip_suffix(')')) else {
            let subscript = subscript.map(str::to_string);
            return Ok(Assigned::One(subscript, self.single(value)?));
        };
        let aliases = BTreeMap::new();
        let mut list = Vec::new();
        for word in parser::Parser::new(inner, &aliases).words()? {
            if let Some((subscript, value)) = word
                .strip_prefix('[')
                .and_then(|w| w.split_once("]="))
                .filter(|(subscript, _)| !subscript.is_empty())
            {
                list.push((Some(subscript.to_string()), self.single(value)?));
            } else {
                let values = self.fields(core::slice::from_ref(&word))?;
                list.extend(values.into_iter().map(|v| (None, v)));
            }
        }
        Ok(Assigned::List(list))
    }

    fn store(&mut self, word: &str, value: Assigned) -> Result<(), String> {
        let (name, _, append, _) =
            assignment(word).ok_or_else(|| format!("{word}: bad assignment"))?;
        let name = self.target(name).to_string();
        let list = match value {
            Assigned::One(Some(subscript), value) => {
                let key = self.key(&name, &subscript)?;
                return self.set_element(&name, key, &value, append);
            }
            Assigned::One(None, value) => {
                if !append {
                    return self.set(&name, &value);
                }
                let old = self.get(&name).unwrap_or_default();
                let integer = self.variables.get(&name).is_some_and(|v| v.integer);
                return if integer {
                    self.set(&name, &format!("{old}+({value})"))
                } else {
                    self.set(&name, &(old + &value))
                };
            }
            Assigned::List(list) => list,
        };
        self.convert(&name, "")?;
        if append {
            self.declare_array(&name);
        }
        let variable = self.variables.entry(name.clone()).or_default();
        let map = matches!(variable.value, Value::Map(_));
        let mut next = 0;
        match &mut variable.value {
            Value::Array(old) if append => {
                next = old.keys().next_back().map_or(0, |last| last + 1);
            }
            Value::Map(old) => {
                if !append {
                    old.clear();
                }
            }
            value => *value = Value::Array(BTreeMap::new()),
        }
        let mut list = list.into_iter();
        while let Some((subscript, value)) = list.next() {
            let (key, value) = match subscript {
                Some(subscript) => (self.key(&name, &subscript)?, value),
                // `declare -A m=(key value key value)`
                None if map => {
                    let next = list.next().map(|(_, v)| v).unwrap_or_default();
                    (Key::Name(value), next)
                }
                None => (Key::Index(next), value),
            };
            if let Key::Index(index) = key {
                next = index + 1;
            }
            self.set_element(&name, key, &value, false)?;
        }
        Ok(())
    }

    /// Names offered by completion and accepted by the highlighter.
    fn context(&self) -> editor::Context {
        let mut commands: Vec<String> = [
            "if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case",
            "esac", "function", "select", "time", "[[", "{", "}", "!",
        ]
        .iter()
        .chain(&builtins::BUILTINS)
        .map(|name| name.to_string())
        .chain(self.functions.keys().cloned())
        .chain(self.aliases.keys().cloned())
        .collect();
        for directory in self.get("PATH").unwrap_or_default().split(':') {
            commands.extend(
                editor::directory(directory)
                    .into_iter()
                    .filter_map(|(name, is_dir)| (!is_dir).then_some(name)),
            );
        }
        commands.sort();
        commands.dedup();
        editor::Context {
            commands,
            variables: self.variables.keys().cloned().collect(),
            home: self.get("HOME").unwrap_or_default(),
        }
    }

    /// A line with where we are and how the last command went, and `❯` below.
    fn prompt(&self, took: u64) -> String {
        let mut path = cwd();
        let home = self.get("HOME").unwrap_or_default();
        if home.len() > 1
            && let Some(rest) = path.strip_prefix(&home)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            path = format!("~{rest}");
        }
        // A very deep directory must leave room to type.
        if path.chars().count() > 40 {
            let tail: String = path.chars().rev().take(37).collect();
            path = format!("...{}", tail.chars().rev().collect::<String>());
        }
        // The first code is for the 16-colour console, which ignores the rest.
        let mut out = format!(
            "\n\x1b[1;93;38;5;208m{}\x1b[0m \x1b[1;94m{}\x1b[0m",
            editor::escape(&system::user_name()),
            editor::escape(&path)
        );
        if took >= SLOW_MS {
            out.push_str(&format!(
                "  \x1b[90m{},{} s\x1b[0m",
                took / 1000,
                took / 100 % 10
            ));
        }
        let arrow = if self.status == 0 {
            "93;38;5;208"
        } else {
            out.push_str(&format!("  \x1b[91m✗ {}\x1b[0m", self.status));
            "91"
        };
        out.push_str(&format!("\n\x1b[1;{arrow}m❯\x1b[0m "));
        out
    }

    /// Reads commands from standard input until it ends.
    fn repl(&mut self, quiet: bool) {
        let mut history = self.modes.is_some().then(|| {
            let home = self.get("HOME").unwrap_or_default();
            editor::History::load(Some(format!("{home}/.iron_history")))
        });
        if self.modes.is_some() {
            // Only the first shell of a terminal shows the card.
            let level: u32 = self.get("SHLVL").and_then(|v| v.parse().ok()).unwrap_or(0);
            if level == 0 {
                write(1, &fetch::summary(live::window(1).1));
            }
            let _ = self.set("SHLVL", &level.saturating_add(1).to_string());
            self.export("SHLVL");
        } else if !quiet {
            write(1, "IRON OS user shell\nType 'help' for commands.\n");
        }
        let mut took = 0;
        let mut pending = String::new();
        loop {
            self.reap();
            self.run_traps();
            self.flow = None;
            if let (Some(history), Some(modes)) = (history.as_mut(), self.modes.as_ref()) {
                let prompt = if pending.is_empty() {
                    self.prompt(core::mem::take(&mut took))
                } else {
                    String::from("> ")
                };
                match editor::read_line(modes, &prompt, history, &self.context()) {
                    Ok(editor::Input::Line(line)) => {
                        pending.push_str(&line);
                        pending.push('\n');
                    }
                    Ok(editor::Input::Interrupted) => {
                        pending.clear();
                        TRAPPED.fetch_and(!(1 << 2), Ordering::SeqCst);
                        self.status = 130;
                        continue;
                    }
                    Ok(editor::Input::Eof) => return,
                    Err(error) => {
                        diagnostic(&format!("read: {}", sys::strerror(error)));
                        self.status = 1;
                        return;
                    }
                }
            } else {
                if quiet {
                } else if pending.is_empty() {
                    write(1, "\x1b[1;36miron\x1b[0m ");
                    write(1, &cwd());
                    write(1, " $ ");
                } else {
                    write(1, "> ");
                }
                // One byte at a time: the rest of the input belongs to the commands.
                let mut line = Vec::new();
                let mut one = [0u8; 1];
                let ended = loop {
                    match sys::read(0, &mut one) {
                        Ok(0) => break line.is_empty(),
                        Ok(_) if one[0] == b'\n' => break false,
                        Ok(_) if line.len() < MAX_SCRIPT_BYTES => line.push(one[0]),
                        Ok(_) => {}
                        Err(sys::EINTR) => {
                            TRAPPED.fetch_and(!(1 << 2), Ordering::SeqCst);
                            pending.clear();
                            line.clear();
                            write(1, "\n");
                            break false;
                        }
                        Err(error) => {
                            diagnostic(&format!("read: {}", sys::strerror(error)));
                            break true;
                        }
                    }
                };
                if ended {
                    return;
                }
                match String::from_utf8(line) {
                    Ok(line) => {
                        pending.push_str(&line);
                        pending.push('\n');
                    }
                    Err(_) => {
                        diagnostic("input is not valid UTF-8");
                        pending.clear();
                        continue;
                    }
                }
            }
            // Keep reading while a quote, `if`, here-document... is unfinished.
            if parser::check(&pending, &self.aliases) == Err(INCOMPLETE) {
                continue;
            }
            let text = core::mem::take(&mut pending);
            if let Some(history) = history.as_mut() {
                history.add(&text);
            }
            let start = system::monotonic_ms();
            self.source(&text);
            took = system::monotonic_ms().saturating_sub(start);
        }
    }
}

fn cwd() -> String {
    let mut buffer = [0u8; 4096];
    match sys::getcwd(&mut buffer) {
        Ok(count) => {
            let end = buffer[..count]
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(count);
            String::from_utf8_lossy(&buffer[..end]).into_owned()
        }
        Err(_) => "/".to_string(),
    }
}

fn read_script(path: &str) -> Result<String, i64> {
    let fd = sys::openat(sys::AT_FDCWD, path, sys::O_RDONLY | sys::O_CLOEXEC, 0)?;
    let mut source = Vec::new();
    let mut chunk = [0u8; 1024];
    let result = loop {
        match sys::read(fd, &mut chunk) {
            Ok(0) => break Ok(()),
            Ok(count) => {
                if source.len().saturating_add(count) > MAX_SCRIPT_BYTES {
                    break Err(sys::E2BIG);
                }
                source.extend_from_slice(&chunk[..count]);
            }
            Err(sys::EINTR) => {}
            Err(error) => break Err(error),
        }
    };
    let _ = sys::close(fd);
    result?;
    String::from_utf8(source).map_err(|_| sys::EINVAL)
}

pub fn main() -> i32 {
    let mut shell = Shell {
        pgid: sys::getpgrp().unwrap_or(sys::getpid()),
        pid: sys::getpid(),
        modes: sys::tcgetattr(0).ok(),
        name: String::from("iron-shell"),
        started: system::monotonic_ms() as i64,
        ..Shell::default()
    };
    for entry in iron_rt::envs() {
        if let Some((name, value)) = entry.split_once('=')
            && shell.set(name, value).is_ok()
        {
            shell.export(name);
        }
    }
    for (name, value) in [("PATH", "/bin:/usr/local/bin"), ("HOME", "/root")] {
        if shell.get(name).is_none() {
            let _ = shell.set(name, value);
            shell.export(name);
        }
    }
    let mut args: Vec<String> = iron_rt::args().skip(1).map(str::to_string).collect();
    let (mut command, mut stdin) = (false, false);
    // `-ec`, `+x`, `-o pipefail`: flags may be grouped, as in `set`.
    while let Some(word) = args
        .first()
        .filter(|a| a.len() > 1 && a.starts_with(['-', '+']))
    {
        let word = word.clone();
        args.remove(0);
        if word == "--" {
            break;
        }
        if word == "--login" {
            continue;
        }
        for flag in word.chars().skip(1) {
            match flag {
                'c' => command = true,
                's' => stdin = true,
                // Whether it is interactive follows from the arguments.
                'i' | 'l' => {}
                _ => {
                    let mut option = alloc::vec![format!("{}{flag}", &word[..1])];
                    if flag == 'o' && !args.is_empty() {
                        option.push(args.remove(0));
                    }
                    if shell.set_options(&option) != 0 {
                        return 2;
                    }
                }
            }
        }
    }
    if command || (!stdin && !args.is_empty()) {
        if args.is_empty() {
            diagnostic("-c: expected a command");
            return 2;
        }
        let first = args.remove(0);
        let text = if command {
            if !args.is_empty() {
                shell.name = args.remove(0);
            }
            first
        } else {
            match read_script(&first) {
                Ok(text) => {
                    shell.name = first;
                    text
                }
                Err(error) => {
                    diagnostic(&format!("{first}: {}", sys::strerror(error)));
                    return if error == sys::ENOENT { 127 } else { 126 };
                }
            }
        };
        shell.positional = args;
        shell.source(&text);
        shell.reap();
    } else {
        // Only here: a script or `-c` keeps its children in its own process
        // group and dies on Ctrl+C like any other program.
        shell.positional = args;
        // `sh -s` fed by a program is a script: no banner, no prompts.
        let quiet = stdin && shell.modes.is_none();
        shell.job_control = !quiet;
        shell.interactive = !quiet;
        let _ = sys::sigaction(2, on_signal as *const () as usize, 0);
        for signal in [sys::SIGTSTP, sys::SIGTTIN, sys::SIGTTOU] {
            let _ = sys::sigaction(signal, 1, 0);
        }
        shell.repl(quiet);
    }
    shell.exit(shell.status)
}
