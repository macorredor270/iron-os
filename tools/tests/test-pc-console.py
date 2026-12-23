#!/usr/bin/env python3
"""Hito T: IRON OS on a PC without serial port, from a USB stick.

QEMU boots build/iron-disk.img as USB storage (no ATA disk, no COM1).
Keys are typed on the emulated PS/2 keyboard (Spanish layout: ñ, dead
acute accent, Shift, AltGr) and the VGA text buffer is read back from
guest memory to check what the screen shows.
"""
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DISK = os.path.join(ROOT, "build", "iron-disk.img")


class Pc:
    def __init__(self, work, cpu64):
        self.work = work
        disk = os.path.join(work, "usb.img")
        shutil.copyfile(DISK, disk)
        self.monitor_path = os.path.join(work, "monitor.sock")
        command = ["qemu-system-x86_64"] if cpu64 else ["qemu-system-i386", "-cpu", "n270"]
        command += ["-machine", "pc,accel=tcg", "-m", "256M",
                    "-drive", f"if=none,id=stick,file={disk},format=raw",
                    "-device", "usb-ehci,id=ehci",
                    "-device", "usb-storage,bus=ehci.0,drive=stick,bootindex=1",
                    "-serial", "none", "-display", "none", "-no-reboot",
                    "-monitor", f"unix:{self.monitor_path},server,nowait"]
        self.process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
        for _ in range(100):
            try:
                self.monitor = socket.socket(socket.AF_UNIX)
                self.monitor.connect(self.monitor_path)
                break
            except OSError:
                time.sleep(0.05)
        else:
            raise RuntimeError("QEMU monitor did not start")
        self.monitor.settimeout(0.2)

    def hmp(self, command):
        self.monitor.sendall(command.encode() + b"\n")
        time.sleep(0.05)
        try:
            while self.monitor.recv(65536):
                pass
        except TimeoutError:
            pass

    def screen(self):
        dump = os.path.join(self.work, "vga.bin")
        if os.path.exists(dump):
            os.remove(dump)
        self.hmp(f'pmemsave 0xb8000 4000 "{dump}"')
        for _ in range(40):
            if os.path.exists(dump) and os.path.getsize(dump) == 4000:
                break
            time.sleep(0.05)
        cells = Path(dump).read_bytes()
        return bytes(cells[0::2]), cells[1]

    def expect(self, marker, timeout=40):
        deadline = time.time() + timeout
        text = b""
        while time.time() < deadline:
            text, _ = self.screen()
            if marker in text:
                return text
            time.sleep(0.3)
        rows = [text[index:index + 80].decode("cp437").rstrip() for index in range(0, len(text), 80)]
        raise AssertionError(f"screen lacks {marker!r}:\n" + "\n".join(rows))

    def type(self, keys):
        for key in keys:
            self.hmp(f"sendkey {key}")
            time.sleep(0.08)

    def close(self):
        self.process.kill()
        self.process.wait()


def run(name, cpu64, prompt):
    with tempfile.TemporaryDirectory() as work:
        pc = Pc(work, cpu64)
        try:
            pc.expect(b"press G to enter the Guardian")
            _, attribute = pc.screen()
            assert attribute == 0x1F, f"Guardian colours: {attribute:#x}"
            pc.expect(prompt, timeout=60)
            # "echo hola ñ é!" with the Spanish layout:
            # ñ is the key right of L, é is dead acute + e, ! is Shift+1.
            pc.type(["e", "c", "h", "o", "spc", "h", "o", "l", "a", "spc",
                     "semicolon", "spc", "apostrophe", "e", "shift-1", "ret"])
            pc.expect("hola ñ é!".encode("cp437") + b" " * 20)
            # AltGr+2 is @ in the Spanish layout; then switch to US.
            pc.type(["e", "c", "h", "o", "spc", "alt_r-2", "ret"])
            pc.expect(b"@" + b" " * 40)
            pc.type(["k", "e", "y", "m", "a", "p", "spc", "u", "s", "ret"])
            pc.expect(b"Keyboard layout: US (us)")
        finally:
            pc.close()
    print(f"PASS: {name}")


def main():
    if not os.path.exists(DISK):
        sys.exit(f"missing {DISK}: run guardian/build.sh")
    run("PC console x86-64: USB boot, no serial port, VGA screen, Spanish keyboard",
        True, b"iron \xaf ")
    run("PC console x86-32 (Atom N270): USB boot, no serial port, VGA screen, Spanish keyboard",
        False, b"iron \xaf ")


if __name__ == "__main__":
    main()
