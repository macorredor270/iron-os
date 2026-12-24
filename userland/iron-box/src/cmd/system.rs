//! System tools.

use super::files;
use super::text::opts;
use super::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub fn environment() -> Vec<&'static str> {
    iron_rt::envs().filter(|e| !e.is_empty()).collect()
}

pub fn lookup_env<'a>(env: &[&'a str], name: &str) -> Option<&'a str> {
    env.iter()
        .find_map(|e| e.strip_prefix(name)?.strip_prefix('='))
}

/// The program `name` means: itself with a `/`, else the first in `PATH`.
pub fn program(name: &str, env: &[&str]) -> Option<String> {
    if name.contains('/') {
        return Some(String::from(name));
    }
    let path = lookup_env(env, "PATH").unwrap_or("/bin:/usr/bin");
    path.split(':')
        .map(|d| files::join(if d.is_empty() { "." } else { d }, name))
        .find(|p| {
            files::stat(p).is_ok_and(|s| files::kind(&s) != sys::S_IFDIR && s.mode & 0o111 != 0)
        })
}

/// Replaces this process; only returns (with 126 or 127) on failure.
pub fn exec(cmd: &str, argv: &[&str], env: &[&str]) -> i32 {
    let Some(path) = program(argv[0], env) else {
        warn(cmd, &format!("{}: no encontrado", argv[0]));
        return 127;
    };
    let e = sys::execve_all(&path, argv, env);
    fail(cmd, &path, e);
    if e == sys::ENOENT { 127 } else { 126 }
}

/// Exit status of a finished child, as a shell reports it.
pub fn exit_code(status: i32) -> i32 {
    if status & 0x7f == 0 {
        status >> 8 & 0xff
    } else {
        128 + (status & 0x7f)
    }
}

/// Runs a program and returns its exit status.
pub fn spawn(cmd: &str, argv: &[&str]) -> i32 {
    match sys::fork() {
        Ok(0) => sys::exit_group(exec(cmd, argv, &environment())),
        Ok(pid) => match sys::waitpid(pid, 0) {
            Ok((_, status)) => exit_code(status),
            Err(e) => fail(cmd, "waitpid", e),
        },
        Err(e) => fail(cmd, "fork", e),
    }
}

pub fn xargs(a: &[&str]) -> i32 {
    let o = opts!(a, "+n:0r");
    let base: Vec<&str> = if o.args.is_empty() {
        ["echo"].to_vec()
    } else {
        o.args.clone()
    };
    let max = match o.get(b'n').map(|n| number(a[0], n)) {
        Some(Ok(n)) if n > 0 => n as usize,
        Some(_) => return 2,
        None => usize::MAX,
    };
    let mut status = 0;
    let mut pending: Vec<String> = Vec::new();
    let mut bytes = 0;
    let ran = core::cell::Cell::new(false);
    let mut run = |pending: &mut Vec<String>| {
        let mut argv = base.clone();
        argv.extend(pending.iter().map(String::as_str));
        match spawn(a[0], &argv) {
            0 => {}
            127 => status = 127,
            _ => status = 123,
        }
        pending.clear();
        ran.set(true);
    };
    // shortcut: no quote processing; words split on blanks (or NUL with -0).
    let code = each_input(a[0], &[], |_, input| {
        let mut word = Vec::new();
        loop {
            let b = input.byte();
            let end = b.is_none_or(|c| {
                if o.has(b'0') {
                    c == 0
                } else {
                    c.is_ascii_whitespace()
                }
            });
            if !end {
                word.extend(b);
                continue;
            }
            if !word.is_empty() {
                bytes += word.len() + 1;
                pending.push(text(&word));
                word.clear();
                // Stay well under the kernel's argument size limit.
                if pending.len() >= max || bytes >= 32 * 1024 {
                    run(&mut pending);
                    bytes = 0;
                }
            }
            if b.is_none() {
                break;
            }
        }
    });
    if !pending.is_empty() || (!ran.get() && !o.has(b'r')) {
        run(&mut pending);
    }
    if code != 0 { code } else { status }
}

pub fn which(a: &[&str]) -> i32 {
    let o = opts!(a, "");
    let env = environment();
    let mut out = Out::new();
    let mut status = i32::from(o.args.is_empty());
    for name in &o.args {
        match program(name, &env).filter(|p| files::stat(p).is_ok()) {
            Some(p) => out.line(p.as_bytes()),
            None => status = 1,
        }
    }
    out.finish(a[0], status)
}

/// `test` expressions: `-o` over `-a` over `!`, parentheses, unary and binary.
pub fn condition(w: &[&str], at: &mut usize, level: u8) -> Option<bool> {
    if level < 2 {
        let joiner = ["-o", "-a"][usize::from(level)];
        let mut value = condition(w, at, level + 1)?;
        while w.get(*at) == Some(&joiner) {
            *at += 1;
            let right = condition(w, at, level + 1)?;
            value = if level == 0 {
                value || right
            } else {
                value && right
            };
        }
        return Some(value);
    }
    let first = *w.get(*at)?;
    *at += 1;
    // A binary operator wins, so `test "$x" = !` works.
    if let (Some(&op), Some(&right)) = (w.get(*at), w.get(*at + 1)) {
        let numbers = || {
            Some((
                first.trim().parse::<i64>().ok()?,
                right.trim().parse::<i64>().ok()?,
            ))
        };
        let value = match op {
            "=" | "==" => Some(first == right),
            "!=" => Some(first != right),
            "-eq" => Some(numbers().map(|(l, r)| l == r)?),
            "-ne" => Some(numbers().map(|(l, r)| l != r)?),
            "-lt" => Some(numbers().map(|(l, r)| l < r)?),
            "-le" => Some(numbers().map(|(l, r)| l <= r)?),
            "-gt" => Some(numbers().map(|(l, r)| l > r)?),
            "-ge" => Some(numbers().map(|(l, r)| l >= r)?),
            _ => None,
        };
        if value.is_some() {
            *at += 2;
            return value;
        }
    }
    match first {
        "!" if *at < w.len() => condition(w, at, 2).map(|v| !v),
        "(" if *at < w.len() => {
            let value = condition(w, at, 0)?;
            (w.get(*at) == Some(&")")).then(|| {
                *at += 1;
                value
            })
        }
        "-n" | "-z" | "-e" | "-f" | "-d" | "-L" | "-h" | "-s" | "-r" | "-w" | "-x" | "-c"
            if *at < w.len() =>
        {
            let operand = w[*at];
            *at += 1;
            let st = if matches!(first, "-L" | "-h") {
                files::lstat(operand)
            } else {
                files::stat(operand)
            };
            Some(match (first, st) {
                ("-n", _) => !operand.is_empty(),
                ("-z", _) => operand.is_empty(),
                (_, Err(_)) => false,
                ("-f", Ok(s)) => files::kind(&s) == sys::S_IFREG,
                ("-d", Ok(s)) => files::kind(&s) == sys::S_IFDIR,
                ("-c", Ok(s)) => files::kind(&s) == sys::S_IFCHR,
                ("-L" | "-h", Ok(s)) => files::kind(&s) == sys::S_IFLNK,
                ("-s", Ok(s)) => s.size > 0,
                ("-x", Ok(s)) => s.mode & 0o111 != 0,
                _ => true,
            })
        }
        _ => Some(!first.is_empty()),
    }
}

pub fn test(a: &[&str]) -> i32 {
    let mut words = &a[1..];
    if a[0].ends_with('[') {
        let Some(rest) = words.strip_suffix(&["]"]) else {
            warn(a[0], "falta ]");
            return 2;
        };
        words = rest;
    }
    if words.is_empty() {
        return 1;
    }
    let mut at = 0;
    match condition(words, &mut at, 0) {
        Some(value) if at == words.len() => i32::from(!value),
        _ => {
            warn(a[0], "expresión no válida");
            2
        }
    }
}

pub fn ayuda(a: &[&str]) -> i32 {
    let mut out = Out::new();
    for (own, std, _, help) in TOOLS {
        out.line(format!("{own:<14}{std:<10}{help}").as_bytes());
    }
    out.finish(a[0], 0)
}
