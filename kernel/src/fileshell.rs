//! Shell working directory state (`cd` built-in and prompt path).
//!
//! File commands (`ls`, `cat`, `pwd`, `mkdir`, `rm`, …) run as user-space
//! ELF binaries in `/bin` with [`cwd`] as their initial working directory.

extern crate alloc;

use crate::errno::*;
use crate::style::RESET;
use crate::sync::SpinLock;
use crate::vfs::{self, FileSystem, Ino, ROOT};
use alloc::string::String;

/// Working directory of the terminal.
static CWD: SpinLock<Ino> = SpinLock::new(ROOT);

pub type Out<'a> = &'a mut dyn FnMut(&str);

/// Current working directory inode of the shell.
pub fn cwd() -> Ino {
    *CWD.lock()
}

/// Runs the `cd` built-in; returns false for other commands.
pub fn command(command: &str, arguments: &str, out: Out) -> bool {
    if command != "cd" {
        return false;
    }
    let cwd_ino = cwd();
    let done = vfs::with(|fs| cd(fs, cwd_ino, arguments, out));
    if done.is_none() {
        out("No file system on this architecture\n");
    }
    true
}

/// Directory shown in the prompt; `None` at the root.
pub fn prompt_directory() -> Option<String> {
    let cwd_ino = cwd();
    if cwd_ino == ROOT {
        return None;
    }
    vfs::with(|fs| fs.path_of(cwd_ino).ok()).flatten()
}

fn message(error: i64) -> &'static str {
    match error {
        ENOENT => "No such file or directory",
        ENOTDIR => "Not a directory",
        EACCES => "Permission denied",
        ELOOP => "Too many levels of symbolic links",
        ENAMETOOLONG => "File name too long",
        _ => "Input/output error",
    }
}

fn fail(out: Out, command: &str, path: &str, error: i64) {
    out("\x1b[1;91m");
    out(command);
    out(": ");
    out(path);
    out(": ");
    out(message(error));
    out(RESET);
    out("\n");
}

fn cd(fs: &mut FileSystem, cwd_ino: Ino, arguments: &str, out: Out) {
    let path = arguments
        .split(' ')
        .find(|word| !word.is_empty() && !word.starts_with('-'))
        .unwrap_or("/root");
    match fs.lookup(cwd_ino, path, true) {
        Ok(ino) if fs.is_directory(ino) => *CWD.lock() = ino,
        Ok(_) => fail(out, "cd", path, ENOTDIR),
        Err(error) => fail(out, "cd", path, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::string::String as StdString;

    fn run(line: &str) -> StdString {
        let mut text = StdString::new();
        let (name, arguments) = line.split_once(' ').unwrap_or((line, ""));
        assert!(command(name, arguments, &mut |part| text.push_str(part)));
        let mut plain = StdString::new();
        let mut chars = text.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                for ch in chars.by_ref() {
                    if ch == 'm' {
                        break;
                    }
                }
            } else {
                plain.push(ch);
            }
        }
        plain
    }

    #[test]
    fn cd_updates_working_directory_and_prompt() {
        vfs::init(|| 0);
        vfs::with(|fs| {
            fs.write_file("/tmp/shell/nota.txt", b"hola\n", 0o644)
                .unwrap();
            fs.mkdir(ROOT, "/tmp/shell/sub", 0o755).unwrap();
        });
        let mut ignored = StdString::new();
        assert!(!command("ls", "", &mut |part| ignored.push_str(part)));

        assert_eq!(run("cd /tmp/shell"), "");
        assert_eq!(prompt_directory().as_deref(), Some("/tmp/shell"));
        assert_eq!(run("cd nota.txt"), "cd: nota.txt: Not a directory\n");
        assert_eq!(
            run("cd missing"),
            "cd: missing: No such file or directory\n"
        );
        assert_eq!(run("cd .."), "");
        assert_eq!(prompt_directory().as_deref(), Some("/tmp"));
        assert_eq!(run("cd"), "");
        assert_eq!(prompt_directory().as_deref(), Some("/root"));
        assert_eq!(run("cd /"), "");
        assert_eq!(prompt_directory(), None);
    }
}
