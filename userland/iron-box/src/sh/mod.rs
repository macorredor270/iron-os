//! The IRON OS shell (`/bin/sh`): POSIX syntax with the usual bash additions.

mod builtins;
mod editor;
mod expand;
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
use core::sync::atomic::{AtomicUsize, Ordering};
use iron_rt::sys;
use parser::{INCOMPLETE, Node, assignment};

/// Signals received and not yet handled, one bit per signal number.
static TRAPPED: AtomicUsize = AtomicUsize::new(0);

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

#[derive(Clone)]
enum Value {
    Scalar(String),
    Array(BTreeMap<i64, String>),
}

#[derive(Clone)]
struct Variable {
    value: Value,
    exported: bool,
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
        match &self.variables.get(name)?.value {
            Value::Scalar(value) => Some(value.clone()),
            Value::Array(elements) => elements.get(&0).cloned(),
        }
    }

    fn set(&mut self, name: &str, value: &str) -> Result<(), String> {
        if !parser::is_name(name) {
            return Err(format!("{name}: not a valid name"));
        }
        let variable = self.variables.entry(name.to_string()).or_insert(Variable {
            value: Value::Scalar(String::new()),
            exported: false,
        });
        match &mut variable.value {
            Value::Scalar(old) => *old = value.to_string(),
            Value::Array(elements) => {
                elements.insert(0, value.to_string());
            }
        }
        Ok(())
    }

    fn export(&mut self, name: &str) {
        self.variables
            .entry(name.to_string())
            .or_insert(Variable {
                value: Value::Scalar(String::new()),
                exported: false,
            })
            .exported = true;
    }

    fn environment(&self) -> Vec<String> {
        self.variables
            .iter()
            .filter(|(_, v)| v.exported)
            .filter_map(|(name, v)| match &v.value {
                Value::Scalar(value) => Some(format!("{name}={value}")),
                Value::Array(_) => None,
            })
            .collect()
    }

    fn elements(&self, name: &str) -> Option<Vec<(String, String)>> {
        match &self.variables.get(name)?.value {
            Value::Scalar(value) => Some(alloc::vec![("0".to_string(), value.clone())]),
            Value::Array(elements) => Some(
                elements
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect(),
            ),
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

    fn element(&self, name: &str, index: i64) -> Option<String> {
        let index = self.index(name, index);
        match &self.variables.get(name)?.value {
            Value::Scalar(value) => (index == 0).then(|| value.clone()),
            Value::Array(elements) => elements.get(&index).cloned(),
        }
    }

    fn declare_array(&mut self, name: &str) {
        let variable = self.variables.entry(name.to_string()).or_insert(Variable {
            value: Value::Array(BTreeMap::new()),
            exported: false,
        });
        if let Value::Scalar(old) = &variable.value {
            let elements = [(0, old.clone())].into_iter().collect();
            variable.value = Value::Array(elements);
        }
    }

    fn set_element(
        &mut self,
        name: &str,
        index: i64,
        value: &str,
        append: bool,
    ) -> Result<(), String> {
        self.declare_array(name);
        let index = self.index(name, index);
        if index < 0 {
            return Err(format!("{name}: bad array subscript"));
        }
        if let Some(Value::Array(elements)) = self.variables.get_mut(name).map(|v| &mut v.value) {
            let slot = elements.entry(index).or_default();
            if !append {
                slot.clear();
            }
            slot.push_str(value);
        }
        Ok(())
    }

    fn set_array(&mut self, name: &str, values: Vec<String>) {
        let exported = self.variables.get(name).is_some_and(|v| v.exported);
        let value = Value::Array((0..).zip(values).collect());
        self.variables
            .insert(name.to_string(), Variable { value, exported });
    }

    /// Performs one `name=value`, `name+=value`, `name[i]=value` or array word.
    fn assign(&mut self, word: &str) -> Result<(), String> {
        let (name, subscript, append, value) =
            assignment(word).ok_or_else(|| format!("{word}: bad assignment"))?;
        if let Some(inner) = value.strip_prefix('(').and_then(|v| v.strip_suffix(')')) {
            let aliases = BTreeMap::new();
            let words = parser::Parser::new(inner, &aliases).words()?;
            let mut values = self.fields(&words)?;
            if append {
                self.declare_array(name);
                if let Some(Value::Array(old)) = self.variables.get(name).map(|v| &v.value) {
                    let mut all: Vec<String> = old.values().cloned().collect();
                    all.append(&mut values);
                    values = all;
                }
            }
            self.set_array(name, values);
            return Ok(());
        }
        let mut value = self.single(value)?;
        if let Some(subscript) = subscript {
            let index = self.arithmetic(subscript)?;
            return self.set_element(name, index, &value, append);
        }
        if append {
            value.insert_str(0, &self.get(name).unwrap_or_default());
        }
        self.set(name, &value)
    }

    /// Names offered by completion and accepted by the highlighter.
    fn context(&self) -> editor::Context {
        let mut commands: Vec<String> = [
            "if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case",
            "esac", "function", "[[", "{", "}", "!",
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
