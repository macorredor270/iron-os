#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Complete disk: IRON OS MBR -> Guardian -> IRON OS x86-64 or x86-32.
IMAGE="$ROOT/build/iron-disk.img"
TARGET="${1:-}"

if [[ $EUID -ne 0 ]]; then
    echo "Run as root: sudo $0 /dev/sdX" >&2
    exit 1
fi
if [[ -z "$TARGET" || ! -b "$TARGET" ]]; then
    echo "Usage: sudo $0 /dev/sdX" >&2
    exit 1
fi
if [[ ! -f "$IMAGE" ]]; then
    echo "Missing $IMAGE. Build first: $ROOT/guardian/build.sh" >&2
    exit 1
fi
if [[ "$(lsblk -dn -o TYPE "$TARGET")" != "disk" ]]; then
    echo "Refusing: target must be a whole disk, not a partition." >&2
    exit 1
fi
# Here-string, not a pipe: with pipefail, `grep -q` exiting early could make
# lsblk fail with SIGPIPE and turn "mounted" into "not mounted".
if grep -q '[^[:space:]]' <<<"$(lsblk -nrpo MOUNTPOINT "$TARGET")"; then
    echo "Refusing: target or one of its partitions is mounted." >&2
    exit 1
fi

ROOT_SOURCE="$(findmnt -n -o SOURCE / || true)"
ROOT_PARENT=""
if [[ -b "$ROOT_SOURCE" ]]; then
    ROOT_PARENT="$(lsblk -no PKNAME "$ROOT_SOURCE" 2>/dev/null | head -n1 || true)"
fi
TARGET_NAME="$(basename "$TARGET")"
if [[ "$TARGET_NAME" == "$ROOT_PARENT" || "$TARGET" == "$ROOT_SOURCE" ]]; then
    echo "Refusing: target appears to contain the running system." >&2
    exit 1
fi

echo "WARNING: ALL DATA ON $TARGET WILL BE OVERWRITTEN."
lsblk -o NAME,SIZE,MODEL,TYPE,MOUNTPOINTS "$TARGET"
read -r -p "Type ERASE:$TARGET to continue: " ANSWER
if [[ "$ANSWER" != "ERASE:$TARGET" ]]; then
    echo "Cancelled."
    exit 1
fi

dd if="$IMAGE" of="$TARGET" bs=4M conv=fsync status=progress
sync
echo "IRON OS written to $TARGET."
echo "Boot it in Legacy/CSM mode (UEFI is not supported yet); press G during boot for the Guardian."
