#!/usr/bin/env python3
"""Draws the app's install icons (pwa/public/icon-*.png) from the aui tokens:
the accent colour behind a ring in the background colour. Deterministic; the
standard library only."""
import json
import os
import pathlib
import struct
import sys
import zlib

HERE = pathlib.Path(__file__).resolve().parent.parent
SOURCE = pathlib.Path(os.environ.get("AUI_SOURCE_DIR", str(pathlib.Path.home() / "Projects" / "agentic-ui"))) / "design" / "tokens" / "tokens.json"


def rgb(hex_colour: str) -> tuple[int, int, int]:
    h = hex_colour.lstrip("#")
    return int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16)


def png(size: int, fill: tuple, ink: tuple, ring_scale: float) -> bytes:
    c = (size - 1) / 2
    outer, inner = size * 0.30 * ring_scale, size * 0.19 * ring_scale
    rows = bytearray()
    for y in range(size):
        rows.append(0)
        for x in range(size):
            d = ((x - c) ** 2 + (y - c) ** 2) ** 0.5
            # One pixel of anti-aliasing on each edge of the ring.
            a = max(0.0, min(1.0, outer - d + 0.5)) * max(0.0, min(1.0, d - inner + 0.5))
            rows += bytes(round(f * (1 - a) + i * a) for f, i in zip(fill, ink))

    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(bytes(rows), 9)) + chunk(b"IEND", b"")


ICONS = (("icon-192.png", 192, 1.0), ("icon-512.png", 512, 1.0), ("icon-maskable-512.png", 512, 0.8))


def main() -> int:
    """Writes the icons; with `--check`, writes nothing and fails when a
    committed icon is missing or differs from what the tokens draw (a fresh
    clone builds from the committed ones, so they must stay in step)."""
    out = HERE / "pwa" / "public"
    check = "--check" in sys.argv
    if check:
        missing = [name for name, _, _ in ICONS if not (out / name).exists()]
        for name in missing:
            print(f"icons: pwa/public/{name} is missing; run npm run tokens and commit it")
        if missing:
            return 1
    if not SOURCE.exists():
        print("icons: no aui token source; set AUI_SOURCE_DIR")
        return 0 if check else 1
    tokens = json.loads(SOURCE.read_text())
    fill, ink = rgb(tokens["light"]["accent"]), rgb(tokens["light"]["surface-1"])
    out.mkdir(parents=True, exist_ok=True)
    stale = []
    for name, size, scale in ICONS:
        drawn = png(size, fill, ink, scale)
        if check:
            if (out / name).read_bytes() != drawn:
                stale.append(name)
                print(f"icons: pwa/public/{name} is stale; run npm run tokens")
        else:
            (out / name).write_bytes(drawn)
            print(f"icons: wrote pwa/public/{name}")
    return 1 if stale else 0


if __name__ == "__main__":
    sys.exit(main())
