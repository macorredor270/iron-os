//! Tools beyond the original sixteen. They talk to `iron_rt::sys` directly,
//! which also works on the Linux host, so tests run them on real files.

pub mod archive;
pub mod awk;
pub mod dump;
pub mod edit;
pub mod fetch;
pub mod fileops;
pub mod files;
pub mod live;
pub mod ls;
pub mod math;
pub mod regex;
pub mod search;
pub mod sed;
pub mod system;
pub mod text;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use iron_rt::sys::{self, AT_FDCWD, O_CLOEXEC, O_CREAT, O_RDONLY, O_TRUNC, O_WRONLY};

/// `None` marks the sixteen applets that live in `applets.rs`.
pub type ToolFn = Option<fn(&[&str]) -> i32>;

macro_rules! entry {
    (legacy) => {
        None
    };
    ($f:path) => {
        Some($f)
    };
}
macro_rules! build_table {
    ($(($own:literal, $std:literal, $f:tt $(:: $g:ident)?, $help:literal)),* $(,)?) => {
        pub const TOOLS: &[(&str, &str, ToolFn, &str)] =
            &[$(($own, $std, entry!($f $(:: $g)?), $help)),*];
    };
}
tool_table!(build_table);

pub fn lookup(name: &str) -> Option<&'static (&'static str, &'static str, ToolFn, &'static str)> {
    TOOLS.iter().find(|t| t.0 == name || t.1 == name)
}

pub fn warn(cmd: &str, msg: &str) {
    let _ = sys::write_all(2, format!("{cmd}: {msg}\n").as_bytes());
}

/// Reports a failed system call and returns exit status 1.
pub fn fail(cmd: &str, what: &str, errno: i64) -> i32 {
    warn(cmd, &format!("{what}: {}", sys::strerror(errno)));
    1
}

/// Buffered standard output; a write error is reported once by `finish`.
#[derive(Default)]
pub struct Out {
    buf: Vec<u8>,
    pub error: Cell<i64>,
}

impl Out {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn put(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        if self.buf.len() >= 8192 {
            self.flush();
        }
    }
    pub fn line(&mut self, bytes: &[u8]) {
        self.put(bytes);
        self.put(b"\n");
    }
    pub fn flush(&mut self) {
        if self.error.get() == 0
            && let Err(e) = sys::write_all(1, &self.buf)
        {
            self.error.set(e);
        }
        self.buf.clear();
    }
    pub fn failed(&self) -> bool {
        self.error.get() != 0
    }
    pub fn finish(mut self, cmd: &str, status: i32) -> i32 {
        self.flush();
        match self.error.get() {
            0 => status,
            e => fail(cmd, "stdout", e),
        }
    }
}

/// An open file (or standard input, named `-`) read in chunks.
pub struct Input {
    pub fd: usize,
    buf: [u8; 4096],
    pos: usize,
    len: usize,
    pub error: i64,
}

impl Input {
    pub fn open(path: &str) -> Result<Input, i64> {
        let fd = if path == "-" {
            0
        } else {
            sys::openat(AT_FDCWD, path, O_RDONLY | O_CLOEXEC, 0)?
        };
        Ok(Input::from_fd(fd))
    }
    /// Takes over an open descriptor.
    pub fn from_fd(fd: usize) -> Input {
        Input {
            fd,
            buf: [0; 4096],
            pos: 0,
            len: 0,
            error: 0,
        }
    }
    fn fill(&mut self) -> bool {
        if self.pos < self.len {
            return true;
        }
        match sys::read(self.fd, &mut self.buf) {
            Ok(n) => {
                (self.pos, self.len) = (0, n);
                n > 0
            }
            Err(e) => {
                self.error = e;
                false
            }
        }
    }
    /// What is buffered next, without taking it; empty at end of file.
    pub fn peek(&mut self) -> &[u8] {
        if self.fill() {
            &self.buf[self.pos..self.len]
        } else {
            &[]
        }
    }
    /// Next buffered piece; `None` at end of file or on error.
    pub fn chunk(&mut self) -> Option<&[u8]> {
        if !self.fill() {
            return None;
        }
        let start = self.pos;
        self.pos = self.len;
        Some(&self.buf[start..self.len])
    }
    pub fn byte(&mut self) -> Option<u8> {
        if !self.fill() {
            return None;
        }
        self.pos += 1;
        Some(self.buf[self.pos - 1])
    }
    /// Reads up to `delim` (consumed, not stored). `false` at end of input.
    pub fn until(&mut self, delim: u8, line: &mut Vec<u8>) -> bool {
        line.clear();
        while let Some(b) = self.byte() {
            if b == delim {
                return true;
            }
            line.push(b);
        }
        !line.is_empty()
    }
    pub fn line(&mut self, line: &mut Vec<u8>) -> bool {
        self.until(b'\n', line)
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        if self.fd > 2 {
            let _ = sys::close(self.fd);
        }
    }
}

/// Runs `body` on each file (or stdin when none); errors set status 1.
pub fn each_input(cmd: &str, files: &[&str], mut body: impl FnMut(&str, &mut Input)) -> i32 {
    let mut status = 0;
    let files: &[&str] = if files.is_empty() { &["-"] } else { files };
    for &path in files {
        match Input::open(path) {
            Ok(mut input) => {
                body(path, &mut input);
                if input.error != 0 {
                    status = fail(cmd, path, input.error);
                }
            }
            Err(e) => status = fail(cmd, path, e),
        }
    }
    status
}

pub fn read_all(path: &str) -> Result<Vec<u8>, i64> {
    let mut input = Input::open(path)?;
    let mut data = Vec::new();
    while let Some(chunk) = input.chunk() {
        data.extend_from_slice(chunk);
    }
    if input.error != 0 {
        return Err(input.error);
    }
    Ok(data)
}

pub fn create(path: &str, mode: u32) -> Result<usize, i64> {
    sys::openat(
        AT_FDCWD,
        path,
        O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC,
        mode,
    )
}

pub struct Opts<'a> {
    flags: Vec<(u8, &'a str)>,
    pub args: Vec<&'a str>,
}

impl<'a> Opts<'a> {
    /// `spec` is getopt-like: `"an:"` is flag `a` and option `n` with value.
    /// Options stop at the first operand when `spec` starts with `+`.
    pub fn parse(argv: &[&'a str], spec: &str) -> Result<Self, i32> {
        Self::parse_long(argv, spec, &[])
    }
    /// `long` names each `--option` after the letter of `spec` it stands for.
    pub fn parse_long(argv: &[&'a str], spec: &str, long: &[(&str, char)]) -> Result<Self, i32> {
        let stop = spec.starts_with('+');
        let mut flags = Vec::new();
        let mut args = Vec::new();
        let mut i = 1;
        while i < argv.len() {
            let a = argv[i];
            i += 1;
            if a == "--" {
                args.extend_from_slice(&argv[i..]);
                break;
            }
            if a.len() < 2 || !a.starts_with('-') {
                if stop {
                    args.extend_from_slice(&argv[i - 1..]);
                    break;
                }
                args.push(a);
                continue;
            }
            if let Some(word) = a.strip_prefix("--") {
                let (name, value) = match word.split_once('=') {
                    Some((name, value)) => (name, Some(value)),
                    None => (word, None),
                };
                let Some(&(_, c)) = long.iter().find(|l| l.0 == name) else {
                    warn(argv[0], &format!("opción no reconocida: '{a}'"));
                    return Err(2);
                };
                let takes = spec
                    .find(c)
                    .is_some_and(|k| spec.as_bytes().get(k + 1) == Some(&b':'));
                let value = match value {
                    Some(value) => value,
                    None if takes && i < argv.len() => {
                        i += 1;
                        argv[i - 1]
                    }
                    None if takes => {
                        warn(argv[0], &format!("falta el valor de {a}"));
                        return Err(2);
                    }
                    None => "",
                };
                flags.push((c as u8, value));
                continue;
            }
            for (at, c) in a.bytes().enumerate().skip(1) {
                let known = spec.bytes().position(|s| s == c && c != b':' && c != b'+');
                let Some(k) = known else {
                    warn(argv[0], &format!("opción no válida -- '{}'", c as char));
                    return Err(2);
                };
                if spec.as_bytes().get(k + 1) != Some(&b':') {
                    flags.push((c, ""));
                    continue;
                }
                let value = if at + 1 < a.len() {
                    &a[at + 1..]
                } else if i < argv.len() {
                    i += 1;
                    argv[i - 1]
                } else {
                    warn(argv[0], &format!("falta el valor de {a}"));
                    return Err(2);
                };
                flags.push((c, value));
                break;
            }
        }
        Ok(Opts { flags, args })
    }
    pub fn has(&self, c: u8) -> bool {
        self.flags.iter().any(|f| f.0 == c)
    }
    pub fn get(&self, c: u8) -> Option<&'a str> {
        self.all(c).last()
    }
    pub fn all(&self, c: u8) -> impl Iterator<Item = &'a str> + '_ {
        self.flags.iter().filter(move |f| f.0 == c).map(|f| f.1)
    }
}

pub fn number(cmd: &str, text: &str) -> Result<u64, i32> {
    text.parse().map_err(|_| {
        warn(cmd, &format!("número no válido: {text}"));
        2
    })
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Runs a tool from the table; `--help` is handled here.
pub fn run(tool: fn(&[&str]) -> i32, help: &str, args: &[&str]) -> i32 {
    let literal = matches!(args[0], "test" | "probar" | "[" | "printf" | "formatear");
    if !literal && args.get(1) == Some(&"--help") {
        let mut out = Out::new();
        out.line(format!("{}: {help}", args[0]).as_bytes());
        return out.finish(args[0], 0);
    }
    tool(args)
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod compare;

#[cfg(test)]
mod io_tests {
    extern crate std;

    use super::*;
    use std::process::Command;
    use std::{format, fs};

    #[test]
    fn cp_sort_tar_and_gzip_on_real_files() {
        let dir = format!("/tmp/ironbox-test-{}", std::process::id());
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(format!("{dir}/src/sub")).unwrap();
        fs::create_dir(format!("{dir}/out")).unwrap();
        // Larger than one deflate block, with repeats.
        let data: std::string::String = (0..20000).map(|i| format!("línea {}\n", i % 97)).collect();
        fs::write(format!("{dir}/src/sub/a"), &data).unwrap();
        std::os::unix::fs::symlink("/etc", format!("{dir}/src/link")).unwrap();
        let p = |s: &str| format!("{dir}/{s}");

        assert_eq!(fileops::cp(&["cp", "-r", &p("src"), &p("copy")]), 0);
        assert_eq!(fs::read_to_string(p("copy/sub/a")).unwrap(), data);
        assert!(fs::symlink_metadata(p("copy/link")).unwrap().is_symlink());
        assert_eq!(fileops::cp(&["cp", "-r", &p("src"), &p("src/sub")]), 1);

        fs::write(p("unsorted"), "b\n10\na\n").unwrap();
        assert_eq!(
            text::sort(&["sort", "-o", &p("unsorted"), &p("unsorted")]),
            0
        );
        assert_eq!(fs::read_to_string(p("unsorted")).unwrap(), "10\na\nb\n");

        let (archived, out) = (p("x.tar.gz"), p("out"));
        assert_eq!(
            archive::tar(&["tar", "czf", &archived, "-C", &dir, "src"]),
            0
        );
        assert_eq!(archive::tar(&["tar", "xzf", &archived, "-C", &out]), 0);
        assert_eq!(fs::read_to_string(p("out/src/sub/a")).unwrap(), data);
        // The system gzip and tar agree with ours.
        let listed = Command::new("tar")
            .args(["tzf", &archived])
            .output()
            .unwrap();
        assert!(listed.status.success() && listed.stdout.starts_with(b"src/"));
        assert!(
            Command::new("gzip")
                .args(["-9", "-k", &p("src/sub/a")])
                .status()
                .unwrap()
                .success()
        );
        let mut input = Input::open(&p("src/sub/a.gz")).unwrap();
        let mut got = std::vec::Vec::new();
        archive::gunzip_to(&mut input, &mut |d| {
            got.extend_from_slice(d);
            Ok(())
        })
        .unwrap();
        assert_eq!(got, data.as_bytes());

        // A member under an archived link must not escape the destination.
        fs::create_dir(p("evil")).unwrap();
        let mut bytes = std::vec::Vec::new();
        for (name, kind, link) in [
            ("l", b'2', "../out"),
            ("l/pwned", b'0', ""),
            ("../x", b'0', ""),
        ] {
            bytes.extend_from_slice(&archive::tar_header(name, 0o644, 0, 0, kind, link).unwrap());
        }
        fs::write(p("evil.tar"), bytes).unwrap();
        assert_eq!(
            archive::tar(&["tar", "xf", &p("evil.tar"), "-C", &p("evil")]),
            1
        );
        assert!(!fs::exists(p("out/pwned")).unwrap() && !fs::exists(p("x")).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }
}
