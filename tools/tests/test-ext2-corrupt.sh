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
. tools/tests/disk-lib.sh
iron_each_arch x86_64 x86_32 aarch64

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
        "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
        -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
        -drive "id=iron-data,if=none,file=$DISK,format=raw" \
        -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256 \
        -display none -monitor none -serial stdio -no-reboot >"$LOG" 2>&1
    local status=$?
    set -e
    sed -i 's/\x1b\[[0-9;]*m//g' "$LOG"
    [[ $status -eq 124 || $status -eq 0 ]] || fail "QEMU exit status $status"
}

fail() {
    echo "FAIL: $*" >&2
    cat "$LOG" >&2
    exit 1
}

# Full disk: the overwrite must fail and leave the old content in place.
# One inode per block, so that the blocks run out first.
fresh_disk ext2 -m 0 -i 1024 -O none,filetype,sparse_super,large_file
printf 'IRON-EXT2-STATE-0001\n' > "$WORK/seed"
printf 'x' > "$WORK/one"
debugfs -w -R "write $WORK/seed /hello.txt" "$DISK" >/dev/null 2>&1
python3 -I -c 'import sys; open(sys.argv[1], "wb").write(bytes((i * 37 + 11) & 0xff for i in range(24576)))' "$WORK/large"
debugfs -w -R "write $WORK/large /large.bin" "$DISK" >/dev/null 2>&1
free="$(debugfs -R stats "$DISK" 2>/dev/null | awk -F: '/^Free blocks:/ {print $2+0}')"
for i in $(seq 1 "$free"); do echo "write $WORK/one /f$i"; done > "$WORK/fill"
debugfs -w -f "$WORK/fill" "$DISK" >/dev/null 2>&1
boot ext2-test
grep -aqF '[FAIL] ext2 persistence test:' "$LOG" || fail "overwrite on a full disk did not fail"
[[ "$(debugfs -R 'cat /hello.txt' "$DISK" 2>/dev/null)" == IRON-EXT2-STATE-0001 ]] ||
    fail "old content lost after a failed overwrite"
echo "PASS: full disk keeps the old file"

reject() { # reject <case name>: mounting $DISK must fail cleanly
    boot mount-ext2
    grep -aqF '[FAIL] ext2 mount:' "$LOG" || fail "$1: mount did not fail cleanly"
    if grep -aqi 'panic' "$LOG"; then fail "$1: kernel panic"; fi
    echo "PASS: $1 rejected"
}

fresh_disk ext4
printf 'x' > "$WORK/one"
debugfs -w -R "write $WORK/one /huge" "$DISK" >/dev/null 2>&1
debugfs -w -R "set_inode_field /huge size 0x7fffffffffff" "$DISK" >/dev/null 2>&1
reject "inode size beyond the format limit"

# A sparse file longer than the volume is valid and must still mount.
fresh_disk ext4
debugfs -w -R "write $WORK/one /sparse" "$DISK" >/dev/null 2>&1
debugfs -w -R "set_inode_field /sparse size 20971520" "$DISK" >/dev/null 2>&1
boot mount-ext2
grep -aqF '[OK] ext2 imported' "$LOG" || fail "sparse file larger than the volume was rejected"
echo "PASS: sparse file larger than the volume"

for field in "log_block_size 20" "blocks_per_group 0" "blocks_per_group 1000000" \
    "inodes_per_group 0" "inodes_per_group 1000000" "first_data_block 500000" "blocks_count 4000000000"; do
    fresh_disk ext2 -O none,filetype,sparse_super
    debugfs -w -R "set_super_value $field" "$DISK" >/dev/null 2>&1
    reject "superblock $field"
done

for field in "block[0] 0xfffff30a" "block[1] 0x00000400" "block[1] 0xffff0004" "block[5] 0xfffffff0"; do
    fresh_disk ext4
    printf 'x' > "$WORK/one"
    debugfs -w -R "write $WORK/one /f" "$DISK" >/dev/null 2>&1
    debugfs -w -R "set_inode_field /f $field" "$DISK" >/dev/null 2>&1
    reject "extent $field"
done

# Journal superblock fields (big endian): maxlen at 16, s_start at 28.
for patch in "16 4294967295" "28 4294967280"; do
    fresh_disk ext4
    block="$(debugfs -R 'bmap <8> 0' "$DISK" 2>/dev/null)"
    python3 -I -c 'import sys, struct
disk, block, off, value = sys.argv[1], *map(int, sys.argv[2:])
with open(disk, "r+b") as f:
    f.seek(block * 1024 + 28); f.write(struct.pack(">I", 1))
    f.seek(block * 1024 + off); f.write(struct.pack(">I", value))' "$DISK" "$block" $patch
    reject "journal field $patch"
done
