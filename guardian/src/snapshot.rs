//! G3 snapshots of the system area and the data partitions, kept inside the
//! Guardian zone, which IRON OS refuses to write (G2).
//!
//! Two slots. A new snapshot replaces a damaged or empty slot, otherwise the
//! older one, so a good snapshot always survives an interrupted `create`. The
//! header sector is written last and only after the payload reads back.
//!
//! ```text
//! header   magic "IRONSNP1", version u32, sequence u32, payload sectors u32,
//!          @20 creation time, @32 sha256(payload), @64 sha256(header bytes 0..64)
//! payload  one sector: partition count u32, then {start u32, sectors u32} of
//!          each primary and logical partition, and the MBR partition table at
//!          446; then records (the EBRs of logical partitions among them): a sector
//!          {lba u64, sectors u32, packed bytes u32} followed by the data, LZ
//!          compressed unless packed is 0. Zero blocks are not stored.
//! ```
//!
//! shortcut: about 5 MiB of compressed data per snapshot (what is free in the
//! zone); more needs a bigger kernel-protected area.

use crate::console::{self, put_dec, put_hex_bytes, puts};
use crate::disk::{self, SECTOR};
use crate::lz;
use crate::store::{self, SYSTEM_LBA, SYSTEM_MAGIC, ZONE_LBA, ZONE_MAGIC};
use alloc::vec;
use alloc::vec::Vec;
use iron_core::crypto::{constant_time_eq, sha256::Sha256};

const MAGIC: &[u8; 8] = b"IRONSNP1";
/// Zone sector where the store starts: after two protected kernel slots.
const STORE: u64 = store::FIRST_SLOT + 2 * store::SLOT_SECTORS;
const SLOTS: u64 = 2;
const SLOT: u64 = (store::ZONE_SECTORS - STORE) / SLOTS;
const PAYLOAD: u64 = SLOT - 1;
/// Partitions must start above the system area: room for three kernel slots.
const DATA_FLOOR: u64 = SYSTEM_LBA + store::FIRST_SLOT + 3 * store::SLOT_SECTORS;
/// Disk transfer size in sectors (64 KiB) and zero-detection block (4 KiB).
const CHUNK: u64 = 128;
const BLOCK: usize = 8 * SECTOR;
const MAX_PARTITIONS: usize = 32;
const TABLE: core::ops::Range<usize> = 446..510;

type Result<T> = core::result::Result<T, &'static str>;
type Sink<'a> = dyn FnMut(&[u8]) -> Result<()> + 'a;

struct Header {
    sequence: u32,
    sectors: u64,
    /// Century, year, month, day, hour, minute in BCD.
    time: [u8; 6],
    sha256: [u8; 32],
}

fn slot_lba(slot: u64) -> u64 {
    ZONE_LBA + STORE + slot * SLOT
}

fn entry_range(entry: &[u8]) -> (u64, u64) {
    let word = |at: usize| u32::from_le_bytes(entry[at..at + 4].try_into().unwrap()) as u64;
    (word(8), word(12))
}

fn is_extended(kind: u8) -> bool {
    matches!(kind, 0x05 | 0x0f | 0x85)
}

fn add(regions: &mut Vec<(u64, u64)>, start: u64, count: u64) -> Result<()> {
    if start < DATA_FLOOR || start + count > disk::sectors() {
        return Err("partition outside the data area (starts below LBA 63496?)");
    }
    if regions.len() == MAX_PARTITIONS {
        return Err("too many partitions");
    }
    regions.push((start, count));
    Ok(())
}

/// The primary and logical partitions of an MBR partition table. `ebr` gets
/// every extended boot record on the way.
fn partitions(
    table: &[u8],
    ebr: &mut dyn FnMut(u64, &[u8; SECTOR]) -> Result<()>,
) -> Result<Vec<(u64, u64)>> {
    let mut regions = Vec::new();
    for entry in table.as_chunks::<16>().0 {
        let (start, count) = entry_range(entry);
        match entry[4] {
            0 => continue,
            0xee => return Err("GPT disks not supported"),
            kind if is_extended(kind) => {
                let mut at = start;
                // Each link must move forward, so a looping chain cannot hang.
                loop {
                    if at < DATA_FLOOR || at >= disk::sectors() {
                        return Err("extended partition outside the data area");
                    }
                    let mut sector = [0u8; SECTOR];
                    disk::read(at, &mut sector)?;
                    if sector[510..] != [0x55, 0xaa] {
                        return Err("damaged extended partition table");
                    }
                    ebr(at, &sector)?;
                    let (offset, length) = entry_range(&sector[446..462]);
                    if sector[450] != 0 {
                        add(&mut regions, at + offset, length)?;
                    }
                    if !is_extended(sector[466]) {
                        break;
                    }
                    let next = start + entry_range(&sector[462..478]).0;
                    if next <= at {
                        return Err("damaged extended partition table");
                    }
                    at = next;
                }
            }
            _ => add(&mut regions, start, count)?,
        }
    }
    Ok(regions)
}

/// The partition list stored in the first payload sector.
fn saved_partitions(meta: &[u8; SECTOR]) -> Result<Vec<(u64, u64)>> {
    let word = |at: usize| u32::from_le_bytes(meta[at..at + 4].try_into().unwrap()) as u64;
    let count = word(0) as usize;
    if count > MAX_PARTITIONS {
        return Err("invalid partition list in the snapshot");
    }
    let mut regions = Vec::new();
    for index in 0..count {
        add(&mut regions, word(4 + index * 8), word(8 + index * 8))?;
    }
    Ok(regions)
}

fn record(emit: &mut Sink, mut lba: u64, data: &[u8]) -> Result<()> {
    for chunk in data.chunks(CHUNK as usize * SECTOR) {
        let count = chunk.len() / SECTOR;
        let mut packed = lz::compress(chunk);
        let length = packed.len();
        packed.resize(length.div_ceil(SECTOR) * SECTOR, 0);
        let smaller = packed.len() < chunk.len();
        let mut head = [0u8; SECTOR];
        head[..8].copy_from_slice(&lba.to_le_bytes());
        head[8..12].copy_from_slice(&(count as u32).to_le_bytes());
        if smaller {
            head[12..16].copy_from_slice(&(length as u32).to_le_bytes());
        }
        emit(&head)?;
        emit(if smaller { &packed } else { chunk })?;
        lba += count as u64;
    }
    Ok(())
}

/// Produces the payload of a snapshot of the current disk.
fn walk(emit: &mut Sink) -> Result<()> {
    let mut sector = [0u8; SECTOR];
    disk::read(0, &mut sector)?;
    let mut ebrs = Vec::new();
    let regions = partitions(&sector[TABLE], &mut |lba, data| {
        ebrs.push((lba, *data));
        Ok(())
    })?;
    let mut meta = [0u8; SECTOR];
    meta[..4].copy_from_slice(&(regions.len() as u32).to_le_bytes());
    for (index, (start, count)) in regions.iter().enumerate() {
        let at = 4 + index * 8;
        meta[at..at + 4].copy_from_slice(&(*start as u32).to_le_bytes());
        meta[at + 4..at + 8].copy_from_slice(&(*count as u32).to_le_bytes());
    }
    meta[TABLE].copy_from_slice(&sector[TABLE]);
    emit(&meta)?;
    for (lba, data) in ebrs {
        record(emit, lba, &data)?;
    }

    let zone = store::read_table(ZONE_LBA, ZONE_MAGIC)?;
    disk::read(SYSTEM_LBA, &mut sector)?;
    record(emit, SYSTEM_LBA, &sector)?;
    for entry in store::read_table(SYSTEM_LBA, SYSTEM_MAGIC)? {
        let mut data =
            store::load(&entry).map_err(|_| "a system kernel is damaged (run 'restore' first)")?;
        // Kernels identical to the protected copy are not stored twice.
        if !zone.iter().any(|kept| kept.sha256 == entry.sha256) {
            data.resize(data.len().div_ceil(SECTOR) * SECTOR, 0);
            record(emit, entry.lba, &data)?;
        }
    }

    let mut buffer = vec![0u8; CHUNK as usize * SECTOR];
    for (start, count) in regions {
        for at in (0..count).step_by(CHUNK as usize) {
            let length = CHUNK.min(count - at) as usize * SECTOR;
            disk::read(start + at, &mut buffer[..length])?;
            let used = |offset: usize| {
                let end = length.min(offset + BLOCK);
                buffer[offset..end].iter().any(|&byte| byte != 0)
            };
            let mut offset = 0;
            while offset < length {
                if !used(offset) {
                    offset += BLOCK;
                    continue;
                }
                let first = offset;
                while offset < length && used(offset) {
                    offset += BLOCK;
                }
                let lba = start + at + (first / SECTOR) as u64;
                record(emit, lba, &buffer[first..length.min(offset)])?;
            }
        }
    }
    Ok(())
}

fn header(slot: u64) -> Result<Header> {
    let mut sector = [0u8; SECTOR];
    disk::read(slot_lba(slot), &mut sector)?;
    if &sector[..8] != MAGIC || sector[8..12] != 1u32.to_le_bytes() {
        return Err("empty");
    }
    let sectors = u32::from_le_bytes(sector[16..20].try_into().unwrap()) as u64;
    if !constant_time_eq(&store::sha256(&sector[..64]), &sector[64..96]) || sectors > PAYLOAD {
        return Err("header damaged");
    }
    Ok(Header {
        sequence: u32::from_le_bytes(sector[12..16].try_into().unwrap()),
        sectors,
        time: sector[20..26].try_into().unwrap(),
        sha256: sector[32..64].try_into().unwrap(),
    })
}

fn payload_hash(slot: u64, sectors: u64) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; CHUNK as usize * SECTOR];
    for at in (0..sectors).step_by(CHUNK as usize) {
        let length = CHUNK.min(sectors - at) as usize * SECTOR;
        disk::read(slot_lba(slot) + 1 + at, &mut buffer[..length])?;
        hash.update(&buffer[..length]);
    }
    Ok(hash.finalize())
}

/// Header of a slot whose whole content matches its hash.
fn verify(slot: u64) -> Result<Header> {
    let header = header(slot)?;
    if payload_hash(slot, header.sectors)? != header.sha256 {
        return Err("SHA-256 mismatch (damaged or tampered)");
    }
    Ok(header)
}

/// The store must not overlap the protected kernels.
fn check_store() -> Result<()> {
    let zone = store::read_table(ZONE_LBA, ZONE_MAGIC)?;
    store::check_layout(&zone)?;
    let overlaps =
        |entry: &store::Entry| entry.lba + (entry.bytes as u64).div_ceil(512) > ZONE_LBA + STORE;
    if zone.iter().any(overlaps) {
        return Err("protected kernels occupy the snapshot store");
    }
    Ok(())
}

pub fn list() {
    if let Err(message) = check_store() {
        puts("  ");
        puts(message);
        puts("\n");
        return;
    }
    for slot in 0..SLOTS {
        puts("  slot ");
        put_dec(slot + 1);
        puts(": ");
        match header(slot) {
            Ok(found) => {
                puts("snapshot ");
                put_dec(found.sequence as u64);
                puts("  ");
                for (index, byte) in found.time.iter().enumerate() {
                    put_hex_bytes(&[*byte]);
                    puts(["", "-", "-", " ", ":", ""][index]);
                }
                puts("  ");
                put_dec(found.sectors / 2);
                puts(" KiB  ");
                puts(verify(slot).map_or_else(|message| message, |_| "OK"));
                puts("\n");
            }
            Err(message) => {
                puts(message);
                puts("\n");
            }
        }
    }
}

/// Returns the number of the new snapshot.
pub fn create() -> Result<u32> {
    check_store()?;
    let found = [verify(0).ok(), verify(1).ok()];
    let sequence = found
        .iter()
        .flatten()
        .map(|h| h.sequence)
        .max()
        .unwrap_or(0)
        + 1;
    let slot = match &found {
        [None, _] => 0,
        [_, None] => 1,
        [Some(a), Some(b)] => (a.sequence > b.sequence) as u64,
    };

    // Measure before touching anything: a snapshot that does not fit must not
    // cost the older one.
    let mut size = 0u64;
    walk(&mut |data| {
        size += (data.len() / SECTOR) as u64;
        Ok(())
    })?;
    if size > PAYLOAD {
        puts("[guardian] needed ");
        put_dec(size / 2);
        puts(" KiB, available ");
        put_dec(PAYLOAD / 2);
        puts(" KiB\n");
        return Err("data does not fit in a snapshot");
    }

    puts("[guardian] writing snapshot\n");
    let base = slot_lba(slot);
    disk::write(base, &[0u8; SECTOR])?;
    let mut hash = Sha256::new();
    let mut written = 0u64;
    walk(&mut |data| {
        let count = (data.len() / SECTOR) as u64;
        if written + count > PAYLOAD {
            return Err("data changed while being saved");
        }
        disk::write(base + 1 + written, data)?;
        hash.update(data);
        written += count;
        Ok(())
    })?;
    let digest = hash.finalize();
    if payload_hash(slot, written)? != digest {
        return Err("the snapshot does not read back (bad disk?)");
    }
    let mut sector = [0u8; SECTOR];
    sector[..8].copy_from_slice(MAGIC);
    sector[8..12].copy_from_slice(&1u32.to_le_bytes());
    sector[12..16].copy_from_slice(&sequence.to_le_bytes());
    sector[16..20].copy_from_slice(&(written as u32).to_le_bytes());
    sector[20..26].copy_from_slice(&console::clock());
    sector[32..64].copy_from_slice(&digest);
    let check = store::sha256(&sector[..64]);
    sector[64..96].copy_from_slice(&check);
    disk::write(base, &sector)?;
    Ok(sequence)
}

/// Reads, checks and unpacks every record of a verified payload.
fn each_record(
    base: u64,
    sectors: u64,
    apply: &mut dyn FnMut(u64, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut stored = vec![0u8; CHUNK as usize * SECTOR];
    let mut unpacked = vec![0u8; CHUNK as usize * SECTOR];
    let mut at = 1;
    while at < sectors {
        let mut head = [0u8; SECTOR];
        disk::read(base + at, &mut head)?;
        let lba = u64::from_le_bytes(head[..8].try_into().unwrap());
        let count = u32::from_le_bytes(head[8..12].try_into().unwrap()) as u64;
        let packed = u32::from_le_bytes(head[12..16].try_into().unwrap()) as usize;
        at += 1;
        let size = if packed == 0 {
            count
        } else {
            (packed as u64).div_ceil(SECTOR as u64)
        };
        if lba < SYSTEM_LBA
            || count == 0
            || count > CHUNK
            || size > CHUNK
            || lba + count > disk::sectors()
            || at + size > sectors
        {
            return Err("invalid record in the snapshot");
        }
        let data = &mut unpacked[..count as usize * SECTOR];
        let input = &mut stored[..size as usize * SECTOR];
        disk::read(base + at, input)?;
        if packed == 0 {
            data.copy_from_slice(input);
        } else if !lz::decompress(&input[..packed], data) {
            return Err("invalid compressed data in the snapshot");
        }
        apply(lba, data)?;
        at += size;
    }
    Ok(())
}

fn announce(regions: &[(u64, u64)], table_differs: bool) {
    puts("Restoring overwrites, losing every later change:\n  system table and kernels (LBA ");
    put_dec(SYSTEM_LBA);
    puts(")\n");
    for (start, count) in regions {
        puts("  partition at LBA ");
        put_dec(*start);
        puts(", ");
        put_dec(count / 2);
        puts(" KiB: the whole partition\n");
    }
    puts(if table_differs {
        "  the MBR partition table (it differs from the saved one)\n"
    } else {
        "  the MBR partition table is unchanged\n"
    });
}

/// Puts the system area and the partitions back as they were. Everything is
/// verified and listed before the first write, and only `confirmed` writes.
/// The snapshot is never modified, so an interrupted restore is repeated.
pub fn restore(sequence: u32, confirmed: bool) -> Result<()> {
    check_store()?;
    let slot = (0..SLOTS)
        .find(|&slot| header(slot).is_ok_and(|h| h.sequence == sequence))
        .ok_or("no such snapshot")?;
    let found = verify(slot)?;
    let base = slot_lba(slot) + 1;
    let mut meta = [0u8; SECTOR];
    disk::read(base, &mut meta)?;
    let regions = saved_partitions(&meta)?;

    // Dry run: every record unpacks and the system kernels can be rebuilt.
    let mut table = [0u8; SECTOR];
    each_record(base, found.sectors, &mut |lba, data| {
        if lba == SYSTEM_LBA {
            table.copy_from_slice(&data[..SECTOR]);
        }
        Ok(())
    })?;
    let zone = store::read_table(ZONE_LBA, ZONE_MAGIC)?;
    let system = store::parse_table(&table, SYSTEM_MAGIC)?;
    for kept in &zone {
        if system.iter().any(|entry| entry.sha256 == kept.sha256) {
            store::load(kept)?;
        }
    }

    let mut mbr = [0u8; SECTOR];
    disk::read(0, &mut mbr)?;
    announce(&regions, mbr[TABLE] != meta[TABLE]);
    if !confirmed {
        puts("Nothing written. To proceed: snapshot restore ");
        put_dec(sequence as u64);
        puts(" confirm\n");
        return Ok(());
    }

    puts("[guardian] restoring (if interrupted, run it again)\n");
    let zeros = vec![0u8; CHUNK as usize * SECTOR];
    for (start, count) in regions {
        for at in (0..count).step_by(CHUNK as usize) {
            let length = CHUNK.min(count - at) as usize * SECTOR;
            disk::write(start + at, &zeros[..length])?;
        }
    }
    drop(zeros);
    each_record(base, found.sectors, &mut |lba, data| {
        // The system table goes last, once its kernels are in place.
        if lba == SYSTEM_LBA {
            Ok(())
        } else {
            disk::write(lba, data)
        }
    })?;
    for entry in system {
        if let Some(kept) = zone.iter().find(|kept| kept.sha256 == entry.sha256) {
            let mut data = store::load(kept)?;
            data.resize(data.len().div_ceil(SECTOR) * SECTOR, 0);
            disk::write(entry.lba, &data)?;
        }
    }
    disk::write(SYSTEM_LBA, &table)?;
    if mbr[TABLE] != meta[TABLE] {
        mbr[TABLE].copy_from_slice(&meta[TABLE]);
        disk::write(0, &mbr)?;
    }
    puts("[guardian] snapshot restored\n");
    Ok(())
}
