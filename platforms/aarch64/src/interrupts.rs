//! AArch64 exceptions, interrupts and timer.
//!
//! - VBAR_EL1 vector table (16 entries): every exception saves x0-x30,
//!   ELR_EL1 and SPSR_EL1 and calls Rust. BRK returns; other synchronous
//!   exceptions print ESR/ELR/FAR and the registers, then halt.
//! - GICv2 (distributor + CPU interface) found through the Device Tree.
//! - ARM generic timer (virtual timer, PPI 27) at `HZ`.

use crate::{mm, put_dec, put_hex, puts};
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

pub const HZ: u64 = 1000;
const VIRTUAL_TIMER_PPI: u32 = 27;
const SPURIOUS: u32 = 1023;

static TICKS: AtomicU64 = AtomicU64::new(0);
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);
static TIMER_INTERVAL: AtomicU64 = AtomicU64::new(0);
static GICD: AtomicU64 = AtomicU64::new(0);
static GICC: AtomicU64 = AtomicU64::new(0);
/// GIC interrupt ID of the console UART (0: polled).
static UART_IRQ: AtomicU64 = AtomicU64::new(0);
/// GIC interrupt ID of the network device (0: polling only).
static NETWORK_IRQ: AtomicU64 = AtomicU64::new(0);

/// Saved state, lowest address first (matches the assembly below).
#[repr(C)]
pub struct Frame {
    pub x: [u64; 31],
    pub elr: u64,
    pub spsr: u64,
    /// User stack and thread pointer: saved on every exception so that each
    /// user thread keeps its own values across context switches.
    pub sp_el0: u64,
    pub tpidr_el0: u64,
    _pad: u64,
}

global_asm!(
    r#"
    .macro VECTOR kind
    .balign 0x80
    sub sp, sp, #288
    stp x0, x1, [sp, #0]
    mov x0, #\kind
    b iron_vector_common
    .endm

    .section .text
    .balign 0x800
    .global iron_vectors
iron_vectors:
    VECTOR 0
    VECTOR 1
    VECTOR 2
    VECTOR 3
    VECTOR 4
    VECTOR 5
    VECTOR 6
    VECTOR 7
    VECTOR 8
    VECTOR 9
    VECTOR 10
    VECTOR 11
    VECTOR 12
    VECTOR 13
    VECTOR 14
    VECTOR 15

iron_vector_common:
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    mrs x2, elr_el1
    mrs x3, spsr_el1
    stp x30, x2, [sp, #240]
    str x3, [sp, #256]
    mrs x2, sp_el0
    mrs x3, tpidr_el0
    stp x2, x3, [sp, #264]
    // Rust handlers may use FP/SIMD registers: save the interrupted code's
    // q0-q31, FPSR and FPCR (they are part of every thread's context).
    sub sp, sp, #528
    stp q0, q1, [sp, #16]
    stp q2, q3, [sp, #48]
    stp q4, q5, [sp, #80]
    stp q6, q7, [sp, #112]
    stp q8, q9, [sp, #144]
    stp q10, q11, [sp, #176]
    stp q12, q13, [sp, #208]
    stp q14, q15, [sp, #240]
    stp q16, q17, [sp, #272]
    stp q18, q19, [sp, #304]
    stp q20, q21, [sp, #336]
    stp q22, q23, [sp, #368]
    stp q24, q25, [sp, #400]
    stp q26, q27, [sp, #432]
    stp q28, q29, [sp, #464]
    stp q30, q31, [sp, #496]
    mrs x9, fpsr
    mrs x10, fpcr
    stp x9, x10, [sp, #0]
    add x1, sp, #528
    bl iron_exception
    ldp x9, x10, [sp, #0]
    msr fpsr, x9
    msr fpcr, x10
    ldp q0, q1, [sp, #16]
    ldp q2, q3, [sp, #48]
    ldp q4, q5, [sp, #80]
    ldp q6, q7, [sp, #112]
    ldp q8, q9, [sp, #144]
    ldp q10, q11, [sp, #176]
    ldp q12, q13, [sp, #208]
    ldp q14, q15, [sp, #240]
    ldp q16, q17, [sp, #272]
    ldp q18, q19, [sp, #304]
    ldp q20, q21, [sp, #336]
    ldp q22, q23, [sp, #368]
    ldp q24, q25, [sp, #400]
    ldp q26, q27, [sp, #432]
    ldp q28, q29, [sp, #464]
    ldp q30, q31, [sp, #496]
    add sp, sp, #528
    ldp x2, x3, [sp, #264]
    msr sp_el0, x2
    msr tpidr_el0, x3
    ldp x30, x2, [sp, #240]
    ldr x3, [sp, #256]
    msr elr_el1, x2
    msr spsr_el1, x3
    ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    add sp, sp, #288
    eret
"#
);

unsafe extern "C" {
    static iron_vectors: u8;
}

fn mmio_write(address: u64, value: u32) {
    // SAFETY: GIC registers in the identity-mapped device region.
    unsafe { (address as *mut u32).write_volatile(value) };
}

fn mmio_read(address: u64) -> u32 {
    // SAFETY: as above.
    unsafe { (address as *const u32).read_volatile() }
}

fn counter_frequency() -> u64 {
    let frequency: u64;
    // SAFETY: CNTFRQ_EL0 is readable at EL1.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) frequency, options(nomem, nostack)) };
    frequency
}

fn counter() -> u64 {
    let value: u64;
    // SAFETY: virtual counter, readable at EL1.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack)) };
    value
}

fn arm_timer() {
    let interval = TIMER_INTERVAL.load(Ordering::Relaxed);
    // SAFETY: programming the EL1 virtual timer.
    unsafe {
        asm!(
            "msr cntv_tval_el0, {interval}",
            "msr cntv_ctl_el0, {enable}",
            "isb",
            interval = in(reg) interval,
            enable = in(reg) 1u64,
            options(nomem, nostack)
        );
    }
}

pub fn init() -> Result<(), &'static str> {
    // SAFETY: the vector table is 2 KiB aligned by the assembly.
    unsafe {
        asm!("msr vbar_el1, {}", "isb", in(reg) &raw const iron_vectors, options(nostack));
    }
    puts("[OK] Exception vectors installed (VBAR_EL1)\n");

    // SAFETY: handled by the vector table; the handler skips the BRK.
    unsafe { asm!("brk #0x64", options(nomem, nostack)) };
    if BREAKPOINTS.load(Ordering::Relaxed) != 1 {
        return Err("breakpoint exception did not return");
    }
    puts("[OK] Exception path verified: BRK handled and returned\n");

    let tree = mm::device_tree().ok_or("no Device Tree")?;
    let mut ranges = [(0u64, 0u64); 2];
    let mut count = 0;
    let version = tree
        .find_compatible(
            &[
                b"arm,gic-400",
                b"arm,cortex-a15-gic",
                b"arm,cortex-a9-gic",
                b"arm,gic-v3",
            ],
            |base, size| {
                if count < 2 {
                    ranges[count] = (base, size);
                }
                count += 1;
            },
        )
        .map_err(|_| "invalid interrupt-controller node")?
        .ok_or("no interrupt controller in the Device Tree")?;
    if version == b"arm,gic-v3" {
        return Err("GICv3 is not supported yet (GICv2 only)");
    }
    if count < 2 {
        return Err("unexpected GICv2 register layout");
    }
    // Access the GIC through upper-half device mappings.
    let gicd = mm::map_device(ranges[0].0, ranges[0].1.max(0x1000))
        .ok_or("cannot map the GIC distributor")?;
    let gicc = mm::map_device(ranges[1].0, ranges[1].1.max(0x2000))
        .ok_or("cannot map the GIC CPU interface")?;
    GICD.store(gicd, Ordering::Relaxed);
    GICC.store(gicc, Ordering::Relaxed);

    // Distributor: enable, PPI 27 enabled with a middle priority.
    mmio_write(gicd, 1);
    mmio_write(gicd + 0x100, 1 << VIRTUAL_TIMER_PPI);
    // SAFETY: byte-wide priority register for INTID 27.
    unsafe { ((gicd + 0x400 + VIRTUAL_TIMER_PPI as u64) as *mut u8).write_volatile(0xa0) };
    // CPU interface: accept all priorities, enable.
    mmio_write(gicc + 0x04, 0xf0);
    mmio_write(gicc, 1);

    let frequency = counter_frequency();
    if frequency == 0 {
        return Err("generic timer frequency not set by firmware");
    }
    TIMER_INTERVAL.store(frequency / HZ, Ordering::Relaxed);
    arm_timer();
    // SAFETY: vectors and GIC are ready; unmask IRQs.
    unsafe { asm!("msr daifclr, #2", options(nomem, nostack)) };

    puts("[OK] GICv2 distributor ");
    put_hex(ranges[0].0);
    puts(", CPU interface ");
    put_hex(ranges[1].0);
    puts("\n[OK] Generic timer ");
    put_dec(frequency / 1_000_000);
    puts(" MHz, tick ");
    put_dec(HZ);
    puts(" Hz (virtual timer, PPI 27)\n");

    let start = TICKS.load(Ordering::Relaxed);
    let deadline = counter() + frequency * 5;
    while TICKS.load(Ordering::Relaxed) < start + 5 {
        // SAFETY: the timer interrupt wakes the CPU.
        unsafe { asm!("wfi", options(nomem, nostack)) };
        if counter() > deadline {
            return Err("timer interrupts are not arriving");
        }
    }
    puts("[OK] Timer interrupts arriving\n");
    Ok(())
}

/// Time since boot from the generic counter, in nanoseconds.
pub fn uptime_ns() -> u64 {
    let frequency = counter_frequency();
    if frequency == 0 {
        return 0;
    }
    (counter() as u128 * 1_000_000_000 / frequency as u128) as u64
}

pub fn uptime_resolution_ns() -> u64 {
    let frequency = counter_frequency();
    if frequency == 0 {
        return 1_000_000_000;
    }
    1_000_000_000u64.div_ceil(frequency)
}

pub fn uptime_ms() -> u64 {
    TICKS.load(Ordering::Relaxed) * 1000 / HZ
}

/// Routes the console UART interrupt (from the Device Tree `interrupts`
/// property of the PL011 node) to this CPU. Returns the interrupt ID.
pub fn enable_console_interrupts() -> Result<u32, &'static str> {
    let tree = mm::device_tree().ok_or("no Device Tree")?;
    let cells = tree
        .node_property(&[b"arm,pl011"], b"interrupts")
        .map_err(|_| "invalid Device Tree")?
        .ok_or("UART without interrupts property")?;
    if cells.len() < 8 {
        return Err("short UART interrupts property");
    }
    let cell =
        |index: usize| u32::from_be_bytes(cells[index * 4..index * 4 + 4].try_into().unwrap());
    let id = match cell(0) {
        0 => 32 + cell(1), // SPI
        1 => 16 + cell(1), // PPI
        _ => return Err("unknown interrupt type"),
    };
    if id >= 1020 {
        return Err("interrupt ID out of range");
    }
    let gicd = GICD.load(Ordering::Relaxed);
    // SAFETY: GICv2 distributor byte registers for this ID: priority and
    // target CPU 0; then the set-enable bit.
    unsafe {
        ((gicd + 0x400 + id as u64) as *mut u8).write_volatile(0xa0);
        ((gicd + 0x800 + id as u64) as *mut u8).write_volatile(1);
    }
    mmio_write(gicd + 0x100 + 4 * (id as u64 / 32), 1 << (id % 32));
    UART_IRQ.store(id as u64, Ordering::Relaxed);
    Ok(id)
}

/// Routes the virtio-mmio network interrupt (GIC SPI from the Device Tree).
pub fn enable_network_irq(id: u32) -> Result<(), &'static str> {
    if !(32..1020).contains(&id) {
        return Err("network interrupt is not an SPI");
    }
    let gicd = GICD.load(Ordering::Relaxed);
    if gicd == 0 {
        return Err("GIC not initialized");
    }
    // Publish the ID before enabling: the device may already have an
    // interrupt pending, and the first delivery must find a handler that can
    // acknowledge it instead of storming an unhandled level line.
    NETWORK_IRQ.store(id as u64, Ordering::Release);
    // SAFETY: GICv2 distributor byte registers for this ID: priority and
    // target CPU 0; then the set-enable bit.
    unsafe {
        ((gicd + 0x400 + id as u64) as *mut u8).write_volatile(0xa0);
        ((gicd + 0x800 + id as u64) as *mut u8).write_volatile(1);
    }
    mmio_write(gicd + 0x100 + 4 * (id as u64 / 32), 1 << (id % 32));
    Ok(())
}

/// Enables or disables one SPI in the GIC distributor.
fn set_spi_enabled(id: u32, enabled: bool) {
    let gicd = GICD.load(Ordering::Relaxed);
    if gicd == 0 || !(32..1020).contains(&id) {
        return;
    }
    let word = 4 * (id as u64 / 32);
    let bit = 1u32 << (id % 32);
    // GICD_ISENABLER (0x100) enables and GICD_ICENABLER (0x180) disables:
    // writing a zero to the enable register does not clear the bit.
    if enabled {
        mmio_write(gicd + 0x100 + word, bit);
    } else {
        mmio_write(gicd + 0x180 + word, bit);
    }
}

/// Masks the network SPI until the stack drains the device.
pub fn mask_network_irq() {
    set_spi_enabled(NETWORK_IRQ.load(Ordering::Relaxed) as u32, false);
}

/// Rearms the network SPI after `poll` drained the device.
pub fn rearm_network() {
    let id = NETWORK_IRQ.load(Ordering::Relaxed) as u32;
    if id != 0 {
        set_spi_enabled(id, true);
    }
}

pub fn idle() {
    // SAFETY: IRQs are unmasked; the next tick resumes execution.
    unsafe { asm!("wfi", options(nomem, nostack)) };
}

/// `from_user`: the IRQ interrupted EL0 (vector 9) rather than the kernel.
fn irq(from_user: bool) {
    let gicc = GICC.load(Ordering::Relaxed);
    let acknowledge = mmio_read(gicc + 0x0c);
    let id = acknowledge & 0x3ff;
    if id == SPURIOUS {
        return;
    }
    mmio_write(gicc + 0x10, acknowledge); // EOI before a possible switch
    if id as u64 == UART_IRQ.load(Ordering::Relaxed) && id != 0 {
        crate::uart_interrupt();
    } else if id as u64 == NETWORK_IRQ.load(Ordering::Relaxed) && id != 0 {
        // Level-triggered SPI: acknowledge the device and mask the line until
        // the network thread has drained it.
        iron_core::net::irq();
        mask_network_irq();
    } else if id == VIRTUAL_TIMER_PPI {
        TICKS.fetch_add(1, Ordering::Relaxed);
        arm_timer();
        if iron_core::sched::is_initialized() {
            // Charge the tick to user or system time (wait4 rusage).
            if from_user {
                iron_core::sched::tick_user();
            } else {
                iron_core::sched::tick_system();
            }
        }
    }
}

fn exception_class(class: u64) -> &'static str {
    match class {
        0x00 => "unknown reason (undefined instruction)",
        0x01 => "WFI/WFE trapped",
        0x07 => "SIMD/FP access trapped",
        0x0e => "illegal execution state",
        0x15 => "SVC from AArch64",
        0x18 => "MSR/MRS trapped",
        0x20 => "instruction abort from a lower EL",
        0x21 => "instruction abort",
        0x22 => "PC alignment fault",
        0x24 => "data abort from a lower EL",
        0x25 => "data abort",
        0x26 => "SP alignment fault",
        0x2f => "SError",
        0x3c => "BRK instruction",
        _ => "other exception",
    }
}

#[unsafe(no_mangle)]
extern "C" fn iron_exception(kind: u64, frame: &mut Frame) {
    let syndrome: u64;
    // SAFETY: reading ESR_EL1.
    unsafe { asm!("mrs {}, esr_el1", out(reg) syndrome, options(nomem, nostack)) };
    match kind {
        // Synchronous exception at EL1 using SP_EL1.
        4 if syndrome >> 26 == 0x3c => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            frame.elr += 4;
        }
        // IRQ at EL1 or from EL0.
        5 | 9 => irq(kind == 9),
        // Synchronous exception from EL0 (AArch64): SVC or a user fault.
        8 if syndrome >> 26 == 0x15 => crate::user::syscall(frame),
        8 => {
            let fault_address: u64;
            // SAFETY: reading FAR_EL1.
            unsafe { asm!("mrs {}, far_el1", out(reg) fault_address, options(nomem, nostack)) };
            let class = syndrome >> 26;
            let is_abort = matches!(class, 0x20 | 0x24);
            iron_core::process::kill_current(
                exception_class(class),
                frame.elr,
                is_abort.then_some(fault_address),
                if is_abort || matches!(class, 0x22 | 0x26) {
                    139
                } else {
                    132
                },
            )
        }
        _ => fatal(kind, syndrome, frame),
    }
}

fn fatal(kind: u64, syndrome: u64, frame: &Frame) -> ! {
    let fault_address: u64;
    // SAFETY: reading FAR_EL1.
    unsafe { asm!("mrs {}, far_el1", out(reg) fault_address, options(nomem, nostack)) };
    let class = syndrome >> 26;
    puts("\n[EXCEPTION] ");
    puts(exception_class(class));
    puts(" (vector ");
    put_dec(kind);
    puts(", EC ");
    put_hex(class);
    puts(", ESR ");
    put_hex(syndrome);
    puts(")\n");
    if matches!(class, 0x20 | 0x21 | 0x24 | 0x25) {
        puts("  faulting address (FAR) ");
        put_hex(fault_address);
        puts(if syndrome & (1 << 6) != 0 {
            ", write\n"
        } else {
            ", read\n"
        });
    }
    puts("  ELR=");
    put_hex(frame.elr);
    puts("  SPSR=");
    put_hex(frame.spsr);
    puts("\n");
    for (index, value) in frame.x.iter().enumerate() {
        puts("  x");
        put_dec(index as u64);
        puts(if index < 10 { "= " } else { "=" });
        put_hex(*value);
        if index % 3 == 2 {
            puts("\n");
        }
    }
    puts("\n[HALTED] Kernel stopped after an unrecoverable exception\n");
    loop {
        // SAFETY: mask everything and stop.
        unsafe { asm!("msr daifset, #0xf", "wfe", options(nomem, nostack)) };
    }
}

/// Deliberately triggers an exception (diagnostics / tests).
pub fn trigger(kind: &str) -> bool {
    match kind {
        "pf" => {
            // Beyond the 39-bit TTBR0 range: translation fault.
            let pointer = 0x0000_0080_0000_0000u64 as *const u64;
            // SAFETY: intentionally faults; the handler halts.
            unsafe { pointer.read_volatile() };
            true
        }
        "ud" => {
            // SAFETY: permanently undefined instruction.
            unsafe { asm!("udf #0", options(nomem, nostack)) };
            true
        }
        "bp" => {
            // SAFETY: handled and returns.
            unsafe { asm!("brk #1", options(nomem, nostack)) };
            puts("Breakpoint handled; execution continued\n");
            true
        }
        _ => false,
    }
}
