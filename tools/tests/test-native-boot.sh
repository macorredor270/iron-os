#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
"$ROOT/tools/build.sh"

LOG="$ROOT/build/native-boot.log"
set +e
timeout 10s qemu-system-x86_64 \
    -machine pc,accel=tcg -m 512M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" \
    -boot c -display none -monitor none -serial stdio -no-reboot \
    </dev/null >"$LOG" 2>&1
STATUS=$?
set -e

# Boot messages are coloured with ANSI codes: compare plain text.
sed -i 's/\x1b\[[0-9;]*m//g' "$LOG"
cat "$LOG"
# The kernel intentionally halts; timeout (124) is therefore expected.
if [[ "$STATUS" -ne 0 && "$STATUS" -ne 124 ]]; then
    echo "QEMU failed with exit status $STATUS" >&2
    exit "$STATUS"
fi

grep -aq "\[OK\] Rust kernel executing in 64-bit long mode" "$LOG"
grep -aq "Handoff: native IRON OS BIOS bootloader" "$LOG"
grep -aq "\[READY\] IRON OS kernel initialized" "$LOG"
grep -aq '\[OK\] SHA-256 self-test passed' "$LOG"
grep -aq '\[OK\] SSH framing self-test passed' "$LOG"
grep -aq '\[OK\] Memory self-test passed' "$LOG"
echo "PASS: native bootloader -> 64-bit Rust kernel"
