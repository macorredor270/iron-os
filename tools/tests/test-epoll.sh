#!/usr/bin/env bash
# Focused H9 epoll syscall/runtime smoke test on IRON OS x86-64 and i386.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

for tool in cargo qemu-system-x86_64 qemu-system-i386; do
    command -v "$tool" >/dev/null || { echo "Missing tool: $tool" >&2; exit 1; }
done

"$ROOT/tools/build.sh" >/dev/null
"$ROOT/platforms/x86_32/build.sh" >/dev/null

run_case() {
    local arch="$1" log="$ROOT/build/epoll-$1.log"
    shift
    set +e
    (sleep 8; printf 'run iron-check\r'; sleep 4; printf 'abc'; sleep 1; printf 'u'; sleep 0.15; printf 'v'; sleep 0.15; printf 'w'; sleep 0.75; printf 'R'; sleep 1; printf '\003'; sleep 6) | timeout 35s "$@" \
        -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
    local status=$?
    set -e
    sed -i 's/\x1b\[[0-9;]*m//g' "$log"
    for marker in "[check] epoll" "EPOLL-EDGE-ONESHOT-OK" "iron-check h7 ok"; do
        grep -aqF -- "$marker" "$log" || {
            echo "FAIL: $arch missing '$marker' (qemu=$status)" >&2
            cat "$log" >&2
            exit 1
        }
    done
    echo "PASS: $arch epoll_create1/ctl/pwait + EPOLLET + EPOLLONESHOT in QEMU"
}

run_case x86_64 qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c
run_case i386 qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m 256M \
    -drive "file=$ROOT/build/x86_32/iron-x86-32.img,format=raw,if=ide" -boot c
