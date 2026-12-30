//! x86-64 memory management: boot memory map, physical frame allocator,
//! higher-half direct map (HHDM) of all RAM, 4-level page mapper and the
//! kernel heap.
//!
//! Virtual layout (4-level paging, 48-bit):
//!   0x0000_0000_0000_0000 .. 4 GiB   bootstrap identity map (kernel lives here
//!                                    until the higher-half move in H5)
//!   0xFFFF_8000_0000_0000 ..         HHDM: physical address + HHDM_BASE, NX
//!   0xFFFF_C000_0000_0000 ..         kernel heap, 4 KiB pages, NX

use crate::serial;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use iron_core::boot_info;
use iron_core::frame_allocator::{FRAME_SIZE, FrameAllocator};
use iron_core::heap::{KernelHeap, Pages};
use iron_core::memory::{MemoryKind, MemoryMapBuilder};
use iron_core::sync::SpinLock;

pub const HHDM_BASE: u64 = 0xffff_8000_0000_0000;
pub const HEAP_BASE: u64 = 0xffff_c000_0000_0000;
const HEAP_LIMIT: u64 = 64 << 30;
const HEAP_INITIAL: u64 = 1 << 20;
const HEAP_GROW_MIN: u64 = 1 << 20;
const IDENTITY_LIMIT: u64 = 4 << 30;
const FIRST_MIB: u64 = 1 << 20;
const MAX_REGIONS: usize = 160;

const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const HUGE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;
/// Software-only leaf bits (the CPU ignores them): the page is reserved and
/// materialises on first touch, and it is readable.
const SW_MAPPED: u64 = 1 << 9;
const SW_READ: u64 = 1 << 10;

#[global_allocator]
pub static HEAP: KernelHeap = KernelHeap::new();

static FRAMES: SpinLock<Option<FrameAllocator<'static>>> = SpinLock::new(None);
static HHDM_READY: AtomicBool = AtomicBool::new(false);
static NX: AtomicU64 = AtomicU64::new(0);
static HEAP_TOP: SpinLock<u64> = SpinLock::new(HEAP_BASE);
static USABLE_BYTES: AtomicU64 = AtomicU64::new(0);
static MULTIBOOT2_INFO: AtomicU64 = AtomicU64::new(0);

/// Physical address of the Multiboot2 information (0 for the native loader).
pub fn multiboot2_info() -> u64 {
    MULTIBOOT2_INFO.load(Ordering::Relaxed)
}
/// Kernel-only page tables: low 4 MiB (low BIOS/VGA + kernel image) + the upper half.
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);

/// User mappings live in [USER_START, USER_END): above the kernel's low
/// 2 MiB window and inside the canonical lower half. `lld` links static x86-64
/// programs at 0x200000; build.sh checks that the kernel ends below it.
pub const USER_START: u64 = 0x20_0000;
pub const USER_END: u64 = 0x0000_7fff_ffff_f000;
static mut BUILDER: MemoryMapBuilder<MAX_REGIONS> = MemoryMapBuilder::new();

unsafe extern "C" {
    static __kernel_start: u8;
    static __initramfs_start: u8;
    static __kernel_end: u8;
}

/// Where the boot memory map comes from.
pub enum BootInfo {
    /// IRON OS native loader: E820 table at this physical address.
    E820(u32),
    /// Multiboot2 information structure at this physical address.
    Multiboot2(u32),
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

/// Translates a physical address to a kernel-accessible pointer.
pub fn phys_to_virt(physical: u64) -> *mut u8 {
    if HHDM_READY.load(Ordering::Acquire) {
        (physical + HHDM_BASE) as *mut u8
    } else {
        debug_assert!(physical < IDENTITY_LIMIT);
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

/// Gives the packed programs' memory back once they are unpacked.
pub fn release_initramfs() {
    let start = &raw const __initramfs_start as u64;
    let end = &raw const __kernel_end as u64;
    for frame in (start..end).step_by(FRAME_SIZE as usize) {
        free_frame(frame);
    }
}

/// Builds the memory map, the frame allocator, the HHDM and the heap.
/// Returns an error message when memory management cannot be enabled.
pub fn init(boot: BootInfo) -> Result<(), &'static str> {
    enable_nx();
    // SAFETY: single-threaded early boot; BUILDER is only used here.
    // `&mut *(&raw mut X)` is required: Rust 2024 rejects `&mut X` on a `static mut`.
    #[allow(clippy::deref_addrof)]
    let builder = unsafe { &mut *(&raw mut BUILDER) };
    // SAFETY: both structures lie in the identity-mapped first 4 GiB and
    // were written by the loader that entered the kernel.
    match boot {
        BootInfo::E820(address) => {
            let count = unsafe { boot_info::add_e820(address as usize as *const u8, builder)? };
            serial::write_str("[OK] Memory map: BIOS E820, ");
            serial::write_dec(count as u64);
            serial::write_str(" entries\n");
        }
        BootInfo::Multiboot2(address) => {
            MULTIBOOT2_INFO.store(address as u64, Ordering::Relaxed);
            // SAFETY: both structures lie in the identity-mapped first 4 GiB and were written
            // by the loader that entered the kernel.
            unsafe {
                boot_info::add_multiboot2(address as usize as *const u8, address as u64, builder)?
            };
            serial::write_str("[OK] Memory map: Multiboot2\n");
        }
    }
    // Real-mode IVT/BDA, the E820 buffer, EBDA, VGA and BIOS ROM all live in
    // the first MiB; the kernel itself sits at 1 MiB..__kernel_end.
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
    print_map(map.regions());

    let usable = map.usable_bytes();
    let end = map.usable_end();
    if usable == 0 || end <= FIRST_MIB {
        return Err("no usable RAM above 1 MiB");
    }
    let frame_count = usize::try_from(end / FRAME_SIZE).map_err(|_| "RAM too large")?;
    let bitmap_bytes = FrameAllocator::bitmap_bytes(frame_count) as u64;
    let storage = (2 * bitmap_bytes).div_ceil(FRAME_SIZE) * FRAME_SIZE;

    // Bitmaps go in the first usable region, below 4 GiB (identity-mapped),
    // that can hold them.
    let bitmap_base = map
        .regions()
        .iter()
        .filter(|region| region.is_usable())
        .find_map(|region| {
            let start = region.base.max(kernel_end).next_multiple_of(FRAME_SIZE);
            let end = region.end()?.min(IDENTITY_LIMIT);
            (start + storage <= end).then_some(start)
        })
        .ok_or("no room for the frame bitmaps")?;

    // SAFETY: the range is usable RAM, identity-mapped, and reserved below
    // before any frame is handed out.
    let (allocated, managed) = unsafe {
        let base = bitmap_base as *mut u8;
        (
            core::slice::from_raw_parts_mut(base, bitmap_bytes as usize),
            core::slice::from_raw_parts_mut(base.add(bitmap_bytes as usize), bitmap_bytes as usize),
        )
    };
    let mut frames = FrameAllocator::new(0, frame_count, allocated, managed)
        .map_err(|_| "allocator setup failed")?;
    for region in map.regions().iter().filter(|region| region.is_usable()) {
        frames
            .add_usable_region(*region)
            .map_err(|_| "allocator region failed")?;
    }
    frames
        .reserve_range(bitmap_base, storage)
        .map_err(|_| "bitmap reservation failed")?;
    frames
        .reserve_range(initramfs, kernel_end - initramfs)
        .map_err(|_| "initramfs reservation failed")?;
    *FRAMES.lock() = Some(frames);
    USABLE_BYTES.store(usable, Ordering::Relaxed);

    serial::write_str("[OK] Frame allocator: ");
    serial::write_dec(free_frame_bytes() / (1024 * 1024));
    serial::write_str(" MiB free in 4 KiB frames; bitmaps at ");
    serial::write_hex64(bitmap_base);
    serial::write_str("\n");

    build_hhdm(map.regions())?;
    init_heap()?;
    enter_kernel_space()
}

/// Leaves the boot identity map: the bitmaps move to the HHDM and the
/// kernel switches to page tables that only keep the low 2 MiB (kernel
/// image, boot stacks) plus the shared upper half. Everything above 2 MiB in
/// the lower half is then free for user processes.
fn enter_kernel_space() -> Result<(), &'static str> {
    // SAFETY: the bitmaps are RAM covered by the HHDM.
    unsafe {
        FRAMES
            .lock()
            .as_mut()
            .ok_or("no frame allocator")?
            .relocate(HHDM_BASE as usize)
    };
    let boot_root = read_cr3();
    let root = new_table()?;
    let pdpt = new_table()?;
    let pd = new_table()?;
    // SAFETY: fresh tables reached through the HHDM.
    unsafe {
        let root_entries = phys_to_virt(root).cast::<u64>();
        let boot_entries = phys_to_virt(boot_root).cast::<u64>();
        for slot in 256..512 {
            root_entries.add(slot).write(boot_entries.add(slot).read());
        }
        root_entries.write(pdpt | PRESENT | WRITABLE);
        phys_to_virt(pdpt)
            .cast::<u64>()
            .write(pd | PRESENT | WRITABLE);
        // Kernel image (0x100000..), boot data and IST stacks: supervisor only (0..4 MiB).
        let pd_entries = phys_to_virt(pd).cast::<u64>();
        pd_entries.write(PRESENT | WRITABLE | HUGE);
        pd_entries
            .add(1)
            .write((2 << 20) | PRESENT | WRITABLE | HUGE);
        core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack));
    }
    KERNEL_ROOT.store(root, Ordering::Relaxed);
    serial::write_str("[OK] Kernel address space: identity map dropped; user range ");
    serial::write_hex64(USER_START);
    serial::write_str(" - ");
    serial::write_hex64(USER_END);
    serial::write_str("\n");
    Ok(())
}

pub fn kernel_root() -> u64 {
    KERNEL_ROOT.load(Ordering::Relaxed)
}

/// New user address space sharing the kernel's mappings. Returns its root.
pub fn create_address_space() -> Option<u64> {
    let kernel = kernel_root();
    let root = new_table().ok()?;
    let pdpt = new_table().ok()?;
    let pd = new_table().ok()?;
    // SAFETY: fresh tables reached through the HHDM.
    unsafe {
        let entries = phys_to_virt(root).cast::<u64>();
        let kernel_entries = phys_to_virt(kernel).cast::<u64>();
        for slot in 256..512 {
            entries.add(slot).write(kernel_entries.add(slot).read());
        }
        entries.write(pdpt | PRESENT | WRITABLE | USER);
        phys_to_virt(pdpt)
            .cast::<u64>()
            .write(pd | PRESENT | WRITABLE | USER);
        // Only the first 2 MiB stay the kernel's; user space starts after.
        phys_to_virt(pd)
            .cast::<u64>()
            .write(PRESENT | WRITABLE | HUGE);
    }
    Some(root)
}

/// Frees every user page and table of an address space (not the shared
/// kernel half). The space must not be active.
pub fn destroy_address_space(root: u64) {
    fn free_level(table: u64, level: u32, first: usize, last: usize) {
        let entries = phys_to_virt(table).cast::<u64>();
        for slot in first..last {
            // SAFETY: walking a valid table owned by the address space.
            let value = unsafe { entries.add(slot).read() };
            // A PROT_NONE leaf is not present but still owns its frame.
            let owns_frame = value & PRESENT != 0 || (level == 0 && value & ADDRESS_MASK != 0);
            if !owns_frame || value & HUGE != 0 {
                continue; // absent, or the shared kernel 2 MiB page
            }
            let next = value & ADDRESS_MASK;
            if level > 0 {
                free_level(next, level - 1, 0, 512);
            }
            free_frame(next);
        }
    }
    free_level(root, 3, 0, 256);
    free_frame(root);
}

/// Maps a user page in `root`. Intermediate tables get USER|WRITABLE; the
/// leaf carries the real permissions.
pub fn map_user(
    root: u64,
    virtual_address: u64,
    physical: u64,
    writable: bool,
    executable: bool,
) -> bool {
    if !(USER_START..USER_END).contains(&virtual_address) {
        return false;
    }
    let walk = || -> Result<u64, &'static str> {
        let pdpt = next_table_with(root, index(virtual_address, 3), USER)?;
        let pd = next_table_with(pdpt, index(virtual_address, 2), USER)?;
        next_table_with(pd, index(virtual_address, 1), USER)
    };
    let Ok(pt) = walk() else {
        return false;
    };
    let entry = phys_to_virt(pt)
        .cast::<u64>()
        .wrapping_add(index(virtual_address, 0));
    let mut flags = PRESENT | USER;
    if writable {
        flags |= WRITABLE;
    }
    if !executable {
        flags |= NX.load(Ordering::Relaxed);
    }
    // SAFETY: valid page table entry.
    unsafe {
        if entry.read_volatile() & PRESENT != 0 {
            return false;
        }
        entry.write_volatile(physical | flags);
    }
    if read_cr3() == root {
        invalidate(virtual_address);
    }
    true
}

/// Reserves a demand-zero user page: the leaf exists with its permissions but
/// without a frame or PRESENT bit, so a fault materialises it later.
pub fn reserve_user(
    root: u64,
    virtual_address: u64,
    readable: bool,
    writable: bool,
    executable: bool,
) -> bool {
    if !(USER_START..USER_END).contains(&virtual_address) {
        return false;
    }
    let walk = || -> Result<u64, &'static str> {
        let pdpt = next_table_with(root, index(virtual_address, 3), USER)?;
        let pd = next_table_with(pdpt, index(virtual_address, 2), USER)?;
        next_table_with(pd, index(virtual_address, 1), USER)
    };
    let Ok(pt) = walk() else {
        return false;
    };
    let entry = phys_to_virt(pt)
        .cast::<u64>()
        .wrapping_add(index(virtual_address, 0));
    let mut flags = USER | SW_MAPPED;
    if readable {
        flags |= SW_READ;
    }
    if writable {
        flags |= WRITABLE;
    }
    if !executable {
        flags |= NX.load(Ordering::Relaxed);
    }
    // SAFETY: valid page table entry.
    unsafe {
        if entry.read_volatile() & (PRESENT | ADDRESS_MASK | SW_MAPPED) != 0 {
            return false;
        }
        entry.write_volatile(flags);
    }
    if read_cr3() == root {
        invalidate(virtual_address);
    }
    true
}

/// Unmaps a user page and returns its frame to the allocator.
pub fn unmap_user(root: u64, virtual_address: u64) {
    let Some(entry) = user_entry(root, virtual_address) else {
        return;
    };
    // SAFETY: valid leaf entry of a user address space.
    unsafe {
        let value = entry.read_volatile();
        if value & ADDRESS_MASK != 0 {
            // Mapped or PROT_NONE: both own a frame.
            entry.write_volatile(0);
            free_frame(value & ADDRESS_MASK);
        } else if value & (USER | SW_MAPPED) != 0 {
            // A reservation never had a frame.
            entry.write_volatile(0);
        } else {
            return;
        }
    }
    if read_cr3() == root {
        invalidate(virtual_address);
    }
}

/// Leaf entry pointer for a user address, if all intermediate tables exist.
fn user_entry(root: u64, virtual_address: u64) -> Option<*mut u64> {
    if !(USER_START..USER_END).contains(&virtual_address) {
        return None;
    }
    let mut table = root;
    for level in (1..4).rev() {
        let entry = phys_to_virt(table)
            .cast::<u64>()
            .wrapping_add(index(virtual_address, level));
        // SAFETY: walking valid tables.
        let value = unsafe { entry.read_volatile() };
        if value & PRESENT == 0 || value & HUGE != 0 || value & USER == 0 {
            return None;
        }
        table = value & ADDRESS_MASK;
    }
    Some(
        phys_to_virt(table)
            .cast::<u64>()
            .wrapping_add(index(virtual_address, 0)),
    )
}

/// Whether a user page has a mapping, even when its protection cleared PRESENT
/// (glibc reserves thread stacks with `mmap(PROT_NONE)` and mprotects them later).
pub fn user_mapped(root: u64, virtual_address: u64) -> bool {
    user_entry(root, virtual_address).is_some_and(|entry| {
        // SAFETY: valid leaf PTE of `root`.
        let value = unsafe { entry.read_volatile() };
        value & USER != 0
            && (value & PRESENT != 0 || value & ADDRESS_MASK != 0 || value & SW_MAPPED != 0)
    })
}

/// Physical address behind a user address, checking user (and write) rights.
pub fn user_translate(root: u64, virtual_address: u64, write: bool) -> Option<u64> {
    let entry = user_entry(root, virtual_address)?;
    // SAFETY: valid leaf entry.
    let value = unsafe { entry.read_volatile() };
    if value & PRESENT == 0 || value & USER == 0 || (write && value & WRITABLE == 0) {
        return None;
    }
    Some((value & ADDRESS_MASK) | (virtual_address & 0xfff))
}

/// Deep-copies all mapped user 4 KiB pages into a fresh address space (`fork`).
pub fn clone_address_space(root: u64) -> Option<u64> {
    let dst = create_address_space()?;
    let nx = NX.load(Ordering::Relaxed);
    let pml4 = phys_to_virt(root).cast::<u64>();
    for i3 in 0..256usize {
        // SAFETY: walking valid PML4 table owned by `root`.
        let e3 = unsafe { pml4.add(i3).read() };
        if e3 & PRESENT == 0 || e3 & HUGE != 0 || e3 & USER == 0 {
            continue;
        }
        let pdpt = phys_to_virt(e3 & ADDRESS_MASK).cast::<u64>();
        for i2 in 0..512usize {
            // SAFETY: walking valid page tables reached through present entries and mapped via
            // phys_to_virt; indices are < the table size.
            let e2 = unsafe { pdpt.add(i2).read() };
            if e2 & PRESENT == 0 || e2 & HUGE != 0 || e2 & USER == 0 {
                continue;
            }
            let pd = phys_to_virt(e2 & ADDRESS_MASK).cast::<u64>();
            for i1 in 0..512usize {
                // SAFETY: walking valid page tables reached through present entries and mapped
                // via phys_to_virt; indices are < the table size.
                let e1 = unsafe { pd.add(i1).read() };
                if e1 & PRESENT == 0 || e1 & HUGE != 0 || e1 & USER == 0 {
                    continue;
                }
                let pt = phys_to_virt(e1 & ADDRESS_MASK).cast::<u64>();
                for i0 in 0..512usize {
                    // SAFETY: walking valid page tables reached through present entries and
                    // mapped via phys_to_virt; indices are < the table size.
                    let pte = unsafe { pt.add(i0).read() };
                    if pte & USER == 0 {
                        continue;
                    }
                    let va = ((i3 as u64) << 39)
                        | ((i2 as u64) << 30)
                        | ((i1 as u64) << 21)
                        | ((i0 as u64) << 12);
                    if !(USER_START..USER_END).contains(&va) {
                        continue;
                    }
                    if pte & PRESENT == 0 && pte & ADDRESS_MASK == 0 {
                        if pte & SW_MAPPED != 0
                            && !reserve_user(
                                dst,
                                va,
                                pte & SW_READ != 0,
                                pte & WRITABLE != 0,
                                pte & nx == 0,
                            )
                        {
                            destroy_address_space(dst);
                            return None;
                        }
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
                    let writable = pte & WRITABLE != 0;
                    let executable = nx == 0 || pte & nx == 0;
                    if !map_user(dst, va, frame, writable, executable) {
                        free_frame(frame);
                        destroy_address_space(dst);
                        return None;
                    }
                    // PROT_NONE: the child keeps the contents and the same protection.
                    if pte & PRESENT == 0
                        && let Some(entry) = user_entry(dst, va)
                    {
                        // SAFETY: leaf just mapped in the not yet active child.
                        unsafe { entry.write_volatile((pte & !ADDRESS_MASK) | frame) };
                    }
                }
            }
        }
    }
    Some(dst)
}

/// Updates user-page protection flags if `virtual_address` is mapped. Reserved
/// pages keep their frame out of memory: the new rights are recorded and the
/// page materialises on first touch.
pub fn protect_user(
    root: u64,
    virtual_address: u64,
    readable: bool,
    writable: bool,
    executable: bool,
) {
    let Some(entry) = user_entry(root, virtual_address) else {
        return;
    };
    let nx = NX.load(Ordering::Relaxed);
    // SAFETY: valid leaf PTE of `root`.
    unsafe {
        let value = entry.read_volatile();
        if value & USER == 0 {
            return;
        }
        let mut flags = USER | SW_MAPPED;
        if readable {
            flags |= SW_READ;
        }
        if writable {
            flags |= WRITABLE;
        }
        if !executable {
            flags |= nx;
        }
        if readable && value & PRESENT != 0 {
            flags |= PRESENT;
        }
        entry.write_volatile((value & ADDRESS_MASK) | flags);
    }
    if read_cr3() == root {
        invalidate(virtual_address);
    }
}

/// Materialises a reserved or PROT_NONE page after a user fault. Returns false
/// when the access is a real protection violation and the process must die.
pub fn fault_user(root: u64, address: u64, write: bool, execute: bool) -> bool {
    let Some(entry) = user_entry(root, address) else {
        return false;
    };
    let nx = NX.load(Ordering::Relaxed);
    // SAFETY: valid leaf PTE of `root`.
    let value = unsafe { entry.read_volatile() };
    if value & USER == 0 || value & PRESENT != 0 {
        return false;
    }
    if value & (SW_MAPPED | ADDRESS_MASK) == 0 {
        return false;
    }
    if execute {
        if nx != 0 && value & nx != 0 {
            return false;
        }
    } else if write {
        if value & WRITABLE == 0 {
            return false;
        }
    } else if value & SW_READ == 0 {
        return false;
    }
    let frame = if value & ADDRESS_MASK != 0 {
        value & ADDRESS_MASK
    } else {
        let Some(frame) = allocate_frame() else {
            return false;
        };
        // SAFETY: fresh frame reached through the direct map.
        unsafe { ptr::write_bytes(phys_to_virt(frame), 0, FRAME_SIZE as usize) };
        frame
    };
    // SAFETY: valid leaf PTE.
    unsafe {
        entry.write_volatile((value & !ADDRESS_MASK & !PRESENT) | frame | PRESENT);
    }
    if read_cr3() == root {
        invalidate(address);
    }
    true
}

fn print_map(regions: &[iron_core::memory::MemoryRegion]) {
    for region in regions {
        serial::write_str("       ");
        serial::write_hex64(region.base);
        serial::write_str(" - ");
        serial::write_hex64(region.base + region.length);
        serial::write_str(" ");
        serial::write_str(region.kind.name());
        serial::write_str("\n");
    }
}

fn enable_nx() {
    // SAFETY: CPUID and EFER access are architectural in long mode.
    unsafe {
        let max_extended = core::arch::x86_64::__cpuid(0x8000_0000).eax;
        if max_extended < 0x8000_0001 {
            return;
        }
        if core::arch::x86_64::__cpuid(0x8000_0001).edx & (1 << 20) == 0 {
            return;
        }
        let (low, high): (u32, u32);
        core::arch::asm!("rdmsr", in("ecx") 0xC000_0080u32, out("eax") low, out("edx") high, options(nomem, nostack));
        core::arch::asm!("wrmsr", in("ecx") 0xC000_0080u32, in("eax") low | (1 << 11), in("edx") high, options(nomem, nostack));
    }
    NX.store(NO_EXECUTE, Ordering::Relaxed);
}

fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: reading CR3 has no side effects.
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) value, options(nomem, nostack)) };
    value & ADDRESS_MASK
}

fn invalidate(virtual_address: u64) {
    // SAFETY: invlpg only drops a TLB entry.
    unsafe { core::arch::asm!("invlpg [{}]", in(reg) virtual_address, options(nostack)) };
}

/// Allocates and zeroes a page-table frame. Before the HHDM exists the frame
/// must be identity-mapped (below 4 GiB).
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

/// Returns the next-level table for `entry`, creating it when absent.
fn next_table(table: u64, index: usize) -> Result<u64, &'static str> {
    next_table_with(table, index, 0)
}

fn next_table_with(table: u64, index: usize, extra: u64) -> Result<u64, &'static str> {
    let entry = phys_to_virt(table).cast::<u64>().wrapping_add(index);
    // SAFETY: `table` is a valid page-table frame.
    let value = unsafe { entry.read_volatile() };
    if value & PRESENT != 0 {
        if value & HUGE != 0 {
            return Err("address already covered by a huge page");
        }
        return Ok(value & ADDRESS_MASK);
    }
    let frame = new_table()?;
    // Intermediate entries are permissive; leaf entries carry the real rights.
    // SAFETY: writing a valid table entry.
    unsafe { entry.write_volatile(frame | PRESENT | WRITABLE | extra) };
    Ok(frame)
}

const fn index(address: u64, level: u32) -> usize {
    ((address >> (12 + 9 * level)) & 0x1ff) as usize
}

/// Maps a 2 MiB page (used for the HHDM).
fn map_2m(virtual_address: u64, physical: u64, flags: u64) -> Result<(), &'static str> {
    let pml4 = read_cr3();
    let pdpt = next_table(pml4, index(virtual_address, 3))?;
    let pd = next_table(pdpt, index(virtual_address, 2))?;
    let entry = phys_to_virt(pd)
        .cast::<u64>()
        .wrapping_add(index(virtual_address, 1));
    // SAFETY: valid page directory entry.
    unsafe { entry.write_volatile(physical | flags | HUGE | PRESENT) };
    Ok(())
}

/// Maps one 4 KiB page.
pub fn map_4k(virtual_address: u64, physical: u64, flags: u64) -> Result<(), &'static str> {
    let pml4 = read_cr3();
    let pdpt = next_table(pml4, index(virtual_address, 3))?;
    let pd = next_table(pdpt, index(virtual_address, 2))?;
    let pt = next_table(pd, index(virtual_address, 1))?;
    let entry = phys_to_virt(pt)
        .cast::<u64>()
        .wrapping_add(index(virtual_address, 0));
    // SAFETY: valid page table entry.
    unsafe {
        if entry.read_volatile() & PRESENT != 0 {
            return Err("page already mapped");
        }
        entry.write_volatile(physical | flags | PRESENT);
    }
    invalidate(virtual_address);
    Ok(())
}

/// Physical address mapped at `virtual_address`, if any.
pub fn translate(virtual_address: u64) -> Option<u64> {
    let mut table = read_cr3();
    for level in (0..4).rev() {
        let entry = phys_to_virt(table)
            .cast::<u64>()
            .wrapping_add(index(virtual_address, level));
        // SAFETY: walking valid tables.
        let value = unsafe { entry.read_volatile() };
        if value & PRESENT == 0 {
            return None;
        }
        if level == 0 || value & HUGE != 0 {
            let page_size = 1u64 << (12 + 9 * level);
            let base = value & ADDRESS_MASK & !(page_size - 1);
            return Some(base + (virtual_address & (page_size - 1)));
        }
        table = value & ADDRESS_MASK;
    }
    None
}

/// Maps every 2 MiB chunk that contains RAM. Gaps and firmware "reserved"
/// windows (the PCI hole, chipset ranges) are left unmapped so device memory
/// never gets a cacheable mapping; drivers map those individually, uncached.
fn build_hhdm(regions: &[iron_core::memory::MemoryRegion]) -> Result<(), &'static str> {
    const CHUNK: u64 = 2 << 20;
    let nx = NX.load(Ordering::Relaxed);
    let mut mapped = 0u64;
    let mut next_unmapped = 0u64;
    // RAM-backed kinds, plus the first MiB (BIOS data and boot information).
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
        let first = (region.base / CHUNK * CHUNK).max(next_unmapped);
        let end = (region.base + region.length).next_multiple_of(CHUNK);
        let mut physical = first;
        while physical < end {
            map_2m(HHDM_BASE + physical, physical, WRITABLE | nx)?;
            physical += CHUNK;
            mapped += CHUNK;
        }
        next_unmapped = next_unmapped.max(end);
    }
    HHDM_READY.store(true, Ordering::Release);
    serial::write_str("[OK] HHDM: ");
    serial::write_dec(mapped / (1024 * 1024));
    serial::write_str(" MiB of memory mapped at ");
    serial::write_hex64(HHDM_BASE);
    serial::write_str(if nx != 0 {
        " (NX)\n"
    } else {
        " (no NX support)\n"
    });
    Ok(())
}

/// Maps `bytes` (rounded up to pages) at the heap top; returns the new range.
fn grow_heap(bytes: usize) -> Option<(usize, usize)> {
    let bytes = (bytes as u64)
        .max(HEAP_GROW_MIN)
        .next_multiple_of(FRAME_SIZE);
    let nx = NX.load(Ordering::Relaxed);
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
        if map_4k(start + mapped, frame, WRITABLE | nx).is_err() {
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
    let nx = NX.load(Ordering::Relaxed);
    let mapped = map_4k(address as u64, frame, WRITABLE | nx).is_ok();
    if !mapped {
        free_frame(frame);
    }
    mapped
}

/// Takes the memory of one heap page back.
fn unmap_heap_page(address: usize) {
    let mut table = read_cr3();
    for level in (0..4).rev() {
        let entry = phys_to_virt(table)
            .cast::<u64>()
            .wrapping_add(index(address as u64, level));
        // SAFETY: walking valid tables; the heap no longer uses the page.
        unsafe {
            let value = entry.read_volatile();
            if value & PRESENT == 0 {
                return;
            }
            table = value & ADDRESS_MASK;
            if level == 0 {
                entry.write_volatile(0);
                invalidate(address as u64);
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
    serial::write_str("[OK] Kernel heap at ");
    serial::write_hex64(start as u64);
    serial::write_str(", grows on demand up to 64 GiB\n");
    Ok(())
}

/// Like `map_device`, write-combining when the CPU has PAT (else unchanged).
/// Without it every store to the framebuffer is a separate bus write.
pub fn map_framebuffer(physical: u64, size: u64) -> Option<u64> {
    // PTE bit 7 selects PAT entry 4, which nothing else uses.
    let combining = if enable_write_combining() { 1 << 7 } else { 0 };
    let mut page = physical & !0xfff;
    let end = physical.checked_add(size)?.next_multiple_of(0x1000);
    while page < end {
        if translate(HHDM_BASE + page) != Some(page) {
            map_4k(HHDM_BASE + page, page, WRITABLE | NO_EXECUTE | combining).ok()?;
        }
        page += 0x1000;
    }
    Some(HHDM_BASE + physical)
}

/// Sets PAT entry 4 to write-combining; false without PAT.
fn enable_write_combining() -> bool {
    if core::arch::x86_64::__cpuid(1).edx & (1 << 16) == 0 {
        return false;
    }
    let (low, high): (u32, u32);
    // SAFETY: IA32_PAT exists (checked above); only entry 4 changes.
    unsafe {
        core::arch::asm!("rdmsr", in("ecx") 0x277u32, out("eax") low, out("edx") high);
        core::arch::asm!("wrmsr", in("ecx") 0x277u32, in("eax") low,
            in("edx") (high & !0xff) | 0x01);
    }
    true
}

/// Maps device memory (e.g. a PCI framebuffer BAR) into the HHDM at
/// `HHDM_BASE + physical`, writable and never executable. Returns the
/// virtual address.
pub fn map_device(physical: u64, size: u64) -> Option<u64> {
    let start = physical & !0xfff;
    let end = (physical + size).next_multiple_of(0x1000);
    let mut page = start;
    while page < end {
        if translate(HHDM_BASE + page) != Some(page) {
            map_4k(HHDM_BASE + page, page, WRITABLE | NO_EXECUTE).ok()?;
        }
        page += 0x1000;
    }
    Some(HHDM_BASE + physical)
}

/// Read-only walk of the user pages in `start..end`, for `/proc/self/maps` and
/// resident accounting. `flags` are `iron_core::process::PAGE_*`.
pub fn user_pages(root: u64, start: u64, end: u64, visit: &mut dyn FnMut(u64, u8)) {
    use iron_core::process::{PAGE_EXEC, PAGE_READ, PAGE_RESIDENT, PAGE_WRITE};
    fn walk(table: u64, level: u32, base: u64, range: (u64, u64), visit: &mut dyn FnMut(u64, u8)) {
        let size = 1u64 << (12 + 9 * level);
        // The top level covers only the user half.
        let slots = if level == 3 { 256 } else { 512 };
        for slot in 0..slots {
            let address = base + slot as u64 * size;
            if address >= range.1 || address + size <= range.0 {
                continue;
            }
            // SAFETY: walking a valid table of the address space.
            let value = unsafe {
                phys_to_virt(table)
                    .cast::<u64>()
                    .wrapping_add(slot)
                    .read_volatile()
            };
            if level > 0 {
                if value & PRESENT != 0 && value & HUGE == 0 && value & USER != 0 {
                    walk(value & ADDRESS_MASK, level - 1, address, range, visit);
                }
            } else if value & USER != 0 && value & (PRESENT | ADDRESS_MASK | SW_MAPPED) != 0 {
                let present = value & PRESENT != 0;
                let mut flags = 0;
                if present || value & (SW_MAPPED | SW_READ) == SW_MAPPED | SW_READ {
                    flags |= PAGE_READ;
                    if value & WRITABLE != 0 {
                        flags |= PAGE_WRITE;
                    }
                    if value & NO_EXECUTE == 0 {
                        flags |= PAGE_EXEC;
                    }
                }
                if value & ADDRESS_MASK != 0 {
                    flags |= PAGE_RESIDENT;
                }
                visit(address, flags);
            }
        }
    }
    walk(root, 3, 0, (start, end), visit);
}
