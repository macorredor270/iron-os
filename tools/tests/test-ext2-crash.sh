#!/usr/bin/env bash
# H8.6: crash recovery. The writer is killed with SIGKILL in the middle of its
# writes; the next mount must replay the redo journal and leave a complete file
# and a clean file system.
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
DISK="$ROOT/build/iron-ext2-crash.img"
SEED="$ROOT/build/ext2-crash-seed.txt"
printf 'IRON-EXT2-CRASH-SEED\n' > "$SEED"
rm -f "$DISK"
truncate -s 64M "$DISK"
mke2fs -q -t ext2 -b 1024 -I 128 -O none,filetype,sparse_super,large_file -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1

qemu_common=(
    -machine pc,accel=tcg -m 256M
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c
    -drive "id=iron-data,if=none,file=$DISK,format=raw"
    -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256
    -display none -monitor none -serial stdio -no-reboot
)

first="$ROOT/build/ext2-crash-first.log"
set +e
(sleep 8; printf 'ext2-crash-write\r'; sleep 40) | timeout -s KILL 17s \
    "${QEMU[@]}" "${qemu_common[@]}" >"$first" 2>&1
crash_status=$?
set -e
if [[ $crash_status -ne 137 && $crash_status -ne 124 ]]; then
    echo "FAIL: the crash writer boot exited with status $crash_status" >&2
    cat "$first" >&2
    exit 1
fi
grep -aqF 'EXT2-CRASH-WROTE' "$first" && {
    echo "FAIL: the writer finished before the crash; the test proved nothing" >&2
    exit 1
}

second="$ROOT/build/ext2-crash-second.log"
set +e
(sleep 8; printf 'ext2-crash-check\r'; sleep 7) | timeout 21s \
    "${QEMU[@]}" "${qemu_common[@]}" >"$second" 2>&1
set -e
grep -aqF 'EXT2-CRASH-OK gen=' "$second" || {
    echo "FAIL: the journal did not recover the file after the crash" >&2
    grep -aE 'EXT2|FAIL|journal' "$second" >&2 || true
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/ext2-crash-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck found inconsistencies after the crash" >&2
    cat "$ROOT/build/ext2-crash-e2fsck.log" >&2
    exit 1
}
debugfs -R "ls -l /" "$DISK" 2>/dev/null | grep -q '.iron-journal' || {
    echo "FAIL: the volume has no journal after the crash test" >&2
    exit 1
}

generation=$(grep -aoE 'EXT2-CRASH-OK gen=[0-9]+' "$second" | head -1 | cut -d= -f2)
echo "PASS: after a SIGKILL mid-write the mount replayed the journal, recovered generation $generation intact and the volume passes e2fsck"
