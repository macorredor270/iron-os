#!/usr/bin/env bash
# H8.9: jbd2 replay. A transaction is written straight into the on-disk
# journal and the superblock is marked needs_recovery; the next mount must
# redo the data block, clear RECOVER, leave a clean journal and pass e2fsck.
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
DISK="$ROOT/build/iron-ext4-journal.img"
SEED="$ROOT/build/ext4-journal-seed.txt"
MARKER="IRON-JBD2-REPLAY"
printf 'IRON-EXT4-JOURNAL-SEED\n' > "$SEED"
rm -f "$DISK"
truncate -s 64M "$DISK"
mke2fs -q -t ext4 -b 1024 -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1
journal_start=$(debugfs -R "stat <8>" "$DISK" 2>/dev/null |
    sed -n 's/^(0-[0-9]*):\([0-9]*\)-[0-9]*.*/\1/p' | head -1)
target=$(debugfs -R "blocks /hello.txt" "$DISK" 2>/dev/null | awk '{print $1}')
[[ -n "$journal_start" && -n "$target" ]] || {
    echo "FAIL: could not locate the journal or the seeded file block" >&2
    exit 1
}

python3 - "$DISK" "$journal_start" "$target" "$MARKER" <<'PY'
import struct
import sys

disk, journal_start, target, marker = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
data = bytearray(open(disk, "rb").read())
sb = data[1024:2048]
block_size = 1024 << struct.unpack_from("<I", sb, 24)[0]
assert block_size == 1024, block_size

def be32(value):
    return struct.pack(">I", value)

def crc32c(crc, buf):
    for byte in buf:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82F63B78 if crc & 1 else 0)
    return crc & 0xFFFFFFFF

def put_block(number, block):
    start = number * block_size
    data[start:start + block_size] = block.ljust(block_size, b"\0")

superblock = bytearray(block_size)
superblock[0:4] = be32(0xC03B3998)
superblock[4:8] = be32(4)
superblock[12:16] = be32(block_size)
superblock[16:20] = be32(4096)
superblock[20:24] = be32(1)
superblock[24:28] = be32(1)
superblock[28:32] = be32(1)
put_block(journal_start, superblock)

descriptor = bytearray(block_size)
descriptor[0:4] = be32(0xC03B3998)
descriptor[4:8] = be32(1)
descriptor[8:12] = be32(1)
descriptor[12:16] = be32(target)
descriptor[16:18] = struct.pack(">H", 0)
descriptor[18:20] = struct.pack(">H", 0x000A)  # LAST_TAG | SAME_UUID
put_block(journal_start + 1, descriptor)
put_block(journal_start + 2, marker.encode())
commit = bytearray(block_size)
commit[0:4] = be32(0xC03B3998)
commit[4:8] = be32(2)
commit[8:12] = be32(1)
put_block(journal_start + 3, commit)

incompat = struct.unpack_from("<I", sb, 96)[0]
struct.pack_into("<I", data, 1024 + 96, incompat | 0x4)
# The superblock checksum is always seeded with ~0, unlike the per-inode and
# per-directory checksums that use s_checksum_seed.
struct.pack_into("<I", data, 1024 + 0x3FC, crc32c(0xFFFFFFFF, data[1024:1024 + 0x3FC]))
open(disk, "wb").write(data)
print("journal_start=%d target=%d" % (journal_start, target))
PY

qemu_common=(
    -machine pc,accel=tcg -m 256M
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c
    -drive "id=iron-data,if=none,file=$DISK,format=raw"
    -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256
    -display none -monitor none -serial stdio -no-reboot
)

first="$ROOT/build/ext4-journal-first.log"
set +e
(sleep 8; printf 'ext2-live-test\r'; sleep 10) | timeout 26s \
    "${QEMU[@]}" "${qemu_common[@]}" >"$first" 2>&1
set -e
grep -aqF 'EXT2-LIVE-WRITE-OK' "$first" || {
    echo "FAIL: the mount did not finish after replaying the journal" >&2
    grep -aE 'EXT2|FAIL|journal|recover|checksum' "$first" >&2 || cat "$first" >&2
    exit 1
}
content=$(debugfs -R "cat /hello.txt" "$DISK" 2>/dev/null | head -c ${#MARKER} || true)
[[ "$content" == "$MARKER" ]] || {
    echo "FAIL: the journal transaction was not replayed (content '$content')" >&2
    exit 1
}
python3 - "$DISK" "$journal_start" <<'PY'
import struct
import sys
disk, start = sys.argv[1], int(sys.argv[2])
data = open(disk, "rb").read()
sb = data[1024:2048]
incompat = struct.unpack_from("<I", sb, 96)[0]
assert incompat & 0x4 == 0, "needs_recovery is still set"
jsb = data[start * 1024:(start + 1) * 1024]
assert struct.unpack_from(">I", jsb, 0)[0] == 0xC03B3998, "journal magic lost"
assert struct.unpack_from(">I", jsb, 28)[0] == 0, "journal s_start was not cleared"
PY
dumpe2fs -h "$DISK" > "$ROOT/build/ext4-journal-sb.log" 2>&1
grep -aqi 'needs_recovery' "$ROOT/build/ext4-journal-sb.log" && {
    echo "FAIL: dumpe2fs still reports needs_recovery" >&2
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/ext4-journal-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck found inconsistencies after the replay" >&2
    cat "$ROOT/build/ext4-journal-e2fsck.log" >&2
    exit 1
}

second="$ROOT/build/ext4-journal-second.log"
set +e
(sleep 8; printf 'ext2-live-test\r'; sleep 8) | timeout 24s \
    "${QEMU[@]}" "${qemu_common[@]}" >"$second" 2>&1
set -e
grep -aqF 'EXT2-LIVE-PERSIST-OK' "$second" || {
    echo "FAIL: the volume did not mount cleanly after the recovery" >&2
    grep -aE 'EXT2|FAIL|journal|recover' "$second" >&2 || cat "$second" >&2
    exit 1
}
echo "PASS: a crafted jbd2 descriptor/commit transaction was replayed, RECOVER and s_start were cleared and e2fsck is clean"
