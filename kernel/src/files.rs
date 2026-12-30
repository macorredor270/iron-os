//! File descriptors and the file-related Linux system calls.
//!
//! Every process has a [`Files`] table: descriptor -> shared [`OpenFile`]
//! (offset and status flags are shared after `dup`, like Linux open file
//! descriptions). Paths are resolved in the system tree ([`crate::vfs`])
//! relative to the process' working directory or a directory descriptor.
//! Device semantics live here: the console goes through the TTY, `/dev/null`
//! and `/dev/zero` work; `/dev/random` and `/dev/urandom` exist but reads are
//! disabled until the kernel has a cryptographically secure random source.

extern crate alloc;

mod copy;
mod events;
mod locks;
mod meta;
mod netlink;
mod proc;
mod sockets;

pub use copy::*;
pub use events::*;
pub use locks::{fcntl, flock};
pub use meta::*;
pub use sockets::*;

use crate::cred::{Cred, R, W};
use crate::errno::*;
use crate::linux::{Process, StatLayout, UserSpace};
use crate::pipe::{self, POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT, Pipe, PipeEnd};
use crate::sched;
use crate::sync::SpinLock;
use crate::vfs::{self, Device, Ino, Node, ROOT, Stat};
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

static POLL_EPOCH: AtomicU64 = AtomicU64::new(0);

pub fn poll_channel() -> usize {
    &POLL_EPOCH as *const AtomicU64 as usize
}

pub fn poll_epoch() -> u64 {
    POLL_EPOCH.load(Ordering::Acquire)
}

/// Wakes any thread currently waiting inside `poll`/`ppoll`.
/// Safe from interrupt handlers.
pub fn wake_poll() {
    POLL_EPOCH.fetch_add(1, Ordering::Release);
    sched::wake(poll_channel());
}

const PAGE: u64 = 4096;
pub const AT_FDCWD: i32 = -100;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_EMPTY_PATH: u64 = 0x1000;
const MAX_FILES: usize = 1024;
/// Largest single read/write handled at once.
const MAX_TRANSFER: usize = 1 << 20;
/// Piece of a long transfer that is copied at a time.
const COPY_CHUNK: usize = 64 << 10;

const O_ACCMODE: u32 = 3;
const O_WRONLY: u32 = 1;
const O_RDWR: u32 = 2;
const O_CREAT: u32 = 0x40;
const O_EXCL: u32 = 0x80;
const O_TRUNC: u32 = 0x200;
const O_APPEND: u32 = 0x400;
const O_NONBLOCK: u32 = 0x800;
const O_CLOEXEC: u32 = 0x80000;

/// Flag values that differ between ABIs: (O_DIRECTORY, O_NOFOLLOW).
fn arch_flags(layout: StatLayout) -> (u32, u32) {
    match layout {
        StatLayout::Generic64 => (0x4000, 0x8000),
        StatLayout::X86_64 | StatLayout::I386Stat64 => (0x1_0000, 0x2_0000),
    }
}

/// An open file description.
pub struct OpenFile {
    pub ino: Ino,
    pub device: Option<Device>,
    pub pipe: Option<PipeEnd>,
    /// Shared Unix98 pseudoterminal endpoint, if this descriptor is a PTY.
    pub pty: Option<Arc<crate::pty::Pty>>,
    /// True for the master endpoint; false for the slave endpoint.
    pub pty_master: bool,
    /// `Some` for an end of an `AF_UNIX` `socketpair`: `pipe` is the receiving
    /// half and this the sending half, emptied by `shutdown(SHUT_WR)`.
    duplex: Option<SpinLock<Option<PipeEnd>>>,
    /// Contents of a `/proc` file, taken when it was opened.
    snapshot: Option<String>,
    inotify: Option<Arc<crate::inotify::Inotify>>,
    /// A `NETLINK_ROUTE` socket.
    netlink: Option<SpinLock<netlink::Netlink>>,
    /// A network socket (H10); closed when the last descriptor goes away.
    socket: Option<Arc<SocketHandle>>,
    /// An `AF_UNIX` socket, from `socket` or `socketpair`.
    unix: Option<Arc<sockets::unix::Sock>>,
    /// Holds the display in graphics mode while `/dev/fb0` is open (B7).
    #[allow(dead_code)] // kept for its Drop (leaves graphics mode)
    fb: Option<Arc<FbHandle>>,
    eventfd: Option<Arc<EventCounter>>,
    timerfd: Option<Arc<TimerFd>>,
    epoll: Option<Arc<Epoll>>,
    /// fsuid and fsgid of the creator, for `fstat` of what has no inode.
    owner: (u32, u32),
    pub directory: bool,
    offset: SpinLock<u64>,
    /// Access mode and status flags (O_APPEND, O_NONBLOCK...).
    flags: SpinLock<u32>,
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        locks::release_file(self);
        if let Some(pty) = &self.pty {
            if self.pty_master {
                pty.close_master();
            } else {
                pty.close_slave();
            }
            if pty.fully_closed() {
                let path = alloc::format!("/dev/pts/{}", pty.id());
                let _ = vfs::with(|fs| fs.unlink(ROOT, &path));
            }
        }
    }
}

impl OpenFile {
    fn readable(&self) -> bool {
        *self.flags.lock() & O_ACCMODE != O_WRONLY
    }
    fn writable(&self) -> bool {
        matches!(*self.flags.lock() & O_ACCMODE, O_WRONLY | O_RDWR)
    }
    /// An end of an `AF_UNIX` socket pair: local IPC, never the network.
    pub(crate) fn is_unix_pair(&self) -> bool {
        self.duplex.is_some()
    }
    /// A file of the tree or `/proc`: it has an offset and an end.
    fn is_regular(&self) -> bool {
        self.device.is_none()
            && self.pipe.is_none()
            && self.pty.is_none()
            && self.unix.is_none()
            && self.socket.is_none()
            && self.eventfd.is_none()
            && self.timerfd.is_none()
            && self.epoll.is_none()
            && self.inotify.is_none()
            && self.netlink.is_none()
            && !self.directory
    }
    fn nonblocking(&self) -> bool {
        *self.flags.lock() & O_NONBLOCK != 0
    }
}

#[derive(Clone)]
struct Slot {
    file: Arc<OpenFile>,
    close_on_exec: bool,
}

/// Descriptor table of a process.
#[derive(Clone, Default)]
pub struct Files {
    slots: Vec<Option<Slot>>,
    /// Owner of the record locks taken through this table.
    locks: locks::Table,
}

impl core::fmt::Debug for Files {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            formatter,
            "Files({} open)",
            self.slots.iter().flatten().count()
        )
    }
}

impl Files {
    /// Descriptors 0, 1 and 2 on `/dev/console`.
    pub fn standard() -> Self {
        let mut files = Files::default();
        let console = vfs::with(|fs| fs.lookup(ROOT, "/dev/console", true).ok()).flatten();
        let file = Arc::new(OpenFile {
            owner: (0, 0),
            ino: console.unwrap_or(0),
            device: Some(Device::Console),
            pipe: None,
            pty: None,
            pty_master: false,
            duplex: None,
            unix: None,
            snapshot: None,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: None,
            inotify: None,
            netlink: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR),
        });
        for _ in 0..3 {
            let _ = files.insert(file.clone(), false, 0);
        }
        files
    }

    pub(crate) fn get(&self, fd: u64) -> Result<Arc<OpenFile>, i64> {
        let fd = fd as i32;
        if fd < 0 {
            return Err(EBADF);
        }
        self.slots
            .get(fd as usize)
            .and_then(|slot| slot.as_ref())
            .map(|slot| slot.file.clone())
            .ok_or(EBADF)
    }

    fn insert(
        &mut self,
        file: Arc<OpenFile>,
        close_on_exec: bool,
        minimum: usize,
    ) -> Result<i64, i64> {
        let index = (minimum..MAX_FILES)
            .find(|&index| self.slots.get(index).is_none_or(|slot| slot.is_none()))
            .ok_or(EMFILE)?;
        if self.slots.len() <= index {
            self.slots.resize(index + 1, None);
        }
        self.slots[index] = Some(Slot {
            file,
            close_on_exec,
        });
        Ok(index as i64)
    }

    fn put(&mut self, fd: usize, file: Arc<OpenFile>, close_on_exec: bool) {
        if self.slots.len() <= fd {
            self.slots.resize(fd + 1, None);
        }
        let old = self.slots[fd].replace(Slot {
            file,
            close_on_exec,
        });
        if let Some(old) = old {
            self.locks.closed(&old.file);
        }
    }

    fn close(&mut self, fd: u64) -> Result<(), i64> {
        let fd = fd as i32;
        if fd < 0 {
            return Err(EBADF);
        }
        match self.slots.get_mut(fd as usize) {
            Some(slot) if slot.is_some() => {
                if let Some(old) = slot.take() {
                    self.locks.closed(&old.file);
                }
                Ok(())
            }
            _ => Err(EBADF),
        }
    }

    /// Drops descriptors marked close-on-exec (used by `execve`, H7).
    pub fn close_on_exec(&mut self) {
        for slot in self.slots.iter_mut() {
            if let Some(old) = slot.take_if(|slot| slot.close_on_exec) {
                self.locks.closed(&old.file);
            }
        }
    }

    /// True if `fd` refers to the console (for `isatty`-style checks).
    pub fn is_console(&self, fd: u64) -> bool {
        self.get(fd).is_ok_and(|file| {
            file.device == Some(Device::Console) || (file.pty.is_some() && !file.pty_master)
        })
    }
}

/// The file tree on behalf of `cred`, whose permissions it enforces.
fn with_fs<R>(
    cred: &Arc<Cred>,
    body: impl FnOnce(&mut vfs::FileSystem) -> Result<R, i64>,
) -> Result<R, i64> {
    vfs::with(|fs| {
        fs.actor = (cred.fsuid != 0).then(|| cred.clone());
        let result = body(fs);
        fs.actor = None;
        result
    })
    .unwrap_or(Err(ENOSYS))
}

/// Reads a NUL-terminated path from user memory.
pub fn read_path(user: &mut dyn UserSpace, mut address: u64) -> Result<String, i64> {
    let mut bytes = Vec::new();
    loop {
        let chunk = (PAGE - address % PAGE).min(64) as usize;
        let mut buffer = [0u8; 64];
        if !user.copy_from_user(address, &mut buffer[..chunk]) {
            return Err(EFAULT);
        }
        if let Some(end) = buffer[..chunk].iter().position(|&byte| byte == 0) {
            bytes.extend_from_slice(&buffer[..end]);
            break;
        }
        bytes.extend_from_slice(&buffer[..chunk]);
        if bytes.len() >= vfs::PATH_MAX {
            return Err(ENAMETOOLONG);
        }
        address += chunk as u64;
    }
    String::from_utf8(bytes).map_err(|_| EINVAL)
}

fn cwd(process: &Process) -> Ino {
    let cwd = process.fs.lock().cwd;
    if cwd == 0 { ROOT } else { cwd }
}

/// Directory a relative `path` starts from: the working directory or `dirfd`.
fn base(process: &Process, dirfd: u64, path: &str) -> Result<Ino, i64> {
    if path.starts_with('/') || dirfd as i32 == AT_FDCWD {
        return Ok(cwd(process));
    }
    let file = process.files.lock().get(dirfd)?;
    if !file.directory {
        return Err(ENOTDIR);
    }
    // `/proc` directories have no inode to resolve against.
    if file.snapshot.is_some() {
        return Err(ENOENT);
    }
    Ok(file.ino)
}

fn result(value: Result<i64, i64>) -> i64 {
    value.unwrap_or_else(|error| -error)
}

pub fn openat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    flags: u64,
    mode: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let path = proc::absolute(process, dirfd, path);
        let flags = flags as u32;
        let (o_directory, o_nofollow) = arch_flags(user.stat_layout());
        let start = base(process, dirfd, &path)?;
        let umask = process.fs.lock().umask;
        let listing = match proc::entry(process, user, &path) {
            Some(proc::Entry::Directory(children)) => Some(
                // First line: the directory's path, for relative lookups.
                core::iter::once(alloc::format!("{path}\n"))
                    .chain(
                        children
                            .iter()
                            .map(|(kind, name)| alloc::format!("{kind} {name}\n")),
                    )
                    .collect::<String>(),
            ),
            // Reopening `/proc/self/fd/N` shares the open description.
            Some(proc::Entry::Link) if path != "/proc/self/exe" => {
                let number = path.rsplit('/').next().and_then(|n| n.parse().ok());
                let mut files = process.files.lock();
                let file = files.get(number.ok_or(ENOENT)?)?;
                return files.insert(file, flags & O_CLOEXEC != 0, 0);
            }
            _ => None,
        };
        let directory = listing.is_some();
        if let Some(snapshot) = listing.or_else(|| proc::content(process, user, &path)) {
            if flags & (O_ACCMODE | O_TRUNC) != 0 {
                return Err(EACCES);
            }
            let file = Arc::new(OpenFile {
                owner: (process.cred.fsuid, process.cred.fsgid),
                ino: 0,
                device: None,
                pipe: None,
                pty: None,
                pty_master: false,
                duplex: None,
                unix: None,
                snapshot: Some(snapshot),
                socket: None,
                fb: None,
                eventfd: None,
                timerfd: None,
                epoll: None,
                inotify: None,
                netlink: None,
                directory,
                offset: SpinLock::new(0),
                flags: SpinLock::new(flags & O_NONBLOCK),
            });
            return process.files.lock().insert(file, flags & O_CLOEXEC != 0, 0);
        }
        // Opening the running program goes through its real path.
        let path = if path == "/proc/self/exe" {
            process.executable.clone()
        } else {
            path
        };
        let ino = with_fs(&process.cred, |fs| {
            let mut created = false;
            let ino = if flags & O_CREAT != 0 {
                match fs.lookup(start, &path, flags & o_nofollow == 0) {
                    Ok(_) if flags & O_EXCL != 0 => return Err(EEXIST),
                    Ok(ino) => ino,
                    Err(ENOENT) => {
                        created = true;
                        fs.create(
                            start,
                            &path,
                            Node::File(Vec::new()),
                            mode as u32 & !umask & 0o7777,
                        )?
                    }
                    Err(error) => return Err(error),
                }
            } else {
                fs.lookup(start, &path, flags & o_nofollow == 0)?
            };
            let inode = fs.inode(ino)?;
            let writing = matches!(flags & O_ACCMODE, O_WRONLY | O_RDWR);
            // O_PATH (0o10000000) opens the name, not the contents.
            if !created && flags & 0o10000000 == 0 {
                let mut mask = if flags & O_ACCMODE == O_WRONLY { 0 } else { R };
                if writing || flags & O_TRUNC != 0 {
                    mask |= W;
                }
                fs.access(ino, mask)?;
            }
            match &inode.node {
                Node::Symlink(_) => return Err(ELOOP),
                Node::Socket(_) => return Err(ENXIO),
                Node::Directory(_) if writing => return Err(EISDIR),
                node if flags & o_directory != 0 && !matches!(node, Node::Directory(_)) => {
                    return Err(ENOTDIR);
                }
                Node::File(_) if flags & O_TRUNC != 0 && writing => fs.truncate(ino, 0)?,
                _ => {}
            }
            Ok(ino)
        })?;
        let (device, directory) = with_fs(&process.cred, |fs| {
            Ok(match &fs.inode(ino)?.node {
                Node::Device(device) => (Some(*device), false),
                Node::Directory(_) => (None, true),
                _ => (None, false),
            })
        })?;
        let fb = match device {
            Some(Device::Framebuffer) if crate::fb::acquire() => Some(Arc::new(FbHandle)),
            Some(Device::Framebuffer) => return Err(ENODEV),
            Some(Device::Mouse) if !crate::fb::mouse_present() => return Err(ENODEV),
            _ => None,
        };
        let (pty, pty_master) = match device {
            Some(Device::Ptmx) => (Some(crate::pty::open_master()), true),
            Some(Device::PtySlave(number)) => (Some(crate::pty::open_slave(number)?), false),
            _ => (None, false),
        };
        let file = Arc::new(OpenFile {
            owner: (process.cred.fsuid, process.cred.fsgid),
            ino,
            device,
            pipe: None,
            pty,
            pty_master,
            duplex: None,
            unix: None,
            snapshot: None,
            socket: None,
            fb,
            eventfd: None,
            timerfd: None,
            epoll: None,
            inotify: None,
            netlink: None,
            directory,
            offset: SpinLock::new(0),
            flags: SpinLock::new(flags & (O_ACCMODE | O_APPEND | O_NONBLOCK)),
        });
        process.files.lock().insert(file, flags & O_CLOEXEC != 0, 0)
    })())
}

/// `socketpair(AF_UNIX, SOCK_STREAM)`: two pipes crossed over, which is what
/// libuv needs for the stdio of a child process.
// shortcut: stream only.
pub fn socketpair(
    process: &mut Process,
    user: &mut dyn UserSpace,
    domain: u64,
    kind: u64,
    fds_addr: u64,
) -> i64 {
    result((|| {
        const AF_UNIX: u64 = 1;
        const SOCK_STREAM: u32 = 1;
        if domain != AF_UNIX {
            return Err(EAFNOSUPPORT);
        }
        let kind = kind as u32;
        if kind & !(O_NONBLOCK | O_CLOEXEC) != SOCK_STREAM {
            return Err(EPROTONOSUPPORT);
        }
        let (first_read, second_write) = Pipe::pair();
        let (second_read, first_write) = Pipe::pair();
        let end = |receive, send| {
            Arc::new(OpenFile {
                owner: (process.cred.fsuid, process.cred.fsgid),
                ino: 0,
                device: None,
                pipe: Some(receive),
                pty: None,
                pty_master: false,
                duplex: Some(SpinLock::new(Some(send))),
                unix: Some(sockets::unix::pair_end(process)),
                snapshot: None,
                socket: None,
                fb: None,
                eventfd: None,
                timerfd: None,
                epoll: None,
                inotify: None,
                netlink: None,
                directory: false,
                offset: SpinLock::new(0),
                flags: SpinLock::new(O_RDWR | (kind & O_NONBLOCK)),
            })
        };
        let cloexec = kind & O_CLOEXEC != 0;
        let mut files = process.files.lock();
        let first = files.insert(end(first_read, first_write), cloexec, 0)?;
        let second = match files.insert(end(second_read, second_write), cloexec, 0) {
            Ok(second) => second,
            Err(error) => {
                let _ = files.close(first as u64);
                return Err(error);
            }
        };
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&(first as i32).to_le_bytes());
        bytes[4..].copy_from_slice(&(second as i32).to_le_bytes());
        if !user.copy_to_user(fds_addr, &bytes) {
            let _ = files.close(first as u64);
            let _ = files.close(second as u64);
            return Err(EFAULT);
        }
        Ok(0)
    })())
}

/// Creates a connected pipe `(read_fd, write_fd)` and writes both to `fds_addr`.
pub fn pipe(process: &mut Process, user: &mut dyn UserSpace, fds_addr: u64, flags: u64) -> i64 {
    result((|| {
        let flags = flags as u32;
        if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let cloexec = flags & O_CLOEXEC != 0;
        let nonblock = flags & O_NONBLOCK;
        let (read_end, write_end) = Pipe::pair();
        let read_file = Arc::new(OpenFile {
            owner: (process.cred.fsuid, process.cred.fsgid),
            ino: 0,
            device: None,
            pipe: Some(read_end),
            pty: None,
            pty_master: false,
            duplex: None,
            unix: None,
            snapshot: None,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: None,
            inotify: None,
            netlink: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(nonblock),
        });
        let write_file = Arc::new(OpenFile {
            owner: (process.cred.fsuid, process.cred.fsgid),
            ino: 0,
            device: None,
            pipe: Some(write_end),
            pty: None,
            pty_master: false,
            duplex: None,
            unix: None,
            snapshot: None,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: None,
            inotify: None,
            netlink: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_WRONLY | nonblock),
        });
        let rfd = process.files.lock().insert(read_file, cloexec, 0)?;
        let wfd = match process.files.lock().insert(write_file, cloexec, 0) {
            Ok(wfd) => wfd,
            Err(error) => {
                let _ = process.files.lock().close(rfd as u64);
                return Err(error);
            }
        };
        let mut pair = [0u8; 8];
        pair[..4].copy_from_slice(&(rfd as i32).to_le_bytes());
        pair[4..8].copy_from_slice(&(wfd as i32).to_le_bytes());
        if !user.copy_to_user(fds_addr, &pair) {
            let _ = process.files.lock().close(wfd as u64);
            let _ = process.files.lock().close(rfd as u64);
            return Err(EFAULT);
        }
        Ok(0)
    })())
}

pub fn close(process: &mut Process, fd: u64) -> i64 {
    result(process.files.lock().close(fd).map(|_| 0))
}

/// Reads up to `length` bytes from `file` at its offset (or `at`).
fn read_file(
    process: &Process,
    user: &mut dyn UserSpace,
    file: &OpenFile,
    length: usize,
    at: Option<u64>,
) -> Result<Vec<u8>, i64> {
    if !file.readable() {
        return Err(EBADF);
    }
    let length = length.min(MAX_TRANSFER);
    if file.epoll.is_some() {
        return Err(EINVAL);
    }
    if let Some(netlink) = &file.netlink {
        let mut data = netlink.lock().receive(false)?;
        data.truncate(length);
        return Ok(data);
    }
    if let Some(sock) = &file.unix {
        if sock.unconnected() {
            return Err(EINVAL);
        }
        if sock.is_datagram() {
            return sock.read(file.nonblocking(), length);
        }
    }
    if let Some(sock) = &file.socket {
        let mut buf = vec![0u8; length];
        let (n, _) = crate::net::recv(sock.id, &mut buf, file.nonblocking())?;
        buf.truncate(n);
        return Ok(buf);
    }
    if let Some(timer) = &file.timerfd {
        if length < 8 {
            return Err(EINVAL);
        }
        loop {
            let now = timer_now_ns(timer.clock, user.uptime_ns()).ok_or(EINVAL)?;
            if let Some(count) = timer.take_due(now) {
                sched::wake(timer.channel());
                wake_poll();
                return Ok(count.to_le_bytes().to_vec());
            }
            if file.nonblocking() {
                return Err(EAGAIN);
            }
            let wait = timer.wait_ms(now).map_or(1_000, |ms| ms.clamp(1, 1_000));
            sched::sleep_ms(wait);
        }
    }
    if let Some(event) = &file.eventfd {
        if length < 8 {
            return Err(EINVAL);
        }
        loop {
            let value = {
                let mut counter = event.value.lock();
                if *counter == 0 {
                    None
                } else {
                    let value = if event.semaphore { 1 } else { *counter };
                    *counter -= value;
                    Some(value)
                }
            };
            if let Some(value) = value {
                sched::wake(event.channel());
                wake_poll();
                return Ok(value.to_le_bytes().to_vec());
            }
            if file.nonblocking() {
                return Err(EAGAIN);
            }
            sched::wait_until(event.channel(), || *event.value.lock() != 0);
        }
    }
    if let Some(pty) = &file.pty {
        if !file.pty_master {
            crate::process::check_pty_read_foreground(
                process.pid,
                pty.foreground_group(),
                process.signals.blocked,
                process.signals.ignored_mask(),
            )?;
            return pty.read_slave(length, file.nonblocking());
        }
        return pty.read_master(length, file.nonblocking());
    }
    if let Some(PipeEnd::Read(pipe)) = &file.pipe {
        let mut buffer = vec![0u8; length.min(pipe::CAPACITY)];
        let count = pipe.read(&mut buffer, file.nonblocking())?;
        buffer.truncate(count);
        return Ok(buffer);
    }
    if let Some(watcher) = &file.inotify {
        loop {
            let events = watcher.take(length)?;
            if !events.is_empty() {
                return Ok(events);
            }
            if file.nonblocking() {
                return Err(EAGAIN);
            }
            if !sched::wait_until_interruptible(
                watcher.channel(),
                || watcher.readable(),
                crate::process::current_has_unblocked_signal,
            ) {
                return Err(EINTR);
            }
        }
    }
    if let Some(snapshot) = &file.snapshot {
        let mut offset = file.offset.lock();
        let start = (at.unwrap_or(*offset) as usize).min(snapshot.len());
        let end = start + length.min(snapshot.len() - start);
        if at.is_none() {
            *offset = end as u64;
        }
        return Ok(snapshot.as_bytes()[start..end].to_vec());
    }
    match file.device {
        Some(Device::Console) => {
            let mut buffer = vec![0u8; length.min(4096)];
            let count = user.console_read(process, &mut buffer, file.nonblocking())?;
            buffer.truncate(count);
            Ok(buffer)
        }
        Some(Device::Mouse) => {
            let mut buffer = vec![0u8; length.min(4096) / 4 * 4];
            if buffer.is_empty() {
                return Err(EINVAL);
            }
            loop {
                let n = crate::fb::mouse_read(&mut buffer);
                if n > 0 {
                    buffer.truncate(n);
                    return Ok(buffer);
                }
                if file.nonblocking() {
                    return Err(EAGAIN);
                }
                sched::wait_until(crate::fb::mouse_channel(), crate::fb::mouse_readable);
            }
        }
        Some(Device::Framebuffer) => Err(EINVAL),
        Some(Device::Ptmx | Device::PtySlave(_)) => Err(EIO),
        Some(Device::Null) => Ok(Vec::new()),
        Some(Device::Zero) => Ok(vec![0u8; length]),
        Some(Device::Random) => {
            // Only the seeded ChaCha20 generator (virtio-rng entropy) backs
            // `/dev/random` and `/dev/urandom`; without a seed they fail
            // rather than return predictable bytes.
            let mut buffer = vec![0u8; length.min(4096)];
            if crate::entropy::fill(&mut buffer) {
                Ok(buffer)
            } else {
                Err(ENOSYS)
            }
        }
        None if file.directory => Err(EISDIR),
        None => {
            let mut offset = file.offset.lock();
            let position = at.unwrap_or(*offset);
            let mut buffer = vec![0u8; length];
            let count = with_fs(&process.cred, |fs| fs.read(file.ino, position, &mut buffer))?;
            buffer.truncate(count);
            if at.is_none() {
                *offset = position + count as u64;
            }
            Ok(buffer)
        }
    }
}

fn write_file(
    process: &Process,
    user: &mut dyn UserSpace,
    file: &OpenFile,
    data: &[u8],
    at: Option<u64>,
) -> Result<usize, i64> {
    if file.timerfd.is_some() {
        return Err(EINVAL);
    }
    if !file.writable() {
        return Err(EBADF);
    }
    if file.epoll.is_some() {
        return Err(EINVAL);
    }
    if let Some(netlink) = &file.netlink {
        return netlink.lock().request(data);
    }
    if let Some(sock) = &file.socket {
        return crate::net::send(sock.id, data, None, file.nonblocking());
    }
    if let Some(event) = &file.eventfd {
        if data.len() != 8 {
            return Err(EINVAL);
        }
        let value = u64::from_le_bytes(data.try_into().unwrap());
        if value == u64::MAX {
            return Err(EINVAL);
        }
        loop {
            let written = {
                let mut counter = event.value.lock();
                if value <= u64::MAX - 2 && *counter <= u64::MAX - 2 - value {
                    *counter += value;
                    true
                } else {
                    false
                }
            };
            if written {
                sched::wake(event.channel());
                wake_poll();
                return Ok(8);
            }
            if file.nonblocking() {
                return Err(EAGAIN);
            }
            sched::wait_until(event.channel(), || {
                value <= u64::MAX - 2 && *event.value.lock() <= u64::MAX - 2 - value
            });
        }
    }
    if let Some(pty) = &file.pty {
        if file.pty_master {
            return pty.write_master(data, file.nonblocking());
        }
        let settings = pty.termios();
        crate::process::check_pty_write_foreground(
            process.pid,
            pty.foreground_group(),
            process.signals.blocked,
            process.signals.ignored_mask(),
            settings.lflag & crate::tty::TOSTOP != 0,
        )?;
        return pty.write_slave(data, file.nonblocking());
    }
    if let Some(sock) = &file.unix
        && sock.is_datagram()
    {
        let count = sockets::unix::send(
            process,
            sock,
            data.to_vec(),
            Default::default(),
            None,
            file.nonblocking(),
        )?;
        return Ok(count as usize);
    }
    if let Some(send) = &file.duplex {
        // Cloned out so the lock is not held while the write blocks.
        let pipe = send.lock().as_ref().map(|end| end.pipe().clone());
        return pipe.ok_or(EPIPE)?.write(data, file.nonblocking());
    }
    if let Some(PipeEnd::Write(pipe)) = &file.pipe {
        return pipe.write(data, file.nonblocking());
    }
    match file.device {
        Some(Device::Console) => {
            // OPOST/ONLCR/OCRNL/ONOCR/ONLRET are applied here; the driver
            // writes the resulting bytes verbatim.
            let post = crate::tty::post_process(data, crate::tty::get_termios().oflag);
            user.console_write(&post);
            Ok(data.len())
        }
        Some(Device::Framebuffer) => {
            let mut offset = file.offset.lock();
            let position = at.unwrap_or(*offset);
            let count = crate::fb::write(position, data);
            if at.is_none() {
                *offset = position + count as u64;
            }
            if count == 0 && !data.is_empty() {
                Err(ENOSPC)
            } else {
                Ok(count)
            }
        }
        Some(Device::Mouse) => Err(EINVAL),
        Some(Device::Ptmx | Device::PtySlave(_)) => Err(EIO),
        Some(_) => Ok(data.len()),
        None if file.directory => Err(EISDIR),
        None => {
            let append = *file.flags.lock() & O_APPEND != 0;
            let mut offset = file.offset.lock();
            let count = with_fs(&process.cred, |fs| {
                let position = match at {
                    Some(position) => position,
                    None if append => fs.stat(file.ino)?.size,
                    None => *offset,
                };
                let count = fs.write(file.ino, position, data)?;
                if at.is_none() {
                    *offset = position + count as u64;
                }
                Ok(count)
            })?;
            Ok(count)
        }
    }
}

pub fn read(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length: u64,
    at: Option<u64>,
) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if at.is_some()
            && (file.device.is_some()
                || file.pipe.is_some()
                || file.eventfd.is_some()
                || file.timerfd.is_some())
        {
            return Err(ESPIPE);
        }
        if length as usize > COPY_CHUNK && file.is_regular() && file.snapshot.is_none() {
            // Through a buffer that stays in the processor's cache.
            let mut done = 0;
            while done < length {
                let part = (length - done).min(COPY_CHUNK as u64);
                let data = read_file(process, user, &file, part as usize, at.map(|a| a + done))?;
                if !user.copy_to_user(address + done, &data) {
                    return if done > 0 {
                        Ok(done as i64)
                    } else {
                        Err(EFAULT)
                    };
                }
                done += data.len() as u64;
                if (data.len() as u64) < part {
                    break;
                }
            }
            return Ok(done as i64);
        }
        let data = read_file(process, user, &file, length as usize, at)?;
        if user.copy_to_user(address, &data) {
            Ok(data.len() as i64)
        } else {
            Err(EFAULT)
        }
    })())
}

pub fn write(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length: u64,
    at: Option<u64>,
) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if at.is_some()
            && (file.device.is_some_and(|d| d != Device::Framebuffer) || file.pipe.is_some())
        {
            return Err(ESPIPE);
        }
        let length = (length as usize).min(MAX_TRANSFER);
        if file.device == Some(Device::Framebuffer) {
            let mut offset = file.offset.lock();
            let position = at.unwrap_or(*offset);
            let Some(pixels) = crate::fb::direct(position, length) else {
                drop(offset);
                return write_whole(process, user, &file, address, length, at);
            };
            if !user.copy_from_user(address, pixels) {
                return Err(EFAULT);
            }
            if at.is_none() {
                *offset = position + pixels.len() as u64;
            }
            return Ok(pixels.len() as i64);
        }
        if length > COPY_CHUNK
            && file.is_regular()
            && file.snapshot.is_none()
            && *file.flags.lock() & O_APPEND == 0
        {
            let mut data = vec![0u8; COPY_CHUNK];
            let mut done = 0;
            while done < length {
                let part = &mut data[..(length - done).min(COPY_CHUNK)];
                let written = if user.copy_from_user(address + done as u64, part) {
                    write_file(process, user, &file, part, at.map(|a| a + done as u64))
                } else {
                    Err(EFAULT)
                };
                match written {
                    Ok(n) if n > 0 => done += n,
                    Ok(_) => break,
                    Err(_) if done > 0 => break,
                    Err(e) => return Err(e),
                }
            }
            return Ok(done as i64);
        }
        write_whole(process, user, &file, address, length, at)
    })())
}

fn write_whole(
    process: &mut Process,
    user: &mut dyn UserSpace,
    file: &OpenFile,
    address: u64,
    length: usize,
    at: Option<u64>,
) -> Result<i64, i64> {
    let mut data = vec![0u8; length];
    if !user.copy_from_user(address, &mut data) {
        return Err(EFAULT);
    }
    Ok(write_file(process, user, file, &data, at)? as i64)
}

/// `readv`/`writev`: `vector` points to `count` iovecs of two words.
pub fn vectored(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    vector: u64,
    count: u64,
    at: Option<u64>,
    writing: bool,
) -> i64 {
    if count > 1024 {
        return -EINVAL;
    }
    let word = user.word() as u64;
    let mut total = 0i64;
    for index in 0..count {
        let entry = vector + index * 2 * word;
        let mut raw = [0u8; 16];
        if !user.copy_from_user(entry, &mut raw[..2 * word as usize]) {
            return if total > 0 { total } else { -EFAULT };
        }
        let (base, length) = if word == 8 {
            (
                u64::from_le_bytes(raw[..8].try_into().unwrap()),
                u64::from_le_bytes(raw[8..16].try_into().unwrap()),
            )
        } else {
            (
                u32::from_le_bytes(raw[..4].try_into().unwrap()) as u64,
                u32::from_le_bytes(raw[4..8].try_into().unwrap()) as u64,
            )
        };
        if length == 0 {
            continue;
        }
        let at = at.map(|start| start.saturating_add(total as u64));
        let done = if writing {
            write(process, user, fd, base, length, at)
        } else {
            read(process, user, fd, base, length, at)
        };
        if done < 0 {
            return if total > 0 { total } else { done };
        }
        total += done;
        if (done as u64) < length {
            break; // short read/write
        }
    }
    total
}

pub fn lseek(process: &mut Process, fd: u64, offset: i64, whence: u64) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        if file.device.is_some() || file.pipe.is_some() {
            return Err(ESPIPE);
        }
        let size = with_fs(&process.cred, |fs| Ok(fs.stat(file.ino)?.size))?;
        let mut position = file.offset.lock();
        let base = match whence {
            0 => 0i64,
            1 => *position as i64,
            2 => size as i64,
            _ => return Err(EINVAL),
        };
        let target = base
            .checked_add(offset)
            .filter(|&target| target >= 0)
            .ok_or(EINVAL)?;
        *position = target as u64;
        Ok(target)
    })())
}

pub fn dup(process: &mut Process, fd: u64) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        process.files.lock().insert(file, false, 0)
    })())
}

/// `dup2` (flags = None) and `dup3` (flags may hold O_CLOEXEC).
pub fn dup3(process: &mut Process, old: u64, new: u64, flags: Option<u64>) -> i64 {
    result((|| {
        let file = process.files.lock().get(old)?;
        let new_fd = new as i32;
        if new_fd < 0 || new_fd as usize >= MAX_FILES {
            return Err(EBADF);
        }
        if old as i32 == new_fd {
            return if flags.is_some() {
                Err(EINVAL)
            } else {
                Ok(new_fd as i64)
            };
        }
        let close_on_exec = flags.is_some_and(|flags| flags as u32 & O_CLOEXEC != 0);
        process
            .files
            .lock()
            .put(new_fd as usize, file, close_on_exec);
        Ok(new_fd as i64)
    })())
}

pub const FIOCLEX: u64 = 0x5451;

/// `FIONBIO`, `FIOCLEX` and `FIONCLEX`, which every kind of descriptor takes.
pub fn ioctl_descriptor(
    process: &Process,
    user: &mut dyn UserSpace,
    fd: u64,
    request: u64,
    argument: u64,
) -> i64 {
    const FIONBIO: u64 = 0x5421;
    result((|| {
        let mut files = process.files.lock();
        let file = files.get(fd)?;
        if request == FIONBIO {
            let mut on = [0u8; 4];
            if !user.copy_from_user(argument, &mut on) {
                return Err(EFAULT);
            }
            let mut flags = file.flags.lock();
            *flags = if on == [0; 4] {
                *flags & !O_NONBLOCK
            } else {
                *flags | O_NONBLOCK
            };
        } else if let Some(slot) = files.slots[fd as usize].as_mut() {
            slot.close_on_exec = request == FIOCLEX;
        }
        Ok(0)
    })())
}

/// `ioctl(fd, FIONREAD, &int)`: queued bytes on a pipe or unread file bytes.
pub fn ioctl_fionread(process: &Process, user: &mut dyn UserSpace, fd: u64, out_addr: u64) -> i64 {
    result((|| {
        let file = process.files.lock().get(fd)?;
        let available: i32 = if let Some(pty) = &file.pty {
            if file.pty_master {
                pty.available_master()
            } else {
                pty.available_slave()
            }
            .min(i32::MAX as usize) as i32
        } else if let Some(pipe_end) = &file.pipe {
            pipe_end.pipe().buffered() as i32
        } else if file.device == Some(Device::Console) {
            if crate::tty::poll_readable() { 1 } else { 0 }
        } else if !file.directory && file.device.is_none() {
            let size = with_fs(&process.cred, |fs| Ok(fs.stat(file.ino)?.size))?;
            let pos = *file.offset.lock();
            size.saturating_sub(pos).min(i32::MAX as u64) as i32
        } else {
            return Err(ENOTTY);
        };
        if user.copy_to_user(out_addr, &available.to_le_bytes()) {
            Ok(0)
        } else {
            Err(EFAULT)
        }
    })())
}

fn file_poll_events(file: Option<&OpenFile>, requested: u16) -> u16 {
    let Some(file) = file else {
        return POLLNVAL;
    };
    if let Some(timer) = &file.timerfd {
        let now = timer_now_ns(timer.clock, crate::process::now_ns()).unwrap_or(0);
        return if timer.readable(now) {
            requested & POLLIN
        } else {
            0
        };
    }
    if let Some(event) = &file.eventfd {
        let value = *event.value.lock();
        let mut ready = 0;
        if value != 0 {
            ready |= requested & POLLIN;
        }
        if value <= u64::MAX - 2 {
            ready |= requested & POLLOUT;
        }
        return ready;
    }
    if let Some(epoll) = &file.epoll {
        return if epoll_has_ready(epoll) {
            requested & POLLIN
        } else {
            0
        };
    }
    if let Some(netlink) = &file.netlink {
        let pending = if netlink.lock().pending() { POLLIN } else { 0 };
        return requested & (pending | POLLOUT);
    }
    if let Some(watcher) = &file.inotify {
        return if watcher.readable() {
            POLLIN & requested
        } else {
            0
        };
    }
    if let Some(sock) = &file.unix
        && let Some(ready) = sock.poll(requested)
    {
        return ready;
    }
    if let Some(send) = &file.duplex {
        let receive = file
            .pipe
            .as_ref()
            .map_or(0, |end| end.poll_events(requested));
        return receive
            | match send.lock().as_ref() {
                Some(end) => end.poll_events(requested) & !POLLERR,
                None => 0,
            };
    }
    if let Some(pipe_end) = &file.pipe {
        return pipe_end.poll_events(requested);
    }
    if let Some(pty) = &file.pty {
        return if file.pty_master {
            pty.poll_master(requested)
        } else {
            pty.poll_slave(requested)
        };
    }
    if let Some(sock) = &file.socket {
        let (readable, writable, hup) = crate::net::readiness(sock.id);
        let mut ready = 0;
        if readable {
            ready |= requested & POLLIN;
        }
        if writable {
            ready |= requested & POLLOUT;
        }
        if hup {
            ready |= POLLHUP;
        }
        return ready;
    }
    match file.device {
        Some(Device::Console) => {
            let mut revents = requested & POLLOUT;
            if requested & POLLIN != 0 && crate::tty::poll_readable() {
                revents |= POLLIN;
            }
            revents
        }
        Some(Device::Mouse) => {
            if crate::fb::mouse_readable() {
                requested & POLLIN
            } else {
                0
            }
        }
        _ => requested & (POLLIN | POLLOUT),
    }
}

/// One descriptor watched by `poll` or `select`.
struct Watch {
    file: Option<Arc<OpenFile>>,
    /// Events passed to the file, as in `pollfd.events`.
    events: u16,
    /// Returned events that count; `select` drops those its sets do not ask for.
    accept: u16,
}

/// Waits until a watched descriptor is ready, `timeout_ms` elapses (`None`
/// waits forever) or a signal must be handled (`EINTR`). Returns the events of
/// every descriptor.
fn wait_ready(
    user: &mut dyn UserSpace,
    watches: &[Option<Watch>],
    timeout_ms: Option<u64>,
) -> Result<Vec<u16>, i64> {
    let deadline_ns = timeout_ms.map(|ms| {
        user.uptime_ns()
            .saturating_add(ms.saturating_mul(1_000_000))
    });
    loop {
        let epoch = poll_epoch();
        let ready: Vec<u16> = watches
            .iter()
            .map(|watch| {
                watch.as_ref().map_or(0, |watch| {
                    file_poll_events(watch.file.as_deref(), watch.events) & watch.accept
                })
            })
            .collect();
        if ready.iter().any(|&events| events != 0)
            || timeout_ms == Some(0)
            || !sched::is_initialized()
        {
            return Ok(ready);
        }
        if user.signal_pending() {
            return Err(EINTR);
        }
        let now = user.uptime_ns();
        let mut rem_ms = match deadline_ns {
            None => None,
            Some(limit) if now >= limit => return Ok(ready),
            Some(limit) => Some((limit - now).div_ceil(1_000_000).max(1)),
        };
        for watch in watches.iter().flatten() {
            if let Some(timer) = watch.file.as_ref().and_then(|file| file.timerfd.as_ref())
                && let Some(wait) = timer.wait_ms(now)
            {
                rem_ms = Some(rem_ms.map_or(wait, |current| current.min(wait)).max(1));
            }
        }
        let _ = sched::wait_until_timeout(poll_channel(), rem_ms, || {
            poll_epoch() != epoch || user.signal_pending()
        });
    }
}

/// `poll`/`ppoll`. A missing or negative timeout waits forever.
pub fn poll_fds(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fds_addr: u64,
    count: u64,
    timeout_ms: Option<i64>,
) -> i64 {
    if count > MAX_FILES as u64 {
        return -EINVAL;
    }
    let mut watches = Vec::with_capacity(count as usize);
    for index in 0..count {
        let mut entry = [0u8; 8];
        if !user.copy_from_user(fds_addr + index * 8, &mut entry) {
            return -EFAULT;
        }
        let fd = i32::from_le_bytes(entry[..4].try_into().unwrap());
        watches.push((fd >= 0).then(|| Watch {
            file: process.files.lock().get(fd as u64).ok(),
            events: u16::from_le_bytes(entry[4..6].try_into().unwrap()),
            accept: u16::MAX,
        }));
    }
    let timeout = timeout_ms.and_then(|ms| u64::try_from(ms).ok());
    let ready = match wait_ready(user, &watches, timeout) {
        Ok(ready) => ready,
        Err(error) => return -error,
    };
    for (index, revents) in ready.iter().enumerate() {
        if !user.copy_to_user(fds_addr + index as u64 * 8 + 6, &revents.to_le_bytes()) {
            return -EFAULT;
        }
    }
    ready.iter().filter(|&&revents| revents != 0).count() as i64
}

/// `select`/`pselect6`. `sets` holds the addresses of the read, write and
/// exception sets (0 when absent).
/// shortcut: the remaining time is not written back to the caller's timeout,
/// add it when a program that relies on that Linux detail appears.
pub fn select_fds(
    process: &mut Process,
    user: &mut dyn UserSpace,
    count: u64,
    sets: [u64; 3],
    timeout_ms: Option<i64>,
) -> i64 {
    const POLLPRI: u16 = 0x0002;
    const REQUEST: [u16; 3] = [POLLIN, POLLOUT, POLLPRI];
    const ACCEPT: [u16; 3] = [POLLIN | POLLHUP | POLLERR, POLLOUT | POLLERR, POLLPRI];
    let count = count as u32 as i32;
    if count < 0 {
        return -EINVAL;
    }
    let count = (count as usize).min(MAX_FILES);
    let mut bits = [const { Vec::new() }; 3];
    for (address, bits) in sets.iter().zip(&mut bits) {
        // The sets are arrays of longs.
        *bits = vec![0u8; count.div_ceil(user.word() * 8) * user.word()];
        if *address != 0 && !user.copy_from_user(*address, bits) {
            return -EFAULT;
        }
    }
    let wants = |set: usize, fd: usize| bits[set][fd / 8] & (1 << (fd % 8)) != 0;
    let mut watches = Vec::with_capacity(count);
    for fd in 0..count {
        let (mut events, mut accept) = (0, 0);
        for set in (0..3).filter(|&set| wants(set, fd)) {
            events |= REQUEST[set];
            accept |= ACCEPT[set];
        }
        if events == 0 {
            watches.push(None);
            continue;
        }
        let file = match process.files.lock().get(fd as u64) {
            Ok(file) => file,
            Err(error) => return -error,
        };
        watches.push(Some(Watch {
            file: Some(file),
            events,
            accept,
        }));
    }
    let timeout = timeout_ms.and_then(|ms| u64::try_from(ms).ok());
    let ready = match wait_ready(user, &watches, timeout) {
        Ok(ready) => ready,
        Err(error) => return -error,
    };
    let mut total = 0;
    for set in 0..3 {
        let mut result = vec![0u8; bits[set].len()];
        for (fd, events) in ready.iter().enumerate() {
            if wants(set, fd) && events & ACCEPT[set] != 0 {
                result[fd / 8] |= 1 << (fd % 8);
                total += 1;
            }
        }
        if sets[set] != 0 && !user.copy_to_user(sets[set], &result) {
            return -EFAULT;
        }
    }
    total
}

/// Console descriptor check for terminal ioctls.
pub fn is_console(process: &Process, fd: u64) -> bool {
    process.files.lock().is_console(fd)
}

/// Returns the PTY attached to a descriptor and whether it is the master.
pub fn pty_for_fd(process: &Process, fd: u64) -> Option<(Arc<crate::pty::Pty>, bool)> {
    let file = process.files.lock().get(fd).ok()?;
    Some((file.pty.as_ref()?.clone(), file.pty_master))
}

/// Exists for `poll`: true if `fd` is open.
pub fn is_open(process: &Process, fd: u64) -> bool {
    process.files.lock().get(fd).is_ok()
}

// --- Framebuffer (B7) ------------------------------------------------------------

/// Returns the display to the text console when the last `/dev/fb0`
/// descriptor is closed.
pub struct FbHandle;

impl Drop for FbHandle {
    fn drop(&mut self) {
        crate::fb::release();
    }
}

/// True when `fd` is `/dev/fb0`.
pub fn is_framebuffer(process: &Process, fd: u64) -> bool {
    process
        .files
        .lock()
        .get(fd)
        .is_ok_and(|file| file.device == Some(Device::Framebuffer))
}
