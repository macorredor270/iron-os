#!/usr/bin/env bash
# Runs the own commands, curl, ssh and package installer inside IRON OS
# (x86_64), then installs the host's unmodified curl and OpenSSH from a
# signed repository. Web and SSH servers listen on the host's loopback only.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
for tool in qemu-system-x86_64 mke2fs e2fsck python3 openssl curl ssh ssh-keygen sshd; do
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
AllowTcpForwarding local
PermitOpen 127.0.0.1:$PORT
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
cp "$ROOT/tests/linux/tools-reboot.sh" r.sh
python3 -I "$ROOT/tests/linux/web-server.py" "$PORT" >/dev/null 2>&1 &
PIDS+=($!)

"$ROOT/tools/build.sh" >/dev/null
cp "$ROOT/build/iron.img" "$WORK/iron.img"
# The data disk that both boots share.
truncate -s 96M "$WORK/disk.img"
mke2fs -q -t ext2 -b 1024 -I 128 -O none,filetype,sparse_super,large_file -F "$WORK/disk.img"
ACCEL=tcg; [[ -w /dev/kvm ]] && ACCEL=kvm

# boot <log> <script> <end marker>: mounts the disk and runs the script.
boot() {
    local log="$1" script="$2" end="$3"
    : >"$log"
    (
        for _ in $(seq 120); do
            grep -aq "Network: IPv4" "$log" && break
            sleep 1
        done
        sleep 1
        printf 'mount-ext2\r'
        sleep 3
        printf 'curl -s -o /tmp/t.sh http://10.0.2.2:%s/%s\r' "$PORT" "$script"
        sleep 3
        printf 'sh /tmp/t.sh\r'
        for _ in $(seq 300); do
            grep -aq "$end" "$log" && break
            sleep 1
        done
        # Let the disk sync finish.
        sleep 3
        kill "$(cat "$WORK/qemu.pid")" 2>/dev/null || true
    ) | timeout 500s qemu-system-x86_64 -machine "pc,accel=$ACCEL" -cpu max -m 512M \
        -drive "file=$WORK/iron.img,format=raw,if=ide" -boot c \
        -drive "id=data,if=none,file=$WORK/disk.img,format=raw" \
        -device virtio-blk-pci,disable-modern=on,drive=data,queue-size=256 \
        -netdev user,id=n0 -device virtio-net-pci,disable-modern=on,netdev=n0 \
        -device virtio-rng-pci,disable-modern=on -display none -monitor none \
        -serial stdio -no-reboot -pidfile "$WORK/qemu.pid" >"$log" 2>&1 || true
}
boot "$LOG" t.sh TOOLS-TEST-END
boot "$LOG.reboot" r.sh REBOOT-TEST-END

# A few requests to public sites, only when asked for.
if [[ -n "${IRON_TEST_PUBLIC:-}" ]]; then
    cat >p.sh <<'PUBLIC'
curl -sSfL -o /dev/null https://example.com && echo PUBLIC-1-OK
curl -sSfL --compressed -o /dev/null https://www.wikipedia.org && echo PUBLIC-2-OK
curl -sSfL -o /dev/null http://github.com && echo PUBLIC-3-OK
echo PUBLIC-TEST-END
PUBLIC
    boot "$LOG.public" p.sh PUBLIC-TEST-END
    grep -a -E "PUBLIC-|curl:|traer:" "$LOG.public" || true
fi

FAIL=0
for marker in TOOLS-{TEXT,NAMES,TAR,FIND,SYSTEM}-OK CURL-OK CURL-404-OK \
    SSH-REPLY-hello INSTALL-OK "libcurl/" WEB-HELLO "OpenSSH_" SSH-REPLY-original \
    TAMPER-REFUSED REMOVE-OK REDIRECT-OK RESUME-OK PUT-OK COMPRESSED-OK FORWARD-OK \
    TOOLS-TEST-END; do
    grep -aqF -- "$marker" "$LOG" || { echo "FAIL: missing '$marker'"; FAIL=1; }
done
for marker in KEPT-LIST-OK KEPT-RUN-OK KEPT-REMOVED-OK KEPT-CONFIG-OK REBOOT-TEST-END; do
    grep -aqF -- "$marker" "$LOG.reboot" || { echo "FAIL: after reboot, missing '$marker'"; FAIL=1; }
done
e2fsck -fn "$WORK/disk.img" >"$LOG.fsck" 2>&1 || { echo "FAIL: e2fsck (build/tools.log.fsck)"; FAIL=1; }
(( FAIL )) && { echo "see build/tools.log"; tail -n 40 "$LOG"; exit 1; }
echo "PASS: own commands, curl, ssh and installer; original curl and OpenSSH from packages"
