//! Multi-call user-space utilities (`ironbox`) for IRON OS.
//!
//! All commands operate purely through [`SysEnv`] so they compile for bare-metal
//! Linux targets (`iron-rt`) and can be exhaustively unit tested on the host PC.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use iron_rt::sys::{self, Stat};

pub const APPLETS: &[&str] = &[
    "echo", "pwd", "rmdir", "uname", "true", "false", "poweroff", "reboot",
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
    // Tools that live in `cmd`, when asked for as `ironbox NAME`.
    if let Some(&(_, _, Some(tool), help)) = crate::cmd::lookup(name) {
        return crate::cmd::run(tool, help, args);
    }
    match name {
        "echo" => cmd_echo(env, &args[1..]),
        "pwd" => cmd_pwd(env),
        "rmdir" => cmd_rmdir(env, &args[1..]),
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
                    Ok(format!("{}/{p}", fs.path_of(cwd)?.trim_end_matches('/')))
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

        // `ls` and `cat` use real system calls: `cmd::compare` tests them.
        assert_eq!(env.run(&["ironbox", "--list"]), 0);
        assert!(env.out_str().contains("echo pwd"));
    }

    #[test]
    fn uname_bool_and_rmdir() {
        let mut env = VfsEnv::new();
        assert_eq!(env.run(&["true"]), 0);
        assert_eq!(env.run(&["false"]), 1);
        assert_eq!(env.run(&["uname", "-a"]), 0);
        assert_eq!(env.out_str(), "Linux iron 6.1.0-iron #1 IRON OS x86_64\n");
        assert!(env.mkdir("/tmp/x", 0o755).is_ok());
        assert!(env.mkdir("/tmp/x/y", 0o755).is_ok());
        assert_eq!(env.run(&["rmdir", "/tmp/x"]), 1);
        assert_eq!(env.run(&["rmdir", "-p", "/tmp/x/y"]), 0);
        assert!(env.stat("/tmp/x", false).is_err());
    }
}
