#!/usr/bin/env bash
# Corrupt or hostile ext2/ext4 images must give an error, never a panic or hang,
# and a failed overwrite must keep the previous file content.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
for tool in qemu-system-x86_64 mke2fs debugfs e2fsck python3; do
    command -v "$tool" >/dev/null || { echo "Missing tool: $tool" >&2; exit 1; }
done
./tools/build.sh >/dev/null
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
DISK="$WORK/disk.img"
LOG="$WORK/serial.log"

fresh_disk() { # fresh_disk <ext2|ext4> [mke2fs options...]
    local type="$1"; shift
    rm -f "$DISK"
    truncate -s 16M "$DISK"
    mke2fs -q -t "$type" -b 1024 "$@" -F "$DISK"
}

boot() { # boot <shell command>...
    set +e
    (sleep 7; for line in "$@"; do printf '%s\r' "$line"; sleep 3; done) | timeout 30s \
        qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
        -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
        -drive "id=iron-data,if=none,file=$DISK,format=raw" \
        -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256 \
        -display none -monitor none -serial stdio -no-reboot >"$LOG" 2>&1
    local status=$?
    set -e
    [[ $status -eq 124 || $status -eq 0 ]] || fail "QEMU exit status $status"
}

fail() {
    echo "FAIL: $*" >&2
    cat "$LOG" >&2
    exit 1
}

# Full disk: the overwrite must fail and leave the old content in place.
fresh_disk ext2 -m 0 -O none,filetype,sparse_super,large_file
printf 'IRON-EXT2-STATE-0001\n' > "$WORK/seed"
printf 'x' > "$WORK/one"
debugfs -w -R "write $WORK/seed /hello.txt" "$DISK" >/dev/null 2>&1
free="$(debugfs -R stats "$DISK" 2>/dev/null | awk -F: '/^Free blocks:/ {print $2+0}')"
for i in $(seq 1 "$free"); do echo "write $WORK/one /f$i"; done > "$WORK/fill"
debugfs -w -f "$WORK/fill" "$DISK" >/dev/null 2>&1
boot ext2-test
grep -aqF '[FAIL] ext2 persistence test:' "$LOG" || fail "overwrite on a full disk did not fail"
[[ "$(debugfs -R 'cat /hello.txt' "$DISK" 2>/dev/null)" == IRON-EXT2-STATE-0001 ]] ||
    fail "old content lost after a failed overwrite"
echo "PASS: full disk keeps the old file"
