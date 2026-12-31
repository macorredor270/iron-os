#!/usr/bin/env bash
# USB HID boot keyboard and mouse on qemu-xhci: typing reaches the shell, and
# the keyboard survives an unplug and replug.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
command -v qemu-system-x86_64 >/dev/null || { echo "Missing tool: qemu-system-x86_64" >&2; exit 1; }
. tools/tests/disk-lib.sh
iron_each_arch x86_64 x86_32 aarch64
./tools/build.sh >/dev/null
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
LOG="$WORK/serial.log"

keys() { # keys <qemu key name>...
    local key
    for key in "$@"; do
        echo "sendkey $key"
        sleep 0.2
    done
}

set +e
(
    # A busy host boots it slowly: what is typed before the shell is lost.
    for _ in $(seq 60); do
        grep -aq "to list the commands" "$LOG" 2>/dev/null && break
        sleep 0.5
    done
    sleep 2
    keys e c h o spc u s b o k ret
    sleep 2
    echo "mouse_move 20 10"
    echo "mouse_button 1"
    echo "mouse_button 0"
    echo "device_del kbd"
    sleep 2
    echo "device_add usb-kbd,id=kbd2,bus=xhci.0"
    sleep 3
    keys e c h o spc a g a i n ret
    sleep 3
    echo quit
) | timeout 90s "${QEMU[@]}" -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c \
    -device qemu-xhci,id=xhci -device usb-kbd,id=kbd,bus=xhci.0 \
    -device usb-mouse,bus=xhci.0 \
    -display none -serial "file:$LOG" -monitor stdio -no-reboot >/dev/null
set -e

fail() { echo "FAIL: $1" >&2; tail -40 "$LOG" >&2; exit 1; }
grep -q "xHCI controller ready" "$LOG" || fail "no controller"
grep -q "USB HID mouse" "$LOG" || fail "mouse not enumerated"
[ "$(grep -c "USB HID keyboard" "$LOG")" -eq 2 ] || fail "keyboard not enumerated twice"
tr -d '\r' <"$LOG" | grep -qx "usbok" || fail "typed command did not run"
tr -d '\r' <"$LOG" | grep -qx "again" || fail "replugged keyboard does not type"
! grep -qi "panic" "$LOG" || fail "kernel panic"
echo "PASS ($IRON_ARCH): USB keyboard and mouse"
