# Current build targets

Each target is built as a separate freestanding kernel image:

- `x86_64-unknown-none` — existing kernel target.
- `i686-unknown-linux-gnu` — freestanding x86-32 image in `platforms/x86_32/`, linked with `rust-lld` and `-nostdlib`; boots via Multiboot2.
- `armv7a-none-eabi` — ARMv7/AArch32 bring-up image now builds in `platforms/armv7/`.
- `aarch64-unknown-none` — AArch64 bring-up image now builds in `platforms/aarch64/`.

Do not add all targets to one Cargo build. Each architecture gets its own target specification, linker script, boot image, feature baseline and test suite. Shared Rust crates/modules must remain `no_std` and avoid architecture-specific assumptions.
