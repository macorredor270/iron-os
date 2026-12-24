//! Legacy PC interrupt hardware shared by the x86-64 and x86-32 kernels: the
//! two 8259 PICs (keyboard, COM1 and PS/2 mouse lines), the PIT used to
//! calibrate the local APIC timer, the TSC and the exception names.
//!
//! The local APIC itself stays in each kernel, because its MMIO address and
//! pointer width differ; [`calibrate`] receives its accessors.

use crate::port::{inb, outb};
use core::sync::atomic::{AtomicU8, AtomicU16, Ordering};

/// Vector of the first master PIC line after remapping (`PIC_BASE + irq`).
pub const PIC_BASE: u8 = 0xe0;

/// Extra legacy IRQ lines routed to drivers (bit per line, 0-7 master and
/// 8-15 slave). Reprogramming the console/mouse masks keeps them unmasked.
static EXTRA_IRQS: AtomicU16 = AtomicU16::new(0);
/// Legacy IRQ line of the network device (`0xff` = none).
static NETWORK_IRQ: AtomicU8 = AtomicU8::new(0xff);

/// Writes both masks, keeping the lines registered in `EXTRA_IRQS` unmasked
/// (and the cascade when one of them is on the slave PIC).
fn program_mask(mut master: u8, mut slave: u8) {
    let extra = EXTRA_IRQS.load(Ordering::Relaxed);
    if extra & 0xff00 != 0 {
        master &= !(1 << 2);
        slave &= !(((extra >> 8) & 0xff) as u8);
    }
    master &= !((extra & 0xff) as u8);
    // SAFETY: 8259 mask registers.
    unsafe {
        outb(0x21, master);
        outb(0xa1, slave);
    }
}

/// Routes legacy IRQ `irq` to the network device.
pub fn unmask_line(irq: u8) -> bool {
    if irq >= 16 || irq == 0 || irq == 2 {
        return false;
    }
    let bit = 1u16 << irq;
    EXTRA_IRQS.fetch_or(bit, Ordering::Relaxed);
    // Publish the line before unmasking: the device may already have an
    // interrupt pending, and the first delivery must find a handler that can
    // acknowledge it instead of storming an unhandled level line.
    NETWORK_IRQ.store(irq, Ordering::Release);
    // SAFETY: read-modify-write of the 8259 mask registers, preserving the
    // lines other drivers already unmasked.
    unsafe {
        let mut master = inb(0x21);
        let mut slave = inb(0xa1);
        if irq >= 8 {
            master &= !(1 << 2);
            slave &= !(1 << (irq - 8));
        } else {
            master &= !(1 << irq);
        }
        outb(0x21, master);
        outb(0xa1, slave);
    }
    true
}

/// Whether `irq` is the network device line.
pub fn is_network_irq(irq: u8) -> bool {
    NETWORK_IRQ.load(Ordering::Acquire) == irq
}

/// Masks one legacy line (the cascade line 2 is never masked here).
pub fn mask_line(irq: u8) {
    // SAFETY: 8259 mask registers.
    unsafe {
        if (8..16).contains(&irq) {
            outb(0xa1, inb(0xa1) | (1 << (irq - 8)));
        } else if irq < 8 && irq != 2 {
            outb(0x21, inb(0x21) | (1 << irq));
        }
    }
}

/// Unmasks the network line again once the stack drained the device.
pub fn rearm_network() {
    let irq = NETWORK_IRQ.load(Ordering::Acquire);
    if irq < 16 {
        let _ = unmask_line(irq);
    }
}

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
    program_mask(!((1 << 1) | (1 << 4)), 0xff);
}

/// B7: PS/2 mouse on IRQ 12 (slave PIC line 4, through the IRQ 2 cascade).
/// The 8042 is set up with the keyboard IRQ masked so that its answers are
/// not taken by the keyboard handler.
pub fn enable_mouse() -> bool {
    // Everything masked while the controller is probed.
    program_mask(0xff, 0xff);
    let ok = crate::fb::x86::ps2_mouse_init();
    // Unmask IRQ 1, 4 and, when present, IRQ 12 on the slave, which only
    // reaches the CPU through the cascade (IRQ 2).
    if ok {
        program_mask(!((1 << 1) | (1 << 2) | (1 << 4)), !(1 << 4));
    } else {
        program_mask(!((1 << 1) | (1 << 4)), 0xff);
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
    if is_network_irq(irq) {
        // Level-triggered PCI INTx: acknowledge the device and mask the line
        // until the network thread has drained it, so a shared or still
        // asserted line cannot storm.
        crate::net::irq();
        mask_line(irq);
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
        // Bounded: some machines have the PIT clock gated off.
        while inb(0x61) & 0x20 == 0 {
            if rdtsc() - tsc_start > 2_000_000_000 {
                lapic_write(0x380, 0);
                return (0, 0);
            }
            core::hint::spin_loop();
        }
        let tsc_end = rdtsc();
        let lapic_ticks = u32::MAX - lapic_read(0x390);
        lapic_write(0x380, 0);
        // A gate that reads as expired at once is not a 10 ms measurement.
        if tsc_end - tsc_start < 1_000_000 {
            return (0, 0);
        }
        (lapic_ticks, tsc_end - tsc_start)
    }
}
