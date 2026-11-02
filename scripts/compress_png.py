#!/usr/bin/env python3
"""Reduce screenshots to 256-colour PNGs in place (as docs/evidence/p8 did).

    python3 scripts/compress_png.py docs/images/readme

Needs Pillow. Uses libimagequant when Pillow was built with it, else
Pillow's own quantizer. Files that would grow are left as they are.
"""

from __future__ import annotations

import io
import sys
from pathlib import Path

from PIL import Image, features


def method() -> int:
    q = getattr(Image, "Quantize", None)
    if features.check_feature("libimagequant"):
        return q.LIBIMAGEQUANT if q else Image.LIBIMAGEQUANT
    return q.FASTOCTREE if q else Image.FASTOCTREE


def compress(path: Path) -> tuple[int, int]:
    before = path.stat().st_size
    img = Image.open(path)
    if img.mode == "P":
        return before, before
    rgb = img.convert("RGB")
    out = io.BytesIO()
    rgb.quantize(colors=256, method=method(), dither=Image.Dither.NONE if hasattr(Image, "Dither") else Image.NONE).save(
        out, format="PNG", optimize=True)
    data = out.getvalue()
    if len(data) < before:
        path.write_bytes(data)
        return before, len(data)
    return before, before


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    total_before = total_after = 0
    for p in sorted(Path(sys.argv[1]).glob("*.png")):
        b, a = compress(p)
        total_before += b
        total_after += a
        print(f"{p.name}: {b // 1024} KB -> {a // 1024} KB")
    print(f"total: {total_before // 1024} KB -> {total_after // 1024} KB")
    return 0


if __name__ == "__main__":
    sys.exit(main())
