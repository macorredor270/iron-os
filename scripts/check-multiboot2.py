#!/usr/bin/env python3
"""Validate the Multiboot2 header of an ELF image (IRON OS's own checker).

Multiboot2 specification, section 3.1: the header must be 64-bit aligned,
lie entirely within the first 32768 bytes of the file, and satisfy
magic + architecture + header_length + checksum == 0 (mod 2^32).
The header tags must be 8-byte aligned and end with an end tag.
"""
import struct
import sys
from pathlib import Path

MAGIC = 0xE85250D6
SEARCH_LIMIT = 32768


def check(path, architecture):
    data = Path(path).read_bytes()[:SEARCH_LIMIT]
    for offset in range(0, len(data) - 16 + 1, 8):
        magic, arch, length, checksum = struct.unpack_from("<IIII", data, offset)
        if magic != MAGIC:
            continue
        if (magic + arch + length + checksum) & 0xFFFFFFFF != 0:
            return f"checksum mismatch at offset {offset:#x}"
        if arch != architecture:
            return f"architecture {arch} at offset {offset:#x}, expected {architecture}"
        if length < 24 or offset + length > len(data):
            return f"invalid header length {length} at offset {offset:#x}"
        tag = offset + 16
        end = offset + length
        while tag + 8 <= end:
            tag_type, _flags, tag_size = struct.unpack_from("<HHI", data, tag)
            if tag_size < 8 or tag + tag_size > end:
                return f"malformed tag at offset {tag:#x}"
            if tag_type == 0:
                if tag_size != 8:
                    return "end tag must be 8 bytes"
                return None
            tag += (tag_size + 7) & ~7
        return "header has no end tag"
    return f"no Multiboot2 header in the first {SEARCH_LIMIT} bytes"


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(f"usage: {sys.argv[0]} KERNEL.elf")
    # Architecture 0: 32-bit (protected mode) i386, used by both x86 kernels.
    error = check(sys.argv[1], 0)
    if error:
        sys.exit(f"{sys.argv[1]}: invalid Multiboot2 header: {error}")
    print(f"{sys.argv[1]}: valid Multiboot2 header")
