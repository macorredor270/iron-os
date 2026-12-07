# Changelog

All notable changes to IRON OS. Dates are UTC.

- **H7 process signals and terminal control (partial).** Added per-process signal dispositions/masks, pending process-directed signals, `kill`/`tkill`/`tgkill`, one-argument handlers, architecture-specific `rt_sigreturn` trampolines, default termination/ignore rules and interruptible `wait4`. The console now routes `VINTR`/`VQUIT` to the foreground process group, supports `TIOCGPGRP`/`TIOCSPGRP`, and interrupts reads with `EINTR`. QEMU validates caught/blocked/default signals and Ctrl-C on x86-64/i386; AArch64 is compile-only here. `SA_SIGINFO`, alternate signal stacks, real thread-directed signals and stop/continue remain unsupported.
- **First user-space IRON Shell.** Added `/bin/iron-shell` with `/bin/sh` and `/bin/shell` aliases. The initial Rust shell supports `PATH`, `cd`, `export`, `jobs`, pipelines, input/output/append/stderr redirection and foreground process groups. QEMU x86-64 tests commands, a pipe and file redirection. Job control (`fg`/`bg`), scripts and dynamic ELF (`PT_INTERP`) are not implemented yet.
- **Build dependency tracking.** The initramfs build helper now tracks every source file below `iron-rt/src` and `iron-box/src`; changes to an applet or user program can no longer leave stale binaries packaged silently.

- **H8.1 legacy PCI VirtIO block (first working stage).** Added PCI enumeration, I/O BAR and bus-master setup, legacy feature negotiation, a 256-entry DMA virtqueue, synchronous sector read/write, optional flush and byte-range read-modify-write. A dedicated disposable QEMU disk test writes a marker, flushes it, reboots the VM and verifies the marker on the next boot. Block cache, ext2, partitions and mounting remain pending.

- **H8.3 write-back block cache.** Added a 16-page (64 KiB) 4 KiB cache with LRU eviction, dirty writeback, explicit flush and hit/miss/writeback counters. The ext2 reader/writer now goes through this cache, so filesystem reads share cached sectors and metadata/data writes remain dirty until flush/eviction.

- **H8.4 ext2 namespace to VFS.** Added recursive import of ext2 directories/regular files into `/mnt` and explicit sync back to the disk (`mount-ext2`, `sync-ext2`, `umount-ext2`). Ext2 now allocates regular inodes/data blocks and indirect pointer blocks, creates subdirectories with `.`/`..`, updates group/superblock free counters and directory link counts, and grows regular files. QEMU test creates `/app/bin/node`, imports it into VFS, edits it through the VFS, syncs it to ext2, reboots, verifies contents and runs `e2fsck -fn`. Deletion and symlink propagation remain unsupported.

- **G2 Guardian write protection.** The VirtIO block driver detects Guardian-formatted disks by validating both metadata tables and rejects sector writes and byte ranges intersecting the protected LBA 2048–34815 zone before issuing I/O. This covers direct sector writes, unaligned read-modify-write and cache write-back. `scripts/test-guardian-protection.py` boots the Guardian kernel with a cloned disk attached as VirtIO, attempts an in-zone write and a cross-boundary byte write, and verifies the protected 16 MiB SHA-256 is unchanged.
- **H8 ext2/VFS integration completed for the current VirtIO path.** Recursive directory import to `/mnt`, explicit recursive sync to ext2, nested directory/file creation, allocation and indirect blocks. QEMU persistence tests cover 100 KiB data, cache eviction, nested `/app/bin/node` update, reboot and `e2fsck -fn`; `scripts/test-storage.sh` separately verifies VirtIO block persistence.

- **H9 foundation: private futex ABI.** Added x86-64/i386/AArch64 syscall mappings for `futex`, `FUTEX_WAIT_PRIVATE` value checks and relative timeouts, `FUTEX_WAKE_PRIVATE` with Linux-style wake limits, scheduler wait/wake support, and an `iron-check` QEMU smoke test. Shared futexes and actual pthread operation remain blocked on shared-VM thread cloning, robust lists, and TID-clear wakeups.

- **H9 eventfd2.** Added counter and semaphore eventfd descriptors, 64-bit read/write semantics, nonblocking `EAGAIN`, close-on-exec, scheduler wakeups and `poll` readiness. Syscall mappings and runtime wrapper cover x86-64, i386 and AArch64. `iron-check` exercises counter accumulation, semaphore decrements and empty nonblocking reads in QEMU x86-64/i386.

- **H9 private file-backed mmap.** `MAP_PRIVATE` can now map regular VFS files into private anonymous pages, copies data in bounded chunks at the requested page-aligned offset, zero-fills the remainder and applies the final W^X protection after population. Shared mappings remain explicitly unsupported. Unit coverage verifies contents and zero-filled tail.

- **Roadmap reset: Node.js and web-development platform.** Reworked the master plan and both READMEs to make the real H9 acceptance goal explicit: Node/V8, npm, TypeScript, Vite, Astro, React, Express and Next.js, including production builds and serving web apps. Split H9 into ABI/threads, dynamic ELF/glibc, runtime APIs, SMP, Node, package tooling and frameworks; made H10 networking/TLS a parallel dependency for online package installation. Marked the already-tested H8 persistence path and G2 Guardian write protection accurately, corrected H7 signal/TTY status, and documented the policy of reserving `test-all.sh` for major milestones.

## [Unreleased]

### Added
- **H8.5 ext2 mutation sync and block reclamation.** VFS-to-ext2 sync now propagates deleted names, renames, file truncation/replacement, empty-directory removal and fast/block-backed symlinks. The ext2 allocator frees direct, single-, double- and triple-indirect trees, inode bitmap entries and group/superblock free counters. `scripts/test-ext2.sh` now exercises a 100 KiB file truncated to 1 KiB, file deletion, nested rename/directory removal, fast and long symlinks, reboot persistence and `e2fsck -fn`; QEMU x86-64 passes with a clean filesystem.
- **IRON Browser B1 — engine on Linux and inside IRON OS.** New separate workspace `apps/iron-browser/` (own code only, `Cargo.lock` lists no third-party crates). `no_std` + `alloc` crates: `iron-dom`, `iron-html` (tokenizer, raw text, character references, implied html/head/body, auto-closing), `iron-css` (parser, type/class/ID/descendant/child selectors, specificity, UA/author/inline/`!important` cascade, inheritance), `iron-layout` (box model, auto margins, sibling margin collapsing, anonymous blocks, line breaking, `<br>`, `pre`, `text-align`, list markers), `iron-paint` (display list, software rasterizer, original 5×9 bitmap font with Spanish accents, 1-bit IRON logo, PPM and PNG encoders with own CRC-32/Adler-32) and `iron-browser-core` (shared pipeline, monochrome chrome bar, self-test). `iron-browser-linux` reads local HTML and writes PNG/PPM. `iron-browser-iron` is a static `iron-rt` ELF packed by `scripts/user_build.rs` as `/bin/iron-browser` for x86-64, x86-32 and AArch64. It uses only `read`, `write`, `openat`, `close`, `brk` and `exit_group`. `scripts/test-iron-browser.sh` runs 34 unit tests and the Linux render, then boots QEMU x86-64/x86-32, runs `iron-browser --self-test` and a file written to `/tmp`, and checks that the report (DOM, layout, display list, pixel checksum) is byte-identical to Linux. AArch64 is built but not run here (no `qemu-system-aarch64`). Not implemented yet: window, images, network/TLS, JavaScript, flexbox/grid, `text-transform`.
- `test-user.sh` now expects 12 initramfs files (`/bin/iron-browser` added).
- **IRON Browser networking (B5, Linux).** New `iron-net` crate written from scratch (`no_std` + `alloc`): SHA-256/384/512, HMAC, HKDF, X25519, AES-GCM, ChaCha20-Poly1305, RSA PKCS #1 v1.5/PSS, ECDSA P-256/P-384, DER/X.509 chain validation, TLS 1.3 client, HTTP/1.1 (redirects, chunked, cookies, POST) and URLs. Checked against RFC/FIPS vectors, the RFC 8448 key schedule and the system root certificates. On Linux the browser opens real HTTPS sites and searches (DuckDuckGo Lite by default; `!g`, `!b`, `!w` for Google, Bing, Wikipedia). Forms work without JavaScript (text fields, checkboxes, radios, selects, buttons; GET and POST). Google search itself still rejects browsers without JavaScript. In IRON OS network addresses show an offline page until H10.
- **IRON Browser interactive text mode.** Typing `iron-browser` in IRON OS opens a full-screen monochrome browser on the 80×25 console: address bar, half-block IRON logo, status bar, scrolling, link focus with Tab, Enter to follow, `g` for addresses/files/searches, history and `iron://inicio`/`demo`/`ayuda` pages. The engine output is mapped to a character grid (bold, underline, box-drawing borders, list markers). It uses raw console mode through `TCGETS`/`TCSETS` (ICANON/ECHO/ECHOE/ISIG cleared, restored on exit), `TIOCGWINSZ` and `getcwd`. Network addresses and searches show an explicit offline page (no network until H10/B5). The Linux binary opens the same browser in a terminal. The QEMU smoke test drives a real key-press session on x86-64 and x86-32; 43 unit tests.
- **H9.3 epoll API (x86-64/i386/AArch64 syscall mappings).** Added `epoll_create1`, `epoll_ctl`, `epoll_pwait` with a NULL temporary signal mask, and the `epoll_wait` equivalent, plus a packed 12-byte runtime wrapper. Supports level-triggered, edge-triggered and one-shot delivery over the existing readiness/wakeup mechanism. `iron-check` and `scripts/test-epoll.sh` verify level, edge, re-arm, one-shot and deletion in QEMU x86-64/i386. `epoll_pwait` with a non-NULL signal mask, nested epoll, `timerfd` and `signalfd` remain unsupported; edge detection currently uses a global wake epoch and may cause spurious notifications.

### Planned
- **Extra project — IRON Browser.** Added a separate roadmap for a from-scratch Rust browser engine (HTML/DOM, CSS/layout, software rendering, own JavaScript VM, networking and IRON OS integration). It is explicitly non-blocking for the OS milestones and must remain outside the kernel.


### Added
- **H9.2 first dynamic ELF handoff (`PT_INTERP`, x86-64).** The ELF parser now validates and records a bounded absolute interpreter path. The process loader maps the main executable and its `ET_DYN` interpreter into one user address space, supplies `AT_BASE`/`AT_ENTRY` and the main executable's program-header metadata, then starts at the interpreter entry. `scripts/test-dynamic-elf.sh` boots QEMU with a small project-owned interpreter and PIE test program; the interpreter verifies auxv, jumps to the program and the program exits with code 23. This is only the initial handoff: relocations, `DT_NEEDED`, shared-library loading, ELF TLS, `ld-linux` and glibc compatibility remain incomplete.
- **H9.3 monotonic clock semantics.** `clock_gettime(CLOCK_MONOTONIC)` and i386 `clock_gettime64` use the uptime counter with their correct 32-/64-bit `timespec` layouts. Unsupported clock IDs now return `EINVAL` instead of incorrectly presenting uptime as `CLOCK_REALTIME`; a wall clock and sleep/timer APIs remain pending.
- **Process lifecycle hardening (H7.2.1).** `fork`/`execve`/`wait4` tests cover a failed status-pointer copy (`EFAULT`) followed by a successful retry, and distinguish a normal exit status of 139 from a process terminated by SIGSEGV. Process-table inspection no longer consumes a zombie; reaping happens only after the wait status has been copied to user memory. Non-null `rusage` pointers and stopped/continued wait options return `ENOSYS` until resource accounting and signal states exist.
- **Process groups and sessions (H7.3.1, partial).** Implemented `getpgid`, `getpgrp`, `setpgid`, `getsid` and `setsid`, including parent/child, same-session, pre-`execve` and session-leader checks. The cross-architecture `iron-check` covers group changes and new sessions; QEMU runtime passed on x86-64 and x86-32. AArch64 compiles but could not be run on this host because `qemu-system-aarch64` is unavailable.
- **Real `vfork` (H7.2.2).** `CLONE_VM|CLONE_VFORK` shares a counted address-space owner and blocks the parent until the child execs or exits. The runtime syscall wrapper is an inline leaf so the child cannot overwrite a live parent wrapper frame. `iron-check` verifies shared writes, successful exec and exit-without-exec on x86-64 and x86-32.
- **Console raw/canonical `termios` (H7.4.1, partial).** `TCGETS`, `TCSETS`, `TCSETSW` and `TCSETSF` now read/apply a real console mode; `ICANON`, `ECHO` and `ECHOE` are supported. Noncanonical reads use `VMIN=1`, `VTIME=0` and return as soon as a byte arrives; `O_NONBLOCK` now returns `EAGAIN` rather than sleeping when input is not ready; `TCSETSF` atomically flushes pending input. The QEMU `iron-check` switches to raw, reads a byte sent over serial and restores canonical mode on x86-64 and x86-32. Full signals, other termios flags, timed reads and ptys remain unsupported. AArch64 runtime awaits an available QEMU system emulator.
- **Unix pipes and real `poll`/`ppoll` (H7.1).** In-memory pipes (`crates/iron-core/src/pipe.rs`), `pipe`/`pipe2` (`O_NONBLOCK`, `O_CLOEXEC`), `ioctl(FIONREAD)`, `fstat` (`S_IFIFO`), automatic reference-counted end closing (`EOF`/`POLLHUP` and `EPIPE`/`POLLERR`), scheduler timeout waits (`sched::wait_until_timeout`), and live `poll`/`ppoll` readiness on pipes and console TTY across x86-64, x86-32 and AArch64.
- **Files (H6).** In-memory file tree (tmpfs) with Linux path rules, created at boot with `/bin`, `/dev`, `/etc`, `/home`, `/root`, `/tmp`, `/usr` and `/var`.
- **File system calls** on x86-64, i386 and AArch64: per-process descriptors, `openat`, `read`/`write`, `readv`/`writev`, `pread64`/`pwrite64`, `lseek`, `getdents64`, `stat` family, `mkdir`, `unlink`, `rename`, `symlink`, `readlink`, `getcwd`, `chdir`, `dup`, `fcntl`, `truncate`, `access`, `chmod` and `umask`.
- **Built-in & per-arch initramfs.** Own cpio "newc" packer (`build.rs`, from `rootfs/` plus concatenated per-architecture `/bin` archives) and reader (`crates/iron-core/src/initramfs.rs`); every kernel unpacks `/etc`, `/usr/share/iron` and `/bin` at boot.
- **Own Rust user-space runtime and multi-call utilities (`crates/iron-rt`, `crates/iron-box`).** Minimal `#![no_std]` runtime (`_start`, `brk` allocator, Linux syscalls on x86-64, x86-32 and AArch64, panic exit) and static `ironbox` binary providing `ls`, `cat`, `echo`, `pwd`, `mkdir`, `rmdir`, `rm`, `mv`, `ln`, `touch`, `stat`, `uname`, `true` and `false` as links under `/bin` (including `/bin/busybox`).
- **Executing `/bin` programs from the terminal.** `run <prog> [args...]` and `/bin/<cmd>` commands resolve ELF binaries in `/bin` or by path, pass `argv`, inherit the shell working directory and handle `utimensat` timestamps cleanly.
- Devices `/dev/null`, `/dev/zero`, `/dev/random`, `/dev/urandom` and `/dev/console` are present. Random-device reads return `ENOSYS` until a CSPRNG is available; the console answers terminal requests (`isatty`).

### Changed
- Unsupported shared-process clone modes (`CLONE_VM` alone, `CLONE_THREAD`, `CLONE_FILES`, `CLONE_CHILD_CLEARTID` and other unimplemented combinations) return `ENOSYS`; only the `CLONE_VM|CLONE_VFORK` combination has the blocking shared-address-space semantics. `set_robust_list` also returns `ENOSYS` until robust futexes exist.
- Signal-handler, signal-mask and alternate-stack installation calls return `ENOSYS` until signal delivery is implemented; querying the default/empty state remains supported. Console `termios` now supports canonical/raw toggling, `ECHO`/`ECHOE`, `VMIN=1`/`VTIME=0` and input flushing on `TCSETSF`; unsupported signals, timers, transformations and ptys are not accepted.
- Nonblocking console reads use a non-sleeping TTY readiness path; canonical reads return `EAGAIN` until a line is complete, and raw reads return `EAGAIN` until one byte is available.
- Fixed an out-of-bounds read in the `bcmp` unit test: both comparison buffers now have the requested six bytes.
- The post-it reader now walks `DocumentFragment` children, so centered README header/logo blocks render instead of disappearing.
- Memory syscalls reject behavior the page-table layer cannot enforce: `MAP_SHARED`, file-backed mappings, `PROT_NONE` and write/execute-only protections. `madvise` validates mapped ranges; only non-mutating advice is accepted. `munmap` rejects zero-length and overflowed ranges, failed non-fixed mappings no longer consume the address-space hint, and `mmap`/`mprotect` refuse writable+executable mappings (`W^X`).
- `getrandom()` returns `ENOSYS` unless the caller explicitly requests `GRND_INSECURE`; `/dev/random` and `/dev/urandom` reads also return `ENOSYS` until a CSPRNG is implemented. Non-null `set_tid_address` and unsupported `prlimit64` operations no longer report success without a futex wake or tracked resource limit.
- **Native loader above 1 MiB (H6.4 step 0).** `boot/mbr.asm` now bounces native x86-64 and x86-32 kernels to `0x100000` (4 MiB low kernel limit) to lift the old 512 KiB real-mode ceiling; Guardian preserves low-memory loading with `-D LOAD_LOW=1`.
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
