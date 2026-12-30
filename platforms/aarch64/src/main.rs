#![no_std]
#![no_main]
extern crate alloc;

use core::arch::{asm, global_asm};
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};
use iron_core::MemoryInfo;

#[path = "../../shared/disk.rs"]
mod disk;
mod interrupts;
mod mm;
mod threads;
mod user;
use core::ptr::{read_volatile, write_volatile};
use disk::{block, block_cache, virtio_blk};

global_asm!(
    r#"
    .section .text.boot, "ax"
    .global _start
    .type _start, %function
_start:
    msr daifset, #0xf
    // Firmware that follows the Linux boot protocol passes the DTB in x0;
    // keep it in a callee-saved register (eret preserves it).
    mov x19, x0
    // Only the boot CPU continues; secondary cores are parked until SMP exists.
    mrs x0, mpidr_el1
    and x0, x0, #0xff
    cbnz x0, .Lpark
    // QEMU virt and many firmware paths enter at EL2. Normalize to EL1h.
    // EL3 entry is not supported yet and is parked explicitly.
    mrs x0, CurrentEL
    cmp x0, #0xc
    b.eq .Lpark
    cmp x0, #0x8
    b.ne .Lel1_entry
    mov x0, #0x80000000          // HCR_EL2.RW: EL1 is AArch64
    msr hcr_el2, x0
    mov x0, #0x3
    msr cnthctl_el2, x0
    msr cntvoff_el2, xzr
    mov x0, #0x33ff              // CPTR_EL2: do not trap FP/SIMD to EL2
    msr cptr_el2, x0
    adr x0, .Lel1_entry
    msr elr_el2, x0
    mov x0, #0x3c5
    msr spsr_el2, x0
    eret
.Lel1_entry:
    // Known SCTLR_EL1: MMU, caches and alignment checks off, little endian.
    ldr x0, =0x30d00800
    msr sctlr_el1, x0
    // Rust emits FP/SIMD instructions; CPACR_EL1.FPEN=0b11 stops them trapping.
    mov x0, #(3 << 20)
    msr cpacr_el1, x0
    isb
    ldr x0, =__stack_top
    mov sp, x0
    ldr x0, =__bss_start
    ldr x1, =__bss_end
1:
    cmp x0, x1
    b.hs 2f
    str xzr, [x0], #8
    b 1b
2:
    // Identity map with the MMU on. With stage 1 disabled every data access
    // is Device-nGnRnE, where the unaligned accesses LLVM emits would fault.
    // QEMU virt layout: 0-1 GiB devices (PL011, GIC), 1-4 GiB RAM.
    // 4 KiB granule, 39-bit VA (T0SZ=25): the walk starts at level 1 and every
    // entry is a 1 GiB block.
    adrp x0, iron_l1_table
    add x0, x0, :lo12:iron_l1_table
    ldr x1, =0x0060000000000401  // 0 GiB: AttrIdx0 Device, AF, UXN|PXN
    str x1, [x0, #0]
    ldr x1, =0x0000000040000705  // 1 GiB: AttrIdx1 Normal, inner shareable, AF
    str x1, [x0, #8]
    ldr x1, =0x0000000080000705
    str x1, [x0, #16]
    ldr x1, =0x00000000c0000705
    str x1, [x0, #24]
    ldr x1, =0xff00              // MAIR: attr0 Device-nGnRnE, attr1 Normal WB
    msr mair_el1, x1
    // TCR: T0SZ=25, inner/outer WB-WA walks, inner shareable, TG0=4K,
    // EPD1 (no TTBR1 walks), IPS=36 bits.
    ldr x1, =0x0000000100803519
    msr tcr_el1, x1
    msr ttbr0_el1, x0
    dsb ish
    tlbi vmalle1
    dsb ish
    isb
    mrs x1, sctlr_el1
    ldr x2, =0x1005              // M | C | I
    orr x1, x1, x2
    bic x1, x1, #0x2             // A: alignment checks off
    msr sctlr_el1, x1
    isb
    mov x0, x19
    bl iron_aarch64_main
.Lpark:
    wfe
    b .Lpark

    .section .bss.mmu, "aw", %nobits
    .balign 4096
iron_l1_table:
    .space 4096
"#
);

static INTERRUPTS_READY: AtomicBool = AtomicBool::new(false);

const PL011_PHYSICAL: usize = 0x0900_0000;
/// PL011 base: the boot identity mapping first, then an upper-half device
/// mapping (the lower half belongs to user processes).
static PL011_BASE: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(PL011_PHYSICAL);
const UART_DR: usize = 0x00;
const UART_FR: usize = 0x18;
const UART_IBRD: usize = 0x24;
const UART_FBRD: usize = 0x28;
const UART_LCRH: usize = 0x2c;
const UART_CR: usize = 0x30;
const UART_IMSC: usize = 0x38;
const UART_ICR: usize = 0x44;
/// Receive and receive-timeout interrupts.
const UART_RX_INTERRUPTS: u32 = (1 << 4) | (1 << 6);
/// Console input arrives by interrupts through the TTY (else: polling).
static CONSOLE_IRQ: AtomicBool = AtomicBool::new(false);

/// UART interrupt: drain the receive FIFO into the TTY.
pub fn uart_interrupt() {
    let mut bytes = [0u8; 64];
    let mut count = 0;
    // SAFETY: PL011 registers. Clear first, then drain: a byte arriving
    // after the clear raises the interrupt again instead of being stranded
    // in the FIFO (QEMU signals RX only when the FIFO becomes non-empty).
    unsafe {
        mmio_write(UART_ICR, UART_RX_INTERRUPTS);
        while mmio_read(UART_FR) & (1 << 4) == 0 {
            if count == bytes.len() {
                iron_core::tty::input(&bytes);
                count = 0;
            }
            bytes[count] = mmio_read(UART_DR) as u8;
            count += 1;
        }
    }
    iron_core::tty::input(&bytes[..count]);
}

fn console_output(bytes: &[u8]) {
    for &byte in bytes {
        put_byte(byte);
    }
}

#[inline(always)]
unsafe fn mmio_write(register: usize, value: u32) {
    let address = PL011_BASE.load(Ordering::Relaxed) + register;
    // SAFETY: the caller of this unsafe fn guarantees `address` is a mapped, 4-byte-aligned
    // PL011 register.
    unsafe { write_volatile(address as *mut u32, value) };
}

#[inline(always)]
unsafe fn mmio_read(register: usize) -> u32 {
    let address = PL011_BASE.load(Ordering::Relaxed) + register;
    // SAFETY: the caller of this unsafe fn guarantees `address` is a mapped, 4-byte-aligned
    // PL011 register.
    unsafe { read_volatile(address as *const u32) }
}

fn uart_init() {
    // SAFETY: the PL011 UART registers are device memory at the board's fixed base, accessible
    // by the kernel; offsets are valid PL011 registers.
    unsafe {
        mmio_write(UART_CR, 0);
        mmio_write(UART_IBRD, 13);
        mmio_write(UART_FBRD, 1);
        mmio_write(UART_LCRH, (1 << 4) | (3 << 5));
        mmio_write(UART_IMSC, 0);
        mmio_write(UART_CR, (1 << 0) | (1 << 8) | (1 << 9));
    }
}

pub(crate) fn put_byte(byte: u8) {
    // SAFETY: the PL011 UART registers are device memory at the board's fixed base, accessible
    // by the kernel; offsets are valid PL011 registers.
    unsafe {
        let mut spins = 100_000u32;
        while mmio_read(UART_FR) & (1 << 5) != 0 && spins != 0 {
            spins -= 1;
            core::hint::spin_loop();
        }
        if spins != 0 {
            mmio_write(UART_DR, byte as u32);
        }
    }
}

pub fn read_byte() -> Option<u8> {
    // SAFETY: PL011 registers.
    unsafe {
        if mmio_read(UART_FR) & (1 << 4) == 0 {
            Some(mmio_read(UART_DR) as u8)
        } else {
            None
        }
    }
}

/// Writes text as is (`\n` becomes `\r\n`).
pub fn puts_raw(text: &str) {
    for byte in text.bytes() {
        if byte == b'\n' {
            put_byte(b'\r');
        }
        put_byte(byte);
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
        put_byte(if digit < 10 {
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
        put_byte(digit);
    }
}

/// CPU model from MIDR_EL1 (implementer and part number).
fn cpu_name() -> &'static str {
    let midr: u64;
    // SAFETY: MIDR_EL1 is readable at EL1.
    unsafe { asm!("mrs {}, midr_el1", out(reg) midr, options(nomem, nostack)) };
    let implementer = (midr >> 24) & 0xff;
    let part = (midr >> 4) & 0xfff;
    match (implementer, part) {
        (0x41, 0xd03) => "ARM Cortex-A53",
        (0x41, 0xd04) => "ARM Cortex-A35",
        (0x41, 0xd05) => "ARM Cortex-A55",
        (0x41, 0xd07) => "ARM Cortex-A57",
        (0x41, 0xd08) => "ARM Cortex-A72",
        (0x41, 0xd09) => "ARM Cortex-A73",
        (0x41, 0xd0a) => "ARM Cortex-A75",
        (0x41, 0xd0b) => "ARM Cortex-A76",
        (0x41, 0xd0c) => "ARM Neoverse N1",
        (0x41, 0xd0d) => "ARM Cortex-A77",
        (0x41, 0xd40) => "ARM Neoverse V1",
        (0x41, 0xd41) => "ARM Cortex-A78",
        (0x41, 0xd49) => "ARM Neoverse N2",
        (0x41, 0xd4f) => "ARM Neoverse V2",
        (0x41, _) => "ARM Cortex (unknown part)",
        (0xc0, _) => "Ampere",
        (0x61, _) => "Apple",
        (0x51, _) => "Qualcomm",
        _ => "AArch64 CPU",
    }
}

struct Arm64Console;

impl iron_core::Console for Arm64Console {
    fn write_byte(&mut self, byte: u8) {
        put_byte(byte);
    }
    fn read_byte(&mut self) -> Option<u8> {
        if CONSOLE_IRQ.load(Ordering::Acquire) {
            return iron_core::tty::read_raw_byte();
        }
        read_byte()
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
                    puts("Usage: fault pf|ud|bp\n");
                }
                true
            }
            _ => disk::command(command),
        }
    }
    fn system_info(&mut self) -> iron_core::SystemInfo {
        let mut info = iron_core::SystemInfo::new(
            cpu_name(),
            "firmware + Device Tree",
            "serial (PL011)",
            false,
        );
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

fn halt() -> ! {
    loop {
        // SAFETY: wfe/wfi only idle the core; no memory or stack is touched.
        unsafe {
            core::arch::asm!("wfe", options(nomem, nostack));
        }
    }
}

struct Arm64Memory;

impl iron_core::memtest::PhysicalMemory for Arm64Memory {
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

/// Runs the built-in Linux test programs from `/bin`: one exits with 42, the
/// other is killed by its NULL dereference while the kernel keeps running.
fn user_self_test() {
    let free_before = mm::free_frame_bytes();
    let pipe_ok = iron_core::pipe::self_test().is_ok();
    let hello =
        iron_core::process::run_path("/bin/hello", &["hello"], iron_core::vfs::ROOT).unwrap_or(-1);
    let crash =
        iron_core::process::run_path("/bin/crash", &["crash"], iron_core::vfs::ROOT).unwrap_or(-1);
    iron_core::sched::yield_now();
    let leaked = free_before.saturating_sub(mm::free_frame_bytes());
    if pipe_ok && hello == 42 && crash == 139 && leaked == 0 {
        puts(
            "[OK] User mode self-test passed (ELF load, EL0, syscalls, pipes, fault isolation, no leaks)\n",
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
extern "C" fn iron_aarch64_main(dtb_register: u64) -> ! {
    uart_init();
    iron_core::style::write_header("0.1.0", "AArch64", puts_raw);
    puts("[OK] ARM 64-bit entry reached\n");
    puts("[OK] PL011 UART initialized\n");
    puts("[INFO] QEMU virt bring-up target; Raspberry Pi board support is separate\n");

    match mm::init(dtb_register) {
        Ok(()) => {
            let psci: &[&[u8]] = &[b"arm,psci-1.0", b"arm,psci-0.2", b"arm,psci"];
            if let Some(tree) = mm::device_tree()
                && let Ok(Some(method)) = tree.node_property(psci, b"method")
            {
                iron_core::power::set_psci_method(method);
            }
            match mm::map_device(PL011_PHYSICAL as u64, 0x1000) {
                Some(base) => PL011_BASE.store(base as usize, Ordering::Release),
                None => puts("[FAIL] Cannot map the UART in the upper half\n"),
            }
            if iron_core::memtest::frames(&Arm64Memory)
                && iron_core::memtest::heap(&mm::HEAP, 2 * 1024 * 1024)
            {
                puts("[OK] Memory self-test passed (frames, HHDM, page mapper, heap)\n");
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
            iron_core::tty::init(console_output);
            match interrupts::enable_console_interrupts() {
                Ok(id) => {
                    // SAFETY: PL011 interrupt mask register.
                    unsafe { mmio_write(UART_IMSC, UART_RX_INTERRUPTS) };
                    CONSOLE_IRQ.store(true, Ordering::Release);
                    puts("[OK] Console input by interrupts (UART, GIC interrupt ");
                    put_dec(id as u64);
                    puts(") through the TTY\n");
                }
                Err(message) => {
                    puts("[WARN] Console input stays polled: ");
                    puts(message);
                    puts("\n");
                }
            }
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
        }
        Err(message) => {
            puts("[FAIL] Interrupts disabled: ");
            puts(message);
            puts("\n");
        }
    }

    if INTERRUPTS_READY.load(Ordering::Acquire) {
        disk::init(puts);
        disk::start();
        user_self_test();
    }

    if INTERRUPTS_READY.load(Ordering::Acquire) {
        start_network();
        if DESKTOP_REQUESTED.load(Ordering::Acquire) {
            iron_core::fb::run_desktop(puts);
        }
    }

    puts("[READY] AArch64 bootstrap online\n");
    let mut console = Arm64Console;
    iron_core::terminal::run(&mut console, "0.1.0", "aarch64")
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

/// H10: VirtIO-MMIO entropy and network devices on QEMU `virt`
/// (`virtio-rng-device`, `virtio-net-device`) and the network thread.
/// QEMU boot option `opt/iron/desktop` (fw_cfg) was given.
static DESKTOP_REQUESTED: AtomicBool = AtomicBool::new(false);

fn start_network() {
    const PL031: u64 = 0x0901_0000;
    match mm::map_device(PL031, 0x1000)
        .and_then(|base| iron_core::rtc::pl031_seconds(base as usize))
    {
        Some(seconds) => {
            iron_core::rtc::set(seconds, interrupts::uptime_ns());
            puts("[OK] Wall clock from the PL031 RTC (CLOCK_REALTIME)\n");
        }
        None => puts("[INFO] No PL031 RTC: CLOCK_REALTIME unavailable\n"),
    }
    const VIRTIO_MMIO: u64 = 0x0a00_0000;
    const SLOTS: usize = 32;
    let Some(base) = mm::map_device(VIRTIO_MMIO, (SLOTS * 0x200) as u64) else {
        puts("[FAIL] Cannot map the VirtIO-MMIO window\n");
        return;
    };
    let slots: [usize; SLOTS] = core::array::from_fn(|i| base as usize + i * 0x200);
    let hal = iron_core::virtio::DmaHal {
        allocate_frame: mm::allocate_frame,
        allocate_contiguous: mm::allocate_contiguous,
        phys_to_virt: mm::phys_to_virt,
    };
    // B7: ramfb framebuffer (fw_cfg at 0x09020000) and a VirtIO mouse.
    const FW_CFG: u64 = 0x0902_0000;
    let fw_cfg = mm::map_device(FW_CFG, 0x1000);
    if let Some(b) = fw_cfg {
        DESKTOP_REQUESTED.store(
            iron_core::fb::ramfb::fw_cfg_has_file(b as usize, iron_core::fb::DESKTOP_OPTION),
            Ordering::Release,
        );
    }
    match fw_cfg
        .ok_or("cannot map fw_cfg")
        .and_then(|b| iron_core::fb::ramfb::init(b as usize, hal, puts))
    {
        Ok((base, info)) => {
            iron_core::fb::register(iron_core::fb::Adapter {
                base,
                info,
                set_graphics: iron_core::fb::ramfb::set_graphics,
                show_row: None,
            });
            puts(&alloc::format!(
                "[OK] Framebuffer: QEMU ramfb {}x{}x32 as /dev/fb0\n",
                info.width,
                info.height
            ));
        }
        Err(message) => {
            puts("[INFO] No framebuffer: ");
            puts(message);
            puts("\n");
        }
    }
    let mut inputs = 0;
    for &b in slots
        .iter()
        .filter(|&&b| iron_core::virtio::Transport::mmio_device_id(b) == Some(18))
    {
        use iron_core::fb::virtio_input::{self, Kind};
        match virtio_input::init(iron_core::virtio::Transport::Mmio { base: b }, hal) {
            Ok(kind) => {
                inputs += 1;
                puts(match kind {
                    Kind::Mouse => "[OK] VirtIO mouse as /dev/input/mice\n",
                    Kind::Keyboard => "[OK] VirtIO keyboard as console input\n",
                });
            }
            Err(message) => {
                puts("[INFO] VirtIO input device skipped: ");
                puts(message);
                puts("\n");
            }
        }
    }
    if inputs == 0 {
        puts("[INFO] No VirtIO mouse: /dev/input/mice unavailable\n");
    } else {
        iron_core::sched::spawn("input", iron_core::fb::virtio_input::thread_main, 0);
    }
    // The slots are mapped virtual addresses; the Device Tree speaks the
    // physical window, so translate the offset back before looking the node up.
    let net_irq = slots
        .iter()
        .copied()
        .find(|&slot| iron_core::virtio::Transport::mmio_device_id(slot) == Some(1))
        .and_then(|slot| {
            let physical = VIRTIO_MMIO + slot as u64 - base;
            mm::device_tree()
                .and_then(|tree| tree.interrupts_at(b"virtio,mmio", physical).ok())
                .flatten()
        });
    iron_core::net::start_mmio(
        &slots,
        iron_core::virtio::DmaHal {
            allocate_frame: mm::allocate_frame,
            allocate_contiguous: mm::allocate_contiguous,
            phys_to_virt: mm::phys_to_virt,
        },
        interrupts::uptime_ms,
        puts,
    );
    // Route the interrupt only once the driver owns the device: the SPI may
    // already be pending, and the handler must be able to acknowledge it.
    match net_irq.map(interrupts::enable_network_irq) {
        Some(Ok(())) => {
            iron_core::net::set_irq_rearm(interrupts::rearm_network);
            iron_core::net::mark_irq_enabled();
            puts("[OK] Network interrupts enabled (GIC SPI)\n");
        }
        Some(Err(message)) => {
            puts("[INFO] Network interrupts unavailable: ");
            puts(message);
            puts("\n");
        }
        None => puts("[INFO] Network device without an interrupt: polling\n"),
    }
}
