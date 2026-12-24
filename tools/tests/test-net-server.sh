#!/usr/bin/env bash
# H10.6: a real static glibc program creates a TCP listener on 127.0.0.1,
# connects to it, exchanges data through bind/listen/accept4 and then binds a
# UDP socket on loopback. On AArch64, where the host has no cross glibc, the
# same server path is exercised over IPv6 loopback by a static assembly
# program (userland/asm-tests/aarch64/net-server.S). No Internet access.
#
#   ./tools/tests/test-net-server.sh [x86_64|x86_32|aarch64 ...]
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"

ARCHES=("$@")
if (( ${#ARCHES[@]} == 0 )); then
    ARCHES=(x86_64 x86_32)
fi
for arch in "${ARCHES[@]}"; do
    case "$arch" in
        x86_64|x86_32|aarch64) ;;
        *) echo "usage: $0 [x86_64|x86_32|aarch64 ...]" >&2; exit 2 ;;
    esac
done
if printf '%s\n' "${ARCHES[@]}" | grep -qv aarch64; then
    for tool in gcc grub-mkrescue; do
        command -v "$tool" >/dev/null || {
            echo "SKIP: net server test ($tool not installed)"
            exit 0
        }
    done
fi

FAIL=0
for arch in "${ARCHES[@]}"; do
    if [[ "$arch" == aarch64 ]]; then
        command -v qemu-system-aarch64 >/dev/null || {
            echo "SKIP [aarch64]: qemu-system-aarch64 not installed"
            continue
        }
        ./platforms/aarch64/build.sh >/dev/null
        log="build/net-server-aarch64.log"
        set +e
        (sleep 11; printf 'run net-server\r'; sleep 12) | timeout 35s \
            qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 256M \
            -kernel build/aarch64/iron-aarch64.elf \
            -netdev user,id=n0 -device virtio-net-device,netdev=n0 \
            -device virtio-rng-device -display none -monitor none -serial stdio \
            -no-reboot >"$log" 2>&1
        set -e
        if ! grep -aqF 'AARCH64-NET-SERVER-OK tcp6=[::1]:45690 udp6=[::1]:45691' "$log"; then
            echo "FAIL [aarch64]: IPv6 loopback server or UDP bind did not complete" >&2
            grep -aE 'AARCH64-NET|FAIL|VirtIO network|Network interrupts' "$log" >&2 || tail -n 40 "$log" >&2
            FAIL=1
            continue
        fi
        echo "PASS [aarch64]: assembly bind/listen/accept on [::1]:45690 exchanged ping/pong and a bound UDP socket received on [::1]:45691"
        continue
    fi
    qemu="qemu-system-x86_64"
    cflags=(-O2 -static)
    cpio_arch=x86_64
    # The host glibc may use AVX2 (x86-64-v3 distributions).
    qemu_args=(-machine pc,accel=tcg -cpu max -m 256M)
    if [[ "$arch" == x86_32 ]]; then
        qemu="qemu-system-i386"
        cflags=(-m32 -O2 -static)
        cpio_arch=x86_32
        qemu_args=(-machine pc,accel=tcg -cpu max -m 256M)
        ./platforms/x86_32/build.sh >/dev/null
        kernel="build/x86_32/iron-x86-32.elf"
    else
        ./tools/build.sh >/dev/null
        kernel="platforms/x86_64/target/x86_64-unknown-none/release/iron"
    fi
    command -v "$qemu" >/dev/null || {
        echo "SKIP [$arch]: $qemu not installed"
        continue
    }
    out="build/test-net-server/$arch"
    rm -rf "$out"
    mkdir -p "$out/iso/boot/grub"
    if ! printf 'int main(void){return 0;}\n' | gcc "${cflags[@]}" -x c -o "$out/probe" - 2>/dev/null; then
        echo "SKIP [$arch]: static gcc support for $arch not available"
        continue
    fi
    if ! gcc "${cflags[@]}" -o "$out/net-server" tests/linux/net-server.c 2>"$out/gcc.log"; then
        echo "FAIL [$arch]: net-server.c did not compile" >&2
        head -20 "$out/gcc.log" >&2
        FAIL=1
        continue
    fi
    cp "$kernel" "$out/iso/boot/iron.elf"
    cp "$out/net-server" "$out/iso/boot/net-server"
    cat > "$out/iso/boot/grub/grub.cfg" <<'CFG'
set timeout=0
set default=0
menuentry "IRON OS H10 loopback server test" {
    multiboot2 /boot/iron.elf
    module2 /boot/net-server net-server
    boot
}
CFG
    grub-mkrescue -o "$out/test.iso" "$out/iso" >/dev/null 2>&1

    log="build/net-server-$arch.log"
    set +e
    (sleep 9; printf 'run net-server\r'; sleep 15) | timeout 40s \
        "$qemu" "${qemu_args[@]}" -cdrom "$out/test.iso" -boot d \
        -netdev user,id=n0 -device virtio-net-pci,disable-modern=on,netdev=n0 \
        -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
    set -e
    if ! grep -aqF 'NET-SERVER-OK tcp=127.0.0.1:45678 udp=127.0.0.1:45679' "$log"; then
        echo "FAIL [$arch]: loopback TCP server or UDP bind did not complete" >&2
        grep -aE 'NET-SERVER|FAIL|VirtIO network' "$log" >&2 || tail -n 40 "$log" >&2
        FAIL=1
        continue
    fi
    if ! grep -aqF '[exit code 0]' "$log"; then
        echo "FAIL [$arch]: net-server did not exit cleanly" >&2
        tail -n 30 "$log" >&2
        FAIL=1
        continue
    fi
    echo "PASS [$arch]: glibc bind/listen/accept4 on 127.0.0.1 exchanged ping/pong and a bound UDP socket received on loopback"
done
exit "$FAIL"
