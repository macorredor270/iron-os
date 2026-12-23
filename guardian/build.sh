#!/usr/bin/env bash
# Builds the IRON Guardian and the complete disk image:
# MBR -> Guardian -> IRON OS (x86-64 or x86-32, chosen by the CPU).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
OUT="$ROOT/build/guardian"
mkdir -p "$OUT"

"$ROOT/tools/build.sh" >/dev/null
"$ROOT/platforms/x86_32/build.sh" >/dev/null
(cd "$ROOT/guardian" && cargo build --release)

ELF="$ROOT/guardian/target/i686-unknown-linux-gnu/release/iron-guardian"
llvm-objcopy -O binary "$ELF" "$OUT/guardian.bin"
END="$(llvm-nm "$ELF" | awk '$3 == "__stack_top" { print $1 }')"
(( 16#$END <= 0x1000000 )) || { echo "Guardian ends at 0x$END, beyond its 8-16 MiB region" >&2; exit 1; }
BYTES=$(stat -c %s "$OUT/guardian.bin")
# Loaded at 0x10000; 0x70000 is the BIOS disk bounce buffer and the
# real-mode stack lives below 0x7000.
(( 0x10000 + BYTES <= 0x60000 )) || { echo "Guardian image too large ($BYTES bytes)" >&2; exit 1; }
SECTORS=$(( (BYTES + 511) / 512 ))
CRC="$(python3 -I -c 'import sys,zlib; print(zlib.crc32(open(sys.argv[1],"rb").read()))' "$OUT/guardian.bin")"
nasm -f bin -Wall -w-reloc-abs-word -D LOAD_LOW=1 -D KERNEL_SECTORS="$SECTORS" -D KERNEL_BYTES="$BYTES" -D KERNEL_CRC="$CRC" "$ROOT/platforms/x86_64/boot/mbr.asm" -o "$OUT/mbr.bin"

# Kernels are stored stripped; the Guardian loads them by their ELF headers.
llvm-objcopy --strip-all "$ROOT/build/iron.elf" "$OUT/kernel-x86_64.elf"
llvm-objcopy --strip-all "$ROOT/build/x86_32/iron-x86-32.elf" "$OUT/kernel-x86_32.elf"
python3 -I "$ROOT/tools/make-disk.py" --mbr "$OUT/mbr.bin" --guardian "$OUT/guardian.bin" \
    --kernel kernel-x86_64 "$OUT/kernel-x86_64.elf" \
    --kernel kernel-x86_32 "$OUT/kernel-x86_32.elf" \
    --out "$ROOT/build/iron-disk.img"
# The MBR checks a CRC of exactly BYTES from LBA 1: the disk must hold them.
cmp -n "$BYTES" "$OUT/guardian.bin" "$ROOT/build/iron-disk.img" 0 512 || { echo "Disk image and checksum disagree" >&2; exit 1; }
echo "Disk image: $ROOT/build/iron-disk.img"
