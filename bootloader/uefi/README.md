# IRON OS UEFI loader

Own loader, `core` only. **Written, never booted.**

```sh
./build.sh x86_64    # build/uefi/EFI/BOOT/BOOTX64.EFI
./build.sh aarch64   # build/uefi/EFI/BOOT/BOOTAA64.EFI
```

Needs the Rust target `<arch>-unknown-uefi`.

Put the loader in `\EFI\BOOT\` and the kernel ELF in `\iron\iron.elf` on the same
FAT volume. It is a normal EFI application, so other loaders can start it:

- GRUB: `chainloader /EFI/BOOT/BOOTX64.EFI`
- Limine: `protocol: efi` with `path: boot():/EFI/BOOT/BOOTX64.EFI`

x86-64 enters the Multiboot2 32-bit entry; AArch64 passes the device tree in x0.

## Limits

- No Secure Boot: the image is unsigned.
- x86 kernels draw their console on the GOP framebuffer (untested). Before it is
  mapped, output is serial only. Keyboard is PS/2 only: USB keyboards do not work.
- The kernel's fixed load range must be free in the firmware's memory map.
- No boot modules, command line, menu or configuration file.
- AArch64 needs a device tree from the firmware (QEMU: `-machine virt,acpi=off`).
