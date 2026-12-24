//! System tools.

use super::text::opts;
use super::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Looks `name` up in /bin unless it already has a `/`.
fn program(name: &str) -> String {
    if name.contains('/') {
        String::from(name)
    } else {
        format!("/bin/{name}")
    }
}

/// Runs a program and returns its exit status.
// shortcut: the child gets an empty environment; pass it on once iron-rt exposes envp.
fn spawn(cmd: &str, argv: &[&str]) -> i32 {
    let path = program(argv[0]);
    match sys::fork() {
        Ok(0) => {
            let e = sys::execve(&path, argv, &[]);
            fail(cmd, &path, e.abs());
            sys::exit_group(127)
        }
        Ok(pid) => match sys::waitpid(pid, 0) {
            Ok((_, status)) if status & 0x7f == 0 => status >> 8 & 0xff,
            Ok((_, status)) => 128 + (status & 0x7f),
            Err(e) => fail(cmd, "waitpid", e),
        },
        Err(e) => fail(cmd, "fork", e),
    }
}

pub fn xargs(a: &[&str]) -> i32 {
    let o = opts!(a, "+n:0r");
    // `execve` takes at most 16 arguments.
    let base: Vec<&str> = if o.args.is_empty() {
        ["echo"].to_vec()
    } else {
        o.args.clone()
    };
    let room = 16usize.saturating_sub(base.len());
    let max = match o.get(b'n').map(|n| number(a[0], n)) {
        Some(Ok(n)) if n > 0 => (n as usize).min(room),
        Some(_) => return 2,
        None => room,
    };
    if room == 0 {
        warn(a[0], "demasiados argumentos");
        return 2;
    }
    let mut status = 0;
    let mut pending: Vec<String> = Vec::new();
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
                pending.push(text(&word));
                word.clear();
                if pending.len() == max {
                    run(&mut pending);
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

pub fn ayuda(a: &[&str]) -> i32 {
    let mut out = Out::new();
    for (own, std, _, help) in TOOLS {
        out.line(format!("{own:<14}{std:<10}{help}").as_bytes());
    }
    out.finish(a[0], 0)
}
