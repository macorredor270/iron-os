//! NVMe controller: polled admin and I/O queue pairs, one command at a time.
//!
//! The driver brings up the admin queue pair from the PCI BAR, identifies
//! namespace 1, creates one I/O queue pair and moves single logical blocks
//! through a page-aligned bounce frame.

use core::sync::atomic::{Ordering, fence};
use iron_core::sync::SpinLock;

const CLASS_STORAGE: u8 = 0x01;
const SUBCLASS_NVME: u8 = 0x08;

const REG_CAP: usize = 0x00;
const REG_CC: usize = 0x14;
const REG_CSTS: usize = 0x1c;
const REG_AQA: usize = 0x24;
const REG_ASQ: usize = 0x28;
const REG_ACQ: usize = 0x30;

const DOORBELL_BASE: usize = 0x1000;

const ADMIN_DEPTH: usize = 8;
const IO_DEPTH: usize = 16;
const SECTOR_SIZE: u64 = 512;

const ADMIN_IDENTIFY: u8 = 0x06;
const ADMIN_CREATE_CQ: u8 = 0x05;
const ADMIN_CREATE_SQ: u8 = 0x01;

const IO_FLUSH: u8 = 0x00;
const IO_WRITE: u8 = 0x01;
const IO_READ: u8 = 0x02;

struct Controller {
    base: u64,
    sectors: u64,
    admin_sq: u64,
    admin_cq: u64,
    io_sq: u64,
    io_cq: u64,
    identify: u64,
    bounce: u64,
    admin_head: u16,
    admin_cq_head: u16,
    admin_phase: bool,
    io_tail: u16,
    io_cq_head: u16,
    io_phase: bool,
    next_cid: u16,
}

static DEVICE: SpinLock<Option<Controller>> = SpinLock::new(None);

impl Controller {
    fn bounce_ptr(&self) -> *mut u8 {
        crate::mm::phys_to_virt(self.bounce)
    }

    fn read32(&self, offset: usize) -> u32 {
        // SAFETY: `offset` is an aligned PCI BAR register inside the mapped window.
        unsafe { core::ptr::read_volatile((self.base + offset as u64) as *const u32) }
    }

    fn write32(&self, offset: usize, value: u32) {
        // SAFETY: same window as `read32`.
        unsafe { core::ptr::write_volatile((self.base + offset as u64) as *mut u32, value) }
    }
}

fn frame() -> Result<u64, &'static str> {
    let physical = crate::mm::allocate_frame().ok_or("out of frames for NVMe DMA")?;
    // SAFETY: the frame is mapped and owned by this driver.
    unsafe { core::ptr::write_bytes(crate::mm::phys_to_virt(physical), 0, 4096) };
    Ok(physical)
}

fn write_command(queue: u64, index: u16, command: &[u32; 16]) {
    let entry = crate::mm::phys_to_virt(queue) as *mut u32;
    // SAFETY: the entry lies inside the submission queue frame owned by the driver.
    unsafe {
        let slot = entry.add(index as usize * 16);
        for (word, value) in command.iter().enumerate() {
            slot.add(word).write_volatile(*value);
        }
    }
}

/// Waits for the next completion on `cq`, returning the status code.
fn completion(
    controller: &Controller,
    cq: u64,
    head: &mut u16,
    phase: &mut bool,
) -> Result<u16, &'static str> {
    let entries = crate::mm::phys_to_virt(cq) as *const u32;
    let mut spins = 0u32;
    loop {
        // SAFETY: the completion entry lies inside the queue frame.
        let status = unsafe { (entries.add(*head as usize * 4 + 3)).read_volatile() };
        if (status >> 16) & 1 == *phase as u32 {
            let code = ((status >> 17) & 0xff) as u16;
            let depth = if cq == controller.admin_cq {
                ADMIN_DEPTH
            } else {
                IO_DEPTH
            } as u16;
            *head += 1;
            if *head == depth {
                *head = 0;
                *phase = !*phase;
            }
            return Ok(code);
        }
        spins += 1;
        if spins > 20_000_000 {
            return Err("NVMe command timed out");
        }
        core::hint::spin_loop();
    }
}

fn ring_sq(controller: &Controller, queue_id: u16, tail: u16) {
    controller.write32(DOORBELL_BASE + queue_id as usize * 8, tail as u32);
}

fn ring_cq(controller: &Controller, queue_id: u16, head: u16) {
    controller.write32(DOORBELL_BASE + queue_id as usize * 8 + 4, head as u32);
}

fn admin_command(controller: &mut Controller, command: &[u32; 16]) -> Result<u16, &'static str> {
    write_command(controller.admin_sq, controller.admin_head, command);
    fence(Ordering::SeqCst);
    controller.admin_head = (controller.admin_head + 1) % ADMIN_DEPTH as u16;
    ring_sq(controller, 0, controller.admin_head);
    let mut cq_head = controller.admin_cq_head;
    let mut phase = controller.admin_phase;
    let code = completion(controller, controller.admin_cq, &mut cq_head, &mut phase);
    controller.admin_cq_head = cq_head;
    controller.admin_phase = phase;
    ring_cq(controller, 0, cq_head);
    let code = code?;
    if code != 0 {
        return Err("NVMe admin command failed");
    }
    Ok(code)
}

/// Returns the completion status of one I/O command.
fn io_command(controller: &mut Controller, command: &[u32; 16]) -> Result<u16, &'static str> {
    write_command(controller.io_sq, controller.io_tail, command);
    fence(Ordering::SeqCst);
    controller.io_tail = (controller.io_tail + 1) % IO_DEPTH as u16;
    ring_sq(controller, 1, controller.io_tail);
    let mut cq_head = controller.io_cq_head;
    let mut phase = controller.io_phase;
    let code = completion(controller, controller.io_cq, &mut cq_head, &mut phase)?;
    controller.io_cq_head = cq_head;
    controller.io_phase = phase;
    ring_cq(controller, 1, cq_head);
    if code != 0 {
        return Err("NVMe I/O command failed");
    }
    Ok(code)
}

fn create_queues(controller: &mut Controller) -> Result<(), &'static str> {
    let mut command = [0u32; 16];
    command[0] = ADMIN_CREATE_CQ as u32 | (controller.next_cid as u32) << 16;
    controller.next_cid = controller.next_cid.wrapping_add(1);
    command[6] = controller.io_cq as u32;
    command[7] = (controller.io_cq >> 32) as u32;
    command[10] = 1 | ((IO_DEPTH as u32 - 1) << 16);
    command[11] = 1; // physically contiguous
    admin_command(controller, &command)?;

    let mut command = [0u32; 16];
    command[0] = ADMIN_CREATE_SQ as u32 | (controller.next_cid as u32) << 16;
    controller.next_cid = controller.next_cid.wrapping_add(1);
    command[6] = controller.io_sq as u32;
    command[7] = (controller.io_sq >> 32) as u32;
    command[10] = 1 | ((IO_DEPTH as u32 - 1) << 16);
    command[11] = 1 | (1 << 16); // physically contiguous, CQ 1
    admin_command(controller, &command)?;
    Ok(())
}

pub fn init() -> Result<bool, &'static str> {
    if DEVICE.lock().is_some() {
        return Ok(true);
    }
    let Some((bus, slot, function)) = crate::pci::find_class(CLASS_STORAGE, SUBCLASS_NVME) else {
        return Ok(false);
    };
    crate::pci::enable(bus, slot, function);
    let (physical, size) = crate::pci::memory_bar(bus, slot, function, 0)
        .ok_or("the NVMe controller has no memory BAR0")?;
    let base = crate::mm::map_device(physical, size.max(0x4000))
        .ok_or("could not map the NVMe registers")?;
    crate::serial::write_str("[INFO] NVMe controller at ");
    crate::serial::write_dec(bus as u64);
    crate::serial::write_str(":");
    crate::serial::write_dec(slot as u64);
    crate::serial::write_str(".");
    crate::serial::write_dec(function as u64);
    crate::serial::write_str(", BAR0 ");
    crate::serial::write_hex64(physical);
    crate::serial::write_str("\n");

    let mut controller = Controller {
        base,
        sectors: 0,
        admin_sq: 0,
        admin_cq: 0,
        io_sq: 0,
        io_cq: 0,
        identify: 0,
        bounce: 0,
        admin_head: 0,
        admin_cq_head: 0,
        admin_phase: true,
        io_tail: 0,
        io_cq_head: 0,
        io_phase: true,
        next_cid: 1,
    };
    let maximum = controller.read32(REG_CAP) & 0xffff;
    if maximum + 1 < IO_DEPTH as u32 {
        return Err("the NVMe controller supports too few queue entries");
    }
    // Disable the controller before programming the queue addresses.
    controller.write32(REG_CC, 0);
    for _ in 0..5_000_000u32 {
        if controller.read32(REG_CSTS) & 1 == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    controller.admin_sq = frame()?;
    controller.admin_cq = frame()?;
    controller.io_sq = frame()?;
    controller.io_cq = frame()?;
    controller.identify = frame()?;
    controller.bounce = frame()?;
    controller.write32(
        REG_AQA,
        (ADMIN_DEPTH as u32 - 1) | ((ADMIN_DEPTH as u32 - 1) << 16),
    );
    controller.write32(REG_ASQ, controller.admin_sq as u32);
    controller.write32(REG_ASQ + 4, (controller.admin_sq >> 32) as u32);
    controller.write32(REG_ACQ, controller.admin_cq as u32);
    controller.write32(REG_ACQ + 4, (controller.admin_cq >> 32) as u32);
    controller.write32(REG_CC, 1 | (6 << 16) | (4 << 20));
    let mut ready = false;
    for _ in 0..10_000_000u32 {
        if controller.read32(REG_CSTS) & 1 == 1 {
            ready = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !ready {
        return Err("the NVMe controller did not become ready");
    }

    let mut command = [0u32; 16];
    command[0] = ADMIN_IDENTIFY as u32 | (controller.next_cid as u32) << 16;
    controller.next_cid = controller.next_cid.wrapping_add(1);
    command[1] = 1; // namespace 1
    command[6] = controller.identify as u32;
    command[7] = (controller.identify >> 32) as u32;
    command[10] = 0; // namespace identify
    if let Err(message) = admin_command(&mut controller, &command) {
        crate::serial::write_str("[FAIL] NVMe identify: ");
        crate::serial::write_str(message);
        crate::serial::write_str("\n");
        return Ok(false);
    }
    // SAFETY: the controller wrote the namespace identify page into the frame.
    let blocks =
        unsafe { (crate::mm::phys_to_virt(controller.identify) as *const u64).read_volatile() };
    if blocks == 0 {
        return Err("the NVMe namespace reports zero blocks");
    }
    controller.sectors = blocks;
    if let Err(message) = create_queues(&mut controller) {
        crate::serial::write_str("[FAIL] NVMe queues: ");
        crate::serial::write_str(message);
        crate::serial::write_str("\n");
        return Ok(false);
    }
    *DEVICE.lock() = Some(controller);
    Ok(true)
}

pub fn info() -> Option<(u64, bool, bool)> {
    DEVICE
        .lock()
        .as_ref()
        .map(|controller| (controller.sectors, false, true))
}

pub fn read_bytes(offset: u64, output: &mut [u8]) -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let controller = guard.as_mut().ok_or("no NVMe disk")?;
    let capacity = controller.sectors.saturating_mul(SECTOR_SIZE);
    if offset.saturating_add(output.len() as u64) > capacity {
        return Err("NVMe read is outside the disk");
    }
    let mut position = offset;
    let mut copied = 0usize;
    while copied < output.len() {
        let sector = position / SECTOR_SIZE;
        let within = (position % SECTOR_SIZE) as usize;
        // One PRP entry covers the whole 4 KiB bounce frame: eight sectors in
        // a single command when the range is aligned.
        if within == 0 {
            let chunk =
                ((output.len() - copied) / SECTOR_SIZE as usize * SECTOR_SIZE as usize).min(4096);
            if chunk >= SECTOR_SIZE as usize {
                let mut command = [0u32; 16];
                command[0] = IO_READ as u32 | (controller.next_cid as u32) << 16;
                controller.next_cid = controller.next_cid.wrapping_add(1);
                command[1] = 1;
                command[6] = controller.bounce as u32;
                command[7] = (controller.bounce >> 32) as u32;
                command[10] = sector as u32;
                command[11] = (sector >> 32) as u32;
                command[12] = (chunk as u32 / SECTOR_SIZE as u32) - 1;
                io_command(controller, &command)?;
                // SAFETY: the controller filled the bounce frame.
                let data = unsafe { core::slice::from_raw_parts(controller.bounce_ptr(), chunk) };
                output[copied..copied + chunk].copy_from_slice(data);
                copied += chunk;
                position += chunk as u64;
                continue;
            }
        }
        let count = (SECTOR_SIZE as usize - within).min(output.len() - copied);
        let mut command = [0u32; 16];
        command[0] = IO_READ as u32 | (controller.next_cid as u32) << 16;
        controller.next_cid = controller.next_cid.wrapping_add(1);
        command[1] = 1;
        command[6] = controller.bounce as u32;
        command[7] = (controller.bounce >> 32) as u32;
        command[10] = sector as u32;
        command[11] = (sector >> 32) as u32;
        command[12] = 0; // one logical block
        io_command(controller, &command)?;
        // SAFETY: the controller filled the bounce frame.
        let data =
            unsafe { core::slice::from_raw_parts(controller.bounce_ptr(), SECTOR_SIZE as usize) };
        output[copied..copied + count].copy_from_slice(&data[within..within + count]);
        copied += count;
        position += count as u64;
    }
    Ok(())
}

pub fn write_bytes(offset: u64, input: &[u8]) -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let controller = guard.as_mut().ok_or("no NVMe disk")?;
    let capacity = controller.sectors.saturating_mul(SECTOR_SIZE);
    if offset.saturating_add(input.len() as u64) > capacity {
        return Err("NVMe write is outside the disk");
    }
    let mut position = offset;
    let mut copied = 0usize;
    while copied < input.len() {
        let sector = position / SECTOR_SIZE;
        let within = (position % SECTOR_SIZE) as usize;
        if within == 0 {
            let chunk =
                ((input.len() - copied) / SECTOR_SIZE as usize * SECTOR_SIZE as usize).min(4096);
            if chunk >= SECTOR_SIZE as usize {
                // SAFETY: the bounce frame is owned by this driver.
                let bounce =
                    unsafe { core::slice::from_raw_parts_mut(controller.bounce_ptr(), chunk) };
                bounce.copy_from_slice(&input[copied..copied + chunk]);
                fence(Ordering::SeqCst);
                let mut command = [0u32; 16];
                command[0] = IO_WRITE as u32 | (controller.next_cid as u32) << 16;
                controller.next_cid = controller.next_cid.wrapping_add(1);
                command[1] = 1;
                command[6] = controller.bounce as u32;
                command[7] = (controller.bounce >> 32) as u32;
                command[10] = sector as u32;
                command[11] = (sector >> 32) as u32;
                command[12] = (chunk as u32 / SECTOR_SIZE as u32) - 1;
                io_command(controller, &command)?;
                copied += chunk;
                position += chunk as u64;
                continue;
            }
        }
        let count = (SECTOR_SIZE as usize - within).min(input.len() - copied);
        // SAFETY: the bounce frame is owned by this driver.
        let bounce = unsafe {
            core::slice::from_raw_parts_mut(controller.bounce_ptr(), SECTOR_SIZE as usize)
        };
        let mut command = [0u32; 16];
        command[0] = IO_READ as u32 | (controller.next_cid as u32) << 16;
        controller.next_cid = controller.next_cid.wrapping_add(1);
        command[1] = 1;
        command[6] = controller.bounce as u32;
        command[7] = (controller.bounce >> 32) as u32;
        command[10] = sector as u32;
        command[11] = (sector >> 32) as u32;
        io_command(controller, &command)?;
        bounce[within..within + count].copy_from_slice(&input[copied..copied + count]);
        fence(Ordering::SeqCst);
        let mut command = [0u32; 16];
        command[0] = IO_WRITE as u32 | (controller.next_cid as u32) << 16;
        controller.next_cid = controller.next_cid.wrapping_add(1);
        command[1] = 1;
        command[6] = controller.bounce as u32;
        command[7] = (controller.bounce >> 32) as u32;
        command[10] = sector as u32;
        command[11] = (sector >> 32) as u32;
        io_command(controller, &command)?;
        copied += count;
        position += count as u64;
    }
    Ok(())
}

pub fn flush() -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let controller = guard.as_mut().ok_or("no NVMe disk")?;
    let mut command = [0u32; 16];
    command[0] = IO_FLUSH as u32 | (controller.next_cid as u32) << 16;
    controller.next_cid = controller.next_cid.wrapping_add(1);
    command[1] = 1;
    io_command(controller, &command)?;
    Ok(())
}
