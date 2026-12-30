#!/usr/bin/env bash
# H8.7: the same ext2 image, mounted through the NVMe controller instead of
# VirtIO (no virtio-blk device is attached to this machine).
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
DISK="$ROOT/build/iron-ext2-nvme.img"
SEED="$ROOT/build/ext2-nvme-seed.txt"
printf 'IRON-EXT2-NVME-SEED\n' > "$SEED"
rm -f "$DISK"
truncate -s 64M "$DISK"
mke2fs -q -t ext2 -b 1024 -I 128 -O none,filetype,sparse_super,large_file -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1

first="$ROOT/build/ext2-nvme-first.log"
set +e
(sleep 8; printf 'ext2-live-test\r'; sleep 6) | timeout 21s \
    "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
    -device nvme,serial=iron,drive=iron-data \
    -drive "id=iron-data,if=none,file=$DISK,format=raw" \
    -display none -monitor none -serial stdio -no-reboot >"$first" 2>&1
status=$?
set -e
if [[ $status -ne 124 && $status -ne 0 ]]; then
    echo "QEMU boot failed with exit status $status" >&2
    cat "$first" >&2
    exit 1
fi

grep -aqF 'Block device (NVMe): 131072 sectors' "$first" || {
    echo "FAIL: the NVMe controller was not detected" >&2
    grep -aE 'block|Block|NVMe|INFO' "$first" >&2 || true
    exit 1
}
grep -aqF 'EXT2-LIVE-WRITE-OK' "$first" || {
    echo "FAIL: ext2 could not mount or write through NVMe" >&2
    grep -aE 'EXT2|ext2|FAIL|NVMe' "$first" >&2 || true
    exit 1
}

second="$ROOT/build/ext2-nvme-second.log"
set +e
(sleep 8; printf 'ext2-live-test\r'; sleep 6) | timeout 21s \
    "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
    -device nvme,serial=iron,drive=iron-data \
    -drive "id=iron-data,if=none,file=$DISK,format=raw" \
    -display none -monitor none -serial stdio -no-reboot >"$second" 2>&1
set -e
grep -aqF 'EXT2-LIVE-PERSIST-OK' "$second" || {
    echo "FAIL: the NVMe-written data did not survive the reboot" >&2
    grep -aE 'EXT2|FAIL|NVMe' "$second" >&2 || true
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/ext2-nvme-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck found inconsistencies after writing through NVMe" >&2
    cat "$ROOT/build/ext2-nvme-e2fsck.log" >&2
    exit 1
}

echo "PASS: ext2 mounts, writes and survives a reboot through the NVMe controller, and the volume passes e2fsck"