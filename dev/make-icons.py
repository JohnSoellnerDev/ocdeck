#!/usr/bin/env python3
"""Erzeugt die Icons der Fenster-Hülle ohne Zusatzpakete: App-Icon und Menüleisten-Icon."""
import struct
import sys
import zlib
from pathlib import Path


def png(path, size, pixel):
    """Schreibt ein RGBA-PNG; `pixel(x, y)` liefert (r, g, b, a) mit Werten von 0 bis 1."""
    rows = bytearray()
    for y in range(size):
        rows.append(0)
        for x in range(size):
            rows.extend(int(round(max(0.0, min(1.0, c)) * 255)) for c in pixel(x, y))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    head = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(bytes(rows), 9)) + chunk(b"IEND", b""))


def coverage(x, y, inside, samples=3):
    """Anteil des Pixels, der in der Form liegt (für glatte Kanten)."""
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
    # Schwarz mit Deckkraft: macOS färbt solche Vorlagen-Icons selbst passend zur Menüleiste.
    return size, lambda x, y: (0, 0, 0, coverage(x, y, circle))


if __name__ == "__main__":
    out = Path(sys.argv[1] if len(sys.argv) > 1 else "app/icons")
    out.mkdir(parents=True, exist_ok=True)
    png(out / "icon.png", *app_icon())
    png(out / "tray.png", *tray_icon())
    print("Icons geschrieben nach", out)
