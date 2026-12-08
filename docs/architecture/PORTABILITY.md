# IRON OS portability and platform architecture

IRON OS is a multi-architecture operating system project. The project name is retained; it does not imply x86-64-only support.

## Active and frozen targets

| Target | ABI / execution mode | Boot path exercised by the repository | Scope |
|---|---|---|---|
| x86 32-bit | protected mode, i686 + SSE2 baseline | native BIOS MBR and GRUB Multiboot2 | active kernel; current QEMU user/process tests |
| x86-64 | long mode | native BIOS MBR, GRUB Multiboot2 and Guardian | active kernel; current QEMU user/process tests |
| AArch64 | AArch64 EL1, entered from EL2 where needed | QEMU `virt` `-kernel` with DTB | active kernel; shared user/process implementation and QEMU test cases |
| ARMv7 32-bit | AArch32 | QEMU `virt` `-kernel` | frozen bring-up only: boot and serial terminal, no new features or Linux process ABI target |

A test case being present in a script is not proof that it was executed on every development host. In particular, the home development server used for the current work does not have `qemu-system-aarch64` installed; AArch64 builds can be checked there, but ARM runtime cases must run in CI or on a machine with the ARM system emulator.

## Shared system, separate machine-dependent layer

Implemented shared, architecture-neutral components in `crates/iron-core` include:
- byte-console contract and terminal command interpreter;
- SHA-256, HMAC and PBKDF2 primitives;
- bounded SSH packet framing (not a complete SSH stack, key exchange or transport);
- freestanding memory intrinsics;
- checked physical-memory region types and memory-map queries;
- ELF loading, process metadata, syscall semantics, VFS, file descriptors, pipes and TTY logic.

Still planned or incomplete:
- advanced signals (`SA_SIGINFO`, alternate stacks, thread-directed delivery);
- dynamic ELF loading (relocations, TLS, `DT_NEEDED`, glibc) beyond the initial `PT_INTERP` handoff;
- shared address spaces, POSIX threads and shared futexes;
- live VFS/ext2 mounting, partitions and more storage drivers;
- listening sockets, loopback, IPv6 and network services;
- package format and service manager.

Architecture-specific components include:
- boot and firmware hand-off;
- CPU initialization, exception vectors and interrupt controllers;
- page tables, MMU and physical-memory discovery;
- context switching, atomics and timer sources;
- device drivers and DMA/IOMMU support.

## QEMU and current runtime notes

- x86-64 is exercised through the native BIOS loader and Multiboot2/Guardian paths.
- x86 32-bit is exercised through its own BIOS image and Multiboot2 compatibility path; the baseline requires SSE2.
- AArch64 test cases exercise QEMU `virt` at EL1 and EL2 entry and include a four-vCPU machine configuration. The current kernel parks secondary CPUs: the four-vCPU case checks that startup remains safe, not that SMP scheduling works.
- ARMv7 test cases exercise QEMU `virt` with Cortex-A15. ARMv7 is frozen and is not a Raspberry Pi support claim.

The current CI/test scripts include ARM boot/terminal cases, but those cases were not executable on the home development server during this development session because its ARM system emulator is not installed.

## Raspberry Pi policy

Do not treat all Raspberry Pi boards as one target. Firmware, boot chain, memory map, interrupt controller, UART, storage and peripheral topology vary by generation and model. Board support must be explicit and tested per model. The first ARM target is QEMU `virt`; a selected Raspberry Pi model can be added later. Never claim Pi 3/4/5 support merely because AArch64 compiles or boots in QEMU.

## Compatibility policy

- Build a separate image per architecture and board profile.
- Detect CPU features at boot and never execute unsupported instructions.
- Use conservative baselines, then optional optimized implementations selected at runtime.
- Keep firmware-specific code behind narrow interfaces.
- Maintain reproducible build metadata and test each image in emulation and on real hardware.
- A bootable image is not equivalent to a fully supported device; publish a tested hardware matrix.

## Current limitations

There is one active CPU, no UEFI path, no Raspberry Pi board support, no live VFS/ext2 mount, no listening network stack, no DMA/IOMMU policy and no private per-process view behind the sandbox policy. x86-32 currently supports at most 1792 MiB of RAM. These are roadmap items, not supported features.
