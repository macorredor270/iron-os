# IRON OS boot and firmware compatibility matrix

| Platform class | Firmware / loader | Status | Notes |
|---|---|---|---|
| Legacy x86 PC | BIOS + EDD/LBA | tested in QEMU | Own MBR boots both the x86-64 and the x86 32-bit kernels |
| Very old x86 PC | BIOS CHS | out of scope | Pre-2000 hardware is not a target |
| x86 PC | GRUB 2 / Multiboot2 | tested in QEMU | x86-64 and x86 32-bit kernels boot through this path |
| x86 PC | UEFI x86_64 | not implemented | Separate PE/COFF EFI application and GOP/console handling required |
| ARM boards | U-Boot | not implemented | Standardized handoff where possible; board-specific DTB required |
| Raspberry Pi | vendor firmware | not implemented | Per-generation boot flow and device tree validation required |
| ARM servers / SBCs | UEFI AArch64 | not implemented | EFI stub/application path where firmware implements the spec |
| Virtual ARM | QEMU `virt` (`-kernel` ELF) | tested in QEMU | AArch64 (Cortex-A72, EL1/EL2, SMP 4) and ARMv7 (Cortex-A15) boot and pass the interactive terminal test |

Firmware compatibility is not universal. A firmware implementation can be buggy or incomplete. IRON OS will identify supported firmware paths by tested combinations, not claim compatibility with every BIOS.
