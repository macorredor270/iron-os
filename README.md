<p align="center">
  <img src="assets/logo/iron-logo.png" alt="IRON" width="560">
</p>

<p align="center">
  <b>IRON OS</b> — a secure, ultra-efficient and fast operating system, written from scratch in Rust.
</p>

<p align="center">
  <a href="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml"><img src="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue" alt="License GPL-3.0"></a>
  <img src="https://img.shields.io/badge/arch-x86--64%20%7C%20x86--32%20%7C%20AArch64-informational" alt="Architectures">
</p>

<p align="center"><b>English</b> · <a href="README.es.md">Español</a> · <a href="https://macorredor270.github.io/iron-os/">Progress</a></p>

---

> **Status: early development.** It boots in QEMU on x86 and ARM targets, isolates user processes and runs simple static Linux programs. The filesystem is in memory; persistent storage, networking, signals, a dynamic loader and the per-program sandbox are still pending. Do not use it in production.

<p align="center">
  <img src="assets/screenshots/iron-os-boot.png" alt="IRON OS booting through IRON Guardian" width="720">
</p>

## What it is

IRON OS **is not a Linux distribution**. Its bootloader, kernel (IRON Core), rescue environment (IRON Guardian) and drivers are all written in this repository.

It does **speak part of Linux's language**: it implements a growing subset of the Linux syscall and ELF contracts. Statically linked user programs already run, and the repository includes a compatibility test using an unmodified C program with static glibc when the host toolchain's libc matches IRON's CPU baseline. It is not yet a general-purpose Linux binary compatibility layer. That is the road to the big goals: **SSH, Node.js, Claude Code and Docker**.

It targets **servers and development** first, then Raspberry Pi and, finally, desktop.

## Philosophy

1. **Everything original.** No third-party code inside the system; only the Rust language itself (`core`/`alloc`).
2. **Linux-compatible outside, original inside.** It follows the contract with programs, not Linux's code.
3. **Security in layers:**
   - separate user address spaces and a kernel privilege boundary;
   - per-program sandbox (planned, not implemented yet);
   - privileged kernel/root;
   - **IRON Guardian**, a boot-time recovery environment. Kernel-enforced protection of its disk area is still pending.
4. **Lean.** The CPU sleeps when there is no work, and a failing program dies alone.
5. **From a 2000-era PC to today's servers:** x86 32-bit (SSE2), x86-64 and AArch64 advance together.
6. **Nothing without proof.** Every piece boots for real in QEMU on all three architectures before it counts as done.

## What works today

| Area | Status |
|---|---|
| Boot | Native BIOS MBR → kernel; the full recovery disk boots MBR → IRON Guardian → kernel. Optional GRUB/Multiboot2 compatibility on x86; Device Tree hand-off on ARM. |
| IRON Guardian | Password-protected rescue (PBKDF2-HMAC-SHA256). SHA-256 checks the active kernel against a known-good copy and `restore` can repair it. The disk zone is not yet protected from writes by the running kernel. Boots from USB. |
| Memory | E820/Multiboot2/DTB map, frame allocator, paging, direct map, own heap. |
| Interrupts | APIC (x86), GICv2 (ARM), 100 Hz timer. A faulting program kills only itself. |
| Multitasking | Preemptive scheduler; event waits that use no CPU. |
| Processes | Per-process address spaces, static ELF, `fork`/`vfork`/`execve`/`wait4`, zombie reaping, process groups/sessions (`setpgid`, `getpgid`, `getpgrp`, `getsid`, `setsid`), shebang scripts, Unix pipes and real `poll`/`ppoll`. Signals, shared-VM threads and dynamic ELF are not implemented. |
| Console | Serial/VGA/keyboard input by interrupts; UTF-8 canonical editor and basic console `termios` raw/canonical mode (`VMIN=1`, `VTIME=0`). No ptys or signal delivery yet. |
| Files | In-memory file tree with Linux path rules, built-in/per-arch initramfs (cpio), Linux file syscalls and own Rust programs (`iron-rt`, `ironbox` in `/bin`). `/dev/random` and `/dev/urandom` reads are disabled until a CSPRNG exists. |
| Text and crypto | Full UTF-8/UTF-16. Own SHA-256, HMAC and PBKDF2, checked against official test vectors. |

**Tests:** 108 unit tests in `iron-core`, 2 in `iron-box`, and 48 QEMU boot/terminal scenarios in the repository test suite. The current host can run the x86-64 and x86-32 user/process scenarios; ARM runtime coverage requires an ARM QEMU system emulator. The scenarios cover 64 MiB to 6 GiB of RAM, USB boot without a serial port, deliberate faults, Linux programs and a deliberately damaged kernel.

## Try it

Requirements: Rust (version pinned in `rust-toolchain.toml`), NASM, LLVM (`llvm-objcopy`, `ld.lld`), Python 3 and QEMU.

```sh
# x86-64 with its own bootloader
./scripts/build.sh
./scripts/run-qemu.sh

# Full disk: MBR -> IRON Guardian -> 64- or 32-bit kernel depending on the CPU
./guardian/build.sh
qemu-system-x86_64 -m 512M -drive file=build/iron-disk.img,format=raw -serial stdio

# AArch64
./platforms/aarch64/build.sh
qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 512M \
    -kernel build/aarch64/iron-aarch64.elf -serial stdio -display none

# Every test
./scripts/test-all.sh
```

On a real PC:
1. Run `sudo ./scripts/install-usb.sh /dev/sdX`. **This erases that disk.**
2. Boot it in Legacy/CSM mode.
3. Press `G` during boot to enter IRON Guardian.

## Layout

| Directory | Contents |
|---|---|
| `crates/iron-core/` | IRON Core, shared by every architecture: memory, scheduler, processes, Linux ABI, TTY, text and crypto |
| `crates/iron-rt/`, `crates/iron-box/` | Own minimal `#![no_std]` Rust user-space runtime and multi-call `/bin/ironbox` utilities |
| `src/`, `boot/` | x86-64 layer and BIOS bootloader |
| `platforms/x86_32/`, `platforms/aarch64/` | x86 32-bit and ARM 64-bit layers |
| `platforms/armv7/` | ARM 32-bit (frozen: boot only) |
| `guardian/` | IRON Guardian |
| `user/` | User-mode test programs |
| `scripts/` | Build, tests and USB installer |
| `docs/` | [How it is built](docs/SISTEMA.md), [milestone plan](docs/PLAN.md) and [brand identity](docs/MARCA.md) (Spanish) |

## Roadmap

1. **Files:** VFS ✅, file system calls ✅, initramfs ✅, own Rust programs in `/bin` ✅ (H6 ✅).
2. **Processes and IRON Shell:** pipes ✅; `fork`/`vfork`/`execve`/`wait4` and basic process groups/sessions are implemented and tested on x86-64/x86-32; console raw/canonical `termios` (including nonblocking reads) also passes unit tests and real serial input tests on both. Signals, ptys, IRON Shell, dynamic ELF and per-program sandbox remain in H7.
3. **Disk:** persistent storage, block drivers and an OS-enforced write-protected Guardian region (H8/G2).
4. **Multiple CPUs and threads** (H9).
5. **Network → Claude Code → SSH → Docker** (H10, H12, H11, H13).
6. **UEFI and real servers → Raspberry Pi → desktop** (H14–H16).

Full detail in [`docs/PLAN.md`](docs/PLAN.md).

## License and trademark

- **Code:** [GPL-3.0](LICENSE). Use, study, modify and share it. If you distribute a modified version, it must stay GPL-3.0, with its source and the original authorship notices.
- **Trademark:** "IRON", "IRON OS" and the logo are **not** covered by the code license. Modified versions must use another name and logo. See [`TRADEMARK.md`](TRADEMARK.md).
- **Contributing:** see [`CONTRIBUTING.md`](CONTRIBUTING.md), [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) and [`SECURITY.md`](SECURITY.md).
