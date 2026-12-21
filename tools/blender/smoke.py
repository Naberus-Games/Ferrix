"""Test the zip with an isolated Blender profile and an actual stdio client."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import sys

root = Path(__file__).resolve().parent


def inside():
    import bpy

    home = Path(os.environ["FERRIX_TEST_HOME"])
    assert (home / "ferrix-smoke").read_text() == "isolated"
    archive = root.parents[1] / "target" / "ferrix_blender.zip"
    bpy.ops.preferences.addon_install(filepath=str(archive), overwrite=False)
    bpy.ops.preferences.addon_enable(module="ferrix_blender")
    import ferrix_blender as addon

    assert home in Path(addon.__file__).parents
    bpy.ops.wm.save_as_mainfile(filepath=str(home / "test.blend"))
    bpy.ops.ferrix.toggle_mcp()
    end = time.monotonic() + 90

    def finish():
        if not (home / "done").exists() and time.monotonic() < end:
            return 0.1
        bpy.ops.ferrix.toggle_mcp()
        assert not addon.SESSION.exists()
        img = bpy.data.images["Ferrix AO"]
        assert img.packed_file and img.use_fake_user
        obj = bpy.data.objects["Block"]
        assert abs(obj.data.shape_keys.key_blocks["mouthSmileLeft"].value - 0.5) < 0.01
        assert bpy.data.objects["ring"].modifiers[0].node_group
        assert bpy.context.view_layer.objects.active.name == "Cube"
        (home / "passed").touch()
        if not bpy.app.background:
            bpy.context.preferences.view.show_splash = False
            bpy.ops.wm.quit_blender()

    if bpy.app.background:
        while not (home / "done").exists() and time.monotonic() < end:
            addon.tick()
            time.sleep(0.01)
        finish()
    else:
        bpy.app.timers.register(finish, first_interval=0.1)


def run():
    import socket

    subprocess.run([sys.executable, "package.py"], cwd=root, check=True)
    with tempfile.TemporaryDirectory() as folder:
        home = Path(folder).resolve()
        (home / "ferrix-smoke").write_text("isolated")
        env = dict(
            os.environ,
            HOME=str(home),
            TMPDIR=str(home),
            TEMP=str(home),
            TMP=str(home),
            USERPROFILE=str(home),
            FERRIX_TEST_HOME=str(home),
            BLENDER_USER_RESOURCES=str(home / "blender"),
        )
        cmd = [os.environ.get("FERRIX_BLENDER", "blender")]
        if "--window" not in sys.argv:
            cmd.append("-b")
        cmd += [
            "--factory-startup",
            "--disable-autoexec",
            "--python-exit-code",
            "1",
            "--python",
            str(Path(__file__).resolve()),
        ]
        child = subprocess.Popen(cmd, env=env, cwd=home)
        try:
            session = home / ".ferrix-blender/session.json"
            for _ in range(300):
                if session.exists() or child.poll() is not None:
                    break
                time.sleep(0.1)
            port = json.loads(session.read_text())["port"]
            with socket.create_connection(("127.0.0.1", port), timeout=5) as sock:
                sock.sendall(b'{"token":"bad","name":"blender_scene","args":{}}\n')
                assert "error" in json.loads(sock.makefile("rb").readline())
            subprocess.run(
                ["node", "smoke.mjs"], cwd=root, env=env, check=True, timeout=75
            )
            (home / "done").touch()
            assert child.wait(timeout=15) == 0 and (home / "passed").exists()
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()


if __name__ == "__main__":
    if "bpy" in sys.modules:
        inside()
    else:
        run()
