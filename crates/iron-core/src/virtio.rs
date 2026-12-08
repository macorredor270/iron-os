//! Architecture-independent legacy VirtIO (0.9.5 / "transitional") support:
//! transports (PCI I/O ports on x86, MMIO version 1 on AArch64 `virt`) and
//! split virtqueues in polling mode. Used by the network and entropy
//! drivers (H10). DMA memory comes from the platform frame allocator.

extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::{Ordering, fence};

/// Platform memory services for DMA.
#[derive(Clone, Copy)]
pub struct DmaHal {
    pub allocate_frame: fn() -> Option<u64>,
    pub phys_to_virt: fn(u64) -> *mut u8,
}

pub const STATUS_ACKNOWLEDGE: u8 = 1;
pub const STATUS_DRIVER: u8 = 2;
pub const STATUS_DRIVER_OK: u8 = 4;
pub const STATUS_FAILED: u8 = 128;

pub const DESC_NEXT: u16 = 1;
pub const DESC_WRITE: u16 = 2;

/// Register access for one legacy device.
pub enum Transport {
    /// Legacy PCI: registers in an I/O BAR (x86 only).
    Pci { io: u16 },
    /// virtio-mmio version 1 at a mapped virtual address.
    Mmio { base: usize },
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod port {
    pub unsafe fn outb(port: u16, v: u8) {
        // SAFETY: port I/O instruction; the caller of this unsafe fn guarantees the port is a
        // device register this kernel may access (ring 0).
        unsafe {
            core::arch::asm!("out dx, al", in("dx") port, in("al") v, options(nostack, preserves_flags))
        }
    }
    pub unsafe fn outw(port: u16, v: u16) {
        // SAFETY: port I/O instruction; the caller of this unsafe fn guarantees the port is a
        // device register this kernel may access (ring 0).
        unsafe {
            core::arch::asm!("out dx, ax", in("dx") port, in("ax") v, options(nostack, preserves_flags))
        }
    }
    pub unsafe fn outl(port: u16, v: u32) {
        // SAFETY: port I/O instruction; the caller of this unsafe fn guarantees the port is a
        // device register this kernel may access (ring 0).
        unsafe {
            core::arch::asm!("out dx, eax", in("dx") port, in("eax") v, options(nostack, preserves_flags))
        }
    }
    pub unsafe fn inb(port: u16) -> u8 {
        let v: u8;
        // SAFETY: port I/O instruction; the caller of this unsafe fn guarantees the port is a
        // device register this kernel may access (ring 0).
        unsafe {
            core::arch::asm!("in al, dx", in("dx") port, out("al") v, options(nostack, preserves_flags))
        }
        v
    }
    pub unsafe fn inw(port: u16) -> u16 {
        let v: u16;
        // SAFETY: port I/O instruction; the caller of this unsafe fn guarantees the port is a
        // device register this kernel may access (ring 0).
        unsafe {
            core::arch::asm!("in ax, dx", in("dx") port, out("ax") v, options(nostack, preserves_flags))
        }
        v
    }
    pub unsafe fn inl(port: u16) -> u32 {
        let v: u32;
        // SAFETY: port I/O instruction; the caller of this unsafe fn guarantees the port is a
        // device register this kernel may access (ring 0).
        unsafe {
            core::arch::asm!("in eax, dx", in("dx") port, out("eax") v, options(nostack, preserves_flags))
        }
        v
    }
}

// Legacy PCI register offsets.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod pci_reg {
    pub const PCI_HOST_FEATURES: u16 = 0x00;
    pub const PCI_GUEST_FEATURES: u16 = 0x04;
    pub const PCI_QUEUE_PFN: u16 = 0x08;
    pub const PCI_QUEUE_SIZE: u16 = 0x0c;
    pub const PCI_QUEUE_SELECT: u16 = 0x0e;
    pub const PCI_QUEUE_NOTIFY: u16 = 0x10;
    pub const PCI_STATUS: u16 = 0x12;
    pub const PCI_CONFIG: u16 = 0x14;
}
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use pci_reg::*;

// MMIO v1 register offsets.
const MMIO_MAGIC: usize = 0x000;
const MMIO_VERSION: usize = 0x004;
const MMIO_DEVICE_ID: usize = 0x008;
const MMIO_HOST_FEATURES: usize = 0x010;
const MMIO_GUEST_FEATURES: usize = 0x020;
const MMIO_GUEST_PAGE_SIZE: usize = 0x028;
const MMIO_QUEUE_SEL: usize = 0x030;
const MMIO_QUEUE_NUM_MAX: usize = 0x034;
const MMIO_QUEUE_NUM: usize = 0x038;
const MMIO_QUEUE_ALIGN: usize = 0x03c;
const MMIO_QUEUE_PFN: usize = 0x040;
const MMIO_QUEUE_NOTIFY: usize = 0x050;
const MMIO_STATUS: usize = 0x070;
const MMIO_CONFIG: usize = 0x100;

fn mmio_r32(base: usize, off: usize) -> u32 {
    // SAFETY: `base` maps the device registers.
    unsafe { core::ptr::read_volatile((base + off) as *const u32) }
}
fn mmio_w32(base: usize, off: usize, v: u32) {
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile((base + off) as *mut u32, v) }
}

impl Transport {
    /// MMIO v1 device id at `base` (0 = empty slot, None = not virtio v1).
    pub fn mmio_device_id(base: usize) -> Option<u32> {
        if mmio_r32(base, MMIO_MAGIC) != 0x7472_6976 || mmio_r32(base, MMIO_VERSION) != 1 {
            return None;
        }
        Some(mmio_r32(base, MMIO_DEVICE_ID))
    }

    pub fn host_features(&self) -> u32 {
        match *self {
            // SAFETY: `io` is the I/O BAR of a legacy virtio PCI device found at probe time, so
            // this offset is a device register.
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Transport::Pci { io } => unsafe { port::inl(io + PCI_HOST_FEATURES) },
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            Transport::Pci { .. } => 0,
            Transport::Mmio { base } => mmio_r32(base, MMIO_HOST_FEATURES),
        }
    }

    pub fn set_guest_features(&self, f: u32) {
        match *self {
            // SAFETY: `io` is the I/O BAR of a legacy virtio PCI device found at probe time, so
            // this offset is a device register.
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Transport::Pci { io } => unsafe { port::outl(io + PCI_GUEST_FEATURES, f) },
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            Transport::Pci { .. } => {}
            Transport::Mmio { base } => mmio_w32(base, MMIO_GUEST_FEATURES, f),
        }
    }

    pub fn status(&self) -> u8 {
        match *self {
            // SAFETY: `io` is the I/O BAR of a legacy virtio PCI device found at probe time, so
            // this offset is a device register.
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Transport::Pci { io } => unsafe { port::inb(io + PCI_STATUS) },
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            Transport::Pci { .. } => 0,
            Transport::Mmio { base } => mmio_r32(base, MMIO_STATUS) as u8,
        }
    }

    pub fn set_status(&self, s: u8) {
        match *self {
            // SAFETY: `io` is the I/O BAR of a legacy virtio PCI device found at probe time, so
            // this offset is a device register.
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Transport::Pci { io } => unsafe { port::outb(io + PCI_STATUS, s) },
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            Transport::Pci { .. } => {}
            Transport::Mmio { base } => mmio_w32(base, MMIO_STATUS, s as u32),
        }
    }

    /// Byte `i` of the device-specific configuration.
    pub fn config8(&self, i: usize) -> u8 {
        match *self {
            // SAFETY: `io` is the I/O BAR of a legacy virtio PCI device found at probe time, so
            // this offset is a device register.
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Transport::Pci { io } => unsafe { port::inb(io + PCI_CONFIG + i as u16) },
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            Transport::Pci { .. } => 0,
            Transport::Mmio { base } => {
                // SAFETY: device configuration space.
                unsafe { core::ptr::read_volatile((base + MMIO_CONFIG + i) as *const u8) }
            }
        }
    }

    /// Writes byte `i` of the device-specific configuration.
    pub fn set_config8(&self, i: usize, value: u8) {
        match *self {
            // SAFETY: `io` is the I/O BAR of a legacy virtio PCI device found at probe time, so
            // this offset is a device register.
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Transport::Pci { io } => unsafe { port::outb(io + PCI_CONFIG + i as u16, value) },
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            Transport::Pci { .. } => {}
            Transport::Mmio { base } => {
                // SAFETY: device configuration space.
                unsafe { core::ptr::write_volatile((base + MMIO_CONFIG + i) as *mut u8, value) }
            }
        }
    }

    /// Selects queue `q` and returns its maximum size (0 = absent).
    fn queue_max(&self, q: u16) -> u16 {
        match *self {
            // SAFETY: `io` is the I/O BAR of a legacy virtio PCI device found at probe time, so
            // this offset is a device register.
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Transport::Pci { io } => unsafe {
                port::outw(io + PCI_QUEUE_SELECT, q);
                port::inw(io + PCI_QUEUE_SIZE)
            },
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            Transport::Pci { .. } => 0,
            Transport::Mmio { base } => {
                mmio_w32(base, MMIO_QUEUE_SEL, q as u32);
                mmio_r32(base, MMIO_QUEUE_NUM_MAX) as u16
            }
        }
    }

    /// Activates the selected queue of `size` entries at page `pfn`.
    fn queue_activate(&self, size: u16, pfn: u32) {
        match *self {
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Transport::Pci { io } => {
                let _ = size; // fixed by the device
                // SAFETY: `io` is the I/O BAR of a legacy virtio PCI device found at probe
                // time, so this offset is a device register.
                unsafe { port::outl(io + PCI_QUEUE_PFN, pfn) }
            }
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            Transport::Pci { .. } => {}
            Transport::Mmio { base } => {
                mmio_w32(base, MMIO_GUEST_PAGE_SIZE, 4096);
                mmio_w32(base, MMIO_QUEUE_NUM, size as u32);
                mmio_w32(base, MMIO_QUEUE_ALIGN, 4096);
                mmio_w32(base, MMIO_QUEUE_PFN, pfn);
            }
        }
    }

    pub fn notify(&self, q: u16) {
        fence(Ordering::SeqCst);
        match *self {
            // SAFETY: `io` is the I/O BAR of a legacy virtio PCI device found at probe time, so
            // this offset is a device register.
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            Transport::Pci { io } => unsafe { port::outw(io + PCI_QUEUE_NOTIFY, q) },
            #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
            Transport::Pci { .. } => {}
            Transport::Mmio { base } => mmio_w32(base, MMIO_QUEUE_NOTIFY, q as u32),
        }
    }

    pub fn is_pci(&self) -> bool {
        matches!(self, Transport::Pci { .. })
    }
}

/// A split virtqueue in legacy layout (descriptors, available ring, then
/// the used ring on the next page boundary), driven by polling.
pub struct Queue {
    pub size: u16,
    index: u16,
    desc: *mut u8,
    avail: *mut u8,
    used: *mut u8,
    last_used: u16,
    free: Vec<u16>,
}

// SAFETY: the queue memory is owned by the driver, which is locked.
unsafe impl Send for Queue {}

impl Queue {
    /// Allocates and activates queue `q`; `want` limits the size where the
    /// transport allows it (MMIO).
    pub fn new(t: &Transport, hal: DmaHal, q: u16, want: u16) -> Result<Queue, &'static str> {
        let max = t.queue_max(q);
        if max == 0 {
            return Err("virtqueue missing");
        }
        let size = if t.is_pci() { max } else { want.min(max) };
        let n = size as usize;
        let used_off = (16 * n + 6 + 2 * n).next_multiple_of(4096);
        let bytes = used_off + (6 + 8 * n).next_multiple_of(4096);
        let pages = bytes / 4096;
        let base =
            alloc_contiguous(hal, pages).ok_or("no contiguous DMA memory for a virtqueue")?;
        let virt = (hal.phys_to_virt)(base);
        // SAFETY: freshly allocated frames, reachable through phys_to_virt.
        unsafe { core::ptr::write_bytes(virt, 0, bytes) };
        t.queue_activate(size, (base / 4096) as u32);
        Ok(Queue {
            size,
            index: q,
            desc: virt,
            // SAFETY: offsets inside the allocation.
            avail: unsafe { virt.add(16 * n) },
            used: unsafe { virt.add(used_off) },
            last_used: 0,
            free: (0..size).rev().collect(),
        })
    }

    fn write_desc(&mut self, i: u16, addr: u64, len: u32, flags: u16, next: u16) {
        // SAFETY: i < size; descriptor table entries are 16 bytes.
        unsafe {
            let p = self.desc.add(16 * i as usize);
            core::ptr::write_volatile(p as *mut u64, addr);
            core::ptr::write_volatile(p.add(8) as *mut u32, len);
            core::ptr::write_volatile(p.add(12) as *mut u16, flags);
            core::ptr::write_volatile(p.add(14) as *mut u16, next);
        }
    }

    /// Posts one buffer (device-writable if `write`). Returns the head id.
    pub fn push(&mut self, addr: u64, len: u32, write: bool) -> Option<u16> {
        let i = self.free.pop()?;
        self.write_desc(i, addr, len, if write { DESC_WRITE } else { 0 }, 0);
        // SAFETY: available ring: flags u16, idx u16, ring[size] u16.
        unsafe {
            let idx_ptr = self.avail.add(2) as *mut u16;
            let idx = core::ptr::read_volatile(idx_ptr);
            core::ptr::write_volatile(
                self.avail.add(4 + 2 * (idx % self.size) as usize) as *mut u16,
                i,
            );
            fence(Ordering::SeqCst);
            core::ptr::write_volatile(idx_ptr, idx.wrapping_add(1));
        }
        Some(i)
    }

    /// Next completed buffer: (descriptor id, bytes written by the device).
    pub fn pop_used(&mut self) -> Option<(u16, u32)> {
        fence(Ordering::SeqCst);
        // SAFETY: used ring: flags u16, idx u16, ring[size] {u32 id, u32 len}.
        unsafe {
            let idx = core::ptr::read_volatile(self.used.add(2) as *const u16);
            if idx == self.last_used {
                return None;
            }
            let e = self.used.add(4 + 8 * (self.last_used % self.size) as usize);
            let id = core::ptr::read_volatile(e as *const u32) as u16;
            let len = core::ptr::read_volatile(e.add(4) as *const u32);
            self.last_used = self.last_used.wrapping_add(1);
            self.free.push(id);
            Some((id, len))
        }
    }

    /// The descriptor id the next `push` will use.
    pub fn next_free(&self) -> Option<u16> {
        self.free.last().copied()
    }

    pub fn queue_index(&self) -> u16 {
        self.index
    }
}

/// Allocates `pages` physically contiguous frames (best effort: the frame
/// allocator hands out ascending frames on a fresh system).
pub fn alloc_contiguous(hal: DmaHal, pages: usize) -> Option<u64> {
    'retry: for _ in 0..16 {
        let first = (hal.allocate_frame)()?;
        let mut last = first;
        for _ in 1..pages {
            let f = (hal.allocate_frame)()?;
            if f != last + 4096 {
                continue 'retry; // the partial run is leaked; rare at boot
            }
            last = f;
        }
        return Some(first);
    }
    None
}

/// Legacy PCI probing through configuration mechanism #1 (x86).
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub mod pci {
    use super::port;

    fn address(bus: u8, slot: u8, func: u8, off: u8) -> u32 {
        0x8000_0000
            | (bus as u32) << 16
            | (slot as u32) << 11
            | (func as u32) << 8
            | (off as u32 & 0xfc)
    }

    pub fn read32(bus: u8, slot: u8, func: u8, off: u8) -> u32 {
        // SAFETY: PCI configuration ports.
        unsafe {
            port::outl(0xcf8, address(bus, slot, func, off));
            port::inl(0xcfc)
        }
    }

    pub fn write32(bus: u8, slot: u8, func: u8, off: u8, v: u32) {
        // SAFETY: PCI configuration ports.
        unsafe {
            port::outl(0xcf8, address(bus, slot, func, off));
            port::outl(0xcfc, v);
        }
    }

    /// Finds a legacy VirtIO device (vendor 0x1af4) with PCI `device` id,
    /// enables I/O decoding and bus mastering and returns its I/O base.
    pub fn find_legacy(device: u16) -> Option<u16> {
        for bus in 0..=255u8 {
            for slot in 0..32u8 {
                for func in 0..8u8 {
                    let id = read32(bus, slot, func, 0);
                    if id == 0xffff_ffff {
                        if func == 0 {
                            break;
                        }
                        continue;
                    }
                    if id & 0xffff == 0x1af4 && (id >> 16) as u16 == device {
                        let bar0 = read32(bus, slot, func, 0x10);
                        if bar0 & 1 == 0 {
                            continue;
                        }
                        let cmd = read32(bus, slot, func, 0x04);
                        write32(bus, slot, func, 0x04, cmd | 0x5);
                        return Some((bar0 & 0xfffc) as u16);
                    }
                    if func == 0 && read32(bus, slot, 0, 0x0c) & (1 << 23) == 0 {
                        break;
                    }
                }
            }
        }
        None
    }
}

/// Reads `want` bytes of entropy from a legacy virtio-rng device (polling)
/// and resets it afterwards. Returns what the device delivered.
pub fn rng_read(
    t: Transport,
    hal: DmaHal,
    want: usize,
    spin_limit: usize,
) -> Result<Vec<u8>, &'static str> {
    t.set_status(0);
    t.set_status(STATUS_ACKNOWLEDGE);
    t.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER);
    t.set_guest_features(0);
    let mut q = Queue::new(&t, hal, 0, 8)?;
    t.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK);
    let frame = (hal.allocate_frame)().ok_or("no memory for the entropy buffer")?;
    let virt = (hal.phys_to_virt)(frame);
    let mut out = Vec::new();
    let mut spins = 0;
    while out.len() < want && spins < spin_limit {
        q.push(frame, (want - out.len()).min(4096) as u32, true)
            .ok_or("entropy queue full")?;
        t.notify(0);
        loop {
            if let Some((_, len)) = q.pop_used() {
                // SAFETY: the device wrote `len` bytes into the buffer.
                let data = unsafe { core::slice::from_raw_parts(virt, (len as usize).min(4096)) };
                out.extend_from_slice(data);
                break;
            }
            spins += 1;
            if spins >= spin_limit {
                break;
            }
            core::hint::spin_loop();
        }
    }
    t.set_status(0);
    if out.is_empty() {
        Err("virtio-rng returned no data")
    } else {
        Ok(out)
    }
}
