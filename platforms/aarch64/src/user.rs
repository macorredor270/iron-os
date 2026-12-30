//! AArch64 user mode: entering EL0, address-space switching and the Linux
//! AArch64 (asm-generic) syscall numbering. Process management and the
//! syscall semantics are shared (`iron_core::process` / `linux`).

use crate::interrupts::{self, Frame};
use crate::mm;
use core::arch::global_asm;
use iron_core::linux::{self, StatLayout, Sys};
use iron_core::process::{self, Abi, Platform, UserRegs};

pub static ARCH_INITRAMFS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/initramfs-arch.pack"));

global_asm!(
    r#"
    .section .text
    .global iron_enter_user_regs
iron_enter_user_regs:         // x0 = *const [u64; 35], x1 = kernel stack top
    msr daifset, #0xf
    mov sp, x1                  // exceptions from EL0 start here
    ldr x2, [x0, #33*8]
    msr sp_el0, x2
    ldr x2, [x0, #31*8]
    msr elr_el1, x2
    ldr x2, [x0, #32*8]
    msr spsr_el1, x2
    ldr x2, [x0, #34*8]
    msr tpidr_el0, x2
    ldp x2,  x3,  [x0, #2*8]
    ldp x4,  x5,  [x0, #4*8]
    ldp x6,  x7,  [x0, #6*8]
    ldp x8,  x9,  [x0, #8*8]
    ldp x10, x11, [x0, #10*8]
    ldp x12, x13, [x0, #12*8]
    ldp x14, x15, [x0, #14*8]
    ldp x16, x17, [x0, #16*8]
    ldp x18, x19, [x0, #18*8]
    ldp x20, x21, [x0, #20*8]
    ldp x22, x23, [x0, #22*8]
    ldp x24, x25, [x0, #24*8]
    ldp x26, x27, [x0, #26*8]
    ldp x28, x29, [x0, #28*8]
    ldr x30, [x0, #30*8]
    ldp x0,  x1,  [x0, #0*8]
    eret
"#
);

unsafe extern "C" {
    fn iron_enter_user_regs(regs: *const u64, kernel_stack_top: u64) -> !;
}

const REG_ELR: usize = 31;
const REG_SPSR: usize = 32;
const REG_SP_EL0: usize = 33;
const REG_TPIDR: usize = 34;

fn capture_regs(frame: &Frame) -> UserRegs {
    let mut regs = UserRegs::default();
    regs.words[..31].copy_from_slice(&frame.x);
    regs.words[REG_ELR] = frame.elr;
    regs.words[REG_SPSR] = frame.spsr & 0xf000_0000;
    regs.words[REG_SP_EL0] = frame.sp_el0;
    regs.words[REG_TPIDR] = frame.tpidr_el0;
    regs
}

fn apply_regs(frame: &mut Frame, regs: &UserRegs) {
    frame.x.copy_from_slice(&regs.words[..31]);
    frame.elr = regs.words[REG_ELR];
    frame.spsr = regs.words[REG_SPSR] & 0xf000_0000;
    frame.sp_el0 = regs.words[REG_SP_EL0];
    frame.tpidr_el0 = regs.words[REG_TPIDR];
}

pub fn init() {
    mm::kernel_ttbr0();
    process::init(&AARCH64);
    crate::puts("[OK] EL0 entry ready (Linux AArch64 ABI)\n");
}

/// Scheduler hook: install the thread's TTBR0.
pub fn activate(_kernel_stack_top: usize, space: usize) {
    let root = match process::set_current(space) {
        Some(context) => context.root,
        None => mm::kernel_ttbr0(),
    };
    mm::switch_ttbr0(root);
}

fn map_number(number: u64) -> Sys {
    match number {
        29 => Sys::Ioctl,
        57 => Sys::Close,
        63 => Sys::Read,
        64 => Sys::Write,
        66 => Sys::Writev,
        72 => Sys::Pselect6,
        73 => Sys::Ppoll,
        78 => Sys::Readlinkat,
        79 => Sys::Fstatat,
        291 => Sys::Statx,
        80 => Sys::Fstat,
        93 => Sys::Exit,
        94 => Sys::ExitGroup,
        96 => Sys::SetTidAddress,
        98 => Sys::Futex,
        19 => Sys::Eventfd2,
        26 => Sys::InotifyInit1,
        27 => Sys::InotifyAddWatch,
        28 => Sys::InotifyRmWatch,
        20 => Sys::EpollCreate1,
        21 => Sys::EpollCtl,
        22 => Sys::EpollPwait,
        99 => Sys::SetRobustList,
        113 => Sys::ClockGettime,
        114 => Sys::ClockGetres,
        101 => Sys::Nanosleep,
        115 => Sys::ClockNanosleep,
        85 => Sys::TimerfdCreate,
        86 => Sys::TimerfdSettime,
        87 => Sys::TimerfdGettime,
        129 => Sys::Kill,
        131 => Sys::Tgkill,
        132 => Sys::Sigaltstack,
        134 => Sys::RtSigaction,
        135 => Sys::RtSigprocmask,
        133 => Sys::RtSigsuspend,
        139 => Sys::RtSigreturn,
        154 => Sys::Setpgid,
        155 => Sys::Getpgid,
        156 => Sys::Getsid,
        157 => Sys::Setsid,
        160 => Sys::Uname,
        142 => Sys::Reboot,
        179 => Sys::Sysinfo,
        172 => Sys::Getpid,
        173 => Sys::Getppid,
        174 => Sys::Getuid,
        146 => Sys::Setuid,
        144 => Sys::Setgid,
        145 => Sys::Setreuid,
        143 => Sys::Setregid,
        158 => Sys::Getgroups,
        159 => Sys::Setgroups,
        147 => Sys::Setresuid,
        148 => Sys::Getresuid,
        149 => Sys::Setresgid,
        150 => Sys::Getresgid,
        151 => Sys::Setfsuid,
        152 => Sys::Setfsgid,
        55 => Sys::Fchown,
        54 => Sys::Fchownat,
        175 => Sys::Geteuid,
        176 => Sys::Getgid,
        177 => Sys::Getegid,
        169 => Sys::Gettimeofday,
        178 => Sys::Gettid,
        214 => Sys::Brk,
        215 => Sys::Munmap,
        220 => Sys::Clone,
        124 => Sys::SchedYield,
        221 => Sys::Execve,
        222 => Sys::Mmap,
        226 => Sys::Mprotect,
        233 => Sys::Madvise,
        165 => Sys::Getrusage,
        260 => Sys::Wait4,
        95 => Sys::Waitid,
        261 => Sys::Prlimit64,
        278 => Sys::Getrandom,
        293 => Sys::Rseq,
        17 => Sys::Getcwd,
        23 => Sys::Dup,
        24 => Sys::Dup3,
        25 => Sys::Fcntl,
        34 => Sys::Mkdirat,
        35 => Sys::Unlinkat,
        37 => Sys::Linkat,
        36 => Sys::Symlinkat,
        38 => Sys::Renameat,
        45 => Sys::Truncate,
        46 => Sys::Ftruncate,
        48 => Sys::Faccessat,
        49 => Sys::Chdir,
        50 => Sys::Fchdir,
        52 => Sys::Fchmod,
        53 => Sys::Fchmodat,
        56 => Sys::Openat,
        198 => Sys::Socket,
        199 => Sys::Socketpair,
        200 => Sys::Bind,
        201 => Sys::Listen,
        202 => Sys::Accept,
        203 => Sys::Connect,
        242 => Sys::Accept4,
        204 => Sys::Getsockname,
        205 => Sys::Getpeername,
        206 => Sys::Sendto,
        207 => Sys::Recvfrom,
        211 => Sys::Sendmsg,
        269 => Sys::Sendmmsg,
        71 => Sys::Sendfile,
        285 => Sys::CopyFileRange,
        32 => Sys::Flock,
        212 => Sys::Recvmsg,
        208 => Sys::Setsockopt,
        209 => Sys::Getsockopt,
        210 => Sys::Shutdown,
        59 => Sys::Pipe2,
        61 => Sys::Getdents64,
        62 => Sys::Lseek,
        65 => Sys::Readv,
        67 => Sys::Pread64,
        68 => Sys::Pwrite64,
        69 => Sys::Preadv,
        70 => Sys::Pwritev,
        82 => Sys::Fsync,
        83 => Sys::Fsync,
        81 => Sys::Fsync,  // sync
        267 => Sys::Fsync, // syncfs
        40 => Sys::Mount,
        39 => Sys::Umount2,
        43 => Sys::Statfs,
        90 => Sys::Capget,
        167 => Sys::Prctl,
        120 => Sys::SchedGetscheduler,
        121 => Sys::SchedGetparam,
        122 => Sys::SchedSetaffinity,
        123 => Sys::SchedGetaffinity,
        130 => Sys::Tkill,
        44 => Sys::Fstatfs,
        88 => Sys::Utimensat,
        166 => Sys::Umask,
        141 => Sys::Getpriority,
        140 => Sys::Setpriority,
        276 => Sys::Renameat2,
        414 => Sys::PpollTime64,
        439 => Sys::Faccessat,
        other => Sys::Unknown(other),
    }
}

/// SVC from EL0: number in x8, arguments in x0-x5, result in x0.
pub fn syscall(frame: &mut Frame) {
    let sys = map_number(frame.x[8]);
    // AArch64 clone(flags, stack, ptid, tls, ctid) -> canonical [flags, stack, ptid, ctid, tls].
    let args = if sys == Sys::Clone {
        [
            frame.x[0], frame.x[1], frame.x[2], frame.x[4], frame.x[3], frame.x[5],
        ]
    } else {
        [
            frame.x[0], frame.x[1], frame.x[2], frame.x[3], frame.x[4], frame.x[5],
        ]
    };
    let mut regs = capture_regs(frame);
    // Let other threads (and the timer) run while the call executes.
    // SAFETY: the frame is saved; IRQs may nest from here on.
    unsafe { core::arch::asm!("msr daifclr, #2", options(nomem, nostack)) };
    let outcome = process::syscall(sys, args, &mut regs);
    // SAFETY: mask IRQs again before the exception return path.
    unsafe { core::arch::asm!("msr daifset, #2", options(nomem, nostack)) };
    if outcome.exec {
        apply_regs(frame, &regs);
    } else {
        frame.x[0] = outcome.value as u64;
    }
}

struct Aarch64Platform;

impl Platform for Aarch64Platform {
    fn abi(&self) -> Abi {
        Abi {
            machine: "aarch64",
            platform: "aarch64",
            word: 8,
            elf_machine: iron_core::elf::EM_AARCH64,
            elf_64: true,
            stat: StatLayout::Generic64,
            user_start: mm::USER_START,
            user_end: mm::USER_END,
            stack_top: mm::USER_END - 0x2000,
            // shortcut: reserved eagerly and copied by fork, raise it with demand-zero pages.
            stack_size: 1 << 20,
            mmap_top: 0x70_0000_0000,
            pie_base: 0x55_5555_0000,
            hwcap: 0,
        }
    }
    fn initramfs(&self) -> &'static [u8] {
        ARCH_INITRAMFS
    }
    fn user_pages(&self, root: u64, start: u64, end: u64, visit: &mut dyn FnMut(u64, u8)) {
        mm::user_pages(root, start, end, visit);
    }
    fn memory_bytes(&self) -> (u64, u64) {
        (mm::usable_bytes(), mm::free_frame_bytes())
    }
    fn create_address_space(&self) -> Option<u64> {
        mm::create_address_space()
    }
    fn clone_address_space(&self, root: u64) -> Option<u64> {
        mm::clone_address_space(root)
    }
    fn switch_address_space(&self, root: u64, _tls: u64) {
        mm::switch_ttbr0(root);
    }
    fn destroy_address_space(&self, root: u64) {
        mm::destroy_address_space(root)
    }
    fn map_user(
        &self,
        root: u64,
        address: u64,
        frame: u64,
        writable: bool,
        executable: bool,
    ) -> bool {
        mm::map_user(root, address, frame, writable, executable)
    }
    fn protect_user(
        &self,
        root: u64,
        address: u64,
        readable: bool,
        writable: bool,
        executable: bool,
    ) {
        mm::protect_user(root, address, readable, writable, executable)
    }
    fn unmap_user(&self, root: u64, address: u64) {
        mm::unmap_user(root, address)
    }
    fn user_translate(&self, root: u64, address: u64, write: bool) -> Option<u64> {
        mm::user_translate(root, address, write)
    }
    fn user_mapped(&self, root: u64, address: u64) -> bool {
        mm::user_mapped(root, address)
    }
    fn phys_to_virt(&self, physical: u64) -> *mut u8 {
        mm::phys_to_virt(physical)
    }
    fn allocate_frame(&self) -> Option<u64> {
        mm::allocate_frame()
    }
    fn free_frame(&self, physical: u64) {
        mm::free_frame(physical);
    }
    fn console_write(&self, bytes: &[u8]) {
        // Output post-processing happens in the TTY layer, not here.
        for &byte in bytes {
            crate::put_byte(byte);
        }
    }
    fn uptime_ns(&self) -> u64 {
        interrupts::uptime_ns()
    }

    fn clock_resolution_ns(&self) -> u64 {
        interrupts::uptime_resolution_ns()
    }
    fn fresh_regs(&self, entry: u64, stack: u64) -> UserRegs {
        let mut regs = UserRegs::default();
        regs.words[REG_ELR] = entry;
        regs.words[REG_SP_EL0] = stack;
        regs
    }
    fn set_syscall_return(&self, regs: &mut UserRegs, value: i64) {
        regs.words[0] = value as u64;
    }
    fn set_child_stack(&self, regs: &mut UserRegs, stack: u64) {
        regs.words[REG_SP_EL0] = stack;
    }
    fn stack_pointer(&self, regs: &UserRegs) -> u64 {
        regs.words[REG_SP_EL0]
    }
    fn signal_frame(
        &self,
        regs: &UserRegs,
        _signal: u64,
        _restorer: u64,
        info: Option<process::SignalInfo>,
        alt_stack: Option<linux::AltStack>,
    ) -> Option<process::SignalFrame> {
        let top = alt_stack.map_or(regs.words[REG_SP_EL0], |stack| {
            stack.sp.saturating_add(stack.size)
        });
        let Some(info) = info else {
            let stack = top.checked_sub(16)? & !15;
            return Some(process::SignalFrame {
                stack,
                bytes: alloc::vec::Vec::new(),
                info: 0,
                context: 0,
                siginfo: false,
            });
        };
        // SP stays below the frame: the handler may push without touching it.
        let info_address = top.checked_sub(128)? & !15;
        let context_address = info_address.checked_sub(4608)?;
        let stack = context_address.checked_sub(16)?;
        let mut bytes = alloc::vec![0u8; (info_address + 128 - stack) as usize];
        let mut put = |offset: usize, value: u64| {
            bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        };
        // ucontext_t at stack + 16.
        let uc = (context_address - stack) as usize;
        if let Some(alt) = alt_stack {
            put(uc + 16, alt.sp);
            put(uc + 32, alt.size);
        } else {
            put(uc + 24, 2); // SS_DISABLE
        }
        // uc_mcontext: fault_address, regs[31], sp, pc, pstate.
        let mcontext = uc + 176;
        for (index, word) in regs.words[..31].iter().enumerate() {
            put(mcontext + 8 + index * 8, *word);
        }
        put(mcontext + 8 + 31 * 8, regs.words[REG_SP_EL0]);
        put(mcontext + 8 + 32 * 8, regs.words[REG_ELR]);
        put(mcontext + 8 + 33 * 8, regs.words[REG_SPSR]);
        let si = (info_address - stack) as usize;
        put(si, info.signal as u64);
        put(si + 8, info.code as u32 as u64);
        put(si + 16, info.pid as u64);
        put(si + 20, info.uid as u64);
        Some(process::SignalFrame {
            stack,
            bytes,
            info: info_address,
            context: context_address,
            siginfo: true,
        })
    }
    fn setup_signal_handler(
        &self,
        regs: &mut UserRegs,
        signal: u64,
        handler: u64,
        restorer: u64,
        frame: &process::SignalFrame,
    ) {
        regs.words[0] = signal;
        if frame.siginfo {
            regs.words[1] = frame.info;
            regs.words[2] = frame.context;
        }
        regs.words[30] = restorer;
        regs.words[REG_ELR] = handler;
        regs.words[REG_SP_EL0] = frame.stack;
    }
    fn restart_syscall(&self, regs: &mut UserRegs, sys: Sys, args: [u64; 6]) -> bool {
        let number = match sys {
            Sys::Read => 63,
            Sys::Wait4 => 260,
            _ => return false,
        };
        let Some(pc) = regs.words[REG_ELR].checked_sub(4) else {
            return false;
        };
        // AArch64 returns syscall values in x0, which is also argument 0.
        // complete_syscall writes -EINTR there before signal delivery; without
        // restoring all original arguments, a restarted read retries with
        // fd=-EINTR and fails with EBADF (x86 return registers do not alias args).
        regs.words[..6].copy_from_slice(&args);
        regs.words[REG_ELR] = pc;
        regs.words[8] = number;
        true
    }
    fn apply_clone_tls(&self, _root: u64, regs: &mut UserRegs, tls_arg: u64) -> Option<u64> {
        if tls_arg >= mm::USER_END {
            return None;
        }
        regs.words[REG_TPIDR] = tls_arg;
        Some(tls_arg)
    }
    unsafe fn enter_user_regs(&self, regs: &UserRegs, kernel_stack_top: usize) -> ! {
        // SAFETY: forwarded contract.
        unsafe { iron_enter_user_regs(regs.words.as_ptr(), kernel_stack_top as u64 & !0xf) }
    }
}

static AARCH64: Aarch64Platform = Aarch64Platform;
