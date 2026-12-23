//! Boot memory-map sources shared by the x86 kernels: the BIOS E820 table
//! written by IRON OS's native loader, and the Multiboot2 information
//! structure. Both feed a [`MemoryMapBuilder`].

use crate::frame_allocator::multiboot_memory_kind;
use crate::memory::{MemoryKind, MemoryMapBuilder};
use core::ptr;

/// Physical address of the native loader's E820 table.
pub const E820_TABLE: u32 = 0x1000;
pub const E820_MAX_ENTRIES: usize = 128;

/// Adds the native loader's E820 table. Returns the number of entries.
///
/// # Safety
/// `base` must point to the table written by the IRON OS loader.
pub unsafe fn add_e820<const N: usize>(
    base: *const u8,
    builder: &mut MemoryMapBuilder<N>,
) -> Result<usize, &'static str> {
    // SAFETY: caller contract.
    let (count, entry_size) = unsafe {
        (
            ptr::read_unaligned(base.cast::<u32>()) as usize,
            ptr::read_unaligned(base.add(4).cast::<u32>()) as usize,
        )
    };
    if count == 0 || count > E820_MAX_ENTRIES || entry_size != 24 {
        return Err("BIOS E820 memory map unavailable");
    }
    for index in 0..count {
        // SAFETY: bounded by the count written by the loader.
        let (start, length, kind, attributes) = unsafe {
            let entry = base.add(8 + index * entry_size);
            (
                ptr::read_unaligned(entry.cast::<u64>()),
                ptr::read_unaligned(entry.add(8).cast::<u64>()),
                ptr::read_unaligned(entry.add(16).cast::<u32>()),
                ptr::read_unaligned(entry.add(20).cast::<u32>()),
            )
        };
        // ACPI 3.0 extended attributes: bit 0 clear means "ignore".
        if attributes & 1 == 0 {
            continue;
        }
        builder
            .add(start, length, multiboot_memory_kind(kind))
            .map_err(|_| "memory map too large")?;
    }
    Ok(count)
}

/// Adds the memory map of a Multiboot2 information structure, and marks the
/// structure itself as bootloader memory so it is never handed out.
///
/// # Safety
/// `base` must point to a Multiboot2 information structure whose physical
/// address is `physical`.
pub unsafe fn add_multiboot2<const N: usize>(
    base: *const u8,
    physical: u64,
    builder: &mut MemoryMapBuilder<N>,
) -> Result<(), &'static str> {
    // SAFETY: caller contract; the size is validated before any tag access.
    let total = unsafe { ptr::read_unaligned(base.cast::<u32>()) } as usize;
    if !(16..=1024 * 1024).contains(&total) {
        return Err("invalid Multiboot2 information");
    }
    builder
        .add(physical, total as u64, MemoryKind::BootloaderReclaimable)
        .map_err(|_| "memory map too large")?;
    let mut offset = 8usize;
    let mut found = false;
    while offset + 8 <= total {
        // SAFETY: bounds checked against `total`.
        let (tag_type, tag_size) = unsafe {
            (
                ptr::read_unaligned(base.add(offset).cast::<u32>()),
                ptr::read_unaligned(base.add(offset + 4).cast::<u32>()) as usize,
            )
        };
        if tag_type == 0 || tag_size < 8 || tag_size > total - offset {
            break;
        }
        if tag_type == 3 && tag_size >= 16 {
            // Module: its memory must never be handed out as free frames.
            // SAFETY: inside the tag.
            let (start, end) = unsafe {
                (
                    ptr::read_unaligned(base.add(offset + 8).cast::<u32>()) as u64,
                    ptr::read_unaligned(base.add(offset + 12).cast::<u32>()) as u64,
                )
            };
            if end > start {
                builder
                    .add(start, end - start, MemoryKind::BootloaderReclaimable)
                    .map_err(|_| "memory map too large")?;
            }
        }
        if tag_type == 6 && tag_size >= 16 {
            // SAFETY: inside the tag.
            let entry_size =
                unsafe { ptr::read_unaligned(base.add(offset + 8).cast::<u32>()) } as usize;
            if entry_size >= 24 {
                for index in 0..(tag_size - 16) / entry_size {
                    let entry = offset + 16 + index * entry_size;
                    // SAFETY: inside the tag.
                    let (start, length, kind) = unsafe {
                        (
                            ptr::read_unaligned(base.add(entry).cast::<u64>()),
                            ptr::read_unaligned(base.add(entry + 8).cast::<u64>()),
                            ptr::read_unaligned(base.add(entry + 16).cast::<u32>()),
                        )
                    };
                    builder
                        .add(start, length, multiboot_memory_kind(kind))
                        .map_err(|_| "memory map too large")?;
                    found = true;
                }
            }
        }
        offset += tag_size.next_multiple_of(8);
    }
    if found {
        Ok(())
    } else {
        Err("Multiboot2 loader provided no memory map")
    }
}

/// How a kernel started through Multiboot2 describes its loader, from the
/// boot loader name tag (type 2): IRON Guardian, GRUB or another loader.
///
/// # Safety
/// Same contract as [`add_multiboot2`].
pub unsafe fn multiboot2_loader(base: *const u8) -> &'static str {
    let mut found = "Multiboot2 loader";
    // SAFETY: caller contract; every access is bounded by `total`/tag size.
    unsafe {
        let total = ptr::read_unaligned(base.cast::<u32>()) as usize;
        if !(16..=1024 * 1024).contains(&total) {
            return found;
        }
        let mut offset = 8usize;
        while offset + 8 <= total {
            let tag_type = ptr::read_unaligned(base.add(offset).cast::<u32>());
            let tag_size = ptr::read_unaligned(base.add(offset + 4).cast::<u32>()) as usize;
            if tag_type == 0 || tag_size < 8 || tag_size > total - offset {
                break;
            }
            if tag_type == 2 {
                let name = core::slice::from_raw_parts(base.add(offset + 8), tag_size - 8);
                let contains = |needle: &[u8]| name.windows(needle.len()).any(|w| w == needle);
                found = if contains(b"IRON Guardian") {
                    "IRON Guardian"
                } else if contains(b"GRUB") {
                    "GRUB (Multiboot2)"
                } else {
                    "Multiboot2 loader"
                };
                break;
            }
            offset += tag_size.next_multiple_of(8);
        }
    }
    found
}

/// Calls `visit(start, end, name)` for every Multiboot2 module (tag 3).
///
/// # Safety
/// Same contract as [`add_multiboot2`].
pub unsafe fn for_each_module(base: *const u8, mut visit: impl FnMut(u64, u64, &[u8])) {
    // SAFETY: caller contract; every access is bounded by `total`/tag size.
    unsafe {
        let total = ptr::read_unaligned(base.cast::<u32>()) as usize;
        if !(16..=1024 * 1024).contains(&total) {
            return;
        }
        let mut offset = 8usize;
        while offset + 8 <= total {
            let tag_type = ptr::read_unaligned(base.add(offset).cast::<u32>());
            let tag_size = ptr::read_unaligned(base.add(offset + 4).cast::<u32>()) as usize;
            if tag_type == 0 || tag_size < 8 || tag_size > total - offset {
                return;
            }
            if tag_type == 3 && tag_size >= 17 {
                let start = ptr::read_unaligned(base.add(offset + 8).cast::<u32>()) as u64;
                let end = ptr::read_unaligned(base.add(offset + 12).cast::<u32>()) as u64;
                let name = core::slice::from_raw_parts(base.add(offset + 16), tag_size - 16);
                let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
                visit(start, end, name);
            }
            offset += tag_size.next_multiple_of(8);
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::{add_e820, add_multiboot2};
    use crate::memory::{MemoryKind, MemoryMapBuilder, MemoryRegion};
    use std::vec::Vec;

    fn entry(base: u64, length: u64, kind: u32, attributes: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&base.to_le_bytes());
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(&kind.to_le_bytes());
        bytes.extend_from_slice(&attributes.to_le_bytes());
        bytes
    }

    #[test]
    fn parses_e820_and_skips_disabled_entries() {
        let mut table = Vec::new();
        table.extend_from_slice(&3u32.to_le_bytes());
        table.extend_from_slice(&24u32.to_le_bytes());
        table.extend(entry(0, 0x9fc00, 1, 1));
        table.extend(entry(0x100000, 0x1000000, 1, 1));
        table.extend(entry(0x200000, 0x1000, 2, 0)); // attribute bit 0 clear: ignored
        let mut builder = MemoryMapBuilder::<16>::new();
        assert_eq!(unsafe { add_e820(table.as_ptr(), &mut builder) }, Ok(3));
        let map = builder.build().unwrap();
        assert_eq!(map.usable_bytes(), 0x9fc00 + 0x1000000);
        assert_eq!(map.regions().len(), 2);

        let mut empty = Vec::new();
        empty.extend_from_slice(&0u32.to_le_bytes());
        empty.extend_from_slice(&24u32.to_le_bytes());
        let mut builder = MemoryMapBuilder::<16>::new();
        assert!(unsafe { add_e820(empty.as_ptr(), &mut builder) }.is_err());
    }

    #[test]
    fn parses_multiboot2_memory_tag_and_protects_the_structure() {
        let mut info = Vec::new();
        info.extend_from_slice(&0u32.to_le_bytes()); // total, patched below
        info.extend_from_slice(&0u32.to_le_bytes());
        // Tag 6: memory map, entry size 24, version 0, two entries.
        info.extend_from_slice(&6u32.to_le_bytes());
        info.extend_from_slice(&(16u32 + 48).to_le_bytes());
        info.extend_from_slice(&24u32.to_le_bytes());
        info.extend_from_slice(&0u32.to_le_bytes());
        info.extend(entry(0, 0x9fc00, 1, 0));
        info.extend(entry(0x100000, 0x7f00000, 1, 0));
        info.extend_from_slice(&0u32.to_le_bytes()); // end tag
        info.extend_from_slice(&8u32.to_le_bytes());
        let total = info.len() as u64;
        info[..4].copy_from_slice(&(total as u32).to_le_bytes());
        // Pretend the structure sits at physical 0x200000, inside usable RAM.
        let mut builder = MemoryMapBuilder::<16>::new();
        unsafe { add_multiboot2(info.as_ptr(), 0x200000, &mut builder) }.unwrap();
        let map = builder.build().unwrap();
        assert!(map.regions().contains(
            &MemoryRegion::new(0x200000, total, MemoryKind::BootloaderReclaimable).unwrap()
        ));
        assert_eq!(map.usable_bytes(), 0x9fc00 + 0x7f00000 - total);

        // A module tag reserves its memory and is listed by name.
        let mut with_module = info[..info.len() - 8].to_vec();
        with_module.extend_from_slice(&3u32.to_le_bytes());
        with_module.extend_from_slice(&(16u32 + 6).to_le_bytes());
        with_module.extend_from_slice(&0x300000u32.to_le_bytes());
        with_module.extend_from_slice(&0x310000u32.to_le_bytes());
        with_module.extend_from_slice(b"hola\0\0");
        with_module.resize(with_module.len().next_multiple_of(8), 0);
        with_module.extend_from_slice(&0u32.to_le_bytes());
        with_module.extend_from_slice(&8u32.to_le_bytes());
        let total = with_module.len() as u32;
        with_module[..4].copy_from_slice(&total.to_le_bytes());
        let mut builder = MemoryMapBuilder::<16>::new();
        unsafe { add_multiboot2(with_module.as_ptr(), 0x200000, &mut builder) }.unwrap();
        let map = builder.build().unwrap();
        assert!(map.regions().contains(
            &MemoryRegion::new(0x300000, 0x10000, MemoryKind::BootloaderReclaimable).unwrap()
        ));
        let mut modules = Vec::new();
        unsafe {
            super::for_each_module(with_module.as_ptr(), |start, end, name| {
                modules.push((start, end, name.to_vec()))
            })
        };
        assert_eq!(modules, [(0x300000, 0x310000, b"hola".to_vec())]);

        // A structure without a memory map is rejected.
        let mut bare = Vec::new();
        bare.extend_from_slice(&16u32.to_le_bytes());
        bare.extend_from_slice(&0u32.to_le_bytes());
        bare.extend_from_slice(&0u32.to_le_bytes());
        bare.extend_from_slice(&8u32.to_le_bytes());
        let mut builder = MemoryMapBuilder::<16>::new();
        assert!(unsafe { add_multiboot2(bare.as_ptr(), 0x1000, &mut builder) }.is_err());
    }
}

/// Linear RGB framebuffer handed over by the loader (Multiboot2 tag 8).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BootFramebuffer {
    pub address: u64,
    pub pitch: u32,
    pub width: u32,
    pub height: u32,
    pub bits_per_pixel: u8,
    /// Lowest bit of each 8-bit channel inside a pixel.
    pub red_position: u8,
    pub green_position: u8,
    pub blue_position: u8,
}

/// The direct-RGB framebuffer tag of a Multiboot2 structure, if there is one.
///
/// # Safety
/// `base` must point to a Multiboot2 information structure written by a loader.
pub unsafe fn multiboot2_framebuffer(base: *const u8) -> Option<BootFramebuffer> {
    // SAFETY: caller contract; every read stays below the validated total size.
    unsafe {
        let word = |at: usize| ptr::read_unaligned(base.add(at).cast::<u32>());
        let total = word(0) as usize;
        if !(16..=1024 * 1024).contains(&total) {
            return None;
        }
        let mut offset = 8usize;
        while offset + 8 <= total {
            let (kind, size) = (word(offset), word(offset + 4) as usize);
            if kind == 0 || size < 8 || size > total - offset {
                break;
            }
            // Type 1 is direct RGB; 2 would be VGA text.
            if kind == 8 && size >= 38 && *base.add(offset + 29) == 1 {
                return Some(BootFramebuffer {
                    address: ptr::read_unaligned(base.add(offset + 8).cast::<u64>()),
                    pitch: word(offset + 16),
                    width: word(offset + 20),
                    height: word(offset + 24),
                    bits_per_pixel: *base.add(offset + 28),
                    red_position: *base.add(offset + 32),
                    green_position: *base.add(offset + 34),
                    blue_position: *base.add(offset + 36),
                });
            }
            offset += size.next_multiple_of(8);
        }
    }
    None
}

#[cfg(test)]
mod framebuffer_tests {
    use super::*;

    #[test]
    fn reads_the_framebuffer_tag() {
        let mut info = [0u8; 56];
        for (at, value) in [
            (0, 56),
            (8, 8),
            (12, 38),
            (16, 0x8000_0000u32),
            (24, 4096),
            (28, 1024),
            (32, 768),
        ] {
            info[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        (info[36], info[37], info[48 + 4]) = (32, 1, 8);
        (info[40], info[42], info[44]) = (16, 8, 0);
        // SAFETY: a complete structure built above.
        let fb = unsafe { multiboot2_framebuffer(info.as_ptr()) }.unwrap();
        assert_eq!(
            (fb.address, fb.pitch, fb.width, fb.height),
            (0x8000_0000, 4096, 1024, 768)
        );
    }
}

#[cfg(test)]
mod giant_tag_tests {
    use super::*;

    /// A size that wraps `offset + size` on 32-bit targets must end the walk.
    #[test]
    fn rejects_a_tag_larger_than_the_structure() {
        for kind in [2u32, 3, 6] {
            let mut info = [0u8; 40];
            for (at, value) in [(0, 40), (8, kind), (12, u32::MAX - 3)] {
                info[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
            let mut builder = MemoryMapBuilder::<8>::new();
            // SAFETY: a complete 40-byte structure.
            unsafe {
                assert!(add_multiboot2(info.as_ptr(), 0x1000, &mut builder).is_err());
                for_each_module(info.as_ptr(), |_, _, _| panic!("giant module accepted"));
                multiboot2_loader(info.as_ptr());
            }
        }
    }
}
