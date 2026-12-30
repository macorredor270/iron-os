# IRON OS security model and current gaps

IRON OS is an early-development operating system. The mechanisms below reduce some classes of accidental cross-process damage, but they do not make the current system suitable for production or hostile multi-user workloads.

## Security goals

1. Keep privileged code small and auditable.
2. Keep the kernel and boot/recovery code original; avoid third-party kernel/runtime code.
3. Make physical-memory ownership explicit and validate user pointers at syscall boundaries.
4. Isolate unsafe operations in small, documented hardware-facing modules.
5. Fail closed when an operation is not implemented; do not claim that a security control is active when it is a stub.
6. Measure and test boot, process isolation and failure recovery before adding complex subsystems.

## Mechanisms implemented today

- **Privilege boundary:** x86-64 and x86-32 run user programs in ring 3; AArch64 runs them in EL0. Kernel code runs at the corresponding privileged level.
- **Separate address spaces:** each process receives its own user page tables. `fork` deep-copies mapped user pages; a user fault terminates that process rather than intentionally taking down the kernel.
- **Validated syscall memory access:** common syscall code copies data through architecture-provided user-memory checks rather than blindly dereferencing user pointers.
- **Page protections:** user mappings can be made read-only or executable according to the supported page-table features. x86-32 has no NX support in its current paging mode.
- **Recovery checks:** Guardian verifies active/protected kernel payloads against SHA-256 values stored in disk tables. The rescue password is stored as PBKDF2-HMAC-SHA256 output with a salt.

## Current security gaps

- **Users are not yet a security boundary.** The kernel has credentials, file permissions, set-id exec, root-only `reboot(2)` and checks on signals, low ports and `/proc/<pid>/exe`, but none of it has been executed or tested. Connecting to an `AF_UNIX` socket needs write permission on its file and search on its directories; sandboxed programs cannot use socket paths; passed descriptors keep their rights, as on Linux. A process that ignores `SIGTTOU` can still change the settings of a console it inherited, and the console has no owning session, so another session may take it once its foreground group is gone. Missing: a review of network calls under load; ext2 owner persistence exercised on a disk image; a login that starts sessions without root. The kernel console shell is root. No dynamic loader is part of this tree, so ignoring `LD_*` under `AT_SECURE` depends on the loader an image brings.
- **No multi-user security model.** `getuid`, `geteuid`, `getgid` and `getegid` currently return zero. There are no users, groups, DAC permissions enforced as a security boundary, ACLs or capabilities.
- **Per-program sandbox without private views.** H7.6 reads declarative policies from `/etc/iron/sandbox.conf` (file prefixes, network, devices, `spawn`, `exec`, signals) and the dispatcher denies undeclared operations with `EPERM` before touching user memory. It is lexical, not a private file/process view, and has no per-syscall allow-list yet.
- **Signal support is partial.** Basic `kill`/`tkill`/`tgkill`, process-directed pending signals, masks, one-argument handlers, `rt_sigreturn`, default dispositions and foreground Ctrl-C delivery are implemented and QEMU-tested on x86-64/i386. `SA_SIGINFO`, alternate signal stacks, thread-directed delivery and full stop/continue job-control semantics remain incomplete.
- **Memory mapping is deliberately limited.** Private anonymous and private file-backed mappings are supported, with file data copied into private pages and final W^X protection applied. `MAP_SHARED`, full copy-on-write semantics, `PROT_NONE` and write-only/execute-only protections remain unsupported. Writable-and-executable (`W|X`) mappings are rejected with `EPERM`; JIT-compatible transitions need explicit validation. `madvise` accepts only supported non-mutating hints.
- **Limited shared-address-space ABI.** `vfork` is implemented with a counted shared address-space owner; private futex wait/wake and `eventfd2` are also available. General `CLONE_VM`/`CLONE_THREAD`, shared futex semantics, robust-futex registration, clear-child-TID wakeups and thread-safe concurrent address-space operations remain incomplete. `set_robust_list` returns `ENOSYS`.
- **Terminal ABI still partial.** Console and Unix98 PTYs support canonical/raw mode, `ECHO`/`ECHOE`, `ISIG`, all four `VMIN`/`VTIME` combinations, controlling terminals and foreground process groups with job control. Remaining gaps are minor line-discipline transformations and full input/output flag processing; unsupported settings return `ENOSYS` rather than being silently accepted.
- **Dynamic ELF only at the entry handoff.** `PT_INTERP` loads a PIE and an `ET_DYN` interpreter and transfers control with `AT_BASE`/`AT_ENTRY`; relocations, TLS ELF, `DT_NEEDED`, shared-library loading and glibc compatibility remain pending. Shebang resolution works for the static path.
- **Storage is a live mount with a single-slot redo journal.** VirtIO block I/O, write-back cache and ext2 survive reboot, including deletion, rename, truncation and symlinks. `mount-ext2` keeps `/mnt` live: a thread compares the VFS with its last snapshot every 200 ms and persists what changed, and each file update goes through `.iron-journal` (payload, CRC-checked commit, apply, checkpoint) so a crash before the commit keeps the previous version and one after it is replayed on the next mount. Limits: one record at a time, files up to 61 KiB with 1 KiB blocks are journalled (larger ones are written directly), deletions are not journalled, and the ext2 metadata itself is still unprotected by a transaction. The volume may live on the whole disk or on an MBR/GPT partition. Three drivers share one dispatcher (`block.rs`): VirtIO, AHCI and NVMe. ext4 volumes mount with `extent`, `flex_bg`, `64bit`, `metadata_csum`/`metadata_csum_seed`, `dir_index`, `uninit_bg`, `orphan_file` and `has_journal`: CRC-32C verifies the superblock, group descriptors, inodes, bitmaps, extent blocks and directory blocks, an indexed directory is linearised on its first mutation, and a pending jbd2 transaction is replayed at mount. That protects against silent metadata corruption but is not a repair tool: the driver verifies and rejects, it does not rebuild; the live mount still writes through the single-slot `.iron-journal` rather than jbd2 transactions, deletions remain unjournalled, and external journals, `bigalloc`, `inline_data`, `encrypt`, `casefold`, `verity`, journal checksums and volumes above 2^32 blocks are refused. Guardian-region write protection is enforced in the dispatcher, so it covers all three drivers; `tools/tests/test-guardian-protection.py IRON_GUARDIAN_DEVICE=…` proves it on each. Guardian-region write protection is enforced in the dispatcher, so it covers all three drivers; `tools/tests/test-guardian-protection.py IRON_GUARDIAN_DEVICE=…` proves it on each.
- **Local networking only; services have no access control.** VirtIO-net, IPv4/ICMP/UDP, DHCP, DNS, TCP client and server sockets (`bind`/`listen`/`accept4`), `sendmsg`/`recvmsg`, `poll`/`epoll` and an internal 127.0.0.1 loopback work. Any process, with no privilege separation or firewall, can bind and listen on the interface address or loopback; a service exposed by binding the external address is reachable by peers. The listener has a bounded backlog but no SYN cookies or duplicate-SYN accounting, and TCP has a bounded out-of-order receive buffer plus triple-duplicate-ACK retransmit and SACK, so handshake floods remain the main degradation path. IPv6, network interrupts (polling every 2 ms), remote login and TLS servers remain planned.
- **Randomness depends on a seed.** ChaCha20 seeded from virtio-rng backs `getrandom()` without `GRND_INSECURE`, `/dev/random` and `/dev/urandom`; without a seed these return `ENOSYS` rather than predictable bytes. `GRND_INSECURE` still uses the process-local xorshift, which is unsuitable for keys, tokens or salts. Guardian's password salt source is not a certified CSPRNG.
- **Boot integrity is not a signed chain.** SHA-256 compares kernel bytes with a digest in a disk table, but the table and image are not authenticated by a signature or hardware root of trust. An attacker with offline write access can replace both. Native BIOS boot does not provide Secure Boot.
- **The loader checksum is not secure boot.** The BIOS boot sector checks a CRC-32 of the image it loads, which catches corruption only: whoever can write the disk can rewrite loader and checksum. The Guardian `boot lba` command starts an unverified Multiboot2 image chosen by the authenticated operator.

- **Snapshots cover the boot disk only.** Guardian snapshots (system area and primary and logical MBR partitions, about 5 MiB compressed) live inside the protected zone. On a Guardian disk the kernel also refuses writes to LBA 0–2047 (MBR and Guardian image); software that bypasses the kernel block layer or writes the disk offline is not covered. Snapshots are not encrypted, and their hashes detect damage, not an attacker who can write the disk offline.

- **Guardian zone enforcement is incomplete.** Guardian can verify and restore its known-good kernel copy, but H8/G2 still needs the kernel's storage layer to prevent root from writing the Guardian region. A physically writable disk can also be modified offline.
- **No DMA isolation or IOMMU policy.** Device access and DMA are not yet governed by an isolation model.
- **One active CPU.** Secondary CPUs are not yet brought online; SMP, cross-CPU locking and interrupt routing policies are pending.
- **No UEFI or Secure Boot.** Real server/VPS boot support remains on the roadmap.

## Hardening sequence

1. Finish process lifecycle, signal semantics and the per-program sandbox before claiming a complete process isolation model.
2. Implement persistent storage with explicit block-range protections for the Guardian zone; test that even root cannot overwrite it through the OS.
3. Replace the non-cryptographic random generator with a properly seeded CSPRNG and hardware entropy sources where available.
4. Define signed update/boot metadata and key provisioning before claiming authenticated or verified boot.
5. Add DMA/IOMMU policy and SMP-safe locking before enabling multi-device or multi-CPU operation.
6. Add UEFI and validate each real hardware profile separately.

## Performance principles

- Keep the first boot path free of unnecessary allocation and dynamic dispatch.
- Keep background work out of the kernel where practical.
- Keep interrupt-disabled windows short.
- Measure boot latency, memory overhead and syscall/IPC costs rather than optimizing by intuition.
