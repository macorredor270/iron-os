#!/usr/bin/env bash
# H8.7: ext2 on MBR and GPT partitions, with the live mount writing through.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
for tool in qemu-system-x86_64 mke2fs debugfs e2fsck sgdisk dd; do
    command -v "$tool" >/dev/null || {
        echo "Missing tool: $tool" >&2
        exit 1
    }
done

. tools/tests/disk-lib.sh
iron_each_arch x86_64 x86_32 aarch64

./tools/build.sh >/dev/null
DISK="$ROOT/build/iron-ext2-part.img"
FS="$ROOT/build/iron-ext2-part-fs.img"
SEED="$ROOT/build/ext2-part-seed.txt"
printf 'IRON-EXT2-PART-SEED\n' > "$SEED"

make_fs() {
    rm -f "$FS"
    truncate -s 32M "$FS"
    mke2fs -q -t ext2 -b 1024 -I 128 -O none,filetype,sparse_super,large_file -F "$FS"
    debugfs -w -R "write $SEED /hello.txt" "$FS" >/dev/null 2>&1
}

make_gpt() {
    rm -f "$DISK"
    truncate -s 64M "$DISK"
    sgdisk -a 1 -n 1:2048:+32M -t 1:8300 -c 1:IRON "$DISK" >/dev/null
    dd if="$FS" of="$DISK" bs=1M seek=1 conv=notrunc status=none
}

make_mbr() {
    rm -f "$DISK"
    truncate -s 64M "$DISK"
    python3 - "$DISK" <<'PYMBR'
import struct
import sys

with open(sys.argv[1], "r+b") as disk:
    disk.seek(446)
    disk.write(struct.pack("<B3sB3sII", 0x80, b"\x00\x01\x00", 0x83, b"\xfe\xff\xff", 2048, 65536))
    disk.seek(510)
    disk.write(b"\x55\xaa")
PYMBR
    dd if="$FS" of="$DISK" bs=1M seek=1 conv=notrunc status=none
}

run_boot() {
    local log="$1"
    set +e
    (sleep 8; printf 'ext2-part-test\r'; sleep 7) | timeout 21s \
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

check_partition() {
    local kind="$1" log="$2"
    grep -aqF 'EXT2-PART-OK base=1048576' "$log" || {
        echo "FAIL: $kind partition was not mounted at byte 1048576" >&2
        grep -aE 'EXT2|ext2|FAIL' "$log" >&2 || true
        exit 1
    }
    dd if="$DISK" of="$ROOT/build/iron-ext2-part-out.img" bs=1M skip=1 count=32 status=none
    debugfs -R "cat /part.txt" "$ROOT/build/iron-ext2-part-out.img" 2>/dev/null |
        grep -qF 'IRON-PART-1048576' || {
        echo "FAIL: $kind partition did not persist the live write" >&2
        exit 1
    }
    e2fsck -fn "$ROOT/build/iron-ext2-part-out.img" > "$ROOT/build/ext2-part-e2fsck.log" 2>&1 || {
        echo "FAIL: e2fsck found inconsistencies on the $kind partition" >&2
        cat "$ROOT/build/ext2-part-e2fsck.log" >&2
        exit 1
    }
}

make_fs
make_gpt
run_boot "$ROOT/build/ext2-part-gpt.log"
check_partition GPT "$ROOT/build/ext2-part-gpt.log"
make_mbr
run_boot "$ROOT/build/ext2-part-mbr.log"
check_partition MBR "$ROOT/build/ext2-part-mbr.log"

echo "PASS: ext2 mounts from MBR and GPT partitions, the live mount persists writes there and both partitions pass e2fsck"
