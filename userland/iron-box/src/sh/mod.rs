mod editor;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use iron_rt::sys;

const MAX_LINE: usize = 1024;
const MAX_COMMANDS: usize = 8;
const MAX_ARGS: usize = 16;
const MAX_JOBS: usize = 16;
const WNOHANG: usize = sys::WNOHANG;
const WUNTRACED: usize = sys::WUNTRACED;
const WCONTINUED: usize = sys::WCONTINUED;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sigint(_: usize) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum Operator {
    Pipe,
    Input,
    Output,
    Append,
    Error,
    Background,
    Sequence,
    And,
    Or,
}

/// How a pipeline is joined to the next one of a list.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum Connector {
    Always,
    And,
    Or,
}

#[derive(Debug, Clone, Eq, PartialEq)]
enum Token {
    Word(String),
    Operator(Operator),
}

#[derive(Default, Debug)]
struct Command {
    args: Vec<String>,
    input: Option<String>,
    output: Option<(String, bool)>,
    error: Option<(String, bool)>,
}

#[derive(Default)]
struct Pipeline {
    commands: Vec<Command>,
    background: bool,
}

struct Job {
    id: usize,
    pgid: usize,
    pids: Vec<isize>,
    command: String,
    stopped: bool,
    status: i32,
    terminal_modes: Option<sys::Termios>,
}

fn write(fd: usize, text: &str) {
    let _ = sys::write_all(fd, text.as_bytes());
}

fn diagnostic(text: &str) {
    write(2, "iron-shell: ");
    write(2, text);
    write(2, "\n");
}

struct Word {
    bytes: Vec<u8>,
    started: bool,
}

impl Word {
    fn new() -> Word {
        Word {
            bytes: Vec::new(),
            started: false,
        }
    }

    /// A word exists even when it is empty (`""`, `"$EMPTY"`).
    fn mark(&mut self) {
        self.started = true;
    }

    fn push(&mut self, byte: u8) {
        self.bytes.push(byte);
        self.started = true;
    }

    /// Appends an expansion. Unquoted values are field-split at IFS whitespace,
    /// as a POSIX shell does; quoted values are appended verbatim.
    fn expand(
        &mut self,
        value: &str,
        split: bool,
        tokens: &mut Vec<Token>,
    ) -> Result<(), &'static str> {
        for &byte in value.as_bytes() {
            if split && matches!(byte, b' ' | b'\t' | b'\n') {
                if self.started {
                    self.flush(tokens)?;
                }
            } else {
                self.push(byte);
            }
        }
        Ok(())
    }

    fn flush(&mut self, tokens: &mut Vec<Token>) -> Result<(), &'static str> {
        if !self.started {
            return Ok(());
        }
        self.started = false;
        let bytes = core::mem::take(&mut self.bytes);
        let text = String::from_utf8(bytes).map_err(|_| "invalid UTF-8")?;
        tokens.push(Token::Word(text));
        Ok(())
    }
}

fn is_name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_name_char(byte: u8) -> bool {
    is_name_start(byte) || byte.is_ascii_digit()
}

fn variable<'a>(env: &'a [String], name: &str) -> &'a str {
    for entry in env {
        if let Some((key, value)) = entry.split_once('=')
            && key == name
        {
            return value;
        }
    }
    ""
}

/// Expands one `$…` sequence starting just after the dollar sign and returns
/// the next byte to process. `quoted` means the sequence is inside double
/// quotes: no field splitting, and `"$@"` yields one word per parameter.
#[allow(clippy::too_many_arguments)]
fn expand_dollar(
    bytes: &[u8],
    index: usize,
    word: &mut Word,
    tokens: &mut Vec<Token>,
    env: &[String],
    last_status: i32,
    positional: &[String],
    pid: usize,
    quoted: bool,
) -> Result<usize, &'static str> {
    let Some(&next) = bytes.get(index) else {
        word.push(b'$');
        return Ok(index);
    };
    match next {
        b'?' => {
            word.expand(&format!("{last_status}"), !quoted, tokens)?;
            Ok(index + 1)
        }
        b'$' => {
            word.expand(&format!("{pid}"), !quoted, tokens)?;
            Ok(index + 1)
        }
        b'#' => {
            word.expand(&format!("{}", positional.len()), !quoted, tokens)?;
            Ok(index + 1)
        }
        b'0' => {
            word.expand("iron-shell", !quoted, tokens)?;
            Ok(index + 1)
        }
        b'1'..=b'9' => {
            let position = (next - b'0') as usize;
            let value = positional
                .get(position - 1)
                .map(String::as_str)
                .unwrap_or("");
            word.expand(value, !quoted, tokens)?;
            Ok(index + 1)
        }
        b'@' if quoted => {
            // "$@" is a list of words: the first joins the text before it and
            // the last joins the text after it.
            if let Some((first, rest)) = positional.split_first() {
                if first.is_empty() {
                    word.mark();
                } else {
                    for &byte in first.as_bytes() {
                        word.push(byte);
                    }
                }
                word.flush(tokens)?;
                for value in &rest[..rest.len().saturating_sub(1)] {
                    tokens.push(Token::Word(value.clone()));
                }
                if let Some(last) = rest.last() {
                    if last.is_empty() {
                        word.mark();
                    } else {
                        for &byte in last.as_bytes() {
                            word.push(byte);
                        }
                    }
                }
            }
            Ok(index + 1)
        }
        b'@' | b'*' => {
            let joined = positional.join(" ");
            word.expand(&joined, !quoted, tokens)?;
            Ok(index + 1)
        }
        b'{' => {
            let start = index + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'}' {
                end += 1;
            }
            if end == bytes.len() {
                return Err("unterminated ${...}");
            }
            let name = core::str::from_utf8(&bytes[start..end]).map_err(|_| "invalid UTF-8")?;
            let valid = name
                .as_bytes()
                .first()
                .is_some_and(|&byte| is_name_start(byte))
                && name.as_bytes()[1..].iter().all(|&byte| is_name_char(byte));
            if !valid {
                return Err("bad substitution");
            }
            word.expand(variable(env, name), !quoted, tokens)?;
            Ok(end + 1)
        }
        byte if is_name_start(byte) => {
            let start = index;
            let mut end = index;
            while end < bytes.len() && is_name_char(bytes[end]) {
                end += 1;
            }
            let name = core::str::from_utf8(&bytes[start..end]).map_err(|_| "invalid UTF-8")?;
            word.expand(variable(env, name), !quoted, tokens)?;
            Ok(end)
        }
        _ => {
            word.push(b'$');
            Ok(index)
        }
    }
}

fn tokenize(
    line: &str,
    env: &[String],
    last_status: i32,
    positional: &[String],
    pid: usize,
) -> Result<Vec<Token>, &'static str> {
    let bytes = line.as_bytes();
    let mut tokens = Vec::new();
    let mut word = Word::new();
    let mut quote = 0u8;
    let mut escaped = false;
    let mut index = 0;

    while index < bytes.len() {
        let byte = bytes[index];
        if escaped {
            word.push(byte);
            escaped = false;
            index += 1;
            continue;
        }
        if quote == b'\'' {
            if byte == b'\'' {
                quote = 0;
                word.mark();
            } else {
                word.push(byte);
            }
            index += 1;
            continue;
        }
        if quote == b'"' {
            match byte {
                b'"' => {
                    quote = 0;
                    word.mark();
                }
                b'\\' => escaped = true,
                b'$' => {
                    index = expand_dollar(
                        bytes,
                        index + 1,
                        &mut word,
                        &mut tokens,
                        env,
                        last_status,
                        positional,
                        pid,
                        true,
                    )?;
                    continue;
                }
                _ => word.push(byte),
            }
            index += 1;
            continue;
        }
        match byte {
            b'\\' => escaped = true,
            b'\'' | b'"' => {
                quote = byte;
                word.mark();
            }
            b'$' => {
                index = expand_dollar(
                    bytes,
                    index + 1,
                    &mut word,
                    &mut tokens,
                    env,
                    last_status,
                    positional,
                    pid,
                    false,
                )?;
                continue;
            }
            b' ' | b'\t' | b'\r' | b'\n' => word.flush(&mut tokens)?,
            b'2' if !word.started && bytes.get(index + 1) == Some(&b'>') => {
                word.flush(&mut tokens)?;
                index += 2;
                if bytes.get(index) == Some(&b'>') {
                    return Err("append redirection for stderr is not supported");
                }
                tokens.push(Token::Operator(Operator::Error));
                continue;
            }
            b'|' | b'<' | b'>' | b'&' | b';' => {
                word.flush(&mut tokens)?;
                let mut operator = match byte {
                    b'|' => Operator::Pipe,
                    b'<' => Operator::Input,
                    b'>' => Operator::Output,
                    b'&' => Operator::Background,
                    _ => Operator::Sequence,
                };
                index += 1;
                if let Some(&next) = bytes.get(index) {
                    match (byte, next) {
                        (b'|', b'|') => {
                            operator = Operator::Or;
                            index += 1;
                        }
                        (b'>', b'>') => {
                            operator = Operator::Append;
                            index += 1;
                        }
                        (b'&', b'&') => {
                            operator = Operator::And;
                            index += 1;
                        }
                        _ => {}
                    }
                }
                tokens.push(Token::Operator(operator));
                continue;
            }
            _ => word.push(byte),
        }
        index += 1;
    }
    if escaped || quote != 0 {
        return Err("unterminated quote or escape");
    }
    word.flush(&mut tokens)?;
    Ok(tokens)
}

fn parse(tokens: Vec<Token>) -> Result<Pipeline, &'static str> {
    let mut pipeline = Pipeline::default();
    let mut command = Command::default();
    let mut iter = tokens.into_iter().peekable();
    while let Some(token) = iter.next() {
        match token {
            Token::Word(word) => {
                if command.args.len() == MAX_ARGS {
                    return Err("too many arguments");
                }
                command.args.push(word);
            }
            Token::Operator(Operator::Input) => {
                let Some(Token::Word(path)) = iter.next() else {
                    return Err("expected a path after '<'");
                };
                command.input = Some(path);
            }
            Token::Operator(operator @ (Operator::Output | Operator::Append)) => {
                let append = operator == Operator::Append;
                let Some(Token::Word(path)) = iter.next() else {
                    return Err("expected a path after '>'");
                };
                command.output = Some((path, append));
            }
            Token::Operator(Operator::Error) => {
                let Some(Token::Word(path)) = iter.next() else {
                    return Err("expected a path after '2>'");
                };
                command.error = Some((path, false));
            }
            Token::Operator(Operator::Pipe) => {
                if command.args.is_empty() {
                    return Err("empty command before pipe");
                }
                pipeline.commands.push(core::mem::take(&mut command));
                if pipeline.commands.len() >= MAX_COMMANDS {
                    return Err("pipeline is too long");
                }
            }
            Token::Operator(Operator::Background) => {
                if command.args.is_empty() && pipeline.commands.is_empty() {
                    return Err("empty command before '&'");
                }
                pipeline.background = true;
                if iter.peek().is_some() {
                    return Err("'&' must end the command");
                }
            }
            Token::Operator(Operator::Sequence | Operator::And | Operator::Or) => {
                return Err("unexpected command separator");
            }
        }
    }
    if !command.args.is_empty() {
        pipeline.commands.push(command);
    }
    if pipeline.commands.is_empty() {
        return Err("pipeline ends with an operator");
    }
    Ok(pipeline)
}

fn positional_arguments(start: usize) -> Vec<String> {
    let mut values = Vec::new();
    let mut index = start;
    while let Some(value) = iron_rt::arg(index) {
        values.push(value.to_string());
        index += 1;
        if values.len() >= MAX_ARGS {
            break;
        }
    }
    values
}

fn cwd() -> String {
    let mut buffer = [0u8; 256];
    match sys::getcwd(&mut buffer) {
        Ok(count) => {
            let end = buffer[..count]
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(count);
            core::str::from_utf8(&buffer[..end])
                .unwrap_or("/")
                .to_string()
        }
        Err(_) => "/".to_string(),
    }
}

/// Names offered by completion and accepted by the highlighter.
fn context(env: &[String]) -> editor::Context {
    let mut commands: Vec<String> = [
        "bg", "break", "case", "cd", "continue", "exit", "export", "fg", "for", "help", "if",
        "jobs", "source", ".", "until", "while", "then", "do", "done", "fi", "esac", "else",
        "elif",
    ]
    .iter()
    .map(|name| name.to_string())
    .collect();
    for directory in variable(env, "PATH").split(':') {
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
        variables: env
            .iter()
            .filter_map(|entry| entry.split_once('='))
            .map(|(name, _)| name.to_string())
            .collect(),
        home: variable(env, "HOME").to_string(),
    }
}

fn fancy_prompt(env: &[String], status: i32) -> String {
    let mut path = cwd();
    let home = variable(env, "HOME");
    if home.len() > 1
        && let Some(rest) = path.strip_prefix(home)
        && (rest.is_empty() || rest.starts_with('/'))
    {
        path = format!("~{rest}");
    }
    // A very deep directory must leave room to type.
    if path.chars().count() > 40 {
        let tail: String = path.chars().rev().take(37).collect();
        path = format!("...{}", tail.chars().rev().collect::<String>());
    }
    let mut out = format!(
        "\x1b[1;36miron\x1b[0m \x1b[1;34m{}\x1b[0m ",
        editor::escape(&path)
    );
    if status != 0 {
        out.push_str(&format!("\x1b[1;31m[{status}]\x1b[0m "));
    }
    out.push_str(if sys::geteuid() == 0 { "# " } else { "$ " });
    out
}

fn prompt() {
    write(1, "\x1b[1;36miron\x1b[0m ");
    write(1, &cwd());
    write(1, " $ ");
}

/// Reads and executes a bounded shell script in the current shell process.
/// This preserves built-in state such as cd and export. Syntax is the same
/// list grammar accepted by the interactive prompt.
fn run_script(
    path: &str,
    env: &mut Vec<String>,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
    last_status: &mut i32,
    positional: &[String],
) -> Result<(), i64> {
    const MAX_SCRIPT_BYTES: usize = 64 * 1024;
    let fd = sys::openat(sys::AT_FDCWD, path, sys::O_RDONLY, 0)?;
    let mut source = Vec::new();
    let mut chunk = [0u8; 1024];
    let read_result = loop {
        match sys::read(fd, &mut chunk) {
            Ok(0) => break Ok(()),
            Ok(count) => {
                if source.len().saturating_add(count) > MAX_SCRIPT_BYTES {
                    break Err(sys::E2BIG);
                }
                source.extend_from_slice(&chunk[..count]);
            }
            Err(error) => break Err(error),
        }
    };
    let _ = sys::close(fd);
    read_result?;

    let text = core::str::from_utf8(&source).map_err(|_| sys::EINVAL)?;
    let program = parse_program(text).map_err(|error| {
        diagnostic(error);
        *last_status = 2;
        sys::EINVAL
    })?;
    let _ = run_statements(
        &program,
        env,
        shell_pgid,
        shell_modes,
        jobs,
        last_status,
        positional,
    );
    reap_jobs(jobs);
    Ok(())
}

fn builtin(
    command: &Command,
    env: &mut Vec<String>,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
    last_status: &mut i32,
    positional: &[String],
) -> Option<bool> {
    if command.args.is_empty() {
        return Some(true);
    }
    if command.input.is_some() || command.output.is_some() || command.error.is_some() {
        return None;
    }
    match command.args[0].as_str() {
        "cd" => {
            let destination = command.args.get(1).map(String::as_str).unwrap_or("/");
            if let Err(error) = sys::chdir(destination) {
                diagnostic(&format!("cd: {destination}: {}", sys::strerror(error)));
            }
            Some(true)
        }
        "exit" => {
            let code = command
                .args
                .get(1)
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(0);
            sys::exit_group(code);
        }
        "source" | "." => {
            let Some(path) = command.args.get(1) else {
                diagnostic("source: expected a script path");
                return Some(false);
            };
            if let Err(error) = run_script(
                path,
                env,
                shell_pgid,
                shell_modes,
                jobs,
                last_status,
                positional,
            ) {
                diagnostic(&format!("source: {path}: {}", sys::strerror(error)));
                return Some(false);
            }
            Some(true)
        }
        "export" => {
            for variable in command.args.iter().skip(1) {
                if !variable.contains('=') {
                    diagnostic("export requires NAME=VALUE");
                    return Some(false);
                }
                if let Some(index) = env
                    .iter()
                    .position(|old| old.split('=').next() == variable.split('=').next())
                {
                    env[index] = variable.clone();
                } else if env.len() < MAX_ARGS {
                    env.push(variable.clone());
                } else {
                    diagnostic("environment is full");
                    return Some(false);
                }
            }
            Some(true)
        }
        "jobs" => {
            for job in jobs.iter() {
                let state = if job.stopped { "Stopped" } else { "Running" };
                write(
                    1,
                    &format!("[{}] {state:<7} {} {}\n", job.id, job.pgid, job.command),
                );
            }
            Some(true)
        }
        "bg" => {
            let Some(index) = selected_job(command, jobs) else {
                diagnostic("bg: no such job");
                return Some(false);
            };
            let job = &mut jobs[index];
            // A stop event can arrive between the shell's last WNOHANG poll
            // and this builtin. SIGCONT is harmless for a running group and
            // closes that race without trusting the cached `stopped` bit.
            if let Err(error) = sys::kill(-(job.pgid as isize), sys::SIGCONT) {
                diagnostic(&format!("bg: {}", sys::strerror(error)));
                return Some(false);
            }
            job.stopped = false;
            write(1, &format!("[{}] {} &\n", job.id, job.command));
            Some(true)
        }
        "fg" => {
            let Some(index) = selected_job(command, jobs) else {
                diagnostic("fg: no such job");
                return Some(false);
            };
            match foreground_job(index, shell_pgid, shell_modes, jobs) {
                Ok(()) => Some(true),
                Err(error) => {
                    diagnostic(&format!("fg: {}", sys::strerror(error)));
                    Some(false)
                }
            }
        }
        "help" => {
            write(
                1,
                "Builtins: cd exit export source jobs fg bg help\nExpansions: $VAR ${VAR} $? $$ $# $0..$9 $@ $*\nLists: cmd; cmd && cmd || cmd; pipes: cmd | cmd; redirections: < > >> 2>; background: &\nControl flow: if/elif/else/fi, while/until/do/done, for/in/do/done, case/in/esac, break, continue\n",
            );
            write(
                1,
                "Ctrl-C interrupts and Ctrl-Z suspends the foreground process group; use fg/bg to resume jobs.\n",
            );
            Some(true)
        }
        _ => {
            let _ = shell_pgid;
            None
        }
    }
}

fn open_redirection(path: &str, output: bool, append: bool) -> Result<usize, i64> {
    if !output {
        return sys::openat(sys::AT_FDCWD, path, sys::O_RDONLY, 0);
    }
    let mut flags = sys::O_WRONLY | sys::O_CREAT;
    flags |= if append { sys::O_APPEND } else { sys::O_TRUNC };
    sys::openat(sys::AT_FDCWD, path, flags, 0o666)
}

fn child_exec(
    pipeline: &Pipeline,
    index: usize,
    pipes: &[(usize, usize)],
    barrier_read: usize,
    barrier_write: usize,
    env: &[String],
) -> ! {
    let _ = sys::close(barrier_write);
    let mut token = [0u8; 1];
    match sys::read(barrier_read, &mut token) {
        Ok(1) => {}
        _ => sys::exit_group(125),
    }
    let _ = sys::close(barrier_read);

    if index > 0 && sys::dup2(pipes[index - 1].0, 0).is_err() {
        sys::exit_group(126);
    }
    if index + 1 < pipeline.commands.len() && sys::dup2(pipes[index].1, 1).is_err() {
        sys::exit_group(126);
    }

    let command = &pipeline.commands[index];
    if let Some(path) = command.input.as_deref() {
        match open_redirection(path, false, false) {
            Ok(opened) => {
                if sys::dup2(opened, 0).is_err() {
                    sys::exit_group(126);
                }
                let _ = sys::close(opened);
            }
            Err(error) => {
                write(
                    2,
                    &format!("iron-shell: {path}: {}\n", sys::strerror(error)),
                );
                sys::exit_group(126);
            }
        }
    }
    if let Some((path, append)) = command.output.as_ref() {
        match open_redirection(path, true, *append) {
            Ok(opened) => {
                if sys::dup2(opened, 1).is_err() {
                    sys::exit_group(126);
                }
                let _ = sys::close(opened);
            }
            Err(error) => {
                write(
                    2,
                    &format!("iron-shell: {path}: {}\n", sys::strerror(error)),
                );
                sys::exit_group(126);
            }
        }
    }
    if let Some((path, append)) = command.error.as_ref() {
        match open_redirection(path, true, *append) {
            Ok(opened) => {
                if sys::dup2(opened, 2).is_err() {
                    sys::exit_group(126);
                }
                let _ = sys::close(opened);
            }
            Err(error) => {
                write(
                    2,
                    &format!("iron-shell: {path}: {}\n", sys::strerror(error)),
                );
                sys::exit_group(126);
            }
        }
    }

    for &(read_fd, write_fd) in pipes {
        let _ = sys::close(read_fd);
        let _ = sys::close(write_fd);
    }

    let _ = sys::sigaction(sys::SIGTSTP, 0, 0);
    let _ = sys::sigaction(sys::SIGTTIN, 0, 0);
    let _ = sys::sigaction(sys::SIGTTOU, 0, 0);
    let arguments: Vec<&str> = command.args.iter().map(String::as_str).collect();
    let environment: Vec<&str> = env.iter().map(String::as_str).collect();
    let executable = &command.args[0];
    if executable.contains('/') {
        let error = sys::execve(executable, &arguments, &environment);
        write(
            2,
            &format!("iron-shell: {executable}: {}\n", sys::strerror(error)),
        );
        sys::exit_group(if error == sys::ENOENT { 127 } else { 126 });
    }
    let path = env
        .iter()
        .find_map(|value| value.strip_prefix("PATH="))
        .unwrap_or("/bin");
    for directory in path.split(':') {
        let candidate = if directory.is_empty() {
            format!("./{executable}")
        } else {
            format!("{}/{}", directory.trim_end_matches('/'), executable)
        };
        let error = sys::execve(&candidate, &arguments, &environment);
        if error != sys::ENOENT {
            write(
                2,
                &format!("iron-shell: {executable}: {}\n", sys::strerror(error)),
            );
            sys::exit_group(if error == sys::EACCES { 126 } else { 127 });
        }
    }
    write(2, &format!("iron-shell: {executable}: command not found\n"));
    sys::exit_group(127)
}

fn selected_job(command: &Command, jobs: &[Job]) -> Option<usize> {
    if jobs.is_empty() {
        return None;
    }
    let Some(argument) = command.args.get(1) else {
        return Some(jobs.len() - 1);
    };
    let id = argument.trim_start_matches('%').parse::<usize>().ok()?;
    jobs.iter().position(|job| job.id == id)
}

fn next_job_id(jobs: &[Job]) -> usize {
    jobs.iter()
        .map(|job| job.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

/// Waits until every member exits or at least one member reports a stop.
/// A continued event is consumed and waiting continues.
fn wait_job(job: &mut Job) -> Result<bool, i64> {
    while let Some(&pid) = job.pids.first() {
        match sys::waitpid(pid, WUNTRACED | WCONTINUED) {
            Ok((_, 0xffff)) => {
                job.stopped = false;
            }
            Ok((_, status)) if status & 0xff == 0x7f => {
                job.stopped = true;
                job.status = 128 + (status & 0x7f);
                return Ok(true);
            }
            Ok((_, status)) => {
                job.status = exit_status(status);
                job.pids.remove(0);
            }
            Err(sys::ECHILD) => {
                job.pids.remove(0);
            }
            Err(sys::EINTR) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

fn foreground_job(
    index: usize,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
) -> Result<(), i64> {
    let mut job = jobs.remove(index);
    if let Err(error) = sys::tcsetpgrp(0, job.pgid) {
        jobs.push(job);
        return Err(error);
    }
    if job.stopped
        && let Some(modes) = job.terminal_modes
        && let Err(error) = sys::tcsetattr(0, &modes)
    {
        let _ = sys::tcsetpgrp(0, shell_pgid);
        if let Some(shell_modes) = shell_modes.as_ref() {
            let _ = sys::tcsetattr(0, shell_modes);
        }
        jobs.push(job);
        return Err(error);
    }
    // Always resume after foregrounding. A fresh WUNTRACED event may not yet
    // have reached reap_jobs, so `job.stopped` can lag the kernel's state.
    if let Err(error) = sys::kill(-(job.pgid as isize), sys::SIGCONT) {
        let _ = sys::tcsetpgrp(0, shell_pgid);
        if let Some(modes) = shell_modes.as_ref() {
            let _ = sys::tcsetattr(0, modes);
        }
        jobs.push(job);
        return Err(error);
    }
    job.stopped = false;

    let stopped = wait_job(&mut job);
    if matches!(stopped, Ok(true)) {
        job.terminal_modes = sys::tcgetattr(0).ok();
    }
    let foreground_restore = sys::tcsetpgrp(0, shell_pgid);
    let modes_restore = shell_modes
        .as_ref()
        .map_or(Ok(()), |modes| sys::tcsetattr(0, modes));
    match stopped {
        Ok(true) => {
            write(1, &format!("[{}] Stopped {}\n", job.id, job.command));
            jobs.push(job);
            foreground_restore.and(modes_restore)
        }
        Ok(false) => foreground_restore.and(modes_restore),
        Err(error) => {
            jobs.push(job);
            let _ = foreground_restore;
            let _ = modes_restore;
            Err(error)
        }
    }
}

fn reap_jobs(jobs: &mut Vec<Job>) {
    let mut index = 0;
    while index < jobs.len() {
        let mut child = 0;
        while child < jobs[index].pids.len() {
            let pid = jobs[index].pids[child];
            match sys::waitpid(pid, WNOHANG | WUNTRACED | WCONTINUED) {
                Ok((0, _)) | Err(sys::EINTR) => child += 1,
                Ok((_, 0xffff)) => {
                    if jobs[index].stopped {
                        jobs[index].stopped = false;
                        write(
                            1,
                            &format!("[{}] Continued {}\n", jobs[index].id, jobs[index].command),
                        );
                    }
                    child += 1;
                }
                Ok((_, status)) if status & 0xff == 0x7f => {
                    if !jobs[index].stopped {
                        jobs[index].stopped = true;
                        write(
                            1,
                            &format!("[{}] Stopped {}\n", jobs[index].id, jobs[index].command),
                        );
                    }
                    child += 1;
                }
                Ok((_, _)) | Err(sys::ECHILD) | Err(_) => {
                    jobs[index].pids.remove(child);
                }
            }
        }
        if jobs[index].pids.is_empty() {
            write(
                1,
                &format!("[{}] Done {}\n", jobs[index].id, jobs[index].command),
            );
            jobs.remove(index);
        } else {
            index += 1;
        }
    }
}

fn run_pipeline(
    pipeline: &Pipeline,
    env: &[String],
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
) -> Result<i32, i64> {
    let count = pipeline.commands.len();
    if count == 0 {
        return Ok(0);
    }
    let mut pipes = Vec::new();
    for _ in 1..count {
        match sys::pipe2(0) {
            Ok(pair) => pipes.push(pair),
            Err(error) => {
                for &(read_fd, write_fd) in &pipes {
                    let _ = sys::close(read_fd);
                    let _ = sys::close(write_fd);
                }
                return Err(error);
            }
        }
    }
    let (barrier_read, barrier_write) = match sys::pipe2(0) {
        Ok(pair) => pair,
        Err(error) => {
            for &(read_fd, write_fd) in &pipes {
                let _ = sys::close(read_fd);
                let _ = sys::close(write_fd);
            }
            return Err(error);
        }
    };

    let mut children = Vec::new();
    let mut process_group = 0usize;
    for index in 0..count {
        match sys::fork() {
            Ok(0) => child_exec(pipeline, index, &pipes, barrier_read, barrier_write, env),
            Ok(pid) if pid > 0 => {
                let pid = pid as usize;
                if process_group == 0 {
                    process_group = pid;
                }
                if let Err(error) = sys::setpgid(pid as isize, process_group as isize) {
                    diagnostic(&format!("setpgid: {}", sys::strerror(error)));
                    let _ = sys::kill(pid as isize, sys::SIGTERM);
                    for &child in &children {
                        let _ = sys::kill(child, sys::SIGTERM);
                    }
                    for child in children
                        .iter()
                        .copied()
                        .chain(core::iter::once(pid as isize))
                    {
                        let _ = sys::waitpid(child, 0);
                    }
                    let _ = sys::close(barrier_read);
                    let _ = sys::close(barrier_write);
                    for &(read_fd, write_fd) in &pipes {
                        let _ = sys::close(read_fd);
                        let _ = sys::close(write_fd);
                    }
                    return Err(error);
                }
                children.push(pid as isize);
            }
            Ok(_) => return Err(sys::ECHILD),
            Err(error) => {
                for &child in &children {
                    let _ = sys::kill(child, sys::SIGTERM);
                }
                let _ = sys::close(barrier_read);
                let _ = sys::close(barrier_write);
                for &(read_fd, write_fd) in &pipes {
                    let _ = sys::close(read_fd);
                    let _ = sys::close(write_fd);
                }
                return Err(error);
            }
        }
    }

    let _ = sys::close(barrier_read);
    for &(read_fd, write_fd) in &pipes {
        let _ = sys::close(read_fd);
        let _ = sys::close(write_fd);
    }

    if !pipeline.background {
        // Standard input may be a pipe (desktop terminal windows): without a
        // terminal there is no foreground group to hand over (ENOTTY = 25).
        match sys::tcsetpgrp(0, process_group) {
            Ok(()) | Err(25) => {}
            Err(error) => return Err(error),
        }
    }
    let release = vec![1u8; count];
    let release_result = sys::write_all(barrier_write, &release);
    let _ = sys::close(barrier_write);
    release_result?;

    let command = pipeline
        .commands
        .iter()
        .map(|command| command.args.join(" "))
        .collect::<Vec<_>>()
        .join(" | ");

    if pipeline.background {
        if jobs.len() < MAX_JOBS {
            let id = next_job_id(jobs);
            jobs.push(Job {
                id,
                pgid: process_group,
                pids: children,
                command,
                stopped: false,
                status: 0,
                terminal_modes: None,
            });
        } else {
            for child in children {
                let _ = sys::kill(child, sys::SIGTERM);
                let _ = sys::waitpid(child, 0);
            }
            return Err(sys::EAGAIN);
        }
        let id = jobs.last().map_or(0, |job| job.id);
        write(1, &format!("[{id}] {process_group}\n"));
        return Ok(0);
    }

    let mut job = Job {
        id: next_job_id(jobs),
        pgid: process_group,
        pids: children,
        command,
        stopped: false,
        status: 0,
        terminal_modes: None,
    };
    let wait_result = wait_job(&mut job);
    if matches!(wait_result, Ok(true)) {
        job.terminal_modes = sys::tcgetattr(0).ok();
    }
    let restore_result = sys::tcsetpgrp(0, shell_pgid);
    let modes_restore = shell_modes
        .as_ref()
        .map_or(Ok(()), |modes| sys::tcsetattr(0, modes));
    let stopped = match wait_result {
        Ok(stopped) => stopped,
        Err(error) => {
            let _ = restore_result;
            let _ = modes_restore;
            return Err(error);
        }
    };
    // No terminal (pipe input): nothing to restore (ENOTTY = 25).
    match restore_result {
        Ok(()) | Err(25) => {}
        Err(error) => return Err(error),
    }
    modes_restore?;
    let status = job.status;
    if stopped {
        if jobs.len() >= MAX_JOBS {
            for child in &job.pids {
                let _ = sys::kill(*child, sys::SIGTERM);
            }
            return Err(sys::EAGAIN);
        }
        write(1, &format!("[{}] Stopped {}\n", job.id, job.command));
        jobs.push(job);
    }
    Ok(status)
}

/// Exit status of a raw wait4 status word.
fn exit_status(status: i32) -> i32 {
    let signal = status & 0x7f;
    if signal == 0 {
        (status >> 8) & 0xff
    } else {
        128 + signal
    }
}

fn run_item(
    pipeline: &Pipeline,
    env: &mut Vec<String>,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
    last_status: &mut i32,
    positional: &[String],
) -> i32 {
    if pipeline.commands.len() == 1
        && !pipeline.background
        && let Some(result) = builtin(
            &pipeline.commands[0],
            env,
            shell_pgid,
            shell_modes,
            jobs,
            last_status,
            positional,
        )
    {
        return if result { 0 } else { 1 };
    }
    match run_pipeline(pipeline, env, shell_pgid, shell_modes, jobs) {
        Ok(status) => status,
        Err(error) => {
            diagnostic(sys::strerror(error));
            1
        }
    }
}

/// Splits a command line at top-level `;`, `&&` and `||`, leaving quotes and
/// escapes intact. Each segment carries the connector that follows it.
fn split_list(line: &str) -> Vec<(&str, Connector)> {
    let bytes = line.as_bytes();
    let mut segments = Vec::new();
    let mut start = 0usize;
    let mut quote = 0u8;
    let mut escaped = false;
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if escaped {
            escaped = false;
            index += 1;
            continue;
        }
        if quote != 0 {
            if byte == quote {
                quote = 0;
            } else if byte == b'\\' && quote == b'"' {
                escaped = true;
            }
            index += 1;
            continue;
        }
        match byte {
            b'\\' => escaped = true,
            b'\'' | b'"' => quote = byte,
            b';' => {
                segments.push((&line[start..index], Connector::Always));
                index += 1;
                start = index;
                continue;
            }
            b'&' if bytes.get(index + 1) == Some(&b'&') => {
                segments.push((&line[start..index], Connector::And));
                index += 2;
                start = index;
                continue;
            }
            b'|' if bytes.get(index + 1) == Some(&b'|') => {
                segments.push((&line[start..index], Connector::Or));
                index += 2;
                start = index;
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    segments.push((&line[start..], Connector::Always));
    segments
}

/// Runs one command line: expansions first, then a list of pipelines joined by
/// `;`, `&&` and `||`. `last_status` is what `$?` reads.
fn execute(
    line: &str,
    env: &mut Vec<String>,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
    last_status: &mut i32,
    positional: &[String],
) {
    let mut status = *last_status;
    let mut pending = Connector::Always;
    for (text, connector) in split_list(line) {
        let text = text.trim();
        if text.is_empty() {
            pending = connector;
            continue;
        }
        if (pending == Connector::And && status != 0) || (pending == Connector::Or && status == 0) {
            pending = connector;
            continue;
        }
        let tokens = match tokenize(text, env, status, positional, sys::getpid()) {
            Ok(tokens) => tokens,
            Err(error) => {
                diagnostic(error);
                status = 2;
                pending = connector;
                continue;
            }
        };
        let pipeline = match parse(tokens) {
            Ok(pipeline) => pipeline,
            Err(error) => {
                diagnostic(error);
                status = 2;
                pending = connector;
                continue;
            }
        };
        status = run_item(
            &pipeline,
            env,
            shell_pgid,
            shell_modes,
            jobs,
            last_status,
            positional,
        );
        pending = connector;
    }
    *last_status = status;
}

const INCOMPLETE: &str = "incomplete command";

/// Statements, each with what joins it to the next.
type Block = Vec<(Item, Connector)>;

/// A control-flow statement. Simple commands keep their original source text
/// so expansion happens when the statement runs, not when it is parsed.
enum Item {
    Simple(String),
    If {
        branches: Vec<(Block, Block)>,
        otherwise: Option<Block>,
    },
    While {
        condition: Block,
        body: Block,
        until: bool,
    },
    For {
        name: String,
        words: String,
        body: Block,
    },
    Case {
        word: String,
        arms: Vec<(Vec<String>, Block)>,
    },
    Break,
    Continue,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Flow {
    Normal,
    Break,
    Continue,
}

/// Lexer for the control-flow grammar. Words keep quotes, escapes and `$`
/// untouched; the pipeline tokenizer expands them at execution time.
#[derive(Debug)]
enum Raw {
    Word(String),
    Op(&'static str),
}

fn lex_raw(text: &str) -> Result<Vec<Raw>, &'static str> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut word: Vec<u8> = Vec::new();
    let mut index = 0;
    macro_rules! flush {
        () => {
            if !word.is_empty() {
                let text = core::str::from_utf8(&word).map_err(|_| "input is not valid UTF-8")?;
                tokens.push(Raw::Word(text.to_string()));
                word.clear();
            }
        };
    }
    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b' ' | b'\t' | b'\r' => {
                flush!();
                index += 1;
            }
            b'\n' => {
                flush!();
                tokens.push(Raw::Op("\n"));
                index += 1;
            }
            b'#' if word.is_empty() => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'\'' | b'"' => {
                let quote = byte;
                word.push(quote);
                index += 1;
                while index < bytes.len() && bytes[index] != quote {
                    if quote == b'"' && bytes[index] == b'\\' && index + 1 < bytes.len() {
                        word.push(bytes[index]);
                        index += 1;
                    }
                    word.push(bytes[index]);
                    index += 1;
                }
                if index >= bytes.len() {
                    return Err(INCOMPLETE);
                }
                word.push(quote);
                index += 1;
            }
            b'\\' => {
                word.push(byte);
                index += 1;
                if index >= bytes.len() {
                    return Err(INCOMPLETE);
                }
                word.push(bytes[index]);
                index += 1;
            }
            b';' => {
                flush!();
                if bytes.get(index + 1) == Some(&b';') {
                    tokens.push(Raw::Op(";;"));
                    index += 2;
                } else {
                    tokens.push(Raw::Op(";"));
                    index += 1;
                }
            }
            b'&' => {
                flush!();
                if bytes.get(index + 1) == Some(&b'&') {
                    tokens.push(Raw::Op("&&"));
                    index += 2;
                } else {
                    tokens.push(Raw::Op("&"));
                    index += 1;
                }
            }
            b'|' => {
                flush!();
                if bytes.get(index + 1) == Some(&b'|') {
                    tokens.push(Raw::Op("||"));
                    index += 2;
                } else {
                    tokens.push(Raw::Op("|"));
                    index += 1;
                }
            }
            b'<' => {
                flush!();
                tokens.push(Raw::Op("<"));
                index += 1;
            }
            b'>' => {
                flush!();
                if bytes.get(index + 1) == Some(&b'>') {
                    tokens.push(Raw::Op(">>"));
                    index += 2;
                } else {
                    tokens.push(Raw::Op(">"));
                    index += 1;
                }
            }
            b'2' if word.is_empty() && bytes.get(index + 1) == Some(&b'>') => {
                tokens.push(Raw::Op("2>"));
                index += 2;
            }
            b'(' => {
                flush!();
                tokens.push(Raw::Op("("));
                index += 1;
            }
            b')' => {
                flush!();
                tokens.push(Raw::Op(")"));
                index += 1;
            }
            _ => {
                word.push(byte);
                index += 1;
            }
        }
    }
    flush!();
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Raw>,
    index: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Raw> {
        self.tokens.get(self.index)
    }

    fn eof(&self) -> bool {
        self.index >= self.tokens.len()
    }

    fn at_word(&self, keyword: &str) -> bool {
        matches!(self.peek(), Some(Raw::Word(word)) if word == keyword)
    }

    fn skip_separators(&mut self) {
        while matches!(self.peek(), Some(Raw::Op(";")) | Some(Raw::Op("\n"))) {
            self.index += 1;
        }
    }

    fn expect_word(&mut self, keyword: &str) -> Result<(), &'static str> {
        self.skip_separators();
        if self.at_word(keyword) {
            self.index += 1;
            Ok(())
        } else if self.eof() {
            Err(INCOMPLETE)
        } else {
            Err("expected a reserved word")
        }
    }

    fn take_word(&mut self) -> Result<String, &'static str> {
        match self.peek() {
            Some(Raw::Word(_)) => {
                let Some(Raw::Word(word)) = self.tokens.get(self.index) else {
                    unreachable!()
                };
                let word = word.clone();
                self.index += 1;
                Ok(word)
            }
            _ if self.eof() => Err(INCOMPLETE),
            _ => Err("expected a word"),
        }
    }

    fn parse_program(&mut self) -> Result<Block, &'static str> {
        let program = self.parse_list(&[])?;
        if !self.eof() {
            return Err("unexpected token");
        }
        Ok(program)
    }

    fn parse_list(&mut self, stop: &[&str]) -> Result<Block, &'static str> {
        let mut statements = Vec::new();
        loop {
            self.skip_separators();
            if self.eof() {
                if !stop.is_empty() {
                    return Err(INCOMPLETE);
                }
                break;
            }
            if stop.iter().any(|keyword| self.at_word(keyword)) {
                break;
            }
            if matches!(self.peek(), Some(Raw::Op(";;"))) {
                break;
            }
            let item = self.parse_item()?;
            let connector = match self.peek() {
                Some(Raw::Op("&&")) => {
                    self.index += 1;
                    Connector::And
                }
                Some(Raw::Op("||")) => {
                    self.index += 1;
                    Connector::Or
                }
                Some(Raw::Op(";")) | Some(Raw::Op("\n")) => {
                    self.index += 1;
                    Connector::Always
                }
                Some(Raw::Op(";;")) => {
                    statements.push((item, Connector::Always));
                    break;
                }
                _ => Connector::Always,
            };
            statements.push((item, connector));
        }
        Ok(statements)
    }

    fn parse_item(&mut self) -> Result<Item, &'static str> {
        let keyword = match self.peek() {
            Some(Raw::Word(word)) => word.clone(),
            Some(Raw::Op(_)) => return Err("unexpected operator"),
            None => return Err(INCOMPLETE),
        };
        match keyword.as_str() {
            "if" => self.parse_if(),
            "while" => self.parse_while(false),
            "until" => self.parse_while(true),
            "for" => self.parse_for(),
            "case" => self.parse_case(),
            "break" => {
                self.index += 1;
                Ok(Item::Break)
            }
            "continue" => {
                self.index += 1;
                Ok(Item::Continue)
            }
            "then" | "elif" | "else" | "fi" | "do" | "done" | "esac" | "in" => {
                Err("unexpected reserved word")
            }
            _ => self.parse_simple(),
        }
    }

    fn parse_simple(&mut self) -> Result<Item, &'static str> {
        let mut text = String::new();
        loop {
            match self.peek() {
                None => break,
                Some(Raw::Op(";" | "\n" | "&&" | "||" | ";;")) => break,
                Some(Raw::Word(word)) => {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(word);
                    self.index += 1;
                }
                Some(Raw::Op(operator)) => {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(operator);
                    self.index += 1;
                }
            }
        }
        if text.is_empty() {
            return Err("expected a command");
        }
        Ok(Item::Simple(text))
    }

    fn parse_if(&mut self) -> Result<Item, &'static str> {
        self.index += 1;
        let condition = self.parse_list(&["then"])?;
        self.expect_word("then")?;
        let body = self.parse_list(&["elif", "else", "fi"])?;
        let mut branches = alloc::vec![(condition, body)];
        let mut otherwise = None;
        loop {
            self.skip_separators();
            if self.at_word("elif") {
                self.index += 1;
                let condition = self.parse_list(&["then"])?;
                self.expect_word("then")?;
                let body = self.parse_list(&["elif", "else", "fi"])?;
                branches.push((condition, body));
                continue;
            }
            if self.at_word("else") {
                self.index += 1;
                otherwise = Some(self.parse_list(&["fi"])?);
            }
            break;
        }
        self.expect_word("fi")?;
        Ok(Item::If {
            branches,
            otherwise,
        })
    }

    fn parse_while(&mut self, until: bool) -> Result<Item, &'static str> {
        self.index += 1;
        let condition = self.parse_list(&["do"])?;
        self.expect_word("do")?;
        let body = self.parse_list(&["done"])?;
        self.expect_word("done")?;
        Ok(Item::While {
            condition,
            body,
            until,
        })
    }

    fn parse_for(&mut self) -> Result<Item, &'static str> {
        self.index += 1;
        let name = self.take_word()?;
        if name == "in" || name == "do" {
            return Err("expected a variable name after 'for'");
        }
        let mut words = String::new();
        if self.at_word("in") {
            self.index += 1;
            loop {
                match self.peek() {
                    Some(Raw::Op(";" | "\n")) | None => break,
                    Some(Raw::Word(word)) if word == "do" => break,
                    Some(Raw::Word(word)) => {
                        if !words.is_empty() {
                            words.push(' ');
                        }
                        words.push_str(word);
                        self.index += 1;
                    }
                    Some(Raw::Op(_)) => return Err("unexpected operator in 'for' list"),
                }
            }
        }
        self.skip_separators();
        self.expect_word("do")?;
        let body = self.parse_list(&["done"])?;
        self.expect_word("done")?;
        Ok(Item::For { name, words, body })
    }

    fn parse_case(&mut self) -> Result<Item, &'static str> {
        self.index += 1;
        let word = self.take_word()?;
        self.skip_separators();
        self.expect_word("in")?;
        let mut arms = Vec::new();
        loop {
            self.skip_separators();
            if self.eof() {
                return Err(INCOMPLETE);
            }
            if self.at_word("esac") {
                self.index += 1;
                break;
            }
            let mut patterns = Vec::new();
            loop {
                match self.peek() {
                    Some(Raw::Word(pattern)) => {
                        patterns.push(pattern.clone());
                        self.index += 1;
                    }
                    _ if self.eof() => return Err(INCOMPLETE),
                    _ => return Err("expected a case pattern"),
                }
                match self.peek() {
                    Some(Raw::Op("|")) => self.index += 1,
                    Some(Raw::Op(")")) => {
                        self.index += 1;
                        break;
                    }
                    _ if self.eof() => return Err(INCOMPLETE),
                    _ => return Err("expected ')' after a case pattern"),
                }
            }
            let body = self.parse_list(&["esac"])?;
            if matches!(self.peek(), Some(Raw::Op(";;"))) {
                self.index += 1;
            }
            arms.push((patterns, body));
        }
        Ok(Item::Case { word, arms })
    }
}

fn parse_program(text: &str) -> Result<Block, &'static str> {
    let mut parser = Parser {
        tokens: lex_raw(text)?,
        index: 0,
    };
    parser.parse_program()
}

fn set_variable(env: &mut Vec<String>, name: &str, value: &str) {
    let assignment = format!("{name}={value}");
    if let Some(index) = env
        .iter()
        .position(|old| old.split('=').next() == Some(name))
    {
        env[index] = assignment;
    } else if env.len() < MAX_ARGS {
        env.push(assignment);
    }
}

fn expand_words(text: &str, env: &[String], status: i32, positional: &[String]) -> Vec<String> {
    match tokenize(text, env, status, positional, sys::getpid()) {
        Ok(tokens) => tokens
            .into_iter()
            .filter_map(|token| match token {
                Token::Word(word) => Some(word),
                Token::Operator(_) => None,
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn expand_one_word(text: &str, env: &[String], status: i32, positional: &[String]) -> String {
    expand_words(text, env, status, positional)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// Shell pattern matching for `case`: `*`, `?`, bracket classes and escapes.
fn pattern_matches(pattern: &str, text: &str) -> bool {
    fn class_matches(class: &[char], ch: char) -> (bool, usize) {
        let mut index = 0;
        let mut negate = false;
        if class.first() == Some(&'!') || class.first() == Some(&'^') {
            negate = true;
            index = 1;
        }
        let mut matched = false;
        while index < class.len() {
            if index + 2 < class.len() && class[index + 1] == '-' {
                if class[index] <= ch && ch <= class[index + 2] {
                    matched = true;
                }
                index += 3;
            } else {
                if class[index] == ch {
                    matched = true;
                }
                index += 1;
            }
        }
        (matched != negate, index)
    }

    fn go(pattern: &[char], text: &[char]) -> bool {
        let Some(&first) = pattern.first() else {
            return text.is_empty();
        };
        match first {
            '*' => go(&pattern[1..], text) || (!text.is_empty() && go(pattern, &text[1..])),
            '?' => !text.is_empty() && go(&pattern[1..], &text[1..]),
            '[' => {
                let Some(end) = pattern.iter().position(|&ch| ch == ']') else {
                    return !text.is_empty() && text[0] == '[' && go(&pattern[1..], &text[1..]);
                };
                if end == 1 {
                    return !text.is_empty() && text[0] == '[' && go(&pattern[1..], &text[1..]);
                }
                if text.is_empty() {
                    return false;
                }
                let (matched, _) = class_matches(&pattern[1..end], text[0]);
                matched && go(&pattern[end + 1..], &text[1..])
            }
            '\\' if pattern.len() > 1 => {
                !text.is_empty() && text[0] == pattern[1] && go(&pattern[2..], &text[1..])
            }
            ch => !text.is_empty() && text[0] == ch && go(&pattern[1..], &text[1..]),
        }
    }

    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    go(&pattern, &text)
}

fn run_statements(
    statements: &[(Item, Connector)],
    env: &mut Vec<String>,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
    last_status: &mut i32,
    positional: &[String],
) -> Flow {
    let mut pending = Connector::Always;
    for (item, connector) in statements {
        if (pending == Connector::And && *last_status != 0)
            || (pending == Connector::Or && *last_status == 0)
        {
            pending = *connector;
            continue;
        }
        let flow = run_statement(
            item,
            env,
            shell_pgid,
            shell_modes,
            jobs,
            last_status,
            positional,
        );
        pending = *connector;
        if flow != Flow::Normal {
            return flow;
        }
    }
    Flow::Normal
}

fn run_statement(
    item: &Item,
    env: &mut Vec<String>,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
    last_status: &mut i32,
    positional: &[String],
) -> Flow {
    match item {
        Item::Simple(text) => {
            execute(
                text,
                env,
                shell_pgid,
                shell_modes,
                jobs,
                last_status,
                positional,
            );
            Flow::Normal
        }
        Item::Break => Flow::Break,
        Item::Continue => Flow::Continue,
        Item::If {
            branches,
            otherwise,
        } => {
            for (condition, body) in branches {
                let _ = run_statements(
                    condition,
                    env,
                    shell_pgid,
                    shell_modes,
                    jobs,
                    last_status,
                    positional,
                );
                if *last_status == 0 {
                    return run_statements(
                        body,
                        env,
                        shell_pgid,
                        shell_modes,
                        jobs,
                        last_status,
                        positional,
                    );
                }
            }
            if let Some(body) = otherwise {
                return run_statements(
                    body,
                    env,
                    shell_pgid,
                    shell_modes,
                    jobs,
                    last_status,
                    positional,
                );
            }
            *last_status = 0;
            Flow::Normal
        }
        Item::While {
            condition,
            body,
            until,
        } => {
            loop {
                let _ = run_statements(
                    condition,
                    env,
                    shell_pgid,
                    shell_modes,
                    jobs,
                    last_status,
                    positional,
                );
                let truth = *last_status == 0;
                if truth == *until {
                    break;
                }
                match run_statements(
                    body,
                    env,
                    shell_pgid,
                    shell_modes,
                    jobs,
                    last_status,
                    positional,
                ) {
                    Flow::Break => break,
                    Flow::Continue | Flow::Normal => {}
                }
            }
            Flow::Normal
        }
        Item::For { name, words, body } => {
            let values = expand_words(words, env, *last_status, positional);
            for value in values {
                set_variable(env, name, &value);
                match run_statements(
                    body,
                    env,
                    shell_pgid,
                    shell_modes,
                    jobs,
                    last_status,
                    positional,
                ) {
                    Flow::Break => break,
                    Flow::Continue | Flow::Normal => {}
                }
            }
            Flow::Normal
        }
        Item::Case { word, arms } => {
            let value = expand_one_word(word, env, *last_status, positional);
            for (patterns, body) in arms {
                if patterns
                    .iter()
                    .any(|pattern| pattern_matches(pattern, &value))
                {
                    return run_statements(
                        body,
                        env,
                        shell_pgid,
                        shell_modes,
                        jobs,
                        last_status,
                        positional,
                    );
                }
            }
            *last_status = 0;
            Flow::Normal
        }
    }
}

pub fn main() -> i32 {
    let shell_pgid = sys::getpgrp().unwrap_or(sys::getpid());
    let shell_modes = sys::tcgetattr(0).ok();
    let _ = sys::sigaction(2, on_sigint as *const () as usize, 0);
    let _ = sys::sigaction(sys::SIGTSTP, 1, 0);
    let _ = sys::sigaction(sys::SIGTTIN, 1, 0);
    let _ = sys::sigaction(sys::SIGTTOU, 1, 0);
    let mut environment = vec![String::from("PATH=/bin")];
    let mut jobs: Vec<Job> = Vec::new();
    let mut last_status = 0i32;
    let positional = if iron_rt::arg(1).is_some() {
        positional_arguments(2)
    } else {
        Vec::new()
    };
    if let Some(script) = iron_rt::arg(1) {
        if let Err(error) = run_script(
            script,
            &mut environment,
            shell_pgid,
            shell_modes,
            &mut jobs,
            &mut last_status,
            &positional,
        ) {
            diagnostic(&format!("{script}: {}", sys::strerror(error)));
            return 126;
        }
        return 0;
    }
    write(1, "IRON OS user shell\nType 'help' for commands.\n");
    let mut pending: Vec<u8> = Vec::new();
    let home = (0..)
        .map_while(iron_rt::env)
        .find_map(|entry| entry.strip_prefix("HOME="))
        .unwrap_or("/root");
    environment.push(format!("HOME={home}"));
    let mut history = shell_modes
        .is_some()
        .then(|| editor::History::load(Some(format!("{}/.iron_history", home))));
    loop {
        reap_jobs(&mut jobs);
        if let (Some(history), Some(modes)) = (history.as_mut(), shell_modes.as_ref()) {
            let prompt = if pending.is_empty() {
                fancy_prompt(&environment, last_status)
            } else {
                String::from("> ")
            };
            let context = context(&environment);
            match editor::read_line(modes, &prompt, history, &context) {
                Ok(editor::Input::Line(line)) => {
                    pending.extend_from_slice(line.as_bytes());
                    pending.push(b'\n');
                }
                Ok(editor::Input::Interrupted) => {
                    pending.clear();
                    last_status = 130;
                    continue;
                }
                Ok(editor::Input::Eof) => return last_status,
                Err(error) => {
                    diagnostic(&format!("read: {}", sys::strerror(error)));
                    return 1;
                }
            }
        } else {
            if pending.is_empty() {
                prompt();
            } else {
                write(1, "> ");
            }
            let mut buffer = [0u8; MAX_LINE];
            let count = match sys::read(0, &mut buffer) {
                Ok(0) => return 0,
                Ok(count) => count,
                Err(sys::EINTR) => {
                    INTERRUPTED.store(false, Ordering::SeqCst);
                    pending.clear();
                    write(1, "\n");
                    continue;
                }
                Err(error) => {
                    diagnostic(&format!("read: {}", sys::strerror(error)));
                    continue;
                }
            };
            let end = buffer[..count]
                .iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(count);
            pending.extend_from_slice(&buffer[..end]);
            pending.push(b'\n');
        }
        let text = match core::str::from_utf8(&pending) {
            Ok(text) => text,
            Err(_) => {
                diagnostic("input is not valid UTF-8");
                pending.clear();
                continue;
            }
        };
        match parse_program(text) {
            Ok(program) => {
                if let Some(history) = history.as_mut() {
                    history.add(text);
                }
                pending.clear();
                let _ = run_statements(
                    &program,
                    &mut environment,
                    shell_pgid,
                    shell_modes,
                    &mut jobs,
                    &mut last_status,
                    &positional,
                );
            }
            // Keep reading: the construct (quote, if, for...) is unfinished.
            Err(INCOMPLETE) => {}
            Err(error) => {
                diagnostic(error);
                pending.clear();
                last_status = 2;
            }
        }
    }
}
