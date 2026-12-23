#!/usr/bin/env bash
# H9: the host's real glibc on IRON OS — POSIX threads (clone/futex/TLS, mutex,
# condvar, join) and a dynamically linked program relocated by ld-linux.
# glibc (LGPL) is used only at test time; it is never part of an IRON OS image.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="$ROOT/build/test-h9"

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

for tool in gcc grub-mkrescue xorriso mformat qemu-system-x86_64; do
    if ! command -v "$tool" >/dev/null; then
        echo "SKIP: H9 glibc threads and dynamic loader ($tool not installed)"
        exit 0
    fi
done

ld_so="$(gcc -print-file-name=ld-linux-x86-64.so.2)"
libc="$(gcc -print-file-name=libc.so.6)"
[ -f "$ld_so" ] || ld_so=/lib64/ld-linux-x86-64.so.2
if [ ! -f "$ld_so" ] || [ ! -f "$libc" ]; then
    echo "SKIP: H9 glibc dynamic loader (host glibc not available)"
    exit 0
fi

"$ROOT/tools/build.sh" >/dev/null
mkdir -p "$OUT/iso/boot/grub"

if ! gcc -O2 -pthread -static -o "$OUT/glibc-threads-static" "$ROOT/tests/linux/glibc-threads.c" 2>"$OUT/gcc-threads.log"; then
    echo "SKIP: H9 glibc threads (static glibc for x86_64 not available)"
    exit 0
fi
# The same source linked against the shared libc: TLS, DTV and thread stacks
# are then set up by the real loader. The loader and libc are passed as
# modules, so they land in /bin and the program can name them with
# --dynamic-linker and -rpath.
gcc -O2 -pthread -o "$OUT/glibc-threads-dyn" "$ROOT/tests/linux/glibc-threads.c" \
    -Wl,--dynamic-linker=/bin/ld-linux-x86-64.so.2 -Wl,-rpath,/bin
gcc -O2 -o "$OUT/hello-dyn" "$ROOT/tests/linux/hello-dyn.c" \
    -Wl,--dynamic-linker=/bin/ld-linux-x86-64.so.2 -Wl,-rpath,/bin
# Standard layout: interpreter under /lib64 and libc found by the loader's
# default search path, with no rpath in the program.
gcc -O2 -o "$OUT/hello-dyn-lib" "$ROOT/tests/linux/hello-dyn.c" \
    -Wl,--dynamic-linker=/lib64/ld-linux-x86-64.so.2
# Lazy anonymous reservations: V8 reserves its code range and pointer table
# without committing physical pages.
gcc -O2 -static -o "$OUT/lazy-mmap" "$ROOT/tests/linux/lazy-mmap.c"

cp "$ROOT/platforms/x86_64/target/x86_64-unknown-none/release/iron" "$OUT/iso/boot/iron.elf"
cp "$OUT/glibc-threads-static" "$OUT/glibc-threads-dyn" "$OUT/hello-dyn" "$OUT/hello-dyn-lib" "$OUT/lazy-mmap" "$OUT/iso/boot/"
cp "$ld_so" "$OUT/iso/boot/ld-linux-x86-64.so.2"
cp "$libc" "$OUT/iso/boot/libc.so.6"
cat > "$OUT/iso/boot/grub/grub.cfg" <<'CFG'
set timeout=0
set default=0
menuentry "IRON OS H9 glibc test" {
    multiboot2 /boot/iron.elf
    module2 /boot/glibc-threads-static glibc-threads-static
    module2 /boot/glibc-threads-dyn glibc-threads-dyn
    module2 /boot/hello-dyn hello-dyn
    module2 /boot/hello-dyn-lib hello-dyn-lib
    module2 /boot/lazy-mmap lazy-mmap
    module2 /boot/ld-linux-x86-64.so.2 ld-linux-x86-64.so.2
    module2 /boot/libc.so.6 libc.so.6
    boot
}
CFG
grub-mkrescue -o "$OUT/test.iso" "$OUT/iso" >/dev/null 2>&1

log="$ROOT/build/h9-glibc.log"
set +e
(sleep 9; printf 'run glibc-threads-static\r'; sleep 10; printf 'run glibc-threads-dyn\r'; sleep 10; \
    printf 'run lazy-mmap\r'; sleep 6; \
    printf 'mkdir -p /lib64 /lib /lib/x86_64-linux-gnu /usr/lib\r'; sleep 1; \
    printf 'ln -s /bin/ld-linux-x86-64.so.2 /lib64/ld-linux-x86-64.so.2\r'; sleep 1; \
    printf 'ln -s /bin/libc.so.6 /lib/libc.so.6\r'; sleep 1; \
    printf 'ln -s /bin/libc.so.6 /lib/x86_64-linux-gnu/libc.so.6\r'; sleep 1; \
    printf 'ln -s /bin/libc.so.6 /usr/lib/libc.so.6\r'; sleep 1; \
    printf 'run hello-dyn\r'; sleep 4; printf 'run hello-dyn-lib\r'; sleep 5) | timeout 60s \
    qemu-system-x86_64 -machine pc,accel=tcg -cpu max -m 256M -cdrom "$OUT/test.iso" -boot d \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e

expect "x86_64 POSIX threads, static glibc (clone, futex, TLS, mutex, condvar, join)" "$log" \
    "HILOS: inicio pid=" \
    "programa=glibc-threads-static" \
    "HILOS: creados=4 contador=6 suma_join=600 join=sí tls=77 timeout=sí" \
    "HILOS-FIN" \
    "[exit code 0]"
# The dynamic build runs the same checks with TLS/DTV set up by ld-linux, so
# both summaries must appear in the log.
if [ "$(grep -acF -- 'HILOS-FIN' "$log")" -lt 2 ]; then
    echo "FAIL: x86_64 POSIX threads, dynamic glibc: only one thread run in the log" >&2
    cat "$log" >&2
    exit 1
fi
expect "x86_64 POSIX threads, dynamic glibc + ld-linux (TLS, DTV, join)" "$log" \
    "programa=glibc-threads-dyn"
expect "x86_64 dynamically linked program through ld-linux (relocation, malloc, exit code)" "$log" \
    "DINAMICO: hola desde ld-linux en IRON OS (ñ€😀)" \
    "DINAMICO: argv[0]=hello-dyn argc=1 malloc dinámico ok" \
    "[exit code 5]"
# Same program with the standard /lib64 interpreter and no rpath: libc must be
# found through the loader's default search path (/lib, /usr/lib, multiarch).
expect "x86_64 /lib64 interpreter and libc found by the default loader search" "$log" \
    "DINAMICO: argv[0]=hello-dyn-lib argc=1 malloc dinámico ok"
# 512 MiB reserved PROT_NONE, 128 MiB of demand-zero pages touched: the
# reservation must not consume physical memory up front.
expect "x86_64 demand-zero anonymous reservations (lazy mmap, mprotect, faults)" "$log" \
    "LAZY: reserva=512MiB commit=49 suma=" \
    "LAZY-FIN" \
    "[exit code 0]"
