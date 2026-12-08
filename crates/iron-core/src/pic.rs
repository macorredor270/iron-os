//! Legacy PC interrupt hardware shared by the x86-64 and x86-32 kernels: the
//! two 8259 PICs (keyboard, COM1 and PS/2 mouse lines), the PIT used to
//! calibrate the local APIC timer, the TSC and the exception names.
//!
//! The local APIC itself stays in each kernel, because its MMIO address and
//! pointer width differ; [`calibrate`] receives its accessors.

use crate::port::{inb, outb};

/// Vector of the first master PIC line after remapping (`PIC_BASE + irq`).
pub const PIC_BASE: u8 = 0xe0;

/// Names of the 32 x86 exceptions, indexed by vector.
pub const EXCEPTION_NAMES: [&str; 32] = [
    "#DE divide error",
    "#DB debug",
    "NMI",
    "#BP breakpoint",
    "#OF overflow",
    "#BR bound range",
    "#UD invalid opcode",
    "#NM device not available",
    "#DF double fault",
    "coprocessor segment overrun",
    "#TS invalid TSS",
    "#NP segment not present",
    "#SS stack fault",
    "#GP general protection",
    "#PF page fault",
    "reserved",
    "#MF x87 error",
    "#AC alignment check",
    "#MC machine check",
    "#XM SIMD error",
    "#VE virtualization",
    "#CP control protection",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "reserved",
    "#HV hypervisor injection",
    "#VC VMM communication",
    "#SX security",
    "reserved",
];

/// Time-stamp counter.
pub fn rdtsc() -> u64 {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: RDTSC has no side effects and is available on every x86-64 CPU.
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
    #[cfg(target_arch = "x86")]
    // SAFETY: RDTSC exists on every CPU this kernel supports (Pentium and later).
    unsafe {
        core::arch::x86::_rdtsc()
    }
}

/// Remaps both PICs to `PIC_BASE..PIC_BASE + 16` and masks every line.
pub fn mask_legacy_pics() {
    // SAFETY: standard 8259 initialization sequence, then mask everything.
    unsafe {
        outb(0x20, 0x11);
        outb(0xa0, 0x11);
        outb(0x21, PIC_BASE);
        outb(0xa1, PIC_BASE + 8);
        outb(0x21, 4);
        outb(0xa1, 2);
        outb(0x21, 1);
        outb(0xa1, 1);
        outb(0x21, 0xff);
        outb(0xa1, 0xff);
    }
}

/// Unmasks IRQ 1 (keyboard) and IRQ 4 (COM1) on the master PIC, after the
/// devices themselves were told to raise interrupts.
pub fn unmask_console() {
    crate::pc::x86::enable_input_interrupts();
    // SAFETY: master PIC mask register; the slave stays masked.
    unsafe { outb(0x21, !((1 << 1) | (1 << 4))) };
}

/// B7: PS/2 mouse on IRQ 12 (slave PIC line 4, through the IRQ 2 cascade).
/// The 8042 is set up with the keyboard IRQ masked so that its answers are
/// not taken by the keyboard handler.
pub fn enable_mouse() -> bool {
    // SAFETY: PIC mask register.
    unsafe { outb(0x21, 0xff) };
    let ok = crate::fb::x86::ps2_mouse_init();
    // SAFETY: unmask IRQ 1, 2 (cascade) and 4; on the slave, IRQ 12.
    unsafe {
        if ok {
            outb(0x21, !((1 << 1) | (1 << 2) | (1 << 4)));
            outb(0xa1, !(1 << 4));
        } else {
            outb(0x21, !((1 << 1) | (1 << 4)));
        }
    }
    ok
}

/// Handles legacy PIC line `irq`: filters spurious IRQ 7/15, dispatches the
/// keyboard, COM1 and mouse, and sends end-of-interrupt.
pub fn legacy_irq(irq: u8) {
    use crate::{pc::x86, tty};
    if irq == 7 || irq == 15 {
        // Spurious unless the in-service register says otherwise.
        let port = if irq == 7 { 0x20 } else { 0xa0 };
        // SAFETY: OCW3 read of the in-service register.
        let in_service = unsafe {
            outb(port, 0x0b);
            inb(port)
        };
        if in_service & 0x80 == 0 {
            if irq == 15 {
                // SAFETY: the master saw a cascade interrupt: acknowledge it.
                unsafe { outb(0x20, 0x20) };
            }
            return;
        }
    }
    match irq {
        1 => x86::keyboard_interrupt(tty::input),
        4 => x86::serial_interrupt(tty::input),
        12 => crate::fb::x86::ps2_mouse_interrupt(),
        _ => {}
    }
    // SAFETY: end of interrupt for the PIC(s).
    unsafe {
        if irq >= 8 {
            outb(0xa0, 0x20);
        }
        outb(0x20, 0x20);
    }
}

/// Measures local APIC timer ticks (divide 16) and TSC cycles over 10 ms of
/// PIT channel 2. `lapic_write`/`lapic_read` access the kernel's LAPIC.
pub fn calibrate(lapic_write: fn(u32, u32), lapic_read: fn(u32) -> u32) -> (u32, u64) {
    const PIT_HZ: u64 = 1_193_182;
    let count = (PIT_HZ / 100) as u16;
    // SAFETY: PIT channel 2 gated through port 0x61; speaker kept off.
    unsafe {
        outb(0x61, (inb(0x61) & 0xfd) | 0x01);
        outb(0x43, 0xb0); // channel 2, lobyte/hibyte, mode 0
        outb(0x42, count as u8);
        outb(0x42, (count >> 8) as u8);
        let gate = inb(0x61) & 0xfe;
        outb(0x61, gate);
        lapic_write(0x3e0, 0x3); // divide by 16
        lapic_write(0x380, u32::MAX);
        let tsc_start = rdtsc();
        outb(0x61, gate | 1);
        while inb(0x61) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        let tsc_end = rdtsc();
        let lapic_ticks = u32::MAX - lapic_read(0x390);
        lapic_write(0x380, 0);
        (lapic_ticks, tsc_end - tsc_start)
    }
}
