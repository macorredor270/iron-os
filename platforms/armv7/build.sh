#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release
mkdir -p ../../build/armv7
llvm-objcopy -O binary target/armv7a-none-eabi/release/iron64-armv7 ../../build/armv7/iron64-armv7.bin
cp target/armv7a-none-eabi/release/iron64-armv7 ../../build/armv7/iron64-armv7.elf
file ../../build/armv7/iron64-armv7.bin ../../build/armv7/iron64-armv7.elf
ls -lh ../../build/armv7/iron64-armv7.*
