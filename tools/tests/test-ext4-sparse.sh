#!/usr/bin/env bash
# H8.9: ext4 corner cases the live mount has to survive — a file whose tail is a
# hole, a file made of unwritten extents (both must read as zeros) and a 120 KiB
# file written into a volume fragmented into one-block islands, which needs more
# extents than a single leaf holds (the tree has to split and grow).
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
TAG="ext4-sparse"
DISK="$ROOT/build/iron-$TAG.img"
rm -f "$DISK"
truncate -s 64M "$DISK"
mke2fs -q -t ext4 -b 1024 -O none,filetype,sparse_super,large_file,extent,flex_bg -F "$DISK"

mkdir -p "$ROOT/build/$TAG"
SEED="$ROOT/build/$TAG/sparse-seed.txt"
printf 'IRON-SPARSE-SEED\n' > "$SEED"
: > "$ROOT/build/$TAG/empty.txt"
debugfs -w -R "write $SEED /holes.bin" "$DISK" >/dev/null 2>&1
debugfs -w -R "set_inode_field /holes.bin size 16384" "$DISK" >/dev/null 2>&1
debugfs -w -R "write $ROOT/build/$TAG/empty.txt /unwritten.bin" "$DISK" >/dev/null 2>&1
debugfs -w -R "fallocate /unwritten.bin 0 7" "$DISK" >/dev/null 2>&1
debugfs -w -R "set_inode_field /unwritten.bin size 8192" "$DISK" >/dev/null 2>&1
# The unwritten extents have to read as zeros, not as whatever the blocks held.
printf 'IRON-SPARSE-SEED\n' > "$SEED"
for index in $(seq 0 7); do
    debugfs -w -R "write $SEED /hole-seed$index" "$DISK" >/dev/null 2>&1
    debugfs -w -R "rm /hole-seed$index" "$DISK" >/dev/null 2>&1
done

HOLE_SEED="$ROOT/build/$TAG/hole.txt"
printf 'IRON-HOLE\n' > "$HOLE_SEED"
HOLE_SCRIPT="$ROOT/build/$TAG/holes.txt"
: > "$HOLE_SCRIPT"
for index in $(seq 0 599); do
    printf 'write %s /hole%d\n' "$HOLE_SEED" "$index" >> "$HOLE_SCRIPT"
done
for index in $(seq 0 2 599); do
    printf 'rm /hole%d\n' "$index" >> "$HOLE_SCRIPT"
done
debugfs -w -f "$HOLE_SCRIPT" "$DISK" >/dev/null 2>&1

run_boot() {
    local log="$1" input="$2" wait="$3"
    set +e
    (sleep 8; printf "$input"; sleep "$wait") | timeout 34s \
        "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
        -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
        -drive "id=iron-data,if=none,file=$DISK,format=raw" \
        -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256 \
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
run_boot "$first" 'ext4-sparse-check\rext4-big-test\r' 14
grep -aqF 'EXT4-SPARSE-OK' "$first" || {
    echo "FAIL: holes or unwritten extents did not read as zeros" >&2
    grep -aE 'EXT4|FAIL' "$first" >&2 || true
    exit 1
}
grep -aqF 'EXT4-BIG-WRITE-OK' "$first" || {
    echo "FAIL: the fragmented 120 KiB file was not written" >&2
    grep -aE 'EXT4|FAIL|live sync' "$first" >&2 || true
    exit 1
}
run_boot "$second" 'ext4-big-test\rext4-sparse-check\r' 12
grep -aqF 'EXT4-BIG-PERSIST-OK' "$second" || {
    echo "FAIL: the fragmented file did not survive the reboot" >&2
    grep -aE 'EXT4|FAIL' "$second" >&2 || true
    exit 1
}
grep -aqF 'EXT4-SPARSE-OK' "$second" || {
    echo "FAIL: the sparse files did not read correctly after the reboot" >&2
    grep -aE 'EXT4|FAIL' "$second" >&2 || true
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/$TAG-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck found inconsistencies after the ext4 corner cases" >&2
    cat "$ROOT/build/$TAG-e2fsck.log" >&2
    exit 1
}
STAT="$(debugfs -R 'stat /deep/dir/split.bin' "$DISK" 2>/dev/null || true)"
EXTENTS="$(printf '%s' "$STAT" | grep -o '([0-9]*):' | wc -l)"
if ! printf '%s' "$STAT" | grep -q 'ETB'; then
    echo "FAIL: split.bin did not grow an extent tree block" >&2
    printf '%s\n' "$STAT" >&2
    exit 1
fi
if [[ "$EXTENTS" -lt 80 ]]; then
    echo "FAIL: split.bin only has $EXTENTS extents; the volume was not fragmented" >&2
    printf '%s\n' "$STAT" >&2
    exit 1
fi
echo "PASS: holes and unwritten extents read as zeros and a 120 KiB file ($EXTENTS extents, leaf block) survives reboot with a clean e2fsck"
