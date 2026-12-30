#!/usr/bin/env bash
# H8.5: ext2 allocation/reclamation, VFS mutations, symlinks and reboot persistence.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
command -v qemu-system-x86_64 >/dev/null
command -v mke2fs >/dev/null
command -v debugfs >/dev/null

. tools/tests/disk-lib.sh
iron_each_arch x86_64 x86_32 aarch64

./tools/build.sh >/dev/null
DISK="$ROOT/build/iron-ext2-test.img"
SEED="$ROOT/build/ext2-seed.txt"
BIG="$ROOT/build/ext2-big-seed.bin"
printf 'IRON-EXT2-STATE-0001\n' > "$SEED"
python3 - "$BIG" <<'PYBIG'
from pathlib import Path
import sys
Path(sys.argv[1]).write_bytes(bytes((index * 37 + 11) & 0xff for index in range(24_576)))
PYBIG
truncate -s 32M "$DISK"
mke2fs -q -t ext2 -b 1024 -I 128 -O none,filetype,sparse_super,large_file -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1
debugfs -w -R "write $BIG /large.bin" "$DISK" >/dev/null 2>&1

run_test_boot() {
    local log="$1"
    set +e
    (sleep 7; printf 'ext2-test\r'; sleep 2) | timeout 14s \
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

first="$ROOT/build/ext2-first.log"
second="$ROOT/build/ext2-second.log"
run_test_boot "$first"
grep -aqF 'EXT2-WRITE-OK' "$first" || {
    echo "FAIL: ext2 did not find/read/write seeded file" >&2
    cat "$first" >&2
    exit 1
}
run_test_boot "$second"
grep -aqF 'EXT2-PERSIST-OK' "$second" || {
    echo "FAIL: ext2 file content did not survive reboot" >&2
    cat "$second" >&2
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/ext2-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck detected filesystem metadata inconsistencies" >&2
    cat "$ROOT/build/ext2-e2fsck.log" >&2
    exit 1
}
echo "PASS: ext2 allocation/reclamation, 512 KiB double-indirect to 1 KiB truncate, delete, rename, fast/long symlinks, reboot persistence and clean e2fsck"

