#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"

# Default output: the Multiboot2-compliant ELF and a raw binary (IRON OS code
# only). --grub also builds a GRUB ISO for local compatibility testing; it
# embeds GRUB (GPLv3) and is not an IRON OS release artifact.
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
    command -v "$tool" >/dev/null || { echo "Missing tool: $tool" >&2; exit 1; }
done

cargo build --release
ELF="$ROOT/target/i686-unknown-linux-gnu/release/iron-x86-32"
OUT="$ROOT/../../build/x86_32"
python3 -I "$ROOT/../../tools/check-multiboot2.py" "$ELF"
mkdir -p "$OUT"
cp "$ELF" "$OUT/iron-x86-32.elf"
llvm-objcopy -O binary "$ELF" "$OUT/iron-x86-32.bin"

# Native BIOS disk image with IRON OS's own boot sector (shared with x86-64).
# The loader copies the image to 0x100000 (1 MiB); the whole kernel, BSS and
# stack stay inside the 0..4 MiB supervisor window below USER_START (0x400000).
BYTES="$(stat -c '%s' "$OUT/iron-x86-32.bin")"
SECTORS=$(( (BYTES + 511) / 512 ))
IMAGE_END="$(llvm-nm "$ELF" | awk '$3 == "__stack_top" { print $1 }')"
[[ -n "$IMAGE_END" ]] || { echo "Cannot find __stack_top in $ELF." >&2; exit 1; }
if (( SECTORS < 1 || 16#$IMAGE_END > 0x400000 )); then
    echo "x86_32 image ends at 0x$IMAGE_END ($SECTORS sectors); kernel window limit is 0x400000." >&2
    exit 1
fi
CRC="$(python3 -I -c 'import sys,zlib; print(zlib.crc32(open(sys.argv[1],"rb").read()))' "$OUT/iron-x86-32.bin")"
nasm -f bin -Wall -w-reloc-abs-word -w-reloc-abs-dword -w-reloc-rel-dword \
    -D KERNEL_SECTORS="$SECTORS" -D KERNEL_BYTES="$BYTES" -D KERNEL_CRC="$CRC" "$ROOT/../x86_64/boot/mbr.asm" -o "$OUT/iron-x86-32-boot.bin"
rm -f "$OUT/iron-x86-32.img"
truncate -s 16M "$OUT/iron-x86-32.img"
dd if="$OUT/iron-x86-32-boot.bin" of="$OUT/iron-x86-32.img" count=1 conv=notrunc status=none
dd if="$OUT/iron-x86-32-boot.bin" of="$OUT/iron-x86-32.img" skip=1 seek=$((1 + SECTORS)) conv=notrunc status=none
# The loader checks a CRC of exactly BYTES from LBA 1: the disk must hold them.
cmp -n "$BYTES" "$OUT/iron-x86-32.bin" "$OUT/iron-x86-32.img" 0 512 || { echo "Disk image and checksum disagree" >&2; exit 1; }
dd if="$OUT/iron-x86-32.bin" of="$OUT/iron-x86-32.img" bs=512 seek=1 conv=notrunc status=none
OUTPUTS=("$OUT/iron-x86-32.elf" "$OUT/iron-x86-32.bin" "$OUT/iron-x86-32.img")

if (( WITH_GRUB )); then
    mkdir -p "$OUT/iso/boot/grub"
    cp "$ELF" "$OUT/iso/boot/iron-x86-32.elf"
    cp grub/grub.cfg "$OUT/iso/boot/grub/grub.cfg"
    grub-mkrescue -o "$OUT/iron-x86-32.iso" "$OUT/iso" >/dev/null
    OUTPUTS+=("$OUT/iron-x86-32.iso")
else
    rm -rf "$OUT/iso" "$OUT/iron-x86-32.iso"
fi
file "${OUTPUTS[@]}"
echo "Kernel payload: $BYTES bytes ($SECTORS sectors), image ends at 0x$IMAGE_END"
