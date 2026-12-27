"""Generate the shared tool schemas for Blender and the stdio server."""

import json
from pathlib import Path

tools = []


def tool(key, desc, optional=None, **args):
    props = dict(args)
    required = list(args)
    if optional:
        props.update(optional)
    tools.append(
        dict(
            name="blender_" + key,
            description=desc,
            inputSchema=dict(
                type="object",
                properties=props,
                required=required,
                additionalProperties=False,
            ),
        )
    )


def num(a, b, t="number"):
    return dict(type=t, minimum=a, maximum=b)


def enum(*a):
    return dict(type="string", enum=list(a))


def boolean():
    return dict(type="boolean")


def string(lo=1, hi=60):
    return dict(type="string", minLength=lo, maxLength=hi)


def arr(item, lo, hi):
    return dict(type="array", items=item, minItems=lo, maxItems=hi)


FACS_52 = (
    "browDownLeft",
    "browDownRight",
    "browInnerUp",
    "browOuterUpLeft",
    "browOuterUpRight",
    "cheekPuff",
    "cheekSquintLeft",
    "cheekSquintRight",
    "eyeBlinkLeft",
    "eyeBlinkRight",
    "eyeLookDownLeft",
    "eyeLookDownRight",
    "eyeLookInLeft",
    "eyeLookInRight",
    "eyeLookOutLeft",
    "eyeLookOutRight",
    "eyeLookUpLeft",
    "eyeLookUpRight",
    "eyeSquintLeft",
    "eyeSquintRight",
    "eyeWideLeft",
    "eyeWideRight",
    "jawForward",
    "jawLeft",
    "jawOpen",
    "jawRight",
    "mouthClose",
    "mouthDimpleLeft",
    "mouthDimpleRight",
    "mouthFrownLeft",
    "mouthFrownRight",
    "mouthFunnel",
    "mouthLeft",
    "mouthLowerDownLeft",
    "mouthLowerDownRight",
    "mouthPressLeft",
    "mouthPressRight",
    "mouthPucker",
    "mouthRight",
    "mouthRollLower",
    "mouthRollUpper",
    "mouthShrugLower",
    "mouthShrugUpper",
    "mouthSmileLeft",
    "mouthSmileRight",
    "mouthStretchLeft",
    "mouthStretchRight",
    "mouthUpperUpLeft",
    "mouthUpperUpRight",
    "noseSneerLeft",
    "noseSneerRight",
    "tongueOut",
)
assert len(FACS_52) == 52 and len(set(FACS_52)) == 52

name = string(1, 60)
ident = string(1, 120)
opt_ident = string(0, 120)
path_str = string(1, 512)
opt_path = string(0, 512)
vec = arr(num(-1000, 1000), 3, 3)
bounds_vec = arr(num(0.01, 1000), 3, 3)
rgb = arr(num(0, 1), 3, 3)
ints = num(0, 9999999, "integer")

pack_enum = enum("core", "ep01", "ep02", "ep03", "ep04", "ep05", "ep06")
timeline_enum = enum("inherit", "all", "past", "present", "ash", "double_exposure")
quality_tier_enum = enum("inherit", "all", "rt_only", "fallback_baked")
light_class_enum = enum("cold_light", "flame_ash")
marker_kind_enum = enum(
    "none",
    "collider_box",
    "collider_capsule",
    "collider_convex",
    "collider_trimesh",
    "trigger",
    "audio_emitter",
    "spawn_point",
    "nav_walkable",
    "nav_obstacle",
)

# ---------------------------------------------------------------------------
# Existing 13 tools (backwards-compatible; blender_facs expanded to 52 ARKit)
# ---------------------------------------------------------------------------

tool("scene", "Inspect visible meshes, counts, modifiers and shape keys.")
tool(
    "primitive",
    "Add a greybox primitive at a Blender XYZ location.",
    name=name,
    kind=enum("cube", "sphere", "cylinder"),
    location=vec,
    size=num(0.001, 100),
)
tool(
    "mesh",
    "Create an indexed triangle mesh with zero-based indices and Blender XYZ coordinates.",
    name=name,
    vertices=arr(vec, 3, 4096),
    triangles=arr(arr(ints, 3, 3), 1, 8192),
)
tool(
    "transform",
    "Set local location, Euler rotation in radians and scale.",
    object=name,
    location=vec,
    rotation=vec,
    scale=arr(num(0.001, 100), 3, 3),
)
tool(
    "modifier",
    "Add a modifier with bevel width or solidify thickness in local units.",
    object=name,
    name=name,
    kind=enum("BEVEL", "SOLIDIFY"),
    amount=num(0.0001, 10),
)
tool(
    "remove_modifier",
    "Remove a Ferrix-prefixed modifier by full name.",
    object=name,
    name=name,
)
tool(
    "geometry_nodes",
    "Add a procedural face extrusion Geometry Nodes modifier with local offset.",
    object=name,
    offset=num(-10, 10),
)
tool(
    "unwrap",
    "Mark seams above an angle in degrees and unwrap to a new UV map.",
    object=name,
    angle=num(1, 179),
)
tool(
    "pack",
    "Pack islands on the active UV map with a fractional margin.",
    object=name,
    margin=num(0, 0.2),
)
tool(
    "bake",
    "Bake ambient occlusion with Cycles into a packed image. Requires active UVs. Blocks Blender during baking.",
    object=name,
    resolution=num(32, 1024, "integer"),
)
tool(
    "weights",
    "Assign vertices a weight in a named vertex group.",
    object=name,
    group=name,
    vertices=arr(ints, 1, 4096),
    weight=num(0, 1),
)
tool(
    "facs",
    "Create a facial action shape key from a painted group and XYZ displacement, or set influence on an existing key.",
    object=name,
    channel=enum(*FACS_52),
    group=name,
    offset=vec,
    value=num(0, 1),
)
tool(
    "export",
    "Export one mesh and its armature to a new GLB under .ferrix_exports beside the saved blend file.",
    object=name,
)

# ---------------------------------------------------------------------------
# Phase 4 expanded tool suite (13 new tools; 26 blender_* tools total)
# ---------------------------------------------------------------------------

tool(
    "scene_tree",
    "Inspect collections, objects, SceneIds, ferrix.* tags, polycounts, materials, and active timeline visibility.",
    optional=dict(collection=ident),
)
tool(
    "collection_scaffold",
    "Create or verify standard Ferrix CORE_*, STATE_*, TIER_*, and MARK_* collections with Blender 5.0 color tags.",
)
tool(
    "move_to_collection",
    "Move one or more objects into a target Ferrix collection (creating it if needed).",
    optional=dict(unlink_others=boolean()),
    objects=arr(ident, 1, 256),
    collection=ident,
)
tool(
    "set_ferrix_props",
    "Batch-set Ferrix metadata properties (pack, timeline, quality_tier, light_class, marker_kind, triggers, audio, material) on one or more objects.",
    optional=dict(
        pack=pack_enum,
        timeline=timeline_enum,
        quality_tier=quality_tier_enum,
        light_class=light_class_enum,
        marker_kind=marker_kind_enum,
        hook_id=opt_ident,
        script_file=opt_path,
        once=boolean(),
        audio_cue=opt_ident,
        mimic_slot=opt_ident,
        audio_inner_radius=num(0, 1000),
        audio_outer_radius=num(0, 1000),
        audio_occlusion_weight=num(0, 1),
        material_slot_0=opt_path,
    ),
    objects=arr(ident, 1, 256),
)
tool(
    "assign_scene_ids",
    "Assign deterministic monotonic positive SceneIds to all untagged exportable scene objects.",
)
tool(
    "place_marker",
    "Spawn a pre-tagged MARK_Triggers, MARK_Audio, MARK_Spawns, or MARK_Nav empty with bounds/radii and Ferrix metadata.",
    optional=dict(
        bounds=bounds_vec,
        yaw=num(-360, 360),
        inner_radius=num(0, 1000),
        outer_radius=num(0, 1000),
        occlusion_weight=num(0, 1),
        timeline=timeline_enum,
        pack=pack_enum,
        hook_id=opt_ident,
        script_file=opt_path,
        once=boolean(),
        audio_cue=opt_ident,
        mimic_slot=opt_ident,
    ),
    name=ident,
    kind=enum("trigger", "audio_emitter", "spawn_point", "nav_walkable", "nav_obstacle"),
    location=vec,
)
tool(
    "generate_collision_proxies",
    "Generate box, convex-hull, or decimated trimesh collision proxies in MARK_Collision tagged for Ferrix physics.",
    optional=dict(
        decimate_ratio=num(0.05, 1.0),
        pack=pack_enum,
        timeline=timeline_enum,
    ),
    objects=arr(ident, 1, 64),
    kind=enum("box", "convex_hull", "trimesh"),
)
tool(
    "batch_normalize",
    "Normalize object, mesh, material, and image names to lowercase ASCII snake_case and optionally apply rotation/scale on static meshes.",
    optional=dict(
        objects=arr(ident, 1, 512),
        apply_transforms=boolean(),
        normalize_materials=boolean(),
        normalize_images=boolean(),
    ),
)
tool(
    "duplicate_timeline_variant",
    "Copy objects from a source collection into a target timeline collection with distinct monotonic SceneIds.",
    optional=dict(
        objects=arr(ident, 1, 256),
        suffix=string(1, 40),
    ),
    source_collection=ident,
    target_collection=ident,
)
tool(
    "pbr_material",
    "Create or update a Principled BSDF PBR material ready for glTF 2.0 and optional Ferrix .mat.ron export.",
    optional=dict(
        base_color=rgb,
        roughness=num(0, 1),
        metallic=num(0, 1),
        emission_color=rgb,
        emission_strength=num(0, 100),
        object=ident,
        mat_ron_path=path_str,
        project_dir=path_str,
    ),
    name=ident,
)
tool(
    "bake_maps",
    "Bake AO, NORMAL, and/or ROUGHNESS maps with Cycles up to 4096x4096, saving to disk or packing into the blend.",
    optional=dict(
        samples=num(1, 64, "integer"),
        out_dir=path_str,
    ),
    object=ident,
    maps=arr(enum("AO", "NORMAL", "ROUGHNESS"), 1, 3),
    resolution=num(32, 4096, "integer"),
)
tool(
    "validate_scene",
    "Run Ferrix pre-export scene validation diagnostics and optionally invoke ferrix check.",
    optional=dict(
        project_dir=path_str,
        run_cli_check=boolean(),
    ),
)
tool(
    "export_scene",
    "Export the multi-collection scene into split/instanced GLBs and scenes/<level>.ron without overwriting .overrides.ron.",
    optional=dict(
        project_dir=path_str,
        scene_name=ident,
        save_ids=boolean(),
    ),
)

assert len(tools) == 26 and len({t["name"] for t in tools}) == 26

with (
    Path(__file__)
    .with_name("ferrix_blender")
    .joinpath("tools.json")
    .open("w", encoding="utf-8", newline="\n")
) as _f:
    _f.write("[\n" + ",\n".join(json.dumps(t) for t in tools) + "\n]\n")
