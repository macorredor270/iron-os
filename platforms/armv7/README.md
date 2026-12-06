# IRON OS ARMv7 bring-up

Separate freestanding AArch32 kernel image.

- Target: `armv7a-none-eabi`
- Initial machine: QEMU `virt` with a 32-bit Cortex-A15 CPU (once QEMU ARM is available)
- UART: PL011 at `0x09000000`
- Link address: `0x40010000`

Build: `./build.sh`
Run in QEMU: `./run-qemu.sh` (requires `qemu-system-arm`)

This is not yet a Raspberry Pi image. Raspberry Pi 2 and older models need individual boot firmware, peripheral and interrupt-controller support. Later Raspberry Pi models generally have AArch64-capable CPUs but may also run a 32-bit system where firmware permits it.

**Estado: congelada.** Sólo se mantiene el arranque (QEMU `virt`, MMU identity, terminal serie). No recibe funciones nuevas; ver `docs/PLAN.md`.
