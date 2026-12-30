#!/usr/bin/env bash
# Intel gigabit driver on QEMU: no VirtIO card, so the e1000 (82540EM) and
# e1000e (82574L) models must get a DHCP lease and complete an HTTP transfer
# from a server on the host, large enough to wrap both 64-slot rings.
#
#   ./tools/tests/test-e1000.sh [e1000|e1000e ...]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
MODELS=("$@")
(( ${#MODELS[@]} )) || MODELS=(e1000 e1000e)
for tool in qemu-system-x86_64 python3; do
    command -v "$tool" >/dev/null || { echo "Missing tool: $tool" >&2; exit 1; }
done

. "$ROOT/tools/tests/disk-lib.sh"
iron_each_arch x86_64 x86_32 aarch64

WORK="$(mktemp -d)"
SERVER=
trap '[ -n "$SERVER" ] && kill "$SERVER" 2>/dev/null; rm -rf "$WORK"' EXIT
mkdir "$WORK/www"
{
    echo "<html><body>"
    for i in $(seq 2000); do echo "<p>linea $i de relleno para la transferencia</p>"; done
    echo "<p>fin-de-transferencia</p></body></html>"
} >"$WORK/www/index.html"
python3 -I -u -m http.server 0 --bind 127.0.0.1 --directory "$WORK/www" >"$WORK/http.log" 2>&1 &
SERVER=$!
for _ in $(seq 50); do
    PORT="$(sed -n 's/.* port \([0-9]*\) .*/\1/p' "$WORK/http.log")"
    [ -n "$PORT" ] && break
    sleep 0.1
done
[ -n "$PORT" ] || { echo "FAIL: HTTP server did not start" >&2; exit 1; }

"$ROOT/tools/build.sh" >/dev/null
FAIL=0
for model in "${MODELS[@]}"; do
    log="$WORK/$model.log"
    (
        for _ in $(seq 120); do
            grep -aq "Network: IPv4" "$log" 2>/dev/null && break
            sleep 1
        done
        sleep 1
        printf 'iron-browser --text http://10.0.2.2:%s/\r' "$PORT"
        for _ in $(seq 120); do
            grep -aq "fin-de-transferencia" "$log" 2>/dev/null && break
            sleep 1
        done
        kill "$(cat "$WORK/$model.pid" 2>/dev/null)" 2>/dev/null || true
    ) | timeout 300s "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
        -drive "file=$ROOT/build/iron.img,format=raw,if=ide,snapshot=on" -boot c \
        -netdev user,id=n0 -device "$model,netdev=n0" \
        -device virtio-rng-pci,disable-modern=on \
        -display none -monitor none -serial stdio -no-reboot \
        -pidfile "$WORK/$model.pid" >"$log" 2>&1 || true
    ok=1
    for marker in "Intel gigabit Ethernet" "Network: IPv4 10.0.2." "fin-de-transferencia"; do
        grep -aqF "$marker" "$log" || { echo "FAIL [$model]: missing '$marker'"; ok=0; }
    done
    if grep -aqi "panic" "$log"; then
        echo "FAIL [$model]: kernel panic"
        ok=0
    fi
    if (( ok )); then
        echo "PASS [$model]: lease and HTTP transfer"
    else
        FAIL=1
        tail -n 25 "$log" | sed "s/^/[$model] /"
    fi
done
exit "$FAIL"
