//! AArch64 user mode: entering EL0, address-space switching and the Linux
//! AArch64 (asm-generic) syscall numbering. Process management and the
//! syscall semantics are shared (`iron_core::process` / `linux`).

use crate::interrupts::{self, Frame};
use crate::mm;
use core::arch::global_asm;
use iron_core::linux::{StatLayout, Sys};
use iron_core::process::{self, Abi, Platform};

pub static HELLO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/hello"));
pub static CRASH: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/crash"));
pub static LEE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lee"));

global_asm!(
    r#"
    .section .text
    .global iron_enter_user
iron_enter_user:              // x0 = entry, x1 = user stack, x2 = kernel stack top
    msr daifset, #0xf
    mov sp, x2                  // exceptions from EL0 start here
    msr sp_el0, x1
    msr elr_el1, x0
    msr spsr_el1, xzr           // EL0t, all interrupts unmasked
    msr tpidr_el0, xzr
    mov x0, #0
    mov x1, #0
    mov x2, #0
    mov x3, #0
    mov x4, #0
    mov x5, #0
    mov x6, #0
    mov x7, #0
    mov x8, #0
    mov x9, #0
    mov x10, #0
    mov x11, #0
    mov x12, #0
    mov x13, #0
    mov x14, #0
    mov x15, #0
    mov x16, #0
    mov x17, #0
    mov x18, #0
    mov x19, #0
    mov x20, #0
    mov x21, #0
    mov x22, #0
    mov x23, #0
    mov x24, #0
    mov x25, #0
    mov x26, #0
    mov x27, #0
    mov x28, #0
    mov x29, #0
    mov x30, #0
    eret
"#
);

unsafe extern "C" {
    fn iron_enter_user(entry: u64, stack: u64, kernel_stack_top: u64) -> !;
}

pub fn init() {
    mm::kernel_ttbr0();
    process::init(&AARCH64);
    process::register_program("hello", HELLO);
    process::register_program("crash", CRASH);
    process::register_program("lee", LEE);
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
        73 => Sys::Ppoll,
        78 => Sys::Readlinkat,
        79 => Sys::Fstatat,
        80 => Sys::Fstat,
        93 => Sys::Exit,
        94 => Sys::ExitGroup,
        96 => Sys::SetTidAddress,
        99 => Sys::SetRobustList,
        113 => Sys::ClockGettime,
        132 => Sys::Sigaltstack,
        134 => Sys::RtSigaction,
        135 => Sys::RtSigprocmask,
        160 => Sys::Uname,
        172 => Sys::Getpid,
        174 => Sys::Getuid,
        175 => Sys::Geteuid,
        176 => Sys::Getgid,
        177 => Sys::Getegid,
        178 => Sys::Gettid,
        214 => Sys::Brk,
        215 => Sys::Munmap,
        222 => Sys::Mmap,
        226 => Sys::Mprotect,
        233 => Sys::Madvise,
        261 => Sys::Prlimit64,
        278 => Sys::Getrandom,
        293 => Sys::Rseq,
        17 => Sys::Getcwd,
        23 => Sys::Dup,
        24 => Sys::Dup3,
        25 => Sys::Fcntl,
        34 => Sys::Mkdirat,
        35 => Sys::Unlinkat,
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
        61 => Sys::Getdents64,
        62 => Sys::Lseek,
        65 => Sys::Readv,
        67 => Sys::Pread64,
        68 => Sys::Pwrite64,
        82 => Sys::Fsync,
        83 => Sys::Fsync,
        88 => Sys::Utimensat,
        166 => Sys::Umask,
        276 => Sys::Renameat2,
        439 => Sys::Faccessat,
        other => Sys::Unknown(other),
    }
}

/// SVC from EL0: number in x8, arguments in x0-x5, result in x0.
pub fn syscall(frame: &mut Frame) {
    let args = [
        frame.x[0], frame.x[1], frame.x[2], frame.x[3], frame.x[4], frame.x[5],
    ];
    // Let other threads (and the timer) run while the call executes.
    // SAFETY: the frame is saved; IRQs may nest from here on.
    unsafe { core::arch::asm!("msr daifclr, #2", options(nomem, nostack)) };
    let result = process::syscall(map_number(frame.x[8]), args);
    // SAFETY: mask IRQs again before the exception return path.
    unsafe { core::arch::asm!("msr daifset, #2", options(nomem, nostack)) };
    frame.x[0] = result as u64;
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
            stack_size: 256 * 1024,
            mmap_top: 0x70_0000_0000,
            pie_base: 0x55_5555_0000,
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
        crate::write_bytes(bytes);
    }
    fn uptime_ns(&self) -> u64 {
        interrupts::uptime_ns()
    }
    unsafe fn enter_user(&self, entry: u64, stack: u64, kernel_stack_top: usize) -> ! {
        // SAFETY: forwarded contract.
        unsafe { iron_enter_user(entry, stack, kernel_stack_top as u64 & !0xf) }
    }
}

static AARCH64: Aarch64Platform = Aarch64Platform;
