#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
"$ROOT/scripts/build.sh"
"$ROOT/platforms/aarch64/build.sh"
"$ROOT/platforms/armv7/build.sh"
"$ROOT/platforms/x86_32/build.sh"
echo "All currently implemented architecture images built successfully."
