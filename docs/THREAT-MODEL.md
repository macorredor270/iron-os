# IRON OS security direction

## Security goals

1. Keep privileged code small and auditable.
2. Avoid third-party runtime libraries and imported kernel code.
3. Make memory ownership explicit; use Rust's type system where it can enforce invariants.
4. Isolate unsafe operations in small, documented hardware-facing modules.
5. Establish a strict memory policy before adding complex subsystems.
6. Prefer fail-closed behavior during early boot.

## Current security gaps

This bootstrap is not yet a hardened OS:

- Temporary identity mapping is broad and executable/writable.
- No IDT or exception handlers are installed.
- No privilege separation or userspace exists.
- No cryptographic boot verification or Secure Boot support exists.
- The native BIOS loader does not yet authenticate the kernel image.
- The bootloader trusts the disk contents and BIOS EDD implementation.
- No DMA isolation, IOMMU policy, or device model exists.

## Required hardening sequence

1. Implement a bounded BIOS E820 memory-map handoff in the native loader.
2. Replace temporary identity maps with explicit page tables; enforce W^X, NX where supported, supervisor-only mappings, and guard pages.
3. Add CPUID feature discovery and validate required CPU features before enabling them.
4. Build a minimal GDT, TSS, IDT and exception handlers with safe panic reporting.
5. Add a memory allocator with checked arithmetic, ownership boundaries and metadata validation.
6. Add cryptographic image verification and a key-management/update design before claiming verified boot.
7. Add privilege separation, syscall boundary and a minimal userspace before networking or complex drivers.

## Performance principles

- No allocator or dynamic dispatch in the first boot path.
- No background services in the kernel.
- Keep interrupt-disabled windows short once interrupt support exists.
- Measure boot latency, memory overhead and syscall/IPC costs rather than optimizing by intuition.
