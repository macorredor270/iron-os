#!/usr/bin/env bash
# H7 interactive shell job-control integration test on all active architectures.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
for tool in qemu-system-x86_64 qemu-system-i386 qemu-system-aarch64; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done

bash tools/build.sh >/dev/null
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
        printf 'export IRON_WORD=word\r'
        sleep 1
        printf 'echo "SHELL-EXPAND-$IRON_WORD"\r'
        sleep 1
        printf 'false; echo "SHELL-STATUS-$?"\r'
        sleep 1
        printf 'true && echo SHELL-AND-OK || echo SHELL-AND-BAD\r'
        sleep 1
        printf 'false || echo SHELL-OR-OK\r'
        sleep 1
        printf 'if true; then echo FLOW-IF-OK; fi\r'
        sleep 1
        printf 'if false; then echo FLOW-BAD; else echo FLOW-ELSE-OK; fi\r'
        sleep 1
        printf 'if false; then echo FLOW-BAD; elif true; then echo FLOW-ELIF-OK; fi\r'
        sleep 1
        printf 'for i in a b c; do echo FLOW-FOR-$i; done\r'
        sleep 1
        printf 'for i in a b c; do case $i in b) continue;; esac; echo FLOW-LOOP-$i; done\r'
        sleep 1
        printf 'for i in a b c; do echo FLOW-BREAK-$i; break; done\r'
        sleep 1
        printf 'case abc in a*) echo FLOW-CASE-OK;; *) echo FLOW-BAD;; esac\r'
        sleep 1
        printf 'while false; do echo FLOW-BAD; done; echo FLOW-WHILE-OK\r'
        sleep 1
        printf 'until true; do echo FLOW-BAD; done; echo FLOW-UNTIL-OK\r'
        sleep 1
        printf 'if true; then\r'
        sleep 1
        printf 'echo FLOW-MULTILINE-OK\r'
        sleep 1
        printf 'fi\r'
        sleep 1
        printf 'echo "if true; then" > /tmp/flow.sh\r'
        sleep 1
        printf 'echo "echo FLOW-SCRIPT-MULTILINE-OK" >> /tmp/flow.sh\r'
        sleep 1
        printf 'echo "fi" >> /tmp/flow.sh\r'
        sleep 1
        printf 'sh /tmp/flow.sh\r'
        sleep 2
        printf 'exit\r'
        sleep 2
    ) | timeout 95s "$@" -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
    local status=$?
    set -e
    sed -i 's/\x1b\[[0-9;]*m//g' "$log"

    for marker in \
        "para ver los comandos" \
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
        "TTY-OPTIONS-OK" \
        "THREAD-CLONE-OK" \
        "RUSAGE-OK" \
        "SOCKETPAIR-OK" \
        "SYSINFO-OK" \
        "SCM-RIGHTS-OK" \
        "PROC-OK" \
        "INOTIFY-OK" \
        "LOCAL-IPC-OK" \
        "iron-check h7 ok" \
        "JOB-CONTROL-SHELL-RESUMED" \
        "SHELL-EXPAND-word" \
        "SHELL-STATUS-1" \
        "SHELL-AND-OK" \
        "SHELL-OR-OK" \
        "FLOW-IF-OK" \
        "FLOW-ELSE-OK" \
        "FLOW-ELIF-OK" \
        "FLOW-FOR-a" \
        "FLOW-FOR-b" \
        "FLOW-FOR-c" \
        "FLOW-LOOP-a" \
        "FLOW-LOOP-c" \
        "FLOW-BREAK-a" \
        "FLOW-CASE-OK" \
        "FLOW-WHILE-OK" \
        "FLOW-UNTIL-OK" \
        "FLOW-MULTILINE-OK" \
        "FLOW-SCRIPT-MULTILINE-OK"; do
        grep -aqF -- "$marker" "$log" || {
            echo "FAIL: $arch missing '$marker' (qemu=$status); log: $log" >&2
            tail -160 "$log" >&2
            exit 1
        }
    done

    if grep -aqE 'FLOW-LOOP-b|iron-shell: (fg|bg):|VINTR did not deliver|initial process group/session mismatch' "$log"; then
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
