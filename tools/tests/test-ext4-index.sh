#!/usr/bin/env bash
# H8.9: a large hash-indexed (htree) directory is read, then the first mutation
# linearises it (EXT4_INDEX_FL cleared), appends a new entry and keeps e2fsck
# clean. A second boot proves the linear directory persists.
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
DISK="$ROOT/build/iron-ext4-index.img"
SEED="$ROOT/build/ext4-index-seed.txt"
FILES="$ROOT/build/ext4-index-fixtures"
printf 'IRON-EXT4-INDEX-SEED\n' > "$SEED"
rm -rf "$FILES"
mkdir -p "$FILES"
rm -f "$DISK"
truncate -s 64M "$DISK"
mke2fs -q -t ext4 -b 1024 -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1

: > "$ROOT/build/ext4-index-debugfs.txt"
echo "mkdir /many" >> "$ROOT/build/ext4-index-debugfs.txt"
for index in $(seq -w 0 219); do
    printf 'fixture %s\n' "$index" > "$FILES/idx$index.txt"
    echo "write $FILES/idx$index.txt /many/idx$index.txt" >> "$ROOT/build/ext4-index-debugfs.txt"
done
debugfs -w -f "$ROOT/build/ext4-index-debugfs.txt" "$DISK" >/dev/null 2>&1
e2fsck -fyD "$DISK" > "$ROOT/build/ext4-index-e2fsck-build.log" 2>&1 || true
flags=$(debugfs -R "stat /many" "$DISK" 2>/dev/null | sed -n 's/.*Flags: 0x\([0-9a-fA-F]*\).*/\1/p')
if (( (0x${flags:-0} & 0x1000) == 0 )); then
    echo "FAIL: /many was not indexed by e2fsck -D (flags 0x$flags)" >&2
    cat "$ROOT/build/ext4-index-e2fsck-build.log" >&2
    exit 1
fi

qemu_common=(
    -machine pc,accel=tcg -m 256M
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c
    -drive "id=iron-data,if=none,file=$DISK,format=raw"
    -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256
    -display none -monitor none -serial stdio -no-reboot
)

run_test_boot() {
    local log="$1"
    set +e
    (sleep 8; printf 'ext4-index-test\r'; sleep 14) | timeout 30s \
        "${QEMU[@]}" "${qemu_common[@]}" >"$log" 2>&1
    set -e
}

first="$ROOT/build/ext4-index-first.log"
run_test_boot "$first"
grep -aqE 'EXT4-INDEX-OK indexed=0 entries=[0-9]+' "$first" || {
    echo "FAIL: the indexed directory was not linearised and extended" >&2
    grep -aE 'EXT4|FAIL|index|directory' "$first" >&2 || cat "$first" >&2
    exit 1
}
entries=$(grep -aoE 'EXT4-INDEX-OK indexed=0 entries=[0-9]+' "$first" | head -1 | cut -d= -f3)
if (( entries < 221 )); then
    echo "FAIL: only $entries entries were visible in /many" >&2
    exit 1
fi
content=$(debugfs -R "cat /many/iron-indexed.txt" "$DISK" 2>/dev/null || true)
[[ "$content" == "IRON-EXT4-INDEX-WRITE" ]] || {
    echo "FAIL: the new entry was not written to the directory" >&2
    exit 1
}
flags=$(debugfs -R "stat /many" "$DISK" 2>/dev/null | sed -n 's/.*Flags: 0x\([0-9a-fA-F]*\).*/\1/p')
if (( 0x${flags:-0} & 0x1000 )); then
    echo "FAIL: EXT4_INDEX_FL is still set after the mutation (flags 0x$flags)" >&2
    exit 1
fi
e2fsck -fn "$DISK" > "$ROOT/build/ext4-index-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck found inconsistencies in the linearised directory" >&2
    cat "$ROOT/build/ext4-index-e2fsck.log" >&2
    exit 1
}

second="$ROOT/build/ext4-index-second.log"
run_test_boot "$second"
grep -aqE 'EXT4-INDEX-OK indexed=0 entries=[0-9]+' "$second" || {
    echo "FAIL: the linearised directory did not persist across reboot" >&2
    grep -aE 'EXT4|FAIL|index|directory' "$second" >&2 || cat "$second" >&2
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/ext4-index-e2fsck2.log" 2>&1 || {
    echo "FAIL: e2fsck failed after the second boot" >&2
    cat "$ROOT/build/ext4-index-e2fsck2.log" >&2
    exit 1
}
echo "PASS: an htree /many with 220 entries is read, linearised on write ($entries entries), persists and passes e2fsck"
