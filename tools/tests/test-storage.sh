#!/usr/bin/env bash
# H8.1: verify legacy PCI VirtIO block read/write/flush and persistence across boots.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
command -v qemu-system-x86_64 >/dev/null
. tools/tests/disk-lib.sh
iron_each_arch x86_64 x86_32 aarch64

./tools/build.sh >/dev/null
DISK="$ROOT/build/iron-data-test.img"
rm -f "$DISK"
truncate -s 16M "$DISK"

run_test_boot() {
    local log="$1"
    set +e
    (sleep 7; printf 'disk-test\r'; sleep 2) | timeout 14s \
        "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
        -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
        -drive "id=iron-data,if=none,file=$DISK,format=raw" \
        -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256 \
        -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
    local status=$?
    set -e
    # QEMU is stopped by timeout after the command has run in the interactive kernel.
    if [[ $status -ne 124 && $status -ne 0 ]]; then
        echo "QEMU boot failed with exit status $status" >&2
        cat "$log" >&2
        exit 1
    fi
}

first="$ROOT/build/virtio-blk-first.log"
second="$ROOT/build/virtio-blk-second.log"
run_test_boot "$first"
grep -aqF 'VIRTIO-BLK-WRITE-OK' "$first" || {
    echo "FAIL: VirtIO sector write/flush" >&2
    cat "$first" >&2
    exit 1
}
run_test_boot "$second"
grep -aqF 'VIRTIO-BLK-PERSIST-OK' "$second" || {
    echo "FAIL: VirtIO data did not survive reboot" >&2
    cat "$second" >&2
    exit 1
}
echo "PASS: VirtIO block read/write/flush and persistence across QEMU reboot"
