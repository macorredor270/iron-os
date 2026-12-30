#![no_std]
#![no_main]
extern crate alloc;
use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};
use iron_core::MemoryInfo;

#[path = "../../shared/disk.rs"]
mod disk;
#[path = "../../shared/ethernet.rs"]
mod ethernet;
#[path = "../../x86_64/src/fbcon.rs"]
mod fbcon;
mod interrupts;
mod mm;
#[path = "../../shared/serial.rs"]
mod serial;
mod threads;
mod user;
#[path = "../../x86_64/src/xhci.rs"]
mod xhci;
use disk::{ahci, block, block_cache, nvme, pci, virtio_blk};

global_asm!(
    r#"
    /*
     * Path A: IRON OS's own BIOS boot sector (platforms/x86_64/boot/mbr.asm) loads this image
     * at 0x100000 and enters _start in 32-bit protected mode with EAX=0x49524F4E
     * and EBX=0x1000 (E820 table).
     * Path B: any Multiboot2 loader enters _start in protected mode.
     */
    .section .text.boot, "ax"
    .global _start
    .type _start, @function
_start:
    cli
    cld
    /* The i686 Rust ABI uses SSE2. Enable the architectural OS support before Rust. */
    mov esi, eax
    mov edi, ebx
    /* Never trust the incoming GDTR: always load our own flat GDT. */
    lgdt [iron32_gdt_pointer]
    .byte 0xea                   /* jmp 0x08:.Lreload_segments */
    .long .Lreload_segments
    .short 0x08
.Lreload_segments:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    /* Multiboot2 leaves ESP undefined: use our own stack before any push. */
    mov esp, offset __stack_top
    and esp, -16
    cmp esi, 0x36d76289          /* Multiboot2 */
    je 2f
    cmp esi, 0x49524f4e          /* IRON bootloader */
    jne 7f
2:
    /* Refuse to run Rust code on CPUs without CPUID/SSE2 instead of faulting. */
    pushfd
    pop eax
    mov ecx, eax
    xor eax, 0x00200000
    push eax
    popfd
    pushfd
    pop eax
    cmp eax, ecx
    je 9f
    mov eax, 1
    cpuid
    test edx, 0x04000000
    jz 9f
    mov edx, edi
    mov eax, cr0
    and eax, 0xfffffffb
    or eax, 0x00000002
    mov cr0, eax
    mov eax, cr4
    or eax, 0x00000600
    mov cr4, eax
    mov esp, offset __stack_top
    and esp, -16
    mov edi, offset __bss_start
    mov ecx, offset __bss_end
    sub ecx, edi
    xor eax, eax
    rep stosb
    sub esp, 8
    push edx
    push esi
    call iron32_main
1:  cli
    hlt
    jmp 1b
7:  mov esi, offset bad_magic_message
    mov dx, 0x3f8
    jmp 8f
9:  /* No SSE2: report on COM1 (polled, firmware UART settings) and halt. */
    mov esi, offset no_sse2_message
    mov dx, 0x3f8
8:  lodsb
    test al, al
    jz 1b
    out dx, al
    jmp 8b

    .section .multiboot2, "a"
    .align 8
    .global multiboot2_header
multiboot2_header:
    .long 0xe85250d6
    .long 0
    .long multiboot2_header_end - multiboot2_header
    .long -(0xe85250d6 + (multiboot2_header_end - multiboot2_header))
    .short 0
    .short 0
    .long 8
multiboot2_header_end:

    .section .rodata.boot, "a"
    .balign 8
iron32_gdt:
    .quad 0x0000000000000000
    .quad 0x00cf9a000000ffff     /* 0x08: ring-0 32-bit code, flat */
    .quad 0x00cf92000000ffff     /* 0x10: ring-0 data, flat */
iron32_gdt_end:
iron32_gdt_pointer:
    .short iron32_gdt_end - iron32_gdt - 1
    .long iron32_gdt
bad_magic_message:
    .asciz "\r\nIRON OS x86_32: unknown boot protocol (need Multiboot2 or the IRON loader)\r\n"
no_sse2_message:
    .asciz "\r\nIRON OS x86_32: CPU without CPUID/SSE2 is not supported\r\n"
"#
);

static INTERRUPTS_READY: AtomicBool = AtomicBool::new(false);
/// How this kernel was started, for the welcome banner.
static BOOT_METHOD: iron_core::sync::SpinLock<&'static str> =
    iron_core::sync::SpinLock::new("unknown");

/// Console input arrives by interrupts through the TTY (else: polling).
static CONSOLE_IRQ: AtomicBool = AtomicBool::new(false);

fn console_output(bytes: &[u8]) {
    for &byte in bytes {
        put(byte);
    }
}

const MULTIBOOT2_MAGIC: u32 = 0x36d7_6289;
const IRON_BOOT_MAGIC: u32 = 0x4952_4f4e;

/// COM1 (when present) plus the VGA text screen and keyboard.
fn serial_init() {
    // SAFETY: 0xB8000 stays identity-mapped (low 4 MiB, supervisor).
    unsafe { iron_core::pc::x86::init(iron_core::pc::x86::vga_physical(), 0x07) };
}

pub fn put(byte: u8) {
    iron_core::pc::x86::write_byte(byte);
    fbcon::feed(byte);
}

/// Writes text as is (`\n` becomes `\r\n`).
pub fn puts_raw(text: &str) {
    for byte in text.bytes() {
        if byte == b'\n' {
            put(b'\r');
        }
        put(byte);
    }
}

/// Kernel log output: the leading tag (`[OK]`, `[FAIL]`...) is coloured.
pub fn puts(text: &str) {
    iron_core::style::write_log(text, puts_raw);
}

pub fn put_hex(value: u64) {
    puts("0x");
    for shift in (0..16).rev() {
        let digit = ((value >> (shift * 4)) & 0xf) as u8;
        put(if digit < 10 {
            b'0' + digit
        } else {
            b'A' + digit - 10
        });
    }
}

pub fn put_dec(mut value: u64) {
    let mut digits = [0u8; 20];
    let mut used = 0;
    loop {
        digits[used] = b'0' + (value % 10) as u8;
        used += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for &digit in digits[..used].iter().rev() {
        put(digit);
    }
}

pub fn read_byte() -> Option<u8> {
    iron_core::pc::x86::read_byte()
}

fn halt() -> ! {
    loop {
        // SAFETY: `cli; hlt` only stops the CPU; no memory or stack is touched.
        unsafe {
            asm!("cli; hlt", options(nomem, nostack));
        }
    }
}

struct X86_32Console;

impl iron_core::Console for X86_32Console {
    fn write_byte(&mut self, byte: u8) {
        put(byte);
    }
    fn read_byte(&mut self) -> Option<u8> {
        if CONSOLE_IRQ.load(Ordering::Acquire) {
            iron_core::tty::read_raw_byte()
        } else {
            read_byte()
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
                    puts("Usage: fault pf|ud|de|df|bp\n");
                }
                true
            }
            "keymap" => {
                use iron_core::pc::{self, x86};
                let (layout, message) = pc::keymap_command(arguments, x86::layout());
                if let Some(layout) = layout {
                    x86::set_layout(layout);
                }
                puts(message);
                true
            }
            _ => disk::command(command),
        }
    }
    fn system_info(&mut self) -> iron_core::SystemInfo {
        use iron_core::pc::x86;
        let boot = *BOOT_METHOD.lock();
        let mut info = iron_core::SystemInfo::new(
            "x86 CPU",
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

struct X86_32Memory;

impl iron_core::memtest::PhysicalMemory for X86_32Memory {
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

/// Multiboot2 modules become runnable programs in `/bin/<name>`.
fn register_boot_modules() {
    let info = mm::multiboot2_info();
    if info == 0 {
        return;
    }
    // SAFETY: the information structure and modules are reserved RAM.
    unsafe {
        iron_core::boot_info::for_each_module(mm::phys_to_virt(info), |start, end, name| {
            let Ok(name) = core::str::from_utf8(name) else {
                return;
            };
            if end > mm::DIRECT_LIMIT {
                puts("[WARN] Boot module outside the direct map ignored\n");
                return;
            }
            let image =
                core::slice::from_raw_parts(mm::phys_to_virt(start), (end - start) as usize);
            iron_core::process::install_program(name, image);
            puts("[OK] Boot module: ");
            puts(name);
            puts(" (");
            put_dec(end - start);
            puts(" bytes)\n");
        });
    }
}

/// Runs the embedded Linux i386 test programs from `/bin`: one must exit
/// normally with 42, the other must be killed by its NULL dereference while
/// the kernel lives.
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
        puts(
            "[OK] User mode self-test passed (ELF load, ring 3, syscalls, TLS, pipes, fault isolation, no leaks)\n",
        );
    } else {
        puts("[FAIL] User mode self-test: pipe ");
        put_dec(pipe_ok as u64);
        puts(", hello exit ");
        put_dec(hello as u64);
        puts(", crash exit ");
        put_dec(crash as u64);
        puts(", leaked bytes ");
        put_dec(leaked);
        puts("\n");
    }
}

#[unsafe(no_mangle)]
extern "C" fn iron32_main(magic: u32, boot_info: u32) -> ! {
    serial_init();
    iron_core::style::write_header("0.1.0", "x86 32-bit", puts_raw);
    puts("[OK] Protected-mode entry reached\n");
    let boot = match magic {
        IRON_BOOT_MAGIC => {
            puts("[OK] Handoff: native IRON OS BIOS bootloader\n");
            *BOOT_METHOD.lock() = "IRON bootloader (BIOS)";
            mm::BootInfo::E820(boot_info)
        }
        MULTIBOOT2_MAGIC => {
            puts("[OK] Handoff: Multiboot2 loader\n");
            // SAFETY: paging is off: the boot information is identity-mapped.
            *BOOT_METHOD.lock() =
                unsafe { iron_core::boot_info::multiboot2_loader(boot_info as usize as *const u8) };
            mm::BootInfo::Multiboot2(boot_info)
        }
        _ => {
            puts("[FAIL] Unknown boot protocol; halting\n");
            halt()
        }
    };
    puts("[OK] Freestanding Rust kernel running\n");

    // SAFETY: paging is still off.
    unsafe {
        iron_core::power::init_acpi(
            if magic == MULTIBOOT2_MAGIC {
                boot_info.into()
            } else {
                0
            },
            None,
        )
    };
    match mm::init(boot) {
        Ok(()) => {
            // 4 MiB vector: forces heap growth past its initial 1 MiB.
            if iron_core::memtest::frames(&X86_32Memory)
                && iron_core::memtest::heap(&mm::HEAP, 512 * 1024)
            {
                puts("[OK] Memory self-test passed (frames, paging, page mapper, heap)\n");
            } else {
                puts("[FAIL] Memory self-test failed\n");
            }
        }
        Err(message) => {
            puts("[FAIL] Memory management disabled: ");
            puts(message);
            puts("\n");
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
            puts("[OK] Console input by interrupts (keyboard IRQ 1, COM1 IRQ 4) through the TTY\n");
            match iron_core::sched::self_test(interrupts::uptime_ms) {
                Ok(switches) => {
                    puts(
                        "[OK] Scheduler self-test passed (preemption, FP/SIMD state, sleep, exit; ",
                    );
                    put_dec(switches);
                    puts(" context switches)\n");
                }
                Err(message) => {
                    puts("[FAIL] Scheduler self-test: ");
                    puts(message);
                    puts("\n");
                }
            }
            disk::init(puts);
            disk::start();
            user_self_test();
            match iron_core::rtc::cmos_seconds() {
                Some(seconds) => {
                    iron_core::rtc::set(seconds, interrupts::uptime_ns());
                    puts("[OK] Wall clock from the CMOS RTC (CLOCK_REALTIME)\n");
                }
                None => puts("[INFO] CMOS RTC date not valid: CLOCK_REALTIME unavailable\n"),
            }
            let hal = iron_core::virtio::DmaHal {
                allocate_frame: mm::allocate_frame,
                allocate_contiguous: mm::allocate_contiguous,
                phys_to_virt: mm::phys_to_virt,
            };
            iron_core::net::start_pci(hal, interrupts::uptime_ms, puts);
            ethernet::start(hal);
            start_graphics();
            xhci::init();
            // fw_cfg is probed only on the QEMU/Bochs display (a VM).
            if iron_core::fb::info().is_some()
                && iron_core::fb::x86::fw_cfg_has_file(iron_core::fb::DESKTOP_OPTION)
            {
                iron_core::fb::run_desktop(puts);
            }
        }
        Err(message) => {
            puts("[FAIL] Interrupts disabled: ");
            puts(message);
            puts("\n");
        }
    }

    puts("[READY] x86 32-bit bootstrap online\n");
    let mut console = X86_32Console;
    iron_core::terminal::run(&mut console, "0.1.0", "x86_32")
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    puts("\n[PANIC] IRON OS stopped");
    if let Some(location) = info.location() {
        puts(" at ");
        puts(location.file());
        puts(":");
        put_dec(location.line() as u64);
    }
    puts("\n");
    halt()
}

/// The prebuilt i686 `alloc` library keeps unwinding landing pads. The kernel
/// is built with `panic = "abort"`, so they are never reached; if one ever
/// were, stop instead of continuing in an undefined state.
#[unsafe(no_mangle)]
extern "C" fn _Unwind_Resume() -> ! {
    puts("\n[PANIC] unexpected unwind\n");
    halt()
}

/// B7: QEMU/Bochs display adapter as /dev/fb0 and the PS/2 mouse as
/// /dev/input/mice.
fn start_graphics() {
    // The loader's framebuffer wins: with it there is no VGA text to return to.
    let info = mm::multiboot2_info();
    let loader = if info == 0 {
        Ok(false)
    } else {
        // SAFETY: the information structure stays reserved and mapped.
        unsafe { fbcon::register(mm::phys_to_virt(info), mm::map_device) }
    };
    if let Err(message) = loader {
        puts("[FAIL] Loader framebuffer: ");
        puts(message);
        puts("\n");
    }
    if loader == Ok(true) {
        puts("[OK] Framebuffer: loader mode as /dev/fb0 and text console\n");
        // Unmasked again by `enable_mouse`.
        iron_core::pic::mask_line(1);
        fbcon::keyboard_defaults();
    } else {
        match iron_core::fb::x86::bga_find(mm::map_device, puts) {
            Some((physical, size, offset)) => match mm::map_device(physical, size) {
                Some(base) => {
                    iron_core::fb::register(iron_core::fb::Adapter {
                        base: (base + offset) as usize,
                        info: iron_core::fb::x86::info(),
                        set_graphics: iron_core::fb::x86::bga_set_graphics,
                        show_row: iron_core::fb::x86::show_row(),
                    });
                    let mode = iron_core::fb::x86::info();
                    puts(&alloc::format!(
                        "[OK] Framebuffer: QEMU/Bochs display {}x{}x32 as /dev/fb0\n",
                        mode.width,
                        mode.height
                    ));
                }
                None => puts("[FAIL] Framebuffer: cannot map video memory\n"),
            },
            None => puts("[INFO] No QEMU/Bochs display adapter: /dev/fb0 unavailable\n"),
        }
    }
    if interrupts::enable_mouse() {
        puts("[OK] PS/2 mouse on IRQ 12 as /dev/input/mice\n");
    } else {
        puts("[INFO] No PS/2 mouse answered\n");
    }
}
