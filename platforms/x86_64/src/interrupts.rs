//! x86-64 exceptions, interrupts and timer.
//!
//! - GDT with a TSS; IST stacks for #DF, NMI and #MC so they work even on a
//!   corrupt kernel stack.
//! - IDT with every CPU exception (0-31), the Local APIC timer and the
//!   spurious vectors. Faults print a register dump and halt; #BP returns.
//! - Legacy 8259 PICs remapped to 0xE0-0xEF and fully masked.
//! - Local APIC timer at `HZ`, calibrated against PIT channel 2; the TSC is
//!   calibrated at the same time for a high-resolution clock.

use crate::{mm, serial};
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};
use iron_core::pic::{self, PIC_BASE};

pub use iron_core::pic::enable_mouse;

pub const HZ: u64 = 1000;
const TIMER_VECTOR: u8 = 0x20;
const SPURIOUS_VECTOR: u8 = 0xff;
pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
/// User selectors (RPL 3). Order fixed by SYSRET: data at STAR+8, code at STAR+16.
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
const TSS_SELECTOR: u16 = 0x28;
const IST_STACK_SIZE: usize = 16 * 1024;

static TICKS: AtomicU64 = AtomicU64::new(0);
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);
static TSC_PER_MS: AtomicU64 = AtomicU64::new(0);
static LAPIC: AtomicU64 = AtomicU64::new(0);
static TSC_BOOT: AtomicU64 = AtomicU64::new(0);

/// Register state pushed by the assembly stubs (lowest address first).
#[repr(C)]
pub struct Frame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rbp: u64,
    rdi: u64,
    rsi: u64,
    rdx: u64,
    rcx: u64,
    rbx: u64,
    rax: u64,
    vector: u64,
    error: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

// Stubs: vectors without a CPU error code push a dummy 0 so every frame has
// the same layout. The common path saves all general registers, keeps the
// stack 16-byte aligned for the Rust handler and returns with iretq.
global_asm!(
    r#"
    .macro STUB_NOERR n
    .global iron_isr_\n
iron_isr_\n:
    push 0
    push \n
    jmp iron_isr_common
    .endm
    .macro STUB_ERR n
    .global iron_isr_\n
iron_isr_\n:
    push \n
    jmp iron_isr_common
    .endm

    .section .text
    .irp n, 0,1,2,3,4,5,6,7,9,15,16,18,19,20,22,23,24,25,26,27,28,31,32,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,255
    STUB_NOERR \n
    .endr
    .irp n, 8,10,11,12,13,14,17,21,29,30
    STUB_ERR \n
    .endr

iron_isr_common:
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    cld
    call iron_interrupt
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    add rsp, 16
    iretq

    .section .rodata
    .balign 8
    .global iron_isr_table
iron_isr_table:
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,255
    .quad \n, iron_isr_\n
    .endr
    .global iron_isr_table_end
iron_isr_table_end:
"#
);

unsafe extern "C" {
    static iron_isr_table: [u64; 0];
    static iron_isr_table_end: [u64; 0];
}

#[repr(C, packed)]
struct DescriptorPointer {
    limit: u16,
    base: u64,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    attributes: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

const MISSING: IdtEntry = IdtEntry {
    offset_low: 0,
    selector: 0,
    ist: 0,
    attributes: 0,
    offset_mid: 0,
    offset_high: 0,
    reserved: 0,
};

#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

#[repr(C, align(16))]
struct Stack([u8; IST_STACK_SIZE]);

static mut IDT: [IdtEntry; 256] = [MISSING; 256];
static mut TSS: Tss = Tss {
    reserved0: 0,
    rsp: [0; 3],
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    iomap_base: size_of::<Tss>() as u16,
};
static mut GDT: [u64; 7] = [
    0,
    0x00af_9a00_0000_ffff, // 0x08: kernel 64-bit code
    0x00cf_9200_0000_ffff, // 0x10: kernel data
    0x00cf_f200_0000_ffff, // 0x18: user data (DPL 3)
    0x00af_fa00_0000_ffff, // 0x20: user 64-bit code (DPL 3)
    0,                     // 0x28: TSS low
    0,                     // 0x30: TSS high
];
static mut IST_STACKS: [Stack; 3] = [const { Stack([0; IST_STACK_SIZE]) }; 3];

/// Vector -> IST index (1-based; 0 = current stack).
const fn ist_for(vector: u8) -> u8 {
    match vector {
        2 => 1,  // NMI
        8 => 2,  // double fault
        18 => 3, // machine check
        _ => 0,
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

fn lapic_write(register: u32, value: u32) {
    let base = LAPIC.load(Ordering::Relaxed);
    // SAFETY: uncached LAPIC mapping created in `init`.
    unsafe { ((base + register as u64) as *mut u32).write_volatile(value) };
}

fn lapic_read(register: u32) -> u32 {
    let base = LAPIC.load(Ordering::Relaxed);
    // SAFETY: as above.
    unsafe { ((base + register as u64) as *const u32).read_volatile() }
}

fn load_gdt_and_tss() {
    // SAFETY: early boot, single CPU; the tables are static and live forever.
    unsafe {
        let tss = &raw mut TSS;
        let stacks = &raw mut IST_STACKS;
        for index in 0..3 {
            let top = (&raw mut (*stacks)[index]) as u64 + IST_STACK_SIZE as u64;
            (*tss).ist[index] = top;
        }
        let base = tss as u64;
        let limit = (size_of::<Tss>() - 1) as u64;
        let gdt = &raw mut GDT;
        (*gdt)[5] = (limit & 0xffff)
            | ((base & 0xff_ffff) << 16)
            | (0x89 << 40) // present, 64-bit available TSS
            | (((limit >> 16) & 0xf) << 48)
            | (((base >> 24) & 0xff) << 56);
        (*gdt)[6] = base >> 32;
        let pointer = DescriptorPointer {
            limit: (size_of::<[u64; 7]>() - 1) as u16,
            base: gdt as u64,
        };
        asm!("lgdt [{}]", in(reg) &pointer, options(readonly, nostack));
        // The kernel code selector changes (0x18 -> 0x08): reload CS with a
        // far return, then the data segments.
        asm!(
            "push {code}",
            "lea {scratch}, [rip + 2f]",
            "push {scratch}",
            "retfq",
            "2:",
            "mov ss, {data:x}",
            "mov ds, {data:x}",
            "mov es, {data:x}",
            code = in(reg) KERNEL_CODE as u64,
            data = in(reg) KERNEL_DATA as u64,
            scratch = out(reg) _,
        );
        asm!("ltr {0:x}", in(reg) TSS_SELECTOR, options(nomem, nostack));
    }
}

fn load_idt() {
    // SAFETY: early boot; the stub table is generated by the assembly above.
    unsafe {
        let start = (&raw const iron_isr_table).cast::<[u64; 2]>();
        let end = (&raw const iron_isr_table_end).cast::<[u64; 2]>();
        let count = end.offset_from(start) as usize;
        let idt = &raw mut IDT;
        for index in 0..count {
            let [vector, handler] = start.add(index).read();
            (*idt)[vector as usize] = IdtEntry {
                offset_low: handler as u16,
                selector: KERNEL_CODE,
                ist: ist_for(vector as u8),
                attributes: 0x8e, // present, ring 0, 64-bit interrupt gate
                offset_mid: (handler >> 16) as u16,
                offset_high: (handler >> 32) as u32,
                reserved: 0,
            };
        }
        let pointer = DescriptorPointer {
            limit: (size_of::<[IdtEntry; 256]>() - 1) as u16,
            base: idt as u64,
        };
        asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack));
    }
}

/// Console input through the legacy PIC (virtual-wire mode via LINT0, which
/// works on every PC and in QEMU): IRQ 1 keyboard, IRQ 4 COM1.
pub fn enable_console_interrupts() {
    lapic_write(0x350, 0x700); // LVT LINT0: ExtINT, unmasked
    iron_core::pic::unmask_console();
}

/// Masks every IOAPIC entry the firmware left: only the legacy PIC and the
/// Local APIC are used.
fn mask_ioapics() -> Result<(), &'static str> {
    let Some(acpi) = iron_core::power::acpi() else {
        return Ok(());
    };
    for base in acpi.ioapics.into_iter().filter(|&base| base != 0) {
        let base = u64::from(base);
        let registers = mm::HHDM_BASE + base;
        // PWT | PCD: uncached. May already be mapped.
        mm::map_4k(registers, base, (1 << 1) | (1 << 3) | (1 << 4) | (1 << 63)).or_else(
            |error| {
                if mm::translate(registers) == Some(base) {
                    Ok(())
                } else {
                    Err(error)
                }
            },
        )?;
        let select = registers as *mut u32;
        let window = (registers + 0x10) as *mut u32;
        // SAFETY: the IOAPIC's index and data registers, mapped above.
        unsafe {
            select.write_volatile(1);
            let last = (window.read_volatile() >> 16) & 0xff;
            for entry in 0..=last {
                select.write_volatile(0x10 + 2 * entry);
                window.write_volatile(1 << 16);
            }
        }
    }
    Ok(())
}

/// `pic::calibrate` against the ACPI timer, for machines without a PIT.
fn calibrate_pm_timer() -> (u32, u64) {
    let Some(port) = iron_core::power::acpi().map(|acpi| acpi.pm_timer) else {
        return (0, 0);
    };
    if port == 0 {
        return (0, 0);
    }
    // SAFETY: the FADT's timer port; reading has no side effects. 24 bits.
    let now = || unsafe { iron_core::port::inl(port) } & 0x00ff_ffff;
    lapic_write(0x3e0, 0x3);
    lapic_write(0x380, u32::MAX);
    let (start, tsc_start) = (now(), pic::rdtsc());
    while (now().wrapping_sub(start) & 0x00ff_ffff) < 35_795 {
        if pic::rdtsc() - tsc_start > 2_000_000_000 {
            lapic_write(0x380, 0);
            return (0, 0);
        }
    }
    let result = (u32::MAX - lapic_read(0x390), pic::rdtsc() - tsc_start);
    lapic_write(0x380, 0);
    result
}

pub fn init() -> Result<(), &'static str> {
    load_gdt_and_tss();
    load_idt();
    pic::mask_legacy_pics();
    mask_ioapics()?;
    serial::write_str("[OK] GDT+TSS (IST for NMI, #DF, #MC) and IDT (exceptions 0-31) loaded\n");

    // Breakpoint must come back: proves the IDT, stubs and iretq path.
    // SAFETY: int3 is handled by the stub table loaded above.
    unsafe { asm!("int3", options(nomem, nostack)) };
    if BREAKPOINTS.load(Ordering::Relaxed) != 1 {
        return Err("breakpoint exception did not return");
    }
    serial::write_str("[OK] Exception path verified: #BP handled and returned\n");

    // SAFETY: CPUID is architectural.
    if core::arch::x86_64::__cpuid(1).edx & (1 << 9) == 0 {
        return Err("CPU without a Local APIC");
    }
    // UEFI may hand over in x2APIC mode, where the MMIO registers do not work:
    // disable the APIC and re-enable it as xAPIC.
    let apic = rdmsr(0x1b);
    if apic & (1 << 10) != 0 {
        for value in [apic & !(3 << 10), (apic & !(1 << 10)) | (1 << 11)] {
            // SAFETY: documented x2APIC to xAPIC transition, interrupts off.
            unsafe {
                asm!("wrmsr", in("ecx") 0x1bu32, in("eax") value as u32,
                    in("edx") (value >> 32) as u32, options(nostack));
            }
        }
    }
    let base = apic & 0x000f_ffff_ffff_f000;
    let virtual_base = mm::HHDM_BASE + base;
    const PWT: u64 = 1 << 3;
    const PCD: u64 = 1 << 4;
    mm::map_4k(virtual_base, base, (1 << 1) | PWT | PCD | (1 << 63)).or_else(|error| {
        if mm::translate(virtual_base) == Some(base) {
            Ok(())
        } else {
            Err(error)
        }
    })?;
    LAPIC.store(virtual_base, Ordering::Relaxed);
    lapic_write(0x80, 0); // task priority: accept everything
    lapic_write(0xf0, 0x100 | SPURIOUS_VECTOR as u32); // enable + spurious vector

    let (mut ticks_10ms, mut tsc_10ms) = pic::calibrate(lapic_write, lapic_read);
    if ticks_10ms == 0 {
        (ticks_10ms, tsc_10ms) = calibrate_pm_timer();
    }
    if ticks_10ms == 0 {
        return Err("LAPIC timer calibration failed");
    }
    TSC_PER_MS.store(tsc_10ms / 10, Ordering::Relaxed);
    TSC_BOOT.store(pic::rdtsc(), Ordering::Relaxed);
    lapic_write(0x3e0, 0x3);
    lapic_write(0x320, TIMER_VECTOR as u32 | (1 << 17)); // periodic
    lapic_write(0x380, (ticks_10ms as u64 * 100 / HZ) as u32);
    // SAFETY: handlers for every vector that can fire are installed.
    unsafe { asm!("sti", options(nomem, nostack)) };

    serial::write_str("[OK] Local APIC at ");
    serial::write_hex64(base);
    serial::write_str(", timer ");
    serial::write_dec(HZ);
    serial::write_str(" Hz (");
    serial::write_dec(ticks_10ms as u64 * 100 / 1000);
    serial::write_str(" kHz after /16); TSC ");
    serial::write_dec(tsc_10ms / 10_000);
    serial::write_str(" MHz\n");

    // The timer must actually tick.
    let start = TICKS.load(Ordering::Relaxed);
    let tsc_start = pic::rdtsc();
    while TICKS.load(Ordering::Relaxed) < start + 5 {
        // Not `hlt`: with a dead timer nothing would wake us.
        core::hint::spin_loop();
        if pic::rdtsc() - tsc_start > tsc_10ms.max(1) * 500 {
            return Err("timer interrupts are not arriving");
        }
    }
    serial::write_str("[OK] Timer interrupts arriving\n");
    Ok(())
}

/// Kernel stack used when the CPU enters ring 0 from user mode.
pub fn set_kernel_stack(top: u64) {
    // SAFETY: single CPU; only the scheduler calls this, interrupts off.
    unsafe { TSS.rsp[0] = top };
}

/// High-resolution time since the timer was calibrated.
pub fn uptime_ns() -> u64 {
    let per_ms = TSC_PER_MS.load(Ordering::Relaxed);
    if per_ms == 0 {
        return 0;
    }
    let elapsed = pic::rdtsc().wrapping_sub(TSC_BOOT.load(Ordering::Relaxed));
    (elapsed as u128 * 1_000_000 / per_ms as u128) as u64
}

pub fn uptime_resolution_ns() -> u64 {
    let per_ms = TSC_PER_MS.load(Ordering::Relaxed);
    if per_ms == 0 {
        return 1_000_000;
    }
    1_000_000u64.div_ceil(per_ms)
}

pub fn uptime_ms() -> u64 {
    TICKS.load(Ordering::Relaxed) * 1000 / HZ
}

pub fn idle() {
    // SAFETY: interrupts are enabled; the next tick or event resumes us.
    unsafe { asm!("sti; hlt", options(nomem, nostack)) };
}

#[unsafe(no_mangle)]
extern "C" fn iron_interrupt(frame: &mut Frame) {
    match frame.vector {
        3 => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
        }
        vector if vector == TIMER_VECTOR as u64 => {
            TICKS.fetch_add(1, Ordering::Relaxed);
            lapic_write(0xb0, 0); // EOI before a possible context switch
            if iron_core::sched::is_initialized() {
                // Charge the tick to user or system time (wait4 rusage).
                if frame.cs & 3 == 3 {
                    iron_core::sched::tick_user();
                } else {
                    iron_core::sched::tick_system();
                }
            }
        }
        vector if vector == SPURIOUS_VECTOR as u64 => {}
        vector if (PIC_BASE as u64..PIC_BASE as u64 + 16).contains(&vector) => {
            pic::legacy_irq((vector - PIC_BASE as u64) as u8);
        }
        vector => fatal(frame, vector),
    }
}

fn fatal(frame: &Frame, vector: u64) {
    if frame.cs & 3 == 3 {
        // A user program faulted: a demand-zero page resumes it, anything else
        // kills the process, never the kernel.
        let address: u64;
        // SAFETY: reading CR2.
        unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack)) };
        if vector == 14 {
            let write = frame.error & 0b10 != 0;
            let execute = frame.error & 0b1_0000 != 0;
            if iron_core::process::handle_user_fault(address, write, execute) {
                return;
            }
        }
        crate::user::kill_current(
            pic::EXCEPTION_NAMES
                .get(vector as usize)
                .copied()
                .unwrap_or("unexpected interrupt"),
            frame.rip,
            if vector == 14 { Some(address) } else { None },
            if vector == 14 || vector == 13 {
                139
            } else {
                132
            },
        );
    }
    serial::write_str("\n[EXCEPTION] ");
    serial::write_str(
        pic::EXCEPTION_NAMES
            .get(vector as usize)
            .copied()
            .unwrap_or("unexpected interrupt"),
    );
    serial::write_str(" (vector ");
    serial::write_dec(vector);
    serial::write_str(", error ");
    serial::write_hex64(frame.error);
    serial::write_str(")\n");
    if vector == 14 {
        let address: u64;
        // SAFETY: reading CR2 has no side effects.
        unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack)) };
        serial::write_str("  faulting address (CR2) ");
        serial::write_hex64(address);
        serial::write_str(if frame.error & 1 == 0 {
            " not present"
        } else {
            " protection"
        });
        serial::write_str(if frame.error & 2 != 0 {
            ", write"
        } else {
            ", read"
        });
        serial::write_str(if frame.error & 16 != 0 {
            ", instruction fetch\n"
        } else {
            "\n"
        });
    }
    let registers = [
        ("RIP", frame.rip),
        ("RSP", frame.rsp),
        ("RFLAGS", frame.rflags),
        ("CS", frame.cs),
        ("SS", frame.ss),
        ("RAX", frame.rax),
        ("RBX", frame.rbx),
        ("RCX", frame.rcx),
        ("RDX", frame.rdx),
        ("RSI", frame.rsi),
        ("RDI", frame.rdi),
        ("RBP", frame.rbp),
        ("R8", frame.r8),
        ("R9", frame.r9),
        ("R10", frame.r10),
        ("R11", frame.r11),
        ("R12", frame.r12),
        ("R13", frame.r13),
        ("R14", frame.r14),
        ("R15", frame.r15),
    ];
    for (index, (name, value)) in registers.iter().enumerate() {
        serial::write_str("  ");
        serial::write_str(name);
        serial::write_str("=");
        serial::write_hex64(*value);
        if index % 3 == 2 {
            serial::write_str("\n");
        }
    }
    serial::write_str("\n[HALTED] Kernel stopped after an unrecoverable exception\n");
    loop {
        // SAFETY: stop this CPU for good.
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

/// Deliberately triggers an exception (diagnostics / tests).
pub fn trigger(kind: &str) -> bool {
    match kind {
        "pf" => {
            // Canonical lower-half address that is never mapped.
            let pointer = 0x0000_7fff_dead_0000u64 as *const u64;
            // SAFETY: intentionally faults; the handler halts.
            unsafe { pointer.read_volatile() };
            true
        }
        "ud" => {
            // SAFETY: intentionally faults.
            unsafe { asm!("ud2", options(nomem, nostack)) };
            true
        }
        "de" => {
            let zero = core::hint::black_box(0u64);
            // SAFETY: intentional #DE through the hardware divider.
            unsafe {
                asm!("div {0}", in(reg) zero, inout("rax") 1u64 => _, inout("rdx") 0u64 => _, options(nomem, nostack))
            };
            true
        }
        "df" => {
            // Unmapped stack: the #PF cannot push its frame, so the CPU
            // raises #DF, which only works because it runs on IST stack 2.
            // SAFETY: intentionally faults; the handler halts.
            unsafe {
                asm!("mov rsp, {0}", "push rax", in(reg) 0x0000_7fff_dead_1000u64, options(noreturn));
            }
        }
        "bp" => {
            // SAFETY: handled and returns.
            unsafe { asm!("int3", options(nomem, nostack)) };
            serial::write_str("Breakpoint handled; execution continued\n");
            true
        }
        _ => false,
    }
}
