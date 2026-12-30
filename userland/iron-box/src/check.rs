#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use iron_rt::sys::{
    self, AT_FDCWD, EAGAIN, ECHILD, EPIPE, ESPIPE, F_GETFD, O_CLOEXEC, O_CREAT, O_NONBLOCK,
    O_TRUNC, O_WRONLY, POLLERR, POLLHUP, POLLIN, POLLOUT, PROT_READ, PROT_WRITE, PollFd, S_IFIFO,
    S_IFMT, WNOHANG,
};

static SIGNAL_SEEN: AtomicUsize = AtomicUsize::new(0);
static SIGINFO_SIGNAL: AtomicUsize = AtomicUsize::new(0);
static SIGINFO_CODE: AtomicUsize = AtomicUsize::new(0);
static SIGINFO_PID: AtomicUsize = AtomicUsize::new(0);
static SIGINFO_CONTEXT: AtomicUsize = AtomicUsize::new(0);
static SIGINFO_ON_ALT: AtomicUsize = AtomicUsize::new(0);
static SIGINFO_ONSTACK_FLAG: AtomicUsize = AtomicUsize::new(0);

const ALT_STACK_SIZE: usize = 16 * 1024;
#[repr(align(16))]
struct AlignedAltStack([u8; ALT_STACK_SIZE]);
// Must stay writable: the kernel copies the signal frame into it.
static mut ALT_STACK: AlignedAltStack = AlignedAltStack([0; ALT_STACK_SIZE]);

extern "C" fn check_signal_handler(signal: usize) {
    SIGNAL_SEEN.store(signal, Ordering::SeqCst);
}

/// Three-argument handler: reads `siginfo_t` and checks the alternate stack.
extern "C" fn check_siginfo_handler(signal: usize, info: *const i32, context: *const u8) {
    SIGINFO_SIGNAL.store(signal, Ordering::SeqCst);
    if !info.is_null() {
        // `si_code` is the third int; `si_pid` starts the union at byte 16
        // (64-bit) or 12 (32-bit).
        let pid_index = if core::mem::size_of::<usize>() == 8 {
            4
        } else {
            3
        };
        // SAFETY: the kernel writes a 128-byte siginfo_t at this address.
        unsafe {
            SIGINFO_CODE.store(*info.add(2) as usize, Ordering::SeqCst);
            SIGINFO_PID.store(*info.add(pid_index) as usize, Ordering::SeqCst);
        }
    }
    SIGINFO_CONTEXT.store(context as usize, Ordering::SeqCst);
    let local = 0u8;
    let address = &local as *const u8 as usize;
    // SAFETY: only the address is read; the kernel owns the memory contents.
    let base = unsafe { core::ptr::addr_of!(ALT_STACK.0) as *const u8 } as usize;
    let on_alt = address >= base && address < base + ALT_STACK_SIZE;
    SIGINFO_ON_ALT.store(on_alt as usize, Ordering::SeqCst);
    let mut current = sys::AltStack::default();
    if sys::sigaltstack(None, Some(&mut current)).is_ok() && current.flags & sys::SS_ONSTACK != 0 {
        SIGINFO_ONSTACK_FLAG.store(1, Ordering::SeqCst);
    }
}

fn check_siginfo_altstack() {
    let stack = sys::AltStack {
        // SAFETY: only the address is read; the kernel owns the memory contents.
        sp: unsafe { core::ptr::addr_of!(ALT_STACK.0) as *const u8 } as usize,
        flags: 0,
        size: ALT_STACK_SIZE,
    };
    sys::sigaltstack(Some(&stack), None).unwrap_or_else(|_| fail("sigaltstack install failed"));
    let mut query = sys::AltStack::default();
    sys::sigaltstack(None, Some(&mut query)).unwrap_or_else(|_| fail("sigaltstack query failed"));
    if query.sp != stack.sp || query.size != stack.size || query.flags != 0 {
        fail("sigaltstack did not report the installed stack");
    }
    SIGINFO_SIGNAL.store(0, Ordering::SeqCst);
    SIGINFO_CODE.store(usize::MAX, Ordering::SeqCst);
    SIGINFO_PID.store(0, Ordering::SeqCst);
    SIGINFO_CONTEXT.store(0, Ordering::SeqCst);
    SIGINFO_ON_ALT.store(0, Ordering::SeqCst);
    SIGINFO_ONSTACK_FLAG.store(0, Ordering::SeqCst);
    sys::sigaction_mask(
        sys::SIGUSR1,
        check_siginfo_handler as *const () as usize,
        sys::SA_SIGINFO | sys::SA_ONSTACK | sys::SA_RESTART,
        0,
    )
    .unwrap_or_else(|_| fail("SA_SIGINFO rt_sigaction failed"));
    sys::kill(sys::getpid() as isize, sys::SIGUSR1)
        .unwrap_or_else(|_| fail("SA_SIGINFO kill failed"));
    if SIGINFO_SIGNAL.load(Ordering::SeqCst) != sys::SIGUSR1 {
        fail("SA_SIGINFO handler did not run");
    }
    if SIGINFO_CODE.load(Ordering::SeqCst) != 0 {
        fail("SA_SIGINFO si_code is not SI_USER");
    }
    if SIGINFO_PID.load(Ordering::SeqCst) != sys::getpid() {
        fail("SA_SIGINFO si_pid is not the sender");
    }
    if SIGINFO_CONTEXT.load(Ordering::SeqCst) == 0 {
        fail("SA_SIGINFO ucontext is null");
    }
    if SIGINFO_ON_ALT.load(Ordering::SeqCst) != 1 {
        fail("SA_ONSTACK handler did not run on the alternate stack");
    }
    if SIGINFO_ONSTACK_FLAG.load(Ordering::SeqCst) != 1 {
        fail("sigaltstack did not report SS_ONSTACK inside the handler");
    }
    let disable = sys::AltStack {
        sp: 0,
        flags: sys::SS_DISABLE,
        size: 0,
    };
    sys::sigaltstack(Some(&disable), None).unwrap_or_else(|_| fail("sigaltstack disable failed"));
    sys::sigaction(sys::SIGUSR1, 0, 0).unwrap_or_else(|_| fail("SIGUSR1 reset failed"));
    sys::write_all(1, b"SIGNAL-SIGINFO-ALTSTACK-OK\n")
        .unwrap_or_else(|_| fail("signal marker write failed"));
}

static mut VFORK_MARKER: u64 = 0;

iron_rt::entry!(main);

fn fail(msg: &str) -> ! {
    let _ = sys::write_all(2, msg.as_bytes());
    let _ = sys::write_all(2, b"\n");
    sys::exit_group(1);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 19],
}

const TCGETS: usize = 0x5401;
const TCSETS: usize = 0x5402;
const ICANON: u32 = 0x0002;
const ECHO: u32 = 0x0008;

fn check_termios_raw() {
    const VTIME: usize = 5;
    const VMIN: usize = 6;
    let mut settings = Termios {
        iflag: 0,
        oflag: 0,
        cflag: 0,
        lflag: 0,
        line: 0,
        cc: [0; 19],
    };
    sys::ioctl(0, TCGETS, (&raw mut settings) as usize).unwrap_or_else(|_| fail("TCGETS failed"));
    if settings.lflag & (ICANON | ECHO) != (ICANON | ECHO) {
        fail("console did not start in canonical/echo mode");
    }
    let canonical = settings;
    settings.lflag &= !(ICANON | ECHO);
    let mut byte = [0u8; 1];
    let to_ns = |time: iron_rt::sys::Timespec| (time.sec as i64) * 1_000_000_000 + time.nsec as i64;

    // VMIN=0, VTIME=0 returns immediately when no byte is pending.
    settings.cc[VMIN] = 0;
    settings.cc[VTIME] = 0;
    sys::ioctl(0, TCSETS, (&raw const settings) as usize)
        .unwrap_or_else(|_| fail("TCSETS VMIN=0/VTIME=0 failed"));
    let count = sys::read(0, &mut byte).unwrap_or_else(|_| fail("VMIN=0/VTIME=0 read failed"));
    if count != 0 {
        fail("VMIN=0/VTIME=0 waited for or consumed input");
    }
    let _ = sys::write_all(1, b"TTY-VMIN0-VTIME0-OK\n");

    // VMIN=3, VTIME=0 must wait until all three requested bytes arrive.
    settings.cc[VMIN] = 3;
    settings.cc[VTIME] = 0;
    sys::ioctl(0, TCSETS, (&raw const settings) as usize)
        .unwrap_or_else(|_| fail("TCSETS VMIN=3 failed"));
    let mut triple = [0u8; 3];
    let before =
        to_ns(sys::clock_gettime(1).unwrap_or_else(|_| fail("CLOCK_MONOTONIC before VMIN failed")));
    let _ = sys::write_all(1, b"TTY-VMIN3-WAITING\n");
    let count = sys::read(0, &mut triple).unwrap_or_else(|_| fail("VMIN=3 read failed"));
    let after =
        to_ns(sys::clock_gettime(1).unwrap_or_else(|_| fail("CLOCK_MONOTONIC after VMIN failed")));
    if count != 3 || &triple != b"abc" || after.saturating_sub(before) < 100_000_000 {
        fail("VMIN=3 did not block for three bytes");
    }
    let _ = sys::write_all(1, b"TTY-VMIN3-BLOCKING-OK\n");

    // VMIN=0, VTIME=1 starts its 100 ms timer at read entry and returns zero
    // when no byte arrives. Check elapsed monotonic time, not just the result.
    settings.cc[VMIN] = 0;
    settings.cc[VTIME] = 1;
    sys::ioctl(0, TCSETS, (&raw const settings) as usize)
        .unwrap_or_else(|_| fail("TCSETS VMIN=0/VTIME=1 failed"));
    let before = to_ns(
        sys::clock_gettime(1).unwrap_or_else(|_| fail("CLOCK_MONOTONIC before VTIME failed")),
    );
    let count = sys::read(0, &mut byte).unwrap_or_else(|_| fail("VTIME timeout read failed"));
    let after =
        to_ns(sys::clock_gettime(1).unwrap_or_else(|_| fail("CLOCK_MONOTONIC after VTIME failed")));
    if count != 0 || after.saturating_sub(before) < 70_000_000 {
        fail("VMIN=0/VTIME=1 did not wait for its timeout");
    }
    let _ = sys::write_all(1, b"TTY-VTIME-READ-TIMEOUT-OK\n");

    // VMIN=3, VTIME=5 starts with an indefinite first-byte wait, then uses a
    // 500 ms inter-byte timer. The harness spaces u/v/w by 150 ms.
    settings.cc[VMIN] = 3;
    settings.cc[VTIME] = 5;
    sys::ioctl(0, TCSETS, (&raw const settings) as usize)
        .unwrap_or_else(|_| fail("TCSETS inter-byte VTIME failed"));
    let mut triple = [0u8; 3];
    let count = sys::read(0, &mut triple).unwrap_or_else(|_| fail("inter-byte VTIME read failed"));
    if count != 3 || &triple != b"uvw" {
        fail("inter-byte VTIME did not collect bytes before the idle timeout");
    }
    let _ = sys::write_all(1, b"TTY-VTIME-INTERBYTE-OK\n");

    // Restore the traditional immediate one-byte raw mode and verify it too.
    settings.cc[VMIN] = 1;
    settings.cc[VTIME] = 0;
    sys::ioctl(0, TCSETS, (&raw const settings) as usize)
        .unwrap_or_else(|_| fail("TCSETS VMIN=1/VTIME=0 failed"));
    let count = sys::read(0, &mut byte).unwrap_or_else(|_| fail("raw console read failed"));
    if count != 1 || byte[0] != b'R' {
        fail("raw console read returned the wrong byte");
    }
    // Extended line-discipline options must be accepted and round-trip.
    settings.iflag |= 0x0040 | 0x0080 | 0x0400; // INLCR | IGNCR | IXON
    settings.oflag |= 0x0008; // OCRNL
    settings.lflag |= 0x0020 | 0x0040 | 0x0200 | 0x8000; // ECHOK|ECHONL|ECHOCTL|IEXTEN
    sys::ioctl(0, TCSETS, (&raw const settings) as usize)
        .unwrap_or_else(|_| fail("TCSETS extended options failed"));
    let mut readback = settings;
    sys::ioctl(0, TCGETS, (&raw mut readback) as usize)
        .unwrap_or_else(|_| fail("TCGETS extended options failed"));
    if readback.iflag != settings.iflag
        || readback.oflag != settings.oflag
        || readback.lflag != settings.lflag
    {
        fail("extended termios flags did not round-trip");
    }
    let _ = sys::write_all(1, b"TTY-OPTIONS-OK\n");
    sys::ioctl(0, TCSETS, (&raw const canonical) as usize)
        .unwrap_or_else(|_| fail("TCSETS canonical restore failed"));
    let _ = sys::write_all(1, b"TTY-RAW-OK\n");
}
fn check_tty_signals() {
    let process_group = sys::getpgrp().unwrap_or_else(|_| fail("getpgrp for TTY failed"));
    if sys::tcgetpgrp(0) != Ok(process_group) {
        fail("TTY foreground process group did not match launched command");
    }
    sys::tcsetpgrp(0, process_group)
        .unwrap_or_else(|_| fail("TIOCSPGRP could not retain current foreground group"));
    if sys::tcsetpgrp(0, usize::MAX) != Err(sys::EINVAL) {
        fail("TIOCSPGRP accepted invalid process group");
    }

    SIGNAL_SEEN.store(0, Ordering::SeqCst);
    sys::sigaction(2, check_signal_handler as *const () as usize, 0)
        .unwrap_or_else(|_| fail("SIGINT handler install failed"));
    let mut byte = [0u8; 1];
    loop {
        match sys::read(0, &mut byte) {
            Err(sys::EINTR) if SIGNAL_SEEN.load(Ordering::SeqCst) == 2 => break,
            // A foreground job can also see EINTR when SIGTSTP stops it and
            // the shell later resumes it with SIGCONT. That is not VINTR;
            // retry the read until the SIGINT handler has actually run.
            Err(sys::EINTR) => continue,
            Ok(count) => {
                let reason =
                    alloc::format!("VINTR read returned {count} bytes (first={})", byte[0]);
                let _ = sys::write_all(2, reason.as_bytes());
                let _ = sys::write_all(2, b"\n");
                fail("VINTR did not interrupt the canonical console read");
            }
            Err(error) => {
                let reason = alloc::format!("VINTR read returned errno {error}");
                let _ = sys::write_all(2, reason.as_bytes());
                let _ = sys::write_all(2, b"\n");
                fail("VINTR did not interrupt the canonical console read");
            }
        }
    }
    if SIGNAL_SEEN.load(Ordering::SeqCst) != 2 {
        fail("VINTR did not deliver SIGINT to the foreground process group");
    }
    sys::write_all(1, b"TTY-ISIG-FOREGROUND-OK\n")
        .unwrap_or_else(|_| fail("TTY ISIG marker write failed"));
}

fn check_pipes() {
    let (r, w) = sys::pipe2(O_NONBLOCK | O_CLOEXEC).unwrap_or_else(|_| fail("pipe2 failed"));
    if sys::fcntl(r, F_GETFD, 0) != Ok(1) || sys::fcntl(w, F_GETFD, 0) != Ok(1) {
        fail("cloexec flag missing");
    }
    let st = sys::fstat(r).unwrap_or_else(|_| fail("fstat pipe failed"));
    if st.mode & S_IFMT != S_IFIFO {
        fail("fstat mode not S_IFIFO");
    }
    if sys::lseek(r, 0, 0) != Err(ESPIPE) {
        fail("lseek on pipe did not return ESPIPE");
    }
    let mut tmp = [0u8; 8];
    if sys::read(r, &mut tmp) != Err(EAGAIN) {
        fail("empty nonblock pipe read did not return EAGAIN");
    }
    let mut wait_fds = [PollFd {
        fd: r as i32,
        events: POLLIN,
        revents: 0,
    }];
    if sys::ppoll(&mut wait_fds, Some(10)) != Ok(0) || wait_fds[0].revents != 0 {
        fail("blocking ppoll timeout did not return 0");
    }

    if sys::write_all(w, b"rust-pipe").is_err() {
        fail("pipe write failed");
    }
    if sys::ioctl_fionread(r) != Ok(9) {
        fail("FIONREAD mismatch");
    }
    let mut fds = [
        PollFd {
            fd: r as i32,
            events: POLLIN,
            revents: 0,
        },
        PollFd {
            fd: w as i32,
            events: POLLOUT,
            revents: 0,
        },
    ];
    if sys::ppoll(&mut fds, Some(0)) != Ok(2) {
        fail("ppoll ready count != 2");
    }
    if fds[0].revents != POLLIN || fds[1].revents != POLLOUT {
        fail("ppoll revents mismatch");
    }

    let w_dup = sys::dup(w).unwrap_or_else(|_| fail("dup pipe write failed"));
    let _ = sys::close(w);
    let mut out = [0u8; 16];
    let n = sys::read(r, &mut out).unwrap_or_else(|_| fail("pipe read failed"));
    if &out[..n] != b"rust-pipe" {
        fail("pipe payload mismatch");
    }
    if sys::read(r, &mut out) != Err(EAGAIN) {
        fail("pipe gave premature EOF while dup write open");
    }
    let _ = sys::close(w_dup);
    if sys::read(r, &mut out) != Ok(0) {
        fail("pipe did not hit EOF after last write closed");
    }
    fds[0].revents = 0;
    if sys::ppoll(&mut fds[..1], Some(0)) != Ok(1) || fds[0].revents != POLLHUP {
        fail("ppoll did not report POLLHUP");
    }
    let _ = sys::close(r);

    let (r2, w2) = sys::pipe2(0).unwrap_or_else(|_| fail("second pipe2 failed"));
    let _ = sys::close(r2);
    if sys::write(w2, b"x") != Err(EPIPE) {
        fail("broken pipe write did not return EPIPE");
    }
    let mut broken = [PollFd {
        fd: w2 as i32,
        events: POLLOUT,
        revents: 0,
    }];
    if sys::ppoll(&mut broken, Some(0)) != Ok(1) || broken[0].revents != POLLERR {
        fail("ppoll broken pipe did not report POLLERR");
    }
    let _ = sys::close(w2);
}

fn check_mprotect() {
    let addr = sys::mmap_anon(4096, PROT_READ | PROT_WRITE).unwrap_or_else(|_| fail("mmap failed"));
    // SAFETY: mapped readable/writable page returned by `mmap_anon`.
    unsafe { core::ptr::write_volatile(addr as *mut u32, 0x1234_5678) };
    sys::mprotect(addr, 4096, PROT_READ).unwrap_or_else(|_| fail("mprotect RO failed"));
    let val = unsafe { core::ptr::read_volatile(addr as *const u32) };
    if val != 0x1234_5678 {
        fail("mprotect RO value mismatch");
    }
    sys::mprotect(addr, 4096, PROT_READ | PROT_WRITE)
        .unwrap_or_else(|_| fail("mprotect RW failed"));
    // SAFETY: `addr` is a live 4096-byte mapping from mmap with the protection set just above,
    // aligned for u32.
    unsafe { core::ptr::write_volatile(addr as *mut u32, 0x8765_4321) };
    sys::munmap(addr, 4096).unwrap_or_else(|_| fail("munmap failed"));

    // The kernel writing into a page nobody has touched must fault it in.
    let fresh =
        sys::mmap_anon(4096, PROT_READ | PROT_WRITE).unwrap_or_else(|_| fail("mmap failed"));
    let (r, w) = sys::pipe2(0).unwrap_or_else(|_| fail("pipe2 failed"));
    if sys::write_all(w, b"lazy").is_err() {
        fail("pipe write failed");
    }
    // SAFETY: a live readable/writable mapping from `mmap_anon`, used only here.
    let buffer = unsafe { core::slice::from_raw_parts_mut(fresh as *mut u8, 4) };
    if sys::read(r, buffer) != Ok(4) || buffer != b"lazy" {
        fail("read into an untouched mapping failed");
    }
    let _ = sys::close(r);
    let _ = sys::close(w);
    sys::munmap(fresh, 4096).unwrap_or_else(|_| fail("munmap failed"));
}

fn read_all(fd: usize) -> Vec<u8> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 256];
    loop {
        match sys::read(fd, &mut chunk) {
            Ok(0) => return data,
            Ok(n) => data.extend_from_slice(&chunk[..n]),
            Err(_) => fail("read_all pipe failed"),
        }
    }
}

/// Touches one page per frame, so the stack grows by at least `pages` pages.
#[inline(never)]
fn use_stack(pages: usize) -> usize {
    let mut page = [0u8; 4096];
    page[0] = pages as u8;
    let page = core::hint::black_box(&mut page);
    if pages == 0 {
        return 0;
    }
    use_stack(pages - 1) + usize::from(page[0] == pages as u8)
}

/// The stack must hold 700 KiB, and running past its end must kill only the
/// process that did it.
fn check_deep_stack() {
    if use_stack(175) != 175 {
        fail("deep stack lost data");
    }
    let child = sys::fork().unwrap_or_else(|_| fail("deep stack fork failed"));
    if child == 0 {
        use_stack(4096);
        sys::exit_group(0);
    }
    let (reaped, status) =
        sys::waitpid(child, 0).unwrap_or_else(|_| fail("deep stack waitpid failed"));
    const SIGSEGV: i32 = 11;
    if reaped != child as usize || status & 0x7f != SIGSEGV {
        fail("stack overflow did not kill the child");
    }
}

/// `lld` links static x86-64 programs at 0x200000, so that page must be usable
/// by a process and private across fork.
fn check_low_addresses() {
    const LOW: usize = 0x20_0000;
    if sys::mmap_fixed(LOW, 4096, sys::PROT_READ | sys::PROT_WRITE) != Ok(LOW) {
        fail("mmap at 0x200000");
    }
    let low = LOW as *mut u32;
    // SAFETY: the page was just mapped readable and writable, and only here.
    unsafe { low.write_volatile(1) };
    let child = sys::fork().unwrap_or_else(|_| fail("low page fork failed"));
    if child == 0 {
        // SAFETY: the child has its own copy of the page.
        let copied = unsafe { low.read_volatile() } == 1;
        // SAFETY: as above.
        unsafe { low.write_volatile(2) };
        sys::exit_group(if copied { 0 } else { 1 });
    }
    let (_, status) = sys::waitpid(child, 0).unwrap_or_else(|_| fail("low page waitpid"));
    // SAFETY: still mapped in the parent.
    if status != 0 || unsafe { low.read_volatile() } != 1 || sys::munmap(LOW, 4096).is_err() {
        fail("low page across fork");
    }
    let _ = sys::write_all(1, b"LOW-ADDRESS-OK\n");
}

fn check_vfork() {
    // The child writes into the parent's address space, then execs. The
    // parent must not resume until the execve switch has completed.
    // SAFETY: VFORK_MARKER is a static only touched by this single-threaded check; vfork shares
    // the address space with the child, which is what is being verified.
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(VFORK_MARKER), 0) };
    let child = sys::vfork();
    if child < 0 {
        fail("vfork exec child failed");
    }
    if child == 0 {
        // SAFETY: VFORK_MARKER is a static only touched by this single-threaded check; vfork
        // shares the address space with the child, which is what is being verified.
        unsafe {
            core::ptr::write_volatile(core::ptr::addr_of_mut!(VFORK_MARKER), 0x5646_4f52_4b45_5845);
        }
        let error = sys::execve("/bin/echo", &["echo", "VFORK-EXEC-OK"], &[]);
        sys::exit_group(100 + (error as i32).unsigned_abs() as i32 % 100);
    }
    // SAFETY: VFORK_MARKER is a static only touched by this single-threaded check; vfork shares
    // the address space with the child, which is what is being verified.
    let marker = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(VFORK_MARKER)) };
    if marker != 0x5646_4f52_4b45_5845 {
        fail("vfork child memory was not shared with parent");
    }
    let (reaped, status) =
        sys::waitpid(child, 0).unwrap_or_else(|_| fail("vfork exec waitpid failed"));
    if reaped != child as usize || status != 0 {
        fail("vfork child did not exec and exit successfully");
    }

    // Exit without exec also releases the parent, preserving shared writes.
    // SAFETY: VFORK_MARKER is a static only touched by this single-threaded check; vfork shares
    // the address space with the child, which is what is being verified.
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(VFORK_MARKER), 0) };
    let child = sys::vfork();
    if child < 0 {
        fail("vfork exit child failed");
    }
    if child == 0 {
        // SAFETY: VFORK_MARKER is a static only touched by this single-threaded check; vfork
        // shares the address space with the child, which is what is being verified.
        unsafe {
            core::ptr::write_volatile(core::ptr::addr_of_mut!(VFORK_MARKER), 0x5646_4f52_4b45_4558);
        }
        sys::exit_group(0);
    }
    // SAFETY: VFORK_MARKER is a static only touched by this single-threaded check; vfork shares
    // the address space with the child, which is what is being verified.
    let marker = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(VFORK_MARKER)) };
    if marker != 0x5646_4f52_4b45_4558 {
        fail("vfork exit did not preserve shared memory");
    }
    let (reaped, status) =
        sys::waitpid(child, 0).unwrap_or_else(|_| fail("vfork exit waitpid failed"));
    if reaped != child as usize || status != 0 {
        fail("vfork exit child failed");
    }
}

fn check_process_groups() {
    let parent_pid = sys::getpid();
    let session_id = sys::getsid(0).unwrap_or_else(|_| fail("getsid self failed"));
    // A shell-launched command is a process-group leader but inherits the
    // shell's session. Do not assume every group leader is also a session
    // leader; only setsid() establishes that relationship.
    if sys::getpgrp() != Ok(parent_pid) || sys::getpgid(0) != Ok(parent_pid) || session_id == 0 {
        fail("initial process group/session mismatch");
    }

    // Keep the child blocked until the parent changes its process group.
    let (read_fd, write_fd) = sys::pipe2(O_CLOEXEC).unwrap_or_else(|_| fail("group pipe2 failed"));
    let child = sys::fork().unwrap_or_else(|_| fail("group fork failed"));
    if child == 0 {
        let _ = sys::close(write_fd);
        let mut token = [0u8; 1];
        if sys::read(read_fd, &mut token) != Ok(1) || token[0] != b'g' {
            sys::exit_group(80);
        }
        let child_pid = sys::getpid();
        if sys::getpgrp() != Ok(child_pid)
            || sys::getpgid(0) != Ok(child_pid)
            || sys::getsid(0) != Ok(session_id)
        {
            sys::exit_group(81);
        }
        let _ = sys::close(read_fd);
        sys::exit_group(0);
    }

    let _ = sys::close(read_fd);
    if sys::setpgid(child, child).is_err() {
        fail("parent setpgid(child, child) failed");
    }
    if sys::getpgid(child) != Ok(child as usize) || sys::getsid(child) != Ok(session_id) {
        fail("child process group/session was not updated correctly");
    }
    sys::write_all(write_fd, b"g").unwrap_or_else(|_| fail("release process-group child failed"));
    let _ = sys::close(write_fd);
    let (reaped, status) = sys::waitpid(child, 0).unwrap_or_else(|_| fail("group waitpid failed"));
    if reaped != child as usize || status != 0 {
        fail("process-group child failed");
    }

    // A non-group-leader child can create a new session for itself.
    let session_child = sys::fork().unwrap_or_else(|_| fail("setsid fork failed"));
    if session_child == 0 {
        let pid = sys::getpid();
        if sys::setsid() != Ok(pid) || sys::getpgid(0) != Ok(pid) || sys::getsid(0) != Ok(pid) {
            sys::exit_group(82);
        }
        sys::exit_group(0);
    }
    let (reaped_session, session_status) =
        sys::waitpid(session_child, 0).unwrap_or_else(|_| fail("setsid waitpid failed"));
    if reaped_session != session_child as usize || session_status != 0 {
        fail("setsid child failed");
    }
    if sys::setpgid(0, -1) != Err(sys::EINVAL) {
        fail("setpgid accepted a negative process-group id");
    }
}

fn check_fork_exec_wait() {
    let parent_pid = sys::getpid();
    let mut marker: u32 = 42;

    // 1. fork + pipe2(O_CLOEXEC) + dup2 + execve("/bin/echo") + waitpid.
    let (r, w) = sys::pipe2(O_CLOEXEC).unwrap_or_else(|_| fail("fork pipe2 failed"));
    let pid = sys::fork().unwrap_or_else(|_| fail("fork #1 failed"));
    if pid == 0 {
        let _ = sys::write_all(2, b"[child1] start\n");
        marker = 99;
        let _ = marker;
        if sys::getppid() != parent_pid {
            sys::exit_group(90);
        }
        if sys::dup2(w, 1).is_err() {
            sys::exit_group(91);
        }
        let _ = sys::write_all(2, b"[child1] execve\n");
        let err = sys::execve(
            "/bin/echo",
            &["echo", "hola-fork", "ñ€😀"],
            &["PATH=/bin", "TERM=vt100"],
        );
        let _ = err;
        sys::exit_group(92);
    }
    let _ = sys::write_all(2, b"[parent1] forked\n");
    let _ = sys::close(w);
    if marker != 42 {
        fail("fork mutated parent memory");
    }
    let _ = sys::write_all(2, b"[parent1] reading\n");
    let captured = read_all(r);
    let _ = sys::write_all(2, b"[parent1] wait\n");
    let _ = sys::close(r);
    let (reaped, status) = sys::waitpid(pid, 0).unwrap_or_else(|_| fail("waitpid #1 failed"));
    let _ = sys::write_all(2, b"[parent1] reaped\n");
    if reaped != pid as usize || status != 0 {
        fail("child #1 bad exit status");
    }
    if captured != "hola-fork ñ€😀\n".as_bytes() {
        fail("fork+exec echo output mismatch");
    }
    if sys::waitpid(-1, WNOHANG) != Err(ECHILD) {
        fail("waitpid did not report ECHILD after reaping");
    }

    // 2. Child exiting with non-zero exit code via /bin/false.
    let _ = sys::write_all(2, b"[parent2] fork\n");
    let pid2 = sys::fork().unwrap_or_else(|_| fail("fork #2 failed"));
    if pid2 == 0 {
        let _ = sys::write_all(2, b"[child2] execve\n");
        sys::execve("/bin/false", &["false"], &[]);
        sys::exit_group(93);
    }
    let _ = sys::write_all(2, b"[parent2] waiting\n");
    let (reaped2, status2) = sys::waitpid(pid2, 0).unwrap_or_else(|_| fail("waitpid #2 failed"));
    let _ = sys::write_all(2, b"[parent2] reaped\n");
    if reaped2 != pid2 as usize || ((status2 >> 8) & 0xff) != 1 {
        fail("child #2 expected exit code 1");
    }

    // 3. An invalid status pointer must not consume the child's zombie record.
    let pid4 = sys::fork().unwrap_or_else(|_| fail("fork #4 failed"));
    if pid4 == 0 {
        sys::exit_group(23);
    }
    if sys::waitpid_status_address(pid4, 1, 0) != Err(sys::EFAULT) {
        fail("waitpid invalid status pointer did not return EFAULT");
    }
    let (reaped4, status4) =
        sys::waitpid(pid4, 0).unwrap_or_else(|_| fail("waitpid #4 retry failed"));
    if reaped4 != pid4 as usize || status4 != (23 << 8) {
        fail("waitpid EFAULT consumed the child");
    }

    // 4. Exit status 139 is still a normal exit, not SIGSEGV.
    let pid5 = sys::fork().unwrap_or_else(|_| fail("fork #5 failed"));
    if pid5 == 0 {
        sys::exit_group(139);
    }
    let (reaped5, status5) = sys::waitpid(pid5, 0).unwrap_or_else(|_| fail("waitpid #5 failed"));
    if reaped5 != pid5 as usize || status5 != (139 << 8) {
        fail("normal exit status 139 was reported as a signal");
    }

    // 5. #! shebang script via execve + pipe.
    let script = "/tmp/iron-shebang.sh";
    let fd = sys::openat(AT_FDCWD, script, O_CREAT | O_TRUNC | O_WRONLY, 0o755)
        .unwrap_or_else(|_| fail("create shebang script failed"));
    let _ = sys::write_all(fd, b"#!/bin/ironbox echo\n");
    let _ = sys::close(fd);
    let (sr, sw) = sys::pipe2(O_CLOEXEC).unwrap_or_else(|_| fail("shebang pipe2 failed"));
    let pid3 = sys::fork().unwrap_or_else(|_| fail("fork #3 failed"));
    if pid3 == 0 {
        let _ = sys::dup2(sw, 1);
        sys::execve(script, &[script, "arg-uno"], &[]);
        sys::exit_group(94);
    }
    let _ = sys::close(sw);
    let script_out = read_all(sr);
    let _ = sys::close(sr);
    let (reaped3, status3) = sys::waitpid(pid3, 0).unwrap_or_else(|_| fail("waitpid #3 failed"));
    let _ = sys::unlinkat(AT_FDCWD, script, false);
    if reaped3 != pid3 as usize || status3 != 0 {
        fail("shebang child failed");
    }
    if script_out != b"/tmp/iron-shebang.sh arg-uno\n" {
        fail("shebang output mismatch");
    }
}

fn check_job_control() {
    let child = sys::fork().unwrap_or_else(|_| fail("job-control fork failed"));
    if child == 0 {
        // Stay in user mode but cross the syscall boundary continuously so
        // pending signals are observed without depending on an input device.
        loop {
            let _ = sys::getpid();
            core::hint::spin_loop();
        }
    }

    sys::kill(child, sys::SIGSTOP).unwrap_or_else(|_| fail("SIGSTOP delivery failed"));
    let (stopped, stop_status) =
        sys::waitpid(child, sys::WUNTRACED).unwrap_or_else(|_| fail("waitpid(WUNTRACED) failed"));
    if stopped != child as usize
        || stop_status & 0xff != 0x7f
        || (stop_status >> 8) & 0xff != sys::SIGSTOP as i32
    {
        fail("SIGSTOP did not produce the Linux stopped wait status");
    }

    sys::kill(child, sys::SIGCONT).unwrap_or_else(|_| fail("SIGCONT delivery failed"));
    let (continued, continue_status) =
        sys::waitpid(child, sys::WCONTINUED).unwrap_or_else(|_| fail("waitpid(WCONTINUED) failed"));
    if continued != child as usize || continue_status != 0xffff {
        fail("SIGCONT did not produce the Linux continued wait status");
    }

    sys::kill(child, sys::SIGTERM).unwrap_or_else(|_| fail("SIGTERM cleanup failed"));
    let (reaped, exit_status) =
        sys::waitpid(child, 0).unwrap_or_else(|_| fail("job-control child reap failed"));
    if reaped != child as usize || exit_status != sys::SIGTERM as i32 {
        fail("continued child did not exit with SIGTERM");
    }
    let _ = sys::write_all(1, b"JOB-CONTROL-STOP-CONTINUE-OK\n");
}

fn check_signals() {
    SIGNAL_SEEN.store(0, Ordering::SeqCst);
    sys::sigaction(
        sys::SIGUSR1,
        check_signal_handler as *const () as usize,
        sys::SA_RESTART,
    )
    .unwrap_or_else(|_| fail("rt_sigaction install failed"));
    sys::kill(sys::getpid() as isize, sys::SIGUSR1)
        .unwrap_or_else(|_| fail("kill self SIGUSR1 failed"));
    if SIGNAL_SEEN.load(Ordering::SeqCst) != sys::SIGUSR1 {
        fail("signal handler or rt_sigreturn did not restore execution");
    }

    let requested = 1u64 << (sys::SIGUSR1 - 1);
    let mut previous = u64::MAX;
    sys::sigprocmask(0, Some(&requested), Some(&mut previous))
        .unwrap_or_else(|_| fail("rt_sigprocmask block failed"));
    if previous != 0 {
        fail("rt_sigprocmask returned incorrect previous mask");
    }
    SIGNAL_SEEN.store(0, Ordering::SeqCst);
    sys::kill(sys::getpid() as isize, sys::SIGUSR1)
        .unwrap_or_else(|_| fail("queued SIGUSR1 while blocked failed"));
    if SIGNAL_SEEN.load(Ordering::SeqCst) != 0 {
        fail("blocked signal was delivered before unblocking");
    }
    let mut current = 0u64;
    sys::sigprocmask(2, None, Some(&mut current))
        .unwrap_or_else(|_| fail("rt_sigprocmask query failed"));
    if current != requested {
        fail("rt_sigprocmask did not retain blocked mask");
    }
    sys::sigprocmask(1, Some(&requested), None)
        .unwrap_or_else(|_| fail("rt_sigprocmask unblock failed"));
    if SIGNAL_SEEN.load(Ordering::SeqCst) != sys::SIGUSR1 {
        fail("pending signal was not delivered on unblock");
    }

    // rt_sigsuspend opens the mask only while it waits: a child signals its
    // sleeping parent, whose own mask is back after the handler.
    sys::sigprocmask(0, Some(&requested), None)
        .unwrap_or_else(|_| fail("rt_sigprocmask block failed"));
    SIGNAL_SEEN.store(0, Ordering::SeqCst);
    let parent = sys::getpid() as isize;
    let child = sys::fork().unwrap_or_else(|_| fail("sigsuspend child fork failed"));
    if child == 0 {
        let _ = sys::nanosleep(0, 20_000_000);
        let _ = sys::kill(parent, sys::SIGUSR1);
        sys::exit(0);
    }
    if sys::sigsuspend(0) != Err(sys::EINTR) || SIGNAL_SEEN.load(Ordering::SeqCst) != sys::SIGUSR1 {
        fail("rt_sigsuspend did not wait for the handler");
    }
    sys::sigprocmask(2, None, Some(&mut current))
        .unwrap_or_else(|_| fail("rt_sigprocmask query failed"));
    if current != requested {
        fail("rt_sigsuspend did not restore the mask");
    }
    sys::sigprocmask(1, Some(&requested), None)
        .unwrap_or_else(|_| fail("rt_sigprocmask unblock failed"));
    sys::waitpid(child, 0).unwrap_or_else(|_| fail("sigsuspend child waitpid failed"));

    // An exiting child raises SIGCHLD and stays waitable.
    let sigchld = 1u64 << (sys::SIGCHLD - 1);
    sys::sigaction(
        sys::SIGCHLD,
        check_signal_handler as *const () as usize,
        sys::SA_RESTART,
    )
    .unwrap_or_else(|_| fail("SIGCHLD handler install failed"));
    sys::sigprocmask(0, Some(&sigchld), None)
        .unwrap_or_else(|_| fail("rt_sigprocmask block failed"));
    SIGNAL_SEEN.store(0, Ordering::SeqCst);
    let child = sys::fork().unwrap_or_else(|_| fail("SIGCHLD child fork failed"));
    if child == 0 {
        sys::exit(0);
    }
    if sys::sigsuspend(0) != Err(sys::EINTR) || SIGNAL_SEEN.load(Ordering::SeqCst) != sys::SIGCHLD {
        fail("child exit did not raise SIGCHLD");
    }
    sys::sigprocmask(1, Some(&sigchld), None)
        .unwrap_or_else(|_| fail("rt_sigprocmask unblock failed"));
    sys::waitpid(child, 0).unwrap_or_else(|_| fail("SIGCHLD child waitpid failed"));
    sys::sigaction(sys::SIGCHLD, 0, 0).unwrap_or_else(|_| fail("SIGCHLD reset failed"));

    // A process-directed signal must wake and terminate a different process;
    // wait4 must expose the signal number as the child's wait status.
    let child = sys::fork().unwrap_or_else(|_| fail("signal child fork failed"));
    if child == 0 {
        loop {
            let _ = sys::getpid();
        }
    }
    sys::kill(child, sys::SIGTERM).unwrap_or_else(|_| fail("kill child SIGTERM failed"));
    let (reaped, status) =
        sys::waitpid(child, 0).unwrap_or_else(|_| fail("signal child waitpid failed"));
    if reaped != child as usize || status != sys::SIGTERM as i32 {
        fail("default signal did not terminate child with correct wait status");
    }

    // A signal must also interrupt a child blocked inside a generic syscall
    // (an empty pipe read here). The kernel once looked up the signal state
    // of an empty placeholder process during such calls, so this hung.
    let (read_end, write_end) = sys::pipe2(0).unwrap_or_else(|_| fail("blocked-read pipe2 failed"));
    let child = sys::fork().unwrap_or_else(|_| fail("blocked-read fork failed"));
    if child == 0 {
        let _ = sys::close(write_end);
        let mut byte = [0u8; 1];
        let _ = sys::read(read_end, &mut byte);
        sys::exit_group(42);
    }
    let _ = sys::close(read_end);
    sys::nanosleep(0, 50_000_000).unwrap_or_else(|_| fail("blocked-read nanosleep failed"));
    sys::kill(child, sys::SIGTERM).unwrap_or_else(|_| fail("kill blocked child failed"));
    let (reaped, status) =
        sys::waitpid(child, 0).unwrap_or_else(|_| fail("blocked child waitpid failed"));
    let _ = sys::close(write_end);
    if reaped != child as usize || status != sys::SIGTERM as i32 {
        fail("signal did not interrupt a blocked pipe read");
    }
    sys::write_all(1, b"SIGNAL-INTERRUPTS-BLOCKED-READ-OK\n")
        .unwrap_or_else(|_| fail("signal marker write failed"));

    sys::write_all(1, b"SIGNAL-RTSIGRETURN-OK\n")
        .unwrap_or_else(|_| fail("signal marker write failed"));
}

fn check_clock_getres() {
    let resolution =
        sys::clock_getres(1).unwrap_or_else(|_| fail("clock_getres CLOCK_MONOTONIC failed"));
    if resolution.sec != 0 || resolution.nsec <= 0 {
        fail("clock_getres returned an invalid monotonic resolution");
    }
    let realtime_resolution =
        sys::clock_getres(0).unwrap_or_else(|_| fail("clock_getres CLOCK_REALTIME failed"));
    if realtime_resolution.sec != 0 || realtime_resolution.nsec <= 0 {
        fail("clock_getres returned an invalid realtime resolution");
    }
    if sys::clock_getres(7).is_ok() {
        fail("clock_getres accepted an invalid clock id");
    }
    let wall =
        sys::clock_gettime(0).unwrap_or_else(|_| fail("clock_gettime CLOCK_REALTIME failed"));
    let monotonic =
        sys::clock_gettime(1).unwrap_or_else(|_| fail("clock_gettime CLOCK_MONOTONIC failed"));
    let timeval = sys::gettimeofday().unwrap_or_else(|_| fail("gettimeofday failed"));
    if wall.sec < 1_700_000_000
        || !(0..1_000_000_000).contains(&wall.nsec)
        || monotonic.sec < 0
        || !(0..1_000_000_000).contains(&monotonic.nsec)
        || timeval.sec < 1_700_000_000
        || !(0..1_000_000).contains(&timeval.usec)
    {
        fail("realtime or monotonic clock returned an invalid value");
    }
    let _ = sys::write_all(1, b"CLOCK-REALTIME-GETTIMEOFDAY-OK\n");
    let _ = sys::write_all(1, b"CLOCK-MONOTONIC-GETRES-OK\n");
}

fn check_eventfd() {
    let fd =
        sys::eventfd(5, sys::EFD_NONBLOCK).unwrap_or_else(|_| fail("eventfd2 creation failed"));
    let mut bytes = [0u8; 8];
    if sys::read(fd, &mut bytes) != Ok(8) || u64::from_le_bytes(bytes) != 5 {
        fail("eventfd counter read returned the wrong value");
    }
    if sys::read(fd, &mut bytes) != Err(EAGAIN) {
        fail("empty nonblocking eventfd did not return EAGAIN");
    }
    if sys::write(fd, &9u64.to_le_bytes()) != Ok(8)
        || sys::read(fd, &mut bytes) != Ok(8)
        || u64::from_le_bytes(bytes) != 9
    {
        fail("eventfd counter write/read failed");
    }
    sys::close(fd).unwrap_or_else(|_| fail("eventfd close failed"));

    let semaphore = sys::eventfd(2, sys::EFD_NONBLOCK | sys::EFD_SEMAPHORE)
        .unwrap_or_else(|_| fail("eventfd semaphore creation failed"));
    for _ in 0..2 {
        if sys::read(semaphore, &mut bytes) != Ok(8) || u64::from_le_bytes(bytes) != 1 {
            fail("eventfd semaphore mode did not consume one per read");
        }
    }
    if sys::read(semaphore, &mut bytes) != Err(EAGAIN) {
        fail("empty eventfd semaphore did not return EAGAIN");
    }
    sys::close(semaphore).unwrap_or_else(|_| fail("eventfd semaphore close failed"));
    let _ = sys::write_all(1, b"EVENTFD-COUNTER-OK\n");
}

fn check_epoll() {
    let epfd = sys::epoll_create1(0).unwrap_or_else(|_| fail("epoll_create1 failed"));
    let fd =
        sys::eventfd(0, sys::EFD_NONBLOCK).unwrap_or_else(|_| fail("epoll target eventfd failed"));
    let level_tag = 0x8877_6655_4433_2211;
    let level = sys::EpollEvent::new(sys::EPOLLIN, level_tag);
    sys::epoll_ctl(epfd, sys::EPOLL_CTL_ADD, fd, Some(&level))
        .unwrap_or_else(|_| fail("epoll_ctl ADD failed"));

    let mut events = [sys::EpollEvent::default(); 4];
    if sys::epoll_wait(epfd, &mut events, 0) != Ok(0) {
        fail("epoll reported an empty eventfd as ready");
    }
    if sys::write(fd, &5u64.to_le_bytes()) != Ok(8) {
        fail("epoll level-triggered write failed");
    }
    for _ in 0..2 {
        if sys::epoll_wait(epfd, &mut events, 0) != Ok(1)
            || events[0].events() & sys::EPOLLIN == 0
            || events[0].data() != level_tag
        {
            fail("level-triggered readiness or user data mismatch");
        }
    }
    let mut value = [0u8; 8];
    if sys::read(fd, &mut value) != Ok(8) || u64::from_le_bytes(value) != 5 {
        fail("epoll level-triggered drain failed");
    }
    if sys::epoll_wait(epfd, &mut events, 0) != Ok(0) {
        fail("level-triggered event remained ready after drain");
    }

    let edge_tag = 0x1122_3344_5566_7788;
    let edge = sys::EpollEvent::new(sys::EPOLLIN | sys::EPOLLET, edge_tag);
    sys::epoll_ctl(epfd, sys::EPOLL_CTL_MOD, fd, Some(&edge))
        .unwrap_or_else(|_| fail("epoll_ctl MOD to EPOLLET failed"));
    if sys::write(fd, &9u64.to_le_bytes()) != Ok(8) {
        fail("epoll edge-triggered write failed");
    }
    if sys::epoll_wait(epfd, &mut events, 0) != Ok(1)
        || events[0].events() & sys::EPOLLIN == 0
        || events[0].data() != edge_tag
    {
        fail("epoll edge event or user data mismatch");
    }
    if sys::epoll_wait(epfd, &mut events, 0) != Ok(0) {
        fail("EPOLLET repeated an unchanged ready descriptor");
    }

    if sys::read(fd, &mut value) != Ok(8) || u64::from_le_bytes(value) != 9 {
        fail("epoll eventfd drain failed");
    }
    if sys::write(fd, &3u64.to_le_bytes()) != Ok(8) {
        fail("epoll eventfd re-arm write failed");
    }
    if sys::epoll_wait(epfd, &mut events, 0) != Ok(1) {
        fail("EPOLLET did not report a new readiness transition");
    }

    let oneshot_tag = 0xaabb_ccdd_eeff_0011;
    let oneshot = sys::EpollEvent::new(sys::EPOLLIN | sys::EPOLLONESHOT, oneshot_tag);
    sys::epoll_ctl(epfd, sys::EPOLL_CTL_MOD, fd, Some(&oneshot))
        .unwrap_or_else(|_| fail("epoll_ctl MOD did not re-arm one-shot"));
    if sys::epoll_wait(epfd, &mut events, 0) != Ok(1) || events[0].data() != oneshot_tag {
        fail("EPOLLONESHOT first delivery failed");
    }
    if sys::epoll_wait(epfd, &mut events, 0) != Ok(0) {
        fail("EPOLLONESHOT was delivered more than once");
    }
    sys::epoll_ctl(epfd, sys::EPOLL_CTL_MOD, fd, Some(&oneshot))
        .unwrap_or_else(|_| fail("epoll_ctl MOD did not re-arm one-shot twice"));
    if sys::epoll_wait(epfd, &mut events, 0) != Ok(1) {
        fail("EPOLLONESHOT MOD re-arm did not deliver the event");
    }

    sys::epoll_ctl(epfd, sys::EPOLL_CTL_DEL, fd, None)
        .unwrap_or_else(|_| fail("epoll_ctl DEL failed"));
    if sys::epoll_wait(epfd, &mut events, 0) != Ok(0) {
        fail("epoll delivered a deleted interest");
    }
    sys::close(fd).unwrap_or_else(|_| fail("epoll target close failed"));
    sys::close(epfd).unwrap_or_else(|_| fail("epoll close failed"));
    let _ = sys::write_all(1, b"EPOLL-EDGE-ONESHOT-OK\n");
}

fn check_timerfd() {
    let to_ns = |time: iron_rt::sys::Timespec| (time.sec as i64) * 1_000_000_000 + time.nsec as i64;
    let before = to_ns(
        sys::clock_gettime(1).unwrap_or_else(|_| fail("CLOCK_MONOTONIC before nanosleep failed")),
    );
    sys::nanosleep(0, 50_000_000).unwrap_or_else(|_| fail("nanosleep failed"));
    let after = to_ns(
        sys::clock_gettime(1).unwrap_or_else(|_| fail("CLOCK_MONOTONIC after nanosleep failed")),
    );
    if after.saturating_sub(before) < 40_000_000 {
        fail("nanosleep returned before 40 ms");
    }

    // An absolute deadline already in the past must return at once.
    let now = to_ns(sys::clock_gettime(1).unwrap_or_else(|_| fail("CLOCK_MONOTONIC failed")));
    sys::clock_nanosleep(1, sys::TIMER_ABSTIME, 0, (now - 1_000_000) as i64)
        .unwrap_or_else(|_| fail("clock_nanosleep with a past deadline failed"));

    let fd = sys::timerfd_create(1, 0).unwrap_or_else(|_| fail("timerfd_create failed"));
    sys::timerfd_settime(fd, 0, (0, 0), (0, 50_000_000))
        .unwrap_or_else(|_| fail("timerfd_settime failed"));
    let mut count = [0u8; 8];
    let read = sys::read(fd, &mut count).unwrap_or_else(|_| fail("timerfd read failed"));
    if read != 8 || u64::from_le_bytes(count) != 1 {
        fail("timerfd read did not report one expiration");
    }
    let ((interval, _), (remaining, _)) =
        sys::timerfd_gettime(fd).unwrap_or_else(|_| fail("timerfd_gettime failed"));
    if interval != 0 || remaining != 0 {
        fail("one-shot timerfd stayed armed after firing");
    }
    let _ = sys::write_all(1, b"TIMERFD-NANOSLEEP-OK\n");
}

fn check_unix98_pty() {
    let (master, slave) =
        sys::openpty().unwrap_or_else(|_| fail("posix_openpt/grantpt/unlockpt failed"));
    let slave_path = sys::ptsname(master).unwrap_or_else(|_| fail("ptsname/TIOCGPTN failed"));
    let second_slave = sys::openat(AT_FDCWD, &slave_path, sys::O_RDWR | sys::O_NOCTTY, 0)
        .unwrap_or_else(|_| fail("opening /dev/pts/N failed"));

    let mut termios = sys::tcgetattr(slave).unwrap_or_else(|_| fail("PTY TCGETS failed"));
    termios.lflag = ICANON; // canonical input, echo disabled for deterministic output
    sys::tcsetattr(slave, &termios).unwrap_or_else(|_| fail("PTY TCSETS failed"));

    if sys::write_all(master, b"typed line\n").is_err() {
        fail("PTY master input write failed");
    }
    let mut input = [0u8; 32];
    let count =
        sys::read(slave, &mut input).unwrap_or_else(|_| fail("PTY slave canonical read failed"));
    if &input[..count] != b"typed line\n" {
        fail("PTY canonical input mismatch");
    }

    let mut winsize = [30u16, 100, 800, 600];
    if sys::ioctl(slave, sys::TIOCSWINSZ, winsize.as_mut_ptr() as usize).is_err() {
        fail("PTY TIOCSWINSZ failed");
    }
    let mut actual = [0u16; 4];
    if sys::ioctl(master, sys::TIOCGWINSZ, actual.as_mut_ptr() as usize).is_err()
        || actual != winsize
    {
        fail("PTY TIOCGWINSZ mismatch");
    }

    // A forked child becomes a new session leader and acquires the slave as
    // its controlling terminal, then establishes its foreground process group.
    let child = sys::fork().unwrap_or_else(|_| fail("PTY fork failed"));
    if child == 0 {
        if sys::setsid().is_err() {
            fail("PTY child setsid failed");
        }
        if sys::ioctl(slave, sys::TIOCSCTTY, 0).is_err() {
            fail("PTY TIOCSCTTY failed");
        }
        let pgid = sys::getpgrp().unwrap_or_else(|_| fail("PTY child getpgrp failed"));
        if sys::tcgetpgrp(slave) != Ok(pgid) {
            fail("PTY foreground group was not initialized");
        }
        if sys::tcsetpgrp(slave, pgid).is_err() {
            fail("PTY tcsetpgrp failed");
        }
        if sys::write_all(slave, b"PTY-CONTROLLING-TTY-OK\n").is_err() {
            fail("PTY slave output failed");
        }
        sys::exit_group(0);
    }
    let (reaped, status) = sys::waitpid(child, 0).unwrap_or_else(|_| fail("PTY child wait failed"));
    if reaped != child as usize || status != 0 {
        fail("PTY child did not exit cleanly");
    }
    let mut output = [0u8; 64];
    let count =
        sys::read(master, &mut output).unwrap_or_else(|_| fail("PTY master output read failed"));
    if &output[..count] != b"PTY-CONTROLLING-TTY-OK\r\n" {
        fail("PTY master output mismatch");
    }

    sys::close(second_slave).unwrap_or_else(|_| fail("PTY second slave close failed"));
    sys::close(slave).unwrap_or_else(|_| fail("PTY slave close failed"));
    sys::close(master).unwrap_or_else(|_| fail("PTY master close failed"));
    let _ = sys::write_all(1, b"UNIX98-PTY-CONTROLLING-TTY-OK\n");
}

fn check_wait4_rusage() {
    let child = sys::fork().unwrap_or_else(|_| fail("rusage fork failed"));
    if child == 0 {
        let start =
            sys::clock_gettime(1).unwrap_or_else(|_| fail("rusage clock_gettime start failed"));
        loop {
            // CPU time is sampled on timer ticks: spend most of the time in
            // user mode, not inside clock_gettime, or user time can read 0.
            for _ in 0..50_000 {
                core::hint::spin_loop();
            }
            let now =
                sys::clock_gettime(1).unwrap_or_else(|_| fail("rusage clock_gettime loop failed"));
            let elapsed = (now.sec as i64 - start.sec as i64) * 1_000_000_000
                + (now.nsec as i64 - start.nsec as i64);
            if elapsed >= 200_000_000 {
                break;
            }
            core::hint::spin_loop();
        }
        sys::exit_group(0);
    }
    let (reaped, status, usage) =
        sys::wait4(child, 0).unwrap_or_else(|_| fail("wait4 with rusage failed"));
    if reaped != child as usize || status != 0 {
        fail("wait4 rusage child status mismatch");
    }
    if usage.utime.sec < 0
        || usage.utime.usec < 0
        || (usage.utime.sec == 0 && usage.utime.usec == 0)
    {
        fail("wait4 did not report child user CPU time");
    }
    if usage.maxrss <= 0 || usage.minflt <= 0 {
        fail("wait4 did not report child memory usage");
    }
    let _ = sys::write_all(1, b"WAIT4-RUSAGE-CPU-OK\n");
    let _ = sys::write_all(1, b"WAIT4-RUSAGE-MEMORY-OK\n");
}

fn check_private_futex_abi() {
    const FUTEX_WAIT_PRIVATE: usize = 128;
    const FUTEX_WAKE_PRIVATE: usize = 129;
    let word = 7u32;
    if sys::futex(&word, FUTEX_WAIT_PRIVATE, 8) != Err(EAGAIN) {
        fail("FUTEX_WAIT_PRIVATE did not return EAGAIN for a mismatched word");
    }
    if sys::futex(&word, FUTEX_WAKE_PRIVATE, 1) != Ok(0) {
        fail("FUTEX_WAKE_PRIVATE without waiters returned an invalid count");
    }
    let _ = sys::write_all(1, b"FUTEX-PRIVATE-ABI-OK\n");
}

static mut THREAD_COUNTER: usize = 0;
static mut THREAD_TID: i32 = 0;
static mut THREAD_DONE: i32 = 1;
static mut THREAD_CHILD_TID: usize = 0;
static mut THREAD_CHILD_TGID: usize = 0;
static mut THREAD_BRK: usize = 0;

const SIGUSR2: usize = 12;

extern "C" fn thread_entry() -> ! {
    // SAFETY: only this thread and the joining parent touch these slots, and
    // the parent reads them only after THREAD_DONE is cleared on exit.
    unsafe {
        THREAD_COUNTER += 1;
        THREAD_CHILD_TID = sys::gettid();
        THREAD_CHILD_TGID = sys::getpid();
        // Process-wide state a thread changes: heap end, directory, signals.
        THREAD_BRK = sys::brk(sys::brk(0) + 8192);
    }
    if sys::chdir("/tmp").is_err() || sys::sigaction(SIGUSR2, 1, 0).is_err() {
        fail("thread chdir or sigaction failed");
    }
    sys::exit(0)
}

/// H9.1.3: a real POSIX thread through `clone(CLONE_VM|CLONE_THREAD|...)`,
/// sharing memory with its parent, with distinct TIDs in one thread group.
fn check_threads() {
    const SIGCHLD: usize = 17;
    const CLONE_VM: usize = 0x0000_0100;
    const CLONE_FS: usize = 0x0000_0200;
    const CLONE_FILES: usize = 0x0000_0400;
    const CLONE_SIGHAND: usize = 0x0000_0800;
    const CLONE_THREAD: usize = 0x0001_0000;
    const CLONE_PARENT_SETTID: usize = 0x0010_0000;
    const CLONE_CHILD_SETTID: usize = 0x0100_0000;
    const CLONE_CHILD_CLEARTID: usize = 0x0020_0000;
    const STACK_SIZE: usize = 64 * 1024;
    let stack = sys::mmap_anon(STACK_SIZE, PROT_READ | PROT_WRITE)
        .unwrap_or_else(|_| fail("thread stack mmap failed"));
    let stack_top = stack + STACK_SIZE - 16;
    let flags = SIGCHLD
        | CLONE_VM
        | CLONE_FS
        | CLONE_FILES
        | CLONE_SIGHAND
        | CLONE_THREAD
        | CLONE_PARENT_SETTID
        | CLONE_CHILD_SETTID
        | CLONE_CHILD_CLEARTID;
    let mut cwd = [0u8; 256];
    let cwd_length = sys::getcwd(&mut cwd).unwrap_or_else(|_| fail("getcwd failed"));
    let heap = sys::brk(0);
    let tid = sys::clone_thread(
        flags,
        stack_top,
        core::ptr::addr_of_mut!(THREAD_TID),
        core::ptr::addr_of_mut!(THREAD_DONE),
    );
    if tid == 0 {
        thread_entry();
    }
    if tid < 0 {
        fail("clone(CLONE_THREAD) failed");
    }
    let tid = tid as usize;
    let mut spins = 0usize;
    // SAFETY: the child clears THREAD_DONE through CLONE_CHILD_CLEARTID.
    while unsafe { THREAD_DONE } != 0 {
        sys::sched_yield();
        spins += 1;
        if spins > 4_000_000 {
            fail("thread did not exit");
        }
    }
    let (counter, parent_tid, child_tid, child_tgid) = unsafe {
        (
            THREAD_COUNTER,
            THREAD_TID as usize,
            THREAD_CHILD_TID,
            THREAD_CHILD_TGID,
        )
    };
    if counter != 1 {
        fail("thread did not run in the shared address space");
    }
    if parent_tid != tid || child_tid != tid {
        fail("CLONE_PARENT_SETTID/CLONE_CHILD_SETTID did not report the new TID");
    }
    if tid == sys::getpid() || tid == sys::gettid() {
        fail("the thread reused its parent's TID");
    }
    if child_tgid != sys::getpid() {
        fail("the thread reported a different thread-group ID");
    }
    let _ = sys::write_all(1, b"THREAD-CLONE-OK\n");

    let grown = unsafe { THREAD_BRK };
    if grown != heap + 8192 || sys::brk(0) != grown {
        fail("brk moved by a thread is not seen by its group");
    }
    let mut now = [0u8; 256];
    if !matches!(sys::getcwd(&mut now), Ok(n) if now[..n] == *b"/tmp\0") {
        fail("chdir in a thread did not move its group (CLONE_FS)");
    }
    // Ignored by the thread: unless shared, the default action kills us here.
    if sys::kill(sys::getpid() as isize, SIGUSR2).is_err() {
        fail("kill failed");
    }
    let previous = core::str::from_utf8(&cwd[..cwd_length - 1]).unwrap_or("/");
    if sys::chdir(previous).is_err() || sys::sigaction(SIGUSR2, 0, 0).is_err() {
        fail("could not restore the directory and SIGUSR2");
    }
    sys::brk(heap);
    let _ = sys::write_all(1, b"THREAD-SHARED-STATE-OK\n");
}

/// Passes a pipe's write end over a socket pair and writes through the copy.
fn check_scm_rights(ends: &[i32; 2]) {
    let (read_end, write_end) = sys::pipe2(0).unwrap_or_else(|_| fail("scm pipe2"));
    let word = core::mem::size_of::<usize>();
    let mut data = *b"m";
    let mut iov = [data.as_mut_ptr() as usize, 1usize];
    // cmsghdr (length, SOL_SOCKET, SCM_RIGHTS) and one descriptor.
    let mut control = [0usize; 4];
    let bytes = control.as_mut_ptr().cast::<u8>();
    let length = word + 12;
    // SAFETY: `control` holds more than `length` bytes.
    unsafe {
        bytes.cast::<usize>().write(length);
        bytes.add(word).cast::<i32>().write(1);
        bytes.add(word + 4).cast::<i32>().write(1);
        bytes.add(word + 8).cast::<i32>().write(write_end as i32);
    }
    // struct msghdr as native words.
    let mut msg = [
        0usize,
        0,
        iov.as_mut_ptr() as usize,
        1,
        bytes as usize,
        length,
        0,
    ];
    if sys::sendmsg(ends[0] as usize, &msg, 0) != 1 {
        fail("sendmsg SCM_RIGHTS");
    }
    control = [0; 4];
    msg[5] = core::mem::size_of_val(&control);
    if sys::recvmsg(ends[1] as usize, &mut msg, 0) != 1 || msg[5] == 0 {
        fail("recvmsg SCM_RIGHTS");
    }
    // SAFETY: the kernel wrote a control message with one descriptor.
    let passed = unsafe {
        control
            .as_ptr()
            .cast::<u8>()
            .add(word + 8)
            .cast::<i32>()
            .read()
    };
    let mut byte = [0u8; 1];
    if sys::write_all(passed as usize, b"z").is_err()
        || !matches!(sys::read(read_end, &mut byte), Ok(1))
        || byte != *b"z"
    {
        fail("passed descriptor");
    }
    let _ = write_end;
    let _ = sys::write_all(1, b"SCM-RIGHTS-OK\n");
    check_exec_rollback();
}

/// A set-id `exec` that fails must leave the credentials as they were.
fn check_exec_rollback() {
    let path = "/tmp/bad-setuid";
    // O_WRONLY | O_CREAT, mode set-user-id and owned by root.
    match sys::openat(-100, path, 0o101, 0o4755) {
        Ok(fd) => {
            let _ = sys::write_all(fd, b"\x7fELF, but not one");
            let _ = sys::close(fd);
        }
        Err(_) => fail("rollback file"),
    }
    match sys::fork() {
        Ok(0) => {
            let failed = sys::setuid(1000) == 0 && sys::execve(path, &[path], &[]) == sys::ENOEXEC;
            sys::exit_group(if failed && sys::geteuid() == 1000 {
                0
            } else {
                1
            });
        }
        Ok(child) => {
            if !matches!(sys::waitpid(child, 0), Ok((_, 0))) {
                fail("credentials after a failed exec");
            }
        }
        Err(_) => fail("rollback fork"),
    }
    let _ = sys::write_all(1, b"CRED-ROLLBACK-OK\n");
}

fn check_proc() {
    for path in [
        "/proc/meminfo",
        "/proc/self/stat",
        "/proc/uptime",
        "/proc/self/maps",
    ] {
        let fd = sys::openat(AT_FDCWD, path, 0, 0).unwrap_or_else(|_| fail("open /proc"));
        let mut head = [0u8; 16];
        if !matches!(sys::read(fd, &mut head), Ok(n) if n > 0) {
            fail("read /proc");
        }
        let _ = sys::close(fd);
    }
    let fd = sys::openat(AT_FDCWD, "/proc/self/fd", 0, 0).unwrap_or_else(|_| fail("list fd"));
    let _ = sys::close(fd);
    let _ = sys::write_all(1, b"PROC-OK\n");
}

/// Creating a file in a watched directory queues `IN_CREATE` with its name.
fn check_inotify() {
    let fd = sys::inotify_init();
    if fd < 0 || sys::inotify_add_watch(fd as usize, b"/tmp\0", 0x100) < 0 {
        fail("inotify watch");
    }
    let file = sys::openat(AT_FDCWD, "/tmp/inotify-check", O_CREAT | O_WRONLY, 0o600)
        .unwrap_or_else(|_| fail("inotify create"));
    let _ = sys::close(file);
    let mut event = [0u8; 64];
    if !matches!(sys::read(fd as usize, &mut event), Ok(32)) || &event[16..23] != b"inotify" {
        fail("inotify read");
    }
    let _ = sys::close(fd as usize);
    let _ = sys::write_all(1, b"INOTIFY-OK\n");
}

/// `send`/`recv` on the pair, CPU accounting queries and `/proc/<pid>`.
fn check_local_ipc_and_accounting(ends: &[i32; 2]) {
    let mut byte = [0u8; 1];
    // A null address makes `sendto` a plain `send`.
    let data = *b"s";
    let mut msg_iov = [data.as_ptr() as usize, 1usize];
    let msg = [0usize, 0, msg_iov.as_mut_ptr() as usize, 1, 0, 0, 0];
    if sys::sendmsg(ends[0] as usize, &msg, 0) != 1
        || !matches!(sys::read(ends[1] as usize, &mut byte), Ok(1))
    {
        fail("send on a pair");
    }
    let mut usage = [0usize; 18];
    if sys::getrusage(-1, &mut usage) != 0 {
        fail("getrusage children");
    }
    for path in ["/proc/stat", "/proc/self/cmdline"] {
        let fd = sys::openat(AT_FDCWD, path, 0, 0).unwrap_or_else(|_| fail("open /proc/<pid>"));
        if !matches!(sys::read(fd, &mut byte), Ok(1)) {
            fail("read /proc/<pid>");
        }
        let _ = sys::close(fd);
    }
    let _ = sys::write_all(1, b"LOCAL-IPC-OK\n");
}

/// Hard links: a second name for the same file, which outlives the first.
fn check_links() {
    let (first, second) = ("/tmp/iron-link-a", "/tmp/iron-link-b");
    let fd = sys::openat(AT_FDCWD, first, O_CREAT | O_TRUNC | O_WRONLY, 0o644)
        .unwrap_or_else(|_| fail("create for link failed"));
    let _ = sys::write_all(fd, b"linked");
    let _ = sys::close(fd);
    if sys::linkat(AT_FDCWD, first, AT_FDCWD, second).is_err()
        || sys::linkat(AT_FDCWD, first, AT_FDCWD, second).is_ok()
        || sys::unlinkat(AT_FDCWD, first, false).is_err()
    {
        fail("linkat");
    }
    let fd = sys::openat(AT_FDCWD, second, 0, 0).unwrap_or_else(|_| fail("open link failed"));
    if read_all(fd) != b"linked" {
        fail("the second name lost the content");
    }
    let _ = sys::close(fd);
    // A length above 4 GiB must be refused, not cut to its low 32 bits.
    let fd = sys::openat(AT_FDCWD, second, O_WRONLY, 0).unwrap_or_else(|_| fail("open link"));
    if sys::ftruncate(fd, (1 << 32) + 1).is_ok() {
        fail("a huge length was accepted");
    }
    let _ = sys::close(fd);
    let _ = sys::unlinkat(AT_FDCWD, second, false);
    let _ = sys::write_all(1, b"HARD-LINK-OK\n");
}

fn main() -> i32 {
    let _ = sys::write_all(1, b"[check] clock_getres\n");
    check_clock_getres();
    let _ = sys::write_all(1, b"[check] eventfd\n");
    check_eventfd();
    let _ = sys::write_all(1, b"[check] epoll\n");
    check_epoll();
    check_timerfd();
    let _ = sys::write_all(1, b"[check] private futex ABI\n");
    check_private_futex_abi();
    let _ = sys::write_all(1, b"[check] Unix98 PTY\n");
    check_unix98_pty();
    let _ = sys::write_all(1, b"[check] wait4 rusage\n");
    check_wait4_rusage();
    let _ = sys::write_all(1, b"[check] job control\n");
    check_job_control();
    let _ = sys::write_all(1, b"[check] signals\n");
    check_signals();
    let _ = sys::write_all(1, b"[check] siginfo and altstack\n");
    check_siginfo_altstack();
    let _ = sys::write_all(1, b"[check] termios raw\n");
    check_termios_raw();
    let _ = sys::write_all(1, b"[check] tty signals\n");
    check_tty_signals();
    let _ = sys::write_all(1, b"[check] deep stack\n");
    check_deep_stack();
    let _ = sys::write_all(1, b"[check] vfork\n");
    check_vfork();
    let _ = sys::write_all(1, b"[check] process groups\n");
    check_process_groups();
    let _ = sys::write_all(1, b"[check] pipes\n");
    check_pipes();
    let _ = sys::write_all(1, b"[check] mprotect\n");
    check_mprotect();
    let _ = sys::write_all(1, b"[check] fork\n");
    check_fork_exec_wait();
    let _ = sys::write_all(1, b"[check] posix threads\n");
    check_threads();
    let mut usage = [0usize; 18];
    // Word 4 is ru_maxrss; an invalid `who` must be rejected.
    if sys::getrusage(0, &mut usage) != 0 || usage[4] == 0 || sys::getrusage(7, &mut usage) >= 0 {
        fail("getrusage");
    }
    let _ = sys::write_all(1, b"RUSAGE-OK\n");
    let mut ends = [0i32; 2];
    let mut byte = [0u8; 1];
    if sys::socketpair(&mut ends) != 0
        || sys::write_all(ends[0] as usize, b"a").is_err()
        || !matches!(sys::read(ends[1] as usize, &mut byte), Ok(1))
        || sys::write_all(ends[1] as usize, b"b").is_err()
        || !matches!(sys::read(ends[0] as usize, &mut byte), Ok(1))
        || byte != *b"b"
    {
        fail("socketpair");
    }
    let _ = sys::write_all(1, b"SOCKETPAIR-OK\n");
    let mut info = [0usize; 14];
    // Words 4 and 5 are totalram and freeram.
    if sys::sysinfo(&mut info) != 0 || info[5] == 0 || info[4] < info[5] {
        fail("sysinfo");
    }
    let _ = sys::write_all(1, b"SYSINFO-OK\n");
    check_scm_rights(&ends);
    check_proc();
    check_inotify();
    check_links();
    check_low_addresses();
    check_local_ipc_and_accounting(&ends);
    let _ = sys::write_all(1, b"iron-check h7 ok\n");
    0
}
