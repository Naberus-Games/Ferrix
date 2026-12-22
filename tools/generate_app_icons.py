#!/usr/bin/env python3
"""Generate crisp multi-platform app icons (.png, .icns, .ico) for Ferrix apps.

Uses only Python stdlib (math, struct, zlib) plus macOS `sips`/`iconutil` when available.
Produces:
  - assets/icons/ferrix_editor.{png,icns,ico}
  - assets/icons/ferrix_hub.{png,icns,ico}
  - assets/icons/ferrix_game.{png,icns,ico}
"""

from __future__ import annotations

import math
import os
import shutil
import struct
import subprocess
import tempfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT_DIR = ROOT / "assets" / "icons"

# Each icon: (filename_stem, accent_top_rgb, accent_bot_rgb, bg_top_rgb, bg_bot_rgb)
VARIANTS = [
    ("ferrix_editor", (56, 189, 248), (37, 99, 235), (22, 26, 36), (11, 13, 18)),
    ("ferrix_hub", (167, 139, 250), (99, 102, 241), (24, 22, 38), (12, 11, 20)),
    ("ferrix_game", (52, 211, 153), (14, 165, 233), (18, 30, 32), (10, 16, 18)),
]


def png_chunk(chunk_type: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(chunk_type + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + chunk_type + data + struct.pack(">I", crc)


def encode_png(width: int, height: int, rgba: bytes) -> bytes:
    raw = bytearray()
    stride = width * 4
    for y in range(height):
        raw.append(0)  # filter type None
        raw.extend(rgba[y * stride : (y + 1) * stride])
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + png_chunk(b"IHDR", ihdr)
        + png_chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + png_chunk(b"IEND", b"")
    )


def point_in_poly(px: float, py: float, poly: list[tuple[float, float]]) -> bool:
    inside = False
    j = len(poly) - 1
    for i in range(len(poly)):
        xi, yi = poly[i]
        xj, yj = poly[j]
        if ((yi > py) != (yj > py)) and (
            px < (xj - xi) * (py - yi) / (yj - yi + 1e-12) + xi
        ):
            inside = not inside
        j = i
    return inside


def sd_rounded_box(px: float, py: float, bx: float, by: float, r: float) -> float:
    qx = abs(px) - bx + r
    qy = abs(py) - by + r
    return math.hypot(max(qx, 0.0), max(qy, 0.0)) + min(max(qx, qy), 0.0) - r


def clamp8(v: float) -> int:
    return max(0, min(255, int(round(v))))


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def render_icon(
    size: int,
    accent_top: tuple[int, int, int],
    accent_bot: tuple[int, int, int],
    bg_top: tuple[int, int, int],
    bg_bot: tuple[int, int, int],
) -> bytes:
    # Ferrix geometric F emblem in normalized [0, 24] SVG coordinates, centered in [0, 1]
    # Top bar: (4.5, 5.2) -> (20.2, 5.2) -> (17.5, 8.8) -> (8.2, 8.8) -> (4.5, 5.2)
    # Mid + stem: (7.4, 11.1) -> (17.2, 11.1) -> (14.6, 14.5) -> (10.7, 14.5) -> (10.7, 19.6) -> (7.4, 17.0)
    poly_top = [(4.4, 5.0), (20.2, 5.0), (17.4, 8.8), (8.2, 8.8)]
    poly_stem = [
        (7.4, 10.9),
        (17.4, 10.9),
        (14.7, 14.5),
        (11.1, 14.5),
        (11.1, 19.6),
        (7.4, 16.8),
    ]

    buf = bytearray(size * size * 4)
    half = size * 0.5
    box_half = size * 0.43
    corner_r = size * 0.195
    border_w = max(1.5, size * 0.018)
    aa = 1.25

    for y in range(size):
        ny = (y + 0.5) / size
        cy = (y + 0.5) - half
        for x in range(size):
            nx = (x + 0.5) / size
            cx = (x + 0.5) - half
            d = sd_rounded_box(cx, cy, box_half, box_half, corner_r)
            if d > aa:
                continue
            alpha = max(0.0, min(1.0, (aa - d) / (2.0 * aa)))

            # Subtle radial top-left studio glow + vertical gradient
            glow = max(0.0, 1.0 - math.hypot(nx - 0.32, ny - 0.24) * 1.45)
            r = lerp(bg_top[0], bg_bot[0], ny) + glow * accent_top[0] * 0.22
            g = lerp(bg_top[1], bg_bot[1], ny) + glow * accent_top[1] * 0.22
            b = lerp(bg_top[2], bg_bot[2], ny) + glow * accent_top[2] * 0.22

            # Crisp metallic inner border ring
            if -border_w - aa < d < 0.0:
                ring_t = max(0.0, min(1.0, (d + border_w + aa) / (border_w + aa)))
                br = lerp(accent_top[0], accent_bot[0], ny)
                bg_c = lerp(accent_top[1], accent_bot[1], ny)
                bb = lerp(accent_top[2], accent_bot[2], ny)
                mix = 0.38 * ring_t
                r = lerp(r, br, mix)
                g = lerp(g, bg_c, mix)
                b = lerp(b, bb, mix)

            # 2x2 supersampling for the geometric F emblem
            hits = 0
            for sy in (-0.25, 0.25):
                for sx in (-0.25, 0.25):
                    u = ((x + 0.5 + sx) / size - 0.14) / 0.72 * 24.0
                    v = ((y + 0.5 + sy) / size - 0.14) / 0.72 * 24.0
                    if point_in_poly(u, v, poly_top) or point_in_poly(u, v, poly_stem):
                        hits += 1
            if hits > 0:
                cov = hits * 0.25
                grad_t = max(0.0, min(1.0, (ny - 0.22) / 0.58))
                fr = lerp(accent_top[0], accent_bot[0], grad_t)
                fg = lerp(accent_top[1], accent_bot[1], grad_t)
                fb = lerp(accent_top[2], accent_bot[2], grad_t)
                r = lerp(r, fr, cov)
                g = lerp(g, fg, cov)
                b = lerp(b, fb, cov)

            idx = (y * size + x) * 4
            buf[idx] = clamp8(r)
            buf[idx + 1] = clamp8(g)
            buf[idx + 2] = clamp8(b)
            buf[idx + 3] = clamp8(alpha * 255.0)
    return bytes(buf)


def write_ico(path: Path, png_frames: list[tuple[int, bytes]]) -> None:
    count = len(png_frames)
    header = struct.pack("<HHH", 0, 1, count)
    offset = 6 + count * 16
    entries = bytearray()
    payload = bytearray()
    for sz, data in png_frames:
        dim = 0 if sz >= 256 else sz
        entries.extend(
            struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
        )
        payload.extend(data)
        offset += len(data)
    path.write_bytes(header + bytes(entries) + bytes(payload))


def build_icns(png_512: Path, out_icns: Path) -> None:
    if not (shutil.which("iconutil") and shutil.which("sips")):
        return
    with tempfile.TemporaryDirectory() as td:
        iconset = Path(td) / "AppIcon.iconset"
        iconset.mkdir()
        specs = [
            ("icon_16x16.png", 16),
            ("icon_16x16@2x.png", 32),
            ("icon_32x32.png", 32),
            ("icon_32x32@2x.png", 64),
            ("icon_128x128.png", 128),
            ("icon_128x128@2x.png", 256),
            ("icon_256x256.png", 256),
            ("icon_256x256@2x.png", 512),
            ("icon_512x512.png", 512),
        ]
        for name, px in specs:
            dst = iconset / name
            subprocess.run(
                ["sips", "-z", str(px), str(px), str(png_512), "--out", str(dst)],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        subprocess.run(
            ["iconutil", "-c", "icns", str(iconset), "-o", str(out_icns)],
            check=True,
        )


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    for stem, at, ab, bt, bb in VARIANTS:
        rgba_512 = render_icon(512, at, ab, bt, bb)
        png_512_bytes = encode_png(512, 512, rgba_512)
        png_path = OUT_DIR / f"{stem}.png"
        png_path.write_bytes(png_512_bytes)

        # Build multi-size Windows .ico (32, 64, 128, 256)
        ico_frames = []
        for sz in (32, 64, 128, 256):
            rgba = render_icon(sz, at, ab, bt, bb)
            ico_frames.append((sz, encode_png(sz, sz, rgba)))
        write_ico(OUT_DIR / f"{stem}.ico", ico_frames)

        # Build macOS .icns
        build_icns(png_path, OUT_DIR / f"{stem}.icns")
        print(f"Generated {stem}.png / .ico / .icns")


if __name__ == "__main__":
    main()
