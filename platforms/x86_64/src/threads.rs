//! x86-64 side of the scheduler: context switch, first frame of a new
//! thread and interrupt masking. The kernel itself is soft-float, but user
//! programs use SSE, so every switch saves the x87/SSE state (FXSAVE64) next
//! to the System V callee-saved registers.

use core::arch::{asm, global_asm};
use iron_core::sched::{self, ArchOps};

global_asm!(
    r#"
    .section .text
    .global iron_switch
iron_switch:                   // rdi = where to save RSP, rsi = RSP to load
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    sub rsp, 520                 // RSP = 0 mod 16 here: FXSAVE area
    fxsave64 [rsp]
    mov [rdi], rsp
    mov rsp, rsi
    fxrstor64 [rsp]
    add rsp, 520
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

    .global iron_thread_start
iron_thread_start:             // r12 = entry, r13 = argument
    sti
    mov rdi, r13                 // RSP = 0 mod 16 here: aligned call
    call r12
    call iron_thread_exit
    ud2
"#
);

global_asm!(
    r#"
    .section .text
    .global iron_switch_xsave
iron_switch_xsave:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    // XSAVE needs a 64-byte aligned area (832 bytes for x87+SSE+AVX); the
    // unaligned stack pointer is kept just past it.
    mov rcx, rsp
    sub rsp, 896
    and rsp, -64
    mov [rsp + 832], rcx
    // XRSTOR faults unless the rest of the header is zero.
    xor eax, eax
    mov [rsp + 512], rax
    mov [rsp + 520], rax
    mov [rsp + 528], rax
    mov [rsp + 536], rax
    mov [rsp + 544], rax
    mov [rsp + 552], rax
    mov [rsp + 560], rax
    mov [rsp + 568], rax
    mov eax, 7                  // EDX:EAX = x87 | SSE | AVX
    xor edx, edx
    xsave64 [rsp]
    mov [rdi], rsp
    mov rsp, rsi
    xrstor64 [rsp]
    mov rsp, [rsp + 832]
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret
"#
);

unsafe extern "C" {
    fn iron_switch(save: *mut usize, load: usize);
    fn iron_switch_xsave(save: *mut usize, load: usize);
    fn iron_thread_start();
}

#[unsafe(no_mangle)]
extern "C" fn iron_thread_exit() -> ! {
    sched::exit_current()
}

unsafe fn switch(save: *mut usize, load: usize) {
    // SAFETY: forwarded scheduler contract.
    unsafe { iron_switch(save, load) };
}

unsafe fn switch_xsave(save: *mut usize, load: usize) {
    // SAFETY: forwarded scheduler contract.
    unsafe { iron_switch_xsave(save, load) };
}

fn prepare_xsave(top: usize, entry: fn(usize), argument: usize) -> usize {
    let top = top & !0x3f;
    let frame = [
        0,                                       // r15
        0,                                       // r14
        argument,                                // r13
        entry as usize,                          // r12
        0,                                       // rbx
        0,                                       // rbp
        iron_thread_start as *const () as usize, // return address of iron_switch
    ];
    let registers = top - size_of_val(&frame);
    let start = (registers - 896) & !0x3f;
    // SAFETY: the stack memory belongs to the new thread and is unused.
    unsafe {
        core::ptr::copy_nonoverlapping(frame.as_ptr(), registers as *mut usize, frame.len());
        core::ptr::write_bytes(start as *mut u8, 0, 896);
        (start as *mut u16).write(0x037f);
        ((start + 24) as *mut u32).write(0x1f80);
        ((start + 512) as *mut u64).write(0x7);
        ((start + 832) as *mut usize).write(registers);
    }
    start
}

/// Size of the FXSAVE area plus padding kept below the saved registers.
const FPU_AREA: usize = 520;

fn prepare(top: usize, entry: fn(usize), argument: usize) -> usize {
    // Layout (growing down): return address at TOP-8 (= 8 mod 16, exactly
    // where a call would leave it), the six registers popped by
    // iron_switch, then the 16-byte aligned FXSAVE area.
    let top = top & !0xf;
    let frame = [
        0,                                       // r15
        0,                                       // r14
        argument,                                // r13
        entry as usize,                          // r12
        0,                                       // rbx
        0,                                       // rbp
        iron_thread_start as *const () as usize, // return address of iron_switch
    ];
    let registers = top - size_of_val(&frame);
    let start = registers - FPU_AREA;
    // SAFETY: the stack memory belongs to the new thread and is unused.
    unsafe {
        core::ptr::copy_nonoverlapping(frame.as_ptr(), registers as *mut usize, frame.len());
        // Default x87/SSE state: FCW 0x037F, MXCSR 0x1F80 (all masked).
        core::ptr::write_bytes(start as *mut u8, 0, FPU_AREA);
        (start as *mut u16).write(0x037f);
        ((start + 24) as *mut u32).write(0x1f80);
    }
    start
}

/// Lets user programs use SSE and, when the CPU supports it, AVX: CR0.EM off,
/// CR0.MP on, CR4.OSFXSR/OSXMMEXCPT on and, if AVX is available, CR4.OSXSAVE
/// plus XCR0 = x87 | SSE | AVX. [`init`] then switches threads with XSAVE.
pub fn enable_sse() {
    // SAFETY: control-register setup during boot.
    unsafe {
        let cpuid1 = core::arch::x86_64::__cpuid(1);
        let has_avx = (cpuid1.ecx & (1 << 28)) != 0;
        // Bit 26 is XSAVE support; bit 27 (OSXSAVE) only mirrors CR4.OSXSAVE,
        // which is still clear here.
        let has_xsave = (cpuid1.ecx & (1 << 26)) != 0;
        asm!(
            "mov {tmp}, cr0",
            "and {tmp}, ~(1 << 2)",
            "or {tmp}, (1 << 1)",
            "mov cr0, {tmp}",
            "mov {tmp}, cr4",
            "or {tmp}, (1 << 9) | (1 << 10)",
            "mov cr4, {tmp}",
            tmp = out(reg) _,
            options(nostack)
        );
        if has_avx && has_xsave {
            // Enable OSXSAVE so XSETBV works.
            asm!(
                "mov {tmp}, cr4",
                "or {tmp}, 1 << 18",
                "mov cr4, {tmp}",
                tmp = out(reg) _,
                options(nostack)
            );
            // XCR0 = x87 (bit 0) | SSE (bit 1) | AVX (bit 2).
            asm!(
                "xsetbv",
                in("eax") 0x7u32,
                in("edx") 0u32,
                in("ecx") 0u32,
                options(nostack)
            );
        }
        asm!("fninit", options(nostack));
    }
}

fn disable_interrupts() -> bool {
    let flags: u64;
    // SAFETY: reads RFLAGS and clears IF.
    unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags, options(nomem)) };
    flags & (1 << 9) != 0
}

fn restore_interrupts(enabled: bool) {
    if enabled {
        // SAFETY: re-enables interrupts that were enabled before.
        unsafe { asm!("sti", options(nomem, nostack)) };
    }
}

fn wait_for_interrupt() {
    // SAFETY: idle until the next interrupt.
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
}

pub fn init(hz: u64) {
    enable_sse();
    let cpuid1 = core::arch::x86_64::__cpuid(1);
    let has_avx = (cpuid1.ecx & (1 << 28)) != 0 && (cpuid1.ecx & (1 << 27)) != 0;
    type Switch = unsafe fn(*mut usize, usize);
    type Prepare = fn(usize, fn(usize), usize) -> usize;
    let (sw, prep): (Switch, Prepare) = if has_avx {
        (switch_xsave, prepare_xsave)
    } else {
        (switch, prepare)
    };
    sched::init(
        ArchOps {
            switch: sw,
            prepare: prep,
            disable_interrupts,
            restore_interrupts,
            wait_for_interrupt,
            activate: crate::user::activate,
        },
        hz,
    );
}
