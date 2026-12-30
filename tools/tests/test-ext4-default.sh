#!/usr/bin/env bash
# H8.9: the feature set mke2fs(8) creates for `-t ext4` by default, without
# tuning: 64bit, metadata_csum(_seed), dir_index, orphan_file, uninit_bg and
# the external journal. Writes must survive a reboot, e2fsck must be clean and
# the block layer must report the I/O.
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
DISK="$ROOT/build/iron-ext4-default-test.img"
SEED="$ROOT/build/ext4-default-seed.txt"
printf 'IRON-EXT4-DEFAULT-SEED\n' > "$SEED"
rm -f "$DISK"
truncate -s 64M "$DISK"
mke2fs -q -t ext4 -b 1024 -F "$DISK"
debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1

features=$(dumpe2fs -h "$DISK" 2>/dev/null | sed -n 's/^Filesystem features: *//p')
for wanted in has_journal extent 64bit dir_index metadata_csum orphan_file; do
    case " $features " in
        *" $wanted "*) ;;
        *)
            echo "FAIL: mke2fs did not enable $wanted ($features)" >&2
            exit 1
            ;;
    esac
done

qemu_common=(
    -machine pc,accel=tcg -m 256M
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c
    -drive "id=iron-data,if=none,file=$DISK,format=raw"
    -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256
    -display none -monitor none -serial stdio -no-reboot
)

first="$ROOT/build/ext4-default-first.log"
set +e
(sleep 8; printf 'ext2-live-test\r'; sleep 12; printf 'disk-stats\r'; sleep 2;
    printf 'disk-error-test\r'; sleep 3) |
    timeout 36s "${QEMU[@]}" "${qemu_common[@]}" >"$first" 2>&1
set -e
grep -aqF 'EXT2-LIVE-WRITE-OK' "$first" || {
    echo "FAIL: the default ext4 volume was not written" >&2
    grep -aE 'EXT2|FAIL|ext2|checksum|corrupt' "$first" >&2 || cat "$first" >&2
    exit 1
}
grep -aqE 'reads=[1-9][0-9]*' "$first" || {
    echo "FAIL: the block layer did not report reads" >&2
    grep -a 'disk ' "$first" >&2 || true
    exit 1
}
grep -aqE 'writes=[1-9][0-9]*' "$first" || {
    echo "FAIL: the block layer did not report writes" >&2
    exit 1
}
grep -aqE 'errors=0' "$first" || {
    echo "FAIL: the block layer reported I/O errors" >&2
    grep -a 'disk ' "$first" >&2 || true
    exit 1
}
grep -aqF 'DISK-ERROR-RECOVERY-OK' "$first" || {
    echo "FAIL: an out-of-range I/O was not rejected and counted" >&2
    grep -aE 'DISK|FAIL|disk ' "$first" >&2 || true
    exit 1
}

second="$ROOT/build/ext4-default-second.log"
set +e
(sleep 8; printf 'ext2-live-test\r'; sleep 8) | timeout 24s \
    "${QEMU[@]}" "${qemu_common[@]}" >"$second" 2>&1
set -e
grep -aqF 'EXT2-LIVE-PERSIST-OK' "$second" || {
    echo "FAIL: the default ext4 volume did not survive the reboot" >&2
    grep -aE 'EXT2|FAIL|ext2|checksum' "$second" >&2 || cat "$second" >&2
    exit 1
}
e2fsck -fn "$DISK" > "$ROOT/build/ext4-default-e2fsck.log" 2>&1 || {
    echo "FAIL: e2fsck found inconsistencies on the default ext4 volume" >&2
    cat "$ROOT/build/ext4-default-e2fsck.log" >&2
    exit 1
}
debugfs -R "ls -l /" "$DISK" 2>/dev/null | grep -q '.iron-journal' || {
    echo "FAIL: the volume has no journal file after the test" >&2
    exit 1
}
echo "PASS: default mke2fs ext4 ($features) mounts, persists across reboot, counts I/O and passes e2fsck"
