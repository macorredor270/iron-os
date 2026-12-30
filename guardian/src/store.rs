//! On-disk layout shared with `tools/make-disk.py` (512-byte sectors):
//!
//! ```text
//! LBA 0            IRON OS MBR (loads the Guardian)
//! LBA 1..          Guardian image
//! LBA 2048         Guardian zone (20 MiB): table "IRONGRD1", password
//!                  record "IRONPWD1", protected (known-good) kernels
//! LBA 43008        System area: table "IRONSYS1" and the active kernels,
//!                  which IRON OS's root may replace
//! ```
//! A table is one sector: magic[8], version u32, count u32, then up to 7
//! entries of 64 bytes: name[16], lba u32, bytes u32, reserved[8],
//! sha256[32].

use crate::disk::{self, SECTOR};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use iron_core::crypto::{constant_time_eq, hmac, sha256::Sha256};

pub const ZONE_LBA: u64 = 2048;
pub const ZONE_SECTORS: u64 = 40960;
pub const SYSTEM_LBA: u64 = ZONE_LBA + ZONE_SECTORS;
/// Each kernel slot in the system area: 5 MiB.
pub const SLOT_SECTORS: u64 = 10240;
pub const FIRST_SLOT: u64 = 8;
pub const ZONE_MAGIC: &[u8; 8] = b"IRONGRD1";
pub const SYSTEM_MAGIC: &[u8; 8] = b"IRONSYS1";
const PASSWORD_MAGIC: &[u8; 8] = b"IRONPWD1";
const PASSWORD_LBA: u64 = ZONE_LBA + 1;
const MAX_ENTRIES: usize = 7;
pub const PASSWORD_ITERATIONS: u32 = 50_000;

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub lba: u64,
    pub bytes: u32,
    pub sha256: [u8; 32],
}

fn read_sector(lba: u64) -> Result<[u8; SECTOR], &'static str> {
    let mut sector = [0u8; SECTOR];
    disk::read(lba, &mut sector)?;
    Ok(sector)
}

pub fn read_table(lba: u64, magic: &[u8; 8]) -> Result<Vec<Entry>, &'static str> {
    parse_table(&read_sector(lba)?, magic)
}

pub fn parse_table(sector: &[u8; SECTOR], magic: &[u8; 8]) -> Result<Vec<Entry>, &'static str> {
    if &sector[..8] != magic || sector[8..12] != 1u32.to_le_bytes() {
        return Err("table missing or damaged");
    }
    let count = u32::from_le_bytes(sector[12..16].try_into().unwrap()) as usize;
    if count > MAX_ENTRIES {
        return Err("table damaged");
    }
    let mut entries = Vec::new();
    for index in 0..count {
        let raw = &sector[16 + index * 64..16 + (index + 1) * 64];
        let name_length = raw[..16].iter().position(|&byte| byte == 0).unwrap_or(16);
        let name = core::str::from_utf8(&raw[..name_length]).map_err(|_| "table damaged")?;
        entries.push(Entry {
            name: String::from(name),
            lba: u32::from_le_bytes(raw[16..20].try_into().unwrap()) as u64,
            bytes: u32::from_le_bytes(raw[20..24].try_into().unwrap()),
            sha256: raw[32..64].try_into().unwrap(),
        });
    }
    Ok(entries)
}

pub fn write_table(lba: u64, magic: &[u8; 8], entries: &[Entry]) -> Result<(), &'static str> {
    if entries.len() > MAX_ENTRIES {
        return Err("too many entries");
    }
    let mut sector = [0u8; SECTOR];
    sector[..8].copy_from_slice(magic);
    sector[8..12].copy_from_slice(&1u32.to_le_bytes());
    sector[12..16].copy_from_slice(&(entries.len() as u32).to_le_bytes());
    for (index, entry) in entries.iter().enumerate() {
        let raw = &mut sector[16 + index * 64..16 + (index + 1) * 64];
        let name = entry.name.as_bytes();
        raw[..name.len().min(16)].copy_from_slice(&name[..name.len().min(16)]);
        raw[16..20].copy_from_slice(&(entry.lba as u32).to_le_bytes());
        raw[20..24].copy_from_slice(&entry.bytes.to_le_bytes());
        raw[32..64].copy_from_slice(&entry.sha256);
    }
    disk::write(lba, &sector)
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(data);
    hash.finalize()
}

/// Reads an entry's data and checks its SHA-256.
pub fn load(entry: &Entry) -> Result<Vec<u8>, &'static str> {
    let sectors = (entry.bytes as usize).div_ceil(SECTOR);
    if sectors as u64 > SLOT_SECTORS {
        return Err("entry larger than a slot");
    }
    let mut data = vec![0u8; sectors * SECTOR];
    disk::read(entry.lba, &mut data)?;
    data.truncate(entry.bytes as usize);
    if constant_time_eq(&sha256(&data), &entry.sha256) {
        Ok(data)
    } else {
        Err("SHA-256 mismatch (damaged or tampered)")
    }
}

pub fn find<'a>(entries: &'a [Entry], name: &str) -> Option<&'a Entry> {
    entries.iter().find(|entry| entry.name == name)
}

/// A disk installed with another slot size has its kernels, and so its snapshot
/// store, elsewhere: nothing here may write to it.
pub fn check_layout(zone: &[Entry]) -> Result<(), &'static str> {
    let in_place = |(slot, entry): (usize, &Entry)| {
        entry.lba == ZONE_LBA + FIRST_SLOT + slot as u64 * SLOT_SECTORS
    };
    if zone.iter().enumerate().all(in_place) {
        Ok(())
    } else {
        Err("disk installed with an older layout: reinstall it")
    }
}

/// Copies every protected entry back into the system area and rewrites the
/// system table. Existing system entries with other names are kept.
pub fn restore_system() -> Result<usize, &'static str> {
    let zone = read_table(ZONE_LBA, ZONE_MAGIC)?;
    check_layout(&zone)?;
    let mut system = read_table(SYSTEM_LBA, SYSTEM_MAGIC).unwrap_or_default();
    let mut restored = 0;
    for (slot, protected) in zone.iter().enumerate() {
        // One buffer per kernel: the Guardian heap is 6 MiB and kernels are
        // over 3 MiB, so extra copies here ran it out of memory.
        let mut data = load(protected)?;
        let lba = SYSTEM_LBA + FIRST_SLOT + slot as u64 * SLOT_SECTORS;
        data.resize(data.len().div_ceil(SECTOR) * SECTOR, 0);
        disk::write(lba, &data)?;
        drop(data);
        let entry = Entry {
            lba,
            ..protected.clone()
        };
        match system.iter_mut().find(|other| other.name == entry.name) {
            Some(existing) => *existing = entry,
            None => system.push(entry),
        }
        restored += 1;
    }
    write_table(SYSTEM_LBA, SYSTEM_MAGIC, &system)?;
    Ok(restored)
}

/// Stored password: PBKDF2-HMAC-SHA256 with a random salt.
pub struct Password {
    pub iterations: u32,
    pub salt: [u8; 16],
    pub hash: [u8; 32],
}

pub fn read_password() -> Result<Option<Password>, &'static str> {
    let sector = read_sector(PASSWORD_LBA)?;
    if &sector[..8] != PASSWORD_MAGIC || sector[12] != 1 {
        return Ok(None);
    }
    let iterations = u32::from_le_bytes(sector[8..12].try_into().unwrap());
    if iterations == 0 {
        return Ok(None);
    }
    Ok(Some(Password {
        iterations,
        salt: sector[16..32].try_into().unwrap(),
        hash: sector[32..64].try_into().unwrap(),
    }))
}

pub fn derive(password: &[u8], salt: &[u8; 16], iterations: u32) -> [u8; 32] {
    let mut hash = [0u8; 32];
    hmac::pbkdf2_sha256(password, salt, iterations, &mut hash);
    hash
}

pub fn write_password(password: &[u8]) -> Result<(), &'static str> {
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&crate::console::random_bytes()[..16]);
    let hash = derive(password, &salt, PASSWORD_ITERATIONS);
    let mut sector = [0u8; SECTOR];
    sector[..8].copy_from_slice(PASSWORD_MAGIC);
    sector[8..12].copy_from_slice(&PASSWORD_ITERATIONS.to_le_bytes());
    sector[12] = 1;
    sector[16..32].copy_from_slice(&salt);
    sector[32..64].copy_from_slice(&hash);
    disk::write(PASSWORD_LBA, &sector)
}

pub fn check_password(stored: &Password, attempt: &[u8]) -> bool {
    constant_time_eq(
        &derive(attempt, &stored.salt, stored.iterations),
        &stored.hash,
    )
}
