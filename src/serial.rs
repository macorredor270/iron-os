const COM1: u16 = 0x3F8;

#[inline(always)]
unsafe fn outb(port: u16, value: u8) {
    // Port I/O is limited to the legacy/emulated COM1 UART.
    unsafe {
        core::arch::asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

#[inline(always)]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    unsafe {
        core::arch::asm!(
            "in al, dx",
            in("dx") port,
            out("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

pub fn init() {
    unsafe {
        outb(COM1 + 1, 0x00); // Disable UART interrupts.
        outb(COM1 + 3, 0x80); // Enable divisor latch.
        outb(COM1, 0x01); // 115200 baud.
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x03); // 8-N-1.
        outb(COM1 + 2, 0xC7); // Enable and clear FIFO.
        outb(COM1 + 4, 0x0B); // DTR, RTS, OUT2.
    }
}

pub fn write_byte(byte: u8) {
    unsafe {
        // Bound the wait: a missing UART must never deadlock early boot.
        for _ in 0..1_000_000 {
            if inb(COM1 + 5) & 0x20 != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        outb(COM1, byte);
    }
}

pub fn read_byte() -> Option<u8> {
    unsafe {
        if inb(COM1 + 5) & 0x01 != 0 {
            Some(inb(COM1))
        } else {
            None
        }
    }
}

pub fn write_str(text: &str) {
    for byte in text.bytes() {
        if byte == b'\n' {
            write_byte(b'\r');
        }
        write_byte(byte);
    }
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
