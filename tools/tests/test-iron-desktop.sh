#!/usr/bin/env bash
# H16 preview: IRON OS boots straight into the graphical desktop
# (`-fw_cfg name=opt/iron/desktop,string=1`). The test drives the QEMU
# mouse and keyboard through the monitor:
#   1. the desktop is drawn (1024x768 screenshot);
#   2. a click on "Terminal" opens a window running /bin/sh (serial trace);
#   3. `echo hola` + Enter changes the window; `cat` + Ctrl-C stops only
#      the foreground job (the shell runs on a PTY); `exit` ends the shell;
#   4. a click on "Navegador" opens the browser window;
#   5. a click on "Salir" returns to the text console.
#
#   ./tools/tests/test-iron-desktop.sh [x86_64|x86_32|aarch64 ...] [--keep DIR]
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

# Sends monitor commands (one per argument) over the QEMU monitor socket.
monitor() {
    local sock="$1"; shift
    python3 -I - "$sock" "$@" <<'EOF'
import socket, sys, time
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
time.sleep(0.2)
s.recv(4096)
for command in sys.argv[2:]:
    s.sendall((command + "\n").encode())
    time.sleep(0.15)
time.sleep(0.3)
EOF
}

size_of() { magick identify -format '%wx%h' "$1" 2>/dev/null || echo none; }
pixels_changed() {
    magick compare -metric AE "$1" "$2" null: 2>&1 | cut -d' ' -f1 || true
}

# Pointer to (x, y): first to the top-left corner, then in small steps
# (pointer motion is 1:1).
pointer_to() {
    local sock="$1" x="$2" y="$3" cmds=()
    for _ in $(seq 12); do cmds+=("mouse_move -120 -120"); done
    for _ in $(seq $((x / 20))); do cmds+=("mouse_move 20 0"); done
    for _ in $(seq $((y / 20))); do cmds+=("mouse_move 0 20"); done
    monitor "$sock" "${cmds[@]}"
}

type_text() {
    local sock="$1" text="$2" cmds=() c
    for (( i = 0; i < ${#text}; i++ )); do
        c="${text:i:1}"
        [[ "$c" == " " ]] && c=spc
        cmds+=("sendkey $c")
    done
    cmds+=("sendkey ret")
    monitor "$sock" "${cmds[@]}"
}

# Records the first step after which the desktop was no longer running. The
# kernel logs "Desktop closed" for any exit, so before "Salir" it means death.
alive() {
    local dir="$1" step="$2"
    if [[ ! -f "$dir/died" ]] && grep -aqE "Desktop closed|panic at " "$dir/serial.log"; then
        echo "$step" >"$dir/died"
    fi
}

run_case() {
    local arch="$1"; shift
    local dir="$WORK/$arch" sock="$WORK/$arch/mon.sock"
    mkdir -p "$dir"
    (
        for _ in $(seq 120); do
            grep -aq "starting /bin/iron-desktop" "$dir/serial.log" 2>/dev/null && break
            sleep 1
        done
        sleep 8
        monitor "$sock" "screendump $dir/desktop.ppm"
        alive "$dir" "boot"
        # IRON button of the floating taskbar (y 706..758), then "Terminal" in
        # the launcher grid (cells 112 wide from x 232, y 282..390).
        pointer_to "$sock" 60 740
        monitor "$sock" "mouse_button 1" "mouse_button 0"
        sleep 2
        pointer_to "$sock" 400 336
        monitor "$sock" "mouse_button 1" "mouse_button 0"
        sleep 6
        monitor "$sock" "screendump $dir/terminal.ppm"
        alive "$dir" "opening the terminal"
        type_text "$sock" "echo hola"
        sleep 4
        monitor "$sock" "screendump $dir/echo.ppm"
        alive "$dir" "typing in the terminal"
        # Ctrl-C must stop the foreground job (cat), not the shell: the
        # shell runs on a PTY, so `exit` afterwards ends it with the 130 of cat.
        type_text "$sock" "cat"
        sleep 3
        monitor "$sock" "sendkey ctrl-c"
        sleep 3
        type_text "$sock" "exit"
        sleep 4
        alive "$dir" "Ctrl-C and exit in the shell"
        # Launcher, "Navegador".
        pointer_to "$sock" 60 740
        monitor "$sock" "mouse_button 1" "mouse_button 0"
        sleep 2
        pointer_to "$sock" 288 336
        monitor "$sock" "mouse_button 1" "mouse_button 0"
        sleep 8
        monitor "$sock" "screendump $dir/browser.ppm"
        alive "$dir" "opening the browser"
        # Launcher, "Imágenes": the picture folder, with
        # thumbnails of the sample images (PNG, JPEG, GIF, WebP and SVG).
        pointer_to "$sock" 60 740
        monitor "$sock" "mouse_button 1" "mouse_button 0"
        sleep 2
        pointer_to "$sock" 624 336
        monitor "$sock" "mouse_button 1" "mouse_button 0"
        sleep 10
        monitor "$sock" "screendump $dir/images.ppm"
        alive "$dir" "opening the images"
        # "Salir", the power button at the right end of the taskbar.
        pointer_to "$sock" 992 740
        monitor "$sock" "mouse_button 1" "mouse_button 0"
        sleep 2
        # Power menu: "Salir a la consola", then confirm.
        monitor "$sock" "sendkey tab" "sendkey tab" "sendkey tab" "sendkey tab" "sendkey ret" "sendkey ret"
        sleep 4
        monitor "$sock" "screendump $dir/after.ppm"
        monitor "$sock" "quit"
    ) | timeout 300s "$@" -display none -serial stdio -no-reboot \
        -fw_cfg name=opt/iron/desktop,string=1 \
        -monitor "unix:$sock,server,nowait" >"$dir/serial.log" 2>&1 || true
    local ok=1 marker
    if [[ -f "$dir/died" ]]; then
        echo "FAIL [$arch]: the desktop process died (first seen after: $(<"$dir/died"))"
        grep -a "panic at " "$dir/serial.log" | sed "s/^/[$arch] /" || true
        ok=0
    fi
    for marker in "starting /bin/iron-desktop" "iron-desktop: terminal 1: /bin/sh (pid" ", pty)" \
        "iron-desktop: terminal 1: la shell ha terminado (código 130)" "Desktop closed: text console"; do
        grep -aqF "$marker" "$dir/serial.log" || { echo "FAIL [$arch]: missing '$marker'"; ok=0; }
    done
    local shot
    for shot in desktop terminal echo browser images; do
        [[ "$(size_of "$dir/$shot.ppm")" == 1024x768 ]] || { echo "FAIL [$arch]: $shot frame is $(size_of "$dir/$shot.ppm")"; ok=0; }
    done
    local a b d
    for pair in "desktop terminal" "terminal echo" "echo browser" "browser images"; do
        read -r a b <<<"$pair"
        d="$(pixels_changed "$dir/$a.ppm" "$dir/$b.ppm")"
        if [[ ! "$d" =~ ^[0-9.e+]+$ ]] || (( ${d%%.*} < 200 )); then
            echo "FAIL [$arch]: nothing changed between $a and $b ($d pixels)"
            ok=0
        fi
    done
    if [[ "$arch" != aarch64 && "$(size_of "$dir/after.ppm")" != 720x400 ]]; then
        echo "FAIL [$arch]: text console not back after Salir ($(size_of "$dir/after.ppm"))"
        ok=0
    fi
    if [[ -n "$KEEP" ]]; then
        mkdir -p "$KEEP/$arch"
        for shot in desktop terminal echo browser images after; do
            [[ -f "$dir/$shot.ppm" ]] && magick "$dir/$shot.ppm" "$KEEP/$arch/$shot.png"
        done
        cp "$dir/serial.log" "$KEEP/$arch/serial.log"
    fi
    if (( ok )); then
        echo "PASS [$arch]: desktop, terminal window with /bin/sh, browser window, image folder, back to the console"
    else
        FAIL=1
        tail -n 20 "$dir/serial.log" | sed "s/^/[$arch] /"
    fi
}

for arch in "${ARCHES[@]}"; do
    case "$arch" in
        x86_64)
            "$ROOT/tools/build.sh" >/dev/null
            cp "$ROOT/build/iron.img" "$WORK/x86_64.img"
            run_case x86_64 qemu-system-x86_64 -machine pc,accel=kvm:tcg -m 256M -vga std \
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
