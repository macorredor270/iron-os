#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use iron_box::applets::{self, DirEntry, SysEnv, SysInfo};
use iron_box::cmd;
use iron_rt::sys::{
    self, AT_FDCWD, O_CREAT, O_DIRECTORY, O_RDONLY, O_WRONLY, S_IFDIR, S_IFMT, Stat,
};

struct LinuxEnv;

impl SysEnv for LinuxEnv {
    fn write_stdout(&mut self, bytes: &[u8]) {
        let _ = sys::write_all(1, bytes);
    }

    fn write_stderr(&mut self, bytes: &[u8]) {
        let _ = sys::write_all(2, bytes);
    }

    fn read_stdin(&mut self, buf: &mut [u8]) -> Result<usize, i64> {
        sys::read(0, buf)
    }

    fn is_tty(&self) -> bool {
        sys::is_tty(1)
    }

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, i64> {
        let st = sys::fstatat(AT_FDCWD, path, true)?;
        if (st.mode & S_IFMT) == S_IFDIR {
            return Err(sys::EISDIR);
        }
        let fd = sys::openat(AT_FDCWD, path, O_RDONLY, 0)?;
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match sys::read(fd, &mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) => {
                    let _ = sys::close(fd);
                    return Err(e);
                }
            }
        }
        let _ = sys::close(fd);
        Ok(out)
    }

    fn stat(&self, path: &str, follow: bool) -> Result<Stat, i64> {
        sys::fstatat(AT_FDCWD, path, follow)
    }

    fn readlink(&self, path: &str) -> Result<String, i64> {
        let mut buf = [0u8; 4096];
        let n = sys::readlinkat(AT_FDCWD, path, &mut buf)?;
        let text = core::str::from_utf8(&buf[..n]).map_err(|_| sys::EINVAL)?;
        Ok(String::from(text))
    }

    fn readdir(&self, path: &str) -> Result<Vec<DirEntry>, i64> {
        let fd = sys::openat(AT_FDCWD, path, O_RDONLY | O_DIRECTORY, 0)?;
        let mut out = Vec::new();
        let mut buf = [0u8; 2048];
        loop {
            let n = match sys::getdents64(fd, &mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => {
                    let _ = sys::close(fd);
                    return Err(e);
                }
            };
            let mut offset = 0;
            while offset + 19 <= n {
                let reclen =
                    u16::from_le_bytes(buf[offset + 16..offset + 18].try_into().unwrap()) as usize;
                if reclen < 19 || offset + reclen > n {
                    break;
                }
                let kind = buf[offset + 18];
                let raw_name = &buf[offset + 19..offset + reclen];
                let end = raw_name
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(raw_name.len());
                if let Ok(name) = core::str::from_utf8(&raw_name[..end]) {
                    out.push(DirEntry {
                        name: String::from(name),
                        kind,
                    });
                }
                offset += reclen;
            }
        }
        let _ = sys::close(fd);
        Ok(out)
    }

    fn mkdir(&mut self, path: &str, mode: u32) -> Result<(), i64> {
        sys::mkdirat(AT_FDCWD, path, mode)
    }

    fn rmdir(&mut self, path: &str) -> Result<(), i64> {
        sys::unlinkat(AT_FDCWD, path, true)
    }

    fn unlink(&mut self, path: &str) -> Result<(), i64> {
        sys::unlinkat(AT_FDCWD, path, false)
    }

    fn rename(&mut self, old: &str, new: &str) -> Result<(), i64> {
        sys::renameat(AT_FDCWD, old, AT_FDCWD, new)
    }

    fn symlink(&mut self, target: &str, linkpath: &str) -> Result<(), i64> {
        sys::symlinkat(target, AT_FDCWD, linkpath)
    }

    fn touch(&mut self, path: &str, create: bool) -> Result<(), i64> {
        if sys::fstatat(AT_FDCWD, path, true).is_ok() {
            return sys::utimensat(AT_FDCWD, path);
        }
        if !create {
            return Err(sys::ENOENT);
        }
        let fd = sys::openat(AT_FDCWD, path, O_WRONLY | O_CREAT, 0o666)?;
        let _ = sys::close(fd);
        Ok(())
    }

    fn getcwd(&self) -> Result<String, i64> {
        let mut buf = vec![0u8; 4096];
        let n = sys::getcwd(&mut buf)?;
        let len = buf[..n].iter().position(|&b| b == 0).unwrap_or(n);
        let text = core::str::from_utf8(&buf[..len]).map_err(|_| sys::EINVAL)?;
        Ok(String::from(text))
    }

    fn reboot(&mut self, command: u32) -> Result<(), i64> {
        let result = sys::reboot(command);
        if result < 0 {
            Err(result as i64)
        } else {
            Ok(())
        }
    }

    fn uname(&self) -> Result<SysInfo, i64> {
        let u = sys::uname()?;
        Ok(SysInfo {
            sysname: String::from(iron_rt::sys::UtsName::field_str(&u.sysname)),
            nodename: String::from(iron_rt::sys::UtsName::field_str(&u.nodename)),
            release: String::from(iron_rt::sys::UtsName::field_str(&u.release)),
            version: String::from(iron_rt::sys::UtsName::field_str(&u.version)),
            machine: String::from(iron_rt::sys::UtsName::field_str(&u.machine)),
        })
    }
}

fn main() -> i32 {
    let mut args: Vec<&str> = iron_rt::args().collect();
    let name = args
        .first()
        .map_or("", |a| a.rsplit('/').next().unwrap_or(a));
    // The shell shares this program: most of its code is the same. A login
    // shell's name starts with `-`.
    if matches!(
        name.trim_start_matches('-'),
        "iron-shell" | "sh" | "shell" | "bash"
    ) {
        return iron_box::sh::main();
    }
    if let Some(&(_, standard, tool, help)) = cmd::lookup(name) {
        match tool {
            Some(tool) => return cmd::run(tool, help, &args),
            None => args[0] = standard,
        }
    }
    let mut env = LinuxEnv;
    applets::dispatch(&mut env, &args)
}

iron_rt::entry!(main);
