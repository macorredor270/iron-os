#![no_std]
#![no_main]

use core::arch::global_asm;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};
use iron64_kernel_core::MemoryInfo;

mod interrupts;
mod mm;
mod threads;
use core::ptr::{read_volatile, write_volatile};

global_asm!(
    r#"
    .section .text.boot, "ax"
    .global _start
    .type _start, %function
_start:
    msr daifset, #0xf
    // Firmware that follows the Linux boot protocol passes the DTB in x0;
    // keep it in a callee-saved register (eret preserves it).
    mov x19, x0
    // Only the boot CPU continues; secondary cores are parked until SMP exists.
    mrs x0, mpidr_el1
    and x0, x0, #0xff
    cbnz x0, .Lpark
    // QEMU virt and many firmware paths enter at EL2. Normalize to EL1h.
    // EL3 entry is not supported yet and is parked explicitly.
    mrs x0, CurrentEL
    cmp x0, #0xc
    b.eq .Lpark
    cmp x0, #0x8
    b.ne .Lel1_entry
    mov x0, #0x80000000          // HCR_EL2.RW: EL1 is AArch64
    msr hcr_el2, x0
    mov x0, #0x3
    msr cnthctl_el2, x0
    msr cntvoff_el2, xzr
    mov x0, #0x33ff              // CPTR_EL2: do not trap FP/SIMD to EL2
    msr cptr_el2, x0
    adr x0, .Lel1_entry
    msr elr_el2, x0
    mov x0, #0x3c5
    msr spsr_el2, x0
    eret
.Lel1_entry:
    // Known SCTLR_EL1: MMU, caches and alignment checks off, little endian.
    ldr x0, =0x30d00800
    msr sctlr_el1, x0
    // Rust emits FP/SIMD instructions; CPACR_EL1.FPEN=0b11 stops them trapping.
    mov x0, #(3 << 20)
    msr cpacr_el1, x0
    isb
    ldr x0, =__stack_top
    mov sp, x0
    ldr x0, =__bss_start
    ldr x1, =__bss_end
1:
    cmp x0, x1
    b.hs 2f
    str xzr, [x0], #8
    b 1b
2:
    // Identity map with the MMU on. With stage 1 disabled every data access
    // is Device-nGnRnE, where the unaligned accesses LLVM emits would fault.
    // QEMU virt layout: 0-1 GiB devices (PL011, GIC), 1-4 GiB RAM.
    // 4 KiB granule, 39-bit VA (T0SZ=25): the walk starts at level 1 and every
    // entry is a 1 GiB block.
    adrp x0, iron64_l1_table
    add x0, x0, :lo12:iron64_l1_table
    ldr x1, =0x0060000000000401  // 0 GiB: AttrIdx0 Device, AF, UXN|PXN
    str x1, [x0, #0]
    ldr x1, =0x0000000040000705  // 1 GiB: AttrIdx1 Normal, inner shareable, AF
    str x1, [x0, #8]
    ldr x1, =0x0000000080000705
    str x1, [x0, #16]
    ldr x1, =0x00000000c0000705
    str x1, [x0, #24]
    ldr x1, =0xff00              // MAIR: attr0 Device-nGnRnE, attr1 Normal WB
    msr mair_el1, x1
    // TCR: T0SZ=25, inner/outer WB-WA walks, inner shareable, TG0=4K,
    // EPD1 (no TTBR1 walks), IPS=36 bits.
    ldr x1, =0x0000000100803519
    msr tcr_el1, x1
    msr ttbr0_el1, x0
    dsb ish
    tlbi vmalle1
    dsb ish
    isb
    mrs x1, sctlr_el1
    ldr x2, =0x1005              // M | C | I
    orr x1, x1, x2
    bic x1, x1, #0x2             // A: alignment checks off
    msr sctlr_el1, x1
    isb
    mov x0, x19
    bl iron64_aarch64_main
.Lpark:
    wfe
    b .Lpark

    .section .bss.mmu, "aw", %nobits
    .balign 4096
iron64_l1_table:
    .space 4096
"#
);

static INTERRUPTS_READY: AtomicBool = AtomicBool::new(false);

const PL011_BASE: usize = 0x0900_0000;
const UART_DR: usize = PL011_BASE;
const UART_FR: usize = PL011_BASE + 0x18;
const UART_IBRD: usize = PL011_BASE + 0x24;
const UART_FBRD: usize = PL011_BASE + 0x28;
const UART_LCRH: usize = PL011_BASE + 0x2c;
const UART_CR: usize = PL011_BASE + 0x30;
const UART_IMSC: usize = PL011_BASE + 0x38;

#[inline(always)]
unsafe fn mmio_write(address: usize, value: u32) {
    unsafe { write_volatile(address as *mut u32, value) };
}

#[inline(always)]
unsafe fn mmio_read(address: usize) -> u32 {
    unsafe { read_volatile(address as *const u32) }
}

fn uart_init() {
    unsafe {
        mmio_write(UART_CR, 0);
        mmio_write(UART_IBRD, 13);
        mmio_write(UART_FBRD, 1);
        mmio_write(UART_LCRH, (1 << 4) | (3 << 5));
        mmio_write(UART_IMSC, 0);
        mmio_write(UART_CR, (1 << 0) | (1 << 8) | (1 << 9));
    }
}

fn put_byte(byte: u8) {
    unsafe {
        let mut spins = 100_000u32;
        while mmio_read(UART_FR) & (1 << 5) != 0 && spins != 0 {
            spins -= 1;
            core::hint::spin_loop();
        }
        if spins != 0 {
            mmio_write(UART_DR, byte as u32);
        }
    }
}

pub fn puts(text: &str) {
    for byte in text.bytes() {
        if byte == b'\n' {
            put_byte(b'\r');
        }
        put_byte(byte);
    }
}

pub fn put_hex(value: u64) {
    puts("0x");
    for shift in (0..16).rev() {
        let digit = ((value >> (shift * 4)) & 0xf) as u8;
        put_byte(if digit < 10 {
            b'0' + digit
        } else {
            b'A' + digit - 10
        });
    }
}

pub fn put_dec(mut value: u64) {
    let mut digits = [0u8; 20];
    let mut used = 0;
    loop {
        digits[used] = b'0' + (value % 10) as u8;
        used += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for &digit in digits[..used].iter().rev() {
        put_byte(digit);
    }
}

struct Arm64Console;

impl iron64_kernel_core::Console for Arm64Console {
    fn write_byte(&mut self, byte: u8) {
        put_byte(byte);
    }
    fn read_byte(&mut self) -> Option<u8> {
        unsafe {
            if mmio_read(UART_FR) & (1 << 4) == 0 {
                Some(mmio_read(UART_DR) as u8)
            } else {
                None
            }
        }
    }
    fn halt(&mut self) -> ! {
        halt()
    }
    fn idle(&mut self) {
        if INTERRUPTS_READY.load(Ordering::Acquire) {
            interrupts::idle();
        } else {
            core::hint::spin_loop();
        }
    }
    fn uptime_ms(&mut self) -> Option<u64> {
        INTERRUPTS_READY
            .load(Ordering::Acquire)
            .then(interrupts::uptime_ms)
    }
    fn arch_command(&mut self, command: &str, arguments: &str) -> bool {
        match command {
            "fault" => {
                if !interrupts::trigger(arguments) {
                    puts("Usage: fault pf|ud|bp\n");
                }
                true
            }
            _ => false,
        }
    }
    fn memory_info(&mut self) -> Option<MemoryInfo> {
        let usable = mm::usable_bytes();
        if usable == 0 {
            return None;
        }
        let (heap_bytes, heap_used_bytes, heap_free_blocks) = mm::HEAP.stats();
        Some(MemoryInfo {
            usable_bytes: usable,
            free_frame_bytes: mm::free_frame_bytes(),
            heap_bytes,
            heap_used_bytes,
            heap_free_blocks,
        })
    }
}

fn halt() -> ! {
    loop {
        unsafe {
            core::arch::asm!("wfe", options(nomem, nostack));
        }
    }
}

struct Arm64Memory;

impl iron64_kernel_core::memtest::PhysicalMemory for Arm64Memory {
    fn allocate_frame(&self) -> Option<u64> {
        mm::allocate_frame()
    }
    fn free_frame(&self, physical: u64) -> bool {
        mm::free_frame(physical)
    }
    fn free_frame_bytes(&self) -> u64 {
        mm::free_frame_bytes()
    }
    fn phys_to_virt(&self, physical: u64) -> *mut u8 {
        mm::phys_to_virt(physical)
    }
    fn translate(&self, virtual_address: u64) -> Option<u64> {
        mm::translate(virtual_address)
    }
}

#[unsafe(no_mangle)]
extern "C" fn iron64_aarch64_main(dtb_register: u64) -> ! {
    uart_init();
    puts("\n========================================\n");
    puts(" IRON64 | AArch64 kernel\n");
    puts("========================================\n");
    puts("[OK] ARM 64-bit entry reached\n");
    puts("[OK] PL011 UART initialized\n");
    puts("[INFO] QEMU virt bring-up target; Raspberry Pi board support is separate\n");

    match mm::init(dtb_register) {
        Ok(()) => {
            if iron64_kernel_core::memtest::frames(&Arm64Memory)
                && iron64_kernel_core::memtest::heap(&mm::HEAP, 2 * 1024 * 1024)
            {
                puts("[OK] Memory self-test passed (frames, HHDM, page mapper, heap)\n");
            } else {
                puts("[FAIL] Memory self-test failed\n");
            }
        }
        Err(message) => {
            puts("[FAIL] Memory management disabled: ");
            puts(message);
            puts("\n");
        }
    }

    match interrupts::init() {
        Ok(()) => {
            INTERRUPTS_READY.store(true, Ordering::Release);
            threads::init(interrupts::HZ);
            match iron64_kernel_core::sched::self_test(interrupts::uptime_ms) {
                Ok(switches) => {
                    puts(
                        "[OK] Scheduler self-test passed (preemption, FP/SIMD state, sleep, exit; ",
                    );
                    put_dec(switches);
                    puts(" context switches)\n");
                }
                Err(message) => {
                    puts("[FAIL] Scheduler self-test: ");
                    puts(message);
                    puts("\n");
                }
            }
        }
        Err(message) => {
            puts("[FAIL] Interrupts disabled: ");
            puts(message);
            puts("\n");
        }
    }

    puts("[READY] AArch64 bootstrap online\n");
    let mut console = Arm64Console;
    iron64_kernel_core::terminal::run(&mut console, "0.1.0", "aarch64")
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    puts("\n[PANIC] IRON64 stopped");
    if let Some(location) = info.location() {
        puts(" at ");
        puts(location.file());
        puts(":");
        put_dec(location.line() as u64);
    }
    puts("\n");
    halt()
}
