#!/usr/bin/env python3
"""Creates the icons of the desktop app (app icon and menu bar icon) without extra packages."""
import struct
import sys
import zlib
from pathlib import Path


def png_bytes(size, pixel):
    """Encodes an RGBA PNG in memory. `pixel(x, y)` returns (r, g, b, a) with values from 0 to 1."""
    rows = bytearray()
    for y in range(size):
        rows.append(0)
        for x in range(size):
            rows.extend(int(round(max(0.0, min(1.0, c)) * 255)) for c in pixel(x, y))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    head = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(bytes(rows), 9)) + chunk(b"IEND", b"")


def png(path, size, pixel):
    """Writes an RGBA PNG file."""
    path.write_bytes(png_bytes(size, pixel))


def ico(path, sizes, make_image):
    """Writes a multi-size Windows ICO file embedding PNG frames."""
    frames = [(size, png_bytes(*make_image(size))) for size in sizes]
    header = struct.pack("<HHH", 0, 1, len(frames))
    offset = 6 + 16 * len(frames)
    entries = bytearray()
    payload = bytearray()
    for size, data in frames:
        dim = 0 if size >= 256 else size
        entries.extend(struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset))
        payload.extend(data)
        offset += len(data)
    path.write_bytes(header + bytes(entries) + bytes(payload))


def coverage(x, y, inside, samples=3):
    """Share of the pixel that lies inside the shape (for smooth edges)."""
    hits = sum(inside(x + (i + 0.5) / samples, y + (j + 0.5) / samples) for i in range(samples) for j in range(samples))
    return hits / (samples * samples)


def ring(cx, cy, outer, inner):
    return lambda px, py: inner * inner <= (px - cx) ** 2 + (py - cy) ** 2 <= outer * outer


def rounded(size, radius):
    def inside(px, py):
        dx = max(radius - px, px - (size - radius), 0)
        dy = max(radius - py, py - (size - radius), 0)
        return dx * dx + dy * dy <= radius * radius

    return inside


def app_icon(size=512):
    square, circle = rounded(size, size * 0.22), ring(size / 2, size / 2, size * 0.29, size * 0.165)
    accent = (0x4F / 255, 0x46 / 255, 0xE5 / 255)

    def pixel(x, y):
        back, front = coverage(x, y, square), coverage(x, y, circle)
        return tuple(c + (1 - c) * front for c in accent) + (back,)

    return size, pixel


def tray_icon(size=44):
    circle = ring(size / 2, size / 2, size * 0.36, size * 0.2)
    # Black with alpha. macOS colors such template icons itself to match the menu bar.
    return size, lambda x, y: (0, 0, 0, coverage(x, y, circle))


if __name__ == "__main__":
    out = Path(sys.argv[1] if len(sys.argv) > 1 else "app/icons")
    out.mkdir(parents=True, exist_ok=True)
    png(out / "icon.png", *app_icon())
    ico(out / "icon.ico", [16, 32, 48, 64, 128, 256], app_icon)
    png(out / "tray.png", *tray_icon())
    print("Wrote icons to", out)
