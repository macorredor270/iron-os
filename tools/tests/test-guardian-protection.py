#!/usr/bin/env python3
"""G2: prove the kernel refuses writes into the Guardian's protected zone."""
import hashlib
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
SECTOR, ZONE_LBA, ZONE_SECTORS = 512, 2048, 32768
PASSWORD = "clave-ñ-segura"
DEVICE = os.environ.get("IRON_GUARDIAN_DEVICE", "virtio")
DEVICES = {
    "virtio": (["-device", "virtio-blk-pci,disable-modern=on,drive=guardian-data,queue-size=256"],
               "Block device (VirtIO):"),
    "ahci": (["-device", "ich9-ahci,id=ahci", "-device", "ide-hd,drive=guardian-data,bus=ahci.0"],
             "Block device (AHCI):"),
    "nvme": (["-device", "nvme,serial=iron,drive=guardian-data"],
             "Block device (NVMe):"),
}
class Machine:
    def __init__(self, boot_disk, virtio_disk):
        adapter, self.banner = DEVICES[DEVICE]
        command = ["qemu-system-x86_64", "-machine", "pc,accel=tcg", "-m", "256M",
                   "-drive", f"file={boot_disk},format=raw,if=ide",
                   "-drive", f"id=guardian-data,if=none,file={virtio_disk},format=raw",
                   "-display", "none", "-monitor", "none", "-serial", "stdio", "-no-reboot"] + adapter
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.output, self.lock = b"", threading.Lock()
        threading.Thread(target=self._read, daemon=True).start()
    def _read(self):
        while True:
            chunk = self.process.stdout.read1(4096)
            if not chunk: return
            with self.lock: self.output += chunk
    def text(self):
        with self.lock: return re.sub(r"\x1b\[[0-9;]*m", "", self.output.decode("utf-8", "replace"))
    def expect(self, marker, timeout=50, after=0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            position = self.text().find(marker, after)
            if position >= 0: return position + len(marker)
            if self.process.poll() is not None: break
            time.sleep(.05)
        raise AssertionError(f"missing {marker!r}\n{self.text()}")
    def send(self, value):
        for byte in value.encode():
            self.process.stdin.write(bytes([byte])); self.process.stdin.flush(); time.sleep(.01)
    def close(self): self.process.kill(); self.process.wait()
def digest_zone(path):
    with open(path, "rb") as disk:
        disk.seek(ZONE_LBA * SECTOR)
        return hashlib.sha256(disk.read(ZONE_SECTORS * SECTOR)).hexdigest()
def main():
    if not os.path.exists(DISK): sys.exit("missing build/iron-disk.img; run guardian/build.sh")
    with tempfile.TemporaryDirectory() as work:
        boot_disk, virtio_disk = os.path.join(work,"boot.img"), os.path.join(work,"virtio.img")
        shutil.copyfile(DISK, boot_disk); shutil.copyfile(DISK, virtio_disk)
        before = digest_zone(virtio_disk); machine = Machine(boot_disk, virtio_disk)
        try:
            machine.expect("press G to enter the Guardian"); machine.send("g")
            machine.expect("first use: create the Guardian password")
            machine.expect("New Guardian password: "); machine.send(PASSWORD + "\r")
            machine.expect("Repeat it: "); machine.send(PASSWORD + "\r")
            machine.expect("password saved in the protected zone"); machine.expect("guardian ❯ ")
            machine.send("boot\r"); machine.expect("[READY] IRON OS kernel initialized")
            machine.expect(machine.banner); machine.send("guardian-protect-test\r")
            machine.expect("GUARDIAN-ZONE-READONLY", timeout=20)
        finally: machine.close()
        if before != digest_zone(virtio_disk): raise AssertionError("protected Guardian zone changed on disk")
    print("PASS: root-level sector and cross-boundary writes denied; protected 16 MiB unchanged")
if __name__ == "__main__": main()
