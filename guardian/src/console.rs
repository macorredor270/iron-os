//! Guardian console: COM1 (if present), the VGA text screen and the keyboard
//! through the shared `pc::x86` driver (Spanish layout by default), all
//! polled. Also the PIT-based delay and an entropy pool fed by input timing.

use core::arch::asm;
use iron_core::crypto::sha256::Sha256;

use iron_core::pc::x86;

static mut POOL: Sha256 = Sha256::new();

pub use x86::{inb, outb};

pub fn rdtsc() -> u64 {
    // SAFETY: every SSE2-era CPU has RDTSC.
    unsafe { core::arch::x86::_rdtsc() }
}

pub fn init() {
    // SAFETY: no paging in the Guardian: 0xB8000 is the text buffer.
    unsafe { x86::init(x86::vga_physical(), 0x1f) }; // white on blue
}

pub fn put(byte: u8) {
    x86::write_byte(byte);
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

/// Log output: the leading tag (`[guardian]`...) is coloured.
pub fn puts(text: &str) {
    iron_core::style::write_log(text, puts_raw);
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

pub fn put_hex_bytes(bytes: &[u8]) {
    for &byte in bytes {
        for nibble in [byte >> 4, byte & 0xf] {
            put(if nibble < 10 {
                b'0' + nibble
            } else {
                b'a' + nibble - 10
            });
        }
    }
}

/// Non-blocking read from the serial port or the keyboard.
pub fn read_byte() -> Option<u8> {
    // SAFETY: COM1 line status and data registers.
    let byte = x86::read_byte()?;
    // SAFETY: single-threaded; input timing feeds the entropy pool.
    unsafe {
        // `&mut *(&raw mut X)` is required: Rust 2024 rejects `&mut X` on a `static mut`.
        #[allow(clippy::deref_addrof)]
        let pool = &mut *(&raw mut POOL);
        pool.update(&rdtsc().to_le_bytes());
        pool.update(&[byte]);
    }
    Some(byte)
}

/// 32 bytes derived from the entropy pool (TSC at input events and now).
/// Not a certified RNG: good enough for a password salt.
pub fn random_bytes() -> [u8; 32] {
    // SAFETY: single-threaded.
    unsafe {
        // `&mut *(&raw mut X)` is required: Rust 2024 rejects `&mut X` on a `static mut`.
        #[allow(clippy::deref_addrof)]
        let pool = &mut *(&raw mut POOL);
        pool.update(&rdtsc().to_le_bytes());
        let output = pool.clone().finalize();
        pool.update(&output);
        output
    }
}

fn cmos(register: u8) -> u8 {
    // SAFETY: CMOS index and data ports; reading has no side effects.
    unsafe {
        outb(0x70, register);
        inb(0x71)
    }
}

/// RTC date and time as BCD: century, year, month, day, hour, minute.
pub fn clock() -> [u8; 6] {
    let read = || [0x32, 9, 8, 7, 4, 2].map(cmos);
    // Read until two passes agree, outside an update (register A, bit 7).
    let mut time = read();
    for _ in 0..100_000 {
        let again = read();
        if cmos(0x0a) & 0x80 == 0 && again == time {
            break;
        }
        time = again;
    }
    // Register B, bit 2: the RTC counts in binary.
    if cmos(0x0b) & 0x04 != 0 {
        time = time.map(|value| ((value / 10) << 4) | (value % 10));
    }
    time
}

/// Busy-waits `ms` milliseconds with PIT channel 2 (no interrupts needed).
pub fn sleep_ms(ms: u32) {
    const COUNT: u16 = 1193; // ~1 ms at 1.193182 MHz
    for _ in 0..ms {
        // SAFETY: PIT channel 2 gated through port 0x61; speaker kept off.
        unsafe {
            outb(0x61, (inb(0x61) & 0xfd) & 0xfe);
            outb(0x43, 0xb0);
            outb(0x42, COUNT as u8);
            outb(0x42, (COUNT >> 8) as u8);
            let gate = inb(0x61) & 0xfc;
            outb(0x61, gate | 1);
            let mut spins = 10_000_000u32;
            while inb(0x61) & 0x20 == 0 && spins != 0 {
                spins -= 1;
            }
        }
    }
}

/// `Console` adapter so the shared line editor can be used.
pub struct Screen;

impl iron_core::Console for Screen {
    fn write_byte(&mut self, byte: u8) {
        put(byte);
    }
    fn read_byte(&mut self) -> Option<u8> {
        read_byte()
    }
    fn halt(&mut self) -> ! {
        loop {
            // SAFETY: stop for good.
            unsafe { asm!("cli; hlt", options(nomem, nostack)) };
        }
    }
}
