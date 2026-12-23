//! Intel gigabit Ethernet (8254x "e1000" and 82583V "e1000e"), legacy
//! descriptors, polled. The device's ring contents are treated as untrusted.

extern crate alloc;

use crate::net::Nic;
use crate::virtio::DmaHal;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{Ordering, fence};

/// Copper device ids of vendor 0x8086 found in Intel's documents: the PCI/PCI-X
/// GbE controllers software developer's manual (82540 to 82547) and the 82583V
/// datasheet (0x150C).
pub const DEVICE_IDS: [u16; 17] = [
    0x100e, 0x100f, 0x1010, 0x1013, 0x1015, 0x1016, 0x1017, 0x1018, 0x1019, 0x101a, 0x101d, 0x1026,
    0x1076, 0x1077, 0x1078, 0x1079, 0x150c,
];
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
const MTA: usize = 0x5200;
const RAL: usize = 0x5400;
const RAH: usize = 0x5404;

const SLOTS: usize = 64;
const BUF: usize = 2048;
const RESET_MS: u64 = 100;
/// Descriptor done, end of packet.
const DD: u8 = 1;
const EOP: u8 = 2;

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
    pub unsafe fn new(base: usize, hal: DmaHal, now_ms: fn() -> u64) -> Result<Self, &'static str> {
        write(base, IMC, !0);
        write(base, RCTL, 0);
        write(base, TCTL, 0);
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
        let control = read(base, CTRL) & !((1 << 3) | (1 << 30) | (1 << 31));
        write(base, CTRL, control | (1 << 5) | (1 << 6));

        // The reset reloads receive address 0 from the EEPROM.
        let (low, high) = (read(base, RAL), read(base, RAH));
        let [a, b, c, d] = low.to_le_bytes();
        let [e, f, _, _] = high.to_le_bytes();
        let mac = [a, b, c, d, e, f];
        if mac[0] & 1 != 0 || mac == [0; 6] {
            return Err("no valid MAC address");
        }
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
        write(base, TIPG, 0x0060_200a);
        // Enable, pad short packets, collision threshold and distance.
        write(base, TCTL, (1 << 1) | (1 << 3) | (0x10 << 4) | (0x40 << 12));
        // Enable, accept broadcast, 2 KiB buffers, strip the CRC.
        write(base, RCTL, (1 << 1) | (1 << 15) | (1 << 26));
        Ok(Self { base, mac, rx, tx })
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
        // SAFETY: the status of our descriptor.
        let status = unsafe { read_volatile(words.add(1)) } >> 32;
        if status as u8 & DD == 0 || frame.len() > BUF || !self.link_up() {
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
        self.tx.next = (index + 1) % SLOTS;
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
            let (status, errors) = ((info >> 32) as u8, (info >> 40) as u8);
            if status & DD == 0 {
                break;
            }
            fence(Ordering::Acquire);
            let length = usize::from(info as u16);
            if status & EOP != 0 && errors == 0 && (14..=BUF).contains(&length) {
                // SAFETY: `length` fits the buffer the device just filled.
                let data = unsafe { core::slice::from_raw_parts(self.rx.buffers[index].1, length) };
                out.push(data.to_vec());
            }
            // SAFETY: handing the slot back.
            unsafe { write_volatile(words.add(1), 0) };
            fence(Ordering::SeqCst);
            write(self.base, RX_RING + 0x18, index as u32);
            self.rx.next = (index + 1) % SLOTS;
        }
    }
}
