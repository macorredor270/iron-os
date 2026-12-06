//! x86 32-bit side of the scheduler. A voluntary switch only needs the
//! cdecl callee-saved registers (EBX, ESI, EDI, EBP): every SSE register is
//! caller-saved. Preemption happens inside the timer interrupt, whose stub
//! already saved all general and SSE registers on the thread's stack.

use core::arch::{asm, global_asm};
use iron64_kernel_core::sched::{self, ArchOps};

global_asm!(
    r#"
    .section .text
    .global iron32_switch
iron32_switch:                   /* [esp+4] = where to save ESP, [esp+8] = ESP to load */
    mov eax, [esp + 4]
    mov edx, [esp + 8]
    push ebp
    push ebx
    push esi
    push edi
    mov [eax], esp
    mov esp, edx
    pop edi
    pop esi
    pop ebx
    pop ebp
    ret

    .global iron32_thread_start
iron32_thread_start:             /* ebx = entry, esi = argument */
    sti
    and esp, -16
    sub esp, 12
    push esi
    call ebx
    call iron32_thread_exit
    ud2
"#
);

unsafe extern "C" {
    fn iron32_switch(save: *mut usize, load: usize);
    fn iron32_thread_start();
}

#[unsafe(no_mangle)]
extern "C" fn iron32_thread_exit() -> ! {
    sched::exit_current()
}

unsafe fn switch(save: *mut usize, load: usize) {
    // SAFETY: forwarded scheduler contract.
    unsafe { iron32_switch(save, load) };
}

fn prepare(top: usize, entry: fn(usize), argument: usize) -> usize {
    let frame = [
        0,                                         // edi
        argument,                                  // esi
        entry as usize,                            // ebx
        0,                                         // ebp
        iron32_thread_start as *const () as usize, // return address
    ];
    let start = (top & !0xf) - size_of_val(&frame);
    // SAFETY: the stack memory belongs to the new thread and is unused.
    unsafe { core::ptr::copy_nonoverlapping(frame.as_ptr(), start as *mut usize, frame.len()) };
    start
}

fn disable_interrupts() -> bool {
    let flags: u32;
    // SAFETY: reads EFLAGS and clears IF.
    unsafe { asm!("pushfd", "pop {}", "cli", out(reg) flags, options(nomem)) };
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
