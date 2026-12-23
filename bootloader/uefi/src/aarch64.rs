//! Enters the AArch64 kernel as it expects: MMU and caches off, DTB in x0.

use super::Firmware;
use crate::efi::DEVICE_TREE;
use crate::elf::Image;

pub const MACHINE: u16 = 183;
pub const ALLOWED: core::ops::Range<u64> = 0x4000_0000..0x1_0000_0000;

/// Writes a range back to memory, visible once the caches are off.
fn clean(start: u64, end: u64) {
    let ctr: u64;
    // SAFETY: reading the cache type register.
    unsafe { core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr) };
    let line = 4u64 << ((ctr >> 16) & 0xf);
    let mut at = start & !(line - 1);
    while at < end {
        // SAFETY: cache maintenance on mapped memory.
        unsafe { core::arch::asm!("dc civac, {}", in(reg) at) };
        at += line;
    }
}

pub fn start(firmware: &Firmware, kernel: &Image) -> Result<(), &'static str> {
    let dtb = firmware
        .configuration(&DEVICE_TREE)
        .ok_or("the firmware gives no device tree (ACPI-only is not supported)")?;
    // SAFETY: a flattened device tree starts with magic and total size, big endian.
    let (magic, size) = unsafe {
        (
            u32::from_be(dtb.cast::<u32>().read_unaligned()),
            u32::from_be(dtb.add(4).cast::<u32>().read_unaligned()),
        )
    };
    if magic != 0xd00d_feed || size > 2 << 20 {
        return Err("invalid device tree");
    }
    let mut map = firmware.map_buffer()?;
    firmware.exit_boot_services(&mut map)?;
    // SAFETY: interrupts off before the firmware's vectors stop being valid.
    unsafe { core::arch::asm!("msr daifset, #0xf") };
    clean(kernel.start, kernel.end);
    clean(dtb as u64, dtb as u64 + u64::from(size));
    // SAFETY: UEFI maps memory 1:1, so this code keeps running with the MMU off.
    // The stack is not touched between disabling the caches and the jump.
    unsafe {
        core::arch::asm!(
            "dsb sy",
            "mrs x9, CurrentEL",
            "cmp x9, #0x8",
            "b.ne 1f",
            "mrs x9, sctlr_el2",
            "bic x9, x9, #0x1", // MMU
            "bic x9, x9, #0x1000", // instruction cache
            "bic x9, x9, #0x4",
            "msr sctlr_el2, x9",
            "b 2f",
            "1:",
            "mrs x9, sctlr_el1",
            "bic x9, x9, #0x1",
            "bic x9, x9, #0x4",
            "bic x9, x9, #0x1000",
            "msr sctlr_el1, x9",
            "2:",
            "isb",
            "ic iallu",
            "dsb sy",
            "isb",
            "br x10",
            in("x0") dtb,
            in("x10") kernel.entry,
            options(noreturn),
        )
    }
}
