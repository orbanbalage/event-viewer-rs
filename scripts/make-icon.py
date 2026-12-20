"""Renders crates/evapp/assets/*.svg into app.ico and icon-256.png.

Needs: pip install cairosvg pillow. Run from the repository root: python scripts/make-icon.py

The .ico is written by hand rather than with Pillow so it matches what Windows' own icons look like:
largest frame first, planes = 1 and 32 bpp in every directory entry, the 256 px frame as PNG and the
smaller ones as 32-bit DIBs with an AND mask. Explorer's large and extra-large views pick their frame
from this directory.
"""
import io
import struct

import cairosvg
from PIL import Image

ASSETS = "crates/evapp/assets/"
SIZES = [256, 128, 96, 64, 48, 40, 32, 24, 20, 16]


def source(size):
    if size <= 24:
        return ASSETS + "icon-small.svg"
    if size == 32:
        return ASSETS + "icon-32.svg"
    return ASSETS + "icon.svg"


def render(size):
    png = cairosvg.svg2png(url=source(size), output_width=size, output_height=size)
    return Image.open(io.BytesIO(png)).convert("RGBA")


def dib(img):
    w, h = img.size
    header = struct.pack("<IiiHHIIiiII", 40, w, h * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    px = img.tobytes("raw", "BGRA")
    rows = [px[y * w * 4:(y + 1) * w * 4] for y in range(h)]
    xor = b"".join(reversed(rows))
    stride = ((w + 31) // 32) * 4
    mask = bytearray()
    for y in reversed(range(h)):
        bits = bytearray(stride)
        for x in range(w):
            if img.getpixel((x, y))[3] == 0:
                bits[x // 8] |= 0x80 >> (x % 8)
        mask += bits
    return header + xor + bytes(mask)


def main():
    images = {s: render(s) for s in SIZES}
    blobs = []
    for s in SIZES:
        if s >= 256:
            buf = io.BytesIO()
            images[s].save(buf, "PNG")
            blobs.append(buf.getvalue())
        else:
            blobs.append(dib(images[s]))
    out = struct.pack("<HHH", 0, 1, len(SIZES))
    offset = 6 + 16 * len(SIZES)
    for s, blob in zip(SIZES, blobs):
        dim = 0 if s >= 256 else s
        out += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
    out += b"".join(blobs)
    with open(ASSETS + "app.ico", "wb") as f:
        f.write(out)
    images[256].save(ASSETS + "icon-256.png")


if __name__ == "__main__":
    main()
