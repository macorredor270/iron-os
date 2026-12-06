//! Linux system-call ABI, architecture independent.
//!
//! Each architecture maps its own syscall numbers to [`Sys`] (x86-64,
//! AArch64 and i386 all number them differently) and implements
//! [`UserSpace`] for the current process. The semantics live here once.
//! Errors are returned as negative errno values, exactly like Linux.

extern crate alloc;

use alloc::vec::Vec;

pub const EPERM: i64 = 1;
pub const ENOENT: i64 = 2;
pub const EBADF: i64 = 9;
pub const ENOMEM: i64 = 12;
pub const EFAULT: i64 = 14;
pub const EINVAL: i64 = 22;
pub const ENOTTY: i64 = 25;
pub const ENOSYS: i64 = 38;

const PAGE: u64 = 4096;
/// Largest single write/read transfer handled at once.
const MAX_TRANSFER: usize = 1 << 20;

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
    Getpid,
    Gettid,
    Getuid,
    Geteuid,
    Getgid,
    Getegid,
    Uname,
    SetTidAddress,
    RtSigaction,
    RtSigprocmask,
    Sigaltstack,
    ClockGettime,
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
    /// Architecture-specific; handled by the architecture layer.
    Arch(u64),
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
    fn console_write(&mut self, bytes: &[u8]);
    /// Non-blocking console read; returns bytes read.
    fn console_read(&mut self, buffer: &mut [u8]) -> usize;
    fn uptime_ns(&self) -> u64;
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
fn console_stat(layout: StatLayout) -> Vec<u8> {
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

/// Per-process state the generic syscalls need.
#[derive(Debug, Default)]
pub struct Process {
    pub pid: u32,
    pub brk_start: u64,
    pub brk_end: u64,
    /// Next address handed out by `mmap(NULL, ...)`, growing down.
    pub mmap_top: u64,
    pub clear_child_tid: u64,
    pub exit_code: Option<i32>,
}

pub enum Outcome {
    Return(i64),
    Exit(i32),
}

fn page_round(value: u64) -> Option<u64> {
    value.checked_add(PAGE - 1).map(|v| v & !(PAGE - 1))
}

fn read_word(user: &mut dyn UserSpace, address: u64) -> Option<u64> {
    let word = user.word();
    let mut bytes = [0u8; 8];
    user.copy_from_user(address, &mut bytes[..word])
        .then(|| u64::from_le_bytes(bytes))
}

fn write_all(user: &mut dyn UserSpace, fd: u64, address: u64, length: u64) -> i64 {
    if fd != 1 && fd != 2 {
        return -EBADF;
    }
    let length = (length as usize).min(MAX_TRANSFER);
    let mut buffer = Vec::new();
    buffer.resize(length, 0u8);
    if !user.copy_from_user(address, &mut buffer) {
        return -EFAULT;
    }
    user.console_write(&buffer);
    length as i64
}

fn uname(user: &mut dyn UserSpace, address: u64) -> i64 {
    // struct utsname: six 65-byte fields.
    let mut data = [0u8; 65 * 6];
    let fields: [&str; 6] = [
        "Linux",
        "iron64",
        "6.1.0-iron64",
        "#1 IRON64",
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

fn mmap(process: &mut Process, user: &mut dyn UserSpace, args: [u64; 6], page_offset: bool) -> i64 {
    const PROT_WRITE: u64 = 2;
    const PROT_EXEC: u64 = 4;
    const MAP_FIXED: u64 = 0x10;
    const MAP_ANONYMOUS: u64 = 0x20;
    let [address, length, protection, flags, _fd, offset] = args;
    let offset = if page_offset {
        offset.saturating_mul(PAGE)
    } else {
        offset
    };
    if flags & MAP_ANONYMOUS == 0 {
        return -ENOSYS; // file mappings arrive with the VFS (H6)
    }
    let Some(length) = page_round(length).filter(|&l| l != 0) else {
        return -EINVAL;
    };
    if offset % PAGE != 0 {
        return -EINVAL;
    }
    let (low, high) = user.user_range();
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
        let Some(start) = process
            .mmap_top
            .checked_sub(length)
            .filter(|&s| s >= process.brk_end + PAGE)
        else {
            return -ENOMEM;
        };
        process.mmap_top = start;
        start
    };
    if user.map_anonymous(
        target,
        length,
        protection & PROT_WRITE != 0,
        protection & PROT_EXEC != 0,
    ) {
        target as i64
    } else {
        -ENOMEM
    }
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
    let result = match sys {
        Sys::Write => write_all(user, args[0], args[1], args[2]),
        Sys::Writev => {
            let word = user.word() as u64;
            let (fd, vector, count) = (args[0], args[1], args[2]);
            if count > 1024 {
                -EINVAL
            } else {
                let mut total = 0i64;
                let mut failed = None;
                for index in 0..count {
                    let entry = vector + index * 2 * word;
                    let (Some(base), Some(length)) =
                        (read_word(user, entry), read_word(user, entry + word))
                    else {
                        failed = Some(-EFAULT);
                        break;
                    };
                    if length == 0 {
                        continue;
                    }
                    let written = write_all(user, fd, base, length);
                    if written < 0 {
                        failed = Some(written);
                        break;
                    }
                    total += written;
                }
                match failed {
                    Some(error) if total == 0 => error,
                    _ => total,
                }
            }
        }
        Sys::Read => {
            if args[0] != 0 {
                -EBADF
            } else {
                let mut buffer = [0u8; 256];
                let length = (args[2] as usize).min(buffer.len());
                let read = user.console_read(&mut buffer[..length]);
                if user.copy_to_user(args[1], &buffer[..read]) {
                    read as i64
                } else {
                    -EFAULT
                }
            }
        }
        Sys::Close => {
            if args[0] <= 2 {
                0
            } else {
                -EBADF
            }
        }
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
            match page_round(args[1]) {
                Some(length)
                    if args[0] % PAGE == 0 && args[0] >= low && args[0] + length <= high =>
                {
                    user.unmap(args[0], length);
                    0
                }
                _ => -EINVAL,
            }
        }
        // Permissions stay as mapped for now; accepted so runtimes start.
        Sys::Mprotect | Sys::Madvise => 0,
        Sys::Ioctl => {
            const TCGETS: u64 = 0x5401;
            const TIOCGWINSZ: u64 = 0x5413;
            match (args[0], args[1]) {
                (0..=2, TIOCGWINSZ) => {
                    // rows, columns, xpixel, ypixel
                    let size: [u16; 4] = [25, 80, 0, 0];
                    let bytes: Vec<u8> = size.iter().flat_map(|v| v.to_le_bytes()).collect();
                    if user.copy_to_user(args[2], &bytes) {
                        0
                    } else {
                        -EFAULT
                    }
                }
                (0..=2, TCGETS) => -ENOTTY,
                _ => -ENOTTY,
            }
        }
        Sys::Poll | Sys::Ppoll => {
            // struct pollfd { int fd; short events; short revents; }: report
            // the standard descriptors as ready for what they asked.
            let (fds, count) = (args[0], args[1].min(64));
            let mut ready = 0;
            for index in 0..count {
                let mut entry = [0u8; 8];
                if !user.copy_from_user(fds + index * 8, &mut entry) {
                    return Outcome::Return(-EFAULT);
                }
                let fd = i32::from_le_bytes(entry[..4].try_into().unwrap());
                let events = u16::from_le_bytes(entry[4..6].try_into().unwrap());
                let revents: u16 = if (0..=2).contains(&fd) {
                    events & 0x4
                } else {
                    0x20
                }; // POLLOUT / POLLNVAL
                entry[6..8].copy_from_slice(&revents.to_le_bytes());
                if revents != 0 {
                    ready += 1;
                }
                if !user.copy_to_user(fds + index * 8 + 6, &entry[6..8]) {
                    return Outcome::Return(-EFAULT);
                }
            }
            ready
        }
        Sys::Getpid | Sys::Gettid => process.pid as i64,
        Sys::Getuid | Sys::Geteuid | Sys::Getgid | Sys::Getegid => 0,
        Sys::Uname => uname(user, args[0]),
        Sys::SetTidAddress => {
            process.clear_child_tid = args[0];
            process.pid as i64
        }
        Sys::RtSigaction | Sys::RtSigprocmask | Sys::Sigaltstack => {
            // Signals arrive in H7. Report empty old state where requested.
            let old = match sys {
                Sys::RtSigaction => args[2],
                Sys::RtSigprocmask => args[2],
                _ => args[1],
            };
            let size = match sys {
                Sys::Sigaltstack => 3 * user.word(),
                Sys::RtSigprocmask => 8,
                _ => 4 * user.word() + 8,
            };
            if old != 0 && !user.copy_to_user(old, &alloc::vec![0u8; size]) {
                -EFAULT
            } else {
                0
            }
        }
        Sys::ClockGettime | Sys::ClockGettime64 => {
            let now = user.uptime_ns();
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
        }
        Sys::Getrandom => {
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
        Sys::SetRobustList => 0,
        // glibc falls back cleanly when restartable sequences are missing.
        Sys::Rseq => -ENOSYS,
        // No filesystem yet (H6): /proc/self/exe and friends do not exist.
        Sys::Readlinkat => -ENOENT,
        Sys::Prlimit64 => {
            // prlimit64(pid, resource, new, old): report limits, accept none.
            const RLIMIT_STACK: u64 = 3;
            const RLIM_INFINITY: u64 = u64::MAX;
            let (resource, new, old) = (args[1], args[2], args[3]);
            if new != 0 {
                -EPERM
            } else if old == 0 {
                0
            } else {
                let current = if resource == RLIMIT_STACK {
                    8 << 20
                } else {
                    RLIM_INFINITY
                };
                let mut bytes = Vec::new();
                bytes.extend_from_slice(&current.to_le_bytes());
                bytes.extend_from_slice(&RLIM_INFINITY.to_le_bytes());
                if user.copy_to_user(old, &bytes) {
                    0
                } else {
                    -EFAULT
                }
            }
        }
        Sys::Fstat => {
            if args[0] > 2 {
                -EBADF
            } else {
                let bytes = console_stat(user.stat_layout());
                if user.copy_to_user(args[1], &bytes) {
                    0
                } else {
                    -EFAULT
                }
            }
        }
        Sys::Fstatat => {
            const AT_EMPTY_PATH: u64 = 0x1000;
            let mut first = [0u8; 1];
            let empty = user.copy_from_user(args[1], &mut first) && first[0] == 0;
            if args[3] & AT_EMPTY_PATH != 0 && empty && args[0] <= 2 {
                let bytes = console_stat(user.stat_layout());
                if user.copy_to_user(args[2], &bytes) {
                    0
                } else {
                    -EFAULT
                }
            } else {
                -ENOENT
            }
        }
        Sys::Arch(_) | Sys::Unknown(_) => -ENOSYS,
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
        fn console_write(&mut self, bytes: &[u8]) {
            self.console.extend_from_slice(bytes);
        }
        fn console_read(&mut self, _: &mut [u8]) -> usize {
            0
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
            pid: 7,
            brk_start: 0x60_0000,
            brk_end: 0x60_0000,
            mmap_top: 0x7f00_0000_0000,
            ..Default::default()
        }
    }

    fn call(p: &mut Process, user: &mut Fake, sys: Sys, args: [u64; 6]) -> i64 {
        match dispatch(p, user, sys, args) {
            Outcome::Return(value) => value,
            Outcome::Exit(_) => panic!("unexpected exit"),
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
                Sys::Munmap,
                [first as u64, 10_000, 0, 0, 0, 0]
            ),
            0
        );
        assert!(!user.copy_to_user(first as u64, b"x"));
        assert_eq!(
            call(&mut p, &mut user, Sys::Mmap, [0, 4096, 3, 0x2, 3, 0]),
            -ENOSYS
        );
        assert_eq!(
            call(&mut p, &mut user, Sys::Mmap, [0, 0, 3, 0x22, 0, 0]),
            -EINVAL
        );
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
        assert!(matches!(
            dispatch(&mut p, &mut user, Sys::ExitGroup, [300, 0, 0, 0, 0, 0]),
            Outcome::Exit(44)
        ));
        assert_eq!(p.exit_code, Some(44));
    }
}
