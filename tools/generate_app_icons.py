#!/usr/bin/env python3
"""Generate crisp multi-platform app icons (.png, .icns, .ico) for Ferrix apps.

Each app has a distinct silhouette so icons remain unmistakable even under macOS
monochrome / tinted icon themes:
  - ferrix_editor: Faceted 3D isometric cube with a forged 'F' front emblem (Studio / 3D Editor)
  - ferrix_hub:    2x2 modular workspace grid with active forge tile & launch '+' (Project Hub)
  - ferrix_game:   Chamfered hexagonal shield crest with a forged Play prism (Default Game)

Uses only Python stdlib (math, struct, zlib) plus macOS `sips`/`iconutil` when available.
"""

from __future__ import annotations

import math
import shutil
import struct
import subprocess
import tempfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT_DIR = ROOT / "assets" / "icons"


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


def sd_segment(
    px: float, py: float, ax: float, ay: float, bx: float, by: float
) -> float:
    pax, pay = px - ax, py - ay
    bax, bay = bx - ax, by - ay
    h = max(0.0, min(1.0, (pax * bax + pay * bay) / (bax * bax + bay * bay + 1e-12)))
    return math.hypot(pax - bax * h, pay - bay * h)


def sd_hexagon(px: float, py: float, r: float) -> float:
    # Pointy-top regular hexagon SDF centered at origin
    kx, ky, kz = -0.866025404, 0.5, 0.577350269
    ax, ay = abs(px), abs(py)
    dot = 2.0 * min(kx * ax + ky * ay, 0.0)
    ax -= dot * kx
    ay -= dot * ky
    ax -= max(-kz * r, min(kz * r, ax))
    ay -= r
    return math.hypot(ax, ay) * (1.0 if ay > 0.0 else -1.0)


def clamp8(v: float) -> int:
    return max(0, min(255, int(round(v))))


def lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def mix_rgb(
    base: tuple[float, float, float],
    fg: tuple[float, float, float],
    alpha: float,
) -> tuple[float, float, float]:
    return (
        lerp(base[0], fg[0], alpha),
        lerp(base[1], fg[1], alpha),
        lerp(base[2], fg[2], alpha),
    )


# ---------------------------------------------------------------------------
# Emblem evaluators in normalized coordinates u, v in [-1, 1] (centered).
# Return (coverage_0_to_1, shade_0_to_1) where shade modulates lighting/tone
# between dark facet (0.0), mid tone (0.55), and bright highlight (1.0).
# ---------------------------------------------------------------------------

# 1. FERRIX EDITOR: Isometric 3D Forge Cube with clean architectural 'F' right face
EDITOR_TOP_FACE = [
    (0.0, -0.66),
    (0.58, -0.34),
    (0.0, -0.02),
    (-0.58, -0.34),
]
EDITOR_LEFT_FACE = [
    (-0.58, -0.25),
    (-0.05, 0.04),
    (-0.05, 0.66),
    (-0.58, 0.36),
]
# Crisp viewport diamond inset on the top face
EDITOR_TOP_INSET = [
    (0.0, -0.49),
    (0.30, -0.34),
    (0.0, -0.19),
    (-0.30, -0.34),
]


def _iso_right(s: float, t: float) -> tuple[float, float]:
    # Map local right-face coordinates (s: 0..1 left->right, t: 0..1 top->bottom)
    # onto the isometric plane matching EDITOR_TOP_FACE and EDITOR_LEFT_FACE.
    ox, oy = 0.05, 0.04
    rx, ry = 0.53, -0.29
    dx, dy = 0.0, 0.62
    return (ox + s * rx + t * dx, oy + s * ry + t * dy)


def _iso_right_rect(s0: float, t0: float, s1: float, t1: float) -> list[tuple[float, float]]:
    return [
        _iso_right(s0, t0),
        _iso_right(s1, t0),
        _iso_right(s1, t1),
        _iso_right(s0, t1),
    ]


# Clean, well-proportioned uppercase 'F' projected cleanly onto the isometric right face
EDITOR_F_STEM = _iso_right_rect(0.0, 0.0, 0.32, 1.0)
EDITOR_F_TOP = _iso_right_rect(0.0, 0.0, 1.0, 0.24)
EDITOR_F_MID = _iso_right_rect(0.0, 0.40, 0.80, 0.62)


def sample_editor(u: float, v: float) -> tuple[float, float]:
    # Bright top diamond facet with subtle recessed inner viewport diamond
    if point_in_poly(u, v, EDITOR_TOP_FACE):
        if point_in_poly(u, v, EDITOR_TOP_INSET):
            return (0.35, 0.35)
        return (1.0, 0.98)
    # Left solid structural face with subtle vertical forge rib
    if point_in_poly(u, v, EDITOR_LEFT_FACE):
        rib = 0.08 if -0.36 < u < -0.24 else 0.0
        return (1.0, 0.42 + rib)
    # Right face formed directly by a crisp, open architectural 'F'
    if (
        point_in_poly(u, v, EDITOR_F_STEM)
        or point_in_poly(u, v, EDITOR_F_TOP)
        or point_in_poly(u, v, EDITOR_F_MID)
    ):
        return (1.0, 0.80)
    return (0.0, 0.0)


# 2. FERRIX HUB: 2x2 Modular Project Grid (3 distinct tiles + launch '+' tile)
def sample_hub(u: float, v: float) -> tuple[float, float]:
    # Four rounded project tiles at (+/- 0.31, +/- 0.31), half-size 0.24, radius 0.085
    # Top-left: Hero highlighted solid tile with inner diamond notch
    d_tl = sd_rounded_box(u + 0.31, v + 0.31, 0.24, 0.24, 0.085)
    if d_tl <= 0.0:
        inner = abs(u + 0.31) + abs(v + 0.31)
        if inner < 0.095:
            return (0.0, 0.0)
        return (1.0, 0.96)

    # Top-right: Solid secondary project tile
    d_tr = sd_rounded_box(u - 0.31, v + 0.31, 0.24, 0.24, 0.085)
    if d_tr <= 0.0:
        return (1.0, 0.62)

    # Bottom-left: Outlined project card frame (distinct hollow tile)
    d_bl = sd_rounded_box(u + 0.31, v - 0.31, 0.24, 0.24, 0.085)
    if -0.075 <= d_bl <= 0.0:
        return (1.0, 0.72)

    # Bottom-right: Crisp '+' launcher/new-project emblem (no box border, pure silhouette contrast)
    bar_h = sd_rounded_box(u - 0.31, v - 0.31, 0.21, 0.062, 0.03)
    bar_v = sd_rounded_box(u - 0.31, v - 0.31, 0.062, 0.21, 0.03)
    if min(bar_h, bar_v) <= 0.0:
        return (1.0, 0.92)

    return (0.0, 0.0)


# 3. FERRIX GAME: Faceted Hexagonal Shield Ring + Forged Split Play Prism
GAME_PLAY_TOP = [
    (-0.18, -0.34),
    (0.37, 0.0),
    (-0.18, 0.0),
]
GAME_PLAY_BOT = [
    (-0.18, 0.035),
    (0.32, 0.035),
    (-0.18, 0.34),
]


def sample_game(u: float, v: float) -> tuple[float, float]:
    # Outer crisp hexagonal shield ring (flat-sided chamfered crest)
    d_hex = sd_hexagon(u, v, 0.62)
    if -0.105 <= d_hex <= 0.0:
        # Bright upper bevel, deeper lower bevel for dimensional silhouette
        shade = 0.80 if v < 0.0 else 0.46
        return (1.0, shade)

    # Forged split Play prism centered inside the crest
    if point_in_poly(u, v, GAME_PLAY_TOP):
        return (1.0, 0.98)
    if point_in_poly(u, v, GAME_PLAY_BOT):
        return (1.0, 0.66)
    return (0.0, 0.0)


VARIANTS = [
    (
        "ferrix_editor",
        sample_editor,
        (125, 211, 252),  # highlight sky
        (37, 99, 235),  # deep cobalt
        (20, 26, 40),  # bg top
        (10, 13, 20),  # bg bot
    ),
    (
        "ferrix_hub",
        sample_hub,
        (196, 181, 253),  # highlight lavender
        (109, 40, 217),  # deep violet
        (26, 20, 42),  # bg top
        (12, 10, 22),  # bg bot
    ),
    (
        "ferrix_game",
        sample_game,
        (110, 231, 183),  # highlight mint
        (5, 150, 105),  # deep emerald
        (15, 32, 30),  # bg top
        (8, 16, 17),  # bg bot
    ),
]


def render_icon(
    size: int,
    sampler,
    accent_hi: tuple[int, int, int],
    accent_lo: tuple[int, int, int],
    bg_top: tuple[int, int, int],
    bg_bot: tuple[int, int, int],
    monochrome: bool = False,
) -> bytes:
    buf = bytearray(size * size * 4)
    half = size * 0.5
    box_half = size * 0.435
    corner_r = size * 0.195
    border_w = max(1.5, size * 0.018)
    aa = 1.25
    # 4x4 supersampling for razor-sharp facets and curves
    offsets = (-0.375, -0.125, 0.125, 0.375)
    inv_samples = 1.0 / (len(offsets) * len(offsets))

    if monochrome:
        accent_hi = (242, 244, 248)
        accent_lo = (165, 172, 184)
        bg_top = (36, 38, 44)
        bg_bot = (20, 22, 26)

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

            glow = max(0.0, 1.0 - math.hypot(nx - 0.32, ny - 0.22) * 1.45)
            r = lerp(bg_top[0], bg_bot[0], ny) + glow * accent_hi[0] * 0.16
            g = lerp(bg_top[1], bg_bot[1], ny) + glow * accent_hi[1] * 0.16
            b = lerp(bg_top[2], bg_bot[2], ny) + glow * accent_hi[2] * 0.16

            # Subtle inner rim highlight
            if -border_w - aa < d < 0.0:
                ring_t = max(0.0, min(1.0, (d + border_w + aa) / (border_w + aa)))
                rim = (
                    lerp(accent_hi[0], accent_lo[0], ny),
                    lerp(accent_hi[1], accent_lo[1], ny),
                    lerp(accent_hi[2], accent_lo[2], ny),
                )
                r, g, b = mix_rgb((r, g, b), rim, 0.32 * ring_t)

            cov_acc = 0.0
            shade_acc = 0.0
            for sy in offsets:
                v = ((y + 0.5 + sy) / size - 0.5) / 0.36
                for sx in offsets:
                    u = ((x + 0.5 + sx) / size - 0.5) / 0.36
                    c, sh = sampler(u, v)
                    if c > 0.0:
                        cov_acc += c
                        shade_acc += sh * c

            if cov_acc > 0.0:
                cov = min(1.0, cov_acc * inv_samples)
                shade = max(0.0, min(1.0, shade_acc / cov_acc))
                fg = (
                    lerp(accent_lo[0], accent_hi[0], shade),
                    lerp(accent_lo[1], accent_hi[1], shade),
                    lerp(accent_lo[2], accent_hi[2], shade),
                )
                r, g, b = mix_rgb((r, g, b), fg, cov)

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
    for stem, sampler, hi, lo, bt, bb in VARIANTS:
        rgba_512 = render_icon(512, sampler, hi, lo, bt, bb)
        png_512_bytes = encode_png(512, 512, rgba_512)
        png_path = OUT_DIR / f"{stem}.png"
        png_path.write_bytes(png_512_bytes)

        ico_frames = []
        for sz in (32, 64, 128, 256):
            rgba = render_icon(sz, sampler, hi, lo, bt, bb)
            ico_frames.append((sz, encode_png(sz, sz, rgba)))
        write_ico(OUT_DIR / f"{stem}.ico", ico_frames)

        build_icns(png_path, OUT_DIR / f"{stem}.icns")
        print(f"Generated {stem}.png / .ico / .icns")


if __name__ == "__main__":
    main()
