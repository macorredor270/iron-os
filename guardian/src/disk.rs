//! Boot disk access through the BIOS (INT 13h extensions, LBA).
//!
//! The Guardian always uses the drive the BIOS booted from (DL from the
//! MBR), whatever it is: IDE, SATA, NVMe or a USB stick in legacy mode. A
//! native driver would risk writing to the wrong disk (e.g. the internal
//! one when booted from USB) and is only needed once IRON OS runs (H8).

use core::ptr;

pub const SECTOR: usize = 512;
const BOOT_DRIVE: usize = 0x5e0;
/// Disk address packet / parameter block (real-mode DS:SI = 0:0x600).
const PACKET: usize = 0x600;
/// Bounce buffer below 1 MiB (segment 0x7000), 32 KiB per call.
const BUFFER: usize = 0x7_0000;
const BUFFER_SECTORS: usize = 64;

const READ: u32 = 0x42;
const WRITE: u32 = 0x43;
const PARAMETERS: u32 = 0x48;

static mut SECTORS: u64 = 0;

unsafe extern "C" {
    fn guardian_bios_disk(function: u32, drive: u32) -> u32;
}

pub fn drive() -> u8 {
    // SAFETY: stored by the real-mode entry code.
    unsafe { ptr::read_volatile(BOOT_DRIVE as *const u8) }
}

fn call(function: u32) -> Result<(), &'static str> {
    // SAFETY: the thunk switches to real mode and back; interrupts are off
    // in the Guardian, and the low-memory areas it uses are reserved for it.
    let result = unsafe { guardian_bios_disk(function, drive() as u32) };
    if result & 0xff00 != 0 {
        Err(match function {
            READ => "BIOS disk read failed",
            WRITE => "BIOS disk write failed (write-protected?)",
            _ => "BIOS disk call failed",
        })
    } else {
        Ok(())
    }
}

/// Returns the boot disk size in sectors.
pub fn init() -> Result<u64, &'static str> {
    // SAFETY: parameter block in the reserved scratch area.
    unsafe {
        ptr::write_bytes(PACKET as *mut u8, 0, 0x1e);
        ptr::write_volatile(PACKET as *mut u16, 0x1e);
    }
    call(PARAMETERS)?;
    // SAFETY: filled by the BIOS.
    let (sectors, sector_size) = unsafe {
        (
            ptr::read_unaligned((PACKET + 16) as *const u64),
            ptr::read_unaligned((PACKET + 24) as *const u16),
        )
    };
    if sector_size != 0 && sector_size as usize != SECTOR {
        return Err("boot disk does not use 512-byte sectors");
    }
    // Some BIOSes report 0 or garbage for USB sticks: stay permissive.
    let sectors = if sectors == 0 || sectors == u64::MAX {
        u32::MAX as u64
    } else {
        sectors
    };
    // SAFETY: single-threaded.
    unsafe { SECTORS = sectors };
    Ok(sectors)
}

pub fn sectors() -> u64 {
    // SAFETY: written once by `init`.
    unsafe { SECTORS }
}

fn transfer(function: u32, lba: u64, count: usize) -> Result<(), &'static str> {
    if lba + count as u64 > sectors() {
        return Err("access beyond the end of the disk");
    }
    // SAFETY: disk address packet in the scratch area.
    unsafe {
        let packet = PACKET as *mut u8;
        ptr::write_bytes(packet, 0, 16);
        packet.write_volatile(0x10);
        ptr::write_unaligned(packet.add(2).cast::<u16>(), count as u16);
        ptr::write_unaligned(packet.add(4).cast::<u16>(), 0);
        ptr::write_unaligned(packet.add(6).cast::<u16>(), (BUFFER >> 4) as u16);
        ptr::write_unaligned(packet.add(8).cast::<u64>(), lba);
    }
    call(function)
}

/// Reads `buffer.len() / 512` sectors starting at `lba`.
pub fn read(mut lba: u64, buffer: &mut [u8]) -> Result<(), &'static str> {
    if !buffer.len().is_multiple_of(SECTOR) {
        return Err("unaligned read");
    }
    for chunk in buffer.chunks_mut(SECTOR * BUFFER_SECTORS) {
        let count = chunk.len() / SECTOR;
        transfer(READ, lba, count)?;
        // SAFETY: the BIOS filled `count` sectors of the bounce buffer.
        unsafe { ptr::copy_nonoverlapping(BUFFER as *const u8, chunk.as_mut_ptr(), chunk.len()) };
        lba += count as u64;
    }
    Ok(())
}

/// Writes whole sectors starting at `lba`.
pub fn write(mut lba: u64, data: &[u8]) -> Result<(), &'static str> {
    if !data.len().is_multiple_of(SECTOR) {
        return Err("unaligned write");
    }
    for chunk in data.chunks(SECTOR * BUFFER_SECTORS) {
        let count = chunk.len() / SECTOR;
        // SAFETY: bounce buffer reserved for disk transfers.
        unsafe { ptr::copy_nonoverlapping(chunk.as_ptr(), BUFFER as *mut u8, chunk.len()) };
        transfer(WRITE, lba, count)?;
        lba += count as u64;
    }
    Ok(())
}
