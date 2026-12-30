//! Loads an IRON OS kernel ELF at its physical addresses and enters it through
//! Multiboot2 (32-bit protected mode, EAX = magic, EBX = information), the
//! same contract any Multiboot2 loader uses. The memory map handed over marks
//! the Guardian's own memory as reserved.

use crate::console::puts;
use crate::disk::{self, SECTOR};
use crate::store::{self, Entry};
use crate::{E820, GUARDIAN_BASE, GUARDIAN_SIZE};
use alloc::vec;

const MULTIBOOT2_MAGIC: u32 = 0x36d7_6289;
/// Lowest address a kernel segment may use (below: IVT, BDA, E820 table).
const LOAD_MIN: u64 = 0x1_0000;
const LOADER_NAME: &[u8] = b"IRON Guardian\0";
const INFO_SIZE: usize = 8192;
/// The Multiboot2 information goes in ordinary RAM right above the
/// Guardian: kernels reserve it themselves and reach it through their
/// direct map, which (correctly) leaves the Guardian's reservation out.
const INFO_ADDRESS: u64 = GUARDIAN_BASE + GUARDIAN_SIZE;

pub fn long_mode() -> bool {
    let maximum = core::arch::x86::__cpuid(0x8000_0000).eax;
    maximum >= 0x8000_0001 && core::arch::x86::__cpuid(0x8000_0001).edx & (1 << 29) != 0
}

/// Kernel for this CPU.
pub fn kernel_name() -> &'static str {
    if long_mode() {
        "kernel-x86_64"
    } else {
        "kernel-x86_32"
    }
}

fn active_entry(name: &str) -> Option<Entry> {
    let system = store::read_table(store::SYSTEM_LBA, store::SYSTEM_MAGIC).ok()?;
    store::find(&system, name).cloned()
}

fn protected_entry(name: &str) -> Option<Entry> {
    let zone = store::read_table(store::ZONE_LBA, store::ZONE_MAGIC).ok()?;
    store::find(&zone, name).cloned()
}

/// Boots the active kernel; if it is missing or damaged, the protected copy.
/// Returns only on failure.
pub fn boot_default(memory: &[E820]) -> Result<(), &'static str> {
    let name = kernel_name();
    match active_entry(name).as_ref().map(store::load) {
        Some(Ok(image)) => {
            puts("[guardian] active ");
            puts(name);
            puts(" verified (SHA-256)\n");
            return boot(&image, memory);
        }
        Some(Err(message)) => {
            puts("[guardian] WARNING: active ");
            puts(name);
            puts(": ");
            puts(message);
            puts("\n");
        }
        None => {
            puts("[guardian] WARNING: no active ");
            puts(name);
            puts(" in the system area\n");
        }
    }
    boot_protected(name, memory)
}

/// Boots the known-good copy from the Guardian zone.
pub fn boot_protected(name: &str, memory: &[E820]) -> Result<(), &'static str> {
    let entry = protected_entry(name).ok_or("no protected kernel for this CPU")?;
    let image = store::load(&entry)?;
    puts("[guardian] booting the protected copy of ");
    puts(name);
    puts("\n");
    boot(&image, memory)
}

fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        data.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn u64_at(data: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        data.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

struct Load {
    physical: u64,
    file_offset: u64,
    file_size: u64,
    memory_size: u64,
}

/// Validates the ELF and returns its entry point and loadable segments.
fn parse(image: &[u8]) -> Option<(u32, [Option<Load>; 8])> {
    if image.get(..4)? != b"\x7fELF" || image.get(5) != Some(&1) {
        return None;
    }
    let is_64 = match (image.get(4)?, u16_at(image, 18)?) {
        (1, 3) => false,
        (2, 62) => true,
        _ => return None,
    };
    let (entry, phoff, phentsize, phnum) = if is_64 {
        (
            u64_at(image, 24)?,
            u64_at(image, 32)?,
            u16_at(image, 54)?,
            u16_at(image, 56)?,
        )
    } else {
        (
            u32_at(image, 24)? as u64,
            u32_at(image, 28)? as u64,
            u16_at(image, 42)?,
            u16_at(image, 44)?,
        )
    };
    let mut loads: [Option<Load>; 8] = Default::default();
    let mut used = 0;
    for index in 0..phnum as usize {
        let base = phoff as usize + index * phentsize as usize;
        if u32_at(image, base)? != 1 {
            continue; // not PT_LOAD
        }
        let load = if is_64 {
            Load {
                file_offset: u64_at(image, base + 8)?,
                physical: u64_at(image, base + 24)?,
                file_size: u64_at(image, base + 32)?,
                memory_size: u64_at(image, base + 40)?,
            }
        } else {
            Load {
                file_offset: u32_at(image, base + 4)? as u64,
                physical: u32_at(image, base + 12)? as u64,
                file_size: u32_at(image, base + 16)? as u64,
                memory_size: u32_at(image, base + 20)? as u64,
            }
        };
        if load.memory_size == 0 {
            continue;
        }
        let end = load.physical.checked_add(load.memory_size)?;
        let file_end = load.file_offset.checked_add(load.file_size)?;
        if load.physical < LOAD_MIN
            || end > GUARDIAN_BASE
            || load.file_size > load.memory_size
            || file_end > image.len() as u64
            || used == loads.len()
        {
            return None;
        }
        loads[used] = Some(load);
        used += 1;
    }
    if used == 0 || !(LOAD_MIN..GUARDIAN_BASE).contains(&entry) {
        return None;
    }
    Some((entry as u32, loads))
}

/// Builds the Multiboot2 information: loader name, memory map (E820 plus
/// the Guardian's reservation) and the end tag.
fn build_info(memory: &[E820]) -> u32 {
    // SAFETY: usable RAM above the Guardian (at least 32 MiB are checked
    // before booting); nothing else uses it.
    let info = unsafe { &mut *(INFO_ADDRESS as usize as *mut [u8; INFO_SIZE]) };
    info.fill(0);
    let mut offset = 8;
    let put_u32 = |info: &mut [u8; INFO_SIZE], at: usize, value: u32| {
        info[at..at + 4].copy_from_slice(&value.to_le_bytes());
    };
    // Tag 2: boot loader name.
    let size = 8 + LOADER_NAME.len();
    put_u32(info, offset, 2);
    put_u32(info, offset + 4, size as u32);
    info[offset + 8..offset + size].copy_from_slice(LOADER_NAME);
    offset += size.next_multiple_of(8);
    // Tag 6: memory map.
    let reservation = E820 {
        base: GUARDIAN_BASE,
        length: GUARDIAN_SIZE,
        kind: 2,
    };
    let count = memory.len().min((INFO_SIZE - 64 - offset) / 24 - 1) + 1;
    let size = 16 + count * 24;
    put_u32(info, offset, 6);
    put_u32(info, offset + 4, size as u32);
    put_u32(info, offset + 8, 24);
    put_u32(info, offset + 12, 0);
    for (index, entry) in memory
        .iter()
        .take(count - 1)
        .chain(core::iter::once(&reservation))
        .enumerate()
    {
        let at = offset + 16 + index * 24;
        info[at..at + 8].copy_from_slice(&entry.base.to_le_bytes());
        info[at + 8..at + 16].copy_from_slice(&entry.length.to_le_bytes());
        put_u32(info, at + 16, entry.kind);
        put_u32(info, at + 20, 0);
    }
    offset += size.next_multiple_of(8);
    // End tag.
    put_u32(info, offset, 0);
    put_u32(info, offset + 4, 8);
    offset += 8;
    put_u32(info, 0, offset as u32);
    put_u32(info, 4, 0);
    info.as_ptr() as u32
}

/// A Multiboot2 header with a valid checksum, 64-bit aligned in the first 32 KiB.
fn has_multiboot2_header(image: &[u8]) -> bool {
    let head = &image[..image.len().min(32768)];
    (0..head.len().saturating_sub(15)).step_by(8).any(|at| {
        let word = |index: usize| u32_at(head, at + index * 4).unwrap_or(0);
        word(0) == 0xe852_50d6
            && word(1) == 0
            && word(0)
                .wrapping_add(word(1))
                .wrapping_add(word(2))
                .wrapping_add(word(3))
                == 0
    })
}

/// Boots a Multiboot2 ELF stored raw at `lba` of the boot disk. It is not
/// verified against any hash: the operator chooses it at the rescue terminal.
pub fn boot_sectors(lba: u64, sectors: u64, memory: &[E820]) -> Result<(), &'static str> {
    // shortcut: 5 MiB, one contiguous image; a filesystem path needs a driver.
    if sectors == 0 || sectors > store::SLOT_SECTORS {
        return Err("image size must be 1 to 10240 sectors");
    }
    let mut image = vec![0u8; sectors as usize * SECTOR];
    disk::read(lba, &mut image)?;
    if !has_multiboot2_header(&image) {
        return Err("no Multiboot2 header");
    }
    boot(&image, memory)
}

/// Copies the kernel into place and jumps to it. Returns only if the image
/// is not a valid IRON OS kernel for this machine.
pub fn boot(image: &[u8], memory: &[E820]) -> Result<(), &'static str> {
    let usable = |start: u64, end: u64| {
        memory
            .iter()
            .any(|entry| entry.kind == 1 && entry.base <= start && entry.base + entry.length >= end)
    };
    if !usable(INFO_ADDRESS, INFO_ADDRESS + INFO_SIZE as u64) {
        return Err("not enough RAM (32 MiB or more needed)");
    }
    let (entry, loads) = parse(image).ok_or("not a loadable Multiboot2 kernel ELF")?;
    if !loads
        .iter()
        .flatten()
        .all(|load| usable(load.physical, load.physical + load.memory_size))
    {
        return Err("kernel segments do not fit in usable RAM");
    }
    let info = build_info(memory);
    puts("[guardian] handing the machine to IRON OS\n");
    for load in loads.iter().flatten() {
        // SAFETY: validated to lie in [LOAD_MIN, GUARDIAN_BASE), RAM the
        // Guardian does not use; the image buffer lives above 8 MiB.
        unsafe {
            let target = load.physical as usize as *mut u8;
            core::ptr::copy_nonoverlapping(
                image.as_ptr().add(load.file_offset as usize),
                target,
                load.file_size as usize,
            );
            core::ptr::write_bytes(
                target.add(load.file_size as usize),
                0,
                (load.memory_size - load.file_size) as usize,
            );
        }
    }
    // SAFETY: Multiboot2 machine state: protected mode, paging off, flat
    // segments, interrupts off.
    unsafe {
        core::arch::asm!(
            "cli",
            "mov ebx, edx",
            "jmp ecx",
            in("eax") MULTIBOOT2_MAGIC,
            in("ecx") entry,
            in("edx") info,
            options(noreturn)
        )
    }
}
