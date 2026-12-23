//! IRON OS UEFI loader: `\EFI\BOOT\BOOTX64.EFI` (or `BOOTAA64.EFI`) reads
//! `\iron\iron.elf` from its own volume and enters it the way the kernel
//! already expects. Secure Boot is not supported (the image is unsigned).
#![cfg_attr(not(test), no_std, no_main)]
#![cfg_attr(test, allow(dead_code))]

mod elf;
#[cfg(target_arch = "x86_64")]
mod multiboot2;

#[cfg(not(test))]
mod efi;
#[cfg(not(test))]
mod loader;
#[cfg(all(windows, not(test)))]
mod mem;
