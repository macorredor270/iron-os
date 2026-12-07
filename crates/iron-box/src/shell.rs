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

fn prompt() {
    write(1, "\x1b[1;36miron\x1b[0m ");
    write(1, &cwd());
    write(1, " $ ");
}

/// Reads and executes a bounded shell script in the current shell process.
/// This preserves built-in state such as cd and export. Syntax is the same
/// single-command/pipeline grammar accepted by the interactive prompt.
fn run_script(
    path: &str,
    env: &mut Vec<String>,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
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
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        execute(line, env, shell_pgid, shell_modes, jobs);
        reap_jobs(jobs);
    }
    Ok(())
}

fn builtin(
    command: &Command,
    env: &mut Vec<String>,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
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
            if let Err(error) = run_script(path, env, shell_pgid, shell_modes, jobs) {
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
                "Builtins: cd exit export jobs fg bg help\nPipelines: cmd | cmd; redirections: < > >> 2>; background: &\n",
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
            Ok((_, status)) if status == 0xffff => {
                job.stopped = false;
            }
            Ok((_, status)) if status & 0xff == 0x7f => {
                job.stopped = true;
                return Ok(true);
            }
            Ok(_) | Err(sys::ECHILD) => {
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
    if job.stopped {
        if let Some(modes) = job.terminal_modes {
            if let Err(error) = sys::tcsetattr(0, &modes) {
                let _ = sys::tcsetpgrp(0, shell_pgid);
                if let Some(shell_modes) = shell_modes.as_ref() {
                    let _ = sys::tcsetattr(0, shell_modes);
                }
                jobs.push(job);
                return Err(error);
            }
        }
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
                Ok((_, status)) if status == 0xffff => {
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
                        let _ = sys::kill(child, sys::SIGTERM as usize);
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
    Ok(0)
}

fn execute(
    line: &str,
    env: &mut Vec<String>,
    shell_pgid: usize,
    shell_modes: Option<sys::Termios>,
    jobs: &mut Vec<Job>,
) {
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
        if let Some(result) = builtin(&pipeline.commands[0], env, shell_pgid, shell_modes, jobs) {
            let _ = result;
            return;
        }
    }
    match run_pipeline(&pipeline, env, shell_pgid, shell_modes, jobs) {
        Ok(_) => {}
        Err(error) => diagnostic(&sys::strerror(error).to_string()),
    }
}

fn main() -> i32 {
    let shell_pgid = sys::getpgrp().unwrap_or(sys::getpid());
    let shell_modes = sys::tcgetattr(0).ok();
    let _ = sys::sigaction(2, on_sigint as *const () as usize, 0);
    let _ = sys::sigaction(sys::SIGTSTP, 1, 0);
    let _ = sys::sigaction(sys::SIGTTIN, 1, 0);
    let _ = sys::sigaction(sys::SIGTTOU, 1, 0);
    let mut environment = vec![String::from("PATH=/bin")];
    let mut jobs: Vec<Job> = Vec::new();
    if let Some(script) = iron_rt::arg(1) {
        if let Err(error) = run_script(script, &mut environment, shell_pgid, shell_modes, &mut jobs)
        {
            diagnostic(&format!("{script}: {}", sys::strerror(error)));
            return 126;
        }
        return 0;
    }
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
        let end = buffer[..count]
            .iter()
            .position(|&byte| byte == b'\n')
            .unwrap_or(count);
        let line = match core::str::from_utf8(&buffer[..end]) {
            Ok(line) => line,
            Err(_) => {
                diagnostic("input is not valid UTF-8");
                continue;
            }
        };
        execute(line, &mut environment, shell_pgid, shell_modes, &mut jobs);
    }
}
