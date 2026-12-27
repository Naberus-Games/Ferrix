"""Pure-Python unit tests for tools/export_glb.py (runs without Blender/bpy)."""

from __future__ import annotations

import hashlib
import math
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import export_glb as exp


class SnakeCaseTests(unittest.TestCase):
    def test_normalizes_camel_spaces_hyphens_and_unicode(self) -> None:
        self.assertEqual(exp.to_snake_case("BarnLevel01"), "barn_level01")
        self.assertEqual(exp.to_snake_case("RTOnlyProp"), "rt_only_prop")
        self.assertEqual(exp.to_snake_case("  My Prop-01.Mesh "), "my_prop_01_mesh")
        self.assertEqual(exp.to_snake_case("STATE_DoubleExposure"), "state_double_exposure")
        self.assertEqual(exp.to_snake_case("Café Wall!"), "cafe_wall")
        self.assertEqual(exp.to_snake_case("___"), "unnamed")


class AxisConversionTests(unittest.TestCase):
    def test_position_and_scale_conversion(self) -> None:
        self.assertEqual(exp.blender_pos_to_ferrix((1.0, 2.0, 3.0)), (1.0, 3.0, -2.0))
        self.assertEqual(exp.blender_pos_to_ferrix((0.0, 0.0, 0.0)), (0.0, 0.0, 0.0))
        self.assertEqual(exp.blender_scale_to_ferrix((2.0, 3.0, 4.0)), (2.0, 4.0, 3.0))

    def test_quaternion_conversion_unit_and_yaw(self) -> None:
        # Identity quaternion remains identity.
        self.assertEqual(
            exp.blender_quat_to_ferrix((0.0, 0.0, 0.0, 1.0)),
            (0.0, 0.0, 0.0, 1.0),
        )
        # +90 deg around Blender +Z becomes +90 deg around Ferrix +Y.
        s = math.sqrt(0.5)
        qf = exp.blender_quat_to_ferrix((0.0, 0.0, s, s))
        self.assertAlmostEqual(qf[0], 0.0, places=6)
        self.assertAlmostEqual(qf[1], s, places=6)
        self.assertAlmostEqual(qf[2], 0.0, places=6)
        self.assertAlmostEqual(qf[3], s, places=6)
        self.assertAlmostEqual(sum(v * v for v in qf), 1.0, places=6)
        self.assertAlmostEqual(exp.ferrix_quat_to_yaw(qf), math.pi / 2.0, places=6)

        # Unnormalized quaternion is renormalized safely; zero falls back to identity.
        q_scaled = exp.blender_quat_to_ferrix((0.0, 2.0, 0.0, 2.0))
        self.assertAlmostEqual(q_scaled[2], -s, places=6)
        self.assertAlmostEqual(q_scaled[3], s, places=6)
        self.assertEqual(
            exp.blender_quat_to_ferrix((0.0, 0.0, 0.0, 0.0)),
            (0.0, 0.0, 0.0, 1.0),
        )


class CollectionRoutingTests(unittest.TestCase):
    def test_standardized_collections_and_filenames(self) -> None:
        cases = [
            (["CORE_Base"], {}, "All", "Core", "All", "none", "barn_core.glb"),
            (["STATE_Past"], {}, "Past", "Core", "All", "none", "barn_past.glb"),
            (["STATE_Present"], {"ferrix.pack": "ep02"}, "Present", "Ep02", "All", "none", "barn_present_ep02.glb"),
            (["STATE_Ash"], {}, "Ash", "Core", "All", "none", "barn_ash.glb"),
            (["STATE_DoubleExposure"], {}, "DoubleExposure", "Core", "All", "none", "barn_bleed.glb"),
            (["CORE_Base", "TIER_RT_Only"], {}, "All", "Core", "RtOnly", "none", "barn_core_rt_only.glb"),
            (["STATE_Past", "TIER_Fallback_Baked"], {"ferrix_pack": "ep01"}, "Past", "Ep01", "FallbackBaked", "none", "barn_past_ep01_fallback_baked.glb"),
        ]
        for cols, props, tl, pack, tier, mk, expected_glb in cases:
            route = exp.resolve_routing(cols, props)
            self.assertEqual(route["timeline"], tl)
            self.assertEqual(route["pack"], pack)
            self.assertEqual(route["quality_tier"], tier)
            self.assertEqual(route["marker_kind"], mk)
            self.assertFalse(route["is_marker"])
            self.assertEqual(
                exp.bucket_glb_filename("Barn", tl, pack, tier),
                expected_glb,
            )

    def test_marker_collections_and_dot_underscore_props(self) -> None:
        r_col = exp.resolve_routing(["MARK_Collision"], {}, object_name="PlayerCapsuleCollider")
        self.assertTrue(r_col["is_marker"])
        self.assertEqual(r_col["marker_kind"], "collider_capsule")

        r_trig = exp.resolve_routing(
            ["MARK_Triggers", "STATE_Ash"],
            {
                "ferrix.hook_id": "trig_rafter_ambush",
                "ferrix_script_file": "scripts/barn_ambush.fx",
                "ferrix.once": True,
            },
        )
        self.assertEqual(r_trig["marker_kind"], "trigger")
        self.assertEqual(r_trig["timeline"], "Ash")
        self.assertEqual(r_trig["hook_id"], "trig_rafter_ambush")
        self.assertEqual(r_trig["script_file"], "scripts/barn_ambush.fx")
        self.assertTrue(r_trig["once"])

        r_audio = exp.resolve_routing(
            ["MARK_Audio"],
            {
                "ferrix_audio_cue": "ent_mimic_mary_01",
                "ferrix.mimic_slot": "mary",
                "ferrix.inner_radius": 1.5,
                "ferrix_outer_radius": 18.0,
            },
        )
        self.assertEqual(r_audio["marker_kind"], "audio_emitter")
        self.assertEqual(r_audio["audio_cue"], "ent_mimic_mary_01")
        self.assertEqual(r_audio["mimic_slot"], "mary")
        self.assertEqual(r_audio["inner_radius"], 1.5)
        self.assertEqual(r_audio["outer_radius"], 18.0)

        r_nav = exp.resolve_routing(["MARK_Nav"], {}, object_name="Door_Blocker")
        self.assertEqual(r_nav["marker_kind"], "nav_obstacle")

        r_light = exp.resolve_routing(
            ["STATE_Past"],
            {"ferrix_light_class": "flame_ash", "ferrix.material_slot_0": "assets/materials/stone.mat.ron"},
        )
        self.assertEqual(r_light["light_class"], "FlameAsh")
        self.assertEqual(r_light["material_slot_0"], "assets/materials/stone.mat.ron")

    def test_instanced_glb_disambiguation(self) -> None:
        used: set[str] = set()
        self.assertEqual(exp.instanced_glb_filename("WoodenChair", used), "inst_wooden_chair.glb")
        self.assertEqual(exp.instanced_glb_filename("Wooden-Chair", used), "inst_wooden_chair_2.glb")


class SceneIdAssignmentTests(unittest.TestCase):
    def test_monotonic_deterministic_and_duplicate_repair(self) -> None:
        items = [
            {"name": "Wall_B", "props": {}},
            {"name": "Door", "props": {"ferrix.scene_id": 10}},
            {"name": "Arch", "props": {"ferrix_scene_id": "4"}},
            {"name": "Wall_A", "props": {}},
            {"name": "Door_Copy", "props": {"ferrix.scene_id": 10}},
        ]
        warnings: list[str] = []
        id_map = exp.assign_missing_scene_ids(items, warnings=warnings)
        # Deterministic ascending name order: Arch (4), Door (10), Door_Copy (dup->11), Wall_A (12), Wall_B (13)
        self.assertEqual(
            id_map,
            {
                "Arch": 4,
                "Door": 10,
                "Door_Copy": 11,
                "Wall_A": 12,
                "Wall_B": 13,
            },
        )
        self.assertEqual(len(warnings), 1)
        self.assertIn("Duplicate SceneId(10)", warnings[0])
        # Second pass is completely idempotent with zero new warnings.
        warnings2: list[str] = []
        id_map2 = exp.assign_missing_scene_ids(items, warnings=warnings2)
        self.assertEqual(id_map2, id_map)
        self.assertEqual(warnings2, [])


class RonFormattingTests(unittest.TestCase):
    def test_deterministic_sorted_lf_ron_document(self) -> None:
        entities = [
            {
                "id": 5,
                "name": "VoiceEmitter",
                "transform": exp.IDENTITY_TRANSFORM,
                "components": {
                    "ferrix.timeline": "Ash",
                    "ferrix.audio_marker": exp.ron_audio_marker(
                        "voice_emitter", "ent_mimic_mary_01", "mary", 2.0, 14.0, 0.6, "Ash"
                    ),
                },
            },
            {
                "id": 2,
                "name": "BoxWall",
                "transform": exp.blender_transform_to_ferrix(
                    (1.0, 2.0, 3.0), (0.0, 0.0, 0.0, 1.0), (4.0, 1.0, 2.0)
                ),
                "components": {
                    "ferrix.collider": exp.ron_collider("Box"),
                    "ferrix.body": exp.ron_body("Box"),
                    "ferrix.material": exp.ron_material("assets/materials/wet_stone.mat.ron"),
                },
            },
        ]
        ron = exp.format_scene_ron(entities)
        self.assertNotIn("\r\n", ron)
        self.assertTrue(ron.endswith("\n"))
        # Entity 2 comes before entity 5; components are sorted alphabetically.
        self.assertLess(ron.index("id: 2,"), ron.index("id: 5,"))
        self.assertLess(ron.index('"ferrix.body"'), ron.index('"ferrix.collider"'))
        self.assertLess(ron.index('"ferrix.collider"'), ron.index('"ferrix.material"'))
        self.assertIn('mimic_slot: Some("mary")', ron)
        self.assertIn('value: (motion: Fixed, shape: Box)', ron)
        self.assertIn('value: (primary: Some("assets/materials/wet_stone.mat.ron"))', ron)
        # Identical output regardless of input ordering.
        self.assertEqual(ron, exp.format_scene_ron(list(reversed(entities))))


class OverridesProtectionTests(unittest.TestCase):
    def test_extracts_ids_ignores_comments_and_never_modifies_file(self) -> None:
        sample = """
        // Comment referencing id: 777 and SceneId(888)
        /* Block comment with 666: (fog: 1.0) */
        (
            entities: {
                1: (fog_density: 0.05),
                42: (note: "fake id: 555 and SceneId(444)"),
                99: (light_intensity: 8.0),
            },
            extra: [
                (id: 105, value: 1.0),
            ],
        )
        """
        self.assertEqual(exp.extract_override_scene_ids(sample), [1, 42, 99, 105])

        with tempfile.TemporaryDirectory() as tmp:
            overrides = Path(tmp) / "barn.overrides.ron"
            overrides.write_text(sample, encoding="utf-8")
            before_sha, before_size = exp.sha256_file(overrides)

            warnings = exp.check_overrides_orphans(
                overrides,
                valid_scene_ids={1, 42},
                overrides_rel="scenes/barn.overrides.ron",
            )
            self.assertEqual(len(warnings), 2)
            self.assertIn("SceneId(99)", warnings[0])
            self.assertIn("SceneId(105)", warnings[1])

            after_sha, after_size = exp.sha256_file(overrides)
            self.assertEqual((before_sha, before_size), (after_sha, after_size))
            self.assertEqual(
                before_sha,
                hashlib.sha256(sample.encode("utf-8")).hexdigest(),
            )


class CliParsingTests(unittest.TestCase):
    def test_legacy_and_scene_modes(self) -> None:
        self.assertEqual(
            exp.parse_cli_args(["blender", "--", "/tmp/out.glb"]),
            {"mode": "legacy", "output": "/tmp/out.glb"},
        )
        self.assertEqual(
            exp.parse_cli_args(
                ["blender", "--", "--project", "/tmp/proj", "--scene", "OldBarn", "--save-ids"]
            ),
            {
                "mode": "scene",
                "project": "/tmp/proj",
                "scene": "OldBarn",
                "save_ids": True,
            },
        )
        with self.assertRaises(ValueError):
            exp.parse_cli_args(["blender", "--"])


if __name__ == "__main__":
    unittest.main()
