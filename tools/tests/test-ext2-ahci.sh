#!/usr/bin/env bash
# H8.7: the same ext2 image, mounted through the AHCI controller instead of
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
DISK="$ROOT/build/iron-ext2-ahci.img"
SEED="$ROOT/build/ext2-ahci-seed.txt"
printf 'IRON-EXT2-AHCI-SEED\n' > "$SEED"
rm -f "$DISK"
truncate -s 64M "$DISK"
mke2fs -q -t ext2 -b 1024 -I 128 -O none,filetype,sparse_super,large_file -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1

first="$ROOT/build/ext2-ahci-first.log"
set +e
(sleep 8; printf 'ext2-live-test\r'; sleep 6) | timeout 21s \
    "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
    -device ich9-ahci,id=ahci \
    -drive "id=iron-data,if=none,file=$DISK,format=raw" \
    -device ide-hd,drive=iron-data,bus=ahci.0 \
    -display none -monitor none -serial stdio -no-reboot >"$first" 2>&1
status=$?
set -e
if [[ $status -ne 124 && $status -ne 0 ]]; then
    echo "QEMU boot failed with exit status $status" >&2
    cat "$first" >&2
    exit 1
fi

grep -aqF 'Block device (AHCI): 131072 sectors' "$first" || {
    echo "FAIL: the AHCI controller was not detected" >&2
    grep -aE 'block|Block|AHCI|INFO' "$first" >&2 || true
    exit 1
}
grep -aqF 'EXT2-LIVE-WRITE-OK' "$first" || {
    echo "FAIL: ext2 could not mount or write through AHCI" >&2
    grep -aE 'EXT2|ext2|FAIL|AHCI' "$first" >&2 || true
    exit 1
}

second="$ROOT/build/ext2-ahci-second.log"
set +e
(sleep 8; printf 'ext2-live-test\r'; sleep 6) | timeout 21s \
    "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
    -device ich9-ahci,id=ahci \
    -drive "id=iron-data,if=none,file=$DISK,format=raw" \
    -device ide-hd,drive=iron-data,bus=ahci.0 \
    -display none -monitor none -serial stdio -no-reboot >"$second" 2>&1
set -e
grep -aqF 'EXT2-LIVE-PERSIST-OK' "$second" || {
    echo "FAIL: the AHCI-written data did not survive the reboot" >&2
    grep -aE 'EXT2|FAIL|AHCI' "$second" >&2 || true
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/ext2-ahci-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck found inconsistencies after writing through AHCI" >&2
    cat "$ROOT/build/ext2-ahci-e2fsck.log" >&2
    exit 1
}

echo "PASS: ext2 mounts, writes and survives a reboot through the AHCI controller, and the volume passes e2fsck"