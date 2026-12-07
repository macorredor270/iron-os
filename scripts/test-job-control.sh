#!/usr/bin/env bash
# H7 interactive shell job-control integration test on all active architectures.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
for tool in qemu-system-x86_64 qemu-system-i386 qemu-system-aarch64; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done

bash scripts/build.sh >/dev/null
bash platforms/x86_32/build.sh >/dev/null
bash platforms/aarch64/build.sh >/dev/null

# Give each invocation private images and logs so parallel runs cannot collide.
IMAGES="$(mktemp -d "$ROOT/build/job-control-images.XXXXXX")"
mkdir -p "$IMAGES"
cp "$ROOT/build/iron.img" "$IMAGES/x86_64.img"
cp "$ROOT/build/x86_32/iron-x86-32.img" "$IMAGES/i386.img"
cp "$ROOT/build/aarch64/iron-aarch64.elf" "$IMAGES/aarch64.elf"

run_case() {
    local arch="$1"
    local log="$IMAGES/job-control-${arch}.log"
    shift
    set +e
    (
        sleep 8
        printf 'sh\r'
        sleep 2
        printf 'echo "echo SCRIPT-CLI-OK" > /tmp/iron-shell-script.sh\r'
        sleep 1
        printf 'sh /tmp/iron-shell-script.sh\r'
        sleep 1
        printf 'source /tmp/iron-shell-script.sh\r'
        sleep 1
        printf 'iron-check\r'
        sleep 4
        sleep 2
        printf 'abc'
        sleep 1
        printf 'u'
        sleep 0.15
        printf 'v'
        sleep 0.15
        printf 'w'
        sleep 0.75
        printf 'R'
        sleep 1
        printf '\032'
        sleep 2
        printf 'jobs\r'
        sleep 1
        printf 'bg %%1\r'
        sleep 2
        printf 'fg %%1\r'
        sleep 3
        printf '\003'
        sleep 6
        printf 'echo JOB-CONTROL-SHELL-RESUMED\r'
        sleep 3
        printf 'exit\r'
        sleep 2
    ) | timeout 65s "$@" -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
    local status=$?
    set -e
    sed -i 's/\x1b\[[0-9;]*m//g' "$log"

    for marker in \
        "IRON OS user shell" \
        "SCRIPT-CLI-OK" \
        "[1] Stopped iron-check" \
        "[1] iron-check &" \
        "JOB-CONTROL-STOP-CONTINUE-OK" \
        "TTY-VMIN0-VTIME0-OK" \
        "TTY-VMIN3-WAITING" \
        "TTY-VMIN3-BLOCKING-OK" \
        "TTY-VTIME-READ-TIMEOUT-OK" \
        "TTY-VTIME-INTERBYTE-OK" \
        "TTY-ISIG-FOREGROUND-OK" \
        "iron-check h7 ok" \
        "JOB-CONTROL-SHELL-RESUMED"; do
        grep -aqF -- "$marker" "$log" || {
            echo "FAIL: $arch missing '$marker' (qemu=$status); log: $log" >&2
            tail -160 "$log" >&2
            exit 1
        }
    done

    if grep -aqE 'iron-shell: (fg|bg):|VINTR did not deliver|initial process group/session mismatch' "$log"; then
        echo "FAIL: $arch shell job-control diagnostic found; log: $log" >&2
        tail -160 "$log" >&2
        exit 1
    fi
    echo "PASS: $arch Ctrl-Z / jobs / bg / fg / Ctrl-C / shell recovery (log: $log)"
}

run_case x86_64 qemu-system-x86_64 -machine pc,accel=tcg -m 256M \
    -drive "file=$IMAGES/x86_64.img,format=raw,if=ide" -boot c
run_case i386 qemu-system-i386 -machine pc,accel=tcg -cpu n270 -m 256M \
    -drive "file=$IMAGES/i386.img,format=raw,if=ide" -boot c
run_case aarch64 qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 256M \
    -kernel "$IMAGES/aarch64.elf"

echo "Logs and private images: $IMAGES"
