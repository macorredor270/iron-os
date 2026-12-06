#!/usr/bin/env bash
# H5: user mode with real, unmodified Linux binaries.
# The built-in assembly programs run at every boot (self-test). This script
# also builds a C program against static glibc (third-party code, LGPL) at test
# time and hands it to the kernel as a Multiboot2 module on a throwaway test
# ISO. Nothing from glibc is ever part of IRON OS's own images.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/build/test-user"

expect() {
    local name="$1" log="$2"
    shift 2
    # Boot messages are coloured with ANSI codes: compare plain text.
    sed -i 's/\x1b\[[0-9;]*m//g' "$log"
    for marker in "$@"; do
        grep -aqF -- "$marker" "$log" || {
            echo "FAIL: $name: missing '$marker'" >&2
            cat "$log" >&2
            exit 1
        }
    done
    echo "PASS: $name"
}

# File tree and terminal file commands, typed after the programs.
FILES_INPUT='cat /etc/os-release\rcd /usr/share/iron\rpwd\rls -l /etc\rcat ../../../etc/hostname nada\r'
FILES_MARKERS=(
    "[OK] initramfs: 4 directories, 5 files"
    'PRETTY_NAME="IRON OS 0.1.0"'
    "iron /usr/share/iron ❯ pwd"
    "-rw-r--r--  1 root root        22 motd"
    "lrwxrwxrwx  1 root root        24 README -> ../usr/share/iron/README"
    "cat: nada: No such file or directory"
)

# Built-in programs (native loader).
log="$ROOT/build/user-x86_64.log"
set +e
(sleep 8; printf 'run hello\rrun crash\rrun nonexistent\rrun lee\r'; sleep 1; printf 'hola ñañá\177\177a!\r'; sleep 1; printf "$FILES_INPUT"; sleep 3) | timeout 16s \
    qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e
expect "x86_64 user mode: built-in ELF programs, syscalls, fault isolation, files" "$log" \
    "[OK] User mode self-test passed" "Hola desde el espacio de usuario de IRON OS (ñ€😀)" \
    "machine: x86_64" "[exit code 42]" "crash killed: #PF page fault" "[exit code 139]" \
    "Programs: hello crash lee" "Has escrito: hola ñaa!" "[exit code 11]" "${FILES_MARKERS[@]}"

# x86 32-bit: built-in i386 programs (native loader, Atom N270 = SSE2-era CPU).
"$ROOT/platforms/x86_32/build.sh" >/dev/null
log="$ROOT/build/user-x86_32.log"
set +e
(sleep 8; printf 'run hello\rrun crash\rrun lee\r'; sleep 1; printf 'hola ñañá\177\177a!\r'; sleep 1; printf "$FILES_INPUT"; sleep 3) | timeout 16s \
    qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m 256M \
    -drive "file=$ROOT/build/x86_32/iron-x86-32.img,format=raw,if=ide" -boot c \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e
expect "x86_32 user mode: built-in i386 ELF programs, int 0x80, TLS, fault isolation, files" "$log" \
    "[OK] User mode self-test passed" "Hola desde el espacio de usuario de IRON OS (ñ€😀)" \
    "machine: i686" "[exit code 42]" "crash killed: #PF page fault" "[exit code 139]" \
    "Has escrito: hola ñaa!" "[exit code 11]" "${FILES_MARKERS[@]}"

# AArch64: built-in programs at EL1 entry and when entered at EL2.
if command -v qemu-system-aarch64 >/dev/null; then
    for machine in virt virt,virtualization=on; do
        log="$ROOT/build/user-aarch64-${machine%%,*}.log"
        set +e
        (sleep 8; printf 'run hello\rrun crash\rrun lee\r'; sleep 1; printf 'hola ñañá\177\177a!\r'; sleep 1; printf "$FILES_INPUT"; sleep 3) | timeout 16s \
            qemu-system-aarch64 -machine "$machine" -cpu cortex-a72 -m 256M \
            -kernel "$ROOT/build/aarch64/iron-aarch64.elf" \
            -display none -monitor none -serial stdio >"$log" 2>&1
        set -e
        expect "aarch64 ($machine) user mode: built-in ELF programs, syscalls, TLS, fault isolation, files" "$log" \
            "[OK] User mode self-test passed" "Hola desde el espacio de usuario de IRON OS (ñ€😀)" \
            "machine: aarch64" "[exit code 42]" "crash killed: data abort from a lower EL" "[exit code 139]" \
            "Has escrito: hola ñaa!" "[exit code 11]" "${FILES_MARKERS[@]}"
    done
else
    echo "SKIP: aarch64 user mode (qemu-system-aarch64 not installed)"
fi

if ! command -v gcc >/dev/null || ! command -v grub-mkrescue >/dev/null; then
    echo "SKIP: static glibc program (gcc or grub-mkrescue not installed)"
    exit 0
fi
# Same C source for x86_64 and i386, each passed as a Multiboot2 module.
glibc_test() {
    local arch="$1" kernel="$2" qemu="$3" machine="$4"
    shift 4
    local dir="$OUT/$arch" log="$ROOT/build/user-glibc-$arch.log"
    mkdir -p "$dir/iso/boot/grub"
    if ! gcc "$@" -static -O2 -o "$dir/hello-glibc" "$ROOT/tests/linux/hello-glibc.c" 2>"$dir/gcc.log"; then
        echo "SKIP: $arch static glibc program (static glibc for $arch not available)"
        return 0
    fi
    cp "$kernel" "$dir/iso/boot/iron.elf"
    cp "$dir/hello-glibc" "$dir/iso/boot/hello-glibc"
    cat > "$dir/iso/boot/grub/grub.cfg" <<'CFG'
set timeout=0
set default=0
menuentry "IRON OS user-mode test" {
    multiboot2 /boot/iron.elf
    module2 /boot/hello-glibc hello-glibc
    boot
}
CFG
    grub-mkrescue -o "$dir/test.iso" "$dir/iso" >/dev/null 2>&1
    set +e
    (sleep 10; printf 'run hello-glibc\r'; sleep 4) | timeout 20s \
        "$qemu" -machine pc,accel=tcg "${QEMU_CPU[@]}" -m 256M -cdrom "$dir/test.iso" -boot d \
        -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
    set -e
    expect "$arch unmodified static glibc program (printf, malloc, uname, TLS, files)" "$log" \
        "[OK] Boot module: hello-glibc" "Hola desde glibc estático en IRON OS (ñ€😀)" \
        "argv[0]=hello-glibc argc=1 sistema=Linux máquina=$machine malloc ok" \
        'archivos: NAME="IRON OS" cwd=/tmp/prueba tamaño=10 leído="línea 42" entradas=3 borrado=sí' \
        "[exit code 7]"
}

QEMU_CPU=()
glibc_test x86_64 "$ROOT/target/x86_64-unknown-none/release/iron" qemu-system-x86_64 x86_64
QEMU_CPU=(-cpu n270)
glibc_test x86_32 "$ROOT/platforms/x86_32/target/i686-unknown-linux-gnu/release/iron-x86-32" \
    qemu-system-i386 i686 -m32
