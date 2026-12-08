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

use crate::errno::*;
use crate::linux::{Process, StatLayout, UserSpace};
use crate::pipe::{self, POLLHUP, POLLIN, POLLNVAL, POLLOUT, Pipe, PipeEnd};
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
pub struct EventCounter {
    value: SpinLock<u64>,
    semaphore: bool,
}

impl EventCounter {
    fn channel(&self) -> usize {
        &self.value as *const SpinLock<u64> as usize
    }
}

const EPOLLIN: u32 = 0x001;
const EPOLLPRI: u32 = 0x002;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
const EPOLLRDHUP: u32 = 0x2000;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const EPOLL_EVENT_MASK: u32 =
    EPOLLIN | EPOLLPRI | EPOLLOUT | EPOLLERR | EPOLLHUP | EPOLLRDHUP | EPOLLONESHOT | EPOLLET;

struct EpollInterest {
    fd: i32,
    file: Weak<OpenFile>,
    events: u32,
    data: u64,
    last_ready: bool,
    last_epoch: u64,
    disabled: bool,
}

/// An epoll instance. Target files are weakly held: registrations do not keep
/// a closed pipe end or other descriptor alive.
pub struct Epoll {
    interests: SpinLock<Vec<EpollInterest>>,
}

/// A `timerfd` instance: an expiration on a clock timeline, an optional
/// interval and the expirations already due.
pub struct TimerFd {
    clock: u64,
    expire_ns: SpinLock<Option<u64>>,
    interval_ns: SpinLock<u64>,
    expirations: SpinLock<u64>,
}

impl TimerFd {
    fn channel(&self) -> usize {
        &self.expirations as *const SpinLock<u64> as usize
    }

    /// Expirations that became due, advancing the next deadline.
    fn take_due(&self, now: u64) -> Option<u64> {
        {
            let mut expirations = self.expirations.lock();
            if *expirations != 0 {
                let count = *expirations;
                *expirations = 0;
                return Some(count);
            }
        }
        let mut expire = self.expire_ns.lock();
        let at = (*expire)?;
        if now < at {
            return None;
        }
        let interval = *self.interval_ns.lock();
        let ticks = match (now - at).checked_div(interval) {
            // One-shot timer: a single expiration, then disarmed.
            None => {
                *expire = None;
                1
            }
            Some(periods) => {
                let ticks = periods + 1;
                *expire = Some(at.saturating_add(ticks.saturating_mul(interval)));
                ticks
            }
        };
        Some(ticks)
    }

    fn readable(&self, now: u64) -> bool {
        if *self.expirations.lock() != 0 {
            return true;
        }
        self.expire_ns.lock().is_some_and(|at| now >= at)
    }

    /// Milliseconds until the next expiration, if any.
    fn wait_ms(&self, now: u64) -> Option<u64> {
        let at = (*self.expire_ns.lock())?;
        Some(at.saturating_sub(now).div_ceil(1_000_000))
    }
}

fn timer_now_ns(clock: u64, uptime: u64) -> Option<u64> {
    match clock {
        // CLOCK_REALTIME needs the RTC; CLOCK_MONOTONIC and CLOCK_BOOTTIME are
        // both the boot clock here.
        0 => crate::rtc::now_ns(uptime),
        1 | 7 => Some(uptime),
        _ => None,
    }
}

pub struct OpenFile {
    pub ino: Ino,
    pub device: Option<Device>,
    pub pipe: Option<PipeEnd>,
    /// Shared Unix98 pseudoterminal endpoint, if this descriptor is a PTY.
    pub pty: Option<Arc<crate::pty::Pty>>,
    /// True for the master endpoint; false for the slave endpoint.
    pub pty_master: bool,
    /// A network socket (H10); closed when the last descriptor goes away.
    socket: Option<Arc<SocketHandle>>,
    /// Holds the display in graphics mode while `/dev/fb0` is open (B7).
    #[allow(dead_code)] // kept for its Drop (leaves graphics mode)
    fb: Option<Arc<FbHandle>>,
    eventfd: Option<Arc<EventCounter>>,
    timerfd: Option<Arc<TimerFd>>,
    epoll: Option<Arc<Epoll>>,
    pub directory: bool,
    offset: SpinLock<u64>,
    /// Access mode and status flags (O_APPEND, O_NONBLOCK...).
    flags: SpinLock<u32>,
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        if let Some(pty) = &self.pty {
            if self.pty_master {
                pty.close_master();
            } else {
                pty.close_slave();
            }
            if pty.fully_closed() {
                let path = alloc::format!("/dev/pts/{}", pty.id());
                let _ = with_fs(|fs| fs.unlink(ROOT, &path));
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
            ino: console.unwrap_or(0),
            device: Some(Device::Console),
            pipe: None,
            pty: None,
            pty_master: false,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR),
        });
        for _ in 0..3 {
            let _ = files.insert(file.clone(), false, 0);
        }
        files
    }

    fn get(&self, fd: u64) -> Result<Arc<OpenFile>, i64> {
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
        self.slots[fd] = Some(Slot {
            file,
            close_on_exec,
        });
    }

    fn close(&mut self, fd: u64) -> Result<(), i64> {
        let fd = fd as i32;
        if fd < 0 {
            return Err(EBADF);
        }
        match self.slots.get_mut(fd as usize) {
            Some(slot @ Some(_)) => {
                *slot = None;
                Ok(())
            }
            _ => Err(EBADF),
        }
    }

    /// Drops descriptors marked close-on-exec (used by `execve`, H7).
    pub fn close_on_exec(&mut self) {
        for slot in self.slots.iter_mut() {
            if slot.as_ref().is_some_and(|slot| slot.close_on_exec) {
                *slot = None;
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

fn with_fs<R>(body: impl FnOnce(&mut vfs::FileSystem) -> Result<R, i64>) -> Result<R, i64> {
    vfs::with(body).unwrap_or(Err(ENOSYS))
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
    if process.cwd == 0 { ROOT } else { process.cwd }
}

/// Directory a relative `path` starts from: the working directory or `dirfd`.
fn base(process: &Process, dirfd: u64, path: &str) -> Result<Ino, i64> {
    if path.starts_with('/') || dirfd as i32 == AT_FDCWD {
        return Ok(cwd(process));
    }
    let file = process.files.get(dirfd)?;
    if !file.directory {
        return Err(ENOTDIR);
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
        let flags = flags as u32;
        let (o_directory, o_nofollow) = arch_flags(user.stat_layout());
        let start = base(process, dirfd, &path)?;
        let umask = process.umask;
        let ino = with_fs(|fs| {
            let ino = if flags & O_CREAT != 0 {
                match fs.lookup(start, &path, flags & o_nofollow == 0) {
                    Ok(_) if flags & O_EXCL != 0 => return Err(EEXIST),
                    Ok(ino) => ino,
                    Err(ENOENT) => fs.create(
                        start,
                        &path,
                        Node::File(Vec::new()),
                        mode as u32 & !umask & 0o7777,
                    )?,
                    Err(error) => return Err(error),
                }
            } else {
                fs.lookup(start, &path, flags & o_nofollow == 0)?
            };
            let inode = fs.inode(ino)?;
            let writing = matches!(flags & O_ACCMODE, O_WRONLY | O_RDWR);
            match &inode.node {
                Node::Symlink(_) => return Err(ELOOP),
                Node::Directory(_) if writing => return Err(EISDIR),
                node if flags & o_directory != 0 && !matches!(node, Node::Directory(_)) => {
                    return Err(ENOTDIR);
                }
                Node::File(_) if flags & O_TRUNC != 0 && writing => fs.truncate(ino, 0)?,
                _ => {}
            }
            Ok(ino)
        })?;
        let (device, directory) = with_fs(|fs| {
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
            ino,
            device,
            pipe: None,
            pty,
            pty_master,
            socket: None,
            fb,
            eventfd: None,
            timerfd: None,
            epoll: None,
            directory,
            offset: SpinLock::new(0),
            flags: SpinLock::new(flags & (O_ACCMODE | O_APPEND | O_NONBLOCK)),
        });
        process.files.insert(file, flags & O_CLOEXEC != 0, 0)
    })())
}

/// Creates a Linux eventfd counter. `flags` contains only NONBLOCK/CLOEXEC;
/// the semaphore mode is supplied separately.
pub fn eventfd(process: &mut Process, initial: u32, flags: u32, semaphore: bool) -> i64 {
    result((|| {
        if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let file = Arc::new(OpenFile {
            ino: 0,
            device: None,
            pipe: None,
            pty: None,
            pty_master: false,
            socket: None,
            fb: None,
            eventfd: Some(Arc::new(EventCounter {
                value: SpinLock::new(initial as u64),
                semaphore,
            })),
            timerfd: None,
            epoll: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR | (flags & O_NONBLOCK)),
        });
        process.files.insert(file, flags & O_CLOEXEC != 0, 0)
    })())
}

/// Bytes of one `timespec` in user memory: 16 for 64-bit ABIs and for the
/// i386 `*_time64` syscalls, 8 for the classic i386 layout.
fn timespec_size(user: &dyn UserSpace, force_64: bool) -> u64 {
    if user.word() == 8 || force_64 { 16 } else { 8 }
}

pub(crate) fn read_timespec_ns(
    user: &mut dyn UserSpace,
    address: u64,
    force_64: bool,
) -> Result<i64, i64> {
    if address == 0 {
        return Err(EFAULT);
    }
    let (seconds, nanoseconds) = if user.word() == 8 || force_64 {
        let mut raw = [0u8; 16];
        if !user.copy_from_user(address, &mut raw) {
            return Err(EFAULT);
        }
        (
            i64::from_le_bytes(raw[..8].try_into().unwrap()),
            i64::from_le_bytes(raw[8..16].try_into().unwrap()),
        )
    } else {
        let mut raw = [0u8; 8];
        if !user.copy_from_user(address, &mut raw) {
            return Err(EFAULT);
        }
        (
            i32::from_le_bytes(raw[..4].try_into().unwrap()) as i64,
            i32::from_le_bytes(raw[4..8].try_into().unwrap()) as i64,
        )
    };
    if seconds < 0 || !(0..1_000_000_000).contains(&nanoseconds) {
        return Err(EINVAL);
    }
    Ok(seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(nanoseconds))
}

fn write_timespec_ns(user: &mut dyn UserSpace, address: u64, ns: u64, force_64: bool) -> bool {
    let seconds = ns / 1_000_000_000;
    let nanoseconds = ns % 1_000_000_000;
    let mut bytes = Vec::new();
    if user.word() == 8 || force_64 {
        bytes.extend_from_slice(&(seconds as i64).to_le_bytes());
        bytes.extend_from_slice(&(nanoseconds as i64).to_le_bytes());
    } else {
        if seconds > i32::MAX as u64 {
            return false;
        }
        bytes.extend_from_slice(&(seconds as i32).to_le_bytes());
        bytes.extend_from_slice(&(nanoseconds as i32).to_le_bytes());
    }
    user.copy_to_user(address, &bytes)
}

fn timer_of(process: &Process, fd: u64) -> Result<Arc<TimerFd>, i64> {
    process.files.get(fd)?.timerfd.clone().ok_or(EINVAL)
}

/// `timerfd_settime`: the new itimerspec is (interval, value), in that order.
pub fn timerfd_settime(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    flags: u64,
    new_address: u64,
    old_address: u64,
    force_64: bool,
) -> i64 {
    result((|| {
        const ABSTIME: u64 = 1;
        const CANCEL_ON_SET: u64 = 2;
        if flags & !(ABSTIME | CANCEL_ON_SET) != 0 {
            return Err(EINVAL);
        }
        let timer = timer_of(process, fd)?;
        let stride = timespec_size(user, force_64);
        let interval = read_timespec_ns(user, new_address, force_64)?;
        let value = read_timespec_ns(user, new_address + stride, force_64)?;
        let now = timer_now_ns(timer.clock, user.uptime_ns()).ok_or(EINVAL)?;
        let old_interval = *timer.interval_ns.lock();
        let old_remaining = timer
            .expire_ns
            .lock()
            .map_or(0, |at| at.saturating_sub(now));
        *timer.expire_ns.lock() = if value == 0 {
            None
        } else if flags & ABSTIME != 0 {
            Some(value as u64)
        } else {
            Some(now.saturating_add(value as u64))
        };
        *timer.interval_ns.lock() = interval as u64;
        *timer.expirations.lock() = 0;
        if old_address != 0
            && (!write_timespec_ns(user, old_address, old_interval, force_64)
                || !write_timespec_ns(user, old_address + stride, old_remaining, force_64))
        {
            return Err(EFAULT);
        }
        sched::wake(timer.channel());
        wake_poll();
        Ok(0)
    })())
}

/// `timerfd_gettime`: current interval and time remaining.
pub fn timerfd_gettime(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    force_64: bool,
) -> i64 {
    result((|| {
        let timer = timer_of(process, fd)?;
        let now = timer_now_ns(timer.clock, user.uptime_ns()).ok_or(EINVAL)?;
        let interval = *timer.interval_ns.lock();
        let remaining = timer
            .expire_ns
            .lock()
            .map_or(0, |at| at.saturating_sub(now));
        let stride = timespec_size(user, force_64);
        if !write_timespec_ns(user, address, interval, force_64)
            || !write_timespec_ns(user, address + stride, remaining, force_64)
        {
            return Err(EFAULT);
        }
        Ok(0)
    })())
}

/// Creates a `timerfd`. Supported clocks: `CLOCK_REALTIME`, `CLOCK_MONOTONIC`
/// and `CLOCK_BOOTTIME`; flags: `TFD_NONBLOCK`/`TFD_CLOEXEC`.
pub fn timerfd_create(process: &mut Process, clock: u64, flags: u64) -> i64 {
    result((|| {
        if flags & !((O_CLOEXEC | O_NONBLOCK) as u64) != 0 {
            return Err(EINVAL);
        }
        if clock != 0 && clock != 1 && clock != 7 {
            return Err(EINVAL);
        }
        let file = Arc::new(OpenFile {
            ino: 0,
            device: None,
            pipe: None,
            pty: None,
            pty_master: false,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: Some(Arc::new(TimerFd {
                clock,
                expire_ns: SpinLock::new(None),
                interval_ns: SpinLock::new(0),
                expirations: SpinLock::new(0),
            })),
            epoll: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR | (flags & O_NONBLOCK as u64) as u32),
        });
        process.files.insert(file, flags & O_CLOEXEC as u64 != 0, 0)
    })())
}

/// Creates an epoll instance. Linux currently defines only EPOLL_CLOEXEC.
pub fn epoll_create1(process: &mut Process, flags: u64) -> i64 {
    result((|| {
        if flags & !(O_CLOEXEC as u64) != 0 {
            return Err(EINVAL);
        }
        let file = Arc::new(OpenFile {
            ino: 0,
            device: None,
            pipe: None,
            pty: None,
            pty_master: false,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: Some(Arc::new(Epoll {
                interests: SpinLock::new(Vec::new()),
            })),
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR),
        });
        process.files.insert(file, flags & O_CLOEXEC as u64 != 0, 0)
    })())
}

/// Adds, modifies or removes an epoll interest.
pub fn epoll_ctl(
    process: &mut Process,
    user: &mut dyn UserSpace,
    epfd: u64,
    operation: u64,
    fd: u64,
    event_address: u64,
) -> i64 {
    result((|| {
        const EPOLL_CTL_ADD: u64 = 1;
        const EPOLL_CTL_DEL: u64 = 2;
        const EPOLL_CTL_MOD: u64 = 3;

        if !matches!(operation, EPOLL_CTL_ADD | EPOLL_CTL_DEL | EPOLL_CTL_MOD) {
            return Err(EINVAL);
        }
        if epfd > i32::MAX as u64 || fd > i32::MAX as u64 {
            return Err(EBADF);
        }
        let epoll_file = process.files.get(epfd)?;
        let epoll = epoll_file.epoll.as_ref().ok_or(EINVAL)?.clone();
        if epfd == fd {
            return Err(EINVAL);
        }
        let target = process.files.get(fd)?;
        // Nested epoll graphs are deliberately not supported in this first
        // implementation; rejecting them prevents cycles in readiness walks.
        if target.epoll.is_some() {
            return Err(ELOOP);
        }

        let (events, data) = if operation == EPOLL_CTL_DEL {
            (0, 0)
        } else {
            let mut raw = [0u8; 12];
            if !user.copy_from_user(event_address, &mut raw) {
                return Err(EFAULT);
            }
            let events = u32::from_le_bytes(raw[..4].try_into().unwrap());
            if events & !EPOLL_EVENT_MASK != 0 {
                return Err(EINVAL);
            }
            (events, u64::from_le_bytes(raw[4..12].try_into().unwrap()))
        };

        let mut interests = epoll.interests.lock();
        let index = interests.iter().position(|interest| {
            interest.fd == fd as i32
                && interest
                    .file
                    .upgrade()
                    .is_some_and(|registered| Arc::ptr_eq(&registered, &target))
        });
        match operation {
            EPOLL_CTL_ADD => {
                if index.is_some() {
                    return Err(EEXIST);
                }
                interests.push(EpollInterest {
                    fd: fd as i32,
                    file: Arc::downgrade(&target),
                    events,
                    data,
                    last_ready: false,
                    last_epoch: poll_epoch(),
                    disabled: false,
                });
            }
            EPOLL_CTL_DEL => {
                let Some(index) = index else {
                    return Err(ENOENT);
                };
                interests.remove(index);
            }
            EPOLL_CTL_MOD => {
                let Some(index) = index else {
                    return Err(ENOENT);
                };
                let interest = &mut interests[index];
                interest.events = events;
                interest.data = data;
                interest.last_ready = false;
                interest.last_epoch = poll_epoch();
                interest.disabled = false;
            }
            _ => return Err(EINVAL),
        }
        wake_poll();
        Ok(0)
    })())
}

fn epoll_event_mask(revents: u16, requested: u32) -> u32 {
    let mut events = (revents as u32) & (requested & (EPOLLIN | EPOLLPRI | EPOLLOUT));
    // Linux reports ERR/HUP even when the caller did not request them.
    events |= (revents as u32) & (EPOLLERR | EPOLLHUP);
    if revents & POLLHUP != 0 && requested & EPOLLRDHUP != 0 {
        events |= EPOLLRDHUP;
    }
    events
}

fn epoll_ready_events(epoll: &Epoll, maximum: usize) -> Vec<[u8; 12]> {
    let mut output = Vec::with_capacity(maximum);
    let mut interests = epoll.interests.lock();
    interests.retain(|interest| interest.file.strong_count() != 0);
    for interest in interests.iter_mut() {
        let Some(file) = interest.file.upgrade() else {
            continue;
        };
        let revents = file_poll_events(Some(&file), u16::MAX);
        let events = epoll_event_mask(revents, interest.events);
        let ready = events != 0;
        let epoch = poll_epoch();
        if !ready {
            interest.last_ready = false;
            interest.last_epoch = epoch;
            continue;
        }
        let edge_triggered = interest.events & EPOLLET != 0;
        // POLL_EPOCH is global, so an unrelated descriptor may cause a
        // harmless spurious edge. This avoids losing a real false->true
        // transition that occurs between two epoll_wait calls.
        let new_edge = !interest.last_ready || interest.last_epoch != epoch;
        if interest.disabled || (edge_triggered && !new_edge) {
            continue;
        }
        if output.len() >= maximum {
            // Do not consume an edge when the caller's result array is full.
            continue;
        }
        let mut raw = [0u8; 12];
        raw[..4].copy_from_slice(&events.to_le_bytes());
        raw[4..12].copy_from_slice(&interest.data.to_le_bytes());
        output.push(raw);
        interest.last_ready = true;
        interest.last_epoch = epoch;
        if interest.events & EPOLLONESHOT != 0 {
            interest.disabled = true;
        }
    }
    output
}

fn epoll_has_ready(epoll: &Epoll) -> bool {
    let interests = epoll.interests.lock();
    interests.iter().any(|interest| {
        if interest.disabled {
            return false;
        }
        interest.file.upgrade().is_some_and(|file| {
            let revents = file_poll_events(Some(&file), u16::MAX);
            let ready = epoll_event_mask(revents, interest.events) != 0;
            let new_edge = !interest.last_ready || interest.last_epoch != poll_epoch();
            ready && (interest.events & EPOLLET == 0 || new_edge)
        })
    })
}

/// Waits for ready interests. A negative timeout waits indefinitely; zero polls.
pub fn epoll_wait(
    process: &mut Process,
    user: &mut dyn UserSpace,
    epfd: u64,
    events_address: u64,
    maximum: u64,
    timeout_ms: i64,
) -> i64 {
    if epfd > i32::MAX as u64 || maximum == 0 || maximum > MAX_FILES as u64 || timeout_ms < -1 {
        return -EINVAL;
    }
    let Some(output_length) = maximum.checked_mul(12) else {
        return -EINVAL;
    };
    if events_address.checked_add(output_length).is_none() {
        return -EFAULT;
    }
    let epoll_file = match process.files.get(epfd) {
        Ok(file) => file,
        Err(error) => return -error,
    };
    let Some(epoll) = epoll_file.epoll.as_ref().cloned() else {
        return -EINVAL;
    };
    let timeout = if timeout_ms < 0 {
        None
    } else {
        Some(timeout_ms as u64)
    };
    let deadline_ns = timeout.map(|ms| {
        user.uptime_ns()
            .saturating_add(ms.saturating_mul(1_000_000))
    });

    loop {
        let epoch = poll_epoch();
        let events = epoll_ready_events(&epoll, maximum as usize);
        if !events.is_empty() {
            for (index, event) in events.iter().enumerate() {
                if !user.copy_to_user(events_address + (index * 12) as u64, event) {
                    return -EFAULT;
                }
            }
            return events.len() as i64;
        }
        if timeout == Some(0) || !sched::is_initialized() {
            return 0;
        }
        let remaining_ms = match deadline_ns {
            None => None,
            Some(deadline) => {
                let now = user.uptime_ns();
                if now >= deadline {
                    return 0;
                }
                Some((deadline - now).div_ceil(1_000_000).max(1))
            }
        };
        let _ = sched::wait_until_timeout(poll_channel(), remaining_ms, || poll_epoch() != epoch);
    }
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
            ino: 0,
            device: None,
            pipe: Some(read_end),
            pty: None,
            pty_master: false,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(nonblock),
        });
        let write_file = Arc::new(OpenFile {
            ino: 0,
            device: None,
            pipe: Some(write_end),
            pty: None,
            pty_master: false,
            socket: None,
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_WRONLY | nonblock),
        });
        let rfd = process.files.insert(read_file, cloexec, 0)?;
        let wfd = match process.files.insert(write_file, cloexec, 0) {
            Ok(wfd) => wfd,
            Err(error) => {
                let _ = process.files.close(rfd as u64);
                return Err(error);
            }
        };
        let mut pair = [0u8; 8];
        pair[..4].copy_from_slice(&(rfd as i32).to_le_bytes());
        pair[4..8].copy_from_slice(&(wfd as i32).to_le_bytes());
        if !user.copy_to_user(fds_addr, &pair) {
            let _ = process.files.close(wfd as u64);
            let _ = process.files.close(rfd as u64);
            return Err(EFAULT);
        }
        Ok(0)
    })())
}

pub fn close(process: &mut Process, fd: u64) -> i64 {
    result(process.files.close(fd).map(|_| 0))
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
            let count = with_fs(|fs| fs.read(file.ino, position, &mut buffer))?;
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
    if let Some(PipeEnd::Write(pipe)) = &file.pipe {
        return pipe.write(data, file.nonblocking());
    }
    match file.device {
        Some(Device::Console) => {
            user.console_write(data);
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
            let count = with_fs(|fs| {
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
        let file = process.files.get(fd)?;
        if at.is_some()
            && (file.device.is_some()
                || file.pipe.is_some()
                || file.eventfd.is_some()
                || file.timerfd.is_some())
        {
            return Err(ESPIPE);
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
        let file = process.files.get(fd)?;
        if at.is_some()
            && (file.device.is_some_and(|d| d != Device::Framebuffer) || file.pipe.is_some())
        {
            return Err(ESPIPE);
        }
        let length = (length as usize).min(MAX_TRANSFER);
        let mut data = vec![0u8; length];
        if !user.copy_from_user(address, &mut data) {
            return Err(EFAULT);
        }
        Ok(write_file(process, user, &file, &data, at)? as i64)
    })())
}

/// `readv`/`writev`: `vector` points to `count` iovecs of two words.
pub fn vectored(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    vector: u64,
    count: u64,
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
        let done = if writing {
            write(process, user, fd, base, length, None)
        } else {
            read(process, user, fd, base, length, None)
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
        let file = process.files.get(fd)?;
        if file.device.is_some() || file.pipe.is_some() {
            return Err(ESPIPE);
        }
        let size = with_fs(|fs| Ok(fs.stat(file.ino)?.size))?;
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

/// Encodes `struct stat` for the user ABI.
pub fn stat_bytes(layout: StatLayout, stat: &Stat) -> Vec<u8> {
    let seconds = stat.modified / 1_000_000_000;
    let nanoseconds = stat.modified % 1_000_000_000;
    let blocks = stat.size.div_ceil(512);
    let mut out = Vec::new();
    let mut put = |bytes: &[u8]| out.extend_from_slice(bytes);
    match layout {
        StatLayout::X86_64 => {
            put(&1u64.to_le_bytes()); // st_dev
            put(&stat.ino.to_le_bytes());
            put(&(stat.links as u64).to_le_bytes());
            put(&stat.mode.to_le_bytes());
            put(&stat.uid.to_le_bytes());
            put(&stat.gid.to_le_bytes());
            put(&0u32.to_le_bytes());
            put(&stat.rdev.to_le_bytes());
            put(&stat.size.to_le_bytes());
            put(&4096u64.to_le_bytes());
            put(&blocks.to_le_bytes());
            for _ in 0..3 {
                put(&seconds.to_le_bytes());
                put(&nanoseconds.to_le_bytes());
            }
            put(&[0u8; 24]);
        }
        StatLayout::Generic64 => {
            put(&1u64.to_le_bytes());
            put(&stat.ino.to_le_bytes());
            put(&stat.mode.to_le_bytes());
            put(&stat.links.to_le_bytes());
            put(&stat.uid.to_le_bytes());
            put(&stat.gid.to_le_bytes());
            put(&stat.rdev.to_le_bytes());
            put(&0u64.to_le_bytes());
            put(&stat.size.to_le_bytes());
            put(&4096u32.to_le_bytes());
            put(&0u32.to_le_bytes());
            put(&blocks.to_le_bytes());
            for _ in 0..3 {
                put(&seconds.to_le_bytes());
                put(&nanoseconds.to_le_bytes());
            }
            put(&[0u8; 8]);
        }
        StatLayout::I386Stat64 => {
            put(&1u64.to_le_bytes()); // st_dev
            put(&[0u8; 4]);
            put(&(stat.ino as u32).to_le_bytes()); // __st_ino
            put(&stat.mode.to_le_bytes());
            put(&stat.links.to_le_bytes());
            put(&stat.uid.to_le_bytes());
            put(&stat.gid.to_le_bytes());
            put(&stat.rdev.to_le_bytes());
            put(&[0u8; 4]);
            put(&stat.size.to_le_bytes());
            put(&4096u32.to_le_bytes());
            put(&blocks.to_le_bytes());
            for _ in 0..3 {
                put(&(seconds as u32).to_le_bytes());
                put(&(nanoseconds as u32).to_le_bytes());
            }
            put(&stat.ino.to_le_bytes()); // st_ino (64-bit)
        }
    }
    out
}

fn copy_stat(user: &mut dyn UserSpace, address: u64, ino: Ino) -> Result<i64, i64> {
    let stat = with_fs(|fs| fs.stat(ino))?;
    let bytes = stat_bytes(user.stat_layout(), &stat);
    if user.copy_to_user(address, &bytes) {
        Ok(0)
    } else {
        Err(EFAULT)
    }
}

pub fn fstat(process: &mut Process, user: &mut dyn UserSpace, fd: u64, address: u64) -> i64 {
    result((|| {
        let file = process.files.get(fd)?;
        stat_open(user, address, &file)
    })())
}

/// Stat of an open file; pipes and the console work without a VFS entry.
fn stat_open(user: &mut dyn UserSpace, address: u64, file: &OpenFile) -> Result<i64, i64> {
    if file.pipe.is_some() {
        let stat = Stat {
            ino: 0,
            mode: 0o010_600,
            links: 1,
            uid: 0,
            gid: 0,
            size: 0,
            rdev: 0,
            modified: 0,
        };
        let bytes = stat_bytes(user.stat_layout(), &stat);
        return if user.copy_to_user(address, &bytes) {
            Ok(0)
        } else {
            Err(EFAULT)
        };
    }
    if file.device == Some(Device::Console) {
        let console = vfs::with(|fs| fs.lookup(ROOT, "/dev/console", true).ok()).flatten();
        if let Some(ino) = console {
            return copy_stat(user, address, ino);
        }
        let bytes = crate::linux::console_stat(user.stat_layout());
        return if user.copy_to_user(address, &bytes) {
            Ok(0)
        } else {
            Err(EFAULT)
        };
    }
    copy_stat(user, address, file.ino)
}

/// `fstatat`/`newfstatat`/`fstatat64`, and `stat`/`lstat` (dirfd = AT_FDCWD).
pub fn fstatat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    address: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        if path.is_empty() {
            if flags & AT_EMPTY_PATH == 0 {
                return Err(ENOENT);
            }
            if dirfd as i32 == AT_FDCWD {
                return copy_stat(user, address, cwd(process));
            }
            let file = process.files.get(dirfd)?;
            return stat_open(user, address, &file);
        }
        let start = base(process, dirfd, &path)?;
        let ino = with_fs(|fs| fs.lookup(start, &path, flags & AT_SYMLINK_NOFOLLOW == 0))?;
        copy_stat(user, address, ino)
    })())
}

/// `getdents64`: `struct linux_dirent64` records; the offset is the index of
/// the next entry.
pub fn getdents64(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length: u64,
) -> i64 {
    result((|| {
        let file = process.files.get(fd)?;
        if !file.directory {
            return Err(ENOTDIR);
        }
        let entries = with_fs(|fs| fs.entries(file.ino))?;
        let mut offset = file.offset.lock();
        let mut out = Vec::new();
        let mut index = *offset as usize;
        while let Some(entry) = entries.get(index) {
            let record = (19 + entry.name.len() + 1).next_multiple_of(8);
            if out.len() + record > length as usize {
                if out.is_empty() {
                    return Err(EINVAL);
                }
                break;
            }
            out.extend_from_slice(&entry.ino.to_le_bytes());
            out.extend_from_slice(&((index + 1) as u64).to_le_bytes());
            out.extend_from_slice(&(record as u16).to_le_bytes());
            out.push(entry.kind as u8);
            out.extend_from_slice(entry.name.as_bytes());
            out.resize(out.len() + record - 19 - entry.name.len(), 0);
            index += 1;
        }
        if !user.copy_to_user(address, &out) {
            return Err(EFAULT);
        }
        *offset = index as u64;
        Ok(out.len() as i64)
    })())
}

pub fn mkdirat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    mode: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = base(process, dirfd, &path)?;
        let umask = process.umask;
        with_fs(|fs| fs.mkdir(start, &path, mode as u32 & !umask & 0o7777)).map(|_| 0)
    })())
}

pub fn unlinkat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = base(process, dirfd, &path)?;
        with_fs(|fs| {
            if flags & AT_REMOVEDIR != 0 {
                fs.rmdir(start, &path)
            } else {
                fs.unlink(start, &path)
            }
        })
        .map(|_| 0)
    })())
}

pub fn renameat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    old_dirfd: u64,
    old: u64,
    new_dirfd: u64,
    new: u64,
) -> i64 {
    result((|| {
        let old = read_path(user, old)?;
        let new = read_path(user, new)?;
        let old_start = base(process, old_dirfd, &old)?;
        let new_start = base(process, new_dirfd, &new)?;
        // Resolve both names to absolute paths in one tree.
        with_fs(|fs| {
            let old = absolute(fs, old_start, &old)?;
            let new = absolute(fs, new_start, &new)?;
            fs.rename(ROOT, &old, &new)
        })
        .map(|_| 0)
    })())
}

fn absolute(fs: &vfs::FileSystem, start: Ino, path: &str) -> Result<String, i64> {
    if path.starts_with('/') {
        return Ok(String::from(path));
    }
    let mut base = fs.path_of(start)?;
    if !base.ends_with('/') {
        base.push('/');
    }
    base.push_str(path);
    Ok(base)
}

pub fn symlinkat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    target: u64,
    dirfd: u64,
    path: u64,
) -> i64 {
    result((|| {
        let target = read_path(user, target)?;
        let path = read_path(user, path)?;
        let start = base(process, dirfd, &path)?;
        with_fs(|fs| fs.symlink(start, &target, &path)).map(|_| 0)
    })())
}

pub fn readlinkat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    address: u64,
    size: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        if size == 0 || size as i64 > i32::MAX as i64 {
            return Err(EINVAL);
        }
        // /proc/self/exe: the running program's path.
        if path == "/proc/self/exe" {
            let name = process.executable.clone();
            let bytes = &name.as_bytes()[..name.len().min(size as usize)];
            return if user.copy_to_user(address, bytes) {
                Ok(bytes.len() as i64)
            } else {
                Err(EFAULT)
            };
        }
        let start = base(process, dirfd, &path)?;
        let target = with_fs(|fs| {
            let ino = fs.lookup(start, &path, false)?;
            Ok(String::from(fs.readlink(ino)?))
        })?;
        let bytes = &target.as_bytes()[..target.len().min(size as usize)];
        if user.copy_to_user(address, bytes) {
            Ok(bytes.len() as i64)
        } else {
            Err(EFAULT)
        }
    })())
}

pub fn getcwd(process: &mut Process, user: &mut dyn UserSpace, address: u64, size: u64) -> i64 {
    result((|| {
        let path = with_fs(|fs| fs.path_of(cwd(process)))?;
        if (size as usize) < path.len() + 1 {
            return Err(ERANGE);
        }
        let mut bytes = path.into_bytes();
        bytes.push(0);
        if user.copy_to_user(address, &bytes) {
            Ok(bytes.len() as i64)
        } else {
            Err(EFAULT)
        }
    })())
}

pub fn chdir(process: &mut Process, user: &mut dyn UserSpace, path: u64) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = cwd(process);
        let ino = with_fs(|fs| {
            let ino = fs.lookup(start, &path, true)?;
            if fs.is_directory(ino) {
                Ok(ino)
            } else {
                Err(ENOTDIR)
            }
        })?;
        process.cwd = ino;
        Ok(0)
    })())
}

pub fn fchdir(process: &mut Process, fd: u64) -> i64 {
    result((|| {
        let file = process.files.get(fd)?;
        if !file.directory {
            return Err(ENOTDIR);
        }
        process.cwd = file.ino;
        Ok(0)
    })())
}

pub fn dup(process: &mut Process, fd: u64) -> i64 {
    result((|| {
        let file = process.files.get(fd)?;
        process.files.insert(file, false, 0)
    })())
}

/// `dup2` (flags = None) and `dup3` (flags may hold O_CLOEXEC).
pub fn dup3(process: &mut Process, old: u64, new: u64, flags: Option<u64>) -> i64 {
    result((|| {
        let file = process.files.get(old)?;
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
        process.files.put(new_fd as usize, file, close_on_exec);
        Ok(new_fd as i64)
    })())
}

pub fn fcntl(process: &mut Process, fd: u64, command: u64, argument: u64) -> i64 {
    const F_DUPFD: u64 = 0;
    const F_GETFD: u64 = 1;
    const F_SETFD: u64 = 2;
    const F_GETFL: u64 = 3;
    const F_SETFL: u64 = 4;
    const F_DUPFD_CLOEXEC: u64 = 1030;
    const FD_CLOEXEC: u64 = 1;
    result((|| {
        let file = process.files.get(fd)?;
        let index = fd as usize;
        match command {
            F_DUPFD | F_DUPFD_CLOEXEC => {
                process
                    .files
                    .insert(file, command == F_DUPFD_CLOEXEC, argument as usize)
            }
            F_GETFD => Ok(process.files.slots[index]
                .as_ref()
                .is_some_and(|slot| slot.close_on_exec) as i64),
            F_SETFD => {
                if let Some(slot) = process.files.slots[index].as_mut() {
                    slot.close_on_exec = argument & FD_CLOEXEC != 0;
                }
                Ok(0)
            }
            F_GETFL => Ok(*file.flags.lock() as i64),
            F_SETFL => {
                let mut flags = file.flags.lock();
                *flags = (*flags & O_ACCMODE) | (argument as u32 & (O_APPEND | O_NONBLOCK));
                Ok(0)
            }
            _ => Err(EINVAL),
        }
    })())
}

pub fn ftruncate(process: &mut Process, fd: u64, length: u64) -> i64 {
    result((|| {
        let file = process.files.get(fd)?;
        if !file.writable() {
            return Err(EINVAL);
        }
        if file.device.is_some() || file.pipe.is_some() || file.directory {
            return Err(EINVAL);
        }
        with_fs(|fs| fs.truncate(file.ino, length)).map(|_| 0)
    })())
}

pub fn truncate(process: &mut Process, user: &mut dyn UserSpace, path: u64, length: u64) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = cwd(process);
        with_fs(|fs| {
            let ino = fs.lookup(start, &path, true)?;
            fs.truncate(ino, length)
        })
        .map(|_| 0)
    })())
}

/// `faccessat`: the caller is root, so existence is what matters.
pub fn faccessat(process: &mut Process, user: &mut dyn UserSpace, dirfd: u64, path: u64) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = base(process, dirfd, &path)?;
        with_fs(|fs| fs.lookup(start, &path, true)).map(|_| 0)
    })())
}

pub fn fchmodat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    mode: u64,
) -> i64 {
    result((|| {
        let path = read_path(user, path)?;
        let start = base(process, dirfd, &path)?;
        with_fs(|fs| {
            let ino = fs.lookup(start, &path, true)?;
            fs.chmod(ino, mode as u32)
        })
        .map(|_| 0)
    })())
}

pub fn fchmod(process: &mut Process, fd: u64, mode: u64) -> i64 {
    result((|| {
        let file = process.files.get(fd)?;
        if file.pipe.is_some() || file.ino == 0 {
            return Ok(0);
        }
        with_fs(|fs| fs.chmod(file.ino, mode as u32)).map(|_| 0)
    })())
}

pub fn utimensat(
    process: &mut Process,
    user: &mut dyn UserSpace,
    dirfd: u64,
    path: u64,
    flags: u64,
) -> i64 {
    result((|| {
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
        let ino = if path == 0 {
            let file = process.files.get(dirfd)?;
            if file.pipe.is_some() || file.ino == 0 {
                return Ok(0);
            }
            file.ino
        } else {
            let path = read_path(user, path)?;
            let start = base(process, dirfd, &path)?;
            with_fs(|fs| fs.lookup(start, &path, follow))?
        };
        with_fs(|fs| fs.touch(ino)).map(|_| 0)
    })())
}

/// `ioctl(fd, FIONREAD, &int)`: queued bytes on a pipe or unread file bytes.
pub fn ioctl_fionread(process: &Process, user: &mut dyn UserSpace, fd: u64, out_addr: u64) -> i64 {
    result((|| {
        let file = process.files.get(fd)?;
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
            let size = with_fs(|fs| Ok(fs.stat(file.ino)?.size))?;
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

/// `poll`/`ppoll`: checks pipe, console, and file readiness, waiting until
/// at least one descriptor is ready or `timeout_ms` elapses (`None` = wait forever).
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
    let count = count as usize;
    let mut specs = Vec::with_capacity(count);
    for index in 0..count {
        let mut entry = [0u8; 8];
        if !user.copy_from_user(fds_addr + index as u64 * 8, &mut entry) {
            return -EFAULT;
        }
        let fd = i32::from_le_bytes(entry[..4].try_into().unwrap());
        let events = u16::from_le_bytes(entry[4..6].try_into().unwrap());
        let file = if fd < 0 {
            None
        } else {
            Some(process.files.get(fd as u64).ok())
        };
        specs.push((fd, events, file));
    }

    let timeout = match timeout_ms {
        None => None,
        Some(ms) if ms < 0 => None,
        Some(ms) => Some(ms as u64),
    };
    let deadline_ns = timeout.map(|ms| {
        user.uptime_ns()
            .saturating_add(ms.saturating_mul(1_000_000))
    });

    loop {
        let epoch = poll_epoch();
        let mut ready = 0i64;
        for (index, (fd, events, file)) in specs.iter().enumerate() {
            let revents = if *fd < 0 {
                0
            } else {
                file_poll_events(file.as_ref().and_then(|res| res.as_deref()), *events)
            };
            if revents != 0 {
                ready += 1;
            }
            if !user.copy_to_user(fds_addr + index as u64 * 8 + 6, &revents.to_le_bytes()) {
                return -EFAULT;
            }
        }
        if ready > 0 || timeout == Some(0) || !sched::is_initialized() {
            return ready;
        }
        let mut rem_ms = match deadline_ns {
            None => None,
            Some(limit) => {
                let now = user.uptime_ns();
                if now >= limit {
                    return 0;
                }
                Some((limit - now).div_ceil(1_000_000).max(1))
            }
        };
        let now = user.uptime_ns();
        for (_, _, file) in &specs {
            let Some(file) = file.as_ref().and_then(|inner| inner.as_deref()) else {
                continue;
            };
            let Some(timer) = &file.timerfd else {
                continue;
            };
            let Some(wait) = timer.wait_ms(now) else {
                continue;
            };
            rem_ms = Some(rem_ms.map_or(wait, |current| current.min(wait)).max(1));
        }
        let _ = sched::wait_until_timeout(poll_channel(), rem_ms, || poll_epoch() != epoch);
    }
}

/// Console descriptor check for terminal ioctls.
pub fn is_console(process: &Process, fd: u64) -> bool {
    process.files.is_console(fd)
}

/// Returns the PTY attached to a descriptor and whether it is the master.
pub fn pty_for_fd(process: &Process, fd: u64) -> Option<(Arc<crate::pty::Pty>, bool)> {
    let file = process.files.get(fd).ok()?;
    Some((file.pty.as_ref()?.clone(), file.pty_master))
}

/// Exists for `poll`: true if `fd` is open.
pub fn is_open(process: &Process, fd: u64) -> bool {
    process.files.get(fd).is_ok()
}

// --- Sockets (H10) -------------------------------------------------------------

/// Owner of a kernel socket slot; releases it when the last descriptor
/// referring to it is closed.
pub struct SocketHandle {
    id: usize,
}

impl Drop for SocketHandle {
    fn drop(&mut self) {
        crate::net::close(self.id);
    }
}

const AF_INET: u16 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_TYPE_MASK: u64 = 0xf;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;

fn socket_of(process: &Process, fd: u64) -> Result<(usize, Arc<OpenFile>), i64> {
    let file = process.files.get(fd)?;
    let id = file.socket.as_ref().ok_or(ENOTSOCK)?.id;
    Ok((id, file))
}

fn read_sockaddr(
    user: &mut dyn UserSpace,
    address: u64,
    length: u64,
) -> Result<(crate::net::Ip, u16), i64> {
    if length < 8 {
        return Err(EINVAL);
    }
    let mut raw = [0u8; 8];
    if !user.copy_from_user(address, &mut raw) {
        return Err(EFAULT);
    }
    if u16::from_le_bytes([raw[0], raw[1]]) != AF_INET {
        return Err(EAFNOSUPPORT);
    }
    Ok((
        [raw[4], raw[5], raw[6], raw[7]],
        u16::from_be_bytes([raw[2], raw[3]]),
    ))
}

fn write_sockaddr(
    user: &mut dyn UserSpace,
    address: u64,
    length_address: u64,
    ip: crate::net::Ip,
    port: u16,
) -> Result<(), i64> {
    if address == 0 {
        return Ok(());
    }
    let mut len = [0u8; 4];
    if !user.copy_from_user(length_address, &mut len) {
        return Err(EFAULT);
    }
    let room = u32::from_le_bytes(len) as usize;
    let mut raw = [0u8; 16];
    raw[0..2].copy_from_slice(&AF_INET.to_le_bytes());
    raw[2..4].copy_from_slice(&port.to_be_bytes());
    raw[4..8].copy_from_slice(&ip);
    if !user.copy_to_user(address, &raw[..room.min(16)])
        || !user.copy_to_user(length_address, &16u32.to_le_bytes())
    {
        return Err(EFAULT);
    }
    Ok(())
}

/// `socket(AF_INET, SOCK_STREAM | SOCK_DGRAM [| flags], 0)`.
pub fn socket(process: &mut Process, domain: u64, kind: u64, protocol: u64) -> i64 {
    result((|| {
        if domain != AF_INET as u64 {
            return Err(EAFNOSUPPORT);
        }
        let net_kind = match kind & SOCK_TYPE_MASK {
            SOCK_STREAM if protocol == 0 || protocol == 6 => crate::net::Kind::Stream,
            SOCK_DGRAM if protocol == 0 || protocol == 17 => crate::net::Kind::Datagram,
            _ => return Err(EPROTONOSUPPORT),
        };
        if !crate::net::is_present() {
            return Err(ENETDOWN);
        }
        let id = crate::net::socket(net_kind)?;
        let nonblock = if kind & SOCK_NONBLOCK != 0 {
            O_NONBLOCK
        } else {
            0
        };
        let file = Arc::new(OpenFile {
            ino: 0,
            device: None,
            pipe: None,
            pty: None,
            pty_master: false,
            socket: Some(Arc::new(SocketHandle { id })),
            fb: None,
            eventfd: None,
            timerfd: None,
            epoll: None,
            directory: false,
            offset: SpinLock::new(0),
            flags: SpinLock::new(O_RDWR | nonblock),
        });
        process.files.insert(file, kind & SOCK_CLOEXEC != 0, 0)
    })())
}

pub fn connect(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length: u64,
) -> i64 {
    result((|| {
        let (id, file) = socket_of(process, fd)?;
        let (ip, port) = read_sockaddr(user, address, length)?;
        crate::net::connect(id, ip, port, file.nonblocking()).map(|()| 0)
    })())
}

pub fn sendto(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    buffer: u64,
    length: u64,
    address: u64,
    address_length: u64,
) -> i64 {
    result((|| {
        let (id, file) = socket_of(process, fd)?;
        let to = if address != 0 {
            Some(read_sockaddr(user, address, address_length)?)
        } else {
            None
        };
        let mut data = vec![0u8; (length as usize).min(MAX_TRANSFER)];
        if !user.copy_from_user(buffer, &mut data) {
            return Err(EFAULT);
        }
        crate::net::send(id, &data, to, file.nonblocking()).map(|n| n as i64)
    })())
}

pub fn recvfrom(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    buffer: u64,
    length: u64,
    address: u64,
    length_address: u64,
) -> i64 {
    result((|| {
        let (id, file) = socket_of(process, fd)?;
        let mut data = vec![0u8; (length as usize).min(MAX_TRANSFER)];
        let (n, from) = crate::net::recv(id, &mut data, file.nonblocking())?;
        if !user.copy_to_user(buffer, &data[..n]) {
            return Err(EFAULT);
        }
        if let Some((ip, port)) = from {
            write_sockaddr(user, address, length_address, ip, port)?;
        }
        Ok(n as i64)
    })())
}

pub fn shutdown(process: &mut Process, fd: u64, how: u64) -> i64 {
    result((|| {
        let (id, _) = socket_of(process, fd)?;
        if how == 1 || how == 2 {
            crate::net::shutdown_write(id);
        }
        Ok(0)
    })())
}

/// Socket name (`peer` = false) or peer name.
pub fn socket_name(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    address: u64,
    length_address: u64,
    peer: bool,
) -> i64 {
    result((|| {
        let (id, _) = socket_of(process, fd)?;
        let (local, remote) = crate::net::endpoints(id).ok_or(EBADF)?;
        let (ip, port) = if peer { remote.ok_or(ENOTCONN)? } else { local };
        write_sockaddr(user, address, length_address, ip, port)?;
        Ok(0)
    })())
}

/// `getsockopt`: only `SOL_SOCKET`/`SO_ERROR` and `SO_TYPE` have values.
pub fn getsockopt(
    process: &mut Process,
    user: &mut dyn UserSpace,
    fd: u64,
    level: u64,
    name: u64,
    value: u64,
    length_address: u64,
) -> i64 {
    result((|| {
        let (id, _) = socket_of(process, fd)?;
        const SOL_SOCKET: u64 = 1;
        let v: i32 = match (level, name) {
            (SOL_SOCKET, 4) => crate::net::take_error(id) as i32, // SO_ERROR
            (SOL_SOCKET, 3) => match crate::net::endpoints(id) {
                Some(_) => 1,
                None => 0,
            }, // SO_TYPE (approximate: stream)
            _ => return Err(ENOPROTOOPT),
        };
        if !user.copy_to_user(value, &v.to_le_bytes())
            || !user.copy_to_user(length_address, &4u32.to_le_bytes())
        {
            return Err(EFAULT);
        }
        Ok(0)
    })())
}

/// `setsockopt`: accepted and ignored for common options (no-ops here).
pub fn setsockopt(process: &mut Process, fd: u64) -> i64 {
    result(socket_of(process, fd).map(|_| 0))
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
        .get(fd)
        .is_ok_and(|file| file.device == Some(Device::Framebuffer))
}
