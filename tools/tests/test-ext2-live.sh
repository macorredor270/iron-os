#!/usr/bin/env bash
# H8.6: live VFS/ext2 mount — VFS writes reach the disk without `sync-ext2`,
# survive a reboot and leave a clean filesystem.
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
DISK="$ROOT/build/iron-ext2-live.img"
SEED="$ROOT/build/ext2-live-seed.txt"
printf 'IRON-EXT2-LIVE-SEED\n' > "$SEED"
rm -f "$DISK"
truncate -s 32M "$DISK"
mke2fs -q -t ext2 -b 1024 -I 128 -O none,filetype,sparse_super,large_file -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1

run_boot() {
    local log="$1"
    set +e
    (sleep 8; printf 'ext2-live-test\r'; sleep 7) | timeout 21s \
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

first="$ROOT/build/ext2-live-first.log"
second="$ROOT/build/ext2-live-second.log"
run_boot "$first"
grep -aqF 'EXT2-LIVE-WRITE-OK' "$first" || {
    echo "FAIL: the live mount did not persist the VFS changes to ext2" >&2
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
e2fsck -fn "$DISK" > "$ROOT/build/ext2-live-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck detected filesystem metadata inconsistencies" >&2
    cat "$ROOT/build/ext2-live-e2fsck.log" >&2
    exit 1
}
echo "PASS: live VFS/ext2 mount persists create, nested directories, rename and symlink without sync-ext2, survives reboot and passes e2fsck"
