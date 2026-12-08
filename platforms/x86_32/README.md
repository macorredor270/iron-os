# IRON OS x86 32-bit

i686 protected-mode kernel with two boot paths:

- **Native:** IRON OS's own BIOS boot sector (`platforms/x86_64/boot/mbr.asm`) loads the image into a temporary buffer, collects the BIOS E820 memory map, bounce-copies the kernel to `0x100000` (1 MiB) and enters 32-bit protected mode before jumping to `_start32`. Output: `build/x86_32/iron-x86-32.img`.
- **Multiboot2:** any Multiboot2 loader can boot `iron-x86-32.elf`. `./build.sh --grub` builds a GRUB ISO for local compatibility tests only; it is not a release artifact.

Details:

- Rust target: `i686-unknown-linux-gnu`, linked freestanding with `rust-lld` and `-nostdlib` (no Linux syscalls, libc or runtime).
- Link address: `0x00100000`; image, BSS and stack must end below `0x400000` (checked by `build.sh`).
- Requires SSE2 (Pentium 4 / Athlon 64 / Atom or newer). Older CPUs get a message on COM1 and halt.
- Serial console: COM1.

Build: `./build.sh` · Test: `./test-qemu.sh` (requires `qemu-system-x86_64`).
