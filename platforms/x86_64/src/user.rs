//! x86-64 user mode: SYSCALL entry, ring 3 entry, address-space switching
//! and the Linux x86-64 syscall numbering. Process management and the
//! syscall semantics are shared (`iron_core::process` / `linux`).
//!
//! One CPU: the syscall entry uses plain statics for the kernel stack and
//! the scratch user RSP (per-CPU data with SWAPGS arrives with SMP).

use crate::{interrupts, mm, serial};
use core::arch::{asm, global_asm};
use iron_core::linux::{self, StatLayout, Sys};
use iron_core::process::{self, Abi, Platform, UserRegs};

#[unsafe(link_section = ".initramfs")]
static ARCH_INITRAMFS: [u8; include_bytes!(concat!(env!("OUT_DIR"), "/initramfs-arch.pack"))
    .len()] = *include_bytes!(concat!(env!("OUT_DIR"), "/initramfs-arch.pack"));

#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
static mut iron_kernel_rsp: u64 = 0;
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
static mut iron_user_rsp: u64 = 0;

// SYSCALL: RCX = user RIP, R11 = user RFLAGS, IF cleared by FMASK.
global_asm!(
    r#"
    .section .text
    .global iron_syscall_entry
iron_syscall_entry:
    mov [rip + iron_user_rsp], rsp
    mov rsp, [rip + iron_kernel_rsp]
    push qword ptr [rip + iron_user_rsp]
    push r11
    push rcx
    push rax
    push rdi
    push rsi
    push rdx
    push r10
    push r8
    push r9
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    sti
    call iron_syscall
    cli
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    pop r9
    pop r8
    pop r10
    pop rdx
    pop rsi
    pop rdi
    pop rax
    pop rcx
    pop r11
    pop rsp
    sysretq

    .global iron_enter_user_regs
iron_enter_user_regs:         // rdi = *const [u64; 19]
    cli
    push {user_data}
    push qword ptr [rdi + 7*8]
    push qword ptr [rdi + 17*8]
    push {user_code}
    push qword ptr [rdi + 16*8]
    mov rax, [rdi + 0*8]
    mov rbx, [rdi + 1*8]
    mov rcx, [rdi + 2*8]
    mov rdx, [rdi + 3*8]
    mov rsi, [rdi + 4*8]
    mov rbp, [rdi + 6*8]
    mov r8,  [rdi + 8*8]
    mov r9,  [rdi + 9*8]
    mov r10, [rdi + 10*8]
    mov r11, [rdi + 11*8]
    mov r12, [rdi + 12*8]
    mov r13, [rdi + 13*8]
    mov r14, [rdi + 14*8]
    mov r15, [rdi + 15*8]
    mov rdi, [rdi + 5*8]
    iretq
"#,
    user_data = const interrupts::USER_DATA as u64,
    user_code = const interrupts::USER_CODE as u64,
);

unsafe extern "C" {
    fn iron_syscall_entry();
    fn iron_enter_user_regs(regs: *const u64) -> !;
}

#[repr(C)]
struct SyscallFrame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    rbp: u64,
    rbx: u64,
    r9: u64,
    r8: u64,
    r10: u64,
    rdx: u64,
    rsi: u64,
    rdi: u64,
    number: u64,
    rip: u64,
    rflags: u64,
    rsp: u64,
}

const REG_RAX: usize = 0;
const REG_RBX: usize = 1;
const REG_RCX: usize = 2;
const REG_RDX: usize = 3;
const REG_RSI: usize = 4;
const REG_RDI: usize = 5;
const REG_RBP: usize = 6;
const REG_RSP: usize = 7;
const REG_R8: usize = 8;
const REG_R9: usize = 9;
const REG_R10: usize = 10;
const REG_R11: usize = 11;
const REG_R12: usize = 12;
const REG_R13: usize = 13;
const REG_R14: usize = 14;
const REG_R15: usize = 15;
const REG_RIP: usize = 16;
const REG_RFLAGS: usize = 17;
const REG_TLS: usize = 18;

fn capture_regs(frame: &SyscallFrame, tls: u64) -> UserRegs {
    let mut regs = UserRegs::default();
    regs.words[REG_RAX] = frame.number;
    regs.words[REG_RBX] = frame.rbx;
    regs.words[REG_RCX] = frame.rip;
    regs.words[REG_RDX] = frame.rdx;
    regs.words[REG_RSI] = frame.rsi;
    regs.words[REG_RDI] = frame.rdi;
    regs.words[REG_RBP] = frame.rbp;
    regs.words[REG_RSP] = frame.rsp;
    regs.words[REG_R8] = frame.r8;
    regs.words[REG_R9] = frame.r9;
    regs.words[REG_R10] = frame.r10;
    regs.words[REG_R11] = frame.rflags;
    regs.words[REG_R12] = frame.r12;
    regs.words[REG_R13] = frame.r13;
    regs.words[REG_R14] = frame.r14;
    regs.words[REG_R15] = frame.r15;
    regs.words[REG_RIP] = frame.rip;
    regs.words[REG_RFLAGS] = (frame.rflags & 0x0025_0dd5) | 0x202;
    regs.words[REG_TLS] = tls;
    regs
}

fn apply_regs(frame: &mut SyscallFrame, regs: &UserRegs) {
    frame.number = regs.words[REG_RAX];
    frame.rbx = regs.words[REG_RBX];
    frame.rdx = regs.words[REG_RDX];
    frame.rsi = regs.words[REG_RSI];
    frame.rdi = regs.words[REG_RDI];
    frame.rbp = regs.words[REG_RBP];
    frame.rsp = regs.words[REG_RSP];
    frame.r8 = regs.words[REG_R8];
    frame.r9 = regs.words[REG_R9];
    frame.r10 = regs.words[REG_R10];
    frame.r12 = regs.words[REG_R12];
    frame.r13 = regs.words[REG_R13];
    frame.r14 = regs.words[REG_R14];
    frame.r15 = regs.words[REG_R15];
    frame.rip = regs.words[REG_RIP];
    frame.rflags = (regs.words[REG_RFLAGS] & 0x0025_0dd5) | 0x202;
}

fn wrmsr(msr: u32, value: u64) {
    // SAFETY: architectural MSR writes done by the kernel.
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32, options(nomem, nostack));
    }
}

fn rdmsr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: architectural MSR read.
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack))
    };
    ((high as u64) << 32) | low as u64
}

const IA32_EFER: u32 = 0xc000_0080;
const IA32_STAR: u32 = 0xc000_0081;
const IA32_LSTAR: u32 = 0xc000_0082;
const IA32_FMASK: u32 = 0xc000_0084;
const IA32_FS_BASE: u32 = 0xc000_0100;

/// Enables SYSCALL/SYSRET.
pub fn init() {
    wrmsr(IA32_EFER, rdmsr(IA32_EFER) | 1);
    // Kernel CS = 0x08 (SS 0x10); SYSRET user SS = base+8, CS = base+16. The base
    // carries RPL 3: AMD does not force it into SS, and IRETQ would then fault.
    wrmsr(
        IA32_STAR,
        ((interrupts::USER_DATA as u64 - 8) << 48) | ((interrupts::KERNEL_CODE as u64) << 32),
    );
    wrmsr(IA32_LSTAR, iron_syscall_entry as *const () as u64);
    // Clear IF, TF, DF, AC, NT and IOPL on entry.
    wrmsr(IA32_FMASK, 0x4_7700);
    process::init(&X86_64);
    serial::write_str("[OK] SYSCALL/SYSRET enabled (Linux x86-64 ABI)\n");
}

/// Scheduler hook: install a thread's address space and kernel stack.
pub fn activate(kernel_stack_top: usize, space: usize) {
    let top = kernel_stack_top as u64 & !0xf;
    // SAFETY: single CPU, interrupts are off in the scheduler.
    unsafe { iron_kernel_rsp = top };
    interrupts::set_kernel_stack(top);
    let root = match process::set_current(space) {
        Some(context) => {
            wrmsr(IA32_FS_BASE, context.tls);
            context.root
        }
        None => mm::kernel_root(),
    };
    let current: u64;
    // SAFETY: switching to page tables that share the kernel half.
    unsafe {
        asm!("mov {}, cr3", out(reg) current, options(nomem, nostack));
        if current & 0x000f_ffff_ffff_f000 != root {
            asm!("mov cr3, {}", in(reg) root, options(nostack));
        }
    }
}

fn map_number(number: u64) -> Sys {
    match number {
        0 => Sys::Read,
        1 => Sys::Write,
        3 => Sys::Close,
        5 => Sys::Fstat,
        7 => Sys::Poll,
        23 => Sys::Select,
        270 => Sys::Pselect6,
        9 => Sys::Mmap,
        10 => Sys::Mprotect,
        11 => Sys::Munmap,
        12 => Sys::Brk,
        24 => Sys::SchedYield,
        13 => Sys::RtSigaction,
        14 => Sys::RtSigprocmask,
        130 => Sys::RtSigsuspend,
        15 => Sys::RtSigreturn,
        16 => Sys::Ioctl,
        20 => Sys::Writev,
        22 => Sys::Pipe,
        28 => Sys::Madvise,
        39 => Sys::Getpid,
        56 => Sys::Clone,
        57 => Sys::Fork,
        58 => Sys::Vfork,
        59 => Sys::Execve,
        60 => Sys::Exit,
        61 => Sys::Wait4,
        247 => Sys::Waitid,
        98 => Sys::Getrusage,
        62 => Sys::Kill,
        63 => Sys::Uname,
        99 => Sys::Sysinfo,
        96 => Sys::Gettimeofday,
        201 => Sys::Time,
        102 => Sys::Getuid,
        105 => Sys::Setuid,
        106 => Sys::Setgid,
        113 => Sys::Setreuid,
        114 => Sys::Setregid,
        115 => Sys::Getgroups,
        116 => Sys::Setgroups,
        117 => Sys::Setresuid,
        118 => Sys::Getresuid,
        119 => Sys::Setresgid,
        120 => Sys::Getresgid,
        122 => Sys::Setfsuid,
        123 => Sys::Setfsgid,
        92 => Sys::Chown,
        93 => Sys::Fchown,
        94 => Sys::Lchown,
        260 => Sys::Fchownat,
        104 => Sys::Getgid,
        107 => Sys::Geteuid,
        108 => Sys::Getegid,
        109 => Sys::Setpgid,
        110 => Sys::Getppid,
        111 => Sys::Getpgrp,
        112 => Sys::Setsid,
        121 => Sys::Getpgid,
        124 => Sys::Getsid,
        125 => Sys::Capget,
        131 => Sys::Sigaltstack,
        157 => Sys::Prctl,
        158 => Sys::Arch(158),
        186 => Sys::Gettid,
        200 => Sys::Tkill,
        202 => Sys::Futex,
        203 => Sys::SchedSetaffinity,
        204 => Sys::SchedGetaffinity,
        143 => Sys::SchedGetparam,
        145 => Sys::SchedGetscheduler,
        290 => Sys::Eventfd2,
        253 => Sys::InotifyInit,
        294 => Sys::InotifyInit1,
        254 => Sys::InotifyAddWatch,
        255 => Sys::InotifyRmWatch,
        218 => Sys::SetTidAddress,
        228 => Sys::ClockGettime,
        229 => Sys::ClockGetres,
        35 => Sys::Nanosleep,
        230 => Sys::ClockNanosleep,
        283 => Sys::TimerfdCreate,
        286 => Sys::TimerfdSettime,
        287 => Sys::TimerfdGettime,
        232 => Sys::EpollWait,
        233 => Sys::EpollCtl,
        281 => Sys::EpollPwait,
        291 => Sys::EpollCreate1,
        231 => Sys::ExitGroup,
        234 => Sys::Tgkill,
        262 => Sys::Fstatat,
        332 => Sys::Statx,
        267 => Sys::Readlinkat,
        273 => Sys::SetRobustList,
        302 => Sys::Prlimit64,
        318 => Sys::Getrandom,
        334 => Sys::Rseq,
        2 => Sys::Open,
        4 => Sys::Stat,
        6 => Sys::Lstat,
        8 => Sys::Lseek,
        17 => Sys::Pread64,
        18 => Sys::Pwrite64,
        295 => Sys::Preadv,
        296 => Sys::Pwritev,
        19 => Sys::Readv,
        21 => Sys::Access,
        32 => Sys::Dup,
        33 => Sys::Dup2,
        72 => Sys::Fcntl,
        74 => Sys::Fsync,
        75 => Sys::Fsync,
        162 => Sys::Fsync, // sync
        306 => Sys::Fsync, // syncfs
        165 => Sys::Mount,
        166 => Sys::Umount2,
        137 => Sys::Statfs,
        138 => Sys::Fstatfs,
        76 => Sys::Truncate,
        77 => Sys::Ftruncate,
        79 => Sys::Getcwd,
        80 => Sys::Chdir,
        81 => Sys::Fchdir,
        82 => Sys::Rename,
        83 => Sys::Mkdir,
        84 => Sys::Rmdir,
        85 => Sys::Creat,
        87 => Sys::Unlink,
        88 => Sys::Symlink,
        89 => Sys::Readlink,
        90 => Sys::Chmod,
        91 => Sys::Fchmod,
        95 => Sys::Umask,
        140 => Sys::Getpriority,
        141 => Sys::Setpriority,
        217 => Sys::Getdents64,
        257 => Sys::Openat,
        258 => Sys::Mkdirat,
        86 => Sys::Link,
        265 => Sys::Linkat,
        263 => Sys::Unlinkat,
        264 => Sys::Renameat,
        266 => Sys::Symlinkat,
        268 => Sys::Fchmodat,
        269 => Sys::Faccessat,
        271 => Sys::Ppoll,
        280 => Sys::Utimensat,
        292 => Sys::Dup3,
        41 => Sys::Socket,
        53 => Sys::Socketpair,
        42 => Sys::Connect,
        43 => Sys::Accept,
        49 => Sys::Bind,
        50 => Sys::Listen,
        169 => Sys::Reboot,
        288 => Sys::Accept4,
        44 => Sys::Sendto,
        45 => Sys::Recvfrom,
        46 => Sys::Sendmsg,
        307 => Sys::Sendmmsg,
        40 => Sys::Sendfile,
        326 => Sys::CopyFileRange,
        73 => Sys::Flock,
        47 => Sys::Recvmsg,
        48 => Sys::Shutdown,
        51 => Sys::Getsockname,
        52 => Sys::Getpeername,
        54 => Sys::Setsockopt,
        55 => Sys::Getsockopt,
        293 => Sys::Pipe2,
        316 => Sys::Renameat2,
        439 => Sys::Faccessat,
        other => Sys::Unknown(other),
    }
}

#[unsafe(no_mangle)]
extern "C" fn iron_syscall(frame: &mut SyscallFrame) {
    let args = [
        frame.rdi, frame.rsi, frame.rdx, frame.r10, frame.r8, frame.r9,
    ];
    let sys = map_number(frame.number);
    if let Sys::Arch(158) = sys {
        // arch_prctl: thread pointer (TLS) through FS.
        const ARCH_SET_FS: u64 = 0x1002;
        const ARCH_GET_FS: u64 = 0x1003;
        let Some(context) = process::current() else {
            frame.number = (-linux::ENOSYS) as u64;
            return;
        };
        frame.number = (match args[0] {
            ARCH_SET_FS if args[1] < mm::USER_END => {
                context.tls = args[1];
                wrmsr(IA32_FS_BASE, args[1]);
                0
            }
            ARCH_GET_FS => {
                let value = context.tls.to_le_bytes();
                if linux::UserSpace::copy_to_user(context, args[1], &value) {
                    0
                } else {
                    -linux::EFAULT
                }
            }
            _ => -linux::EINVAL,
        }) as u64;
        return;
    }
    let tls = process::current().map_or(0, |c| c.tls);
    let mut regs = capture_regs(frame, tls);
    let outcome = process::syscall(sys, args, &mut regs);
    if outcome.exec {
        apply_regs(frame, &regs);
    } else {
        frame.number = outcome.value as u64;
    }
}

/// Called by the exception handler when user code faults.
pub fn kill_current(reason: &str, rip: u64, address: Option<u64>, code: i32) -> ! {
    process::kill_current(reason, rip, address, code)
}

struct X86_64Platform;

impl Platform for X86_64Platform {
    fn abi(&self) -> Abi {
        Abi {
            machine: "x86_64",
            platform: "x86_64",
            word: 8,
            elf_machine: iron_core::elf::EM_X86_64,
            elf_64: true,
            stat: StatLayout::X86_64,
            user_start: mm::USER_START,
            user_end: mm::USER_END,
            stack_top: 0x0000_7fff_ffff_e000,
            stack_size: 8 << 20,
            mmap_top: 0x0000_7f00_0000_0000,
            pie_base: 0x0000_5555_5555_4000,
            hwcap: 0,
        }
    }
    fn initramfs(&self) -> &'static [u8] {
        let physical = (&raw const ARCH_INITRAMFS) as u64;
        // SAFETY: linked at its physical address and reserved until
        // `release_initramfs`; the direct map covers it.
        unsafe { core::slice::from_raw_parts(mm::phys_to_virt(physical), ARCH_INITRAMFS.len()) }
    }
    fn release_initramfs(&self) {
        mm::release_initramfs();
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
    fn switch_address_space(&self, root: u64, tls: u64) {
        wrmsr(IA32_FS_BASE, tls);
        // SAFETY: switching to valid page tables sharing the kernel half.
        unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack)) };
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
    fn reserve_user(
        &self,
        root: u64,
        address: u64,
        length: u64,
        readable: bool,
        writable: bool,
        executable: bool,
    ) -> bool {
        let start = address & !4095;
        let mut page = start;
        let end = address.saturating_add(length);
        while page < end {
            if !mm::reserve_user(root, page, readable, writable, executable) {
                // Every page before this one was reserved by this call.
                for reserved in (start..page).step_by(4096) {
                    mm::unmap_user(root, reserved);
                }
                return false;
            }
            page += 4096;
        }
        true
    }
    fn user_fault(&self, root: u64, address: u64, write: bool, execute: bool) -> bool {
        mm::fault_user(root, address, write, execute)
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
            serial::write_byte(byte);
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
        regs.words[REG_RIP] = entry;
        regs.words[REG_RSP] = stack;
        regs.words[REG_RFLAGS] = 0x202;
        regs
    }
    fn set_syscall_return(&self, regs: &mut UserRegs, value: i64) {
        regs.words[REG_RAX] = value as u64;
    }
    fn set_child_stack(&self, regs: &mut UserRegs, stack: u64) {
        regs.words[REG_RSP] = stack;
    }
    fn stack_pointer(&self, regs: &UserRegs) -> u64 {
        regs.words[REG_RSP]
    }
    fn signal_frame(
        &self,
        regs: &UserRegs,
        _signal: u64,
        restorer: u64,
        info: Option<process::SignalInfo>,
        alt_stack: Option<linux::AltStack>,
    ) -> Option<process::SignalFrame> {
        let top = alt_stack.map_or(regs.words[REG_RSP], |stack| {
            stack.sp.saturating_add(stack.size)
        });
        let Some(info) = info else {
            let base = top.checked_sub(128 + 16)?;
            let stack = (base & !15) + 8;
            return Some(process::SignalFrame {
                stack,
                bytes: restorer.to_le_bytes().to_vec(),
                info: 0,
                context: 0,
                siginfo: false,
            });
        };
        // Layout below the red zone: restorer, ucontext_t (448 bytes) and
        // siginfo_t (128 bytes). RSP stays 16-byte aligned as at a call site.
        let ceiling = top.checked_sub(128)? & !15;
        let info_address = ceiling.checked_sub(128)?;
        let context_address = info_address.checked_sub(448)?;
        let stack = context_address.checked_sub(8)?;
        let length = (info_address + 128 - stack) as usize;
        let mut bytes = alloc::vec![0u8; length];
        bytes[0..8].copy_from_slice(&restorer.to_le_bytes());
        let uc = &mut bytes[8..8 + 448];
        let mut put = |offset: usize, value: u64| {
            uc[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        };
        // uc_flags, uc_link, uc_stack { ss_sp, ss_flags, ss_size }.
        if let Some(alt) = alt_stack {
            put(16, alt.sp);
            put(32, alt.size);
        } else {
            put(24, 2); // SS_DISABLE
        }
        // uc_mcontext.gregs in Linux's sigcontext order.
        let gregs = [
            regs.words[REG_R8],
            regs.words[REG_R9],
            regs.words[REG_R10],
            regs.words[REG_R11],
            regs.words[REG_R12],
            regs.words[REG_R13],
            regs.words[REG_R14],
            regs.words[REG_R15],
            regs.words[REG_RDI],
            regs.words[REG_RSI],
            regs.words[REG_RBP],
            regs.words[REG_RBX],
            regs.words[REG_RDX],
            regs.words[REG_RAX],
            regs.words[REG_RCX],
            regs.words[REG_RSP],
            regs.words[REG_RIP],
            regs.words[REG_RFLAGS],
            0x33, // user CS/SS selector
            0,    // err
            0,    // trapno
            0,    // oldmask
            0,    // cr2
        ];
        for (index, value) in gregs.iter().enumerate() {
            put(40 + index * 8, *value);
        }
        let si = 8 + 448;
        bytes[si..si + 4].copy_from_slice(&info.signal.to_le_bytes());
        bytes[si + 8..si + 12].copy_from_slice(&info.code.to_le_bytes());
        bytes[si + 16..si + 20].copy_from_slice(&(info.pid as i32).to_le_bytes());
        bytes[si + 20..si + 24].copy_from_slice(&info.uid.to_le_bytes());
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
        _restorer: u64,
        frame: &process::SignalFrame,
    ) {
        regs.words[REG_RDI] = signal;
        if frame.siginfo {
            regs.words[REG_RSI] = frame.info;
            regs.words[REG_RDX] = frame.context;
        }
        regs.words[REG_RIP] = handler;
        regs.words[REG_RSP] = frame.stack;
    }
    fn restart_syscall(&self, regs: &mut UserRegs, sys: Sys, _args: [u64; 6]) -> bool {
        let number = match sys {
            Sys::Read => 0,
            Sys::Wait4 => 61,
            _ => return false,
        };
        let Some(pc) = regs.words[REG_RIP].checked_sub(2) else {
            return false;
        };
        regs.words[REG_RIP] = pc;
        regs.words[REG_RAX] = number;
        true
    }
    fn apply_clone_tls(&self, _root: u64, regs: &mut UserRegs, tls_arg: u64) -> Option<u64> {
        if tls_arg >= mm::USER_END {
            return None;
        }
        regs.words[REG_TLS] = tls_arg;
        Some(tls_arg)
    }
    unsafe fn enter_user_regs(&self, regs: &UserRegs, _kernel_stack_top: usize) -> ! {
        // SAFETY: forwarded contract; stack/TSS.RSP0 set by `activate`.
        unsafe { iron_enter_user_regs(regs.words.as_ptr()) }
    }
}

static X86_64: X86_64Platform = X86_64Platform;
