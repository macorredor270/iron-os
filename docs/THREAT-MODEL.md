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

- **No multi-user security model.** `getuid`, `geteuid`, `getgid` and `getegid` currently return zero. There are no users, groups, DAC permissions enforced as a security boundary, ACLs or capabilities.
- **No per-program sandbox yet.** The planned H7.6 policy (declared file/network/device permissions, syscall filtering and per-process views) is not implemented.
- **Signals are not implemented.** Attempts to install `rt_sigaction`, `rt_sigprocmask` or `sigaltstack` return `ENOSYS`; signal delivery and `rt_sigreturn` remain pending. Basic process-group/session syscalls (`getpgid`, `getpgrp`, `setpgid`, `getsid`, `setsid`) are implemented, but job control and foreground-terminal signal delivery are not. Console `termios` deliberately reports `ISIG` disabled because Ctrl-C does not generate a process signal.
- **Memory mapping is deliberately limited.** Only private anonymous mappings are accepted; `MAP_SHARED`, file-backed mappings, `PROT_NONE` and write-only/execute-only protections return `ENOSYS`. The `mmap`/`mprotect` syscall path rejects writable-and-executable (`W|X`) mappings with `EPERM`. The page-table API cannot currently represent those permissions safely. `madvise` validates mapped pages and accepts only non-mutating hints; residency-changing advice returns `ENOSYS`.
- **Limited shared-address-space ABI.** `vfork` is implemented with a counted shared address-space owner; the parent blocks until the child execs or exits. `CLONE_VM` by itself, `CLONE_THREAD`, `CLONE_FILES`, `CLONE_CHILD_CLEARTID` and other unsupported clone combinations return `ENOSYS`. General shared-VM threads, futexes, robust-futex registration and thread-safe concurrent address-space operations are not implemented. `set_robust_list` also returns `ENOSYS`.
- **Limited terminal ABI.** The single global console supports canonical/raw mode, `ECHO`/`ECHOE` and noncanonical `VMIN=1`/`VTIME=0`. It does not provide per-process TTY state, timed reads, full input/output flag processing, ptys, foreground process groups or signal generation. Unsupported settings return `ENOSYS` rather than being silently accepted.
- **Static ELF only.** The dynamic ELF interpreter (`PT_INTERP`) and dynamic loader are pending. Shebang interpreter resolution is implemented for the current static executable path.
- **Volatile storage only.** The VFS is an in-memory tree populated from initramfs. There is no persistent disk filesystem or storage-driver write policy yet.
- **No network stack.** There is no TCP/IP, socket transport, remote login or network-facing service.
- **No cryptographically secure random source.** `getrandom()` without `GRND_INSECURE` returns `ENOSYS`; only an explicit `GRND_INSECURE` request receives the xorshift64* stream. `/dev/random` and `/dev/urandom` nodes exist, but reads return `ENOSYS` until a CSPRNG is available. The process-local xorshift source is not suitable for keys, session secrets, tokens or salts. Guardian's password salt source is also not a certified CSPRNG.
- **Boot integrity is not a signed chain.** SHA-256 compares kernel bytes with a digest in a disk table, but the table and image are not authenticated by a signature or hardware root of trust. An attacker with offline write access can replace both. Native BIOS boot does not provide Secure Boot.
- **Guardian zone enforcement is incomplete.** Guardian can verify and restore its known-good kernel copy, but H8/G2 still needs the kernel's storage layer to prevent root from writing the Guardian region. A physically writable disk can also be modified offline.
- **No DMA isolation or IOMMU policy.** Device access and DMA are not yet governed by an isolation model.
- **One active CPU.** Secondary ARM CPUs are parked; SMP, cross-CPU locking and interrupt routing policies are pending.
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
