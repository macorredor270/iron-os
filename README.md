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

> **Status: early development.** It boots on x86 and ARM hardware, isolates processes and runs simple Linux programs, and has an in-memory file tree, but no disk or network yet. Do not use it in production.

<p align="center">
  <img src="assets/screenshots/iron-os-boot.png" alt="IRON OS booting through IRON Guardian" width="720">
</p>

## What it is

IRON OS **is not a Linux distribution**. Its bootloader, kernel (IRON Core), rescue environment (IRON Guardian) and drivers are all written in this repository.

It does **speak Linux's language**: it understands the same system calls, so programs built for Linux run unchanged. An unmodified C program linked with static glibc already runs today. That is the road to the big goals: **SSH, Node.js, Claude Code and Docker**.

It targets **servers and development** first, then Raspberry Pi and, finally, desktop.

## Philosophy

1. **Everything original.** No third-party code inside the system; only the Rust language itself (`core`/`alloc`).
2. **Linux-compatible outside, original inside.** It follows the contract with programs, not Linux's code.
3. **Layered security:**
   - user;
   - per-program sandbox;
   - kernel/root;
   - **IRON Guardian**, the untouchable rescue.
4. **Lean.** The CPU sleeps when there is no work, and a failing program dies alone.
5. **From a 2000-era PC to today's servers:** x86 32-bit (SSE2), x86-64 and AArch64 advance together.
6. **Nothing without proof.** Every piece boots for real in QEMU on all three architectures before it counts as done.

## What works today

| Area | Status |
|---|---|
| Boot | Own BIOS bootloader (MBR) → IRON Guardian → kernel. Optional GRUB/Multiboot2 compatibility. Device Tree on ARM. |
| IRON Guardian | Password-protected rescue (PBKDF2-HMAC-SHA256). The kernel is verified with SHA-256 against a protected known-good copy, with `restore`. Boots from USB. |
| Memory | E820/Multiboot2/DTB map, frame allocator, paging, direct map, own heap. |
| Interrupts | APIC (x86), GICv2 (ARM), 100 Hz timer. A faulting program kills only itself. |
| Multitasking | Preemptive scheduler; event waits that use no CPU. |
| Processes | Per-process address spaces, static ELF, Linux ABI (x86-64, i386, AArch64), Unix pipes (`pipe`/`pipe2`) and real `poll`/`ppoll`. |
| Console | Serial port, VGA text screen and Spanish/US keyboard, all interrupt driven. TTY with UTF-8 line editing. |
| Files | In-memory file tree with Linux path rules, concatenated built-in/per-arch initramfs (cpio), `/dev` devices, Linux file syscalls and own Rust programs (`iron-rt`, multi-call `ironbox` in `/bin`). |
| Text and crypto | Full UTF-8/UTF-16. Own SHA-256, HMAC and PBKDF2, checked against official test vectors. |

**Tests:** 102 unit tests and 48 real boot tests in QEMU. They cover three architectures, 64 MiB to 6 GiB of RAM, USB boot without a serial port, deliberate faults, Linux programs and a deliberately damaged kernel.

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
2. **Full processes and IRON Shell:** pipes ✅, `fork`/`exec`/`wait`, signals, pty, IRON Shell and per-program sandbox (H7).
3. **Disk:** drivers and filesystem; the Guardian becomes untouchable (H8).
4. **Multiple CPUs and threads** (H9).
5. **Network → Claude Code → SSH → Docker** (H10, H12, H11, H13).
6. **UEFI and real servers → Raspberry Pi → desktop** (H14–H16).

Full detail in [`docs/PLAN.md`](docs/PLAN.md).

## License and trademark

- **Code:** [GPL-3.0](LICENSE). Use, study, modify and share it. If you distribute a modified version, it must stay GPL-3.0, with its source and the original authorship notices.
- **Trademark:** "IRON", "IRON OS" and the logo are **not** covered by the code license. Modified versions must use another name and logo. See [`TRADEMARK.md`](TRADEMARK.md).
- **Contributing:** see [`CONTRIBUTING.md`](CONTRIBUTING.md), [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) and [`SECURITY.md`](SECURITY.md).
