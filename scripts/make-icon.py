"""Renders crates/evapp/assets/*.svg into app.ico and icon-256.png.

Needs: pip install cairosvg pillow. Run from the repository root: python scripts/make-icon.py

The .ico is written by hand rather than with Pillow so it matches what Windows' own icons look like:
largest frame first, planes = 1 and 32 bpp in every directory entry, the 256 px frame as PNG and the
smaller ones as 32-bit DIBs with an AND mask. Explorer's large and extra-large views pick their frame
from this directory. Frames from 40 to 128 px are drawn from icon.svg with its shapes snapped to the
pixel grid, so outlines stay sharp instead of falling between pixels.
"""
import io
import math
import re
import struct
import xml.etree.ElementTree as ET

import cairosvg
from PIL import Image

ASSETS = "crates/evapp/assets/"
# 60, 72 and 80 are the medium-icon sizes at 125, 150 and 175 % display scaling.
SIZES = [256, 128, 96, 80, 72, 64, 60, 48, 40, 32, 24, 20, 16]


def source(size):
    if size <= 24:
        return ASSETS + "icon-small.svg"
    if size == 32:
        return ASSETS + "icon-32.svg"
    return ASSETS + "icon.svg"


SVG_NS = "http://www.w3.org/2000/svg"


def _snap_line(c, sw):
    """Pixel position for a stroke or edge at c: on a pixel centre for odd widths, on a pixel edge otherwise."""
    return math.floor(c) + 0.5 if sw % 2 == 1 else float(round(c))


def snap_svg(text, size):
    """Rescales a 256-unit drawing to `size` px with rect, circle and straight-path coordinates on the pixel grid.

    Antialiased edges that fall between pixels are what make a downscaled icon look soft; snapping keeps
    outlines one or two whole pixels wide.
    """
    ET.register_namespace("", SVG_NS)
    root = ET.fromstring(text)
    k = size / 256
    root.set("viewBox", f"0 0 {size} {size}")
    root.set("width", str(size))
    root.set("height", str(size))

    def sw_of(el):
        if el.get("stroke") in (None, "none"):
            return 0
        return max(1, round(float(el.get("stroke-width", "1")) * k))

    for el in root.iter():
        tag = el.tag.split("}")[1]
        sw = sw_of(el)
        if sw:
            el.set("stroke-width", str(sw))
        if tag == "rect":
            x, y = float(el.get("x", 0)), float(el.get("y", 0))
            w, h = float(el.get("width")), float(el.get("height"))
            tr = el.get("transform")
            if tr:
                dx, dy = map(float, re.findall(r"[-\d.]+", tr))
                x, y = x + dx, y + dy
                del el.attrib["transform"]
            snap = (lambda c: _snap_line(c, sw)) if sw else (lambda c: float(round(c)))
            x0, y0, x1, y1 = snap(x * k), snap(y * k), snap((x + w) * k), snap((y + h) * k)
            if x1 - x0 < 1:
                x1 = x0 + 1
            if y1 - y0 < 1:
                y1 = y0 + 1
            el.set("x", f"{x0:g}"); el.set("y", f"{y0:g}")
            el.set("width", f"{x1 - x0:g}"); el.set("height", f"{y1 - y0:g}")
            if el.get("rx"):
                el.set("rx", f"{max(0.5, float(el.get('rx')) * k):.2f}")
        elif tag == "circle":
            cx, cy, r = (float(el.get(a)) * k for a in ("cx", "cy", "r"))
            el.set("cx", f"{round(cx * 2) / 2:g}"); el.set("cy", f"{round(cy * 2) / 2:g}")
            el.set("r", f"{max(1, round(r * 2) / 2):g}")
        elif tag == "path" and el.get("transform"):
            # The outlined "rs" lettering: scale its placement, keep the glyph shapes as they are.
            tx, ty, sc = map(float, re.findall(r"[-\d.]+", el.get("transform")))
            el.set("transform", f"translate({tx * k:.3f} {ty * k:.3f}) scale({sc * k:.6f})")
        elif tag == "path":
            def pt(m):
                return f"{m.group(1)}{round(float(m.group(2)) * k * 2) / 2:g}"
            el.set("d", re.sub(r"([MLHV ])\s*([-\d.]+)", pt, el.get("d")))
    return ET.tostring(root, encoding="unicode")


def render(size):
    if source(size).endswith("icon.svg") and size < 256:
        with open(source(size), encoding="utf-8") as f:
            svg = snap_svg(f.read(), size)
        png = cairosvg.svg2png(bytestring=svg.encode(), output_width=size, output_height=size)
    else:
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
