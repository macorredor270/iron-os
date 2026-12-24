#!/usr/bin/env bash
# B7 graphical browser test: boots IRON OS in QEMU on each architecture with
# a display adapter and a mouse, runs `iron-browser --window`, moves the
# QEMU mouse onto the "Editar" link of the start page and
# clicks it, then presses `b` (back) and `q` on the emulated keyboard, using
# the QEMU monitor for input and screenshots (screendump).
#
# Checks: the kernel registers /dev/fb0 and /dev/input/mice, the browser
# draws 1024x768 frames, the click changes the page, and (x86) the text
# console comes back after `q`.
#
#   ./tools/tests/test-iron-gui.sh [x86_64|x86_32|aarch64 ...] [--keep DIR]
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
trap 'rm -rf "$WORK"' EXIT
FAIL=0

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

size_of() { magick identify -format '%wx%h' "$1" 2>/dev/null || echo none; }

run_case() {
    local arch="$1"; shift
    local dir="$WORK/$arch" sock="$WORK/$arch/mon.sock"
    mkdir -p "$dir"
    (
        for _ in $(seq 90); do
            grep -aq "READY\|bootstrap online" "$dir/serial.log" 2>/dev/null && break
            sleep 1
        done
        sleep 3
        printf 'iron-browser --window\r'
        sleep 12
        monitor "$sock" "screendump $dir/start.ppm"
        # To the "Editar" link of the start page at (846, 354), which a test in
        # gui.rs also clicks: the pointer starts at (512, 384) and each move counts double.
        for _ in 1 2 3 4 5 6 7 8; do monitor "$sock" "mouse_move 20 -2"; done
        monitor "$sock" "mouse_move 7 1"
        sleep 2
        monitor "$sock" "screendump $dir/hover.ppm"
        monitor "$sock" "mouse_button 1"
        monitor "$sock" "mouse_button 0"
        sleep 5
        monitor "$sock" "screendump $dir/clicked.ppm"
        # Keys go through the emulated keyboard, not the serial port.
        monitor "$sock" "sendkey b"
        sleep 5
        monitor "$sock" "screendump $dir/back.ppm"
        monitor "$sock" "sendkey q"
        sleep 3
        monitor "$sock" "screendump $dir/after.ppm"
        monitor "$sock" "quit"
    ) | timeout 180s "$@" -display none -serial stdio -no-reboot \
        -monitor "unix:$sock,server,nowait" >"$dir/serial.log" 2>&1 || true
    local ok=1
    for marker in "as /dev/fb0" "as /dev/input/mice"; do
        grep -aqF "$marker" "$dir/serial.log" || { echo "FAIL [$arch]: missing '$marker'"; ok=0; }
    done
    for shot in start hover clicked back; do
        [[ "$(size_of "$dir/$shot.ppm")" == 1024x768 ]] || { echo "FAIL [$arch]: $shot frame is $(size_of "$dir/$shot.ppm")"; ok=0; }
    done
    # The home page's search icon is an inline SVG drawn in #8b909a: its
    # pixels, at its place, prove images are decoded and painted inside IRON OS.
    local icon
    icon="$(magick "$dir/start.ppm" -crop 24x24+173+271 +repage -fill black +opaque '#8b909a' -fill white -opaque '#8b909a' -format '%[fx:round(mean*w*h)]' info: 2>/dev/null || echo 0)"
    if (( icon < 40 )); then
        echo "FAIL [$arch]: the SVG search icon is not on the home page ($icon pixels)"
        ok=0
    fi
    local diff
    diff="$(magick compare -metric AE "$dir/hover.ppm" "$dir/clicked.ppm" null: 2>&1 | cut -d' ' -f1 || true)"
    if [[ ! "$diff" =~ ^[0-9.e+]+$ ]] || (( ${diff%%.*} < 5000 )); then
        echo "FAIL [$arch]: the click did not change the page (difference: $diff pixels)"
        ok=0
    fi
    diff="$(magick compare -metric AE "$dir/clicked.ppm" "$dir/back.ppm" null: 2>&1 | cut -d' ' -f1 || true)"
    if [[ ! "$diff" =~ ^[0-9.e+]+$ ]] || (( ${diff%%.*} < 5000 )); then
        echo "FAIL [$arch]: the keyboard 'b' (back) did not change the page (difference: $diff pixels)"
        ok=0
    fi
    if [[ "$arch" != aarch64 && "$(size_of "$dir/after.ppm")" != 720x400 ]]; then
        echo "FAIL [$arch]: text console not restored after q ($(size_of "$dir/after.ppm"))"
        ok=0
    fi
    if [[ -n "$KEEP" ]]; then
        mkdir -p "$KEEP/$arch"
        for shot in start hover clicked back after; do
            [[ -f "$dir/$shot.ppm" ]] && magick "$dir/$shot.ppm" "$KEEP/$arch/$shot.png"
        done
    fi
    if (( ok )); then
        echo "PASS [$arch]: framebuffer, SVG image, mouse, link click, keyboard back and quit"
    else
        FAIL=1
        tail -n 15 "$dir/serial.log" | sed "s/^/[$arch] /"
    fi
}

for arch in "${ARCHES[@]}"; do
    case "$arch" in
        x86_64)
            "$ROOT/tools/build.sh" >/dev/null
            cp "$ROOT/build/iron.img" "$WORK/x86_64.img"
            run_case x86_64 qemu-system-x86_64 -machine pc,accel=tcg -m 256M -vga std \
                -drive "file=$WORK/x86_64.img,format=raw,if=ide" -boot c
            ;;
        x86_32)
            "$ROOT/platforms/x86_32/build.sh" >/dev/null
            cp "$ROOT/build/x86_32/iron-x86-32.img" "$WORK/x86_32.img"
            run_case x86_32 qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m 256M -vga std \
                -drive "file=$WORK/x86_32.img,format=raw,if=ide" -boot c
            ;;
        aarch64)
            "$ROOT/platforms/aarch64/build.sh" >/dev/null
            run_case aarch64 qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 256M \
                -kernel "$ROOT/build/aarch64/iron-aarch64.elf" \
                -device ramfb -device virtio-mouse-device -device virtio-keyboard-device
            ;;
    esac
done
exit "$FAIL"
