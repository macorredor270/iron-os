#!/usr/bin/env bash
# H2: memory management with different RAM sizes (including RAM above 4 GiB).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

check() {
    local name="$1" log="$2"
    shift 2
    for marker in "$@"; do
        grep -aqF -- "$marker" "$log" || {
            echo "FAIL: $name: missing '$marker'" >&2
            cat "$log" >&2
            exit 1
        }
    done
    if grep -aqE '\[FAIL\]|\[PANIC\]' "$log"; then
        echo "FAIL: $name reported a failure" >&2
        cat "$log" >&2
        exit 1
    fi
    echo "PASS: $name"
}

run() {
    local log="$1"
    shift
    set +e
    timeout 20s "$@" -display none -monitor none -serial stdio -no-reboot </dev/null >"$log" 2>&1
    local status=$?
    set -e
    # Boot messages are coloured with ANSI codes: compare plain text.
    sed -i 's/\x1b\[[0-9;]*m//g' "$log"
    [[ "$status" -eq 0 || "$status" -eq 124 ]] || { cat "$log" >&2; exit "$status"; }
}

for ram in 64M 512M 6G; do
    log="$ROOT/build/memory-x86_64-$ram.log"
    run "$log" qemu-system-x86_64 -machine pc,accel=tcg -m "$ram" \
        -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c
    check "x86_64 memory with $ram RAM (native loader, E820)" "$log" \
        "Memory map: BIOS E820" "[OK] Frame allocator" "[OK] HHDM" \
        "[OK] Memory self-test passed" "iron ❯ "
done

"$ROOT/platforms/x86_32/build.sh" >/dev/null
for ram in 64M 512M 6G; do
    log="$ROOT/build/memory-x86_32-$ram.log"
    run "$log" qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m "$ram" \
        -drive "file=$ROOT/build/x86_32/iron-x86-32.img,format=raw,if=ide" -boot c
    check "x86_32 memory with $ram RAM (native loader, E820, Atom N270)" "$log" \
        "Memory map: BIOS E820" "[OK] Frame allocator" "[OK] Paging" \
        "[OK] Memory self-test passed" "iron ❯ "
done

if command -v qemu-system-aarch64 >/dev/null; then
    "$ROOT/platforms/aarch64/build.sh" >/dev/null
    for ram in 128M 512M 6G; do
        log="$ROOT/build/memory-aarch64-$ram.log"
        run "$log" qemu-system-aarch64 -machine virt -cpu cortex-a72 -smp 2 -m "$ram" \
            -kernel "$ROOT/build/aarch64/iron-aarch64.elf"
        check "aarch64 memory with $ram RAM (Device Tree)" "$log" \
            "[OK] Device Tree" "[OK] Frame allocator" "[OK] HHDM" \
            "[OK] Memory self-test passed" "iron ❯ "
    done
else
    echo "SKIP: aarch64 memory tests (qemu-system-aarch64 not installed)"
fi
