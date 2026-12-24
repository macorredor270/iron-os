#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"

# Default output contains IRON OS code only: the native BIOS image and the ELF.
# The ELF stays Multiboot2-compliant, so any GRUB installation can boot it.
# --grub additionally builds a GRUB ISO for local compatibility testing; that
# ISO embeds GRUB (GPLv3) and is not an IRON OS release artifact.
WITH_GRUB=0
for argument in "$@"; do
    case "$argument" in
        --grub) WITH_GRUB=1 ;;
        *) echo "Usage: $0 [--grub]" >&2; exit 1 ;;
    esac
done

TOOLS=(cargo nasm llvm-objcopy llvm-nm python3)
(( WITH_GRUB )) && TOOLS+=(grub-mkrescue)
for tool in "${TOOLS[@]}"; do
    command -v "$tool" >/dev/null || {
        echo "Missing build tool: $tool" >&2
        exit 1
    }
done

mkdir -p build
(cd "$ROOT/platforms/x86_64" && cargo build --release)

ELF="$ROOT/platforms/x86_64/target/x86_64-unknown-none/release/iron"
KERNEL="$ROOT/build/iron-kernel.bin"
llvm-objcopy -O binary "$ELF" "$KERNEL"

python3 -I "$ROOT/tools/check-multiboot2.py" "$ELF"

BYTES="$(stat -c '%s' "$KERNEL")"
SECTORS=$(( (BYTES + 511) / 512 ))
# The native loader copies the image to 0x100000 (1 MiB). The kernel window
# (up to the BSS; the packed programs follow it) stays below USER_START (0x400000 = 4 MiB).
BSS_END="$(llvm-nm "$ELF" | awk '$3 == "__bss_end" { print $1 }')"
if [[ -z "$BSS_END" ]]; then
    echo "Cannot find __bss_end in $ELF." >&2
    exit 1
fi
if (( SECTORS < 1 || 16#$BSS_END > 0x400000 )); then
    echo "Kernel image ends at 0x$BSS_END ($SECTORS sectors); kernel window limit is 0x400000." >&2
    exit 1
fi

CRC="$(python3 -I -c 'import sys,zlib; print(zlib.crc32(open(sys.argv[1],"rb").read()))' "$KERNEL")"
nasm -f bin -Wall -w-reloc-abs-word -w-reloc-abs-dword -w-reloc-rel-dword \
    -D KERNEL_SECTORS="$SECTORS" -D KERNEL_BYTES="$BYTES" -D KERNEL_CRC="$CRC" platforms/x86_64/boot/mbr.asm -o build/iron-boot.bin

# Raw BIOS disk: sector 0 is our bootloader, the kernel begins at LBA 1 and
# the loader's second stage follows it.
truncate -s 16M build/iron.img
dd if=build/iron-boot.bin of=build/iron.img count=1 conv=notrunc status=none
dd if=build/iron-boot.bin of=build/iron.img skip=1 seek=$((1 + SECTORS)) conv=notrunc status=none
dd if="$KERNEL" of=build/iron.img bs=512 seek=1 conv=notrunc status=none
# The loader checks a CRC of exactly BYTES from LBA 1: the disk must hold them.
cmp -n "$BYTES" "$KERNEL" "build/iron.img" 0 512 || { echo "Disk image and checksum disagree" >&2; exit 1; }

install -m 0644 "$ELF" build/iron.elf
OUTPUTS=("$ELF" build/iron-boot.bin build/iron.img)

if (( WITH_GRUB )); then
    # Compatibility test only: this ISO contains GRUB and is never released.
    mkdir -p build/iso/boot/grub
    install -m 0644 "$ELF" build/iso/boot/iron.elf
    install -m 0644 platforms/x86_64/grub/grub.cfg build/iso/boot/grub/grub.cfg
    python3 -I "$ROOT/tools/multiboot2-gfx.py" "$ELF" build/iso/boot/iron-gfx.elf
    python3 -I "$ROOT/tools/check-multiboot2.py" build/iso/boot/iron-gfx.elf
    grub-mkrescue -o build/iron-grub.iso build/iso >/dev/null
    OUTPUTS+=(build/iron-grub.iso)
else
    rm -rf build/iso build/iron-grub.iso
fi

echo
echo "IRON OS build complete"
file "${OUTPUTS[@]}"
ls -lh "${OUTPUTS[@]}"
echo "Kernel payload: $BYTES bytes ($SECTORS sectors)"
