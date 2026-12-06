//! x86-64 side of the scheduler: context switch, first frame of a new
//! thread and interrupt masking. The kernel itself is soft-float, but user
//! programs use SSE, so every switch saves the x87/SSE state (FXSAVE64) next
//! to the System V callee-saved registers.

use core::arch::{asm, global_asm};
use iron64_kernel_core::sched::{self, ArchOps};

global_asm!(
    r#"
    .section .text
    .global iron64_switch
iron64_switch:                   // rdi = where to save RSP, rsi = RSP to load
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

    .global iron64_thread_start
iron64_thread_start:             // r12 = entry, r13 = argument
    sti
    mov rdi, r13                 // RSP = 0 mod 16 here: aligned call
    call r12
    call iron64_thread_exit
    ud2
"#
);

unsafe extern "C" {
    fn iron64_switch(save: *mut usize, load: usize);
    fn iron64_thread_start();
}

#[unsafe(no_mangle)]
extern "C" fn iron64_thread_exit() -> ! {
    sched::exit_current()
}

unsafe fn switch(save: *mut usize, load: usize) {
    // SAFETY: forwarded scheduler contract.
    unsafe { iron64_switch(save, load) };
}

/// Size of the FXSAVE area plus padding kept below the saved registers.
const FPU_AREA: usize = 520;

fn prepare(top: usize, entry: fn(usize), argument: usize) -> usize {
    // Layout (growing down): return address at TOP-8 (= 8 mod 16, exactly
    // where a call would leave it), the six registers popped by
    // iron64_switch, then the 16-byte aligned FXSAVE area.
    let top = top & !0xf;
    let frame = [
        0,                                         // r15
        0,                                         // r14
        argument,                                  // r13
        entry as usize,                            // r12
        0,                                         // rbx
        0,                                         // rbp
        iron64_thread_start as *const () as usize, // return address of iron64_switch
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

/// Lets user programs use SSE: CR0.EM off, CR0.MP on, CR4.OSFXSR and
/// CR4.OSXMMEXCPT on. AVX stays disabled (no OSXSAVE), so programs only see
/// the state FXSAVE covers.
pub fn enable_sse() {
    // SAFETY: control-register setup during boot.
    unsafe {
        asm!(
            "mov {tmp}, cr0",
            "and {tmp}, ~(1 << 2)",
            "or {tmp}, (1 << 1)",
            "mov cr0, {tmp}",
            "mov {tmp}, cr4",
            "or {tmp}, (1 << 9) | (1 << 10)",
            "mov cr4, {tmp}",
            "fninit",
            tmp = out(reg) _,
            options(nostack)
        );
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
    sched::init(
        ArchOps {
            switch,
            prepare,
            disable_interrupts,
            restore_interrupts,
            wait_for_interrupt,
            activate: crate::user::activate,
        },
        hz,
    );
}
