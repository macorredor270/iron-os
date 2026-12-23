#!/usr/bin/env bash
# H9.5: the host's Node.js runs on IRON OS. The binary, its shared libraries
# and the real ld-linux are passed as GRUB modules; Node is third-party and is
# never part of an IRON OS image. V8 needs getrandom (virtio-rng) before it can
# create its isolate, and demand-paged anonymous reservations for its code
# range and pointer table.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="$ROOT/build/test-h9-node"

expect() {
    local name="$1" log="$2"
    shift 2
    sed -i 's/\x1b\[[0-9;]*m//g' "$log"
    for marker in "$@"; do
        grep -aqF -- "$marker" "$log" || {
            echo "FAIL: $name: missing '$marker'" >&2
            cat "$log" >&2
            exit 1
        }
    done
    echo "PASS: $name"
}

for tool in gcc grub-mkrescue qemu-system-x86_64 node; do
    if ! command -v "$tool" >/dev/null; then
        echo "SKIP: H9 Node.js ($tool not installed)"
        exit 0
    fi
done

node_bin="$(command -v node)"
ld_so="$(gcc -print-file-name=ld-linux-x86-64.so.2)"
[ -f "$ld_so" ] || ld_so=/lib64/ld-linux-x86-64.so.2
if [ ! -f "$ld_so" ]; then
    echo "SKIP: H9 Node.js (host glibc dynamic loader not available)"
    exit 0
fi

"$ROOT/tools/build.sh" >/dev/null
rm -rf "$OUT"
mkdir -p "$OUT/iso/boot/grub"

cp "$ROOT/platforms/x86_64/target/x86_64-unknown-none/release/iron" "$OUT/iso/boot/iron.elf"
cp "$node_bin" "$OUT/iso/boot/node"
cp "$ROOT/tests/linux/hello-node.js" "$OUT/iso/boot/hello-node.js"
cp "$ld_so" "$OUT/iso/boot/ld-linux-x86-64.so.2"
gcc -O2 -static -o "$OUT/provision-libs" "$ROOT/tests/linux/provision-libs.c"
cp "$OUT/provision-libs" "$OUT/iso/boot/provision-libs"

# Every shared library Node links against, by base name.
libs="$(ldd "$node_bin" | awk '/=>/ { print $3 } /^\// { print $1 }' | sort -u)"
for lib in $libs; do
    [ -f "$lib" ] || continue
    cp "$lib" "$OUT/iso/boot/$(basename "$lib")"
done

{
    echo 'set timeout=0'
    echo 'set default=0'
    echo 'menuentry "IRON OS H9 node" {'
    echo '    multiboot2 /boot/iron.elf'
    echo '    module2 /boot/provision-libs provision-libs'
    echo '    module2 /boot/node node'
    echo '    module2 /boot/ld-linux-x86-64.so.2 ld-linux-x86-64.so.2'
    echo '    module2 /boot/hello-node.js hello-node.js'
    for lib in $libs; do
        [ -f "$lib" ] || continue
        echo "    module2 /boot/$(basename "$lib") $(basename "$lib")"
    done
    echo '    boot'
    echo '}'
} >"$OUT/iso/boot/grub/grub.cfg"

grub-mkrescue -o "$OUT/test.iso" "$OUT/iso" >/dev/null 2>&1

log="$ROOT/build/h9-node.log"
set +e
(sleep 12; printf 'run provision-libs\r'; sleep 4; \
    printf 'run node --version\r'; sleep 12; \
    printf 'run node /bin/hello-node.js\r'; sleep 25) | timeout 90s \
    qemu-system-x86_64 -machine pc,accel=tcg -cpu max -m 1536M -cdrom "$OUT/test.iso" -boot d \
    -device virtio-rng-pci -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e

expect "x86_64 loader tree for Node (ld-linux, libc and dependencies)" "$log" \
    "PROVISION: " \
    "PROVISION-FIN"
expect "x86_64 Node.js starts (V8 isolate, libuv, event loop)" "$log" \
    "$(node --version)" \
    "[exit code 0]"
expect "x86_64 Node.js runs JavaScript (fs, os, timers, console)" "$log" \
    "NODE-JS-OK" \
    "timer"

# The exit status of the JavaScript run must be 0, not a SIGABRT/SIGKILL.
node_run="$ROOT/build/h9-node-run.log"
sed -n '/run node \/bin\/hello-node.js/,/^iron ❯/p' "$log" | tail -n +2 >"$node_run"
if ! grep -aqF -- "[exit code 0]" "$node_run"; then
    echo "FAIL: x86_64 Node.js exits cleanly: missing '[exit code 0]'" >&2
    cat "$node_run" >&2
    exit 1
fi
echo "PASS: x86_64 Node.js exits cleanly (status 0)"
