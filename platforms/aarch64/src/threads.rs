//! AArch64 side of the scheduler: context switch, first frame of a new
//! thread and interrupt masking. The switch saves the AAPCS64 callee-saved
//! registers: x19-x30 and the low halves of v8-v15 (d8-d15).

use core::arch::{asm, global_asm};
use iron64_kernel_core::sched::{self, ArchOps};

global_asm!(
    r#"
    .section .text
    .global iron64_switch
iron64_switch:                   // x0 = where to save SP, x1 = SP to load
    sub sp, sp, #160
    stp x19, x20, [sp, #0]
    stp x21, x22, [sp, #16]
    stp x23, x24, [sp, #32]
    stp x25, x26, [sp, #48]
    stp x27, x28, [sp, #64]
    stp x29, x30, [sp, #80]
    stp d8, d9, [sp, #96]
    stp d10, d11, [sp, #112]
    stp d12, d13, [sp, #128]
    stp d14, d15, [sp, #144]
    mov x9, sp
    str x9, [x0]
    mov sp, x1
    ldp x19, x20, [sp, #0]
    ldp x21, x22, [sp, #16]
    ldp x23, x24, [sp, #32]
    ldp x25, x26, [sp, #48]
    ldp x27, x28, [sp, #64]
    ldp x29, x30, [sp, #80]
    ldp d8, d9, [sp, #96]
    ldp d10, d11, [sp, #112]
    ldp d12, d13, [sp, #128]
    ldp d14, d15, [sp, #144]
    add sp, sp, #160
    ret

    .global iron64_thread_start
iron64_thread_start:             // x19 = entry, x20 = argument
    msr daifclr, #2
    mov x0, x20
    blr x19
    bl iron64_thread_exit
    udf #0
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
    let start = (top & !0xf) - 160;
    let frame = start as *mut usize;
    // SAFETY: the stack memory belongs to the new thread and is unused.
    unsafe {
        core::ptr::write_bytes(frame, 0, 20);
        frame.add(0).write(entry as usize); // x19
        frame.add(1).write(argument); // x20
        frame
            .add(11)
            .write(iron64_thread_start as *const () as usize); // x30
    }
    start
}

fn disable_interrupts() -> bool {
    let daif: u64;
    // SAFETY: reads DAIF and masks IRQs.
    unsafe { asm!("mrs {}, daif", "msr daifset, #2", out(reg) daif, options(nomem, nostack)) };
    daif & (1 << 7) == 0
}

fn restore_interrupts(enabled: bool) {
    if enabled {
        // SAFETY: re-enables IRQs that were enabled before.
        unsafe { asm!("msr daifclr, #2", options(nomem, nostack)) };
    }
}

fn wait_for_interrupt() {
    // SAFETY: idle until the next interrupt (IRQs unmasked).
    unsafe { asm!("msr daifclr, #2", "wfi", options(nomem, nostack)) };
}

/// No user processes on this architecture yet: every thread uses the
/// kernel address space.
fn activate(_kernel_stack_top: usize, _address_space: usize) {}

pub fn init(hz: u64) {
    sched::init(
        ArchOps {
            switch,
            prepare,
            disable_interrupts,
            restore_interrupts,
            wait_for_interrupt,
            activate,
        },
        hz,
    );
}
