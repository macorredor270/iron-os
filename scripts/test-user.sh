#!/usr/bin/env bash
# H5: user mode with real, unmodified Linux binaries.
# The built-in assembly programs run at every boot (self-test). This script
# also builds a C program against static glibc (third-party code, LGPL) at test
# time and hands it to the kernel as a Multiboot2 module on a throwaway test
# ISO. Nothing from glibc is ever part of IRON64's own images.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/build/test-user"

expect() {
    local name="$1" log="$2"
    shift 2
    for marker in "$@"; do
        grep -aqF -- "$marker" "$log" || {
            echo "FAIL: $name: missing '$marker'" >&2
            cat "$log" >&2
            exit 1
        }
    done
    echo "PASS: $name"
}

# Built-in programs (native loader).
log="$ROOT/build/user-x86_64.log"
set +e
(sleep 8; printf 'run hello\rrun crash\rrun nonexistent\r'; sleep 3) | timeout 16s \
    qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron64.img,format=raw,if=ide" -boot c \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e
expect "x86_64 user mode: built-in ELF programs, syscalls, fault isolation" "$log" \
    "[OK] User mode self-test passed" "Hola desde el espacio de usuario de IRON64 (ñ€😀)" \
    "machine: x86_64" "[exit code 42]" "crash killed: #PF page fault" "[exit code 139]" \
    "Programs: hello crash"

# AArch64: built-in programs at EL1 entry and when entered at EL2.
if command -v qemu-system-aarch64 >/dev/null; then
    for machine in virt virt,virtualization=on; do
        log="$ROOT/build/user-aarch64-${machine%%,*}.log"
        set +e
        (sleep 8; printf 'run hello\rrun crash\r'; sleep 3) | timeout 16s \
            qemu-system-aarch64 -machine "$machine" -cpu cortex-a72 -m 256M \
            -kernel "$ROOT/build/aarch64/iron64-aarch64.elf" \
            -display none -monitor none -serial stdio >"$log" 2>&1
        set -e
        expect "aarch64 ($machine) user mode: built-in ELF programs, syscalls, TLS, fault isolation" "$log" \
            "[OK] User mode self-test passed" "Hola desde el espacio de usuario de IRON64 (ñ€😀)" \
            "machine: aarch64" "[exit code 42]" "crash killed: data abort from a lower EL" "[exit code 139]"
    done
else
    echo "SKIP: aarch64 user mode (qemu-system-aarch64 not installed)"
fi

if ! command -v gcc >/dev/null || ! command -v grub-mkrescue >/dev/null; then
    echo "SKIP: static glibc program (gcc or grub-mkrescue not installed)"
    exit 0
fi
mkdir -p "$OUT/iso/boot/grub"
if ! gcc -static -O2 -o "$OUT/hello-glibc" "$ROOT/tests/linux/hello-glibc.c" 2>"$OUT/gcc.log"; then
    echo "SKIP: static glibc program (static glibc not available)"
    exit 0
fi
cp "$ROOT/target/x86_64-unknown-none/release/iron64" "$OUT/iso/boot/iron64.elf"
cp "$OUT/hello-glibc" "$OUT/iso/boot/hello-glibc"
cat > "$OUT/iso/boot/grub/grub.cfg" <<'CFG'
set timeout=0
set default=0
menuentry "IRON64 user-mode test" {
    multiboot2 /boot/iron64.elf
    module2 /boot/hello-glibc hello-glibc
    boot
}
CFG
grub-mkrescue -o "$OUT/test.iso" "$OUT/iso" >/dev/null 2>&1
log="$ROOT/build/user-glibc.log"
set +e
(sleep 10; printf 'run hello-glibc\r'; sleep 4) | timeout 20s \
    qemu-system-x86_64 -machine pc,accel=tcg -m 256M -cdrom "$OUT/test.iso" -boot d \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e
expect "x86_64 unmodified static glibc program (printf, malloc, uname, TLS)" "$log" \
    "[OK] Boot module: hello-glibc" "Hola desde glibc estático en IRON64 (ñ€😀)" \
    "argv[0]=hello-glibc argc=1 sistema=Linux máquina=x86_64 malloc ok" "[exit code 7]"
