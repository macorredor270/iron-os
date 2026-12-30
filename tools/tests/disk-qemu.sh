# QEMU wrapper of the disk tests (run with bash, see disk-lib.sh): takes the
# x86-64 command line written in a test and boots the kernel of $IRON_ARCH with
# the same data disk.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
case "${IRON_ARCH:-x86_64}" in
    x86_64) exec qemu-system-x86_64 "$@" ;;
    x86_32) exec qemu-system-i386 "${@//iron.img/x86_32\/iron-x86-32.img}" ;;
esac
args=()
while (($#)); do
    case "$1" in
        -machine)
            args+=(-machine virt -cpu cortex-a72)
            shift
            ;;
        -boot) shift ;;
        -drive)
            if [[ $2 == *iron.img,* ]]; then
                args+=(-kernel "$ROOT/build/aarch64/iron-aarch64.elf")
                shift
            else
                args+=("$1")
            fi
            ;;
        virtio-rng-pci*) args+=(virtio-rng-device) ;;
        virtio-blk-pci,*) args+=("virtio-blk-device,drive=iron-data") ;;
        *) args+=("$1") ;;
    esac
    shift
done
exec qemu-system-aarch64 "${args[@]}"
