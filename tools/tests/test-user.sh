#!/usr/bin/env bash
# H5-H9 groundwork: user mode, process/TTY job control, epoll/futex/time ABI, own Rust utilities,
# and unmodified static glibc binaries passed as Multiboot2 modules.
# glibc (LGPL) is only used at test time and is never part of IRON OS images.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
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

# File tree and real /bin Rust programs (`ironbox` multi-call + symlinks).
FILES_INPUT='cat /etc/os-release\rcd /usr/share/iron\rpwd\rls -l /etc\rcat ../../../etc/hostname nada\recho hola rust ñ😀\rmkdir -p /tmp/h6/sub\rtouch /tmp/h6/uno.txt\rln -s uno.txt /tmp/h6/enlace\rstat /tmp/h6/enlace\rmv /tmp/h6/uno.txt /tmp/h6/sub\rls -l /tmp/h6/sub\rironbox ls /tmp/h6\rrm -r /tmp/h6\rls /tmp/h6\rrun true\rrun false\rrun uname -m\r'
FILES_MARKERS=(
    "[OK] initramfs:"
    "19 links"
    'PRETTY_NAME="IRON OS 0.1.0"'
    "iron /usr/share/iron ❯ pwd"
    "/usr/share/iron"
    "-rw-r--r--  1 root root        22 motd"
    "lrwxrwxrwx  1 root root        24 README -> ../usr/share/iron/README"
    "cat: nada: No such file or directory"
    "hola rust ñ😀"
    "symbolic link"
    "-> uno.txt"
    "-rw-r--r--  1 root root         0 uno.txt"
    "enlace  sub"
    "ls: /tmp/h6: No such file or directory"
    "[exit code 0]"
    "[exit code 1]"
    "TTY-RAW-OK"
    "CLOCK-MONOTONIC-GETRES-OK"
    "EVENTFD-COUNTER-OK"
    "EPOLL-EDGE-ONESHOT-OK"
    "FUTEX-PRIVATE-ABI-OK"
    "JOB-CONTROL-STOP-CONTINUE-OK"
    "SIGNAL-INTERRUPTS-BLOCKED-READ-OK"
    "SIGNAL-RTSIGRETURN-OK"
    "TTY-ISIG-FOREGROUND-OK"
    "VFORK-EXEC-OK"
    "iron-check h7 ok"
)

# Built-in programs + /bin Rust tools (native loader).
log="$ROOT/build/user-x86_64.log"
set +e
(sleep 8; printf 'run hello\rrun crash\rrun nonexistent\rrun lee\r'; sleep 1; printf 'hola ñañá\177\177a!\r'; sleep 1; printf "$FILES_INPUT"; sleep 1; printf 'run iron-check\r'; sleep 4; printf 'abc'; sleep 1; printf 'u'; sleep 0.15; printf 'v'; sleep 0.15; printf 'w'; sleep 0.75; printf 'R'; sleep 1; printf '\003'; sleep 3) | timeout 35s \
    qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e
expect "x86_64 user mode: /bin Rust programs, syscalls, fault isolation, files" "$log" \
    "[OK] User mode self-test passed" "Hola desde el espacio de usuario de IRON OS (ñ€😀)" \
    "machine: x86_64" "[exit code 42]" "crash killed: #PF page fault" "[exit code 139]" \
    "Programs in /bin:" "ironbox" "Has escrito: hola ñaa!" "[exit code 11]" "${FILES_MARKERS[@]}"

# User-space IRON Shell: process groups, PATH, pipelines and file redirection.
log="$ROOT/build/user-shell-x86_64.log"
set +e
(sleep 8; printf 'sh\r'; sleep 1; printf 'echo USER-SHELL-OK\r'; sleep 1; printf 'echo PIPE-OK | cat\r'; sleep 1; printf 'echo REDIR-OK > /tmp/iron-shell-test\r'; sleep 1; printf 'cat < /tmp/iron-shell-test\r'; sleep 1; printf 'exit\r'; sleep 2) | timeout 25s \
    qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e
expect "x86_64 user-space shell: commands, pipelines and redirections" "$log" \
    "IRON OS user shell" "USER-SHELL-OK" "PIPE-OK" "REDIR-OK"

# x86 32-bit: /bin i386 Rust tools + assembly tests (native loader, Atom N270).
"$ROOT/platforms/x86_32/build.sh" >/dev/null
log="$ROOT/build/user-x86_32.log"
set +e
(sleep 8; printf 'run hello\rrun crash\rrun lee\r'; sleep 1; printf 'hola ñañá\177\177a!\r'; sleep 1; printf "$FILES_INPUT"; sleep 1; printf 'run iron-check\r'; sleep 4; printf 'abc'; sleep 1; printf 'u'; sleep 0.15; printf 'v'; sleep 0.15; printf 'w'; sleep 0.75; printf 'R'; sleep 1; printf '\003'; sleep 3) | timeout 35s \
    qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m 256M \
    -drive "file=$ROOT/build/x86_32/iron-x86-32.img,format=raw,if=ide" -boot c \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e
expect "x86_32 user mode: /bin i386 Rust programs, int 0x80, TLS, fault isolation, files" "$log" \
    "[OK] User mode self-test passed" "Hola desde el espacio de usuario de IRON OS (ñ€😀)" \
    "machine: i686" "[exit code 42]" "crash killed: #PF page fault" "[exit code 139]" \
    "Has escrito: hola ñaa!" "[exit code 11]" "${FILES_MARKERS[@]}"

# AArch64: real /bin Rust tools + assembly tests at EL1 entry and EL2.
if command -v qemu-system-aarch64 >/dev/null; then
    "$ROOT/platforms/aarch64/build.sh" >/dev/null
    for machine in virt virt,virtualization=on; do
        log="$ROOT/build/user-aarch64-${machine%%,*}.log"
        set +e
        (sleep 8; printf 'run hello\rrun crash\rrun lee\r'; sleep 1; printf 'hola ñañá\177\177a!\r'; sleep 1; printf "$FILES_INPUT"; sleep 1; printf 'run iron-check\r'; sleep 4; printf 'abc'; sleep 1; printf 'u'; sleep 0.15; printf 'v'; sleep 0.15; printf 'w'; sleep 0.75; printf 'R'; sleep 1; printf '\003'; sleep 3) | timeout 35s \
            qemu-system-aarch64 -machine "$machine" -cpu cortex-a72 -m 256M \
            -kernel "$ROOT/build/aarch64/iron-aarch64.elf" \
            -display none -monitor none -serial stdio >"$log" 2>&1
        set -e
        expect "aarch64 ($machine) user mode: /bin Rust programs, syscalls, TLS, fault isolation, files" "$log" \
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
    # x86-32 (Atom N270 reference CPU) has no AVX; skip AVX-using glibc there.
    # x86-64 now enables AVX (CR4.OSXSAVE + XCR0) so an AVX-using host glibc
    # can run single-threaded (YMM_H save/restore across switches is still a
    # later block).
    if [ "$arch" != "x86_64" ] && command -v objdump >/dev/null \
        && objdump -d "$dir/hello-glibc" 2>/dev/null \
            | grep -E '^[[:space:]]*[[:xdigit:]]+:[[:space:]]+([[:xdigit:]]{2}[[:space:]]+)+v[a-z0-9]+[[:space:]]' >/dev/null; then
        echo "SKIP: $arch static glibc (host libc contains AVX instructions; IRON target has no AVX/XSAVE state support)"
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
        'pipes: leído="hola-tubo" eagain=sí eof=sí epipe=sí' \
        "fork: hijo=\"$machine\" exit=0 isolated=sí plain=19" \
        "[exit code 7]"
}

# The host glibc may use AVX2 (x86-64-v3 distributions); QEMU's default CPU lacks it.
QEMU_CPU=(-cpu max)
glibc_test x86_64 "$ROOT/platforms/x86_64/target/x86_64-unknown-none/release/iron" qemu-system-x86_64 x86_64
QEMU_CPU=(-cpu n270)
glibc_test x86_32 "$ROOT/platforms/x86_32/target/i686-unknown-linux-gnu/release/iron-x86-32" \
    qemu-system-i386 i686 -m32
