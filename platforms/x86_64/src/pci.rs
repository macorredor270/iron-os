//! Minimal PCI configuration-space access for the storage drivers.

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
