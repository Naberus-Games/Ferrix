"""Bake one Latin-1 TrueType face. Requires fontdf 0.1.0 with --features cli."""
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

target = Path(__file__).resolve().parents[1] / "crates/ferrix_ui/fonts"
with tempfile.TemporaryDirectory() as tmp:
    base = Path(tmp) / "font"
    subprocess.run(["fontdf", "-f", sys.argv[1], "-o", base, "--charset", "latin1",
                    "--range", "6", "--em-size", "48", "--max-size", "1024"], check=True)
    data = json.loads(base.with_suffix(".json").read_text())
    page, = data["atlas"]["pages"]
    w, h = page["width"], page["height"]
    if (w, h) != (1024, 1024):
        raise ValueError("Expected a single 1024-square atlas")
    glyphs = {c: g for g in data["glyphs"] for c in g["codepoints"]}
    codes = {g["glyph_id"]: c for c, g in glyphs.items() if c < 256}
    metrics = bytearray()
    for c in range(256):
        g = glyphs.get(c, glyphs[63])
        p, a = g["plane_bounds"], g["atlas_bounds"]
        # fontdf writes top-down rows, with the first row at atlas 'bottom'.
        metrics += struct.pack("<9f", g["advance"], p["left"], -p["top"],
                               p["right"] - p["left"], p["top"] - p["bottom"],
                               a["left"]/w, a["bottom"]/h, a["right"]/w, a["top"]/h)
    pairs = sorted((codes[k["first"]], codes[k["second"]], k["advance"])
                   for k in data["kerning"] if k["first"] in codes and k["second"] in codes)
    for pair in pairs:
        metrics += struct.pack("<BBf", *pair)
    (target / "font.bin").write_bytes(metrics)
    (target / "font.png").write_bytes((base.parent / page["image"]).read_bytes())
