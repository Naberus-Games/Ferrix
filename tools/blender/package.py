"""Build the Ferrix Blender 5.0 add-on archive for Install from Disk."""

from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

root = Path(__file__).resolve().parent
out = root.parents[1] / "target" / "ferrix_blender.zip"
out.parent.mkdir(exist_ok=True)
FILES = [
    "__init__.py",
    "server.py",
    "props.py",
    "exporter.py",
    "validators.py",
    "ui.py",
    "actions.py",
    "tools.json",
    "blender_manifest.toml",
]
with ZipFile(out, "w", ZIP_DEFLATED) as z:
    for name in FILES:
        src = root / "ferrix_blender" / name
        if not src.is_file():
            raise FileNotFoundError(f"Missing add-on file: {src}")
        z.write(src, "ferrix_blender/" + name)
print(out)
