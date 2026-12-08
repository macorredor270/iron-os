#!/usr/bin/env bash
# H10.6: a real static glibc program creates a TCP listener on 127.0.0.1,
# connects to it, exchanges data through bind/listen/accept4 and then binds a
# UDP socket on loopback. No host or Internet access is needed.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
for tool in gcc grub-mkrescue qemu-system-x86_64; do
    command -v "$tool" >/dev/null || {
        echo "SKIP: net server test ($tool not installed)"
        exit 0
    }
done

./tools/build.sh >/dev/null
OUT="$ROOT/build/test-net-server"
rm -rf "$OUT"
mkdir -p "$OUT/iso/boot/grub"
if ! gcc -O2 -static -o "$OUT/net-server" "$ROOT/tests/linux/net-server.c" 2>"$OUT/gcc.log"; then
    echo "SKIP: net server test (static glibc for x86_64 not available)"
    exit 0
fi
cp "$ROOT/platforms/x86_64/target/x86_64-unknown-none/release/iron" "$OUT/iso/boot/iron.elf"
cp "$OUT/net-server" "$OUT/iso/boot/net-server"
cat > "$OUT/iso/boot/grub/grub.cfg" <<'CFG'
set timeout=0
set default=0
menuentry "IRON OS H10 loopback server test" {
    multiboot2 /boot/iron.elf
    module2 /boot/net-server net-server
    boot
}
CFG
grub-mkrescue -o "$OUT/test.iso" "$OUT/iso" >/dev/null 2>&1

log="$ROOT/build/net-server.log"
set +e
(sleep 9; printf 'run net-server\r'; sleep 15) | timeout 40s \
    qemu-system-x86_64 -machine pc,accel=tcg -m 256M -cdrom "$OUT/test.iso" -boot d \
    -netdev user,id=n0 -device virtio-net-pci,disable-modern=on,netdev=n0 \
    -display none -monitor none -serial stdio -no-reboot >"$log" 2>&1
set -e
grep -aqF 'NET-SERVER-OK tcp=127.0.0.1:45678 udp=127.0.0.1:45679' "$log" || {
    echo "FAIL: loopback TCP server or UDP bind did not complete" >&2
    grep -aE 'NET-SERVER|FAIL|VirtIO network' "$log" >&2 || tail -n 40 "$log" >&2
    exit 1
}
grep -aqF '[exit code 0]' "$log" || {
    echo "FAIL: net-server did not exit cleanly" >&2
    tail -n 30 "$log" >&2
    exit 1
}
echo "PASS: glibc bind/listen/accept4 on 127.0.0.1 exchanged ping/pong and a bound UDP socket received on loopback"
