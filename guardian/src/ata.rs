//! ATA PIO driver (primary channel, master drive, LBA28), polled.
//! Enough for the boot disk on IDE/legacy-mode SATA controllers; AHCI and
//! NVMe come with the storage milestone (H8).

use crate::console::{inb, outb};
use core::arch::asm;

const DATA: u16 = 0x1f0;
const COUNT: u16 = 0x1f2;
const LBA_LOW: u16 = 0x1f3;
const LBA_MID: u16 = 0x1f4;
const LBA_HIGH: u16 = 0x1f5;
const DRIVE: u16 = 0x1f6;
const COMMAND: u16 = 0x1f7;
const CONTROL: u16 = 0x3f6;

const BSY: u8 = 0x80;
const DF: u8 = 0x20;
const DRQ: u8 = 0x08;
const ERR: u8 = 0x01;

const READ_SECTORS: u8 = 0x20;
const WRITE_SECTORS: u8 = 0x30;
const FLUSH_CACHE: u8 = 0xe7;
const IDENTIFY: u8 = 0xec;

pub const SECTOR: usize = 512;
const MAX_PER_COMMAND: usize = 128;

static mut SECTORS: u64 = 0;

fn status() -> u8 {
    // SAFETY: ATA status register.
    unsafe { inb(COMMAND) }
}

/// ~400 ns: four reads of the alternate status register.
fn settle() {
    for _ in 0..4 {
        // SAFETY: ATA alternate status register.
        unsafe { inb(CONTROL) };
    }
}

fn wait_ready() -> Result<u8, &'static str> {
    for _ in 0..50_000_000u32 {
        let value = status();
        if value & BSY == 0 {
            return if value & (ERR | DF) != 0 {
                Err("drive reported an error")
            } else {
                Ok(value)
            };
        }
        core::hint::spin_loop();
    }
    Err("drive timeout")
}

fn wait_data() -> Result<(), &'static str> {
    loop {
        let value = wait_ready()?;
        if value & DRQ != 0 {
            return Ok(());
        }
    }
}

/// Detects the drive; returns its size in sectors.
pub fn init() -> Result<u64, &'static str> {
    // SAFETY: legacy ATA ports; interrupts from the drive are disabled (nIEN).
    unsafe {
        outb(CONTROL, 0x02);
        outb(DRIVE, 0xa0);
        settle();
        if status() == 0xff {
            return Err("no ATA controller");
        }
        outb(COUNT, 0);
        outb(LBA_LOW, 0);
        outb(LBA_MID, 0);
        outb(LBA_HIGH, 0);
        outb(COMMAND, IDENTIFY);
        if status() == 0 {
            return Err("no drive on the primary channel");
        }
        wait_ready()?;
        if inb(LBA_MID) != 0 || inb(LBA_HIGH) != 0 {
            return Err("not an ATA disk (ATAPI or SATA-native)");
        }
        wait_data()?;
        let mut words = [0u16; 256];
        for word in words.iter_mut() {
            *word = inw(DATA);
        }
        let sectors = words[60] as u64 | ((words[61] as u64) << 16);
        if sectors == 0 {
            return Err("drive without LBA");
        }
        SECTORS = sectors;
        Ok(sectors)
    }
}

pub fn sectors() -> u64 {
    // SAFETY: written once by `init`.
    unsafe { SECTORS }
}

unsafe fn inw(port: u16) -> u16 {
    let value: u16;
    unsafe {
        asm!("in ax, dx", in("dx") port, out("ax") value, options(nomem, nostack, preserves_flags))
    };
    value
}

unsafe fn outw(port: u16, value: u16) {
    unsafe {
        asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags))
    };
}

fn command(lba: u64, count: usize, command: u8) -> Result<(), &'static str> {
    if lba + count as u64 > sectors() || lba + count as u64 > 1 << 28 {
        return Err("access beyond the end of the disk");
    }
    wait_ready()?;
    // SAFETY: LBA28 command block.
    unsafe {
        outb(DRIVE, 0xe0 | ((lba >> 24) & 0x0f) as u8);
        settle();
        outb(COUNT, (count % 256) as u8);
        outb(LBA_LOW, lba as u8);
        outb(LBA_MID, (lba >> 8) as u8);
        outb(LBA_HIGH, (lba >> 16) as u8);
        outb(COMMAND, command);
    }
    Ok(())
}

/// Reads `buffer.len() / 512` sectors starting at `lba`.
pub fn read(mut lba: u64, buffer: &mut [u8]) -> Result<(), &'static str> {
    if buffer.len() % SECTOR != 0 {
        return Err("unaligned read");
    }
    for chunk in buffer.chunks_mut(SECTOR * MAX_PER_COMMAND) {
        let count = chunk.len() / SECTOR;
        command(lba, count, READ_SECTORS)?;
        for sector in chunk.chunks_mut(SECTOR) {
            wait_data()?;
            for pair in sector.chunks_mut(2) {
                // SAFETY: data register while DRQ is set.
                pair.copy_from_slice(&unsafe { inw(DATA) }.to_le_bytes());
            }
        }
        lba += count as u64;
    }
    Ok(())
}

/// Writes whole sectors starting at `lba` and flushes the drive cache.
pub fn write(mut lba: u64, data: &[u8]) -> Result<(), &'static str> {
    if data.len() % SECTOR != 0 {
        return Err("unaligned write");
    }
    for chunk in data.chunks(SECTOR * MAX_PER_COMMAND) {
        let count = chunk.len() / SECTOR;
        command(lba, count, WRITE_SECTORS)?;
        for sector in chunk.chunks(SECTOR) {
            wait_data()?;
            for pair in sector.chunks(2) {
                // SAFETY: data register while DRQ is set.
                unsafe { outw(DATA, u16::from_le_bytes([pair[0], pair[1]])) };
            }
        }
        wait_ready()?;
        lba += count as u64;
    }
    // SAFETY: cache flush so a power cut cannot lose the write.
    unsafe { outb(COMMAND, FLUSH_CACHE) };
    wait_ready()?;
    Ok(())
}
