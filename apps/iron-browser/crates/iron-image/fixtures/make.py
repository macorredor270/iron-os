#!/usr/bin/env python3
"""Regenerates the test inputs of iron-image (test-only tooling: Python's
zlib, gzip and struct write the files; none of this is used by IRON)."""
import gzip
import pathlib
import struct
import zlib

here = pathlib.Path(__file__).resolve().parent

def write(name, data):
    (here / name).write_bytes(data)

hello = b"Hello IRON! Hello IRON!"
write("hello.zlib", zlib.compress(hello, 9))
# Long varied text: zlib picks dynamic Huffman blocks.
text = b"".join(b"IRON OS %d: el hierro es un metal. " % i for i in range(400))
write("text.txt", text)
write("text.zlib", zlib.compress(text, 9))
write("text.gz", gzip.compress(text, 9, mtime=0))


# --- PNG (hand-made encoder so every filter and format is covered) ---

def chunk(kind, body):
    return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

def paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    return a if pa <= pb and pa <= pc else (b if pb <= pc else c)

def filter_rows(rows, bpp, filters):
    out = b""
    prev = bytes(len(rows[0])) if rows else b""
    for y, row in enumerate(rows):
        f = filters(y)
        enc = bytearray()
        for x, v in enumerate(row):
            a = row[x - bpp] if x >= bpp else 0
            b = prev[x]
            c = prev[x - bpp] if x >= bpp else 0
            pred = [0, a, b, (a + b) // 2, paeth(a, b, c)][f]
            enc.append((v - pred) & 255)
        out += bytes([f]) + bytes(enc)
        prev = row
    return out

def png(w, h, depth, color, raw, extra=b"", interlace=0):
    ihdr = struct.pack(">IIBBBBB", w, h, depth, color, 0, 0, interlace)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + extra
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))

def pattern(x, y):
    return [x * 255 // 9, y * 255 // 6, (x + y) % 2 * 255]

W, H = 10, 7
rows = [bytes(v for x in range(W) for v in pattern(x, y)) for y in range(H)]
write("rgb.png", png(W, H, 8, 2, filter_rows(rows, 3, lambda y: y % 5)))

ADAM7 = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]
raw = b""
for (x0, y0, dx, dy) in ADAM7:
    sub = [bytes(v for x in range(x0, W, dx) for v in pattern(x, y)) for y in range(y0, H, dy)]
    sub = [r for r in sub if r]
    if sub:
        raw += filter_rows(sub, 3, lambda y: (y + 1) % 5)
write("interlaced.png", png(W, H, 8, 2, raw, interlace=1))

# 4-bit palette with alpha per entry.
indices = [[0, 1, 2, 3, 0], [1, 1, 1, 1, 1], [3, 2, 1, 0, 0]]
packed = [bytes([(r[i] << 4) | (r[i + 1] if i + 1 < len(r) else 0) for i in range(0, len(r), 2)]) for r in indices]
plte = chunk(b"PLTE", bytes([255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0]))
trns = chunk(b"tRNS", bytes([255, 255, 128, 0]))
write("palette4.png", png(5, 3, 4, 3, filter_rows(packed, 1, lambda y: 0), plte + trns))

# 16-bit grey + alpha.
ga = [[(0, 0xFFFF)] * 4, [(0x1234, 0xFFFF)] * 3 + [(0xABCD, 0x8000)]]
ga_rows = [b"".join(struct.pack(">HH", g, a) for g, a in r) for r in ga]
write("grey-alpha16.png", png(4, 2, 16, 4, filter_rows(ga_rows, 4, lambda y: 4)))


# --- GIF (hand-made LZW encoder) ---

def lzw_encode(indices, min_size):
    clear, end = 1 << min_size, (1 << min_size) + 1
    table = {bytes([i]): i for i in range(clear)}
    size, next_code = min_size + 1, end + 1
    out, acc, nbits = bytearray(), 0, 0
    def emit(code):
        nonlocal acc, nbits
        acc |= code << nbits
        nbits += size
        while nbits >= 8:
            out.append(acc & 255)
            acc >>= 8
            nbits -= 8
    emit(clear)
    w = b""
    for k in indices:
        wk = w + bytes([k])
        if wk in table:
            w = wk
            continue
        emit(table[w])
        if next_code < 4096:
            table[wk] = next_code
            next_code += 1
            if next_code - 1 == (1 << size) and size < 12:
                size += 1
        else:
            emit(clear)
            table = {bytes([i]): i for i in range(clear)}
            size, next_code = min_size + 1, end + 1
        w = bytes([k])
    if w:
        emit(table[w])
    emit(end)
    if nbits:
        out.append(acc & 255)
    return bytes(out)

def blocks(data):
    return b"".join(bytes([len(data[i:i + 255])]) + data[i:i + 255] for i in range(0, len(data), 255)) + b"\0"

def gif(w, h, palette, indices, transparent=None, interlace=False, min_size=None):
    bits = max(1, (len(palette) // 3 - 1).bit_length())
    pal = palette + bytes(3 * (1 << bits) - len(palette))
    min_size = min_size or max(2, bits)
    data = b"GIF89a" + struct.pack("<HHBBB", w, h, 0x80 | (bits - 1), 0, 0) + pal
    if transparent is not None:
        data += b"\x21\xf9\x04\x01\x00\x00" + bytes([transparent]) + b"\x00"
    data += b"\x2c" + struct.pack("<HHHHB", 0, 0, w, h, 0x40 if interlace else 0)
    return data + bytes([min_size]) + blocks(lzw_encode(indices, min_size)) + b"\x3b"

stripes = [(x // 3 + y) % 5 for y in range(30) for x in range(40)]
pal = bytes([0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 9, 9])
write("stripes.gif", gif(40, 30, pal, stripes, transparent=4))

grey = bytes(v for y in range(9) for v in [y * 28] * 3)
rows = [[y] * 5 for y in range(9)]
order = [y for s, step in [(0, 8), (4, 8), (2, 4), (1, 2)] for y in range(s, 9, step)]
write("interlaced.gif", gif(5, 9, grey, [v for y in order for v in rows[y]], interlace=True))


# --- JPEG (written and decoded by ImageMagick, test tooling only) ---
import shutil
import subprocess
import tempfile


def photo(w, h):
    """A smooth colour photo-like pattern with an edge, as binary PPM."""
    px = bytearray()
    for y in range(h):
        for x in range(w):
            r = (x * 4 + y) % 256
            g = (y * 5) % 256
            b = 200 if (x - 30) ** 2 + (y - 22) ** 2 < 150 else (x * y) % 256
            px += bytes([r, g, b])
    return b"P6 %d %d 255\n" % (w, h) + bytes(px)

if shutil.which("magick"):
    with tempfile.TemporaryDirectory() as tmp:
        src = pathlib.Path(tmp) / "photo.ppm"
        src.write_bytes(photo(61, 45))
        for name, args in [
            ("photo-420", ["-sampling-factor", "2x2", "-quality", "90"]),
            ("photo-444-rst", ["-sampling-factor", "1x1", "-quality", "92", "-define", "jpeg:restart-interval=2"]),
            ("photo-progressive", ["-interlace", "JPEG", "-sampling-factor", "2x1", "-quality", "85"]),
            ("grey", ["-colorspace", "Gray", "-quality", "90"]),
        ]:
            jpg = here / (name + ".jpg")
            subprocess.run(["magick", str(src), "-strip", *args, str(jpg)], check=True)
            ref = subprocess.run(["magick", "-define", "jpeg:fancy-upsampling=off", str(jpg), "-depth", "8", "rgb:-"], check=True, capture_output=True).stdout
            write(name + ".rgb", ref)
        # WebP: lossless (with every transform) and lossy, with and without
        # alpha. The references are libwebp's own decoding.
        rgba = pathlib.Path(tmp) / "alpha.png"
        subprocess.run(["magick", str(src), "(", "-size", "61x45", "radial-gradient:white-black", ")",
                        "-alpha", "off", "-compose", "CopyOpacity", "-composite", str(rgba)], check=True)
        few = pathlib.Path(tmp) / "few.png"
        subprocess.run(["magick", str(src), "-colors", "4", "+dither", str(few)], check=True)
        for name, source, args in [
            ("lossless", src, ["-define", "webp:lossless=true"]),
            ("lossless-alpha", rgba, ["-define", "webp:lossless=true", "-define", "webp:exact=true"]),
            ("lossless-palette", few, ["-define", "webp:lossless=true"]),
            ("lossy", src, ["-quality", "80"]),
            ("lossy-alpha", rgba, ["-quality", "70", "-define", "webp:alpha-quality=100"]),
            ("lossy-segments", src, ["-quality", "40", "-define", "webp:segments=4", "-define", "webp:sns-strength=80",
                                     "-define", "webp:filter-strength=60", "-define", "webp:partitions=2"]),
            ("lossy-simple", src, ["-quality", "60", "-define", "webp:filter-type=0", "-define", "webp:filter-strength=40"]),
        ]:
            out = here / (name + ".webp")
            subprocess.run(["magick", str(source), "-strip", *args, str(out)], check=True)
            ref = subprocess.run(["magick", str(out), "-depth", "8", "rgba:-"], check=True, capture_output=True).stdout
            write(name + ".rgba", ref)
else:
    print("magick not found: JPEG and WebP fixtures not regenerated")
