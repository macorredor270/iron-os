//! Raw Linux ABI system calls and binary structures for x86-64, i386 and AArch64.

extern crate alloc;

use core::ffi::c_char;

pub const AT_FDCWD: isize = -100;
pub const AT_SYMLINK_NOFOLLOW: usize = 0x100;
pub const AT_REMOVEDIR: usize = 0x200;
pub const AT_EMPTY_PATH: usize = 0x1000;

pub const O_RDONLY: usize = 0;
pub const O_WRONLY: usize = 1;
pub const O_RDWR: usize = 2;
pub const O_CREAT: usize = 0x40;
pub const O_EXCL: usize = 0x80;
pub const O_TRUNC: usize = 0x200;
pub const O_APPEND: usize = 0x400;
pub const O_NOCTTY: usize = 0x100;
pub const O_NONBLOCK: usize = 0x800;
pub const O_CLOEXEC: usize = 0x8_0000;

pub const F_GETFD: usize = 1;
pub const F_SETFD: usize = 2;
pub const F_GETFL: usize = 3;
pub const F_SETFL: usize = 4;

pub const POLLIN: i16 = 0x0001;
pub const POLLOUT: i16 = 0x0004;
pub const POLLERR: i16 = 0x0008;
pub const POLLHUP: i16 = 0x0010;
pub const POLLNVAL: i16 = 0x0020;

pub const EPOLLIN: u32 = 0x001;
pub const EPOLLPRI: u32 = 0x002;
pub const EPOLLOUT: u32 = 0x004;
pub const EPOLLERR: u32 = 0x008;
pub const EPOLLHUP: u32 = 0x010;
pub const EPOLLRDHUP: u32 = 0x2000;
pub const EPOLLONESHOT: u32 = 1 << 30;
pub const EPOLLET: u32 = 1 << 31;
pub const EPOLL_CTL_ADD: usize = 1;
pub const EPOLL_CTL_DEL: usize = 2;
pub const EPOLL_CTL_MOD: usize = 3;

pub const PROT_READ: usize = 0x1;
pub const PROT_WRITE: usize = 0x2;
pub const PROT_EXEC: usize = 0x4;
pub const MAP_PRIVATE: usize = 0x2;
pub const MAP_ANONYMOUS: usize = 0x20;
pub const SIGCHLD: usize = 17;
pub const SIGUSR1: usize = 10;
pub const SIGTERM: usize = 15;
pub const SIGCONT: usize = 18;
pub const SIGSTOP: usize = 19;
pub const SIGTSTP: usize = 20;
pub const SIGTTIN: usize = 21;
pub const SIGTTOU: usize = 22;
pub const SA_RESTORER: usize = 0x0400_0000;
pub const SA_RESTART: usize = 0x1000_0000;
pub const SA_NODEFER: usize = 0x4000_0000;
pub const SA_RESETHAND: usize = 0x8000_0000;
pub const SA_SIGINFO: usize = 0x0000_0004;
pub const SA_ONSTACK: usize = 0x0800_0000;
pub const SS_ONSTACK: i32 = 1;
pub const SS_DISABLE: i32 = 2;

/// Linux `stack_t` passed to `sigaltstack` (native word layout).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AltStack {
    pub sp: usize,
    pub flags: i32,
    pub size: usize,
}
pub const CLONE_VM: usize = 0x0000_0100;
pub const CLONE_VFORK: usize = 0x0000_4000;
pub const WNOHANG: usize = 1;
pub const WUNTRACED: usize = 2;
pub const WCONTINUED: usize = 8;

#[cfg(target_arch = "aarch64")]
pub const O_DIRECTORY: usize = 0x4000;
#[cfg(not(target_arch = "aarch64"))]
pub const O_DIRECTORY: usize = 0x1_0000;

#[cfg(target_arch = "aarch64")]
pub const O_NOFOLLOW: usize = 0x8000;
#[cfg(not(target_arch = "aarch64"))]
pub const O_NOFOLLOW: usize = 0x2_0000;

pub const TIOCSCTTY: usize = 0x540e;
pub const TIOCGWINSZ: usize = 0x5413;
pub const TIOCSWINSZ: usize = 0x5414;
pub const TIOCGPTN: usize = 0x8004_5430;
pub const TIOCSPTLCK: usize = 0x4004_5431;
pub const FIONREAD: usize = 0x541b;

pub const S_IFMT: u32 = 0o170_000;
pub const S_IFIFO: u32 = 0o010_000;
pub const S_IFBLK: u32 = 0o060000;
pub const S_IFSOCK: u32 = 0o140000;
pub const S_IFDIR: u32 = 0o040_000;
pub const S_IFCHR: u32 = 0o020_000;
pub const S_IFREG: u32 = 0o100_000;
pub const S_IFLNK: u32 = 0o120_000;

pub const DT_CHR: u8 = 2;
pub const DT_SOCK: u8 = 12;
pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;
pub const DT_LNK: u8 = 10;

pub const EPERM: i64 = 1;
pub const ENOENT: i64 = 2;
pub const EINTR: i64 = 4;
pub const EIO: i64 = 5;
pub const E2BIG: i64 = 7;
pub const ENOEXEC: i64 = 8;
pub const EBADF: i64 = 9;
pub const ECHILD: i64 = 10;
pub const EAGAIN: i64 = 11;
pub const ENOMEM: i64 = 12;
pub const EACCES: i64 = 13;
pub const EFAULT: i64 = 14;
pub const EEXIST: i64 = 17;
pub const ENOTDIR: i64 = 20;
pub const EISDIR: i64 = 21;
pub const EINVAL: i64 = 22;
pub const EFBIG: i64 = 27;
pub const ENOSPC: i64 = 28;
pub const ESPIPE: i64 = 29;
pub const EPIPE: i64 = 32;
pub const ERANGE: i64 = 34;
pub const ENAMETOOLONG: i64 = 36;
pub const ENOSYS: i64 = 38;
pub const ENOTEMPTY: i64 = 39;
pub const ELOOP: i64 = 40;

#[cfg(target_arch = "x86_64")]
mod nr {
    pub const READ: usize = 0;
    pub const WRITE: usize = 1;
    pub const CLOSE: usize = 3;
    pub const FSTAT: usize = 5;
    pub const LSEEK: usize = 8;
    pub const MMAP: usize = 9;
    pub const MPROTECT: usize = 10;
    pub const MUNMAP: usize = 11;
    pub const BRK: usize = 12;
    pub const IOCTL: usize = 16;
    pub const DUP: usize = 32;
    pub const GETPID: usize = 39;
    pub const SETUID: usize = 105;
    pub const GETEUID: usize = 107;
    pub const GETTID: usize = 186;
    pub const EXIT: usize = 60;
    pub const SCHED_YIELD: usize = 24;
    pub const GETRUSAGE: usize = 98;
    pub const SOCKETPAIR: usize = 53;
    pub const SYSINFO: usize = 99;
    pub const SENDMSG: usize = 46;
    pub const RECVMSG: usize = 47;
    pub const INOTIFY_INIT1: usize = 294;
    pub const INOTIFY_ADD_WATCH: usize = 254;
    pub const CLONE: usize = 56;
    pub const VFORK: usize = 58;
    pub const EXECVE: usize = 59;
    pub const WAIT4: usize = 61;
    pub const RT_SIGACTION: usize = 13;
    pub const RT_SIGPROCMASK: usize = 14;
    pub const RT_SIGSUSPEND: usize = 130;
    pub const SIGALTSTACK: usize = 131;
    pub const KILL: usize = 62;
    pub const TKILL: usize = 200;
    pub const FUTEX: usize = 202;
    pub const EVENTFD2: usize = 290;
    pub const EPOLL_PWAIT: usize = 281;
    pub const EPOLL_CTL: usize = 233;
    pub const EPOLL_CREATE1: usize = 291;
    pub const CLOCK_GETTIME: usize = 228;
    pub const CLOCK_GETRES: usize = 229;
    pub const NANOSLEEP: usize = 35;
    pub const CLOCK_NANOSLEEP: usize = 230;
    pub const TIMERFD_CREATE: usize = 283;
    pub const TIMERFD_SETTIME: usize = 286;
    pub const TIMERFD_GETTIME: usize = 287;
    pub const GETTIMEOFDAY: usize = 96;
    pub const TGKILL: usize = 234;
    pub const UNAME: usize = 63;
    pub const REBOOT: usize = 169;
    pub const FCNTL: usize = 72;
    pub const GETCWD: usize = 79;
    pub const CHDIR: usize = 80;
    pub const GETPPID: usize = 110;
    pub const SETSID: usize = 112;
    pub const SETPRIORITY: usize = 141;
    pub const SETPGID: usize = 109;
    pub const GETPGID: usize = 121;
    pub const GETSID: usize = 124;
    pub const GETDENTS64: usize = 217;
    pub const EXIT_GROUP: usize = 231;
    pub const OPENAT: usize = 257;
    pub const MKDIRAT: usize = 258;
    pub const FSTATAT: usize = 262;
    pub const UNLINKAT: usize = 263;
    pub const LINKAT: usize = 265;
    pub const RENAMEAT: usize = 264;
    pub const SYMLINKAT: usize = 266;
    pub const READLINKAT: usize = 267;
    pub const FCHMODAT: usize = 268;
    pub const PPOLL: usize = 271;
    pub const UTIMENSAT: usize = 280;
    pub const DUP3: usize = 292;
    pub const PIPE2: usize = 293;
}

#[cfg(target_arch = "x86")]
mod nr {
    pub const READ: usize = 3;
    pub const WRITE: usize = 4;
    pub const CLOSE: usize = 6;
    pub const CHDIR: usize = 12;
    pub const EXECVE: usize = 11;
    pub const LSEEK: usize = 19;
    pub const GETPID: usize = 20;
    pub const SETUID: usize = 213;
    pub const GETEUID: usize = 201;
    pub const GETTID: usize = 224;
    pub const EXIT: usize = 1;
    pub const SCHED_YIELD: usize = 158;
    pub const GETRUSAGE: usize = 77;
    pub const SOCKETPAIR: usize = 360;
    pub const SYSINFO: usize = 116;
    pub const SENDMSG: usize = 370;
    pub const RECVMSG: usize = 372;
    pub const INOTIFY_INIT1: usize = 332;
    pub const INOTIFY_ADD_WATCH: usize = 292;
    pub const DUP: usize = 41;
    pub const BRK: usize = 45;
    pub const IOCTL: usize = 54;
    pub const GETPPID: usize = 64;
    pub const SETSID: usize = 66;
    pub const SETPRIORITY: usize = 97;
    pub const SETPGID: usize = 57;
    pub const GETPGID: usize = 132;
    pub const GETSID: usize = 147;
    pub const MUNMAP: usize = 91;
    pub const WAIT4: usize = 114;
    pub const KILL: usize = 37;
    pub const RT_SIGACTION: usize = 174;
    pub const RT_SIGPROCMASK: usize = 175;
    pub const RT_SIGSUSPEND: usize = 179;
    pub const SIGALTSTACK: usize = 186;
    pub const TKILL: usize = 238;
    pub const FUTEX: usize = 240;
    pub const EVENTFD2: usize = 328;
    pub const EPOLL_PWAIT: usize = 319;
    pub const EPOLL_CTL: usize = 255;
    pub const EPOLL_CREATE1: usize = 329;
    pub const CLOCK_GETTIME: usize = 265;
    pub const CLOCK_GETRES: usize = 266;
    pub const NANOSLEEP: usize = 162;
    pub const CLOCK_NANOSLEEP: usize = 407;
    pub const TIMERFD_CREATE: usize = 322;
    pub const TIMERFD_SETTIME: usize = 411;
    pub const TIMERFD_GETTIME: usize = 410;
    pub const GETTIMEOFDAY: usize = 78;
    pub const TGKILL: usize = 270;
    pub const CLONE: usize = 120;
    pub const VFORK: usize = 190;
    pub const UNAME: usize = 122;
    pub const REBOOT: usize = 88;
    pub const MPROTECT: usize = 125;
    pub const GETCWD: usize = 183;
    pub const MMAP2: usize = 192;
    pub const FSTAT64: usize = 197;
    pub const GETDENTS64: usize = 220;
    pub const FCNTL: usize = 221;
    pub const EXIT_GROUP: usize = 252;
    pub const OPENAT: usize = 295;
    pub const MKDIRAT: usize = 296;
    pub const FSTATAT64: usize = 300;
    pub const UNLINKAT: usize = 301;
    pub const LINKAT: usize = 303;
    pub const RENAMEAT: usize = 302;
    pub const SYMLINKAT: usize = 304;
    pub const READLINKAT: usize = 305;
    pub const FCHMODAT: usize = 306;
    pub const UTIMENSAT: usize = 320;
    pub const DUP3: usize = 330;
    pub const PIPE2: usize = 331;
    pub const PPOLL: usize = 414;
}

#[cfg(target_arch = "aarch64")]
mod nr {
    pub const GETCWD: usize = 17;
    pub const DUP: usize = 23;
    pub const DUP3: usize = 24;
    pub const FCNTL: usize = 25;
    pub const IOCTL: usize = 29;
    pub const MKDIRAT: usize = 34;
    pub const UNLINKAT: usize = 35;
    pub const LINKAT: usize = 37;
    pub const SYMLINKAT: usize = 36;
    pub const RENAMEAT: usize = 38;
    pub const CHDIR: usize = 49;
    pub const FCHMODAT: usize = 53;
    pub const OPENAT: usize = 56;
    pub const CLOSE: usize = 57;
    pub const PIPE2: usize = 59;
    pub const GETDENTS64: usize = 61;
    pub const LSEEK: usize = 62;
    pub const READ: usize = 63;
    pub const WRITE: usize = 64;
    pub const PPOLL: usize = 73;
    pub const READLINKAT: usize = 78;
    pub const FSTATAT: usize = 79;
    pub const FSTAT: usize = 80;
    pub const UTIMENSAT: usize = 88;
    pub const EXIT_GROUP: usize = 94;
    pub const UNAME: usize = 160;
    pub const REBOOT: usize = 142;
    pub const GETPID: usize = 172;
    pub const SETUID: usize = 146;
    pub const GETEUID: usize = 175;
    pub const GETTID: usize = 178;
    pub const EXIT: usize = 93;
    pub const SCHED_YIELD: usize = 124;
    pub const GETRUSAGE: usize = 165;
    pub const SOCKETPAIR: usize = 199;
    pub const SYSINFO: usize = 179;
    pub const SENDMSG: usize = 211;
    pub const RECVMSG: usize = 212;
    pub const INOTIFY_INIT1: usize = 26;
    pub const INOTIFY_ADD_WATCH: usize = 27;
    pub const GETPPID: usize = 173;
    pub const SETPGID: usize = 154;
    pub const GETPGID: usize = 155;
    pub const GETSID: usize = 156;
    pub const SETSID: usize = 157;
    pub const SETPRIORITY: usize = 140;
    pub const FUTEX: usize = 98;
    pub const EVENTFD2: usize = 19;
    pub const EPOLL_PWAIT: usize = 22;
    pub const EPOLL_CTL: usize = 21;
    pub const EPOLL_CREATE1: usize = 20;
    pub const CLOCK_GETTIME: usize = 113;
    pub const CLOCK_GETRES: usize = 114;
    pub const NANOSLEEP: usize = 101;
    pub const CLOCK_NANOSLEEP: usize = 115;
    pub const TIMERFD_CREATE: usize = 85;
    pub const TIMERFD_SETTIME: usize = 86;
    pub const TIMERFD_GETTIME: usize = 87;
    pub const GETTIMEOFDAY: usize = 169;
    pub const BRK: usize = 214;
    pub const MUNMAP: usize = 215;
    pub const CLONE: usize = 220;
    pub const EXECVE: usize = 221;
    pub const MMAP: usize = 222;
    pub const MPROTECT: usize = 226;
    pub const WAIT4: usize = 260;
    pub const KILL: usize = 129;
    pub const TGKILL: usize = 131;
    pub const RT_SIGACTION: usize = 134;
    pub const RT_SIGPROCMASK: usize = 135;
    pub const RT_SIGSUSPEND: usize = 133;
    pub const SIGALTSTACK: usize = 132;
}

pub fn setuid(uid: u32) -> isize {
    // SAFETY: integer argument only.
    unsafe { syscall1(nr::SETUID, uid as usize) }
}

pub fn geteuid() -> u32 {
    // SAFETY: takes no arguments and cannot fail.
    unsafe { syscall1(nr::GETEUID, 0) as u32 }
}

/// reboot(2) with the Linux magic numbers: restart, halt or power off.
pub fn reboot(command: u32) -> isize {
    // SAFETY: integer arguments only.
    unsafe { syscall4(nr::REBOOT, 0xfee1_dead, 672_274_793, command as usize, 0) }
}

/// # Safety
///
/// The syscall number must be valid for this target's Linux ABI, and any pointer argument must be valid for the access the kernel performs for the duration of the call.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub unsafe fn syscall6(
    number: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> isize {
    let ret: isize;
    // SAFETY: inline asm issuing the Linux syscall instruction for this arch; registers and
    // clobbers follow the kernel ABI.
    unsafe {
        core::arch::asm!(
            "syscall",
            inout("rax") number => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            in("r10") a4,
            in("r8") a5,
            in("r9") a6,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    ret
}

/// # Safety
///
/// The syscall number must be valid for this target's Linux ABI, and any pointer argument must be valid for the access the kernel performs for the duration of the call.
#[cfg(target_arch = "x86")]
#[inline(always)]
pub unsafe fn syscall6(
    number: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> isize {
    let args = [number, a1, a2, a3, a4, a5, a6];
    let ret: isize;
    // SAFETY: inline asm issuing the Linux syscall instruction for this arch; registers and
    // clobbers follow the kernel ABI.
    unsafe {
        core::arch::asm!(
            "push ebx",
            "push esi",
            "push ebp",
            "mov eax, [ecx + 0]",
            "mov ebx, [ecx + 4]",
            "mov edx, [ecx + 12]",
            "mov esi, [ecx + 16]",
            "mov edi, [ecx + 20]",
            "mov ebp, [ecx + 24]",
            "mov ecx, [ecx + 8]",
            "int 0x80",
            "pop ebp",
            "pop esi",
            "pop ebx",
            inout("ecx") args.as_ptr() => _,
            out("eax") ret,
            out("edx") _,
            out("edi") _,
        );
    }
    ret
}

/// # Safety
///
/// The syscall number must be valid for this target's Linux ABI, and any pointer argument must be valid for the access the kernel performs for the duration of the call.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub unsafe fn syscall6(
    number: usize,
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> isize {
    let ret: isize;
    // SAFETY: inline asm issuing the Linux syscall instruction for this arch; registers and
    // clobbers follow the kernel ABI.
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") number,
            inout("x0") a1 => ret,
            in("x1") a2,
            in("x2") a3,
            in("x3") a4,
            in("x4") a5,
            in("x5") a6,
            options(nostack),
        );
    }
    ret
}

/// # Safety
///
/// The syscall number must be valid for this target's Linux ABI, and any pointer argument must be valid for the access the kernel performs for the duration of the call.
#[inline(always)]
pub unsafe fn syscall1(number: usize, a1: usize) -> isize {
    // SAFETY: forwards the caller's obligations from this function's `# Safety` section.
    unsafe { syscall6(number, a1, 0, 0, 0, 0, 0) }
}

/// # Safety
///
/// The syscall number must be valid for this target's Linux ABI, and any pointer argument must be valid for the access the kernel performs for the duration of the call.
#[inline(always)]
pub unsafe fn syscall2(number: usize, a1: usize, a2: usize) -> isize {
    // SAFETY: forwards the caller's obligations from this function's `# Safety` section.
    unsafe { syscall6(number, a1, a2, 0, 0, 0, 0) }
}

/// # Safety
///
/// The syscall number must be valid for this target's Linux ABI, and any pointer argument must be valid for the access the kernel performs for the duration of the call.
#[inline(always)]
pub unsafe fn syscall3(number: usize, a1: usize, a2: usize, a3: usize) -> isize {
    // SAFETY: forwards the caller's obligations from this function's `# Safety` section.
    unsafe { syscall6(number, a1, a2, a3, 0, 0, 0) }
}

/// # Safety
///
/// The syscall number must be valid for this target's Linux ABI, and any pointer argument must be valid for the access the kernel performs for the duration of the call.
#[inline(always)]
pub unsafe fn syscall4(number: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> isize {
    // SAFETY: forwards the caller's obligations from this function's `# Safety` section.
    unsafe { syscall6(number, a1, a2, a3, a4, 0, 0) }
}

/// Linux `struct sigaction` layout for the three supported ABIs.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SigAction {
    pub handler: usize,
    pub flags: usize,
    pub restorer: usize,
    pub mask: u64,
}

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".global iron_rt_sigreturn_trampoline",
    "iron_rt_sigreturn_trampoline:",
    "mov rax, 15",
    "syscall",
    "ud2",
);
#[cfg(target_arch = "x86")]
core::arch::global_asm!(
    ".global iron_rt_sigreturn_trampoline",
    "iron_rt_sigreturn_trampoline:",
    "mov eax, 173",
    "int 0x80",
    "ud2",
);
#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".global iron_rt_sigreturn_trampoline",
    "iron_rt_sigreturn_trampoline:",
    "mov x8, #139",
    "svc #0",
    "brk #0",
);

unsafe extern "C" {
    fn iron_rt_sigreturn_trampoline();
}

/// Address of a leaf restorer which enters `rt_sigreturn` without changing the
/// user signal frame or clobbering its saved ABI state.
pub fn signal_restorer() -> usize {
    iron_rt_sigreturn_trampoline as *const () as usize
}

/// Installs a one-argument signal handler using the runtime's signal restorer.
pub fn sigaction(signal: usize, handler: usize, flags: usize) -> Result<(), i64> {
    sigaction_mask(signal, handler, flags, 0)
}

/// Installs a handler with an explicit signal mask. Handlers installed with
/// [`SA_SIGINFO`] take `(signal, *const siginfo_t, *const ucontext_t)`.
pub fn sigaction_mask(signal: usize, handler: usize, flags: usize, mask: u64) -> Result<(), i64> {
    let action = SigAction {
        handler,
        flags: flags | SA_RESTORER,
        restorer: signal_restorer(),
        mask,
    };
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe {
        syscall4(
            nr::RT_SIGACTION,
            signal,
            &action as *const SigAction as usize,
            0,
            8,
        )
    })
    .map(|_| ())
}

/// Sets or queries the alternate signal stack (`sigaltstack`). An
/// [`AltStack`] with `SS_DISABLE` disables it again.
pub fn sigaltstack(stack: Option<&AltStack>, old: Option<&mut AltStack>) -> Result<(), i64> {
    let new_ptr = stack.map_or(0, |value| value as *const AltStack as usize);
    let old_ptr = old.map_or(0, |value| value as *mut AltStack as usize);
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall2(nr::SIGALTSTACK, new_ptr, old_ptr) }).map(|_| ())
}

pub fn sigprocmask(how: usize, set: Option<&u64>, old_set: Option<&mut u64>) -> Result<(), i64> {
    let set_ptr = set.map_or(0, |mask| mask as *const u64 as usize);
    let old_ptr = old_set.map_or(0, |mask| mask as *mut u64 as usize);
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall4(nr::RT_SIGPROCMASK, how, set_ptr, old_ptr, 8) }).map(|_| ())
}

/// Waits with `mask` until a handler has run; always returns an error (`EINTR`).
pub fn sigsuspend(mask: u64) -> Result<(), i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; the mask outlives the call.
    check(unsafe { syscall2(nr::RT_SIGSUSPEND, &mask as *const u64 as usize, 8) }).map(|_| ())
}

pub fn kill(pid: isize, signal: usize) -> Result<(), i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall2(nr::KILL, pid as usize, signal) }).map(|_| ())
}

pub fn tkill(tid: usize, signal: usize) -> Result<(), i64> {
    #[cfg(target_arch = "aarch64")]
    {
        let _ = (tid, signal);
        Err(ENOSYS)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
        // integers.
        check(unsafe { syscall2(nr::TKILL, tid, signal) }).map(|_| ())
    }
}

pub fn tgkill(tgid: usize, tid: usize, signal: usize) -> Result<(), i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall3(nr::TGKILL, tgid, tid, signal) }).map(|_| ())
}

fn check(value: isize) -> Result<usize, i64> {
    if value < 0 {
        Err((-value) as i64)
    } else {
        Ok(value as usize)
    }
}

/// Copies `path` into a stack buffer with a trailing NUL byte (`PATH_MAX` max).
fn with_cstr<R>(path: &str, body: impl FnOnce(*const c_char) -> Result<R, i64>) -> Result<R, i64> {
    let bytes = path.as_bytes();
    if bytes.len() >= 4096 {
        return Err(ENAMETOOLONG);
    }
    let mut buf = [0u8; 4096];
    buf[..bytes.len()].copy_from_slice(bytes);
    buf[bytes.len()] = 0;
    body(buf.as_ptr().cast())
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Stat {
    pub ino: u64,
    pub mode: u32,
    pub links: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub size: u64,
    pub mtime_sec: u64,
    pub mtime_nsec: u64,
}

fn u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

fn decode_stat(raw: &[u8]) -> Stat {
    #[cfg(target_arch = "x86_64")]
    {
        Stat {
            ino: u64_le(raw, 8),
            links: u64_le(raw, 16) as u32,
            mode: u32_le(raw, 24),
            uid: u32_le(raw, 28),
            gid: u32_le(raw, 32),
            rdev: u64_le(raw, 40),
            size: u64_le(raw, 48),
            mtime_sec: u64_le(raw, 88),
            mtime_nsec: u64_le(raw, 96),
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        Stat {
            ino: u64_le(raw, 8),
            mode: u32_le(raw, 16),
            links: u32_le(raw, 20),
            uid: u32_le(raw, 24),
            gid: u32_le(raw, 28),
            rdev: u64_le(raw, 32),
            size: u64_le(raw, 48),
            mtime_sec: u64_le(raw, 88),
            mtime_nsec: u64_le(raw, 96),
        }
    }
    #[cfg(target_arch = "x86")]
    {
        Stat {
            ino: u64_le(raw, 88),
            mode: u32_le(raw, 16),
            links: u32_le(raw, 20),
            uid: u32_le(raw, 24),
            gid: u32_le(raw, 28),
            rdev: u64_le(raw, 32),
            size: u64_le(raw, 44),
            mtime_sec: u32_le(raw, 72) as u64,
            mtime_nsec: u32_le(raw, 76) as u64,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UtsName {
    pub sysname: [u8; 65],
    pub nodename: [u8; 65],
    pub release: [u8; 65],
    pub version: [u8; 65],
    pub machine: [u8; 65],
    pub domainname: [u8; 65],
}

impl UtsName {
    pub fn field_str(field: &[u8; 65]) -> &str {
        let len = field.iter().position(|&b| b == 0).unwrap_or(field.len());
        core::str::from_utf8(&field[..len]).unwrap_or("")
    }
}

pub fn exit_group(code: i32) -> ! {
    // SAFETY: exit_group takes one integer argument and never returns.
    unsafe {
        syscall1(nr::EXIT_GROUP, code as usize);
    }
    loop {
        core::hint::spin_loop();
    }
}

pub fn brk(addr: usize) -> usize {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    let r = unsafe { syscall1(nr::BRK, addr) };
    if r < 0 { 0 } else { r as usize }
}

pub fn read(fd: usize, buf: &mut [u8]) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall3(nr::READ, fd, buf.as_mut_ptr() as usize, buf.len()) })
}

pub fn write(fd: usize, buf: &[u8]) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall3(nr::WRITE, fd, buf.as_ptr() as usize, buf.len()) })
}

pub fn write_all(fd: usize, mut buf: &[u8]) -> Result<(), i64> {
    while !buf.is_empty() {
        let n = write(fd, buf)?;
        if n == 0 {
            return Err(ENOSPC);
        }
        buf = &buf[n..];
    }
    Ok(())
}

pub fn openat(dirfd: isize, path: &str, flags: usize, mode: u32) -> Result<usize, i64> {
    with_cstr(path, |ptr| {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe {
            syscall4(
                nr::OPENAT,
                dirfd as usize,
                ptr as usize,
                flags,
                mode as usize,
            )
        })
    })
}

pub fn close(fd: usize) -> Result<(), i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall1(nr::CLOSE, fd) }).map(|_| ())
}

pub fn lseek(fd: usize, offset: isize, whence: usize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall3(nr::LSEEK, fd, offset as usize, whence) })
}

pub fn fstat(fd: usize) -> Result<Stat, i64> {
    let mut raw = [0u8; 160];
    #[cfg(target_arch = "x86")]
    let nr_stat = nr::FSTAT64;
    #[cfg(not(target_arch = "x86"))]
    let nr_stat = nr::FSTAT;
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall2(nr_stat, fd, raw.as_mut_ptr() as usize) })?;
    Ok(decode_stat(&raw))
}

pub fn fstatat(dirfd: isize, path: &str, follow: bool) -> Result<Stat, i64> {
    let flags = if follow { 0 } else { AT_SYMLINK_NOFOLLOW };
    let mut raw = [0u8; 160];
    #[cfg(target_arch = "x86")]
    let nr_statat = nr::FSTATAT64;
    #[cfg(not(target_arch = "x86"))]
    let nr_statat = nr::FSTATAT;
    with_cstr(path, |ptr| {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe {
            syscall4(
                nr_statat,
                dirfd as usize,
                ptr as usize,
                raw.as_mut_ptr() as usize,
                flags,
            )
        })
    })?;
    Ok(decode_stat(&raw))
}

pub fn getdents64(fd: usize, buf: &mut [u8]) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall3(nr::GETDENTS64, fd, buf.as_mut_ptr() as usize, buf.len()) })
}

pub fn mkdirat(dirfd: isize, path: &str, mode: u32) -> Result<(), i64> {
    with_cstr(path, |ptr| {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe { syscall3(nr::MKDIRAT, dirfd as usize, ptr as usize, mode as usize) })
    })
    .map(|_| ())
}

pub fn unlinkat(dirfd: isize, path: &str, remove_dir: bool) -> Result<(), i64> {
    let flags = if remove_dir { AT_REMOVEDIR } else { 0 };
    with_cstr(path, |ptr| {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe { syscall3(nr::UNLINKAT, dirfd as usize, ptr as usize, flags) })
    })
    .map(|_| ())
}

pub fn renameat(old_dirfd: isize, old: &str, new_dirfd: isize, new: &str) -> Result<(), i64> {
    with_cstr(old, |old_ptr| {
        with_cstr(new, |new_ptr| {
            // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments
            // refer to live buffers sized as the syscall expects.
            check(unsafe {
                syscall4(
                    nr::RENAMEAT,
                    old_dirfd as usize,
                    old_ptr as usize,
                    new_dirfd as usize,
                    new_ptr as usize,
                )
            })
        })
    })
    .map(|_| ())
}

pub fn linkat(old_dirfd: isize, old: &str, new_dirfd: isize, new: &str) -> Result<(), i64> {
    with_cstr(old, |old_ptr| {
        with_cstr(new, |new_ptr| {
            // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments
            // refer to live buffers sized as the syscall expects.
            check(unsafe {
                syscall6(
                    nr::LINKAT,
                    old_dirfd as usize,
                    old_ptr as usize,
                    new_dirfd as usize,
                    new_ptr as usize,
                    0,
                    0,
                )
            })
        })
        .map(|_| ())
    })
}

pub fn symlinkat(target: &str, new_dirfd: isize, linkpath: &str) -> Result<(), i64> {
    with_cstr(target, |target_ptr| {
        with_cstr(linkpath, |link_ptr| {
            // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments
            // refer to live buffers sized as the syscall expects.
            check(unsafe {
                syscall3(
                    nr::SYMLINKAT,
                    target_ptr as usize,
                    new_dirfd as usize,
                    link_ptr as usize,
                )
            })
        })
    })
    .map(|_| ())
}

pub fn readlinkat(dirfd: isize, path: &str, buf: &mut [u8]) -> Result<usize, i64> {
    with_cstr(path, |ptr| {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe {
            syscall4(
                nr::READLINKAT,
                dirfd as usize,
                ptr as usize,
                buf.as_mut_ptr() as usize,
                buf.len(),
            )
        })
    })
}

pub fn fchmodat(dirfd: isize, path: &str, mode: u32) -> Result<(), i64> {
    with_cstr(path, |ptr| {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe { syscall3(nr::FCHMODAT, dirfd as usize, ptr as usize, mode as usize) })
    })
    .map(|_| ())
}

pub fn utimensat(dirfd: isize, path: &str) -> Result<(), i64> {
    with_cstr(path, |ptr| {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe { syscall4(nr::UTIMENSAT, dirfd as usize, ptr as usize, 0, 0) })
    })
    .map(|_| ())
}

/// Sets the modification time of `path`; the access time stays.
pub fn set_mtime(path: &str, sec: i64, nsec: i64) -> Result<(), i64> {
    const UTIME_OMIT: isize = (1 << 30) - 2;
    let times = [0isize, UTIME_OMIT, sec as isize, nsec as isize];
    with_cstr(path, |ptr| {
        // SAFETY: raw Linux syscall with the ABI number for this arch; `times` is two
        // `struct timespec` of two native words each.
        check(unsafe {
            syscall4(
                nr::UTIMENSAT,
                AT_FDCWD as usize,
                ptr as usize,
                times.as_ptr() as usize,
                0,
            )
        })
    })
    .map(|_| ())
}

pub fn getcwd(buf: &mut [u8]) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall2(nr::GETCWD, buf.as_mut_ptr() as usize, buf.len()) })
}

pub fn chdir(path: &str) -> Result<(), i64> {
    with_cstr(path, |ptr| {
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe { syscall1(nr::CHDIR, ptr as usize) })
    })
    .map(|_| ())
}

pub fn uname() -> Result<UtsName, i64> {
    let mut info = UtsName {
        sysname: [0; 65],
        nodename: [0; 65],
        release: [0; 65],
        version: [0; 65],
        machine: [0; 65],
        domainname: [0; 65],
    };
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall1(nr::UNAME, (&raw mut info) as usize) })?;
    Ok(info)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

#[cfg(target_pointer_width = "32")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Timespec {
    pub sec: i32,
    pub nsec: i32,
}

#[cfg(not(target_pointer_width = "32"))]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Timespec {
    pub sec: i64,
    pub nsec: i64,
}

#[cfg(target_pointer_width = "32")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Timeval {
    pub sec: i32,
    pub usec: i32,
}

#[cfg(not(target_pointer_width = "32"))]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Timeval {
    pub sec: i64,
    pub usec: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Timespec64 {
    sec: i64,
    nsec: i64,
}

pub fn clock_gettime(clock_id: usize) -> Result<Timespec, i64> {
    let mut time = Timespec::default();
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall2(nr::CLOCK_GETTIME, clock_id, (&raw mut time) as usize) })?;
    Ok(time)
}

pub fn gettimeofday() -> Result<Timeval, i64> {
    let mut time = Timeval::default();
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall2(nr::GETTIMEOFDAY, (&raw mut time) as usize, 0) })?;
    Ok(time)
}

pub fn clock_getres(clock_id: usize) -> Result<Timespec, i64> {
    let mut resolution = Timespec::default();
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall2(nr::CLOCK_GETRES, clock_id, (&raw mut resolution) as usize) })?;
    Ok(resolution)
}

/// `clock_nanosleep` and `timerfd_settime` flag for absolute deadlines.
pub const TIMER_ABSTIME: usize = 1;

pub fn nanosleep(seconds: i64, nanoseconds: i64) -> Result<(), i64> {
    // i386 needs the time64 entry point for a 64-bit `timespec`.
    #[cfg(target_arch = "x86")]
    return clock_nanosleep(1, 0, seconds, nanoseconds);
    #[cfg(not(target_arch = "x86"))]
    {
        let request = Timespec64 {
            sec: seconds,
            nsec: nanoseconds,
        };
        // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer
        // to live buffers sized as the syscall expects.
        check(unsafe { syscall2(nr::NANOSLEEP, (&raw const request) as usize, 0) })?;
        Ok(())
    }
}

pub fn clock_nanosleep(
    clock_id: usize,
    flags: usize,
    seconds: i64,
    nanoseconds: i64,
) -> Result<(), i64> {
    let request = Timespec64 {
        sec: seconds,
        nsec: nanoseconds,
    };
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe {
        syscall4(
            nr::CLOCK_NANOSLEEP,
            clock_id,
            flags,
            (&raw const request) as usize,
            0,
        )
    })?;
    Ok(())
}

pub fn timerfd_create(clock_id: usize, flags: usize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall2(nr::TIMERFD_CREATE, clock_id, flags) })
}

pub fn timerfd_settime(
    fd: usize,
    flags: usize,
    interval: (i64, i64),
    value: (i64, i64),
) -> Result<(), i64> {
    let spec = [
        Timespec64 {
            sec: interval.0,
            nsec: interval.1,
        },
        Timespec64 {
            sec: value.0,
            nsec: value.1,
        },
    ];
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall4(nr::TIMERFD_SETTIME, fd, flags, spec.as_ptr() as usize, 0) })?;
    Ok(())
}

pub fn timerfd_gettime(fd: usize) -> Result<((i64, i64), (i64, i64)), i64> {
    let mut spec = [
        Timespec64 { sec: 0, nsec: 0 },
        Timespec64 { sec: 0, nsec: 0 },
    ];
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall2(nr::TIMERFD_GETTIME, fd, spec.as_mut_ptr() as usize) })?;
    Ok(((spec[0].sec, spec[0].nsec), (spec[1].sec, spec[1].nsec)))
}

pub fn pipe2(flags: usize) -> Result<(usize, usize), i64> {
    let mut fds = [0i32; 2];
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall2(nr::PIPE2, fds.as_mut_ptr() as usize, flags) })?;
    Ok((fds[0] as usize, fds[1] as usize))
}

pub fn dup(fd: usize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall1(nr::DUP, fd) })
}

pub fn dup3(oldfd: usize, newfd: usize, flags: usize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall3(nr::DUP3, oldfd, newfd, flags) })
}

pub fn dup2(oldfd: usize, newfd: usize) -> Result<usize, i64> {
    if oldfd == newfd {
        return fcntl(oldfd, F_GETFD, 0).map(|_| newfd);
    }
    dup3(oldfd, newfd, 0)
}

pub fn fork() -> Result<isize, i64> {
    // SAFETY: leaf inline asm issuing vfork/clone for this arch with the kernel register ABI;
    // kept inline so no Rust frame is shared with the child.
    check(unsafe { syscall6(nr::CLONE, SIGCHLD, 0, 0, 0, 0, 0) }).map(|pid| pid as isize)
}

/// Creates a child sharing the current address space; the kernel blocks the
/// parent until the child successfully execs another image or exits.
///
/// This must stay an inline leaf syscall: a normal Rust wrapper would leave a
/// live stack frame shared by parent and child, which execve could overwrite.
#[inline(always)]
pub fn vfork() -> isize {
    let ret: isize;
    // SAFETY: leaf inline asm issuing vfork/clone for this arch with the kernel register ABI;
    // kept inline so no Rust frame is shared with the child.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!(
            "syscall",
            inout("rax") nr::VFORK => ret,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    // SAFETY: leaf inline asm issuing vfork/clone for this arch with the kernel register ABI;
    // kept inline so no Rust frame is shared with the child.
    #[cfg(target_arch = "x86")]
    unsafe {
        core::arch::asm!(
            "int 0x80",
            inout("eax") nr::VFORK => ret,
            lateout("ecx") _,
            lateout("edx") _,
            options(nostack),
        );
    }
    // SAFETY: leaf inline asm issuing vfork/clone for this arch with the kernel register ABI;
    // kept inline so no Rust frame is shared with the child.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") nr::CLONE,
            inout("x0") (SIGCHLD | CLONE_VM | CLONE_VFORK) => ret,
            in("x1") 0usize,
            in("x2") 0usize,
            in("x3") 0usize,
            in("x4") 0usize,
            in("x5") 0usize,
            options(nostack),
        );
    }
    ret
}

pub fn getpid() -> usize {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    unsafe { syscall1(nr::GETPID, 0) as usize }
}

pub fn gettid() -> usize {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    unsafe { syscall1(nr::GETTID, 0) as usize }
}

pub fn getrusage(who: isize, usage: &mut [usize; 18]) -> isize {
    // SAFETY: `struct rusage` is 18 native words and `usage` is writable.
    unsafe { syscall2(nr::GETRUSAGE, who as usize, usage.as_mut_ptr() as usize) }
}

/// `socketpair(AF_UNIX, SOCK_STREAM)`.
pub fn socketpair(fds: &mut [i32; 2]) -> isize {
    // SAFETY: the kernel writes two `int`s into `fds`.
    unsafe { syscall4(nr::SOCKETPAIR, 1, 1, 0, fds.as_mut_ptr() as usize) }
}

/// `struct sysinfo`, as native words (14 cover it on every ABI).
pub fn sysinfo(info: &mut [usize; 14]) -> isize {
    // SAFETY: the kernel writes at most `size_of_val(info)` bytes (112 or 64).
    unsafe { syscall1(nr::SYSINFO, info.as_mut_ptr() as usize) }
}

/// `sendmsg`; `msg` is `struct msghdr` as seven native words.
pub fn sendmsg(fd: usize, msg: &[usize; 7], flags: usize) -> isize {
    // SAFETY: the pointers inside `msg` are the caller's live buffers.
    unsafe { syscall3(nr::SENDMSG, fd, msg.as_ptr() as usize, flags) }
}

/// `recvmsg`; see [`sendmsg`].
pub fn recvmsg(fd: usize, msg: &mut [usize; 7], flags: usize) -> isize {
    // SAFETY: the pointers inside `msg` are the caller's live writable buffers.
    unsafe { syscall3(nr::RECVMSG, fd, msg.as_mut_ptr() as usize, flags) }
}

pub fn inotify_init() -> isize {
    // SAFETY: no pointers.
    unsafe { syscall1(nr::INOTIFY_INIT1, 0) }
}

/// `path` must end in a NUL byte.
pub fn inotify_add_watch(fd: usize, path: &[u8], mask: u32) -> isize {
    // SAFETY: `path` is a live NUL-terminated buffer.
    unsafe {
        syscall3(
            nr::INOTIFY_ADD_WATCH,
            fd,
            path.as_ptr() as usize,
            mask as usize,
        )
    }
}

pub fn sched_yield() {
    // SAFETY: sched_yield takes no arguments and cannot fail in this kernel.
    unsafe {
        syscall1(nr::SCHED_YIELD, 0);
    }
}

/// Ends only the calling thread (Linux `exit`), unlike `exit_group`.
pub fn exit(code: i32) -> ! {
    // SAFETY: exit takes one integer argument and never returns.
    unsafe {
        syscall1(nr::EXIT, code as usize);
    }
    loop {
        core::hint::spin_loop();
    }
}

/// `clone` for a POSIX thread: shares the address space and starts on `stack`.
/// Returns 0 in the child; the child must not return from its own frame
/// without ending the thread.
pub fn clone_thread(
    flags: usize,
    stack: usize,
    parent_tid: *mut i32,
    child_tid: *mut i32,
) -> isize {
    let ret: isize;
    #[cfg(target_arch = "x86_64")]
    // SAFETY: leaf inline asm with the kernel's clone register ABI. The parent
    // and the child return through different stacks.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") nr::CLONE => ret,
            in("rdi") flags,
            in("rsi") stack,
            in("rdx") parent_tid as usize,
            in("r10") child_tid as usize,
            in("r8") 0usize,
            in("r9") 0usize,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    #[cfg(target_arch = "x86")]
    // SAFETY: as above, with the i386 `int 0x80` register ABI. `ebx`, `esi`
    // and `ebp` are callee-saved and reserved by LLVM, so they are saved and
    // filled here from a small argument block.
    unsafe {
        #[repr(C)]
        struct CloneArgs {
            flags: usize,
            stack: usize,
            parent_tid: usize,
            child_tid: usize,
        }
        let args = CloneArgs {
            flags,
            stack,
            parent_tid: parent_tid as usize,
            child_tid: child_tid as usize,
        };
        core::arch::asm!(
            "push ebx",
            "push esi",
            "push ebp",
            "mov ebx, [eax]",
            "mov ecx, [eax + 4]",
            "mov edx, [eax + 8]",
            "mov edi, [eax + 12]",
            "xor esi, esi",
            "xor ebp, ebp",
            "mov eax, {number}",
            "int 0x80",
            "pop ebp",
            "pop esi",
            "pop ebx",
            inout("eax") &args as *const CloneArgs => ret,
            number = const nr::CLONE,
            lateout("ecx") _,
            lateout("edx") _,
            lateout("edi") _,
        );
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: as above, with the AArch64 `svc` register ABI.
    unsafe {
        core::arch::asm!(
            "svc #0",
            in("x8") nr::CLONE,
            inout("x0") flags => ret,
            in("x1") stack,
            in("x2") parent_tid as usize,
            in("x3") 0usize,
            in("x4") child_tid as usize,
            in("x5") 0usize,
            options(nostack),
        );
    }
    ret
}

pub fn getppid() -> usize {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    unsafe { syscall1(nr::GETPPID, 0) as usize }
}

pub fn getpgid(pid: isize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall1(nr::GETPGID, pid as usize) })
}

pub fn getpgrp() -> Result<usize, i64> {
    // POSIX getpgrp() is equivalent to getpgid(0).
    getpgid(0)
}

pub fn setpgid(pid: isize, pgid: isize) -> Result<(), i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall2(nr::SETPGID, pid as usize, pgid as usize) }).map(|_| ())
}

pub const EFD_SEMAPHORE: usize = 1;
pub const EFD_NONBLOCK: usize = 0x800;
pub const EFD_CLOEXEC: usize = 0x8_0000;

pub fn eventfd(initial: u32, flags: usize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall2(nr::EVENTFD2, initial as usize, flags) })
}

/// Linux `epoll_event` is a packed 12-byte ABI structure on 64-bit targets too.
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct EpollEvent {
    pub events: u32,
    pub data: u64,
}

impl EpollEvent {
    pub const fn new(events: u32, data: u64) -> Self {
        Self { events, data }
    }

    pub fn events(self) -> u32 {
        self.events
    }

    pub fn data(self) -> u64 {
        self.data
    }
}

pub fn epoll_create1(flags: usize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall1(nr::EPOLL_CREATE1, flags) })
}

pub fn epoll_ctl(
    epfd: usize,
    operation: usize,
    fd: usize,
    event: Option<&EpollEvent>,
) -> Result<(), i64> {
    let pointer = event.map_or(0, |event| event as *const EpollEvent as usize);
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall4(nr::EPOLL_CTL, epfd, operation, fd, pointer) }).map(|_| ())
}

/// Waits through `epoll_pwait` with a NULL temporary signal mask.
pub fn epoll_wait(epfd: usize, events: &mut [EpollEvent], timeout_ms: i32) -> Result<usize, i64> {
    if events.is_empty() || events.len() > i32::MAX as usize {
        return Err(EINVAL);
    }
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe {
        syscall6(
            nr::EPOLL_PWAIT,
            epfd,
            events.as_mut_ptr() as usize,
            events.len(),
            timeout_ms as usize,
            0,
            8,
        )
    })
}

/// Linux private futex WAIT/WAKE subset used by early threaded runtimes.
pub fn futex(address: *const u32, operation: usize, value: usize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall6(nr::FUTEX, address as usize, operation, value, 0, 0, 0) })
}

pub fn getsid(pid: isize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall1(nr::GETSID, pid as usize) })
}

pub fn setsid() -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall1(nr::SETSID, 0) })
}

/// Sets the niceness of the calling thread; children inherit it.
pub fn nice(value: i32) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall3(nr::SETPRIORITY, 0, 0, value as usize) })
}

/// Calls `wait4` with an explicit user virtual address for the status word.
/// The kernel validates the address; this function never dereferences it.
pub fn waitpid_status_address(
    pid: isize,
    status_address: usize,
    options: usize,
) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall4(nr::WAIT4, pid as usize, status_address, options, 0) })
}

/// Linux `struct rusage`, including the fourteen trailing native `long` fields.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RUsage {
    pub utime: Timeval,
    pub stime: Timeval,
    pub maxrss: isize,
    pub ixrss: isize,
    pub idrss: isize,
    pub isrss: isize,
    pub minflt: isize,
    pub majflt: isize,
    pub nswap: isize,
    pub inblock: isize,
    pub oublock: isize,
    pub msgsnd: isize,
    pub msgrcv: isize,
    pub nsignals: isize,
    pub nvcsw: isize,
    pub nivcsw: isize,
}

/// `wait4` with a native-layout `rusage` output structure.
pub fn wait4(pid: isize, options: usize) -> Result<(usize, i32, RUsage), i64> {
    let mut status = 0i32;
    let mut usage = RUsage::default();
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    let reaped = check(unsafe {
        syscall4(
            nr::WAIT4,
            pid as usize,
            (&raw mut status) as usize,
            options,
            (&raw mut usage) as usize,
        )
    })?;
    Ok((reaped, status, usage))
}

pub fn waitpid(pid: isize, options: usize) -> Result<(usize, i32), i64> {
    let mut status: i32 = 0;
    let reaped = waitpid_status_address(pid, (&raw mut status) as usize, options)?;
    Ok((reaped, status))
}

/// Replaces the current process with `path` using stack-allocated argument storage
/// (`<= 16` args/envs, total `<= 2048` bytes).
pub fn execve(path: &str, argv: &[&str], envp: &[&str]) -> i64 {
    if argv.len() > 16 || envp.len() > 16 {
        return E2BIG;
    }
    let mut buf = [0u8; 2048];
    let mut off = 0usize;
    let mut push_str = |s: &str| -> Option<*const u8> {
        let bytes = s.as_bytes();
        if off + bytes.len() + 1 > buf.len() {
            return None;
        }
        let ptr = buf[off..].as_ptr();
        buf[off..off + bytes.len()].copy_from_slice(bytes);
        buf[off + bytes.len()] = 0;
        off += bytes.len() + 1;
        Some(ptr)
    };
    let Some(path_ptr) = push_str(path) else {
        return ENAMETOOLONG;
    };
    let mut argv_ptrs = [core::ptr::null::<u8>(); 17];
    for (i, &arg) in argv.iter().enumerate() {
        let Some(p) = push_str(arg) else {
            return E2BIG;
        };
        argv_ptrs[i] = p;
    }
    let mut envp_ptrs = [core::ptr::null::<u8>(); 17];
    for (i, &env) in envp.iter().enumerate() {
        let Some(p) = push_str(env) else {
            return E2BIG;
        };
        envp_ptrs[i] = p;
    }
    // SAFETY: raw execve; path and the argv/envp pointer arrays are NUL-terminated and stay
    // alive for the call.
    let ret = unsafe {
        syscall3(
            nr::EXECVE,
            path_ptr as usize,
            argv_ptrs.as_ptr() as usize,
            envp_ptrs.as_ptr() as usize,
        )
    };
    (-ret) as i64
}

pub fn mmap_anon(len: usize, prot: usize) -> Result<usize, i64> {
    mmap_at(0, len, prot, MAP_PRIVATE | MAP_ANONYMOUS)
}

/// Anonymous memory at exactly `address`, replacing what was mapped there.
pub fn mmap_fixed(address: usize, len: usize, prot: usize) -> Result<usize, i64> {
    const MAP_FIXED: usize = 0x10;
    mmap_at(address, len, prot, MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED)
}

fn mmap_at(address: usize, len: usize, prot: usize, flags: usize) -> Result<usize, i64> {
    #[cfg(target_arch = "x86")]
    let nr_mmap = nr::MMAP2;
    #[cfg(not(target_arch = "x86"))]
    let nr_mmap = nr::MMAP;
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall6(nr_mmap, address, len, prot, flags, usize::MAX, 0) })
}

pub fn mprotect(addr: usize, len: usize, prot: usize) -> Result<(), i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall3(nr::MPROTECT, addr, len, prot) }).map(|_| ())
}

pub fn munmap(addr: usize, len: usize) -> Result<(), i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall2(nr::MUNMAP, addr, len) }).map(|_| ())
}

pub fn fcntl(fd: usize, cmd: usize, arg: usize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; all arguments are plain
    // integers.
    check(unsafe { syscall3(nr::FCNTL, fd, cmd, arg) })
}

pub fn ioctl(fd: usize, request: usize, arg: usize) -> Result<usize, i64> {
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall3(nr::IOCTL, fd, request, arg) })
}

/// Opens the Unix98 PTY multiplexer (`/dev/ptmx`).
pub fn posix_openpt(flags: usize) -> Result<usize, i64> {
    openat(AT_FDCWD, "/dev/ptmx", O_RDWR | O_NOCTTY | flags, 0)
}

/// Validates a PTY master. Ownership is uniform in the current single-user
/// kernel, so no chown/chmod operation is needed for the slave node.
pub fn grantpt(fd: usize) -> Result<(), i64> {
    let mut number = 0u32;
    ioctl(fd, TIOCGPTN, (&raw mut number) as usize).map(|_| ())
}

/// Unlocks the slave device associated with a PTY master.
pub fn unlockpt(fd: usize) -> Result<(), i64> {
    let locked = 0i32;
    ioctl(fd, TIOCSPTLCK, (&raw const locked) as usize).map(|_| ())
}

/// Returns the `/dev/pts/N` path for an unlocked PTY master.
pub fn ptsname(fd: usize) -> Result<alloc::string::String, i64> {
    let mut number = 0u32;
    ioctl(fd, TIOCGPTN, (&raw mut number) as usize)?;
    Ok(alloc::format!("/dev/pts/{number}"))
}

/// Opens both endpoints of a fresh Unix98 PTY pair.
pub fn openpty() -> Result<(usize, usize), i64> {
    let master = posix_openpt(0)?;
    if let Err(error) = grantpt(master).and_then(|_| unlockpt(master)) {
        let _ = close(master);
        return Err(error);
    }
    let path = match ptsname(master) {
        Ok(path) => path,
        Err(error) => {
            let _ = close(master);
            return Err(error);
        }
    };
    match openat(AT_FDCWD, &path, O_RDWR | O_NOCTTY, 0) {
        Ok(slave) => Ok((master, slave)),
        Err(error) => {
            let _ = close(master);
            Err(error)
        }
    }
}

/// Linux asm-generic/x86 termios layout used by TCGETS/TCSETS.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Termios {
    pub iflag: u32,
    pub oflag: u32,
    pub cflag: u32,
    pub lflag: u32,
    pub line: u8,
    pub cc: [u8; 19],
}

pub const TCGETS: usize = 0x5401;
pub const TCSETS: usize = 0x5402;
pub const TCSETSW: usize = 0x5403;
pub const TCSETSF: usize = 0x5404;

pub fn tcgetattr(fd: usize) -> Result<Termios, i64> {
    let mut settings = Termios {
        iflag: 0,
        oflag: 0,
        cflag: 0,
        lflag: 0,
        line: 0,
        cc: [0; 19],
    };
    ioctl(fd, TCGETS, (&raw mut settings) as usize)?;
    Ok(settings)
}

pub fn tcsetattr(fd: usize, settings: &Termios) -> Result<(), i64> {
    ioctl(fd, TCSETS, (&raw const *settings) as usize).map(|_| ())
}

pub const TIOCGPGRP: usize = 0x540f;
pub const TIOCSPGRP: usize = 0x5410;

pub fn tcgetpgrp(fd: usize) -> Result<usize, i64> {
    let mut pgid = 0i32;
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall3(nr::IOCTL, fd, TIOCGPGRP, (&raw mut pgid) as usize) })?;
    if pgid <= 0 {
        Err(EINVAL)
    } else {
        Ok(pgid as usize)
    }
}

pub fn tcsetpgrp(fd: usize, pgid: usize) -> Result<(), i64> {
    if pgid == 0 || pgid > i32::MAX as usize {
        return Err(EINVAL);
    }
    let pgid = pgid as i32;
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall3(nr::IOCTL, fd, TIOCSPGRP, (&raw const pgid) as usize) }).map(|_| ())
}

pub fn ioctl_fionread(fd: usize) -> Result<i32, i64> {
    let mut available: i32 = 0;
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe { syscall3(nr::IOCTL, fd, FIONREAD, (&raw mut available) as usize) })?;
    Ok(available)
}

pub fn ppoll(fds: &mut [PollFd], timeout_ms: Option<u64>) -> Result<usize, i64> {
    let ts = timeout_ms.map(|ms| Timespec64 {
        sec: (ms / 1000) as i64,
        nsec: ((ms % 1000) * 1_000_000) as i64,
    });
    let ts_ptr = ts.as_ref().map_or(0, |t| (t as *const Timespec64) as usize);
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    check(unsafe {
        syscall6(
            nr::PPOLL,
            fds.as_mut_ptr() as usize,
            fds.len(),
            ts_ptr,
            0,
            8,
            0,
        )
    })
}

pub fn is_tty(fd: usize) -> bool {
    let mut winsz = [0u16; 4];
    // SAFETY: raw Linux syscall with the ABI number for this arch; pointer arguments refer to
    // live buffers sized as the syscall expects.
    unsafe { syscall3(nr::IOCTL, fd, TIOCGWINSZ, winsz.as_mut_ptr() as usize) >= 0 }
}

pub fn strerror(errno: i64) -> &'static str {
    match errno {
        EPERM => "Operation not permitted",
        ENOENT => "No such file or directory",
        EINTR => "Interrupted system call",
        EIO => "I/O error",
        E2BIG => "Argument list too long",
        ENOEXEC => "Exec format error",
        EBADF => "Bad file descriptor",
        ECHILD => "No child processes",
        EAGAIN => "Resource temporarily unavailable",
        ENOMEM => "Cannot allocate memory",
        EACCES => "Permission denied",
        EFAULT => "Bad address",
        EEXIST => "File exists",
        ENOTDIR => "Not a directory",
        EISDIR => "Is a directory",
        EINVAL => "Invalid argument",
        EFBIG => "File too large",
        ENOSPC => "No space left on device",
        ESPIPE => "Illegal seek",
        EPIPE => "Broken pipe",
        ERANGE => "Result too large",
        ENAMETOOLONG => "File name too long",
        ENOSYS => "Function not implemented",
        ENOTEMPTY => "Directory not empty",
        ELOOP => "Too many levels of symbolic links",
        3 => "No such process",
        6 => "No such device or address",
        15 => "Block device required",
        16 => "Device or resource busy",
        18 => "Invalid cross-device link",
        19 => "No such device",
        23 => "Too many open files in system",
        24 => "Too many open files",
        25 => "Inappropriate ioctl for device",
        26 => "Text file busy",
        30 => "Read-only file system",
        31 => "Too many links",
        33 => "Numerical argument out of domain",
        35 => "Resource deadlock avoided",
        37 => "No locks available",
        61 => "No data available",
        62 => "Timer expired",
        71 => "Protocol error",
        74 => "Bad message",
        75 => "Value too large for defined data type",
        84 => "Invalid or incomplete multibyte or wide character",
        88 => "Socket operation on non-socket",
        89 => "Destination address required",
        90 => "Message too long",
        92 => "Protocol not available",
        93 => "Protocol not supported",
        95 => "Operation not supported",
        97 => "Address family not supported by protocol",
        98 => "Address already in use",
        99 => "Cannot assign requested address",
        100 => "Network is down",
        101 => "Network is unreachable",
        103 => "Software caused connection abort",
        104 => "Connection reset by peer",
        105 => "No buffer space available",
        106 => "Transport endpoint is already connected",
        107 => "Transport endpoint is not connected",
        110 => "Connection timed out",
        111 => "Connection refused",
        112 => "Host is down",
        113 => "No route to host",
        114 => "Operation already in progress",
        115 => "Operation now in progress",
        122 => "Disk quota exceeded",
        125 => "Operation canceled",
        _ => "Unknown error",
    }
}

#[cfg(test)]
mod strerror_tests {
    use super::{EINTR, EIO, ENOENT, EPERM, strerror};

    #[test]
    fn maps_common_errno_values_without_falling_through() {
        assert_eq!(strerror(EPERM), "Operation not permitted");
        assert_eq!(strerror(ENOENT), "No such file or directory");
        assert_eq!(strerror(EINTR), "Interrupted system call");
        assert_eq!(strerror(EIO), "I/O error");
        assert_eq!(strerror(999), "Unknown error");
    }
}

// --- Calls used by the ironbox tools ---

#[cfg(target_arch = "x86_64")]
mod nr_tools {
    pub const FCHOWNAT: usize = 260;
    pub const FTRUNCATE: usize = 77;
    pub const GETUID: usize = 102;
    pub const GETGID: usize = 104;
    pub const GETGROUPS: usize = 115;
    pub const STATFS: usize = 137;
    pub const UMASK: usize = 95;
    pub const SYNC: usize = 162;
    pub const MOUNT: usize = 165;
    pub const UMOUNT: usize = 166;
    pub const SCHED_GETAFFINITY: usize = 204;
}
#[cfg(target_arch = "x86")]
mod nr_tools {
    pub const FCHOWNAT: usize = 298;
    pub const FTRUNCATE: usize = 194; // ftruncate64
    pub const GETUID: usize = 199;
    pub const GETGID: usize = 200;
    pub const GETGROUPS: usize = 205;
    pub const STATFS: usize = 268; // statfs64
    pub const UMASK: usize = 60;
    pub const SYNC: usize = 36;
    pub const MOUNT: usize = 21;
    pub const UMOUNT: usize = 52;
    pub const SCHED_GETAFFINITY: usize = 242;
}
#[cfg(target_arch = "aarch64")]
mod nr_tools {
    pub const FCHOWNAT: usize = 54;
    pub const FTRUNCATE: usize = 46;
    pub const GETUID: usize = 174;
    pub const GETGID: usize = 176;
    pub const GETGROUPS: usize = 158;
    pub const STATFS: usize = 43;
    pub const UMASK: usize = 166;
    pub const SYNC: usize = 81;
    pub const MOUNT: usize = 40;
    pub const UMOUNT: usize = 39;
    pub const SCHED_GETAFFINITY: usize = 123;
}

/// `u32::MAX` leaves that id unchanged.
pub fn fchownat(path: &str, uid: u32, gid: u32, follow: bool) -> Result<(), i64> {
    const AT_SYMLINK_NOFOLLOW: usize = 0x100;
    with_cstr(path, |ptr| {
        // SAFETY: NUL-terminated path, plain integer arguments.
        check(unsafe {
            syscall6(
                nr_tools::FCHOWNAT,
                AT_FDCWD as usize,
                ptr as usize,
                uid as usize,
                gid as usize,
                if follow { 0 } else { AT_SYMLINK_NOFOLLOW },
                0,
            )
        })
    })
    .map(|_| ())
}

pub fn ftruncate(fd: usize, len: u64) -> Result<(), i64> {
    // i386 passes the 64-bit length in two registers.
    let high = if cfg!(target_arch = "x86") {
        (len >> 32) as usize
    } else {
        0
    };
    // SAFETY: plain integer arguments.
    check(unsafe { syscall3(nr_tools::FTRUNCATE, fd, len as usize, high) }).map(|_| ())
}

pub fn getuid() -> u32 {
    // SAFETY: no arguments.
    unsafe { syscall1(nr_tools::GETUID, 0) as u32 }
}

pub fn getgid() -> u32 {
    // SAFETY: no arguments.
    unsafe { syscall1(nr_tools::GETGID, 0) as u32 }
}

pub fn getgroups(groups: &mut [u32]) -> Result<usize, i64> {
    // SAFETY: the buffer holds `len` group ids.
    check(unsafe {
        syscall2(
            nr_tools::GETGROUPS,
            groups.len(),
            groups.as_mut_ptr() as usize,
        )
    })
}

pub struct StatFs {
    pub block_size: u64,
    pub blocks: u64,
    pub free: u64,
    pub available: u64,
}

/// Sets the file creation mask and returns the old one.
pub fn umask(mask: u32) -> u32 {
    // SAFETY: raw Linux syscall with the ABI number for this arch.
    unsafe { syscall1(nr_tools::UMASK, mask as usize) as u32 }
}

pub fn statfs(path: &str) -> Result<StatFs, i64> {
    let mut raw = [0u64; 16];
    with_cstr(path, |ptr| {
        let out = raw.as_mut_ptr() as usize;
        // SAFETY: NUL-terminated path; the buffer is larger than `struct statfs`.
        check(unsafe {
            if cfg!(target_arch = "x86") {
                // statfs64 takes the structure size (84) as its second argument.
                syscall3(nr_tools::STATFS, ptr as usize, 84, out)
            } else {
                syscall2(nr_tools::STATFS, ptr as usize, out)
            }
        })
    })?;
    Ok(if cfg!(target_arch = "x86") {
        // u32 type, u32 bsize, then u64 counters.
        StatFs {
            block_size: raw[0] >> 32,
            blocks: raw[1],
            free: raw[2],
            available: raw[3],
        }
    } else {
        StatFs {
            block_size: raw[1],
            blocks: raw[2],
            free: raw[3],
            available: raw[4],
        }
    })
}

/// Mounts `source` at `target`; an empty kind lets the kernel find out.
pub fn mount(source: &str, target: &str, kind: &str) -> Result<(), i64> {
    with_cstr(source, |source| {
        with_cstr(target, |target| {
            with_cstr(kind, |kind| {
                // SAFETY: three NUL-terminated texts, no flags and no data.
                check(unsafe {
                    syscall6(
                        nr_tools::MOUNT,
                        source as usize,
                        target as usize,
                        kind as usize,
                        0,
                        0,
                        0,
                    )
                })
                .map(|_| ())
            })
        })
    })
}

pub fn unmount(target: &str) -> Result<(), i64> {
    with_cstr(target, |target| {
        // SAFETY: a NUL-terminated text and no flags.
        check(unsafe { syscall2(nr_tools::UMOUNT, target as usize, 0) }).map(|_| ())
    })
}

pub fn sync() -> Result<(), i64> {
    // SAFETY: no arguments.
    check(unsafe { syscall1(nr_tools::SYNC, 0) }).map(|_| ())
}

/// Bytes written to the CPU mask of the calling process.
pub fn sched_getaffinity(mask: &mut [u8]) -> Result<usize, i64> {
    // SAFETY: the buffer holds `len` bytes.
    check(unsafe {
        syscall3(
            nr_tools::SCHED_GETAFFINITY,
            0,
            mask.len(),
            mask.as_mut_ptr() as usize,
        )
    })
}

/// [`execve`] without its argument count and size limits. Returns the errno.
pub fn execve_all(path: &str, argv: &[&str], envp: &[&str]) -> i64 {
    let c = |s: &str| {
        let mut v = alloc::vec::Vec::with_capacity(s.len() + 1);
        v.extend_from_slice(s.as_bytes());
        v.push(0);
        v
    };
    let strings: alloc::vec::Vec<_> = core::iter::once(&path)
        .chain(argv)
        .chain(envp)
        .map(|s| c(s))
        .collect();
    let pointers = |range: core::ops::Range<usize>| {
        let mut v: alloc::vec::Vec<*const u8> = strings[range].iter().map(|s| s.as_ptr()).collect();
        v.push(core::ptr::null());
        v
    };
    let args = pointers(1..1 + argv.len());
    let env = pointers(1 + argv.len()..strings.len());
    // SAFETY: all strings and both pointer arrays are NUL-terminated and alive.
    let result = unsafe {
        syscall3(
            nr::EXECVE,
            strings[0].as_ptr() as usize,
            args.as_ptr() as usize,
            env.as_ptr() as usize,
        )
    };
    (-result) as i64
}
