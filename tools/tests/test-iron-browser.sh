#!/usr/bin/env bash
# IRON Browser B1 smoke test: the same engine on Linux and inside IRON OS.
#
# 1. Unit tests of the browser workspace and the Linux `--self-test`.
# 2. IRON OS in QEMU runs /bin/iron-browser as a user process: the built-in
#    fixture (`--self-test`), an interactive text-mode session driven by key
#    presses, and an HTML file written to /tmp by the shell.
# 3. The self-test report printed by the IRON process must be byte-identical
#    to the Linux one (same DOM, layout, display list and pixel checksum).
#
# Usage: tools/tests/test-iron-browser.sh [x86_64|x86_32 ...]   (default: x86_64 x86_32)
# AArch64 builds the same ELF; it runs only where qemu-system-aarch64 exists.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
APP="$ROOT/apps/iron-browser"
OUT="$ROOT/build/iron-browser"
mkdir -p "$OUT"
ARCHES=("$@")
(( ${#ARCHES[@]} )) || ARCHES=(x86_64 x86_32)

plain() { sed 's/\x1b\[[0-9;]*[A-Za-z]//g' | tr -d '\r'; }

# --- Linux -----------------------------------------------------------------
(cd "$APP" && cargo test --locked -q >"$OUT/unit-tests.log" 2>&1) || {
    cat "$OUT/unit-tests.log" >&2
    echo "FAIL: browser unit tests" >&2
    exit 1
}
echo "PASS: browser unit tests ($(grep -o '[0-9]* passed' "$OUT/unit-tests.log" | awk '{s += $1} END {print s}') tests)"
# Build for the host triple explicitly: cargo's default `target/release` and
# the triple path below are different directories, and a stale binary there
# would silently compare an old engine against IRON OS.
(cd "$APP" && cargo build --locked --release -q -p iron-browser-linux --target x86_64-unknown-linux-gnu)
LINUX_BIN="$APP/target/x86_64-unknown-linux-gnu/release/iron-browser"
"$LINUX_BIN" --self-test >"$OUT/self-test-linux.txt"
"$LINUX_BIN" "$APP/fixtures/basic.html" --width 640 --height 480 --png "$OUT/basic.png" >/dev/null
echo "PASS: Linux --self-test and PNG render ($OUT/basic.png)"

# --- IRON OS in QEMU ---------------------------------------------------------
HTML="<h1 id=t>Hola IRON</h1><p>desde <b>archivo</b> en /tmp</p>"
qemu_case() {
    local arch="$1" log="$OUT/qemu-$1.log"
    shift
    set +e
    # 1) --self-test; 2) interactive session: start page, `g` + address
    # opens iron://demo, q quits; 3) a file written by the shell.
    (sleep 8; printf 'run iron-browser --self-test\r'; sleep 12
     printf 'run iron-browser\r'; sleep 6
     printf 'g'; sleep 1; printf 'iron://demo\r'; sleep 5; printf 'q'; sleep 2
     printf 'sh\r'; sleep 1
     printf "echo '%s' > /tmp/b.html\r" "$HTML"; sleep 1
     printf 'iron-browser --dump-layout /tmp/b.html\r'; sleep 10
     printf 'iron-browser --text /tmp/b.html\r'; sleep 5
     printf 'exit\r'; sleep 1) | timeout 90s "$@" \
        -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
    set -e
    plain <"$log" >"$log.txt"
    # The kernel terminal echoes the command line; the report starts after it.
    awk '/^IRON Browser [0-9]/ {p = 1} p {print} /^IRON-BROWSER-SELFTEST-/ {exit}' "$log.txt" \
        >"$OUT/self-test-$arch.txt"
    local marker
    for marker in "IRON-BROWSER-SELFTEST-OK" "[exit code 0]" \
        'IRON │ iron://inicio — Inicio' 'Página de demostración' \
        'IRON │ iron://demo — IRON Browser — B1' '│Estado B1' 'IRON Browser: hasta pronto.' \
        'document: /tmp/b.html' 'text "Hola IRON"' 'text "archivo"' 'block <h1#t>' \
        'desde archivo en /tmp'; do
        grep -qF -- "$marker" "$log.txt" || {
            echo "FAIL: $arch: missing '$marker' (log: $log.txt)" >&2
            exit 1
        }
    done
    if ! diff -u "$OUT/self-test-linux.txt" "$OUT/self-test-$arch.txt" >"$OUT/diff-$arch.txt"; then
        echo "FAIL: $arch self-test output differs from Linux:" >&2
        head -40 "$OUT/diff-$arch.txt" >&2
        exit 1
    fi
    echo "PASS: $arch IRON OS user process: --self-test identical to Linux, interactive session, /tmp/b.html rendered"
}

for arch in "${ARCHES[@]}"; do
    case "$arch" in
        x86_64)
            "$ROOT/tools/build.sh" >/dev/null
            qemu_case x86_64 qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
                -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c
            ;;
        x86_32)
            "$ROOT/platforms/x86_32/build.sh" >/dev/null
            qemu_case x86_32 qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m 256M \
                -drive "file=$ROOT/build/x86_32/iron-x86-32.img,format=raw,if=ide" -boot c
            ;;
        aarch64)
            "$ROOT/platforms/aarch64/build.sh" >/dev/null
            if command -v qemu-system-aarch64 >/dev/null; then
                qemu_case aarch64 qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 256M \
                    -kernel "$ROOT/build/aarch64/iron-aarch64.elf"
            else
                echo "SKIP: aarch64 run (qemu-system-aarch64 not installed); image built"
            fi
            ;;
        *) echo "unknown architecture: $arch" >&2; exit 2 ;;
    esac
done
