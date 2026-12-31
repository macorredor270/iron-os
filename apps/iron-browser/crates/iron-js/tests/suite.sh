#!/usr/bin/env bash
# The tests of this crate (tests/*.rs) as a program inside IRON OS in QEMU, for
# the JIT back ends the host cannot run. The images are not touched: the
# program goes on a data disk.
#
# Usage: suite.sh [-a aarch64|x86_64|x86_32] [-m normal|eager|off|stress] [ARGUMENTS]
#   ARGUMENTS  part of a test name, `--bench [workload]`, or `--eval FILE`
#              (a script of the host, whose answer is printed)
#   -m eager   compiles everything at once; off never compiles; stress is eager
#              with a collection at every safepoint
#   ICOUNT=1   counts instructions instead of time: 1 ms is a million of them
#   KERNEL=…   boots this kernel instead of building one (aarch64)
# Exits 0 only if everything passed.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../../../.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
arch=aarch64 mode=normal
while [[ "${1:-}" == -[am] ]]; do
    case "$1" in
        -a) arch="$2" ;;
        -m) mode="$2" ;;
    esac
    shift 2
done
OUT="$ROOT/build/iron-js-suite/$arch-$mode"
rm -rf "$OUT"
mkdir -p "$OUT/root"

link="-C linker=rust-lld -C relocation-model=static -C link-arg=-static -C link-arg=--image-base=0x400000 -C link-arg=-zmax-page-size=0x1000 -C link-arg=-znoexecstack"
case "$arch" in
    aarch64)
        target=aarch64-unknown-none
        kernel="${KERNEL:-$ROOT/build/aarch64/iron-aarch64.elf}"
        [[ -n "${KERNEL:-}" ]] || env -u CARGO_TARGET_DIR "$ROOT/platforms/aarch64/build.sh" >/dev/null
        qemu=(qemu-system-aarch64 -machine virt -cpu cortex-a72 -kernel "$kernel"
            -device virtio-blk-device,drive=iron-data)
        ;;
    *)
        # shortcut: x86 runs the suite on the host; add the flags of
        # `build.rs` and `platforms/x86_32/build.rs` here if it ever cannot.
        echo "unknown architecture: $arch" >&2
        exit 2
        ;;
esac
features=() settings=()
case "$mode" in
    normal) ;;
    eager) settings=(IRON_JIT_EAGER=1) ;;
    off) settings=(IRON_JIT_OFF=1) ;;
    stress) settings=(IRON_JIT_EAGER=1) features=(--features gc-stress) ;;
    *) echo "unknown mode: $mode" >&2; exit 2 ;;
esac
targets="${CARGO_TARGET_DIR:-$ROOT/apps/iron-browser/target}/suite-$mode"
env "${settings[@]}" RUSTFLAGS="$link" cargo build --release --locked \
    --manifest-path "$HERE/../../iron-js-check/Cargo.toml" \
    --target "$target" --target-dir "$targets" "${features[@]}"
cp "$targets/$target/release/iron-js-check" "$OUT/root/check"
arguments="$*"
if [[ "${1:-}" == --eval ]]; then
    cp "$2" "$OUT/root/script.js"
    arguments="--eval /mnt/script.js"
fi
disk="$OUT/disk.img"
truncate -s 64M "$disk"
mke2fs -q -t ext4 -L iron-data -F -d "$OUT/root" "$disk"

log="$OUT/log"
: >"$log"
mkfifo "$OUT/keys"
qemu_pid=
stop() {
    [[ -z $qemu_pid ]] || kill "$qemu_pid" 2>/dev/null || true
    rm -f "$OUT/keys" "$disk"
}
trap stop EXIT
[[ -z "${ICOUNT:-}" ]] || qemu+=(-icount shift=0,sleep=off)
timeout "${LIMIT:-3000}s" "${qemu[@]}" -m 1024M \
    -drive "id=iron-data,if=none,file=$disk,format=raw" \
    -display none -monitor none -serial stdio -no-reboot <"$OUT/keys" >"$log" 2>&1 &
qemu_pid=$!
exec 3>"$OUT/keys"
# wait_for PATTERN: until the log holds it, or the machine is gone.
wait_for() {
    until grep -aqE "$1" "$log"; do
        kill -0 "$qemu_pid" 2>/dev/null || return 1
        sleep 0.5
    done
}
wait_for '❯'
sleep 2
printf 'sh\r' >&3
sleep 3
printf '/mnt/check %s; echo left-$((40+2))\r' "$arguments" >&3
wait_for 'left-42' || true
exec 3>&-
tr -d '\r' <"$log" | grep -aE '^(ok|SLOW|BAD|SUITE|BENCH|panic|assertion|  (left|right):)' || true
if [[ "${1:-}" == --eval ]]; then tr -d '\r' <"$log" | grep -aB40 '^SUITE eval'; fi
grep -aqE 'SUITE (.* 0 failed|.* done)' "$log" && ! grep -aq '^BAD' "$log" || {
    echo "FAIL: log in $log" >&2
    exit 1
}
