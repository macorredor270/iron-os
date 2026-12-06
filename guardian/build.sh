#!/usr/bin/env bash
# Builds the IRON64 Guardian and the complete disk image:
# MBR -> Guardian -> IRON64 (x86-64 or x86-32, chosen by the CPU).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
OUT="$ROOT/build/guardian"
mkdir -p "$OUT"

"$ROOT/scripts/build.sh" >/dev/null
"$ROOT/platforms/x86_32/build.sh" >/dev/null
(cd "$ROOT/guardian" && cargo build --release)

ELF="$ROOT/guardian/target/i686-unknown-linux-gnu/release/iron64-guardian"
llvm-objcopy -O binary "$ELF" "$OUT/guardian.bin"
END="$(llvm-nm "$ELF" | awk '$3 == "__stack_top" { print $1 }')"
(( 16#$END <= 0x1000000 )) || { echo "Guardian ends at 0x$END, beyond its 8-16 MiB region" >&2; exit 1; }
SECTORS=$(( ($(stat -c %s "$OUT/guardian.bin") + 511) / 512 ))
nasm -f bin -Wall -w-reloc-abs-word -D KERNEL_SECTORS="$SECTORS" "$ROOT/boot/mbr.asm" -o "$OUT/mbr.bin"

# Kernels are stored stripped; the Guardian loads them by their ELF headers.
llvm-objcopy --strip-all "$ROOT/build/iron64.elf" "$OUT/kernel-x86_64.elf"
llvm-objcopy --strip-all "$ROOT/build/x86_32/iron64-x86-32.elf" "$OUT/kernel-x86_32.elf"
python3 -I "$ROOT/scripts/make-disk.py" --mbr "$OUT/mbr.bin" --guardian "$OUT/guardian.bin" \
    --kernel kernel-x86_64 "$OUT/kernel-x86_64.elf" \
    --kernel kernel-x86_32 "$OUT/kernel-x86_32.elf" \
    --out "$ROOT/build/iron64-disk.img"
echo "Disk image: $ROOT/build/iron64-disk.img"
