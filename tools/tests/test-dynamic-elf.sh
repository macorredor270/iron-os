#!/usr/bin/env bash
# Focused H9 test: PT_INTERP ELF loader handoff without third-party runtimes.
set -euo pipefail
# readelf output is matched as text: force untranslated messages.
export LC_ALL=C

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
OUT="$ROOT/build/test-dynamic-elf"
mkdir -p "$OUT/iso/boot/grub"

for tool in cargo nasm ld.lld readelf grub-mkrescue qemu-system-x86_64; do
    command -v "$tool" >/dev/null || { echo "Missing tool: $tool" >&2; exit 1; }
done

bash "$ROOT/tools/build.sh" >/dev/null

nasm -f elf64 -Wall -w-reloc-rel-dword "$ROOT/tests/linux/dynamic_interp_loader.asm" -o "$OUT/loader.o"
nasm -f elf64 -Wall -w-reloc-rel-dword "$ROOT/tests/linux/dynamic_interp_main.asm" -o "$OUT/main.o"

# A tiny ET_DYN interpreter. It validates AT_BASE/AT_ENTRY and jumps to AT_ENTRY.
ld.lld -shared -nostdlib -e _start -z noexecstack -z max-page-size=0x1000 \
    -o "$OUT/test-ld" "$OUT/loader.o"

# The main binary is PIE and carries PT_INTERP=/bin/test-ld, like a dynamic ELF.
ld.lld -pie -nostdlib --dynamic-linker=/bin/test-ld -e _start \
    -z noexecstack -z max-page-size=0x1000 -o "$OUT/test-dynamic" "$OUT/main.o"

grep -q 'Requesting program interpreter: /bin/test-ld' <<<"$(readelf -l "$OUT/test-dynamic")"
grep -q 'DYN (Position-Independent Executable file)' <<<"$(readelf -h "$OUT/test-dynamic")"
grep -q 'DYN (Shared object file)' <<<"$(readelf -h "$OUT/test-ld")"

cp "$ROOT/platforms/x86_64/target/x86_64-unknown-none/release/iron" "$OUT/iso/boot/iron.elf"
cp "$OUT/test-ld" "$OUT/iso/boot/test-ld"
cp "$OUT/test-dynamic" "$OUT/iso/boot/test-dynamic"
cat > "$OUT/iso/boot/grub/grub.cfg" <<'CFG'
set timeout=0
set default=0
menuentry "IRON OS PT_INTERP test" {
    multiboot2 /boot/iron.elf
    module2 /boot/test-ld test-ld
    module2 /boot/test-dynamic test-dynamic
    boot
}
CFG

grub-mkrescue -o "$OUT/test.iso" "$OUT/iso" >/dev/null 2>&1
LOG="$OUT/qemu.log"
set +e
(sleep 8; printf 'run test-dynamic\r'; sleep 3) | timeout 20s \
    qemu-system-x86_64 -machine pc,accel=tcg -m 256M -cdrom "$OUT/test.iso" -boot d \
    -display none -monitor none -serial stdio -no-reboot >"$LOG" 2>&1
STATUS=$?
set -e

sed -i 's/\x1b\[[0-9;]*m//g' "$LOG"
grep -aqF 'DYNAMIC-PT-INTERP-OK' "$LOG" || {
    echo "FAIL: dynamic interpreter did not transfer control to AT_ENTRY (qemu=$STATUS)" >&2
    cat "$LOG" >&2
    exit 1
}
grep -aqF '[exit code 23]' "$LOG" || {
    echo "FAIL: dynamic program did not exit with 23" >&2
    cat "$LOG" >&2
    exit 1
}
echo "PASS: x86-64 PIE + PT_INTERP interpreter mapping + AT_BASE/AT_ENTRY handoff"
