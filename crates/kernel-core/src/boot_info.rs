//! Boot memory-map sources shared by the x86 kernels: the BIOS E820 table
//! written by IRON64's native loader, and the Multiboot2 information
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
/// `base` must point to the table written by the IRON64 loader.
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
        if tag_type == 0 || tag_size < 8 || offset + tag_size > total {
            break;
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
