#!/usr/bin/env python3
"""Synthesise a desktop-like 1568x882 JPEG of roughly 100 kB (the size a screenshot result has
in the OSWorld runs) without touching the real screen. Needs only the stdlib and macOS `sips`.

    python3 make_image.py screenshot.jpg [quality]
"""
import random
import subprocess
import sys
import tempfile
from pathlib import Path

W, H = 1568, 882


def render() -> bytearray:
    rng = random.Random(7)
    px = bytearray(W * H * 3)

    def rect(x0, y0, x1, y1, rgb):
        row = bytes(rgb) * (x1 - x0)
        for y in range(max(0, y0), min(H, y1)):
            i = (y * W + x0) * 3
            px[i:i + len(row)] = row

    # Wallpaper gradient.
    for y in range(H):
        c = (40 + y * 60 // H, 30 + y * 40 // H, 90 + y * 80 // H)
        rect(0, y, W, y + 1, c)
    rect(0, 0, W, 28, (30, 30, 30))                       # top bar
    for x in range(10, W - 200, 90):                      # top bar labels
        rect(x, 9, x + rng.randint(30, 70), 19, (220, 220, 220))
    # Windows with title bars, toolbars and "text" lines.
    for wx, wy, ww, wh in [(60, 60, 900, 760), (700, 140, 820, 640)]:
        rect(wx, wy, wx + ww, wy + wh, (250, 250, 250))
        rect(wx, wy, wx + ww, wy + 36, (225, 225, 228))
        for bx in range(wx + 12, wx + ww - 40, 34):
            rect(bx, wy + 44, bx + 24, wy + 68, (rng.randint(80, 200),) * 3)
        y = wy + 90
        while y < wy + wh - 20:
            x = wx + 20
            while x < wx + ww - 60:
                n = rng.randint(3, 12) * 9
                for gx in range(x, min(x + n, wx + ww - 20), 9):   # glyph-ish blocks
                    rect(gx, y + rng.choice((0, 2)), gx + 6, y + 11, (40, 40, 60))
                x += n + 12
            y += 30
    rect(0, H - 44, W, H, (20, 20, 24))                   # dock
    for x in range(W // 2 - 300, W // 2 + 300, 60):
        rect(x, H - 38, x + 44, H - 6, (rng.randint(50, 255), rng.randint(50, 255), rng.randint(50, 255)))
    return px


def main() -> None:
    out = Path(sys.argv[1] if len(sys.argv) > 1 else "screenshot.jpg")
    quality = sys.argv[2] if len(sys.argv) > 2 else "12"
    with tempfile.TemporaryDirectory() as tmp:
        ppm = Path(tmp) / "img.ppm"
        ppm.write_bytes(b"P6 %d %d 255\n" % (W, H) + bytes(render()))
        bmp = Path(tmp) / "img.bmp"
        subprocess.run(["sips", "-s", "format", "bmp", str(ppm), "--out", str(bmp)],
                       check=True, capture_output=True)
        subprocess.run(["sips", "-s", "format", "jpeg", "-s", "formatOptions", quality, str(bmp),
                        "--out", str(out)], check=True, capture_output=True)
    print(out, out.stat().st_size, "bytes")


if __name__ == "__main__":
    main()
