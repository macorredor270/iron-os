//! AHCI (SATA) host controller: polled, one command at a time.
//!
//! Legacy IDE and VirtIO are separate drivers; this one talks to the HBA
//! registers through BAR5 and moves data with a single PRDT entry per command.

use core::sync::atomic::{Ordering, fence};
use iron_core::sync::SpinLock;

const CLASS_STORAGE: u8 = 0x01;
const SUBCLASS_SATA: u8 = 0x06;

const HBA_GHC: usize = 0x04;
const HBA_PI: usize = 0x0c;

const PORT_BASE: usize = 0x100;
const PORT_STRIDE: usize = 0x80;

const PX_CLB: usize = 0x00;
const PX_CLBU: usize = 0x04;
const PX_FB: usize = 0x08;
const PX_FBU: usize = 0x0c;
const PX_IS: usize = 0x10;
const PX_CMD: usize = 0x18;
const PX_TFD: usize = 0x20;
const PX_SIG: usize = 0x24;
const PX_SSTS: usize = 0x28;
const PX_SERR: usize = 0x30;
const PX_CI: usize = 0x38;

const ATA_READ_DMA_EXT: u8 = 0x25;
const ATA_WRITE_DMA_EXT: u8 = 0x35;
const ATA_IDENTIFY: u8 = 0xec;
const ATA_FLUSH_EXT: u8 = 0xea;

struct Controller {
    base: u64,
    port: usize,
    sectors: u64,
    command_list: u64,
    table: u64,
    bounce: u64,
}

static DEVICE: SpinLock<Option<Controller>> = SpinLock::new(None);

impl Controller {
    fn bounce_ptr(&self) -> *mut u8 {
        crate::mm::phys_to_virt(self.bounce)
    }
}

fn read_register(base: u64, offset: usize) -> u32 {
    // SAFETY: `base` is the mapped HBA register window and `offset` is one of
    // the aligned register offsets used by this module.
    unsafe { core::ptr::read_volatile((base + offset as u64) as *const u32) }
}

fn write_register(base: u64, offset: usize, value: u32) {
    // SAFETY: same window and offsets as `read_register`.
    unsafe { core::ptr::write_volatile((base + offset as u64) as *mut u32, value) }
}

fn port(index: usize, register: usize) -> usize {
    PORT_BASE + index * PORT_STRIDE + register
}

fn frame() -> Result<(u64, u64), &'static str> {
    let physical = crate::mm::allocate_frame().ok_or("out of frames for AHCI DMA")?;
    let virtual_address = crate::mm::phys_to_virt(physical) as u64;
    // SAFETY: the frame is mapped and owned by this driver.
    unsafe { core::ptr::write_bytes(virtual_address as *mut u8, 0, 4096) };
    Ok((physical, virtual_address))
}

fn wait_command_slot(base: u64, port_index: usize) -> Result<(), &'static str> {
    for _ in 0..10_000_000u32 {
        if read_register(base, port(port_index, PX_CMD)) & (1 << 15) == 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("AHCI command engine did not stop")
}

fn stop_port(base: u64, port_index: usize) {
    let mut command = read_register(base, port(port_index, PX_CMD));
    command &= !1; // ST
    write_register(base, port(port_index, PX_CMD), command);
    if wait_command_slot(base, port_index).is_ok() {
        command &= !(1 << 4); // FRE
        write_register(base, port(port_index, PX_CMD), command);
        for _ in 0..1_000_000u32 {
            if read_register(base, port(port_index, PX_CMD)) & (1 << 14) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

/// Lets the port receive, which is how it learns what is connected: without
/// firmware nobody has asked yet.
fn receive(base: u64, port_index: usize, command_list: u64, fis: u64) {
    write_register(base, port(port_index, PX_CLB), command_list as u32);
    write_register(base, port(port_index, PX_CLBU), (command_list >> 32) as u32);
    write_register(base, port(port_index, PX_FB), fis as u32);
    write_register(base, port(port_index, PX_FBU), (fis >> 32) as u32);
    write_register(base, port(port_index, PX_SERR), 0xffff_ffff);
    write_register(base, port(port_index, PX_IS), 0xffff_ffff);
    let command = read_register(base, port(port_index, PX_CMD));
    // Powered, spun up and receiving.
    let on = (1 << 4) | (1 << 2) | (1 << 1);
    write_register(base, port(port_index, PX_CMD), command | on);
    for _ in 0..10_000_000u32 {
        let busy = read_register(base, port(port_index, PX_TFD)) & 0x88 != 0;
        if !busy && read_register(base, port(port_index, PX_SIG)) != u32::MAX {
            break;
        }
        core::hint::spin_loop();
    }
}

/// Lets it take commands.
fn start_port(base: u64, port_index: usize) {
    let command = read_register(base, port(port_index, PX_CMD));
    write_register(base, port(port_index, PX_CMD), command | 1);
}

/// Issues one ATA command. `buffer` is the physical address and byte length of
/// the DMA buffer; `None` sends a command without data (FLUSH).
fn issue(
    controller: &Controller,
    command: u8,
    lba: u64,
    count: u16,
    buffer: Option<(u64, u32)>,
) -> Result<(), &'static str> {
    let base = controller.base;
    let index = controller.port;
    let header = crate::mm::phys_to_virt(controller.command_list);
    let table = crate::mm::phys_to_virt(controller.table);
    // SAFETY: the command list and the table are DMA frames owned by this
    // driver; the HBA reads them through their physical addresses.
    unsafe {
        core::ptr::write_bytes(header, 0, 32);
        core::ptr::write_bytes(table, 0, 4096);
        let flags = 5u32 | ((buffer.is_some() as u32) << 16);
        let header_words = header as *mut u32;
        header_words.write_volatile(flags);
        header_words.add(2).write_volatile(controller.table as u32);
        header_words
            .add(3)
            .write_volatile((controller.table >> 32) as u32);

        let fis = table;
        fis.write(0x27); // host-to-device register FIS
        fis.add(1).write(0x80); // command
        fis.add(2).write(command);
        fis.add(3).write(0);
        fis.add(4).write(lba as u8);
        fis.add(5).write((lba >> 8) as u8);
        fis.add(6).write((lba >> 16) as u8);
        fis.add(7).write(0x40); // LBA mode
        fis.add(8).write((lba >> 24) as u8);
        fis.add(9).write((lba >> 32) as u8);
        fis.add(10).write((lba >> 40) as u8);
        fis.add(11).write(0);
        fis.add(12).write(count as u8);
        fis.add(13).write((count >> 8) as u8);
        fis.add(14).write(0);
        fis.add(15).write(0);

        if let Some((physical, bytes)) = buffer {
            let prdt = table.add(128);
            core::ptr::write_unaligned(prdt as *mut u64, physical);
            core::ptr::write_unaligned(prdt.add(12) as *mut u32, bytes.saturating_sub(1));
        }
    }
    fence(Ordering::SeqCst);
    write_register(base, port(index, PX_IS), 0xffff_ffff);
    write_register(base, port(index, PX_CI), 1);
    let mut completed = false;
    for _ in 0..10_000_000u32 {
        if read_register(base, port(index, PX_CI)) & 1 == 0 {
            completed = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !completed {
        return Err("AHCI command timed out");
    }
    let interrupt = read_register(base, port(index, PX_IS));
    let task_file = read_register(base, port(index, PX_TFD));
    write_register(base, port(index, PX_IS), interrupt);
    fence(Ordering::SeqCst);
    if task_file & 1 != 0 || interrupt & (1 << 30) != 0 {
        return Err("AHCI command failed");
    }
    Ok(())
}

fn identify(controller: &Controller) -> Result<u64, &'static str> {
    issue(
        controller,
        ATA_IDENTIFY,
        0,
        1,
        Some((controller.bounce, 512)),
    )?;
    // SAFETY: the HBA wrote one sector of identify data into the bounce frame.
    let words = unsafe { core::slice::from_raw_parts(controller.bounce_ptr() as *const u16, 256) };
    let sectors = (words[100] as u64)
        | ((words[101] as u64) << 16)
        | ((words[102] as u64) << 32)
        | ((words[103] as u64) << 48);
    if sectors != 0 {
        return Ok(sectors);
    }
    let low = (words[60] as u64) | ((words[61] as u64) << 16);
    if low == 0 {
        return Err("AHCI disk reports zero capacity");
    }
    Ok(low)
}

pub fn init() -> Result<bool, &'static str> {
    if DEVICE.lock().is_some() {
        return Ok(true);
    }
    let Some((bus, slot, function)) = crate::pci::find_class(CLASS_STORAGE, SUBCLASS_SATA) else {
        return Ok(false);
    };
    crate::pci::enable(bus, slot, function);
    let (physical, size) = crate::pci::memory_bar(bus, slot, function, 5)
        .ok_or("the AHCI controller has no memory BAR5")?;
    crate::serial::write_str("[INFO] AHCI controller at ");
    crate::serial::write_dec(bus as u64);
    crate::serial::write_str(":");
    crate::serial::write_dec(slot as u64);
    crate::serial::write_str(".");
    crate::serial::write_dec(function as u64);
    crate::serial::write_str(", BAR5 ");
    crate::serial::write_hex64(physical);
    crate::serial::write_str(", window ");
    crate::serial::write_dec(size);
    crate::serial::write_str(" bytes\n");
    let window = size.max(0x2000);
    let base = crate::mm::map_device(physical, window).ok_or("could not map the AHCI registers")?;
    write_register(base, HBA_GHC, read_register(base, HBA_GHC) | (1 << 31));
    let ports = read_register(base, HBA_PI);
    for index in 0..32usize {
        if ports & (1 << index) == 0 {
            continue;
        }
        let detection = read_register(base, port(index, PX_SSTS));
        if detection & 0xf != 3 {
            continue;
        }
        let (command_list, _) = frame()?;
        let (fis, _) = frame()?;
        let (table, _) = frame()?;
        let (bounce, _) = frame()?;
        stop_port(base, index);
        receive(base, index, command_list, fis);
        if read_register(base, port(index, PX_SIG)) != 0x0000_0101 {
            crate::serial::write_str("[INFO] AHCI port ");
            crate::serial::write_dec(index as u64);
            crate::serial::write_str(" is not an ATA disk (signature ");
            crate::serial::write_hex64(read_register(base, port(index, PX_SIG)) as u64);
            crate::serial::write_str(")\n");
            stop_port(base, index);
            for physical in [command_list, fis, table, bounce] {
                crate::mm::free_frame(physical);
            }
            continue;
        }
        start_port(base, index);
        let controller = Controller {
            base,
            port: index,
            sectors: 0,
            command_list,
            table,
            bounce,
        };
        let sectors = match identify(&controller) {
            Ok(sectors) => sectors,
            Err(message) => {
                crate::serial::write_str("[FAIL] AHCI identify on port ");
                crate::serial::write_dec(index as u64);
                crate::serial::write_str(": ");
                crate::serial::write_str(message);
                crate::serial::write_str("\n");
                continue;
            }
        };
        let controller = Controller {
            sectors,
            ..controller
        };
        *DEVICE.lock() = Some(controller);
        return Ok(true);
    }
    Ok(false)
}

pub fn info() -> Option<(u64, bool, bool)> {
    DEVICE
        .lock()
        .as_ref()
        .map(|controller| (controller.sectors, false, true))
}

pub fn read_bytes(offset: u64, output: &mut [u8]) -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let controller = guard.as_mut().ok_or("no AHCI disk")?;
    let capacity = controller.sectors.saturating_mul(512);
    if offset.saturating_add(output.len() as u64) > capacity {
        return Err("AHCI read is outside the disk");
    }
    let mut position = offset;
    let mut copied = 0usize;
    while copied < output.len() {
        let sector = position / 512;
        let within = (position % 512) as usize;
        // Aligned runs move up to eight sectors with one PRDT entry.
        if within == 0 {
            let chunk = ((output.len() - copied) / 512 * 512).min(4096);
            if chunk >= 512 {
                issue(
                    controller,
                    ATA_READ_DMA_EXT,
                    sector,
                    (chunk / 512) as u16,
                    Some((controller.bounce, chunk as u32)),
                )?;
                // SAFETY: the HBA filled the bounce frame with `chunk` bytes.
                let data = unsafe { core::slice::from_raw_parts(controller.bounce_ptr(), chunk) };
                output[copied..copied + chunk].copy_from_slice(data);
                copied += chunk;
                position += chunk as u64;
                continue;
            }
        }
        let count = (512 - within).min(output.len() - copied);
        issue(
            controller,
            ATA_READ_DMA_EXT,
            sector,
            1,
            Some((controller.bounce, 512)),
        )?;
        // SAFETY: the HBA filled the bounce frame with one sector.
        let data = unsafe { core::slice::from_raw_parts(controller.bounce_ptr(), 512) };
        output[copied..copied + count].copy_from_slice(&data[within..within + count]);
        copied += count;
        position += count as u64;
    }
    Ok(())
}

pub fn write_bytes(offset: u64, input: &[u8]) -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let controller = guard.as_mut().ok_or("no AHCI disk")?;
    let capacity = controller.sectors.saturating_mul(512);
    if offset.saturating_add(input.len() as u64) > capacity {
        return Err("AHCI write is outside the disk");
    }
    let mut position = offset;
    let mut copied = 0usize;
    while copied < input.len() {
        let sector = position / 512;
        let within = (position % 512) as usize;
        if within == 0 {
            let chunk = ((input.len() - copied) / 512 * 512).min(4096);
            if chunk >= 512 {
                // SAFETY: the bounce frame is owned by this driver.
                let bounce =
                    unsafe { core::slice::from_raw_parts_mut(controller.bounce_ptr(), chunk) };
                bounce.copy_from_slice(&input[copied..copied + chunk]);
                fence(Ordering::SeqCst);
                issue(
                    controller,
                    ATA_WRITE_DMA_EXT,
                    sector,
                    (chunk / 512) as u16,
                    Some((controller.bounce, chunk as u32)),
                )?;
                copied += chunk;
                position += chunk as u64;
                continue;
            }
        }
        let count = (512 - within).min(input.len() - copied);
        // SAFETY: the bounce frame is owned by this driver.
        let bounce = unsafe { core::slice::from_raw_parts_mut(controller.bounce_ptr(), 512) };
        issue(
            controller,
            ATA_READ_DMA_EXT,
            sector,
            1,
            Some((controller.bounce, 512)),
        )?;
        bounce[within..within + count].copy_from_slice(&input[copied..copied + count]);
        fence(Ordering::SeqCst);
        issue(
            controller,
            ATA_WRITE_DMA_EXT,
            sector,
            1,
            Some((controller.bounce, 512)),
        )?;
        copied += count;
        position += count as u64;
    }
    Ok(())
}

pub fn flush() -> Result<(), &'static str> {
    let guard = DEVICE.lock();
    let controller = guard.as_ref().ok_or("no AHCI disk")?;
    issue(controller, ATA_FLUSH_EXT, 0, 0, None)
}
