#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"

# Default output contains IRON64 code only: the native BIOS image and the ELF.
# The ELF stays Multiboot2-compliant, so any GRUB installation can boot it.
# --grub additionally builds a GRUB ISO for local compatibility testing; that
# ISO embeds GRUB (GPLv3) and is not an IRON64 release artifact.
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
cargo build --release

ELF="$ROOT/target/x86_64-unknown-none/release/iron64"
KERNEL="$ROOT/build/iron64-kernel.bin"
llvm-objcopy -O binary "$ELF" "$KERNEL"

python3 -I "$ROOT/scripts/check-multiboot2.py" "$ELF"

BYTES="$(stat -c '%s' "$KERNEL")"
SECTORS=$(( (BYTES + 511) / 512 ))
# The native loader runs in real mode and loads the image at 0x10000. The whole
# image, including NOLOAD BSS (page tables, stack), must stay in conventional
# memory below 0x80000 so it never overlaps the EBDA/VGA/BIOS area, and below
# the 32-bit bootstrap stack at 0x90000.
BSS_END="$(llvm-nm "$ELF" | awk '$3 == "__bss_end" { print $1 }')"
if [[ -z "$BSS_END" ]]; then
    echo "Cannot find __bss_end in $ELF." >&2
    exit 1
fi
if (( SECTORS < 1 || 16#$BSS_END > 0x80000 )); then
    echo "Kernel image ends at 0x$BSS_END ($SECTORS sectors); native loader limit is 0x80000." >&2
    exit 1
fi

nasm -f bin -Wall -w-reloc-abs-word -D KERNEL_SECTORS="$SECTORS" \
    boot/mbr.asm -o build/iron64-boot.bin

# Raw BIOS disk: sector 0 is our bootloader; the kernel begins at LBA 1.
truncate -s 16M build/iron64.img
dd if=build/iron64-boot.bin of=build/iron64.img conv=notrunc status=none
dd if="$KERNEL" of=build/iron64.img bs=512 seek=1 conv=notrunc status=none

install -m 0644 "$ELF" build/iron64.elf
OUTPUTS=("$ELF" build/iron64-boot.bin build/iron64.img)

if (( WITH_GRUB )); then
    # Compatibility test only: this ISO contains GRUB and is never released.
    mkdir -p build/iso/boot/grub
    install -m 0644 "$ELF" build/iso/boot/iron64.elf
    install -m 0644 grub/grub.cfg build/iso/boot/grub/grub.cfg
    grub-mkrescue -o build/iron64-grub.iso build/iso >/dev/null
    OUTPUTS+=(build/iron64-grub.iso)
else
    rm -rf build/iso build/iron64-grub.iso
fi

echo
echo "IRON64 build complete"
file "${OUTPUTS[@]}"
ls -lh "${OUTPUTS[@]}"
echo "Kernel payload: $BYTES bytes ($SECTORS sectors)"
