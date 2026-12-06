#![no_std]
#![no_main]

extern crate alloc;

use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};
use iron64_kernel_core::MemoryInfo;

mod interrupts;
mod mm;
mod serial;
mod threads;
mod user;

const MULTIBOOT2_MAGIC: u32 = 0x36D7_6289;
const IRON64_BOOT_MAGIC: u32 = 0x4952_4F4E;

static INTERRUPTS_READY: AtomicBool = AtomicBool::new(false);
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

    serial::write_str("\n========================================\n");
    serial::write_str(" IRON64 | x86-64 kernel\n");
    serial::write_str("========================================\n");

    serial::write_str("[OK] Rust kernel executing in 64-bit long mode\n");

    let boot = if magic == IRON64_BOOT_MAGIC {
        serial::write_str("[OK] Handoff: native IRON64 BIOS bootloader\n");
        mm::BootInfo::E820(boot_info_address)
    } else if magic == MULTIBOOT2_MAGIC {
        serial::write_str("[OK] Handoff: Multiboot2 loader\n");
        mm::BootInfo::Multiboot2(boot_info_address)
    } else {
        serial::write_str("[FAIL] Unknown boot protocol, magic=");
        serial::write_hex32(magic);
        serial::write_str("\n");
        halt();
    };

    match mm::init(boot) {
        Ok(()) => {
            register_boot_modules();
            if memory_self_test() {
                serial::write_str(
                    "[OK] Memory self-test passed (frames, HHDM, page mapper, heap)\n",
                );
            } else {
                serial::write_str("[FAIL] Memory self-test failed\n");
            }
        }
        Err(message) => {
            serial::write_str("[FAIL] Memory management disabled: ");
            serial::write_str(message);
            serial::write_str("\n");
        }
    }

    match interrupts::init() {
        Ok(()) => {
            INTERRUPTS_READY.store(true, Ordering::Release);
            threads::init(interrupts::HZ);
            user::init();
            iron64_kernel_core::tty::init(console_output);
            interrupts::enable_console_interrupts();
            CONSOLE_IRQ.store(true, Ordering::Release);
            serial::write_str(
                "[OK] Console input by interrupts (keyboard IRQ 1, COM1 IRQ 4) through the TTY\n",
            );
            match iron64_kernel_core::sched::self_test(interrupts::uptime_ms) {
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

    serial::write_str("\n[READY] IRON64 kernel initialized. Entering native terminal.\n");
    let mut console = X86Console;
    iron64_kernel_core::terminal::run(&mut console, "0.1.0", "x86_64")
}

/// Makes Multiboot2 modules runnable (`run <name>`). Their memory is
/// reserved in the memory map and reachable through the HHDM.
fn register_boot_modules() {
    let info = mm::multiboot2_info();
    if info == 0 {
        return;
    }
    // SAFETY: the information structure is reserved and mapped by the HHDM.
    unsafe {
        iron64_kernel_core::boot_info::for_each_module(
            mm::phys_to_virt(info),
            |start, end, name| {
                let Ok(name) = core::str::from_utf8(name) else {
                    return;
                };
                let name: &'static str =
                    alloc::boxed::Box::leak(alloc::string::String::from(name).into_boxed_str());
                let image =
                    core::slice::from_raw_parts(mm::phys_to_virt(start), (end - start) as usize);
                iron64_kernel_core::process::register_program(name, image);
                serial::write_str("[OK] Boot module: ");
                serial::write_str(name);
                serial::write_str(" (");
                serial::write_dec(end - start);
                serial::write_str(" bytes)\n");
            },
        );
    }
}

/// Runs the embedded Linux test programs: one must exit normally with 42,
/// the other must be killed by its NULL dereference while the kernel lives.
fn user_self_test() {
    let free_before = mm::free_frame_bytes();
    let hello = iron64_kernel_core::process::run("hello", user::HELLO);
    let crash = iron64_kernel_core::process::run("crash", user::CRASH);
    // Let the reaper free the finished threads' stacks.
    iron64_kernel_core::sched::yield_now();
    let leaked = free_before.saturating_sub(mm::free_frame_bytes());
    if hello == 42 && crash == 139 && leaked == 0 {
        serial::write_str(
            "[OK] User mode self-test passed (ELF load, ring 3, syscalls, fault isolation, no leaks)\n",
        );
    } else {
        serial::write_str("[FAIL] User mode self-test: hello exit ");
        serial::write_dec(hello as u64);
        serial::write_str(", crash exit ");
        serial::write_dec(crash as u64);
        serial::write_str(", leaked bytes ");
        serial::write_dec(leaked);
        serial::write_str("\n");
    }
}

struct X86Memory;

impl iron64_kernel_core::memtest::PhysicalMemory for X86Memory {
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
    iron64_kernel_core::memtest::frames(&X86Memory)
        && iron64_kernel_core::memtest::heap(&mm::HEAP, 2 * 1024 * 1024)
}

fn halt() -> ! {
    loop {
        // Interrupts remain disabled until a valid IDT and exception handlers exist.
        unsafe {
            core::arch::asm!("cli; hlt", options(nomem, nostack));
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    serial::write_str("\n[PANIC] IRON64 stopped");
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

impl iron64_kernel_core::Console for X86Console {
    fn write_byte(&mut self, byte: u8) {
        serial::write_byte(byte);
    }
    fn read_byte(&mut self) -> Option<u8> {
        if CONSOLE_IRQ.load(Ordering::Acquire) {
            iron64_kernel_core::tty::read_raw_byte()
        } else {
            serial::read_byte()
        }
    }
    fn halt(&mut self) -> ! {
        halt()
    }
    fn idle(&mut self) {
        if CONSOLE_IRQ.load(Ordering::Acquire) {
            iron64_kernel_core::tty::wait_for_input();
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
        if iron64_kernel_core::process::command(command, arguments) {
            return true;
        }
        match command {
            "fault" => {
                if !interrupts::trigger(arguments) {
                    serial::write_str("Usage: fault pf|ud|de|df|bp\n");
                }
                true
            }
            "keymap" => {
                use iron64_kernel_core::pc::{self, x86};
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
