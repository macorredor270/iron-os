#!/usr/bin/env bash
# A page that never stops running must not stop the desktop. Boots IRON OS,
# opens a terminal and a browser, loads `for(;;);` and then, with the page
# still running: moves the pointer, types in the terminal, drags its window
# and closes the browser. Latency and frame intervals are the ones the desktop
# measures inside the system (serial log).
#
#   qemu-freeze.sh [x86_64|x86_32|aarch64 ...] [--keep DIR]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../../.." && pwd)"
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
command -v magick >/dev/null || { echo "needs ImageMagick (magick)" >&2; exit 2; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAIL=0

# Drives the machine through its monitor; the steps are in the program below.
drive() {
    python3 -I - "$1" "$2" <<'EOF'
import os, socket, sys, time

sock, out = sys.argv[1], sys.argv[2]
log = os.path.join(out, "serial.log")


def text():
    try:
        return open(log, "rb").read()
    except FileNotFoundError:
        return b""


for _ in range(120):
    if b"starting /bin/iron-desktop" in text():
        break
    time.sleep(1)
time.sleep(8)
monitor = socket.socket(socket.AF_UNIX)
monitor.connect(sock)
monitor.settimeout(0.01)


def send(command, pause=0.05):
    monitor.sendall((command + "\n").encode())
    time.sleep(pause)
    try:
        while monitor.recv(65536):
            pass
    except (TimeoutError, BlockingIOError):
        pass


def move(dx, dy, pause=0.05):
    send(f"mouse_move {dx} {dy}", pause)


def pointer_to(x, y):
    for _ in range(12):
        move(-120, -120)
    for _ in range(x // 20):
        move(20, 0)
    for _ in range(y // 20):
        move(0, 20)
    move(x % 20, y % 20, 0.3)


def click(x, y):
    pointer_to(x, y)
    send("mouse_button 1", 0.15)
    send("mouse_button 0", 0.5)


NAMES = {" ": "spc", ":": "shift-semicolon", ";": "semicolon", "/": "slash",
         ".": "dot", ",": "comma", "<": "shift-comma", ">": "shift-dot",
         "(": "shift-9", ")": "shift-0", "\n": "ret"}


def type_text(string):
    for c in string:
        send("sendkey " + NAMES.get(c, c), 0.15)


def shot(name):
    send(f"screendump {out}/{name}.ppm", 1.0)


# Launcher: "Terminal", then "Navegador".
click(60, 740)
time.sleep(1)
click(400, 336)
time.sleep(5)
click(60, 740)
time.sleep(1)
click(288, 336)
time.sleep(6)
send("sendkey ctrl-l", 0.5)
type_text("data:text/html,<script>for(;;);</script>\n")
# The page now runs for as long as its window is open.
time.sleep(5)
pointer_to(200, 300)
shot("before-move")
# Continuous motion over the desktop: 400 frames for the meter.
for i in range(400):
    move(4 if i // 50 % 2 == 0 else -4, 0, 0.016)
pointer_to(600, 500)
shot("after-move")
# The other window still works: type in the terminal, then drag it.
click(200, 300)
shot("before-echo")
type_text("echo hola\n")
time.sleep(2)
shot("after-echo")
pointer_to(200, 30)
send("mouse_button 1", 0.3)
for _ in range(20):
    move(10, 8)
shot("dragging")
send("mouse_button 0", 1.0)
# The hung window closes from its title bar.
shot("before-close")
click(984, 30)
time.sleep(3)
shot("after-close")
send("quit")
EOF
}

changed() {
    magick compare -metric AE "$1" "$2" null: 2>&1 | cut -d' ' -f1 || true
}

# Whether two screenshots differ in at least $3 pixels.
differ() {
    local d
    d="$(changed "$1" "$2")"
    [[ "$d" =~ ^[0-9.e+]+$ ]] && awk -v d="$d" -v min="$3" 'BEGIN { exit !(d >= min) }'
}

run_case() {
    local arch="$1"; shift
    local dir="$WORK/$arch" sock="$WORK/$arch/mon.sock" ok=1 pair a b min
    drive "$sock" "$dir" &
    local driver=$!
    timeout 400s "$@" -display none -serial stdio -no-reboot \
        -fw_cfg name=opt/iron/desktop,string=1 \
        -monitor "unix:$sock,server,nowait" >"$dir/serial.log" 2>&1 || true
    wait "$driver" || { echo "FAIL [$arch]: the driver stopped early"; ok=0; }
    # The pointer alone is a few hundred pixels.
    for pair in "before-move after-move 50" "before-echo after-echo 200" \
        "after-echo dragging 5000" "before-close after-close 20000"; do
        read -r a b min <<<"$pair"
        differ "$dir/$a.ppm" "$dir/$b.ppm" "$min" ||
            { echo "FAIL [$arch]: $a and $b look the same"; ok=0; }
    done
    grep -a "iron-desktop: puntero\|bucle estuvo\|panic at " "$dir/serial.log" | sed "s/^/[$arch] /" || true
    grep -aq "iron-desktop: puntero" "$dir/serial.log" ||
        { echo "FAIL [$arch]: no latency report"; ok=0; }
    if [[ -n "$KEEP" ]]; then
        mkdir -p "$KEEP/$arch"
        for a in "$dir"/*.ppm; do
            magick "$a" "$KEEP/$arch/$(basename "$a" .ppm).png"
        done
        cp "$dir/serial.log" "$KEEP/$arch/serial.log"
    fi
    if (( ok )); then
        echo "PASS [$arch]: the desktop stays usable with a page in an endless loop"
    else
        FAIL=1
    fi
}

for arch in "${ARCHES[@]}"; do
    mkdir -p "$WORK/$arch"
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
