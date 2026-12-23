#!/usr/bin/env bash
# H10 network test (needs Internet on the host): boots IRON OS in QEMU with a
# VirtIO network card and a VirtIO entropy device on each architecture, waits
# for DHCP and loads a real HTTPS page with /bin/iron-browser --text.
#
#   ./tools/tests/test-iron-net.sh [x86_64|x86_32|aarch64 ...] [--url URL]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
URL="https://es.wikipedia.org/wiki/Hierro"
EXPECT="TLS 1.3"
ARCHES=()
while (( $# )); do
    case "$1" in
        --url) URL="$2"; shift 2 ;;
        x86_64|x86_32|aarch64) ARCHES+=("$1"); shift ;;
        *) echo "usage: $0 [x86_64|x86_32|aarch64 ...] [--url URL]" >&2; exit 2 ;;
    esac
done
(( ${#ARCHES[@]} )) || ARCHES=(x86_64 x86_32 aarch64)

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAIL=0

run_case() {
    local arch="$1"; shift
    local log="$WORK/$arch.log"
    # Commands are typed on the serial console once the shell is up.
    (
        for _ in $(seq 120); do
            grep -aq "Network: IPv4" "$log" 2>/dev/null && break
            sleep 1
        done
        sleep 1
        printf 'iron-browser --text %s\r' "$URL"
        for _ in $(seq 240); do
            grep -aq "Política de privacidad\|^\[FAIL\]\|error\|no se puede" "$log" 2>/dev/null && break
            sleep 1
        done
        sleep 1
        kill "$(cat "$WORK/$arch.pid" 2>/dev/null)" 2>/dev/null || true
    ) | timeout 300s "$@" -display none -monitor none -serial stdio -no-reboot \
        -pidfile "$WORK/$arch.pid" >"$log" 2>&1 || true
    local ok=1
    for marker in "Wall clock from the" "VirtIO entropy device: kernel CSPRNG seeded" "VirtIO network device: MAC" "Network: IPv4" "$EXPECT"; do
        if ! grep -aqF "$marker" "$log"; then
            echo "FAIL [$arch]: missing '$marker'"
            ok=0
        fi
    done
    if grep -aq "sin comprobar" "$log"; then
        echo "FAIL [$arch]: certificate dates were not checked (no wall clock)"
        ok=0
    fi
    if (( ok )); then
        echo "PASS [$arch]: $(grep -a -m1 'TLS 1.3' "$log" | tr -d '\r')"
    else
        FAIL=1
        tail -n 25 "$log" | sed "s/^/[$arch] /"
    fi
}

for arch in "${ARCHES[@]}"; do
    case "$arch" in
        x86_64)
            "$ROOT/tools/build.sh" >/dev/null
            cp "$ROOT/build/iron.img" "$WORK/x86_64.img"
            run_case x86_64 qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
                -drive "file=$WORK/x86_64.img,format=raw,if=ide" -boot c \
                -netdev user,id=n0 -device virtio-net-pci,disable-modern=on,netdev=n0 \
                -device virtio-rng-pci,disable-modern=on
            ;;
        x86_32)
            "$ROOT/platforms/x86_32/build.sh" >/dev/null
            cp "$ROOT/build/x86_32/iron-x86-32.img" "$WORK/x86_32.img"
            run_case x86_32 qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m 256M \
                -drive "file=$WORK/x86_32.img,format=raw,if=ide" -boot c \
                -netdev user,id=n0 -device virtio-net-pci,disable-modern=on,netdev=n0 \
                -device virtio-rng-pci,disable-modern=on
            ;;
        aarch64)
            "$ROOT/platforms/aarch64/build.sh" >/dev/null
            run_case aarch64 qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 256M \
                -kernel "$ROOT/build/aarch64/iron-aarch64.elf" \
                -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
                -device virtio-rng-device
            ;;
    esac
done
exit "$FAIL"
