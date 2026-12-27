"""Pure-Python + Rust ferrix_mcp end-to-end smoke test for the Blender 5.0 add-on and exporter.

Verifies:
1. Packaging and installing ``target/ferrix_blender.zip`` (including ``blender_manifest.toml``)
   inside an isolated Blender profile.
2. Live TCP session invalid-token rejection.
3. Full stdio MCP JSON-RPC session against ``ferrix_mcp --with-blender`` exercising all 13
   ``blender_*`` tools plus negative error checks (zero Node.js / npm dependencies).
4. Headless multi-collection ``tools/export_glb.py`` export verifying split & instanced ``.glb``
   outputs, ``scenes/<scene>.ron``, untouched ``.overrides.ron``, deleted-``SceneId`` orphan
   warnings, and legacy positional single-GLB mode.
"""

from __future__ import annotations

import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from typing import Any

root = Path(__file__).resolve().parent
repo_root = root.parents[1]


def find_blender() -> str:
    """Auto-detect Blender 5.0+ executable."""
    env_bin = os.environ.get("FERRIX_BLENDER")
    if env_bin:
        return env_bin
    if sys.platform == "darwin":
        mac_bin = Path("/Applications/Blender.app/Contents/MacOS/Blender")
        if mac_bin.is_file():
            return str(mac_bin)
    found = shutil.which("blender")
    return found or "blender"


def _mcp_supports_blender(binary: Path) -> bool:
    try:
        proc = subprocess.run(
            [str(binary), "--tools", "--with-blender"],
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
        )
        if proc.returncode != 0:
            return False
        tools = json.loads(proc.stdout)
        return any(t.get("name") == "blender_scene" for t in tools)
    except (OSError, ValueError, subprocess.SubprocessError):
        return False


def find_or_build_ferrix_mcp() -> Path:
    """Locate or build the Rust ``ferrix_mcp`` binary (must run with real Cargo HOME)."""
    env_bin = os.environ.get("FERRIX_MCP_BIN")
    if env_bin:
        return Path(env_bin).resolve()
    exe_name = "ferrix_mcp.exe" if os.name == "nt" else "ferrix_mcp"
    candidate = repo_root / "target" / "debug" / exe_name
    if candidate.is_file() and _mcp_supports_blender(candidate):
        return candidate
    subprocess.run(
        ["cargo", "build", "--locked", "-p", "ferrix_mcp"],
        cwd=repo_root,
        check=True,
    )
    if not candidate.is_file():
        raise RuntimeError(f"Expected built ferrix_mcp binary at {candidate}")
    return candidate


def generate_ring_mesh(
    name: str = "ring",
    major_radius: float = 0.7,
    tube_radius: float = 0.14,
    radial_segments: int = 12,
    tubular_segments: int = 40,
) -> dict[str, Any]:
    """Generate an upright torus mesh matching the legacy prop.three.ts ring geometry."""
    vertices: list[list[float]] = []
    triangles: list[list[int]] = []
    for i in range(tubular_segments):
        u = 2.0 * math.pi * i / tubular_segments
        cu, su = math.cos(u), math.sin(u)
        for j in range(radial_segments):
            v = 2.0 * math.pi * j / radial_segments
            cv, sv = math.cos(v), math.sin(v)
            x0 = (major_radius + tube_radius * cv) * cu
            y0 = (major_radius + tube_radius * cv) * su
            z0 = tube_radius * sv
            # Rotate +90 deg around X and translate +1 along Blender Z.
            vertices.append([round(x0, 6), round(-z0, 6), round(y0 + 1.0, 6)])
    for i in range(tubular_segments):
        i1 = (i + 1) % tubular_segments
        for j in range(radial_segments):
            j1 = (j + 1) % radial_segments
            a = i * radial_segments + j
            b = i1 * radial_segments + j
            c = i1 * radial_segments + j1
            d = i * radial_segments + j1
            triangles.append([a, b, d])
            triangles.append([b, c, d])
    return {"name": name, "vertices": vertices, "triangles": triangles}


class StdioMcpClient:
    """Minimal pure-Python newline-delimited JSON-RPC 2.0 stdio MCP client."""

    def __init__(self, cmd: list[str], env: dict[str, str], cwd: Path) -> None:
        self.proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            env=env,
            cwd=cwd,
        )
        self._next_id = 0

    def _send(self, payload: dict[str, Any]) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write(json.dumps(payload, separators=(",", ":")) + "\n")
        self.proc.stdin.flush()

    def request(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        assert self.proc.stdout is not None
        self._next_id += 1
        req_id = self._next_id
        self._send({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
        while True:
            line = self.proc.stdout.readline()
            if not line:
                err = self.proc.stderr.read() if self.proc.stderr else ""
                raise RuntimeError(
                    f"ferrix_mcp closed stdout while waiting for {method} (id={req_id}): {err}"
                )
            msg = json.loads(line)
            if msg.get("id") != req_id:
                continue
            if msg.get("error") is not None:
                raise RuntimeError(f"JSON-RPC error for {method}: {msg['error']}")
            return msg["result"]

    def notify(self, method: str, params: dict[str, Any] | None = None) -> None:
        msg: dict[str, Any] = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            msg["params"] = params
        self._send(msg)

    def initialize(self) -> dict[str, Any]:
        init = self.request(
            "initialize",
            {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "ferrix-smoke", "version": "1"},
            },
        )
        self.notify("notifications/initialized")
        return init

    def list_tools(self) -> list[dict[str, Any]]:
        return self.request("tools/list", {})["tools"]

    def call_tool(
        self, name: str, arguments: dict[str, Any] | None = None, expect_error: bool = False
    ) -> Any:
        result = self.request(
            "tools/call",
            {"name": name, "arguments": arguments or {}},
        )
        is_error = bool(result.get("isError", False))
        text_preview = ""
        if result.get("content"):
            text_preview = str(result["content"][0].get("text", ""))[:250]
        elif result.get("structuredContent") is not None:
            text_preview = json.dumps(result["structuredContent"])[:250]
        print(name, text_preview)
        if is_error != expect_error:
            raise AssertionError(
                f"{name}: expected isError={expect_error}, got {is_error} ({result})"
            )
        if expect_error:
            return result
        if result.get("structuredContent") is not None:
            return result["structuredContent"]
        return json.loads(result["content"][0]["text"])

    def close(self) -> None:
        if self.proc.stdin:
            self.proc.stdin.close()
        try:
            rc = self.proc.wait(timeout=15)
        finally:
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait()
        if rc != 0:
            err = self.proc.stderr.read() if self.proc.stderr else ""
            raise RuntimeError(f"ferrix_mcp exited with {rc}: {err}")


def inside() -> None:
    import bpy

    home = Path(os.environ["FERRIX_TEST_HOME"])
    assert (home / "ferrix-smoke").read_text(encoding="utf-8") == "isolated"
    archive = repo_root / "target" / "ferrix_blender.zip"
    bpy.ops.preferences.addon_install(filepath=str(archive), overwrite=False)
    bpy.ops.preferences.addon_enable(module="ferrix_blender")
    import ferrix_blender as addon

    addon_path = Path(addon.__file__).resolve()
    assert home in addon_path.parents
    assert addon_path.with_name("blender_manifest.toml").is_file()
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
        return None

    if bpy.app.background:
        while not (home / "done").exists() and time.monotonic() < end:
            addon.tick()
            time.sleep(0.01)
        finish()
    else:
        bpy.app.timers.register(finish, first_interval=0.1)


def exercise_mcp_tools(mcp_bin: Path, home: Path, env: dict[str, str]) -> None:
    project = home / "mcp_project"
    project.mkdir(parents=True, exist_ok=True)
    client = StdioMcpClient(
        [str(mcp_bin), str(project), "--with-blender"],
        env=env,
        cwd=project,
    )
    try:
        init = client.initialize()
        assert "tools" in init.get("capabilities", {}), init
        tools = client.list_tools()
        blender_tools = [t["name"] for t in tools if t["name"].startswith("blender_")]
        assert len(blender_tools) == 13, f"Expected 13 blender_* tools, got {blender_tools}"

        obj_name = "Block"
        client.call_tool("blender_scene", {})
        client.call_tool(
            "blender_primitive",
            {"name": obj_name, "kind": "cube", "size": 1, "location": [3, 0, 1]},
        )
        client.call_tool("blender_mesh", generate_ring_mesh("ring"))
        client.call_tool(
            "blender_transform",
            {
                "object": obj_name,
                "location": [3, 0, 2],
                "rotation": [0, 0, 0],
                "scale": [1, 1, 1],
            },
        )
        client.call_tool(
            "blender_modifier",
            {"object": obj_name, "name": "Edge", "kind": "BEVEL", "amount": 0.1},
        )
        client.call_tool(
            "blender_remove_modifier",
            {"object": obj_name, "name": "Ferrix Edge"},
        )
        client.call_tool(
            "blender_geometry_nodes",
            {"object": "ring", "offset": 0.01},
        )
        client.call_tool("blender_unwrap", {"object": obj_name, "angle": 60})
        client.call_tool("blender_pack", {"object": obj_name, "margin": 0.01})
        client.call_tool("blender_bake", {"object": obj_name, "resolution": 32})
        client.call_tool(
            "blender_weights",
            {"object": obj_name, "group": "Left", "vertices": [0, 1], "weight": 0.7},
        )
        client.call_tool(
            "blender_facs",
            {
                "object": obj_name,
                "group": "Left",
                "offset": [0, 0, 0.2],
                "channel": "mouthSmileLeft",
                "value": 0.5,
            },
        )
        exported = client.call_tool("blender_export", {"object": obj_name})
        export_path = Path(exported["path"])
        assert export_path.read_bytes()[:4] == b"glTF", f"Invalid GLB header in {export_path}"

        # Negative validation checks.
        client.call_tool(
            "blender_weights",
            {"object": obj_name, "group": "Test", "vertices": [999], "weight": 1},
            expect_error=True,
        )
        client.call_tool(
            "blender_modifier",
            {"object": obj_name, "name": "Bad", "kind": "SCRIPT", "amount": 1},
            expect_error=True,
        )

        scene = client.call_tool("blender_scene", {})
        block = next(x for x in scene if x["name"] == obj_name)
        assert block["shapes"] == ["Basis", "mouthSmileLeft"], block
        assert "Ferrix" in block["uv"], block
        assert block["modifiers"] == [], block
        ring = next(x for x in scene if x["name"] == "ring")
        assert "Ferrix extrusion" in ring["modifiers"], ring
    finally:
        client.close()


def run_export_smoke(blender_bin: str, home: Path, env: dict[str, str]) -> None:
    """Verify headless multi-collection export_glb.py, .overrides.ron protection, and legacy mode."""
    proj = home / "export_project"
    (proj / "scenes").mkdir(parents=True, exist_ok=True)
    overrides = proj / "scenes" / "smoke_level.overrides.ron"
    overrides_content = (
        "// Engine-side tuning overrides\n"
        "(\n"
        "    entities: {\n"
        "        10: (fog_density: 0.04),\n"
        "        9999: (note: \"deleted entity\"),\n"
        "    },\n"
        ")\n"
    )
    overrides.write_text(overrides_content, encoding="utf-8")
    overrides_sha_before = hashlib.sha256(overrides.read_bytes()).hexdigest()

    blend_path = home / "SmokeLevel.blend"
    author_script = home / "build_smoke_scene.py"
    author_script.write_text(
        f"""import bpy

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene

def make_col(name):
    c = bpy.data.collections.new(name)
    scene.collection.children.link(c)
    return c

c_core = make_col("CORE_Base")
c_past = make_col("STATE_Past")
c_ash = make_col("STATE_Ash")
c_rt = make_col("TIER_RT_Only")
c_col = make_col("MARK_Collision")
c_trig = make_col("MARK_Triggers")
c_audio = make_col("MARK_Audio")
c_spawn = make_col("MARK_Spawns")
c_nav = make_col("MARK_Nav")

def add_cube(name, col, loc, scale=(1.0, 1.0, 1.0), shared_data=None):
    if shared_data is None:
        bpy.ops.mesh.primitive_cube_add(size=1.0, location=loc)
        obj = bpy.context.active_object
        obj.name = name
        obj.data.name = name + "_mesh"
        for old in list(obj.users_collection):
            old.objects.unlink(obj)
        col.objects.link(obj)
    else:
        obj = bpy.data.objects.new(name, shared_data)
        obj.location = loc
        col.objects.link(obj)
    obj.scale = scale
    return obj

floor = add_cube("MainFloor", c_core, (0.0, 0.0, 0.0), (8.0, 8.0, 0.2))
floor["ferrix.scene_id"] = 10
floor["ferrix.material_slot_0"] = "assets/materials/wet_stone.mat.ron"

past_prop = add_cube("PastChair", c_past, (1.5, 2.0, 0.5))
past_prop["ferrix.pack"] = "ep01"

ash_blocker = add_cube("AshWall", c_ash, (-1.0, 3.0, 1.0))
rt_prop = add_cube("HeroTrim", c_rt, (0.0, 0.0, 2.0))

# Shared mesh instances (2 pillars sharing one mesh data-block).
p1 = add_cube("PostA", c_core, (2.0, 1.0, 1.0))
p2 = add_cube("PostB", c_core, (-2.0, 1.0, 1.0), shared_data=p1.data)

# FlameAsh light.
ldata = bpy.data.lights.new("HearthLight", type="POINT")
ldata.energy = 12.0
ldata.color = (1.0, 0.6, 0.25)
lobj = bpy.data.objects.new("HearthLight", ldata)
lobj.location = (0.0, 3.0, 2.5)
lobj["ferrix.light_class"] = "flame_ash"
c_past.objects.link(lobj)

# Non-rendered gameplay markers.
box_col = bpy.data.objects.new("FloorCollider", None)
box_col.location = (0.0, 0.0, -0.1)
box_col.scale = (8.0, 8.0, 0.2)
c_col.objects.link(box_col)

trig = bpy.data.objects.new("ScareTrig", None)
trig.location = (0.0, 2.0, 1.0)
trig.scale = (2.0, 2.0, 2.0)
trig["ferrix.hook_id"] = "trig_scare_01"
trig["ferrix.script_file"] = "scripts/scare.fx"
trig["ferrix.once"] = True
c_trig.objects.link(trig)

aud = bpy.data.objects.new("VoiceMimic", None)
aud.location = (1.0, 3.0, 1.5)
aud["ferrix.audio_cue"] = "ent_mimic_mary_01"
aud["ferrix.mimic_slot"] = "mary"
c_audio.objects.link(aud)

spawn = bpy.data.objects.new("PlayerStart", None)
spawn.location = (0.0, -3.0, 0.0)
c_spawn.objects.link(spawn)

nav = bpy.data.objects.new("WalkDeck", None)
c_nav.objects.link(nav)

bpy.ops.wm.save_as_mainfile(filepath={str(blend_path)!r})
""",
        encoding="utf-8",
    )

    subprocess.run(
        [
            blender_bin,
            "-b",
            "--factory-startup",
            "--disable-autoexec",
            "--python-exit-code",
            "1",
            "--python",
            str(author_script),
        ],
        env=env,
        cwd=home,
        check=True,
        timeout=60,
    )

    # 1. Multi-collection scene export mode.
    export_proc = subprocess.run(
        [
            blender_bin,
            "-b",
            "--factory-startup",
            "--disable-autoexec",
            str(blend_path),
            "--python-exit-code",
            "1",
            "--python",
            str(repo_root / "tools" / "export_glb.py"),
            "--",
            "--project",
            str(proj),
            "--scene",
            "smoke_level",
            "--save-ids",
        ],
        env=env,
        cwd=home,
        capture_output=True,
        text=True,
        check=True,
        timeout=60,
    )
    summary_lines = [
        line for line in export_proc.stdout.splitlines() if line.startswith("__FERRIX_EXPORT__:")
    ]
    assert len(summary_lines) == 1, f"Missing export summary line: {export_proc.stdout}"
    summary = json.loads(summary_lines[0].split("__FERRIX_EXPORT__:", 1)[1])
    assert summary["scene"] == "smoke_level", summary
    assert summary["scene_ron"] == "scenes/smoke_level.ron", summary
    assert summary["overrides_ron"] == "scenes/smoke_level.overrides.ron", summary
    assert summary["entities"] == 12, summary
    assert any("SceneId(9999)" in w for w in summary["warnings"]), summary["warnings"]
    assert "SceneId(9999)" in export_proc.stderr, export_proc.stderr

    # Verify .overrides.ron was NEVER overwritten or modified.
    assert hashlib.sha256(overrides.read_bytes()).hexdigest() == overrides_sha_before
    assert overrides.read_text(encoding="utf-8") == overrides_content

    # Verify all exported GLBs (bucketed + instanced) exist, have valid GLB magic and SHA-256.
    glb_paths = {item["path"]: item for item in summary["glb_files"]}
    for expected in (
        "assets/levels/smoke_level/smoke_level_core.glb",
        "assets/levels/smoke_level/smoke_level_past_ep01.glb",
        "assets/levels/smoke_level/smoke_level_ash.glb",
        "assets/levels/smoke_level/smoke_level_core_rt_only.glb",
        "assets/levels/smoke_level/inst_post_a_mesh.glb",
    ):
        assert expected in glb_paths, f"Missing {expected} in {sorted(glb_paths)}"
        info = glb_paths[expected]
        disk_path = proj / expected
        data = disk_path.read_bytes()
        assert data[:4] == b"glTF", f"Bad GLB header for {expected}"
        assert len(data) == info["bytes"]
        assert hashlib.sha256(data).hexdigest() == info["sha256"]
        assert info["triangles"] > 0
    assert glb_paths["assets/levels/smoke_level/inst_post_a_mesh.glb"]["instanced"] is True

    # Verify deterministic RON content and all shared component keys.
    scene_ron = (proj / "scenes" / "smoke_level.ron").read_text(encoding="utf-8")
    assert "\r\n" not in scene_ron
    for needle in (
        '"ferrix.mesh"',
        '"ferrix.light"',
        '"ferrix.light_class"',
        'value: FlameAsh',
        '"ferrix.timeline"',
        '"ferrix.pack"',
        '"ferrix.quality_tier"',
        '"ferrix.trigger"',
        '"ferrix.audio_marker"',
        'mimic_slot: Some("mary")',
        '"ferrix.collider"',
        '"ferrix.body"',
        '"ferrix.spawn"',
        '"ferrix.nav_marker"',
        '"ferrix.material"',
    ):
        assert needle in scene_ron, f"Missing {needle} in scenes/smoke_level.ron"

    # 2. Legacy positional single-file mode (multi-mesh without len(meshes)==1 error).
    legacy_glb = home / "legacy_single.glb"
    subprocess.run(
        [
            blender_bin,
            "-b",
            "--factory-startup",
            "--disable-autoexec",
            str(blend_path),
            "--python-exit-code",
            "1",
            "--python",
            str(repo_root / "tools" / "export_glb.py"),
            "--",
            str(legacy_glb),
        ],
        env=env,
        cwd=home,
        check=True,
        timeout=60,
    )
    assert legacy_glb.read_bytes()[:4] == b"glTF"
    print("export_glb smoke OK:", summary["entities"], "entities,", len(glb_paths), "GLBs")


def run() -> None:
    blender_bin = find_blender()
    mcp_bin = find_or_build_ferrix_mcp()
    subprocess.run([sys.executable, "package.py"], cwd=root, check=True)
    with tempfile.TemporaryDirectory() as folder:
        home = Path(folder).resolve()
        (home / "ferrix-smoke").write_text("isolated", encoding="utf-8")
        session = home / ".ferrix-blender" / "session.json"
        env = dict(
            os.environ,
            HOME=str(home),
            TMPDIR=str(home),
            TEMP=str(home),
            TMP=str(home),
            USERPROFILE=str(home),
            FERRIX_TEST_HOME=str(home),
            FERRIX_BLENDER=blender_bin,
            FERRIX_BLENDER_SESSION=str(session),
            BLENDER_USER_RESOURCES=str(home / "blender"),
        )
        cmd = [blender_bin]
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
            for _ in range(300):
                if session.exists() or child.poll() is not None:
                    break
                time.sleep(0.1)
            if not session.exists():
                raise RuntimeError(
                    f"Blender did not create session file {session} (rc={child.poll()})"
                )
            port = json.loads(session.read_text(encoding="utf-8"))["port"]
            with socket.create_connection(("127.0.0.1", port), timeout=5) as sock:
                sock.sendall(b'{"token":"bad","name":"blender_scene","args":{}}\n')
                reply = json.loads(sock.makefile("rb").readline())
                assert "error" in reply, reply

            exercise_mcp_tools(mcp_bin, home, env)
            (home / "done").touch()
            assert child.wait(timeout=15) == 0 and (home / "passed").exists()
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()

        run_export_smoke(blender_bin, home, env)


if __name__ == "__main__":
    if "bpy" in sys.modules:
        inside()
    else:
        run()
