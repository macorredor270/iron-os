#![no_std]
#![no_main]

extern crate alloc;

use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};
use iron_core::MemoryInfo;

mod ahci;
mod block;
mod block_cache;
mod ext2;
mod fbcon;
mod interrupts;
mod mm;
mod nvme;
mod pci;
mod serial;
mod threads;
mod user;
mod virtio_blk;
mod xhci;

const MULTIBOOT2_MAGIC: u32 = 0x36D7_6289;
const IRON_BOOT_MAGIC: u32 = 0x4952_4F4E;

static INTERRUPTS_READY: AtomicBool = AtomicBool::new(false);
/// How this kernel was started, for the welcome banner.
static BOOT_METHOD: iron_core::sync::SpinLock<&'static str> =
    iron_core::sync::SpinLock::new("unknown");

/// Console input arrives by interrupts through the TTY (else: polling).
static CONSOLE_IRQ: AtomicBool = AtomicBool::new(false);

fn console_output(bytes: &[u8]) {
    for &byte in bytes {
        serial::write_byte(byte);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn kernel_main(magic: u32, boot_info_address: u32) -> ! {
    serial::init();

    iron_core::style::write_header("0.1.0", "x86-64", serial::write_raw);

    serial::write_str("[OK] Rust kernel executing in 64-bit long mode\n");

    let boot = if magic == IRON_BOOT_MAGIC {
        serial::write_str("[OK] Handoff: native IRON OS BIOS bootloader\n");
        *BOOT_METHOD.lock() = "IRON bootloader (BIOS)";
        mm::BootInfo::E820(boot_info_address)
    } else if magic == MULTIBOOT2_MAGIC {
        serial::write_str("[OK] Handoff: Multiboot2 loader\n");
        // SAFETY: identity-mapped boot information from the loader.
        *BOOT_METHOD.lock() = unsafe {
            iron_core::boot_info::multiboot2_loader(boot_info_address as usize as *const u8)
        };
        mm::BootInfo::Multiboot2(boot_info_address)
    } else {
        serial::write_str("[FAIL] Unknown boot protocol, magic=");
        serial::write_hex32(magic);
        serial::write_str("\n");
        halt();
    };

    iron_core::power::set_stop_disks(stop_disks);
    iron_core::power::set_sync_disks(|| ext2::poll_live_sync().is_ok());
    match mm::init(boot) {
        Ok(()) => {
            // Put the loader's framebuffer console up first: on a machine
            // without a serial port this is where later failures show.
            loader_console(mm::multiboot2_info(), mm::map_framebuffer);
            // SAFETY: map_device mappings are permanent.
            unsafe { iron_core::power::init_acpi(mm::multiboot2_info(), Some(mm::map_device)) };
            if memory_self_test() {
                serial::write_str(
                    "[OK] Memory self-test passed (frames, HHDM, page mapper, heap)\n",
                );
            } else {
                serial::write_str("[FAIL] Memory self-test failed\n");
            }
        }
        Err(message) => {
            // entry.asm's identity map of the first 4 GiB is still in place.
            if magic == MULTIBOOT2_MAGIC {
                loader_console(boot_info_address.into(), |physical, size| {
                    (physical.checked_add(size)? <= 1 << 32).then_some(physical)
                });
            }
            serial::write_str("[FAIL] Memory management disabled: ");
            serial::write_str(message);
            serial::write_str("\n");
        }
    }

    match block::init() {
        Ok(true) => {
            block_cache::init();
            if let Some((sectors, read_only, flush)) = block::info() {
                serial::write_str("[OK] Block device (");
                serial::write_str(block::name());
                serial::write_str("): ");
                serial::write_dec(sectors);
                serial::write_str(" sectors, 512-byte logical sectors, ");
                serial::write_str(if read_only { "read-only" } else { "read/write" });
                if flush {
                    serial::write_str(", flush supported");
                }
                serial::write_str("\n");
            }
        }
        Ok(false) => serial::write_str("[INFO] No VirtIO, AHCI or NVMe block device found\n"),
        Err(message) => {
            serial::write_str("[FAIL] Block device initialization: ");
            serial::write_str(message);
            serial::write_str("\n");
        }
    }

    match interrupts::init() {
        Ok(()) => {
            INTERRUPTS_READY.store(true, Ordering::Release);
            threads::init(interrupts::HZ);
            user::init();
            register_boot_modules();
            iron_core::tty::init(console_output);
            interrupts::enable_console_interrupts();
            CONSOLE_IRQ.store(true, Ordering::Release);
            serial::write_str(
                "[OK] Console input by interrupts (keyboard IRQ 1, COM1 IRQ 4) through the TTY\n",
            );
            match iron_core::sched::self_test(interrupts::uptime_ms) {
                Ok(switches) => {
                    serial::write_str(
                        "[OK] Scheduler self-test passed (preemption, FP/SIMD state, sleep, exit; ",
                    );
                    serial::write_dec(switches);
                    serial::write_str(" context switches)\n");
                }
                Err(message) => {
                    serial::write_str("[FAIL] Scheduler self-test: ");
                    serial::write_str(message);
                    serial::write_str("\n");
                }
            }
        }
        Err(message) => {
            serial::write_str("[FAIL] Interrupts disabled: ");
            serial::write_str(message);
            serial::write_str("\n");
        }
    }

    if INTERRUPTS_READY.load(Ordering::Acquire) {
        user_self_test();
    }

    if INTERRUPTS_READY.load(Ordering::Acquire) {
        start_wall_clock();
        start_network();
        start_graphics();
        xhci::init();
    }

    // fw_cfg is probed only on the QEMU/Bochs display (a virtual machine).
    if INTERRUPTS_READY.load(Ordering::Acquire)
        && iron_core::fb::info().is_some()
        && iron_core::fb::x86::fw_cfg_has_file(iron_core::fb::DESKTOP_OPTION)
    {
        iron_core::fb::run_desktop(serial::write_str);
    }

    serial::write_str("\n[READY] IRON OS kernel initialized. Entering native terminal.\n");
    let mut console = X86Console;
    iron_core::terminal::run(&mut console, "0.1.0", "x86_64")
}

/// Before power off: saves /mnt, empties the cache and refuses later writes.
fn stop_disks() -> bool {
    if block::info().is_none() {
        return true;
    }
    let saved = match ext2::sync_mounted_vfs() {
        Err(message) if message != "ext2 is not mounted" => Err(message),
        _ => match block_cache::flush() {
            Err(message) if message != "block cache is not initialized" => Err(message),
            // A device without a flush command has nothing left to write back.
            _ if block::info().is_some_and(|info| info.2) => block::flush(),
            _ => Ok(()),
        },
    };
    match saved {
        Ok(()) => {
            block::freeze();
            true
        }
        Err(message) => {
            serial::write_str("[FAIL] Not powering off, disks not saved: ");
            serial::write_str(message);
            serial::write_str("\n");
            false
        }
    }
}

/// Installs Multiboot2 modules into `/bin/<name>`. Their memory is
/// reserved in the memory map and reachable through the HHDM.
fn register_boot_modules() {
    let info = mm::multiboot2_info();
    if info == 0 {
        return;
    }
    // SAFETY: the information structure is reserved and mapped by the HHDM.
    unsafe {
        iron_core::boot_info::for_each_module(mm::phys_to_virt(info), |start, end, name| {
            let Ok(name) = core::str::from_utf8(name) else {
                return;
            };
            let image =
                core::slice::from_raw_parts(mm::phys_to_virt(start), (end - start) as usize);
            iron_core::process::install_program(name, image);
            serial::write_str("[OK] Boot module: ");
            serial::write_str(name);
            serial::write_str(" (");
            serial::write_dec(end - start);
            serial::write_str(" bytes)\n");
        });
    }
}

/// Runs the embedded Linux test programs from `/bin`: one must exit normally
/// with 42, the other must be killed by its NULL dereference while the kernel lives.
fn user_self_test() {
    let free_before = mm::free_frame_bytes();
    let pipe_ok = iron_core::pipe::self_test().is_ok();
    let hello =
        iron_core::process::run_path("/bin/hello", &["hello"], iron_core::vfs::ROOT).unwrap_or(-1);
    let crash =
        iron_core::process::run_path("/bin/crash", &["crash"], iron_core::vfs::ROOT).unwrap_or(-1);
    // Let the reaper free the finished threads' stacks.
    iron_core::sched::yield_now();
    let leaked = free_before.saturating_sub(mm::free_frame_bytes());
    if pipe_ok && hello == 42 && crash == 139 && leaked == 0 {
        serial::write_str(
            "[OK] User mode self-test passed (ELF load, ring 3, syscalls, pipes, fault isolation, no leaks)\n",
        );
    } else {
        serial::write_str("[FAIL] User mode self-test: pipe ");
        serial::write_dec(pipe_ok as u64);
        serial::write_str(", hello exit ");
        serial::write_dec(hello as u64);
        serial::write_str(", crash exit ");
        serial::write_dec(crash as u64);
        serial::write_str(", leaked bytes ");
        serial::write_dec(leaked);
        serial::write_str("\n");
    }
}

struct X86Memory;

impl iron_core::memtest::PhysicalMemory for X86Memory {
    fn allocate_frame(&self) -> Option<u64> {
        mm::allocate_frame()
    }
    fn free_frame(&self, physical: u64) -> bool {
        mm::free_frame(physical)
    }
    fn free_frame_bytes(&self) -> u64 {
        mm::free_frame_bytes()
    }
    fn phys_to_virt(&self, physical: u64) -> *mut u8 {
        mm::phys_to_virt(physical)
    }
    fn translate(&self, virtual_address: u64) -> Option<u64> {
        mm::translate(virtual_address)
    }
}

/// Frames through the HHDM, the page mapper, and a 16 MiB vector that forces
/// the heap to grow past its initial 1 MiB.
fn memory_self_test() -> bool {
    iron_core::memtest::frames(&X86Memory) && iron_core::memtest::heap(&mm::HEAP, 2 * 1024 * 1024)
}

fn halt() -> ! {
    loop {
        // Interrupts remain disabled until a valid IDT and exception handlers exist.
        // SAFETY: `cli; hlt` only stops the CPU; no memory or stack is touched.
        unsafe {
            core::arch::asm!("cli; hlt", options(nomem, nostack));
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    serial::write_str("\n[PANIC] IRON OS stopped");
    if let Some(location) = info.location() {
        serial::write_str(" at ");
        serial::write_str(location.file());
        serial::write_str(":");
        serial::write_dec(location.line() as u64);
    }
    serial::write_str("\n");
    halt()
}

struct X86Console;

impl iron_core::Console for X86Console {
    fn write_byte(&mut self, byte: u8) {
        serial::write_byte(byte);
    }
    fn read_byte(&mut self) -> Option<u8> {
        if CONSOLE_IRQ.load(Ordering::Acquire) {
            iron_core::tty::read_raw_byte()
        } else {
            serial::read_byte()
        }
    }
    fn halt(&mut self) -> ! {
        halt()
    }
    fn idle(&mut self) {
        if CONSOLE_IRQ.load(Ordering::Acquire) {
            iron_core::tty::wait_for_input();
        } else if INTERRUPTS_READY.load(Ordering::Acquire) {
            interrupts::idle();
        } else {
            core::hint::spin_loop();
        }
    }
    fn uptime_ms(&mut self) -> Option<u64> {
        INTERRUPTS_READY
            .load(Ordering::Acquire)
            .then(interrupts::uptime_ms)
    }
    fn arch_command(&mut self, command: &str, arguments: &str) -> bool {
        match command {
            "fault" => {
                if !interrupts::trigger(arguments) {
                    serial::write_str("Usage: fault pf|ud|de|df|bp\n");
                }
                true
            }
            "cache-stats" => {
                let (hits, misses, writebacks, resident) = block_cache::stats();
                serial::write_str("[INFO] block-cache hits=");
                serial::write_dec(hits);
                serial::write_str(" misses=");
                serial::write_dec(misses);
                serial::write_str(" writebacks=");
                serial::write_dec(writebacks);
                serial::write_str(" resident=");
                serial::write_dec(resident as u64);
                serial::write_str("\n");
                true
            }
            "disk-stats" => {
                let (reads, writes, read_bytes, write_bytes, flushes, errors, retries) =
                    block::stats();
                serial::write_str("[INFO] disk reads=");
                serial::write_dec(reads);
                serial::write_str(" writes=");
                serial::write_dec(writes);
                serial::write_str(" bytes-read=");
                serial::write_dec(read_bytes);
                serial::write_str(" bytes-written=");
                serial::write_dec(write_bytes);
                serial::write_str(" flushes=");
                serial::write_dec(flushes);
                serial::write_str(" errors=");
                serial::write_dec(errors);
                serial::write_str(" retries=");
                serial::write_dec(retries);
                serial::write_str("\n");
                true
            }
            "disk-error-test" => {
                match block::error_test() {
                    Ok(true) => serial::write_str("[OK] DISK-ERROR-RECOVERY-OK\n"),
                    Ok(false) => serial::write_str("[FAIL] disk error recovery was incomplete\n"),
                    Err(message) => {
                        serial::write_str("[FAIL] disk error recovery: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "mount-ext2" => {
                match ext2::mount_vfs() {
                    Ok(files) => {
                        serial::write_str("[OK] ext2 imported under /mnt; files=");
                        serial::write_dec(files as u64);
                        serial::write_str("\n");
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 mount: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "sync-ext2" => {
                match ext2::sync_mounted_vfs() {
                    Ok(items) => {
                        serial::write_str("[OK] ext2 sync; items=");
                        serial::write_dec(items as u64);
                        serial::write_str("\n");
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 sync: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "umount-ext2" => {
                match ext2::unmount_vfs() {
                    Ok(()) => serial::write_str("[OK] ext2 unmounted\n"),
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 unmount: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext2-test" => {
                match ext2::persistence_test() {
                    Ok(true) => serial::write_str("[OK] EXT2-PERSIST-OK\n"),
                    Ok(false) => serial::write_str("[OK] EXT2-WRITE-OK (reboot to verify)\n"),
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 persistence test: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext2-crash-write" => {
                match ext2::crash_write_test() {
                    Ok(generation) => {
                        serial::write_str("[OK] EXT2-CRASH-WROTE gen=");
                        serial::write_dec(generation as u64);
                        serial::write_str("\n");
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 crash writer: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext2-crash-check" => {
                match ext2::crash_check_test() {
                    Ok(generation) => {
                        serial::write_str("[OK] EXT2-CRASH-OK gen=");
                        serial::write_dec(generation as u64);
                        serial::write_str("\n");
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 crash recovery: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext2-stress-test" => {
                match ext2::stress_test() {
                    Ok(files) => {
                        serial::write_str("[OK] EXT2-STRESS-OK files=");
                        serial::write_dec(files as u64);
                        serial::write_str("\n");
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 stress test: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext2-multigroup-test" => {
                match ext2::multi_group_test() {
                    Ok((groups, size)) => {
                        serial::write_str("[OK] EXT2-MULTIGROUP-OK groups=");
                        serial::write_dec(groups as u64);
                        serial::write_str(" size=");
                        serial::write_dec(size as u64);
                        serial::write_str("\n");
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 multi-group test: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext2-part-test" => {
                match ext2::partition_test() {
                    Ok(base) => {
                        serial::write_str("[OK] EXT2-PART-OK base=");
                        serial::write_dec(base);
                        serial::write_str("\n");
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 partition test: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext2-live-test" => {
                match ext2::live_sync_test() {
                    Ok(true) => serial::write_str("[OK] EXT2-LIVE-PERSIST-OK\n"),
                    Ok(false) => serial::write_str("[OK] EXT2-LIVE-WRITE-OK (reboot to verify)\n"),
                    Err(message) => {
                        serial::write_str("[FAIL] ext2 live mount test: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext4-sparse-check" => {
                match ext2::sparse_read_test() {
                    Ok((holes, unwritten)) => {
                        serial::write_str("[OK] EXT4-SPARSE-OK holes=");
                        serial::write_dec(holes);
                        serial::write_str(" unwritten=");
                        serial::write_dec(unwritten);
                        serial::write_str("\n");
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] ext4 sparse read: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext4-big-test" => {
                match ext2::big_extent_test() {
                    Ok(true) => serial::write_str("[OK] EXT4-BIG-PERSIST-OK\n"),
                    Ok(false) => serial::write_str("[OK] EXT4-BIG-WRITE-OK (reboot to verify)\n"),
                    Err(message) => {
                        serial::write_str("[FAIL] ext4 fragmented write: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "ext4-index-test" => {
                match ext2::index_directory_test() {
                    Ok((indexed, entries)) => {
                        serial::write_str("[OK] EXT4-INDEX-OK indexed=");
                        serial::write_str(if indexed { "1" } else { "0" });
                        serial::write_str(" entries=");
                        serial::write_dec(entries as u64);
                        serial::write_str("\n");
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] ext4 indexed directory: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "guardian-protect-test" => {
                match block::guardian_protection_test() {
                    Ok(true) => serial::write_str("[OK] GUARDIAN-ZONE-READONLY\n"),
                    Ok(false) => {
                        serial::write_str("[FAIL] Guardian zone protection was bypassed\n")
                    }
                    Err(message) => {
                        serial::write_str("[FAIL] Guardian protection: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "disk-test" => {
                match virtio_blk::persistence_test() {
                    Ok(true) => serial::write_str("[OK] VIRTIO-BLK-PERSIST-OK\n"),
                    Ok(false) => serial::write_str("[OK] VIRTIO-BLK-WRITE-OK (reboot to verify)\n"),
                    Err(message) => {
                        serial::write_str("[FAIL] VirtIO persistence test: ");
                        serial::write_str(message);
                        serial::write_str("\n");
                    }
                }
                true
            }
            "keymap" => {
                use iron_core::pc::{self, x86};
                let (layout, message) = pc::keymap_command(arguments, x86::layout());
                if let Some(layout) = layout {
                    x86::set_layout(layout);
                }
                serial::write_str(message);
                true
            }
            _ => false,
        }
    }
    fn system_info(&mut self) -> iron_core::SystemInfo {
        use iron_core::pc::x86;
        let boot = *BOOT_METHOD.lock();
        let mut info = iron_core::SystemInfo::new(
            "x86-64 CPU",
            boot,
            x86::console_description(),
            boot == "IRON Guardian",
        );
        if let Some(brand) = x86::cpu_brand() {
            info.set_cpu(&brand);
        }
        info.components = iron_core::ACTIVE_COMPONENTS;
        info
    }
    fn memory_info(&mut self) -> Option<MemoryInfo> {
        let usable = mm::usable_bytes();
        if usable == 0 {
            return None;
        }
        let (heap_bytes, heap_used_bytes, heap_free_blocks) = mm::HEAP.stats();
        Some(MemoryInfo {
            usable_bytes: usable,
            free_frame_bytes: mm::free_frame_bytes(),
            heap_bytes,
            heap_used_bytes,
            heap_free_blocks,
        })
    }
}

/// H10: VirtIO entropy and network devices (QEMU `virtio-rng-pci` and
/// `virtio-net-pci`, both with `disable-modern=on`) and the network thread.
fn start_network() {
    let hal = iron_core::virtio::DmaHal {
        allocate_frame: mm::allocate_frame,
        allocate_contiguous: mm::allocate_contiguous,
        phys_to_virt: mm::phys_to_virt,
    };
    iron_core::net::start_pci(hal, interrupts::uptime_ms, serial::write_str);
    if !iron_core::net::is_present() {
        start_intel_network(hal);
    }
}

/// Real PCs: an Intel gigabit card when there is no VirtIO one.
fn start_intel_network(hal: iron_core::virtio::DmaHal) {
    use iron_core::e1000::{DEVICE_IDS, E1000, WINDOW};
    let Some((bus, slot, function)) = pci::find_device(0x8086, &DEVICE_IDS) else {
        return;
    };
    pci::enable(bus, slot, function);
    let device = (pci::read(bus, slot, function, 0) >> 16) as u16;
    let card = pci::memory_bar(bus, slot, function, 0)
        .filter(|&(_, size)| size >= WINDOW)
        .and_then(|(physical, _)| mm::map_device(physical, WINDOW))
        .ok_or("no usable register BAR")
        // SAFETY: BAR 0 of the controller, which nothing else drives.
        .and_then(|base| unsafe { E1000::new(base as usize, device, hal, interrupts::uptime_ms) });
    match card {
        Ok(card) => {
            serial::write_str("[OK] Intel gigabit Ethernet (e1000): DHCP started\n");
            iron_core::net::register(
                card.mac(),
                alloc::boxed::Box::new(card),
                interrupts::uptime_ms,
                serial::write_str,
            );
        }
        Err(message) => {
            serial::write_str("[FAIL] e1000: ");
            serial::write_str(message);
            serial::write_str("\n");
        }
    }
}

/// H10: date from the CMOS real-time clock for CLOCK_REALTIME.
fn start_wall_clock() {
    match iron_core::rtc::cmos_seconds() {
        Some(seconds) => {
            iron_core::rtc::set(seconds, interrupts::uptime_ns());
            serial::write_str("[OK] Wall clock from the CMOS RTC (CLOCK_REALTIME)\n");
        }
        None => serial::write_str("[INFO] CMOS RTC date not valid: CLOCK_REALTIME unavailable\n"),
    }
}

/// The framebuffer the Multiboot2 loader set up, if any.
fn loader_console(info: u64, map: fn(u64, u64) -> Option<u64>) {
    if info == 0 {
        return;
    }
    // Before mm::init the pointer is used as it is (identity mapped).
    let pointer = if mm::multiboot2_info() == 0 {
        info as usize as *const u8
    } else {
        mm::phys_to_virt(info).cast_const()
    };
    // SAFETY: the loader's information structure, reserved and mapped.
    match unsafe { fbcon::register(pointer, map) } {
        Ok(true) => {
            serial::write_str("[OK] Framebuffer: loader mode as /dev/fb0 and text console\n")
        }
        Ok(false) => {}
        Err(message) => {
            serial::write_str("[FAIL] Loader framebuffer: ");
            serial::write_str(message);
            serial::write_str("\n");
        }
    }
}

/// B7: QEMU/Bochs display adapter as /dev/fb0 and the PS/2 mouse as
/// /dev/input/mice.
fn start_graphics() {
    // The loader's framebuffer wins: with it there is no VGA text to return to.
    if fbcon::registered() {
        // Unmasked again by `enable_mouse`.
        iron_core::pic::mask_line(1);
        fbcon::keyboard_defaults();
    } else {
        match iron_core::fb::x86::bga_find(mm::map_device, serial::write_str) {
            Some((physical, size, offset)) => match mm::map_framebuffer(physical, size) {
                Some(base) => {
                    iron_core::fb::register(iron_core::fb::Adapter {
                        base: (base + offset) as usize,
                        info: iron_core::fb::x86::info(),
                        set_graphics: iron_core::fb::x86::bga_set_graphics,
                        show_row: iron_core::fb::x86::show_row(),
                    });
                    let mode = iron_core::fb::x86::info();
                    serial::write_str(&alloc::format!(
                        "[OK] Framebuffer: QEMU/Bochs display {}x{}x32 as /dev/fb0\n",
                        mode.width,
                        mode.height
                    ));
                }
                None => serial::write_str("[FAIL] Framebuffer: cannot map video memory\n"),
            },
            None => {
                serial::write_str("[INFO] No QEMU/Bochs display adapter: /dev/fb0 unavailable\n")
            }
        }
    }
    if interrupts::enable_mouse() {
        serial::write_str("[OK] PS/2 mouse on IRQ 12 as /dev/input/mice\n");
    } else {
        serial::write_str("[INFO] No PS/2 mouse answered\n");
    }
}
