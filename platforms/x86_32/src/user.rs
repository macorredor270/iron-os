//! x86 32-bit user mode: ring 3 entry, `int 0x80` with the Linux i386
//! syscall numbering, TLS through `set_thread_area` (GDT entry 7, %gs) and
//! address-space switching. Process management and the syscall semantics are
//! shared (`iron_core::process` / `linux`).

use crate::interrupts::{self, Frame};
use crate::{mm, puts};
use core::arch::{asm, global_asm};
use iron_core::linux::{self, StatLayout, Sys, UserSpace};
use iron_core::process::{self, Abi, Platform, UserRegs};

#[unsafe(link_section = ".initramfs")]
static ARCH_INITRAMFS: [u8; include_bytes!(concat!(env!("OUT_DIR"), "/initramfs-arch.pack"))
    .len()] = *include_bytes!(concat!(env!("OUT_DIR"), "/initramfs-arch.pack"));

global_asm!(
    r#"
    .section .text
    .global iron32_enter_user_regs
iron32_enter_user_regs:         /* [esp+4] = *const [u64; 15] */
    cli
    mov eax, [esp + 4]
    /* Clean FPU/SSE state: Linux defaults, nothing left from the kernel. */
    fninit
    xorps xmm0, xmm0
    xorps xmm1, xmm1
    xorps xmm2, xmm2
    xorps xmm3, xmm3
    xorps xmm4, xmm4
    xorps xmm5, xmm5
    xorps xmm6, xmm6
    xorps xmm7, xmm7
    cmp byte ptr [iron32_avx], 0
    je 2f
    vzeroall
2:
    push 0x1f80
    ldmxcsr [esp]
    add esp, 4
    push {user_data}
    push dword ptr [eax + 7*8]
    push dword ptr [eax + 9*8]
    push {user_code}
    push dword ptr [eax + 8*8]
    push dword ptr [eax + 10*8]
    push dword ptr [eax + 11*8]
    push dword ptr [eax + 12*8]
    push dword ptr [eax + 13*8]
    mov ebx, [eax + 1*8]
    mov ecx, [eax + 2*8]
    mov edx, [eax + 3*8]
    mov esi, [eax + 4*8]
    mov edi, [eax + 5*8]
    mov ebp, [eax + 6*8]
    mov eax, [eax + 0*8]
    .byte 0x0f, 0xa9             /* pop gs */
    .byte 0x0f, 0xa1             /* pop fs */
    .byte 0x07                   /* pop es */
    .byte 0x1f                   /* pop ds */
    iretd
"#,
    user_data = const interrupts::USER_DATA,
    user_code = const interrupts::USER_CODE,
);

unsafe extern "C" {
    fn iron32_enter_user_regs(regs: *const u64) -> !;
}

const REG_EAX: usize = 0;
const REG_EBX: usize = 1;
const REG_ECX: usize = 2;
const REG_EDX: usize = 3;
const REG_ESI: usize = 4;
const REG_EDI: usize = 5;
const REG_EBP: usize = 6;
const REG_ESP: usize = 7;
const REG_EIP: usize = 8;
const REG_EFLAGS: usize = 9;
const REG_DS: usize = 10;
const REG_ES: usize = 11;
const REG_FS: usize = 12;
const REG_GS: usize = 13;
const REG_TLS: usize = 14;

fn capture_regs(frame: &Frame, tls: u64) -> UserRegs {
    let mut regs = UserRegs::default();
    regs.words[REG_EAX] = frame.eax as u64;
    regs.words[REG_EBX] = frame.ebx as u64;
    regs.words[REG_ECX] = frame.ecx as u64;
    regs.words[REG_EDX] = frame.edx as u64;
    regs.words[REG_ESI] = frame.esi as u64;
    regs.words[REG_EDI] = frame.edi as u64;
    regs.words[REG_EBP] = frame.ebp as u64;
    regs.words[REG_ESP] = frame.user_esp as u64;
    regs.words[REG_EIP] = frame.eip as u64;
    regs.words[REG_EFLAGS] = ((frame.eflags as u64) & 0x0025_0dd5) | 0x202;
    regs.words[REG_DS] = frame.ds as u64;
    regs.words[REG_ES] = frame.es as u64;
    regs.words[REG_FS] = frame.fs as u64;
    regs.words[REG_GS] = frame.gs as u64;
    regs.words[REG_TLS] = tls;
    regs
}

fn apply_regs(frame: &mut Frame, regs: &UserRegs) {
    frame.eax = regs.words[REG_EAX] as u32;
    frame.ebx = regs.words[REG_EBX] as u32;
    frame.ecx = regs.words[REG_ECX] as u32;
    frame.edx = regs.words[REG_EDX] as u32;
    frame.esi = regs.words[REG_ESI] as u32;
    frame.edi = regs.words[REG_EDI] as u32;
    frame.ebp = regs.words[REG_EBP] as u32;
    frame.user_esp = regs.words[REG_ESP] as u32;
    frame.eip = regs.words[REG_EIP] as u32;
    frame.eflags = ((regs.words[REG_EFLAGS] as u32) & 0x0025_0dd5) | 0x202;
    frame.ds = regs.words[REG_DS] as u32;
    frame.es = regs.words[REG_ES] as u32;
    frame.fs = regs.words[REG_FS] as u32;
    frame.gs = regs.words[REG_GS] as u32;
}

pub fn init() {
    process::init(&X86_32);
    puts("[OK] Ring 3 and int 0x80 ready (Linux i386 ABI)\n");
}

/// Scheduler hook: install a thread's address space, TLS and kernel stack.
pub fn activate(kernel_stack_top: usize, space: usize) {
    interrupts::set_kernel_stack(kernel_stack_top as u32 & !0xf);
    let directory = match process::set_current(space) {
        Some(context) => {
            interrupts::set_tls_base(context.tls as u32);
            context.root as u32
        }
        None => mm::page_directory(),
    };
    mm::switch_directory(directory);
}

fn map_number(number: u32) -> Sys {
    match number {
        1 => Sys::Exit,
        2 => Sys::Fork,
        3 => Sys::Read,
        4 => Sys::Write,
        6 => Sys::Close,
        7 => Sys::Waitpid,
        11 => Sys::Execve,
        20 => Sys::Getpid,
        37 => Sys::Kill,
        24 | 199 => Sys::Getuid,
        16 | 23 | 46 | 70 | 71 | 80 | 81 | 95 | 138 | 139 | 164 | 165 | 170 | 171 | 182 => {
            Sys::Id16(number as u16)
        }
        213 => Sys::Setuid,
        214 => Sys::Setgid,
        203 => Sys::Setreuid,
        204 => Sys::Setregid,
        205 => Sys::Getgroups,
        206 => Sys::Setgroups,
        208 => Sys::Setresuid,
        209 => Sys::Getresuid,
        210 => Sys::Setresgid,
        211 => Sys::Getresgid,
        215 => Sys::Setfsuid,
        216 => Sys::Setfsgid,
        212 => Sys::Chown,
        207 => Sys::Fchown,
        198 => Sys::Lchown,
        298 => Sys::Fchownat,
        45 => Sys::Brk,
        47 | 200 => Sys::Getgid,
        49 | 201 => Sys::Geteuid,
        50 | 202 => Sys::Getegid,
        54 => Sys::Ioctl,
        57 => Sys::Setpgid,
        64 => Sys::Getppid,
        65 => Sys::Getpgrp,
        78 => Sys::Gettimeofday,
        13 => Sys::Time,
        66 => Sys::Setsid,
        91 => Sys::Munmap,
        77 => Sys::Getrusage,
        114 => Sys::Wait4,
        284 => Sys::Waitid,
        120 => Sys::Clone,
        158 => Sys::SchedYield,
        122 => Sys::Uname,
        116 => Sys::Sysinfo,
        125 => Sys::Mprotect,
        132 => Sys::Getpgid,
        146 => Sys::Writev,
        147 => Sys::Getsid,
        168 => Sys::Poll,
        142 => Sys::Select,
        308 => Sys::Pselect6,
        413 => Sys::Pselect6Time64,
        191 => Sys::Ugetrlimit,
        // Handlers installed without SA_SIGINFO return through the old number;
        // the kernel keeps the frame, so both are the same call.
        119 => Sys::RtSigreturn,
        173 => Sys::RtSigreturn,
        174 => Sys::RtSigaction,
        175 => Sys::RtSigprocmask,
        179 => Sys::RtSigsuspend,
        186 => Sys::Sigaltstack,
        190 => Sys::Vfork,
        192 => Sys::Mmap2,
        197 => Sys::Fstat,
        219 => Sys::Madvise,
        224 => Sys::Gettid,
        238 => Sys::Tkill,
        240 => Sys::Futex,
        255 => Sys::EpollCtl,
        256 => Sys::EpollWait,
        319 => Sys::EpollPwait,
        328 => Sys::Eventfd2,
        291 => Sys::InotifyInit,
        332 => Sys::InotifyInit1,
        292 => Sys::InotifyAddWatch,
        293 => Sys::InotifyRmWatch,
        329 => Sys::EpollCreate1,
        243 => Sys::Arch(243),
        244 => Sys::Arch(244),
        252 => Sys::ExitGroup,
        258 => Sys::SetTidAddress,
        265 => Sys::ClockGettime,
        266 => Sys::ClockGetres,
        270 => Sys::Tgkill,
        300 => Sys::Fstatat,
        383 => Sys::Statx,
        305 => Sys::Readlinkat,
        309 => Sys::Ppoll,
        311 => Sys::SetRobustList,
        340 => Sys::Prlimit64,
        355 => Sys::Getrandom,
        386 => Sys::Rseq,
        403 => Sys::ClockGettime64,
        406 => Sys::ClockGetres64,
        162 => Sys::Nanosleep,
        407 => Sys::ClockNanosleep64,
        322 => Sys::TimerfdCreate,
        325 => Sys::TimerfdSettime,
        326 => Sys::TimerfdGettime,
        410 => Sys::TimerfdGettime64,
        411 => Sys::TimerfdSettime64,
        5 => Sys::Open,
        8 => Sys::Creat,
        10 => Sys::Unlink,
        12 => Sys::Chdir,
        15 => Sys::Chmod,
        19 => Sys::Lseek,
        33 => Sys::Access,
        38 => Sys::Rename,
        39 => Sys::Mkdir,
        40 => Sys::Rmdir,
        41 => Sys::Dup,
        42 => Sys::Pipe,
        55 => Sys::Fcntl,
        60 => Sys::Umask,
        96 => Sys::Getpriority,
        97 => Sys::Setpriority,
        63 => Sys::Dup2,
        83 => Sys::Symlink,
        85 => Sys::Readlink,
        92 => Sys::Truncate,
        93 => Sys::Ftruncate,
        94 => Sys::Fchmod,
        118 => Sys::Fsync,
        133 => Sys::Fchdir,
        140 => Sys::Llseek,
        145 => Sys::Readv,
        148 => Sys::Fsync,
        36 => Sys::Fsync,  // sync
        344 => Sys::Fsync, // syncfs
        21 => Sys::Mount,
        22 | 52 => Sys::Umount2,
        99 => Sys::Statfs,
        100 => Sys::Fstatfs,
        90 => Sys::Mmap,
        172 => Sys::Prctl,
        184 => Sys::Capget,
        241 => Sys::SchedSetaffinity,
        242 => Sys::SchedGetaffinity,
        155 => Sys::SchedGetparam,
        157 => Sys::SchedGetscheduler,
        267 => Sys::ClockNanosleep,
        268 => Sys::Statfs64,
        269 => Sys::Fstatfs64,
        180 => Sys::Pread64,
        181 => Sys::Pwrite64,
        333 => Sys::Preadv,
        334 => Sys::Pwritev,
        183 => Sys::Getcwd,
        193 => Sys::Truncate64,
        194 => Sys::Ftruncate64,
        195 => Sys::Stat,
        196 => Sys::Lstat,
        220 => Sys::Getdents64,
        221 => Sys::Fcntl,
        295 => Sys::Openat,
        296 => Sys::Mkdirat,
        9 => Sys::Link,
        303 => Sys::Linkat,
        301 => Sys::Unlinkat,
        302 => Sys::Renameat,
        88 => Sys::Reboot,
        304 => Sys::Symlinkat,
        306 => Sys::Fchmodat,
        307 => Sys::Faccessat,
        320 => Sys::Utimensat,
        412 => Sys::UtimensatTime64,
        330 => Sys::Dup3,
        359 => Sys::Socket,
        360 => Sys::Socketpair,
        361 => Sys::Bind,
        362 => Sys::Connect,
        363 => Sys::Listen,
        364 => Sys::Accept4,
        365 => Sys::Getsockopt,
        366 => Sys::Setsockopt,
        367 => Sys::Getsockname,
        368 => Sys::Getpeername,
        369 => Sys::Sendto,
        370 => Sys::Sendmsg,
        345 => Sys::Sendmmsg,
        239 => Sys::Sendfile,
        377 => Sys::CopyFileRange,
        143 => Sys::Flock,
        371 => Sys::Recvfrom,
        372 => Sys::Recvmsg,
        373 => Sys::Shutdown,
        331 => Sys::Pipe2,
        353 => Sys::Renameat2,
        414 => Sys::PpollTime64,
        439 => Sys::Faccessat,
        other => Sys::Unknown(other as u64),
    }
}

/// `struct user_desc` for set_thread_area/get_thread_area.
const USER_DESC_SIZE: usize = 16;

fn thread_area(set: bool, address: u64) -> i64 {
    let Some(context) = process::current() else {
        return -linux::ENOSYS;
    };
    let mut desc = [0u8; USER_DESC_SIZE];
    if !context.copy_from_user(address, &mut desc) {
        return -linux::EFAULT;
    }
    let entry = u32::from_le_bytes(desc[0..4].try_into().unwrap());
    if set {
        if entry != u32::MAX && entry != interrupts::TLS_ENTRY {
            return -linux::EINVAL;
        }
        let base = u32::from_le_bytes(desc[4..8].try_into().unwrap());
        context.tls = base as u64;
        interrupts::set_tls_base(base);
        desc[0..4].copy_from_slice(&interrupts::TLS_ENTRY.to_le_bytes());
    } else {
        if entry != interrupts::TLS_ENTRY {
            return -linux::EINVAL;
        }
        desc[4..8].copy_from_slice(&(context.tls as u32).to_le_bytes());
        desc[8..12].copy_from_slice(&0xf_ffffu32.to_le_bytes());
        // seg_32bit | limit_in_pages | useable
        desc[12..16].copy_from_slice(&0x51u32.to_le_bytes());
    }
    if context.copy_to_user(address, &desc) {
        0
    } else {
        -linux::EFAULT
    }
}

/// `int 0x80` from ring 3: EAX = number, EBX, ECX, EDX, ESI, EDI, EBP.
/// i386 `socketcall`: one number for every socket call, with the arguments in
/// user memory.
fn socketcall(call: u64, address: u64) -> Result<(Sys, [u64; 6]), i64> {
    let (sys, count) = match call {
        1 => (Sys::Socket, 3),
        2 => (Sys::Bind, 3),
        3 => (Sys::Connect, 3),
        4 => (Sys::Listen, 2),
        5 => (Sys::Accept4, 3), // accept: flags stay 0
        6 => (Sys::Getsockname, 3),
        7 => (Sys::Getpeername, 3),
        8 => (Sys::Socketpair, 4),
        9 => (Sys::Sendto, 4), // send: no address
        10 => (Sys::Recvfrom, 4),
        11 => (Sys::Sendto, 6),
        12 => (Sys::Recvfrom, 6),
        13 => (Sys::Shutdown, 2),
        14 => (Sys::Setsockopt, 5),
        15 => (Sys::Getsockopt, 5),
        16 => (Sys::Sendmsg, 3),
        17 => (Sys::Recvmsg, 3),
        18 => (Sys::Accept4, 4),
        _ => return Err(linux::EINVAL),
    };
    let mut raw = [0u8; 24];
    let read = process::current()
        .is_some_and(|context| context.copy_from_user(address, &mut raw[..count * 4]));
    if !read {
        return Err(linux::EFAULT);
    }
    let mut args = [0u64; 6];
    for (arg, word) in args.iter_mut().zip(raw.as_chunks::<4>().0) {
        *arg = u32::from_le_bytes(*word) as u64;
    }
    Ok((sys, args))
}

pub fn syscall(frame: &mut Frame) {
    let mut sys = map_number(frame.eax);
    // i386 clone(flags, stack, ptid, tls, ctid) -> canonical [flags, stack, ptid, ctid, tls].
    let mut args = if sys == Sys::Clone {
        [
            frame.ebx as u64,
            frame.ecx as u64,
            frame.edx as u64,
            frame.edi as u64,
            frame.esi as u64,
            frame.ebp as u64,
        ]
    } else {
        [
            frame.ebx as u64,
            frame.ecx as u64,
            frame.edx as u64,
            frame.esi as u64,
            frame.edi as u64,
            frame.ebp as u64,
        ]
    };
    let tls = process::current().map_or(0, |c| c.tls);
    let mut regs = capture_regs(frame, tls);
    // SAFETY: the frame is saved; syscalls may block or be preempted.
    unsafe { asm!("sti", options(nomem, nostack)) };
    if frame.eax == 102 {
        match socketcall(args[0], args[1]) {
            Ok(call) => (sys, args) = call,
            Err(error) => {
                frame.eax = -error as u32;
                sys = Sys::Arch(102);
            }
        }
    }
    match sys {
        Sys::Arch(102) => {}
        Sys::Arch(243) => frame.eax = thread_area(true, args[0]) as u32,
        Sys::Arch(244) => frame.eax = thread_area(false, args[0]) as u32,
        sys => {
            let outcome = process::syscall(sys, args, &mut regs);
            if outcome.exec {
                apply_regs(frame, &regs);
            } else {
                frame.eax = outcome.value as u32;
            }
        }
    }
    // SAFETY: back to the stub with interrupts off, as it was entered.
    unsafe { asm!("cli", options(nomem, nostack)) };
}

struct X86_32Platform;

impl Platform for X86_32Platform {
    fn abi(&self) -> Abi {
        Abi {
            machine: "i686",
            platform: "i686",
            word: 4,
            elf_machine: iron_core::elf::EM_386,
            elf_64: false,
            stat: StatLayout::I386Stat64,
            user_start: mm::USER_START,
            user_end: mm::USER_END,
            stack_top: mm::USER_END - 0x2000,
            // shortcut: reserved eagerly and copied by fork, raise it with demand-zero pages.
            stack_size: 1 << 20,
            mmap_top: 0x7000_0000,
            pie_base: 0x5655_5000,
            hwcap: core::arch::x86::__cpuid(1).edx as u64,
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
        interrupts::set_tls_base(tls as u32);
        mm::switch_directory(root as u32);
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
    fn user_mapped(&self, root: u64, address: u64) -> bool {
        mm::user_mapped(root, address)
    }
    fn user_translate(&self, root: u64, address: u64, write: bool) -> Option<u64> {
        mm::user_translate(root, address, write)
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
            crate::put(byte);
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
        regs.words[REG_EIP] = entry;
        regs.words[REG_ESP] = stack;
        regs.words[REG_EFLAGS] = 0x202;
        regs.words[REG_DS] = interrupts::USER_DATA as u64;
        regs.words[REG_ES] = interrupts::USER_DATA as u64;
        regs
    }
    fn set_syscall_return(&self, regs: &mut UserRegs, value: i64) {
        regs.words[REG_EAX] = value as i32 as u32 as u64;
    }
    fn set_child_stack(&self, regs: &mut UserRegs, stack: u64) {
        regs.words[REG_ESP] = stack as u32 as u64;
    }
    fn stack_pointer(&self, regs: &UserRegs) -> u64 {
        regs.words[REG_ESP] as u32 as u64
    }
    fn signal_frame(
        &self,
        regs: &UserRegs,
        signal: u64,
        restorer: u64,
        info: Option<process::SignalInfo>,
        alt_stack: Option<linux::AltStack>,
    ) -> Option<process::SignalFrame> {
        let top = alt_stack.map_or(regs.words[REG_ESP] as u32 as u64, |stack| {
            stack.sp.saturating_add(stack.size)
        });
        let Some(info) = info else {
            let base = top.checked_sub(24)?;
            let stack = (base & !15) + 12;
            let mut frame = (restorer as u32).to_le_bytes().to_vec();
            frame.extend_from_slice(&(signal as u32).to_le_bytes());
            return Some(process::SignalFrame {
                stack,
                bytes: frame,
                info: 0,
                context: 0,
                siginfo: false,
            });
        };
        // Handler ESP points at the restorer; the three SA_SIGINFO arguments
        // follow it, and ucontext_t/siginfo_t live above them.
        let args = top.checked_sub(320)? & !15;
        let stack = args.checked_sub(4)?;
        let context_address = args.checked_add(16)?;
        let info_address = context_address.checked_add(128)?;
        let length = (info_address + 128 - stack) as usize;
        let mut bytes = alloc::vec![0u8; length];
        let mut put = |offset: usize, value: u64| {
            bytes[offset..offset + 4].copy_from_slice(&(value as u32).to_le_bytes());
        };
        put(0, restorer);
        put(4, signal);
        put(8, info_address);
        put(12, context_address);
        // ucontext_t at context_address - stack.
        let uc = (context_address - stack) as usize;
        if let Some(alt) = alt_stack {
            put(uc + 8, alt.sp);
            put(uc + 16, alt.size);
        } else {
            put(uc + 12, 2); // SS_DISABLE
        }
        let gregs = [
            regs.words[REG_GS],
            regs.words[REG_FS],
            regs.words[REG_ES],
            regs.words[REG_DS],
            regs.words[REG_EDI],
            regs.words[REG_ESI],
            regs.words[REG_EBP],
            regs.words[REG_ESP],
            regs.words[REG_EBX],
            regs.words[REG_EDX],
            regs.words[REG_ECX],
            regs.words[REG_EAX],
            0, // trapno
            0, // err
            regs.words[REG_EIP],
            0x1b, // user CS
            regs.words[REG_EFLAGS],
            regs.words[REG_ESP],
            0x23, // user SS
            0,    // fpstate
            0,    // oldmask
            0,    // cr2
        ];
        for (index, value) in gregs.iter().enumerate() {
            put(uc + 20 + index * 4, *value);
        }
        let si = (info_address - stack) as usize;
        put(si, info.signal as u64);
        put(si + 8, info.code as u32 as u64);
        put(si + 12, info.pid as u64);
        put(si + 16, info.uid as u64);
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
        _signal: u64,
        handler: u64,
        _restorer: u64,
        frame: &process::SignalFrame,
    ) {
        regs.words[REG_EIP] = handler as u32 as u64;
        regs.words[REG_ESP] = frame.stack as u32 as u64;
    }
    fn restart_syscall(&self, regs: &mut UserRegs, sys: Sys, _args: [u64; 6]) -> bool {
        let number = match sys {
            Sys::Read => 3,
            Sys::Wait4 => 114,
            Sys::Waitpid => 7,
            _ => return false,
        };
        let Some(pc) = regs.words[REG_EIP].checked_sub(2) else {
            return false;
        };
        regs.words[REG_EIP] = pc;
        regs.words[REG_EAX] = number;
        true
    }
    fn apply_clone_tls(&self, root: u64, regs: &mut UserRegs, tls_arg: u64) -> Option<u64> {
        let mut desc = [0u8; USER_DESC_SIZE];
        for (i, slot) in desc.iter_mut().enumerate() {
            let phys = mm::user_translate(root, tls_arg.checked_add(i as u64)?, false)?;
            // SAFETY: valid mapped user frame reached through direct map.
            *slot = unsafe { *mm::phys_to_virt(phys) };
        }
        let entry = u32::from_le_bytes(desc[0..4].try_into().unwrap());
        if entry != u32::MAX && entry != interrupts::TLS_ENTRY {
            return None;
        }
        let base = u32::from_le_bytes(desc[4..8].try_into().unwrap()) as u64;
        regs.words[REG_GS] = ((interrupts::TLS_ENTRY << 3) | 3) as u64;
        regs.words[REG_TLS] = base;
        Some(base)
    }
    unsafe fn enter_user_regs(&self, regs: &UserRegs, _kernel_stack_top: usize) -> ! {
        // TSS.ESP0 was set by `activate` for this thread.
        // SAFETY: forwarded contract.
        unsafe { iron32_enter_user_regs(regs.words.as_ptr()) }
    }
}

static X86_32: X86_32Platform = X86_32Platform;
