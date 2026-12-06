//! Guardian console: COM1 and the VGA text screen for output, COM1 and the
//! PS/2 keyboard for input (both polled; the Guardian runs with interrupts
//! off). Also the PIT-based delay and an entropy pool fed by input timing.

use core::arch::asm;
use iron64_kernel_core::crypto::sha256::Sha256;

const COM1: u16 = 0x3f8;
const VGA: usize = 0xb8000;
const COLUMNS: usize = 80;
const ROWS: usize = 25;
const ATTRIBUTE: u16 = 0x1f00; // white on blue: unmistakably the Guardian

static mut ROW: usize = 0;
static mut COLUMN: usize = 0;
static mut SHIFT: bool = false;
static mut POOL: Sha256 = Sha256::new();

pub unsafe fn outb(port: u16, value: u8) {
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags))
    };
}

pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags))
    };
    value
}

pub fn rdtsc() -> u64 {
    // SAFETY: every SSE2-era CPU has RDTSC.
    unsafe { core::arch::x86::_rdtsc() }
}

pub fn init() {
    // SAFETY: standard 16550 setup (115200 8N1, FIFO) and VGA text memory.
    unsafe {
        outb(COM1 + 1, 0);
        outb(COM1 + 3, 0x80);
        outb(COM1, 1);
        outb(COM1 + 1, 0);
        outb(COM1 + 3, 3);
        outb(COM1 + 2, 0xc7);
        outb(COM1 + 4, 0x0b);
        let screen = VGA as *mut u16;
        for index in 0..COLUMNS * ROWS {
            screen.add(index).write_volatile(ATTRIBUTE | b' ' as u16);
        }
        ROW = 0;
        COLUMN = 0;
    }
}

fn serial_put(byte: u8) {
    // SAFETY: COM1 registers.
    unsafe {
        let mut spins = 100_000u32;
        while inb(COM1 + 5) & 0x20 == 0 && spins != 0 {
            spins -= 1;
            core::hint::spin_loop();
        }
        if spins != 0 {
            outb(COM1, byte);
        }
    }
}

fn vga_put(byte: u8) {
    // SAFETY: single-threaded; the VGA text buffer is always mapped (no paging).
    unsafe {
        let screen = VGA as *mut u16;
        match byte {
            b'\n' => {
                COLUMN = 0;
                ROW += 1;
            }
            b'\r' => COLUMN = 0,
            0x08 => COLUMN = COLUMN.saturating_sub(1),
            0x80..=0xbf => return, // UTF-8 continuation: shown once as '?'
            byte => {
                let glyph = if byte >= 0x80 { b'?' } else { byte };
                screen
                    .add(ROW * COLUMNS + COLUMN)
                    .write_volatile(ATTRIBUTE | glyph as u16);
                COLUMN += 1;
                if COLUMN == COLUMNS {
                    COLUMN = 0;
                    ROW += 1;
                }
            }
        }
        if ROW == ROWS {
            for index in 0..COLUMNS * (ROWS - 1) {
                screen
                    .add(index)
                    .write_volatile(screen.add(index + COLUMNS).read_volatile());
            }
            for index in COLUMNS * (ROWS - 1)..COLUMNS * ROWS {
                screen.add(index).write_volatile(ATTRIBUTE | b' ' as u16);
            }
            ROW = ROWS - 1;
        }
    }
}

pub fn put(byte: u8) {
    serial_put(byte);
    vga_put(byte);
}

pub fn puts(text: &str) {
    for byte in text.bytes() {
        if byte == b'\n' {
            put(b'\r');
        }
        put(byte);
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

/// US layout, scancode set 1, make codes 0x00-0x39.
const NORMAL: &[u8; 58] =
    b"\0\x1b1234567890-=\x08\tqwertyuiop[]\r\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
const SHIFTED: &[u8; 58] =
    b"\0\x1b!@#$%^&*()_+\x08\tQWERTYUIOP{}\r\0ASDFGHJKL:\"~\0|ZXCVBNM<>?\0*\0 ";

fn keyboard_byte() -> Option<u8> {
    // SAFETY: PS/2 controller status and data ports.
    unsafe {
        let status = inb(0x64);
        if status & 1 == 0 || status & 0x20 != 0 {
            return None;
        }
        let code = inb(0x60);
        match code {
            0x2a | 0x36 => SHIFT = true,
            0xaa | 0xb6 => SHIFT = false,
            code if (code as usize) < NORMAL.len() => {
                let table = if SHIFT { SHIFTED } else { NORMAL };
                let byte = table[code as usize];
                if byte != 0 {
                    return Some(byte);
                }
            }
            _ => {}
        }
        None
    }
}

/// Non-blocking read from the serial port or the keyboard.
pub fn read_byte() -> Option<u8> {
    // SAFETY: COM1 line status and data registers.
    let byte = unsafe { (inb(COM1 + 5) & 1 != 0).then(|| inb(COM1)) }.or_else(keyboard_byte)?;
    // SAFETY: single-threaded; input timing feeds the entropy pool.
    unsafe {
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
        let pool = &mut *(&raw mut POOL);
        pool.update(&rdtsc().to_le_bytes());
        let output = pool.clone().finalize();
        pool.update(&output);
        output
    }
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

impl iron64_kernel_core::Console for Screen {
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
