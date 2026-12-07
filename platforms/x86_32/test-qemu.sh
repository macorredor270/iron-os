#!/usr/bin/env bash
# Boots the x86 32-bit kernel through IRON OS's own BIOS loader and, when GRUB
# is installed, through Multiboot2 as a compatibility check.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUT="$ROOT/../../build/x86_32"
WITH_GRUB=0
command -v grub-mkrescue >/dev/null && WITH_GRUB=1
if (( WITH_GRUB )); then "$ROOT/build.sh" --grub; else "$ROOT/build.sh"; fi

boot() {
    local name="$1" handoff="$2"
    shift 2
    local log="$OUT/qemu-$name.log" status
    set +e
    timeout 10s qemu-system-x86_64 -machine pc,accel=tcg -cpu qemu32 -m 256M "$@" \
        -display none -monitor none -serial stdio -no-reboot </dev/null >"$log" 2>&1
    status=$?
    set -e
    # Boot messages are coloured with ANSI codes: compare plain text.
    sed -i 's/\x1b\[[0-9;]*m//g' "$log"
    cat "$log"
    if [[ "$status" -ne 0 && "$status" -ne 124 ]]; then exit "$status"; fi
    grep -aq "Handoff: $handoff" "$log"
    grep -aq '\[READY\] x86 32-bit bootstrap online' "$log"
    grep -aq '\[OK\] SHA-256 self-test passed' "$log"
    grep -aq '\[OK\] SSH framing self-test passed' "$log"
    grep -aq '\[OK\] Memory self-test passed' "$log"
}

boot native "native IRON OS BIOS bootloader" \
    -drive "file=$OUT/iron-x86-32.img,format=raw,if=ide" -boot c
echo 'PASS: native bootloader -> x86 32-bit Rust kernel'

if (( WITH_GRUB )); then
    boot grub "Multiboot2 loader" -cdrom "$OUT/iron-x86-32.iso" -boot d
    echo 'PASS: GRUB Multiboot2 -> x86 32-bit Rust kernel (compatibility)'
else
    echo 'SKIP: GRUB Multiboot2 -> x86 32-bit (grub-mkrescue not installed)'
fi
