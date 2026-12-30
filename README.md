<p align="center">
  <img src="assets/imagenes/iron-logo.png" alt="IRON OS" width="520">
</p>

<h1 align="center">IRON OS</h1>

<p align="center">
  <b>A from-scratch operating system written in Rust.</b><br>
  Own bootloader · own kernel · own rescue environment · own browser
</p>

<p align="center">
  <a href="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml"><img src="https://github.com/macorredor270/iron-os/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue" alt="GPL-3.0"></a>
  <img src="https://img.shields.io/badge/architectures-x86--64%20%7C%20x86--32%20%7C%20AArch64-informational" alt="Architectures">
  <a href="https://macorredor270.github.io/iron-os/"><img src="https://img.shields.io/badge/status-progress%20website-c8a273" alt="Progress website"></a>
</p>

<p align="center"><b>English</b> · <a href="README.es.md">Español</a> · <a href="https://macorredor270.github.io/iron-os/">Project progress</a></p>

---

> **Development status:** IRON OS boots and runs in QEMU on x86-64, x86-32 and AArch64. It includes storage, networking, a graphical desktop and a browser that opens real HTTPS pages. Node.js 26 and npm run on x86-64 with a binary you supply; Docker and production hardware support remain in active development. Do not use it for sensitive or production workloads.

<p align="center">
  <img src="docs/screenshots/desktop/x86_64-desktop-and-terminal.png" alt="IRON OS desktop with terminal and browser" width="720">
</p>

## Overview

IRON OS is not a Linux distribution. The bootloader, kernel, rescue system, user runtime, shell and browser are implemented inside this repository.

Compatibility is provided through a Linux ABI. IRON OS implements a growing subset of Linux syscalls, ELF loading and process semantics so that existing Linux programs can run without source modification.

The project is organized around explicit milestones and three active architectures:

| Architecture | Role | Status |
|---|---|---|
| x86-64 | Primary development target | Active in QEMU and bootable from BIOS/GRUB |
| x86-32 | Legacy desktop and compatible server target | Active in QEMU |
| AArch64 | ARM servers and future Raspberry Pi support | Active in QEMU virt |
| ARMv7 | Frozen compatibility target | Boot and terminal only |

## What is implemented

### System and kernel

- BIOS bootloader and multiboot integration for x86
- Paging, process address spaces and a preemptive scheduler
- `fork`, `vfork`, `execve`, `wait4`, groups, sessions and signals
- `siginfo`, alternate signal stacks and thread-directed signals
- Pipes, pseudo-terminals, `poll`, `epoll`, `eventfd`, `timerfd` and futexes
- UTF-8 terminal input/output and shell job control
- 99 own commands, each with a Spanish and a Linux name (`ayuda` lists them)
- Own `curl` (`traer`), SSH client (`conectar`) and signed package installer (`instalar`); packages survive a reboot on a mounted ext2 disk (x86-64)
- Unmodified Linux `bash`, `zsh`, `fish`, `curl` and OpenSSH on x86-64; `bash` also on x86-32 and AArch64
- Virtual filesystem, initramfs and live ext2/ext4 volumes
- VirtIO, AHCI and NVMe block drivers
- TCP, UDP, loopback, DHCP, DNS and a growing socket implementation
- Static and dynamic glibc compatibility on supported targets

### IRON Guardian

IRON Guardian is a password-protected rescue environment that boots before the normal system.

- Verifies the kernel using SHA-256
- Holds a protected kernel copy for recovery
- Enforces disk-region protection inside the kernel
- Saves and restores snapshots of the system area and data partitions (first stage: about 4 MiB of data)

### Graphics and desktop

- `/dev/fb0` framebuffer and `/dev/input/mice` mouse devices
- Native `iron-desktop` window system
- Terminal windows running `/bin/sh`
- Graphical IRON Browser and keyboard/mouse handling

### IRON Browser

IRON Browser is a browser engine written from scratch in Rust. It does not use Chromium, WebKit, Gecko, Servo or an external JavaScript engine.

- HTML, DOM, CSS cascade and external stylesheets
- Block, inline, table, grid, flex and positioned layout
- Web fonts (TrueType, OpenType, WOFF, most WOFF2) and an own antialiased typeface, IRON Sans
- Native form controls, SVG, PNG, JPEG, GIF, WebP and AVIF rendering
- Own HTTP/HTTPS stack, DNS, URL handling and TLS 1.3/1.2
- Own JavaScript engine: ES modules, promises, DOM bindings, timers, `fetch`/XHR, cookies and simple CORS
- Own WebAssembly engine with SIMD, software WebGL 1 and VP9 video (no sound yet)

## Quick start

### Requirements

Rust is pinned by `rust-toolchain.toml`. Additional host tools include:

- NASM
- LLVM tools: `llvm-objcopy` and `ld.lld`
- Python 3
- QEMU system emulation

### Build and run

```sh
# x86-64 kernel with IRON's bootloader
./tools/build.sh
./tools/run-qemu.sh

# AArch64 kernel
./platforms/aarch64/build.sh
qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 512M \
  -kernel build/aarch64/iron-aarch64.elf -serial stdio -display none

# IRON Browser on Linux
cd apps/iron-browser
cargo run --release -p iron-browser-linux -- --window https://es.wikipedia.org

# Repository test suite
./tools/test-all.sh
```

Inside IRON OS:

- `help` lists available commands
- `sh` starts IRON Shell
- `iron-browser` opens the text browser
- `iron-browser --window` opens the graphical browser
- `-fw_cfg name=opt/iron/desktop,string=1` enables desktop boot in QEMU

### Repository-derived progress website

```sh
cd web
npm ci
npm run dev
```

The static site reads `docs/PLAN.md`, `CHANGELOG.md`, `README.md`, `README.es.md` and the repository file inventory. Build it with:

```sh
node web/scripts/check.mjs
cd web && npm run build
```

## Repository map

```text
iron-os/
├── kernel/               Kernel common to every architecture
├── platforms/            Architecture-specific boot and runtime code
│   ├── x86_64/
│   ├── x86_32/
│   ├── aarch64/
│   └── armv7/
├── guardian/             Rescue environment and disk protection
├── userland/
│   ├── iron-rt/          Minimal Rust user runtime
│   ├── iron-box/         Shell and /bin utilities
│   ├── iron-nettools/    curl, SSH client and package installer
│   ├── asm-tests/
│   └── rootfs/
├── apps/iron-browser/    Browser engine, JS engine and platform backends
├── tests/                Integration fixtures and Linux test programs
├── tools/                Build, QEMU and hardware tooling
├── docs/                 Plans, architecture notes and policies
├── assets/               Logos, screenshots and project media
└── web/                  Next.js progress and documentation website
```

## Development status

| Area | Status |
|---|---|
| Kernel, scheduler and process model | Active / implemented for the active architectures |
| Storage and ext2/ext4 | Implemented over VirtIO, AHCI and NVMe |
| Networking and server sockets | IPv4 + IPv6 (NDP/SLAAC), interrupt-driven; AAAA pending |
| Node.js and web tooling | Node.js 26 and npm (offline) run unmodified on x86-64 when you supply the binary; installing from the registry and frameworks pending |
| SSH and Claude Code | Planned |
| Docker and containers | Planned |
| Real server and VPS hardware | Planned |
| Raspberry Pi 4/5 | Planned |
| Desktop and USB/audio | Partial |
| IRON Browser | HTML/CSS/networking implemented; own JavaScript engine integrated, DOM/Web APIs and media in progress |

The live milestone plan is [`docs/PLAN.md`](docs/PLAN.md). Verification policy and test scope are documented in [`docs/SISTEMA.md`](docs/SISTEMA.md).

## Documentation

- [`docs/PLAN.md`](docs/PLAN.md) — milestones, remaining estimates and acceptance status
- [`docs/SISTEMA.md`](docs/SISTEMA.md) — system architecture and implementation model
- [`docs/IRON-BROWSER.md`](docs/IRON-BROWSER.md) — browser design and limits
- [`docs/CONTRIBUTING.md`](docs/CONTRIBUTING.md) — contribution workflow
- [`docs/SECURITY.md`](docs/SECURITY.md) — vulnerability reporting
- [`CHANGELOG.md`](CHANGELOG.md) — release and development history
- [Progress website](https://macorredor270.github.io/iron-os/) — generated from repository Markdown and source inventory

## Design principles

- **Own code:** Rust `core`/`alloc` for the system and browser, with no copied or adapted engine code.
- **ABI compatibility:** Linux is the compatibility surface, not the implementation underneath.
- **Three architectures:** x86-64, x86-32 and AArch64 advance together.
- **Evidence before status:** milestones are closed by tests and reproducible QEMU scenarios.
- **Small, verifiable steps:** full cross-architecture suites are reserved for large milestones.

## Contributing

Read [`docs/CONTRIBUTING.md`](docs/CONTRIBUTING.md) and [`docs/COORDINACION.md`](docs/COORDINACION.md) before making changes. Do not add personal names or email addresses to source code or user-facing documentation.

## License and trademark

- **Source code:** [GPL-3.0](LICENSE).
- **IRON name and logo:** governed by [`docs/TRADEMARK.md`](docs/TRADEMARK.md). The trademark is not licensed by the GPL.
- **Distribution:** provide source for distributed GPL-3.0 modifications and keep the applicable notices.
