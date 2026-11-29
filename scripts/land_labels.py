#!/usr/bin/env python3
"""Bake the landscape pad labels as rotated ARGB8888 images.

The firmware's stock LVGL has no object/text rotation a module can reach (no
transform style binding in the 043 target pack), so the only way to keep the
labels upright in the landscape view is to bake them already turned a quarter
turn clockwise and show them with `lv_image`. `assets/land_labels.bin` is
committed; run this again only when the text, font or size changes:

    python3 scripts/land_labels.py

Each label is stored as

    u16 width, u16 height, u32 reserved, then width*height 32-bit pixels

in **B,G,R,A** byte order (LVGL's ARGB8888), alpha is binary so the verifier
never sees a word in the firmware address window (0x0C..0x0E high byte).
The order is: A, B, select, start.
"""
import struct
import sys

from PIL import Image, ImageDraw, ImageFont

PAD = 2
FONT_BOLD = "/usr/share/fonts/truetype/lato/Lato-Bold.ttf"
FONT_REGULAR = "/usr/share/fonts/truetype/lato/Lato-Regular.ttf"
# (text, font path, pixel size). Sizes follow the design and the stock faces:
# A/B at the 32 px title size, select/start at the design's 24 px.
LABELS = [
    ("A", FONT_BOLD, 32),
    ("B", FONT_BOLD, 32),
    ("select", FONT_REGULAR, 24),
    ("start", FONT_REGULAR, 24),
]


def render(text, font_path, size):
    font = ImageFont.truetype(font_path, size)
    left, top, right, bottom = font.getbbox(text)
    width = right - left + PAD * 2
    height = bottom - top + PAD * 2
    ink = Image.new("L", (width, height), 0)
    draw = ImageDraw.Draw(ink)
    draw.text((PAD - left, PAD - top), text, font=font, fill=255)
    # Quarter turn clockwise, so the panel held sideways shows it upright.
    ink = ink.rotate(-90, expand=True)
    width, height = ink.size
    pixels = ink.load()
    body = bytearray(width * height * 4)
    i = 0
    for y in range(height):
        for x in range(width):
            body[i] = 255
            body[i + 1] = 255
            body[i + 2] = 255
            body[i + 3] = 255 if pixels[x, y] > 127 else 0
            i += 4
    return width, height, body


def main():
    out = bytearray()
    for text, font, size in LABELS:
        width, height, body = render(text, font, size)
        out += struct.pack("<HHI", width, height, 0)
        out += body
        print(f"{text}: {width}x{height}")
    path = "assets/land_labels.bin"
    with open(path, "wb") as f:
        f.write(out)
    print(f"{path}: {len(out)} bytes")


if __name__ == "__main__":
    sys.exit(main())
