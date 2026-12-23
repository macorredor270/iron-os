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
    let page_kib = PAGE / 1024;
    let rss = process.resident_pages;
    Some(match path {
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
        "/proc/uptime" => {
            let ns = user.uptime_ns();
            format!("{}.{:02} 0.00\n", ns / 1_000_000_000, ns / 10_000_000 % 100)
        }
        // One CPU is scheduled; its model is not reported.
        "/proc/cpuinfo" => String::from("processor\t: 0\n\n"),
        "/proc/stat" => {
            let [busy_user, busy_system, idle] = crate::sched::cpu_ticks().map(user_hz);
            let line = format!("{busy_user} 0 {busy_system} {idle} 0 0 0 0 0 0");
            format!("cpu  {line}\ncpu0 {line}\n")
        }
        "/proc/self/maps" => maps(user),
        "/proc/self/statm" => format!("{rss} {rss} 0 0 0 0 0\n"),
        "/proc/self/stat" => {
            let name = process.executable.rsplit('/').next().unwrap_or("");
            // Fields 4 to 52; the fault counts (10, 12), CPU times (14, 15) and
            // rss (24) are known, plus vsize (23) as at least the resident size.
            let mut fields = [0u64; 49];
            let (utime, stime) = crate::sched::process_usage();
            fields[14 - 4] = user_hz(utime);
            fields[15 - 4] = user_hz(stime);
            fields[10 - 4] = process.minflt;
            fields[12 - 4] = process.majflt;
            fields[23 - 4] = rss * PAGE;
            fields[24 - 4] = rss;
            let mut line = format!("{} ({name}) R", process.tgid);
            for value in fields {
                line.push_str(&format!(" {value}"));
            }
            line.push('\n');
            line
        }
        "/proc/self/status" => {
            let name = process.executable.rsplit('/').next().unwrap_or("");
            format!(
                "Name:\t{name}\nState:\tR (running)\nTgid:\t{}\nPid:\t{}\n\
                 Uid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nVmHWM:\t{} kB\nVmRSS:\t{} kB\n",
                process.tgid,
                process.pid,
                process.peak_pages * page_kib,
                rss * page_kib
            )
        }
        _ => return None,
    })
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
            with_fs(|fs| fs.path_of(file.ino))
        } else {
            // A current name of the inode; a deleted file has none.
            with_fs(|fs| name_of(fs, ROOT, "", file.ino, 0).ok_or(ENOENT))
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
        if entry.ino as u64 == wanted as u64 {
            return Some(path);
        }
        if depth < 32 && fs.is_directory(entry.ino) {
            if let Some(found) = name_of(fs, entry.ino, &path, wanted, depth + 1) {
                return Some(found);
            }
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
    Some(match path.strip_suffix('/').unwrap_or(path) {
        "/proc" => list(&[
            (DT_REG, "cpuinfo"),
            (DT_REG, "meminfo"),
            (DT_DIR, "self"),
            (DT_REG, "stat"),
            (DT_REG, "uptime"),
        ]),
        "/proc/self" => list(&[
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
            None => content(process, user, other).map(|_| Entry::File)?,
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
