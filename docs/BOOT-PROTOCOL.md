# IRON OS boot protocol

## Native path (default)

1. Firmware starts the 512-byte IRON OS boot sector at physical address 0x7C00.
2. The boot sector checks BIOS EDD/LBA support (INT 13h, AH=41h).
3. It reads the contiguous kernel payload beginning at LBA 1 into physical address 0x10000. Reads are split into 32-sector chunks so a transfer does not cross a 64 KiB DMA boundary.
4. It transfers control to 0x1000:0000, the kernel's 16-bit entry.
5. The kernel entry enables A20, loads its own GDT and enters 32-bit protected mode.
6. The 32-bit trampoline clears BSS, creates PML4/PDPT/PD tables, and temporarily identity-maps the first 4 GiB using 2 MiB pages.
7. It enables CR4.PAE, IA32_EFER.LME and CR0.PG, then far-jumps through the 64-bit code selector.
8. The 64-bit entry establishes its stack and calls the Rust `kernel_main` function.

The native image is intentionally simple: one boot sector followed by a flat kernel payload. It is not yet a partitioned install disk or a general-purpose disk/filesystem loader.

## Optional GRUB path

1. GRUB loads the ELF64 kernel through the Multiboot2 protocol.
2. The Multiboot2 header is kept near the beginning of the ELF file.
3. GRUB enters the kernel at `_start32` in 32-bit protected mode and provides the Multiboot2 magic in EAX and the information pointer in EBX.
4. IRON OS loads its own GDT, creates its own temporary paging structures and enters long mode.
5. The Rust kernel validates the Multiboot2 magic and bounds-checks the information tags before reading the memory map.

GRUB is optional. The native raw disk image does not contain GRUB and does not need it at runtime.

## Architecture scope

- CPU mode: x86-64 long mode.
- Native firmware: legacy BIOS with EDD/LBA extensions.
- GRUB protocol: Multiboot2 BIOS entry.
- Not implemented: native UEFI loader, Secure Boot, disk partition parsing, filesystem loading, signature verification, SMP startup.

## Specification material used

The implementation follows published architectural/protocol contracts. These documents are specifications, not source-code dependencies:

- Multiboot2 specification: https://www.gnu.org/software/grub/manual/multiboot2/
- Intel 64 and IA-32 Software Developer Manuals: https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html
- Rust bare-metal target documentation: https://doc.rust-lang.org/rustc/platform-support/x86_64-unknown-none.html
