#!/usr/bin/env bash
# H8.9: ext2 volumes with 2 KiB and 4 KiB blocks mount, write, reboot and pass
# e2fsck, through the live mount. IRON_DEVICE selects the controller.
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

DEVICE="${IRON_DEVICE:-virtio}"
case "$DEVICE" in
    virtio) ADAPTER=(-device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256) ;;
    ahci) ADAPTER=(-device ich9-ahci,id=ahci -device ide-hd,drive=iron-data,bus=ahci.0) ;;
    nvme) ADAPTER=(-device nvme,serial=iron,drive=iron-data) ;;
    *) echo "IRON_DEVICE must be virtio, ahci or nvme" >&2; exit 1 ;;
esac
. tools/tests/disk-lib.sh
iron_each_arch x86_64 x86_32 aarch64

./tools/build.sh >/dev/null

for BLOCK_SIZE in 2048 4096; do
    TAG="ext2-$DEVICE-$BLOCK_SIZE"
    DISK="$ROOT/build/iron-$TAG.img"
    SEED="$ROOT/build/$TAG-seed.txt"
    printf 'IRON-EXT2-BLOCKSIZE-SEED\n' > "$SEED"
    rm -f "$DISK"
    truncate -s 64M "$DISK"
    mke2fs -q -t ext2 -b "$BLOCK_SIZE" -O none,filetype,sparse_super,large_file -F "$DISK"
    debugfs -w -R "write $SEED /hello.txt" "$DISK" >/dev/null 2>&1

    run_boot() {
        local log="$1"
        set +e
        (sleep 8; printf 'ext2-live-test\r'; sleep 7) | timeout 21s \
            "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
            -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
            -drive "id=iron-data,if=none,file=$DISK,format=raw" \
            "${ADAPTER[@]}" \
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
    run_boot "$first"
    grep -aqF 'EXT2-LIVE-WRITE-OK' "$first" || {
        echo "FAIL: ext2 with $BLOCK_SIZE-byte blocks did not persist the live mount writes" >&2
        cat "$first" >&2
        exit 1
    }
    run_boot "$second"
    grep -aqF 'EXT2-LIVE-PERSIST-OK' "$second" || {
        echo "FAIL: ext2 with $BLOCK_SIZE-byte blocks lost the data after a reboot" >&2
        cat "$second" >&2
        exit 1
    }
    e2fsck -fn "$DISK" > "$ROOT/build/$TAG-e2fsck.log" 2>&1 || {
        echo "FAIL: e2fsck complained about the $BLOCK_SIZE-byte volume" >&2
        cat "$ROOT/build/$TAG-e2fsck.log" >&2
        exit 1
    }
    echo "PASS: ext2 $BLOCK_SIZE-byte blocks on $DEVICE: mount, write, reboot and e2fsck"
done
