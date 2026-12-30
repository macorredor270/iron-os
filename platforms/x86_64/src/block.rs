//! Block device backend: VirtIO when the machine provides one, otherwise the
//! first AHCI SATA disk. The cache and ext2 talk to this module only.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

/// Boot message when `init` finds no disk.
#[cfg(target_arch = "x86_64")]
pub const NOT_FOUND: &str = "[INFO] No VirtIO, AHCI or NVMe block device found\n";
#[cfg(not(target_arch = "x86_64"))]
pub const NOT_FOUND: &str = "[INFO] No VirtIO block device found\n";

const NONE: u8 = 0;
const VIRTIO: u8 = 1;
const AHCI: u8 = 2;
const NVME: u8 = 3;

static BACKEND: AtomicU8 = AtomicU8::new(NONE);

// Guardian metadata lives in two sectors of the disk. On a disk that carries it
// the kernel may read but never write anything below the system area: the MBR
// and Guardian image (LBA 0-2047) and the Guardian zone.
const GUARDIAN_ZONE_LBA: u64 = 2048;
const GUARDIAN_ZONE_SECTORS: u64 = 40960;
const GUARDIAN_SYSTEM_LBA: u64 = GUARDIAN_ZONE_LBA + GUARDIAN_ZONE_SECTORS;
const SECTOR_SIZE: u64 = 512;

static GUARDIAN: AtomicBool = AtomicBool::new(false);
/// Set before power off: no write may start after the last flush.
static FROZEN: AtomicBool = AtomicBool::new(false);

pub fn freeze() {
    FROZEN.store(true, Ordering::Release);
}

// Contadores del despachador: la unidad de las métricas de almacenamiento.
static READ_OPS: AtomicU64 = AtomicU64::new(0);
static WRITE_OPS: AtomicU64 = AtomicU64::new(0);
static BYTES_READ: AtomicU64 = AtomicU64::new(0);
static BYTES_WRITTEN: AtomicU64 = AtomicU64::new(0);
static FLUSHES: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static RETRIES: AtomicU64 = AtomicU64::new(0);

/// (read ops, write ops, bytes read, bytes written, flushes, errors, retries).
pub fn stats() -> (u64, u64, u64, u64, u64, u64, u64) {
    (
        READ_OPS.load(Ordering::Relaxed),
        WRITE_OPS.load(Ordering::Relaxed),
        BYTES_READ.load(Ordering::Relaxed),
        BYTES_WRITTEN.load(Ordering::Relaxed),
        FLUSHES.load(Ordering::Relaxed),
        ERRORS.load(Ordering::Relaxed),
        RETRIES.load(Ordering::Relaxed),
    )
}

fn capacity_bytes() -> Option<u64> {
    info()?.0.checked_mul(SECTOR_SIZE)
}

fn in_range(offset: u64, length: usize) -> bool {
    let Some(capacity) = capacity_bytes() else {
        return false;
    };
    match offset.checked_add(length as u64) {
        Some(end) => end <= capacity,
        None => false,
    }
}

pub fn init() -> Result<bool, &'static str> {
    if crate::virtio_blk::init()? {
        BACKEND.store(VIRTIO, Ordering::Release);
        GUARDIAN.store(detect_guardian(), Ordering::Release);
        return Ok(true);
    }
    #[cfg(target_arch = "x86_64")]
    if crate::ahci::init()? {
        BACKEND.store(AHCI, Ordering::Release);
        GUARDIAN.store(detect_guardian(), Ordering::Release);
        return Ok(true);
    }
    #[cfg(target_arch = "x86_64")]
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

/// Reads the Guardian tables and remembers whether this disk has protected sectors.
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

/// True when the byte range touches the protected sectors (LBA 0 to the system area).
fn guarded_range(offset: u64, length: usize) -> bool {
    if !guardian_protected() || length == 0 {
        return false;
    }
    offset / SECTOR_SIZE < GUARDIAN_SYSTEM_LBA
}

/// Proves the current driver refuses writes into the protected sectors.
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
    // Writing a sector back unchanged is harmless if the protection ever failed.
    let mut mbr = [0u8; SECTOR_SIZE as usize];
    read_bytes(0, &mut mbr)?;
    let mbr_denied = write_bytes(0, &mbr).is_err();
    let mut after = [0u8; SECTOR_SIZE as usize];
    read_bytes(GUARDIAN_ZONE_LBA * SECTOR_SIZE, &mut after)?;
    Ok(sector_denied && crossing_denied && mbr_denied && before == after)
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
        #[cfg(target_arch = "x86_64")]
        AHCI => crate::ahci::info(),
        #[cfg(target_arch = "x86_64")]
        NVME => crate::nvme::info(),
        _ => None,
    }
}

pub fn read_bytes(offset: u64, output: &mut [u8]) -> Result<(), &'static str> {
    if !in_range(offset, output.len()) {
        ERRORS.fetch_add(1, Ordering::Relaxed);
        return Err("block read is outside the device");
    }
    let mut attempt = 0u32;
    loop {
        let result = match BACKEND.load(Ordering::Acquire) {
            VIRTIO => crate::virtio_blk::read_bytes(offset, output),
            #[cfg(target_arch = "x86_64")]
            AHCI => crate::ahci::read_bytes(offset, output),
            #[cfg(target_arch = "x86_64")]
            NVME => crate::nvme::read_bytes(offset, output),
            _ => Err("no block device"),
        };
        match result {
            Ok(()) => {
                READ_OPS.fetch_add(1, Ordering::Relaxed);
                BYTES_READ.fetch_add(output.len() as u64, Ordering::Relaxed);
                return Ok(());
            }
            Err(message) if attempt == 0 => {
                RETRIES.fetch_add(1, Ordering::Relaxed);
                attempt = 1;
                let _ = message;
            }
            Err(message) => {
                ERRORS.fetch_add(1, Ordering::Relaxed);
                return Err(message);
            }
        }
    }
}

pub fn write_bytes(offset: u64, input: &[u8]) -> Result<(), &'static str> {
    if FROZEN.load(Ordering::Acquire) {
        return Err("disks are stopped for power off");
    }
    if guarded_range(offset, input.len()) {
        ERRORS.fetch_add(1, Ordering::Relaxed);
        return Err("write into the Guardian protected zone was refused");
    }
    if !in_range(offset, input.len()) {
        ERRORS.fetch_add(1, Ordering::Relaxed);
        return Err("block write is outside the device");
    }
    let mut attempt = 0u32;
    loop {
        let result = match BACKEND.load(Ordering::Acquire) {
            VIRTIO => crate::virtio_blk::write_bytes(offset, input),
            #[cfg(target_arch = "x86_64")]
            AHCI => crate::ahci::write_bytes(offset, input),
            #[cfg(target_arch = "x86_64")]
            NVME => crate::nvme::write_bytes(offset, input),
            _ => Err("no block device"),
        };
        match result {
            Ok(()) => {
                WRITE_OPS.fetch_add(1, Ordering::Relaxed);
                BYTES_WRITTEN.fetch_add(input.len() as u64, Ordering::Relaxed);
                return Ok(());
            }
            Err(message) if attempt == 0 => {
                RETRIES.fetch_add(1, Ordering::Relaxed);
                attempt = 1;
                let _ = message;
            }
            Err(message) => {
                ERRORS.fetch_add(1, Ordering::Relaxed);
                return Err(message);
            }
        }
    }
}

pub fn flush() -> Result<(), &'static str> {
    let result = match BACKEND.load(Ordering::Acquire) {
        VIRTIO => crate::virtio_blk::flush(),
        #[cfg(target_arch = "x86_64")]
        AHCI => crate::ahci::flush(),
        #[cfg(target_arch = "x86_64")]
        NVME => crate::nvme::flush(),
        _ => Err("no block device"),
    };
    match result {
        Ok(()) => {
            FLUSHES.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        Err(message) => {
            ERRORS.fetch_add(1, Ordering::Relaxed);
            Err(message)
        }
    }
}

/// Error-recovery probe: an out-of-range read must fail cleanly (counted as an
/// error) and a valid sector must still be readable afterwards, so a bad range
/// never wedges the device or panics the kernel.
pub fn error_test() -> Result<bool, &'static str> {
    let before = ERRORS.load(Ordering::Relaxed);
    let sectors = info().ok_or("no block device")?.0;
    let mut byte = [0u8; 1];
    let rejected = read_bytes(sectors.saturating_mul(SECTOR_SIZE), &mut byte).is_err();
    let counted = ERRORS.load(Ordering::Relaxed) == before + 1;
    let mut probe = [0u8; SECTOR_SIZE as usize];
    let usable = read_bytes(0, &mut probe).is_ok();
    Ok(rejected && counted && usable)
}
