#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# The website (web/) must be able to read docs/PLAN.md and the .md files.
node "$ROOT/web/scripts/check.mjs"

# The three architectures must have the same features; nothing else runs until they do.
python3 "$ROOT/tools/check-parity.py"

# Formatting of every crate.
for manifest in platforms/x86_64/Cargo.toml kernel/Cargo.toml userland/iron-rt/Cargo.toml \
    userland/iron-alloc/Cargo.toml userland/iron-box/Cargo.toml platforms/x86_32/Cargo.toml \
    platforms/aarch64/Cargo.toml platforms/armv7/Cargo.toml guardian/Cargo.toml; do
    cargo fmt --manifest-path "$ROOT/$manifest" --check
done
cargo fmt --manifest-path "$ROOT/apps/iron-browser/Cargo.toml" --all --check

cargo test --manifest-path "$ROOT/kernel/Cargo.toml" --target x86_64-unknown-linux-gnu --features alloc
cargo test --manifest-path "$ROOT/userland/iron-alloc/Cargo.toml" --target x86_64-unknown-linux-gnu
cargo test --manifest-path "$ROOT/userland/iron-box/Cargo.toml" --target x86_64-unknown-linux-gnu
"$ROOT/tools/tests/test-native-boot.sh"
"$ROOT/tools/tests/test-memory.sh"
"$ROOT/tools/tests/test-interrupts.sh"
"$ROOT/tools/tests/test-user.sh"
# Corrupt ext2/ext4 images are rejected and a failed overwrite keeps the old file.
"$ROOT/tools/tests/test-ext2-corrupt.sh"
# H9: real host glibc — POSIX threads and the dynamic loader (ld-linux).
"$ROOT/tools/tests/test-h9-glibc.sh"
# IRON Browser B1: unit tests, Linux render and the same engine as an IRON OS
# user process (x86_64, x86_32; AArch64 runs when its QEMU is installed).
"$ROOT/tools/tests/test-iron-browser.sh" x86_64 x86_32 aarch64
# x86 32-bit: own BIOS loader always; GRUB compatibility when installed.
"$ROOT/platforms/x86_32/test-qemu.sh"
# Optional compatibility check: boot the x86-64 ELF through an external GRUB.
# GRUB is only a test harness here; it is never part of IRON OS output.
if command -v grub-mkrescue >/dev/null; then
    "$ROOT/tools/tests/test-grub-boot.sh"
else
    echo "SKIP: GRUB Multiboot2 -> x86-64 (grub-mkrescue not installed)"
fi
"$ROOT/platforms/aarch64/build.sh"
"$ROOT/platforms/armv7/build.sh"
# Guardian (G1): MBR -> Guardian -> IRON OS x86-64/x86-32, password, rescue.
"$ROOT/guardian/build.sh" >/dev/null
python3 "$ROOT/tools/tests/test-guardian.py"
python3 "$ROOT/tools/tests/test-guardian-snapshot.py"
python3 "$ROOT/tools/tests/test-guardian-protection.py"
rustc --edition 2024 --test "$ROOT/guardian/src/lz.rs" -o "$ROOT/build/lz-test"
rustc --edition 2024 -O --test "$ROOT/tools/pack.rs" -o "$ROOT/build/pack-test"
"$ROOT/build/pack-test"
"$ROOT/build/lz-test"
# Own UEFI loader and Limine (each skips itself when its tools are missing).
"$ROOT/tools/tests/test-uefi-boot.sh"
"$ROOT/tools/tests/test-limine-boot.sh"
# Hito T: USB boot on a PC without serial port, VGA screen and keyboard.
python3 "$ROOT/tools/tests/test-pc-console.py"
# Interactive serial tests: x86_64, x86_32 and, when QEMU ARM is installed, AArch64/ARMv7.
python3 "$ROOT/tools/tests/test-terminal.py"
# Storage and ext2/ext4.
for t in storage ext2 ext2-ahci ext2-nvme ext2-part ext2-blocksizes ext2-multigroup \
    ext2-live ext2-crash ext2-stress ext4 ext4-default ext4-sparse ext4-index \
    ext4-journal ext4-crash; do
    "$ROOT/tools/tests/test-$t.sh"
done
# Processes, networking and graphics; iron-net needs Internet on the host.
for t in dynamic-elf epoll job-control shells tools net-server h9-node iron-gui iron-desktop iron-net usb-input; do
    "$ROOT/tools/tests/test-$t.sh"
done
echo "All boot tests, terminal tests and cross-architecture builds passed (see SKIP lines above, if any)."
