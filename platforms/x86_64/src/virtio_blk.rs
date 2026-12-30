//! Legacy VirtIO block driver (polling, one synchronous request at a time).
//!
//! Transports: transitional PCI I/O on x86 (`virtio-blk-pci,disable-modern=on`)
//! and virtio-mmio version 1 on AArch64 `virt` (`virtio-blk-device`). Data and
//! queue memory are kernel-resident DMA buffers; no user pointer reaches the
//! device.

use crate::mm;
use core::cell::UnsafeCell;
use core::sync::atomic::{Ordering, compiler_fence, fence};
use iron_core::sync::SpinLock;
use iron_core::virtio::{
    DESC_NEXT, DESC_WRITE, STATUS_ACKNOWLEDGE, STATUS_DRIVER, STATUS_DRIVER_OK, STATUS_FAILED,
    Transport,
};

// Legacy QueuePFN uses the device's maximum queue size; it is not writable.
// QEMU's transitional virtio-blk-pci advertises 256 entries by default.
const QUEUE_SIZE: usize = 256;
const SECTOR_SIZE: usize = 512;
const QUEUE_PAGE_SIZE: usize = 4096;
const USED_RING_OFFSET: usize = 8192;
const QUEUE_MEMORY_SIZE: usize = 12288;
const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;
const VIRTIO_BLK_S_OK: u8 = 0;
const VIRTIO_BLK_S_IOERR: u8 = 1;
const VIRTIO_BLK_S_UNSUPP: u8 = 2;
const VIRTIO_BLK_F_RO: u32 = 1 << 5;
const VIRTIO_BLK_F_FLUSH: u32 = 1 << 9;
// Must match guardian/src/store.rs and tools/make-disk.py.
const GUARDIAN_ZONE_LBA: u64 = 2048;
const GUARDIAN_ZONE_SECTORS: u64 = 40960;
const GUARDIAN_SYSTEM_LBA: u64 = GUARDIAN_ZONE_LBA + GUARDIAN_ZONE_SECTORS;
const IO_TIMEOUT: usize = 20_000_000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UsedElement {
    id: u32,
    length: u32,
}

#[repr(C, align(4096))]
struct QueueMemory {
    descriptors: [Descriptor; QUEUE_SIZE],
    available_flags: u16,
    available_index: u16,
    available_ring: [u16; QUEUE_SIZE],
    used_event: u16,
    _align_used: [u8; USED_RING_OFFSET - (16 * QUEUE_SIZE + 6 + 2 * QUEUE_SIZE)],
    used_flags: u16,
    used_index: u16,
    used_ring: [UsedElement; QUEUE_SIZE],
    available_event: u16,
    _padding: [u8; QUEUE_MEMORY_SIZE - (USED_RING_OFFSET + 6 + 8 * QUEUE_SIZE)],
}

const _: () = assert!(core::mem::size_of::<QueueMemory>() == QUEUE_MEMORY_SIZE);
const _: () = assert!(core::mem::align_of::<QueueMemory>() == QUEUE_PAGE_SIZE);
const _: () = assert!(core::mem::offset_of!(QueueMemory, descriptors) == 0);
const _: () = assert!(core::mem::offset_of!(QueueMemory, available_flags) == 16 * QUEUE_SIZE);
const _: () = assert!(core::mem::offset_of!(QueueMemory, used_flags) == USED_RING_OFFSET);
const _: () = assert!(core::mem::offset_of!(QueueMemory, used_ring) == USED_RING_OFFSET + 4);

impl QueueMemory {
    const fn new() -> Self {
        Self {
            descriptors: [Descriptor {
                address: 0,
                length: 0,
                flags: 0,
                next: 0,
            }; QUEUE_SIZE],
            available_flags: 0,
            available_index: 0,
            available_ring: [0; QUEUE_SIZE],
            used_event: 0,
            _align_used: [0; USED_RING_OFFSET - (16 * QUEUE_SIZE + 6 + 2 * QUEUE_SIZE)],
            used_flags: 0,
            used_index: 0,
            used_ring: [UsedElement { id: 0, length: 0 }; QUEUE_SIZE],
            available_event: 0,
            _padding: [0; QUEUE_MEMORY_SIZE - (USED_RING_OFFSET + 6 + 8 * QUEUE_SIZE)],
        }
    }
}

struct DmaCell<T>(UnsafeCell<T>);
unsafe impl<T: Send> Sync for DmaCell<T> {}

#[repr(C, align(16))]
struct RequestHeader {
    kind: u32,
    reserved: u32,
    sector: u64,
}

static QUEUE: DmaCell<QueueMemory> = DmaCell(UnsafeCell::new(QueueMemory::new()));
static REQUEST: DmaCell<RequestHeader> = DmaCell(UnsafeCell::new(RequestHeader {
    kind: 0,
    reserved: 0,
    sector: 0,
}));
/// Shared DMA buffer: one 4 KiB page, so an aligned request can move eight
/// sectors with one descriptor instead of one request per sector.
static DATA: DmaCell<[u8; 4096]> = DmaCell(UnsafeCell::new([0; 4096]));
static STATUS: DmaCell<u8> = DmaCell(UnsafeCell::new(0xff));

struct Device {
    transport: Transport,
    sectors: u64,
    queue_size: u16,
    next_available: u16,
    next_used: u16,
    read_only: bool,
    flush: bool,
    guardian_protected: bool,
}

static DEVICE: SpinLock<Option<Device>> = SpinLock::new(None);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn find_transport() -> Option<Transport> {
    let io = iron_core::virtio::pci::find_legacy(0x1001)?;
    (io != 0 && io <= 0xff00).then_some(Transport::Pci { io })
}

#[cfg(target_arch = "aarch64")]
fn find_transport() -> Option<Transport> {
    // QEMU `virt`: 32 virtio-mmio slots of 0x200 bytes.
    let window = mm::map_device(0x0a00_0000, 32 * 0x200)? as usize;
    (0..32)
        .map(|slot| window + slot * 0x200)
        .find(|&base| Transport::mmio_device_id(base) == Some(2))
        .map(|base| Transport::Mmio { base })
}

fn dma_address(pointer: *const u8) -> Option<u64> {
    mm::translate(pointer as u64)
}

/// Hands the queue at physical page `pfn` to the device.
fn activate_queue(transport: &Transport, pfn: u32) -> Result<(), &'static str> {
    const UNSUPPORTED: &str = "virtio-blk queue size is not the supported 256 entries";
    match *transport {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        Transport::Pci { io } => {
            use iron_core::port::{inw, outl, outw};
            // SAFETY: `io` is the legacy virtio I/O BAR: queue select, size and PFN.
            unsafe {
                outw(io + 0x0e, 0);
                if inw(io + 0x0c) != QUEUE_SIZE as u16 {
                    return Err(UNSUPPORTED);
                }
                outl(io + 0x08, pfn);
            }
        }
        #[cfg(target_arch = "aarch64")]
        Transport::Mmio { base } => {
            let register = |offset: usize| (base + offset) as *mut u32;
            // SAFETY: `base` is a mapped virtio-mmio v1 slot; these are its queue registers.
            unsafe {
                register(0x030).write_volatile(0); // QueueSel
                if (register(0x034).read_volatile() as usize) < QUEUE_SIZE {
                    return Err(UNSUPPORTED);
                }
                register(0x028).write_volatile(QUEUE_PAGE_SIZE as u32); // GuestPageSize
                register(0x038).write_volatile(QUEUE_SIZE as u32); // QueueNum
                register(0x03c).write_volatile(QUEUE_PAGE_SIZE as u32); // QueueAlign
                register(0x040).write_volatile(pfn);
            }
        }
        _ => return Err("virtio-blk transport is not supported on this machine"),
    }
    Ok(())
}

fn configure_queue(transport: &Transport) -> Result<(), &'static str> {
    let queue_pointer = QUEUE.0.get().cast::<u8>();
    let queue_physical = dma_address(queue_pointer).ok_or("virtio-blk queue not mapped")?;
    // SAFETY: the offset stays inside the page-aligned QUEUE static (QUEUE_MEMORY_SIZE bytes).
    let second_page = dma_address(unsafe { queue_pointer.add(QUEUE_PAGE_SIZE) })
        .ok_or("virtio-blk queue second page not mapped")?;
    // SAFETY: the offset stays inside the page-aligned QUEUE static (QUEUE_MEMORY_SIZE bytes).
    let third_page = dma_address(unsafe { queue_pointer.add(2 * QUEUE_PAGE_SIZE) })
        .ok_or("virtio-blk queue third page not mapped")?;
    if !queue_physical.is_multiple_of(QUEUE_PAGE_SIZE as u64)
        || second_page != queue_physical + QUEUE_PAGE_SIZE as u64
        || third_page != queue_physical + 2 * QUEUE_PAGE_SIZE as u64
        || queue_physical + QUEUE_MEMORY_SIZE as u64
            > (u32::MAX as u64 + 1) * QUEUE_PAGE_SIZE as u64
    {
        return Err("virtio-blk queue is not contiguous DMA memory");
    }
    // SAFETY: QUEUE is a static of QUEUE_MEMORY_SIZE bytes and the device is not started yet.
    unsafe { core::ptr::write_bytes(queue_pointer, 0, QUEUE_MEMORY_SIZE) };
    activate_queue(transport, (queue_physical >> 12) as u32)
}

/// Initializes the first legacy VirtIO block device, if present.
/// No device is a normal condition on machines without a separate data disk.
pub fn init() -> Result<bool, &'static str> {
    if DEVICE.lock().is_some() {
        return Ok(true);
    }
    let Some(transport) = find_transport() else {
        return Ok(false);
    };

    transport.set_status(0); // reset
    transport.set_status(STATUS_ACKNOWLEDGE);
    transport.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER);
    let negotiated = transport.host_features() & (VIRTIO_BLK_F_RO | VIRTIO_BLK_F_FLUSH);
    transport.set_guest_features(negotiated);
    configure_queue(&transport)?;
    transport.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK);
    let status = transport.status();
    if status & STATUS_DRIVER_OK == 0 || status & STATUS_FAILED != 0 {
        transport.set_status(status | STATUS_FAILED);
        return Err("virtio-blk refused DRIVER_OK");
    }
    let capacity = (0..8).fold(0u64, |value, index| {
        value | (u64::from(transport.config8(index)) << (8 * index))
    });
    if capacity == 0 {
        return Err("virtio-blk reports zero capacity");
    }
    let mut device = Device {
        transport,
        sectors: capacity,
        queue_size: QUEUE_SIZE as u16,
        next_available: 0,
        next_used: 0,
        read_only: negotiated & VIRTIO_BLK_F_RO != 0,
        flush: negotiated & VIRTIO_BLK_F_FLUSH != 0,
        guardian_protected: false,
    };
    // Identify a Guardian-formatted disk by both metadata tables. Once
    // detected, protection remains active in memory even if root corrupts a
    // table later; ordinary data disks are not restricted.
    if capacity > GUARDIAN_SYSTEM_LBA {
        let mut zone = [0u8; SECTOR_SIZE];
        let mut system = [0u8; SECTOR_SIZE];
        if request(
            &mut device,
            VIRTIO_BLK_T_IN,
            GUARDIAN_ZONE_LBA,
            Some(&mut zone),
        )
        .is_ok()
            && request(
                &mut device,
                VIRTIO_BLK_T_IN,
                GUARDIAN_SYSTEM_LBA,
                Some(&mut system),
            )
            .is_ok()
            && valid_guardian_table(&zone, b"IRONGRD1")
            && valid_guardian_table(&system, b"IRONSYS1")
        {
            device.guardian_protected = true;
        }
    }
    *DEVICE.lock() = Some(device);
    Ok(true)
}

pub fn info() -> Option<(u64, bool, bool)> {
    DEVICE
        .lock()
        .as_ref()
        .map(|device| (device.sectors, device.read_only, device.flush))
}

fn set_descriptor(index: usize, address: u64, length: u32, flags: u16, next: u16) {
    // SAFETY: QUEUE is a static; `index` is bounds-checked and the DEVICE lock serializes
    // access.
    let pointer = unsafe { core::ptr::addr_of_mut!((*QUEUE.0.get()).descriptors[index]) };
    // SAFETY: QUEUE is a static accessed under the DEVICE lock; the device shares it via DMA,
    // hence volatile.
    unsafe {
        core::ptr::write_volatile(
            pointer,
            Descriptor {
                address,
                length,
                flags,
                next,
            },
        );
    }
}

fn valid_guardian_table(sector: &[u8; SECTOR_SIZE], magic: &[u8; 8]) -> bool {
    &sector[..8] == magic
        && sector[8..12] == 1u32.to_le_bytes()
        && u32::from_le_bytes(sector[12..16].try_into().unwrap()) <= 7
}

fn protected_byte_range(device: &Device, offset: u64, length: usize) -> bool {
    if !device.guardian_protected || length == 0 {
        return false;
    }
    // MBR, Guardian image and Guardian zone: everything below the system area.
    offset / (SECTOR_SIZE as u64) < GUARDIAN_SYSTEM_LBA
}

fn request(
    device: &mut Device,
    kind: u32,
    sector: u64,
    data: Option<&mut [u8]>,
) -> Result<(), &'static str> {
    let length = data.as_ref().map_or(0usize, |bytes| bytes.len());
    if !length.is_multiple_of(SECTOR_SIZE) || length > 4096 {
        return Err("virtio-blk request length is not whole sectors");
    }
    if kind == VIRTIO_BLK_T_FLUSH {
        if length != 0 {
            return Err("virtio-blk flush has no data");
        }
    } else if sector.saturating_add((length / SECTOR_SIZE) as u64) > device.sectors {
        return Err("virtio-blk sector out of range");
    }
    if kind == VIRTIO_BLK_T_OUT && device.read_only {
        return Err("virtio-blk device is read-only");
    }
    if kind == VIRTIO_BLK_T_OUT && protected_byte_range(device, sector * SECTOR_SIZE as u64, length)
    {
        return Err("Guardian protected zone: disk write denied");
    }
    if kind == VIRTIO_BLK_T_FLUSH && !device.flush {
        return Err("virtio-blk flush is unsupported");
    }

    // SAFETY: REQUEST/STATUS/DATA are statics only touched while the DEVICE lock is held
    // (`device`), so there is no aliasing; the device writes STATUS/DATA via DMA, hence
    // volatile.
    let header = unsafe { &mut *REQUEST.0.get() };
    header.kind = kind;
    header.reserved = 0;
    header.sector = sector;
    // SAFETY: REQUEST/STATUS/DATA are statics only touched while the DEVICE lock is held
    // (`device`), so there is no aliasing; the device writes STATUS/DATA via DMA, hence
    // volatile.
    unsafe { core::ptr::write_volatile(STATUS.0.get(), 0xff) };

    let header_address = dma_address(header as *const RequestHeader as *const u8)
        .ok_or("virtio-blk request header not mapped")?;
    let status_address = dma_address(STATUS.0.get()).ok_or("virtio-blk status not mapped")?;
    set_descriptor(0, header_address, 16, DESC_NEXT, 1);
    if kind == VIRTIO_BLK_T_FLUSH {
        set_descriptor(1, status_address, 1, DESC_WRITE, 0);
    } else {
        // SAFETY: REQUEST/STATUS/DATA are statics only touched while the DEVICE lock is held
        // (`device`), so there is no aliasing; the device writes STATUS/DATA via DMA, hence
        // volatile.
        let buffer = unsafe { &mut *DATA.0.get() };
        if kind == VIRTIO_BLK_T_OUT {
            let input = data.as_ref().ok_or("virtio-blk write has no data")?;
            buffer[..input.len()].copy_from_slice(input);
        }
        let data_address =
            dma_address(buffer.as_ptr()).ok_or("virtio-blk data buffer not mapped")?;
        let data_flags = DESC_NEXT
            | if kind == VIRTIO_BLK_T_IN {
                DESC_WRITE
            } else {
                0
            };
        set_descriptor(1, data_address, length as u32, data_flags, 2);
        set_descriptor(2, status_address, 1, DESC_WRITE, 0);
    }
    compiler_fence(Ordering::Release);
    fence(Ordering::Release);

    let queue_index = device.next_available as usize % device.queue_size as usize;
    // SAFETY: QUEUE is a static accessed under the DEVICE lock; `queue_index < queue_size <=
    // QUEUE_SIZE` and the device only reads these fields, so volatile writes are correct.
    let available_ring =
        unsafe { core::ptr::addr_of_mut!((*QUEUE.0.get()).available_ring[queue_index]) };
    // SAFETY: QUEUE is a static accessed under the DEVICE lock; `queue_index < queue_size <=
    // QUEUE_SIZE` and the device only reads these fields, so volatile writes are correct.
    unsafe {
        core::ptr::write_volatile(available_ring, 0);
        compiler_fence(Ordering::Release);
        device.next_available = device.next_available.wrapping_add(1);
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!((*QUEUE.0.get()).available_index),
            device.next_available,
        );
        compiler_fence(Ordering::SeqCst);
        fence(Ordering::SeqCst);
    }
    device.transport.notify(0);

    let mut completed = false;
    for _ in 0..IO_TIMEOUT {
        // SAFETY: QUEUE is a static accessed under the DEVICE lock; used_index/used_ring are
        // written by the device via DMA, hence volatile reads; `used_slot < queue_size`.
        let used_index =
            unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*QUEUE.0.get()).used_index)) };
        if used_index != device.next_used {
            let used_slot = device.next_used as usize % device.queue_size as usize;
            // SAFETY: QUEUE is a static accessed under the DEVICE lock; used_index/used_ring
            // are written by the device via DMA, hence volatile reads; `used_slot <
            // queue_size`.
            let used = unsafe {
                core::ptr::read_volatile(core::ptr::addr_of!((*QUEUE.0.get()).used_ring[used_slot]))
            };
            if used.id != 0 {
                return Err("virtio-blk returned an invalid descriptor id");
            }
            fence(Ordering::Acquire);
            device.next_used = device.next_used.wrapping_add(1);
            completed = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !completed {
        return Err("virtio-blk request timed out");
    }
    // SAFETY: REQUEST/STATUS/DATA are statics only touched while the DEVICE lock is held
    // (`device`), so there is no aliasing; the device writes STATUS/DATA via DMA, hence
    // volatile.
    let status = unsafe { core::ptr::read_volatile(STATUS.0.get()) };
    match status {
        VIRTIO_BLK_S_OK => {
            if kind == VIRTIO_BLK_T_IN {
                // SAFETY: REQUEST/STATUS/DATA are statics only touched while the DEVICE lock is
                // held (`device`), so there is no aliasing; the device writes STATUS/DATA via
                // DMA, hence volatile.
                let buffer = unsafe { &*DATA.0.get() };
                let destination = data.ok_or("virtio-blk read has no destination")?;
                destination.copy_from_slice(&buffer[..destination.len()]);
            }
            // Reading ISR acknowledges a pending legacy interrupt even though
            // this first driver uses polling rather than IRQ delivery.
            let _ = device.transport.isr_status();
            Ok(())
        }
        VIRTIO_BLK_S_IOERR => Err("virtio-blk I/O error"),
        VIRTIO_BLK_S_UNSUPP => Err("virtio-blk request unsupported"),
        _ => Err("virtio-blk returned an invalid status"),
    }
}

pub fn read_sector(sector: u64, output: &mut [u8; SECTOR_SIZE]) -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let device = guard.as_mut().ok_or("virtio-blk device not initialized")?;
    request(device, VIRTIO_BLK_T_IN, sector, Some(&mut output[..]))
}

pub fn write_sector(sector: u64, input: &[u8; SECTOR_SIZE]) -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let device = guard.as_mut().ok_or("virtio-blk device not initialized")?;
    let mut copy = *input;
    request(device, VIRTIO_BLK_T_OUT, sector, Some(&mut copy[..]))
}

pub fn flush() -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let device = guard.as_mut().ok_or("virtio-blk device not initialized")?;
    request(device, VIRTIO_BLK_T_FLUSH, 0, None)
}

/// Test-only explicit command: use only with a disposable QEMU data disk.
/// First boot writes a marker to the last sector; the next boot verifies it.
pub fn persistence_test() -> Result<bool, &'static str> {
    const MARKER: &[u8; 23] = b"IRON-VIRTIO-PERSIST-v1!";
    let (sectors, read_only, _) = info().ok_or("no virtio-blk data disk")?;
    if read_only || sectors < 16 {
        return Err("virtio-blk test disk is too small or read-only");
    }
    let sector = sectors - 1;
    let mut data = [0u8; SECTOR_SIZE];
    read_sector(sector, &mut data)?;
    if data[..MARKER.len()] == MARKER[..] {
        Ok(true)
    } else {
        data.fill(0);
        data[..MARKER.len()].copy_from_slice(MARKER);
        write_sector(sector, &data)?;
        flush()?;
        Ok(false)
    }
}

/// Reads an arbitrary byte range, handling unaligned ends without exposing DMA
/// buffers to callers. The operation is serialized with all other device I/O.
pub fn read_bytes(offset: u64, output: &mut [u8]) -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let device = guard.as_mut().ok_or("virtio-blk device not initialized")?;
    let capacity = device
        .sectors
        .checked_mul(SECTOR_SIZE as u64)
        .ok_or("virtio-blk capacity overflow")?;
    let end = offset
        .checked_add(output.len() as u64)
        .ok_or("virtio-blk read range overflow")?;
    if end > capacity {
        return Err("virtio-blk read out of range");
    }
    let mut copied = 0usize;
    let mut sector_data = [0u8; SECTOR_SIZE];
    while copied < output.len() {
        let position = offset + copied as u64;
        let sector = position / SECTOR_SIZE as u64;
        let within = (position % SECTOR_SIZE as u64) as usize;
        // An aligned run goes out as one request of up to eight sectors.
        if within == 0 {
            let chunk = ((output.len() - copied) / SECTOR_SIZE * SECTOR_SIZE).min(4096);
            if chunk >= SECTOR_SIZE {
                request(
                    device,
                    VIRTIO_BLK_T_IN,
                    sector,
                    Some(&mut output[copied..copied + chunk]),
                )?;
                copied += chunk;
                continue;
            }
        }
        let count = (SECTOR_SIZE - within).min(output.len() - copied);
        request(device, VIRTIO_BLK_T_IN, sector, Some(&mut sector_data[..]))?;
        output[copied..copied + count].copy_from_slice(&sector_data[within..within + count]);
        copied += count;
    }
    Ok(())
}

/// Writes an arbitrary byte range using sector read-modify-write for partial
/// sectors. The caller chooses when to issue `flush()` for durability.
pub fn write_bytes(offset: u64, input: &[u8]) -> Result<(), &'static str> {
    let mut guard = DEVICE.lock();
    let device = guard.as_mut().ok_or("virtio-blk device not initialized")?;
    if device.read_only {
        return Err("virtio-blk device is read-only");
    }
    let capacity = device
        .sectors
        .checked_mul(SECTOR_SIZE as u64)
        .ok_or("virtio-blk capacity overflow")?;
    let end = offset
        .checked_add(input.len() as u64)
        .ok_or("virtio-blk write range overflow")?;
    if end > capacity {
        return Err("virtio-blk write out of range");
    }
    if protected_byte_range(device, offset, input.len()) {
        return Err("Guardian protected zone: disk write range denied");
    }
    let mut written = 0usize;
    let mut sector_data = [0u8; SECTOR_SIZE];
    let mut chunk_buffer = [0u8; 4096];
    while written < input.len() {
        let position = offset + written as u64;
        let sector = position / SECTOR_SIZE as u64;
        let within = (position % SECTOR_SIZE as u64) as usize;
        if within == 0 {
            let chunk = ((input.len() - written) / SECTOR_SIZE * SECTOR_SIZE).min(4096);
            if chunk >= SECTOR_SIZE {
                chunk_buffer[..chunk].copy_from_slice(&input[written..written + chunk]);
                request(
                    device,
                    VIRTIO_BLK_T_OUT,
                    sector,
                    Some(&mut chunk_buffer[..chunk]),
                )?;
                written += chunk;
                continue;
            }
        }
        let count = (SECTOR_SIZE - within).min(input.len() - written);
        request(device, VIRTIO_BLK_T_IN, sector, Some(&mut sector_data[..]))?;
        sector_data[within..within + count].copy_from_slice(&input[written..written + count]);
        let mut write_buffer = sector_data;
        request(
            device,
            VIRTIO_BLK_T_OUT,
            sector,
            Some(&mut write_buffer[..]),
        )?;
        written += count;
    }
    Ok(())
}
