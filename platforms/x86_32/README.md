# IRON64 x86 32-bit

i686 protected-mode kernel with two boot paths:

- **Native:** IRON64's own BIOS boot sector (`boot/mbr.asm`) loads the image at `0x10000`; the `.boot16` trampoline enables A20, loads the GDT and enters protected mode. Output: `build/x86_32/iron64-x86-32.img`.
- **Multiboot2:** any Multiboot2 loader can boot `iron64-x86-32.elf`. `./build.sh --grub` builds a GRUB ISO for local compatibility tests only; it is not a release artifact.

Details:

- Rust target: `i686-unknown-linux-gnu`, linked freestanding with `rust-lld` and `-nostdlib` (no Linux syscalls, libc or runtime).
- Link address: `0x10000`; image, BSS and stack must end below `0x80000` (checked by `build.sh`).
- Requires SSE2 (Pentium 4 / Athlon 64 / Atom or newer). Older CPUs get a message on COM1 and halt.
- Serial console: COM1.

Build: `./build.sh` · Test: `./test-qemu.sh` (requires `qemu-system-x86_64`).
