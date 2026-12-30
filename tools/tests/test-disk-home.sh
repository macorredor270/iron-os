#!/usr/bin/env bash
# A disk labelled as IRON OS's own is mounted at start with the home directory
# on it, on every architecture: what a program leaves there is there after a
# restart. A disk of another system is not touched until `mount` asks for it.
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
if [[ "$IRON_ARCH" = x86_64 ]]; then ./tools/build.sh >/dev/null; fi

DISK="$ROOT/build/iron-home-$IRON_ARCH.img"
LOG="$ROOT/build/disk-home-$IRON_ARCH.log"

fail() {
    echo "FAIL ($IRON_ARCH): $1" >&2
    tail -40 "$LOG" >&2
    exit 1
}

# boot <commands for the shell>
boot() {
    set +e
    (
        sleep 14
        printf 'sh\r'
        sleep 2
        printf '%b' "$1"
        sleep 4
    ) | timeout 26s \
        "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
        -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
        -drive "id=iron-data,if=none,file=$DISK,format=raw" \
        -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256 \
        -display none -monitor none -serial stdio -no-reboot >"$LOG" 2>&1
    set -e
}

disk() {
    rm -f "$DISK"
    truncate -s 64M "$DISK"
    mke2fs -q -t ext4 -L "$1" -F "$DISK"
}

disk iron-data
boot 'cd; echo kept-$((6*7)) > note; mount; df; sync\r'
grep -aq 'Disk mounted at /mnt with the home directory' "$LOG" ||
    fail 'the disk was not mounted at start'
grep -aq '/dev/disk on /mnt type ext4' "$LOG" || fail 'mount does not list the disk'
boot 'cat /root/note; ls -ld /root; umount\r'
grep -aq 'kept-42' "$LOG" || fail 'the home directory was lost'
grep -aq ' -> /mnt/root' "$LOG" || fail '/root is not on the disk'
grep -aqi 'busy' "$LOG" || fail 'the disk was taken away with the home directory on it'
[[ "$(debugfs -R 'cat /root/note' "$DISK" 2>/dev/null)" = kept-42 ]] ||
    fail 'the file is not on the disk'
e2fsck -fn "$DISK" >"$LOG.fsck" 2>&1 || fail 'e2fsck found damage'

disk other
sum=$(sha256sum <"$DISK")
boot 'mount; echo other-$((1+1))\r'
grep -aq 'other-2' "$LOG" || fail 'no shell'
if grep -aq '/dev/disk on' "$LOG"; then fail 'a disk of another system was mounted'; fi
[[ "$(sha256sum <"$DISK")" = "$sum" ]] || fail 'a disk of another system was written'
boot 'mount /dev/disk /mnt; echo asked > /mnt/file; umount; mount; echo done-$((1+1))\r'
grep -aq 'done-2' "$LOG" || fail 'umount did not end'
[[ "$(debugfs -R 'cat /file' "$DISK" 2>/dev/null)" = asked ]] ||
    fail 'mount and umount did not write the file'
echo "PASS ($IRON_ARCH): the home directory lives on the disk; other disks wait for mount"
