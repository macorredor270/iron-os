//! The kernel log under the name the shared drivers use, for the platforms
//! whose console is `crate::puts`.

use alloc::format;

pub fn write_str(text: &str) {
    crate::puts(text);
}

pub fn write_dec(value: u64) {
    crate::puts(&format!("{value}"));
}

pub fn write_hex64(value: u64) {
    crate::puts(&format!("{value:#018x}"));
}
