/// COM1 (when present) plus the VGA text screen and the keyboard: the
/// kernel console on a real PC. Shared implementation in
/// `iron_core::pc::x86`.
pub fn init() {
    // SAFETY: the low 2 MiB (with 0xB8000) stay mapped for the kernel's life.
    unsafe { iron_core::pc::x86::init(iron_core::pc::x86::vga_physical(), 0x07) };
}

pub fn write_byte(byte: u8) {
    iron_core::pc::x86::write_byte(byte);
    crate::fbcon::feed(byte);
}

pub fn read_byte() -> Option<u8> {
    iron_core::pc::x86::read_byte()
}

/// Writes text as is (`\n` becomes `\r\n`).
pub fn write_raw(text: &str) {
    for byte in text.bytes() {
        if byte == b'\n' {
            write_byte(b'\r');
        }
        write_byte(byte);
    }
}

/// Kernel log output: the leading tag (`[OK]`, `[FAIL]`...) is coloured.
pub fn write_str(text: &str) {
    iron_core::style::write_log(text, write_raw);
}

pub fn write_hex32(value: u32) {
    write_str("0x");
    for shift in (0..8).rev() {
        let digit = ((value >> (shift * 4)) & 0xF) as u8;
        write_byte(if digit < 10 {
            b'0' + digit
        } else {
            b'A' + digit - 10
        });
    }
}

pub fn write_hex64(value: u64) {
    write_str("0x");
    for shift in (0..16).rev() {
        let digit = ((value >> (shift * 4)) & 0xF) as u8;
        write_byte(if digit < 10 {
            b'0' + digit
        } else {
            b'A' + digit - 10
        });
    }
}

pub fn write_dec(mut value: u64) {
    let mut buffer = [0u8; 20];
    let mut cursor = buffer.len();

    if value == 0 {
        write_byte(b'0');
        return;
    }

    while value != 0 {
        cursor -= 1;
        buffer[cursor] = b'0' + (value % 10) as u8;
        value /= 10;
    }

    for byte in &buffer[cursor..] {
        write_byte(*byte);
    }
}
