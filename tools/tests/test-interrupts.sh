#!/usr/bin/env bash
# H3: exceptions, interrupt controllers and timers on the active architectures.
# Each fault is triggered in its own QEMU run because most of them halt.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

boot_and_type() {
    # $1 log, $2 input after boot, rest: QEMU command line
    local log="$1" input="$2"
    shift 2
    set +e
    (sleep 8; printf '%b' "$input"; sleep 3) | timeout 16s "$@" \
        -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
    local status=$?
    set -e
    # Boot messages are coloured with ANSI codes: compare plain text.
    sed -i 's/\x1b\[[0-9;]*m//g' "$log"
    [[ "$status" -eq 0 || "$status" -eq 124 ]] || { cat "$log" >&2; exit "$status"; }
}

expect() {
    local name="$1" log="$2"
    shift 2
    for marker in "$@"; do
        grep -aqF -- "$marker" "$log" || {
            echo "FAIL: $name: missing '$marker'" >&2
            cat "$log" >&2
            exit 1
        }
    done
    echo "PASS: $name"
}

case_arch() {
    local arch="$1" faults="$2"
    shift 2
    local log="$ROOT/build/interrupts-$arch.log"
    boot_and_type "$log" 'uptime\rfault bp\ruptime\rps\r' "$@"
    expect "$arch timer, uptime and returning breakpoint" "$log" \
        "Exception path verified" "[OK] Timer interrupts arriving" \
        "Breakpoint handled; execution continued" "up "
    expect "$arch scheduler (preemption, FP/SIMD state, sleep, exit, ps)" "$log" \
        "[OK] Scheduler self-test passed" "  ID  STATE     TICKS  NAME" "context switches: "
    grep -aq '\[FAIL\]' "$log" && { echo "FAIL: $arch reported a failure" >&2; cat "$log" >&2; exit 1; }
    for fault in $faults; do
        log="$ROOT/build/interrupts-$arch-$fault.log"
        boot_and_type "$log" "fault $fault\\r" "$@"
        local marker
        case "$fault" in
            pf) marker=$([[ $arch == aarch64 ]] && echo "data abort" || echo "#PF page fault") ;;
            ud) marker=$([[ $arch == aarch64 ]] && echo "unknown reason (undefined instruction)" || echo "#UD invalid opcode") ;;
            de) marker="#DE divide error" ;;
            df) marker="#DF double fault" ;;
        esac
        expect "$arch fault $fault diagnosed" "$log" "[EXCEPTION] $marker" "[HALTED]"
    done
}

case_arch x86_64 "pf ud de df" qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
    -drive "file=$ROOT/build/iron.img,format=raw,if=ide" -boot c
case_arch x86_32 "pf ud de df" qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m 256M \
    -drive "file=$ROOT/build/x86_32/iron-x86-32.img,format=raw,if=ide" -boot c
if command -v qemu-system-aarch64 >/dev/null; then
    case_arch aarch64 "pf ud" qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 256M \
        -kernel "$ROOT/build/aarch64/iron-aarch64.elf"
    # Entered at EL2: the timer and GIC must work after the EL2 -> EL1 drop.
    log="$ROOT/build/interrupts-aarch64-el2.log"
    boot_and_type "$log" 'uptime\r' qemu-system-aarch64 -machine virt,virtualization=on \
        -cpu cortex-a72 -m 256M -kernel "$ROOT/build/aarch64/iron-aarch64.elf"
    expect "aarch64 interrupts when entered at EL2" "$log" "[OK] Timer interrupts arriving" "up "
else
    echo "SKIP: aarch64 interrupt tests (qemu-system-aarch64 not installed)"
fi
