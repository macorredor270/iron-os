#!/usr/bin/env bash
# Limine (only a test harness) boots IRON OS through Multiboot2 and chainloads
# our own boot sector. Skips when Limine or xorriso is not installed.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
if ! command -v limine >/dev/null || ! command -v xorriso >/dev/null; then
    echo "SKIP: Limine boot (limine and xorriso are needed; nothing is downloaded)"
    exit 0
fi
DATA="$(limine --print-datadir)"
for file in limine-bios-cd.bin limine-bios.sys; do
    [[ -f "$DATA/$file" ]] || { echo "SKIP: Limine boot ($DATA/$file is missing)"; exit 0; }
done
"$ROOT/tools/build.sh" >/dev/null

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
cp "$ROOT/build/iron.img" "$WORK/disk.img"

# boot NAME CONFIG EXPECTED_HANDOFF
boot() {
    local iso="$WORK/$1"
    mkdir -p "$iso/boot"
    cp "$DATA/limine-bios-cd.bin" "$DATA/limine-bios.sys" "$iso/boot/"
    cp "$ROOT/build/iron.elf" "$iso/boot/iron.elf"
    cp "$2" "$iso/boot/limine.conf"
    xorriso -as mkisofs -R -J -b boot/limine-bios-cd.bin -no-emul-boot \
        -boot-load-size 4 -boot-info-table "$iso" -o "$iso.iso" >/dev/null 2>&1
    timeout 20s qemu-system-x86_64 -machine pc,accel=tcg -m 512M \
        -drive file="$WORK/disk.img",format=raw,if=ide -cdrom "$iso.iso" -boot d \
        -display none -monitor none -serial stdio -no-reboot </dev/null >"$iso.log" 2>&1 || true
    sed -i 's/\x1b\[[0-9;]*m//g' "$iso.log"
    cat "$iso.log"
    grep -aq "$3" "$iso.log"
    grep -aq "\[READY\] IRON OS kernel initialized" "$iso.log"
    echo "PASS: Limine $1"
}

boot multiboot2 "$ROOT/platforms/x86_64/grub/limine.conf" "Handoff: Multiboot2 loader"
printf 'timeout: 0\n\n/chain\n    protocol: bios\n    drive: 1\n' >"$WORK/chain.conf"
boot chainload "$WORK/chain.conf" "Handoff: native IRON OS BIOS bootloader"
