#!/usr/bin/env bash
# Launches IRON OS straight into the graphical desktop in QEMU with full
# hardware acceleration (KVM + host CPU when available), secure VirtIO entropy
# (for TLS/HTTPS/SSH), VirtIO networking, and a persistent ext4 data disk.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE="$ROOT/build/iron.img"
DATA="$ROOT/build/iron-data.img"
RAM="${IRON_RAM:-2G}"
VNC_WS_PORT="${IRON_VNC_WS_PORT:-5700}"

[[ -f "$IMAGE" ]] || "$ROOT/tools/build.sh"

if [[ ! -f "$DATA" ]]; then
    truncate -s 256M "$DATA"
    if command -v mkfs.ext4 >/dev/null 2>&1; then
        mkfs.ext4 -q -F -L IRON_DATA "$DATA"
    fi
fi

KVM_ARGS=(-machine pc,accel=tcg)
if [[ -r /dev/kvm && -w /dev/kvm ]]; then
    KVM_ARGS=(-machine pc,accel=kvm:tcg -cpu host)
fi

DISPLAY_ARGS=()
BACKENDS="$(qemu-system-x86_64 -display help 2>/dev/null || true)"
if [[ -n "${IRON_DISPLAY:-}" ]]; then
    # shellcheck disable=SC2206
    DISPLAY_ARGS=($IRON_DISPLAY)
elif grep -qx "gtk" <<<"$BACKENDS"; then
    DISPLAY_ARGS=(-display gtk,grab-on-hover=off)
elif grep -qx "sdl" <<<"$BACKENDS"; then
    DISPLAY_ARGS=(-display sdl)
else
    DISPLAY_ARGS=(-display none -vnc "127.0.0.1:0,websocket=$VNC_WS_PORT")
    echo "QEMU has no gtk/sdl display backend; listening on VNC 127.0.0.1:5900 (WebSocket ws://127.0.0.1:$VNC_WS_PORT)." >&2
    echo "Tip: install qemu-ui-gtk (or qemu-ui-sdl) for a native QEMU window." >&2
fi

exec qemu-system-x86_64 \
    "${KVM_ARGS[@]}" \
    -m "$RAM" \
    -vga std \
    -drive "file=$IMAGE,format=raw,if=ide" \
    -boot c \
    -drive "id=iron-data,file=$DATA,format=raw,if=none" \
    -device virtio-blk-pci,disable-modern=on,drive=iron-data,queue-size=256 \
    -device virtio-rng-pci,disable-modern=on \
    -netdev user,id=n0 -device virtio-net-pci,disable-modern=on,netdev=n0 \
    -fw_cfg name=opt/iron/desktop,string=1 \
    "${DISPLAY_ARGS[@]}" \
    -serial "${IRON_SERIAL:-stdio}" \
    -no-reboot
