#!/usr/bin/env bash
# IRON OS's own UEFI loader under OVMF: FAT image -> BOOTX64.EFI -> kernel.
# Uses only files in a temporary directory; the host's EFI variables are not touched.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
OVMF=/usr/share/edk2/x64
for tool in qemu-system-x86_64 mkfs.fat mmd mcopy rustup; do
    command -v "$tool" >/dev/null || { echo "SKIP: UEFI boot ($tool not installed)"; exit 0; }
done
[[ -r $OVMF/OVMF_CODE.4m.fd && -r $OVMF/OVMF_VARS.4m.fd ]] ||
    { echo "SKIP: UEFI boot (OVMF firmware not found in $OVMF)"; exit 0; }
export UEFI_TARGET="${UEFI_TARGET:-x86_64-unknown-uefi}"
rustup target list --installed | grep -qx "$UEFI_TARGET" ||
    { echo "SKIP: UEFI boot (Rust target $UEFI_TARGET not installed)"; exit 0; }

cargo test --manifest-path bootloader/uefi/Cargo.toml --target x86_64-unknown-linux-gnu
./tools/build.sh >/dev/null
./bootloader/uefi/build.sh x86_64 >/dev/null

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
truncate -s 64M "$WORK/esp.img"
mkfs.fat -F 32 "$WORK/esp.img" >/dev/null
mmd -i "$WORK/esp.img" ::/EFI ::/EFI/BOOT ::/iron
mcopy -i "$WORK/esp.img" build/uefi/EFI/BOOT/BOOTX64.EFI ::/EFI/BOOT/BOOTX64.EFI
mcopy -i "$WORK/esp.img" platforms/x86_64/target/x86_64-unknown-none/release/iron ::/iron/iron.elf
cp "$OVMF/OVMF_VARS.4m.fd" "$WORK/vars.fd"

set +e
timeout 60s qemu-system-x86_64 -machine q35,accel=tcg -m 256M \
    -drive "if=pflash,format=raw,readonly=on,file=$OVMF/OVMF_CODE.4m.fd" \
    -drive "if=pflash,format=raw,file=$WORK/vars.fd" \
    -drive "format=raw,file=$WORK/esp.img" \
    -display none -monitor none -serial stdio -no-reboot >"$WORK/serial.log" 2>&1
set -e
for marker in 'IRON OS UEFI loader' 'Handoff: Multiboot2 loader' 'Frame allocator'; do
    grep -aqF "$marker" "$WORK/serial.log" || {
        echo "FAIL: missing '$marker'" >&2
        cat "$WORK/serial.log" >&2
        exit 1
    }
done
echo "PASS: UEFI loader boots the x86-64 kernel under OVMF"
