#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
"$ROOT/tools/build.sh" --grub

LOG="$ROOT/build/grub-boot.log"
set +e
timeout 10s qemu-system-x86_64 \
    -machine pc,accel=tcg -m 512M \
    -cdrom "$ROOT/build/iron-grub.iso" -boot d \
    -display none -monitor none -serial stdio -no-reboot \
    </dev/null >"$LOG" 2>&1
STATUS=$?
set -e

# Boot messages are coloured with ANSI codes: compare plain text.
sed -i 's/\x1b\[[0-9;]*m//g' "$LOG"
cat "$LOG"
if [[ "$STATUS" -ne 0 && "$STATUS" -ne 124 ]]; then
    echo "QEMU failed with exit status $STATUS" >&2
    exit "$STATUS"
fi

grep -aq "\[OK\] Rust kernel executing in 64-bit long mode" "$LOG"
grep -aq "Handoff: Multiboot2 loader" "$LOG"
grep -aq "\[READY\] IRON OS kernel initialized" "$LOG"
grep -aq '\[OK\] SHA-256 self-test passed' "$LOG"
grep -aq '\[OK\] SSH framing self-test passed' "$LOG"
grep -aq '\[OK\] Memory self-test passed' "$LOG"
echo "PASS: GRUB Multiboot2 -> 64-bit Rust kernel"

# GRUB chainloading IRON OS's own boot sector from the whole disk (DL = 0x80).
CHAIN="$(mktemp -d)"
trap 'rm -rf "$CHAIN"' EXIT
mkdir -p "$CHAIN/iso/boot/grub"
printf 'set timeout=0\nmenuentry "chain" {\n    set root=(hd0)\n    chainloader +1\n}\n' \
    >"$CHAIN/iso/boot/grub/grub.cfg"
grub-mkrescue -o "$CHAIN/chain.iso" "$CHAIN/iso" >/dev/null 2>&1
cp "$ROOT/build/iron.img" "$CHAIN/disk.img"
timeout 20s qemu-system-x86_64 -machine pc,accel=tcg -m 512M \
    -drive file="$CHAIN/disk.img",format=raw,if=ide -cdrom "$CHAIN/chain.iso" -boot d \
    -display none -monitor none -serial stdio -no-reboot </dev/null >"$CHAIN/log" 2>&1 || true
sed -i 's/\x1b\[[0-9;]*m//g' "$CHAIN/log"
cat "$CHAIN/log"
grep -aq "Handoff: native IRON OS BIOS bootloader" "$CHAIN/log"
grep -aq "\[READY\] IRON OS kernel initialized" "$CHAIN/log"
echo "PASS: GRUB chainloader +1 -> IRON boot sector"
