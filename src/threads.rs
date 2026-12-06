//! x86-64 side of the scheduler: context switch, first frame of a new
//! thread and interrupt masking. The kernel is built soft-float (no SSE), so
//! only the System V callee-saved registers need saving.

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
    mov [rdi], rsp
    mov rsp, rsi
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
    mov rdi, r13
    sub rsp, 8                   // 16-byte alignment at the call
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

fn prepare(top: usize, entry: fn(usize), argument: usize) -> usize {
    // Layout (growing down): alignment slot, return address, then the six
    // registers popped by iron64_switch.
    let top = top & !0xf;
    let frame = [
        0,                                         // r15
        0,                                         // r14
        argument,                                  // r13
        entry as usize,                            // r12
        0,                                         // rbx
        0,                                         // rbp
        iron64_thread_start as *const () as usize, // return address of iron64_switch
        0,                                         // keeps RSP = 8 mod 16 at entry
    ];
    let start = top - size_of_val(&frame);
    // SAFETY: the stack memory belongs to the new thread and is unused.
    unsafe { core::ptr::copy_nonoverlapping(frame.as_ptr(), start as *mut usize, frame.len()) };
    start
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
    sched::init(
        ArchOps {
            switch,
            prepare,
            disable_interrupts,
            restore_interrupts,
            wait_for_interrupt,
        },
        hz,
    );
}
