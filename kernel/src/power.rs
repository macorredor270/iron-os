//! Power off and reboot.
//!
//! x86: a small ACPI reader (RSDP -> RSDT/XSDT -> FADT -> DSDT `\_S5`, plus
//! the MADT), run at boot. AArch64: PSCI.
//!
//! shortcut: sleep registers must be I/O ports and `\_S5` a literal package
//! (no AML interpreter); without a mapping function tables must be below 4 GiB.

use crate::sync::SpinLock;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const MAX_TABLE: usize = 1 << 20;

/// What the shutdown path needs from the firmware.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Acpi {
    pub pm1a: u16,
    pub pm1b: u16,
    pub sleep_a: u16,
    pub sleep_b: u16,
    pub smi_command: u16,
    pub acpi_enable: u8,
    /// FADT reset register and the value to write.
    pub reset: Option<(Register, u8)>,
    /// I/O port of the 3.579545 MHz ACPI timer (0: none).
    pub pm_timer: u16,
    /// Physical addresses of the IOAPICs in the MADT (0: unused slot).
    pub ioapics: [u32; 4],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Register {
    Io(u16),
    /// Physical when parsed, mapped by `init_acpi`.
    Memory(u64),
}

/// The tables read at boot.
pub fn acpi() -> Option<Acpi> {
    *ACPI.lock()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    PowerOff,
    Restart,
    Halt,
}

static ACPI: SpinLock<Option<Acpi>> = SpinLock::new(None);
static PSCI_SMC: AtomicBool = AtomicBool::new(false);
/// `fn() -> bool` that saves and stops the disks; 0 when there are none.
static STOP_DISKS: AtomicUsize = AtomicUsize::new(0);

/// The platform's "sync filesystems and stop disk writes" step.
pub fn set_stop_disks(stop: fn() -> bool) {
    STOP_DISKS.store(stop as usize, Ordering::Release);
}

/// `fn() -> bool` behind `fsync`; 0 when nothing but memory holds files.
static SYNC_DISKS: AtomicUsize = AtomicUsize::new(0);
/// Whether a disk filesystem is mounted at `/mnt`.
pub static DISK_AT_MNT: AtomicBool = AtomicBool::new(false);

pub fn set_sync_disks(sync: fn() -> bool) {
    SYNC_DISKS.store(sync as usize, Ordering::Release);
}

/// Writes pending changes to disk; false if that failed.
pub fn sync_disks() -> bool {
    let sync = SYNC_DISKS.load(Ordering::Acquire);
    if sync == 0 {
        return true;
    }
    // SAFETY: only `set_sync_disks` writes it, from an `fn() -> bool`.
    let sync: fn() -> bool = unsafe { core::mem::transmute(sync) };
    sync()
}

/// AArch64: PSCI conduit from the Device Tree (`hvc` unless it says `smc`).
pub fn set_psci_method(method: &[u8]) {
    PSCI_SMC.store(method.starts_with(b"smc"), Ordering::Release);
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

fn sums_to_zero(data: &[u8]) -> bool {
    data.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte)) == 0
}

/// Reads physical memory; None where it cannot.
pub type Physical<'a> = dyn Fn(u64, usize) -> Option<&'a [u8]> + 'a;

/// A table with the wanted signature, a sane length and a valid checksum.
fn table<'a>(read: &Physical<'a>, address: u64, signature: &[u8]) -> Option<&'a [u8]> {
    let header = read(address, 36)?;
    let length = u32_at(header, 4)? as usize;
    if &header[..4] != signature || !(36..=MAX_TABLE).contains(&length) {
        return None;
    }
    read(address, length).filter(|data| sums_to_zero(data))
}

/// A valid RSDP at the start of `data`.
fn rsdp_valid(data: &[u8]) -> bool {
    if data.get(..8) != Some(b"RSD PTR ") || !data.get(..20).is_some_and(sums_to_zero) {
        return false;
    }
    if data[15] < 2 {
        return true;
    }
    u32_at(data, 20)
        .and_then(|length| data.get(..length as usize))
        .is_some_and(|whole| whole.len() >= 36 && sums_to_zero(whole))
}

/// The RSDP copy a Multiboot2 loader passes (tag 15, or 14 for ACPI 1.0).
fn multiboot2_rsdp<'a>(read: &Physical<'a>, info: u64) -> Option<&'a [u8]> {
    let total = u32_at(read(info, 8)?, 0)? as usize;
    if !(16..=MAX_TABLE).contains(&total) {
        return None;
    }
    let data = read(info, total)?;
    let mut offset = 8;
    let mut old = None;
    while offset + 8 <= total {
        let (kind, size) = (u32_at(data, offset)?, u32_at(data, offset + 4)? as usize);
        if kind == 0 || size < 8 || size > total - offset {
            break;
        }
        let copy = &data[offset + 8..offset + size];
        if kind == 15 && rsdp_valid(copy) {
            return Some(copy);
        }
        if kind == 14 && rsdp_valid(copy) {
            old = Some(copy);
        }
        offset += size.next_multiple_of(8);
    }
    old
}

/// The BIOS places: first KiB of the EBDA, then 0xE0000..0xFFFFF.
fn scan_rsdp<'a>(read: &Physical<'a>) -> Option<&'a [u8]> {
    let ebda = read(0x40e, 2)
        .map(|bytes| (u16::from_le_bytes([bytes[0], bytes[1]]) as u64) << 4)
        .filter(|address| (0x8_0000..0xa_0000).contains(address));
    let areas = [ebda.map(|base| (base, 1024)), Some((0xe_0000, 0x2_0000))];
    for (base, length) in areas.into_iter().flatten() {
        let area = read(base, length)?;
        let found = (0..length)
            .step_by(16)
            .map(|at| &area[at..])
            .find(|data| rsdp_valid(data));
        if found.is_some() {
            return found;
        }
    }
    None
}

/// SLP_TYPa and SLP_TYPb of the `\_S5` package in a DSDT.
pub fn sleep_s5(dsdt: &[u8]) -> Option<(u16, u16)> {
    let body = dsdt.get(36..)?;
    for at in 1..body.len().saturating_sub(4) {
        // NameOp "_S5_", optionally with the root prefix, then a PackageOp.
        let named = body[at - 1] == 0x08 || (at >= 2 && body[at - 2..at] == [0x08, b'\\']);
        if &body[at..at + 4] != b"_S5_" || !named || body.get(at + 4) != Some(&0x12) {
            continue;
        }
        let lead = *body.get(at + 5)?;
        // PkgLength bytes, then the element count.
        let mut next = at + 5 + 1 + (lead >> 6) as usize + 1;
        let mut value = || {
            let byte = *body.get(next)?;
            next += 1;
            match byte {
                0x00 | 0x01 => Some(byte as u16),
                0x0a => {
                    next += 1;
                    body.get(next - 1).map(|&byte| byte as u16)
                }
                _ => None,
            }
        };
        return Some((value()?, value()?));
    }
    None
}

/// Walks the tables from a Multiboot2 information (0: none) or a BIOS scan.
pub fn parse<'a>(read: &Physical<'a>, multiboot2_info: u64) -> Option<Acpi> {
    let rsdp = (multiboot2_info != 0)
        .then(|| multiboot2_rsdp(read, multiboot2_info))
        .flatten()
        .or_else(|| scan_rsdp(read))?;
    let xsdt = (rsdp[15] >= 2).then(|| u64_at(rsdp, 24)).flatten();
    let (root, width) = match xsdt.and_then(|address| table(read, address, b"XSDT")) {
        Some(root) => (root, 8),
        None => (table(read, u32_at(rsdp, 16)? as u64, b"RSDT")?, 4),
    };
    let find = |signature: &[u8]| {
        root[36..].chunks_exact(width).find_map(|entry| {
            let mut address = [0u8; 8];
            address[..width].copy_from_slice(entry);
            table(read, u64::from_le_bytes(address), signature)
        })
    };
    let fadt = find(b"FACP")?;
    let dsdt_address = u64_at(fadt, 140)
        .filter(|&address| address != 0)
        .or_else(|| u32_at(fadt, 40).map(u64::from))?;
    // Without `\_S5` there is no power off, but the rest is still useful.
    let sleep = table(read, dsdt_address, b"DSDT").and_then(sleep_s5);
    let port = |at: usize| u32_at(fadt, at).and_then(|value| u16::try_from(value).ok());
    let supports_reset = u32_at(fadt, 112).is_some_and(|flags| flags & (1 << 10) != 0);
    // Generic address: space 0 is memory, 1 is I/O.
    let reset = (supports_reset && fadt.len() > 128)
        .then(|| {
            let address = u64_at(fadt, 120).filter(|&address| address != 0)?;
            let register = match fadt[116] {
                0 => Register::Memory(address),
                1 => Register::Io(u16::try_from(address).ok()?),
                _ => return None,
            };
            Some((register, fadt[128]))
        })
        .flatten();
    let mut ioapics = [0u32; 4];
    if let Some(madt) = find(b"APIC") {
        let (mut offset, mut used) = (44, 0);
        while offset + 2 <= madt.len() && used < ioapics.len() {
            let length = madt[offset + 1] as usize;
            if length < 2 || length > madt.len() - offset {
                break;
            }
            if madt[offset] == 1 && length >= 12 {
                ioapics[used] = u32_at(madt, offset + 4)?;
                used += 1;
            }
            offset += length;
        }
    }
    Some(Acpi {
        pm1a: sleep.and(port(64)).unwrap_or(0),
        pm1b: port(68)?,
        sleep_a: sleep.map_or(0, |sleep| sleep.0),
        sleep_b: sleep.map_or(0, |sleep| sleep.1),
        pm_timer: port(76).unwrap_or(0),
        ioapics,
        smi_command: port(48)?,
        acpi_enable: *fadt.get(52)?,
        reset,
    })
}

/// Reads the ACPI tables. `map` makes physical memory readable and returns its
/// virtual address; without it memory below 4 GiB is used as it is.
///
/// # Safety
/// Without `map`, that memory must be identity mapped (or paging off). With
/// it, the mappings must stay valid.
pub unsafe fn init_acpi(multiboot2_info: u64, map: Option<fn(u64, u64) -> Option<u64>>) {
    let read = move |address: u64, length: usize| -> Option<&'static [u8]> {
        let end = address.checked_add(length as u64)?;
        let pointer = match map {
            Some(map) => map(address, length as u64)? as usize,
            None if end <= u32::MAX as u64 => address as usize,
            None => return None,
        };
        if address == 0 {
            return None;
        }
        // SAFETY: mapped per the caller's contract; only read.
        Some(unsafe { core::slice::from_raw_parts(pointer as *const u8, length) })
    };
    let mut acpi = parse(&read, multiboot2_info);
    if let Some(found) = acpi.as_mut()
        && let Some((Register::Memory(address), value)) = found.reset
    {
        found.reset = map
            .and_then(|map| map(address, 1))
            .map(|mapped| (Register::Memory(mapped), value));
    }
    *ACPI.lock() = acpi;
}

/// Set while the machine goes down: the VFS refuses new changes, so the final
/// sync sees files between whole writes, not in the middle of one.
static STOPPING: AtomicBool = AtomicBool::new(false);

pub fn writes_stopped() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// Saves and stops the disks, then powers off, restarts or halts. Returns
/// only if the disks could not be saved (the machine keeps running).
pub fn execute(action: Action) -> bool {
    STOPPING.store(true, Ordering::Release);
    let stop = STOP_DISKS.load(Ordering::Acquire);
    if stop != 0 {
        // SAFETY: only `set_stop_disks` writes it, from an `fn() -> bool`.
        let stop: fn() -> bool = unsafe { core::mem::transmute(stop) };
        if !stop() {
            STOPPING.store(false, Ordering::Release);
            return false;
        }
    }
    machine(action)
}

#[cfg(all(not(test), any(target_arch = "x86", target_arch = "x86_64")))]
fn machine(action: Action) -> ! {
    use crate::port::{inb, inw, outb, outw};
    // Copy out: nothing may be locked while the machine goes down.
    let acpi = *ACPI.lock();
    // SAFETY: ring 0, interrupts no longer wanted; ports come from the
    // firmware tables or are the PC keyboard controller.
    unsafe {
        core::arch::asm!("cli", options(nomem, nostack));
        match (action, acpi) {
            (Action::PowerOff, Some(acpi)) if acpi.pm1a != 0 => {
                // SCI_EN clear: ask the firmware to switch ACPI on.
                if inw(acpi.pm1a) & 1 == 0 && acpi.smi_command != 0 && acpi.acpi_enable != 0 {
                    outb(acpi.smi_command, acpi.acpi_enable);
                    for _ in 0..1_000_000 {
                        if inw(acpi.pm1a) & 1 != 0 {
                            break;
                        }
                    }
                }
                for (port, kind) in [(acpi.pm1a, acpi.sleep_a), (acpi.pm1b, acpi.sleep_b)] {
                    if port != 0 {
                        // SLP_TYP in bits 10..12, SLP_EN bit 13.
                        let value = inw(port) & !(7 << 10);
                        outw(port, value | ((kind & 7) << 10) | (1 << 13));
                    }
                }
            }
            (Action::Restart, acpi) => {
                match acpi.and_then(|acpi| acpi.reset) {
                    Some((Register::Io(port), value)) => outb(port, value),
                    Some((Register::Memory(address), value)) => {
                        core::ptr::write_volatile(address as usize as *mut u8, value);
                    }
                    None => {}
                }
                for _ in 0..100_000 {
                    if inb(0x64) & 2 == 0 {
                        break;
                    }
                }
                outb(0x64, 0xfe);
                for _ in 0..1_000_000 {
                    core::hint::spin_loop();
                }
                // Triple fault: an empty IDT and then an exception.
                let empty = [0u8; 10];
                core::arch::asm!("lidt [{}]", "int3", in(reg) empty.as_ptr());
            }
            _ => {}
        }
    }
    // Halt, or power-off without usable ACPI: safe to switch off.
    loop {
        // SAFETY: stop for good.
        unsafe { core::arch::asm!("cli; hlt", options(nomem, nostack)) };
    }
}

#[cfg(all(not(test), target_arch = "aarch64"))]
fn machine(action: Action) -> ! {
    let function: u64 = match action {
        Action::PowerOff => 0x8400_0008, // PSCI SYSTEM_OFF
        Action::Restart => 0x8400_0009,  // PSCI SYSTEM_RESET
        Action::Halt => 0,
    };
    if function != 0 {
        // SAFETY: PSCI calls through the conduit the Device Tree names.
        unsafe {
            if PSCI_SMC.load(Ordering::Acquire) {
                core::arch::asm!("smc #0", inout("x0") function => _);
            } else {
                core::arch::asm!("hvc #0", inout("x0") function => _);
            }
        }
    }
    loop {
        // SAFETY: stop for good.
        unsafe { core::arch::asm!("msr daifset, #0xf", "wfi", options(nomem, nostack)) };
    }
}

#[cfg(any(
    test,
    not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))
))]
fn machine(_action: Action) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::sleep_s5;

    #[test]
    fn finds_the_s5_package_and_rejects_noise() {
        let mut dsdt = [0u8; 36].to_vec();
        dsdt.extend_from_slice(b"_S5_ text\x08\\_S5_\x12\x06\x04\x0a\x05\x00\x00\x00");
        assert_eq!(sleep_s5(&dsdt), Some((5, 0)));
        assert_eq!(sleep_s5(&dsdt[..40]), None);
    }
}
