//! x86 32-bit user mode: ring 3 entry, `int 0x80` with the Linux i386
//! syscall numbering, TLS through `set_thread_area` (GDT entry 7, %gs) and
//! address-space switching. Process management and the syscall semantics are
//! shared (`iron_core::process` / `linux`).

use crate::interrupts::{self, Frame};
use crate::{mm, puts};
use core::arch::{asm, global_asm};
use iron_core::linux::{self, StatLayout, Sys, UserSpace};
use iron_core::process::{self, Abi, Platform};

pub static HELLO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/hello"));
pub static CRASH: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/crash"));
pub static LEE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lee"));

global_asm!(
    r#"
    .section .text
    .global iron32_enter_user
iron32_enter_user:              /* [esp+4] = entry, [esp+8] = user stack */
    cli
    mov eax, [esp + 4]
    mov ecx, [esp + 8]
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
    push 0x1f80
    ldmxcsr [esp]
    add esp, 4
    push {user_data}
    push ecx
    push 0x202
    push {user_code}
    push eax
    mov ax, {user_data}
    mov ds, ax
    mov es, ax
    xor eax, eax
    mov fs, ax
    mov gs, ax
    xor ebx, ebx
    xor ecx, ecx
    xor edx, edx
    xor esi, esi
    xor edi, edi
    xor ebp, ebp
    iretd
"#,
    user_data = const interrupts::USER_DATA,
    user_code = const interrupts::USER_CODE,
);

unsafe extern "C" {
    fn iron32_enter_user(entry: u32, stack: u32) -> !;
}

pub fn init() {
    process::init(&X86_32);
    process::register_program("hello", HELLO);
    process::register_program("crash", CRASH);
    process::register_program("lee", LEE);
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
        3 => Sys::Read,
        4 => Sys::Write,
        6 => Sys::Close,
        20 => Sys::Getpid,
        24 | 199 => Sys::Getuid,
        45 => Sys::Brk,
        47 | 200 => Sys::Getgid,
        49 | 201 => Sys::Geteuid,
        50 | 202 => Sys::Getegid,
        54 => Sys::Ioctl,
        91 => Sys::Munmap,
        122 => Sys::Uname,
        125 => Sys::Mprotect,
        146 => Sys::Writev,
        168 => Sys::Poll,
        174 => Sys::RtSigaction,
        175 => Sys::RtSigprocmask,
        186 => Sys::Sigaltstack,
        192 => Sys::Mmap2,
        197 => Sys::Fstat,
        219 => Sys::Madvise,
        224 => Sys::Gettid,
        243 => Sys::Arch(243),
        244 => Sys::Arch(244),
        252 => Sys::ExitGroup,
        258 => Sys::SetTidAddress,
        265 => Sys::ClockGettime,
        300 => Sys::Fstatat,
        305 => Sys::Readlinkat,
        309 => Sys::Ppoll,
        311 => Sys::SetRobustList,
        340 => Sys::Prlimit64,
        355 => Sys::Getrandom,
        386 => Sys::Rseq,
        403 => Sys::ClockGettime64,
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
        55 => Sys::Fcntl,
        60 => Sys::Umask,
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
        180 => Sys::Pread64,
        181 => Sys::Pwrite64,
        183 => Sys::Getcwd,
        193 => Sys::Truncate64,
        194 => Sys::Ftruncate64,
        195 => Sys::Stat,
        196 => Sys::Lstat,
        220 => Sys::Getdents64,
        221 => Sys::Fcntl,
        295 => Sys::Openat,
        296 => Sys::Mkdirat,
        301 => Sys::Unlinkat,
        302 => Sys::Renameat,
        304 => Sys::Symlinkat,
        306 => Sys::Fchmodat,
        307 => Sys::Faccessat,
        320 => Sys::Utimensat,
        330 => Sys::Dup3,
        353 => Sys::Renameat2,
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
pub fn syscall(frame: &mut Frame) {
    let args = [
        frame.ebx as u64,
        frame.ecx as u64,
        frame.edx as u64,
        frame.esi as u64,
        frame.edi as u64,
        frame.ebp as u64,
    ];
    // SAFETY: the frame is saved; syscalls may block or be preempted.
    unsafe { asm!("sti", options(nomem, nostack)) };
    let result = match map_number(frame.eax) {
        Sys::Arch(243) => thread_area(true, args[0]),
        Sys::Arch(244) => thread_area(false, args[0]),
        sys => process::syscall(sys, args),
    };
    // SAFETY: back to the stub with interrupts off, as it was entered.
    unsafe { asm!("cli", options(nomem, nostack)) };
    frame.eax = result as u32;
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
            stack_size: 256 * 1024,
            mmap_top: 0x7000_0000,
            pie_base: 0x5655_5000,
            hwcap: core::arch::x86::__cpuid(1).edx as u64,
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
                crate::put(b'\r');
            }
            crate::put(byte);
        }
    }
    fn uptime_ns(&self) -> u64 {
        interrupts::uptime_ns()
    }
    unsafe fn enter_user(&self, entry: u64, stack: u64, _kernel_stack_top: usize) -> ! {
        // TSS.ESP0 was set by `activate` for this thread.
        // SAFETY: forwarded contract.
        unsafe { iron32_enter_user(entry as u32, stack as u32) }
    }
}

static X86_32: X86_32Platform = X86_32Platform;
