#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use iron_rt::sys::{
    self, AT_FDCWD, EAGAIN, ECHILD, EPIPE, ESPIPE, F_GETFD, O_CLOEXEC, O_CREAT, O_NONBLOCK,
    O_TRUNC, O_WRONLY, POLLERR, POLLHUP, POLLIN, POLLOUT, PROT_READ, PROT_WRITE, PollFd, S_IFIFO,
    S_IFMT, WNOHANG,
};

iron_rt::entry!(main);

fn fail(msg: &str) -> ! {
    let _ = sys::write_all(2, msg.as_bytes());
    let _ = sys::write_all(2, b"\n");
    sys::exit_group(1);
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
    unsafe { core::ptr::write_volatile(addr as *mut u32, 0x8765_4321) };
    sys::munmap(addr, 4096).unwrap_or_else(|_| fail("munmap failed"));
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

    // 3. #! shebang script via execve + pipe.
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

fn main() -> i32 {
    let _ = sys::write_all(1, b"[check] pipes\n");
    check_pipes();
    let _ = sys::write_all(1, b"[check] mprotect\n");
    check_mprotect();
    let _ = sys::write_all(1, b"[check] fork\n");
    check_fork_exec_wait();
    let _ = sys::write_all(1, b"iron-check h7 ok\n");
    0
}
