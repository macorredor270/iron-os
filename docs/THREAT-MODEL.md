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
- **Signal support is partial.** Basic `kill`/`tkill`/`tgkill`, process-directed pending signals, masks, one-argument handlers, `rt_sigreturn`, default dispositions and foreground Ctrl-C delivery are implemented and QEMU-tested on x86-64/i386. `SA_SIGINFO`, alternate signal stacks, thread-directed delivery and full stop/continue job-control semantics remain incomplete.
- **Memory mapping is deliberately limited.** Private anonymous and private file-backed mappings are supported, with file data copied into private pages and final W^X protection applied. `MAP_SHARED`, full copy-on-write semantics, `PROT_NONE` and write-only/execute-only protections remain unsupported. Writable-and-executable (`W|X`) mappings are rejected with `EPERM`; JIT-compatible transitions need explicit validation. `madvise` accepts only supported non-mutating hints.
- **Limited shared-address-space ABI.** `vfork` is implemented with a counted shared address-space owner; private futex wait/wake and `eventfd2` are also available. General `CLONE_VM`/`CLONE_THREAD`, shared futex semantics, robust-futex registration, clear-child-TID wakeups and thread-safe concurrent address-space operations remain incomplete. `set_robust_list` returns `ENOSYS`.
- **Limited terminal ABI.** The single global console supports canonical/raw mode, `ECHO`/`ECHOE` and noncanonical `VMIN=1`/`VTIME=0`. It does not provide per-process TTY state, timed reads, full input/output flag processing, ptys, foreground process groups or signal generation. Unsupported settings return `ENOSYS` rather than being silently accepted.
- **Static ELF only.** The dynamic ELF interpreter (`PT_INTERP`), relocations, TLS ELF and shared-library loader are pending. Shebang interpreter resolution is implemented for the current static executable path.
- **Storage is an early persistent implementation.** VirtIO block I/O, write-back cache and ext2 import/sync are tested across reboot. The VFS/ext2 path is not yet a fully live mount and still lacks complete deletion, rename, symlink and partition support. Guardian-region write protection currently applies to the VirtIO path; future storage drivers must enforce the same policy.
- **No network stack yet.** TCP/IP, sockets, remote login and network-facing services remain planned.
- **No cryptographically secure random source.** `getrandom()` without `GRND_INSECURE` returns `ENOSYS`; only an explicit `GRND_INSECURE` request receives the xorshift64* stream. `/dev/random` and `/dev/urandom` nodes exist, but reads return `ENOSYS` until a CSPRNG is available. The process-local xorshift source is not suitable for keys, session secrets, tokens or salts. Guardian's password salt source is also not a certified CSPRNG.
- **Boot integrity is not a signed chain.** SHA-256 compares kernel bytes with a digest in a disk table, but the table and image are not authenticated by a signature or hardware root of trust. An attacker with offline write access can replace both. Native BIOS boot does not provide Secure Boot.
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
