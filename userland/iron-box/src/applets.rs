//! Multi-call user-space utilities (`ironbox`) for IRON OS.
//!
//! All commands operate purely through [`SysEnv`] so they compile for bare-metal
//! Linux targets (`iron-rt`) and can be exhaustively unit tested on the host PC.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_rt::sys::{self, S_IFCHR, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG, Stat};

pub const APPLETS: &[&str] = &[
    "ls", "cat", "echo", "pwd", "mkdir", "rmdir", "rm", "mv", "ln", "touch", "stat", "uname",
    "true", "false", "poweroff", "reboot",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirEntry {
    pub name: String,
    pub kind: u8,
}

#[derive(Clone, Debug, Default)]
pub struct SysInfo {
    pub sysname: String,
    pub nodename: String,
    pub release: String,
    pub version: String,
    pub machine: String,
}

/// Abstract OS surface so commands run identically over syscalls or test VFS.
pub trait SysEnv {
    fn write_stdout(&mut self, bytes: &[u8]);
    fn write_stderr(&mut self, bytes: &[u8]);
    fn read_stdin(&mut self, buf: &mut [u8]) -> Result<usize, i64>;
    fn is_tty(&self) -> bool;

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, i64>;
    fn stat(&self, path: &str, follow: bool) -> Result<Stat, i64>;
    fn readlink(&self, path: &str) -> Result<String, i64>;
    fn readdir(&self, path: &str) -> Result<Vec<DirEntry>, i64>;
    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), i64>;
    fn rmdir(&mut self, path: &str) -> Result<(), i64>;
    fn unlink(&mut self, path: &str) -> Result<(), i64>;
    fn rename(&mut self, old: &str, new: &str) -> Result<(), i64>;
    fn symlink(&mut self, target: &str, linkpath: &str) -> Result<(), i64>;
    fn touch(&mut self, path: &str, create: bool) -> Result<(), i64>;
    fn getcwd(&self) -> Result<String, i64>;
    fn uname(&self) -> Result<SysInfo, i64>;
    /// reboot(2) with this command word.
    fn reboot(&mut self, command: u32) -> Result<(), i64>;
}

fn out(env: &mut dyn SysEnv, text: &str) {
    env.write_stdout(text.as_bytes());
}

fn err(env: &mut dyn SysEnv, cmd: &str, target: &str, code: i64) {
    let msg = format!("{cmd}: {target}: {}\n", sys::strerror(code));
    env.write_stderr(msg.as_bytes());
}

fn err_msg(env: &mut dyn SysEnv, msg: &str) {
    env.write_stderr(msg.as_bytes());
}

fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/";
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

fn join_path(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Dispatches `argv` by `argv[0]` basename (or `argv[1]` when invoked as `ironbox`/`busybox`).
pub fn dispatch(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    if args.is_empty() {
        return list_applets(env);
    }
    let name = basename(args[0]);
    if matches!(name, "ironbox" | "busybox") {
        if args.len() < 2 || matches!(args[1], "--help" | "--list") {
            return list_applets(env);
        }
        return dispatch(env, &args[1..]);
    }
    match name {
        "ls" => cmd_ls(env, &args[1..]),
        "cat" => cmd_cat(env, &args[1..]),
        "echo" => cmd_echo(env, &args[1..]),
        "pwd" => cmd_pwd(env),
        "mkdir" => cmd_mkdir(env, &args[1..]),
        "rmdir" => cmd_rmdir(env, &args[1..]),
        "rm" => cmd_rm(env, &args[1..]),
        "mv" => cmd_mv(env, &args[1..]),
        "ln" => cmd_ln(env, &args[1..]),
        "touch" => cmd_touch(env, &args[1..]),
        "stat" => cmd_stat(env, &args[1..]),
        "uname" => cmd_uname(env, &args[1..]),
        "true" => 0,
        "false" => 1,
        "poweroff" | "reboot" => {
            let command = if name == "reboot" {
                0x0123_4567
            } else {
                0x4321_fedc
            };
            match env.reboot(command) {
                Ok(()) => 0,
                Err(code) => {
                    err(env, name, "", code);
                    1
                }
            }
        }
        _ => {
            err_msg(env, &format!("{name}: applet not found\n"));
            127
        }
    }
}

fn list_applets(env: &mut dyn SysEnv) -> i32 {
    out(env, "IRON OS ironbox — applets:\n  ");
    for (idx, name) in APPLETS.iter().enumerate() {
        if idx > 0 {
            out(env, " ");
        }
        out(env, name);
    }
    out(env, "\n");
    0
}

// --- ls ---

fn char_width(ch: char) -> usize {
    let cp = ch as u32;
    if matches!(
        cp,
        0x0300..=0x036f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f
    ) {
        0
    } else if matches!(
        cp,
        0x1100..=0x115f
            | 0x2e80..=0x303e
            | 0x3040..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe10..=0xfe19
            | 0xfe30..=0xfe6f
            | 0xff00..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f300..=0x1faff
            | 0x20000..=0x2fffd
            | 0x30000..=0x3fffd
    ) {
        2
    } else {
        1
    }
}

fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

fn mode_string(mode: u32) -> String {
    let mut s = String::with_capacity(10);
    s.push(match mode & S_IFMT {
        S_IFDIR => 'd',
        S_IFLNK => 'l',
        S_IFCHR => 'c',
        _ => '-',
    });
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    if mode & 0o1000 != 0 {
        s.pop();
        s.push('t');
    }
    s
}

fn mode_colour(mode: u32, tty: bool) -> &'static str {
    if !tty {
        return "";
    }
    match mode & S_IFMT {
        S_IFDIR => "\x1b[1;94m",
        S_IFLNK => "\x1b[1;96m",
        S_IFCHR => "\x1b[1;93m",
        S_IFREG if mode & 0o111 != 0 => "\x1b[1;92m",
        _ => "",
    }
}

struct LsItem {
    display_name: String,
    full_path: String,
    stat: Stat,
}

fn cmd_ls(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    let mut all = false;
    let mut long = false;
    let mut one = false;
    let mut paths: Vec<&str> = Vec::new();
    let mut opts_done = false;
    for &arg in args {
        if !opts_done && arg == "--" {
            opts_done = true;
            continue;
        }
        if !opts_done && arg.starts_with('-') && arg.len() > 1 {
            for ch in arg[1..].chars() {
                match ch {
                    'a' => all = true,
                    'l' => long = true,
                    '1' => one = true,
                    _ => {
                        err_msg(env, &format!("ls: invalid option -- '{ch}'\n"));
                        return 1;
                    }
                }
            }
        } else {
            paths.push(arg);
        }
    }
    if paths.is_empty() {
        paths.push(".");
    }

    let mut status = 0;
    let many = paths.len() > 1;
    let tty = env.is_tty();

    for (idx, &path) in paths.iter().enumerate() {
        // Without `-l`, follow symlinks to check if target is a directory;
        // with `-l`, lstat first so symlinks without trailing `/` list themselves.
        let follow = !long || path.ends_with('/');
        let st = match env.stat(path, follow) {
            Ok(st) => st,
            Err(code) => {
                err(env, "ls", path, code);
                status = 1;
                continue;
            }
        };

        let mut items = Vec::new();
        if (st.mode & S_IFMT) == S_IFDIR {
            let entries = match env.readdir(path) {
                Ok(entries) => entries,
                Err(code) => {
                    err(env, "ls", path, code);
                    status = 1;
                    continue;
                }
            };
            for entry in entries {
                if !all && entry.name.starts_with('.') {
                    continue;
                }
                let full_path = join_path(path, &entry.name);
                if let Ok(entry_stat) = env.stat(&full_path, false) {
                    items.push(LsItem {
                        display_name: entry.name,
                        full_path,
                        stat: entry_stat,
                    });
                }
            }
            items.sort_by(|a, b| {
                let rank = |n: &str| match n {
                    "." => 0u8,
                    ".." => 1,
                    _ => 2,
                };
                rank(&a.display_name)
                    .cmp(&rank(&b.display_name))
                    .then_with(|| a.display_name.cmp(&b.display_name))
            });
        } else {
            items.push(LsItem {
                display_name: String::from(path),
                full_path: String::from(path),
                stat: st,
            });
        }

        if many && (st.mode & S_IFMT) == S_IFDIR {
            if idx > 0 {
                out(env, "\n");
            }
            out(env, &format!("{path}:\n"));
        }

        if long {
            for item in &items {
                let st = item.stat;
                let size_col = if (st.mode & S_IFMT) == S_IFCHR {
                    format!("{:>4},{:>4}", st.rdev >> 8, st.rdev & 0xff)
                } else {
                    format!("{:>9}", st.size)
                };
                let col = mode_colour(st.mode, tty);
                let reset = if col.is_empty() { "" } else { "\x1b[0m" };
                out(
                    env,
                    &format!(
                        "{} {:>2} root root {} {}{}{}",
                        mode_string(st.mode),
                        st.links,
                        size_col,
                        col,
                        item.display_name,
                        reset
                    ),
                );
                if (st.mode & S_IFMT) == S_IFLNK
                    && let Ok(target) = env.readlink(&item.full_path)
                {
                    out(env, &format!(" -> {target}"));
                }
                out(env, "\n");
            }
        } else if one {
            for item in &items {
                let col = mode_colour(item.stat.mode, tty);
                let reset = if col.is_empty() { "" } else { "\x1b[0m" };
                out(env, &format!("{col}{}{reset}\n", item.display_name));
            }
        } else if !items.is_empty() {
            let widths: Vec<usize> = items
                .iter()
                .map(|i| display_width(&i.display_name))
                .collect();
            let cell = widths.iter().max().copied().unwrap_or(1) + 2;
            let per_row = (80 / cell).max(1);
            let rows = items.len().div_ceil(per_row);
            for row in 0..rows {
                let mut col_idx = 0;
                while let Some(index) = Some(row + col_idx * rows).filter(|&i| i < items.len()) {
                    let item = &items[index];
                    let col = mode_colour(item.stat.mode, tty);
                    let reset = if col.is_empty() { "" } else { "\x1b[0m" };
                    out(env, col);
                    out(env, &item.display_name);
                    out(env, reset);
                    col_idx += 1;
                    let last = col_idx == per_row || row + col_idx * rows >= items.len();
                    if last {
                        break;
                    }
                    for _ in widths[index]..cell {
                        out(env, " ");
                    }
                }
                out(env, "\n");
            }
        }
    }
    status
}

// --- cat ---

fn cmd_cat(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    if args.is_empty() {
        let mut buf = [0u8; 1024];
        loop {
            match env.read_stdin(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => env.write_stdout(&buf[..n]),
            }
        }
        return 0;
    }
    let mut status = 0;
    for &path in args {
        if path == "-" {
            let mut buf = [0u8; 1024];
            loop {
                match env.read_stdin(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => env.write_stdout(&buf[..n]),
                }
            }
            continue;
        }
        match env.read_file(path) {
            Ok(data) => {
                env.write_stdout(&data);
                if data.last().is_some_and(|&b| b != b'\n') {
                    out(env, "\n");
                }
            }
            Err(code) => {
                err(env, "cat", path, code);
                status = 1;
            }
        }
    }
    status
}

// --- echo ---

fn cmd_echo(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    let mut newline = true;
    let mut start = 0;
    if args.first().copied() == Some("-n") {
        newline = false;
        start = 1;
    }
    for (idx, &arg) in args[start..].iter().enumerate() {
        if idx > 0 {
            out(env, " ");
        }
        out(env, arg);
    }
    if newline {
        out(env, "\n");
    }
    0
}

// --- pwd ---

fn cmd_pwd(env: &mut dyn SysEnv) -> i32 {
    match env.getcwd() {
        Ok(path) => {
            out(env, &format!("{path}\n"));
            0
        }
        Err(code) => {
            err(env, "pwd", ".", code);
            1
        }
    }
}

// --- mkdir ---

fn mkdir_parents(env: &mut dyn SysEnv, path: &str, mode: u32) -> Result<(), i64> {
    let mut current = if path.starts_with('/') {
        String::from("/")
    } else {
        String::new()
    };
    for part in path.split('/').filter(|p| !p.is_empty()) {
        if current.is_empty() {
            current.push_str(part);
        } else if current == "/" {
            current.push_str(part);
        } else {
            current.push('/');
            current.push_str(part);
        }
        match env.mkdir(&current, mode) {
            Ok(()) => {}
            Err(sys::EEXIST) => {
                let st = env.stat(&current, true)?;
                if (st.mode & S_IFMT) != S_IFDIR {
                    return Err(sys::ENOTDIR);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn cmd_mkdir(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    let mut parents = false;
    let mut paths = Vec::new();
    for &arg in args {
        if arg == "-p" {
            parents = true;
        } else if arg.starts_with('-') && arg.len() > 1 {
            err_msg(env, &format!("mkdir: invalid option '{arg}'\n"));
            return 1;
        } else {
            paths.push(arg);
        }
    }
    if paths.is_empty() {
        err_msg(env, "mkdir: missing operand\n");
        return 1;
    }
    let mut status = 0;
    for path in paths {
        let res = if parents {
            mkdir_parents(env, path, 0o777)
        } else {
            env.mkdir(path, 0o777)
        };
        if let Err(code) = res {
            err(env, "mkdir", path, code);
            status = 1;
        }
    }
    status
}

// --- rmdir ---

fn cmd_rmdir(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    let mut parents = false;
    let mut paths = Vec::new();
    for &arg in args {
        if arg == "-p" {
            parents = true;
        } else if arg.starts_with('-') && arg.len() > 1 {
            err_msg(env, &format!("rmdir: invalid option '{arg}'\n"));
            return 1;
        } else {
            paths.push(arg);
        }
    }
    if paths.is_empty() {
        err_msg(env, "rmdir: missing operand\n");
        return 1;
    }
    let mut status = 0;
    for path in paths {
        if !parents {
            if let Err(code) = env.rmdir(path) {
                err(env, "rmdir", path, code);
                status = 1;
            }
        } else {
            let mut cur = String::from(path.trim_end_matches('/'));
            while !cur.is_empty() {
                if let Err(code) = env.rmdir(&cur) {
                    err(env, "rmdir", &cur, code);
                    status = 1;
                    break;
                }
                match cur.rfind('/') {
                    Some(0) | None => break,
                    Some(idx) => cur.truncate(idx),
                }
            }
        }
    }
    status
}

// --- rm ---

fn remove_recursive(
    env: &mut dyn SysEnv,
    path: &str,
    recursive: bool,
    force: bool,
) -> Result<(), i64> {
    let st = match env.stat(path, false) {
        Ok(st) => st,
        Err(sys::ENOENT) if force => return Ok(()),
        Err(e) => return Err(e),
    };
    if (st.mode & S_IFMT) != S_IFDIR {
        return env.unlink(path);
    }
    if !recursive {
        return Err(sys::EISDIR);
    }
    for entry in env.readdir(path)? {
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        let child = join_path(path, &entry.name);
        remove_recursive(env, &child, true, force)?;
    }
    env.rmdir(path)
}

fn cmd_rm(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    let mut recursive = false;
    let mut force = false;
    let mut paths = Vec::new();
    let mut opts_done = false;
    for &arg in args {
        if !opts_done && arg == "--" {
            opts_done = true;
            continue;
        }
        if !opts_done && arg.starts_with('-') && arg.len() > 1 {
            for ch in arg[1..].chars() {
                match ch {
                    'r' | 'R' => recursive = true,
                    'f' => force = true,
                    _ => {
                        err_msg(env, &format!("rm: invalid option -- '{ch}'\n"));
                        return 1;
                    }
                }
            }
        } else {
            paths.push(arg);
        }
    }
    if paths.is_empty() {
        if force {
            return 0;
        }
        err_msg(env, "rm: missing operand\n");
        return 1;
    }
    let mut status = 0;
    for path in paths {
        if let Err(code) = remove_recursive(env, path, recursive, force) {
            err(env, "rm", path, code);
            status = 1;
        }
    }
    status
}

// --- mv ---

fn cmd_mv(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    let paths: Vec<&str> = args.iter().copied().filter(|a| *a != "-f").collect();
    if paths.len() < 2 {
        err_msg(env, "mv: missing file operand\n");
        return 1;
    }
    let dst = *paths.last().unwrap();
    let sources = &paths[..paths.len() - 1];
    let dst_is_dir = env
        .stat(dst, true)
        .is_ok_and(|st| (st.mode & S_IFMT) == S_IFDIR);
    if sources.len() > 1 && !dst_is_dir {
        err_msg(env, &format!("mv: target '{dst}' is not a directory\n"));
        return 1;
    }
    let mut status = 0;
    for &src in sources {
        let target = if dst_is_dir {
            join_path(dst, basename(src))
        } else {
            String::from(dst)
        };
        if let Err(code) = env.rename(src, &target) {
            err(env, "mv", src, code);
            status = 1;
        }
    }
    status
}

// --- ln ---

fn cmd_ln(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    let mut symbolic = false;
    let mut force = false;
    let mut paths = Vec::new();
    for &arg in args {
        if arg.starts_with('-') && arg.len() > 1 {
            for ch in arg[1..].chars() {
                match ch {
                    's' => symbolic = true,
                    'f' => force = true,
                    _ => {
                        err_msg(env, &format!("ln: invalid option -- '{ch}'\n"));
                        return 1;
                    }
                }
            }
        } else {
            paths.push(arg);
        }
    }
    if paths.is_empty() {
        err_msg(env, "ln: missing file operand\n");
        return 1;
    }
    if !symbolic {
        err_msg(env, "ln: hard links are not supported yet (use ln -s)\n");
        return 1;
    }
    let target = paths[0];
    let link_arg = if paths.len() >= 2 {
        paths[1]
    } else {
        basename(target)
    };
    let linkpath = if env
        .stat(link_arg, true)
        .is_ok_and(|st| (st.mode & S_IFMT) == S_IFDIR)
    {
        join_path(link_arg, basename(target))
    } else {
        String::from(link_arg)
    };
    if force && env.stat(&linkpath, false).is_ok() {
        let _ = env.unlink(&linkpath);
    }
    if let Err(code) = env.symlink(target, &linkpath) {
        err(env, "ln", &linkpath, code);
        return 1;
    }
    0
}

// --- touch ---

fn cmd_touch(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    let mut no_create = false;
    let mut paths = Vec::new();
    for &arg in args {
        if arg == "-c" {
            no_create = true;
        } else if arg.starts_with('-') && arg.len() > 1 {
            err_msg(env, &format!("touch: invalid option '{arg}'\n"));
            return 1;
        } else {
            paths.push(arg);
        }
    }
    if paths.is_empty() {
        err_msg(env, "touch: missing file operand\n");
        return 1;
    }
    let mut status = 0;
    for path in paths {
        if let Err(code) = env.touch(path, !no_create) {
            err(env, "touch", path, code);
            status = 1;
        }
    }
    status
}

// --- stat ---

fn cmd_stat(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    if args.is_empty() {
        err_msg(env, "stat: missing operand\n");
        return 1;
    }
    let mut status = 0;
    for &path in args {
        let st = match env.stat(path, false) {
            Ok(st) => st,
            Err(code) => {
                err(env, "stat", path, code);
                status = 1;
                continue;
            }
        };
        let kind = match st.mode & S_IFMT {
            S_IFDIR => "directory",
            S_IFLNK => "symbolic link",
            S_IFCHR => "character special file",
            _ => "regular file",
        };
        let mut header = format!("  File: {path}");
        if (st.mode & S_IFMT) == S_IFLNK
            && let Ok(target) = env.readlink(path)
        {
            header.push_str(&format!(" -> {target}"));
        }
        let blocks = st.size.div_ceil(512);
        let perms = st.mode & 0o7777;
        out(
            env,
            &format!(
                "{header}\n  Size: {:<10} Blocks: {:<10} IO Block: 4096   {kind}\nInode: {:<11} Links: {}\nAccess: ({:04o}/{})  Uid: ({}/root)  Gid: ({}/root)\n",
                st.size,
                blocks,
                st.ino,
                st.links,
                perms,
                mode_string(st.mode),
                st.uid,
                st.gid
            ),
        );
    }
    status
}

// --- uname ---

fn cmd_uname(env: &mut dyn SysEnv, args: &[&str]) -> i32 {
    let mut sysname = false;
    let mut nodename = false;
    let mut release = false;
    let mut version = false;
    let mut machine = false;
    for &arg in args {
        if !arg.starts_with('-') || arg.len() == 1 {
            err_msg(env, &format!("uname: extra operand '{arg}'\n"));
            return 1;
        }
        for ch in arg[1..].chars() {
            match ch {
                'a' => {
                    sysname = true;
                    nodename = true;
                    release = true;
                    version = true;
                    machine = true;
                }
                's' => sysname = true,
                'n' => nodename = true,
                'r' => release = true,
                'v' => version = true,
                'm' => machine = true,
                _ => {
                    err_msg(env, &format!("uname: invalid option -- '{ch}'\n"));
                    return 1;
                }
            }
        }
    }
    if !(sysname || nodename || release || version || machine) {
        sysname = true;
    }
    let info = match env.uname() {
        Ok(info) => info,
        Err(code) => {
            err(env, "uname", "", code);
            return 1;
        }
    };
    let mut parts = Vec::new();
    if sysname {
        parts.push(info.sysname.as_str());
    }
    if nodename {
        parts.push(info.nodename.as_str());
    }
    if release {
        parts.push(info.release.as_str());
    }
    if version {
        parts.push(info.version.as_str());
    }
    if machine {
        parts.push(info.machine.as_str());
    }
    out(env, &format!("{}\n", parts.join(" ")));
    0
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use alloc::vec;
    use iron_core::vfs::{self, EntryType, FileSystem, Ino, Node, ROOT};

    struct VfsEnv {
        fs: FileSystem,
        cwd: Ino,
        tty: bool,
        stdin: Vec<u8>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    }

    impl VfsEnv {
        fn new() -> Self {
            let mut fs = FileSystem::new(|| 1_000_000_000);
            fs.mkdir_all("/etc", 0o755).unwrap();
            fs.mkdir_all("/tmp", 0o1777).unwrap();
            fs.mkdir_all("/usr/share/iron", 0o755).unwrap();
            fs.write_file("/etc/motd", b"Bienvenido a IRON OS.\n", 0o644)
                .unwrap();
            fs.write_file("/usr/share/iron/README", b"IRON OS\n", 0o644)
                .unwrap();
            fs.symlink(ROOT, "../usr/share/iron/README", "/etc/README")
                .unwrap();
            Self {
                fs,
                cwd: ROOT,
                tty: false,
                stdin: Vec::new(),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }

        fn out_str(&self) -> &str {
            core::str::from_utf8(&self.stdout).unwrap()
        }

        fn err_str(&self) -> &str {
            core::str::from_utf8(&self.stderr).unwrap()
        }

        fn run(&mut self, args: &[&str]) -> i32 {
            self.stdout.clear();
            self.stderr.clear();
            dispatch(self, args)
        }
    }

    fn vfs_stat_to_rt(st: vfs::Stat) -> Stat {
        Stat {
            ino: st.ino,
            mode: st.mode,
            links: st.links,
            uid: st.uid,
            gid: st.gid,
            rdev: st.rdev,
            size: st.size,
            mtime_sec: st.modified / 1_000_000_000,
            mtime_nsec: st.modified % 1_000_000_000,
        }
    }

    impl SysEnv for VfsEnv {
        fn write_stdout(&mut self, bytes: &[u8]) {
            self.stdout.extend_from_slice(bytes);
        }
        fn write_stderr(&mut self, bytes: &[u8]) {
            self.stderr.extend_from_slice(bytes);
        }
        fn read_stdin(&mut self, buf: &mut [u8]) -> Result<usize, i64> {
            let n = buf.len().min(self.stdin.len());
            buf[..n].copy_from_slice(&self.stdin[..n]);
            self.stdin.drain(..n);
            Ok(n)
        }
        fn is_tty(&self) -> bool {
            self.tty
        }
        fn read_file(&mut self, path: &str) -> Result<Vec<u8>, i64> {
            let ino = self.fs.lookup(self.cwd, path, true)?;
            match &self.fs.inode(ino)?.node {
                Node::Directory(_) => return Err(sys::EISDIR),
                Node::Device(_) => return Err(sys::EINVAL),
                _ => {}
            }
            let size = self.fs.stat(ino)?.size as usize;
            let mut buf = vec![0u8; size];
            let n = self.fs.read(ino, 0, &mut buf)?;
            buf.truncate(n);
            Ok(buf)
        }
        fn stat(&self, path: &str, follow: bool) -> Result<Stat, i64> {
            let ino = self.fs.lookup(self.cwd, path, follow)?;
            Ok(vfs_stat_to_rt(self.fs.stat(ino)?))
        }
        fn readlink(&self, path: &str) -> Result<String, i64> {
            let ino = self.fs.lookup(self.cwd, path, false)?;
            Ok(String::from(self.fs.readlink(ino)?))
        }
        fn readdir(&self, path: &str) -> Result<Vec<DirEntry>, i64> {
            let ino = self.fs.lookup(self.cwd, path, true)?;
            let entries = self.fs.entries(ino)?;
            Ok(entries
                .into_iter()
                .map(|e| DirEntry {
                    name: e.name,
                    kind: match e.kind {
                        EntryType::Directory => sys::DT_DIR,
                        EntryType::File => sys::DT_REG,
                        EntryType::Symlink => sys::DT_LNK,
                        EntryType::CharDevice => sys::DT_CHR,
                        EntryType::Socket => sys::DT_SOCK,
                    },
                })
                .collect())
        }
        fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), i64> {
            self.fs.mkdir(self.cwd, path, mode & !0o022)?;
            Ok(())
        }
        fn rmdir(&mut self, path: &str) -> Result<(), i64> {
            self.fs.rmdir(self.cwd, path)
        }
        fn unlink(&mut self, path: &str) -> Result<(), i64> {
            self.fs.unlink(self.cwd, path)
        }
        fn rename(&mut self, old: &str, new: &str) -> Result<(), i64> {
            let abs = |fs: &FileSystem, cwd: Ino, p: &str| -> Result<String, i64> {
                if p.starts_with('/') {
                    Ok(String::from(p))
                } else {
                    Ok(join_path(&fs.path_of(cwd)?, p))
                }
            };
            let o = abs(&self.fs, self.cwd, old)?;
            let n = abs(&self.fs, self.cwd, new)?;
            self.fs.rename(ROOT, &o, &n)
        }
        fn symlink(&mut self, target: &str, linkpath: &str) -> Result<(), i64> {
            self.fs.symlink(self.cwd, target, linkpath)?;
            Ok(())
        }
        fn touch(&mut self, path: &str, create: bool) -> Result<(), i64> {
            match self.fs.lookup(self.cwd, path, true) {
                Ok(_) => Ok(()),
                Err(sys::ENOENT) if create => {
                    self.fs
                        .create(self.cwd, path, Node::File(Vec::new()), 0o644)?;
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        fn getcwd(&self) -> Result<String, i64> {
            self.fs.path_of(self.cwd)
        }
        fn reboot(&mut self, _command: u32) -> Result<(), i64> {
            Err(-1)
        }
        fn uname(&self) -> Result<SysInfo, i64> {
            Ok(SysInfo {
                sysname: String::from("Linux"),
                nodename: String::from("iron"),
                release: String::from("6.1.0-iron"),
                version: String::from("#1 IRON OS"),
                machine: String::from("x86_64"),
            })
        }
    }

    #[test]
    fn ls_cat_echo_pwd_and_multicall() {
        let mut env = VfsEnv::new();
        assert_eq!(env.run(&["pwd"]), 0);
        assert_eq!(env.out_str(), "/\n");

        assert_eq!(env.run(&["/bin/echo", "hola", "ñandú", "😀"]), 0);
        assert_eq!(env.out_str(), "hola ñandú 😀\n");
        assert_eq!(env.run(&["echo", "-n", "sin salto"]), 0);
        assert_eq!(env.out_str(), "sin salto");

        assert_eq!(env.run(&["ironbox", "ls", "-l", "/etc"]), 0);
        assert!(
            env.out_str()
                .contains("-rw-r--r--  1 root root        22 motd\n")
        );
        assert!(
            env.out_str()
                .contains("lrwxrwxrwx  1 root root        24 README -> ../usr/share/iron/README\n")
        );

        assert_eq!(env.run(&["ls", "-a", "/etc"]), 0);
        assert!(env.out_str().contains(".       ..      README  motd"));

        env.stdin = b"desde stdin\n".to_vec();
        assert_eq!(env.run(&["cat"]), 0);
        assert_eq!(env.out_str(), "desde stdin\n");

        assert_eq!(env.run(&["ironbox", "--list"]), 0);
        assert!(env.out_str().contains("ls cat echo"));

        assert_eq!(env.run(&["busybox", "cat", "/etc/motd"]), 0);
        assert_eq!(env.out_str(), "Bienvenido a IRON OS.\n");
        assert_eq!(env.run(&["cat", "/nada"]), 1);
        assert_eq!(env.err_str(), "cat: /nada: No such file or directory\n");
    }

    #[test]
    fn mkdir_touch_ln_mv_rm_rmdir_stat_uname_bool() {
        let mut env = VfsEnv::new();
        assert_eq!(env.run(&["true"]), 0);
        assert_eq!(env.run(&["false"]), 1);

        assert_eq!(env.run(&["uname", "-a"]), 0);
        assert_eq!(env.out_str(), "Linux iron 6.1.0-iron #1 IRON OS x86_64\n");

        assert_eq!(env.run(&["mkdir", "-p", "/tmp/a/b/c"]), 0);
        assert_eq!(env.run(&["touch", "/tmp/a/uno.txt"]), 0);
        assert_eq!(env.run(&["ln", "-s", "uno.txt", "/tmp/a/enlace"]), 0);
        assert_eq!(env.run(&["stat", "/tmp/a/enlace"]), 0);
        assert!(env.out_str().contains("symbolic link"));
        assert!(env.out_str().contains("-> uno.txt"));

        // Move file into directory `/tmp/a/b` -> `/tmp/a/b/uno.txt`
        assert_eq!(env.run(&["mv", "/tmp/a/uno.txt", "/tmp/a/b"]), 0);
        assert!(env.stat("/tmp/a/b/uno.txt", false).is_ok());

        // rmdir non-empty fails; rm -r removes tree
        assert_eq!(env.run(&["rmdir", "/tmp/a/b"]), 1);
        assert_eq!(env.run(&["rm", "/tmp/a/b"]), 1);
        assert_eq!(env.run(&["rm", "-r", "/tmp/a"]), 0);
        assert!(env.stat("/tmp/a", false).is_err());

        // rmdir -p removes empty chain
        assert_eq!(env.run(&["mkdir", "-p", "/tmp/x/y/z"]), 0);
        assert_eq!(env.run(&["rmdir", "-p", "/tmp/x/y/z"]), 0);
        assert!(env.stat("/tmp/x", false).is_err());
    }
}
