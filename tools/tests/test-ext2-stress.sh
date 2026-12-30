#!/usr/bin/env bash
# H8.6: three kernel threads write under /mnt at the same time while the live
# mount persists; every byte must reach the disk intact.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
for tool in qemu-system-x86_64 mke2fs debugfs e2fsck; do
    command -v "$tool" >/dev/null || {
        echo "Missing tool: $tool" >&2
        exit 1
    }
done

. tools/tests/disk-lib.sh
iron_each_arch x86_64 x86_32 aarch64

./tools/build.sh >/dev/null
DISK="$ROOT/build/iron-ext2-stress.img"
SEED="$ROOT/build/ext2-stress-seed.txt"
printf 'IRON-EXT2-STRESS-SEED\n' > "$SEED"
rm -f "$DISK"
truncate -s 64M "$DISK"
mke2fs -q -t ext2 -b 1024 -I 128 -O none,filetype,sparse_super,large_file -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1

log="$ROOT/build/ext2-stress.log"
set +e
(sleep 8; printf 'ext2-stress-test\r'; sleep 12) | timeout 24s \
    "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
    -drive "id=iron-data,if=none,file=$DISK,format=raw" \
    -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256 \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
status=$?
set -e
if [[ $status -ne 124 && $status -ne 0 ]]; then
    echo "QEMU boot failed with exit status $status" >&2
    cat "$log" >&2
    exit 1
fi

grep -aqF 'EXT2-STRESS-OK files=24' "$log" || {
    echo "FAIL: the concurrent writers did not reach the disk intact" >&2
    grep -aE 'EXT2|FAIL|ext2 live' "$log" >&2 || true
    exit 1
}
if grep -aqF 'ext2 live sync:' "$log"; then
    echo "FAIL: a live sync pass reported an error under concurrency" >&2
    grep -aF 'ext2 live sync:' "$log" >&2
    exit 1
fi
e2fsck -fn "$DISK" > "$ROOT/build/ext2-stress-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck found inconsistencies after the concurrent writes" >&2
    cat "$ROOT/build/ext2-stress-e2fsck.log" >&2
    exit 1
}
for path in /w0/f0.bin /w1/f4.bin /w2/f7.bin; do
    debugfs -R "stat $path" "$DISK" 2>/dev/null | grep -q 'Size: 16384' || {
        echo "FAIL: $path is missing or truncated on disk" >&2
        exit 1
    }
done

echo "PASS: three concurrent writers persist all 24 files through the live mount and the volume passes e2fsck"