#!/usr/bin/env bash
# The host's bash, zsh and fish run unmodified on IRON OS (x86-64). They are
# third-party: passed as GRUB modules, never part of an IRON OS image.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT="$ROOT/build/test-shells"

for tool in gcc grub-mkrescue qemu-system-x86_64; do
    if ! command -v "$tool" >/dev/null; then
        echo "SKIP: Linux shells ($tool not installed)"
        exit 0
    fi
done
shells=()
for shell in bash zsh fish; do
    command -v "$shell" >/dev/null && shells+=("$shell")
done
if [ ${#shells[@]} -eq 0 ]; then
    echo "SKIP: Linux shells (none installed)"
    exit 0
fi

"$ROOT/tools/build.sh" >/dev/null
mkdir -p "$OUT"
gcc -O2 -static -o "$OUT/provision-libs" "$ROOT/tests/linux/provision-libs.c"
ld_so="$(readlink -f /lib64/ld-linux-x86-64.so.2)"
check_shell() {
    local shell=$1
    iso="$OUT/$shell"
    log="$ROOT/build/shell-$shell.log"
    script=shell-test.sh
    first='$((6*7))' second='$((40+2))'
    # fish has its own arithmetic.
    [ "$shell" = fish ] && script=shell-test.fish first='(math 6 x 7)' second='(math 40 + 2)'
    mkdir -p "$iso/boot/grub"
    cp "$ROOT/platforms/x86_64/target/x86_64-unknown-none/release/iron" "$iso/boot/iron.elf"
    bin="$(command -v "$shell")"
    modules=("$OUT/provision-libs" "$bin" "$ld_so" "$ROOT/tests/linux/$script")
    modules_dir=/tmp/zsh
    if [ "$shell" = zsh ]; then
        modules_dir="$(zsh -fc 'echo $module_path[1]')"
        modules+=("$modules_dir/zsh/zle.so" "$modules_dir/zsh/complete.so")
    fi
    while read -r lib; do modules+=("$lib"); done \
        < <(ldd "$bin" "${modules[@]:4}" | awk '/=> \// && !/ld-linux/ { print $3 }' | sort -u)
    {
        echo 'set timeout=0'
        echo 'menuentry "IRON OS" {'
        echo '    multiboot2 /boot/iron.elf'
        for file in "${modules[@]}"; do
            name="$(basename "$file")"
            cp "$file" "$iso/boot/$name"
            echo "    module2 /boot/$name $name"
        done
        echo '    boot'
        echo '}'
    } >"$iso/boot/grub/grub.cfg"
    grub-mkrescue -o "$OUT/$shell.iso" "$iso" >/dev/null 2>&1
    (sleep 10; printf 'run provision-libs\r'; sleep 3; printf 'run %s /bin/%s\r' "$shell" "$script"; sleep 12
        # zsh looks for its line editor in /usr/lib/zsh/<version>/zsh.
        printf 'sh\r'; sleep 2; printf 'mkdir -p %s; ln -s /bin %s\r' "$modules_dir" "$modules_dir/zsh"; sleep 1
        printf '%s -i\r' "$shell"; sleep 3
        # fish asks the terminal what it is, twice, and waits for the answer.
        if [ "$shell" = fish ]; then printf '\033[?62;22c'; sleep 2; printf '\033[?62;22c'; fi
        sleep 3; printf 'echo SHELL-KEYS-%s\r' "$first"; sleep 2
        printf 'sleep 60\r'; sleep 1; printf '\003'; sleep 1; printf 'echo SHELL-INT-%s\r' "$second"; sleep 2) |
        timeout 50s qemu-system-x86_64 -machine pc,accel=kvm:tcg -cpu max -m 512M \
            -cdrom "$OUT/$shell.iso" -boot d -device virtio-rng-pci -display none -monitor none \
            -serial stdio -no-reboot >"$log" 2>&1 || true
    missing=()
    for marker in SHELL-MATH-OK SHELL-PIPE-two SHELL-REDIR-OK SHELL-STATUS-7 SHELL-JOB-OK SHELL-EXEC- SHELL-END SHELL-KEYS-42 SHELL-INT-42; do
        grep -aqF -- "$marker" "$log" || missing+=("$marker")
    done
    if [ ${#missing[@]} -eq 0 ]; then
        echo "PASS: $shell runs a script (functions, pipes, redirections, jobs, programs) and works interactively (keys, Ctrl-C)"
    else
        echo "FAIL: $shell: missing ${missing[*]} (see $log)" >&2
        return 1
    fi
}
pids=()
for shell in "${shells[@]}"; do
    (check_shell "$shell") &
    pids+=($!)
done
status=0
for pid in "${pids[@]}"; do
    wait "$pid" || status=1
done
exit "$status"
