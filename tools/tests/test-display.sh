#!/usr/bin/env bash
# Screen sizes: boots the graphical desktop with
# `-fw_cfg name=opt/iron/resolution,string=…` and checks that the screenshot
# has that size and that the desktop fills it (its taskbar reaches the bottom).
#
#   ./tools/tests/test-display.sh [x86_64|x86_32|aarch64 ...] [--keep DIR]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
ARCHES=()
KEEP=""
while (( $# )); do
    case "$1" in
        --keep) KEEP="$2"; shift 2 ;;
        x86_64|x86_32|aarch64) ARCHES+=("$1"); shift ;;
        *) echo "usage: $0 [x86_64|x86_32|aarch64 ...] [--keep DIR]" >&2; exit 2 ;;
    esac
done
(( ${#ARCHES[@]} )) || ARCHES=(x86_64 x86_32 aarch64)
command -v magick >/dev/null || { echo "needs ImageMagick (magick) to read screenshots" >&2; exit 2; }

WORK="$(mktemp -d)"
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$WORK"' EXIT
FAIL=0

# Sends one monitor command over the QEMU monitor socket.
monitor() {
    python3 -I - "$1" "$2" <<'EOF'
import socket, sys, time
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
time.sleep(0.2)
s.recv(4096)
s.sendall((sys.argv[2] + "\n").encode())
time.sleep(0.5)
EOF
}

# run_case ARCH "OPTION" EXPECTED QEMU...  ("" = no option)
run_case() {
    local arch="$1" option="$2" want="$3"; shift 3
    local name="$arch-${option:-default}" extra=() shown=none colours=0
    local log="$WORK/$name.log" shot="$WORK/$name.ppm" sock="$WORK/mon.sock"
    [[ -z "$option" ]] || extra=(-fw_cfg "name=opt/iron/resolution,string=$option")
    rm -f "$sock"
    "$@" -display none -no-reboot -serial "file:$log" -monitor "unix:$sock,server,nowait" \
        -fw_cfg name=opt/iron/desktop,string=1 "${extra[@]}" &
    local pid=$!
    for _ in $(seq 120); do
        grep -aq "starting /bin/iron-desktop" "$log" 2>/dev/null && break
        sleep 1
    done
    sleep 10
    monitor "$sock" "screendump $shot" || true
    monitor "$sock" quit || true
    wait "$pid" || true
    if [[ -f "$shot" ]]; then
        shown="$(magick identify -format '%wx%h' "$shot")"
        # The bottom strip holds the taskbar over the background.
        colours="$(magick "$shot" -gravity south -crop 100%x70+0+0 -format '%k' info:)"
        [[ -z "$KEEP" ]] || { mkdir -p "$KEEP"; magick "$shot" "$KEEP/$name.png"; }
    fi
    if [[ "$shown" == "$want" ]] && (( colours > 2 )) && ! grep -aq "panic at " "$log"; then
        echo "PASS [$name]: $shown"
    else
        FAIL=1
        echo "FAIL [$name]: screen $shown (wanted $want), $colours colours at the bottom"
        tail -n 15 "$log" | sed "s/^/[$name] /"
    fi
}

for arch in "${ARCHES[@]}"; do
    case "$arch" in
        x86_64)
            "$ROOT/tools/build.sh" >/dev/null
            cp "$ROOT/build/iron.img" "$WORK/x86_64.img"
            qemu=(qemu-system-x86_64 -machine pc,accel=kvm:tcg -m 256M -vga std
                -drive "file=$WORK/x86_64.img,format=raw,if=ide" -boot c)
            ;;
        x86_32)
            "$ROOT/platforms/x86_32/build.sh" >/dev/null
            cp "$ROOT/build/x86_32/iron-x86-32.img" "$WORK/x86_32.img"
            qemu=(qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m 256M -vga std
                -drive "file=$WORK/x86_32.img,format=raw,if=ide" -boot c)
            ;;
        aarch64)
            "$ROOT/platforms/aarch64/build.sh" >/dev/null
            qemu=(qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 256M
                -kernel "$ROOT/build/aarch64/iron-aarch64.elf"
                -device ramfb -device virtio-mouse-device -device virtio-keyboard-device)
            ;;
    esac
    for mode in 1280x720 1280x800 1920x1080 1920x1200; do
        run_case "$arch" "$mode" "$mode" "${qemu[@]}"
    done
    run_case "$arch" "" 1024x768 "${qemu[@]}"
    run_case "$arch" 99999x1 1024x768 "${qemu[@]}"
    # ramfb has no EDID; QEMU's std VGA prefers 1280x800.
    if [[ "$arch" == aarch64 ]]; then
        run_case "$arch" auto 1024x768 "${qemu[@]}"
    else
        run_case "$arch" auto 1280x800 "${qemu[@]}"
    fi
done
exit "$FAIL"
