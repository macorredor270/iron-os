# Changelog

All notable changes to IRON OS. Dates are UTC.

## [Unreleased]

### Added
- **Files (H6).** In-memory file tree (tmpfs) with Linux path rules, created at boot with `/bin`, `/dev`, `/etc`, `/home`, `/root`, `/tmp`, `/usr` and `/var`.
- **File system calls** on x86-64, i386 and AArch64: per-process descriptors, `openat`, `read`/`write`, `readv`/`writev`, `pread64`/`pwrite64`, `lseek`, `getdents64`, `stat` family, `mkdir`, `unlink`, `rename`, `symlink`, `readlink`, `getcwd`, `chdir`, `dup`, `fcntl`, `truncate`, `access`, `chmod` and `umask`.
- **Built-in initramfs.** Own cpio "newc" packer (`build.rs`, from `rootfs/`) and reader; every kernel unpacks `/etc` and `/usr/share/iron` at boot.
- **Terminal file commands:** `ls [-a] [-l]`, `cat`, `cd` and `pwd`, with colours by file type; the prompt shows the working directory.
- Devices `/dev/null`, `/dev/zero`, `/dev/random` and `/dev/console`; the console answers terminal requests (`isatty`).

### Changed
- Kernels are optimized for size (`opt-level = "s"`): the x86-64 kernel code shrank from 321 KB to 121 KB.

## [0.1.0] - 2026-12-06

First public version: the base of the system on three architectures.

### Added
- **Boot.** Own BIOS bootloader (MBR). Optional GRUB/Multiboot2 compatibility. Device Tree on ARM.
- **IRON Guardian.** Rescue environment loaded before the system:
  - kernel verified with SHA-256 and a protected known-good copy;
  - password stored with PBKDF2-HMAC-SHA256;
  - `restore`;
  - boots from USB;
  - one disk for 64-bit and 32-bit CPUs.
- **Memory.** E820/Multiboot2/DTB map, frame allocator, paging, direct map, own heap.
- **Interrupts.** APIC timer (x86), GICv2 and generic timer (AArch64). Faults in a program kill only that program.
- **Scheduler.** Preemptive, with event waits that use no CPU.
- **User mode.** Per-process address spaces and static ELF loading, with the Linux ABI on x86-64, i386 and AArch64. An unmodified static glibc program runs on x86-64 and i386.
- **Console.** Serial port, VGA text screen and Spanish/US keyboard, all interrupt driven. TTY line discipline with UTF-8 editing; blocking `read()`.
- **Libraries.** UTF-8/UTF-16. SHA-256, HMAC and PBKDF2 checked against official test vectors.
- **Look and feel.**
  - Welcome banner in the style of fastfetch: the IRON logo, CPU, memory, uptime, boot path, console and the status of every component.
  - Coloured boot messages; IRON Shell prompt `iron ❯`; IRON Guardian prompt `guardian ❯`.
  - ANSI colours on the VGA text screen.
- **Tests.** 82 unit tests and 48 QEMU boot tests, also run by GitHub Actions on every change.

### Fixed
- x86-32: interrupt-state save used a 16-bit `pushf` that misaligned the stack by 2 bytes (could crash SSE code).
- AArch64: UART receive race that could strand input bytes during bursts.

[Unreleased]: https://github.com/macorredor270/iron-os/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/macorredor270/iron-os/releases/tag/v0.1.0
