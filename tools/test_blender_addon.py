"""Pure-Python unit tests for the modular Blender 5.0 Ferrix add-on (runs without Blender/bpy)."""

from __future__ import annotations

import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from zipfile import ZipFile

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
BLENDER_DIR = TOOLS_DIR / "blender"
ADDON_DIR = BLENDER_DIR / "ferrix_blender"
TOOLS_JSON_PATH = ADDON_DIR / "tools.json"
PACKAGE_PY_PATH = BLENDER_DIR / "package.py"
ZIP_OUT_PATH = REPO_ROOT / "target" / "ferrix_blender.zip"

sys.path.insert(0, str(BLENDER_DIR))
from ferrix_blender import actions, props, validators  # noqa: E402

EXPECTED_LEGACY_TOOLS = (
    "blender_scene",
    "blender_primitive",
    "blender_mesh",
    "blender_transform",
    "blender_modifier",
    "blender_remove_modifier",
    "blender_geometry_nodes",
    "blender_unwrap",
    "blender_pack",
    "blender_bake",
    "blender_weights",
    "blender_facs",
    "blender_export",
)

EXPECTED_PHASE4_TOOLS = (
    "blender_scene_tree",
    "blender_collection_scaffold",
    "blender_move_to_collection",
    "blender_set_ferrix_props",
    "blender_assign_scene_ids",
    "blender_place_marker",
    "blender_generate_collision_proxies",
    "blender_batch_normalize",
    "blender_duplicate_timeline_variant",
    "blender_pbr_material",
    "blender_bake_maps",
    "blender_validate_scene",
    "blender_export_scene",
)

EXPECTED_LEGACY_15_FACS = (
    "browInnerUp",
    "browOuterUpLeft",
    "browOuterUpRight",
    "cheekSquintLeft",
    "cheekSquintRight",
    "eyeBlinkLeft",
    "eyeBlinkRight",
    "jawOpen",
    "mouthFrownLeft",
    "mouthFrownRight",
    "mouthFunnel",
    "mouthPucker",
    "mouthSmileLeft",
    "mouthSmileRight",
    "noseSneerLeft",
)

EXPECTED_PACKAGE_FILES = {
    "ferrix_blender/__init__.py",
    "ferrix_blender/server.py",
    "ferrix_blender/props.py",
    "ferrix_blender/exporter.py",
    "ferrix_blender/validators.py",
    "ferrix_blender/ui.py",
    "ferrix_blender/actions.py",
    "ferrix_blender/tools.json",
    "ferrix_blender/blender_manifest.toml",
}


class ToolsSchemaTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.tools_list = json.loads(TOOLS_JSON_PATH.read_text(encoding="utf-8"))
        cls.tools_by_name = {t["name"]: t for t in cls.tools_list}

    def test_contains_26_unique_blender_tools_with_valid_schemas(self) -> None:
        self.assertIsInstance(self.tools_list, list)
        self.assertEqual(len(self.tools_list), 26)

        names = [t["name"] for t in self.tools_list]
        self.assertEqual(len(set(names)), 26, "Tool names must be unique")
        for name in names:
            self.assertTrue(
                name.startswith("blender_"),
                f"Expected blender_* tool name, got {name!r}",
            )

        expected_all = set(EXPECTED_LEGACY_TOOLS) | set(EXPECTED_PHASE4_TOOLS)
        self.assertEqual(set(names), expected_all)

        for tool in self.tools_list:
            self.assertIsInstance(tool.get("description"), str)
            self.assertTrue(tool["description"].strip(), f"Empty description on {tool['name']}")

            schema = tool.get("inputSchema")
            self.assertIsInstance(schema, dict)
            self.assertEqual(schema.get("type"), "object")
            self.assertIs(schema.get("additionalProperties"), False)

            properties = schema.get("properties")
            required = schema.get("required")
            self.assertIsInstance(properties, dict)
            self.assertIsInstance(required, list)
            self.assertTrue(
                set(required).issubset(set(properties)),
                f"Required keys {required} not subset of properties on {tool['name']}",
            )
            for prop_name, prop_schema in properties.items():
                self.assertIn(
                    prop_schema.get("type"),
                    {"string", "number", "integer", "boolean", "array", "object"},
                    f"Unexpected property type for {tool['name']}.{prop_name}: {prop_schema}",
                )

    def test_blender_facs_has_52_unique_arkit_channels(self) -> None:
        facs_tool = self.tools_by_name["blender_facs"]
        channels = facs_tool["inputSchema"]["properties"]["channel"]["enum"]
        self.assertIsInstance(channels, list)
        self.assertEqual(len(channels), 52)
        self.assertEqual(len(set(channels)), 52, "ARKit/FACS channels must be unique")

        # All 15 legacy channels preserved.
        for legacy_ch in EXPECTED_LEGACY_15_FACS:
            self.assertIn(legacy_ch, channels)

        # Expanded ARKit 52 channels present.
        for expanded_ch in (
            "browDownLeft",
            "browDownRight",
            "cheekPuff",
            "eyeLookDownLeft",
            "eyeLookUpRight",
            "eyeSquintLeft",
            "eyeWideLeft",
            "eyeWideRight",
            "jawForward",
            "jawLeft",
            "jawRight",
            "mouthClose",
            "mouthDimpleLeft",
            "mouthRollUpper",
            "mouthShrugLower",
            "mouthStretchRight",
            "noseSneerRight",
            "tongueOut",
        ):
            self.assertIn(expanded_ch, channels)

    def test_pure_python_actions_schema_validation(self) -> None:
        # Optional fields allowed; required fields enforced; unknown fields rejected.
        actions.validate({}, actions.TOOLS["blender_scene_tree"])
        actions.validate({"collection": "STATE_Past"}, actions.TOOLS["blender_scene_tree"])
        actions.validate(
            {
                "object": "hero",
                "channel": "eyeWideLeft",
                "group": "lid",
                "offset": [0.0, 0.0, 0.1],
                "value": 0.5,
            },
            actions.TOOLS["blender_facs"],
        )
        with self.assertRaises(ValueError):
            actions.validate({"unknown_key": 1}, actions.TOOLS["blender_scene_tree"])
        with self.assertRaises(ValueError):
            actions.validate(
                {"objects": ["a"]},
                actions.TOOLS["blender_move_to_collection"],
            )
        with self.assertRaises(ValueError):
            actions.validate(
                {
                    "object": "hero",
                    "channel": "not_a_facs_channel",
                    "group": "lid",
                    "offset": [0.0, 0.0, 0.1],
                    "value": 0.5,
                },
                actions.TOOLS["blender_facs"],
            )


class PackageZipTests(unittest.TestCase):
    def test_package_produces_zip_with_all_9_modular_entries(self) -> None:
        proc = subprocess.run(
            [sys.executable, "-B", str(PACKAGE_PY_PATH)],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("ferrix_blender.zip", proc.stdout)
        self.assertTrue(ZIP_OUT_PATH.is_file(), f"Missing archive {ZIP_OUT_PATH}")

        with ZipFile(ZIP_OUT_PATH, "r") as zf:
            names = set(zf.namelist())
            self.assertEqual(names, EXPECTED_PACKAGE_FILES)
            self.assertEqual(len(names), 9)
            for entry in EXPECTED_PACKAGE_FILES:
                self.assertGreater(
                    zf.getinfo(entry).file_size,
                    0,
                    f"Archive entry {entry} should not be empty",
                )


class ValidatorsPurePythonTests(unittest.TestCase):
    def test_unapplied_scale_and_rotation_helpers(self) -> None:
        self.assertFalse(validators.has_unapplied_scale((1.0, 1.0, 1.0)))
        self.assertTrue(validators.has_unapplied_scale((1.5, 1.0, 1.0)))
        self.assertTrue(validators.has_unapplied_scale((1.0, 1.0, -1.0)))

        self.assertFalse(validators.has_unapplied_rotation((0.0, 0.0, 0.0)))
        self.assertFalse(validators.has_unapplied_rotation((2.0 * math.pi, 0.0, -2.0 * math.pi)))
        self.assertTrue(validators.has_unapplied_rotation((0.0, 0.0, 0.25)))

        clean = validators.check_unapplied_transforms(
            "wall_base", (1.0, 1.0, 1.0), (0.0, 0.0, 0.0), is_static_mesh=True
        )
        self.assertEqual(clean, [])

        bad = validators.check_unapplied_transforms(
            "wall_scaled", (2.0, 1.0, 1.0), (0.0, 0.5, 0.0), is_static_mesh=True
        )
        codes = {f["code"] for f in bad}
        self.assertEqual(codes, {"UNAPPLIED_SCALE", "UNAPPLIED_ROTATION"})
        self.assertTrue(all(f["severity"] == "warning" for f in bad))

        # Non-static meshes (e.g. rigged characters or markers) are skipped.
        skipped = validators.check_unapplied_transforms(
            "hero_rig", (2.0, 2.0, 2.0), (0.5, 0.5, 0.5), is_static_mesh=False
        )
        self.assertEqual(skipped, [])

    def test_missing_uv_helper(self) -> None:
        missing = validators.check_missing_uv("barn_door", 0, is_rendered_mesh=True)
        self.assertIsNotNone(missing)
        assert missing is not None
        self.assertEqual(missing["severity"], "error")
        self.assertEqual(missing["code"], "MISSING_UV")
        self.assertEqual(missing["object"], "barn_door")

        self.assertIsNone(validators.check_missing_uv("barn_door", 1, is_rendered_mesh=True))
        self.assertIsNone(validators.check_missing_uv("trig_box", 0, is_rendered_mesh=False))

    def test_snake_case_helper(self) -> None:
        for ok_name in ("wall", "barn_wall_01", "state_past", "a1_b2"):
            self.assertTrue(validators.is_snake_case(ok_name), ok_name)
            self.assertIsNone(validators.check_snake_case_name(ok_name))

        for bad_name in ("", "BarnWall", "wall-01", "my prop", "Upper_Case", "lead_"):
            self.assertFalse(validators.is_snake_case(bad_name), bad_name)
            finding = validators.check_snake_case_name(bad_name)
            self.assertIsNotNone(finding)
            assert finding is not None
            self.assertEqual(finding["severity"], "warning")
            self.assertEqual(finding["code"], "NON_SNAKE_CASE")

    def test_duplicate_and_missing_scene_ids(self) -> None:
        records = [
            {"name": "alpha_wall", "scene_id": 10},
            {"name": "beta_wall", "scene_id": 10},
            {"name": "gamma_prop", "scene_id": None},
            {"name": "delta_prop", "scene_id": 11},
        ]
        findings = validators.check_scene_ids(records)
        by_code = {f["code"]: f for f in findings}
        self.assertIn("DUPLICATE_SCENE_ID", by_code)
        self.assertEqual(by_code["DUPLICATE_SCENE_ID"]["severity"], "error")
        self.assertEqual(by_code["DUPLICATE_SCENE_ID"]["object"], "beta_wall")
        self.assertIn("alpha_wall", by_code["DUPLICATE_SCENE_ID"]["message"])

        self.assertIn("MISSING_SCENE_ID", by_code)
        self.assertEqual(by_code["MISSING_SCENE_ID"]["severity"], "warning")
        self.assertEqual(by_code["MISSING_SCENE_ID"]["object"], "gamma_prop")

    def test_episodic_pack_boundary_and_tier_conflict_rules(self) -> None:
        # Core / ep01 allowed in CORE_Base.
        self.assertEqual(
            validators.check_episodic_pack_rules("floor_a", ["CORE_Base"], "core"),
            [],
        )
        self.assertEqual(
            validators.check_episodic_pack_rules("floor_b", ["CORE_Base"], "ep01"),
            [],
        )
        # Spoiler packs ep02..ep06 inside CORE_Base are flagged.
        for spoiler_pack in ("ep02", "ep03", "ep04", "ep05", "ep06"):
            findings = validators.check_episodic_pack_rules(
                "spoiler_prop", ["CORE_Base"], spoiler_pack
            )
            self.assertEqual(len(findings), 1)
            self.assertEqual(findings[0]["severity"], "error")
            self.assertEqual(findings[0]["code"], "EPISODIC_PACK_IN_CORE")

        # Conflicting quality tiers emit a warning.
        tier_findings = validators.check_episodic_pack_rules(
            "dual_tier_mesh", ["TIER_RT_Only", "TIER_Fallback_Baked"], "core"
        )
        self.assertEqual(len(tier_findings), 1)
        self.assertEqual(tier_findings[0]["severity"], "warning")
        self.assertEqual(tier_findings[0]["code"], "CONFLICTING_QUALITY_TIERS")

    def test_validate_records_aggregates_clean_and_failing_scenes(self) -> None:
        clean_report = validators.validate_records(
            [
                {
                    "name": "barn_floor",
                    "type": "MESH",
                    "collections": ["CORE_Base"],
                    "scale": (1.0, 1.0, 1.0),
                    "rotation_euler": (0.0, 0.0, 0.0),
                    "uv_count": 1,
                    "is_marker": False,
                    "scene_id": 1,
                    "pack": "core",
                },
                {
                    "name": "trig_rafter",
                    "type": "EMPTY",
                    "collections": ["MARK_Triggers"],
                    "is_marker": True,
                    "marker_kind": "trigger",
                    "script_file": "scripts/ambush.fx",
                    "scene_id": 2,
                    "pack": "ep01",
                },
            ]
        )
        self.assertTrue(clean_report["ok"])
        self.assertEqual(clean_report["error_count"], 0)
        self.assertEqual(clean_report["warning_count"], 0)
        self.assertEqual(clean_report["findings"], [])

        failing_report = validators.validate_records(
            [
                {
                    "name": "BadWall",
                    "type": "MESH",
                    "collections": ["CORE_Base"],
                    "scale": (2.0, 1.0, 1.0),
                    "rotation_euler": (0.0, 0.0, 0.4),
                    "uv_count": 0,
                    "is_marker": False,
                    "scene_id": 5,
                    "pack": "ep04",
                },
                {
                    "name": "dup_wall",
                    "type": "MESH",
                    "collections": ["STATE_Past"],
                    "scale": (1.0, 1.0, 1.0),
                    "rotation_euler": (0.0, 0.0, 0.0),
                    "uv_count": 1,
                    "is_marker": False,
                    "scene_id": 5,
                    "pack": "ep01",
                },
            ]
        )
        self.assertFalse(failing_report["ok"])
        codes = {f["code"] for f in failing_report["findings"]}
        self.assertTrue(
            {
                "UNAPPLIED_SCALE",
                "UNAPPLIED_ROTATION",
                "MISSING_UV",
                "NON_SNAKE_CASE",
                "EPISODIC_PACK_IN_CORE",
                "DUPLICATE_SCENE_ID",
            }.issubset(codes),
            codes,
        )
        self.assertEqual(failing_report["error_count"], 3)
        self.assertEqual(failing_report["warning_count"], 3)

    def test_props_pure_python_metadata_and_project_detection(self) -> None:
        self.assertEqual(len(props.STANDARD_COLLECTIONS), 12)
        with tempfile.TemporaryDirectory() as tmp:
            proj = Path(tmp) / "my_horror_game"
            (proj / ".ferrix").mkdir(parents=True)
            (proj / ".ferrix" / "project.ron").write_text('(name: "test")\n', encoding="utf-8")
            nested_blend = proj / "art" / "levels" / "barn.blend"
            nested_blend.parent.mkdir(parents=True)
            self.assertEqual(
                props.detect_project_dir(str(nested_blend)),
                str(proj.resolve()),
            )


if __name__ == "__main__":
    unittest.main()
