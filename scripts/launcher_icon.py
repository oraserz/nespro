#!/usr/bin/env python3
"""Encode the launcher icon as an LVGL v9 image the 043 launcher can read.

The firmware's launcher takes a *path* to an image file, and that decoder wants
a v9 header: magic 0x19, colour format 0x10 (ARGB8888), width, height and
stride, then one 32-bit pixel per point in **B,G,R,A** byte order. The same
shape as `/data/canopus/manager_icon.bin`, which is what the stock launcher
already renders on this band (see `scripts/convert_manager_icon.py` in the
Canopus checkout for the v8 rewrite of the very same file).

`assets/launcher_icon.bin` is committed, so a normal build does not run this
script. Run it again only when `assets/icon-96.png` changes:

    python3 scripts/launcher_icon.py assets/icon-96.png assets/launcher_icon.bin

Pillow is the only dependency (`pip install pillow`).
"""
import struct
import sys

V9_MAGIC = 0x19
V9_ARGB8888 = 0x10


def encode(png_path, out_path, size=None):
    from PIL import Image

    image = Image.open(png_path).convert("RGBA")
    if size is not None and image.size != (size, size):
        image = image.resize((size, size), Image.LANCZOS)
    width, height = image.size
    if width != height:
        sys.exit("icon must be square")
    if width > 0x3FF:
        sys.exit("width does not fit the v9 header field")

    header = struct.pack("<BBHHHHH", V9_MAGIC, V9_ARGB8888, 0, width, height,
                         width * 4, 0)
    pixels = image.load()
    body = bytearray(width * height * 4)
    i = 0
    for y in range(height):
        for x in range(width):
            r, g, b, a = pixels[x, y]
            body[i] = b
            body[i + 1] = g
            body[i + 2] = r
            body[i + 3] = a
            i += 4
    with open(out_path, "wb") as out:
        out.write(header)
        out.write(body)
    return width, height, 12 + len(body)


def main(argv):
    args = [a for a in argv[1:] if not a.startswith("-")]
    size = None
    for a in argv[1:]:
        if a.startswith("--size="):
            size = int(a.split("=", 1)[1])
    if len(args) != 2:
        sys.exit(__doc__)
    w, h, total = encode(args[0], args[1], size)
    print(f"{args[1]}: {w}x{h} ARGB8888, {total} bytes")


if __name__ == "__main__":
    main(sys.argv)
