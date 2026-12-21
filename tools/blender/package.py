"""Build a Blender legacy add-on archive for Install from Disk."""

from pathlib import Path
from zipfile import ZipFile, ZIP_DEFLATED

root = Path(__file__).resolve().parent
out = root.parents[1] / "target" / "ferrix_blender.zip"
out.parent.mkdir(exist_ok=True)
with ZipFile(out, "w", ZIP_DEFLATED) as z:
    for name in ["__init__.py", "actions.py", "tools.json"]:
        z.write(root / "ferrix_blender" / name, "ferrix_blender/" + name)
print(out)
