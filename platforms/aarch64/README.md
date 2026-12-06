# IRON OS AArch64 bring-up

This is a separate freestanding kernel image for AArch64. It is intentionally not linked into the x86-64 kernel.

- Target: `aarch64-unknown-none`
- Initial machine: QEMU `virt`, Cortex-A72
- UART: PL011 at `0x09000000`
- Link address: `0x40080000`

Build: `./build.sh`
Run: `./run-qemu.sh` (requires `qemu-system-aarch64`)

This is an architecture bring-up image, not Raspberry Pi support. Raspberry Pi boot firmware, DTB, GPIO/UART and interrupt-controller support must be implemented and validated per board generation.
