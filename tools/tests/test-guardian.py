#!/usr/bin/env python3
"""G1: the IRON Guardian on the complete disk image (build/iron-disk.img).

1. First entry: create the password, check integrity, boot IRON OS x86-64.
2. The active kernel is damaged on disk: the Guardian boots the protected copy.
3. Wrong password is refused; the right one opens the terminal; `restore`
   repairs the system area and the active kernel boots again.
4. The same disk on a 32-bit CPU (Atom N270) boots IRON OS x86-32.
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DISK = os.path.join(ROOT, "build", "iron-disk.img")
SECTOR = 512
SYSTEM_LBA = 2048 + 40960
PASSWORD = "clave-ñ-segura"


class Machine:
    def __init__(self, disk, cpu64=True):
        command = ["qemu-system-x86_64"] if cpu64 else ["qemu-system-i386", "-cpu", "n270"]
        command += ["-machine", "pc,accel=tcg", "-m", "256M",
                    "-drive", f"file={disk},format=raw,if=ide",
                    "-display", "none", "-monitor", "none", "-serial", "stdio", "-no-reboot"]
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.STDOUT)
        self.output = b""
        self.lock = threading.Lock()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        while True:
            chunk = self.process.stdout.read1(4096)
            if not chunk:
                return
            with self.lock:
                self.output += chunk

    def text(self):
        with self.lock:
            # Output is coloured with ANSI codes: compare plain text.
            return re.sub(r"\x1b\[[0-9;]*m", "", self.output.decode("utf-8", "replace"))

    def expect(self, marker, timeout=40, after=0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            position = self.text().find(marker, after)
            if position >= 0:
                return position + len(marker)
            time.sleep(0.05)
        raise AssertionError(f"missing {marker!r}\n--- output ---\n{self.text()}")

    def send(self, text):
        for byte in text.encode():
            self.process.stdin.write(bytes([byte]))
            self.process.stdin.flush()
            time.sleep(0.01)

    def close(self):
        self.process.kill()
        self.process.wait()


def scenario(name, function, *args):
    machine = None
    try:
        machine = function(*args)
    finally:
        if machine:
            machine.close()
    print(f"PASS: {name}")


def first_entry(disk):
    machine = Machine(disk)
    machine.expect("press G to enter the Guardian")
    machine.send("g")
    machine.expect("first use: create the Guardian password")
    machine.expect("New Guardian password: ")
    machine.send("corta\r")
    machine.expect("At least 6 characters.")
    machine.expect("New Guardian password: ")
    machine.send(PASSWORD + "\r")
    machine.expect("Repeat it: ")
    machine.send(PASSWORD + "\r")
    machine.expect("password saved in the protected zone")
    at = machine.expect("guardian ❯ ")
    if PASSWORD in machine.text():
        raise AssertionError("the password was echoed")
    machine.send("status\r")
    at = machine.expect("System area (IRON OS):", after=at)
    machine.expect("kernel-x86_32", after=at)
    machine.expect("guardian ❯ ", after=at)
    if "mismatch" in machine.text():
        raise AssertionError("integrity check failed on a fresh disk")
    machine.send("boot\r")
    machine.expect("active kernel-x86_64 verified (SHA-256)")
    machine.expect("[READY] IRON OS kernel initialized")
    return machine


def damage_active_kernel(disk):
    with open(disk, "r+b") as image:
        image.seek((SYSTEM_LBA + 8) * SECTOR + 4096)
        image.write(b"ransomware" * 50)


def protected_fallback(disk):
    machine = Machine(disk)
    machine.expect("WARNING: active kernel-x86_64: SHA-256 mismatch")
    machine.expect("booting the protected copy of kernel-x86_64")
    machine.expect("[READY] IRON OS kernel initialized")
    return machine


def restore(disk):
    machine = Machine(disk)
    machine.expect("press G to enter the Guardian")
    machine.send("G")
    machine.expect("Guardian password: ")
    machine.send("incorrecta\r")
    at = machine.expect("Wrong password.")
    machine.expect("Guardian password: ", after=at)
    machine.send(PASSWORD + "\r")
    at = machine.expect("guardian ❯ ")
    machine.send("restore\r")
    at = machine.expect("restored 2 kernel(s) from the protected zone", after=at)
    machine.expect("guardian ❯ ", after=at)
    machine.send("boot\r")
    machine.expect("active kernel-x86_64 verified (SHA-256)", after=at)
    machine.expect("[READY] IRON OS kernel initialized")
    return machine


def cpu32(disk):
    machine = Machine(disk, cpu64=False)
    machine.expect("CPU 32-bit only")
    machine.expect("active kernel-x86_32 verified (SHA-256)")
    machine.expect("[READY] x86 32-bit bootstrap online")
    machine.expect("[OK] User mode self-test passed")
    return machine


def main():
    if not os.path.exists(DISK):
        sys.exit(f"missing {DISK}: run guardian/build.sh")
    with tempfile.TemporaryDirectory() as work:
        disk = os.path.join(work, "disk.img")
        shutil.copyfile(DISK, disk)
        scenario("Guardian first entry: password created, integrity OK, boots x86-64", first_entry, disk)
        damage_active_kernel(disk)
        scenario("Guardian: damaged active kernel -> protected copy boots", protected_fallback, disk)
        scenario("Guardian: wrong password refused, restore repairs the system", restore, disk)
        scenario("Guardian: same disk on a 32-bit CPU boots IRON OS x86-32", cpu32, disk)


if __name__ == "__main__":
    main()
