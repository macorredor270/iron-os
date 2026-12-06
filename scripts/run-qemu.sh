#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE="$ROOT/build/iron64.img"
[[ -f "$IMAGE" ]] || "$ROOT/scripts/build.sh"

exec qemu-system-x86_64 \
    -machine pc,accel=tcg \
    -m 512M \
    -drive "file=$IMAGE,format=raw,if=ide" \
    -boot c \
    -display none \
    -monitor none \
    -serial stdio \
    -no-reboot
