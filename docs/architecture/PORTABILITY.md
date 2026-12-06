# IRON64 portability and platform architecture

IRON64 is a multi-architecture operating system project. The project name is retained; it does not imply x86-64-only support.

## Supported architecture families

| Target | ABI / execution mode | Initial boot path | Kernel status |
|---|---|---|---|
| x86 32-bit | protected mode, i686 + SSE2 baseline | GRUB Multiboot2 | separate kernel builds and boots in QEMU |
| x86-64 | long mode | native BIOS loader / GRUB Multiboot2 | existing bootstrap |
| ARMv7 32-bit | AArch32, platform-specific exception level | QEMU `virt` initially; board firmware / U-Boot later | separate kernel builds; runtime test pending |
| AArch64 | AArch64, EL1 target | QEMU `virt` initially; board firmware / U-Boot / UEFI later | separate kernel builds; runtime test pending |

## Shared system, separate machine-dependent layer

Implemented shared, architecture-neutral components in `crates/kernel-core`:
- byte-console contract and terminal command interpreter;
- SHA-256 implementation and bounded SSH packet framing (not a complete SSH stack);
- freestanding memory intrinsics;
- checked physical-memory region types and memory-map queries.

Planned shared interfaces, not yet implemented:
- VFS and filesystem interfaces;
- process and capability model;
- package format and service manager;
- networking API and full SSH transport/authentication/key exchange.

Architecture-specific components:
- boot and firmware handoff;
- CPU initialization, exception vectors and interrupt controllers;
- page tables, MMU and physical memory discovery;
- context switching, atomics and timer sources;
- device drivers and DMA/IOMMU support.

## Raspberry Pi policy

Do not treat all Raspberry Pi boards as one target. The firmware, boot chain, memory map, interrupt controller, UART, storage and peripheral topology vary by generation and model. Board support must be explicit and tested per model. Initial ARM bring-up should target a documented QEMU `virt` machine and then a selected Raspberry Pi model. Never claim Pi 3/4/5 support merely because AArch64 compiles.

## Compatibility policy

- Build a separate image per architecture and board profile.
- Detect CPU features at boot and never execute unsupported instructions.
- Use conservative baselines, then optional optimized implementations selected at runtime.
- Keep firmware-specific code behind narrow interfaces.
- Maintain reproducible build metadata and test each image in emulation and on real hardware.
- A bootable image is not equivalent to a fully supported device; publish a tested hardware matrix.

## Current status

The shared `iron64-kernel-core` crate is now used by all four kernel targets. It provides the same terminal interpreter, SHA-256 and SSH framing tests, plus checked architecture-neutral physical-memory region types. The x86-64 BIOS/GRUB paths and x86 32-bit GRUB path boot in QEMU. AArch64 and ARMv7 images compile and use the shared terminal, but their runtime boot has not yet been tested because the ARM QEMU system emulator is not installed. Raspberry Pi board support, a physical-page allocator, virtual-memory manager, interrupt/exception handling and UEFI remain unimplemented.
