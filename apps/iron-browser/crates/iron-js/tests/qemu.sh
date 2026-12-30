#!/usr/bin/env bash
# Runs tests/arch.js as a page script inside IRON OS in QEMU.
#
# Usage: qemu.sh [x86_64|x86_32|aarch64 ...]   (default: all three)
# Exits 0 only if the page printed ARCH-OK on every one of them.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../../../.." && pwd)"
OUT="$ROOT/build/iron-js"
mkdir -p "$OUT"
ARCHES=("$@")
(( ${#ARCHES[@]} )) || ARCHES=(x86_64 x86_32 aarch64)
# The typed text is echoed back: only the running page may spell these.
if grep -qE 'ARCH-(OK|FAIL)' "$HERE/arch.js"; then
    echo "FAIL: arch.js spells out its own result" >&2
    exit 1
fi

{
    echo '<p id=o></p><script>try {'
    cat "$HERE/arch.js"
    echo 'document.getElementById("o").textContent = r;'
    echo '} catch (x) { document.getElementById("o").textContent = "ARCH-" + "FAIL " + x; }</script>'
    # A script the engine stops (syntax, limits) throws nothing it can catch.
    echo '<script>var p = document.getElementById("o");'
    echo 'if (!p.textContent) p.textContent = "ARCH-" + "FAIL stopped";</script>'
} >"$OUT/a.html"

qemu_pid=
stop() {
    [[ -z $qemu_pid ]] || kill "$qemu_pid" 2>/dev/null || true
    qemu_pid=
    rm -f "$OUT/keys"
}
trap stop EXIT

# wait_for PATTERN SECONDS: until the log holds it, or give up.
wait_for() {
    local end=$((SECONDS + $2))
    until grep -aqE "$1" "$log"; do
        (( SECONDS < end )) && kill -0 "$qemu_pid" 2>/dev/null || return 1
        sleep 1
    done
}

send() {
    printf '%s\r' "$1" >&3
    sleep "${2:-0.3}"
}

for arch in "${ARCHES[@]}"; do
    case "$arch" in
        x86_64)
            "$ROOT/tools/build.sh" >/dev/null
            qemu=(qemu-system-x86_64 -machine pc,accel=tcg
                -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c)
            ;;
        x86_32)
            "$ROOT/platforms/x86_32/build.sh" >/dev/null
            qemu=(qemu-system-i386 -machine pc,accel=tcg -cpu n270
                -drive "file=$ROOT/build/x86_32/iron-x86-32.img,format=raw,if=ide" -boot c)
            ;;
        aarch64)
            "$ROOT/platforms/aarch64/build.sh" >/dev/null
            qemu=(qemu-system-aarch64 -machine virt -cpu cortex-a72
                -kernel "$ROOT/build/aarch64/iron-aarch64.elf")
            ;;
        *) echo "unknown architecture: $arch" >&2; exit 2 ;;
    esac
    log="$OUT/qemu-$arch.log"
    : >"$log"
    rm -f "$OUT/keys"
    mkfifo "$OUT/keys"
    timeout 600s "${qemu[@]}" -m 256M \
        -display none -monitor none -serial stdio -no-reboot <"$OUT/keys" >"$log" 2>&1 &
    qemu_pid=$!
    exec 3>"$OUT/keys"

    if wait_for '❯' 90; then
        sleep 2
        send sh 4
        # `cat` reads the terminal without the line editor, which redraws the
        # whole line at every key.
        send 'cat > /tmp/a.html' 2
        while IFS= read -r line; do
            send "$line"
        done <"$OUT/a.html"
        sleep 1
        printf '\004' >&3
        sleep 2
        # Interactive on purpose: `--text` returns before the page runs its scripts.
        send 'iron-browser /tmp/a.html' 1
        wait_for 'ARCH-(OK|FAIL)|exit code' 180 || true
        sleep 2
    fi
    exec 3>&-
    stop

    if grep -aq 'ARCH-OK' "$log"; then
        echo "PASS: $arch: arch.js inside IRON OS"
    else
        echo "FAIL: $arch: the page did not print ARCH-OK (log: $log)" >&2
        grep -aoE 'ARCH-FAIL.{0,200}' "$log" >&2 || true
        exit 1
    fi
done
