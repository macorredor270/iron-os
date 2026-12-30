#!/usr/bin/env bash
# H8.8: live mount over an ext4 volume with extent trees, fragmented first so
# the driver has to grow an extent leaf instead of one long run.
#
# IRON_DEVICE=virtio|ahci|nvme   controller to boot with (default virtio)
# IRON_BLOCK_SIZE=1024|2048|4096 file system block size (default 1024)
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

DEVICE="${IRON_DEVICE:-virtio}"
BLOCK_SIZE="${IRON_BLOCK_SIZE:-1024}"
case "$DEVICE" in
    virtio) ADAPTER=(-device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256) ;;
    ahci) ADAPTER=(-device ich9-ahci,id=ahci -device ide-hd,drive=iron-data,bus=ahci.0) ;;
    nvme) ADAPTER=(-device nvme,serial=iron,drive=iron-data) ;;
    *)
        echo "IRON_DEVICE must be virtio, ahci or nvme" >&2
        exit 1
        ;;
esac
TAG="ext4-$DEVICE-$BLOCK_SIZE"
DISK="$ROOT/build/iron-$TAG.img"
SEED="$ROOT/build/$TAG-seed.txt"
printf 'IRON-EXT4-LIVE-SEED\n' > "$SEED"
rm -f "$DISK"
truncate -s 64M "$DISK"
mke2fs -q -t ext4 -b "$BLOCK_SIZE" \
    -O none,filetype,sparse_super,large_file,extent,flex_bg -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1
# Leaves 100 one-block holes so the files written by the live mount cannot be
# one long run: the 64-block journal consumes most of them and the 20 KiB file
# has to be split into several extents.
HOLE_SEED="$ROOT/build/$TAG-hole.txt"
printf 'IRON-EXT4-HOLE\n' > "$HOLE_SEED"
HOLE_SCRIPT="$ROOT/build/$TAG-hole-script.txt"
: > "$HOLE_SCRIPT"
for index in $(seq 0 199); do
    printf 'write %s /hole%d\n' "$HOLE_SEED" "$index" >> "$HOLE_SCRIPT"
done
for index in $(seq 0 2 199); do
    printf 'rm /hole%d\n' "$index" >> "$HOLE_SCRIPT"
done
debugfs -w -f "$HOLE_SCRIPT" "$DISK" >/dev/null 2>&1

run_boot() {
    local log="$1"
    set +e
    (sleep 8; printf 'ext2-live-test\r'; sleep 7) | timeout 21s \
        "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
        -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
        -drive "id=iron-data,if=none,file=$DISK,format=raw" \
        "${ADAPTER[@]}" \
        -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
    local status=$?
    set -e
    if [[ $status -ne 124 && $status -ne 0 ]]; then
        echo "QEMU boot failed with exit status $status" >&2
        cat "$log" >&2
        exit 1
    fi
}

first="$ROOT/build/$TAG-first.log"
second="$ROOT/build/$TAG-second.log"
run_boot "$first"
grep -aqF 'EXT2-LIVE-WRITE-OK' "$first" || {
    echo "FAIL: the live mount did not persist the VFS changes to ext4" >&2
    cat "$first" >&2
    exit 1
}
if grep -aqF 'ext2 live sync:' "$first"; then
    echo "FAIL: a live sync pass reported an error" >&2
    grep -aF 'ext2 live sync:' "$first" >&2
    exit 1
fi
run_boot "$second"
grep -aqF 'EXT2-LIVE-PERSIST-OK' "$second" || {
    echo "FAIL: the live mount changes did not survive the reboot" >&2
    cat "$second" >&2
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/$TAG-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck detected filesystem metadata inconsistencies" >&2
    cat "$ROOT/build/$TAG-e2fsck.log" >&2
    exit 1
}
EXTENTS="$(debugfs -R 'stat /deep/dir/big.bin' "$DISK" 2>/dev/null | grep -c '^(' || true)"
echo "PASS: live VFS/ext4 $BLOCK_SIZE-byte blocks on $DEVICE persists create, nested directories, rename and symlink, survives reboot and passes e2fsck (big.bin extents: $EXTENTS)"
