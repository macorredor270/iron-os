#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release
mkdir -p ../../build/aarch64
llvm-objcopy -O binary target/aarch64-unknown-none/release/iron64-aarch64 ../../build/aarch64/iron64-aarch64.bin
cp target/aarch64-unknown-none/release/iron64-aarch64 ../../build/aarch64/iron64-aarch64.elf
file ../../build/aarch64/iron64-aarch64.bin ../../build/aarch64/iron64-aarch64.elf
ls -lh ../../build/aarch64/iron64-aarch64.*
