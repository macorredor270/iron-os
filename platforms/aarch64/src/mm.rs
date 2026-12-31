//! AArch64 memory management: memory map from the Device Tree, physical
//! frame allocator, higher-half direct map (HHDM) through TTBR1, 4-level
//! page mapper (4 KiB granule, 48-bit upper half) and the kernel heap.
//!
//! Virtual layout:
//!   TTBR0 (39-bit)  0 .. 4 GiB identity, set up by the boot assembly
//!                   (devices below 1 GiB, RAM above); the kernel runs here
//!                   until the higher-half move in H5.
//!   TTBR1 (48-bit)  0xFFFF_8000_0000_0000 .. HHDM of all RAM, XN
//!                   0xFFFF_C000_0000_0000 .. kernel heap, 4 KiB pages, XN

use crate::{put_dec, put_hex, puts};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use iron_core::fdt::{self, Fdt};
use iron_core::frame_allocator::{FRAME_SIZE, FrameAllocator};
use iron_core::heap::{KernelHeap, Pages};
use iron_core::memory::{MemoryKind, MemoryMapBuilder, MemoryRegion};
use iron_core::sync::SpinLock;

pub const HHDM_BASE: u64 = 0xffff_8000_0000_0000;
pub const HEAP_BASE: u64 = 0xffff_c000_0000_0000;
const HEAP_LIMIT: u64 = 64 << 30;
const HEAP_INITIAL: u64 = 1 << 20;
const HEAP_GROW_MIN: u64 = 1 << 20;
const IDENTITY_LIMIT: u64 = 4 << 30;
/// QEMU `virt` places the DTB here for bare-metal images.
const QEMU_VIRT_DTB: u64 = 0x4000_0000;
const MAX_REGIONS: usize = 160;

// Stage 1 descriptor bits (4 KiB granule).
const VALID: u64 = 1 << 0;
const TABLE: u64 = 1 << 1; // table (levels 0-2) or page (level 3)
const ATTR_NORMAL: u64 = 1 << 2; // MAIR index 1: normal write-back
const INNER_SHAREABLE: u64 = 3 << 8;
const ACCESS_FLAG: u64 = 1 << 10;
const PXN: u64 = 1 << 53;
const UXN: u64 = 1 << 54;
const ADDRESS_MASK: u64 = 0x0000_ffff_ffff_f000;
/// Kernel read/write data, never executable (AP=00: EL1 RW, EL0 none).
const KERNEL_DATA: u64 = ATTR_NORMAL | INNER_SHAREABLE | ACCESS_FLAG | PXN | UXN;

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

#[global_allocator]
pub static HEAP: KernelHeap = KernelHeap::new();

static FRAMES: SpinLock<Option<FrameAllocator<'static>>> = SpinLock::new(None);
static HHDM_READY: AtomicBool = AtomicBool::new(false);
static TTBR1_ROOT: AtomicU64 = AtomicU64::new(0);
static HEAP_TOP: SpinLock<u64> = SpinLock::new(HEAP_BASE);
static USABLE_BYTES: AtomicU64 = AtomicU64::new(0);
static DTB_ADDRESS: AtomicU64 = AtomicU64::new(0);
static DTB_SIZE: AtomicU64 = AtomicU64::new(0);

/// The firmware Device Tree, kept reserved for drivers.
pub fn device_tree() -> Option<Fdt<'static>> {
    let address = DTB_ADDRESS.load(Ordering::Relaxed);
    if address == 0 {
        return None;
    }
    let size = DTB_SIZE.load(Ordering::Relaxed) as usize;
    // SAFETY: validated at boot and reserved (never handed out as a frame).
    let blob = unsafe { core::slice::from_raw_parts(phys_to_virt(address), size) };
    Fdt::new(blob).ok()
}
static mut BUILDER: MemoryMapBuilder<MAX_REGIONS> = MemoryMapBuilder::new();

pub fn usable_bytes() -> u64 {
    USABLE_BYTES.load(Ordering::Relaxed)
}

pub fn free_frame_bytes() -> u64 {
    FRAMES
        .lock()
        .as_ref()
        .map_or(0, |frames| frames.free_frames() as u64 * FRAME_SIZE)
}

pub fn phys_to_virt(physical: u64) -> *mut u8 {
    if HHDM_READY.load(Ordering::Acquire) {
        (physical + HHDM_BASE) as *mut u8
    } else {
        physical as *mut u8
    }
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

fn locate_dtb(register: u64) -> Option<(u64, usize)> {
    for candidate in [register, QEMU_VIRT_DTB] {
        if candidate == 0 || candidate >= IDENTITY_LIMIT || !candidate.is_multiple_of(8) {
            continue;
        }
        // SAFETY: the candidate lies in identity-mapped RAM/MMIO space below
        // 4 GiB; only the 8-byte header is read before validation.
        if let Some(size) = unsafe { fdt::total_size(candidate as *const u8) } {
            return Some((candidate, size));
        }
    }
    None
}

pub fn init(dtb_register: u64) -> Result<(), &'static str> {
    let (dtb, dtb_size) = locate_dtb(dtb_register).ok_or("no Device Tree found")?;
    if dtb_size > 16 << 20 {
        return Err("Device Tree too large");
    }
    // SAFETY: validated header; the blob lies in identity-mapped RAM.
    let blob = unsafe { core::slice::from_raw_parts(dtb as *const u8, dtb_size) };
    let tree = Fdt::new(blob).map_err(|_| "invalid Device Tree")?;
    DTB_ADDRESS.store(dtb, Ordering::Relaxed);
    DTB_SIZE.store(dtb_size as u64, Ordering::Relaxed);
    puts("[OK] Device Tree at ");
    put_hex(dtb);
    puts(", ");
    put_dec(dtb_size as u64);
    puts(" bytes\n");

    // SAFETY: single-threaded early boot; BUILDER is only used here.
    // `&mut *(&raw mut X)` is required: Rust 2024 rejects `&mut X` on a `static mut`.
    #[allow(clippy::deref_addrof)]
    let builder = unsafe { &mut *(&raw mut BUILDER) };
    let mut overflow = false;
    let mut add = |base: u64, length: u64, kind: MemoryKind| {
        overflow |= builder.add(base, length, kind).is_err();
    };
    tree.for_each_memory(|base, size| add(base, size, MemoryKind::Usable))
        .map_err(|_| "invalid memory node")?;
    tree.for_each_reservation(|base, size| add(base, size, MemoryKind::Reserved))
        .map_err(|_| "invalid memory reservation block")?;
    tree.for_each_reserved_memory(|base, size| add(base, size, MemoryKind::Reserved))
        .map_err(|_| "invalid reserved-memory node")?;
    add(dtb, dtb_size as u64, MemoryKind::BootloaderReclaimable);
    let kernel_start = &raw const __kernel_start as u64;
    let kernel_end = &raw const __kernel_end as u64;
    add(kernel_start, kernel_end - kernel_start, MemoryKind::Kernel);
    if overflow {
        return Err("memory map too large");
    }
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

    let usable = map.usable_bytes();
    let window_start = map
        .regions()
        .iter()
        .filter(|region| region.is_usable())
        .map(|region| region.base & !(FRAME_SIZE - 1))
        .min()
        .ok_or("no usable RAM")?;
    let window_end = map.usable_end();
    let frame_count =
        usize::try_from((window_end - window_start) / FRAME_SIZE).map_err(|_| "RAM too large")?;
    let bitmap_bytes = FrameAllocator::bitmap_bytes(frame_count) as u64;
    let storage = (2 * bitmap_bytes).div_ceil(FRAME_SIZE) * FRAME_SIZE;
    let bitmap_base = map
        .regions()
        .iter()
        .filter(|region| region.is_usable())
        .find_map(|region| {
            let start = region.base.next_multiple_of(FRAME_SIZE);
            let end = region.end()?.min(IDENTITY_LIMIT);
            (start + storage <= end).then_some(start)
        })
        .ok_or("no room for the frame bitmaps")?;
    // SAFETY: usable, identity-mapped RAM reserved below before any allocation.
    let (allocated, managed) = unsafe {
        let base = bitmap_base as *mut u8;
        (
            core::slice::from_raw_parts_mut(base, bitmap_bytes as usize),
            core::slice::from_raw_parts_mut(base.add(bitmap_bytes as usize), bitmap_bytes as usize),
        )
    };
    let mut frames = FrameAllocator::new(window_start, frame_count, allocated, managed)
        .map_err(|_| "allocator setup failed")?;
    for region in map.regions().iter().filter(|region| region.is_usable()) {
        frames
            .add_usable_region(*region)
            .map_err(|_| "allocator region failed")?;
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

    enable_ttbr1()?;
    build_hhdm(map.regions())?;
    init_heap()
}

/// Allocates a zeroed page-table frame. Before the HHDM exists it must be
/// reachable through the identity map (below 4 GiB).
fn new_table() -> Result<u64, &'static str> {
    let hhdm_ready = HHDM_READY.load(Ordering::Acquire);
    let frame = {
        let mut frames = FRAMES.lock();
        let frames = frames.as_mut().ok_or("no frame allocator")?;
        if hhdm_ready {
            frames.allocate()
        } else {
            frames.allocate_below(IDENTITY_LIMIT)
        }
    }
    .map_err(|_| "out of memory for page tables")?;
    // SAFETY: freshly allocated frame, accessible through the current mapping.
    unsafe { ptr::write_bytes(phys_to_virt(frame), 0, FRAME_SIZE as usize) };
    Ok(frame)
}

/// Turns on TTBR1 walks: 48-bit upper half, 4 KiB granule, inner-shareable
/// write-back walks; physical address size from ID_AA64MMFR0_EL1.
fn enable_ttbr1() -> Result<(), &'static str> {
    let root = new_table()?;
    TTBR1_ROOT.store(root, Ordering::Relaxed);
    // SAFETY: system register programming at EL1 with interrupts masked; the
    // new upper-half tables are empty, so no live translation changes.
    unsafe {
        let mmfr0: u64;
        let mut tcr: u64;
        core::arch::asm!("mrs {}, id_aa64mmfr0_el1", out(reg) mmfr0, options(nomem, nostack));
        core::arch::asm!("mrs {}, tcr_el1", out(reg) tcr, options(nomem, nostack));
        let parange = (mmfr0 & 0xf).min(0b101);
        tcr &=
            !((0x3f << 16) | (1 << 23) | (0b11 << 30) | (0b11 << 28) | (0xf << 24) | (0b111 << 32));
        tcr |= (16 << 16) // T1SZ: 48-bit upper half
            | (0b10 << 30) // TG1: 4 KiB
            | (0b11 << 28) // SH1: inner shareable
            | (0b01 << 26) // ORGN1: write-back
            | (0b01 << 24) // IRGN1: write-back
            | (parange << 32); // IPS
        core::arch::asm!(
            "msr ttbr1_el1, {root}",
            "isb",
            "msr tcr_el1, {tcr}",
            "isb",
            "tlbi vmalle1",
            "dsb ish",
            "isb",
            root = in(reg) root,
            tcr = in(reg) tcr,
            options(nostack)
        );
    }
    Ok(())
}

const fn index(address: u64, level: u32) -> usize {
    // Level 0 covers bits 47:39, level 3 bits 20:12.
    ((address >> (39 - 9 * level)) & 0x1ff) as usize
}

fn next_table(table: u64, slot: usize) -> Result<u64, &'static str> {
    let entry = phys_to_virt(table).cast::<u64>().wrapping_add(slot);
    // SAFETY: `table` is a valid translation table frame.
    let value = unsafe { entry.read_volatile() };
    if value & VALID != 0 {
        if value & TABLE == 0 {
            return Err("address already covered by a block");
        }
        return Ok(value & ADDRESS_MASK);
    }
    let frame = new_table()?;
    // SAFETY: publishing a zeroed table; the barrier orders it before use.
    unsafe {
        entry.write_volatile(frame | TABLE | VALID);
        core::arch::asm!("dsb ishst", options(nostack));
    }
    Ok(frame)
}

fn publish(virtual_address: u64) {
    // SAFETY: TLB maintenance for one upper-half address.
    unsafe {
        core::arch::asm!(
            "dsb ishst",
            "tlbi vaae1is, {page}",
            "dsb ish",
            "isb",
            page = in(reg) (virtual_address >> 12) & 0xfff_ffff_ffff,
            options(nostack)
        );
    }
}

/// Maps a 2 MiB block in the upper half.
fn map_2m(virtual_address: u64, physical: u64, attributes: u64) -> Result<(), &'static str> {
    let root = TTBR1_ROOT.load(Ordering::Relaxed);
    let level1 = next_table(root, index(virtual_address, 0))?;
    let level2 = next_table(level1, index(virtual_address, 1))?;
    let entry = phys_to_virt(level2)
        .cast::<u64>()
        .wrapping_add(index(virtual_address, 2));
    // SAFETY: valid level-2 table; block descriptor (bits 1:0 = 01).
    unsafe { entry.write_volatile(physical | attributes | VALID) };
    Ok(())
}

/// Maps one 4 KiB page in the upper half.
pub fn map_4k(virtual_address: u64, physical: u64, attributes: u64) -> Result<(), &'static str> {
    let root = TTBR1_ROOT.load(Ordering::Relaxed);
    let level1 = next_table(root, index(virtual_address, 0))?;
    let level2 = next_table(level1, index(virtual_address, 1))?;
    let level3 = next_table(level2, index(virtual_address, 2))?;
    let entry = phys_to_virt(level3)
        .cast::<u64>()
        .wrapping_add(index(virtual_address, 3));
    // SAFETY: valid level-3 table; page descriptor (bits 1:0 = 11).
    unsafe {
        if entry.read_volatile() & VALID != 0 {
            return Err("page already mapped");
        }
        entry.write_volatile(physical | attributes | TABLE | VALID);
    }
    publish(virtual_address);
    Ok(())
}

/// Maps device registers (Device-nGnRnE, never executable) in the upper
/// half at HHDM_BASE + physical, and returns that virtual address.
pub fn map_device(physical: u64, size: u64) -> Option<u64> {
    const DEVICE: u64 = ACCESS_FLAG | PXN | UXN; // AttrIdx 0 = Device-nGnRnE
    let start = physical & !0xfff;
    let end = (physical + size).next_multiple_of(0x1000);
    let mut page = start;
    while page < end {
        if translate(HHDM_BASE + page) != Some(page) {
            map_4k(HHDM_BASE + page, page, DEVICE).ok()?;
        }
        page += 0x1000;
    }
    Some(HHDM_BASE + physical)
}

/// Hardware translation (AT S1E1R) of a kernel virtual address.
pub fn translate(virtual_address: u64) -> Option<u64> {
    let par: u64;
    // SAFETY: address translation instruction; result in PAR_EL1.
    unsafe {
        core::arch::asm!(
            "at s1e1r, {va}",
            "isb",
            "mrs {par}, par_el1",
            va = in(reg) virtual_address,
            par = out(reg) par,
            options(nostack)
        );
    }
    if par & 1 != 0 {
        return None;
    }
    Some((par & ADDRESS_MASK) | (virtual_address & 0xfff))
}

fn build_hhdm(regions: &[MemoryRegion]) -> Result<(), &'static str> {
    const CHUNK: u64 = 2 << 20;
    let mut mapped = 0u64;
    let mut next_unmapped = 0u64;
    let ram = regions.iter().filter(|region| {
        matches!(
            region.kind,
            MemoryKind::Usable | MemoryKind::BootloaderReclaimable | MemoryKind::Kernel
        )
    });
    for region in ram {
        let first = (region.base / CHUNK * CHUNK).max(next_unmapped);
        let end = (region.base + region.length).next_multiple_of(CHUNK);
        let mut physical = first;
        while physical < end {
            map_2m(HHDM_BASE + physical, physical, KERNEL_DATA)?;
            physical += CHUNK;
            mapped += CHUNK;
        }
        next_unmapped = next_unmapped.max(end);
    }
    // SAFETY: make the new block mappings visible before first use.
    unsafe {
        core::arch::asm!(
            "dsb ish",
            "tlbi vmalle1",
            "dsb ish",
            "isb",
            options(nostack)
        )
    };
    HHDM_READY.store(true, Ordering::Release);
    puts("[OK] HHDM: ");
    put_dec(mapped >> 20);
    puts(" MiB of RAM mapped at ");
    put_hex(HHDM_BASE);
    puts(" (XN, TTBR1)\n");
    Ok(())
}

fn grow_heap(bytes: usize) -> Option<(usize, usize)> {
    let bytes = (bytes as u64)
        .max(HEAP_GROW_MIN)
        .next_multiple_of(FRAME_SIZE);
    let mut top = HEAP_TOP.lock();
    let start = *top;
    if start + bytes > HEAP_BASE + HEAP_LIMIT {
        return None;
    }
    let mut mapped = 0;
    while mapped < bytes {
        let Some(frame) = allocate_frame() else {
            break;
        };
        if map_4k(start + mapped, frame, KERNEL_DATA).is_err() {
            free_frame(frame);
            break;
        }
        mapped += FRAME_SIZE;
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
    let mapped = map_4k(address as u64, frame, KERNEL_DATA).is_ok();
    if !mapped {
        free_frame(frame);
    }
    mapped
}

/// Takes the memory of one heap page back.
fn unmap_heap_page(address: usize) {
    let mut table = TTBR1_ROOT.load(Ordering::Relaxed);
    for level in 0..4 {
        let entry = phys_to_virt(table)
            .cast::<u64>()
            .wrapping_add(index(address as u64, level));
        // SAFETY: walking valid tables; the heap no longer uses the page.
        unsafe {
            let value = entry.read_volatile();
            if value & VALID == 0 {
                return;
            }
            table = value & ADDRESS_MASK;
            if level == 3 {
                entry.write_volatile(0);
                publish(address as u64);
                free_frame(table);
            }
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
    puts(", grows on demand up to 64 GiB\n");
    Ok(())
}

// ---------------------------------------------------------------------------
// User address spaces (TTBR0, 39-bit, 3 levels: L1 1 GiB, L2 2 MiB, L3 4 KiB).
//
// Every process table keeps L1 slot 1 = the kernel's 1 GiB RAM block
// (0x4000_0000..0x8000_0000: kernel image, boot stack, vectors, DTB) as an
// EL1-only, never-EL0-executable block. Everything else in the lower half
// belongs to the process. Devices are reached through TTBR1 (map_device).

/// First user address and the exclusive end of the 39-bit lower half.
pub const USER_START: u64 = 0x1_0000;
pub const USER_END: u64 = 1 << 39;
const KERNEL_HOLE: core::ops::Range<u64> = 0x4000_0000..0x8000_0000;
const AP_EL0: u64 = 1 << 6; // EL0 may access
const AP_READ_ONLY: u64 = 1 << 7;
const NOT_GLOBAL: u64 = 1 << 11;

static KERNEL_TTBR0: AtomicU64 = AtomicU64::new(0);

fn ttbr0() -> u64 {
    let value: u64;
    // SAFETY: reading TTBR0_EL1.
    unsafe { core::arch::asm!("mrs {}, ttbr0_el1", out(reg) value, options(nomem, nostack)) };
    value & ADDRESS_MASK
}

/// The boot TTBR0 table: kernel block + identity used by kernel threads.
pub fn kernel_ttbr0() -> u64 {
    let value = KERNEL_TTBR0.load(Ordering::Relaxed);
    if value != 0 {
        return value;
    }
    let value = ttbr0();
    KERNEL_TTBR0.store(value, Ordering::Relaxed);
    value
}

fn user_index(address: u64, level: u32) -> usize {
    // level 1: bits 38:30, level 2: 29:21, level 3: 20:12
    ((address >> (12 + 9 * (3 - level))) & 0x1ff) as usize
}

pub fn create_address_space() -> Option<u64> {
    let kernel = kernel_ttbr0();
    let root = new_table().ok()?;
    // SAFETY: fresh table and the boot table, both reached through the HHDM.
    unsafe {
        let block = phys_to_virt(kernel).cast::<u64>().add(1).read();
        phys_to_virt(root).cast::<u64>().add(1).write(block | UXN);
    }
    Some(root)
}

pub fn destroy_address_space(root: u64) {
    fn free_level(table: u64, level: u32) {
        let entries = phys_to_virt(table).cast::<u64>();
        for slot in 0..512 {
            if level == 1 && slot == 1 {
                continue; // shared kernel block
            }
            // SAFETY: walking a table owned by this address space.
            let value = unsafe { entries.add(slot).read() };
            // A PROT_NONE leaf is not VALID but still owns its frame.
            let owned = if level < 3 {
                value & VALID != 0 && value & TABLE != 0
            } else {
                value & ADDRESS_MASK != 0
            };
            if !owned {
                continue;
            }
            let next = value & ADDRESS_MASK;
            if level < 3 {
                free_level(next, level + 1);
            }
            free_frame(next);
        }
    }
    free_level(root, 1);
    free_frame(root);
}

fn in_user_range(address: u64) -> bool {
    (USER_START..USER_END).contains(&address) && !KERNEL_HOLE.contains(&address)
}

fn flush_user(root: u64, address: u64) {
    if ttbr0() == root {
        // SAFETY: TLB maintenance for one lower-half address.
        unsafe {
            core::arch::asm!(
                "dsb ishst",
                "tlbi vaae1is, {page}",
                "dsb ish",
                "isb",
                page = in(reg) (address >> 12) & 0xfff_ffff_ffff,
                options(nostack)
            );
        }
    }
}

pub fn map_user(root: u64, address: u64, frame: u64, writable: bool, executable: bool) -> bool {
    if !in_user_range(address) {
        return false;
    }
    let Ok(level2) = next_table(root, user_index(address, 1)) else {
        return false;
    };
    let Ok(level3) = next_table(level2, user_index(address, 2)) else {
        return false;
    };
    let entry = phys_to_virt(level3)
        .cast::<u64>()
        .wrapping_add(user_index(address, 3));
    let mut attributes = ATTR_NORMAL | INNER_SHAREABLE | ACCESS_FLAG | NOT_GLOBAL | AP_EL0 | PXN;
    if !writable {
        attributes |= AP_READ_ONLY;
    }
    if !executable {
        attributes |= UXN;
    }
    // SAFETY: valid level-3 table.
    unsafe {
        if entry.read_volatile() & VALID != 0 {
            return false;
        }
        entry.write_volatile(frame | attributes | TABLE | VALID);
    }
    flush_user(root, address);
    true
}

fn user_leaf(root: u64, address: u64) -> Option<*mut u64> {
    if !in_user_range(address) {
        return None;
    }
    let mut table = root;
    for level in 1..3 {
        let entry = phys_to_virt(table)
            .cast::<u64>()
            .wrapping_add(user_index(address, level));
        // SAFETY: walking valid tables.
        let value = unsafe { entry.read_volatile() };
        if value & VALID == 0 || value & TABLE == 0 {
            return None;
        }
        table = value & ADDRESS_MASK;
    }
    Some(
        phys_to_virt(table)
            .cast::<u64>()
            .wrapping_add(user_index(address, 3)),
    )
}

pub fn unmap_user(root: u64, address: u64) {
    let Some(entry) = user_leaf(root, address) else {
        return;
    };
    // SAFETY: valid leaf of a user address space.
    unsafe {
        let value = entry.read_volatile();
        if value & ADDRESS_MASK == 0 {
            return;
        }
        entry.write_volatile(0);
        flush_user(root, address);
        free_frame(value & ADDRESS_MASK);
    }
}

/// Whether a user page has a mapping, even when its protection cleared VALID.
pub fn user_mapped(root: u64, address: u64) -> bool {
    user_leaf(root, address).is_some_and(|entry| {
        // SAFETY: valid level-3 user entry.
        let value = unsafe { entry.read_volatile() };
        value & ADDRESS_MASK != 0 && value & AP_EL0 != 0
    })
}

pub fn user_translate(root: u64, address: u64, write: bool) -> Option<u64> {
    let entry = user_leaf(root, address)?;
    // SAFETY: valid leaf entry.
    let value = unsafe { entry.read_volatile() };
    if value & VALID == 0 || value & AP_EL0 == 0 || (write && value & AP_READ_ONLY != 0) {
        return None;
    }
    Some((value & ADDRESS_MASK) | (address & 0xfff))
}

/// Writes the data cache lines of a frame back to where instructions are
/// fetched from: `ic` alone would bring in what memory had before. QEMU keeps
/// no caches, so only hardware can tell when this is missing.
fn clean_dcache(frame: u64) {
    let start = phys_to_virt(frame);
    // SAFETY: cache maintenance by address over one frame in the direct map.
    unsafe {
        let ctr: u64;
        core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack));
        let line = 4usize << (ctr >> 16 & 15);
        for at in (0..FRAME_SIZE as usize).step_by(line) {
            core::arch::asm!("dc cvau, {}", in(reg) start.add(at), options(nostack));
        }
    }
}

fn flush_icache() {
    // SAFETY: cache maintenance after populating/modifying executable EL0 pages.
    unsafe {
        core::arch::asm!("dsb ish", "ic ialluis", "dsb ish", "isb", options(nostack));
    }
}

/// Deep-copies all mapped EL0 4 KiB pages into a fresh TTBR0 space (`fork`).
pub fn clone_address_space(root: u64) -> Option<u64> {
    let dst = create_address_space()?;
    let mut copied_exec = false;
    let l1 = phys_to_virt(root).cast::<u64>();
    for i1 in 0..512usize {
        if i1 == 1 {
            continue; // shared kernel block
        }
        // SAFETY: walking valid 3-level TTBR0 tables owned by `root`.
        let e1 = unsafe { l1.add(i1).read() };
        if e1 & VALID == 0 || e1 & TABLE == 0 {
            continue;
        }
        let l2 = phys_to_virt(e1 & ADDRESS_MASK).cast::<u64>();
        for i2 in 0..512usize {
            // SAFETY: walking valid page tables reached through present entries and mapped via
            // phys_to_virt; indices are < the table size.
            let e2 = unsafe { l2.add(i2).read() };
            if e2 & VALID == 0 || e2 & TABLE == 0 {
                continue;
            }
            let l3 = phys_to_virt(e2 & ADDRESS_MASK).cast::<u64>();
            for i3 in 0..512usize {
                // SAFETY: walking valid page tables reached through present entries and mapped
                // via phys_to_virt; indices are < the table size.
                let pte = unsafe { l3.add(i3).read() };
                if pte & ADDRESS_MASK == 0 || pte & AP_EL0 == 0 {
                    continue;
                }
                let va = ((i1 as u64) << 30) | ((i2 as u64) << 21) | ((i3 as u64) << 12);
                if !in_user_range(va) {
                    continue;
                }
                let Some(frame) = allocate_frame() else {
                    destroy_address_space(dst);
                    return None;
                };
                // SAFETY: copying 4 KiB page through HHDM.
                unsafe {
                    ptr::copy_nonoverlapping(
                        phys_to_virt(pte & ADDRESS_MASK),
                        phys_to_virt(frame),
                        FRAME_SIZE as usize,
                    );
                }
                let writable = pte & AP_READ_ONLY == 0;
                let executable = pte & UXN == 0;
                copied_exec |= executable;
                if executable {
                    clean_dcache(frame);
                }
                if !map_user(dst, va, frame, writable, executable) {
                    free_frame(frame);
                    destroy_address_space(dst);
                    return None;
                }
                // PROT_NONE: the child keeps the contents and the same protection.
                if pte & VALID == 0
                    && let Some(entry) = user_leaf(dst, va)
                {
                    // SAFETY: leaf just mapped in the not yet active child.
                    unsafe { entry.write_volatile((pte & !ADDRESS_MASK) | frame) };
                }
            }
        }
    }
    if copied_exec {
        flush_icache();
    }
    Some(dst)
}

/// Updates EL0 page protection flags if `address` is mapped.
pub fn protect_user(root: u64, address: u64, readable: bool, writable: bool, executable: bool) {
    let Some(entry) = user_leaf(root, address) else {
        return;
    };
    // SAFETY: valid level-3 user entry.
    unsafe {
        let value = entry.read_volatile();
        if value & AP_EL0 == 0 {
            return;
        }
        if !readable {
            // Clear VALID so the page faults on any access (PROT_NONE).
            entry.write_volatile(value & !(VALID | TABLE));
            flush_user(root, address);
            return;
        }
        let mut attributes =
            ATTR_NORMAL | INNER_SHAREABLE | ACCESS_FLAG | NOT_GLOBAL | AP_EL0 | PXN;
        if !writable {
            attributes |= AP_READ_ONLY;
        }
        if !executable {
            attributes |= UXN;
        }
        entry.write_volatile((value & ADDRESS_MASK) | attributes | TABLE | VALID);
    }
    flush_user(root, address);
    if executable {
        if let Some(frame) = user_translate(root, address & !0xfff, false) {
            clean_dcache(frame);
        }
        flush_icache();
    }
}

/// Installs a process table (or the kernel's) in TTBR0.
pub fn switch_ttbr0(root: u64) {
    if ttbr0() == root {
        return;
    }
    // SAFETY: the new table maps the kernel block like the old one.
    unsafe {
        core::arch::asm!(
            "msr ttbr0_el1, {root}",
            "isb",
            "tlbi vmalle1",
            "dsb ish",
            "ic ialluis",
            "dsb ish",
            "isb",
            root = in(reg) root,
            options(nostack)
        );
    }
}

/// Read-only walk of the user pages in `start..end`, for `/proc/self/maps` and
/// resident accounting. `flags` are `iron_core::process::PAGE_*`.
pub fn user_pages(root: u64, start: u64, end: u64, visit: &mut dyn FnMut(u64, u8)) {
    use iron_core::process::{PAGE_EXEC, PAGE_READ, PAGE_RESIDENT, PAGE_WRITE};
    fn walk(table: u64, level: u32, base: u64, range: (u64, u64), visit: &mut dyn FnMut(u64, u8)) {
        let size = 1u64 << (12 + 9 * (3 - level));
        for slot in 0..512u64 {
            let address = base + slot * size;
            if address >= range.1 || address + size <= range.0 {
                continue;
            }
            // SAFETY: walking a table of this address space.
            let value = unsafe {
                phys_to_virt(table)
                    .cast::<u64>()
                    .wrapping_add(slot as usize)
                    .read_volatile()
            };
            if level < 3 {
                if value & VALID != 0 && value & TABLE != 0 {
                    walk(value & ADDRESS_MASK, level + 1, address, range, visit);
                }
            } else if value & AP_EL0 != 0 && value & ADDRESS_MASK != 0 {
                let mut flags = PAGE_RESIDENT;
                if value & VALID != 0 {
                    flags |= PAGE_READ;
                    if value & AP_READ_ONLY == 0 {
                        flags |= PAGE_WRITE;
                    }
                    if value & UXN == 0 {
                        flags |= PAGE_EXEC;
                    }
                }
                visit(address, flags);
            }
        }
    }
    walk(root, 1, 0, (start, end), visit);
}
