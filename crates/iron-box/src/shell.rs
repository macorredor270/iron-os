#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use iron_rt::sys;

iron_rt::entry!(main);

const MAX_LINE: usize = 1024;
const MAX_COMMANDS: usize = 8;
const MAX_ARGS: usize = 16;
const MAX_JOBS: usize = 16;
const WNOHANG: usize = 1;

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
    pgid: usize,
    pids: Vec<isize>,
    command: String,
}

fn write(fd: usize, text: &str) {
    let _ = sys::write_all(fd, text.as_bytes());
}

fn diagnostic(text: &str) {
    write(2, "iron-shell: ");
    write(2, text);
    write(2, "\n");
}

fn tokenize(line: &str) -> Result<Vec<Token>, &'static str> {
    let bytes = line.as_bytes();
    let mut tokens = Vec::new();
    let mut word = Vec::new();
    let mut quote = 0u8;
    let mut escaped = false;
    let mut index = 0;

    let flush = |word: &mut Vec<u8>, tokens: &mut Vec<Token>| -> Result<(), &'static str> {
        if word.is_empty() {
            return Ok(());
        }
        let bytes = core::mem::take(word);
        let text = String::from_utf8(bytes).map_err(|_| "invalid UTF-8")?;
        tokens.push(Token::Word(text));
        Ok(())
    };

    while index < bytes.len() {
        let byte = bytes[index];
        if escaped {
            word.push(byte);
            escaped = false;
            index += 1;
            continue;
        }
        if quote != 0 {
            if byte == quote {
                quote = 0;
            } else if byte == b'\\' && quote == b'"' {
                escaped = true;
            } else {
                word.push(byte);
            }
            index += 1;
            continue;
        }
        match byte {
            b'\\' => escaped = true,
            b'\'' | b'"' => quote = byte,
            b' ' | b'\t' | b'\r' | b'\n' => flush(&mut word, &mut tokens)?,
            b'2' if word.is_empty() && bytes.get(index + 1) == Some(&b'>') => {
                flush(&mut word, &mut tokens)?;
                index += 1;
                if bytes.get(index + 1) == Some(&b'>') {
                    return Err("append redirection for stderr is not supported");
                }
                tokens.push(Token::Operator(Operator::Error));
            }
            b'|' | b'<' | b'>' | b'&' => {
                flush(&mut word, &mut tokens)?;
                let operator = match byte {
                    b'|' => Operator::Pipe,
                    b'<' => Operator::Input,
                    b'>' if bytes.get(index + 1) == Some(&b'>') => {
                        index += 1;
                        Operator::Append
                    }
                    b'>' => Operator::Output,
                    b'&' => Operator::Background,
                    _ => unreachable!(),
                };
                tokens.push(Token::Operator(operator));
            }
            _ => word.push(byte),
        }
        index += 1;
    }
    if escaped || quote != 0 {
        return Err("unterminated quote or escape");
    }
    flush(&mut word, &mut tokens)?;
    Ok(tokens)
}

fn parse(tokens: Vec<Token>) -> Result<Option<Pipeline>, &'static str> {
    if tokens.is_empty() {
        return Ok(None);
    }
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
                if iter.peek().is_some() {
                    return Err("'&' must be the final token");
                }
                pipeline.background = true;
            }
        }
    }
    if command.args.is_empty() {
        if pipeline.commands.is_empty() {
            return Err("empty command");
        }
        return Err("pipeline ends with an operator");
    }
    pipeline.commands.push(command);
    Ok(Some(pipeline))
}

fn cwd() -> String {
    let mut buffer = [0u8; 256];
    match sys::getcwd(&mut buffer) {
        Ok(count) => {
            let end = buffer[..count].iter().position(|&b| b == 0).unwrap_or(count);
            core::str::from_utf8(&buffer[..end]).unwrap_or("/").to_string()
        }
        Err(_) => "/".to_string(),
    }
}

fn prompt() {
    write(1, "\x1b[1;36miron\x1b[0m ");
    write(1, &cwd());
    write(1, " $ ");
}

fn builtin(
    command: &Command,
    env: &mut Vec<String>,
    shell_pgid: usize,
    jobs: &[Job],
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
            let code = command.args.get(1).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
            sys::exit_group(code);
        }
        "export" => {
            for variable in command.args.iter().skip(1) {
                if !variable.contains('=') {
                    diagnostic("export requires NAME=VALUE");
                    return Some(false);
                }
                if let Some(index) = env.iter().position(|old| old.split('=').next() == variable.split('=').next()) {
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
            for job in jobs {
                write(1, &format!("[running] {} {}\n", job.pgid, job.command));
            }
            Some(true)
        }
        "help" => {
            write(1, "Builtins: cd exit export jobs help\nPipelines: cmd | cmd; redirections: < > >> 2>; background: &\n");
            write(1, "External programs are resolved from PATH (default /bin). Ctrl-C targets the foreground process group.\n");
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

    if index > 0 {
        if sys::dup2(pipes[index - 1].0, 0).is_err() {
            sys::exit_group(126);
        }
    }
    if index + 1 < pipeline.commands.len() {
        if sys::dup2(pipes[index].1, 1).is_err() {
            sys::exit_group(126);
        }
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
                write(2, &format!("iron-shell: {path}: {}\n", sys::strerror(error)));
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
                write(2, &format!("iron-shell: {path}: {}\n", sys::strerror(error)));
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
                write(2, &format!("iron-shell: {path}: {}\n", sys::strerror(error)));
                sys::exit_group(126);
            }
        }
    }

    for &(read_fd, write_fd) in pipes {
        let _ = sys::close(read_fd);
        let _ = sys::close(write_fd);
    }

    let arguments: Vec<&str> = command.args.iter().map(String::as_str).collect();
    let environment: Vec<&str> = env.iter().map(String::as_str).collect();
    let executable = &command.args[0];
    if executable.contains('/') {
        let error = sys::execve(executable, &arguments, &environment);
        write(2, &format!("iron-shell: {executable}: {}\n", sys::strerror(error)));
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
            write(2, &format!("iron-shell: {executable}: {}\n", sys::strerror(error)));
            sys::exit_group(if error == sys::EACCES { 126 } else { 127 });
        }
    }
    write(2, &format!("iron-shell: {executable}: command not found\n"));
    sys::exit_group(127)
}

fn reap_jobs(jobs: &mut Vec<Job>) {
    let mut index = 0;
    while index < jobs.len() {
        let mut child = 0;
        while child < jobs[index].pids.len() {
            match sys::waitpid(jobs[index].pids[child], WNOHANG) {
                Ok((0, _)) | Err(sys::EINTR) => child += 1,
                Ok((_, _)) | Err(sys::ECHILD) | Err(_) => {
                    jobs[index].pids.remove(child);
                }
            }
        }
        if jobs[index].pids.is_empty() {
            write(1, &format!("[done] {} {}\n", jobs[index].pgid, jobs[index].command));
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
            Ok(0) => child_exec(
                pipeline,
                index,
                &pipes,
                barrier_read,
                barrier_write,
                env,
            ),
            Ok(pid) if pid > 0 => {
                let pid = pid as usize;
                if process_group == 0 {
                    process_group = pid;
                }
                if let Err(error) = sys::setpgid(pid as isize, process_group as isize) {
                    diagnostic(&format!("setpgid: {}", sys::strerror(error)));
                    let _ = sys::kill(pid as isize, sys::SIGTERM);
                    for &child in &children {
                        let _ = sys::kill(child, sys::SIGTERM as usize);
                    }
                    for child in children.iter().copied().chain(core::iter::once(pid as isize)) {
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
        sys::tcsetpgrp(0, process_group)?;
    }
    let release = vec![1u8; count];
    let release_result = sys::write_all(barrier_write, &release);
    let _ = sys::close(barrier_write);
    release_result?;

    if pipeline.background {
        if jobs.len() < MAX_JOBS {
            let command = pipeline
                .commands
                .iter()
                .map(|command| command.args.join(" "))
                .collect::<Vec<_>>()
                .join(" | ");
            jobs.push(Job {
                pgid: process_group,
                pids: children,
                command,
            });
        } else {
            for child in children {
                let _ = sys::kill(child, sys::SIGTERM);
                let _ = sys::waitpid(child, 0);
            }
            return Err(sys::EAGAIN);
        }
        write(1, &format!("[background] {}\n", process_group));
        return Ok(0);
    }

    let mut last_status = 0;
    for child in children {
        loop {
            match sys::waitpid(child, 0) {
                Ok((_, status)) => {
                    last_status = if status & 0x7f == 0 {
                        (status >> 8) & 0xff
                    } else {
                        128 + (status & 0x7f)
                    };
                    break;
                }
                Err(sys::EINTR) => continue,
                Err(error) => {
                    let _ = sys::tcsetpgrp(0, shell_pgid);
                    return Err(error);
                }
            }
        }
    }
    let _ = sys::tcsetpgrp(0, shell_pgid);
    Ok(last_status)
}

fn execute(line: &str, env: &mut Vec<String>, shell_pgid: usize, jobs: &mut Vec<Job>) {
    let tokens = match tokenize(line) {
        Ok(tokens) => tokens,
        Err(error) => {
            diagnostic(error);
            return;
        }
    };
    let pipeline = match parse(tokens) {
        Ok(Some(pipeline)) => pipeline,
        Ok(None) => return,
        Err(error) => {
            diagnostic(error);
            return;
        }
    };
    if pipeline.commands.len() == 1 && !pipeline.background {
        if let Some(result) = builtin(&pipeline.commands[0], env, shell_pgid, jobs) {
            let _ = result;
            return;
        }
    }
    match run_pipeline(&pipeline, env, shell_pgid, jobs) {
        Ok(_) => {}
        Err(error) => diagnostic(&sys::strerror(error).to_string()),
    }
}

fn main() -> i32 {
    let shell_pgid = sys::getpgrp().unwrap_or(sys::getpid());
    let _ = sys::sigaction(2, on_sigint as *const () as usize, 0);
    let mut environment = vec![String::from("PATH=/bin")];
    let mut jobs: Vec<Job> = Vec::new();
    write(1, "IRON OS user shell\nType 'help' for commands.\n");
    loop {
        reap_jobs(&mut jobs);
        prompt();
        let mut buffer = [0u8; MAX_LINE];
        let count = match sys::read(0, &mut buffer) {
            Ok(0) => return 0,
            Ok(count) => count,
            Err(sys::EINTR) => {
                INTERRUPTED.store(false, Ordering::SeqCst);
                write(1, "\n");
                continue;
            }
            Err(error) => {
                diagnostic(&format!("read: {}", sys::strerror(error)));
                continue;
            }
        };
        let end = buffer[..count].iter().position(|&byte| byte == b'\n').unwrap_or(count);
        let line = match core::str::from_utf8(&buffer[..end]) {
            Ok(line) => line,
            Err(_) => {
                diagnostic("input is not valid UTF-8");
                continue;
            }
        };
        execute(line, &mut environment, shell_pgid, &mut jobs);
    }
}
