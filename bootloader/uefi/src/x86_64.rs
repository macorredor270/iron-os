//! Leaves long mode and enters the kernel's Multiboot2 32-bit entry point.

use super::{Firmware, MemoryMap, PAGE};
use crate::efi::*;
use crate::elf::Image;
use crate::multiboot2::{BOOTLOADER_MAGIC, Builder, Framebuffer};

pub const MACHINE: u16 = 62;
pub const ALLOWED: core::ops::Range<u64> = 0x10_0000..0x4000_0000;
const INFO_BYTES: u64 = 16 * PAGE;
const LIMIT: u64 = 0xffff_ffff;

// Position independent; copied to an identity-mapped page below 4 GiB.
// In: rdi = kernel entry, rsi = boot information. Interrupts stay off.
core::arch::global_asm!(
    ".globl iron_trampoline",
    ".globl iron_trampoline_gdt",
    ".globl iron_trampoline_gdtr",
    ".globl iron_trampoline_end",
    "iron_trampoline:",
    "cli",
    "cld",
    "lgdt [rip + iron_trampoline_gdtr]",
    "mov ebp, edi",
    "mov ebx, esi",
    "lea rax, [rip + 2f]",
    "push 0x08",
    "push rax",
    "retfq",
    ".code32",
    "2:",
    "mov ax, 0x10",
    "mov ds, ax",
    "mov es, ax",
    "mov fs, ax",
    "mov gs, ax",
    "mov ss, ax",
    "mov eax, cr0",
    "and eax, 0x7ffeffff", // paging and write protect off
    "mov cr0, eax",
    "mov ecx, 0xc0000080", // EFER.LME off
    "rdmsr",
    "and eax, 0xfffffeff",
    "wrmsr",
    "xor eax, eax", // PAE and friends off, only legal with paging off
    "mov cr4, eax",
    "mov eax, {magic}",
    "jmp ebp",
    ".code64",
    ".balign 8",
    "iron_trampoline_gdt:",
    ".quad 0",
    ".quad 0x00cf9a000000ffff",
    ".quad 0x00cf92000000ffff",
    "iron_trampoline_gdtr:",
    ".word 23",
    ".quad 0", // patched with the address of the copy
    "iron_trampoline_end:",
    magic = const BOOTLOADER_MAGIC,
);

unsafe extern "C" {
    static iron_trampoline: u8;
    static iron_trampoline_gdt: u8;
    static iron_trampoline_gdtr: u8;
    static iron_trampoline_end: u8;
}

fn framebuffer(firmware: &Firmware) -> Option<Framebuffer> {
    let mut gop: *mut core::ffi::c_void = core::ptr::null_mut();
    // SAFETY: valid GUID and out pointer.
    let status = unsafe {
        (firmware.boot.locate_protocol)(&GRAPHICS_OUTPUT, core::ptr::null_mut(), &mut gop)
    };
    if status != SUCCESS {
        return None;
    }
    // SAFETY: protocol structures owned by the firmware; the current mode is kept.
    unsafe {
        let mode = &*(*gop.cast::<GraphicsOutput>()).mode;
        let info = &*mode.info;
        (info.format <= 1).then(|| Framebuffer {
            address: mode.framebuffer_base,
            pitch: info.pixels_per_scan_line * 4,
            width: info.width,
            height: info.height,
            rgb: info.format == 0,
        })
    }
}

/// UEFI memory type to Multiboot2 type.
fn kind(uefi: u32) -> u32 {
    match uefi {
        1..=4 | 7 => 1, // loader, boot services and conventional memory
        9 => 3,         // ACPI reclaimable
        10 => 4,        // ACPI NVS
        8 => 5,         // unusable
        _ => 2,
    }
}

fn build_info(
    buffer: &mut [u8],
    map: &MemoryMap,
    screen: Option<Framebuffer>,
    rsdp: Option<(u32, &[u8])>,
) -> Result<(), &'static str> {
    let mut info = Builder::new(buffer);
    info.tag(2, &[b"IRON UEFI loader\0"])?;
    info.memory_map(
        map.descriptors()
            .map(|(uefi, base, pages)| (base, pages * PAGE, kind(uefi))),
    )?;
    if let Some(screen) = screen {
        info.framebuffer(screen)?;
    }
    if let Some((tag, bytes)) = rsdp {
        info.tag(tag, &[bytes])?;
    }
    info.finish();
    Ok(())
}

/// ACPI RSDP as Multiboot2 tag 15 (ACPI 2.0+) or 14 (ACPI 1.0).
fn rsdp(firmware: &Firmware) -> Option<(u32, &'static [u8])> {
    // SAFETY: the firmware's RSDP is 20 bytes, plus a length field from 2.0 on.
    unsafe {
        if let Some(table) = firmware.configuration(&ACPI_20) {
            let length = table.add(20).cast::<u32>().read_unaligned().clamp(36, 4096);
            return Some((15, core::slice::from_raw_parts(table, length as usize)));
        }
        firmware
            .configuration(&ACPI_10)
            .map(|table| (14, core::slice::from_raw_parts(table, 20)))
    }
}

pub fn start(firmware: &Firmware, kernel: &Image) -> Result<(), &'static str> {
    // LoaderCode: firmware may map data pages non-executable.
    let code = firmware.pages(ALLOCATE_MAX_ADDRESS, LOADER_CODE, LIMIT, PAGE)?;
    let info = firmware.pages(ALLOCATE_MAX_ADDRESS, LOADER_DATA, LIMIT, INFO_BYTES)?;
    // SAFETY: the symbols delimit the trampoline; the page is ours.
    unsafe {
        let begin = &raw const iron_trampoline;
        let length = (&raw const iron_trampoline_end).offset_from(begin) as usize;
        let gdt = (&raw const iron_trampoline_gdt).offset_from(begin) as u64;
        let gdtr = (&raw const iron_trampoline_gdtr).offset_from(begin) as usize;
        (code as *mut u8).copy_from_nonoverlapping(begin, length);
        ((code as usize + gdtr + 2) as *mut u64).write_unaligned(code + gdt);
    }
    let screen = framebuffer(firmware);
    let rsdp = rsdp(firmware);
    let mut map = firmware.map_buffer()?;
    firmware.exit_boot_services(&mut map)?;
    // SAFETY: pages allocated above and unused by anyone else.
    let buffer = unsafe { core::slice::from_raw_parts_mut(info as *mut u8, INFO_BYTES as usize) };
    // Boot services are gone: a failure here can only halt.
    if build_info(buffer, &map, screen, rsdp).is_err() {
        loop {
            core::hint::spin_loop();
        }
    }
    // SAFETY: the trampoline is in place, identity mapped, below 4 GiB.
    unsafe {
        let enter: extern "sysv64" fn(u64, u64) -> ! = core::mem::transmute(code as usize);
        enter(kernel.entry, info)
    }
}
