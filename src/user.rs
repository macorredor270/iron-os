//! x86-64 user mode: SYSCALL entry, ring 3 entry, address-space switching
//! and the Linux x86-64 syscall numbering. Process management and the
//! syscall semantics are shared (`iron_core::process` / `linux`).
//!
//! One CPU: the syscall entry uses plain statics for the kernel stack and
//! the scratch user RSP (per-CPU data with SWAPGS arrives with SMP).

use crate::{interrupts, mm, serial};
use core::arch::{asm, global_asm};
use iron_core::linux::{self, StatLayout, Sys};
use iron_core::process::{self, Abi, Platform};

pub static HELLO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/hello"));
pub static CRASH: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/crash"));
pub static LEE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lee"));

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
    mov rdi, rsp
    sti
    call iron_syscall
    cli
    pop r9
    pop r8
    pop r10
    pop rdx
    pop rsi
    pop rdi
    add rsp, 8
    pop rcx
    pop r11
    pop rsp
    sysretq

    .global iron_enter_user
iron_enter_user:              // rdi = entry, rsi = user stack
    cli
    push {user_data}
    push rsi
    push 0x202
    push {user_code}
    push rdi
    xor eax, eax
    xor ebx, ebx
    xor ecx, ecx
    xor edx, edx
    xor esi, esi
    xor edi, edi
    xor ebp, ebp
    xor r8d, r8d
    xor r9d, r9d
    xor r10d, r10d
    xor r11d, r11d
    xor r12d, r12d
    xor r13d, r13d
    xor r14d, r14d
    xor r15d, r15d
    iretq
"#,
    user_data = const interrupts::USER_DATA as u64,
    user_code = const interrupts::USER_CODE as u64,
);

unsafe extern "C" {
    fn iron_syscall_entry();
    fn iron_enter_user(entry: u64, stack: u64) -> !;
}

#[repr(C)]
struct SyscallFrame {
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
    // Kernel CS = 0x08 (SS 0x10); SYSRET user SS = 0x10+8, CS = 0x10+16.
    wrmsr(
        IA32_STAR,
        (0x10u64 << 48) | ((interrupts::KERNEL_CODE as u64) << 32),
    );
    wrmsr(IA32_LSTAR, iron_syscall_entry as *const () as u64);
    // Clear IF, TF, DF, AC, NT and IOPL on entry.
    wrmsr(IA32_FMASK, 0x4_7700);
    process::init(&X86_64);
    process::register_program("hello", HELLO);
    process::register_program("crash", CRASH);
    process::register_program("lee", LEE);
    serial::write_str("[OK] SYSCALL/SYSRET enabled (Linux x86-64 ABI)\n");
}

/// Scheduler hook: install a thread's address space and kernel stack.
pub fn activate(kernel_stack_top: usize, space: usize) {
    let top = kernel_stack_top as u64 & !0xf;
    // SAFETY: single CPU, interrupts are off in the scheduler.
    unsafe { *(&raw mut iron_kernel_rsp) = top };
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
        9 => Sys::Mmap,
        10 => Sys::Mprotect,
        11 => Sys::Munmap,
        12 => Sys::Brk,
        13 => Sys::RtSigaction,
        14 => Sys::RtSigprocmask,
        16 => Sys::Ioctl,
        20 => Sys::Writev,
        28 => Sys::Madvise,
        39 => Sys::Getpid,
        60 => Sys::Exit,
        63 => Sys::Uname,
        102 => Sys::Getuid,
        104 => Sys::Getgid,
        107 => Sys::Geteuid,
        108 => Sys::Getegid,
        131 => Sys::Sigaltstack,
        158 => Sys::Arch(158),
        186 => Sys::Gettid,
        218 => Sys::SetTidAddress,
        228 => Sys::ClockGettime,
        231 => Sys::ExitGroup,
        262 => Sys::Fstatat,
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
        19 => Sys::Readv,
        21 => Sys::Access,
        32 => Sys::Dup,
        33 => Sys::Dup2,
        72 => Sys::Fcntl,
        74 => Sys::Fsync,
        75 => Sys::Fsync,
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
        217 => Sys::Getdents64,
        257 => Sys::Openat,
        258 => Sys::Mkdirat,
        263 => Sys::Unlinkat,
        264 => Sys::Renameat,
        266 => Sys::Symlinkat,
        268 => Sys::Fchmodat,
        269 => Sys::Faccessat,
        280 => Sys::Utimensat,
        292 => Sys::Dup3,
        316 => Sys::Renameat2,
        439 => Sys::Faccessat,
        other => Sys::Unknown(other),
    }
}

#[unsafe(no_mangle)]
extern "C" fn iron_syscall(frame: &mut SyscallFrame) -> i64 {
    let args = [
        frame.rdi, frame.rsi, frame.rdx, frame.r10, frame.r8, frame.r9,
    ];
    let sys = map_number(frame.number);
    if let Sys::Arch(158) = sys {
        // arch_prctl: thread pointer (TLS) through FS.
        const ARCH_SET_FS: u64 = 0x1002;
        const ARCH_GET_FS: u64 = 0x1003;
        let Some(context) = process::current() else {
            return -linux::ENOSYS;
        };
        return match args[0] {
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
        };
    }
    process::syscall(sys, args)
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
            stack_size: 256 * 1024,
            mmap_top: 0x0000_7f00_0000_0000,
            pie_base: 0x0000_5555_5555_4000,
            hwcap: 0,
        }
    }
    fn create_address_space(&self) -> Option<u64> {
        mm::create_address_space()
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
    fn unmap_user(&self, root: u64, address: u64) {
        mm::unmap_user(root, address)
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
        for &byte in bytes {
            if byte == b'\n' {
                serial::write_byte(b'\r');
            }
            serial::write_byte(byte);
        }
    }
    fn uptime_ns(&self) -> u64 {
        interrupts::uptime_ns()
    }
    unsafe fn enter_user(&self, entry: u64, stack: u64, _kernel_stack_top: usize) -> ! {
        // The kernel stack for traps is already in the TSS and the syscall
        // entry (set by `activate`).
        // SAFETY: forwarded contract.
        unsafe { iron_enter_user(entry, stack) }
    }
}

static X86_64: X86_64Platform = X86_64Platform;
