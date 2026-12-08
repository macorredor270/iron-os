//! Linux system-call ABI, architecture independent.
//!
//! Each architecture maps its own syscall numbers to [`Sys`] (x86-64,
//! AArch64 and i386 all number them differently) and implements
//! [`UserSpace`] for the current process. The semantics live here once.
//! Errors are returned as negative errno values, exactly like Linux.

extern crate alloc;

use alloc::string::String;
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
    Pipe,
    Pipe2,
    Getpid,
    Gettid,
    Getuid,
    Geteuid,
    Getgid,
    Getegid,
    Uname,
    SetTidAddress,
    Futex,
    Eventfd2,
    EpollCreate1,
    EpollCtl,
    EpollWait,
    EpollPwait,
    RtSigaction,
    RtSigprocmask,
    Sigaltstack,
    ClockGettime,
    ClockGetres,
    Gettimeofday,
    /// i386 `clock_getres_time64`: 64-bit `timespec` on a 32-bit ABI.
    ClockGetres64,
    /// i386 `clock_gettime64`: 64-bit `timespec` on a 32-bit ABI.
    ClockGettime64,
    Getrandom,
    SetRobustList,
    Rseq,
    Readlinkat,
    Prlimit64,
    Fstat,
    /// `newfstatat` / `fstatat64`: only `AT_EMPTY_PATH` on a descriptor.
    Fstatat,
    // Files (H6). `*at` forms take a directory descriptor first; the old
    // forms are the same call relative to the working directory.
    Open,
    Openat,
    Creat,
    Readv,
    Pread64,
    Pwrite64,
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
    Fsync,
    Utimensat,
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
    Waitpid,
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
    // Sockets (H10).
    Socket,
    Connect,
    Sendto,
    Recvfrom,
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
    fn unmap(&mut self, address: u64, length: u64);
    fn protect(&mut self, address: u64, length: u64, writable: bool, executable: bool) -> bool;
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
    /// Pointer size of the user ABI (8 or 4).
    fn word(&self) -> usize;
    /// Lowest address that user mappings may use and the exclusive limit.
    fn user_range(&self) -> (u64, u64);
    /// Layout of `struct stat` for this ABI.
    fn stat_layout(&self) -> StatLayout;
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

/// Fills a `struct stat` describing a character device (the console).
pub(crate) fn console_stat(layout: StatLayout) -> Vec<u8> {
    const S_IFCHR: u32 = 0o020_000;
    let mode = S_IFCHR | 0o620;
    let rdev: u64 = (136 << 8) | 0; // /dev/pts/0
    let mut out = Vec::new();
    let mut put = |bytes: &[u8]| out.extend_from_slice(bytes);
    match layout {
        StatLayout::X86_64 => {
            put(&0x16u64.to_le_bytes()); // st_dev
            put(&3u64.to_le_bytes()); // st_ino
            put(&1u64.to_le_bytes()); // st_nlink
            put(&mode.to_le_bytes());
            put(&0u32.to_le_bytes()); // uid
            put(&0u32.to_le_bytes()); // gid
            put(&0u32.to_le_bytes()); // pad
            put(&rdev.to_le_bytes());
            put(&0u64.to_le_bytes()); // size
            put(&1024u64.to_le_bytes()); // blksize
            put(&0u64.to_le_bytes()); // blocks
            put(&[0u8; 48]); // atime, mtime, ctime
            put(&[0u8; 24]);
        }
        StatLayout::Generic64 => {
            put(&0x16u64.to_le_bytes());
            put(&3u64.to_le_bytes());
            put(&mode.to_le_bytes());
            put(&1u32.to_le_bytes()); // nlink
            put(&0u32.to_le_bytes());
            put(&0u32.to_le_bytes());
            put(&rdev.to_le_bytes());
            put(&0u64.to_le_bytes()); // pad
            put(&0u64.to_le_bytes()); // size
            put(&1024u32.to_le_bytes()); // blksize
            put(&0u32.to_le_bytes());
            put(&0u64.to_le_bytes()); // blocks
            put(&[0u8; 48]);
            put(&[0u8; 8]);
        }
        StatLayout::I386Stat64 => {
            put(&0x16u64.to_le_bytes()); // st_dev
            put(&[0u8; 4]); // pad
            put(&3u32.to_le_bytes()); // __st_ino
            put(&mode.to_le_bytes());
            put(&1u32.to_le_bytes()); // nlink
            put(&0u32.to_le_bytes());
            put(&0u32.to_le_bytes());
            put(&rdev.to_le_bytes());
            put(&[0u8; 4]); // pad
            put(&0u64.to_le_bytes()); // size
            put(&1024u32.to_le_bytes()); // blksize
            put(&0u64.to_le_bytes()); // blocks
            put(&[0u8; 24]); // times
            put(&3u64.to_le_bytes()); // st_ino (64-bit)
        }
    }
    out
}

/// Linux signal disposition as passed to `rt_sigaction` (one 64-bit mask).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SignalAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

/// Signal state inherited by `fork`; pending signals live in the process table
/// so another process can queue one without borrowing the target context.
#[derive(Clone, Debug)]
pub struct SignalState {
    pub actions: [SignalAction; 64],
    pub blocked: u64,
}

impl Default for SignalState {
    fn default() -> Self {
        Self {
            actions: [SignalAction::default(); 64],
            blocked: 0,
        }
    }
}

impl SignalState {
    pub fn ignored_mask(&self) -> u64 {
        let mut ignored = 0u64;
        for (index, action) in self.actions.iter().enumerate() {
            if action.handler == 1
                || (action.handler == 0 && matches!(index + 1, 17 | 18 | 23 | 28 | 29))
            {
                ignored |= 1u64 << index;
            }
        }
        ignored
    }

    pub fn reset_caught_on_exec(&mut self) {
        for action in &mut self.actions {
            if action.handler > 1 {
                *action = SignalAction::default();
            }
        }
    }
}

/// Per-process state the generic syscalls need.
#[derive(Debug, Default)]
pub struct Process {
    pub pid: u32,
    pub brk_start: u64,
    pub brk_end: u64,
    /// Next address handed out by `mmap(NULL, ...)`, growing down.
    pub mmap_top: u64,
    pub exit_code: Option<i32>,
    /// Open descriptors.
    pub files: Files,
    /// Working directory (0 means the root).
    pub cwd: crate::vfs::Ino,
    pub umask: u32,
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
}

impl Process {
    /// A process with the console on descriptors 0-2, in `/`, umask 022.
    pub fn new(pid: u32, executable: &str) -> Self {
        Process {
            pid,
            files: Files::standard(),
            cwd: crate::vfs::ROOT,
            umask: 0o022,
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

pub(crate) fn futex_channel(pid: u32, address: u64) -> usize {
    // Mix the process ID into the virtual address: private futexes in separate
    // address spaces must never wake one another.
    let mixed = (address as u32) ^ pid.rotate_left(13).wrapping_mul(0x9e37_79b9);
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
    if address % PAGE != 0 {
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
        // These are advisory hints only; ignoring them is valid.
        0..=3 => 0, // MADV_NORMAL, RANDOM, SEQUENTIAL, WILLNEED
        // Known residency/content-changing advice is not implemented.
        4..=24 => -ENOSYS,
        _ => -EINVAL,
    }
}

fn mmap(process: &mut Process, user: &mut dyn UserSpace, args: [u64; 6], page_offset: bool) -> i64 {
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
        raw_offset.checked_mul(PAGE).unwrap_or(u64::MAX)
    } else {
        raw_offset
    };
    if protection & !PROT_MASK != 0 {
        return -EINVAL;
    }
    if protection & (PROT_WRITE | PROT_EXEC) == (PROT_WRITE | PROT_EXEC) {
        return -EPERM;
    }
    if protection == 0 || protection & PROT_READ == 0 {
        return -ENOSYS;
    }
    if flags & MAP_SHARED != 0 && flags & MAP_PRIVATE != 0 {
        return -EINVAL;
    }
    if flags & MAP_SHARED != 0 {
        return -ENOSYS;
    }
    if flags & MAP_PRIVATE == 0 {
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
    let anonymous = flags & MAP_ANONYMOUS != 0;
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
    let old_mmap_top = process.mmap_top;
    let target = if flags & MAP_FIXED != 0 {
        if address % PAGE != 0
            || address < low
            || address.checked_add(length).is_none_or(|e| e > high)
        {
            return -EINVAL;
        }
        user.unmap(address, length);
        address
    } else {
        let Some(heap_guard_end) = process.brk_end.checked_add(PAGE) else {
            return -ENOMEM;
        };
        let Some(start) = process
            .mmap_top
            .checked_sub(length)
            .filter(|&s| s >= heap_guard_end)
        else {
            return -ENOMEM;
        };
        process.mmap_top = start;
        start
    };

    // Populate privately writable pages first so file bytes can be copied;
    // then apply the requested W^X protection to the complete mapping.
    if !user.map_anonymous(target, length, true, false) {
        if flags & MAP_FIXED == 0 {
            process.mmap_top = old_mmap_top;
        }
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
                if flags & MAP_FIXED == 0 {
                    process.mmap_top = old_mmap_top;
                }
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
        protection & PROT_WRITE != 0,
        protection & PROT_EXEC != 0,
    ) {
        user.unmap(target, length);
        if flags & MAP_FIXED == 0 {
            process.mmap_top = old_mmap_top;
        }
        return -ENOMEM;
    }
    target as i64
}

fn brk(process: &mut Process, user: &mut dyn UserSpace, requested: u64) -> i64 {
    if requested == 0 || requested < process.brk_start {
        return process.brk_end as i64;
    }
    let (Some(old_top), Some(new_top)) = (page_round(process.brk_end), page_round(requested))
    else {
        return process.brk_end as i64;
    };
    if new_top > old_top {
        if new_top >= process.mmap_top
            || !user.map_anonymous(old_top, new_top - old_top, true, false)
        {
            return process.brk_end as i64;
        }
    } else if new_top < old_top {
        user.unmap(new_top, old_top - new_top);
    }
    process.brk_end = requested;
    requested as i64
}

/// Executes one generic system call.
pub fn dispatch(
    process: &mut Process,
    user: &mut dyn UserSpace,
    sys: Sys,
    args: [u64; 6],
) -> Outcome {
    // H7.6: a program with a declared policy is refused before any generic
    // handler touches user memory or the file tree.
    if let Some(error) = process.sandbox.check(process, user, sys, args) {
        return Outcome::Return(error);
    }
    let result = match sys {
        Sys::Read => files::read(process, user, args[0], args[1], args[2], None),
        Sys::Write => files::write(process, user, args[0], args[1], args[2], None),
        Sys::Readv => files::vectored(process, user, args[0], args[1], args[2], false),
        Sys::Writev => files::vectored(process, user, args[0], args[1], args[2], true),
        Sys::Pread64 | Sys::Pwrite64 => {
            // i386 passes the 64-bit offset in two registers.
            let offset = if user.word() == 4 {
                args[3] | (args[4] << 32)
            } else {
                args[3]
            };
            if (offset as i64) < 0 {
                -EINVAL
            } else if sys == Sys::Pread64 {
                files::read(process, user, args[0], args[1], args[2], Some(offset))
            } else {
                files::write(process, user, args[0], args[1], args[2], Some(offset))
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
        Sys::Fcntl => files::fcntl(process, args[0], args[1], args[2]),
        Sys::Truncate => files::truncate(process, user, args[0], args[1]),
        Sys::Ftruncate => files::ftruncate(process, args[0], args[1]),
        Sys::Truncate64 => files::truncate(process, user, args[0], args[1] | (args[2] << 32)),
        Sys::Ftruncate64 => files::ftruncate(process, args[0], args[1] | (args[2] << 32)),
        Sys::Access => files::faccessat(process, user, CWD, args[0]),
        Sys::Faccessat => files::faccessat(process, user, args[0], args[1]),
        Sys::Chmod => files::fchmodat(process, user, CWD, args[0], args[1]),
        Sys::Fchmod => files::fchmod(process, args[0], args[1]),
        Sys::Fchmodat => files::fchmodat(process, user, args[0], args[1], args[2]),
        Sys::Umask => {
            let old = process.umask;
            process.umask = args[0] as u32 & 0o777;
            old as i64
        }
        // Everything lives in memory: nothing to flush.
        Sys::Fsync => 0,
        Sys::Utimensat => files::utimensat(process, user, args[0], args[1], args[3]),
        Sys::Exit | Sys::ExitGroup => {
            let code = args[0] as i32 & 0xff;
            process.exit_code = Some(code);
            return Outcome::Exit(code);
        }
        Sys::Brk => brk(process, user, args[0]),
        Sys::Mmap => mmap(process, user, args, false),
        Sys::Mmap2 => mmap(process, user, args, true),
        Sys::Munmap => {
            let (low, high) = user.user_range();
            if args[0] % PAGE != 0 || args[1] == 0 {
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
        Sys::Connect => files::connect(process, user, args[0], args[1], args[2]),
        Sys::Sendto => files::sendto(process, user, args[0], args[1], args[2], args[4], args[5]),
        Sys::Recvfrom => {
            files::recvfrom(process, user, args[0], args[1], args[2], args[4], args[5])
        }
        Sys::Shutdown => files::shutdown(process, args[0], args[1]),
        Sys::Getsockname => files::socket_name(process, user, args[0], args[1], args[2], false),
        Sys::Getpeername => files::socket_name(process, user, args[0], args[1], args[2], true),
        Sys::Setsockopt => files::setsockopt(process, args[0]),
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
            } else if args[0] % PAGE != 0 {
                -EINVAL
            } else if args[2] & (PROT_WRITE | PROT_EXEC) == (PROT_WRITE | PROT_EXEC) {
                -EPERM // enforce W^X for user mappings
            } else if args[2] == 0 || args[2] & PROT_READ == 0 {
                -ENOSYS // cannot enforce PROT_NONE or write/execute-only
            } else {
                match page_round(args[1]) {
                    Some(length)
                        if args[0] >= low
                            && args[0].checked_add(length).is_some_and(|e| e <= high) =>
                    {
                        if user.protect(
                            args[0],
                            length,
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
            } else if !files::is_open(process, args[0]) {
                -EBADF
            } else if files::is_framebuffer(process, args[0]) {
                const FBIOGET_VSCREENINFO: u64 = 0x4600;
                const FBIOGET_FSCREENINFO: u64 = 0x4602;
                let Some(info) = crate::fb::info() else {
                    return Outcome::Return(-ENODEV);
                };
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
                                let _ = crate::vfs::with(|fs| {
                                    fs.create(
                                        crate::vfs::ROOT,
                                        &path,
                                        crate::vfs::Node::Device(crate::vfs::Device::PtySlave(
                                            pty.id(),
                                        )),
                                        0o620,
                                    )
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
                        if user.copy_to_user(args[2], &termios) {
                            0
                        } else {
                            -EFAULT
                        }
                    }
                    TCSETS | TCSETSW | TCSETSF if !master => {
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
                            cflag: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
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
                        if user.copy_to_user(args[2], &termios) {
                            0
                        } else {
                            -EFAULT
                        }
                    }
                    TCSETS | TCSETSW | TCSETSF => {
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
                            cflag: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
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
        Sys::EpollWait => files::epoll_wait(
            process,
            user,
            args[0],
            args[1],
            args[2],
            args[3] as i32 as i64,
        ),
        Sys::EpollPwait => {
            if args[4] != 0 {
                -ENOSYS // temporary signal-mask replacement is not implemented
            } else {
                files::epoll_wait(
                    process,
                    user,
                    args[0],
                    args[1],
                    args[2],
                    args[3] as i32 as i64,
                )
            }
        }
        Sys::Futex => {
            const FUTEX_WAIT: u64 = 0;
            const FUTEX_WAKE: u64 = 1;
            const FUTEX_PRIVATE_FLAG: u64 = 128;
            const FUTEX_CMD_MASK: u64 = 0x7f;
            let (address, operation, value, timeout_address) = (args[0], args[1], args[2], args[3]);
            if address == 0 || address & 3 != 0 {
                -EINVAL
            } else if operation & !(FUTEX_CMD_MASK | FUTEX_PRIVATE_FLAG) != 0
                || operation & FUTEX_PRIVATE_FLAG == 0
            {
                // Shared futexes require shared address-space mappings, which
                // are not implemented yet. Do not silently scope them private.
                -ENOSYS
            } else {
                let channel = futex_channel(process.pid, address);
                match operation & FUTEX_CMD_MASK {
                    FUTEX_WAKE => crate::sched::wake_limit(channel, args[2] as usize) as i64,
                    FUTEX_WAIT => {
                        let mut raw = [0u8; 4];
                        if !user.copy_from_user(address, &mut raw) {
                            -EFAULT
                        } else if u32::from_le_bytes(raw) != value as u32 {
                            -EAGAIN
                        } else {
                            let timeout = match read_timespec_ms(user, timeout_address, false) {
                                Ok(value) => value,
                                Err(error) => return Outcome::Return(error),
                            };
                            let timeout = timeout.map(|ms| ms as u64);
                            let mut faulted = false;
                            let awakened =
                                crate::sched::wait_until_timeout(channel, timeout, || {
                                    let mut current = [0u8; 4];
                                    if !user.copy_from_user(address, &mut current) {
                                        faulted = true;
                                        return true;
                                    }
                                    u32::from_le_bytes(current) != value as u32
                                });
                            if faulted {
                                -EFAULT
                            } else if awakened {
                                0
                            } else {
                                -ETIMEDOUT
                            }
                        }
                    }
                    _ => -ENOSYS,
                }
            }
        }
        Sys::Getpid | Sys::Gettid => process.pid as i64,
        Sys::Getuid | Sys::Geteuid | Sys::Getgid | Sys::Getegid => 0,
        Sys::Uname => uname(user, args[0]),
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
            const KNOWN_FLAGS: u64 =
                SA_RESTORER | SA_RESTART | SA_NODEFER | SA_RESETHAND | SA_SIGINFO | SA_ONSTACK;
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
                    // SA_SIGINFO needs the full siginfo/ucontext ABI, and
                    // SA_ONSTACK needs an alternate stack implementation.
                    if action.flags & (SA_SIGINFO | SA_ONSTACK) != 0 {
                        return Outcome::Return(-ENOSYS);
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
                let previous = process.signals.actions[signal as usize - 1];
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
                    process.signals.actions[signal as usize - 1] = action;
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
            if args[0] != 0 {
                -ENOSYS
            } else if args[1] != 0
                && !user.copy_to_user(args[1], &alloc::vec![0u8; 3 * user.word()])
            {
                -EFAULT
            } else {
                0 // no alternate signal stack is active
            }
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
            let uptime = user.uptime_ns();
            let now = match args[0] {
                CLOCK_MONOTONIC => Some(uptime),
                CLOCK_REALTIME => crate::rtc::now_ns(uptime),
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
        Sys::Nanosleep => {
            let requested = match read_timespec_ms(user, args[0], false) {
                Ok(Some(ms)) => ms,
                Ok(None) => return Outcome::Return(-EFAULT),
                Err(error) => return Outcome::Return(error),
            };
            if requested > 0 {
                crate::sched::sleep_ms(requested as u64);
            }
            0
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
            let deadline = if args[1] & TIMER_ABSTIME != 0 {
                requested as u64
            } else {
                now.saturating_add(requested as u64)
            };
            if deadline > now {
                crate::sched::sleep_ms((deadline - now).div_ceil(1_000_000).max(1));
            }
            0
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
                bytes.extend_from_slice(&(8u64 << 20).to_le_bytes());
                bytes.extend_from_slice(&RLIM_INFINITY.to_le_bytes());
                if user.copy_to_user(old, &bytes) {
                    0
                } else {
                    -EFAULT
                }
            }
        }
        Sys::Fstat => files::fstat(process, user, args[0], args[1]),
        Sys::Fstatat => files::fstatat(process, user, args[0], args[1], args[2], args[3]),
        Sys::Fork
        | Sys::Vfork
        | Sys::Clone
        | Sys::Execve
        | Sys::Wait4
        | Sys::Waitpid
        | Sys::Getppid
        | Sys::Getpgrp
        | Sys::Getpgid
        | Sys::Setpgid
        | Sys::Getsid
        | Sys::Setsid
        | Sys::Kill
        | Sys::Tkill
        | Sys::Tgkill
        | Sys::RtSigreturn
        | Sys::Arch(_)
        | Sys::Unknown(_) => -ENOSYS,
    };
    Outcome::Return(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    /// Fake user space: a sparse page map plus a captured console.
    #[derive(Default)]
    struct Fake {
        pages: BTreeMap<u64, [u8; 4096]>,
        console: Vec<u8>,
        word: usize,
    }

    impl Fake {
        fn new(word: usize) -> Self {
            Self {
                word,
                ..Default::default()
            }
        }
        fn poke(&mut self, address: u64, data: &[u8]) {
            assert!(self.copy_to_user(address, data));
        }
    }

    impl UserSpace for Fake {
        fn copy_from_user(&mut self, address: u64, buffer: &mut [u8]) -> bool {
            for (index, byte) in buffer.iter_mut().enumerate() {
                let at = address + index as u64;
                match self.pages.get(&(at & !4095)) {
                    Some(page) => *byte = page[(at & 4095) as usize],
                    None => return false,
                }
            }
            true
        }
        fn copy_to_user(&mut self, address: u64, data: &[u8]) -> bool {
            for (index, byte) in data.iter().enumerate() {
                let at = address + index as u64;
                match self.pages.get_mut(&(at & !4095)) {
                    Some(page) => page[(at & 4095) as usize] = *byte,
                    None => return false,
                }
            }
            true
        }
        fn map_anonymous(&mut self, address: u64, length: u64, _: bool, _: bool) -> bool {
            for page in (address..address + length).step_by(4096) {
                if self.pages.insert(page, [0; 4096]).is_some() {
                    return false;
                }
            }
            true
        }
        fn unmap(&mut self, address: u64, length: u64) {
            for page in (address..address + length).step_by(4096) {
                self.pages.remove(&page);
            }
        }
        fn protect(&mut self, address: u64, length: u64, _: bool, _: bool) -> bool {
            for page in (address..address + length).step_by(4096) {
                if !self.pages.contains_key(&page) {
                    return false;
                }
            }
            true
        }
        fn user_mapped(&self, address: u64) -> bool {
            self.pages.contains_key(&(address & !4095))
        }
        fn console_write(&mut self, bytes: &[u8]) {
            self.console.extend_from_slice(bytes);
        }
        fn console_read(&mut self, _: &Process, _: &mut [u8], _: bool) -> Result<usize, i64> {
            Ok(0)
        }
        fn uptime_ns(&self) -> u64 {
            1_500_000_000
        }
        fn random(&mut self) -> u64 {
            0x0123_4567_89ab_cdef
        }
        fn machine(&self) -> &'static str {
            "x86_64"
        }
        fn word(&self) -> usize {
            self.word
        }
        fn user_range(&self) -> (u64, u64) {
            (0x1000, 0x7fff_ffff_f000)
        }
        fn stat_layout(&self) -> StatLayout {
            if self.word == 8 {
                StatLayout::X86_64
            } else {
                StatLayout::I386Stat64
            }
        }
    }

    fn process() -> Process {
        Process {
            brk_start: 0x60_0000,
            brk_end: 0x60_0000,
            mmap_top: 0x7f00_0000_0000,
            ..Process::new(7, "/bin/test")
        }
    }

    fn call(p: &mut Process, user: &mut Fake, sys: Sys, args: [u64; 6]) -> i64 {
        match dispatch(p, user, sys, args) {
            Outcome::Return(value) => value,
            Outcome::Exit(_) => panic!("unexpected exit"),
        }
    }

    fn timespec_poke(user: &mut Fake, address: u64, seconds: i64, nanoseconds: i64) {
        let mut raw = [0u8; 16];
        raw[..8].copy_from_slice(&seconds.to_le_bytes());
        raw[8..16].copy_from_slice(&nanoseconds.to_le_bytes());
        user.poke(address, &raw);
    }

    fn itimerspec_poke(user: &mut Fake, address: u64, interval: (i64, i64), value: (i64, i64)) {
        timespec_poke(user, address, interval.0, interval.1);
        timespec_poke(user, address + 16, value.0, value.1);
    }

    fn itimerspec_read(user: &mut Fake, address: u64) -> ((i64, i64), (i64, i64)) {
        let mut raw = [0u8; 32];
        assert!(user.copy_from_user(address, &mut raw));
        let read = |offset: usize| {
            (
                i64::from_le_bytes(raw[offset..offset + 8].try_into().unwrap()),
                i64::from_le_bytes(raw[offset + 8..offset + 16].try_into().unwrap()),
            )
        };
        (read(0), read(16))
    }

    #[test]
    fn nanosleep_rejects_bad_requests_without_sleeping() {
        let mut user = Fake::new(8);
        let mut process = process();
        assert!(user.map_anonymous(0x1000, 4096, true, false));
        timespec_poke(&mut user, 0x1000, 0, 1_000_000_000);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Nanosleep,
                [0x1000, 0, 0, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(&mut process, &mut user, Sys::Nanosleep, [0, 0, 0, 0, 0, 0]),
            -EFAULT
        );

        timespec_poke(&mut user, 0x1000, 0, 10);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::ClockNanosleep,
                [8, 0, 0x1000, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::ClockNanosleep,
                [1, 2, 0x1000, 0, 0, 0]
            ),
            -EINVAL
        );
    }

    #[test]
    fn clock_nanosleep_accepts_deadlines_already_in_the_past() {
        let mut user = Fake::new(8);
        let mut process = process();
        assert!(user.map_anonymous(0x1000, 4096, true, false));
        // Uptime is 1.5 s: an absolute deadline of 1 s needs no sleep.
        timespec_poke(&mut user, 0x1000, 1, 0);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::ClockNanosleep,
                [1, 1, 0x1000, 0, 0, 0]
            ),
            0
        );
    }

    /// i386 `timerfd_settime64`/`timerfd_gettime64`: each `timespec` is 16
    /// bytes even though the ABI word is 4, so `it_value` starts at offset 16.
    #[test]
    fn timerfd_time64_on_a_32_bit_abi_uses_16_byte_timespecs() {
        let mut user = Fake::new(4);
        let mut process = process();
        assert!(user.map_anonymous(0x1000, 4096, true, false));
        assert!(user.map_anonymous(0x2000, 4096, true, false));
        let fd = call(
            &mut process,
            &mut user,
            Sys::TimerfdCreate,
            [1, 0, 0, 0, 0, 0],
        );
        assert!(fd >= 0);
        let fd = fd as u64;

        itimerspec_poke(&mut user, 0x1000, (0, 10_000_000), (0, 20_000_000));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::TimerfdSettime64,
                [fd, 0, 0x1000, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::TimerfdGettime64,
                [fd, 0x2000, 0, 0, 0, 0]
            ),
            0
        );
        let (interval, remaining) = itimerspec_read(&mut user, 0x2000);
        assert_eq!(interval, (0, 10_000_000));
        assert_eq!(remaining, (0, 20_000_000));
    }

    #[test]
    fn timerfd_reports_interval_and_remaining_time() {
        let mut user = Fake::new(8);
        let mut process = process();
        assert!(user.map_anonymous(0x1000, 4096, true, false));
        let fd = call(
            &mut process,
            &mut user,
            Sys::TimerfdCreate,
            [1, 0, 0, 0, 0, 0],
        );
        assert!(fd >= 0);
        let fd = fd as u64;

        itimerspec_poke(&mut user, 0x1000, (0, 10_000_000), (0, 20_000_000));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::TimerfdSettime,
                [fd, 0, 0x1000, 0, 0, 0]
            ),
            0
        );
        assert!(user.map_anonymous(0x2000, 4096, true, false));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::TimerfdGettime,
                [fd, 0x2000, 0, 0, 0, 0]
            ),
            0
        );
        let (interval, remaining) = itimerspec_read(&mut user, 0x2000);
        assert_eq!(interval, (0, 10_000_000));
        assert_eq!(remaining, (0, 20_000_000));

        // Disarm.
        itimerspec_poke(&mut user, 0x1000, (0, 10_000_000), (0, 0));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::TimerfdSettime,
                [fd, 0, 0x1000, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::TimerfdGettime,
                [fd, 0x2000, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(itimerspec_read(&mut user, 0x2000).1, (0, 0));
    }

    #[test]
    fn timerfd_read_reports_due_expirations() {
        let mut user = Fake::new(8);
        let mut process = process();
        assert!(user.map_anonymous(0x1000, 4096, true, false));
        // TFD_NONBLOCK so the disarmed read reports EAGAIN instead of sleeping.
        let fd = call(
            &mut process,
            &mut user,
            Sys::TimerfdCreate,
            [1, 2048, 0, 0, 0, 0],
        );
        assert!(fd >= 0);
        let fd = fd as u64;

        // Absolute MONOTONIC deadline of 1 s, already behind the 1.5 s uptime.
        itimerspec_poke(&mut user, 0x1000, (0, 0), (1, 0));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::TimerfdSettime,
                [fd, 1, 0x1000, 0, 0, 0]
            ),
            0
        );
        assert!(user.map_anonymous(0x2000, 4096, true, false));
        assert_eq!(
            call(&mut process, &mut user, Sys::Read, [fd, 0x2000, 8, 0, 0, 0]),
            8
        );
        let mut count = [0u8; 8];
        assert!(user.copy_from_user(0x2000, &mut count));
        assert_eq!(u64::from_le_bytes(count), 1);
        // The one-shot timer is disarmed after firing.
        assert_eq!(
            call(&mut process, &mut user, Sys::Read, [fd, 0x2000, 8, 0, 0, 0]),
            -EAGAIN
        );
    }

    #[test]
    fn eventfd_supports_counter_and_semaphore_modes() {
        let mut user = Fake::new(8);
        let mut process = process();
        user.map_anonymous(0x40_0000, 4096, true, false);
        let counter = call(
            &mut process,
            &mut user,
            Sys::Eventfd2,
            [5, 0x800, 0, 0, 0, 0],
        );
        assert!(counter >= 3);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [counter as u64, 0x40_0000, 8, 0, 0, 0]
            ),
            8
        );
        let mut bytes = [0u8; 8];
        assert!(user.copy_from_user(0x40_0000, &mut bytes));
        assert_eq!(u64::from_le_bytes(bytes), 5);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [counter as u64, 0x40_0000, 8, 0, 0, 0]
            ),
            -EAGAIN
        );
        user.poke(0x40_0000, &9u64.to_le_bytes());
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Write,
                [counter as u64, 0x40_0000, 8, 0, 0, 0]
            ),
            8
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [counter as u64, 0x40_0000, 8, 0, 0, 0]
            ),
            8
        );
        assert!(user.copy_from_user(0x40_0000, &mut bytes));
        assert_eq!(u64::from_le_bytes(bytes), 9);

        let semaphore = call(
            &mut process,
            &mut user,
            Sys::Eventfd2,
            [2, 0x801, 0, 0, 0, 0],
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [semaphore as u64, 0x40_0000, 8, 0, 0, 0]
            ),
            8
        );
        assert!(user.copy_from_user(0x40_0000, &mut bytes));
        assert_eq!(u64::from_le_bytes(bytes), 1);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [semaphore as u64, 0x40_0000, 8, 0, 0, 0]
            ),
            8
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [semaphore as u64, 0x40_0000, 8, 0, 0, 0]
            ),
            -EAGAIN
        );
    }

    #[test]
    fn clock_getres_reports_native_and_time64_timespec_layouts() {
        for (word, sys, expected_size) in [
            (8usize, Sys::ClockGetres, 16usize),
            (4usize, Sys::ClockGetres, 8usize),
            (4usize, Sys::ClockGetres64, 16usize),
        ] {
            let mut user = Fake::new(word);
            let mut process = process();
            user.map_anonymous(0x40_0000, 4096, true, false);
            assert_eq!(
                call(&mut process, &mut user, sys, [1, 0x40_0100, 0, 0, 0, 0]),
                0
            );
            let mut raw = [0u8; 16];
            assert!(user.copy_from_user(0x40_0100, &mut raw[..expected_size]));
            if expected_size == 8 {
                assert_eq!(i32::from_le_bytes(raw[..4].try_into().unwrap()), 0);
                assert_eq!(i32::from_le_bytes(raw[4..8].try_into().unwrap()), 1);
            } else {
                assert_eq!(i64::from_le_bytes(raw[..8].try_into().unwrap()), 0);
                assert_eq!(i64::from_le_bytes(raw[8..16].try_into().unwrap()), 1);
            }
            assert_eq!(
                call(&mut process, &mut user, sys, [2, 0x40_0100, 0, 0, 0, 0]),
                -EINVAL
            );
            assert_eq!(call(&mut process, &mut user, sys, [1, 0, 0, 0, 0, 0]), 0);
            assert_eq!(
                call(&mut process, &mut user, sys, [1, 0x50_0000, 0, 0, 0, 0]),
                -EFAULT
            );
        }
    }

    #[test]
    fn epoll_level_triggered_repeats_until_descriptor_is_drained() {
        const EPOLLIN: u32 = 0x001;
        let mut user = Fake::new(8);
        let mut process = process();
        user.map_anonymous(0x40_0000, 4096, true, false);
        let epfd = call(&mut process, &mut user, Sys::EpollCreate1, [0; 6]);
        let eventfd = call(&mut process, &mut user, Sys::Eventfd2, [0; 6]);
        let mut event = [0u8; 12];
        event[..4].copy_from_slice(&EPOLLIN.to_le_bytes());
        event[4..].copy_from_slice(&0x55aa_u64.to_le_bytes());
        user.poke(0x40_0100, &event);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollCtl,
                [epfd as u64, 1, eventfd as u64, 0x40_0100, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 1, 0, 0, 0]
            ),
            0
        );
        user.poke(0x40_0300, &5u64.to_le_bytes());
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Write,
                [eventfd as u64, 0x40_0300, 8, 0, 0, 0]
            ),
            8
        );
        for _ in 0..2 {
            assert_eq!(
                call(
                    &mut process,
                    &mut user,
                    Sys::EpollWait,
                    [epfd as u64, 0x40_0200, 1, 0, 0, 0]
                ),
                1
            );
            let mut returned = [0u8; 12];
            assert!(user.copy_from_user(0x40_0200, &mut returned));
            assert_eq!(
                u32::from_le_bytes(returned[..4].try_into().unwrap()),
                EPOLLIN
            );
            assert_eq!(
                u64::from_le_bytes(returned[4..].try_into().unwrap()),
                0x55aa
            );
        }
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [eventfd as u64, 0x40_0300, 8, 0, 0, 0]
            ),
            8
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 1, 0, 0, 0]
            ),
            0
        );
    }

    #[test]
    fn epoll_ctl_wait_edge_triggered_and_oneshot() {
        const EPOLLIN: u32 = 0x001;
        const EPOLLET: u32 = 1 << 31;
        const EPOLLONESHOT: u32 = 1 << 30;
        const ADD: u64 = 1;
        const DEL: u64 = 2;
        const MOD: u64 = 3;

        let mut user = Fake::new(8);
        let mut process = process();
        user.map_anonymous(0x40_0000, 4096, true, false);
        let epfd = call(&mut process, &mut user, Sys::EpollCreate1, [0; 6]);
        let eventfd = call(&mut process, &mut user, Sys::Eventfd2, [0; 6]);
        assert!(epfd >= 3);
        assert!(eventfd >= 3);

        let make_event = |events: u32, data: u64| {
            let mut raw = [0u8; 12];
            raw[..4].copy_from_slice(&events.to_le_bytes());
            raw[4..].copy_from_slice(&data.to_le_bytes());
            raw
        };
        let edge_data = 0x1122_3344_5566_7788;
        user.poke(0x40_0100, &make_event(EPOLLIN | EPOLLET, edge_data));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollCtl,
                [epfd as u64, ADD, eventfd as u64, 0x40_0100, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 4, 0, 0, 0]
            ),
            0
        );

        user.poke(0x40_0300, &7u64.to_le_bytes());
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Write,
                [eventfd as u64, 0x40_0300, 8, 0, 0, 0]
            ),
            8
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 4, 0, 0, 0]
            ),
            1
        );
        let mut returned = [0u8; 12];
        user.copy_from_user(0x40_0200, &mut returned);
        assert_eq!(
            u32::from_le_bytes(returned[..4].try_into().unwrap()),
            EPOLLIN
        );
        assert_eq!(
            u64::from_le_bytes(returned[4..].try_into().unwrap()),
            edge_data
        );
        // Edge-triggered readiness is delivered once until a new wake epoch.
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 4, 0, 0, 0]
            ),
            0
        );

        // MOD rearms one-shot even while the target remains ready.
        user.poke(0x40_0100, &make_event(EPOLLIN | EPOLLONESHOT, 0xaabb_ccdd));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollCtl,
                [epfd as u64, MOD, eventfd as u64, 0x40_0100, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 4, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 4, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollCtl,
                [epfd as u64, MOD, eventfd as u64, 0x40_0100, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 4, 0, 0, 0]
            ),
            1
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollCtl,
                [epfd as u64, DEL, eventfd as u64, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollWait,
                [epfd as u64, 0x40_0200, 4, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [epfd as u64, 0x40_0400, 8, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::EpollCtl,
                [eventfd as u64, ADD, eventfd as u64, 0x40_0100, 0, 0]
            ),
            -EINVAL
        );
    }

    #[test]
    fn private_file_mmap_copies_vfs_data_and_zero_fills_the_tail() {
        let (mut user, mut p) = file_setup(8);
        let contents = b"ELF-DYNAMIC-SEGMENT";
        crate::vfs::with(|fs| fs.write_file("/libmap.so", contents, 0o755))
            .unwrap()
            .unwrap();
        let path = put_path(&mut user, 0x40_0000, "/libmap.so");
        let fd = call(&mut p, &mut user, Sys::Openat, [CWD, path, 0, 0, 0, 0]);
        assert_eq!(fd, 3);
        let address = call(
            &mut p,
            &mut user,
            Sys::Mmap,
            [0, 4096, 1, 0x02, fd as u64, 0],
        );
        assert!(address > 0);
        let mut mapped = [0xffu8; 64];
        assert!(user.copy_from_user(address as u64, &mut mapped));
        assert_eq!(&mapped[..contents.len()], contents);
        assert!(mapped[contents.len()..].iter().all(|byte| *byte == 0));
        assert_eq!(
            call(&mut p, &mut user, Sys::Close, [fd as u64, 0, 0, 0, 0, 0]),
            0
        );
    }

    #[test]
    fn private_futex_validates_words_and_wake_is_safe_without_waiters() {
        let mut user = Fake::new(8);
        let mut process = process();
        user.map_anonymous(0x40_0000, 4096, true, false);
        user.poke(0x40_0000, &7u32.to_le_bytes());
        const PRIVATE: u64 = 128;
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Futex,
                [0x40_0000, PRIVATE, 8, 0, 0, 0]
            ),
            -EAGAIN
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Futex,
                [0x40_0000, PRIVATE | 1, 1, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Futex,
                [0x40_0001, PRIVATE | 1, 1, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Futex,
                [0x40_0000, 0, 7, 0, 0, 0]
            ),
            -ENOSYS
        );
    }

    #[test]
    fn termios_get_set_supports_canonical_and_minimal_raw_modes() {
        let mut user = Fake::new(8);
        let mut process = process();
        user.map_anonymous(0x40_0000, 4096, true, false);

        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [0, 0x5401, 0x40_0000, 0, 0, 0]
            ),
            0
        );
        let mut raw = [0u8; 36];
        assert!(user.copy_from_user(0x40_0000, &mut raw));
        let lflag = u32::from_le_bytes(raw[12..16].try_into().unwrap());
        assert_eq!(lflag & crate::tty::ICANON, crate::tty::ICANON);
        assert_eq!(lflag & crate::tty::ECHO, crate::tty::ECHO);

        // Toggle only supported local flags: noncanonical read, no echo.
        raw[12..16].copy_from_slice(&0u32.to_le_bytes());
        assert!(user.copy_to_user(0x40_0000, &raw));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [0, 0x5402, 0x40_0000, 0, 0, 0]
            ),
            0
        );
        assert_eq!(crate::tty::get_termios().lflag, 0);

        // ISIG is supported for the controlling foreground process group.
        raw[12..16].copy_from_slice(&(crate::tty::ISIG as u32).to_le_bytes());
        assert!(user.copy_to_user(0x40_0000, &raw));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [0, 0x5402, 0x40_0000, 0, 0, 0]
            ),
            0
        );
        assert_eq!(crate::tty::get_termios().lflag, crate::tty::ISIG);
        raw[12..16].copy_from_slice(&0u32.to_le_bytes());
        raw[22] = 1; // VTIME
        assert!(user.copy_to_user(0x40_0000, &raw));
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [0, 0x5402, 0x40_0000, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [0, 0x5401, 0x90_0000, 0, 0, 0]
            ),
            -EFAULT
        );

        // Reset the global console state for other tests.
        let defaults = crate::tty::Termios::default_console();
        crate::tty::set_termios(defaults).unwrap();
    }

    #[test]
    fn signal_state_distinguishes_ignored_default_and_caught_actions() {
        let mut state = SignalState::default();
        let default_ignored = (1 << (17 - 1)) | (1 << (18 - 1)) | (1 << (23 - 1));
        assert_eq!(state.ignored_mask() & default_ignored, default_ignored);
        state.actions[9].handler = 1; // SIGUSR1 explicitly ignored.
        state.actions[11].handler = 0x1234; // SIGUSR2 caught.
        state.actions[12].handler = 2; // SIGPIPE caught.
        let ignored = state.ignored_mask();
        assert_ne!(ignored & (1 << 9), 0);
        assert_eq!(ignored & (1 << 11), 0);
        assert_eq!(ignored & (1 << 12), 0);
        state.reset_caught_on_exec();
        assert_eq!(state.actions[9].handler, 1);
        assert_eq!(state.actions[11].handler, 0);
        assert_eq!(state.actions[12].handler, 0);
    }

    #[test]
    fn signal_actions_and_masks_round_trip_for_64_and_32_bit_abis() {
        const SA_RESTORER: u64 = 0x0400_0000;
        const SA_SIGINFO: u64 = 0x0000_0004;
        const SIGKILL_BIT: u64 = 1 << (9 - 1);
        const SIGSTOP_BIT: u64 = 1 << (19 - 1);

        for word in [8usize, 4] {
            let mut user = Fake::new(word);
            let mut process = process();
            user.map_anonymous(0x40_0000, 4096, true, false);

            let encode_word = |value: u64| {
                if word == 8 {
                    value.to_le_bytes().to_vec()
                } else {
                    (value as u32).to_le_bytes().to_vec()
                }
            };
            let mut action = Vec::new();
            action.extend_from_slice(&encode_word(1)); // SIG_IGN
            action.extend_from_slice(&encode_word(0));
            action.extend_from_slice(&encode_word(0));
            action.extend_from_slice(&0u64.to_le_bytes());
            user.poke(0x40_0000, &action);

            assert_eq!(
                call(
                    &mut process,
                    &mut user,
                    Sys::RtSigaction,
                    [13, 0x40_0000, 0x40_0100, 8, 0, 0]
                ),
                0
            );
            assert_eq!(process.signals.actions[12].handler, 1);
            let mut previous_handler = [0u8; 8];
            assert!(user.copy_from_user(0x40_0100, &mut previous_handler));
            assert_eq!(u64::from_le_bytes(previous_handler), 0);

            // Install a one-argument user handler with an explicit restorer.
            let mut action = Vec::new();
            action.extend_from_slice(&encode_word(0x40_0200));
            action.extend_from_slice(&encode_word(SA_RESTORER));
            action.extend_from_slice(&encode_word(0x40_0300));
            action.extend_from_slice(&(1u64 << 11).to_le_bytes());
            user.poke(0x40_0000, &action);
            assert_eq!(
                call(
                    &mut process,
                    &mut user,
                    Sys::RtSigaction,
                    [10, 0x40_0000, 0, 8, 0, 0]
                ),
                0
            );
            assert_eq!(process.signals.actions[9].handler, 0x40_0200);
            assert_eq!(process.signals.actions[9].restorer, 0x40_0300);
            assert_eq!(process.signals.actions[9].mask, 1 << 11);

            // SA_SIGINFO and alternate-stack delivery are not partially faked.
            let mut unsupported = action.clone();
            let flag_offset = word;
            unsupported[flag_offset..flag_offset + word]
                .copy_from_slice(&encode_word(SA_RESTORER | SA_SIGINFO));
            user.poke(0x40_0000, &unsupported);
            assert_eq!(
                call(
                    &mut process,
                    &mut user,
                    Sys::RtSigaction,
                    [10, 0x40_0000, 0, 8, 0, 0]
                ),
                -ENOSYS
            );
            assert_eq!(process.signals.actions[9].handler, 0x40_0200);

            // Block SIGUSR1 while ensuring SIGKILL and SIGSTOP stay unblockable.
            let requested = (1u64 << 9) | SIGKILL_BIT | SIGSTOP_BIT;
            user.poke(0x40_0080, &requested.to_le_bytes());
            assert_eq!(
                call(
                    &mut process,
                    &mut user,
                    Sys::RtSigprocmask,
                    [0, 0x40_0080, 0x40_0090, 8, 0, 0]
                ),
                0
            );
            assert_eq!(process.signals.blocked, 1 << 9);
            let mut old_mask = [0u8; 8];
            assert!(user.copy_from_user(0x40_0090, &mut old_mask));
            assert_eq!(u64::from_le_bytes(old_mask), 0);

            // Querying returns the new mask; invalid size/how are rejected.
            assert_eq!(
                call(
                    &mut process,
                    &mut user,
                    Sys::RtSigprocmask,
                    [2, 0, 0x40_0090, 8, 0, 0]
                ),
                0
            );
            assert!(user.copy_from_user(0x40_0090, &mut old_mask));
            assert_eq!(u64::from_le_bytes(old_mask), 1 << 9);
            assert_eq!(
                call(
                    &mut process,
                    &mut user,
                    Sys::RtSigprocmask,
                    [3, 0x40_0080, 0, 8, 0, 0]
                ),
                -EINVAL
            );
            assert_eq!(
                call(
                    &mut process,
                    &mut user,
                    Sys::RtSigprocmask,
                    [0, 0, 0, 4, 0, 0]
                ),
                -EINVAL
            );
            assert_eq!(
                call(
                    &mut process,
                    &mut user,
                    Sys::RtSigaction,
                    [9, 0x40_0000, 0, 8, 0, 0]
                ),
                -EINVAL
            );
        }
    }

    #[test]
    fn write_and_writev_reach_the_console_and_validate_memory() {
        for word in [8usize, 4] {
            let mut user = Fake::new(word);
            let mut p = process();
            user.map_anonymous(0x40_0000, 4096, true, false);
            user.poke(0x40_0000, "hola ñ\n".as_bytes());
            assert_eq!(
                call(&mut p, &mut user, Sys::Write, [1, 0x40_0000, 8, 0, 0, 0]),
                8
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Write, [5, 0x40_0000, 8, 0, 0, 0]),
                -EBADF
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Write, [1, 0x90_0000, 8, 0, 0, 0]),
                -EFAULT
            );
            // iovec[2] = {base, len} pairs of `word` bytes each.
            let mut iov = Vec::new();
            for (base, length) in [(0x40_0000u64, 4u64), (0x40_0004, 4)] {
                iov.extend_from_slice(&base.to_le_bytes()[..word]);
                iov.extend_from_slice(&length.to_le_bytes()[..word]);
            }
            user.poke(0x40_0100, &iov);
            assert_eq!(
                call(&mut p, &mut user, Sys::Writev, [1, 0x40_0100, 2, 0, 0, 0]),
                8
            );
            assert_eq!(user.console, "hola ñ\nhola ñ\n".as_bytes());
        }
    }

    #[test]
    fn brk_and_mmap_manage_memory() {
        let mut user = Fake::new(8);
        let mut p = process();
        assert_eq!(call(&mut p, &mut user, Sys::Brk, [0; 6]), 0x60_0000);
        assert_eq!(
            call(&mut p, &mut user, Sys::Brk, [0x60_2001, 0, 0, 0, 0, 0]),
            0x60_2001
        );
        assert!(user.copy_to_user(0x60_2000, b"x"));
        assert_eq!(
            call(&mut p, &mut user, Sys::Brk, [0x60_1000, 0, 0, 0, 0, 0]),
            0x60_1000
        );
        assert!(!user.copy_to_user(0x60_2000, b"x"));

        let anonymous = [0, 10_000, 3, 0x22, u64::MAX, 0];
        let first = call(&mut p, &mut user, Sys::Mmap, anonymous);
        assert_eq!(first, 0x7f00_0000_0000 - 3 * 4096);
        let second = call(&mut p, &mut user, Sys::Mmap, anonymous);
        assert_eq!(second, first - 3 * 4096);
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Mprotect,
                [first as u64, 4096, 1, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Mprotect,
                [first as u64 + 1, 4096, 1, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Munmap,
                [first as u64, 10_000, 0, 0, 0, 0]
            ),
            0
        );
        assert!(!user.copy_to_user(first as u64, b"x"));
        assert_eq!(
            call(&mut p, &mut user, Sys::Mmap, [0, 4096, 3, 0x2, 3, 0]),
            -EBADF
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Mmap, [0, 0, 3, 0x22, 0, 0]),
            -EINVAL
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Mmap, [0, 4096, 3, 0x21, 0, 0]),
            -ENOSYS // MAP_SHARED is not a private mapping
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Mmap, [0, 4096, 0, 0x22, 0, 0]),
            -ENOSYS // PROT_NONE cannot be represented
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Mmap, [0, 4096, 3, 0x22, 0, PAGE]),
            -EINVAL // anonymous offset must be zero
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Mmap, [0, 4096, 7, 0x22, 0, 0]),
            -EPERM // W^X
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Mprotect,
                [second as u64, 4096, 0, 0, 0, 0]
            ),
            -ENOSYS
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Mprotect,
                [second as u64, 4096, 8, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Mprotect,
                [second as u64, 4096, 2, 0, 0, 0]
            ),
            -ENOSYS
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Mprotect,
                [second as u64, 4096, 7, 0, 0, 0]
            ),
            -EPERM
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Madvise,
                [second as u64, 4096, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Madvise,
                [second as u64, 4096, 4, 0, 0, 0]
            ),
            -ENOSYS
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Madvise, [0x1000, 4096, 0, 0, 0, 0]),
            -ENOMEM
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Madvise,
                [second as u64 + 1, 4096, 0, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Madvise, [0, 4096, 0, 0, 0, 0]),
            -ENOMEM
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Munmap,
                [first as u64, 0, 0, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Munmap,
                [u64::MAX & !(PAGE - 1), 4096, 0, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Madvise,
                [second as u64, 4096, 4, 0, 0, 0],
            ),
            -ENOSYS
        );
    }

    #[test]
    fn clock_gettime_uses_monotonic_and_keeps_i386_time64_layout() {
        for (sys, expected_size) in [(Sys::ClockGettime, 8usize), (Sys::ClockGettime64, 16usize)] {
            let mut user = Fake::new(4);
            let mut p = process();
            user.map_anonymous(0x40_0000, 4096, true, false);
            assert_eq!(call(&mut p, &mut user, sys, [1, 0x40_0100, 0, 0, 0, 0]), 0);
            let mut time = [0u8; 16];
            user.copy_from_user(0x40_0100, &mut time[..expected_size]);
            if expected_size == 8 {
                assert_eq!(i32::from_le_bytes(time[..4].try_into().unwrap()), 1);
                assert_eq!(
                    i32::from_le_bytes(time[4..8].try_into().unwrap()),
                    500_000_000
                );
            } else {
                assert_eq!(i64::from_le_bytes(time[..8].try_into().unwrap()), 1);
                assert_eq!(
                    i64::from_le_bytes(time[8..16].try_into().unwrap()),
                    500_000_000
                );
            }
        }
    }

    #[test]
    fn identity_time_and_exit() {
        let mut user = Fake::new(8);
        let mut p = process();
        user.map_anonymous(0x40_0000, 4096, true, false);
        assert_eq!(call(&mut p, &mut user, Sys::Getpid, [0; 6]), 7);
        assert_eq!(
            call(&mut p, &mut user, Sys::Uname, [0x40_0000, 0, 0, 0, 0, 0]),
            0
        );
        let mut field = [0u8; 5];
        user.copy_from_user(0x40_0000, &mut field);
        assert_eq!(&field, b"Linux");
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::ClockGettime,
                [1, 0x40_0100, 0, 0, 0, 0]
            ),
            0
        );
        let mut time = [0u8; 16];
        user.copy_from_user(0x40_0100, &mut time);
        assert_eq!(u64::from_le_bytes(time[..8].try_into().unwrap()), 1);
        assert_eq!(
            u64::from_le_bytes(time[8..].try_into().unwrap()),
            500_000_000
        );
        // CLOCK_REALTIME (0) is not implemented: never report uptime as epoch time.
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::ClockGettime,
                [0, 0x40_0100, 0, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::ClockGettime,
                [2, 0x40_0100, 0, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(call(&mut p, &mut user, Sys::Unknown(999), [0; 6]), -ENOSYS);
        // fstat on stdout describes a character device; other fds are bad.
        assert_eq!(
            call(&mut p, &mut user, Sys::Fstat, [1, 0x40_0200, 0, 0, 0, 0]),
            0
        );
        let mut mode = [0u8; 4];
        user.copy_from_user(0x40_0200 + 24, &mut mode);
        assert_eq!(u32::from_le_bytes(mode) & 0o170_000, 0o020_000);
        assert_eq!(
            call(&mut p, &mut user, Sys::Fstat, [9, 0x40_0200, 0, 0, 0, 0]),
            -EBADF
        );
        // prlimit64(0, RLIMIT_STACK, NULL, &old)
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Prlimit64,
                [0, 3, 0, 0x40_0300, 0, 0]
            ),
            0
        );
        let mut limit = [0u8; 8];
        user.copy_from_user(0x40_0300, &mut limit);
        assert_eq!(u64::from_le_bytes(limit), 8 << 20);
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Prlimit64,
                [0, 7, 0, 0x40_0300, 0, 0]
            ),
            -ENOSYS
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Prlimit64,
                [0, 99, 0, 0x40_0300, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Prlimit64,
                [8, 3, 0, 0x40_0300, 0, 0]
            ),
            -ENOSYS
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Prlimit64, [0, 3, 1, 0, 0, 0]),
            -ENOSYS
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::SetTidAddress,
                [0x40_0400, 0, 0, 0, 0, 0]
            ),
            7
        );
        assert_eq!(p.clear_child_tid, 0x40_0400);
        assert_eq!(call(&mut p, &mut user, Sys::SetTidAddress, [0; 6]), 7);
        assert_eq!(p.clear_child_tid, 0);
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Getrandom,
                [0x40_0200, 16, 0, 0, 0, 0]
            ),
            -ENOSYS
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Getrandom,
                [0x40_0200, 16, 8, 0, 0, 0]
            ),
            -EINVAL
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Getrandom,
                [0x40_0200, 16, 4, 0, 0, 0]
            ),
            16
        );
        assert!(matches!(
            dispatch(&mut p, &mut user, Sys::ExitGroup, [300, 0, 0, 0, 0, 0]),
            Outcome::Exit(44)
        ));
        assert_eq!(p.exit_code, Some(44));
    }

    fn put_path(user: &mut Fake, address: u64, path: &str) -> u64 {
        let mut bytes = path.as_bytes().to_vec();
        bytes.push(0);
        user.poke(address, &bytes);
        address
    }

    fn file_setup(word: usize) -> (Fake, Process) {
        crate::vfs::init(|| 0);
        let mut user = Fake::new(word);
        user.map_anonymous(0x40_0000, 0x4000, true, false);
        (user, process())
    }

    #[test]
    fn unix98_pty_open_unlock_termios_and_bidirectional_io() {
        crate::vfs::init(|| 0);
        let mut user = Fake::new(8);
        let mut process = process();
        user.map_anonymous(0x40_0000, 4096, true, false);
        user.poke(0x40_0000, b"/dev/ptmx\0");
        let master = call(
            &mut process,
            &mut user,
            Sys::Openat,
            [u64::MAX - 99, 0x40_0000, 2 | 0x800, 0, 0, 0],
        );
        assert!(master >= 3);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [master as u64, 0x8004_5430, 0x40_0100, 0, 0, 0]
            ),
            0
        );
        let mut number = [0u8; 4];
        assert!(user.copy_from_user(0x40_0100, &mut number));
        let number = u32::from_le_bytes(number);
        user.poke(0x40_0104, &0i32.to_le_bytes());
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [master as u64, 0x4004_5431, 0x40_0104, 0, 0, 0]
            ),
            0
        );

        let slave_path = alloc::format!("/dev/pts/{number}");
        user.poke(0x40_0200, slave_path.as_bytes());
        user.poke(0x40_0200 + slave_path.len() as u64, &[0]);
        let slave = call(
            &mut process,
            &mut user,
            Sys::Openat,
            [u64::MAX - 99, 0x40_0200, 2 | 0x800, 0, 0, 0],
        );
        assert!(slave >= 3 && slave != master);

        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [slave as u64, 0x5401, 0x40_0300, 0, 0, 0]
            ),
            0
        );
        let mut termios = [0u8; 36];
        assert!(user.copy_from_user(0x40_0300, &mut termios));
        termios[12..16].copy_from_slice(&crate::tty::ICANON.to_le_bytes());
        user.poke(0x40_0300, &termios);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [slave as u64, 0x5402, 0x40_0300, 0, 0, 0]
            ),
            0
        );

        user.poke(0x40_0400, b"hello\n");
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Write,
                [master as u64, 0x40_0400, 6, 0, 0, 0]
            ),
            6
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [slave as u64, 0x40_0500, 32, 0, 0, 0]
            ),
            6
        );
        let mut received = [0u8; 6];
        assert!(user.copy_from_user(0x40_0500, &mut received));
        assert_eq!(&received, b"hello\n");

        user.poke(0x40_0600, b"world\r\n");
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Write,
                [slave as u64, 0x40_0600, 7, 0, 0, 0]
            ),
            7
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Read,
                [master as u64, 0x40_0700, 32, 0, 0, 0]
            ),
            7
        );
        let mut received = [0u8; 7];
        assert!(user.copy_from_user(0x40_0700, &mut received));
        assert_eq!(&received, b"world\r\n");

        user.poke(0x40_0800, &[30, 0, 100, 0, 0, 0, 0, 0]);
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [slave as u64, 0x5414, 0x40_0800, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Ioctl,
                [master as u64, 0x5413, 0x40_0900, 0, 0, 0]
            ),
            0
        );
        let mut winsize = [0u8; 8];
        assert!(user.copy_from_user(0x40_0900, &mut winsize));
        assert_eq!(&winsize[..4], &[30, 0, 100, 0]);

        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Close,
                [master as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut process,
                &mut user,
                Sys::Close,
                [slave as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            crate::vfs::with(|fs| fs.lookup(crate::vfs::ROOT, &slave_path, true)),
            Some(Err(ENOENT))
        );
    }

    #[test]
    fn files_open_write_read_seek_and_stat() {
        for word in [8usize, 4] {
            let (mut user, mut p) = file_setup(word);
            let dir = alloc::format!("/tmp/files-{word}");
            let path = put_path(&mut user, 0x40_0000, &dir);
            assert_eq!(
                call(&mut p, &mut user, Sys::Mkdir, [path, 0o755, 0, 0, 0, 0]),
                0
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Chdir, [path, 0, 0, 0, 0, 0]),
                0
            );
            let name = put_path(&mut user, 0x40_0100, "nota.txt");
            // O_WRONLY|O_CREAT|O_TRUNC, relative to the working directory.
            let fd = call(
                &mut p,
                &mut user,
                Sys::Openat,
                [CWD, name, 0x241, 0o644, 0, 0],
            );
            assert_eq!(fd, 3);
            user.poke(0x40_0200, "hola ñ".as_bytes());
            let fd = fd as u64;
            assert_eq!(
                call(&mut p, &mut user, Sys::Write, [fd, 0x40_0200, 7, 0, 0, 0]),
                7
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Read, [fd, 0x40_0300, 7, 0, 0, 0]),
                -EBADF
            );
            assert_eq!(call(&mut p, &mut user, Sys::Close, [fd, 0, 0, 0, 0, 0]), 0);
            assert_eq!(
                call(&mut p, &mut user, Sys::Close, [fd, 0, 0, 0, 0, 0]),
                -EBADF
            );

            let fd = call(&mut p, &mut user, Sys::Open, [name, 2, 0, 0, 0, 0]) as u64;
            assert_eq!(call(&mut p, &mut user, Sys::Lseek, [fd, 5, 0, 0, 0, 0]), 5);
            assert_eq!(
                call(&mut p, &mut user, Sys::Read, [fd, 0x40_0300, 64, 0, 0, 0]),
                2
            );
            let mut got = [0u8; 2];
            user.copy_from_user(0x40_0300, &mut got);
            assert_eq!(&got, "ñ".as_bytes());
            // pread does not move the offset; the next read hits end of file.
            assert_eq!(
                call(&mut p, &mut user, Sys::Pread64, [fd, 0x40_0300, 4, 0, 0, 0]),
                4
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Read, [fd, 0x40_0300, 64, 0, 0, 0]),
                0
            );
            // dup shares the offset.
            let copy = call(&mut p, &mut user, Sys::Dup, [fd, 0, 0, 0, 0, 0]) as u64;
            assert_eq!(
                call(&mut p, &mut user, Sys::Lseek, [copy, 0, 0, 0, 0, 0]),
                0
            );
            assert_eq!(call(&mut p, &mut user, Sys::Lseek, [fd, 0, 1, 0, 0, 0]), 0);

            assert_eq!(
                call(&mut p, &mut user, Sys::Fstat, [fd, 0x40_1000, 0, 0, 0, 0]),
                0
            );
            let layout = user.stat_layout();
            let (mode_at, size_at) = match layout {
                StatLayout::X86_64 => (24, 48),
                _ => (16, 44),
            };
            let mut mode = [0u8; 4];
            let mut size = [0u8; 8];
            user.copy_from_user(0x40_1000 + mode_at, &mut mode);
            user.copy_from_user(0x40_1000 + size_at, &mut size);
            assert_eq!(u32::from_le_bytes(mode), 0o100_644);
            assert_eq!(u64::from_le_bytes(size), 7);

            let missing = put_path(&mut user, 0x40_0400, "no-existe");
            assert_eq!(
                call(
                    &mut p,
                    &mut user,
                    Sys::Stat,
                    [missing, 0x40_1000, 0, 0, 0, 0]
                ),
                -ENOENT
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Getcwd, [0x40_0500, 256, 0, 0, 0, 0]),
                dir.len() as i64 + 1
            );
            let mut cwd = alloc::vec![0u8; dir.len()];
            user.copy_from_user(0x40_0500, &mut cwd);
            assert_eq!(cwd, dir.as_bytes());
        }
    }

    #[test]
    fn files_directories_links_and_devices() {
        let (mut user, mut p) = file_setup(8);
        let dir = put_path(&mut user, 0x40_0000, "/tmp/arbol");
        let a = put_path(&mut user, 0x40_0100, "/tmp/arbol/a");
        let b = put_path(&mut user, 0x40_0200, "/tmp/arbol/b");
        let link = put_path(&mut user, 0x40_0300, "/tmp/arbol/l");
        assert_eq!(
            call(&mut p, &mut user, Sys::Mkdir, [dir, 0o755, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Mkdir, [dir, 0o755, 0, 0, 0, 0]),
            -EEXIST
        );
        let fd = call(&mut p, &mut user, Sys::Creat, [a, 0o600, 0, 0, 0, 0]);
        assert!(fd >= 3);
        assert_eq!(call(&mut p, &mut user, Sys::Rename, [a, b, 0, 0, 0, 0]), 0);
        assert_eq!(
            call(&mut p, &mut user, Sys::Symlink, [b, link, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Readlink,
                [link, 0x40_0400, 64, 0, 0, 0]
            ),
            12
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Rmdir, [dir, 0, 0, 0, 0, 0]),
            -ENOTEMPTY
        );

        // getdents64 lists ., .., b and l.
        let fd = call(
            &mut p,
            &mut user,
            Sys::Openat,
            [CWD, dir, 0x1_0000, 0, 0, 0],
        ) as u64;
        let length = call(
            &mut p,
            &mut user,
            Sys::Getdents64,
            [fd, 0x40_1000, 4096, 0, 0, 0],
        );
        assert!(length > 0);
        let mut raw = alloc::vec![0u8; length as usize];
        user.copy_from_user(0x40_1000, &mut raw);
        let mut names = Vec::new();
        let mut at = 0;
        while at < raw.len() {
            let record = u16::from_le_bytes([raw[at + 16], raw[at + 17]]) as usize;
            let name = &raw[at + 19..at + record];
            let end = name.iter().position(|&byte| byte == 0).unwrap();
            names.push(std::string::String::from_utf8(name[..end].to_vec()).unwrap());
            at += record;
        }
        assert_eq!(names, [".", "..", "b", "l"]);
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Getdents64,
                [fd, 0x40_1000, 4096, 0, 0, 0]
            ),
            0
        );

        assert_eq!(
            call(&mut p, &mut user, Sys::Unlink, [link, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Unlinkat, [CWD, b, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Unlinkat, [CWD, dir, 0x200, 0, 0, 0]),
            0
        );

        // /dev/zero reads zeros, /dev/null swallows writes.
        let zero = put_path(&mut user, 0x40_0500, "/dev/zero");
        let fd = call(&mut p, &mut user, Sys::Open, [zero, 0, 0, 0, 0, 0]) as u64;
        user.poke(0x40_2000, &[7u8; 16]);
        assert_eq!(
            call(&mut p, &mut user, Sys::Read, [fd, 0x40_2000, 16, 0, 0, 0]),
            16
        );
        let mut bytes = [1u8; 16];
        user.copy_from_user(0x40_2000, &mut bytes);
        assert_eq!(bytes, [0u8; 16]);
        assert_eq!(
            call(&mut p, &mut user, Sys::Lseek, [fd, 0, 0, 0, 0, 0]),
            -ESPIPE
        );
        // Random device nodes exist, but reads are unavailable until a CSPRNG exists.
        let random = put_path(&mut user, 0x40_0580, "/dev/urandom");
        let random_fd = call(&mut p, &mut user, Sys::Open, [random, 0, 0, 0, 0, 0]);
        assert!(random_fd >= 0);
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Read,
                [random_fd as u64, 0x40_2000, 16, 0, 0, 0]
            ),
            -ENOSYS
        );
        // dup2 onto stdout redirects it.
        let null = put_path(&mut user, 0x40_0600, "/dev/null");
        let fd = call(&mut p, &mut user, Sys::Open, [null, 1, 0, 0, 0, 0]) as u64;
        assert_eq!(call(&mut p, &mut user, Sys::Dup2, [fd, 1, 0, 0, 0, 0]), 1);
        assert_eq!(
            call(&mut p, &mut user, Sys::Write, [1, 0x40_2000, 16, 0, 0, 0]),
            16
        );
        assert!(user.console.is_empty());
        // The console is a terminal; files are not.
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Ioctl,
                [2, 0x5401, 0x40_3000, 0, 0, 0]
            ),
            0
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Ioctl,
                [fd, 0x5401, 0x40_3000, 0, 0, 0]
            ),
            -ENOTTY
        );
        assert_eq!(
            call(
                &mut p,
                &mut user,
                Sys::Ioctl,
                [99, 0x5401, 0x40_3000, 0, 0, 0]
            ),
            -EBADF
        );
    }

    #[test]
    fn pipes_poll_ioctl_stat_and_cleanup() {
        for word in [8usize, 4] {
            let (mut user, mut p) = file_setup(word);
            // Invalid flags and EFAULT do not leak descriptors (first pipe still gets fd 3).
            assert_eq!(
                call(
                    &mut p,
                    &mut user,
                    Sys::Pipe2,
                    [0x40_0000, 0x1234, 0, 0, 0, 0]
                ),
                -EINVAL
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Pipe2, [0x90_0000, 0, 0, 0, 0, 0]),
                -EFAULT
            );

            // O_NONBLOCK (0x800) | O_CLOEXEC (0x80000).
            assert_eq!(
                call(
                    &mut p,
                    &mut user,
                    Sys::Pipe2,
                    [0x40_0000, 0x80800, 0, 0, 0, 0]
                ),
                0
            );
            let mut raw_fds = [0u8; 8];
            user.copy_from_user(0x40_0000, &mut raw_fds);
            let rfd = i32::from_le_bytes(raw_fds[..4].try_into().unwrap()) as u64;
            let wfd = i32::from_le_bytes(raw_fds[4..8].try_into().unwrap()) as u64;
            assert_eq!((rfd, wfd), (3, 4));
            assert_eq!(call(&mut p, &mut user, Sys::Fcntl, [rfd, 1, 0, 0, 0, 0]), 1);

            // Empty non-blocking read returns -EAGAIN; lseek/pread return -ESPIPE.
            assert_eq!(
                call(&mut p, &mut user, Sys::Read, [rfd, 0x40_0100, 8, 0, 0, 0]),
                -EAGAIN
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Lseek, [rfd, 0, 0, 0, 0, 0]),
                -ESPIPE
            );
            assert_eq!(
                call(
                    &mut p,
                    &mut user,
                    Sys::Pread64,
                    [rfd, 0x40_0100, 8, 0, 0, 0]
                ),
                -ESPIPE
            );

            // fstat reports S_IFIFO (0o010_600).
            assert_eq!(
                call(&mut p, &mut user, Sys::Fstat, [rfd, 0x40_1000, 0, 0, 0, 0]),
                0
            );
            let mode_at = if word == 8 { 24 } else { 16 };
            let mut mode = [0u8; 4];
            user.copy_from_user(0x40_1000 + mode_at, &mut mode);
            assert_eq!(u32::from_le_bytes(mode), 0o010_600);

            // Write 5 bytes, check FIONREAD = 5, then poll both ends + console + invalid fd.
            user.poke(0x40_0200, b"tubo!");
            assert_eq!(
                call(&mut p, &mut user, Sys::Write, [wfd, 0x40_0200, 5, 0, 0, 0]),
                5
            );
            assert_eq!(
                call(
                    &mut p,
                    &mut user,
                    Sys::Ioctl,
                    [rfd, 0x541b, 0x40_0300, 0, 0, 0]
                ),
                0
            );
            let mut avail = [0u8; 4];
            user.copy_from_user(0x40_0300, &mut avail);
            assert_eq!(i32::from_le_bytes(avail), 5);

            // pollfd[4]: rfd(POLLIN), wfd(POLLOUT), -1(POLLIN), 99(POLLIN).
            let mut pfds = [0u8; 32];
            for (i, (fd, ev)) in [
                (rfd as i32, 1u16),
                (wfd as i32, 4u16),
                (-1i32, 1u16),
                (99i32, 1u16),
            ]
            .into_iter()
            .enumerate()
            {
                pfds[i * 8..i * 8 + 4].copy_from_slice(&fd.to_le_bytes());
                pfds[i * 8 + 4..i * 8 + 6].copy_from_slice(&ev.to_le_bytes());
            }
            user.poke(0x40_2000, &pfds);
            let ppoll_sys = if word == 4 {
                Sys::PpollTime64
            } else {
                Sys::Ppoll
            };
            user.poke(0x40_2100, &[0u8; 16]); // zero timespec
            assert_eq!(
                call(
                    &mut p,
                    &mut user,
                    ppoll_sys,
                    [0x40_2000, 4, 0x40_2100, 0, 0, 0]
                ),
                3
            );
            user.copy_from_user(0x40_2000, &mut pfds);
            assert_eq!(u16::from_le_bytes([pfds[6], pfds[7]]), 0x0001); // POLLIN
            assert_eq!(u16::from_le_bytes([pfds[14], pfds[15]]), 0x0004); // POLLOUT
            assert_eq!(u16::from_le_bytes([pfds[22], pfds[23]]), 0x0000); // ignored
            assert_eq!(u16::from_le_bytes([pfds[30], pfds[31]]), 0x0020); // POLLNVAL

            // dup keeps write end open after closing wfd; closing last write causes EOF + POLLHUP.
            let wdup = call(&mut p, &mut user, Sys::Dup, [wfd, 0, 0, 0, 0, 0]) as u64;
            assert_eq!(call(&mut p, &mut user, Sys::Close, [wfd, 0, 0, 0, 0, 0]), 0);
            let mut out = [0u8; 8];
            assert_eq!(
                call(&mut p, &mut user, Sys::Read, [rfd, 0x40_0400, 5, 0, 0, 0]),
                5
            );
            user.copy_from_user(0x40_0400, &mut out[..5]);
            assert_eq!(&out[..5], b"tubo!");
            assert_eq!(
                call(&mut p, &mut user, Sys::Read, [rfd, 0x40_0400, 5, 0, 0, 0]),
                -EAGAIN
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Close, [wdup, 0, 0, 0, 0, 0]),
                0
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Read, [rfd, 0x40_0400, 5, 0, 0, 0]),
                0
            );
            assert_eq!(
                call(&mut p, &mut user, Sys::Poll, [0x40_2000, 1, 0, 0, 0, 0]),
                1
            );
            user.copy_from_user(0x40_2000, &mut pfds[..8]);
            assert_eq!(u16::from_le_bytes([pfds[6], pfds[7]]), 0x0010); // POLLHUP

            // Closing read end causes POLLERR and -EPIPE on a second pipe.
            assert_eq!(call(&mut p, &mut user, Sys::Close, [rfd, 0, 0, 0, 0, 0]), 0);
            assert_eq!(
                call(&mut p, &mut user, Sys::Pipe, [0x40_0000, 0, 0, 0, 0, 0]),
                0
            );
            user.copy_from_user(0x40_0000, &mut raw_fds);
            let r2 = i32::from_le_bytes(raw_fds[..4].try_into().unwrap()) as u64;
            let w2 = i32::from_le_bytes(raw_fds[4..8].try_into().unwrap()) as u64;
            assert_eq!(call(&mut p, &mut user, Sys::Close, [r2, 0, 0, 0, 0, 0]), 0);
            assert_eq!(
                call(&mut p, &mut user, Sys::Write, [w2, 0x40_0200, 1, 0, 0, 0]),
                -EPIPE
            );
            pfds[..4].copy_from_slice(&(w2 as i32).to_le_bytes());
            pfds[4..6].copy_from_slice(&4u16.to_le_bytes());
            user.poke(0x40_2000, &pfds[..8]);
            assert_eq!(
                call(&mut p, &mut user, Sys::Poll, [0x40_2000, 1, 0, 0, 0, 0]),
                1
            );
            user.copy_from_user(0x40_2000, &mut pfds[..8]);
            assert_eq!(u16::from_le_bytes([pfds[6], pfds[7]]), 0x0008); // POLLERR
        }
    }
}
