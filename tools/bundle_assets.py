"""Build a GLB-only distribution archive from a successfully cooked source tree."""

import argparse
from pathlib import Path
import struct
import tempfile
from zipfile import ZipFile


def bundle(root, output):
    workspace = Path.cwd().resolve()
    root = root.resolve()
    root.relative_to(workspace)
    cache = workspace / ".ferrix_cache" / "cooked"
    sources = [root] if root.is_file() else sorted(root.rglob("*"))
    assets = {}
    for source in sources:
        if (
            source.suffix.lower() != ".blend"
            or source.is_symlink()
            or not source.is_file()
        ):
            continue
        relative = source.relative_to(workspace)
        if {".git", "target", ".ferrix_cache"}.intersection(relative.parts):
            continue
        name = relative.with_suffix(".glb")
        glb = cache / name
        if name in assets:
            raise ValueError(f"Conflicting sources for {name}")
        if glb.resolve() != glb or glb.stat().st_mtime_ns < source.stat().st_mtime_ns:
            raise ValueError(f"Recook {relative} before bundling")
        with glb.open("rb") as f:
            if f.read(12) != struct.pack("<4sII", b"glTF", 2, glb.stat().st_size):
                raise ValueError(f"Invalid GLB header in {name}")
        assets[name] = glb
    if not assets:
        raise ValueError("No Blender sources found")
    if output.suffix.lower() != ".zip":
        raise ValueError("Expected a .zip output")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        archive = Path(temp) / "assets.zip"
        with ZipFile(archive, "w") as z:
            for name, glb in assets.items():
                z.write(glb, name.as_posix())
        archive.replace(output)
    print(f"Bundled {len(assets)} cooked assets into {output}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("archive", type=Path)
    args = parser.parse_args()
    bundle(args.source, args.archive)
