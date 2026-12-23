//! xHCI host controller with HID boot keyboards and mice, on the root ports or
//! behind one USB 2 hub, polled from one kernel thread. Section numbers refer to the xHCI
//! specification. Every wait is bounded.

use crate::{interrupts, mm, pci, serial};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering, fence};
use iron_core::usb::{BootKeyboard, EventRing, HidEndpoint, HidKind, Ring};

const TRBS: usize = 256;
const PAGE: usize = 4096;
const TIMEOUT_MS: u64 = 1000;
// No MSI helper on this platform: poll, slower after a second without input.
const POLL_MS: u64 = 8;
const IDLE_POLL_MS: u64 = 32;

// TRB types (6.4.6).
const NORMAL: u32 = 1;
const SETUP: u32 = 2;
const DATA: u32 = 3;
const STATUS: u32 = 4;
const LINK: u32 = 6;
const ENABLE_SLOT: u32 = 9;
const DISABLE_SLOT: u32 = 10;
const ADDRESS_DEVICE: u32 = 11;
const CONFIGURE_ENDPOINT: u32 = 12;
const EVALUATE_CONTEXT: u32 = 13;
const RESET_ENDPOINT: u32 = 14;
const STOP_ENDPOINT: u32 = 15;
const SET_DEQUEUE: u32 = 16;
const TRANSFER_EVENT: u32 = 32;
const COMMAND_EVENT: u32 = 33;

// PORTSC bits (5.4.8).
const CONNECTED: u32 = 1;
const PORT_RESET: u32 = 1 << 4;
const PORT_POWER: u32 = 1 << 9;
const CONNECT_CHANGE: u32 = 1 << 17;
const RESET_CHANGE: u32 = 1 << 21;
/// Bits that can be written back without clearing or disabling anything.
const PORT_KEEP: u32 = 0x0e00_c3e0;

/// Set for a controller that only does 32-bit DMA.
static LOW_ONLY: AtomicBool = AtomicBool::new(false);
/// Halting errors in a row before an endpoint is given up.
const RETRIES: u8 = 3;

/// Every DMA address comes from here.
fn frame() -> Option<u64> {
    let physical = mm::allocate_frame()?;
    if LOW_ONLY.load(Ordering::Relaxed) && physical >> 32 != 0 {
        mm::free_frame(physical);
        return None;
    }
    // SAFETY: a fresh frame reached through the direct map.
    unsafe { write_bytes(mm::phys_to_virt(physical), 0, PAGE) };
    Some(physical)
}

fn wait(mut done: impl FnMut() -> bool) -> bool {
    let end = interrupts::uptime_ms() + TIMEOUT_MS;
    while !done() {
        if interrupts::uptime_ms() > end {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

fn delay(ms: u64) {
    iron_core::sched::sleep_ms(ms);
}

struct TransferRing {
    physical: u64,
    state: Ring,
}

impl TransferRing {
    fn new() -> Option<Self> {
        Some(Self {
            physical: frame()?,
            state: Ring::new(TRBS),
        })
    }

    /// Set TR Dequeue Pointer value for the next TRB to be pushed.
    fn dequeue(&self) -> u64 {
        let (index, cycle) = self.state.position();
        (self.physical + index as u64 * 16) | u64::from(cycle)
    }

    /// Writes one TRB; the cycle bit goes last and hands it to the controller.
    fn push(&mut self, parameter: u64, status: u32, control: u32) -> u64 {
        let push = self.state.push();
        let cycle = u32::from(push.cycle);
        let at =
            |index: usize| (mm::phys_to_virt(self.physical) as *mut u32).wrapping_add(index * 4);
        // SAFETY: indexes stay inside the ring page.
        unsafe {
            let trb = at(push.index);
            write_volatile(trb, parameter as u32);
            write_volatile(trb.add(1), (parameter >> 32) as u32);
            write_volatile(trb.add(2), status);
            fence(Ordering::Release);
            write_volatile(trb.add(3), control | cycle);
            if let Some(index) = push.link {
                let link = at(index);
                write_volatile(link, self.physical as u32);
                write_volatile(link.add(1), (self.physical >> 32) as u32);
                write_volatile(link.add(2), 0);
                fence(Ordering::Release);
                // Toggle Cycle.
                write_volatile(link.add(3), (LINK << 10) | 2 | cycle);
            }
        }
        self.physical + push.index as u64 * 16
    }
}

struct Pipe {
    endpoint: HidEndpoint,
    ring: TransferRing,
    buffer: u64,
    errors: u8,
}

/// Where a device is plugged in.
#[derive(Clone, Copy)]
struct Location {
    /// Root hub port, also that of the hub in between.
    port: u8,
    /// Hub slot and hub port.
    parent: Option<(u8, u8)>,
    /// Slot context transaction translator fields, for slow devices on a hub.
    tt: u32,
}

struct Device {
    slot: u8,
    location: Location,
    speed: u32,
    /// Downstream ports, for a hub.
    hub_ports: u8,
    context: u64,
    input: u64,
    /// Control transfer data.
    data: u64,
    control: TransferRing,
    pipes: Vec<Pipe>,
    keyboard: BootKeyboard,
    leds_sent: u8,
}

impl Device {
    /// Only once the controller no longer references the slot.
    fn free(self) {
        for pipe in &self.pipes {
            mm::free_frame(pipe.ring.physical);
            mm::free_frame(pipe.buffer);
        }
        for physical in [self.context, self.input, self.data, self.control.physical] {
            mm::free_frame(physical);
        }
    }
}

#[derive(Clone, Copy)]
struct Event {
    parameter: u64,
    status: u32,
    control: u32,
}

impl Event {
    fn kind(self) -> u32 {
        (self.control >> 10) & 0x3f
    }
    fn code(self) -> u32 {
        self.status >> 24
    }
    fn slot(self) -> u8 {
        (self.control >> 24) as u8
    }
    fn endpoint(self) -> u32 {
        (self.control >> 16) & 0x1f
    }
}

struct Controller {
    operational: usize,
    runtime: usize,
    doorbells: usize,
    ports: u8,
    slots: u8,
    context_size: usize,
    dcbaa: u64,
    command: TransferRing,
    event_ring: u64,
    events: EventRing,
    /// Input reports that arrived while waiting for something else.
    deferred: Vec<Event>,
    devices: Vec<Device>,
    /// Disable Slot failed: the controller may still own their memory.
    retired: Vec<Device>,
    hub_due: u64,
    /// Stops all use after a command the controller never answered.
    dead: bool,
}

fn read32(address: usize) -> u32 {
    // SAFETY: inside the mapped BAR.
    unsafe { read_volatile(address as *const u32) }
}

fn write32(address: usize, value: u32) {
    // SAFETY: inside the mapped BAR.
    unsafe { write_volatile(address as *mut u32, value) }
}

fn write64(address: usize, value: u64) {
    write32(address, value as u32);
    write32(address + 4, (value >> 32) as u32);
}

fn find() -> Option<(u8, u8, u8)> {
    for bus in 0..=255u8 {
        for slot in 0..32u8 {
            if pci::read(bus, slot, 0, 0) as u16 == 0xffff {
                continue;
            }
            let multi = pci::read(bus, slot, 0, 0x0c) & (1 << 23) != 0;
            for function in 0..if multi { 8 } else { 1 } {
                // Serial bus, USB, xHCI programming interface.
                if pci::read(bus, slot, function, 0x08) >> 8 == 0x0c_0330 {
                    return Some((bus, slot, function));
                }
            }
        }
    }
    None
}

/// USB Legacy Support (7.1): take the controller from the firmware's SMM.
fn take_ownership(base: usize, size: usize, mut offset: usize) {
    for _ in 0..64 {
        if offset == 0 || offset + 8 > size {
            return;
        }
        let header = read32(base + offset);
        if header & 0xff == 1 {
            write32(base + offset, header | (1 << 24));
            if !wait(|| read32(base + offset) & (1 << 16) == 0) {
                serial::write_str("[INFO] xHCI: firmware kept the controller; taking it\n");
                write32(base + offset, (header & !(1 << 16)) | (1 << 24));
            }
            // Disable every SMI source and acknowledge the pending ones.
            let control = read32(base + offset + 4);
            write32(base + offset + 4, (control & !0xe011) | 0xe000_0000);
        }
        let next = ((header >> 8) & 0xff) as usize * 4;
        if next == 0 {
            return;
        }
        offset += next;
    }
}

impl Controller {
    fn new(bus: u8, slot: u8, function: u8) -> Result<Self, &'static str> {
        pci::enable(bus, slot, function);
        let (physical, size) = pci::memory_bar(bus, slot, function, 0).ok_or("no memory BAR")?;
        let size = size.min(1 << 20) as usize;
        if size < 0x1000 {
            return Err("register window too small");
        }
        let base = mm::map_device(physical, size as u64).ok_or("cannot map registers")? as usize;
        let capability = read32(base);
        let (hcs1, hcs2) = (read32(base + 4), read32(base + 8));
        let hcc1 = read32(base + 0x10);
        let operational = base + (capability & 0xff) as usize;
        let doorbells = (read32(base + 0x14) & !3) as usize;
        let runtime = (read32(base + 0x18) & !0x1f) as usize;
        let ports = (hcs1 >> 24) as u8;
        let slots = hcs1 as u8;
        if ports == 0
            || slots == 0
            || (capability & 0xff) as usize + 0x400 + usize::from(ports) * 16 > size
            || doorbells + 1024 > size
            || runtime + 0x40 > size
        {
            return Err("capability registers are inconsistent");
        }
        take_ownership(base, size, ((hcc1 >> 16) as usize) * 4);

        let status = operational + 4;
        write32(operational, read32(operational) & !1);
        if !wait(|| read32(status) & 1 != 0) {
            return Err("controller does not halt");
        }
        write32(operational, 2);
        // Some controllers hang if their registers are read right away.
        delay(1);
        if !wait(|| read32(operational) & 2 == 0 && read32(status) & (1 << 11) == 0) {
            return Err("controller reset times out");
        }
        if read32(operational + 8) & 1 == 0 {
            return Err("4 KiB pages are not supported");
        }

        LOW_ONLY.store(hcc1 & 1 == 0, Ordering::Relaxed);
        let dcbaa = frame().ok_or("out of memory")?;
        let scratchpads = ((hcs2 >> 27) & 0x1f) | (((hcs2 >> 21) & 0x1f) << 5);
        if scratchpads as usize > PAGE / 8 {
            return Err("too many scratchpad buffers");
        }
        if scratchpads > 0 {
            let array = frame().ok_or("out of memory")?;
            for index in 0..scratchpads as usize {
                let buffer = frame().ok_or("out of memory")?;
                // SAFETY: inside the array page.
                unsafe { write_volatile((mm::phys_to_virt(array) as *mut u64).add(index), buffer) };
            }
            // SAFETY: entry 0 of the context array.
            unsafe { write_volatile(mm::phys_to_virt(dcbaa) as *mut u64, array) };
        }
        let command = TransferRing::new().ok_or("out of memory")?;
        let event_ring = frame().ok_or("out of memory")?;
        let segments = frame().ok_or("out of memory")?;
        // SAFETY: the one-entry event ring segment table.
        unsafe {
            let entry = mm::phys_to_virt(segments) as *mut u64;
            write_volatile(entry, event_ring);
            write_volatile(entry.add(1), TRBS as u64);
        }
        write32(operational + 0x38, u32::from(slots));
        write64(operational + 0x30, dcbaa);
        write64(operational + 0x18, command.physical | 1);
        let interrupter = base + runtime + 0x20;
        write32(interrupter + 8, 1);
        write64(interrupter + 0x18, event_ring);
        write64(interrupter + 0x10, segments);
        fence(Ordering::SeqCst);
        write32(operational, 1);
        if !wait(|| read32(status) & 1 == 0) {
            return Err("controller does not start");
        }
        Ok(Self {
            operational,
            runtime: base + runtime,
            doorbells: base + doorbells,
            ports,
            slots,
            context_size: if hcc1 & 4 != 0 { 64 } else { 32 },
            dcbaa,
            command,
            event_ring,
            events: EventRing::new(TRBS),
            deferred: Vec::new(),
            devices: Vec::new(),
            retired: Vec::new(),
            hub_due: 0,
            dead: false,
        })
    }

    fn next_event(&mut self) -> Option<Event> {
        let trb =
            (mm::phys_to_virt(self.event_ring) as *const u32).wrapping_add(self.events.index * 4);
        // SAFETY: inside the event ring page.
        let event = unsafe {
            let control = read_volatile(trb.add(3));
            if (control & 1 != 0) != self.events.cycle {
                return None;
            }
            fence(Ordering::Acquire);
            Event {
                parameter: u64::from(read_volatile(trb))
                    | (u64::from(read_volatile(trb.add(1))) << 32),
                status: read_volatile(trb.add(2)),
                control,
            }
        };
        self.events.advance();
        // Event Handler Busy is write-1-to-clear.
        write64(
            self.runtime + 0x38,
            (self.event_ring + self.events.index as u64 * 16) | 8,
        );
        Some(event)
    }

    fn wait_event(&mut self, wanted: impl Fn(Event) -> bool) -> Option<Event> {
        let end = interrupts::uptime_ms() + TIMEOUT_MS;
        while interrupts::uptime_ms() <= end {
            match self.next_event() {
                Some(event) if wanted(event) => return Some(event),
                Some(event) if event.kind() == TRANSFER_EVENT && self.deferred.len() < 64 => {
                    self.deferred.push(event);
                }
                Some(_) => {}
                None => core::hint::spin_loop(),
            }
        }
        None
    }

    /// Runs one command; returns its completion event if it succeeded.
    fn command(&mut self, parameter: u64, control: u32) -> Option<Event> {
        let trb = self.command.push(parameter, 0, control);
        write32(self.doorbells, 0);
        let event = self.wait_event(|e| e.kind() == COMMAND_EVENT && e.parameter == trb);
        if event.is_none() {
            self.dead = true;
            write32(self.operational, 0);
            serial::write_str("[FAIL] xHCI: command timed out; USB stopped\n");
        }
        event.filter(|e| e.code() == 1)
    }

    fn ring(&self, slot: u8, endpoint: u32) {
        write32(self.doorbells + usize::from(slot) * 4, endpoint);
    }

    /// Puts a halted (or, with `stop`, a stuck) endpoint back to work at
    /// `dequeue`.
    fn restart(&mut self, slot: u8, dci: u32, dequeue: u64, stop: bool) -> bool {
        let select = (u32::from(slot) << 24) | (dci << 16);
        let kind = if stop { STOP_ENDPOINT } else { RESET_ENDPOINT };
        // Fails with a context state error if the endpoint did not halt.
        self.command(0, (kind << 10) | select);
        !self.dead
            && self
                .command(dequeue, (SET_DEQUEUE << 10) | select)
                .is_some()
    }

    /// A control transfer on endpoint 0; `data` bytes move through `device.data`.
    fn control(
        &mut self,
        device: &mut Device,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
    ) -> bool {
        for _ in 0..RETRIES {
            let code = self.transfer(device, request_type, request, value, index, length);
            if code == Some(1) {
                return true;
            }
            let dequeue = device.control.dequeue();
            if !self.restart(device.slot, 1, dequeue, code.is_none()) || code != Some(4) {
                break;
            }
        }
        // Only transaction errors are retried: a STALL is the device's answer.
        false
    }

    /// The completion code, `None` on a timeout.
    fn transfer(
        &mut self,
        device: &mut Device,
        request_type: u8,
        request: u8,
        value: u16,
        index: u16,
        length: u16,
    ) -> Option<u32> {
        let input = request_type & 0x80 != 0;
        if input {
            // A short answer must read as zeros, not as the previous one.
            // SAFETY: the data page; no transfer is pending on EP0.
            unsafe { write_bytes(mm::phys_to_virt(device.data), 0, PAGE) };
        }
        let setup = u64::from(request_type)
            | (u64::from(request) << 8)
            | (u64::from(value) << 16)
            | (u64::from(index) << 32)
            | (u64::from(length) << 48);
        let transfer_type = match (length, input) {
            (0, _) => 0,
            (_, true) => 3,
            (_, false) => 2,
        };
        // Immediate data in the setup stage.
        device
            .control
            .push(setup, 8, (SETUP << 10) | (1 << 6) | (transfer_type << 16));
        if length > 0 {
            let direction = u32::from(input) << 16;
            device
                .control
                .push(device.data, u32::from(length), (DATA << 10) | direction);
        }
        let direction = u32::from(length == 0 || !input) << 16;
        device
            .control
            .push(0, 0, (STATUS << 10) | (1 << 5) | direction);
        self.ring(device.slot, 1);
        let slot = device.slot;
        // A short data stage reports success or "short packet"; errors end it.
        self.wait_event(|e| e.kind() == TRANSFER_EVENT && e.slot() == slot && e.endpoint() == 1)
            .map(Event::code)
    }

    /// Context `index` of an input context: 0 is the control context.
    fn context(&self, input: u64, index: usize) -> *mut u32 {
        // At most 33 contexts of 64 bytes, inside one page.
        mm::phys_to_virt(input).wrapping_add(index * self.context_size) as *mut u32
    }

    /// PORTSC of a root port, numbered from 1.
    fn port(&self, port: u8) -> usize {
        self.operational + 0x400 + usize::from(port - 1) * 16
    }

    fn reset_port(&mut self, port: u8) -> Option<u32> {
        let register = self.port(port);
        let status = read32(register);
        write32(register, (status & PORT_KEEP) | PORT_RESET);
        if !wait(|| read32(register) & RESET_CHANGE != 0) {
            return None;
        }
        write32(register, (read32(register) & PORT_KEEP) | RESET_CHANGE);
        delay(10);
        let status = read32(register);
        (status & 3 == 3).then_some((status >> 10) & 0xf)
    }

    fn attach_root(&mut self, port: u8) {
        if let Some(speed) = self.reset_port(port) {
            let location = Location {
                port,
                parent: None,
                tt: 0,
            };
            self.attach(location, speed);
        }
    }

    fn attach(&mut self, location: Location, speed: u32) {
        // shortcut: a partial allocation is leaked; only when out of memory.
        let (context, input, data, control) = (frame(), frame(), frame(), TransferRing::new());
        let (Some(context), Some(input), Some(data), Some(control)) =
            (context, input, data, control)
        else {
            serial::write_str("[FAIL] xHCI: out of memory for a device\n");
            return;
        };
        let mut device = Device {
            slot: 0,
            location,
            speed,
            hub_ports: 0,
            context,
            input,
            data,
            control,
            pipes: Vec::new(),
            keyboard: BootKeyboard::default(),
            leds_sent: 0,
        };
        let slot = self.command(0, ENABLE_SLOT << 10).map_or(0, Event::slot);
        if slot == 0 || slot > self.slots {
            device.free();
            return;
        }
        device.slot = slot;
        self.reclaim(Some(slot));
        // SAFETY: the slot's entry in the context array.
        unsafe {
            write_volatile(
                (mm::phys_to_virt(self.dcbaa) as *mut u64).add(usize::from(slot)),
                context,
            );
        }
        let mut device = Box::new(device);
        if self.configure(&mut device, speed) {
            if device.hub_ports > 0 {
                serial::write_str("[OK] USB hub\n");
            }
            for pipe in &device.pipes {
                serial::write_str(match pipe.endpoint.kind {
                    HidKind::Keyboard => "[OK] USB HID keyboard\n",
                    HidKind::Mouse => "[OK] USB HID mouse\n",
                });
                if pipe.endpoint.kind == HidKind::Mouse {
                    iron_core::fb::set_mouse_present();
                }
            }
            self.devices.push(*device);
            for index in 0..self.devices.last().map_or(0, |d| d.pipes.len()) {
                self.queue_report(self.devices.len() - 1, index);
            }
        } else {
            self.release(*device);
        }
    }

    /// Address, identify and configure the device; false if it is not usable HID.
    fn configure(&mut self, device: &mut Device, speed: u32) -> bool {
        let max_packet: u32 = match speed {
            1 | 2 => 8,
            3 => 64,
            _ => 512,
        };
        // SAFETY (all context writes): inside the input context page.
        unsafe {
            write_volatile(self.context(device.input, 0).add(1), 3); // slot and EP0
            let slot = self.context(device.input, 1);
            let route = device.location.parent.map_or(0, |(_, port)| port.min(15));
            write_volatile(slot, u32::from(route) | (speed << 20) | (1 << 27));
            write_volatile(slot.add(1), u32::from(device.location.port) << 16);
            write_volatile(slot.add(2), device.location.tt);
            let endpoint = self.context(device.input, 2);
            write_volatile(endpoint.add(1), (3 << 1) | (4 << 3) | (max_packet << 16));
            write_volatile(endpoint.add(2), device.control.physical as u32 | 1);
            write_volatile(endpoint.add(3), (device.control.physical >> 32) as u32);
            write_volatile(endpoint.add(4), 8);
        }
        let select = u32::from(device.slot) << 24;
        if self
            .command(device.input, (ADDRESS_DEVICE << 10) | select)
            .is_none()
        {
            return false;
        }
        delay(2);
        let bytes = mm::phys_to_virt(device.data);
        if !self.control(device, 0x80, 6, 0x0100, 0, 8) {
            return false;
        }
        if speed == 1 {
            // SAFETY: the 8 bytes just received.
            let size = u32::from(unsafe { read_volatile(bytes.add(7)) });
            if !matches!(size, 8 | 16 | 32 | 64) {
                return false;
            }
            // SAFETY: input context.
            unsafe {
                write_volatile(self.context(device.input, 0).add(1), 2);
                write_volatile(
                    self.context(device.input, 2).add(1),
                    (3 << 1) | (4 << 3) | (size << 16),
                );
            }
            if self
                .command(device.input, (EVALUATE_CONTEXT << 10) | select)
                .is_none()
            {
                return false;
            }
        }
        // SAFETY: byte 4 of the 8 received is the device class.
        let hub = unsafe { read_volatile(bytes.add(4)) } == 9;
        if !self.control(device, 0x80, 6, 0x0200, 0, 9) {
            return false;
        }
        // SAFETY: the 9 bytes just received.
        let (total, configuration) = unsafe {
            (
                u16::from_le_bytes([read_volatile(bytes.add(2)), read_volatile(bytes.add(3))]),
                read_volatile(bytes.add(5)),
            )
        };
        if hub {
            return self.control(device, 0, 9, u16::from(configuration), 0, 0)
                && self.configure_hub(device);
        }
        let total = total.min(PAGE as u16);
        if total < 9 || !self.control(device, 0x80, 6, 0x0200, 0, total) {
            return false;
        }
        // SAFETY: at most one page, ours.
        let found = iron_core::usb::hid_endpoints(unsafe {
            core::slice::from_raw_parts(bytes, usize::from(total))
        });
        if found.iter().all(Option::is_none)
            || !self.control(device, 0, 9, u16::from(configuration), 0, 0)
        {
            return false;
        }
        let mut add = 1u32;
        let mut last = 1;
        for endpoint in found.into_iter().flatten() {
            let dci = usize::from(endpoint.number) * 2 + 1;
            if add & (1 << dci) != 0 {
                continue;
            }
            let (Some(ring), Some(buffer)) = (TransferRing::new(), frame()) else {
                return false;
            };
            // Interval as an exponent of 125 us (6.2.3.6).
            let interval = if speed >= 3 {
                u32::from(endpoint.interval.clamp(1, 16) - 1)
            } else {
                (u32::from(endpoint.interval) * 8).ilog2().clamp(3, 10)
            };
            let size = u32::from(endpoint.max_packet);
            // SAFETY: input context.
            unsafe {
                let context = self.context(device.input, dci + 1);
                write_volatile(context, interval << 16);
                write_volatile(context.add(1), (3 << 1) | (7 << 3) | (size << 16));
                write_volatile(context.add(2), ring.physical as u32 | 1);
                write_volatile(context.add(3), (ring.physical >> 32) as u32);
                write_volatile(context.add(4), size | (size << 16));
            }
            add |= 1 << dci;
            last = last.max(dci as u32);
            device.pipes.push(Pipe {
                endpoint,
                ring,
                buffer,
                errors: 0,
            });
        }
        // SAFETY: input context.
        unsafe {
            write_volatile(self.context(device.input, 0).add(1), add);
            let slot = self.context(device.input, 1);
            write_volatile(slot, (read_volatile(slot) & !(0x1f << 27)) | (last << 27));
        }
        if self
            .command(device.input, (CONFIGURE_ENDPOINT << 10) | select)
            .is_none()
        {
            return false;
        }
        // HID SET_PROTOCOL(boot).
        (0..device.pipes.len()).all(|i| {
            let interface = u16::from(device.pipes[i].endpoint.interface);
            self.control(device, 0x21, 0x0b, 0, interface, 0)
        })
    }

    /// Powers the ports of a USB 2 hub and tells the controller about it. The
    /// next `scan_hubs` finds what is plugged in.
    fn configure_hub(&mut self, device: &mut Device) -> bool {
        // shortcut: one level and no SuperSpeed hubs (their USB 2 half is what
        // keyboards and mice use).
        if device.location.parent.is_some() || device.speed > 3 {
            return false;
        }
        if !self.control(device, 0xa0, 6, 0x2900, 0, 8) {
            return false;
        }
        let bytes = mm::phys_to_virt(device.data);
        // SAFETY: the 8 bytes of the hub descriptor just received.
        let (ports, think, power) = unsafe {
            (
                read_volatile(bytes.add(2)).min(15),
                u32::from(read_volatile(bytes.add(3)) >> 5) & 3,
                u64::from(read_volatile(bytes.add(5))),
            )
        };
        if ports == 0 {
            return false;
        }
        // SAFETY: input context; the slot context still holds the address-time values.
        unsafe {
            write_volatile(self.context(device.input, 0).add(1), 1);
            let slot = self.context(device.input, 1);
            write_volatile(slot, read_volatile(slot) | (1 << 26));
            write_volatile(
                slot.add(1),
                read_volatile(slot.add(1)) | (u32::from(ports) << 24),
            );
            if device.speed == 3 {
                write_volatile(slot.add(2), think << 16);
            }
        }
        let select = u32::from(device.slot) << 24;
        if self
            .command(device.input, (CONFIGURE_ENDPOINT << 10) | select)
            .is_none()
        {
            return false;
        }
        // SET_FEATURE(PORT_POWER).
        for port in 1..=ports {
            if !self.control(device, 0x23, 3, 8, u16::from(port), 0) {
                return false;
            }
        }
        delay(power * 2 + 100);
        device.hub_ports = ports;
        true
    }

    /// A control request to the hub in `slot`.
    fn hub_request(
        &mut self,
        slot: u8,
        request_type: u8,
        request: u8,
        value: u16,
        port: u8,
    ) -> bool {
        let Some(index) = self.devices.iter().position(|d| d.slot == slot) else {
            return false;
        };
        let mut hub = self.devices.remove(index);
        let length = if request_type & 0x80 != 0 { 4 } else { 0 };
        let done = self.control(
            &mut hub,
            request_type,
            request,
            value,
            u16::from(port),
            length,
        );
        self.devices.insert(index, hub);
        done
    }

    /// wPortStatus and wPortChange of a hub port.
    fn hub_status(&mut self, slot: u8, port: u8) -> Option<(u16, u16)> {
        if !self.hub_request(slot, 0xa3, 0, 0, port) {
            return None;
        }
        let data = self.devices.iter().find(|d| d.slot == slot)?.data;
        // SAFETY: the 4 status bytes just received.
        let word = unsafe { read_volatile(mm::phys_to_virt(data) as *const u32) };
        Some((word as u16, (word >> 16) as u16))
    }

    /// Connects and disconnects behind hubs.
    fn scan_hubs(&mut self) {
        let hubs: Vec<(u8, u8, u32, u8)> = self
            .devices
            .iter()
            .filter(|d| d.hub_ports > 0)
            .map(|d| (d.slot, d.hub_ports, d.speed, d.location.port))
            .collect();
        for (slot, ports, hub_speed, root) in hubs {
            for port in 1..=ports {
                if self.dead {
                    return;
                }
                let Some((status, change)) = self.hub_status(slot, port) else {
                    break;
                };
                if change & 1 == 0 {
                    continue;
                }
                // CLEAR_FEATURE(C_PORT_CONNECTION).
                self.hub_request(slot, 0x23, 1, 16, port);
                self.detach(|d| d.location.parent == Some((slot, port)));
                if status & 1 == 0 {
                    continue;
                }
                delay(100); // debounce
                // SET_FEATURE(PORT_RESET), then wait for C_PORT_RESET.
                if !self.hub_request(slot, 0x23, 3, 4, port) {
                    continue;
                }
                let done = (0..50).any(|_| {
                    delay(10);
                    self.hub_status(slot, port)
                        .is_some_and(|(_, change)| change & (1 << 4) != 0)
                });
                self.hub_request(slot, 0x23, 1, 20, port);
                delay(10);
                let Some((status, _)) = self.hub_status(slot, port) else {
                    break;
                };
                if !done || status & 3 != 3 {
                    continue;
                }
                let speed = match status {
                    s if s & (1 << 9) != 0 => 2,
                    s if s & (1 << 10) != 0 => 3,
                    _ => 1,
                };
                let tt = if speed < 3 && hub_speed == 3 {
                    u32::from(slot) | (u32::from(port) << 8)
                } else {
                    0
                };
                let location = Location {
                    port: root,
                    parent: Some((slot, port)),
                    tt,
                };
                self.attach(location, speed);
            }
        }
    }

    /// Releases every matching device, newest (children) first.
    fn detach(&mut self, matches: impl Fn(&Device) -> bool) {
        while let Some(index) = self.devices.iter().rposition(&matches) {
            let mut device = self.devices.remove(index);
            let mut codes = Vec::new();
            device.keyboard.release(|b| codes.push(b));
            self.type_keys(&codes);
            self.release(device);
        }
    }

    /// Disables the slot and frees its memory, or retires it until the
    /// controller gives the slot up.
    fn release(&mut self, device: Device) {
        let select = u32::from(device.slot) << 24;
        if !self.dead && self.command(0, (DISABLE_SLOT << 10) | select).is_some() {
            self.clear_slot(device.slot);
            device.free();
        } else {
            self.retired.push(device);
        }
    }

    fn clear_slot(&self, slot: u8) {
        // SAFETY: the slot's entry in the context array.
        unsafe {
            write_volatile(
                (mm::phys_to_virt(self.dcbaa) as *mut u64).add(usize::from(slot)),
                0,
            );
        }
    }

    /// Enable Slot handed `slot` out again, or the controller halted.
    fn reclaim(&mut self, slot: Option<u8>) {
        while let Some(index) = self
            .retired
            .iter()
            .position(|d| slot.is_none_or(|s| s == d.slot))
        {
            self.retired.swap_remove(index).free();
        }
    }

    fn queue_report(&mut self, device: usize, pipe: usize) {
        let slot = self.devices[device].slot;
        let pipe = &mut self.devices[device].pipes[pipe];
        let length = u32::from(pipe.endpoint.max_packet);
        // Interrupt on completion and on short packet.
        pipe.ring
            .push(pipe.buffer, length, (NORMAL << 10) | (1 << 5) | (1 << 2));
        let dci = u32::from(pipe.endpoint.number) * 2 + 1;
        self.ring(slot, dci);
    }

    /// Feeds scancodes through the same decoder and input path as PS/2.
    fn type_keys(&mut self, codes: &[u8]) {
        if !codes.is_empty() {
            iron_core::sched::without_interrupts(|| {
                iron_core::pc::x86::inject(codes, iron_core::tty::input);
            });
        }
    }

    fn report(&mut self, event: Event) {
        let Some(index) = self.devices.iter().position(|d| d.slot == event.slot()) else {
            return;
        };
        let Some(pipe) = self.devices[index]
            .pipes
            .iter()
            .position(|p| u32::from(p.endpoint.number) * 2 + 1 == event.endpoint())
        else {
            return;
        };
        match event.code() {
            1 | 13 => self.devices[index].pipes[pipe].errors = 0,
            // Data buffer, babble, transaction and STALL errors halt the pipe.
            2 | 3 | 4 | 6 => return self.recover(index, pipe),
            _ => return,
        }
        let device = &mut self.devices[index];
        let endpoint = device.pipes[pipe].endpoint;
        let length = u32::from(endpoint.max_packet).saturating_sub(event.status & 0xff_ffff);
        // SAFETY: at most `max_packet` bytes of the pipe's buffer page.
        let report = unsafe {
            core::slice::from_raw_parts(
                mm::phys_to_virt(device.pipes[pipe].buffer),
                length as usize,
            )
        };
        let mut codes = Vec::new();
        match endpoint.kind {
            HidKind::Keyboard => {
                device
                    .keyboard
                    .report(report, interrupts::uptime_ms(), |b| codes.push(b));
            }
            HidKind::Mouse => {
                if let Some((buttons, dx, dy, wheel)) = iron_core::usb::mouse_report(report) {
                    iron_core::fb::mouse_event(buttons, dx, dy, wheel);
                }
            }
        }
        self.queue_report(index, pipe);
        self.type_keys(&codes);
    }

    fn recover(&mut self, index: usize, pipe: usize) {
        let errors = &mut self.devices[index].pipes[pipe].errors;
        if *errors >= RETRIES {
            serial::write_str("[FAIL] USB: endpoint keeps failing; unplug the device\n");
            return;
        }
        *errors += 1;
        let mut device = self.devices.remove(index);
        let (number, dequeue) = (
            device.pipes[pipe].endpoint.number,
            device.pipes[pipe].ring.dequeue(),
        );
        // CLEAR_FEATURE(ENDPOINT_HALT) also resets the device's data toggle.
        let ready = self.restart(device.slot, u32::from(number) * 2 + 1, dequeue, false)
            && self.control(&mut device, 0x02, 1, 0, u16::from(number) | 0x80, 0);
        self.devices.insert(index, device);
        if ready {
            self.queue_report(index, pipe);
        }
    }

    /// Key repeat and lock LEDs.
    fn tick(&mut self) {
        let now = interrupts::uptime_ms();
        for index in 0..self.devices.len() {
            let mut codes = Vec::new();
            self.devices[index].keyboard.tick(now, |b| codes.push(b));
            self.type_keys(&codes);
            let caps = u8::from(iron_core::pc::x86::caps_lock()) << 1;
            let leds = self.devices[index].keyboard.leds | caps;
            if leds != self.devices[index].leds_sent {
                let mut device = self.devices.remove(index);
                device.leds_sent = leds;
                // SAFETY: the device's control data page.
                unsafe { write_volatile(mm::phys_to_virt(device.data), leds) };
                if let Some(pipe) = device
                    .pipes
                    .iter()
                    .find(|p| p.endpoint.kind == HidKind::Keyboard)
                {
                    let interface = u16::from(pipe.endpoint.interface);
                    // HID SET_REPORT(output).
                    self.control(&mut device, 0x21, 0x09, 0x0200, interface, 1);
                }
                self.devices.insert(index, device);
            }
        }
    }

    /// Connects and disconnects on the root ports.
    fn scan_ports(&mut self) {
        for port in 1..=self.ports {
            if self.dead {
                return;
            }
            let register = self.port(port);
            let status = read32(register);
            if status & CONNECT_CHANGE == 0 {
                continue;
            }
            write32(register, (status & PORT_KEEP) | CONNECT_CHANGE);
            // A change also means any previous device on this port is gone.
            self.detach(|d| d.location.port == port);
            if status & CONNECTED != 0 {
                delay(100); // debounce
                self.attach_root(port);
            }
        }
    }

    /// True while there is input or a key is held.
    fn poll(&mut self) -> bool {
        let mut busy = self.devices.iter().any(|d| d.keyboard.held());
        // Host System Error, Host Controller Error, or the device is gone.
        let status = read32(self.operational + 4);
        if status == !0 || status & ((1 << 2) | (1 << 12)) != 0 {
            self.dead = true;
            write32(self.operational, 0);
            serial::write_str("[FAIL] xHCI: controller error; USB stopped\n");
            return false;
        }
        // Bounded: each report queues the next one, so events may never end.
        for _ in 0..TRBS {
            let Some(event) = self.deferred.pop().or_else(|| self.next_event()) else {
                break;
            };
            if event.kind() == TRANSFER_EVENT {
                busy = true;
                self.report(event);
            }
        }
        self.scan_ports();
        if interrupts::uptime_ms() >= self.hub_due {
            self.scan_hubs();
            self.hub_due = interrupts::uptime_ms() + 250;
        }
        self.tick();
        busy
    }
}

static CONTROLLER: AtomicUsize = AtomicUsize::new(0);

fn poll_thread(_: usize) {
    // SAFETY: published once by `init`, which never touches it again.
    let controller = unsafe { &mut *(CONTROLLER.load(Ordering::Acquire) as *mut Controller) };
    let mut active = 0;
    while !controller.dead {
        if controller.poll() {
            active = interrupts::uptime_ms();
        }
        let idle = interrupts::uptime_ms() - active > 1000;
        delay(if idle { IDLE_POLL_MS } else { POLL_MS });
    }
    // Nothing reaches memory once the controller halts.
    if wait(|| read32(controller.operational + 4) & 1 != 0) {
        controller.retired.append(&mut controller.devices);
        controller.reclaim(None);
    }
}

/// Starts the first xHCI controller. Silent when there is none.
pub fn init() {
    let Some((bus, slot, function)) = find() else {
        return;
    };
    let mut controller = match Controller::new(bus, slot, function) {
        Ok(controller) => Box::new(controller),
        Err(message) => {
            serial::write_str("[FAIL] xHCI: ");
            serial::write_str(message);
            serial::write_str("\n");
            return;
        }
    };
    for port in 1..=controller.ports {
        let register = controller.port(port);
        write32(register, (read32(register) & PORT_KEEP) | PORT_POWER);
    }
    delay(100);
    // Devices present at boot, so the desktop finds the mouse.
    for port in 1..=controller.ports {
        let register = controller.port(port);
        let status = read32(register);
        write32(register, (status & PORT_KEEP) | CONNECT_CHANGE);
        if status & CONNECTED != 0 && !controller.dead {
            controller.attach_root(port);
        }
    }
    controller.scan_hubs();
    serial::write_str("[OK] xHCI controller ready\n");
    CONTROLLER.store(Box::into_raw(controller) as usize, Ordering::Release);
    iron_core::sched::spawn("usb", poll_thread, 0);
}
