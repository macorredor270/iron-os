//! x86 32-bit exceptions, interrupts and timer.
//!
//! - GDT with ring 0/3 segments, a TLS segment and two TSSs: the main one
//!   (ESP0 for traps from user mode) and a double-fault TSS reached through
//!   a task gate, so #DF runs on a fresh stack even when ESP is corrupt.
//! - IDT with every CPU exception (0-31), the Local APIC timer, spurious
//!   vectors and `int 0x80` (Linux i386 syscalls, callable from ring 3).
//!   Kernel faults print a register dump and halt; user faults kill the
//!   process; #BP returns.
//! - Legacy 8259 PICs remapped to 0xE0-0xEF and fully masked.
//! - Local APIC timer at `HZ`, calibrated against PIT channel 2.

use crate::{mm, put_dec, put_hex, puts};
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const HZ: u64 = 100;
const TIMER_VECTOR: u32 = 0x20;
const SPURIOUS_VECTOR: u32 = 0xff;
const PIC_BASE: u8 = 0xe0;
const SYSCALL_VECTOR: u32 = 0x80;
const KERNEL_CODE: u16 = 0x08;
const KERNEL_DATA: u16 = 0x10;
const MAIN_TSS: u16 = 0x18;
const DOUBLE_FAULT_TSS: u16 = 0x20;
pub const USER_CODE: u16 = 0x28 | 3;
pub const USER_DATA: u16 = 0x30 | 3;
/// GDT index of the TLS segment (`set_thread_area`); selector 0x3b.
pub const TLS_ENTRY: u32 = 7;
const GDT_ENTRIES: usize = 8;
const DOUBLE_FAULT_STACK: usize = 16 * 1024;

static TICKS: AtomicU64 = AtomicU64::new(0);
static BREAKPOINTS: AtomicU32 = AtomicU32::new(0);
static LAPIC: AtomicU32 = AtomicU32::new(0);
static TSC_PER_MS: AtomicU64 = AtomicU64::new(0);
static TSC_BOOT: AtomicU64 = AtomicU64::new(0);

/// Registers saved by the stubs (`pushad` order, lowest address first).
/// `user_esp`/`user_ss` exist only when the CPU came from ring 3.
#[repr(C)]
pub struct Frame {
    pub edi: u32,
    pub esi: u32,
    pub ebp: u32,
    esp: u32,
    pub ebx: u32,
    pub edx: u32,
    pub ecx: u32,
    pub eax: u32,
    pub gs: u32,
    pub fs: u32,
    pub es: u32,
    pub ds: u32,
    vector: u32,
    error: u32,
    pub eip: u32,
    cs: u32,
    pub eflags: u32,
    pub user_esp: u32,
    user_ss: u32,
}

global_asm!(
    r#"
    .macro STUB_NOERR n
iron32_isr_\n:
    push 0
    push \n
    jmp iron32_isr_common
    .endm
    .macro STUB_ERR n
iron32_isr_\n:
    push \n
    jmp iron32_isr_common
    .endm

    .section .text
    .irp n, 0,1,2,3,4,5,6,7,9,15,16,18,19,20,22,23,24,25,26,27,28,31,32,128,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,255
    STUB_NOERR \n
    .endr
    .irp n, 10,11,12,13,14,17,21,29,30
    STUB_ERR \n
    .endr

iron32_isr_common:
    /* 32-bit segment pushes/pops as raw opcodes: the Intel-syntax mnemonics
       assemble to 16-bit forms (0x66 prefix) here. */
    .byte 0x1e                   /* push ds */
    .byte 0x06                   /* push es */
    .byte 0x0f, 0xa0             /* push fs */
    .byte 0x0f, 0xa8             /* push gs */
    pushad
    mov ax, {kernel_data}
    mov ds, ax
    mov es, ax
    mov ebp, esp
    and esp, -16                 /* the i686 Rust ABI expects 16-byte alignment */
    sub esp, 512                 /* Rust uses SSE2: save the interrupted x87/SSE state */
    fxsave [esp]
    sub esp, 12
    push ebp
    cld
    call iron32_interrupt
    add esp, 16
    fxrstor [esp]
    mov esp, ebp
    popad
    .byte 0x0f, 0xa9             /* pop gs: reloads the per-process TLS descriptor */
    .byte 0x0f, 0xa1             /* pop fs */
    .byte 0x07                   /* pop es */
    .byte 0x1f                   /* pop ds */
    add esp, 8
    iretd

    /* Double fault: entered by a hardware task switch on its own stack. */
    .global iron32_double_fault_entry
iron32_double_fault_entry:
    and esp, -16
    call iron32_double_fault
2:  cli
    hlt
    jmp 2b

    .section .rodata
    .balign 4
    .global iron32_isr_table
iron32_isr_table:
    .irp n, 0,1,2,3,4,5,6,7,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,128,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,255
    .long \n, iron32_isr_\n
    .endr
    .global iron32_isr_table_end
iron32_isr_table_end:
"#,
    kernel_data = const KERNEL_DATA,
);

unsafe extern "C" {
    static iron32_isr_table: [u32; 0];
    static iron32_isr_table_end: [u32; 0];
    fn iron32_double_fault_entry();
}

#[repr(C, packed)]
struct DescriptorPointer {
    limit: u16,
    base: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    zero: u8,
    attributes: u8,
    offset_high: u16,
}

const MISSING: IdtEntry = IdtEntry {
    offset_low: 0,
    selector: 0,
    zero: 0,
    attributes: 0,
    offset_high: 0,
};

/// 32-bit TSS as 26 dwords (+ I/O map base in the last word).
#[repr(C, align(16))]
struct Tss([u32; 26]);

#[repr(C, align(16))]
struct Stack([u8; DOUBLE_FAULT_STACK]);

static mut IDT: [IdtEntry; 256] = [MISSING; 256];
static mut GDT: [u64; GDT_ENTRIES] = [
    0,
    0x00cf_9a00_0000_ffff, // 0x08: ring-0 code
    0x00cf_9200_0000_ffff, // 0x10: ring-0 data
    0,                     // 0x18: main TSS
    0,                     // 0x20: double-fault TSS
    0x00cf_fa00_0000_ffff, // 0x28: ring-3 code
    0x00cf_f200_0000_ffff, // 0x30: ring-3 data
    0x00cf_f200_0000_ffff, // 0x38: ring-3 TLS data (base set per process)
];
static mut MAIN: Tss = Tss([0; 26]);
static mut DOUBLE_FAULT: Tss = Tss([0; 26]);
static mut DOUBLE_FAULT_STACK_MEMORY: Stack = Stack([0; DOUBLE_FAULT_STACK]);

unsafe fn outb(port: u16, value: u8) {
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags))
    };
}

unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags))
    };
    value
}

fn rdtsc() -> u64 {
    // SAFETY: every SSE2-era CPU has RDTSC.
    unsafe { core::arch::x86::_rdtsc() }
}

fn lapic_write(register: u32, value: u32) {
    // SAFETY: uncached identity mapping created in `init`.
    unsafe { ((LAPIC.load(Ordering::Relaxed) + register) as *mut u32).write_volatile(value) };
}

fn lapic_read(register: u32) -> u32 {
    // SAFETY: as above.
    unsafe { ((LAPIC.load(Ordering::Relaxed) + register) as *const u32).read_volatile() }
}

const fn tss_descriptor(base: u32) -> u64 {
    let limit = (size_of::<Tss>() - 1) as u64;
    let base = base as u64;
    (limit & 0xffff)
        | ((base & 0xff_ffff) << 16)
        | (0x89 << 40) // present, 32-bit available TSS
        | (((limit >> 16) & 0xf) << 48)
        | (((base >> 24) & 0xff) << 56)
}

fn load_gdt_and_tasks() {
    // SAFETY: early boot, one CPU; static tables live forever.
    unsafe {
        let main = &raw mut MAIN;
        let double_fault = &raw mut DOUBLE_FAULT;
        (*main).0[25] = (size_of::<Tss>() as u32) << 16; // no I/O bitmap
        (*main).0[2] = KERNEL_DATA as u32; // SS0
        let stack_top = (&raw mut DOUBLE_FAULT_STACK_MEMORY) as u32 + DOUBLE_FAULT_STACK as u32;
        let fields = &mut (*double_fault).0;
        fields[7] = mm::page_directory(); // CR3
        fields[8] = iron32_double_fault_entry as *const () as usize as u32; // EIP
        fields[9] = 0x2; // EFLAGS: interrupts off
        fields[14] = stack_top; // ESP
        fields[18] = KERNEL_DATA as u32; // ES
        fields[19] = KERNEL_CODE as u32; // CS
        fields[20] = KERNEL_DATA as u32; // SS
        fields[21] = KERNEL_DATA as u32; // DS
        fields[22] = KERNEL_DATA as u32; // FS
        fields[23] = KERNEL_DATA as u32; // GS
        fields[25] = (size_of::<Tss>() as u32) << 16;

        let gdt = &raw mut GDT;
        (*gdt)[3] = tss_descriptor(main as u32);
        (*gdt)[4] = tss_descriptor(double_fault as u32);
        let pointer = DescriptorPointer {
            limit: (size_of::<[u64; GDT_ENTRIES]>() - 1) as u16,
            base: gdt as u32,
        };
        // Same code/data selectors as the boot GDT: no segment reload needed.
        asm!("lgdt [{}]", in(reg) &pointer, options(readonly, nostack));
        asm!("ltr {0:x}", in(reg) MAIN_TSS, options(nomem, nostack));
    }
}

fn load_idt() {
    // SAFETY: early boot; the stub table is generated by the assembly above.
    unsafe {
        let start = (&raw const iron32_isr_table).cast::<[u32; 2]>();
        let end = (&raw const iron32_isr_table_end).cast::<[u32; 2]>();
        let idt = &raw mut IDT;
        for index in 0..end.offset_from(start) as usize {
            let [vector, handler] = start.add(index).read();
            (*idt)[vector as usize] = IdtEntry {
                offset_low: handler as u16,
                selector: KERNEL_CODE,
                zero: 0,
                attributes: 0x8e, // present, ring 0, 32-bit interrupt gate
                offset_high: (handler >> 16) as u16,
            };
        }
        // int 0x80 is the only gate user code may invoke.
        (*idt)[SYSCALL_VECTOR as usize].attributes = 0xee;
        // #DF: task gate to the double-fault TSS.
        (*idt)[8] = IdtEntry {
            offset_low: 0,
            selector: DOUBLE_FAULT_TSS,
            zero: 0,
            attributes: 0x85,
            offset_high: 0,
        };
        let pointer = DescriptorPointer {
            limit: (size_of::<[IdtEntry; 256]>() - 1) as u16,
            base: idt as u32,
        };
        asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack));
    }
}

fn mask_legacy_pics() {
    // SAFETY: standard 8259 initialization, then mask everything.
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

/// Console input through the legacy PIC (virtual-wire mode via LINT0):
/// IRQ 1 keyboard, IRQ 4 COM1.
pub fn enable_console_interrupts() {
    iron_core::pc::x86::enable_input_interrupts();
    lapic_write(0x350, 0x700); // LVT LINT0: ExtINT, unmasked
    // SAFETY: unmask IRQ 1 and IRQ 4 on the master PIC; the slave stays masked.
    unsafe { outb(0x21, !((1 << 1) | (1 << 4))) };
}

/// B7: PS/2 mouse on IRQ 12 (slave PIC line 4, through the IRQ 2 cascade).
/// The 8042 is set up with the keyboard IRQ masked so that its answers are
/// not taken by the keyboard handler.
pub fn enable_mouse() -> bool {
    // SAFETY: PIC mask registers.
    unsafe { outb(0x21, 0xff) };
    let ok = iron_core::fb::x86::ps2_mouse_init();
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

fn legacy_irq(irq: u8) {
    use iron_core::{pc::x86, tty};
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
        12 => iron_core::fb::x86::ps2_mouse_interrupt(),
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

fn calibrate() -> (u32, u64) {
    const PIT_HZ: u64 = 1_193_182;
    let count = (PIT_HZ / 100) as u16;
    // SAFETY: PIT channel 2 gated through port 0x61; speaker kept off.
    unsafe {
        outb(0x61, (inb(0x61) & 0xfd) | 0x01);
        outb(0x43, 0xb0);
        outb(0x42, count as u8);
        outb(0x42, (count >> 8) as u8);
        let gate = inb(0x61) & 0xfe;
        outb(0x61, gate);
        lapic_write(0x3e0, 0x3);
        lapic_write(0x380, u32::MAX);
        let tsc_start = rdtsc();
        outb(0x61, gate | 1);
        while inb(0x61) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        let tsc_end = rdtsc();
        let ticks = u32::MAX - lapic_read(0x390);
        lapic_write(0x380, 0);
        (ticks, tsc_end - tsc_start)
    }
}

pub fn init() -> Result<(), &'static str> {
    load_gdt_and_tasks();
    load_idt();
    mask_legacy_pics();
    puts("[OK] GDT+TSS (task gate for #DF) and IDT (exceptions 0-31) loaded\n");

    // SAFETY: handled by the stub table loaded above.
    unsafe { asm!("int3", options(nomem, nostack)) };
    if BREAKPOINTS.load(Ordering::Relaxed) != 1 {
        return Err("breakpoint exception did not return");
    }
    puts("[OK] Exception path verified: #BP handled and returned\n");

    if core::arch::x86::__cpuid(1).edx & (1 << 9) == 0 {
        return Err("CPU without a Local APIC");
    }
    let (low, _high): (u32, u32);
    // SAFETY: IA32_APIC_BASE.
    unsafe {
        asm!("rdmsr", in("ecx") 0x1bu32, out("eax") low, out("edx") _high, options(nomem, nostack))
    };
    let base = low & 0xffff_f000;
    const PWT: u32 = 1 << 3;
    const PCD: u32 = 1 << 4;
    mm::map_4k(mm::LAPIC_VIRTUAL, base, mm::WRITABLE | PWT | PCD)?;
    LAPIC.store(mm::LAPIC_VIRTUAL, Ordering::Relaxed);
    lapic_write(0x80, 0);
    lapic_write(0xf0, 0x100 | SPURIOUS_VECTOR);

    let (ticks_10ms, tsc_10ms) = calibrate();
    if ticks_10ms == 0 {
        return Err("LAPIC timer calibration failed");
    }
    TSC_PER_MS.store((tsc_10ms / 10).max(1), Ordering::Relaxed);
    TSC_BOOT.store(rdtsc(), Ordering::Relaxed);
    lapic_write(0x3e0, 0x3);
    lapic_write(0x320, TIMER_VECTOR | (1 << 17));
    lapic_write(0x380, (ticks_10ms as u64 * 100 / HZ) as u32);
    // SAFETY: every vector that can fire has a handler.
    unsafe { asm!("sti", options(nomem, nostack)) };

    puts("[OK] Local APIC at ");
    put_hex(base as u64);
    puts(", timer ");
    put_dec(HZ);
    puts(" Hz; TSC ");
    put_dec(tsc_10ms / 10_000);
    puts(" MHz\n");

    let start = TICKS.load(Ordering::Relaxed);
    let tsc_start = rdtsc();
    while TICKS.load(Ordering::Relaxed) < start + 5 {
        // SAFETY: interrupts enabled; the timer wakes us.
        unsafe { asm!("hlt", options(nomem, nostack)) };
        if rdtsc() - tsc_start > tsc_10ms.max(1) * 500 {
            return Err("timer interrupts are not arriving");
        }
    }
    puts("[OK] Timer interrupts arriving\n");
    Ok(())
}

/// Kernel stack used when the CPU enters ring 0 from user mode.
pub fn set_kernel_stack(top: u32) {
    // SAFETY: single CPU; ESP0 is read by the CPU only on privilege changes.
    unsafe { (*(&raw mut MAIN)).0[1] = top };
}

/// Installs the TLS segment base of the running process (GDT entry 7).
pub fn set_tls_base(base: u32) {
    let base = base as u64;
    let descriptor =
        0x00cf_f200_0000_ffffu64 | ((base & 0xff_ffff) << 16) | (((base >> 24) & 0xff) << 56);
    // SAFETY: single CPU; the descriptor is reloaded when GS is.
    unsafe { (*(&raw mut GDT))[TLS_ENTRY as usize] = descriptor };
}

/// Nanoseconds since the timer started (TSC-based between ticks).
pub fn uptime_ns() -> u64 {
    let per_ms = TSC_PER_MS.load(Ordering::Relaxed);
    if per_ms == 0 {
        return 0;
    }
    let elapsed = rdtsc().wrapping_sub(TSC_BOOT.load(Ordering::Relaxed));
    (elapsed / per_ms) * 1_000_000 + (elapsed % per_ms) * 1_000_000 / per_ms
}

pub fn uptime_resolution_ns() -> u64 {
    let per_ms = TSC_PER_MS.load(Ordering::Relaxed);
    if per_ms == 0 {
        return 1_000_000;
    }
    (1_000_000u64 + per_ms - 1) / per_ms
}

pub fn uptime_ms() -> u64 {
    TICKS.load(Ordering::Relaxed) * 1000 / HZ
}

pub fn idle() {
    // SAFETY: interrupts enabled; the next tick resumes us.
    unsafe { asm!("sti; hlt", options(nomem, nostack)) };
}

const NAMES: [&str; 32] = [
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

#[unsafe(no_mangle)]
extern "C" fn iron32_interrupt(frame: &mut Frame) {
    match frame.vector {
        3 => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
        }
        TIMER_VECTOR => {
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
        SYSCALL_VECTOR if frame.cs & 3 == 3 => crate::user::syscall(frame),
        SPURIOUS_VECTOR => {}
        vector if (PIC_BASE as u32..PIC_BASE as u32 + 16).contains(&vector) => {
            legacy_irq((vector - PIC_BASE as u32) as u8)
        }
        vector => fatal(frame, vector),
    }
}

fn fatal(frame: &Frame, vector: u32) -> ! {
    if frame.cs & 3 == 3 {
        // A user program faulted: kill it, never the kernel.
        let address: u32;
        // SAFETY: reading CR2.
        unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack)) };
        iron_core::process::kill_current(
            NAMES
                .get(vector as usize)
                .copied()
                .unwrap_or("unexpected interrupt"),
            frame.eip as u64,
            (vector == 14).then_some(address as u64),
            if vector == 14 || vector == 13 {
                139
            } else {
                132
            },
        );
    }
    puts("\n[EXCEPTION] ");
    puts(
        NAMES
            .get(vector as usize)
            .copied()
            .unwrap_or("unexpected interrupt"),
    );
    puts(" (vector ");
    put_dec(vector as u64);
    puts(", error ");
    put_hex(frame.error as u64);
    puts(")\n");
    if vector == 14 {
        let address: u32;
        // SAFETY: reading CR2.
        unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack)) };
        puts("  faulting address (CR2) ");
        put_hex(address as u64);
        puts(if frame.error & 1 == 0 {
            " not present"
        } else {
            " protection"
        });
        puts(if frame.error & 2 != 0 {
            ", write\n"
        } else {
            ", read\n"
        });
    }
    let registers = [
        ("EIP", frame.eip),
        ("CS", frame.cs),
        ("EFLAGS", frame.eflags),
        ("EAX", frame.eax),
        ("EBX", frame.ebx),
        ("ECX", frame.ecx),
        ("EDX", frame.edx),
        ("ESI", frame.esi),
        ("EDI", frame.edi),
        ("EBP", frame.ebp),
        ("ESP", frame.esp),
    ];
    for (index, (name, value)) in registers.iter().enumerate() {
        puts("  ");
        puts(name);
        puts("=");
        put_hex(*value as u64);
        if index % 3 == 2 {
            puts("\n");
        }
    }
    puts("\n[HALTED] Kernel stopped after an unrecoverable exception\n");
    loop {
        // SAFETY: stop for good.
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

#[unsafe(no_mangle)]
extern "C" fn iron32_double_fault() -> ! {
    // SAFETY: the CPU saved the faulting task's state in the main TSS.
    let (eip, esp) = unsafe {
        let main = &raw const MAIN;
        ((*main).0[8], (*main).0[14])
    };
    puts("\n[EXCEPTION] #DF double fault (vector 8, handled by task gate)\n  EIP=");
    put_hex(eip as u64);
    puts("  ESP=");
    put_hex(esp as u64);
    puts("\n[HALTED] Kernel stopped after an unrecoverable exception\n");
    loop {
        // SAFETY: stop for good.
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

pub fn trigger(kind: &str) -> bool {
    match kind {
        "pf" => {
            // User half: never mapped in the kernel directory.
            let pointer = 0x7000_0000u32 as *const u32;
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
            let zero = core::hint::black_box(0u32);
            // SAFETY: intentional #DE.
            unsafe {
                asm!("div {0}", in(reg) zero, inout("eax") 1u32 => _, inout("edx") 0u32 => _, options(nomem, nostack))
            };
            true
        }
        "df" => {
            // Unmapped stack: #PF cannot push its frame, so #DF follows and
            // the task gate switches to a known-good stack.
            // SAFETY: intentionally faults.
            unsafe { asm!("mov esp, 0x70001000", "push eax", options(noreturn)) };
        }
        "bp" => {
            // SAFETY: handled and returns.
            unsafe { asm!("int3", options(nomem, nostack)) };
            puts("Breakpoint handled; execution continued\n");
            true
        }
        _ => false,
    }
}
