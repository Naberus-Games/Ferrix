"""Blender 5.0 custom properties, collection scaffolding, and timeline viewport controls.

Pure-Python helpers (`STANDARD_COLLECTIONS`, `detect_project_dir`, normalization tables)
are cleanly importable without ``bpy`` for headless CI tests.
"""

from __future__ import annotations

import math
from pathlib import Path
import re
from typing import Any

try:
    import bpy
except ImportError:  # pragma: no cover - pure-Python test environment
    bpy = None  # type: ignore[assignment]

STANDARD_COLLECTIONS: list[tuple[str, str]] = [
    ("CORE_Base", "COLOR_05"),
    ("STATE_Past", "COLOR_04"),
    ("STATE_Present", "COLOR_03"),
    ("STATE_Ash", "COLOR_01"),
    ("STATE_DoubleExposure", "COLOR_06"),
    ("TIER_RT_Only", "COLOR_07"),
    ("TIER_Fallback_Baked", "COLOR_08"),
    ("MARK_Collision", "COLOR_02"),
    ("MARK_Triggers", "COLOR_01"),
    ("MARK_Audio", "COLOR_06"),
    ("MARK_Spawns", "COLOR_04"),
    ("MARK_Nav", "COLOR_05"),
]

STATE_COLLECTION_MAP: dict[str, str] = {
    "past": "STATE_Past",
    "present": "STATE_Present",
    "ash": "STATE_Ash",
    "double_exposure": "STATE_DoubleExposure",
}

PACK_ENUM_ITEMS: list[tuple[str, str, str]] = [
    ("core", "Core", "Shared core game assets"),
    ("ep01", "Ep01", "Episode 1 pack"),
    ("ep02", "Ep02", "Episode 2 pack"),
    ("ep03", "Ep03", "Episode 3 pack"),
    ("ep04", "Ep04", "Episode 4 pack"),
    ("ep05", "Ep05", "Episode 5 pack"),
    ("ep06", "Ep06", "Episode 6 pack"),
]

TIMELINE_ENUM_ITEMS: list[tuple[str, str, str]] = [
    ("inherit", "Inherit", "Inherit timeline from parent collection"),
    ("all", "All", "Visible across all timelines"),
    ("past", "Past", "Past timeline state"),
    ("present", "Present", "Present timeline state"),
    ("ash", "Ash", "Ash nightmare timeline state"),
    ("double_exposure", "DoubleExposure", "Timeline bleed state"),
]

VIEWPORT_TIMELINE_ENUM_ITEMS: list[tuple[str, str, str]] = [
    ("all", "All", "Show all timeline collections"),
    ("past", "Past", "Preview STATE_Past and CORE_Base"),
    ("present", "Present", "Preview STATE_Present and CORE_Base"),
    ("ash", "Ash", "Preview STATE_Ash and CORE_Base"),
    ("double_exposure", "DoubleExposure", "Preview Past + Present + DoubleExposure bleed"),
]

QUALITY_TIER_ENUM_ITEMS: list[tuple[str, str, str]] = [
    ("inherit", "Inherit", "Inherit quality tier from parent collection"),
    ("all", "All", "Active in all quality tiers"),
    ("rt_only", "RT Only", "Ray-traced high-tier detail only"),
    ("fallback_baked", "Fallback Baked", "Fallback baked lighting tier only"),
]

LIGHT_CLASS_ENUM_ITEMS: list[tuple[str, str, str]] = [
    ("cold_light", "Cold Light", "LED/flashlight/arc light that sears/repels Entity"),
    ("flame_ash", "Flame Ash", "Fireplace/torch/ember light that feeds Entity"),
]

MARKER_KIND_ENUM_ITEMS: list[tuple[str, str, str]] = [
    ("none", "None", "Rendered geometry or inherit marker kind from MARK_* collection"),
    ("collider_box", "Collider Box", "Box collision proxy"),
    ("collider_capsule", "Collider Capsule", "Capsule collision proxy"),
    ("collider_convex", "Collider Convex", "Convex hull collision proxy"),
    ("collider_trimesh", "Collider TriMesh", "Triangle mesh collision proxy"),
    ("trigger", "Trigger Volume", "Gameplay or scare trigger volume"),
    ("audio_emitter", "Audio Emitter", "Spatial audio or voice mimicry emitter"),
    ("spawn_point", "Spawn Point", "Player or NPC spawn point"),
    ("nav_walkable", "Nav Walkable", "Walkable navigation surface"),
    ("nav_obstacle", "Nav Obstacle", "Navigation obstacle or blocker"),
]

VALID_PACKS = {item[0] for item in PACK_ENUM_ITEMS}
VALID_TIMELINES = {item[0] for item in TIMELINE_ENUM_ITEMS}
VALID_VIEWPORT_TIMELINES = {item[0] for item in VIEWPORT_TIMELINE_ENUM_ITEMS}
VALID_QUALITY_TIERS = {item[0] for item in QUALITY_TIER_ENUM_ITEMS}
VALID_LIGHT_CLASSES = {item[0] for item in LIGHT_CLASS_ENUM_ITEMS}
VALID_MARKER_KINDS = {item[0] for item in MARKER_KIND_ENUM_ITEMS}

_TIMELINE_ALIASES: dict[str, str] = {
    "inherit": "inherit",
    "all": "all",
    "past": "past",
    "present": "present",
    "ash": "ash",
    "double_exposure": "double_exposure",
    "doubleexposure": "double_exposure",
    "bleed": "double_exposure",
}

_QUALITY_TIER_ALIASES: dict[str, str] = {
    "inherit": "inherit",
    "all": "all",
    "rt_only": "rt_only",
    "rtonly": "rt_only",
    "fallback_baked": "fallback_baked",
    "fallbackbaked": "fallback_baked",
}

_LIGHT_CLASS_ALIASES: dict[str, str] = {
    "cold_light": "cold_light",
    "coldlight": "cold_light",
    "flame_ash": "flame_ash",
    "flameash": "flame_ash",
}

_MARKER_KIND_ALIASES: dict[str, str] = {
    "none": "none",
    "collider_box": "collider_box",
    "box": "collider_box",
    "collider_capsule": "collider_capsule",
    "capsule": "collider_capsule",
    "collider_convex": "collider_convex",
    "convex": "collider_convex",
    "convex_hull": "collider_convex",
    "collider_trimesh": "collider_trimesh",
    "trimesh": "collider_trimesh",
    "tri_mesh": "collider_trimesh",
    "trigger": "trigger",
    "audio_emitter": "audio_emitter",
    "audio": "audio_emitter",
    "audio_marker": "audio_emitter",
    "spawn_point": "spawn_point",
    "spawn": "spawn_point",
    "nav_walkable": "nav_walkable",
    "walkable": "nav_walkable",
    "nav_obstacle": "nav_obstacle",
    "obstacle": "nav_obstacle",
}

_MAX_BLENDER_INT = 2_147_483_647
_SYNCING_PROPS = False
_SYNCING_TIMELINE = False


def _norm_token(value: Any) -> str:
    if value is None:
        return ""
    return re.sub(r"[\s\-]+", "_", str(value).strip().lower())


def parse_scene_id(value: Any) -> int | None:
    """Parse a positive integer SceneId (>= 1) from int, float, or numeric string."""
    if value is None or isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value if value >= 1 else None
    if isinstance(value, float):
        if math.isfinite(value) and value >= 1.0 and value.is_integer():
            return int(value)
        return None
    if isinstance(value, str):
        text = value.strip()
        if text.isdigit():
            parsed = int(text)
            return parsed if parsed >= 1 else None
    return None


def _as_bool(value: Any, default: bool = False) -> bool:
    if value is None:
        return default
    if isinstance(value, bool):
        return value
    if isinstance(value, (int, float)):
        return bool(value)
    token = str(value).strip().lower()
    if token in ("true", "1", "yes", "on"):
        return True
    if token in ("false", "0", "no", "off"):
        return False
    return default


def _as_float(value: Any, default: float) -> float:
    if value is None or isinstance(value, bool):
        return default
    try:
        num = float(value)
    except (TypeError, ValueError):
        return default
    return num if math.isfinite(num) else default


def _normalize_enum(
    value: Any,
    aliases: dict[str, str],
    field_name: str,
    *,
    strict: bool = False,
    default: str,
) -> str:
    token = _norm_token(value)
    if token in aliases:
        return aliases[token]
    if strict:
        allowed = sorted(set(aliases.values()))
        raise ValueError(f"Invalid {field_name} {value!r}; expected one of {allowed}")
    return default


def _normalize_pack(value: Any, *, strict: bool = False, default: str = "core") -> str:
    token = _norm_token(value)
    if token in VALID_PACKS:
        return token
    if strict:
        raise ValueError(
            f"Invalid pack {value!r}; expected one of {sorted(VALID_PACKS)}"
        )
    return default


def detect_project_dir(blend_filepath: str) -> str:
    """Walk up parent directories from ``blend_filepath`` looking for ``.ferrix/project.ron``."""
    if not blend_filepath:
        return ""
    raw = str(blend_filepath).strip()
    if not raw:
        return ""
    if bpy is not None and raw.startswith("//"):
        raw = bpy.path.abspath(raw)
    path = Path(raw).expanduser()
    try:
        resolved = path.resolve()
    except OSError:
        resolved = path
    start = resolved if resolved.is_dir() else resolved.parent
    for candidate in (start, *start.parents):
        if (candidate / ".ferrix" / "project.ron").is_file():
            return str(candidate)
    return ""


def _collection_tree_contains(root: Any, target: Any) -> bool:
    if root == target:
        return True
    for child in root.children:
        if _collection_tree_contains(child, target):
            return True
    return False


def scaffold_collections(scene: Any) -> dict[str, Any]:
    """Create or verify all 12 standard Ferrix collections with Blender 5.0 color tags."""
    if bpy is None:
        raise RuntimeError("scaffold_collections requires Blender (bpy)")
    if scene is None:
        scene = bpy.context.scene
    created: list[str] = []
    existing: list[str] = []
    collections_meta: list[dict[str, str]] = []
    for name, color_tag in STANDARD_COLLECTIONS:
        col = bpy.data.collections.get(name)
        if col is None:
            col = bpy.data.collections.new(name)
            scene.collection.children.link(col)
            created.append(name)
        else:
            if not _collection_tree_contains(scene.collection, col):
                scene.collection.children.link(col)
            existing.append(name)
        if hasattr(col, "color_tag"):
            col.color_tag = color_tag
        collections_meta.append({"name": name, "color_tag": color_tag})
    return {
        "created": created,
        "existing": existing,
        "collections": collections_meta,
    }


def _set_layer_collection_visibility(
    layer_col: Any,
    visibility_by_name: dict[str, bool],
) -> None:
    col_name = layer_col.collection.name
    if col_name in visibility_by_name:
        layer_col.hide_viewport = not visibility_by_name[col_name]
    for child in layer_col.children:
        _set_layer_collection_visibility(child, visibility_by_name)


def _walk_scene_collections(root: Any) -> list[Any]:
    found: list[Any] = []
    seen: set[Any] = set()

    def walk(col: Any) -> None:
        if col in seen:
            return
        seen.add(col)
        found.append(col)
        for child in col.children:
            walk(child)

    walk(root)
    return found


def apply_viewport_timeline(scene: Any, timeline: str) -> dict[str, Any]:
    """Toggle ``STATE_*`` collection viewport visibility for a Ferrix timeline mode.

    Matches ``ferrix_scene::TimelineState::is_visible_in``:
    - ``all``: all ``STATE_*`` collections visible
    - ``past``: ``STATE_Past`` visible; other ``STATE_*`` hidden
    - ``present``: ``STATE_Present`` visible; other ``STATE_*`` hidden
    - ``ash``: ``STATE_Ash`` visible; other ``STATE_*`` hidden
    - ``double_exposure``: ``STATE_Past``, ``STATE_Present``, and ``STATE_DoubleExposure``
      visible; ``STATE_Ash`` hidden
    """
    global _SYNCING_TIMELINE
    if bpy is None:
        raise RuntimeError("apply_viewport_timeline requires Blender (bpy)")
    if scene is None:
        scene = bpy.context.scene

    normalized = _normalize_enum(
        timeline,
        {
            "all": "all",
            "past": "past",
            "present": "present",
            "ash": "ash",
            "double_exposure": "double_exposure",
            "doubleexposure": "double_exposure",
            "bleed": "double_exposure",
        },
        "timeline",
        strict=True,
        default="all",
    )

    if normalized == "all":
        vis_map = {
            "CORE_Base": True,
            "STATE_Past": True,
            "STATE_Present": True,
            "STATE_Ash": True,
            "STATE_DoubleExposure": True,
        }
    elif normalized == "past":
        vis_map = {
            "CORE_Base": True,
            "STATE_Past": True,
            "STATE_Present": False,
            "STATE_Ash": False,
            "STATE_DoubleExposure": False,
        }
    elif normalized == "present":
        vis_map = {
            "CORE_Base": True,
            "STATE_Past": False,
            "STATE_Present": True,
            "STATE_Ash": False,
            "STATE_DoubleExposure": False,
        }
    elif normalized == "ash":
        vis_map = {
            "CORE_Base": True,
            "STATE_Past": False,
            "STATE_Present": False,
            "STATE_Ash": True,
            "STATE_DoubleExposure": False,
        }
    else:  # double_exposure
        vis_map = {
            "CORE_Base": True,
            "STATE_Past": True,
            "STATE_Present": True,
            "STATE_Ash": False,
            "STATE_DoubleExposure": True,
        }

    visible: list[str] = []
    hidden: list[str] = []
    for col in _walk_scene_collections(scene.collection):
        if col.name in vis_map:
            show = vis_map[col.name]
            col.hide_viewport = not show
            if show:
                visible.append(col.name)
            else:
                hidden.append(col.name)

    for view_layer in getattr(scene, "view_layers", ()):
        _set_layer_collection_visibility(view_layer.layer_collection, vis_map)

    if hasattr(scene, "ferrix") and not _SYNCING_TIMELINE:
        _SYNCING_TIMELINE = True
        try:
            if scene.ferrix.viewport_timeline != normalized:
                scene.ferrix.viewport_timeline = normalized
        finally:
            _SYNCING_TIMELINE = False

    return {
        "timeline": normalized,
        "visible": sorted(visible),
        "hidden": sorted(hidden),
    }


def _read_custom_key(obj: Any, *names: str) -> tuple[bool, Any]:
    for name in names:
        for key in (f"ferrix.{name}", f"ferrix_{name}"):
            if key in obj and obj[key] is not None:
                return True, obj[key]
    return False, None


def _store_scene_id_custom(obj: Any, sid: int | None) -> None:
    if sid is None:
        for key in ("ferrix.scene_id", "ferrix_scene_id"):
            if key in obj:
                del obj[key]
        return
    obj["ferrix.scene_id"] = sid if sid <= _MAX_BLENDER_INT else str(sid)


def read_ferrix_props(obj: Any) -> dict[str, Any]:
    """Read all Ferrix object properties without mutating ``obj`` (safe inside UI draw)."""
    pg = getattr(obj, "ferrix", None)

    result: dict[str, Any] = {
        "scene_id": parse_scene_id(getattr(pg, "scene_id", None)) if pg else None,
        "pack": getattr(pg, "pack", "core") if pg else "core",
        "timeline": getattr(pg, "timeline", "inherit") if pg else "inherit",
        "quality_tier": getattr(pg, "quality_tier", "inherit") if pg else "inherit",
        "light_class": getattr(pg, "light_class", "cold_light") if pg else "cold_light",
        "marker_kind": getattr(pg, "marker_kind", "none") if pg else "none",
        "hook_id": str(getattr(pg, "hook_id", "")) if pg else "",
        "script_file": str(getattr(pg, "script_file", "")) if pg else "",
        "once": bool(getattr(pg, "once", False)) if pg else False,
        "audio_cue": str(getattr(pg, "audio_cue", "")) if pg else "",
        "mimic_slot": str(getattr(pg, "mimic_slot", "")) if pg else "",
        "audio_inner_radius": float(getattr(pg, "audio_inner_radius", 2.0)) if pg else 2.0,
        "audio_outer_radius": float(getattr(pg, "audio_outer_radius", 12.0)) if pg else 12.0,
        "audio_occlusion_weight": float(getattr(pg, "audio_occlusion_weight", 0.5))
        if pg
        else 0.5,
        "material_slot_0": str(getattr(pg, "material_slot_0", "")) if pg else "",
    }

    found, val = _read_custom_key(obj, "scene_id")
    if found:
        parsed = parse_scene_id(val)
        if parsed is not None:
            result["scene_id"] = parsed

    found, val = _read_custom_key(obj, "pack")
    if found:
        result["pack"] = _normalize_pack(val, default=result["pack"])

    found, val = _read_custom_key(obj, "timeline")
    if found:
        result["timeline"] = _normalize_enum(
            val, _TIMELINE_ALIASES, "timeline", default=result["timeline"]
        )

    found, val = _read_custom_key(obj, "quality_tier")
    if found:
        result["quality_tier"] = _normalize_enum(
            val, _QUALITY_TIER_ALIASES, "quality_tier", default=result["quality_tier"]
        )

    found, val = _read_custom_key(obj, "light_class")
    if found:
        result["light_class"] = _normalize_enum(
            val, _LIGHT_CLASS_ALIASES, "light_class", default=result["light_class"]
        )

    found, val = _read_custom_key(obj, "marker_kind")
    if found:
        result["marker_kind"] = _normalize_enum(
            val, _MARKER_KIND_ALIASES, "marker_kind", default=result["marker_kind"]
        )

    found, val = _read_custom_key(obj, "hook_id")
    if found:
        result["hook_id"] = str(val).strip()

    found, val = _read_custom_key(obj, "script_file", "script_hook")
    if found:
        result["script_file"] = str(val).strip()

    found, val = _read_custom_key(obj, "once")
    if found:
        result["once"] = _as_bool(val, result["once"])

    found, val = _read_custom_key(obj, "audio_cue", "cue_id")
    if found:
        result["audio_cue"] = str(val).strip()

    found, val = _read_custom_key(obj, "mimic_slot")
    if found:
        result["mimic_slot"] = str(val).strip()

    found, val = _read_custom_key(obj, "audio_inner_radius", "inner_radius")
    if found:
        result["audio_inner_radius"] = max(0.0, _as_float(val, result["audio_inner_radius"]))

    found, val = _read_custom_key(obj, "audio_outer_radius", "outer_radius")
    if found:
        result["audio_outer_radius"] = max(0.0, _as_float(val, result["audio_outer_radius"]))

    found, val = _read_custom_key(obj, "audio_occlusion_weight", "occlusion_weight")
    if found:
        result["audio_occlusion_weight"] = max(
            0.0, min(1.0, _as_float(val, result["audio_occlusion_weight"]))
        )

    found, val = _read_custom_key(obj, "material_slot_0")
    if found:
        result["material_slot_0"] = str(val).strip()

    return result


def sync_props_to_custom(obj: Any) -> None:
    """Copy typed ``obj.ferrix.*`` properties onto ``obj["ferrix.*"]`` custom properties."""
    pg = getattr(obj, "ferrix", None)
    if pg is None:
        return

    sid = parse_scene_id(pg.scene_id)
    if sid is not None:
        _store_scene_id_custom(obj, sid)
    elif pg.scene_id == "" and "ferrix.scene_id" in obj:
        _store_scene_id_custom(obj, None)

    obj["ferrix.pack"] = pg.pack
    obj["ferrix.timeline"] = pg.timeline
    obj["ferrix.quality_tier"] = pg.quality_tier
    obj["ferrix.marker_kind"] = pg.marker_kind

    if getattr(obj, "type", "") == "LIGHT" or "ferrix.light_class" in obj or pg.light_class != "cold_light":
        obj["ferrix.light_class"] = pg.light_class

    if pg.hook_id or "ferrix.hook_id" in obj:
        obj["ferrix.hook_id"] = pg.hook_id
    if pg.script_file or "ferrix.script_file" in obj:
        obj["ferrix.script_file"] = pg.script_file
    if pg.once or "ferrix.once" in obj or pg.marker_kind == "trigger":
        obj["ferrix.once"] = bool(pg.once)

    if pg.audio_cue or "ferrix.audio_cue" in obj:
        obj["ferrix.audio_cue"] = pg.audio_cue
    if pg.mimic_slot or "ferrix.mimic_slot" in obj:
        obj["ferrix.mimic_slot"] = pg.mimic_slot

    audio_relevant = (
        pg.marker_kind == "audio_emitter"
        or bool(pg.audio_cue)
        or any(
            k in obj
            for k in (
                "ferrix.audio_inner_radius",
                "ferrix.audio_outer_radius",
                "ferrix.audio_occlusion_weight",
                "ferrix.inner_radius",
                "ferrix.outer_radius",
                "ferrix.occlusion_weight",
            )
        )
        or abs(pg.audio_inner_radius - 2.0) > 1e-6
        or abs(pg.audio_outer_radius - 12.0) > 1e-6
        or abs(pg.audio_occlusion_weight - 0.5) > 1e-6
    )
    if audio_relevant:
        inner_r = float(pg.audio_inner_radius)
        outer_r = float(pg.audio_outer_radius)
        occ = float(pg.audio_occlusion_weight)
        obj["ferrix.audio_inner_radius"] = inner_r
        obj["ferrix.inner_radius"] = inner_r
        obj["ferrix.audio_outer_radius"] = outer_r
        obj["ferrix.outer_radius"] = outer_r
        obj["ferrix.audio_occlusion_weight"] = occ
        obj["ferrix.occlusion_weight"] = occ

    if pg.material_slot_0 or "ferrix.material_slot_0" in obj:
        obj["ferrix.material_slot_0"] = pg.material_slot_0


def sync_custom_to_props(obj: Any) -> None:
    """Copy ``obj["ferrix.*"]`` custom properties onto typed ``obj.ferrix.*`` properties."""
    global _SYNCING_PROPS
    pg = getattr(obj, "ferrix", None)
    if pg is None:
        return
    values = read_ferrix_props(obj)
    _SYNCING_PROPS = True
    try:
        pg.scene_id = "" if values["scene_id"] is None else str(values["scene_id"])
        pg.pack = values["pack"]
        pg.timeline = values["timeline"]
        pg.quality_tier = values["quality_tier"]
        pg.light_class = values["light_class"]
        pg.marker_kind = values["marker_kind"]
        pg.hook_id = values["hook_id"]
        pg.script_file = values["script_file"]
        pg.once = bool(values["once"])
        pg.audio_cue = values["audio_cue"]
        pg.mimic_slot = values["mimic_slot"]
        pg.audio_inner_radius = float(values["audio_inner_radius"])
        pg.audio_outer_radius = float(values["audio_outer_radius"])
        pg.audio_occlusion_weight = float(values["audio_occlusion_weight"])
        pg.material_slot_0 = values["material_slot_0"]
    finally:
        _SYNCING_PROPS = False


_UPDATE_KEY_ALIASES: dict[str, str] = {
    "scene_id": "scene_id",
    "pack": "pack",
    "timeline": "timeline",
    "quality_tier": "quality_tier",
    "light_class": "light_class",
    "marker_kind": "marker_kind",
    "hook_id": "hook_id",
    "script_file": "script_file",
    "script_hook": "script_file",
    "once": "once",
    "audio_cue": "audio_cue",
    "cue_id": "audio_cue",
    "mimic_slot": "mimic_slot",
    "audio_inner_radius": "audio_inner_radius",
    "inner_radius": "audio_inner_radius",
    "audio_outer_radius": "audio_outer_radius",
    "outer_radius": "audio_outer_radius",
    "audio_occlusion_weight": "audio_occlusion_weight",
    "occlusion_weight": "audio_occlusion_weight",
    "material_slot_0": "material_slot_0",
}


def write_ferrix_props(obj: Any, updates: dict[str, Any]) -> dict[str, Any]:
    """Apply any subset of Ferrix property keys onto both ``obj.ferrix.*`` and ``obj["ferrix.*"]``."""
    global _SYNCING_PROPS
    if not isinstance(updates, dict):
        raise ValueError("updates must be a dict")

    canonical: dict[str, Any] = {}
    for raw_key, raw_val in updates.items():
        if raw_key not in _UPDATE_KEY_ALIASES:
            raise ValueError(f"Unknown Ferrix property key: {raw_key!r}")
        canonical[_UPDATE_KEY_ALIASES[raw_key]] = raw_val

    pg = getattr(obj, "ferrix", None)
    if pg is not None:
        sync_custom_to_props(obj)

    _SYNCING_PROPS = True
    try:
        if "scene_id" in canonical:
            raw_sid = canonical["scene_id"]
            if raw_sid is None or raw_sid == "" or raw_sid == 0:
                if pg is not None:
                    pg.scene_id = ""
                _store_scene_id_custom(obj, None)
            else:
                sid = parse_scene_id(raw_sid)
                if sid is None:
                    raise ValueError(f"Invalid scene_id {raw_sid!r}; expected positive integer")
                if pg is not None:
                    pg.scene_id = str(sid)
                _store_scene_id_custom(obj, sid)

        if "pack" in canonical:
            pack = _normalize_pack(canonical["pack"], strict=True)
            if pg is not None:
                pg.pack = pack
            obj["ferrix.pack"] = pack

        if "timeline" in canonical:
            timeline = _normalize_enum(
                canonical["timeline"], _TIMELINE_ALIASES, "timeline", strict=True, default="inherit"
            )
            if pg is not None:
                pg.timeline = timeline
            obj["ferrix.timeline"] = timeline

        if "quality_tier" in canonical:
            tier = _normalize_enum(
                canonical["quality_tier"],
                _QUALITY_TIER_ALIASES,
                "quality_tier",
                strict=True,
                default="inherit",
            )
            if pg is not None:
                pg.quality_tier = tier
            obj["ferrix.quality_tier"] = tier

        if "light_class" in canonical:
            light_class = _normalize_enum(
                canonical["light_class"],
                _LIGHT_CLASS_ALIASES,
                "light_class",
                strict=True,
                default="cold_light",
            )
            if pg is not None:
                pg.light_class = light_class
            obj["ferrix.light_class"] = light_class

        if "marker_kind" in canonical:
            marker_kind = _normalize_enum(
                canonical["marker_kind"],
                _MARKER_KIND_ALIASES,
                "marker_kind",
                strict=True,
                default="none",
            )
            if pg is not None:
                pg.marker_kind = marker_kind
            obj["ferrix.marker_kind"] = marker_kind

        if "hook_id" in canonical:
            val = "" if canonical["hook_id"] is None else str(canonical["hook_id"]).strip()
            if pg is not None:
                pg.hook_id = val
            obj["ferrix.hook_id"] = val

        if "script_file" in canonical:
            val = "" if canonical["script_file"] is None else str(canonical["script_file"]).strip()
            if pg is not None:
                pg.script_file = val
            obj["ferrix.script_file"] = val

        if "once" in canonical:
            val_b = _as_bool(canonical["once"], False)
            if pg is not None:
                pg.once = val_b
            obj["ferrix.once"] = val_b

        if "audio_cue" in canonical:
            val = "" if canonical["audio_cue"] is None else str(canonical["audio_cue"]).strip()
            if pg is not None:
                pg.audio_cue = val
            obj["ferrix.audio_cue"] = val

        if "mimic_slot" in canonical:
            val = "" if canonical["mimic_slot"] is None else str(canonical["mimic_slot"]).strip()
            if pg is not None:
                pg.mimic_slot = val
            obj["ferrix.mimic_slot"] = val

        if "audio_inner_radius" in canonical:
            inner_r = max(0.0, _as_float(canonical["audio_inner_radius"], 2.0))
            if pg is not None:
                pg.audio_inner_radius = inner_r
            obj["ferrix.audio_inner_radius"] = inner_r
            obj["ferrix.inner_radius"] = inner_r

        if "audio_outer_radius" in canonical:
            outer_r = max(0.0, _as_float(canonical["audio_outer_radius"], 12.0))
            if pg is not None:
                pg.audio_outer_radius = outer_r
            obj["ferrix.audio_outer_radius"] = outer_r
            obj["ferrix.outer_radius"] = outer_r

        if "audio_occlusion_weight" in canonical:
            occ = max(0.0, min(1.0, _as_float(canonical["audio_occlusion_weight"], 0.5)))
            if pg is not None:
                pg.audio_occlusion_weight = occ
            obj["ferrix.audio_occlusion_weight"] = occ
            obj["ferrix.occlusion_weight"] = occ

        if "material_slot_0" in canonical:
            val = (
                ""
                if canonical["material_slot_0"] is None
                else str(canonical["material_slot_0"]).strip()
            )
            if pg is not None:
                pg.material_slot_0 = val
            obj["ferrix.material_slot_0"] = val
    finally:
        _SYNCING_PROPS = False

    return read_ferrix_props(obj)


def _on_object_prop_update(self: Any, _context: Any) -> None:
    if _SYNCING_PROPS:
        return
    owner = getattr(self, "id_data", None)
    if owner is not None:
        sync_props_to_custom(owner)


def _on_viewport_timeline_update(self: Any, _context: Any) -> None:
    if _SYNCING_TIMELINE:
        return
    owner = getattr(self, "id_data", None)
    if owner is not None:
        apply_viewport_timeline(owner, self.viewport_timeline)


def _on_project_dir_update(_self: Any, _context: Any) -> None:
    try:
        from . import server

        server.refresh_session_file()
    except Exception:
        pass


if bpy is not None:

    class FerrixValidationFinding(bpy.types.PropertyGroup):
        severity: bpy.props.StringProperty(name="Severity", default="warning")
        code: bpy.props.StringProperty(name="Code", default="")
        object_name: bpy.props.StringProperty(name="Object", default="")
        message: bpy.props.StringProperty(name="Message", default="")

    class FerrixObjectProps(bpy.types.PropertyGroup):
        scene_id: bpy.props.StringProperty(
            name="SceneId",
            description="Persistent positive u64 SceneId preserved across re-exports",
            default="",
            update=_on_object_prop_update,
        )
        pack: bpy.props.EnumProperty(
            name="Pack",
            description="Episodic asset pack assignment",
            items=PACK_ENUM_ITEMS,
            default="core",
            update=_on_object_prop_update,
        )
        timeline: bpy.props.EnumProperty(
            name="Timeline",
            description="Narrative timeline visibility layer",
            items=TIMELINE_ENUM_ITEMS,
            default="inherit",
            update=_on_object_prop_update,
        )
        quality_tier: bpy.props.EnumProperty(
            name="Quality Tier",
            description="Rendering quality tier filter",
            items=QUALITY_TIER_ENUM_ITEMS,
            default="inherit",
            update=_on_object_prop_update,
        )
        light_class: bpy.props.EnumProperty(
            name="Light Class",
            description="Gameplay light classification (ColdLight repels Entity; FlameAsh feeds Entity)",
            items=LIGHT_CLASS_ENUM_ITEMS,
            default="cold_light",
            update=_on_object_prop_update,
        )
        marker_kind: bpy.props.EnumProperty(
            name="Marker Kind",
            description="Non-rendered gameplay marker or collision proxy type",
            items=MARKER_KIND_ENUM_ITEMS,
            default="none",
            update=_on_object_prop_update,
        )
        hook_id: bpy.props.StringProperty(
            name="Hook ID",
            description="Trigger, audio marker, or spawn identifier",
            default="",
            update=_on_object_prop_update,
        )
        script_file: bpy.props.StringProperty(
            name="Script File",
            description="Project-relative Rhai .fx script path (e.g. scripts/barn_ambush.fx)",
            default="",
            subtype="FILE_PATH",
            update=_on_object_prop_update,
        )
        once: bpy.props.BoolProperty(
            name="Fire Once",
            description="Trigger fires only once when entered",
            default=False,
            update=_on_object_prop_update,
        )
        audio_cue: bpy.props.StringProperty(
            name="Audio Cue",
            description="Dialogue or SFX stem identifier (e.g. ent_mimic_mary_01)",
            default="",
            update=_on_object_prop_update,
        )
        mimic_slot: bpy.props.StringProperty(
            name="Mimic Slot",
            description="Optional Entity voice-mimicry speaker tag (mary, cassidy, hazel, emma, danny)",
            default="",
            update=_on_object_prop_update,
        )
        audio_inner_radius: bpy.props.FloatProperty(
            name="Inner Radius",
            description="Full-volume inner attenuation radius in meters",
            default=2.0,
            min=0.0,
            max=1000.0,
            unit="LENGTH",
            update=_on_object_prop_update,
        )
        audio_outer_radius: bpy.props.FloatProperty(
            name="Outer Radius",
            description="Maximum audible outer attenuation radius in meters",
            default=12.0,
            min=0.0,
            max=1000.0,
            unit="LENGTH",
            update=_on_object_prop_update,
        )
        audio_occlusion_weight: bpy.props.FloatProperty(
            name="Occlusion Weight",
            description="Geometry audio occlusion attenuation weight (0..1)",
            default=0.5,
            min=0.0,
            max=1.0,
            update=_on_object_prop_update,
        )
        material_slot_0: bpy.props.StringProperty(
            name="Material Slot 0",
            description="Optional explicit .mat.ron override path (e.g. assets/materials/wet_fieldstone.mat.ron)",
            default="",
            update=_on_object_prop_update,
        )

    class FerrixSceneProps(bpy.types.PropertyGroup):
        project_dir: bpy.props.StringProperty(
            name="Project Root",
            description="Ferrix project directory containing .ferrix/project.ron",
            default="",
            subtype="DIR_PATH",
            update=_on_project_dir_update,
        )
        auto_export_on_save: bpy.props.BoolProperty(
            name="Auto-Export on Save (Ctrl+S)",
            description="Trigger incremental .glb + scenes/<level>.ron export when saving the .blend file",
            default=False,
        )
        viewport_timeline: bpy.props.EnumProperty(
            name="Viewport Timeline",
            description="Toggle STATE_* collection visibility for live viewport timeline preview",
            items=VIEWPORT_TIMELINE_ENUM_ITEMS,
            default="all",
            update=_on_viewport_timeline_update,
        )
        show_audio_gizmos: bpy.props.BoolProperty(
            name="Show Audio Radii",
            description="Display 3D wireframe spheres for spatial audio emitter inner and outer radii",
            default=False,
        )
        last_export_summary: bpy.props.StringProperty(
            name="Last Export",
            default="",
        )
        validation_ran: bpy.props.BoolProperty(default=False)
        validation_ok: bpy.props.BoolProperty(default=True)
        validation_error_count: bpy.props.IntProperty(default=0)
        validation_warning_count: bpy.props.IntProperty(default=0)
        validation_findings: bpy.props.CollectionProperty(type=FerrixValidationFinding)

    _CLASSES = (
        FerrixValidationFinding,
        FerrixObjectProps,
        FerrixSceneProps,
    )
else:
    _CLASSES = ()


def register() -> None:
    if bpy is None:
        return
    for cls in _CLASSES:
        if not getattr(cls, "is_registered", False):
            bpy.utils.register_class(cls)
    if not hasattr(bpy.types.Object, "ferrix"):
        bpy.types.Object.ferrix = bpy.props.PointerProperty(type=FerrixObjectProps)
    if not hasattr(bpy.types.Scene, "ferrix"):
        bpy.types.Scene.ferrix = bpy.props.PointerProperty(type=FerrixSceneProps)


def unregister() -> None:
    if bpy is None:
        return
    if hasattr(bpy.types.Scene, "ferrix"):
        del bpy.types.Scene.ferrix
    if hasattr(bpy.types.Object, "ferrix"):
        del bpy.types.Object.ferrix
    for cls in reversed(_CLASSES):
        if getattr(cls, "is_registered", False):
            bpy.utils.unregister_class(cls)
