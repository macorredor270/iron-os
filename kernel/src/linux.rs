//! Linux system-call ABI, architecture independent.
//!
//! Each architecture maps its own syscall numbers to [`Sys`] (x86-64,
//! AArch64 and i386 all number them differently) and implements
//! [`UserSpace`] for the current process. The semantics live here once.
//! Errors are returned as negative errno values, exactly like Linux.

extern crate alloc;

use crate::sync::SpinLock;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

pub use crate::errno::*;
use crate::files::{self, AT_FDCWD, Files};

const CWD: u64 = AT_FDCWD as i64 as u64;

const PAGE: u64 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sys {
    Read,
    Write,
    Writev,
    Close,
    Exit,
    ExitGroup,
    Brk,
    Mmap,
    /// i386 `mmap2`: the offset is in 4 KiB pages.
    Mmap2,
    Munmap,
    Mprotect,
    Madvise,
    Ioctl,
    Poll,
    Ppoll,
    /// i386/arm32 `ppoll_time64`: 64-bit `timespec` on a 32-bit ABI.
    PpollTime64,
    Select,
    Pselect6,
    /// i386 `pselect6_time64`: 64-bit `timespec` on a 32-bit ABI.
    Pselect6Time64,
    Pipe,
    Pipe2,
    Getpid,
    Gettid,
    Getuid,
    Setuid,
    Setgid,
    Setreuid,
    Setregid,
    Setresuid,
    Setresgid,
    Getresuid,
    Getresgid,
    Setfsuid,
    Setfsgid,
    Getgroups,
    Setgroups,
    Chown,
    Lchown,
    Fchown,
    Fchownat,
    Geteuid,
    Getgid,
    Getegid,
    Uname,
    Sysinfo,
    SetTidAddress,
    Futex,
    SchedYield,
    Eventfd2,
    InotifyInit,
    InotifyInit1,
    InotifyAddWatch,
    InotifyRmWatch,
    EpollCreate1,
    EpollCtl,
    EpollWait,
    EpollPwait,
    RtSigaction,
    RtSigprocmask,
    RtSigsuspend,
    Sigaltstack,
    ClockGettime,
    ClockGetres,
    Gettimeofday,
    Time,
    /// i386 `clock_getres_time64`: 64-bit `timespec` on a 32-bit ABI.
    ClockGetres64,
    /// i386 `clock_gettime64`: 64-bit `timespec` on a 32-bit ABI.
    ClockGettime64,
    Getrandom,
    SetRobustList,
    Rseq,
    Prctl,
    Capget,
    SchedSetaffinity,
    SchedGetaffinity,
    SchedGetparam,
    SchedGetscheduler,
    Readlinkat,
    Prlimit64,
    /// i386 `ugetrlimit`: 32-bit limits.
    Ugetrlimit,
    Fstat,
    /// `newfstatat` / `fstatat64`: only `AT_EMPTY_PATH` on a descriptor.
    Fstatat,
    Statx,
    // Files (H6). `*at` forms take a directory descriptor first; the old
    // forms are the same call relative to the working directory.
    Open,
    Openat,
    Creat,
    Readv,
    Pread64,
    Pwrite64,
    Preadv,
    Pwritev,
    Lseek,
    /// i386 `_llseek(fd, high, low, result, whence)`.
    Llseek,
    Getdents64,
    Stat,
    Lstat,
    Mkdir,
    Mkdirat,
    Unlink,
    Rmdir,
    Unlinkat,
    Link,
    Linkat,
    Rename,
    Renameat,
    Renameat2,
    Symlink,
    Symlinkat,
    Readlink,
    Getcwd,
    Chdir,
    Fchdir,
    Dup,
    Dup2,
    Dup3,
    Fcntl,
    Truncate,
    Ftruncate,
    /// i386 `truncate64`/`ftruncate64`: length split in two registers.
    Truncate64,
    Ftruncate64,
    Access,
    Faccessat,
    Chmod,
    Fchmod,
    Fchmodat,
    Umask,
    Getpriority,
    Setpriority,
    Fsync,
    Mount,
    Umount2,
    Statfs,
    Fstatfs,
    Statfs64,
    Fstatfs64,
    Utimensat,
    UtimensatTime64,
    // Time and timer foundation (H9), restored after an interrupted edit.
    Nanosleep,
    ClockNanosleep,
    TimerfdCreate,
    TimerfdGettime,
    TimerfdSettime,
    ClockNanosleep64,
    TimerfdSettime64,
    TimerfdGettime64,
    // Process lifecycle (H7.2).
    Fork,
    Vfork,
    Clone,
    Execve,
    Wait4,
    Waitid,
    Waitpid,
    Getrusage,
    Getppid,
    Getpgrp,
    Getpgid,
    Setpgid,
    Getsid,
    Setsid,
    Kill,
    Tkill,
    Tgkill,
    RtSigreturn,
    /// Architecture-specific; handled by the architecture layer.
    Arch(u64),
    Reboot,
    /// An i386 call with 16-bit ids, by its number.
    Id16(u16),
    // Sockets (H10).
    Socket,
    Socketpair,
    Bind,
    Listen,
    Accept,
    Accept4,
    Connect,
    Sendto,
    Recvfrom,
    Sendmsg,
    Sendmmsg,
    Sendfile,
    CopyFileRange,
    Flock,
    Recvmsg,
    Shutdown,
    Getsockname,
    Getpeername,
    Setsockopt,
    Getsockopt,
    Unknown(u64),
}

/// Access to the current process, provided by the architecture.
pub trait UserSpace {
    /// Copies user memory; false if any byte is unmapped or not user memory.
    fn copy_from_user(&mut self, address: u64, buffer: &mut [u8]) -> bool;
    fn copy_to_user(&mut self, address: u64, data: &[u8]) -> bool;
    /// Maps zeroed pages; false on failure or overlap with kernel memory.
    fn map_anonymous(
        &mut self,
        address: u64,
        length: u64,
        writable: bool,
        executable: bool,
    ) -> bool;
    /// Reserves anonymous pages. Architectures with demand paging leave them
    /// without frames until first touch; the default maps them eagerly.
    fn reserve_anonymous(
        &mut self,
        address: u64,
        length: u64,
        readable: bool,
        writable: bool,
        executable: bool,
    ) -> bool;
    fn unmap(&mut self, address: u64, length: u64);
    fn protect(
        &mut self,
        address: u64,
        length: u64,
        readable: bool,
        writable: bool,
        executable: bool,
    ) -> bool;
    /// Whether a page currently has a user mapping, independent of write permission.
    fn user_mapped(&self, address: u64) -> bool;
    fn console_write(&mut self, bytes: &[u8]);
    /// Reads the console; nonblocking descriptors return `EAGAIN` when no
    /// complete input is available.
    fn console_read(
        &mut self,
        process: &Process,
        buffer: &mut [u8],
        nonblocking: bool,
    ) -> Result<usize, i64>;
    fn uptime_ns(&self) -> u64;
    fn clock_resolution_ns(&self) -> u64 {
        1
    }
    fn random(&mut self) -> u64;
    /// `uname` machine string ("x86_64", "aarch64", "i686").
    fn machine(&self) -> &'static str;
    /// The caller's own mapped pages with their `process::PAGE_*` flags.
    fn user_pages(&self, _visit: &mut dyn FnMut(u64, u8)) {}
    /// Usable and free physical memory in bytes, for `sysinfo`.
    fn memory_bytes(&self) -> (u64, u64) {
        (0, 0)
    }
    /// Pointer size of the user ABI (8 or 4).
    fn word(&self) -> usize;
    /// Lowest address that user mappings may use and the exclusive limit.
    fn user_range(&self) -> (u64, u64);
    /// Bytes reserved for the initial stack of a program.
    fn stack_size(&self) -> u64;
    /// Layout of `struct stat` for this ABI.
    fn stat_layout(&self) -> StatLayout;
    /// Physical address behind a user address, used as the key of shared
    /// futexes. `None` when the mapping is not readable.
    fn physical_address(&self, _address: u64) -> Option<u64> {
        None
    }
    /// True when this thread has a pending signal it is not blocking.
    fn signal_pending(&self) -> bool {
        false
    }
}

/// `struct stat` differs between ABIs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StatLayout {
    /// x86-64 `struct stat` (144 bytes).
    X86_64,
    /// asm-generic `struct stat` used by AArch64 (128 bytes).
    Generic64,
    /// i386 `struct stat64` (96 bytes).
    I386Stat64,
}

/// Linux signal disposition as passed to `rt_sigaction` (one 64-bit mask).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SignalAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

/// Alternate signal stack set by `sigaltstack`. `sp` is the lowest address
/// and `size` the length; handlers run at `sp + size` (the stack grows down).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AltStack {
    pub sp: u64,
    pub size: u64,
}

/// `siginfo_t` fields this kernel can report. `code` is `SI_USER`, `SI_TKILL`
/// or `SI_KERNEL`; signals queued from user space carry the sender's pid.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SignalInfo {
    pub signal: u32,
    pub code: i32,
    pub pid: u32,
    pub uid: u32,
}

/// Signal state inherited by `fork`; pending signals live in the process table
/// so another process can queue one without borrowing the target context.
#[derive(Clone, Debug)]
pub struct SignalState {
    /// Shared by the threads of a group (`CLONE_SIGHAND`).
    pub actions: Arc<SpinLock<[SignalAction; 64]>>,
    pub blocked: u64,
    /// Alternate stack, and how many handlers are currently running on it.
    pub alt_stack: Option<AltStack>,
    pub alt_stack_depth: u32,
}

impl Default for SignalState {
    fn default() -> Self {
        Self {
            actions: Arc::new(SpinLock::new([SignalAction::default(); 64])),
            blocked: 0,
            alt_stack: None,
            alt_stack_depth: 0,
        }
    }
}

impl SignalState {
    pub fn ignored_mask(&self) -> u64 {
        let mut ignored = 0u64;
        for (index, action) in self.actions.lock().iter().enumerate() {
            if action.handler == 1
                || (action.handler == 0 && matches!(index + 1, 17 | 18 | 23 | 28 | 29))
            {
                ignored |= 1u64 << index;
            }
        }
        ignored
    }

    /// A private copy of the dispositions, for a child that does not share them.
    pub fn unshare_actions(&mut self) {
        let copy = *self.actions.lock();
        self.actions = Arc::new(SpinLock::new(copy));
    }

    pub fn reset_caught_on_exec(&mut self) {
        self.unshare_actions();
        for action in self.actions.lock().iter_mut() {
            if action.handler > 1 {
                *action = SignalAction::default();
            }
        }
    }
}

/// Where the heap ends and where the next anonymous mapping goes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Mm {
    pub brk_start: u64,
    pub brk_end: u64,
    /// Next address handed out by `mmap(NULL, ...)`, growing down.
    pub mmap_top: u64,
}

#[derive(Clone, Debug, Default)]
pub struct FsState {
    /// Working directory (0 means the root).
    pub cwd: crate::vfs::Ino,
    /// Set while the working directory is inside `/proc`.
    pub proc_cwd: Option<String>,
    pub umask: u32,
}

/// Per-process state the generic syscalls need.
#[derive(Debug, Default)]
pub struct Process {
    pub pid: u32,
    /// Thread group ID (`getpid`). Equal to `pid` for a single-threaded
    /// process; every thread of a group shares it.
    pub tgid: u32,
    /// Shared by the threads of an address space.
    pub mm: Arc<SpinLock<Mm>>,
    pub exit_code: Option<i32>,
    /// Open descriptors.
    pub files: Arc<SpinLock<Files>>,
    /// Shared by the threads of a group (`CLONE_FS`).
    pub fs: Arc<SpinLock<FsState>>,
    /// Who this thread is; shared until one side changes it.
    pub cred: alloc::sync::Arc<crate::cred::Cred>,
    /// Path reported by `/proc/self/exe`.
    pub executable: String,
    /// Controlling Unix98 PTY number, if this process has acquired one.
    pub controlling_tty: Option<u32>,
    /// Signal dispositions and blocked mask.
    pub signals: SignalState,
    /// Declared H7.6 permissions; unrestricted unless a policy names this
    /// program.
    pub sandbox: crate::sandbox::Sandbox,
    /// `set_tid_address`/`CLONE_CHILD_CLEARTID`: user address that receives 0
    /// and a futex wake when this process exits (0 = none).
    pub clear_child_tid: u64,
    /// `rusage` accounting: faults charged so far and resident/peak page
    /// counts (4 KiB pages, reported as KiB in `ru_maxrss`).
    pub minflt: u64,
    pub majflt: u64,
    pub resident_pages: u64,
    pub peak_pages: u64,
}

impl Process {
    /// A process with the console on descriptors 0-2, in `/`, umask 022.
    pub fn new(pid: u32, executable: &str) -> Self {
        Process {
            pid,
            tgid: pid,
            files: Arc::new(SpinLock::new(Files::standard())),
            fs: Arc::new(SpinLock::new(FsState {
                cwd: crate::vfs::ROOT,
                proc_cwd: None,
                umask: 0o022,
            })),
            executable: String::from(executable),
            ..Default::default()
        }
    }
}

pub enum Outcome {
    Return(i64),
    Exit(i32),
}

fn page_round(value: u64) -> Option<u64> {
    value.checked_add(PAGE - 1).map(|v| v & !(PAGE - 1))
}

/// Channel of a shared futex: the physical page holds the word, so threads of
/// different address spaces (or processes sharing a file mapping) meet there.
pub(crate) fn futex_shared_channel(physical: u64) -> usize {
    let page = physical & !(PAGE - 1);
    let mixed = (page as u32) ^ ((page >> 32) as u32);
    (mixed as usize) ^ 0x5bf0_3635
}

/// Reads a `timespec` as an absolute instant in nanoseconds, or `None` when
/// the pointer is null (no timeout).
fn read_timespec_ns(user: &mut dyn UserSpace, address: u64) -> Result<Option<i64>, i64> {
    if address == 0 {
        return Ok(None);
    }
    let (seconds, nanoseconds) = if user.word() == 8 {
        let mut raw = [0u8; 16];
        if !user.copy_from_user(address, &mut raw) {
            return Err(-EFAULT);
        }
        (
            i64::from_le_bytes(raw[..8].try_into().unwrap()),
            i64::from_le_bytes(raw[8..16].try_into().unwrap()),
        )
    } else {
        let mut raw = [0u8; 8];
        if !user.copy_from_user(address, &mut raw) {
            return Err(-EFAULT);
        }
        (
            i32::from_le_bytes(raw[..4].try_into().unwrap()) as i64,
            i32::from_le_bytes(raw[4..8].try_into().unwrap()) as i64,
        )
    };
    if seconds < 0 || !(0..1_000_000_000).contains(&nanoseconds) {
        return Err(-EINVAL);
    }
    Ok(Some(seconds.saturating_mul(1_000_000_000) + nanoseconds))
}

/// Converts an absolute futex deadline into the relative milliseconds the
/// scheduler wants, measuring against the clock the caller selected.
fn futex_deadline_ms(
    user: &mut dyn UserSpace,
    address: u64,
    realtime: bool,
) -> Result<Option<i64>, i64> {
    let Some(deadline) = read_timespec_ns(user, address)? else {
        return Ok(None);
    };
    let uptime = user.uptime_ns();
    let now = if realtime {
        match crate::rtc::now_ns(uptime) {
            Some(now) => now as i64,
            None => return Err(-EINVAL),
        }
    } else {
        uptime as i64
    };
    let remaining = deadline.saturating_sub(now).max(0);
    Ok(Some((remaining + 999_999) / 1_000_000))
}

pub(crate) fn futex_channel(tgid: u32, address: u64) -> usize {
    // Mix the thread-group ID into the virtual address: threads of one process
    // share private futexes, while separate address spaces never wake one
    // another.
    let mixed = (address as u32) ^ tgid.rotate_left(13).wrapping_mul(0x9e37_79b9);
    mixed as usize
}

fn read_timespec_ms(
    user: &mut dyn UserSpace,
    address: u64,
    force_64: bool,
) -> Result<Option<i64>, i64> {
    if address == 0 {
        return Ok(None);
    }
    let (seconds, nanoseconds) = if user.word() == 8 || force_64 {
        let mut raw = [0u8; 16];
        if !user.copy_from_user(address, &mut raw) {
            return Err(-EFAULT);
        }
        (
            i64::from_le_bytes(raw[..8].try_into().unwrap()),
            i64::from_le_bytes(raw[8..16].try_into().unwrap()),
        )
    } else {
        let mut raw = [0u8; 8];
        if !user.copy_from_user(address, &mut raw) {
            return Err(-EFAULT);
        }
        (
            i32::from_le_bytes(raw[..4].try_into().unwrap()) as i64,
            i32::from_le_bytes(raw[4..8].try_into().unwrap()) as i64,
        )
    };
    if seconds < 0 || !(0..1_000_000_000).contains(&nanoseconds) {
        return Err(-EINVAL);
    }
    let ms = seconds
        .saturating_mul(1000)
        .saturating_add((nanoseconds + 999_999) / 1_000_000);
    Ok(Some(ms))
}

/// Sleeps until `deadline_ns` of the boot clock. A signal ends the sleep with
/// `EINTR` and stores the time left at `remaining` (`(address, 64-bit
/// timespec)`, address 0 to skip it).
fn sleep_until(user: &mut dyn UserSpace, deadline_ns: u64, remaining: (u64, bool)) -> i64 {
    static CHANNEL: u8 = 0;
    loop {
        let left = deadline_ns.saturating_sub(user.uptime_ns());
        if left == 0 || !crate::sched::is_initialized() {
            return 0;
        }
        if user.signal_pending() {
            let (address, force_64) = remaining;
            if address != 0 && !files::write_timespec_ns(user, address, left, force_64) {
                return -EFAULT;
            }
            return -EINTR;
        }
        let _ = crate::sched::wait_until_timeout(
            &CHANNEL as *const u8 as usize,
            Some(left.div_ceil(1_000_000)),
            || user.signal_pending(),
        );
    }
}

/// The `timeval` of `select`, rounded up to milliseconds.
fn read_timeval_ms(user: &mut dyn UserSpace, address: u64) -> Result<Option<i64>, i64> {
    if address == 0 {
        return Ok(None);
    }
    let word = user.word();
    let mut raw = [0u8; 16];
    if !user.copy_from_user(address, &mut raw[..word * 2]) {
        return Err(-EFAULT);
    }
    let field = |index: usize| {
        let bytes = &raw[index * word..][..word];
        if word == 8 {
            i64::from_le_bytes(bytes.try_into().unwrap())
        } else {
            i32::from_le_bytes(bytes.try_into().unwrap()) as i64
        }
    };
    let (seconds, micros) = (field(0), field(1));
    if seconds < 0 || micros < 0 {
        return Err(-EINVAL);
    }
    Ok(Some(
        seconds
            .saturating_mul(1000)
            .saturating_add((micros.saturating_add(999)) / 1000),
    ))
}

/// `sysinfo`: uptime and RAM (libuv's `os.totalmem`/`freemem`/`uptime`); load,
/// swap and process count are zero.
fn sysinfo(user: &mut dyn UserSpace, address: u64) -> i64 {
    const UNIT: u64 = 4096;
    let word = user.word();
    let (total, free) = user.memory_bytes();
    let mut data = [0u8; 112];
    let mut put = |offset: usize, value: u64, size: usize| {
        data[offset..offset + size].copy_from_slice(&value.to_le_bytes()[..size]);
    };
    put(0, user.uptime_ns() / 1_000_000_000, word);
    // Counted in pages, so 32-bit fields do not overflow.
    put(4 * word, total / UNIT, word);
    put(5 * word, free / UNIT, word);
    put(13 * word, UNIT, 4);
    let size = if word == 8 { 112 } else { 64 };
    if user.copy_to_user(address, &data[..size]) {
        0
    } else {
        -EFAULT
    }
}

fn uname(user: &mut dyn UserSpace, address: u64) -> i64 {
    // struct utsname: six 65-byte fields.
    let mut data = [0u8; 65 * 6];
    let fields: [&str; 6] = [
        "Linux",
        "iron",
        "6.1.0-iron",
        "#1 IRON OS",
        user.machine(),
        "(none)",
    ];
    for (index, text) in fields.iter().enumerate() {
        data[index * 65..index * 65 + text.len()].copy_from_slice(text.as_bytes());
    }
    if user.copy_to_user(address, &data) {
        0
    } else {
        -EFAULT
    }
}

fn madvise(user: &mut dyn UserSpace, address: u64, length: u64, advice: u64) -> i64 {
    if !address.is_multiple_of(PAGE) {
        return -EINVAL;
    }
    let Some(length) = page_round(length).filter(|&value| value != 0) else {
        return -EINVAL;
    };
    let (low, high) = user.user_range();
    let Some(end) = address.checked_add(length) else {
        return -EINVAL;
    };
    if address < low || end > high {
        return -ENOMEM;
    }
    let mut page = address;
    while page < end {
        if !user.user_mapped(page) {
            return -ENOMEM;
        }
        page += PAGE;
    }
    match advice {
        // Advice is a hint: accepting it without acting is valid, and glibc's
        // thread stacks depend on MADV_NOHUGEPAGE / MADV_DONTNEED not failing.
        0..=100 => 0,
        // MADV_GUARD_INSTALL (PROT_NONE) and MADV_GUARD_REMOVE (accessible).
        102 => {
            if user.protect(address, length, false, false, false) {
                0
            } else {
                -ENOMEM
            }
        }
        103 => {
            if user.protect(address, length, true, true, false) {
                0
            } else {
                -ENOMEM
            }
        }
        _ => -EINVAL,
    }
}

/// Temporary debug helper: prints a decimal number to the console.
fn mmap(process: &mut Process, user: &mut dyn UserSpace, args: [u64; 6], page_offset: bool) -> i64 {
    mmap_inner(process, user, args, page_offset)
}

fn mmap_inner(
    process: &mut Process,
    user: &mut dyn UserSpace,
    args: [u64; 6],
    page_offset: bool,
) -> i64 {
    const PROT_READ: u64 = 1;
    const PROT_WRITE: u64 = 2;
    const PROT_EXEC: u64 = 4;
    const PROT_MASK: u64 = 0x7;
    const MAP_SHARED: u64 = 0x01;
    const MAP_PRIVATE: u64 = 0x02;
    const MAP_FIXED: u64 = 0x10;
    const MAP_ANONYMOUS: u64 = 0x20;
    const MAP_STACK: u64 = 0x2_0000;
    // Linux compatibility flags that do not alter this private VFS-backed map.
    const MAP_NORESERVE: u64 = 0x4000;
    const MAP_POPULATE: u64 = 0x8000;
    const MAP_NONBLOCK: u64 = 0x1_0000;
    const MAP_DENYWRITE: u64 = 0x800;
    const MAP_EXECUTABLE: u64 = 0x1000;
    let [address, requested_length, protection, flags, fd, raw_offset] = args;
    let offset = if page_offset {
        raw_offset.saturating_mul(PAGE)
    } else {
        raw_offset
    };
    if protection & !PROT_MASK != 0 {
        return -EINVAL;
    }
    // RWX is allowed: V8's JIT asks for it when it cannot use W^X transitions
    // (Linux allows it too).
    // PROT_NONE (0) is allowed for guard pages; a non-zero mask must
    // still include PROT_READ unless it is pure PROT_NONE.
    if protection != 0 && protection & PROT_READ == 0 {
        return -ENOSYS;
    }
    let anonymous = flags & MAP_ANONYMOUS != 0;
    if flags & MAP_SHARED != 0 && flags & MAP_PRIVATE != 0 {
        return -EINVAL;
    }
    // MAP_SHARED is accepted; anonymous shared mappings behave like
    // private ones until shared frames are implemented (H9.1.x).
    // File-backed MAP_SHARED is not implemented and stays rejected.
    if flags & MAP_SHARED != 0 && !anonymous {
        return -ENOSYS;
    }
    if flags & MAP_PRIVATE == 0 && flags & MAP_SHARED == 0 {
        return -EINVAL;
    }
    let known_flags = MAP_PRIVATE
        | MAP_FIXED
        | MAP_ANONYMOUS
        | MAP_STACK
        | MAP_NORESERVE
        | MAP_POPULATE
        | MAP_NONBLOCK
        | MAP_DENYWRITE
        | MAP_EXECUTABLE;
    if flags & !known_flags != 0 {
        return -ENOSYS;
    }
    if anonymous && offset != 0 {
        return -EINVAL;
    }
    if !anonymous && (offset % PAGE != 0 || (fd as i64) < 0) {
        return -EINVAL;
    }
    let Some(length) = page_round(requested_length).filter(|&l| l != 0) else {
        return -EINVAL;
    };
    let (low, high) = user.user_range();
    let mut attempt = 0;
    let (target, old_mmap_top) = loop {
        let (target, old_mmap_top) = if flags & MAP_FIXED != 0 {
            if address % PAGE != 0
                || address < low
                || address.checked_add(length).is_none_or(|e| e > high)
            {
                return -EINVAL;
            }
            user.unmap(address, length);
            (address, 0)
        } else {
            // The cursor is shared by the threads: the range is claimed under
            // the lock, before this syscall can be preempted.
            let mut mm = process.mm.lock();
            let Some(heap_guard_end) = mm.brk_end.checked_add(PAGE) else {
                return -ENOMEM;
            };
            let Some(mut start) = mm.mmap_top.checked_sub(length) else {
                return -ENOMEM;
            };
            loop {
                if start < heap_guard_end {
                    return -ENOMEM;
                }
                let end = start.saturating_add(length);
                let mut page = start;
                let mut conflict = None;
                while page < end {
                    if user.user_mapped(page) {
                        conflict = Some(page);
                        break;
                    }
                    page += PAGE;
                }
                match conflict {
                    None => break,
                    Some(page) => {
                        let Some(next) = page.checked_sub(length) else {
                            return -ENOMEM;
                        };
                        start = next & !(PAGE - 1);
                    }
                }
            }
            (start, core::mem::replace(&mut mm.mmap_top, start))
        };
        // Reserve address space without physical frames: V8 and other runtimes
        // reserve hundreds of MiB before committing a single page. Pages turn
        // present on first touch (`process::handle_user_fault`).
        // A file mapping claims its range the same way before it is filled:
        // syscalls are preemptible, and another thread must not be given it.
        if user.reserve_anonymous(
            target,
            length,
            !anonymous || protection & PROT_READ != 0,
            !anonymous || protection & PROT_WRITE != 0,
            anonymous && protection & PROT_EXEC != 0,
        ) {
            break (target, old_mmap_top);
        }
        // Taken meanwhile (another thread's MAP_FIXED): look further down.
        if flags & MAP_FIXED != 0 || attempt == 3 {
            return -ENOMEM;
        }
        attempt += 1;
    };
    // Gives the claimed range back when the mapping fails and nothing was
    // claimed below it meanwhile.
    let give_back = |mm: &SpinLock<Mm>| {
        let mut mm = mm.lock();
        if flags & MAP_FIXED == 0 && mm.mmap_top == target {
            mm.mmap_top = old_mmap_top;
        }
    };
    if anonymous {
        return target as i64;
    }
    // Populate privately writable pages first so file bytes can be copied;
    // then apply the requested W^X protection to the complete mapping.
    if !user.map_anonymous(target, length, true, false) {
        give_back(&process.mm);
        return -ENOMEM;
    }
    if !anonymous {
        let mut copied = 0u64;
        while copied < requested_length {
            let chunk = (requested_length - copied).min(64 * 1024);
            let count = files::read(
                process,
                user,
                fd,
                target + copied,
                chunk,
                Some(offset + copied),
            );
            if count < 0 {
                user.unmap(target, length);
                give_back(&process.mm);
                return count;
            }
            if count == 0 {
                break;
            }
            copied += count as u64;
            if (count as u64) < chunk {
                break;
            }
        }
    }
    if !user.protect(
        target,
        length,
        protection & PROT_READ != 0,
        protection & PROT_WRITE != 0,
        protection & PROT_EXEC != 0,
    ) {
        user.unmap(target, length);
        give_back(&process.mm);
        return -ENOMEM;
    }
    target as i64
}

fn brk(process: &mut Process, user: &mut dyn UserSpace, requested: u64) -> i64 {
    // Held throughout: the threads of a process move one heap end.
    let mut mm = process.mm.lock();
    if requested == 0 || requested < mm.brk_start {
        return mm.brk_end as i64;
    }
    let (Some(old_top), Some(new_top)) = (page_round(mm.brk_end), page_round(requested)) else {
        return mm.brk_end as i64;
    };
    if new_top > old_top {
        if new_top >= mm.mmap_top || !user.map_anonymous(old_top, new_top - old_top, true, false) {
            return mm.brk_end as i64;
        }
    } else if new_top < old_top {
        user.unmap(new_top, old_top - new_top);
    }
    mm.brk_end = requested;
    requested as i64
}

/// reboot(2), for root outside a sandbox. As on Linux, privilege is checked
/// before the arguments, so an unprivileged probe sees `EPERM`, not `EINVAL`.
fn reboot(process: &Process, args: [u64; 6]) -> i64 {
    use crate::power::{self, Action};
    if !process.cred.is_root() || process.sandbox.is_active() {
        return -EPERM;
    }
    if args[0] as u32 != 0xfee1_dead
        || !matches!(
            args[1] as u32,
            672_274_793 | 85_072_278 | 369_367_448 | 537_993_216
        )
    {
        return -EINVAL;
    }
    let action = match args[2] as u32 {
        0x0123_4567 => Action::Restart,
        0x4321_fedc => Action::PowerOff,
        0xcdef_0123 => Action::Halt,
        // Ctrl-Alt-Del on/off: nothing to configure.
        0x89ab_cdef | 0 => return 0,
        _ => return -EINVAL,
    };
    // Comes back only when the disks could not be saved.
    power::execute(action);
    -crate::errno::EIO
}

/// `PRIO_PROCESS` of the calling thread.
fn own_priority(args: &[u64; 6]) -> bool {
    args[0] == 0 && (args[1] == 0 || args[1] == u64::from(crate::sched::current_id()))
}

/// Executes one generic system call.
pub fn dispatch(
    process: &mut Process,
    user: &mut dyn UserSpace,
    sys: Sys,
    args: [u64; 6],
) -> Outcome {
    // Widened first, so the sandbox sees the same calls as for 32-bit ids.
    let (sys, args, id_size) = match sys {
        Sys::Id16(number) => {
            let (sys, args) = crate::cred::widen16(number, args);
            (sys, args, 2)
        }
        _ => (sys, args, 4),
    };
    // H7.6: a program with a declared policy is refused before any generic
    // handler touches user memory or the file tree.
    if let Some(error) = process.sandbox.check(process, user, sys, args) {
        return Outcome::Return(error);
    }
    let result = match sys {
        Sys::Reboot => reboot(process, args),
        Sys::Read => files::read(process, user, args[0], args[1], args[2], None),
        Sys::Write => files::write(process, user, args[0], args[1], args[2], None),
        Sys::Readv => files::vectored(process, user, args[0], args[1], args[2], None, false),
        Sys::Writev => files::vectored(process, user, args[0], args[1], args[2], None, true),
        Sys::Pread64 | Sys::Pwrite64 | Sys::Preadv | Sys::Pwritev => {
            // i386 passes the 64-bit offset in two registers.
            let offset = if user.word() == 4 {
                args[3] | (args[4] << 32)
            } else {
                args[3]
            };
            if (offset as i64) < 0 {
                -EINVAL
            } else {
                let (fd, address, count) = (args[0], args[1], args[2]);
                match sys {
                    Sys::Pread64 => files::read(process, user, fd, address, count, Some(offset)),
                    Sys::Pwrite64 => files::write(process, user, fd, address, count, Some(offset)),
                    _ => {
                        let writing = sys == Sys::Pwritev;
                        files::vectored(process, user, fd, address, count, Some(offset), writing)
                    }
                }
            }
        }
        Sys::Close => files::close(process, args[0]),
        Sys::Open => files::openat(process, user, CWD, args[0], args[1], args[2]),
        Sys::Creat => files::openat(process, user, CWD, args[0], 0x241, args[1]),
        Sys::Openat => files::openat(process, user, args[0], args[1], args[2], args[3]),
        Sys::Lseek => {
            let offset = if user.word() == 4 {
                args[1] as i32 as i64
            } else {
                args[1] as i64
            };
            files::lseek(process, args[0], offset, args[2])
        }
        Sys::Llseek => {
            let offset = ((args[1] << 32) | (args[2] & 0xffff_ffff)) as i64;
            let position = files::lseek(process, args[0], offset, args[4]);
            if position < 0 {
                position
            } else if user.copy_to_user(args[3], &position.to_le_bytes()) {
                0
            } else {
                -EFAULT
            }
        }
        Sys::Getdents64 => files::getdents64(process, user, args[0], args[1], args[2]),
        Sys::Stat => files::fstatat(process, user, CWD, args[0], args[1], 0),
        Sys::Lstat => files::fstatat(process, user, CWD, args[0], args[1], 0x100),
        Sys::Mkdir => files::mkdirat(process, user, CWD, args[0], args[1]),
        Sys::Mkdirat => files::mkdirat(process, user, args[0], args[1], args[2]),
        Sys::Unlink => files::unlinkat(process, user, CWD, args[0], 0),
        Sys::Rmdir => files::unlinkat(process, user, CWD, args[0], 0x200),
        Sys::Unlinkat => files::unlinkat(process, user, args[0], args[1], args[2]),
        Sys::Link => files::linkat(process, user, CWD, args[0], CWD, args[1], 0),
        Sys::Linkat => files::linkat(
            process, user, args[0], args[1], args[2], args[3], args[4],
        ),
        Sys::Rename => files::renameat(process, user, CWD, args[0], CWD, args[1]),
        Sys::Renameat => files::renameat(process, user, args[0], args[1], args[2], args[3]),
        Sys::Renameat2 => {
            if args[4] != 0 {
                -EINVAL // RENAME_NOREPLACE / EXCHANGE: not yet
            } else {
                files::renameat(process, user, args[0], args[1], args[2], args[3])
            }
        }
        Sys::Symlink => files::symlinkat(process, user, args[0], CWD, args[1]),
        Sys::Symlinkat => files::symlinkat(process, user, args[0], args[1], args[2]),
        Sys::Readlink => files::readlinkat(process, user, CWD, args[0], args[1], args[2]),
        Sys::Readlinkat => files::readlinkat(process, user, args[0], args[1], args[2], args[3]),
        Sys::Getcwd => files::getcwd(process, user, args[0], args[1]),
        Sys::Chdir => files::chdir(process, user, args[0]),
        Sys::Fchdir => files::fchdir(process, args[0]),
        Sys::Dup => files::dup(process, args[0]),
        Sys::Dup2 => files::dup3(process, args[0], args[1], None),
        Sys::Dup3 => files::dup3(process, args[0], args[1], Some(args[2])),
        Sys::Fcntl => files::fcntl(process, user, args[0], args[1], args[2]),
        Sys::Flock => files::flock(process, args[0], args[1]),
        Sys::Sendfile => files::sendfile(process, user, args[0], args[1], args[2], args[3]),
        Sys::CopyFileRange => files::copy_file_range(process, user, args),
        Sys::Truncate => files::truncate(process, user, args[0], args[1]),
        Sys::Ftruncate => files::ftruncate(process, args[0], args[1]),
        Sys::Truncate64 => files::truncate(process, user, args[0], args[1] | (args[2] << 32)),
        Sys::Ftruncate64 => files::ftruncate(process, args[0], args[1] | (args[2] << 32)),
        Sys::Access => files::faccessat(process, user, CWD, args[0], args[1]),
        Sys::Faccessat => files::faccessat(process, user, args[0], args[1], args[2]),
        Sys::Chmod => files::fchmodat(process, user, CWD, args[0], args[1]),
        Sys::Fchmod => files::fchmod(process, args[0], args[1]),
        Sys::Fchmodat => files::fchmodat(process, user, args[0], args[1], args[2]),
        // Only for the caller itself, which is all a program needs to step back.
        // The kernel answers 20 - nice, so that it is never negative.
        Sys::Getpriority if own_priority(&args) => 20 - i64::from(crate::sched::nice()),
        Sys::Setpriority if own_priority(&args) => {
            crate::sched::set_nice((args[2] as i32).clamp(-20, 19) as i8);
            0
        }
        Sys::Getpriority | Sys::Setpriority => -ENOSYS,
        Sys::Umask => {
            let mut fs = process.fs.lock();
            let old = core::mem::replace(&mut fs.umask, args[0] as u32 & 0o777);
            old as i64
        }
        // Files live in memory; a disk mounted at /mnt is written before returning.
        Sys::Fsync => {
            if crate::power::sync_disks() {
                0
            } else {
                -crate::errno::EIO
            }
        }
        Sys::Mount | Sys::Umount2 if !process.cred.is_root() => -crate::errno::EPERM,
        Sys::Mount => mount(user, args),
        Sys::Umount2 => match files::read_path(user, args[0]) {
            Ok(target) => crate::mounts::unmount(&target).map_or_else(|error| -error, |()| 0),
            Err(error) => -error,
        },
        Sys::Statfs => files::statfs(process, user, args[0], args[1], false),
        Sys::Fstatfs => files::fstatfs(process, user, args[0], args[1], false),
        // i386 passes the size of its structure before the buffer.
        Sys::Statfs64 | Sys::Fstatfs64 if args[1] != 84 => -EINVAL,
        Sys::Statfs64 => files::statfs(process, user, args[0], args[2], true),
        Sys::Fstatfs64 => files::fstatfs(process, user, args[0], args[2], true),
        Sys::Utimensat | Sys::UtimensatTime64 => {
            let wide = sys == Sys::UtimensatTime64 || user.word() == 8;
            files::utimensat(process, user, args[0], args[1], args[2], args[3], wide)
        }
        Sys::Exit | Sys::ExitGroup => {
            let code = args[0] as i32 & 0xff;
            process.exit_code = Some(code);
            return Outcome::Exit(code);
        }
        Sys::Brk => brk(process, user, args[0]),
        // i386's first `mmap` has its arguments in memory.
        Sys::Mmap if user.word() == 4 => {
            let mut raw = [0u8; 24];
            if user.copy_from_user(args[0], &mut raw) {
                let (words, _) = raw.as_chunks::<4>();
                let args = core::array::from_fn(|at| u32::from_le_bytes(words[at]).into());
                mmap(process, user, args, false)
            } else {
                -EFAULT
            }
        }
        Sys::Mmap => mmap(process, user, args, false),
        Sys::Mmap2 => mmap(process, user, args, true),
        Sys::Munmap => {
            let (low, high) = user.user_range();
            if !args[0].is_multiple_of(PAGE) || args[1] == 0 {
                -EINVAL
            } else if let Some(length) = page_round(args[1]) {
                match args[0].checked_add(length) {
                    Some(end) if args[0] >= low && end <= high => {
                        user.unmap(args[0], length);
                        0
                    }
                    _ => -EINVAL,
                }
            } else {
                -EINVAL
            }
        }
        Sys::Pipe => files::pipe(process, user, args[0], 0),
        Sys::Pipe2 => files::pipe(process, user, args[0], args[1]),
        Sys::Socket => files::socket(process, args[0], args[1], args[2]),
        Sys::Socketpair => files::socketpair(process, user, args[0], args[1], args[3]),
        Sys::Bind => files::bind(process, user, args[0], args[1], args[2]),
        Sys::Listen => files::listen(process, args[0], args[1]),
        Sys::Accept => files::accept(process, user, args[0], args[1], args[2], 0),
        Sys::Accept4 => files::accept(process, user, args[0], args[1], args[2], args[3]),
        Sys::Connect => files::connect(process, user, args[0], args[1], args[2]),
        Sys::Sendto => files::sendto(
            process, user, args[0], args[1], args[2], args[4], args[5], args[3],
        ),
        Sys::Recvfrom => files::recvfrom(
            process, user, args[0], args[1], args[2], args[4], args[5], args[3],
        ),
        Sys::Sendmsg => files::sendmsg(process, user, args[0], args[1], args[2]),
        Sys::Sendmmsg => files::sendmmsg(process, user, args[0], args[1], args[2], args[3]),
        Sys::Recvmsg => files::recvmsg(process, user, args[0], args[1], args[2]),
        Sys::Shutdown => files::shutdown(process, args[0], args[1]),
        Sys::Getsockname => files::socket_name(process, user, args[0], args[1], args[2], false),
        Sys::Getpeername => files::socket_name(process, user, args[0], args[1], args[2], true),
        Sys::Setsockopt => {
            files::setsockopt(process, user, args[0], args[1], args[2], args[3])
        },
        Sys::Getsockopt => {
            files::getsockopt(process, user, args[0], args[1], args[2], args[3], args[4])
        }
        Sys::Mprotect => {
            const PROT_READ: u64 = 1;
            const PROT_MASK: u64 = 0x7;
            const PROT_WRITE: u64 = 2;
            const PROT_EXEC: u64 = 4;
            let (low, high) = user.user_range();
            if args[2] & !PROT_MASK != 0 {
                -EINVAL
            } else if args[1] == 0 {
                -EINVAL
            } else if !args[0].is_multiple_of(PAGE) {
                -EINVAL
            } else if args[2] & PROT_READ == 0 && args[2] != 0 {
                -ENOSYS // write/execute-only without read not representable yet
            } else {
                match page_round(args[1]) {
                    Some(length)
                        if args[0] >= low
                            && args[0].checked_add(length).is_some_and(|e| e <= high) =>
                    {
                        if user.protect(
                            args[0],
                            length,
                            args[2] & PROT_READ != 0,
                            args[2] & PROT_WRITE != 0,
                            args[2] & PROT_EXEC != 0,
                        ) {
                            0
                        } else {
                            -ENOMEM
                        }
                    }
                    _ => -ENOMEM,
                }
            }
        }
        Sys::Madvise => madvise(user, args[0], args[1], args[2]),
        Sys::Ioctl => {
            // Recent glibc uses the `termios2` requests, whose structure only
            // adds the two line speeds. They are stored nowhere: a console and
            // a PTY have none.
            const SPEEDS: [u8; 8] = [0x00, 0x96, 0, 0, 0x00, 0x96, 0, 0]; // 38400
            let (request, speeds): (u64, &[u8]) = match args[1] {
                0x802c_542a => (0x5401, &SPEEDS),
                0x402c_542b => (0x5402, &[]),
                0x402c_542c => (0x5403, &[]),
                0x402c_542d => (0x5404, &[]),
                request => (request, &[]),
            };
            let args = [args[0], request, args[2], args[3], args[4], args[5]];
            const TCGETS: u64 = 0x5401;
            const TCSETS: u64 = 0x5402;
            const TCSETSW: u64 = 0x5403;
            const TCSETSF: u64 = 0x5404;
            const TIOCGPGRP: u64 = 0x540f;
            const TIOCSPGRP: u64 = 0x5410;
            const TIOCGWINSZ: u64 = 0x5413;
            const TIOCSWINSZ: u64 = 0x5414;
            const TIOCSCTTY: u64 = 0x540e;
            const TIOCGPTN: u64 = 0x8004_5430;
            const TIOCSPTLCK: u64 = 0x4004_5431;
            const FIONREAD: u64 = 0x541b;
            if args[1] == FIONREAD {
                files::ioctl_fionread(process, user, args[0], args[2])
            } else if matches!(args[1], 0x5421 | 0x5450 | files::FIOCLEX) {
                files::ioctl_descriptor(process, user, args[0], args[1], args[2])
            } else if !files::is_open(process, args[0]) {
                -EBADF
            } else if files::is_framebuffer(process, args[0]) {
                const FBIOGET_VSCREENINFO: u64 = 0x4600;
                const FBIOGET_FSCREENINFO: u64 = 0x4602;
                const FBIOPAN_DISPLAY: u64 = 0x4606;
                let Some(info) = crate::fb::info() else {
                    return Outcome::Return(-ENODEV);
                };
                if args[1] == FBIOPAN_DISPLAY {
                    let mut var = [0u8; 24];
                    if !user.copy_from_user(args[2], &mut var) {
                        return Outcome::Return(-EFAULT);
                    }
                    let y = u32::from_le_bytes([var[20], var[21], var[22], var[23]]);
                    return Outcome::Return(if crate::fb::pan(y) { 0 } else { -EINVAL });
                }
                let bytes = match args[1] {
                    FBIOGET_VSCREENINFO => crate::fb::var_screeninfo(info).to_vec(),
                    FBIOGET_FSCREENINFO => crate::fb::fix_screeninfo(info, user.word()),
                    _ => return Outcome::Return(-ENOTTY),
                };
                if user.copy_to_user(args[2], &bytes) {
                    0
                } else {
                    -EFAULT
                }
            } else if let Some((pty, master)) = files::pty_for_fd(process, args[0]) {
                match args[1] {
                    TIOCGPTN if master => {
                        if user.copy_to_user(args[2], &pty.id().to_le_bytes()) {
                            0
                        } else {
                            -EFAULT
                        }
                    }
                    TIOCSPTLCK if master => {
                        let mut raw = [0u8; 4];
                        if !user.copy_from_user(args[2], &mut raw) {
                            return Outcome::Return(-EFAULT);
                        }
                        match i32::from_le_bytes(raw) {
                            0 => {
                                pty.set_locked(false);
                                let path = alloc::format!("/dev/pts/{}", pty.id());
                                let cred = &process.cred;
                                let _ = crate::vfs::with(|fs| {
                                    let node = fs.create(
                                        crate::vfs::ROOT,
                                        &path,
                                        crate::vfs::Node::Device(crate::vfs::Device::PtySlave(
                                            pty.id(),
                                        )),
                                        0o620,
                                    )?;
                                    // The slave belongs to whoever opened the pair.
                                    fs.chown(node, cred.fsuid, cred.fsgid)
                                });
                                0
                            }
                            1 => {
                                pty.set_locked(true);
                                let path = alloc::format!("/dev/pts/{}", pty.id());
                                let _ = crate::vfs::with(|fs| fs.unlink(crate::vfs::ROOT, &path));
                                0
                            }
                            _ => -EINVAL,
                        }
                    }
                    TIOCSCTTY if !master => crate::process::attach_controlling_tty(process, &pty)
                        .map_or_else(|error| -error, |_| 0),
                    TIOCGPGRP => {
                        let pgid = pty.foreground_group() as i32;
                        if user.copy_to_user(args[2], &pgid.to_le_bytes()) {
                            0
                        } else {
                            -EFAULT
                        }
                    }
                    TIOCSPGRP => {
                        let mut raw = [0u8; 4];
                        if !user.copy_from_user(args[2], &mut raw) {
                            return Outcome::Return(-EFAULT);
                        }
                        let pgid = i32::from_le_bytes(raw);
                        if pgid <= 0 {
                            -EINVAL
                        } else {
                            crate::process::set_pty_foreground_group(
                                process.pid,
                                &pty,
                                pgid as u32,
                                process.signals.blocked,
                                process.signals.ignored_mask(),
                            )
                            .map_or_else(|error| -error, |_| 0)
                        }
                    }
                    TIOCGWINSZ => {
                        let size = pty.window_size();
                        let mut bytes = [0u8; 8];
                        bytes[0..2].copy_from_slice(&size.rows.to_le_bytes());
                        bytes[2..4].copy_from_slice(&size.columns.to_le_bytes());
                        bytes[4..6].copy_from_slice(&size.xpixel.to_le_bytes());
                        bytes[6..8].copy_from_slice(&size.ypixel.to_le_bytes());
                        if user.copy_to_user(args[2], &bytes) {
                            0
                        } else {
                            -EFAULT
                        }
                    }
                    TIOCSWINSZ => {
                        let mut bytes = [0u8; 8];
                        if !user.copy_from_user(args[2], &mut bytes) {
                            return Outcome::Return(-EFAULT);
                        }
                        let size = crate::pty::WindowSize {
                            rows: u16::from_le_bytes(bytes[0..2].try_into().unwrap()),
                            columns: u16::from_le_bytes(bytes[2..4].try_into().unwrap()),
                            xpixel: u16::from_le_bytes(bytes[4..6].try_into().unwrap()),
                            ypixel: u16::from_le_bytes(bytes[6..8].try_into().unwrap()),
                        };
                        let changed = pty.window_size() != size;
                        pty.set_window_size(size);
                        if changed {
                            let pgid = pty.foreground_group();
                            if pgid != 0 {
                                let _ = crate::process::signal_process_group(pgid, 28);
                            }
                        }
                        0
                    }
                    TCGETS if !master => {
                        let settings = pty.termios();
                        let mut termios = alloc::vec![0u8; 36];
                        let flags = [
                            settings.iflag,
                            settings.oflag,
                            settings.cflag,
                            settings.lflag,
                        ];
                        for (index, flag) in flags.iter().enumerate() {
                            termios[index * 4..index * 4 + 4].copy_from_slice(&flag.to_le_bytes());
                        }
                        termios[17..36].copy_from_slice(&settings.cc[..19]);
                        termios.extend_from_slice(speeds);
                        if user.copy_to_user(args[2], &termios) {
                            0
                        } else {
                            -EFAULT
                        }
                    }
                    TCSETS | TCSETSW | TCSETSF if !master => {
                        // A background job may not reconfigure its own terminal.
                        if process.controlling_tty == Some(pty.id())
                            && let Err(error) = crate::process::check_pty_write_foreground(
                                process.pid,
                                pty.foreground_group(),
                                process.signals.blocked,
                                process.signals.ignored_mask(),
                                true,
                            )
                        {
                            return Outcome::Return(-error);
                        }
                        let mut bytes = [0u8; 36];
                        if !user.copy_from_user(args[2], &mut bytes) {
                            return Outcome::Return(-EFAULT);
                        }
                        if bytes[16] != 0 {
                            return Outcome::Return(-EINVAL);
                        }
                        let mut cc = [0u8; 32];
                        cc[..19].copy_from_slice(&bytes[17..36]);
                        let settings = crate::tty::Termios {
                            iflag: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
                            oflag: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
                            cflag: crate::tty::Termios::default_console().cflag,
                            lflag: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
                            cc,
                        };
                        pty.set_termios(settings, args[1] == TCSETSF).map_or_else(
                            |error| if error == EINVAL { -ENOSYS } else { -error },
                            |_| 0,
                        )
                    }
                    _ => -ENOTTY,
                }
            } else if !files::is_console(process, args[0]) {
                -ENOTTY
            } else {
                match args[1] {
                    TIOCGPGRP => {
                        let pgid = crate::tty::foreground_group() as i32;
                        if user.copy_to_user(args[2], &pgid.to_le_bytes()) {
                            0
                        } else {
                            -EFAULT
                        }
                    }
                    TIOCSPGRP => {
                        let mut raw = [0u8; 4];
                        if !user.copy_from_user(args[2], &mut raw) {
                            return Outcome::Return(-EFAULT);
                        }
                        let pgid = i32::from_le_bytes(raw);
                        if pgid <= 0 {
                            -EINVAL
                        } else {
                            crate::process::set_terminal_foreground_group(process.pid, pgid as u32)
                                .map_or_else(|error| -error, |_| 0)
                        }
                    }
                    TIOCGWINSZ => {
                        let size: [u16; 4] = [25, 80, 0, 0];
                        let bytes: Vec<u8> = size.iter().flat_map(|v| v.to_le_bytes()).collect();
                        if user.copy_to_user(args[2], &bytes) {
                            0
                        } else {
                            -EFAULT
                        }
                    }
                    TCGETS => {
                        let settings = crate::tty::get_termios();
                        let mut termios = alloc::vec![0u8; 36];
                        let flags = [
                            settings.iflag,
                            settings.oflag,
                            settings.cflag,
                            settings.lflag,
                        ];
                        for (index, flag) in flags.iter().enumerate() {
                            termios[index * 4..index * 4 + 4].copy_from_slice(&flag.to_le_bytes());
                        }
                        termios[17..36].copy_from_slice(&settings.cc[..19]);
                        termios.extend_from_slice(speeds);
                        if user.copy_to_user(args[2], &termios) {
                            0
                        } else {
                            -EFAULT
                        }
                    }
                    TCSETS | TCSETSW | TCSETSF => {
                        if let Err(error) = crate::process::check_pty_write_foreground(
                            process.pid,
                            crate::tty::foreground_group(),
                            process.signals.blocked,
                            process.signals.ignored_mask(),
                            true,
                        ) {
                            return Outcome::Return(-error);
                        }
                        let mut bytes = [0u8; 36];
                        if !user.copy_from_user(args[2], &mut bytes) {
                            return Outcome::Return(-EFAULT);
                        }
                        if bytes[16] != 0 {
                            return Outcome::Return(-EINVAL);
                        }
                        let mut cc = [0u8; 32];
                        cc[..19].copy_from_slice(&bytes[17..36]);
                        let settings = crate::tty::Termios {
                            iflag: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
                            oflag: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
                            cflag: crate::tty::Termios::default_console().cflag,
                            lflag: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
                            cc,
                        };
                        let applied = if args[1] == TCSETSF {
                            crate::tty::set_termios_flush(settings)
                        } else {
                            crate::tty::set_termios(settings)
                        };
                        if applied.is_err() { -ENOSYS } else { 0 }
                    }
                    _ => -ENOTTY,
                }
            }
        }
        Sys::Poll => files::poll_fds(process, user, args[0], args[1], Some(args[2] as i32 as i64)),
        Sys::Ppoll | Sys::PpollTime64 => {
            match read_timespec_ms(user, args[2], sys == Sys::PpollTime64) {
                Ok(timeout_ms) => files::poll_fds(process, user, args[0], args[1], timeout_ms),
                Err(error) => error,
            }
        }
        Sys::Select => match read_timeval_ms(user, args[4]) {
            Ok(timeout_ms) => files::select_fds(
                process,
                user,
                args[0],
                [args[1], args[2], args[3]],
                timeout_ms,
            ),
            Err(error) => error,
        },
        Sys::Pselect6 | Sys::Pselect6Time64 => {
            match read_timespec_ms(user, args[4], sys == Sys::Pselect6Time64) {
                Ok(timeout_ms) => files::select_fds(
                    process,
                    user,
                    args[0],
                    [args[1], args[2], args[3]],
                    timeout_ms,
                ),
                Err(error) => error,
            }
        }
        Sys::InotifyInit => files::inotify_init(process, 0),
        Sys::InotifyInit1 => files::inotify_init(process, args[0]),
        Sys::InotifyAddWatch => files::inotify_add_watch(process, user, args[0], args[1], args[2]),
        Sys::InotifyRmWatch => files::inotify_rm_watch(process, args[0], args[1]),
        Sys::Eventfd2 => {
            const EFD_SEMAPHORE: u64 = 1;
            const EFD_NONBLOCK: u64 = 0x800;
            const EFD_CLOEXEC: u64 = 0x8_0000;
            if args[1] & !(EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC) != 0 {
                -EINVAL
            } else {
                files::eventfd(
                    process,
                    args[0] as u32,
                    (args[1] as u32) & (EFD_NONBLOCK as u32 | EFD_CLOEXEC as u32),
                    args[1] & EFD_SEMAPHORE != 0,
                )
            }
        }
        Sys::EpollCreate1 => files::epoll_create1(process, args[0]),
        Sys::EpollCtl => files::epoll_ctl(process, user, args[0], args[1], args[2], args[3]),
        // The temporary mask of `epoll_pwait` is applied by the process layer.
        Sys::EpollWait | Sys::EpollPwait => files::epoll_wait(
            process,
            user,
            args[0],
            args[1],
            args[2],
            args[3] as i32 as i64,
        ),
        Sys::SchedYield => {
            crate::sched::yield_now();
            0
        }
        Sys::Futex => {
            const FUTEX_WAIT: u64 = 0;
            const FUTEX_WAKE: u64 = 1;
            const FUTEX_REQUEUE: u64 = 3;
            const FUTEX_CMP_REQUEUE: u64 = 4;
            const FUTEX_WAIT_BITSET: u64 = 9;
            const FUTEX_WAKE_BITSET: u64 = 10;
            const FUTEX_PRIVATE_FLAG: u64 = 128;
            const FUTEX_CLOCK_REALTIME: u64 = 256;
            const FUTEX_CMD_MASK: u64 = 0x7f;
            let (address, operation) = (args[0], args[1]);
            let command = operation & FUTEX_CMD_MASK;
            let flags = operation & !FUTEX_CMD_MASK;
            let private = flags & FUTEX_PRIVATE_FLAG != 0;
            let realtime = flags & FUTEX_CLOCK_REALTIME != 0;
            // A shared futex is keyed by the physical page, so waiters in
            // different address spaces that map the same file meet; a private
            // one is keyed by (tgid, address), which threads share.
            let channel = if private {
                Some(futex_channel(process.tgid, address))
            } else {
                user.physical_address(address).map(futex_shared_channel)
            };
            let read_word = |user: &mut dyn UserSpace| -> Result<u32, i64> {
                let mut raw = [0u8; 4];
                if user.copy_from_user(address, &mut raw) {
                    Ok(u32::from_le_bytes(raw))
                } else {
                    Err(-EFAULT)
                }
            };
            if address == 0
                || address & 3 != 0
                || flags & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME) != 0
                || (realtime && !matches!(command, FUTEX_WAIT | FUTEX_WAIT_BITSET))
            {
                -EINVAL
            } else if let Some(channel) = channel {
                match command {
                    FUTEX_WAKE => crate::sched::wake_limit(channel, args[2] as usize) as i64,
                    FUTEX_WAKE_BITSET => {
                        if args[5] == 0 {
                            -EINVAL
                        } else {
                            crate::sched::wake_limit_bits(channel, args[2] as usize, args[5]) as i64
                        }
                    }
                    FUTEX_WAIT | FUTEX_WAIT_BITSET => {
                        // `FUTEX_WAIT` accepts every bit; `*_BITSET` carries
                        // its matching set in the sixth argument.
                        let bits = if command == FUTEX_WAIT {
                            u64::MAX
                        } else {
                            args[5]
                        };
                        if bits == 0 {
                            return Outcome::Return(-EINVAL);
                        }
                        match read_word(user) {
                            Err(error) => error,
                            Ok(current) if current != args[2] as u32 => -EAGAIN,
                            Ok(_) => {
                                // `FUTEX_WAIT` takes a relative timeout;
                                // `FUTEX_WAIT_BITSET` an absolute deadline
                                // (monotonic unless CLOCK_REALTIME was asked).
                                let timeout = if command == FUTEX_WAIT {
                                    read_timespec_ms(user, args[3], false)
                                } else {
                                    futex_deadline_ms(user, args[3], realtime)
                                };
                                let timeout = match timeout {
                                    Ok(value) => value,
                                    Err(error) => return Outcome::Return(error),
                                };
                                let mut faulted = false;
                                let mut interrupted = false;
                                let woken = crate::sched::wait_until_timeout_bits(
                                    channel,
                                    bits,
                                    timeout.map(|ms| ms as u64),
                                    || {
                                        let mut raw = [0u8; 4];
                                        if !user.copy_from_user(address, &mut raw) {
                                            faulted = true;
                                            return true;
                                        }
                                        // The word changing is a normal wake; a
                                        // pending signal ends the wait with
                                        // EINTR unless the word changed too.
                                        if u32::from_le_bytes(raw) != args[2] as u32 {
                                            return true;
                                        }
                                        interrupted = user.signal_pending();
                                        interrupted
                                    },
                                );
                                if faulted {
                                    -EFAULT
                                } else if interrupted {
                                    -EINTR
                                } else if woken {
                                    0
                                } else {
                                    -ETIMEDOUT
                                }
                            }
                        }
                    }
                    FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
                        let target = args[4];
                        let target_channel = if private {
                            Some(futex_channel(process.tgid, target))
                        } else {
                            user.physical_address(target).map(futex_shared_channel)
                        };
                        // Both forms fault in `uaddr2`: a private key does not
                        // need the page, but Linux still rejects an unmapped
                        // target, so nobody is moved to a word that cannot be
                        // read later.
                        let mut probe = [0u8; 4];
                        let target_readable = target != 0
                            && target & 3 == 0
                            && user.copy_from_user(target, &mut probe);
                        if target == 0 || target & 3 != 0 {
                            -EINVAL
                        } else if !target_readable {
                            -EFAULT
                        } else if command == FUTEX_CMP_REQUEUE
                            && !matches!(read_word(user), Ok(current) if current == args[5] as u32)
                        {
                            match read_word(user) {
                                Err(error) => error,
                                Ok(_) => -EAGAIN,
                            }
                        } else if let Some(target_channel) = target_channel {
                            let (woken, _) = crate::sched::requeue(
                                channel,
                                target_channel,
                                args[2] as usize,
                                args[3] as usize,
                            );
                            woken as i64
                        } else {
                            -EFAULT
                        }
                    }
                    // Priority-inheritance and robust-list operations are not
                    // implemented; glibc only uses them for PI/robust mutexes.
                    _ => -ENOSYS,
                }
            } else {
                -EFAULT
            }
        }
        Sys::Getpid => process.tgid as i64,
        Sys::Gettid => process.pid as i64,
        Sys::Getuid
        | Sys::Geteuid
        | Sys::Getgid
        | Sys::Getegid
        | Sys::Setuid
        | Sys::Setgid
        | Sys::Setreuid
        | Sys::Setregid
        | Sys::Setresuid
        | Sys::Setresgid
        | Sys::Getresuid
        | Sys::Getresgid
        | Sys::Setfsuid
        | Sys::Setfsgid
        | Sys::Getgroups
        | Sys::Setgroups => {
            let result = crate::cred::syscall(&mut process.cred, user, sys, args, id_size);
            crate::process::set_cred(process.pid, &process.cred);
            result
        }
        Sys::Chown => files::fchownat(process, user, CWD, args[0], args[1], args[2], 0),
        // 0x100 is AT_SYMLINK_NOFOLLOW.
        Sys::Lchown => files::fchownat(process, user, CWD, args[0], args[1], args[2], 0x100),
        Sys::Fchown => files::fchown(process, args[0], args[1], args[2]),
        Sys::Fchownat => {
            files::fchownat(process, user, args[0], args[1], args[2], args[3], args[4])
        }
        Sys::Uname => uname(user, args[0]),
        Sys::Sysinfo => sysinfo(user, args[0]),
        Sys::SetTidAddress => {
            // The address is cleared and its futex woken when the process
            // exits (`process::finish`).
            process.clear_child_tid = args[0];
            process.pid as i64
        }
        Sys::RtSigaction => {
            const SIGKILL: u64 = 9;
            const SIGSTOP: u64 = 19;
            const SA_RESTORER: u64 = 0x0400_0000;
            const SA_RESTART: u64 = 0x1000_0000;
            const SA_NODEFER: u64 = 0x4000_0000;
            const SA_RESETHAND: u64 = 0x8000_0000;
            const SA_SIGINFO: u64 = 0x0000_0004;
            const SA_ONSTACK: u64 = 0x0800_0000;
            const SA_NOCLDSTOP: u64 = 0x0000_0001;
            const SA_INTERRUPT: u64 = 0x2000_0000; // the default behaviour
            const KNOWN_FLAGS: u64 = SA_RESTORER
                | SA_RESTART
                | SA_NODEFER
                | SA_RESETHAND
                | SA_SIGINFO
                | SA_ONSTACK
                | SA_NOCLDSTOP
                | SA_INTERRUPT;
            let signal = args[0];
            let size = args[3];
            let word = user.word();
            let action_size = 3 * word + 8;
            if !(1..=64).contains(&signal) || signal == SIGKILL || signal == SIGSTOP {
                -EINVAL
            } else if size != 8 {
                -EINVAL
            } else if args[1] == 0 && args[2] == 0 {
                0
            } else {
                let requested = if args[1] != 0 {
                    let mut raw = alloc::vec![0u8; action_size];
                    if !user.copy_from_user(args[1], &mut raw) {
                        return Outcome::Return(-EFAULT);
                    }
                    let read_word = |offset: usize| -> u64 {
                        if word == 8 {
                            u64::from_le_bytes(raw[offset..offset + 8].try_into().unwrap())
                        } else {
                            u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap()) as u64
                        }
                    };
                    let mask_offset = 3 * word;
                    let action = SignalAction {
                        handler: read_word(0),
                        flags: read_word(word),
                        restorer: read_word(2 * word),
                        mask: u64::from_le_bytes(
                            raw[mask_offset..mask_offset + 8].try_into().unwrap(),
                        ),
                    };
                    if action.flags & !KNOWN_FLAGS != 0 {
                        return Outcome::Return(-EINVAL);
                    }
                    if action.handler > 1
                        && (action.flags & SA_RESTORER == 0 || action.restorer == 0)
                    {
                        return Outcome::Return(-EINVAL);
                    }
                    Some(action)
                } else {
                    None
                };
                let previous = process.signals.actions.lock()[signal as usize - 1];
                if args[2] != 0 {
                    let mut raw = alloc::vec![0u8; action_size];
                    let write_word = |raw: &mut [u8], offset: usize, value: u64| {
                        if word == 8 {
                            raw[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
                        } else {
                            raw[offset..offset + 4].copy_from_slice(&(value as u32).to_le_bytes());
                        }
                    };
                    write_word(&mut raw, 0, previous.handler);
                    write_word(&mut raw, word, previous.flags);
                    write_word(&mut raw, 2 * word, previous.restorer);
                    raw[3 * word..3 * word + 8].copy_from_slice(&previous.mask.to_le_bytes());
                    if !user.copy_to_user(args[2], &raw) {
                        return Outcome::Return(-EFAULT);
                    }
                }
                if let Some(action) = requested {
                    process.signals.actions.lock()[signal as usize - 1] = action;
                }
                0
            }
        }
        Sys::RtSigprocmask => {
            const SIG_BLOCK: u64 = 0;
            const SIG_UNBLOCK: u64 = 1;
            const SIG_SETMASK: u64 = 2;
            const UNBLOCKABLE: u64 = (1 << (9 - 1)) | (1 << (19 - 1));
            if args[3] != 8 {
                -EINVAL
            } else if args[1] == 0 && args[2] == 0 {
                0
            } else {
                if args[1] != 0 && args[0] > SIG_SETMASK {
                    return Outcome::Return(-EINVAL);
                }
                let requested = if args[1] != 0 {
                    let mut raw = [0u8; 8];
                    if !user.copy_from_user(args[1], &mut raw) {
                        return Outcome::Return(-EFAULT);
                    }
                    Some(u64::from_le_bytes(raw) & !UNBLOCKABLE)
                } else {
                    None
                };
                if args[2] != 0
                    && !user.copy_to_user(args[2], &process.signals.blocked.to_le_bytes())
                {
                    return Outcome::Return(-EFAULT);
                }
                if let Some(mask) = requested {
                    process.signals.blocked = match args[0] {
                        SIG_BLOCK => process.signals.blocked | mask,
                        SIG_UNBLOCK => process.signals.blocked & !mask,
                        SIG_SETMASK => mask,
                        _ => return Outcome::Return(-EINVAL),
                    } & !UNBLOCKABLE;
                }
                0
            }
        }
        Sys::Sigaltstack => {
            const SS_ONSTACK: u32 = 1;
            const SS_DISABLE: u32 = 2;
            const MINSIGSTKSZ: u64 = 2048;
            let word = user.word();
            let size = 3 * word;
            let read_word = |raw: &[u8], offset: usize| -> u64 {
                if word == 8 {
                    u64::from_le_bytes(raw[offset..offset + 8].try_into().unwrap())
                } else {
                    u32::from_le_bytes(raw[offset..offset + 4].try_into().unwrap()) as u64
                }
            };
            let previous = process.signals.alt_stack;
            if args[1] != 0 {
                let mut raw = alloc::vec![0u8; size];
                let mut flags = if previous.is_some() { 0u32 } else { SS_DISABLE };
                if process.signals.alt_stack_depth > 0 {
                    flags |= SS_ONSTACK;
                }
                let sp = previous.map_or(0, |alt| alt.sp);
                if word == 8 {
                    raw[0..8].copy_from_slice(&sp.to_le_bytes());
                } else {
                    raw[0..4].copy_from_slice(&(sp as u32).to_le_bytes());
                }
                raw[word..word + 4].copy_from_slice(&flags.to_le_bytes());
                let length = previous.map_or(0, |alt| alt.size);
                if word == 8 {
                    raw[2 * word..2 * word + 8].copy_from_slice(&length.to_le_bytes());
                } else {
                    raw[2 * word..2 * word + 4].copy_from_slice(&(length as u32).to_le_bytes());
                }
                if !user.copy_to_user(args[1], &raw) {
                    return Outcome::Return(-EFAULT);
                }
            }
            if args[0] != 0 {
                if process.signals.alt_stack_depth > 0 {
                    return Outcome::Return(-EPERM);
                }
                let mut raw = alloc::vec![0u8; size];
                if !user.copy_from_user(args[0], &mut raw) {
                    return Outcome::Return(-EFAULT);
                }
                let sp = read_word(&raw, 0);
                let flags = u32::from_le_bytes(raw[word..word + 4].try_into().unwrap());
                let length = read_word(&raw, 2 * word);
                if flags & !SS_DISABLE != 0 {
                    return Outcome::Return(-EINVAL);
                }
                if flags & SS_DISABLE != 0 {
                    process.signals.alt_stack = None;
                } else if sp == 0 || length < MINSIGSTKSZ {
                    return Outcome::Return(-ENOMEM);
                } else {
                    process.signals.alt_stack = Some(AltStack { sp, size: length });
                }
            }
            0
        }
        Sys::ClockGetres | Sys::ClockGetres64 => {
            const CLOCK_MONOTONIC: u64 = 1;
            if args[0] != CLOCK_MONOTONIC && args[0] != 0 {
                -EINVAL
            } else if args[1] == 0 {
                0
            } else {
                let resolution = user.clock_resolution_ns().max(1);
                let mut bytes = Vec::new();
                if user.word() == 8 || sys == Sys::ClockGetres64 {
                    bytes.extend_from_slice(&0i64.to_le_bytes());
                    bytes.extend_from_slice(&(resolution as i64).to_le_bytes());
                } else {
                    if resolution > i32::MAX as u64 {
                        return Outcome::Return(-EINVAL);
                    }
                    bytes.extend_from_slice(&0i32.to_le_bytes());
                    bytes.extend_from_slice(&(resolution as i32).to_le_bytes());
                }
                if user.copy_to_user(args[1], &bytes) {
                    0
                } else {
                    -EFAULT
                }
            }
        }
        Sys::ClockGettime | Sys::ClockGettime64 => {
            // CLOCK_MONOTONIC is the boot clock. CLOCK_REALTIME exists only
            // once the hardware RTC was read at boot (crate::rtc); without it
            // the kernel refuses rather than report uptime as epoch time.
            const CLOCK_REALTIME: u64 = 0;
            const CLOCK_MONOTONIC: u64 = 1;
            // Coarse and alarm variants alias their base clock; the CPU-time
            // clocks report the calling thread's accounted time.
            const CLOCK_REALTIME_COARSE: u64 = 5;
            const CLOCK_REALTIME_ALARM: u64 = 9;
            const CLOCK_TAI: u64 = 11;
            const CLOCK_MONOTONIC_RAW: u64 = 4;
            const CLOCK_MONOTONIC_COARSE: u64 = 6;
            const CLOCK_BOOTTIME: u64 = 7;
            const CLOCK_BOOTTIME_ALARM: u64 = 8;
            let uptime = user.uptime_ns();
            let now = match args[0] {
                CLOCK_REALTIME | CLOCK_REALTIME_COARSE | CLOCK_REALTIME_ALARM | CLOCK_TAI => {
                    crate::rtc::now_ns(uptime)
                }
                CLOCK_MONOTONIC
                | CLOCK_MONOTONIC_RAW
                | CLOCK_MONOTONIC_COARSE
                | CLOCK_BOOTTIME
                | CLOCK_BOOTTIME_ALARM => Some(uptime),
                2 | 3 => crate::sched::try_current_thread_cpu_ns(),
                _ => None,
            };
            if let Some(now) = now {
                let (seconds, nanoseconds) = (now / 1_000_000_000, now % 1_000_000_000);
                let mut bytes = Vec::new();
                if user.word() == 8 || sys == Sys::ClockGettime64 {
                    bytes.extend_from_slice(&seconds.to_le_bytes());
                    bytes.extend_from_slice(&nanoseconds.to_le_bytes());
                } else {
                    bytes.extend_from_slice(&(seconds as u32).to_le_bytes());
                    bytes.extend_from_slice(&(nanoseconds as u32).to_le_bytes());
                }
                if user.copy_to_user(args[1], &bytes) {
                    0
                } else {
                    -EFAULT
                }
            } else {
                -EINVAL
            }
        }
        Sys::Gettimeofday => {
            let Some(now) = crate::rtc::now_ns(user.uptime_ns()) else {
                return Outcome::Return(-EINVAL);
            };
            if args[0] != 0 {
                let seconds = now / 1_000_000_000;
                let microseconds = (now % 1_000_000_000) / 1_000;
                let mut bytes = Vec::new();
                if user.word() == 8 {
                    bytes.extend_from_slice(&(seconds as i64).to_le_bytes());
                    bytes.extend_from_slice(&(microseconds as i64).to_le_bytes());
                } else {
                    if seconds > i32::MAX as u64 {
                        return Outcome::Return(-EINVAL);
                    }
                    bytes.extend_from_slice(&(seconds as i32).to_le_bytes());
                    bytes.extend_from_slice(&(microseconds as i32).to_le_bytes());
                }
                if !user.copy_to_user(args[0], &bytes) {
                    return Outcome::Return(-EFAULT);
                }
            }
            if args[1] != 0 && !user.copy_to_user(args[1], &[0u8; 8]) {
                return Outcome::Return(-EFAULT);
            }
            0
        }
        Sys::Time => {
            let Some(now) = crate::rtc::now_ns(user.uptime_ns()) else {
                return Outcome::Return(-EINVAL);
            };
            let seconds = (now / 1_000_000_000) as i64;
            let word = user.word();
            if args[0] != 0 && !user.copy_to_user(args[0], &seconds.to_le_bytes()[..word]) {
                return Outcome::Return(-EFAULT);
            }
            seconds
        }
        Sys::Nanosleep => {
            let requested = match read_timespec_ms(user, args[0], false) {
                Ok(Some(ms)) => ms,
                Ok(None) => return Outcome::Return(-EFAULT),
                Err(error) => return Outcome::Return(error),
            };
            let deadline = user
                .uptime_ns()
                .saturating_add((requested as u64).saturating_mul(1_000_000));
            sleep_until(user, deadline, (args[1], false))
        }
        Sys::ClockNanosleep | Sys::ClockNanosleep64 => {
            const TIMER_ABSTIME: u64 = 1;
            let clock = args[0];
            if clock != 0 && clock != 1 && clock != 7 {
                return Outcome::Return(-EINVAL);
            }
            if args[1] & !TIMER_ABSTIME != 0 {
                return Outcome::Return(-EINVAL);
            }
            let requested = match files::read_timespec_ns(
                user,
                args[2],
                matches!(sys, Sys::ClockNanosleep64),
            ) {
                Ok(ns) => ns,
                Err(error) => return Outcome::Return(error),
            };
            let uptime = user.uptime_ns();
            let now = if clock == 0 {
                crate::rtc::now_ns(uptime)
            } else {
                Some(uptime)
            };
            let Some(now) = now else {
                return Outcome::Return(-EINVAL);
            };
            let absolute = args[1] & TIMER_ABSTIME != 0;
            let wait = (requested as u64).saturating_sub(if absolute { now } else { 0 });
            // An absolute sleep reports no remaining time.
            let remaining = if absolute { 0 } else { args[3] };
            sleep_until(
                user,
                uptime.saturating_add(wait),
                (remaining, sys == Sys::ClockNanosleep64),
            )
        }
        Sys::TimerfdCreate => files::timerfd_create(process, args[0], args[1]),
        Sys::TimerfdSettime | Sys::TimerfdSettime64 => files::timerfd_settime(
            process,
            user,
            args[0],
            args[1],
            args[2],
            args[3],
            matches!(sys, Sys::TimerfdSettime64),
        ),
        Sys::TimerfdGettime | Sys::TimerfdGettime64 => files::timerfd_gettime(
            process,
            user,
            args[0],
            args[1],
            matches!(sys, Sys::TimerfdGettime64),
        ),
        Sys::Getrandom => {
            const GRND_NONBLOCK: u64 = 0x01;
            const GRND_RANDOM: u64 = 0x02;
            const GRND_INSECURE: u64 = 0x04;
            const KNOWN_FLAGS: u64 = GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE;
            if args[2] & !KNOWN_FLAGS != 0 {
                -EINVAL
            } else if args[2] & GRND_INSECURE == 0 {
                // Secure bytes only from the seeded ChaCha20 generator
                // (virtio-rng entropy). Without a seed, never pass the
                // xorshift64* source off as secure: applications must opt in.
                let length = (args[1] as usize).min(256);
                let mut bytes = alloc::vec![0u8; length];
                if !crate::entropy::fill(&mut bytes) {
                    -ENOSYS
                } else if user.copy_to_user(args[0], &bytes) {
                    length as i64
                } else {
                    -EFAULT
                }
            } else if args[2] & GRND_RANDOM != 0 {
                -EINVAL
            } else {
                let length = (args[1] as usize).min(256);
                let mut bytes = Vec::with_capacity(length);
                while bytes.len() < length {
                    bytes.extend_from_slice(&user.random().to_le_bytes());
                }
                bytes.truncate(length);
                if user.copy_to_user(args[0], &bytes) {
                    length as i64
                } else {
                    -EFAULT
                }
            }
        }
        Sys::Prctl => {
            const PR_SET_PDEATHSIG: u64 = 1;
            const PR_GET_PDEATHSIG: u64 = 2;
            const PR_GET_DUMPABLE: u64 = 3;
            const PR_SET_DUMPABLE: u64 = 4;
            const PR_SET_NAME: u64 = 15;
            const PR_GET_NAME: u64 = 16;
            const PR_SET_SECCOMP: u64 = 22;
            const PR_SET_CHILD_SUBREAPER: u64 = 36;
            const PR_SET_NO_NEW_PRIVS: u64 = 38;
            const PR_GET_NO_NEW_PRIVS: u64 = 39;
            const PR_SET_THP_DISABLE: u64 = 41;
            const PR_SET_VMA: u64 = 0x5356_4d41;
            match args[0] {
                PR_SET_NAME => {
                    // Thread names are cosmetic: accept and ignore them.
                    let mut name = [0u8; 16];
                    if user.copy_from_user(args[1], &mut name) {
                        0
                    } else {
                        -EFAULT
                    }
                }
                PR_GET_NAME => {
                    if user.copy_to_user(args[1], &[0u8; 16]) {
                        0
                    } else {
                        -EFAULT
                    }
                }
                PR_GET_PDEATHSIG => {
                    // No parent-death signal is modelled yet; report "none".
                    if user.copy_to_user(args[1], &[0u8; 4]) {
                        0
                    } else {
                        -EFAULT
                    }
                }
                PR_SET_PDEATHSIG
                | PR_SET_DUMPABLE
                | PR_SET_CHILD_SUBREAPER
                | PR_SET_THP_DISABLE
                | PR_SET_VMA => 0,
                PR_SET_NO_NEW_PRIVS => {
                    if args[1] != 1 || args[2..5] != [0; 3] {
                        -EINVAL
                    } else {
                        alloc::sync::Arc::make_mut(&mut process.cred).no_new_privs = true;
                        0
                    }
                }
                PR_GET_NO_NEW_PRIVS => process.cred.no_new_privs.into(),
                PR_GET_DUMPABLE => 1,
                PR_SET_SECCOMP => -EINVAL,
                _ => -EINVAL,
            }
        }
        Sys::SchedSetaffinity => {
            let (pid, length, mask) = (args[0], args[1], args[2]);
            let mut raw = [0u8; 8];
            if length < 8 {
                -EINVAL
            } else if pid != 0 && pid != process.pid as u64 {
                -EPERM
            } else if !user.copy_from_user(mask, &mut raw) {
                -EFAULT
            } else if raw[0] & 1 == 0 {
                -EINVAL
            } else {
                0
            }
        }
        Sys::SchedGetaffinity => {
            if args[1] < 8 {
                -EINVAL
            } else {
                let mut raw = [0u8; 8];
                raw[0] = 1; // Only the boot processor runs programs.
                if user.copy_to_user(args[2], &raw) {
                    8
                } else {
                    -EFAULT
                }
            }
        }
        Sys::SchedGetparam => {
            if args[1] == 0 {
                -EFAULT
            } else if user.copy_to_user(args[1], &[0u8; 4]) {
                0
            } else {
                -EFAULT
            }
        }
        // Every thread runs SCHED_OTHER with priority 0.
        Sys::SchedGetscheduler => 0,
        Sys::Capget => {
            // struct __user_cap_header_struct { u32 version; i32 pid; }
            // Linux answers with the capability data of the requested thread.
            let mut header = [0u8; 8];
            if !user.copy_from_user(args[0], &mut header) {
                -EFAULT
            } else {
                let version = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
                if version != 0x2008_0522 && version != 0x1998_0330 {
                    -EINVAL
                } else if args[1] != 0 && !user.copy_to_user(args[1], &[0u8; 24]) {
                    -EFAULT
                } else {
                    0
                }
            }
        }
        // Robust-futex list registration is not implemented (H9/futex).
        Sys::SetRobustList => -ENOSYS,
        // glibc falls back cleanly when restartable sequences are missing.
        Sys::Rseq => -ENOSYS,
        Sys::Prlimit64 => {
            // Only the initial stack limit is currently modelled. Do not claim
            // that untracked resources have unlimited limits or that a new
            // limit was applied.
            const RLIMIT_STACK: u64 = 3;
            const RLIM_NLIMITS: u64 = 16;
            const RLIM_INFINITY: u64 = u64::MAX;
            let (pid, resource, new, old) = (args[0], args[1], args[2], args[3]);
            if resource >= RLIM_NLIMITS {
                -EINVAL
            } else if pid != 0 && pid != process.pid as u64 {
                -ENOSYS
            } else if resource != RLIMIT_STACK || new != 0 {
                -ENOSYS
            } else if old == 0 {
                0
            } else {
                let mut bytes = Vec::new();
                bytes.extend_from_slice(&user.stack_size().to_le_bytes());
                bytes.extend_from_slice(&RLIM_INFINITY.to_le_bytes());
                if user.copy_to_user(old, &bytes) {
                    0
                } else {
                    -EFAULT
                }
            }
        }
        Sys::Ugetrlimit => {
            // Only the initial stack limit is modelled, as in `prlimit64`.
            const RLIMIT_STACK: u64 = 3;
            let mut limits = [0xffu8; 8]; // hard limit: RLIM_INFINITY
            limits[..4].copy_from_slice(&(user.stack_size() as u32).to_le_bytes());
            if args[0] != RLIMIT_STACK {
                -ENOSYS
            } else if user.copy_to_user(args[1], &limits) {
                0
            } else {
                -EFAULT
            }
        }
        Sys::Fstat => files::fstat(process, user, args[0], args[1]),
        Sys::Fstatat => files::fstatat(process, user, args[0], args[1], args[2], args[3]),
        Sys::Statx => files::statx(
            process, user, args[0], args[1], args[2], args[3], args[4],
        ),
        Sys::Fork
        | Sys::Vfork
        | Sys::Clone
        | Sys::Execve
        | Sys::Wait4
        | Sys::Waitid
        | Sys::Waitpid
        | Sys::Getrusage
        | Sys::Getppid
        | Sys::Getpgrp
        | Sys::Getpgid
        | Sys::Id16(_) // widened on entry
        | Sys::Setpgid
        | Sys::Getsid
        | Sys::Setsid
        | Sys::Kill
        | Sys::Tkill
        | Sys::Tgkill
        | Sys::RtSigreturn
        | Sys::Arch(_)
        | Sys::RtSigsuspend
        | Sys::Unknown(_) => -ENOSYS,
    };
    Outcome::Return(result)
}

#[cfg(test)]
mod tests;

/// `mount(source, target, type, flags, data)`; the flags and data say nothing
/// that this disk can do otherwise.
fn mount(user: &mut dyn UserSpace, args: [u64; 6]) -> i64 {
    let mut text = |address: u64| match address {
        0 => Ok(String::new()),
        address => files::read_path(user, address),
    };
    let done = (|| crate::mounts::mount(&text(args[0])?, &text(args[1])?, &text(args[2])?))();
    done.map_or_else(|error| -error, |()| 0)
}
