#!/usr/bin/env bash
# Builds the UEFI application into build/uefi/EFI/BOOT/.
#   ./build.sh [x86_64|aarch64]
# Nothing is installed here.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
ARCH="${1:-x86_64}"
case "$ARCH" in
    x86_64) NAME=BOOTX64.EFI ;;
    aarch64) NAME=BOOTAA64.EFI ;;
    *) echo "usage: $0 [x86_64|aarch64]" >&2; exit 2 ;;
esac
TARGET="$ARCH-unknown-uefi"
if ! rustup target list --installed | grep -qx "$TARGET"; then
    echo "Rust target $TARGET is not installed (rustup target add $TARGET)" >&2
    exit 3
fi
cd "$HERE"
cargo build --release --target "$TARGET"
OUT="$HERE/../../build/uefi/EFI/BOOT"
mkdir -p "$OUT"
install -m 0644 "target/$TARGET/release/iron-uefi.efi" "$OUT/$NAME"
echo "$OUT/$NAME"
