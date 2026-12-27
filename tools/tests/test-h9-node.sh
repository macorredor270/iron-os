#!/usr/bin/env bash
# H9.5: the host's Node.js runs on IRON OS. The binary, its shared libraries
# and the real ld-linux are passed as GRUB modules; Node is third-party and is
# never part of an IRON OS image. V8 needs getrandom (virtio-rng) before it can
# create its isolate, and demand-paged anonymous reservations for its code
# range and pointer table. After the minimal program, node-real.js checks what
# real programs use (servers, processes, threads, files, crypto) and npm.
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
cp "$ROOT/tests/linux/node-real.js" "$OUT/iso/boot/node-real.js"
# The host's npm, with the packages a distribution may keep next to it.
modules=
if command -v npm >/dev/null; then
    npm_modules="$(realpath "$(dirname "$(realpath "$(command -v npm)")")/../..")"
    for name in npm semver nopt node-gyp; do
        [ ! -d "$npm_modules/$name" ] || modules="$modules node_modules/$name"
    done
    # shellcheck disable=SC2086 # a list of names without spaces
    tar cf "$OUT/iso/boot/npm.tar" -C "$(dirname "$npm_modules")" $modules
fi
gcc -O2 -static -o "$OUT/provision-libs" "$ROOT/tests/linux/provision-libs.c"
cp "$OUT/provision-libs" "$OUT/iso/boot/provision-libs"

# Every shared library Node links against, by base name.
libs="$(ldd "$node_bin" | awk '/=>/ { print $3 } /^\// { print $1 }' | sort -u)"
# Native npm addons also link the glibc stubs that Node itself no longer needs.
for name in libdl.so.2 libpthread.so.0 librt.so.1; do
    libs="$libs $(gcc -print-file-name="$name")"
done
libs="$(printf '%s\n' $libs | awk -F/ '!seen[$NF]++')"
for lib in $libs; do
    [ -f "$lib" ] || continue
    cp "$lib" "$OUT/iso/boot/$(basename "$lib")"
done

web= memory=1536M limit=600s net=()
if [[ -n "${IRON_TEST_PUBLIC:-}" ]]; then
    web="${IRON_H9_STEPS:-install typescript vite express astro react next}"
    memory=4G limit=3000s
    net=(-netdev user,id=n0 -device virtio-net-pci,disable-modern=on,netdev=n0)
    cp "$ROOT/tools/tests/h9-web.js" "$OUT/iso/boot/h9-web.js"
fi

{
    echo 'set timeout=0'
    echo 'set default=0'
    echo 'menuentry "IRON OS H9 node" {'
    echo '    multiboot2 /boot/iron.elf'
    echo '    module2 /boot/provision-libs provision-libs'
    echo '    module2 /boot/node node'
    echo '    module2 /boot/ld-linux-x86-64.so.2 ld-linux-x86-64.so.2'
    echo '    module2 /boot/hello-node.js hello-node.js'
    echo '    module2 /boot/node-real.js node-real.js'
    [ -z "$web" ] || echo '    module2 /boot/h9-web.js h9-web.js'
    [ -z "$modules" ] || echo '    module2 /boot/npm.tar npm.tar'
    for lib in $libs; do
        [ -f "$lib" ] || continue
        echo "    module2 /boot/$(basename "$lib") $(basename "$lib")"
    done
    echo '    boot'
    echo '}'
} >"$OUT/iso/boot/grub/grub.cfg"

grub-mkrescue -o "$OUT/test.iso" "$OUT/iso" >/dev/null 2>&1

log="$ROOT/build/h9-node.log"
accel=tcg
[ ! -w /dev/kvm ] || accel=kvm
mkfifo "$OUT/keys"
: >"$log"
timeout "$limit" qemu-system-x86_64 -machine pc,accel=$accel -cpu max -m "$memory" "${net[@]}" \
    -cdrom "$OUT/test.iso" -boot d -device virtio-rng-pci -display none \
    -monitor none -serial stdio -no-reboot <"$OUT/keys" >"$log" 2>&1 &
qemu=$!
trap 'kill "$qemu" 2>/dev/null || true' EXIT
exec 3>"$OUT/keys"

# Waits until `$1` has appeared `$2` times in the serial log.
wait_for() {
    until [ "$(grep -aoF -- "$1" "$log" | wc -l)" -ge "$2" ]; do
        kill -0 "$qemu" 2>/dev/null || return 0 # `expect` reports what is missing
        sleep 0.2
    done
}
wait_for '❯' 1
commands=(provision-libs 'node --version' 'node /bin/hello-node.js' 'node /bin/node-real.js')
if [ -n "$web" ]; then
    wait_for 'Network: IPv4' 1
    commands=(provision-libs 'node --version')
    for step in $web; do commands+=("node /bin/h9-web.js $step"); done
fi
count=0
for command in "${commands[@]}"; do
    printf 'run %s\r' "$command" >&3
    count=$((count + 1))
    wait_for '[exit code ' "$count"
done
kill "$qemu" 2>/dev/null || true
wait "$qemu" 2>/dev/null || true
exec 3>&-

if [ -n "$web" ]; then
    for step in $web; do
        expect "x86_64 Node.js from the npm registry: $step" "$log" "WEB-OK $step"
    done
    exit 0
fi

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
expect "x86_64 Node.js runs real programs (servers, processes, threads, files${modules:+, npm})" "$log" \
    "OK http" \
    "OK files"
if ! total="$(grep -aoE 'REAL-NODE [0-9]+/[0-9]+' "$log")" || [ "${total#REAL-NODE }" != "${total##*/}/${total##*/}" ]; then
    echo "FAIL: x86_64 Node.js real programs: ${total:-no result}" >&2
    grep -a -A6 '^BAD ' "$log" >&2 || true
    exit 1
fi
echo "PASS: x86_64 Node.js real programs (${total#REAL-NODE })"
