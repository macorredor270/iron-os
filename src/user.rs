//! x86-64 user mode: processes, the SYSCALL entry and the Linux x86-64
//! system-call numbering. The semantics of each call live in the shared
//! `iron64_kernel_core::linux` module.
//!
//! One CPU: the syscall entry uses plain statics for the kernel stack and
//! the scratch user RSP (per-CPU data with SWAPGS arrives with SMP).

extern crate alloc;

use crate::{interrupts, mm, serial};
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use iron64_kernel_core::elf;
use iron64_kernel_core::exec;
use iron64_kernel_core::linux::{self, Outcome, Process, Sys, UserSpace};
use iron64_kernel_core::sched::{self, ThreadId};
use iron64_kernel_core::sync::SpinLock;

const PAGE: u64 = 4096;
const STACK_TOP: u64 = 0x0000_7fff_ffff_e000;
const STACK_SIZE: u64 = 256 * 1024;
const MMAP_TOP: u64 = 0x0000_7f00_0000_0000;
const PIE_BASE: u64 = 0x0000_5555_5555_4000;

pub static HELLO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/hello"));
pub static CRASH: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/crash"));

#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
static mut iron64_kernel_rsp: u64 = 0;
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
static mut iron64_user_rsp: u64 = 0;

/// Per-process state, owned by the process' kernel thread.
pub struct Context {
    root: u64,
    fs_base: u64,
    name: &'static str,
    process: Process,
    random: u64,
}

static CURRENT: AtomicPtr<Context> = AtomicPtr::new(core::ptr::null_mut());
static EXIT_CODES: SpinLock<BTreeMap<ThreadId, i32>> = SpinLock::new(BTreeMap::new());
static NEXT_PID: AtomicU64 = AtomicU64::new(1);
/// Programs handed over by the boot loader (Multiboot2 modules).
static MODULES: SpinLock<alloc::vec::Vec<(&'static str, &'static [u8])>> =
    SpinLock::new(alloc::vec::Vec::new());

/// Registers a boot module as a runnable program.
pub fn register_module(name: &'static str, image: &'static [u8]) {
    MODULES.lock().push((name, image));
}

/// Looks up a program: built-in test programs first, then boot modules.
pub fn find_program(name: &str) -> Option<(&'static str, &'static [u8])> {
    match name {
        "hello" => Some(("hello", HELLO)),
        "crash" => Some(("crash", CRASH)),
        _ => MODULES
            .lock()
            .iter()
            .find(|(module, _)| *module == name)
            .copied(),
    }
}

/// Calls `visit` with the name of every runnable program.
pub fn for_each_program(mut visit: impl FnMut(&str)) {
    visit("hello");
    visit("crash");
    let names: alloc::vec::Vec<&'static str> =
        MODULES.lock().iter().map(|(name, _)| *name).collect();
    for name in names {
        visit(name);
    }
}

// SYSCALL: RCX = user RIP, R11 = user RFLAGS, IF cleared by FMASK.
global_asm!(
    r#"
    .section .text
    .global iron64_syscall_entry
iron64_syscall_entry:
    mov [rip + iron64_user_rsp], rsp
    mov rsp, [rip + iron64_kernel_rsp]
    push qword ptr [rip + iron64_user_rsp]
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
    call iron64_syscall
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

    .global iron64_enter_user
iron64_enter_user:              // rdi = entry, rsi = user stack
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
    fn iron64_syscall_entry();
    fn iron64_enter_user(entry: u64, stack: u64) -> !;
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
    wrmsr(IA32_LSTAR, iron64_syscall_entry as *const () as u64);
    // Clear IF, TF, DF, AC, NT and IOPL on entry.
    wrmsr(IA32_FMASK, 0x4_7700);
    serial::write_str("[OK] SYSCALL/SYSRET enabled (Linux x86-64 ABI)\n");
}

/// Scheduler hook: install a thread's address space and kernel stack.
pub fn activate(kernel_stack_top: usize, space: usize) {
    let top = kernel_stack_top as u64 & !0xf;
    // SAFETY: single CPU, interrupts are off in the scheduler.
    unsafe { *(&raw mut iron64_kernel_rsp) = top };
    interrupts::set_kernel_stack(top);
    let context = space as *mut Context;
    CURRENT.store(context, Ordering::Release);
    let root = if context.is_null() {
        mm::kernel_root()
    } else {
        // SAFETY: the context lives as long as its thread.
        let context = unsafe { &*context };
        wrmsr(IA32_FS_BASE, context.fs_base);
        context.root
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

impl Context {
    fn map_zeroed(&mut self, address: u64, length: u64, writable: bool, executable: bool) -> bool {
        let mut page = address & !(PAGE - 1);
        let end = address + length;
        while page < end {
            if mm::user_translate(self.root, page, false).is_none() {
                let Some(frame) = mm::allocate_frame() else {
                    return false;
                };
                // SAFETY: fresh frame reached through the HHDM.
                unsafe { core::ptr::write_bytes(mm::phys_to_virt(frame), 0, PAGE as usize) };
                if !mm::map_user(self.root, page, frame, writable, executable) {
                    mm::free_frame(frame);
                    return false;
                }
            }
            page += PAGE;
        }
        true
    }

    /// Copies into user pages regardless of their write permission (loader).
    fn fill(&mut self, address: u64, data: &[u8]) -> bool {
        let mut done = 0usize;
        while done < data.len() {
            let at = address + done as u64;
            let Some(physical) = mm::user_translate(self.root, at, false) else {
                return false;
            };
            let chunk = ((PAGE - (at & (PAGE - 1))) as usize).min(data.len() - done);
            // SAFETY: mapped user frame reached through the HHDM.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data[done..].as_ptr(),
                    mm::phys_to_virt(physical),
                    chunk,
                )
            };
            done += chunk;
        }
        true
    }
}

impl UserSpace for Context {
    fn copy_from_user(&mut self, address: u64, buffer: &mut [u8]) -> bool {
        let mut done = 0usize;
        while done < buffer.len() {
            let Some(at) = address.checked_add(done as u64) else {
                return false;
            };
            let Some(physical) = mm::user_translate(self.root, at, false) else {
                return false;
            };
            let chunk = ((PAGE - (at & (PAGE - 1))) as usize).min(buffer.len() - done);
            // SAFETY: validated user frame reached through the HHDM.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    mm::phys_to_virt(physical),
                    buffer[done..].as_mut_ptr(),
                    chunk,
                )
            };
            done += chunk;
        }
        true
    }

    fn copy_to_user(&mut self, address: u64, data: &[u8]) -> bool {
        let mut done = 0usize;
        while done < data.len() {
            let Some(at) = address.checked_add(done as u64) else {
                return false;
            };
            let Some(physical) = mm::user_translate(self.root, at, true) else {
                return false;
            };
            let chunk = ((PAGE - (at & (PAGE - 1))) as usize).min(data.len() - done);
            // SAFETY: validated, writable user frame reached through the HHDM.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data[done..].as_ptr(),
                    mm::phys_to_virt(physical),
                    chunk,
                )
            };
            done += chunk;
        }
        true
    }

    fn map_anonymous(
        &mut self,
        address: u64,
        length: u64,
        writable: bool,
        executable: bool,
    ) -> bool {
        self.map_zeroed(address, length, writable, executable)
    }

    fn unmap(&mut self, address: u64, length: u64) {
        let mut page = address & !(PAGE - 1);
        while page < address + length {
            mm::unmap_user(self.root, page);
            page += PAGE;
        }
    }

    fn console_write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == b'\n' {
                serial::write_byte(b'\r');
            }
            serial::write_byte(byte);
        }
    }

    fn console_read(&mut self, buffer: &mut [u8]) -> usize {
        if buffer.is_empty() {
            return 0;
        }
        loop {
            if let Some(byte) = serial::read_byte() {
                buffer[0] = if byte == b'\r' { b'\n' } else { byte };
                return 1;
            }
            sched::sleep_ms(10);
        }
    }

    fn uptime_ns(&self) -> u64 {
        interrupts::uptime_ns()
    }

    /// xorshift64*: NOT cryptographically secure (RDRAND/RDSEED pending).
    fn random(&mut self) -> u64 {
        let mut x = self.random;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.random = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn machine(&self) -> &'static str {
        "x86_64"
    }

    fn word(&self) -> usize {
        8
    }

    fn user_range(&self) -> (u64, u64) {
        (mm::USER_START, mm::USER_END)
    }

    fn stat_layout(&self) -> linux::StatLayout {
        linux::StatLayout::X86_64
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
        other => Sys::Unknown(other),
    }
}

#[unsafe(no_mangle)]
extern "C" fn iron64_syscall(frame: &mut SyscallFrame) -> i64 {
    let context = CURRENT.load(Ordering::Acquire);
    if context.is_null() {
        return -linux::ENOSYS;
    }
    // SAFETY: the context belongs to the running thread.
    let context = unsafe { &mut *context };
    let args = [
        frame.rdi, frame.rsi, frame.rdx, frame.r10, frame.r8, frame.r9,
    ];
    let sys = map_number(frame.number);
    if let Sys::Arch(158) = sys {
        // arch_prctl: thread pointer (TLS) through FS.
        const ARCH_SET_FS: u64 = 0x1002;
        const ARCH_GET_FS: u64 = 0x1003;
        return match args[0] {
            ARCH_SET_FS if args[1] < mm::USER_END => {
                context.fs_base = args[1];
                wrmsr(IA32_FS_BASE, args[1]);
                0
            }
            ARCH_GET_FS => {
                let value = context.fs_base.to_le_bytes();
                if context.copy_to_user(args[1], &value) {
                    0
                } else {
                    -linux::EFAULT
                }
            }
            _ => -linux::EINVAL,
        };
    }
    if let Sys::Unknown(number) = sys {
        serial::write_str("[syscall] unimplemented Linux x86-64 syscall ");
        serial::write_dec(number);
        serial::write_str("\n");
    }
    let mut process = core::mem::take(&mut context.process);
    let outcome = linux::dispatch(&mut process, context, sys, args);
    context.process = process;
    match outcome {
        Outcome::Return(value) => value,
        Outcome::Exit(code) => finish(code),
    }
}

/// Ends the current process: frees its address space and its thread.
fn finish(code: i32) -> ! {
    let context = CURRENT.load(Ordering::Acquire);
    sched::set_address_space(0);
    if !context.is_null() {
        // SAFETY: the context was leaked by `start` for this thread only.
        let context = unsafe { Box::from_raw(context) };
        mm::destroy_address_space(context.root);
    }
    EXIT_CODES.lock().insert(sched::current_id(), code);
    sched::exit_current()
}

/// Called by the exception handler when user code faults.
pub fn kill_current(reason: &str, rip: u64, address: Option<u64>, code: i32) -> ! {
    let context = CURRENT.load(Ordering::Acquire);
    let name = if context.is_null() {
        "?"
    } else {
        // SAFETY: the context belongs to the running thread.
        unsafe { (*context).name }
    };
    serial::write_str("[process] ");
    serial::write_str(name);
    serial::write_str(" killed: ");
    serial::write_str(reason);
    serial::write_str(" at RIP ");
    serial::write_hex64(rip);
    if let Some(address) = address {
        serial::write_str(", address ");
        serial::write_hex64(address);
    }
    serial::write_str("\n");
    // SAFETY: re-enable interrupts before tearing the process down.
    unsafe { asm!("sti", options(nomem, nostack)) };
    finish(code)
}

struct Launch {
    name: &'static str,
    image: &'static [u8],
}

/// Thread body: builds the address space, loads the ELF, enters ring 3.
fn start(argument: usize) {
    // SAFETY: `spawn` leaked this box for us.
    let launch = unsafe { Box::from_raw(argument as *mut Launch) };
    let Some(root) = mm::create_address_space() else {
        serial::write_str("[process] out of memory\n");
        EXIT_CODES.lock().insert(sched::current_id(), 127);
        return;
    };
    let executable = match elf::parse(launch.image, elf::EM_X86_64, true, PIE_BASE, mm::USER_END) {
        Ok(executable) => executable,
        Err(error) => {
            serial::write_str("[process] invalid executable: ");
            serial::write_str(match error {
                elf::ElfError::Dynamic => "dynamically linked (no loader yet)",
                elf::ElfError::WrongMachine => "not an x86-64 program",
                _ => "malformed ELF",
            });
            serial::write_str("\n");
            mm::destroy_address_space(root);
            EXIT_CODES.lock().insert(sched::current_id(), 126);
            return;
        }
    };
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed) as u32;
    let brk = executable.image_end().next_multiple_of(PAGE);
    let mut context = Box::new(Context {
        root,
        fs_base: 0,
        name: launch.name,
        process: Process {
            pid,
            brk_start: brk,
            brk_end: brk,
            mmap_top: MMAP_TOP,
            ..Default::default()
        },
        random: interrupts::uptime_ns() ^ 0x9e37_79b9_7f4a_7c15 ^ ((pid as u64) << 32),
    });

    let mut loaded = true;
    for segment in executable.segments() {
        let file = &launch.image[segment.file_offset as usize..][..segment.file_size as usize];
        loaded &= context.map_zeroed(
            segment.virtual_address,
            segment.memory_size,
            segment.writable(),
            segment.executable(),
        ) && context.fill(segment.virtual_address, file);
    }
    loaded &= context.map_zeroed(STACK_TOP - STACK_SIZE, STACK_SIZE, true, false);
    let random = {
        let a = context.random().to_le_bytes();
        let b = context.random().to_le_bytes();
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&a);
        bytes[8..].copy_from_slice(&b);
        bytes
    };
    let stack = exec::build(
        STACK_TOP,
        8,
        &[launch.name],
        &["PATH=/bin", "LANG=C.UTF-8", "TERM=vt100"],
        &[
            (exec::AT_PHDR, executable.program_headers),
            (exec::AT_PHENT, executable.program_header_size as u64),
            (exec::AT_PHNUM, executable.program_header_count as u64),
            (exec::AT_PAGESZ, PAGE),
            (exec::AT_BASE, 0),
            (exec::AT_FLAGS, 0),
            (exec::AT_ENTRY, executable.entry),
            (exec::AT_UID, 0),
            (exec::AT_EUID, 0),
            (exec::AT_GID, 0),
            (exec::AT_EGID, 0),
            (exec::AT_HWCAP, 0),
            (exec::AT_CLKTCK, 100),
            (exec::AT_SECURE, 0),
        ],
        "x86_64",
        random,
    );
    loaded &= context.fill(stack.base, &stack.bytes);
    if !loaded {
        serial::write_str("[process] cannot load the program (out of memory)\n");
        mm::destroy_address_space(root);
        EXIT_CODES.lock().insert(sched::current_id(), 127);
        return;
    }

    let entry = executable.entry;
    sched::set_address_space(Box::into_raw(context) as usize);
    // SAFETY: the address space is active and fully loaded.
    unsafe { iron64_enter_user(entry, stack.stack_pointer) }
}

/// Starts a user process from an embedded ELF image.
pub fn spawn(name: &'static str, image: &'static [u8]) -> ThreadId {
    let launch = Box::new(Launch { name, image });
    sched::spawn(name, start, Box::into_raw(launch) as usize)
}

/// Runs a program to completion and returns its exit code.
pub fn run(name: &'static str, image: &'static [u8]) -> i32 {
    let id = spawn(name, image);
    sched::join(id);
    EXIT_CODES.lock().remove(&id).unwrap_or(-1)
}
