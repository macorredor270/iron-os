#!/usr/bin/env bash
# H8.7: multi-group ext2 volume (32 groups of 1 MiB) with a >2 MiB file that
# needs double-indirect blocks and allocations across groups.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
for tool in qemu-system-x86_64 mke2fs debugfs e2fsck dumpe2fs; do
    command -v "$tool" >/dev/null || {
        echo "Missing tool: $tool" >&2
        exit 1
    }
done

. tools/tests/disk-lib.sh
iron_each_arch x86_64 x86_32 aarch64

./tools/build.sh >/dev/null
DISK="$ROOT/build/iron-ext2-groups.img"
SEED="$ROOT/build/ext2-groups-seed.txt"
printf 'IRON-EXT2-GROUP_COUNT-SEED\n' > "$SEED"
rm -f "$DISK"
truncate -s 32M "$DISK"
mke2fs -q -t ext2 -b 1024 -g 1024 -I 128 -O none,filetype,sparse_super,large_file -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1
GROUP_COUNT=$(dumpe2fs -h "$DISK" 2>/dev/null | awk '/^Block count:/{c=$3} /^Blocks per group:/{g=$4} END{print int((c+0)/(g+0))}')
FREE_BEFORE=$(dumpe2fs -h "$DISK" 2>/dev/null | awk '/Free blocks:/{print $3}')

log="$ROOT/build/ext2-groups.log"
set +e
(sleep 8; printf 'ext2-multigroup-test\r'; sleep 14) | timeout 26s \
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

grep -aqF "EXT2-MULTIGROUP-OK groups=$GROUP_COUNT size=2404352" "$log" || {
    echo "FAIL: the multi-group volume was not exercised" >&2
    grep -aE 'EXT2|FAIL|ext2 live' "$log" >&2 || true
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/ext2-groups-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck found inconsistencies on the multi-group volume" >&2
    cat "$ROOT/build/ext2-groups-e2fsck.log" >&2
    exit 1
}
FREE_AFTER=$(dumpe2fs -h "$DISK" 2>/dev/null | awk '/Free blocks:/{print $3}')
if (( FREE_BEFORE - FREE_AFTER < 2000 )); then
    echo "FAIL: the file did not allocate blocks across the volume ($FREE_BEFORE -> $FREE_AFTER)" >&2
    exit 1
fi

echo "PASS: $GROUP_COUNT-group ext2 volume allocates a 2.5 MiB double-indirect file, persists it and passes e2fsck"