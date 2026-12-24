#!/usr/bin/env bash
# Runs the own commands, curl, ssh and package installer inside IRON OS
# (x86_64), then installs the host's unmodified curl and OpenSSH from a
# signed repository. Web and SSH servers listen on the host's loopback only.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
for tool in qemu-system-x86_64 python3 openssl curl ssh ssh-keygen sshd; do
    command -v "$tool" >/dev/null || { echo "SKIP: $tool is not installed"; exit 0; }
done

WORK="$(mktemp -d)"
LOG="$ROOT/build/tools.log"
PIDS=()
cleanup() {
    for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
    rm -rf "$WORK"
}
trap cleanup EXIT

read -r PORT SSH < <(python3 -c '
import socket
s = [socket.socket() for _ in range(2)]
for x in s: x.bind(("127.0.0.1", 0))
print(*[x.getsockname()[1] for x in s])')
mkdir "$WORK/web"
cd "$WORK/web"

# A throwaway SSH server which can only answer with a fixed line.
ssh-keygen -q -t ed25519 -N '' -C test -f "$WORK/host"
ssh-keygen -q -t ed25519 -N '' -C test -f id
install -m 600 id.pub "$WORK/authorized"
echo "[10.0.2.2]:$SSH $(cut -d' ' -f1,2 "$WORK/host.pub")" >known_hosts
cat >"$WORK/sshd_config" <<EOF
Port $SSH
ListenAddress 127.0.0.1
HostKey $WORK/host
PidFile none
AuthorizedKeysFile $WORK/authorized
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
DisableForwarding yes
ForceCommand echo SSH-REPLY-\$SSH_ORIGINAL_COMMAND
EOF
"$(command -v sshd)" -D -f "$WORK/sshd_config" -E "$WORK/sshd.log" &
PIDS+=($!)

pack() {
    python3 "$ROOT/tools/make-package.py" "$(command -v "$1")" --name "$2" \
        --command "$3" --version "$4" --output . >/dev/null
}
pack curl curl-gnu curl-gnu "$(curl --version | awk 'NR==1 {print $2}')"
pack ssh openssh-gnu ssh-gnu "$(ssh -V 2>&1 | sed 's/^OpenSSH_\([0-9.p]*\).*/\1/')"
openssl genpkey -algorithm ed25519 -out "$WORK/repo.key"
openssl pkey -in "$WORK/repo.key" -pubout -out repo.pub
python3 "$ROOT/tools/make-repo.py" . --key "$WORK/repo.key" >/dev/null
echo WEB-HELLO >hello
{ ls ./*.tar.gz | sed 's,^\./,,'; echo indice; echo indice.firma; } >files
sed "s/@PORT@/$PORT/g; s/@SSH@/$SSH/g; s/@USER@/$(id -un)/g" \
    "$ROOT/tests/linux/tools-test.sh" >t.sh
python3 -m http.server "$PORT" --bind 127.0.0.1 >/dev/null 2>&1 &
PIDS+=($!)

"$ROOT/tools/build.sh" >/dev/null
cp "$ROOT/build/iron.img" "$WORK/iron.img"
ACCEL=tcg; [[ -w /dev/kvm ]] && ACCEL=kvm
: >"$LOG"
(
    for _ in $(seq 120); do
        grep -aq "Network: IPv4" "$LOG" && break
        sleep 1
    done
    sleep 1
    printf 'curl -s -o /tmp/t.sh http://10.0.2.2:%s/t.sh\r' "$PORT"
    sleep 3
    printf 'sh /tmp/t.sh\r'
    for _ in $(seq 240); do
        grep -aq "TOOLS-TEST-END" "$LOG" && break
        sleep 1
    done
    sleep 1
    kill "$(cat "$WORK/qemu.pid")" 2>/dev/null || true
) | timeout 400s qemu-system-x86_64 -machine "pc,accel=$ACCEL" -cpu max -m 512M \
    -drive "file=$WORK/iron.img,format=raw,if=ide" -boot c \
    -netdev user,id=n0 -device virtio-net-pci,disable-modern=on,netdev=n0 \
    -device virtio-rng-pci,disable-modern=on -display none -monitor none \
    -serial stdio -no-reboot -pidfile "$WORK/qemu.pid" >"$LOG" 2>&1 || true

FAIL=0
for marker in TOOLS-{TEXT,NAMES,TAR,FIND,SYSTEM}-OK CURL-OK CURL-404-OK \
    SSH-REPLY-hello INSTALL-OK "libcurl/" WEB-HELLO "OpenSSH_" SSH-REPLY-original \
    TAMPER-REFUSED REMOVE-OK TOOLS-TEST-END; do
    grep -aqF -- "$marker" "$LOG" || { echo "FAIL: missing '$marker'"; FAIL=1; }
done
(( FAIL )) && { echo "see build/tools.log"; tail -n 40 "$LOG"; exit 1; }
echo "PASS: own commands, curl, ssh and installer; original curl and OpenSSH from packages"
