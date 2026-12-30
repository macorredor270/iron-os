//! Ethernet cards the kernel library does not find by itself.

/// Real PCs: an Intel gigabit card when there is no VirtIO one.
pub fn start(hal: iron_core::virtio::DmaHal) {
    use iron_core::e1000::{DEVICE_IDS, E1000, WINDOW};
    if iron_core::net::is_present() {
        return;
    }
    let Some((bus, slot, function)) = crate::pci::find_device(0x8086, &DEVICE_IDS) else {
        return;
    };
    crate::pci::enable(bus, slot, function);
    let device = (crate::pci::read(bus, slot, function, 0) >> 16) as u16;
    let card = crate::pci::memory_bar(bus, slot, function, 0)
        .filter(|&(_, size)| size >= WINDOW)
        .and_then(|(physical, _)| crate::mm::map_device(physical, WINDOW))
        .ok_or("no usable register BAR")
        // SAFETY: BAR 0 of the controller, which nothing else drives.
        .and_then(|base| unsafe {
            E1000::new(base as usize, device, hal, crate::interrupts::uptime_ms)
        });
    match card {
        Ok(card) => {
            crate::serial::write_str("[OK] Intel gigabit Ethernet (e1000): DHCP started\n");
            iron_core::net::register(
                card.mac(),
                alloc::boxed::Box::new(card),
                crate::interrupts::uptime_ms,
                crate::serial::write_str,
            );
        }
        Err(message) => {
            crate::serial::write_str("[FAIL] e1000: ");
            crate::serial::write_str(message);
            crate::serial::write_str("\n");
        }
    }
}
