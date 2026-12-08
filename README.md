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

> **Status: early development.** It boots in QEMU on x86 and ARM targets, runs static user programs, has process signals and a user shell, and provides a tested VirtIO/ext2 persistence path with Guardian disk-region write protection. Dynamic ELF, shared-VM threads, server-side networking and Node.js are still incomplete. Do not use it in production.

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
   - per-program sandbox policies (H7.6), without a private file/process view yet;
   - privileged kernel/root;
   - **IRON Guardian**, a boot-time recovery environment. Its VirtIO disk region is protected against kernel-issued writes and covered by a QEMU integrity test.
4. **Lean.** The CPU sleeps when there is no work, and a failing program dies alone.
5. **From a 2000-era PC to today's servers:** x86 32-bit (SSE2), x86-64 and AArch64 advance together.
6. **Nothing without proof.** Each milestone has focused unit, integration and QEMU evidence; the full suite is reserved for major milestone and release validation.

## What works today

| Area | Status |
|---|---|
| Boot | Native BIOS MBR → kernel; the full recovery disk boots MBR → IRON Guardian → kernel. Optional GRUB/Multiboot2 compatibility on x86; Device Tree hand-off on ARM. |
| IRON Guardian | Password-protected rescue (PBKDF2-HMAC-SHA256). SHA-256 checks the active kernel against a known-good copy and `restore` can repair it. The VirtIO driver rejects kernel-issued writes to its protected region; QEMU verifies the region hash remains unchanged. Boots from USB. |
| Memory | E820/Multiboot2/DTB map, frame allocator, paging, direct map, own heap. |
| Interrupts | APIC (x86), GICv2 (ARM), 100 Hz timer. A faulting program kills only itself. |
| Multitasking | Preemptive scheduler; event waits that use no CPU. |
| Processes | Per-process address spaces, static ELF, `fork`/`vfork`/`execve`/`wait4`, groups/sessions, basic signal delivery/handlers, foreground Ctrl-C, Unix pipes and `poll`/`ppoll`. Shared-VM POSIX threads, and dynamic ELF remain incomplete; `wait4` returns `rusage` with user/system CPU time. |
| Console | Serial/VGA/keyboard input by interrupts; UTF-8 editor, raw/canonical `termios`, nonblocking reads, foreground process group, job control (`Ctrl-Z`, `bg`/`fg`, `Ctrl-C`) and Unix98 pseudo-terminals (`/dev/ptmx`, `/dev/pts/N`, controlling terminal, window size). |
| Files | VFS/initramfs, Rust utilities, VirtIO block, write-back cache and ext2 import/sync; deletes, renames, truncation and symlinks persist. Live-mount semantics and broader storage drivers remain pending; `/dev/random` and `/dev/urandom` need virtio-rng entropy to return bytes. |
| Text and crypto | Full UTF-8/UTF-16. SHA-256, HMAC and PBKDF2 are tested; kernel CSPRNG (ChaCha20) seeded from virtio-rng when that device exists. |
| H9 groundwork | Private futex wait/wake, `set_tid_address` and `CLONE_CHILD_CLEARTID` (glibc `fork()`), `eventfd2`, `epoll` level/edge/one-shot, `nanosleep`/`clock_nanosleep`, `timerfd`, private file-backed `mmap`, initial `PT_INTERP` handoff and the POSIX clocks; still insufficient for glibc/Node.js. |
| Storage / Guardian | VirtIO/ext2 persistence survives reboot; kernel rejects writes into Guardian's protected disk range. |
| Networking (H10) | Own VirtIO driver and IPv4 stack (Ethernet, ARP, ICMP, UDP, TCP client, DHCP, `/etc/resolv.conf`), client sockets with `poll`/`epoll`, a ChaCha20 CSPRNG seeded from virtio-rng and `CLOCK_REALTIME` from the RTC, on x86-64, x86-32 and AArch64 in QEMU. Not yet: listening sockets, loopback, IPv6. |
| Graphics (B7/H16 preview) | `/dev/fb0` (QEMU std-VGA on x86 with return to the text console, `ramfb` on AArch64) and `/dev/input/mice` (PS/2 mouse on x86, VirtIO mouse on AArch64; VirtIO keyboard on AArch64 feeds the console) and an own graphical desktop, `iron-desktop` (windows, browser, image folder, terminals running `/bin/sh` on a PTY), started at boot with QEMU `-fw_cfg name=opt/iron/desktop,string=1`. Not tried on physical hardware yet. |
| IRON Browser | Own Rust engine in `apps/iron-browser/` (HTML, DOM, CSS cascade, block/inline layout, software rasterizer, monochrome bar with the IRON logo) and own TLS 1.3/HTTP/DNS stack. Typing `iron-browser` in IRON OS opens it in text mode; `iron-browser --window` opens the graphical version with the mouse. Both open real HTTPS sites and searches in IRON OS and on Linux (QEMU x86-64, x86-32 and AArch64). On Linux `--window` uses an own X11 client (also over `ssh -X`; not yet tried against a real X server). It applies external stylesheets and lays out tables (Hacker News, Wikipedia tables). The graphical browser shows PNG, JPEG, GIF, SVG and WebP images (own decoders), opens image addresses as images and local folders as an index with thumbnails. The own `iron-js` engine exists as a crate but pages do not execute `<script>` yet, so Google search refuses it; no flexbox or positioned layout. |

**Tests:** the repository includes unit, integration and QEMU scenarios for boot, process lifecycle, signals, terminal I/O, storage persistence and Guardian write protection. On the current host, x86-64 and x86-32 user/process scenarios run in QEMU; AArch64 runtime coverage requires `qemu-system-aarch64`. The full `test-all.sh` suite is reserved for major milestone validation.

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
| `apps/iron-browser/` | IRON Browser: separate Rust workspace (`no_std` engine, Linux CLI, IRON OS executable) |
| `scripts/` | Build, tests and USB installer |
| `docs/` | [How it is built](docs/SISTEMA.md), [milestone plan](docs/PLAN.md) and [brand identity](docs/MARCA.md) (Spanish) |

## Roadmap

1. **H7 — Processes and terminal:** core process lifecycle, basic signals, pipes, console `termios` and the first IRON Shell are working. PTYs, job control and `rusage` work too. Advanced signals (`SA_SIGINFO`, `sigaltstack`), `clone` thread flags and a POSIX shell remain.
2. **H8 + G2 — Persistent storage and Guardian:** first VirtIO/ext2 persistence path and kernel-enforced protected Guardian disk region are tested in QEMU. Advanced filesystem operations remain.
3. **H9 — Node.js and web development:** Linux ABI, POSIX threads, dynamic glibc loader, V8/Node, npm, TypeScript, Vite, Astro, React, Express and Next.js. The acceptance target is creating, building and serving real web applications directly from IRON OS.
4. **H10 — Networking:** VirtIO-net, TCP/IP, sockets, DHCP, DNS and TLS. Built alongside H9; required for npm installs and remote access.
5. **H12/H11 — Claude Code and SSH:** a usable development environment first, then OpenSSH client/server.
6. **H13–H16 — Docker, servers/VPS, Raspberry Pi and desktop.**
7. **Extra — IRON Browser:** an independent, from-scratch Rust browser engine; it does not block the OS milestones.

Full phase breakdown and acceptance tests in [`docs/PLAN.md`](docs/PLAN.md).

## License and trademark

- **Code:** [GPL-3.0](LICENSE). Use, study, modify and share it. If you distribute a modified version, it must stay GPL-3.0, with its source and the original authorship notices.
- **Trademark:** "IRON", "IRON OS" and the logo are **not** covered by the code license. Modified versions must use another name and logo. See [`TRADEMARK.md`](TRADEMARK.md).
- **Contributing:** see [`CONTRIBUTING.md`](CONTRIBUTING.md), [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) and [`SECURITY.md`](SECURITY.md).
