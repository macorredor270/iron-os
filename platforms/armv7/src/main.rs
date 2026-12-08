#![no_std]
#![no_main]

use core::arch::global_asm;
use core::panic::PanicInfo;
use core::ptr::{read_volatile, write_volatile};

global_asm!(
    r#"
    .section .text.boot, "ax"
    .global _start
    .type _start, %function
_start:
    cpsid if
    // Only the boot CPU continues; secondary cores are parked until SMP exists.
    mrc p15, 0, r0, c0, c0, 5
    and r0, r0, #0xff
    cmp r0, #0
    bne 3f
    // HYP-mode entry (virtualization extensions) is not supported yet.
    mrs r0, cpsr
    and r0, r0, #0x1f
    cmp r0, #0x1a
    beq 3f
    ldr sp, =__stack_top
    ldr r0, =__bss_start
    ldr r1, =__bss_end
    mov r2, #0
1:
    cmp r0, r1
    bhs 2f
    str r2, [r0], #4
    b 1b
2:
    // Identity map with the MMU on. With it off, memory is strongly ordered
    // and unaligned accesses fault. Short-descriptor 1 MiB sections:
    // below 1 GiB (QEMU virt devices) -> shareable Device, XN;
    // from 1 GiB (RAM) -> Normal write-back write-allocate, shareable.
    ldr r0, =iron_l1_table
    mov r1, #0
    ldr r3, =0x00000c16          // section | B | XN | AP=0b11 (Device)
    ldr r4, =0x00011c0e          // section | C | B | AP=0b11 | TEX=001 | S
4:
    cmp r1, #0x400               // first 1024 sections = first 1 GiB
    orrlo r2, r3, r1, lsl #20
    orrhs r2, r4, r1, lsl #20
    str r2, [r0, r1, lsl #2]
    add r1, r1, #1
    cmp r1, #0x1000
    blo 4b
    mov r1, #0
    mcr p15, 0, r1, c2, c0, 2    // TTBCR: TTBR0 only, short descriptors
    mcr p15, 0, r0, c2, c0, 0    // TTBR0
    ldr r1, =0x55555555          // DACR: every domain is a client
    mcr p15, 0, r1, c3, c0, 0
    mov r1, #0
    mcr p15, 0, r1, c8, c7, 0    // TLBIALL
    dsb
    isb
    mrc p15, 0, r1, c1, c0, 0
    ldr r2, =0x1005              // M | C | I
    orr r1, r1, r2
    bic r1, r1, #0x2             // A: alignment checks off
    mcr p15, 0, r1, c1, c0, 0
    isb
    bl iron_armv7_main
3:
    wfi
    b 3b

    .section .bss.mmu, "aw", %nobits
    .balign 16384
iron_l1_table:
    .space 16384
"#
);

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
    // SAFETY: the caller of this unsafe fn guarantees `address` is a mapped, 4-byte-aligned
    // PL011 register.
    unsafe { write_volatile(address as *mut u32, value) };
}

#[inline(always)]
unsafe fn mmio_read(address: usize) -> u32 {
    // SAFETY: the caller of this unsafe fn guarantees `address` is a mapped, 4-byte-aligned
    // PL011 register.
    unsafe { read_volatile(address as *const u32) }
}

fn uart_init() {
    // SAFETY: the PL011 UART registers are device memory at the board's fixed base, accessible
    // by the kernel; offsets are valid PL011 registers.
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
    // SAFETY: the PL011 UART registers are device memory at the board's fixed base, accessible
    // by the kernel; offsets are valid PL011 registers.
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

struct Armv7Console;

impl iron_core::Console for Armv7Console {
    fn write_byte(&mut self, byte: u8) {
        put_byte(byte);
    }
    fn read_byte(&mut self) -> Option<u8> {
        // SAFETY: the PL011 UART registers are device memory at the board's fixed base,
        // accessible by the kernel; offsets are valid PL011 registers.
        unsafe {
            if mmio_read(UART_FR) & (1 << 4) == 0 {
                Some(mmio_read(UART_DR) as u8)
            } else {
                None
            }
        }
    }
    fn halt(&mut self) -> ! {
        loop {
            // SAFETY: wfe/wfi only idle the core; no memory or stack is touched.
            unsafe {
                core::arch::asm!("wfi", options(nomem, nostack));
            }
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn iron_armv7_main() -> ! {
    uart_init();
    let mut console = Armv7Console;
    iron_core::terminal::write_str(&mut console, "\n========================================\n");
    iron_core::terminal::write_str(&mut console, " IRON OS | ARMv7 AArch32 kernel\n");
    iron_core::terminal::write_str(&mut console, "========================================\n");
    iron_core::terminal::write_str(&mut console, "[OK] ARM 32-bit entry reached\n");
    iron_core::terminal::write_str(&mut console, "[OK] PL011 UART initialized\n");
    iron_core::terminal::write_str(
        &mut console,
        "[INFO] QEMU virt bring-up target; board support is separate\n",
    );
    iron_core::terminal::write_str(&mut console, "[READY] ARMv7 bootstrap online\n");
    iron_core::terminal::run(&mut console, "0.1.0", "armv7")
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        // SAFETY: wfe/wfi only idle the core; no memory or stack is touched.
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}
