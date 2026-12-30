//! Per-program sandbox policies (H7.6).
//!
//! A program listed in `/etc/iron/sandbox.conf` runs with exactly the
//! permissions its section declares: readable path prefixes, writable path
//! prefixes, network sockets, device files, and whether it may spawn, exec or
//! signal other processes. Everything else is refused with `EPERM` before the
//! generic syscall code runs. Programs without a section keep the
//! unrestricted behaviour of the rest of the system, so the policy only ever
//! tightens what an explicitly listed program can do.
//!
//! The check is lexical and preventive: it runs on the path the process asks
//! for, before the VFS resolves it, and `..` components are collapsed first, so
//! a relative path cannot escape a permitted prefix. It is not a security
//! boundary against the kernel itself and it does not yet give a private view
//! of the file tree or of other processes.

extern crate alloc;

use crate::errno::EPERM;
use crate::linux::{Process, Sys, UserSpace};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Policy file read at `execve` time. One section per executable.
pub const CONFIG_PATH: &str = "/etc/iron/sandbox.conf";

/// Refusal returned by every denied operation.
const DENIED: i64 = -EPERM;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Sandbox {
    /// False for unrestricted programs (the default).
    active: bool,
    /// Absolute path prefixes the program may read.
    read: Vec<String>,
    /// Absolute path prefixes the program may modify.
    write: Vec<String>,
    /// May create sockets and send/receive on them.
    network: bool,
    /// May open character devices such as `/dev/console` or `/dev/fb0`.
    devices: bool,
    /// May fork/vfork/clone.
    spawn: bool,
    /// May `execve` another program.
    exec: bool,
    /// May `kill`/`tkill`/`tgkill`.
    signals: bool,
}

impl Sandbox {
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Reads the policy file from the VFS and selects `executable`'s section.
    /// A missing file, an unreadable file or a program without a section
    /// leaves the program unrestricted.
    pub fn for_program(executable: &str) -> Sandbox {
        match config_text() {
            Some(text) => Sandbox::parse(&text, executable),
            None => Sandbox::default(),
        }
    }

    /// Parses a policy file and returns the section that applies to
    /// `executable`, with the longest matching prefix winning.
    pub fn parse(config: &str, executable: &str) -> Sandbox {
        let mut best: Option<(usize, Sandbox)> = None;
        let mut current: Option<(String, Sandbox)> = None;
        for raw in config.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                if let Some((path, sandbox)) = current.take() {
                    consider(&mut best, &path, sandbox, executable);
                }
                let path = line[1..line.len() - 1].trim();
                current = Some((
                    path.to_string(),
                    Sandbox {
                        active: true,
                        ..Sandbox::default()
                    },
                ));
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let Some((_, sandbox)) = current.as_mut() else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "read" => append_prefixes(&mut sandbox.read, value),
                "write" => append_prefixes(&mut sandbox.write, value),
                "network" => sandbox.network = truthy(value),
                "devices" => sandbox.devices = truthy(value),
                "spawn" => sandbox.spawn = truthy(value),
                "exec" => sandbox.exec = truthy(value),
                "signals" => sandbox.signals = truthy(value),
                _ => {}
            }
        }
        if let Some((path, sandbox)) = current.take() {
            consider(&mut best, &path, sandbox, executable);
        }
        best.map(|(_, sandbox)| sandbox).unwrap_or_default()
    }

    /// True when `path` (already absolute and normalised) is inside one of
    /// the declared prefixes.
    fn inside(prefixes: &[String], path: &str) -> bool {
        prefixes.iter().any(|prefix| {
            prefix == "/"
                || path == prefix
                || (path.len() > prefix.len()
                    && path.starts_with(prefix.as_str())
                    && path.as_bytes()[prefix.len()] == b'/')
        })
    }

    /// Permission decision for a file path.
    pub fn permits_path(&self, path: &str, write: bool) -> bool {
        if !self.active {
            return true;
        }
        let device = path.starts_with("/dev/") || path == "/dev";
        if device {
            // Device nodes are a permission of their own, not a path prefix.
            return self.devices;
        }
        if write {
            Sandbox::inside(&self.write, path)
        } else {
            Sandbox::inside(&self.read, path)
        }
    }

    /// Checks one syscall before the generic dispatcher handles it.
    /// Returns the errno value to fail with, or `None` to allow it.
    pub fn check(
        &self,
        process: &Process,
        user: &mut dyn UserSpace,
        sys: Sys,
        args: [u64; 6],
    ) -> Option<i64> {
        if !self.active {
            return None;
        }
        match sys {
            Sys::Socket
            | Sys::Bind
            | Sys::Listen
            | Sys::Accept
            | Sys::Accept4
            | Sys::Connect
            | Sys::Sendto
            | Sys::Recvfrom
            | Sys::Sendmsg
            | Sys::Sendmmsg
            | Sys::Recvmsg
            | Sys::Shutdown
            | Sys::Getsockname
            | Sys::Getpeername
            | Sys::Setsockopt
            | Sys::Getsockopt => {
                // Data on an already open `AF_UNIX` pair never leaves the machine.
                let local = matches!(
                    sys,
                    Sys::Sendto | Sys::Recvfrom | Sys::Sendmsg | Sys::Sendmmsg | Sys::Recvmsg
                ) && process
                    .files
                    .lock()
                    .get(args[0])
                    .is_ok_and(|file| file.is_unix_pair());
                if !self.network && !local {
                    return Some(DENIED);
                }
                None
            }
            Sys::Fork | Sys::Vfork | Sys::Clone => {
                if !self.spawn {
                    return Some(DENIED);
                }
                None
            }
            Sys::Execve => {
                if !self.exec {
                    return Some(DENIED);
                }
                None
            }
            Sys::Kill | Sys::Tkill | Sys::Tgkill => {
                if !self.signals {
                    return Some(DENIED);
                }
                None
            }
            _ => self.check_paths(process, user, sys, args),
        }
    }

    fn check_paths(
        &self,
        process: &Process,
        user: &mut dyn UserSpace,
        sys: Sys,
        args: [u64; 6],
    ) -> Option<i64> {
        // Opens depend on their flags, so they are decided before the table.
        let open_write =
            |flags: u64| matches!(flags & 3, 1 | 2) || flags & 0o1000 != 0 || flags & 0o2000 != 0;
        match sys {
            Sys::Open => return self.path_decision(process, user, args[0], open_write(args[1])),
            Sys::Creat => return self.path_decision(process, user, args[0], true),
            Sys::Openat => {
                return self.path_decision(process, user, args[1], open_write(args[2]));
            }
            _ => {}
        }
        // (path argument, is a write)
        let targets: &[(usize, bool)] = match sys {
            Sys::Stat | Sys::Lstat | Sys::Access | Sys::Readlink | Sys::Chdir => &[(0, false)],
            Sys::Faccessat => &[(1, false)],
            Sys::Readlinkat => &[(1, false)],
            Sys::Truncate | Sys::Truncate64 | Sys::Mkdir | Sys::Unlink | Sys::Rmdir => &[(0, true)],
            Sys::Mkdirat | Sys::Unlinkat => &[(1, true)],
            Sys::Chmod | Sys::Chown | Sys::Lchown => &[(0, true)],
            Sys::Fchownat => &[(1, true)],
            Sys::Fchmodat => &[(1, true)],
            Sys::Symlink => &[(1, true)],
            Sys::Symlinkat => &[(2, true)],
            // A second name gives the same content: both sides need write.
            Sys::Link => &[(0, true), (1, true)],
            Sys::Linkat => &[(1, true), (3, true)],
            Sys::Utimensat | Sys::UtimensatTime64 => &[(1, true)],
            Sys::Rename => &[(0, true), (1, true)],
            Sys::Renameat | Sys::Renameat2 => &[(1, true), (3, true)],
            _ => return None,
        };
        for &(index, write) in targets {
            if let Some(error) = self.path_decision(process, user, args[index], write) {
                return Some(error);
            }
        }
        None
    }

    fn path_decision(
        &self,
        process: &Process,
        user: &mut dyn UserSpace,
        address: u64,
        write: bool,
    ) -> Option<i64> {
        let Ok(path) = crate::files::read_path(user, address) else {
            // A bad pointer is EFAULT in the syscall itself, not a policy hit.
            return None;
        };
        let state = process.fs.lock().clone();
        let cwd = state.proc_cwd.unwrap_or_else(|| {
            crate::vfs::with(|fs| fs.path_of(state.cwd))
                .and_then(|path| path.ok())
                .unwrap_or_else(|| "/".into())
        });
        let absolute = normalise(&cwd, &path);
        if self.permits_path(&absolute, write) {
            None
        } else {
            Some(DENIED)
        }
    }
}

fn consider(best: &mut Option<(usize, Sandbox)>, path: &str, sandbox: Sandbox, program: &str) {
    let prefix = path.trim_end_matches('/');
    let prefix = if prefix.is_empty() { "/" } else { prefix };
    let nested = path_prefix(prefix);
    if (program == prefix || program.starts_with(nested.as_str()))
        && best
            .as_ref()
            .is_none_or(|(length, _)| prefix.len() > *length)
    {
        *best = Some((prefix.len(), sandbox));
    }
}

// A section path only matches a program path on a component boundary.
fn path_prefix(prefix: &str) -> alloc::string::String {
    let mut text = prefix.to_string();
    text.push('/');
    text
}

fn append_prefixes(target: &mut Vec<String>, value: &str) {
    for item in value.split(',') {
        let item = item.trim().trim_end_matches('/');
        if item.is_empty() {
            continue;
        }
        let normalised = normalise("/", item);
        target.push(normalised);
    }
}

fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "yes" | "true" | "1" | "on"
    )
}

/// Collapses `.`/`..` and duplicate separators. `cwd` is prepended when
/// `path` is relative; the result always starts with `/`.
pub(crate) fn normalise(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let absolute = path.starts_with('/');
    if !absolute {
        for part in cwd.split('/') {
            if !part.is_empty() && part != "." {
                parts.push(part);
            }
        }
    }
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let mut text = String::new();
    for part in parts {
        text.push('/');
        text.push_str(part);
    }
    if text.is_empty() {
        text.push('/');
    }
    text
}

fn config_text() -> Option<String> {
    crate::vfs::with(|fs| {
        let ino = fs.lookup(crate::vfs::ROOT, CONFIG_PATH, true).ok()?;
        let size = match &fs.inode(ino).ok()?.node {
            crate::vfs::Node::File(data) => data.len(),
            _ => return None,
        };
        let mut buffer = alloc::vec![0u8; size.min(64 * 1024)];
        let count = fs.read(ino, 0, &mut buffer).ok()?;
        buffer.truncate(count);
        String::from_utf8(buffer).ok()
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "\
# example
[/bin/tool]
read = /usr/share/iron, /etc
write = /tmp
network = yes
devices = no

[/bin/quiet]
read = /etc
";

    #[test]
    fn sections_select_by_program() {
        let tool = Sandbox::parse(CONFIG, "/bin/tool");
        assert!(tool.is_active());
        assert!(tool.network);
        assert!(!tool.devices);
        assert!(tool.permits_path("/tmp/out.txt", true));
        assert!(tool.permits_path("/etc/hostname", false));
        assert!(!tool.permits_path("/root/secret", false));
        assert!(Sandbox::parse(CONFIG, "/bin/quiet").is_active());
        assert!(!Sandbox::parse(CONFIG, "/bin/other").is_active());
    }

    #[test]
    fn prefixes_match_on_component_boundaries() {
        let tool = Sandbox::parse(CONFIG, "/bin/tool");
        assert!(tool.permits_path("/etc", false));
        assert!(tool.permits_path("/etc/ssl/cert.pem", false));
        assert!(!tool.permits_path("/etcetera", false));
        assert!(!tool.permits_path("/etcx/file", false));
    }

    #[test]
    fn devices_need_their_own_permission() {
        let tool = Sandbox::parse(CONFIG, "/bin/tool");
        assert!(!tool.permits_path("/dev/console", false));
        let mut with_devices = tool.clone();
        with_devices.devices = true;
        assert!(with_devices.permits_path("/dev/console", false));
    }

    #[test]
    fn relative_paths_are_normalised_before_the_check() {
        let tool = Sandbox::parse(CONFIG, "/bin/tool");
        assert_eq!(normalise("/tmp", "../etc/passwd"), "/etc/passwd");
        let escaped = normalise("/tmp", "../etc/passwd");
        assert!(tool.permits_path(&escaped, false));
        assert_eq!(normalise("/tmp", "../../etc/shadow"), "/etc/shadow");
        assert!(!normalise("/tmp", "../../root/key").starts_with("/tmp"));
        assert_eq!(normalise("/", "./a//b/./c"), "/a/b/c");
        assert_eq!(normalise("/a/b", "../../.."), "/");
    }

    #[test]
    fn writes_outside_the_declared_prefixes_are_refused() {
        let quiet = Sandbox::parse(CONFIG, "/bin/quiet");
        assert!(quiet.permits_path("/etc/hostname", false));
        assert!(!quiet.permits_path("/tmp/file", true));
        assert!(!quiet.permits_path("/etc/hostname", true));
    }

    #[test]
    fn spawn_exec_and_signal_are_denied_by_default() {
        let quiet = Sandbox::parse(CONFIG, "/bin/quiet");
        // No policy applies to unrestricted programs.
        let open = Sandbox::default();
        assert!(!open.is_active());
        assert!(quiet.permits_path("/etc/passwd", false));
        assert!(!quiet.spawn && !quiet.exec && !quiet.signals);
    }

    #[test]
    fn longest_matching_section_wins() {
        let config = "[/bin/a]\nread = /tmp\n[/bin/a/special]\nread = /mnt\nwrite = /mnt\n";
        let special = Sandbox::parse(config, "/bin/a/special");
        assert!(special.permits_path("/mnt/x", true));
        assert!(!special.permits_path("/tmp/x", false));
        let parent = Sandbox::parse(config, "/bin/a/other");
        assert!(parent.permits_path("/tmp/x", false));
    }

    #[test]
    fn a_missing_section_leaves_the_program_unrestricted() {
        let sandbox = Sandbox::parse("", "/bin/sh");
        assert!(!sandbox.is_active());
        assert!(sandbox.permits_path("/anything", true));
    }
}
