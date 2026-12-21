import os
from pathlib import Path
import struct
import tempfile
import unittest
from zipfile import ZipFile

from bundle_assets import bundle


class BundleTest(unittest.TestCase):
    def test_only_current_outputs_and_no_sources(self):
        with tempfile.TemporaryDirectory() as temp:
            previous = Path.cwd()
            try:
                os.chdir(temp)
                source = Path("assets/hero")
                cache = Path(".ferrix_cache/cooked") / source
                source.mkdir(parents=True)
                cache.mkdir(parents=True)
                for name in ("actor.blend", "actor.blend1", "notes.txt"):
                    (source / name).write_bytes(b"raw")
                glb = cache / "actor.glb"
                glb.write_bytes(struct.pack("<4sII", b"glTF", 2, 12))
                (cache / "deleted.glb").write_bytes(b"unused")
                (cache / "backup.blend").write_bytes(b"raw")
                output = Path("dist/assets.zip")
                bundle(Path("assets"), output)
                with ZipFile(output) as z:
                    self.assertEqual(z.namelist(), ["assets/hero/actor.glb"])
                before = output.read_bytes()
                glb.write_bytes(b"BLENDER")
                with self.assertRaises(ValueError):
                    bundle(source, output)
                self.assertEqual(output.read_bytes(), before)
            finally:
                os.chdir(previous)


if __name__ == "__main__":
    unittest.main()
