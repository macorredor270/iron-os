//! Minimal PCI configuration-space access for the storage and USB drivers:
//! through ports on x86, through memory (ECAM) on AArch64.

#[cfg(target_arch = "aarch64")]
pub use ecam::{read, write};
#[cfg(not(target_arch = "aarch64"))]
pub use ports::{read, write};

#[cfg(not(target_arch = "aarch64"))]
mod ports {
    use iron_core::port::{inl, outl};

    const CONFIG_ADDRESS: u16 = 0x0cf8;
    const CONFIG_DATA: u16 = 0x0cfc;

    fn address(bus: u8, slot: u8, function: u8, offset: u8) -> u32 {
        0x8000_0000
            | ((bus as u32) << 16)
            | ((slot as u32) << 11)
            | ((function as u32) << 8)
            | ((offset as u32) & 0xfc)
    }

    pub fn read(bus: u8, slot: u8, function: u8, offset: u8) -> u32 {
        // SAFETY: 0xCF8/0xCFC are the standard PCI configuration ports, ring 0 only.
        unsafe {
            outl(CONFIG_ADDRESS, address(bus, slot, function, offset));
            inl(CONFIG_DATA)
        }
    }

    pub fn write(bus: u8, slot: u8, function: u8, offset: u8, value: u32) {
        // SAFETY: same ports as `read`.
        unsafe {
            outl(CONFIG_ADDRESS, address(bus, slot, function, offset));
            outl(CONFIG_DATA, value);
        }
    }
}

/// The host bridge of the Device Tree (`pci-host-ecam-generic`).
// shortcut: bus 0 only, where virtual machines have their devices.
#[cfg(target_arch = "aarch64")]
mod ecam {
    use core::sync::atomic::{AtomicU64, Ordering};

    const COMPATIBLE: &[&[u8]] = &[b"pci-host-ecam-generic"];
    const NOT_THERE: u64 = 1;
    /// Mapped configuration space of bus 0; 0 until it was looked for.
    static BASE: AtomicU64 = AtomicU64::new(0);
    /// Free part of the window for 32-bit memory BARs.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static END: AtomicU64 = AtomicU64::new(0);

    fn find() -> Option<u64> {
        let tree = crate::mm::device_tree()?;
        let mut space = None;
        tree.find_compatible(COMPATIBLE, |base, _| space = space.or(Some(base)))
            .ok()?;
        if let Ok(Some(ranges)) = tree.node_property(COMPATIBLE, b"ranges") {
            let cell = |at: &[u8]| u64::from(u32::from_be_bytes([at[0], at[1], at[2], at[3]]));
            // Kind and address on the bus, address for the CPU, size.
            for range in ranges.chunks_exact(28) {
                let wide = |at: usize| cell(&range[at..]) << 32 | cell(&range[at + 4..]);
                if cell(range) >> 24 & 3 == 2 {
                    NEXT.store(wide(12), Ordering::Relaxed);
                    END.store(wide(12) + wide(20), Ordering::Relaxed);
                }
            }
        }
        crate::mm::map_device(space?, 1 << 20)
    }

    fn register(bus: u8, slot: u8, function: u8, offset: u8) -> Option<*mut u32> {
        let mut base = BASE.load(Ordering::Acquire);
        if base == 0 {
            base = find().unwrap_or(NOT_THERE);
            BASE.store(base, Ordering::Release);
        }
        if base == NOT_THERE || bus != 0 {
            return None;
        }
        let at = u64::from(slot) << 15 | u64::from(function) << 12 | u64::from(offset & 0xfc);
        Some((base + at) as *mut u32)
    }

    pub fn read(bus: u8, slot: u8, function: u8, offset: u8) -> u32 {
        // SAFETY: inside the mapped configuration space of bus 0.
        register(bus, slot, function, offset)
            .map_or(u32::MAX, |at| unsafe { core::ptr::read_volatile(at) })
    }

    pub fn write(bus: u8, slot: u8, function: u8, offset: u8, value: u32) {
        if let Some(at) = register(bus, slot, function, offset) {
            // SAFETY: as in `read`.
            unsafe { core::ptr::write_volatile(at, value) };
        }
    }

    /// Room for a BAR no firmware gave a place to.
    pub fn place(size: u64) -> Option<u64> {
        let base = NEXT
            .load(Ordering::Relaxed)
            .next_multiple_of(size.max(4096));
        if base == 0 || base + size > END.load(Ordering::Relaxed) {
            return None;
        }
        NEXT.store(base + size, Ordering::Relaxed);
        Some(base)
    }
}

/// Finds a function by class and subclass, scanning every bus/slot/function.
pub fn find_class(class: u8, subclass: u8) -> Option<(u8, u8, u8)> {
    for bus in 0..=255u8 {
        for slot in 0..32u8 {
            let id = read(bus, slot, 0, 0);
            if id as u16 == 0xffff {
                continue;
            }
            let functions = if read(bus, slot, 0, 0x0c) & (1 << 23) != 0 {
                8
            } else {
                1
            };
            for function in 0..functions {
                if read(bus, slot, function, 0) as u16 == 0xffff {
                    continue;
                }
                let class_register = read(bus, slot, function, 0x08);
                if (class_register >> 24) as u8 == class && (class_register >> 16) as u8 == subclass
                {
                    return Some((bus, slot, function));
                }
            }
        }
    }
    None
}

/// Enables memory space decoding and bus mastering.
pub fn enable(bus: u8, slot: u8, function: u8) {
    let command = read(bus, slot, function, 0x04);
    write(bus, slot, function, 0x04, command | 0x6);
}

/// Reads a memory BAR, returning its physical base and size in bytes.
pub fn memory_bar(bus: u8, slot: u8, function: u8, index: u8) -> Option<(u64, u64)> {
    let offset = 0x10 + index * 4;
    let original = read(bus, slot, function, offset);
    if original & 1 != 0 {
        return None; // I/O BAR
    }
    let kind = (original >> 1) & 3;
    if kind == 3 {
        return None;
    }
    let upper_offset = offset + 4;
    let original_upper = if kind == 2 {
        Some(read(bus, slot, function, upper_offset))
    } else {
        None
    };
    write(bus, slot, function, offset, 0xffff_ffff);
    if original_upper.is_some() {
        write(bus, slot, function, upper_offset, 0xffff_ffff);
    }
    let mask = read(bus, slot, function, offset) & !0xf;
    let upper_mask = if original_upper.is_some() {
        Some(read(bus, slot, function, upper_offset) & !0xf)
    } else {
        None
    };
    write(bus, slot, function, offset, original);
    if let Some(upper) = original_upper {
        write(bus, slot, function, upper_offset, upper);
    }
    if mask == 0 && upper_mask.unwrap_or(0) == 0 {
        return None;
    }
    let size = if mask != 0 {
        (!mask).wrapping_add(1) as u64
    } else {
        let upper = upper_mask.unwrap_or(0xffff_ffff);
        ((!upper).wrapping_add(1) as u64) << 32
    };
    let mut base = (original & !0xf) as u64;
    if let Some(upper) = original_upper {
        base |= (upper as u64) << 32;
    }
    #[cfg(target_arch = "aarch64")]
    if base == 0 {
        base = ecam::place(size)?;
        write(bus, slot, function, offset, base as u32 | original & 0xf);
        if original_upper.is_some() {
            write(bus, slot, function, upper_offset, (base >> 32) as u32);
        }
    }
    Some((base, size))
}

/// First function of `vendor` whose device id is in `devices`.
pub fn find_device(vendor: u16, devices: &[u16]) -> Option<(u8, u8, u8)> {
    for bus in 0..=255u8 {
        for slot in 0..32u8 {
            if read(bus, slot, 0, 0) as u16 == 0xffff {
                continue;
            }
            let multi = read(bus, slot, 0, 0x0c) & (1 << 23) != 0;
            for function in 0..if multi { 8 } else { 1 } {
                let id = read(bus, slot, function, 0);
                if id as u16 == vendor && devices.contains(&((id >> 16) as u16)) {
                    return Some((bus, slot, function));
                }
            }
        }
    }
    None
}
