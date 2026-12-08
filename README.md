<p align="center">
  <img src="assets/logo/iron-logo.png" alt="IRON" width="520">
</p>

<p align="center">
  <b>IRON OS</b> — an operating system written from scratch in Rust: own bootloader, kernel, rescue environment and browser.
</p>

<p align="center">
  <a href="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml"><img src="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue" alt="License GPL-3.0"></a>
  <img src="https://img.shields.io/badge/arch-x86--64%20%7C%20x86--32%20%7C%20AArch64-informational" alt="Architectures">
</p>

<p align="center"><b>English</b> · <a href="README.es.md">Español</a> · <a href="https://macorredor270.github.io/iron-os/">Progress website</a></p>

---

> **Early development.** IRON OS boots in QEMU on x86-64, x86-32 and AArch64, runs static Linux programs, has a shell, a graphical desktop and its own browser. It does not run Node.js, dynamic programs or servers yet. Do not use it in production.

<p align="center">
  <img src="docs/screenshots/desktop/x86_64-desktop-and-terminal.png" alt="IRON OS desktop with a terminal and the browser" width="720">
</p>

## What it is

IRON OS is **not a Linux distribution**. Everything that runs as the system — the BIOS bootloader, the kernel (**IRON Core**), the rescue environment (**IRON Guardian**), the drivers, the shell and the browser — is written in this repository, using only Rust's `core` and `alloc`.

Programs see a **Linux-compatible interface**: IRON OS implements a growing part of the Linux system calls and the ELF format, so programs built for Linux can run without changes. That is the path to the long-term goals: **SSH, Node.js, Claude Code and Docker** on servers, then Raspberry Pi and the desktop.

## What works today

**System**
- Own BIOS bootloader → kernel; GRUB/Multiboot2 also works on x86, Device Tree on ARM.
- Memory management with paging, a preemptive scheduler and per-process address spaces. A crashing program only kills itself.
- Processes: `fork`, `vfork`, `execve`, `wait4` (with CPU, memory and page-fault usage), process groups, sessions, signals with `siginfo`/`ucontext` and alternate stacks, pipes, `poll`/`epoll`, `eventfd`, `timerfd` and private futexes.
- Terminal: UTF-8 line editing with the extended `termios` options (input/output transforms, echo control, `VLNEXT` and `IXON`), job control (`Ctrl-Z`, `bg`, `fg`, `Ctrl-C`) and pseudo-terminals (`/dev/ptmx`). The shell runs scripts with `if`/`elif`/`else`, `while`/`until`, `for`, `case`, `break` and `continue`.
- Files: virtual file system, initramfs, and live ext2/ext4 mounts over VirtIO, AHCI or NVMe that survive reboots (64-bit descriptors, metadata checksums, indexed directories and jbd2 replay on ext4).
- Networking: own VirtIO driver and IPv4 stack with TCP client and server (`bind`/`listen`/`accept4`), UDP, loopback, DHCP, DNS, `sendmsg`/`recvmsg`, a ChaCha20 random generator and a real-time clock.
- Unmodified static glibc programs run (x86-32 tested).

**IRON Guardian** — a password-protected rescue environment that starts before the system. It checks the kernel with SHA-256, keeps a protected copy and can restore it. The kernel itself refuses to write into Guardian's disk area.

**Graphics** — a framebuffer (`/dev/fb0`), mouse (`/dev/input/mice`) and an own desktop, `iron-desktop`, with windows, terminals running `/bin/sh` and the browser.

**IRON Browser** — an own browser engine: HTML, CSS (external stylesheets, block and inline layout, tables, flexbox, floats, positioning, `inline-block` and rounded corners), its own antialiased proportional typeface (IRON Sans), real form widgets, PNG, JPEG, GIF, SVG and WebP images, TLS 1.3, HTTP and DNS. It opens real HTTPS sites inside IRON OS and on Linux. Its own JavaScript engine, `iron-js`, runs page scripts: DOM events, timers, promises, `fetch`/`XMLHttpRequest` (GET and POST) and ES modules with linked imports.

All of this is checked by unit tests and by QEMU scenarios on the three architectures (`tools/test-all.sh`).

## Try it

You need Rust (the version is pinned in `rust-toolchain.toml`), NASM, LLVM (`llvm-objcopy`, `ld.lld`), Python 3 and QEMU.

```sh
# x86-64 with IRON's own bootloader
./tools/build.sh
./tools/run-qemu.sh

# Full disk: MBR -> IRON Guardian -> 64- or 32-bit kernel, chosen by the CPU
./guardian/build.sh
qemu-system-x86_64 -m 512M -drive file=build/iron-disk.img,format=raw -serial stdio

# AArch64
./platforms/aarch64/build.sh
qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 512M \
    -kernel build/aarch64/iron-aarch64.elf -serial stdio -display none

# The browser on Linux
cd apps/iron-browser && cargo run --release -p iron-browser-linux -- --window https://es.wikipedia.org

# Every test (takes a while)
./tools/test-all.sh
```

Inside IRON OS, type `help`. `sh` opens IRON Shell, `iron-browser` opens the browser in text mode and `iron-browser --window` the graphical one. Booting QEMU with `-fw_cfg name=opt/iron/desktop,string=1` starts the desktop.

On a real PC: `sudo ./tools/install-usb.sh /dev/sdX` (**this erases that disk**), boot it in Legacy/CSM mode and press `G` during boot to enter IRON Guardian.

## Repository layout

```text
iron-os/
├── kernel/          IRON Core: the kernel shared by every architecture
├── platforms/       What each architecture needs to boot and run it
│   ├── x86_64/      BIOS bootloader (boot/), x86-64 kernel, GRUB config
│   ├── x86_32/      x86 32-bit (SSE2 PCs from the 2000s onwards)
│   ├── aarch64/     ARM 64-bit (QEMU virt; Raspberry Pi later)
│   └── armv7/       ARM 32-bit, frozen: boot only
├── guardian/        IRON Guardian, the rescue environment
├── userland/        Everything that runs in user space
│   ├── iron-rt/     minimal Rust runtime for programs (no libc)
│   ├── iron-box/    IRON Shell and the /bin utilities
│   ├── asm-tests/   tiny assembly test programs per architecture
│   └── rootfs/      files copied into the initramfs (/etc, /usr/share)
├── apps/
│   └── iron-browser/  IRON Browser: engine, JavaScript, desktop
├── tests/           test inputs that are not Rust code
├── tools/           build, QEMU tests and USB installer
├── docs/            plan, design documents and project policies
├── assets/          logo and images
└── web/             progress website (built from these documents)
```

## Documentation

- [`docs/PLAN.md`](docs/PLAN.md) — milestones, status and acceptance tests (Spanish).
- [`docs/SISTEMA.md`](docs/SISTEMA.md) — how the system is built (Spanish).
- [`docs/IRON-BROWSER.md`](docs/IRON-BROWSER.md) — the browser's design and limits (Spanish).
- [`CHANGELOG.md`](CHANGELOG.md) — what changed.

## Roadmap

1. **H9 — Node.js:** threads, dynamic glibc, V8/Node, npm and frameworks. Storage (H8) is complete: ext2/ext4 on VirtIO, AHCI and NVMe, with partitions, live mounts and crash recovery.
2. **H9 — Node.js and web development:** threads, dynamic glibc programs, V8/Node, npm and frameworks.
3. **H10 — Networking:** server sockets, loopback and IPv6.
4. **H11/H12 — SSH and Claude Code.**
5. **H13–H16 — Docker, real servers, Raspberry Pi and desktop.**
6. **IRON Browser:** run page JavaScript, then the modern web.

## License and trademark

- **Code:** [GPL-3.0](LICENSE). Modified versions you distribute must stay GPL-3.0, with their source and the original notices.
- **Trademark:** "IRON", "IRON OS" and the logo are not covered by the code license; modified versions must use another name and logo. See [`docs/TRADEMARK.md`](docs/TRADEMARK.md).
- **Contributing:** [`docs/CONTRIBUTING.md`](docs/CONTRIBUTING.md), [`docs/CODE_OF_CONDUCT.md`](docs/CODE_OF_CONDUCT.md) and [`docs/SECURITY.md`](docs/SECURITY.md).
