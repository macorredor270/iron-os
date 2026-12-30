#!/usr/bin/env python3
"""Builds the IRON OS disk image with the Guardian (layout: guardian/src/store.rs).

LBA 0 MBR, LBA 1.. Guardian, LBA 2048 Guardian zone (table, password record,
protected kernels), LBA 43008 system area (table, active kernels).
"""
import argparse
import hashlib
import struct
from pathlib import Path

SECTOR = 512
ZONE_LBA = 2048
ZONE_SECTORS = 40960
SYSTEM_LBA = ZONE_LBA + ZONE_SECTORS
SLOT_SECTORS = 10240
FIRST_SLOT = 8
MBR_LIMIT = (0x80000 - 0x10000) // SECTOR


def table(magic, entries):
    data = bytearray(SECTOR)
    data[0:8] = magic
    struct.pack_into("<II", data, 8, 1, len(entries))
    for index, (name, lba, payload) in enumerate(entries):
        offset = 16 + index * 64
        encoded = name.encode()
        assert len(encoded) <= 16
        data[offset:offset + len(encoded)] = encoded
        struct.pack_into("<II", data, offset + 16, lba, len(payload))
        data[offset + 32:offset + 64] = hashlib.sha256(payload).digest()
    return bytes(data)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--mbr", required=True)
    parser.add_argument("--guardian", required=True)
    parser.add_argument("--kernel", action="append", nargs=2, metavar=("NAME", "ELF"), required=True)
    parser.add_argument("--size-mib", type=int, default=64)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    mbr = Path(args.mbr).read_bytes()
    guardian = Path(args.guardian).read_bytes()
    assert len(mbr) == SECTOR and mbr[510:] == b"\x55\xaa", "bad MBR"
    guardian_sectors = -(-len(guardian) // SECTOR)
    assert guardian_sectors <= MBR_LIMIT, "Guardian too large for the MBR loader"
    assert 1 + guardian_sectors <= ZONE_LBA, "Guardian overlaps the protected zone"

    kernels = [(name, Path(path).read_bytes()) for name, path in args.kernel]
    image = bytearray(args.size_mib << 20)
    image[0:SECTOR] = mbr
    image[SECTOR:SECTOR + len(guardian)] = guardian

    zone, system = [], []
    for slot, (name, payload) in enumerate(kernels):
        assert len(payload) <= SLOT_SECTORS * SECTOR, f"{name} larger than a slot"
        for base, entries in ((ZONE_LBA, zone), (SYSTEM_LBA, system)):
            lba = base + FIRST_SLOT + slot * SLOT_SECTORS
            image[lba * SECTOR:lba * SECTOR + len(payload)] = payload
            entries.append((name, lba, payload))
    image[ZONE_LBA * SECTOR:(ZONE_LBA + 1) * SECTOR] = table(b"IRONGRD1", zone)
    image[SYSTEM_LBA * SECTOR:(SYSTEM_LBA + 1) * SECTOR] = table(b"IRONSYS1", system)
    assert (SYSTEM_LBA + FIRST_SLOT + len(kernels) * SLOT_SECTORS) * SECTOR <= len(image)
    with open(args.out, "wb") as output:
        output.write(image)
    for name, payload in kernels:
        print(f"{name}: {len(payload)} bytes sha256 {hashlib.sha256(payload).hexdigest()[:16]}...")
    print(f"guardian: {len(guardian)} bytes ({guardian_sectors} sectors)")


if __name__ == "__main__":
    main()
