#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"

# Default output: the Multiboot2-compliant ELF and a raw binary (IRON64 code
# only). --grub also builds a GRUB ISO for local compatibility testing; it
# embeds GRUB (GPLv3) and is not an IRON64 release artifact.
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
ELF="$ROOT/target/i686-unknown-linux-gnu/release/iron64-x86-32"
OUT="$ROOT/../../build/x86_32"
python3 -I "$ROOT/../../scripts/check-multiboot2.py" "$ELF"
mkdir -p "$OUT"
cp "$ELF" "$OUT/iron64-x86-32.elf"
llvm-objcopy -O binary "$ELF" "$OUT/iron64-x86-32.bin"

# Native BIOS disk image with IRON64's own boot sector (shared with x86-64).
# The loader runs in real mode at 0x10000: the image, BSS and stack must end
# below 0x80000 (conventional memory, under the EBDA/VGA/BIOS areas).
BYTES="$(stat -c '%s' "$OUT/iron64-x86-32.bin")"
SECTORS=$(( (BYTES + 511) / 512 ))
IMAGE_END="$(llvm-nm "$ELF" | awk '$3 == "__stack_top" { print $1 }')"
[[ -n "$IMAGE_END" ]] || { echo "Cannot find __stack_top in $ELF." >&2; exit 1; }
if (( SECTORS < 1 || 16#$IMAGE_END > 0x80000 )); then
    echo "x86_32 image ends at 0x$IMAGE_END ($SECTORS sectors); native loader limit is 0x80000." >&2
    exit 1
fi
nasm -f bin -Wall -w-reloc-abs-word -D KERNEL_SECTORS="$SECTORS" "$ROOT/../../boot/mbr.asm" -o "$OUT/iron64-x86-32-boot.bin"
rm -f "$OUT/iron64-x86-32.img"
truncate -s 16M "$OUT/iron64-x86-32.img"
dd if="$OUT/iron64-x86-32-boot.bin" of="$OUT/iron64-x86-32.img" conv=notrunc status=none
dd if="$OUT/iron64-x86-32.bin" of="$OUT/iron64-x86-32.img" bs=512 seek=1 conv=notrunc status=none
OUTPUTS=("$OUT/iron64-x86-32.elf" "$OUT/iron64-x86-32.bin" "$OUT/iron64-x86-32.img")

if (( WITH_GRUB )); then
    mkdir -p "$OUT/iso/boot/grub"
    cp "$ELF" "$OUT/iso/boot/iron64-x86-32.elf"
    cp grub/grub.cfg "$OUT/iso/boot/grub/grub.cfg"
    grub-mkrescue -o "$OUT/iron64-x86-32.iso" "$OUT/iso" >/dev/null
    OUTPUTS+=("$OUT/iron64-x86-32.iso")
else
    rm -rf "$OUT/iso" "$OUT/iron64-x86-32.iso"
fi
file "${OUTPUTS[@]}"
echo "Kernel payload: $BYTES bytes ($SECTORS sectors), image ends at 0x$IMAGE_END"
