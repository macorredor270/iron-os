//! x86 port I/O (`in`/`out`), shared by both x86 kernels, the Guardian and
//! the drivers in this crate.
//!
//! None of these use `options(nomem)`: a port write often tells a device to
//! read memory (a VirtIO queue notification, for example), so the compiler
//! must not move memory accesses across it.

use core::arch::asm;

/// Writes a byte to an I/O port.
///
/// # Safety
///
/// `port` must be a device register this kernel may access (ring 0); the
/// write may have arbitrary device side effects.
pub unsafe fn outb(port: u16, value: u8) {
    // SAFETY: forwarded to the caller, see `# Safety`.
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nostack, preserves_flags)) }
}

/// Writes a 16-bit word to an I/O port.
///
/// # Safety
///
/// Same as [`outb`].
pub unsafe fn outw(port: u16, value: u16) {
    // SAFETY: forwarded to the caller, see `# Safety`.
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") value, options(nostack, preserves_flags)) }
}

/// Writes a 32-bit word to an I/O port.
///
/// # Safety
///
/// Same as [`outb`].
pub unsafe fn outl(port: u16, value: u32) {
    // SAFETY: forwarded to the caller, see `# Safety`.
    unsafe {
        asm!("out dx, eax", in("dx") port, in("eax") value, options(nostack, preserves_flags))
    }
}

/// Reads a byte from an I/O port.
///
/// # Safety
///
/// `port` must be a device register this kernel may access (ring 0); reads
/// can have side effects too (they may acknowledge an interrupt or consume
/// a byte from a FIFO).
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: forwarded to the caller, see `# Safety`.
    unsafe { asm!("in al, dx", in("dx") port, out("al") value, options(nostack, preserves_flags)) };
    value
}

/// Reads a 16-bit word from an I/O port.
///
/// # Safety
///
/// Same as [`inb`].
pub unsafe fn inw(port: u16) -> u16 {
    let value: u16;
    // SAFETY: forwarded to the caller, see `# Safety`.
    unsafe { asm!("in ax, dx", in("dx") port, out("ax") value, options(nostack, preserves_flags)) };
    value
}

/// Reads a 32-bit word from an I/O port.
///
/// # Safety
///
/// Same as [`inb`].
pub unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: forwarded to the caller, see `# Safety`.
    unsafe {
        asm!("in eax, dx", in("dx") port, out("eax") value, options(nostack, preserves_flags))
    };
    value
}
