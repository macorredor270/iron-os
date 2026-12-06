//! File commands of the kernel terminal: `ls`, `cat`, `cd` and `pwd`.
//!
//! They work on the system tree ([`crate::vfs`]) with the terminal's own
//! working directory. Output goes through a plain text sink so the code is
//! shared by every console without being duplicated per console type.

extern crate alloc;

use crate::errno::*;
use crate::style::{CYAN, GREEN, RESET, YELLOW};
use crate::sync::SpinLock;
use crate::text::width::str_width;
use crate::vfs::{self, EntryType, FileSystem, Ino, Node, ROOT};
use alloc::string::String;
use alloc::vec::Vec;

const BLUE: &str = "\x1b[1;94m";
/// Terminal width used to lay out `ls` columns.
const COLUMNS: usize = 80;
/// Largest file `cat` prints.
const CAT_LIMIT: usize = 1 << 20;

/// Working directory of the terminal.
static CWD: SpinLock<Ino> = SpinLock::new(ROOT);

pub type Out<'a> = &'a mut dyn FnMut(&str);

/// Runs a file command; false if `command` is not one of them.
pub fn command(command: &str, arguments: &str, out: Out) -> bool {
    if !matches!(command, "ls" | "cat" | "cd" | "pwd") {
        return false;
    }
    let cwd = *CWD.lock();
    let done = vfs::with(|fs| match command {
        "ls" => ls(fs, cwd, arguments, out),
        "cat" => cat(fs, cwd, arguments, out),
        "cd" => cd(fs, cwd, arguments, out),
        _ => match fs.path_of(cwd) {
            Ok(path) => {
                out(&path);
                out("\n");
            }
            Err(error) => fail(out, "pwd", ".", error),
        },
    });
    if done.is_none() {
        out("No file system on this architecture\n");
    }
    true
}

/// Directory shown in the prompt; `None` at the root.
pub fn prompt_directory() -> Option<String> {
    let cwd = *CWD.lock();
    if cwd == ROOT {
        return None;
    }
    vfs::with(|fs| fs.path_of(cwd).ok()).flatten()
}

fn message(error: i64) -> &'static str {
    match error {
        ENOENT => "No such file or directory",
        ENOTDIR => "Not a directory",
        EISDIR => "Is a directory",
        EACCES => "Permission denied",
        ELOOP => "Too many levels of symbolic links",
        ENAMETOOLONG => "File name too long",
        EFBIG => "File too large to show",
        EINVAL => "Not supported for this file",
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

fn split(arguments: &str) -> (Vec<&str>, Vec<&str>) {
    arguments
        .split(' ')
        .filter(|word| !word.is_empty())
        .partition(|word| word.starts_with('-') && word.len() > 1)
}

/// Colour of a name by type: directories blue, links cyan, devices yellow,
/// executables green.
fn colour(kind: EntryType, mode: u32) -> &'static str {
    match kind {
        EntryType::Directory => BLUE,
        EntryType::Symlink => CYAN,
        EntryType::CharDevice => YELLOW,
        EntryType::File if mode & 0o111 != 0 => GREEN,
        EntryType::File => "",
    }
}

fn mode_string(mode: u32) -> String {
    let mut text = String::new();
    text.push(match mode & vfs::S_IFMT {
        vfs::S_IFDIR => 'd',
        vfs::S_IFLNK => 'l',
        vfs::S_IFCHR => 'c',
        _ => '-',
    });
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        text.push(if bits & 4 != 0 { 'r' } else { '-' });
        text.push(if bits & 2 != 0 { 'w' } else { '-' });
        text.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    if mode & 0o1000 != 0 {
        text.pop();
        text.push('t');
    }
    text
}

struct Item {
    name: String,
    kind: EntryType,
    ino: Ino,
}

fn ls(fs: &mut FileSystem, cwd: Ino, arguments: &str, out: Out) {
    let (options, paths) = split(arguments);
    let all = options.iter().any(|option| option.contains('a'));
    let long = options.iter().any(|option| option.contains('l'));
    if let Some(bad) = options
        .iter()
        .find(|option| option.chars().skip(1).any(|ch| ch != 'a' && ch != 'l'))
    {
        out("ls: unknown option ");
        out(bad);
        out(" (use -a, -l)\n");
        return;
    }
    let paths = if paths.is_empty() {
        alloc::vec!["."]
    } else {
        paths
    };
    let several = paths.len() > 1;
    for (index, path) in paths.iter().enumerate() {
        let ino = match fs.lookup(cwd, path, true) {
            Ok(ino) => ino,
            Err(error) => {
                fail(out, "ls", path, error);
                continue;
            }
        };
        let items: Vec<Item> = if fs.is_directory(ino) {
            match fs.entries(ino) {
                Ok(entries) => entries
                    .into_iter()
                    .filter(|entry| all || !entry.name.starts_with('.'))
                    .map(|entry| Item {
                        name: entry.name,
                        kind: entry.kind,
                        ino: entry.ino,
                    })
                    .collect(),
                Err(error) => {
                    fail(out, "ls", path, error);
                    continue;
                }
            }
        } else {
            let kind = match fs.inode(ino).map(|inode| &inode.node) {
                Ok(Node::Device(_)) => EntryType::CharDevice,
                _ => EntryType::File,
            };
            alloc::vec![Item {
                name: String::from(*path),
                kind,
                ino,
            }]
        };
        if several {
            if index > 0 {
                out("\n");
            }
            out(path);
            out(":\n");
        }
        if long {
            long_listing(fs, &items, out);
        } else {
            columns(fs, &items, out);
        }
    }
}

fn long_listing(fs: &FileSystem, items: &[Item], out: Out) {
    for item in items {
        let Ok(stat) = fs.stat(item.ino) else {
            continue;
        };
        out(&mode_string(stat.mode));
        let size = if stat.mode & vfs::S_IFMT == vfs::S_IFCHR {
            alloc::format!("{:>4},{:>4}", stat.rdev >> 8, stat.rdev & 0xff)
        } else {
            alloc::format!("{:>9}", stat.size)
        };
        out(&alloc::format!(" {:>2} root root {size} ", stat.links));
        out(colour(item.kind, stat.mode));
        out(&item.name);
        out(RESET);
        if item.kind == EntryType::Symlink {
            if let Ok(target) = fs.readlink(item.ino) {
                out(" -> ");
                out(target);
            }
        }
        out("\n");
    }
}

/// Names in columns, filled top to bottom like `ls`.
fn columns(fs: &FileSystem, items: &[Item], out: Out) {
    if items.is_empty() {
        return;
    }
    let widths: Vec<usize> = items.iter().map(|item| str_width(&item.name)).collect();
    let cell = widths.iter().max().copied().unwrap_or(1) + 2;
    let per_row = (COLUMNS / cell).max(1);
    let rows = items.len().div_ceil(per_row);
    for row in 0..rows {
        let mut column = 0;
        while let Some(index) = Some(row + column * rows).filter(|&index| index < items.len()) {
            let item = &items[index];
            let mode = fs.stat(item.ino).map(|stat| stat.mode).unwrap_or(0);
            out(colour(item.kind, mode));
            out(&item.name);
            out(RESET);
            column += 1;
            let last = column == per_row || row + column * rows >= items.len();
            if !last {
                for _ in widths[index]..cell {
                    out(" ");
                }
            }
            if last {
                break;
            }
        }
        out("\n");
    }
}

fn cat(fs: &mut FileSystem, cwd: Ino, arguments: &str, out: Out) {
    let (_, paths) = split(arguments);
    if paths.is_empty() {
        out("Usage: cat <file>...\n");
        return;
    }
    for path in paths {
        let result = fs.lookup(cwd, path, true).and_then(|ino| {
            match &fs.inode(ino)?.node {
                Node::Directory(_) => return Err(EISDIR),
                Node::Device(vfs::Device::Null) => return Ok(Vec::new()),
                Node::Device(_) => return Err(EINVAL),
                _ => {}
            }
            let size = fs.stat(ino)?.size as usize;
            if size > CAT_LIMIT {
                return Err(EFBIG);
            }
            let mut data = alloc::vec![0u8; size];
            let count = fs.read(ino, 0, &mut data)?;
            data.truncate(count);
            Ok(data)
        });
        match result {
            Ok(data) => {
                out(&String::from_utf8_lossy(&data));
                if data.last().is_some_and(|&byte| byte != b'\n') {
                    out("\n");
                }
            }
            Err(error) => fail(out, "cat", path, error),
        }
    }
}

fn cd(fs: &mut FileSystem, cwd: Ino, arguments: &str, out: Out) {
    let (_, paths) = split(arguments);
    let path = paths.first().copied().unwrap_or("/root");
    match fs.lookup(cwd, path, true) {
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
        // Plain text: drop colour sequences.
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

    /// One test drives the shared terminal state (its working directory).
    #[test]
    fn file_commands() {
        vfs::init(|| 0);
        vfs::with(|fs| {
            fs.write_file("/tmp/shell/nota.txt", "línea 1\nlínea 2".as_bytes(), 0o644)
                .unwrap();
            fs.mkdir(ROOT, "/tmp/shell/sub", 0o755).unwrap();
            fs.symlink(ROOT, "nota.txt", "/tmp/shell/enlace").unwrap();
        });
        let mut ignored = StdString::new();
        assert!(!command("hello", "", &mut |part| ignored.push_str(part)));

        assert_eq!(run("pwd"), "/\n");
        assert_eq!(run("cd /tmp/shell"), "");
        assert_eq!(run("pwd"), "/tmp/shell\n");
        assert_eq!(prompt_directory().as_deref(), Some("/tmp/shell"));
        assert_eq!(run("ls"), "enlace    nota.txt  sub\n");
        assert_eq!(
            run("ls -a"),
            ".         ..        enlace    nota.txt  sub\n"
        );
        let long = run("ls -l");
        assert!(
            long.contains("-rw-r--r--  1 root root        17 nota.txt\n"),
            "{long}"
        );
        assert!(long.contains(" enlace -> nota.txt\n"), "{long}");
        assert!(long.starts_with("lrwxrwxrwx"), "{long}");
        assert_eq!(run("cat enlace"), "línea 1\nlínea 2\n");
        assert_eq!(run("cat sub"), "cat: sub: Is a directory\n");
        assert_eq!(run("cat nada"), "cat: nada: No such file or directory\n");
        assert_eq!(
            run("cat /dev/zero"),
            "cat: /dev/zero: Not supported for this file\n"
        );
        assert_eq!(run("cd nota.txt"), "cd: nota.txt: Not a directory\n");
        assert_eq!(run("ls -x"), "ls: unknown option -x (use -a, -l)\n");
        assert!(run("ls -l /dev/null").starts_with("crw-rw-rw-  1 root root    1,   3 /dev/null"));
        assert_eq!(run("cd .."), "");
        assert_eq!(run("pwd"), "/tmp\n");
        assert_eq!(run("cd"), "");
        assert_eq!(run("pwd"), "/root\n");
        assert_eq!(run("cd /"), "");
        assert_eq!(prompt_directory(), None);
    }
}
