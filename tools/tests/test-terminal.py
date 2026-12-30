#!/usr/bin/env python3
"""Exercise the shared terminal through QEMU's local Unix serial sockets."""
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
QEMU_X86 = "qemu-system-x86_64"
X86_MACHINE = ["-machine", "pc,accel=tcg", "-m", "512M"]
# `--shell` runs only the shell cases.
SHELL_ONLY = "--shell" in sys.argv

# A line typed at the shell prompt, and texts its output must contain.
SHELL_CASES = [
    ("cd /tmp && printf 'b\\na\\nc\\n' >f && mkdir d && touch d/.h && echo ready$((1+1))", ["ready2"]),
    ("ls -1", ["d\r\nf\r\n"]),
    ("ls | wc -l", ["\r\n2\r\n"]),
    ("ls -lh f", ["-rw-r--r-- 1 root root 6 ", " f\r\n"]),
    ("ls -aF d", ["./", "../", ".h"]),
    ("ls /nope; echo st$?", ["/nope", "st2"]),
    ("cat -n f", ["     1\tb\r\n", "     3\tc\r\n"]),
    ("printf x >n; cat -E f n; echo .", ["a$\r\n", "x.\r\n"]),
    ("sort -r f | head -n -1; sort -c f; echo st$?", ["c\r\nb\r\n", "st1"]),
    ("seq 12 | tail -n 2 | wc -lc", ["2", "6"]),
    ("LC_ALL=C date -d @0 +%A-%Y", ["Thursday-1970"]),
]


def run_case(name, qemu_args, qemu=QEMU_X86, machine=X86_MACHINE, architecture=None, memory=True):
    with tempfile.TemporaryDirectory(prefix=f"iron-{name}-") as temp:
        sock_path = os.path.join(temp, "serial.sock")
        command = [qemu, *machine, "-display", "none",
                   "-monitor", "none", "-no-reboot", "-serial",
                   f"unix:{sock_path},server=on,wait=on", *qemu_args]
        process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        serial = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        serial.settimeout(0.25)
        try:
            deadline = time.monotonic() + 8
            while True:
                if process.poll() is not None:
                    raise RuntimeError(f"QEMU exited early ({process.returncode})")
                try:
                    serial.connect(sock_path)
                    break
                except (FileNotFoundError, ConnectionRefusedError):
                    if time.monotonic() >= deadline:
                        raise TimeoutError("serial socket did not become available")
                    time.sleep(0.05)

            def receive_until(marker, timeout=8):
                data = bytearray()
                end = time.monotonic() + timeout
                # Output is coloured with ANSI codes: compare plain text.
                plain = lambda: re.sub(rb"\x1b\[[0-9;]*m", b"", bytes(data))
                while marker not in plain():
                    if time.monotonic() >= end:
                        raise TimeoutError(f"did not receive {marker!r}; got {bytes(data)!r}")
                    try:
                        chunk = serial.recv(4096)
                        if not chunk:
                            raise RuntimeError("serial connection closed")
                        data.extend(chunk)
                    except TimeoutError:
                        continue
                return plain()

            boot = receive_until("iron ❯ ".encode())
            required_boot = [b"[OK] SHA-256 self-test passed", b"[OK] SSH framing self-test passed",
                             b"[OK] UTF-8/UTF-16 self-test passed"]
            if memory:
                required_boot.append(b"[OK] Memory self-test passed")
            for marker in required_boot:
                if marker not in boot:
                    raise AssertionError(f"{name}: missing boot marker {marker!r}")

            # UTF-8 input: 2-, 3- and 4-byte characters, erasing a wide emoji
            # and a wide ideograph with backspace, plus a malformed byte.
            utf8_input = "echo hola ñandú € 日本 😀X\x7f\x7f😀\r".encode() + b"echo ok\xff!\r" \
                + "unicode ñ😀\r".encode()
            if SHELL_ONLY or memory:
                # The user-space shell and its commands, one line at a time.
                serial.sendall(b"sh\r")
                for number, (line, expected) in enumerate(SHELL_CASES):
                    marker = f"<{number}>".encode()
                    # The typed line never contains the marker itself.
                    serial.sendall(f"{line}; echo '<'{number}'>'\r".encode())
                    seen = receive_until(marker + b"\r\n", timeout=20)
                    for text in expected:
                        if text.encode() not in seen:
                            raise AssertionError(f"{name}: {line!r}: missing {text!r} in {seen!r}")
                print(f"PASS: {name} shell: {len(SHELL_CASES)} command lines")
                if SHELL_ONLY:
                    return
                serial.sendall(b"exit\r")
                receive_until("iron ❯ ".encode())
            serial.sendall(utf8_input + b"mem\rversion\rcrypto-test\rssh-info\rutf-test\rhalt\r")
            commands = receive_until(b"CPU halted. Reset the machine to continue.", timeout=5)
            markers = [b"IRON OS 0.1.0", b"[PASS] SHA-256 known-answer tests",
                       b"RFC 4253 packet framing only", b"[PASS] SSH packet framing test",
                       "\r\nhola ñandú € 日本 😀\r\n".encode(),
                       b"\r\nok!\r\n",
                       "U+00F1 'ñ' width 1 utf8 C3 B1 utf16 00F1".encode(),
                       "U+01F600 '😀' width 2 utf8 F0 9F 98 80 utf16 D83D DE00".encode(),
                       b"chars 2, bytes 6, columns 3",
                       b"[PASS] UTF-8/UTF-16 known-answer tests"]
            if architecture:
                markers.append(f"| {architecture} |".encode())
            markers.append(b"RAM usable: " if memory else b"Memory management not enabled")
            for marker in markers:
                if marker not in commands:
                    raise AssertionError(f"{name}: missing command marker {marker!r}; got {commands!r}")
            print(f"PASS: {name} shared terminal: UTF-8 input/editing, unicode, version, crypto, SSH, halt")
        finally:
            serial.close()
            process.terminate()
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=2)


run_case("x86_64-native", ["-drive", f"file={ROOT / 'build/iron.img'},format=raw,if=ide", "-boot", "c"],
         architecture="x86_64")
run_case("x86_32-native", ["-cpu", "qemu32", "-drive",
                          f"file={ROOT / 'build/x86_32/iron-x86-32.img'},format=raw,if=ide", "-boot", "c"],
         architecture="x86_32")

ARM_CASES = [
    # Entered at EL1 (default) and at EL2 (virtualization=on) to cover both entry paths.
    ("aarch64-virt-el1", "qemu-system-aarch64", ["-machine", "virt", "-cpu", "cortex-a72", "-m", "256M"],
     "build/aarch64/iron-aarch64.elf", "aarch64"),
    ("aarch64-virt-el2", "qemu-system-aarch64",
     ["-machine", "virt,virtualization=on", "-cpu", "cortex-a72", "-m", "256M"],
     "build/aarch64/iron-aarch64.elf", "aarch64"),
    ("aarch64-virt-smp4", "qemu-system-aarch64",
     ["-machine", "virt", "-cpu", "cortex-a72", "-smp", "4", "-m", "256M"],
     "build/aarch64/iron-aarch64.elf", "aarch64"),
    ("armv7-virt", "qemu-system-arm", ["-machine", "virt", "-cpu", "cortex-a15", "-m", "256M"],
     "build/armv7/iron-armv7.elf", "armv7"),  # frozen: boot only, no memory management
]
for name, qemu, machine, kernel, architecture in ARM_CASES:
    if shutil.which(qemu) is None:
        print(f"SKIP: {name} ({qemu} not installed)")
        continue
    run_case(name, ["-kernel", str(ROOT / kernel)], qemu=qemu, machine=machine, architecture=architecture,
             memory=architecture != "armv7")
