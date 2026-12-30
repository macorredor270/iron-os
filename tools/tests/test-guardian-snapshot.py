#!/usr/bin/env python3
"""G3: snapshots from the Guardian, on a temporary copy of the disk image.

A data partition is added to the copy. After `snapshot create`, the system
area, the data and the partition table are destroyed and then recovered.
A damaged snapshot is refused, and an interrupted `create` keeps the other one.
"""
import hashlib
import importlib.util
import os
import random
import re
import shutil
import struct
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("guardian", os.path.join(HERE, "test-guardian.py"))
guardian = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guardian)

SECTOR = 512
ZONE_LBA, SYSTEM_LBA = 2048, 43008
DATA_LBA, DATA_SECTORS = 75776, 32768
EBR_LBA, LOGICAL_LBA, LOGICAL_SECTORS = 110_000, 112_048, 4096
STORE_LBA = ZONE_LBA + 20488
SLOT = (40960 - 20488) // 2


def read(disk, lba, sectors):
    with open(disk, "rb") as image:
        image.seek(lba * SECTOR)
        return image.read(sectors * SECTOR)


def write(disk, offset, data):
    with open(disk, "r+b") as image:
        image.seek(offset)
        image.write(data)


def entry(kind, start, sectors):
    return struct.pack("<B3sB3sII", 0, b"", kind, b"", start, sectors)


def state(disk):
    """Everything a snapshot must bring back."""
    table = read(disk, SYSTEM_LBA, 1)
    kernels = b""
    for index in range(2):  # the slots' unused tail is not part of the system
        lba, size = struct.unpack_from("<II", table, 16 + index * 64 + 16)
        kernels += read(disk, lba, 10240)[:size]
    parts = (read(disk, 0, 1), table + kernels, read(disk, DATA_LBA, DATA_SECTORS),
             read(disk, EBR_LBA, 1), read(disk, LOGICAL_LBA, LOGICAL_SECTORS))
    return [hashlib.sha256(part).hexdigest() for part in parts]


def terminal(disk, first=False):
    machine = guardian.Machine(disk)
    machine.expect("press G to enter the Guardian")
    machine.send("g")
    for prompt in ("New Guardian password: ", "Repeat it: ") if first else ("Guardian password: ",):
        machine.expect(prompt)
        machine.send(guardian.PASSWORD + "\r")
    machine.expect("guardian ❯ ")
    return machine


def run(machine, command, marker):
    at = len(machine.text())
    machine.send(command + "\r")
    at = machine.expect(marker, timeout=240, after=at)
    machine.expect("guardian ❯ ", after=at)


def main():
    if not os.path.exists(guardian.DISK):
        sys.exit("missing build/iron-disk.img; run guardian/build.sh")
    noise = random.Random(3).randbytes
    with tempfile.TemporaryDirectory() as work:
        disk = os.path.join(work, "disk.img")
        shutil.copyfile(guardian.DISK, disk)
        write(disk, 446, entry(0x83, DATA_LBA, DATA_SECTORS) + entry(0x05, EBR_LBA, 8192))
        write(disk, EBR_LBA * SECTOR + 446, entry(0x83, LOGICAL_LBA - EBR_LBA, LOGICAL_SECTORS))
        write(disk, EBR_LBA * SECTOR + 510, b"\x55\xaa")
        write(disk, LOGICAL_LBA * SECTOR, noise(5000))
        # Scattered files, including the first and the last sector of the partition.
        for sector, length in ((0, 3000), (1000, 700_000), (20_000, 5), (DATA_SECTORS - 1, 512)):
            write(disk, (DATA_LBA + sector) * SECTOR, noise(length))
        good = state(disk)

        machine = terminal(disk, first=True)
        try:
            run(machine, "snapshot create", "snapshot 1 created and verified")
            run(machine, "snapshot", "OK")
            if not re.search(r"snapshot 1  20\d\d-\d\d-\d\d \d\d:\d\d", machine.text()):
                raise AssertionError("snapshot listed without its date")
        finally:
            machine.close()
        print("PASS: snapshot created and verified")

        # Ransomware: data, system area and partition table destroyed.
        write(disk, 446, bytes(64))
        write(disk, EBR_LBA * SECTOR, noise(SECTOR))
        write(disk, LOGICAL_LBA * SECTOR, noise(LOGICAL_SECTORS * SECTOR))
        write(disk, DATA_LBA * SECTOR, noise(DATA_SECTORS * SECTOR))
        write(disk, SYSTEM_LBA * SECTOR, noise((8 + 2 * 10240) * SECTOR))
        machine = terminal(disk)
        try:
            run(machine, "snapshot restore 1", "Nothing written.")
            if state(disk) == good or f"partition at LBA {DATA_LBA}" not in machine.text():
                raise AssertionError("restore without confirm wrote, or did not list the partitions")
            run(machine, "snapshot restore 1 confirm", "snapshot restored")
            machine.send("boot\r")
            machine.expect("active kernel-x86_64 verified (SHA-256)")
            machine.expect("[READY] IRON OS kernel initialized")
        finally:
            machine.close()
        if state(disk) != good:
            raise AssertionError("restored disk differs from the snapshot")
        print("PASS: everything destroyed, then recovered byte for byte; IRON OS boots")

        write(disk, DATA_LBA * SECTOR, b"version two")
        machine = terminal(disk)
        try:
            run(machine, "snapshot create", "snapshot 2 created and verified")
        finally:
            machine.close()
        second = state(disk)

        # Power cut while snapshot 3 replaces the older one.
        write(disk, DATA_LBA * SECTOR, noise(2_000_000))
        machine = terminal(disk)
        try:
            machine.send("snapshot create\r")
            machine.expect("writing snapshot", timeout=240)
        finally:
            machine.close()
        machine = terminal(disk)
        try:
            run(machine, "snapshot restore 2 confirm", "snapshot restored")
        finally:
            machine.close()
        if state(disk) != second:
            raise AssertionError("snapshot 2 did not survive an interrupted create")
        print("PASS: interrupted create keeps the previous snapshot")

        # Tampering with a snapshot: refused before writing anything.
        write(disk, (STORE_LBA + SLOT + 3) * SECTOR, b"tampered")
        write(disk, DATA_LBA * SECTOR, b"current data")
        before = state(disk)
        machine = terminal(disk)
        try:
            run(machine, "snapshot restore 2 confirm", "SHA-256 mismatch")
        finally:
            machine.close()
        if state(disk) != before:
            raise AssertionError("a damaged snapshot changed the disk")
        print("PASS: damaged snapshot refused, disk untouched")

        write(disk, DATA_LBA * SECTOR, noise(8 << 20))
        store = read(disk, STORE_LBA, 2 * SLOT)
        machine = terminal(disk)
        try:
            run(machine, "snapshot create", "data does not fit")
        finally:
            machine.close()
        if read(disk, STORE_LBA, 2 * SLOT) != store:
            raise AssertionError("a create that did not fit touched the store")
        print("PASS: oversized data refused without touching the snapshots")


if __name__ == "__main__":
    main()
