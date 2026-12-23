//! Intel gigabit Ethernet (8254x "e1000", 82574L and 82583V "e1000e"), legacy
//! descriptors, polled. The device's ring contents are treated as untrusted.

extern crate alloc;

use crate::net::Nic;
use crate::virtio::DmaHal;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{Ordering, fence};

/// Copper device ids of vendor 0x8086 found in Intel's documents: the PCI/PCI-X
/// GbE controllers software developer's manual (82540 to 82547), the 82583V
/// datasheet (0x150C) and the 82574 datasheet revision 3.4 (0x10D3).
pub const DEVICE_IDS: [u16; 18] = [
    I82574, 0x100e, 0x100f, 0x1010, 0x1013, 0x1015, 0x1016, 0x1017, 0x1018, 0x1019, 0x101a, 0x101d,
    0x1026, 0x1076, 0x1077, 0x1078, 0x1079, 0x150c,
];
/// The one part with the extra initialization of its datasheet (4.6).
const I82574: u16 = 0x10d3;
/// Bytes of registers the driver touches.
pub const WINDOW: u64 = 0x6000;

const CTRL: usize = 0x0;
const STATUS: usize = 0x8;
const ICR: usize = 0xc0;
const IMC: usize = 0xd8;
const RCTL: usize = 0x100;
const TCTL: usize = 0x400;
const TIPG: usize = 0x410;
const RX_RING: usize = 0x2800;
const TX_RING: usize = 0x3800;
const TXDCTL: usize = 0x3828;
const GCR: usize = 0x5b00;
const MTA: usize = 0x5200;
const RAL: usize = 0x5400;
const RAH: usize = 0x5404;

const SLOTS: usize = 64;
const BUF: usize = 2048;
const RESET_MS: u64 = 100;
/// Frames the driver moves: an Ethernet header at least, one buffer at most.
const FRAME: core::ops::RangeInclusive<usize> = 14..=BUF;
/// Descriptor done, end of packet.
const DD: u8 = 1;
const EOP: u8 = 2;

fn after(index: usize) -> usize {
    (index + 1) % SLOTS
}

/// Length of a received frame from the second descriptor word; `None` drops it.
/// `partial` remembers that the frame started in an earlier descriptor.
fn rx_length(info: u64, partial: &mut bool) -> Option<usize> {
    let (status, errors) = ((info >> 32) as u8, (info >> 40) as u8);
    let whole = !*partial && status & EOP != 0;
    *partial = status & EOP == 0;
    let length = usize::from(info as u16);
    (whole && errors == 0 && FRAME.contains(&length)).then_some(length)
}

/// A slot may be filled only if the one after it is done too: a full ring would
/// leave tail equal to head, which the card reads as empty.
fn tx_room(here: u64, next: u64) -> bool {
    (here >> 32) as u8 & (next >> 32) as u8 & DD != 0
}

/// The station address in receive address 0; group and zero addresses are bad.
fn station_mac(low: u32, high: u32) -> Option<[u8; 6]> {
    let [a, b, c, d] = low.to_le_bytes();
    let [e, f, _, _] = high.to_le_bytes();
    let mac = [a, b, c, d, e, f];
    (mac[0] & 1 == 0 && mac != [0; 6]).then_some(mac)
}

struct Ring {
    descriptors: *mut u64,
    buffers: Vec<(u64, *mut u8)>,
    next: usize,
}

impl Ring {
    fn new(hal: DmaHal) -> Option<(Self, u64)> {
        let physical = (hal.allocate_frame)()?;
        let descriptors = (hal.phys_to_virt)(physical);
        // SAFETY: a fresh 4 KiB frame.
        unsafe { write_bytes(descriptors, 0, 4096) };
        let mut buffers = Vec::with_capacity(SLOTS);
        while buffers.len() < SLOTS {
            let frame = (hal.allocate_frame)()?;
            let virt = (hal.phys_to_virt)(frame);
            buffers.push((frame, virt));
            // SAFETY: second half of the same frame.
            buffers.push((frame + BUF as u64, unsafe { virt.add(BUF) }));
        }
        let ring = Self {
            descriptors: descriptors.cast(),
            buffers,
            next: 0,
        };
        Some((ring, physical))
    }

    /// The two words of descriptor `index`.
    fn words(&self, index: usize) -> *mut u64 {
        // SAFETY: `index` < SLOTS, inside the ring frame.
        unsafe { self.descriptors.add(index * 2) }
    }
}

pub struct E1000 {
    base: usize,
    mac: [u8; 6],
    rx: Ring,
    tx: Ring,
    rx_partial: bool,
}

// SAFETY: owned by the network stack and only used under its lock.
unsafe impl Send for E1000 {}

fn read(base: usize, register: usize) -> u32 {
    // SAFETY: inside the mapped register window.
    unsafe { read_volatile((base + register) as *const u32) }
}

fn write(base: usize, register: usize, value: u32) {
    // SAFETY: inside the mapped register window.
    unsafe { write_volatile((base + register) as *mut u32, value) }
}

impl E1000 {
    /// `base` maps the first [`WINDOW`] bytes of BAR 0; bus mastering is on.
    ///
    /// # Safety
    /// `base` must be that mapping, of a controller nothing else drives.
    pub unsafe fn new(
        base: usize,
        device: u16,
        hal: DmaHal,
        now_ms: fn() -> u64,
    ) -> Result<Self, &'static str> {
        let is_82574 = device == I82574;
        write(base, IMC, !0);
        write(base, RCTL, 0);
        write(base, TCTL, 0);
        if is_82574 {
            // GIO Master Disable, so the reset cuts no PCIe request in half.
            write(base, CTRL, read(base, CTRL) | (1 << 2));
            let start = now_ms();
            while read(base, STATUS) & (1 << 19) != 0 && now_ms() <= start + RESET_MS {
                core::hint::spin_loop();
            }
        }
        write(base, CTRL, read(base, CTRL) | (1 << 26));
        // The registers must not be read for a while after the reset.
        let start = now_ms();
        while now_ms() < start + 10 {
            core::hint::spin_loop();
        }
        while read(base, CTRL) & (1 << 26) != 0 {
            if now_ms() > start + RESET_MS {
                return Err("reset times out");
            }
        }
        write(base, IMC, !0);
        read(base, ICR);
        // Set link up with speed detection; no VLAN, link or PHY reset.
        let control = read(base, CTRL) & !((1 << 2) | (1 << 3) | (1 << 30) | (1 << 31));
        // Set Link Up; the 82574 resolves the speed from its PHY with ASDE clear.
        let link = if is_82574 {
            (control & !(1 << 5)) | (1 << 6)
        } else {
            control | (1 << 5) | (1 << 6)
        };
        write(base, CTRL, link);

        // The reset reloads receive address 0 from the EEPROM.
        let (low, high) = (read(base, RAL), read(base, RAH));
        let mac = station_mac(low, high).ok_or("no valid MAC address")?;
        write(base, RAH, (high & 0xffff) | (1 << 31));
        for index in 0..128 {
            write(base, MTA + index * 4, 0);
        }

        let (rx, rx_physical) = Ring::new(hal).ok_or("out of memory")?;
        let (tx, tx_physical) = Ring::new(hal).ok_or("out of memory")?;
        for index in 0..SLOTS {
            // SAFETY: both rings are ours until enabled below.
            unsafe {
                write_volatile(rx.words(index), rx.buffers[index].0);
                // Every transmit slot starts out done.
                write_volatile(tx.words(index).add(1), u64::from(DD) << 32);
            }
        }
        fence(Ordering::SeqCst);
        for (registers, physical, tail) in [
            (RX_RING, rx_physical, SLOTS as u32 - 1),
            (TX_RING, tx_physical, 0),
        ] {
            write(base, registers, physical as u32);
            write(base, registers + 4, (physical >> 32) as u32);
            write(base, registers + 8, (SLOTS * 16) as u32);
            write(base, registers + 0x10, 0);
            write(base, registers + 0x18, tail);
        }
        // Inter packet gap, and collision threshold and distance.
        let (gap, threshold, distance) = if is_82574 {
            write(base, GCR, read(base, GCR) | (1 << 22));
            // Write back each descriptor (GRAN, WTHRESH = 1).
            write(base, TXDCTL, (1 << 24) | (1 << 16));
            (8 | (2 << 10) | (10 << 20), 0x0f, 0x3f)
        } else {
            (0x0060_200a, 0x10, 0x40)
        };
        write(base, TIPG, gap);
        // Enable and pad short packets.
        write(
            base,
            TCTL,
            (1 << 1) | (1 << 3) | (threshold << 4) | (distance << 12),
        );
        // Enable, accept broadcast, 2 KiB buffers, strip the CRC.
        write(base, RCTL, (1 << 1) | (1 << 15) | (1 << 26));
        Ok(Self {
            base,
            mac,
            rx,
            tx,
            rx_partial: false,
        })
    }

    pub fn mac(&self) -> [u8; 6] {
        self.mac
    }

    pub fn link_up(&self) -> bool {
        read(self.base, STATUS) & 2 != 0
    }
}

impl Nic for E1000 {
    fn send(&mut self, frame: &[u8]) -> bool {
        let index = self.tx.next;
        let words = self.tx.words(index);
        // SAFETY: the status words of our descriptors.
        let (here, next) = unsafe {
            (
                read_volatile(words.add(1)),
                read_volatile(self.tx.words(after(index)).add(1)),
            )
        };
        if !tx_room(here, next) || !FRAME.contains(&frame.len()) || !self.link_up() {
            return false;
        }
        let (physical, virt) = self.tx.buffers[index];
        // SAFETY: a done slot's buffer is not owned by the device; length checked.
        unsafe {
            core::ptr::copy_nonoverlapping(frame.as_ptr(), virt, frame.len());
            write_volatile(words, physical);
            // Command: end of packet, insert FCS, report status.
            write_volatile(words.add(1), frame.len() as u64 | (0x0b << 24));
        }
        fence(Ordering::SeqCst);
        self.tx.next = after(index);
        write(self.base, TX_RING + 0x18, self.tx.next as u32);
        true
    }

    fn receive(&mut self, out: &mut Vec<Vec<u8>>) {
        // At most one ring per call, however fast frames keep coming.
        for _ in 0..SLOTS {
            let index = self.rx.next;
            let words = self.rx.words(index);
            // SAFETY: our descriptor.
            let info = unsafe { read_volatile(words.add(1)) };
            if (info >> 32) as u8 & DD == 0 {
                break;
            }
            fence(Ordering::Acquire);
            if let Some(length) = rx_length(info, &mut self.rx_partial) {
                // SAFETY: `length` fits the buffer the device just filled.
                let data = unsafe { core::slice::from_raw_parts(self.rx.buffers[index].1, length) };
                out.push(data.to_vec());
            }
            // SAFETY: handing the slot back.
            unsafe {
                write_volatile(words, self.rx.buffers[index].0);
                write_volatile(words.add(1), 0);
            }
            fence(Ordering::SeqCst);
            write(self.base, RX_RING + 0x18, index as u32);
            self.rx.next = after(index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(length: u64, status: u8, errors: u8) -> u64 {
        length | (u64::from(status) << 32) | (u64::from(errors) << 40)
    }

    #[test]
    fn receive_descriptors_are_validated() {
        let mut partial = false;
        let mut check =
            |length, status, errors| rx_length(descriptor(length, status, errors), &mut partial);
        assert_eq!(check(60, DD | EOP, 0), Some(60));
        assert_eq!(check(13, DD | EOP, 0), None);
        assert_eq!(check(2049, DD | EOP, 0), None);
        assert_eq!(check(60, DD | EOP, 1), None);
        // Both halves of a split frame are dropped, then reception resumes.
        assert_eq!(check(2048, DD, 0), None);
        assert_eq!(check(60, DD | EOP, 0), None);
        assert_eq!(check(60, DD | EOP, 0), Some(60));
    }

    #[test]
    fn transmit_ring_keeps_one_slot_free_and_wraps() {
        let done = descriptor(0, DD, 0);
        assert!(tx_room(done, done));
        assert!(!tx_room(done, 0));
        assert!(!tx_room(0, done));
        assert_eq!((after(0), after(SLOTS - 1)), (1, 0));
    }

    #[test]
    fn station_address_must_be_unicast() {
        assert_eq!(
            station_mac(0x1200_5452, 0x8000_5634),
            Some([0x52, 0x54, 0, 0x12, 0x34, 0x56])
        );
        assert_eq!(station_mac(0, 0), None);
        assert_eq!(station_mac(!0, !0), None);
    }
}
