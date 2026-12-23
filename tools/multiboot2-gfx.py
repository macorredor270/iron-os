#!/usr/bin/env python3
"""Writes a copy of the x86-64 kernel that asks the Multiboot2 loader for a
graphics mode (GRUB on UEFI has no VGA text). The normal image is unchanged,
so the BIOS text path stays as it is."""
import struct
import sys
from pathlib import Path

MAGIC = 0xE85250D6


def main():
    source, target = sys.argv[1], sys.argv[2]
    data = bytearray(Path(source).read_bytes())
    for at in range(0, min(len(data), 32768) - 64, 8):
        magic, arch, length, checksum = struct.unpack_from("<IIII", data, at)
        if magic == MAGIC and (magic + arch + length + checksum) & 0xFFFFFFFF == 0:
            break
    else:
        sys.exit("no Multiboot2 header")
    end = at + length - 8
    if struct.unpack_from("<HHI", data, end) != (0, 0, 8) or any(data[at + length:at + length + 24]):
        sys.exit("no room for the framebuffer tag")
    # Framebuffer tag (type 5, optional): 1024x768x32, then the end tag.
    data[end:end + 32] = struct.pack("<HHIIII4x", 5, 1, 20, 1024, 768, 32) + struct.pack("<HHI", 0, 0, 8)
    length += 24
    struct.pack_into("<II", data, at + 8, length, -(MAGIC + arch + length) & 0xFFFFFFFF)
    Path(target).write_bytes(data)


if __name__ == "__main__":
    main()
