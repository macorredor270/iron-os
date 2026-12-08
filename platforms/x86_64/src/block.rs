//! Block device backend: VirtIO when the machine provides one, otherwise the
//! first AHCI SATA disk. The cache and ext2 talk to this module only.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

const NONE: u8 = 0;
const VIRTIO: u8 = 1;
const AHCI: u8 = 2;
const NVME: u8 = 3;

static BACKEND: AtomicU8 = AtomicU8::new(NONE);

// Guardian metadata lives in two sectors of the disk; the kernel may read the
// protected zone but never write it, whatever driver is in charge.
const GUARDIAN_ZONE_LBA: u64 = 2048;
const GUARDIAN_ZONE_SECTORS: u64 = 32768;
const GUARDIAN_SYSTEM_LBA: u64 = GUARDIAN_ZONE_LBA + GUARDIAN_ZONE_SECTORS;
const SECTOR_SIZE: u64 = 512;

static GUARDIAN: AtomicBool = AtomicBool::new(false);

pub fn init() -> Result<bool, &'static str> {
    if crate::virtio_blk::init()? {
        BACKEND.store(VIRTIO, Ordering::Release);
        GUARDIAN.store(detect_guardian(), Ordering::Release);
        return Ok(true);
    }
    if crate::ahci::init()? {
        BACKEND.store(AHCI, Ordering::Release);
        GUARDIAN.store(detect_guardian(), Ordering::Release);
        return Ok(true);
    }
    if crate::nvme::init()? {
        BACKEND.store(NVME, Ordering::Release);
        GUARDIAN.store(detect_guardian(), Ordering::Release);
        return Ok(true);
    }
    Ok(false)
}

fn guardian_table(sector: &[u8; SECTOR_SIZE as usize], magic: &[u8; 8]) -> bool {
    &sector[..8] == magic
        && sector[8..12] == 1u32.to_le_bytes()
        && u32::from_le_bytes([sector[12], sector[13], sector[14], sector[15]]) <= 7
}

/// Reads the Guardian tables and remembers whether writes to the zone are off limits.
fn detect_guardian() -> bool {
    let capacity = info().map(|(sectors, _, _)| sectors).unwrap_or(0);
    if capacity <= GUARDIAN_SYSTEM_LBA {
        return false;
    }
    let mut zone = [0u8; SECTOR_SIZE as usize];
    let mut system = [0u8; SECTOR_SIZE as usize];
    read_bytes(GUARDIAN_ZONE_LBA * SECTOR_SIZE, &mut zone).is_ok()
        && read_bytes(GUARDIAN_SYSTEM_LBA * SECTOR_SIZE, &mut system).is_ok()
        && guardian_table(&zone, b"IRONGRD1")
        && guardian_table(&system, b"IRONSYS1")
}

pub fn guardian_protected() -> bool {
    GUARDIAN.load(Ordering::Acquire)
}

/// True when the byte range overlaps the protected Guardian zone.
fn guarded_range(offset: u64, length: usize) -> bool {
    if !guardian_protected() || length == 0 {
        return false;
    }
    let Some(end) = offset.checked_add(length as u64) else {
        return true;
    };
    let first = offset / SECTOR_SIZE;
    let last = (end - 1) / SECTOR_SIZE;
    first < GUARDIAN_SYSTEM_LBA && last >= GUARDIAN_ZONE_LBA
}

/// Proves the current driver refuses writes into the protected zone.
pub fn guardian_protection_test() -> Result<bool, &'static str> {
    if !guardian_protected() {
        return Err("the block device does not contain valid Guardian metadata");
    }
    let mut before = [0u8; SECTOR_SIZE as usize];
    read_bytes(GUARDIAN_ZONE_LBA * SECTOR_SIZE, &mut before)?;
    let mut attempted = before;
    attempted[0] ^= 0xff;
    let sector_denied = write_bytes(GUARDIAN_ZONE_LBA * SECTOR_SIZE, &attempted).is_err();
    let start = GUARDIAN_ZONE_LBA * SECTOR_SIZE - 256;
    let mut crossing = [0u8; 512];
    read_bytes(start, &mut crossing)?;
    let crossing_denied = write_bytes(start, &crossing).is_err();
    let mut after = [0u8; SECTOR_SIZE as usize];
    read_bytes(GUARDIAN_ZONE_LBA * SECTOR_SIZE, &mut after)?;
    Ok(sector_denied && crossing_denied && before == after)
}

pub fn name() -> &'static str {
    match BACKEND.load(Ordering::Acquire) {
        VIRTIO => "VirtIO",
        AHCI => "AHCI",
        NVME => "NVMe",
        _ => "none",
    }
}

/// Capacity in 512-byte sectors, read-only flag and flush support.
pub fn info() -> Option<(u64, bool, bool)> {
    match BACKEND.load(Ordering::Acquire) {
        VIRTIO => crate::virtio_blk::info(),
        AHCI => crate::ahci::info(),
        NVME => crate::nvme::info(),
        _ => None,
    }
}

pub fn read_bytes(offset: u64, output: &mut [u8]) -> Result<(), &'static str> {
    match BACKEND.load(Ordering::Acquire) {
        VIRTIO => crate::virtio_blk::read_bytes(offset, output),
        AHCI => crate::ahci::read_bytes(offset, output),
        NVME => crate::nvme::read_bytes(offset, output),
        _ => Err("no block device"),
    }
}

pub fn write_bytes(offset: u64, input: &[u8]) -> Result<(), &'static str> {
    if guarded_range(offset, input.len()) {
        return Err("write into the Guardian protected zone was refused");
    }
    match BACKEND.load(Ordering::Acquire) {
        VIRTIO => crate::virtio_blk::write_bytes(offset, input),
        AHCI => crate::ahci::write_bytes(offset, input),
        NVME => crate::nvme::write_bytes(offset, input),
        _ => Err("no block device"),
    }
}

pub fn flush() -> Result<(), &'static str> {
    match BACKEND.load(Ordering::Acquire) {
        VIRTIO => crate::virtio_blk::flush(),
        AHCI => crate::ahci::flush(),
        NVME => crate::nvme::flush(),
        _ => Err("no block device"),
    }
}
