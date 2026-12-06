#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
"$ROOT/build.sh"
exec qemu-system-arm -machine virt -cpu cortex-a15 -m 512M -nographic -monitor none -serial stdio -kernel "$ROOT/../../build/armv7/iron64-armv7.elf"
