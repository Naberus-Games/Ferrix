"""Bounded authoring operations. Called exclusively from Blender's main thread."""

from __future__ import annotations

import json
from itertools import islice
import math
from pathlib import Path
from typing import Any
import uuid

try:
    import bmesh
    import bpy
    from mathutils import Vector
except ImportError:  # pragma: no cover - pure-Python test environment
    bmesh = None  # type: ignore[assignment]
    bpy = None  # type: ignore[assignment]
    Vector = None  # type: ignore[assignment]

from . import exporter, props, validators

TOOLS: dict[str, dict[str, Any]] = {
    t["name"]: t["inputSchema"]
    for t in json.loads(
        Path(__file__).with_name("tools.json").read_text(encoding="utf-8")
    )
}

READ_ONLY_TOOLS = frozenset(
    {
        "blender_scene",
        "blender_scene_tree",
        "blender_validate_scene",
    }
)

NO_UNDO_TOOLS = READ_ONLY_TOOLS | frozenset(
    {
        "blender_export",
        "blender_export_scene",
    }
)

_STANDARD_COLOR_TAGS = dict(props.STANDARD_COLLECTIONS)

_MARKER_COLLECTION_MAP = {
    "trigger": ("MARK_Triggers", "CUBE"),
    "audio_emitter": ("MARK_Audio", "SPHERE"),
    "spawn_point": ("MARK_Spawns", "SINGLE_ARROW"),
    "nav_walkable": ("MARK_Nav", "PLAIN_AXES"),
    "nav_obstacle": ("MARK_Nav", "CUBE"),
}

_COLLIDER_KIND_TO_MARKER = {
    "box": "collider_box",
    "convex_hull": "collider_convex",
    "trimesh": "collider_trimesh",
}

_TIMELINE_COLLECTION_NAMES = {
    "core_base": "all",
    "state_past": "past",
    "state_present": "present",
    "state_ash": "ash",
    "state_doubleexposure": "double_exposure",
}

_TIMELINE_SUFFIX_MAP = {
    "core_base": "core",
    "state_past": "past",
    "state_present": "present",
    "state_ash": "ash",
    "state_doubleexposure": "bleed",
}


def validate(value: Any, s: dict[str, Any]) -> None:
    """Validate ``value`` against a bounded Ferrix JSON schema."""
    kind = s["type"]
    if kind == "object":
        if type(value) is not dict:
            raise ValueError("Expected argument object")
        prop_schemas = s.get("properties", {})
        required = set(s.get("required", ()))
        keys = set(value)
        if not required.issubset(keys):
            missing = ", ".join(sorted(required - keys))
            raise ValueError(f"Missing required arguments: {missing}")
        if s.get("additionalProperties", True) is False:
            extra = sorted(keys - set(prop_schemas))
            if extra:
                raise ValueError(f"Unexpected arguments: {', '.join(extra)}")
        for k, v in value.items():
            if k in prop_schemas:
                validate(v, prop_schemas[k])
    elif kind == "array":
        if (
            type(value) is not list
            or not s["minItems"] <= len(value) <= s["maxItems"]
        ):
            raise ValueError("Invalid array length")
        item_schema = s["items"]
        for v in value:
            validate(v, item_schema)
    elif kind == "boolean":
        if type(value) is not bool:
            raise ValueError("Expected boolean value")
    elif kind == "string":
        if not isinstance(value, str):
            raise ValueError("Expected string value")
        if any(ord(c) < 32 for c in value):
            raise ValueError("Invalid control character in string")
        min_len = int(s.get("minLength", 0))
        max_len = int(s.get("maxLength", 240))
        if len(value) < min_len or len(value.encode("utf-8")) > max_len:
            raise ValueError("Invalid string length")
        if min_len >= 1 and not value.strip():
            raise ValueError("Expected non-blank string")
        if "enum" in s and value not in s["enum"]:
            raise ValueError("Invalid option")
    elif kind == "integer":
        if type(value) is not int or not s["minimum"] <= value <= s["maximum"]:
            raise ValueError("Invalid integer range")
    elif kind == "number":
        if (
            type(value) not in (int, float)
            or not math.isfinite(value)
            or not s["minimum"] <= value <= s["maximum"]
        ):
            raise ValueError("Invalid numeric range")
    else:
        raise ValueError(f"Unsupported schema type: {kind}")


# ---------------------------------------------------------------------------
# Existing 13 tool helpers
# ---------------------------------------------------------------------------


def summary(o: Any) -> dict[str, Any]:
    keys = o.data.shape_keys
    return dict(
        name=o.name,
        vertices=len(o.data.vertices),
        faces=len(o.data.polygons),
        modifiers=[m.name for m in o.modifiers],
        uv=[u.name for u in o.data.uv_layers],
        shapes=list(keys.key_blocks.keys())[:65] if keys else [],
    )


def geometry(o: Any, offset: float) -> None:
    group = bpy.data.node_groups.new("Ferrix extrusion", "GeometryNodeTree")
    for direction in ["INPUT", "OUTPUT"]:
        group.interface.new_socket(
            name="Geometry", in_out=direction, socket_type="NodeSocketGeometry"
        )
    node = group.nodes.new("GeometryNodeExtrudeMesh")
    node.inputs["Offset Scale"].default_value = offset
    src = group.nodes.new("NodeGroupInput")
    dst = group.nodes.new("NodeGroupOutput")
    src.location.x = -260
    dst.location.x = 260
    group.links.new(src.outputs[0], node.inputs["Mesh"])
    group.links.new(node.outputs["Mesh"], dst.inputs[0])
    o.modifiers.new("Ferrix extrusion", "NODES").node_group = group


def uv(o: Any, a: dict[str, Any]) -> None:
    layers = o.data.uv_layers
    if "angle" in a:
        if len(layers) >= 8:
            raise ValueError("UV layer limit")
        layers.active = layers.new(name="Ferrix")
        bm = bmesh.new()
        try:
            bm.from_mesh(o.data)
            for edge in bm.edges:
                if edge.calc_face_angle(math.pi) >= math.radians(a["angle"]):
                    edge.seam = True
            bm.to_mesh(o.data)
        finally:
            bm.free()
    elif not layers.active:
        raise ValueError("Unwrap first")
    bpy.ops.object.mode_set(mode="EDIT")
    try:
        bpy.ops.mesh.select_all(action="SELECT")
        bpy.ops.uv.select_all(action="SELECT")
        result = (
            bpy.ops.uv.unwrap(method="ANGLE_BASED", margin=0.02)
            if "angle" in a
            else bpy.ops.uv.pack_islands(margin=a["margin"], margin_method="FRACTION")
        )
        if "FINISHED" not in result:
            raise ValueError("UV operation cancelled")
    finally:
        bpy.ops.object.mode_set(mode="OBJECT")


def bake(o: Any, size: int) -> dict[str, Any]:
    if not o.data.uv_layers.active:
        raise ValueError("Unwrap first")
    scene = bpy.context.scene
    old = scene.render.engine, scene.cycles.samples
    mat = bpy.data.materials.new("Ferrix bake")
    image = bpy.data.images.new("Ferrix AO", size, size)
    copy = o.copy()
    mesh = copy.data = o.data.copy()
    hidden = o.hide_render
    try:
        scene.collection.objects.link(copy)
        o.hide_render = True
        copy.hide_render = False
        mesh.materials.clear()
        mesh.materials.append(mat)
        mat.use_nodes = True
        nodes = mat.node_tree.nodes
        nodes.active = nodes.new("ShaderNodeTexImage")
        nodes.active.image = image
        image.colorspace_settings.name = "Non-Color"
        select(copy)
        scene.render.engine = "CYCLES"
        scene.cycles.samples = 4
        if "FINISHED" not in bpy.ops.object.bake(
            type="AO", margin=2, use_selected_to_active=False, save_mode="INTERNAL"
        ):
            raise ValueError("Bake cancelled")
        image.pack()
        image.use_fake_user = True
        return {"image": image.name, "size": size}
    except Exception:
        bpy.data.images.remove(image)
        raise
    finally:
        scene.render.engine, scene.cycles.samples = old
        o.hide_render = hidden
        bpy.data.objects.remove(copy, do_unlink=True)
        bpy.data.meshes.remove(mesh)
        bpy.data.materials.remove(mat)


def facs(o: Any, a: dict[str, Any]) -> None:
    keys = o.data.shape_keys
    key = keys.key_blocks.get(a["channel"]) if keys else None
    if key is None:
        group = o.vertex_groups.get(a["group"])
        if not group:
            raise ValueError("Paint a group first")
        if keys and (not keys.use_relative or len(keys.key_blocks) >= 65):
            raise ValueError("Expected fewer than 64 relative shapes")
        if not keys:
            o.shape_key_add(name="Basis", from_mix=False)
        key = o.shape_key_add(name=a["channel"], from_mix=False)
        delta = Vector(a["offset"])
        for v in o.data.vertices:
            for influence in v.groups:
                if influence.group == group.index:
                    key.data[v.index].co += delta * influence.weight
    key.value = a["value"]


def select(o: Any) -> None:
    bpy.ops.object.select_all(action="DESELECT")
    o.select_set(True)
    bpy.context.view_layer.objects.active = o


# ---------------------------------------------------------------------------
# Phase 4 helpers & 13 new tool implementations
# ---------------------------------------------------------------------------


def _collection_in_tree(root: Any, target: Any) -> bool:
    if root == target:
        return True
    return any(_collection_in_tree(child, target) for child in root.children)


def _get_or_create_collection(scene: Any, col_name: str) -> Any:
    col = bpy.data.collections.get(col_name)
    if col is None:
        col = bpy.data.collections.new(col_name)
        scene.collection.children.link(col)
    elif not _collection_in_tree(scene.collection, col):
        scene.collection.children.link(col)
    if col_name in _STANDARD_COLOR_TAGS and hasattr(col, "color_tag"):
        col.color_tag = _STANDARD_COLOR_TAGS[col_name]
    return col


def _link_object_to_collection(obj: Any, target_col: Any, *, unlink_others: bool) -> None:
    if unlink_others:
        for old_col in list(obj.users_collection):
            if old_col != target_col:
                old_col.objects.unlink(obj)
    if obj.name not in target_col.objects:
        target_col.objects.link(obj)


def _resolve_project_dir(scene: Any, explicit: str | None = None) -> Path | None:
    if explicit and explicit.strip():
        raw = explicit.strip()
        if raw.startswith("//"):
            raw = bpy.path.abspath(raw)
        return Path(raw).expanduser().resolve()
    if hasattr(scene, "ferrix"):
        raw = str(getattr(scene.ferrix, "project_dir", "") or "").strip()
        if raw:
            if raw.startswith("//"):
                raw = bpy.path.abspath(raw)
            return Path(raw).expanduser().resolve()
    detected = props.detect_project_dir(getattr(bpy.data, "filepath", ""))
    if detected:
        return Path(detected).expanduser().resolve()
    if bpy.data.filepath:
        return Path(bpy.data.filepath).resolve().parent
    return None


def _resolve_safe_output_path(raw_path: str, base_dir: Path | None) -> Path:
    text = raw_path.strip()
    if text.startswith("//"):
        text = bpy.path.abspath(text)
    candidate = Path(text).expanduser()
    if ".." in candidate.parts:
        raise ValueError("Path must not contain '..' segments")
    if candidate.is_absolute():
        return candidate.resolve()
    if base_dir is None:
        raise ValueError(
            "Set project_dir (or scene.ferrix.project_dir) or save the blend file first"
        )
    resolved_base = base_dir.resolve()
    resolved = (resolved_base / candidate).resolve()
    try:
        resolved.relative_to(resolved_base)
    except ValueError as exc:
        raise ValueError("Output path escapes project directory") from exc
    return resolved


def _unique_name(existing_names: set[str], desired: str, current: str | None = None) -> str:
    if current is not None and desired == current:
        return current
    if desired not in existing_names:
        return desired
    idx = 2
    while f"{desired}_{idx}" in existing_names:
        idx += 1
    return f"{desired}_{idx}"


def _scene_tree(a: dict[str, Any]) -> dict[str, Any]:
    scene = bpy.context.scene
    col_filter = a.get("collection")
    if col_filter is not None:
        root_col = bpy.data.collections.get(col_filter)
        if root_col is None:
            raise ValueError(f"Collection '{col_filter}' not found")
    else:
        root_col = scene.collection

    layer_hidden: dict[str, bool] = {}

    def walk_layer(lc: Any) -> None:
        layer_hidden[lc.collection.name] = bool(lc.hide_viewport)
        for child in lc.children:
            walk_layer(child)

    if bpy.context.view_layer is not None:
        walk_layer(bpy.context.view_layer.layer_collection)

    collections_out: list[dict[str, Any]] = []
    seen_cols: set[Any] = set()
    scoped_objects: dict[str, Any] = {}

    def walk_col(col: Any) -> None:
        if col in seen_cols:
            return
        seen_cols.add(col)
        obj_names = sorted(o.name for o in col.objects)
        for obj in col.objects:
            scoped_objects[obj.name] = obj
        hidden = bool(col.hide_viewport) or layer_hidden.get(col.name, False)
        collections_out.append(
            {
                "name": col.name,
                "color_tag": str(getattr(col, "color_tag", "NONE")),
                "hide_viewport": hidden,
                "visible": not hidden,
                "children": [child.name for child in col.children],
                "objects": obj_names,
            }
        )
        for child in col.children:
            walk_col(child)

    walk_col(root_col)

    ancestors = exporter.build_collection_ancestors(scene)
    objects_out: list[dict[str, Any]] = []
    for name in islice(sorted(scoped_objects), 500):
        obj = scoped_objects[name]
        fprops = props.read_ferrix_props(obj)
        col_names, col_props = exporter.object_collections_and_props(obj, ancestors)
        obj_props = exporter._extract_id_props(obj)
        route = exporter.resolve_routing(
            col_names,
            obj_props,
            object_name=obj.name,
            collection_props=col_props,
        )
        entry: dict[str, Any] = {
            "name": obj.name,
            "type": obj.type,
            "scene_id": fprops["scene_id"],
            "collections": sorted(c.name for c in obj.users_collection),
            "visible": bool(obj.visible_get()),
            "location": [round(float(v), 6) for v in obj.location],
            "ferrix": fprops,
            "resolved": {
                "timeline": route["timeline"],
                "pack": route["pack"],
                "quality_tier": route["quality_tier"],
                "light_class": route["light_class"],
                "marker_kind": route["marker_kind"],
            },
        }
        if obj.type == "MESH" and obj.data is not None:
            mesh = obj.data
            tris = sum(max(0, len(p.vertices) - 2) for p in mesh.polygons)
            entry["vertices"] = len(mesh.vertices)
            entry["polygons"] = len(mesh.polygons)
            entry["triangles"] = tris
            entry["materials"] = [m.name for m in mesh.materials if m is not None]
            entry["uv_layers"] = [u.name for u in mesh.uv_layers]
            entry["shape_keys"] = (
                len(mesh.shape_keys.key_blocks) if mesh.shape_keys else 0
            )
        else:
            entry["vertices"] = 0
            entry["polygons"] = 0
            entry["triangles"] = 0
            entry["materials"] = []
        objects_out.append(entry)

    active_timeline = (
        str(scene.ferrix.viewport_timeline)
        if hasattr(scene, "ferrix")
        else "all"
    )
    proj_dir = _resolve_project_dir(scene)
    return {
        "scene": exporter.resolve_scene_name(scene),
        "blend_filepath": bpy.data.filepath,
        "project_dir": str(proj_dir) if proj_dir else "",
        "viewport_timeline": active_timeline,
        "collections": collections_out,
        "objects": objects_out,
    }


def _move_to_collection(a: dict[str, Any]) -> dict[str, Any]:
    scene = bpy.context.scene
    objs: list[Any] = []
    for obj_name in a["objects"]:
        obj = bpy.data.objects.get(obj_name)
        if obj is None:
            raise ValueError(f"Object '{obj_name}' not found")
        objs.append(obj)
    target_col = _get_or_create_collection(scene, a["collection"])
    unlink_others = bool(a.get("unlink_others", True))
    for obj in objs:
        _link_object_to_collection(obj, target_col, unlink_others=unlink_others)
    return {
        "collection": target_col.name,
        "moved": [obj.name for obj in objs],
        "unlink_others": unlink_others,
    }


def _set_ferrix_props(a: dict[str, Any]) -> dict[str, Any]:
    objs: list[Any] = []
    for obj_name in a["objects"]:
        obj = bpy.data.objects.get(obj_name)
        if obj is None:
            raise ValueError(f"Object '{obj_name}' not found")
        objs.append(obj)
    updates = {k: v for k, v in a.items() if k != "objects"}
    updated: list[dict[str, Any]] = []
    for obj in objs:
        fprops = props.write_ferrix_props(obj, updates)
        updated.append({"name": obj.name, "ferrix": fprops})
    return {"updated": updated, "count": len(updated)}


def _assign_scene_ids() -> dict[str, Any]:
    scene = bpy.context.scene
    exportable, _ = exporter._exportable_objects_for_scene(scene, visible_only=False)
    before = {obj.name: exporter._obj_read_scene_id(obj) for obj in exportable}
    warnings: list[str] = []
    ids = exporter.assign_missing_scene_ids(scene, objects=exportable, warnings=warnings)
    assigned_count = sum(1 for name, sid in ids.items() if before.get(name) != sid)
    return {
        "assigned": assigned_count,
        "total": len(ids),
        "ids": ids,
        "warnings": warnings,
    }


def _place_marker(a: dict[str, Any]) -> dict[str, Any]:
    scene = bpy.context.scene
    kind = a["kind"]
    col_name, display_type = _MARKER_COLLECTION_MAP[kind]
    col = _get_or_create_collection(scene, col_name)

    obj = bpy.data.objects.new(a["name"], None)
    col.objects.link(obj)
    obj.empty_display_type = display_type
    obj.location = tuple(float(v) for v in a["location"])

    if "bounds" in a:
        bx, by, bz = (float(v) for v in a["bounds"])
        obj.empty_display_size = 1.0
        obj.scale = (bx, by, bz)
        obj["ferrix.bounds"] = [bx, by, bz]
    elif kind == "audio_emitter" and "outer_radius" in a:
        obj.empty_display_size = max(0.1, float(a["outer_radius"]))
    else:
        obj.empty_display_size = 1.0

    if "yaw" in a:
        yaw = float(a["yaw"])
        obj.rotation_mode = "XYZ"
        obj.rotation_euler = (0.0, 0.0, yaw)
        obj["ferrix.yaw"] = yaw

    sid = exporter.next_scene_id(scene)
    updates: dict[str, Any] = {
        "scene_id": sid,
        "marker_kind": kind,
    }
    for src_key, dst_key in (
        ("timeline", "timeline"),
        ("pack", "pack"),
        ("hook_id", "hook_id"),
        ("script_file", "script_file"),
        ("once", "once"),
        ("audio_cue", "audio_cue"),
        ("mimic_slot", "mimic_slot"),
        ("inner_radius", "audio_inner_radius"),
        ("outer_radius", "audio_outer_radius"),
        ("occlusion_weight", "audio_occlusion_weight"),
    ):
        if src_key in a:
            updates[dst_key] = a[src_key]

    fprops = props.write_ferrix_props(obj, updates)
    return {
        "name": obj.name,
        "scene_id": fprops["scene_id"],
        "kind": kind,
        "collection": col.name,
        "location": [round(float(v), 6) for v in obj.location],
        "ferrix": fprops,
    }


def _generate_collision_proxies(a: dict[str, Any]) -> dict[str, Any]:
    scene = bpy.context.scene
    sources: list[Any] = []
    for obj_name in a["objects"]:
        obj = bpy.data.objects.get(obj_name)
        if obj is None or obj.type != "MESH" or obj.data is None:
            raise ValueError(f"Expected mesh object '{obj_name}'")
        if len(obj.data.vertices) == 0:
            raise ValueError(f"Mesh object '{obj_name}' has no vertices")
        sources.append(obj)

    kind = a["kind"]
    marker_kind = _COLLIDER_KIND_TO_MARKER[kind]
    decimate_ratio = float(a.get("decimate_ratio", 1.0))
    col = _get_or_create_collection(scene, "MARK_Collision")
    depsgraph = bpy.context.evaluated_depsgraph_get()

    created_proxies: list[dict[str, Any]] = []
    existing_obj_names = {o.name for o in bpy.data.objects}

    for src in sources:
        base_name = f"{exporter.to_snake_case(src.name)}_col_{kind}"
        proxy_name = _unique_name(existing_obj_names, base_name)
        existing_obj_names.add(proxy_name)

        eval_obj = src.evaluated_get(depsgraph)
        eval_mesh = eval_obj.to_mesh()
        try:
            world_pts = [src.matrix_world @ v.co for v in eval_mesh.vertices]
            if not world_pts:
                raise ValueError(f"Evaluated mesh '{src.name}' has no vertices")
            min_v = Vector(
                (
                    min(p.x for p in world_pts),
                    min(p.y for p in world_pts),
                    min(p.z for p in world_pts),
                )
            )
            max_v = Vector(
                (
                    max(p.x for p in world_pts),
                    max(p.y for p in world_pts),
                    max(p.z for p in world_pts),
                )
            )
            center = (min_v + max_v) * 0.5
            extents = max_v - min_v

            proxy_mesh = bpy.data.meshes.new(proxy_name)
            if kind == "box":
                bm = bmesh.new()
                try:
                    bmesh.ops.create_cube(bm, size=1.0)
                    bm.to_mesh(proxy_mesh)
                finally:
                    bm.free()
                proxy = bpy.data.objects.new(proxy_name, proxy_mesh)
                proxy.location = center
                proxy.rotation_euler = (0.0, 0.0, 0.0)
                proxy.scale = (
                    max(float(extents.x), 0.001),
                    max(float(extents.y), 0.001),
                    max(float(extents.z), 0.001),
                )
            elif kind == "convex_hull":
                bm = bmesh.new()
                try:
                    bm.from_mesh(eval_mesh)
                    bmesh.ops.transform(bm, matrix=src.matrix_world, verts=bm.verts)
                    for v in bm.verts:
                        v.co -= center
                    hull_res = bmesh.ops.convex_hull(bm, input=list(bm.verts))
                    to_delete = list(hull_res.get("geom_interior", ())) + list(
                        hull_res.get("geom_unused", ())
                    )
                    if to_delete:
                        bmesh.ops.delete(bm, geom=to_delete, context="VERTS")
                    bm.normal_update()
                    bm.to_mesh(proxy_mesh)
                finally:
                    bm.free()
                proxy = bpy.data.objects.new(proxy_name, proxy_mesh)
                proxy.location = center
                proxy.rotation_euler = (0.0, 0.0, 0.0)
                proxy.scale = (1.0, 1.0, 1.0)
            else:  # trimesh
                bm = bmesh.new()
                try:
                    bm.from_mesh(eval_mesh)
                    bmesh.ops.transform(bm, matrix=src.matrix_world, verts=bm.verts)
                    for v in bm.verts:
                        v.co -= center
                    bmesh.ops.triangulate(bm, faces=list(bm.faces))
                    bm.normal_update()
                    bm.to_mesh(proxy_mesh)
                finally:
                    bm.free()
                proxy = bpy.data.objects.new(proxy_name, proxy_mesh)
                proxy.location = center
                proxy.rotation_euler = (0.0, 0.0, 0.0)
                proxy.scale = (1.0, 1.0, 1.0)
        finally:
            eval_obj.to_mesh_clear()

        col.objects.link(proxy)
        proxy.display_type = "WIRE"

        if kind == "trimesh" and decimate_ratio < 0.999 and len(proxy.data.polygons) > 4:
            mod = proxy.modifiers.new("FerrixDecimate", "DECIMATE")
            mod.ratio = decimate_ratio
            bpy.context.view_layer.update()
            dg2 = bpy.context.evaluated_depsgraph_get()
            dec_eval = proxy.evaluated_get(dg2)
            dec_mesh = dec_eval.to_mesh()
            try:
                baked = bpy.data.meshes.new(proxy_name + "_dec")
                bm = bmesh.new()
                try:
                    bm.from_mesh(dec_mesh)
                    bm.to_mesh(baked)
                finally:
                    bm.free()
                old_mesh = proxy.data
                proxy.modifiers.remove(mod)
                proxy.data = baked
                baked.name = proxy_name
                bpy.data.meshes.remove(old_mesh)
            finally:
                dec_eval.to_mesh_clear()

        src_fprops = props.read_ferrix_props(src)
        sid = exporter.next_scene_id(scene)
        updates = {
            "scene_id": sid,
            "marker_kind": marker_kind,
            "pack": a.get("pack", src_fprops["pack"]),
            "timeline": a.get("timeline", src_fprops["timeline"]),
        }
        fprops = props.write_ferrix_props(proxy, updates)
        created_proxies.append(
            {
                "name": proxy.name,
                "source": src.name,
                "scene_id": fprops["scene_id"],
                "vertices": len(proxy.data.vertices),
                "faces": len(proxy.data.polygons),
            }
        )

    return {
        "collection": col.name,
        "kind": kind,
        "marker_kind": marker_kind,
        "proxies": created_proxies,
    }


def _batch_normalize(a: dict[str, Any]) -> dict[str, Any]:
    scene = bpy.context.scene
    apply_transforms = bool(a.get("apply_transforms", False))
    normalize_materials = bool(a.get("normalize_materials", True))
    normalize_images = bool(a.get("normalize_images", True))

    if "objects" in a:
        targets: list[Any] = []
        for obj_name in a["objects"]:
            obj = bpy.data.objects.get(obj_name)
            if obj is None:
                raise ValueError(f"Object '{obj_name}' not found")
            targets.append(obj)
    else:
        targets = sorted(scene.objects, key=lambda o: o.name)

    renamed_objects: list[dict[str, str]] = []
    renamed_meshes: list[dict[str, str]] = []
    renamed_materials: list[dict[str, str]] = []
    renamed_images: list[dict[str, str]] = []
    applied_transforms: list[str] = []
    skipped_transforms: list[dict[str, str]] = []

    obj_names = {o.name for o in bpy.data.objects}
    mesh_names = {m.name for m in bpy.data.meshes}
    visited_meshes: set[Any] = set()

    for obj in targets:
        if obj.library is None:
            desired = exporter.to_snake_case(obj.name)
            if obj.name != desired:
                old_name = obj.name
                obj_names.discard(old_name)
                new_name = _unique_name(obj_names, desired)
                obj.name = new_name
                obj_names.add(obj.name)
                renamed_objects.append({"from": old_name, "to": obj.name})

        if (
            obj.type == "MESH"
            and obj.data is not None
            and obj.data.library is None
            and obj.data not in visited_meshes
        ):
            visited_meshes.add(obj.data)
            desired_mesh = exporter.to_snake_case(obj.data.name)
            if obj.data.name != desired_mesh:
                old_mesh = obj.data.name
                mesh_names.discard(old_mesh)
                new_mesh = _unique_name(mesh_names, desired_mesh)
                obj.data.name = new_mesh
                mesh_names.add(obj.data.name)
                renamed_meshes.append({"from": old_mesh, "to": obj.data.name})

        if apply_transforms and obj.type == "MESH" and obj.data is not None:
            if obj.library or obj.data.library:
                skipped_transforms.append({"object": obj.name, "reason": "linked_library"})
            elif obj.find_armature() is not None:
                skipped_transforms.append({"object": obj.name, "reason": "has_armature"})
            elif obj.data.shape_keys:
                skipped_transforms.append({"object": obj.name, "reason": "has_shape_keys"})
            elif obj.data.users > 1:
                skipped_transforms.append({"object": obj.name, "reason": "multi_user_mesh"})
            elif not obj.visible_get() or obj.hide_select:
                skipped_transforms.append({"object": obj.name, "reason": "not_selectable"})
            else:
                select(obj)
                res = bpy.ops.object.transform_apply(
                    location=False, rotation=True, scale=True
                )
                if "FINISHED" in res:
                    applied_transforms.append(obj.name)

    if normalize_materials:
        if "objects" in a:
            mats = []
            seen_mats: set[Any] = set()
            for obj in targets:
                if obj.type == "MESH" and obj.data is not None:
                    for mat in obj.data.materials:
                        if mat is not None and mat not in seen_mats:
                            seen_mats.add(mat)
                            mats.append(mat)
        else:
            mats = sorted(bpy.data.materials, key=lambda m: m.name)
        mat_names = {m.name for m in bpy.data.materials}
        for mat in mats:
            if mat.library is not None:
                continue
            desired = exporter.to_snake_case(mat.name)
            if mat.name != desired:
                old_mat = mat.name
                mat_names.discard(old_mat)
                new_mat = _unique_name(mat_names, desired)
                mat.name = new_mat
                mat_names.add(mat.name)
                renamed_materials.append({"from": old_mat, "to": mat.name})

    if normalize_images:
        img_names = {img.name for img in bpy.data.images}
        for img in sorted(bpy.data.images, key=lambda i: i.name):
            if img.library is not None or img.name in ("Render Result", "Viewer Node"):
                continue
            desired = exporter.to_snake_case(img.name)
            if img.name != desired:
                old_img = img.name
                img_names.discard(old_img)
                new_img = _unique_name(img_names, desired)
                img.name = new_img
                img_names.add(img.name)
                renamed_images.append({"from": old_img, "to": img.name})

    return {
        "renamed_objects": renamed_objects,
        "renamed_meshes": renamed_meshes,
        "renamed_materials": renamed_materials,
        "renamed_images": renamed_images,
        "applied_transforms": applied_transforms,
        "skipped_transforms": skipped_transforms,
    }


def _duplicate_timeline_variant(a: dict[str, Any]) -> dict[str, Any]:
    scene = bpy.context.scene
    src_col = bpy.data.collections.get(a["source_collection"])
    if src_col is None:
        raise ValueError(f"Source collection '{a['source_collection']}' not found")
    dst_col = _get_or_create_collection(scene, a["target_collection"])

    src_lookup = {o.name: o for o in src_col.all_objects}
    if "objects" in a:
        sources: list[Any] = []
        for obj_name in a["objects"]:
            obj = src_lookup.get(obj_name)
            if obj is None:
                raise ValueError(
                    f"Object '{obj_name}' not found in collection '{src_col.name}'"
                )
            sources.append(obj)
    else:
        sources = sorted(src_col.objects, key=lambda o: o.name)

    if not sources:
        raise ValueError(
            f"No objects found in source collection '{src_col.name}'"
        )

    raw_suffix = a.get("suffix")
    if raw_suffix:
        suffix = exporter.to_snake_case(raw_suffix)
    else:
        suffix = _TIMELINE_SUFFIX_MAP.get(
            dst_col.name.lower(), exporter.to_snake_case(dst_col.name)
        )

    dst_implies_timeline = dst_col.name.lower() in _TIMELINE_COLLECTION_NAMES
    existing_obj_names = {o.name for o in bpy.data.objects}
    duplicated: list[dict[str, Any]] = []

    for src in sources:
        dup = src.copy()
        if src.data is not None:
            dup.data = src.data.copy()
        desired_name = f"{exporter.to_snake_case(src.name)}_{suffix}"
        dup_name = _unique_name(existing_obj_names, desired_name)
        dup.name = dup_name
        existing_obj_names.add(dup.name)
        if dup.data is not None:
            dup.data.name = f"{dup.name}_mesh" if dup.type == "MESH" else dup.name
        dst_col.objects.link(dup)

        new_sid = exporter.next_scene_id(scene)
        updates: dict[str, Any] = {"scene_id": new_sid}
        if dst_implies_timeline:
            updates["timeline"] = "inherit"
        fprops = props.write_ferrix_props(dup, updates)
        duplicated.append(
            {
                "source": src.name,
                "duplicate": dup.name,
                "scene_id": fprops["scene_id"],
            }
        )

    return {
        "source_collection": src_col.name,
        "target_collection": dst_col.name,
        "duplicated": duplicated,
        "count": len(duplicated),
    }


def _format_material_ron(
    mat_name: str,
    base_color: tuple[float, float, float],
    roughness: float,
    metallic: float,
    emission_color: tuple[float, float, float],
    emission_strength: float,
) -> str:
    """Format a Ferrix ``MaterialGraph`` RON file parseable by ``ferrix_bmesh::material``."""
    bc_ron = exporter.ron_vec3(base_color)
    r_ron = exporter.ron_float(roughness)
    m_ron = exporter.ron_float(metallic)
    has_emissive = emission_strength > 1e-6 and any(c > 1e-6 for c in emission_color)

    lines = [
        "(",
        f"    name: {exporter.ron_string(mat_name)},",
        "    nodes: {",
        f"        1: ConstantColor({bc_ron}),",
        f"        2: ConstantScalar({r_ron}),",
        f"        3: ConstantScalar({m_ron}),",
    ]
    if has_emissive:
        em_scaled = (
            emission_color[0] * emission_strength,
            emission_color[1] * emission_strength,
            emission_color[2] * emission_strength,
        )
        lines.append(f"        4: ConstantColor({exporter.ron_vec3(em_scaled)}),")
        lines.append("        5: PbrOutput(")
        lines.append("            base_color: 1,")
        lines.append("            roughness: 2,")
        lines.append("            metallic: 3,")
        lines.append("            emissive: Some(4),")
        lines.append("        ),")
        output_id = 5
    else:
        lines.append("        4: PbrOutput(")
        lines.append("            base_color: 1,")
        lines.append("            roughness: 2,")
        lines.append("            metallic: 3,")
        lines.append("            emissive: None,")
        lines.append("        ),")
        output_id = 4

    lines.extend(["    },", f"    output: Some({output_id}),", ")", ""])
    return "\n".join(lines)


def _pbr_material(a: dict[str, Any]) -> dict[str, Any]:
    scene = bpy.context.scene
    mat_name = a["name"]
    mat = bpy.data.materials.get(mat_name)
    if mat is None:
        mat = bpy.data.materials.new(name=mat_name)
    mat.use_nodes = True
    tree = mat.node_tree
    nodes = tree.nodes

    bsdf = next((n for n in nodes if n.type == "BSDF_PRINCIPLED"), None)
    if bsdf is None:
        nodes.clear()
        bsdf = nodes.new("ShaderNodeBsdfPrincipled")
        out_node = nodes.new("ShaderNodeOutputMaterial")
        tree.links.new(bsdf.outputs["BSDF"], out_node.inputs["Surface"])

    if "base_color" in a:
        r, g, b = (float(v) for v in a["base_color"])
        bsdf.inputs["Base Color"].default_value = (r, g, b, 1.0)
    if "roughness" in a:
        bsdf.inputs["Roughness"].default_value = float(a["roughness"])
    if "metallic" in a:
        bsdf.inputs["Metallic"].default_value = float(a["metallic"])

    em_socket = bsdf.inputs.get("Emission Color") or bsdf.inputs.get("Emission")
    if "emission_color" in a and em_socket is not None:
        er, eg, eb = (float(v) for v in a["emission_color"])
        em_socket.default_value = (er, eg, eb, 1.0)
    em_strength_socket = bsdf.inputs.get("Emission Strength")
    if "emission_strength" in a and em_strength_socket is not None:
        em_strength_socket.default_value = float(a["emission_strength"])

    bc_val = tuple(float(c) for c in bsdf.inputs["Base Color"].default_value[:3])
    rough_val = float(bsdf.inputs["Roughness"].default_value)
    metal_val = float(bsdf.inputs["Metallic"].default_value)
    em_col_val = (
        tuple(float(c) for c in em_socket.default_value[:3])
        if em_socket is not None
        else (0.0, 0.0, 0.0)
    )
    em_str_val = (
        float(em_strength_socket.default_value)
        if em_strength_socket is not None
        else 0.0
    )

    assigned_obj: str | None = None
    if "object" in a:
        obj = bpy.data.objects.get(a["object"])
        if obj is None or obj.type != "MESH" or obj.library or obj.data.library:
            raise ValueError(f"Expected local mesh object '{a['object']}'")
        if len(obj.data.materials) == 0:
            obj.data.materials.append(mat)
        else:
            obj.data.materials[0] = mat
        assigned_obj = obj.name

    exported_ron_path: str | None = None
    if "mat_ron_path" in a:
        base_dir = _resolve_project_dir(scene, a.get("project_dir"))
        ron_path = _resolve_safe_output_path(a["mat_ron_path"], base_dir)
        ron_text = _format_material_ron(
            exporter.to_snake_case(mat.name),
            bc_val,
            rough_val,
            metal_val,
            em_col_val,
            em_str_val,
        )
        exporter._write_text_atomic(ron_path, ron_text)
        exported_ron_path = str(ron_path)

    return {
        "name": mat.name,
        "base_color": [round(c, 6) for c in bc_val],
        "roughness": round(rough_val, 6),
        "metallic": round(metal_val, 6),
        "emission_color": [round(c, 6) for c in em_col_val],
        "emission_strength": round(em_str_val, 6),
        "assigned_object": assigned_obj,
        "mat_ron_path": exported_ron_path,
    }


def _bake_maps(a: dict[str, Any]) -> dict[str, Any]:
    scene = bpy.context.scene
    o = bpy.context.view_layer.objects.get(a["object"])
    if not o or o.type != "MESH" or not o.visible_get() or o.library or o.data.library:
        raise ValueError("Expected a visible local mesh")
    if o.hide_select:
        raise ValueError("Object is not selectable")
    if not o.data.uv_layers.active:
        raise ValueError("Unwrap first")

    unique_maps = list(dict.fromkeys(a["maps"]))
    resolution = int(a["resolution"])
    samples = int(a.get("samples", 4))

    out_dir_path: Path | None = None
    if "out_dir" in a:
        base_dir = _resolve_project_dir(scene)
        out_dir_path = _resolve_safe_output_path(a["out_dir"], base_dir)
        out_dir_path.mkdir(parents=True, exist_ok=True)

    old_engine = scene.render.engine
    old_samples = scene.cycles.samples
    copy = o.copy()
    mesh_copy = copy.data = o.data.copy()
    hidden = o.hide_render
    temp_mats: list[Any] = []
    bake_nodes: list[Any] = []
    created_images: list[Any] = []

    try:
        scene.collection.objects.link(copy)
        o.hide_render = True
        copy.hide_render = False

        orig_mats = [m for m in mesh_copy.materials if m is not None]
        mesh_copy.materials.clear()
        if orig_mats:
            for orig_mat in orig_mats:
                mat_copy = orig_mat.copy()
                mat_copy.use_nodes = True
                temp_mats.append(mat_copy)
                mesh_copy.materials.append(mat_copy)
        else:
            default_mat = bpy.data.materials.new("Ferrix bake default")
            default_mat.use_nodes = True
            temp_mats.append(default_mat)
            mesh_copy.materials.append(default_mat)

        for mat_copy in temp_mats:
            nodes = mat_copy.node_tree.nodes
            img_node = nodes.new("ShaderNodeTexImage")
            nodes.active = img_node
            bake_nodes.append(img_node)

        select(copy)
        scene.render.engine = "CYCLES"
        scene.cycles.samples = samples

        obj_slug = exporter.to_snake_case(o.name)
        baked_results: list[dict[str, Any]] = []

        for map_type in unique_maps:
            img_name = f"{obj_slug}_{map_type.lower()}"
            image = bpy.data.images.new(img_name, resolution, resolution)
            created_images.append(image)
            image.colorspace_settings.name = "Non-Color"
            for node in bake_nodes:
                node.image = image

            if "FINISHED" not in bpy.ops.object.bake(
                type=map_type,
                margin=2,
                use_selected_to_active=False,
                save_mode="INTERNAL",
            ):
                raise ValueError(f"Bake cancelled for {map_type}")

            if out_dir_path is not None:
                out_file = out_dir_path / f"{img_name}.png"
                image.filepath_raw = str(out_file)
                image.file_format = "PNG"
                image.save()
                baked_results.append(
                    {
                        "map": map_type,
                        "image": image.name,
                        "resolution": resolution,
                        "path": str(out_file),
                        "packed": False,
                    }
                )
            else:
                image.pack()
                image.use_fake_user = True
                baked_results.append(
                    {
                        "map": map_type,
                        "image": image.name,
                        "resolution": resolution,
                        "path": None,
                        "packed": True,
                    }
                )

        return {
            "object": o.name,
            "resolution": resolution,
            "samples": samples,
            "baked": baked_results,
        }
    except Exception:
        for img in created_images:
            try:
                bpy.data.images.remove(img)
            except ReferenceError:
                pass
        raise
    finally:
        scene.render.engine = old_engine
        scene.cycles.samples = old_samples
        o.hide_render = hidden
        bpy.data.objects.remove(copy, do_unlink=True)
        bpy.data.meshes.remove(mesh_copy)
        for mat_copy in temp_mats:
            bpy.data.materials.remove(mat_copy)


def _validate_scene(a: dict[str, Any]) -> dict[str, Any]:
    return validators.validate_scene(
        bpy.context.scene,
        project_dir=a.get("project_dir"),
        run_cli_check=bool(a.get("run_cli_check", False)),
    )


def _export_scene(a: dict[str, Any]) -> dict[str, Any]:
    scene = bpy.context.scene
    proj_dir = _resolve_project_dir(scene, a.get("project_dir"))
    if proj_dir is None:
        raise ValueError(
            "Set project_dir (or scene.ferrix.project_dir) or save the blend file first"
        )
    return exporter.export_scene(
        scene,
        str(proj_dir),
        scene_name=a.get("scene_name"),
        save_ids=bool(a.get("save_ids", False)),
    )


# ---------------------------------------------------------------------------
# Tool dispatcher
# ---------------------------------------------------------------------------


def perform(key: str, a: dict[str, Any]) -> Any:
    if key == "scene":
        meshes = (o for o in bpy.context.visible_objects if o.type == "MESH")
        return [summary(o) for o in islice(meshes, 100)]
    if key == "scene_tree":
        return _scene_tree(a)
    if key == "validate_scene":
        return _validate_scene(a)

    if bpy.context.mode != "OBJECT":
        raise ValueError("Switch to Object Mode first")

    # Phase 4 scene-level and batch tools
    if key == "collection_scaffold":
        return props.scaffold_collections(bpy.context.scene)
    if key == "move_to_collection":
        return _move_to_collection(a)
    if key == "set_ferrix_props":
        return _set_ferrix_props(a)
    if key == "assign_scene_ids":
        return _assign_scene_ids()
    if key == "place_marker":
        return _place_marker(a)
    if key == "generate_collision_proxies":
        return _generate_collision_proxies(a)
    if key == "batch_normalize":
        return _batch_normalize(a)
    if key == "duplicate_timeline_variant":
        return _duplicate_timeline_variant(a)
    if key == "pbr_material":
        return _pbr_material(a)
    if key == "bake_maps":
        return _bake_maps(a)
    if key == "export_scene":
        return _export_scene(a)

    # Original creation tools
    if key == "primitive":
        size = a["size"]
        loc = a["location"]
        if a["kind"] == "cube":
            bpy.ops.mesh.primitive_cube_add(size=size, location=loc)
        elif a["kind"] == "sphere":
            bpy.ops.mesh.primitive_uv_sphere_add(radius=size / 2, location=loc)
        else:
            bpy.ops.mesh.primitive_cylinder_add(
                radius=size / 2, depth=size, location=loc
            )
        o = bpy.context.object
        o.name = a["name"]
        return summary(o)
    if key == "mesh":
        if any(
            max(t) >= len(a["vertices"]) or len(set(t)) != 3 for t in a["triangles"]
        ):
            raise ValueError("Invalid triangle")
        mesh = bpy.data.meshes.new(a["name"])
        mesh.from_pydata(a["vertices"], [], a["triangles"])
        mesh.validate()
        o = bpy.data.objects.new(a["name"], mesh)
        bpy.context.collection.objects.link(o)
        return summary(o)

    # Original single-mesh tools
    o = bpy.context.view_layer.objects.get(a["object"])
    if not o or o.type != "MESH" or not o.visible_get() or o.library or o.data.library:
        raise ValueError("Expected a visible local mesh")
    if o.data.users > 1 and key in ("unwrap", "pack", "weights", "facs"):
        raise ValueError("Make the mesh single-user first")
    if o.hide_select:
        raise ValueError("Object is not selectable")
    select(o)
    if key == "transform":
        o.location = a["location"]
        o.rotation_mode = "XYZ"
        o.rotation_euler = a["rotation"]
        o.scale = a["scale"]
    elif key == "modifier":
        m = o.modifiers.new("Ferrix " + a["name"], a["kind"])
        if m.type == "BEVEL":
            m.width = a["amount"]
        else:
            m.thickness = a["amount"]
    elif key == "remove_modifier":
        m = o.modifiers.get(a["name"])
        if not m or not m.name.startswith("Ferrix "):
            raise ValueError("Expected Ferrix modifier")
        o.modifiers.remove(m)
    elif key == "geometry_nodes":
        geometry(o, a["offset"])
    elif key in ("unwrap", "pack"):
        uv(o, a)
    elif key == "bake":
        return bake(o, a["resolution"])
    elif key == "weights":
        if max(a["vertices"]) >= len(o.data.vertices):
            raise ValueError("Invalid vertex")
        group = o.vertex_groups.get(a["group"]) or o.vertex_groups.new(name=a["group"])
        group.add(a["vertices"], a["weight"], "REPLACE")
    elif key == "facs":
        facs(o, a)
    elif key == "export":
        if not bpy.data.filepath:
            raise ValueError("Save the blend file first")
        folder = Path(bpy.data.filepath).parent / ".ferrix_exports"
        if folder.is_symlink():
            raise ValueError("Expected local export folder")
        folder.mkdir(exist_ok=True)
        path = folder / (uuid.uuid4().hex + ".glb")
        rig = o.find_armature()
        if rig:
            rig.select_set(True)
        if "FINISHED" not in bpy.ops.export_scene.gltf(
            filepath=str(path),
            use_selection=True,
            export_format="GLB",
            export_apply=not rig and not o.data.shape_keys,
        ):
            raise ValueError("Export cancelled")
        return {"path": str(path)}
    else:
        raise ValueError("Unknown tool")
    return summary(o)


def call(name: str, args: dict[str, Any]) -> Any:
    if name not in TOOLS:
        raise ValueError("Unknown tool")
    validate(args, TOOLS[name])
    if name in READ_ONLY_TOOLS:
        return perform(name[8:], args)
    selected = list(bpy.context.selected_objects)
    active = bpy.context.view_layer.objects.active
    try:
        result = perform(name[8:], args)
    finally:
        if bpy.context.mode == "OBJECT":
            bpy.ops.object.select_all(action="DESELECT")
            vl_objs = bpy.context.view_layer.objects
            for o in selected:
                try:
                    if o.name in vl_objs and not o.hide_viewport:
                        o.select_set(True)
                except (ReferenceError, RuntimeError):
                    pass
            try:
                if active is not None and active.name in vl_objs:
                    vl_objs.active = active
            except (ReferenceError, RuntimeError):
                pass
    if name not in NO_UNDO_TOOLS and bpy.ops.ed.undo_push.poll():
        bpy.ops.ed.undo_push(message=name)
    return result
