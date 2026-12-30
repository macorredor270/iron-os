//! x86 32-bit memory management: E820/Multiboot2 memory map, physical frame
//! allocator, paging, kernel heap and user address spaces.
//!
//! Classic two-level 32-bit paging with 4 MiB PSE pages for the kernel (no
//! PAE, so it runs on every SSE2-era CPU). Without PAE there is no NX bit and
//! physical addresses stop at 4 GiB.
//!
//! Virtual layout (2 GiB / 2 GiB split, like Linux `VMSPLIT_2G`):
//!   0x0000_0000 .. 0x0040_0000  kernel image, boot stack, low memory
//!                               (identity, supervisor only, in every space)
//!   0x0040_0000 .. 0x8000_0000  user space (per process)
//!   0x8000_0000 .. 0xF000_0000  direct map of physical RAM 0 .. 1792 MiB
//!   0xF000_0000 .. 0xFE00_0000  kernel heap, 4 KiB pages
//!   0xFE00_0000 .. 0xFFFF_F000  device mappings (Local APIC)
//! Everything from 0x8000_0000 up is shared by all address spaces: its page
//! tables are created once at boot, so a process directory copies them.
//! RAM above 1792 MiB is not used on this architecture for now.

use crate::{put_dec, put_hex, puts};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use iron_core::boot_info;
use iron_core::frame_allocator::{FRAME_SIZE, FrameAllocator};
use iron_core::heap::{KernelHeap, Pages};
use iron_core::memory::{MemoryKind, MemoryMapBuilder, MemoryRegion};
use iron_core::sync::SpinLock;

/// Same start as x86-64: build.sh checks that the kernel ends below it.
pub const USER_START: u64 = 0x0020_0000;
pub const USER_END: u64 = 0x8000_0000;
/// Pages of each process's first page table that map the kernel window.
const KERNEL_WINDOW_PAGES: usize = (USER_START >> 12) as usize;
const DIRECT_BASE: u32 = 0x8000_0000;
/// Physical RAM reachable through the direct map.
pub const DIRECT_LIMIT: u64 = 0x7000_0000;
pub const HEAP_BASE: u32 = 0xf000_0000;
const HEAP_END: u32 = 0xfe00_0000;
/// Virtual address of the Local APIC registers.
pub const LAPIC_VIRTUAL: u32 = 0xfee0_0000;
/// First directory slot whose page tables are shared and preallocated.
const SHARED_TABLES_SLOT: usize = (HEAP_BASE >> 22) as usize;
const KERNEL_SLOT: usize = (DIRECT_BASE >> 22) as usize;
const HEAP_INITIAL: u32 = 1 << 20;
const HEAP_GROW_MIN: u32 = 1 << 20;
const FIRST_MIB: u64 = 1 << 20;
const LARGE_PAGE: u64 = 4 << 20;
const MAX_REGIONS: usize = 160;

pub const PRESENT: u32 = 1 << 0;
pub const WRITABLE: u32 = 1 << 1;
const USER: u32 = 1 << 2;
const LARGE: u32 = 1 << 7;
const ADDRESS_MASK: u32 = 0xffff_f000;

#[global_allocator]
pub static HEAP: KernelHeap = KernelHeap::new();

static FRAMES: SpinLock<Option<FrameAllocator<'static>>> = SpinLock::new(None);
static PAGE_DIRECTORY: AtomicU32 = AtomicU32::new(0);
/// Physical-to-virtual offset: 0 before paging, `DIRECT_BASE` after.
static DIRECT_OFFSET: AtomicU32 = AtomicU32::new(0);
static MULTIBOOT2_INFO: AtomicU32 = AtomicU32::new(0);
static HEAP_TOP: SpinLock<u32> = SpinLock::new(HEAP_BASE);
static USABLE_BYTES: AtomicU64 = AtomicU64::new(0);
static mut BUILDER: MemoryMapBuilder<MAX_REGIONS> = MemoryMapBuilder::new();

unsafe extern "C" {
    static __kernel_start: u8;
    static __initramfs_start: u8;
    static __kernel_end: u8;
}

pub enum BootInfo {
    E820(u32),
    Multiboot2(u32),
}

/// Physical address of the kernel page directory (for CR3 / TSS).
pub fn page_directory() -> u32 {
    PAGE_DIRECTORY.load(Ordering::Relaxed)
}

/// Physical address of the Multiboot2 information (0 on the native path).
pub fn multiboot2_info() -> u64 {
    MULTIBOOT2_INFO.load(Ordering::Relaxed) as u64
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

/// RAM below `DIRECT_LIMIT`: identity before paging, direct map after.
pub fn phys_to_virt(physical: u64) -> *mut u8 {
    debug_assert!(physical < DIRECT_LIMIT);
    (physical as u32).wrapping_add(DIRECT_OFFSET.load(Ordering::Relaxed)) as usize as *mut u8
}

pub fn allocate_frame() -> Option<u64> {
    FRAMES.lock().as_mut()?.allocate().ok()
}

pub fn allocate_contiguous(count: usize) -> Option<u64> {
    FRAMES.lock().as_mut()?.allocate_contiguous(count).ok()
}

pub fn free_frame(physical: u64) -> bool {
    FRAMES
        .lock()
        .as_mut()
        .is_some_and(|frames| frames.free(physical).is_ok())
}

/// Gives the packed programs' memory back once they are unpacked.
pub fn release_initramfs() {
    let start = &raw const __initramfs_start as u64;
    let end = &raw const __kernel_end as u64;
    for frame in (start..end).step_by(FRAME_SIZE as usize) {
        free_frame(frame);
    }
}

pub fn init(boot: BootInfo) -> Result<(), &'static str> {
    // SAFETY: single-threaded early boot; BUILDER is only used here.
    // `&mut *(&raw mut X)` is required: Rust 2024 rejects `&mut X` on a `static mut`.
    #[allow(clippy::deref_addrof)]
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
            // SAFETY: paging is still off, so the physical addresses the loader provided are
            // directly readable; the boot structures were written by the loader.
            unsafe {
                boot_info::add_multiboot2(address as usize as *const u8, address as u64, builder)?
            };
            MULTIBOOT2_INFO.store(address, Ordering::Relaxed);
            puts("[OK] Memory map: Multiboot2\n");
        }
    }
    builder
        .add(0, FIRST_MIB, MemoryKind::Reserved)
        .map_err(|_| "memory map too large")?;
    let kernel_start = &raw const __kernel_start as u64;
    let initramfs = &raw const __initramfs_start as u64;
    let kernel_end = &raw const __kernel_end as u64;
    builder
        .add(kernel_start, initramfs - kernel_start, MemoryKind::Kernel)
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
            let start = region.base.max(kernel_end).next_multiple_of(FRAME_SIZE);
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
    frames
        .reserve_range(initramfs, kernel_end - initramfs)
        .map_err(|_| "initramfs reservation failed")?;
    *FRAMES.lock() = Some(frames);
    USABLE_BYTES.store(usable, Ordering::Relaxed);
    puts("[OK] Frame allocator: ");
    put_dec(free_frame_bytes() >> 20);
    puts(" MiB free in 4 KiB frames; bitmaps at ");
    put_hex(bitmap_base);
    puts("\n");
    if map.usable_end() > DIRECT_LIMIT {
        puts("[INFO] RAM above 1792 MiB is not used by the 32-bit kernel (no PAE)\n");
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
    // SAFETY: freshly allocated frame reachable through `phys_to_virt`.
    unsafe { ptr::write_bytes(phys_to_virt(frame), 0, FRAME_SIZE as usize) };
    Ok(frame as u32)
}

fn directory_entries(directory: u32) -> *mut u32 {
    phys_to_virt(directory as u64).cast::<u32>()
}

/// Builds the kernel directory (low 4 MiB identity, direct map of RAM,
/// preallocated heap/device tables), turns paging on and moves every
/// physical-address user (frame bitmaps) to the direct map.
fn enable_paging(regions: &[MemoryRegion]) -> Result<(), &'static str> {
    // SAFETY: CPUID is available (checked by the entry code).
    if core::arch::x86::__cpuid(1).edx & (1 << 3) == 0 {
        return Err("CPU without PSE (4 MiB pages)");
    }
    let directory = new_table()?;
    let entries = directory_entries(directory);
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
    // SAFETY: the new directory is ours; slots stay inside 0..1024.
    unsafe {
        // Kernel image, boot stack and BIOS data: identity, supervisor only.
        entries.write_volatile(LARGE | WRITABLE | PRESENT);
        for region in ram {
            let start = region.base / LARGE_PAGE * LARGE_PAGE;
            let end = (region.base + region.length).min(DIRECT_LIMIT);
            let mut physical = start;
            while physical < end {
                let slot = KERNEL_SLOT + (physical / LARGE_PAGE) as usize;
                if entries.add(slot).read_volatile() & PRESENT == 0 {
                    entries
                        .add(slot)
                        .write_volatile(physical as u32 | LARGE | WRITABLE | PRESENT);
                    mapped += LARGE_PAGE;
                }
                physical += LARGE_PAGE;
            }
        }
        for slot in SHARED_TABLES_SLOT..1024 {
            entries
                .add(slot)
                .write_volatile(new_table()? | WRITABLE | PRESENT);
        }
    }
    PAGE_DIRECTORY.store(directory, Ordering::Relaxed);
    // SAFETY: the directory maps the running kernel and its stack at the same
    // addresses (low 4 MiB). The bitmaps move to the direct map right after,
    // before any other allocator use.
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
        FRAMES
            .lock()
            .as_mut()
            .ok_or("no frame allocator")?
            .relocate(DIRECT_BASE as usize);
    }
    DIRECT_OFFSET.store(DIRECT_BASE, Ordering::Relaxed);
    puts("[OK] Paging: ");
    put_dec(mapped >> 20);
    puts(
        " MiB direct-mapped at 0x80000000 with 4 MiB pages (32-bit, PSE); user space 0x00400000-0x80000000\n",
    );
    Ok(())
}

/// Maps one 4 KiB kernel page (heap or device) in the shared tables.
pub fn map_4k(virtual_address: u32, physical: u32, flags: u32) -> Result<(), &'static str> {
    if (virtual_address >> 22) < SHARED_TABLES_SLOT as u32 {
        return Err("4 KiB kernel pages live above the heap base");
    }
    let directory = directory_entries(PAGE_DIRECTORY.load(Ordering::Relaxed));
    let slot = (virtual_address >> 22) as usize;
    // SAFETY: valid page directory; tables are reached through the direct map.
    unsafe {
        let entry = directory.add(slot).read_volatile();
        if entry & PRESENT == 0 || entry & LARGE != 0 {
            return Err("missing kernel page table");
        }
        let table = phys_to_virt((entry & ADDRESS_MASK) as u64).cast::<u32>();
        let index = ((virtual_address >> 12) & 0x3ff) as usize;
        if table.add(index).read_volatile() & PRESENT != 0 {
            return Err("page already mapped");
        }
        table.add(index).write_volatile(physical | flags | PRESENT);
        invalidate(virtual_address);
    }
    Ok(())
}

fn invalidate(virtual_address: u32) {
    // SAFETY: flushing one TLB entry.
    unsafe { core::arch::asm!("invlpg [{}]", in(reg) virtual_address, options(nostack)) };
}

fn read_cr3() -> u32 {
    let value: u32;
    // SAFETY: reading CR3.
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) value, options(nomem, nostack)) };
    value & ADDRESS_MASK
}

/// Loads `directory` into CR3 unless it is already active.
pub fn switch_directory(directory: u32) {
    if read_cr3() != directory {
        // SAFETY: every directory shares the kernel mappings.
        unsafe { core::arch::asm!("mov cr3, {}", in(reg) directory, options(nostack)) };
    }
}

pub fn translate(virtual_address: u64) -> Option<u64> {
    let virtual_address = u32::try_from(virtual_address).ok()?;
    let directory = directory_entries(PAGE_DIRECTORY.load(Ordering::Relaxed));
    // SAFETY: walking valid tables through the direct map.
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

/// New process directory: empty user half plus the shared kernel mappings.
pub fn create_address_space() -> Option<u64> {
    let directory = new_table().ok()?;
    // The first 4 MiB hold both: the kernel below USER_START, user space above.
    let Ok(low) = new_table() else {
        free_frame(directory as u64);
        return None;
    };
    let entries = directory_entries(directory);
    let kernel = directory_entries(PAGE_DIRECTORY.load(Ordering::Relaxed));
    let low_pages = phys_to_virt(low as u64).cast::<u32>();
    // SAFETY: fresh directory and table; the kernel directory is valid.
    unsafe {
        for page in 0..KERNEL_WINDOW_PAGES {
            low_pages
                .add(page)
                .write((page as u32) << 12 | PRESENT | WRITABLE);
        }
        entries.write(low | USER | WRITABLE | PRESENT);
        for slot in KERNEL_SLOT..1024 {
            entries.add(slot).write(kernel.add(slot).read());
        }
    }
    Some(directory as u64)
}

/// Frees every user page and table of an address space (not the shared
/// kernel mappings). The space must not be active.
pub fn destroy_address_space(directory: u64) {
    let entries = directory_entries(directory as u32);
    for slot in 0..KERNEL_SLOT {
        // SAFETY: walking a directory owned by the address space.
        let entry = unsafe { entries.add(slot).read() };
        if entry & PRESENT == 0 {
            continue;
        }
        let table = phys_to_virt((entry & ADDRESS_MASK) as u64).cast::<u32>();
        // The kernel window's frames are not this process's to free.
        let first = if slot == 0 { KERNEL_WINDOW_PAGES } else { 0 };
        for index in first..1024 {
            // SAFETY: valid page table of the address space.
            let page = unsafe { table.add(index).read() };
            // PROT_NONE pages are not present but still own their frame.
            if page & ADDRESS_MASK != 0 {
                free_frame((page & ADDRESS_MASK) as u64);
            }
        }
        free_frame((entry & ADDRESS_MASK) as u64);
    }
    free_frame(directory);
}

fn user_range(virtual_address: u64) -> bool {
    (USER_START..USER_END).contains(&virtual_address)
}

/// Maps a user page. The directory entry gets USER|WRITABLE; the page entry
/// carries the real permissions (no NX without PAE: readable is executable).
pub fn map_user(
    directory: u64,
    virtual_address: u64,
    physical: u64,
    writable: bool,
    _executable: bool,
) -> bool {
    if !user_range(virtual_address) || physical >= DIRECT_LIMIT {
        return false;
    }
    let address = virtual_address as u32;
    let entries = directory_entries(directory as u32);
    let slot = (address >> 22) as usize;
    // SAFETY: valid directory and tables owned by the address space.
    unsafe {
        let mut entry = entries.add(slot).read_volatile();
        if entry & PRESENT == 0 {
            let Ok(table) = new_table() else {
                return false;
            };
            entry = table | USER | WRITABLE | PRESENT;
            entries.add(slot).write_volatile(entry);
        }
        let page = phys_to_virt((entry & ADDRESS_MASK) as u64)
            .cast::<u32>()
            .add(((address >> 12) & 0x3ff) as usize);
        if page.read_volatile() & (PRESENT | ADDRESS_MASK) != 0 {
            return false;
        }
        let mut flags = PRESENT | USER;
        if writable {
            flags |= WRITABLE;
        }
        page.write_volatile(physical as u32 | flags);
    }
    if read_cr3() == directory as u32 {
        invalidate(address);
    }
    true
}

fn user_entry(directory: u64, virtual_address: u64) -> Option<*mut u32> {
    if !user_range(virtual_address) {
        return None;
    }
    let address = virtual_address as u32;
    // SAFETY: walking valid tables.
    unsafe {
        let entry = directory_entries(directory as u32)
            .add((address >> 22) as usize)
            .read_volatile();
        if entry & PRESENT == 0 || entry & USER == 0 || entry & LARGE != 0 {
            return None;
        }
        Some(
            phys_to_virt((entry & ADDRESS_MASK) as u64)
                .cast::<u32>()
                .add(((address >> 12) & 0x3ff) as usize),
        )
    }
}

/// Unmaps a user page and returns its frame to the allocator.
pub fn unmap_user(directory: u64, virtual_address: u64) {
    let Some(entry) = user_entry(directory, virtual_address) else {
        return;
    };
    // SAFETY: valid page entry of a user address space.
    unsafe {
        let value = entry.read_volatile();
        if value & ADDRESS_MASK == 0 {
            return;
        }
        entry.write_volatile(0);
        free_frame((value & ADDRESS_MASK) as u64);
    }
    if read_cr3() == directory as u32 {
        invalidate(virtual_address as u32);
    }
}

/// Whether a user page has a mapping, even when its protection cleared PRESENT.
pub fn user_mapped(directory: u64, virtual_address: u64) -> bool {
    user_entry(directory, virtual_address).is_some_and(|entry| {
        // SAFETY: valid leaf entry.
        let value = unsafe { entry.read_volatile() };
        value & USER != 0 && value & ADDRESS_MASK != 0
    })
}

/// Physical address behind a user address, checking user (and write) rights.
pub fn user_translate(directory: u64, virtual_address: u64, write: bool) -> Option<u64> {
    let entry = user_entry(directory, virtual_address)?;
    // SAFETY: valid page entry.
    let value = unsafe { entry.read_volatile() };
    if value & PRESENT == 0 || value & USER == 0 || (write && value & WRITABLE == 0) {
        return None;
    }
    Some(((value & ADDRESS_MASK) | (virtual_address as u32 & 0xfff)) as u64)
}

/// Deep-copies all mapped user 4 KiB pages into a fresh 32-bit directory (`fork`).
pub fn clone_address_space(directory: u64) -> Option<u64> {
    let dst = create_address_space()?;
    let entries = directory_entries(directory as u32);
    for slot in 0..KERNEL_SLOT {
        // SAFETY: walking valid page directory owned by `directory`.
        let entry = unsafe { entries.add(slot).read() };
        if entry & PRESENT == 0 || entry & USER == 0 || entry & LARGE != 0 {
            continue;
        }
        let table = phys_to_virt((entry & ADDRESS_MASK) as u64).cast::<u32>();
        for index in 0..1024usize {
            // SAFETY: walking valid page tables reached through present entries and mapped via
            // phys_to_virt; indices are < the table size.
            let page = unsafe { table.add(index).read() };
            if page & ADDRESS_MASK == 0 || page & USER == 0 {
                continue;
            }
            let va = ((slot as u64) << 22) | ((index as u64) << 12);
            if !user_range(va) {
                continue;
            }
            let Some(frame) = allocate_frame() else {
                destroy_address_space(dst);
                return None;
            };
            // SAFETY: copying 4 KiB frame through direct map.
            unsafe {
                ptr::copy_nonoverlapping(
                    phys_to_virt((page & ADDRESS_MASK) as u64),
                    phys_to_virt(frame),
                    FRAME_SIZE as usize,
                );
            }
            let writable = page & WRITABLE != 0;
            if !map_user(dst, va, frame, writable, true) {
                free_frame(frame);
                destroy_address_space(dst);
                return None;
            }
            // PROT_NONE: the child keeps the contents and the same protection.
            if page & PRESENT == 0
                && let Some(entry) = user_entry(dst, va)
            {
                // SAFETY: leaf just mapped in the not yet active child.
                unsafe { entry.write_volatile((page & !ADDRESS_MASK) | frame as u32) };
            }
        }
    }
    Some(dst)
}

/// Updates user-page write protection if `virtual_address` is mapped.
pub fn protect_user(
    directory: u64,
    virtual_address: u64,
    readable: bool,
    writable: bool,
    _executable: bool,
) {
    let Some(entry) = user_entry(directory, virtual_address) else {
        return;
    };
    // SAFETY: valid user leaf entry.
    unsafe {
        let value = entry.read_volatile();
        if value & USER == 0 {
            return;
        }
        let mut flags = USER;
        if readable {
            flags |= PRESENT;
        }
        if writable {
            flags |= WRITABLE;
        }
        entry.write_volatile((value & ADDRESS_MASK) | flags);
    }
    if read_cr3() == directory as u32 {
        invalidate(virtual_address as u32);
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

/// Backs one heap page with memory; true if it is mapped now.
fn map_heap_page(address: usize) -> bool {
    if translate(address as u64).is_some() {
        return true;
    }
    let Some(frame) = allocate_frame() else {
        return false;
    };
    let mapped = map_4k(address as u32, frame as u32, WRITABLE).is_ok();
    if !mapped {
        free_frame(frame);
    }
    mapped
}

/// Takes the memory of one heap page back.
fn unmap_heap_page(address: usize) {
    let directory = directory_entries(PAGE_DIRECTORY.load(Ordering::Relaxed));
    // SAFETY: heap tables always exist; the heap no longer uses the page.
    unsafe {
        let table = directory.add(address >> 22).read_volatile() & ADDRESS_MASK;
        let entry = phys_to_virt(table as u64)
            .cast::<u32>()
            .add((address >> 12) & 0x3ff);
        let value = entry.read_volatile();
        if value & PRESENT != 0 {
            entry.write_volatile(0);
            invalidate(address as u32);
            free_frame((value & ADDRESS_MASK) as u64);
        }
    }
}

fn init_heap() -> Result<(), &'static str> {
    let (start, size) = grow_heap(HEAP_INITIAL as usize).ok_or("cannot map the initial heap")?;
    // SAFETY: freshly mapped memory reserved for the heap.
    unsafe { HEAP.add_region(start, size) };
    HEAP.set_grow(grow_heap);
    HEAP.set_pages(Pages {
        map: map_heap_page,
        unmap: unmap_heap_page,
    });
    puts("[OK] Kernel heap at ");
    put_hex(start as u64);
    puts(", grows on demand up to 224 MiB\n");
    Ok(())
}

/// Kernel window for device memory mappings (framebuffer), below the LAPIC.
const DEVICE_WINDOW: u32 = 0xfe00_0000;
const DEVICE_WINDOW_END: u32 = LAPIC_VIRTUAL;
static DEVICE_NEXT: AtomicU32 = AtomicU32::new(DEVICE_WINDOW);

/// Maps device memory (e.g. a PCI framebuffer BAR) in the shared device
/// window; returns the kernel virtual address.
pub fn map_device(physical: u64, size: u64) -> Option<u64> {
    let start = (physical & !0xfff) as u32;
    let pages = ((physical + size).next_multiple_of(0x1000) as u32 - start) / 0x1000;
    let base = DEVICE_NEXT.fetch_add(pages * 0x1000, Ordering::Relaxed);
    if base.checked_add(pages * 0x1000)? > DEVICE_WINDOW_END {
        return None;
    }
    for i in 0..pages {
        map_4k(base + i * 0x1000, start + i * 0x1000, WRITABLE).ok()?;
    }
    Some(base as u64 + (physical & 0xfff))
}

/// Read-only walk of the user pages in `start..end`, for `/proc/self/maps` and
/// resident accounting. `flags` are `iron_core::process::PAGE_*`.
pub fn user_pages(root: u64, start: u64, end: u64, visit: &mut dyn FnMut(u64, u8)) {
    use iron_core::process::{PAGE_EXEC, PAGE_READ, PAGE_RESIDENT, PAGE_WRITE};
    for slot in 0..KERNEL_SLOT {
        let base = (slot as u64) << 22;
        if base >= end || base + LARGE_PAGE <= start {
            continue;
        }
        // SAFETY: walking a directory of the address space.
        let entry = unsafe { directory_entries(root as u32).add(slot).read_volatile() };
        if entry & PRESENT == 0 || entry & USER == 0 || entry & LARGE != 0 {
            continue;
        }
        let table = phys_to_virt((entry & ADDRESS_MASK) as u64).cast::<u32>();
        for index in 0..1024u64 {
            let address = base + (index << 12);
            // SAFETY: valid page table of the address space.
            let value = unsafe { table.add(index as usize).read_volatile() };
            if address < start || address >= end || value & USER == 0 || value & ADDRESS_MASK == 0 {
                continue;
            }
            let mut flags = PAGE_RESIDENT;
            if value & PRESENT != 0 {
                // Without PAE there is no execute-disable bit.
                flags |= PAGE_READ | PAGE_EXEC;
                if value & WRITABLE != 0 {
                    flags |= PAGE_WRITE;
                }
            }
            visit(address, flags);
        }
    }
}
