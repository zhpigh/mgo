#!/usr/bin/env python3
"""Generate the deterministic placeholder application icon used by the Tauri shell.

`tauri-build` embeds `apps/tauri/icons/icon.png` into the compiled binary, so the
file must exist even though this spike never ships an installer. The PNG is
written here with the standard library only (zlib + struct) so the asset is
byte-for-byte reproducible and no image toolchain is required.

Usage:
    python3 -I tools/make_app_icon.py [output.png]
"""
from __future__ import annotations

import struct
import sys
import zlib
from pathlib import Path

SIZE = 512
BACKGROUND = (17, 24, 39, 255)
FOREGROUND = (147, 180, 255, 255)
DEFAULT_OUTPUT = Path("apps/tauri/icons/icon.png")


def chunk(kind: bytes, payload: bytes) -> bytes:
    return (
        struct.pack(">I", len(payload))
        + kind
        + payload
        + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF)
    )


def pixel(x: int, y: int) -> tuple[int, int, int, int]:
    """A rounded-square glyph on a dark field; identical on every platform."""
    inset = SIZE // 8
    left, top, right, bottom = inset, inset, SIZE - inset, SIZE - inset
    if not (left <= x < right and top <= y < bottom):
        return BACKGROUND
    radius = SIZE // 6
    near_left = x < left + radius
    near_right = x >= right - radius
    near_top = y < top + radius
    near_bottom = y >= bottom - radius
    if (near_left or near_right) and (near_top or near_bottom):
        center_x = left + radius if near_left else right - 1 - radius
        center_y = top + radius if near_top else bottom - 1 - radius
        if (x - center_x) ** 2 + (y - center_y) ** 2 > radius**2:
            return BACKGROUND
    band_top = SIZE // 3
    band_bottom = SIZE * 2 // 3
    if band_top <= y < band_bottom and (SIZE // 3) <= x < (SIZE * 2 // 3):
        return FOREGROUND
    return BACKGROUND


def build_png() -> bytes:
    header = struct.pack(">IIBBBBB", SIZE, SIZE, 8, 6, 0, 0, 0)
    raw = bytearray()
    for y in range(SIZE):
        raw.append(0)  # filter type 0 (None)
        for x in range(SIZE):
            raw.extend(pixel(x, y))
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def main() -> int:
    output = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_OUTPUT
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(build_png())
    print(f"wrote {output} ({output.stat().st_size} bytes, {SIZE}x{SIZE} RGBA)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
