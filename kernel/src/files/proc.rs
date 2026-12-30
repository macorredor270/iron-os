//! The few `/proc` files Node and libuv read. Each `open` takes a snapshot of
//! the caller's own data; no other process is visible, so there is no
//! `/proc/<pid>`.

use super::*;
use alloc::format;

/// Contents of a `/proc` file, or `None` when the path is not one.
// shortcut: `maps` has no file names or offsets; no
// listing of `/proc/self/fd`, and `stat`/`access` answer `ENOENT`; add them
// with a real procfs when a program needs one.
pub(super) fn content(process: &Process, user: &dyn UserSpace, path: &str) -> Option<String> {
    let path = own(process, path);
    let page_kib = PAGE / 1024;
    let rss = process.resident_pages;
    Some(match path.as_str() {
        "/proc/meminfo" => {
            let (total, free) = user.memory_bytes();
            format!(
                "MemTotal: {} kB\nMemFree: {} kB\nMemAvailable: {} kB\n\
                 Buffers: 0 kB\nCached: 0 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n",
                total / 1024,
                free / 1024,
                free / 1024
            )
        }
        "/proc/mounts" | "/proc/self/mounts" | "/etc/mtab" => crate::mounts::table(),
        "/proc/uptime" => {
            let ns = user.uptime_ns();
            format!("{}.{:02} 0.00\n", ns / 1_000_000_000, ns / 10_000_000 % 100)
        }
        // One CPU is scheduled; its model is not reported.
        "/proc/cpuinfo" => String::from("processor\t: 0\n\n"),
        "/proc/stat" => {
            let [busy_user, busy_system, idle] = crate::sched::cpu_ticks().map(user_hz);
            let line = format!("{busy_user} 0 {busy_system} {idle} 0 0 0 0 0 0");
            let mut text = format!("cpu  {line}\ncpu0 {line}\n");
            let uptime = user.uptime_ns();
            if let Some(now) = crate::rtc::now_ns(uptime) {
                text.push_str(&format!("btime {}\n", (now - uptime) / 1_000_000_000));
            }
            text
        }
        "/proc/self/maps" => maps(user),
        "/proc/self/cmdline" => crate::process::info(process.tgid)?.cmdline,
        "/proc/self/statm" => format!("{rss} {rss} 0 0 0 0 0\n"),
        "/proc/self/stat" => {
            let name = process.executable.rsplit('/').next().unwrap_or("");
            // Fields 4 to 52; the fault counts (10, 12), CPU times (14, 15) and
            // rss (24) are known, plus vsize (23) as at least the resident size.
            let mut fields = [0u64; 49];
            let (mut utime, mut stime) = crate::sched::process_usage();
            if let Some(info) = crate::process::info(process.tgid) {
                fields[0] = info.ppid.into();
                fields[5 - 4] = info.pgid.into();
                fields[6 - 4] = info.sid.into();
                utime += info.dead.0;
                stime += info.dead.1;
                fields[16 - 4] = user_hz(info.children.0);
                fields[17 - 4] = user_hz(info.children.1);
            }
            fields[14 - 4] = user_hz(utime);
            fields[15 - 4] = user_hz(stime);
            fields[10 - 4] = process.minflt;
            fields[12 - 4] = process.majflt;
            fields[23 - 4] = rss * PAGE;
            fields[24 - 4] = rss;
            stat_line(process.tgid, name, 'R', &fields)
        }
        "/proc/self/status" => {
            let name = process.executable.rsplit('/').next().unwrap_or("");
            format!(
                "Name:\t{name}\nState:\tR (running)\nTgid:\t{}\nPid:\t{}\n\
                 {}VmHWM:\t{} kB\nVmRSS:\t{} kB\n",
                process.tgid,
                process.pid,
                id_lines(&process.cred),
                process.peak_pages * page_kib,
                rss * page_kib
            )
        }
        other => return other_process(other),
    })
}

fn id_lines(cred: &crate::cred::Cred) -> String {
    let c = cred;
    format!(
        "Uid:\t{}\t{}\t{}\t{}\nGid:\t{}\t{}\t{}\t{}\n",
        c.ruid, c.euid, c.suid, c.fsuid, c.rgid, c.egid, c.sgid, c.fsgid
    )
}

/// Owner of a `/proc` path: the effective ids of the process it describes.
pub(super) fn owner(process: &Process, path: &str) -> (u32, u32) {
    let first = path
        .strip_prefix("/proc/")
        .and_then(|rest| rest.split('/').next());
    let cred = match first {
        Some("self") => Some(process.cred.clone()),
        other => other
            .and_then(|pid| pid.parse().ok())
            .and_then(crate::process::info)
            .map(|info| info.cred),
    };
    cred.map_or((0, 0), |cred| (cred.euid, cred.egid))
}

/// `/proc/<pid>/...` of another process: only what Linux shows to anyone
/// (plus `exe`, as every account is root). Its memory use is not known here.
fn other_process(path: &str) -> Option<String> {
    let (pid, file) = path.strip_prefix("/proc/")?.split_once('/')?;
    let pid: u32 = pid.parse().ok()?;
    let info = crate::process::info(pid)?;
    let name = info.exe.rsplit('/').next().unwrap_or("");
    let state = if info.zombie { 'Z' } else { 'S' };
    Some(match file {
        "cmdline" => info.cmdline.clone(),
        "statm" => String::from("0 0 0 0 0 0 0\n"),
        "status" => format!(
            "Name:\t{name}\nState:\t{state}\nTgid:\t{pid}\nPid:\t{pid}\nPPid:\t{}\n\
             {}",
            info.ppid,
            id_lines(&info.cred)
        ),
        "stat" => {
            let (utime, stime) = crate::sched::thread_usage(info.thread_id);
            let mut fields = [0u64; 49];
            fields[0] = info.ppid.into();
            fields[5 - 4] = info.pgid.into();
            fields[6 - 4] = info.sid.into();
            fields[14 - 4] = user_hz(utime + info.dead.0);
            fields[15 - 4] = user_hz(stime + info.dead.1);
            fields[16 - 4] = user_hz(info.children.0);
            fields[17 - 4] = user_hz(info.children.1);
            stat_line(pid, name, state, &fields)
        }
        _ => return None,
    })
}

fn stat_line(pid: u32, name: &str, state: char, fields: &[u64]) -> String {
    let mut line = format!("{pid} ({name}) {state}");
    for value in fields {
        line.push_str(&format!(" {value}"));
    }
    line.push('\n');
    line
}

/// `/proc/<own pid>` is `/proc/self`.
fn own(process: &Process, path: &str) -> String {
    let mine = format!("/proc/{}", process.tgid);
    match path.strip_prefix(&mine) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("/proc/self{rest}"),
        _ => String::from(path),
    }
}

/// The path a relative name means when it starts inside `/proc`.
pub(super) fn absolute(process: &Process, dirfd: u64, path: String) -> String {
    // The usual names of the process's own descriptors.
    match path.as_str() {
        "/dev/stdin" => return String::from("/proc/self/fd/0"),
        "/dev/stdout" => return String::from("/proc/self/fd/1"),
        "/dev/stderr" => return String::from("/proc/self/fd/2"),
        _ => {}
    }
    if let Some(number) = path.strip_prefix("/dev/fd/") {
        return format!("/proc/self/fd/{number}");
    }
    if path.starts_with('/') || path.is_empty() {
        return path;
    }
    let directory = if dirfd as i32 == AT_FDCWD {
        process.fs.lock().proc_cwd.clone()
    } else {
        process.files.lock().get(dirfd).ok().and_then(|file| {
            // A `/proc` directory keeps its own path in the first line.
            let listing = file.snapshot.as_ref().filter(|_| file.directory)?;
            listing.lines().next().map(String::from)
        })
    };
    match directory {
        Some(directory) => crate::sandbox::normalise(&directory, &path),
        None => path,
    }
}

/// Scheduler ticks in the 100 Hz unit (`USER_HZ`) of `/proc`.
fn user_hz(ticks: u64) -> u64 {
    if ticks == 0 {
        0
    } else {
        ticks.saturating_mul(100) / crate::sched::ticks_per_second()
    }
}

/// Adjacent pages with the same rights are one line, as in Linux.
fn maps(user: &dyn UserSpace) -> String {
    use crate::process::{PAGE_EXEC, PAGE_READ, PAGE_WRITE};
    let mut text = String::new();
    let mut run: Option<(u64, u64, u8)> = None;
    let line = |text: &mut String, (start, end, flags): (u64, u64, u8)| {
        let bit = |mask, letter| if flags & mask != 0 { letter } else { '-' };
        text.push_str(&format!(
            "{start:08x}-{end:08x} {}{}{}p 00000000 00:00 0 \n",
            bit(PAGE_READ, 'r'),
            bit(PAGE_WRITE, 'w'),
            bit(PAGE_EXEC, 'x')
        ));
    };
    user.user_pages(&mut |page, flags| {
        let flags = flags & (PAGE_READ | PAGE_WRITE | PAGE_EXEC);
        match &mut run {
            Some((_, end, rights)) if *end == page && *rights == flags => *end += PAGE,
            _ => {
                if let Some(done) = run.replace((page, page + PAGE, flags)) {
                    line(&mut text, done);
                }
            }
        }
    });
    if let Some(done) = run {
        line(&mut text, done);
    }
    text
}

/// Target of the `/proc/self` symbolic links.
pub(super) fn link(process: &Process, path: &str) -> Option<Result<String, i64>> {
    let path = &own(process, path);
    if let Some(pid) = path
        .strip_prefix("/proc/")
        .and_then(|rest| rest.strip_suffix("/exe"))
        .and_then(|pid| pid.parse().ok())
    {
        return Some(crate::process::info(pid).ok_or(ENOENT).and_then(|info| {
            if process.cred.may_inspect(&info.cred) {
                Ok(info.exe)
            } else {
                Err(EACCES)
            }
        }));
    }
    if path == "/proc/self/exe" {
        return Some(Ok(process.executable.clone()));
    }
    let fd = fd_of(path)?;
    Some((|| {
        let file = process.files.lock().get(fd).map_err(|_| ENOENT)?;
        if file.duplex.is_some() || file.socket.is_some() {
            Ok(String::from("socket:[0]"))
        } else if file.pipe.is_some() {
            Ok(String::from("pipe:[0]"))
        } else if file.directory {
            with_fs(&process.cred, |fs| fs.path_of(file.ino))
        } else {
            // A current name of the inode; a deleted file has none.
            with_fs(&process.cred, |fs| {
                name_of(fs, ROOT, "", file.ino, 0).ok_or(ENOENT)
            })
        }
    })())
}

fn fd_of(path: &str) -> Option<u64> {
    path.strip_prefix("/proc/self/fd/")?.parse().ok()
}

fn name_of(
    fs: &mut vfs::FileSystem,
    directory: Ino,
    prefix: &str,
    wanted: Ino,
    depth: u32,
) -> Option<String> {
    for entry in fs.entries(directory).ok()? {
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        let path = format!("{prefix}/{}", entry.name);
        if entry.ino == wanted {
            return Some(path);
        }
        if depth < 32
            && fs.is_directory(entry.ino)
            && let Some(found) = name_of(fs, entry.ino, &path, wanted, depth + 1)
        {
            return Some(found);
        }
    }
    None
}

/// What a `/proc` path is; `stat`, `access` and `open` all go through here.
pub(super) enum Entry {
    File,
    Link,
    /// `(d_type, name)` of each child.
    Directory(Vec<(u8, String)>),
}

const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;
const DT_LNK: u8 = 10;

pub(super) fn entry(process: &Process, user: &dyn UserSpace, path: &str) -> Option<Entry> {
    let list = |items: &[(u8, &str)]| {
        Entry::Directory(
            items
                .iter()
                .map(|&(kind, name)| (kind, String::from(name)))
                .collect(),
        )
    };
    let path = own(process, path.strip_suffix('/').unwrap_or(path));
    Some(match path.as_str() {
        "/proc" => {
            let mut children: Vec<(u8, String)> = ["cpuinfo", "meminfo", "stat", "uptime"]
                .iter()
                .map(|&name| (DT_REG, String::from(name)))
                .collect();
            children.push((DT_DIR, String::from("self")));
            children.extend(
                crate::process::pids()
                    .iter()
                    .map(|pid| (DT_DIR, format!("{pid}"))),
            );
            Entry::Directory(children)
        }
        "/proc/self" => list(&[
            (DT_REG, "cmdline"),
            (DT_LNK, "exe"),
            (DT_DIR, "fd"),
            (DT_REG, "maps"),
            (DT_REG, "stat"),
            (DT_REG, "statm"),
            (DT_REG, "status"),
        ]),
        "/proc/self/fd" => {
            let files = process.files.lock();
            Entry::Directory(
                files
                    .slots
                    .iter()
                    .enumerate()
                    .filter(|(_, slot)| slot.is_some())
                    .map(|(fd, _)| (DT_LNK, format!("{fd}")))
                    .collect(),
            )
        }
        "/proc/self/exe" => Entry::Link,
        other => match fd_of(other) {
            Some(fd) => {
                process.files.lock().get(fd).ok()?;
                Entry::Link
            }
            // shortcut: builds the content to learn that it exists.
            None => match other.strip_prefix("/proc/").map(|rest| {
                let (pid, file) = rest.split_once('/').unwrap_or((rest, ""));
                (pid.parse::<u32>().ok(), file)
            }) {
                Some((Some(pid), "")) if crate::process::info(pid).is_some() => list(&[
                    (DT_REG, "cmdline"),
                    (DT_LNK, "exe"),
                    (DT_REG, "stat"),
                    (DT_REG, "statm"),
                    (DT_REG, "status"),
                ]),
                Some((Some(pid), "exe")) if crate::process::info(pid).is_some() => Entry::Link,
                _ => content(process, user, other).map(|_| Entry::File)?,
            },
        },
    })
}

/// `stat` of a `/proc` entry itself (links are not followed).
pub(super) fn stat(kind: &Entry) -> Stat {
    Stat {
        ino: 0,
        mode: match kind {
            Entry::File => 0o100_444,
            Entry::Link => 0o120_777,
            Entry::Directory(_) => 0o040_555,
        },
        links: 1,
        uid: 0,
        gid: 0,
        size: 0,
        rdev: 0,
        modified: 0,
    }
}
