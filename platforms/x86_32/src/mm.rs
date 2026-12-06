//! x86 32-bit memory management: E820/Multiboot2 memory map, physical frame
//! allocator, paging and kernel heap.
//!
//! Classic two-level 32-bit paging with 4 MiB PSE pages (no PAE, so it runs
//! on every SSE2-era CPU). Without PAE there is no NX bit and physical
//! addresses stop at 4 GiB.
//!
//! Virtual layout (until the higher-half split of H5):
//!   0x0000_0000 .. 0xC000_0000  identity (direct) map of RAM, 4 MiB pages
//!   0xD000_0000 .. 0xF000_0000  kernel heap, 4 KiB pages
//! RAM above 3 GiB is not used on this architecture for now.

use crate::{put_dec, put_hex, puts};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use iron64_kernel_core::boot_info;
use iron64_kernel_core::frame_allocator::{FRAME_SIZE, FrameAllocator};
use iron64_kernel_core::heap::KernelHeap;
use iron64_kernel_core::memory::{MemoryKind, MemoryMapBuilder, MemoryRegion};
use iron64_kernel_core::sync::SpinLock;

pub const DIRECT_LIMIT: u64 = 0xc000_0000;
pub const HEAP_BASE: u32 = 0xd000_0000;
const HEAP_END: u32 = 0xf000_0000;
const HEAP_INITIAL: u32 = 1 << 20;
const HEAP_GROW_MIN: u32 = 1 << 20;
const FIRST_MIB: u64 = 1 << 20;
const LARGE_PAGE: u64 = 4 << 20;
const MAX_REGIONS: usize = 160;

const PRESENT: u32 = 1 << 0;
const WRITABLE: u32 = 1 << 1;
const LARGE: u32 = 1 << 7;
const ADDRESS_MASK: u32 = 0xffff_f000;

#[global_allocator]
pub static HEAP: KernelHeap = KernelHeap::new();

static FRAMES: SpinLock<Option<FrameAllocator<'static>>> = SpinLock::new(None);
static PAGE_DIRECTORY: AtomicU32 = AtomicU32::new(0);
static HEAP_TOP: SpinLock<u32> = SpinLock::new(HEAP_BASE);
static USABLE_BYTES: AtomicU64 = AtomicU64::new(0);
static mut BUILDER: MemoryMapBuilder<MAX_REGIONS> = MemoryMapBuilder::new();

pub enum BootInfo {
    E820(u32),
    Multiboot2(u32),
}

/// Physical address of the kernel page directory (for CR3 / TSS).
pub fn page_directory() -> u32 {
    PAGE_DIRECTORY.load(Ordering::Relaxed)
}

pub fn usable_bytes() -> u64 {
    USABLE_BYTES.load(Ordering::Relaxed)
}

pub fn free_frame_bytes() -> u64 {
    FRAMES
        .lock()
        .as_ref()
        .map_or(0, |frames| frames.free_frames() as u64 * FRAME_SIZE)
}

/// RAM below 3 GiB is identity-mapped, before and after paging.
pub fn phys_to_virt(physical: u64) -> *mut u8 {
    debug_assert!(physical < DIRECT_LIMIT);
    physical as usize as *mut u8
}

pub fn allocate_frame() -> Option<u64> {
    FRAMES.lock().as_mut()?.allocate().ok()
}

pub fn free_frame(physical: u64) -> bool {
    FRAMES
        .lock()
        .as_mut()
        .is_some_and(|frames| frames.free(physical).is_ok())
}

pub fn init(boot: BootInfo) -> Result<(), &'static str> {
    // SAFETY: single-threaded early boot; BUILDER is only used here.
    let builder = unsafe { &mut *(&raw mut BUILDER) };
    // SAFETY: paging is still off, so physical addresses are directly usable.
    match boot {
        BootInfo::E820(address) => {
            let count = unsafe { boot_info::add_e820(address as usize as *const u8, builder)? };
            puts("[OK] Memory map: BIOS E820, ");
            put_dec(count as u64);
            puts(" entries\n");
        }
        BootInfo::Multiboot2(address) => {
            unsafe {
                boot_info::add_multiboot2(address as usize as *const u8, address as u64, builder)?
            };
            puts("[OK] Memory map: Multiboot2\n");
        }
    }
    builder
        .add(0, FIRST_MIB, MemoryKind::Reserved)
        .map_err(|_| "memory map too large")?;
    let map = builder.build().map_err(|_| "memory map too large")?;
    for region in map.regions() {
        puts("       ");
        put_hex(region.base);
        puts(" - ");
        put_hex(region.base + region.length);
        puts(" ");
        puts(region.kind.name());
        puts("\n");
    }

    // Only the directly mapped part of RAM is managed.
    let end = map.usable_end().min(DIRECT_LIMIT);
    if end <= FIRST_MIB {
        return Err("no usable RAM above 1 MiB");
    }
    let frame_count = (end / FRAME_SIZE) as usize;
    let bitmap_bytes = FrameAllocator::bitmap_bytes(frame_count) as u64;
    let storage = (2 * bitmap_bytes).div_ceil(FRAME_SIZE) * FRAME_SIZE;
    let bitmap_base = map
        .regions()
        .iter()
        .filter(|region| region.is_usable())
        .find_map(|region| {
            let start = region.base.max(FIRST_MIB).next_multiple_of(FRAME_SIZE);
            let end = region.end()?.min(DIRECT_LIMIT);
            (start + storage <= end).then_some(start)
        })
        .ok_or("no room for the frame bitmaps")?;
    // SAFETY: usable RAM (paging off), reserved below before any allocation.
    let (allocated, managed) = unsafe {
        let base = bitmap_base as usize as *mut u8;
        (
            core::slice::from_raw_parts_mut(base, bitmap_bytes as usize),
            core::slice::from_raw_parts_mut(base.add(bitmap_bytes as usize), bitmap_bytes as usize),
        )
    };
    let mut frames = FrameAllocator::new(0, frame_count, allocated, managed)
        .map_err(|_| "allocator setup failed")?;
    let mut usable = 0u64;
    for region in map.regions().iter().filter(|region| region.is_usable()) {
        usable += frames
            .add_usable_region(*region)
            .map_err(|_| "allocator region failed")? as u64
            * FRAME_SIZE;
    }
    frames
        .reserve_range(bitmap_base, storage)
        .map_err(|_| "bitmap reservation failed")?;
    *FRAMES.lock() = Some(frames);
    USABLE_BYTES.store(usable, Ordering::Relaxed);
    puts("[OK] Frame allocator: ");
    put_dec(free_frame_bytes() >> 20);
    puts(" MiB free in 4 KiB frames; bitmaps at ");
    put_hex(bitmap_base);
    puts("\n");
    if map.usable_end() > DIRECT_LIMIT {
        puts("[INFO] RAM above 3 GiB is not used by the 32-bit kernel (no PAE)\n");
    }

    enable_paging(map.regions())?;
    init_heap()
}

fn new_table() -> Result<u32, &'static str> {
    let frame = FRAMES
        .lock()
        .as_mut()
        .ok_or("no frame allocator")?
        .allocate()
        .map_err(|_| "out of memory for page tables")?;
    // SAFETY: freshly allocated frame in the identity-mapped range.
    unsafe { ptr::write_bytes(phys_to_virt(frame), 0, FRAME_SIZE as usize) };
    Ok(frame as u32)
}

/// Identity-maps every 4 MiB chunk that contains RAM (plus the first MiB)
/// and turns paging on.
fn enable_paging(regions: &[MemoryRegion]) -> Result<(), &'static str> {
    // SAFETY: CPUID is available (checked by the entry code).
    if core::arch::x86::__cpuid(1).edx & (1 << 3) == 0 {
        return Err("CPU without PSE (4 MiB pages)");
    }
    let directory = new_table()?;
    let entries = phys_to_virt(directory as u64).cast::<u32>();
    let mut mapped = 0u64;
    let ram = regions.iter().filter(|region| {
        matches!(
            region.kind,
            MemoryKind::Usable
                | MemoryKind::AcpiReclaimable
                | MemoryKind::AcpiNvs
                | MemoryKind::BootloaderReclaimable
                | MemoryKind::Kernel
        ) || region.base < FIRST_MIB
    });
    for region in ram {
        let start = region.base / LARGE_PAGE * LARGE_PAGE;
        let end = (region.base + region.length).min(DIRECT_LIMIT);
        let mut physical = start;
        while physical < end {
            let slot = (physical / LARGE_PAGE) as usize;
            // SAFETY: slot < 768 because physical < 3 GiB.
            unsafe {
                if entries.add(slot).read_volatile() & PRESENT == 0 {
                    entries
                        .add(slot)
                        .write_volatile(physical as u32 | LARGE | WRITABLE | PRESENT);
                    mapped += LARGE_PAGE;
                }
            }
            physical += LARGE_PAGE;
        }
    }
    PAGE_DIRECTORY.store(directory, Ordering::Relaxed);
    // SAFETY: the directory identity-maps the running kernel, its stack and
    // all RAM in use, so execution continues at the same addresses.
    unsafe {
        core::arch::asm!(
            "mov eax, cr4",
            "or eax, 0x10",          // CR4.PSE
            "mov cr4, eax",
            "mov cr3, {directory}",
            "mov eax, cr0",
            "or eax, 0x80010000",    // CR0.PG | CR0.WP
            "mov cr0, eax",
            directory = in(reg) directory,
            out("eax") _,
            options(nostack)
        );
    }
    puts("[OK] Paging: ");
    put_dec(mapped >> 20);
    puts(" MiB identity-mapped with 4 MiB pages (32-bit, PSE)\n");
    Ok(())
}

/// Maps one 4 KiB page.
pub fn map_4k(virtual_address: u32, physical: u32, flags: u32) -> Result<(), &'static str> {
    let directory = phys_to_virt(PAGE_DIRECTORY.load(Ordering::Relaxed) as u64).cast::<u32>();
    let slot = (virtual_address >> 22) as usize;
    // SAFETY: valid page directory; tables are identity-mapped frames.
    unsafe {
        let mut entry = directory.add(slot).read_volatile();
        if entry & PRESENT == 0 {
            let table = new_table()?;
            entry = table | WRITABLE | PRESENT;
            directory.add(slot).write_volatile(entry);
        } else if entry & LARGE != 0 {
            return Err("address already covered by a 4 MiB page");
        }
        let table = phys_to_virt((entry & ADDRESS_MASK) as u64).cast::<u32>();
        let index = ((virtual_address >> 12) & 0x3ff) as usize;
        if table.add(index).read_volatile() & PRESENT != 0 {
            return Err("page already mapped");
        }
        table.add(index).write_volatile(physical | flags | PRESENT);
        core::arch::asm!("invlpg [{}]", in(reg) virtual_address, options(nostack));
    }
    Ok(())
}

pub fn translate(virtual_address: u64) -> Option<u64> {
    let virtual_address = u32::try_from(virtual_address).ok()?;
    let directory = phys_to_virt(PAGE_DIRECTORY.load(Ordering::Relaxed) as u64).cast::<u32>();
    // SAFETY: walking valid, identity-mapped tables.
    unsafe {
        let entry = directory
            .add((virtual_address >> 22) as usize)
            .read_volatile();
        if entry & PRESENT == 0 {
            return None;
        }
        if entry & LARGE != 0 {
            return Some(((entry & 0xffc0_0000) | (virtual_address & 0x003f_ffff)) as u64);
        }
        let table = phys_to_virt((entry & ADDRESS_MASK) as u64).cast::<u32>();
        let page = table
            .add(((virtual_address >> 12) & 0x3ff) as usize)
            .read_volatile();
        if page & PRESENT == 0 {
            return None;
        }
        Some(((page & ADDRESS_MASK) | (virtual_address & 0xfff)) as u64)
    }
}

fn grow_heap(bytes: usize) -> Option<(usize, usize)> {
    let bytes = (bytes as u32)
        .max(HEAP_GROW_MIN)
        .next_multiple_of(FRAME_SIZE as u32);
    let mut top = HEAP_TOP.lock();
    let start = *top;
    if HEAP_END - start < bytes {
        return None;
    }
    let mut mapped = 0;
    while mapped < bytes {
        let Some(frame) = allocate_frame() else {
            break;
        };
        if map_4k(start + mapped, frame as u32, WRITABLE).is_err() {
            free_frame(frame);
            break;
        }
        mapped += FRAME_SIZE as u32;
    }
    if mapped == 0 {
        return None;
    }
    *top = start + mapped;
    Some((start as usize, mapped as usize))
}

fn init_heap() -> Result<(), &'static str> {
    let (start, size) = grow_heap(HEAP_INITIAL as usize).ok_or("cannot map the initial heap")?;
    // SAFETY: freshly mapped memory reserved for the heap.
    unsafe { HEAP.add_region(start, size) };
    HEAP.set_grow(grow_heap);
    puts("[OK] Kernel heap at ");
    put_hex(start as u64);
    puts(", grows on demand up to 512 MiB\n");
    Ok(())
}
