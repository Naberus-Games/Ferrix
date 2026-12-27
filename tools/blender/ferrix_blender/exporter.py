"""Self-contained multi-collection GLB + RON scene exporter for the Ferrix Blender 5.0 add-on.

Matches ``tools/export_glb.py`` schema, Blender-to-Ferrix axis conversion, shared-mesh
instancing, full PBR/tangent/skin/morph glTF export, deterministic RON formatting, and
read-only ``.overrides.ron`` protection. Pure-Python helpers are importable without ``bpy``.
"""

from __future__ import annotations

import hashlib
import math
import os
from pathlib import Path
import re
import sys
import tempfile
from typing import Any, Mapping, Sequence
import unicodedata

try:
    import bpy
except ImportError:  # pragma: no cover - pure-Python test environment
    bpy = None  # type: ignore[assignment]

TIMELINES: dict[str, str] = {
    "all": "All",
    "past": "Past",
    "present": "Present",
    "ash": "Ash",
    "double_exposure": "DoubleExposure",
    "doubleexposure": "DoubleExposure",
    "bleed": "DoubleExposure",
}

TIMELINE_SLUGS: dict[str, str] = {
    "All": "core",
    "Past": "past",
    "Present": "present",
    "Ash": "ash",
    "DoubleExposure": "bleed",
}

PACKS: dict[str, str] = {
    "core": "Core",
    "ep01": "Ep01",
    "ep02": "Ep02",
    "ep03": "Ep03",
    "ep04": "Ep04",
    "ep05": "Ep05",
    "ep06": "Ep06",
}

QUALITY_TIERS: dict[str, str] = {
    "all": "All",
    "rt_only": "RtOnly",
    "rtonly": "RtOnly",
    "fallback_baked": "FallbackBaked",
    "fallbackbaked": "FallbackBaked",
}

LIGHT_CLASSES: dict[str, str] = {
    "cold_light": "ColdLight",
    "coldlight": "ColdLight",
    "flame_ash": "FlameAsh",
    "flameash": "FlameAsh",
}

COLLIDER_SHAPES: dict[str, str] = {
    "collider_box": "Box",
    "collider_capsule": "Capsule",
    "collider_convex": "ConvexHull",
    "collider_trimesh": "TriMesh",
}

MARKER_KIND_ALIASES: dict[str, str] = {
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

COLLECTION_TIMELINES: dict[str, str] = {
    "CORE_Base": "All",
    "STATE_Past": "Past",
    "STATE_Present": "Present",
    "STATE_Ash": "Ash",
    "STATE_DoubleExposure": "DoubleExposure",
}

COLLECTION_TIERS: dict[str, str] = {
    "TIER_RT_Only": "RtOnly",
    "TIER_Fallback_Baked": "FallbackBaked",
}

COLLECTION_MARKERS: dict[str, str] = {
    "MARK_Collision": "collider_box",
    "MARK_Triggers": "trigger",
    "MARK_Audio": "audio_emitter",
    "MARK_Spawns": "spawn_point",
    "MARK_Nav": "nav_walkable",
}

IDENTITY_TRANSFORM: dict[str, tuple[float, ...]] = {
    "translation": (0.0, 0.0, 0.0),
    "rotation": (0.0, 0.0, 0.0, 1.0),
    "scale": (1.0, 1.0, 1.0),
}

_COLLECTION_TIMELINES_LOWER = {k.lower(): v for k, v in COLLECTION_TIMELINES.items()}
_COLLECTION_TIERS_LOWER = {k.lower(): v for k, v in COLLECTION_TIERS.items()}
_COLLECTION_MARKERS_LOWER = {k.lower(): v for k, v in COLLECTION_MARKERS.items()}
_STATE_COLLECTION_NAMES = set(COLLECTION_TIMELINES.keys())
_MAX_BLENDER_INT = 2_147_483_647


def to_snake_case(text: str) -> str:
    """Convert any identifier or filename stem to lowercase ASCII snake_case."""
    ascii_text = (
        unicodedata.normalize("NFKD", str(text))
        .encode("ascii", "ignore")
        .decode("ascii")
    )
    step1 = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", ascii_text)
    step2 = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", step1)
    cleaned = re.sub(r"[^a-zA-Z0-9]+", "_", step2).lower()
    cleaned = re.sub(r"_+", "_", cleaned).strip("_")
    return cleaned or "unnamed"


def clean_float(value: float) -> float:
    """Return a finite float with signed zero and sub-epsilon noise normalized."""
    num = float(value)
    if not math.isfinite(num) or abs(num) < 1e-12:
        return 0.0
    return num


def blender_pos_to_ferrix(pos: Sequence[float]) -> tuple[float, float, float]:
    """Convert Blender (+Z up, +Y forward) position to Ferrix (+Y up, -Z forward)."""
    x, y, z = float(pos[0]), float(pos[1]), float(pos[2])
    return (clean_float(x), clean_float(z), clean_float(-y))


def blender_scale_to_ferrix(scale: Sequence[float]) -> tuple[float, float, float]:
    """Convert Blender (sx, sy, sz) scale to Ferrix (sx, sz, sy)."""
    sx, sy, sz = float(scale[0]), float(scale[1]), float(scale[2])
    return (clean_float(sx), clean_float(sz), clean_float(sy))


def blender_quat_to_ferrix(
    quat_xyzw: Sequence[float],
) -> tuple[float, float, float, float]:
    """Convert Blender unit quaternion (qx, qy, qz, qw) to Ferrix unit (qx, qz, -qy, qw)."""
    qx, qy, qz, qw = (
        float(quat_xyzw[0]),
        float(quat_xyzw[1]),
        float(quat_xyzw[2]),
        float(quat_xyzw[3]),
    )
    fx, fy, fz, fw = qx, qz, -qy, qw
    norm = math.sqrt(fx * fx + fy * fy + fz * fz + fw * fw)
    if not math.isfinite(norm) or norm <= 1e-12:
        return (0.0, 0.0, 0.0, 1.0)
    return (
        clean_float(fx / norm),
        clean_float(fy / norm),
        clean_float(fz / norm),
        clean_float(fw / norm),
    )


def blender_transform_to_ferrix(
    pos: Sequence[float],
    quat_xyzw: Sequence[float],
    scale: Sequence[float],
) -> dict[str, tuple[float, ...]]:
    """Convert Blender translation, XYZW quaternion, and scale to Ferrix Transform dict."""
    return {
        "translation": blender_pos_to_ferrix(pos),
        "rotation": blender_quat_to_ferrix(quat_xyzw),
        "scale": blender_scale_to_ferrix(scale),
    }


def ferrix_quat_to_yaw(quat_xyzw: Sequence[float]) -> float:
    """Compute +Y yaw angle in radians from a Ferrix unit XYZW quaternion (-Z forward)."""
    x, y, z, w = (
        float(quat_xyzw[0]),
        float(quat_xyzw[1]),
        float(quat_xyzw[2]),
        float(quat_xyzw[3]),
    )
    fwd_x = -2.0 * (w * y + x * z)
    fwd_z = -1.0 + 2.0 * (x * x + y * y)
    if abs(fwd_x) < 1e-9 and abs(fwd_z) < 1e-9:
        return 0.0
    return clean_float(math.atan2(-fwd_x, -fwd_z))


def get_ferrix_prop(
    props: Mapping[str, Any],
    name: str,
    default: Any = None,
) -> Any:
    """Read a custom property supporting both ``ferrix.<name>`` and ``ferrix_<name>``."""
    for key in (f"ferrix.{name}", f"ferrix_{name}", name):
        if key in props and props[key] is not None:
            return props[key]
    return default


def parse_scene_id(value: Any) -> int | None:
    """Parse a valid positive integer SceneId (>= 1) from int or numeric string."""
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


def _norm_key(value: Any) -> str:
    if value is None:
        return ""
    return re.sub(r"[\s\-]+", "_", str(value).strip().lower())


def normalize_timeline(value: Any, default: str = "All") -> str:
    key = _norm_key(value)
    if not key or key == "inherit":
        return default
    return TIMELINES.get(key, default)


def normalize_pack(value: Any, default: str = "Core") -> str:
    key = _norm_key(value)
    if not key:
        return default
    return PACKS.get(key, default)


def normalize_quality_tier(value: Any, default: str = "All") -> str:
    key = _norm_key(value)
    if not key or key == "inherit":
        return default
    return QUALITY_TIERS.get(key, default)


def normalize_light_class(value: Any, default: str = "ColdLight") -> str:
    key = _norm_key(value)
    if not key:
        return default
    return LIGHT_CLASSES.get(key, default)


def normalize_marker_kind(value: Any, default: str = "none") -> str:
    key = _norm_key(value)
    if not key:
        return default
    return MARKER_KIND_ALIASES.get(key, default)


def _as_bool(value: Any, default: bool = False) -> bool:
    if value is None:
        return default
    if isinstance(value, bool):
        return value
    if isinstance(value, (int, float)):
        return bool(value)
    key = str(value).strip().lower()
    if key in ("true", "1", "yes", "on"):
        return True
    if key in ("false", "0", "no", "off"):
        return False
    return default


def _as_float(value: Any, default: float) -> float:
    if value is None or isinstance(value, bool):
        return default
    try:
        parsed = float(value)
    except (TypeError, ValueError):
        return default
    return parsed if math.isfinite(parsed) else default


def _as_str(value: Any, default: str = "") -> str:
    if value is None:
        return default
    return str(value).strip()


def resolve_routing(
    collection_names: Sequence[str],
    props: Mapping[str, Any],
    *,
    object_name: str = "",
    collection_props: Sequence[Mapping[str, Any]] = (),
) -> dict[str, Any]:
    """Resolve timeline, pack, quality tier, light class, marker kind, and custom metadata."""
    col_timeline: str | None = None
    col_tier: str | None = None
    col_marker: str | None = None
    col_pack: str = "Core"

    for raw_name in collection_names:
        lowered = str(raw_name).strip().lower()
        if lowered in _COLLECTION_TIMELINES_LOWER:
            candidate = _COLLECTION_TIMELINES_LOWER[lowered]
            if col_timeline is None or (col_timeline == "All" and candidate != "All"):
                col_timeline = candidate
        if lowered in _COLLECTION_TIERS_LOWER and col_tier is None:
            col_tier = _COLLECTION_TIERS_LOWER[lowered]
        if lowered in _COLLECTION_MARKERS_LOWER and col_marker is None:
            col_marker = _COLLECTION_MARKERS_LOWER[lowered]

    lower_obj = object_name.lower()
    if col_marker == "collider_box":
        if "capsule" in lower_obj:
            col_marker = "collider_capsule"
        elif "convex" in lower_obj:
            col_marker = "collider_convex"
        elif "trimesh" in lower_obj or "tri_mesh" in lower_obj:
            col_marker = "collider_trimesh"
    elif col_marker == "nav_walkable":
        if "obstacle" in lower_obj or "blocker" in lower_obj:
            col_marker = "nav_obstacle"

    for cprops in collection_props:
        c_pack = get_ferrix_prop(cprops, "pack")
        if c_pack is not None:
            col_pack = normalize_pack(c_pack, col_pack)
        c_tl = get_ferrix_prop(cprops, "timeline")
        if c_tl is not None:
            col_timeline = normalize_timeline(c_tl, col_timeline or "All")
        c_tier = get_ferrix_prop(cprops, "quality_tier")
        if c_tier is not None:
            col_tier = normalize_quality_tier(c_tier, col_tier or "All")

    timeline = normalize_timeline(
        get_ferrix_prop(props, "timeline"),
        default=col_timeline or "All",
    )
    pack = normalize_pack(get_ferrix_prop(props, "pack"), default=col_pack)
    quality_tier = normalize_quality_tier(
        get_ferrix_prop(props, "quality_tier"),
        default=col_tier or "All",
    )
    light_class = normalize_light_class(
        get_ferrix_prop(props, "light_class"),
        default="ColdLight",
    )

    raw_marker_kind = get_ferrix_prop(props, "marker_kind")
    if raw_marker_kind is not None:
        normalized_mk = normalize_marker_kind(raw_marker_kind, default="none")
        # Treat explicit "none" on an object inside a MARK_* collection as inheriting the collection marker.
        marker_kind = (
            col_marker if (normalized_mk == "none" and col_marker is not None) else normalized_mk
        )
    else:
        marker_kind = col_marker or "none"

    hook_id = _as_str(get_ferrix_prop(props, "hook_id"))
    script_file = _as_str(
        get_ferrix_prop(props, "script_file")
        or get_ferrix_prop(props, "script_hook")
    )
    audio_cue = _as_str(
        get_ferrix_prop(props, "audio_cue") or get_ferrix_prop(props, "cue_id")
    )
    mimic_slot = _as_str(get_ferrix_prop(props, "mimic_slot"))
    material_slot_0 = _as_str(get_ferrix_prop(props, "material_slot_0"))

    raw_inner = get_ferrix_prop(props, "audio_inner_radius")
    if raw_inner is None:
        raw_inner = get_ferrix_prop(props, "inner_radius")
    raw_outer = get_ferrix_prop(props, "audio_outer_radius")
    if raw_outer is None:
        raw_outer = get_ferrix_prop(props, "outer_radius")
    raw_occ = get_ferrix_prop(props, "audio_occlusion_weight")
    if raw_occ is None:
        raw_occ = get_ferrix_prop(props, "occlusion_weight")

    return {
        "timeline": timeline,
        "pack": pack,
        "quality_tier": quality_tier,
        "light_class": light_class,
        "marker_kind": marker_kind,
        "is_marker": marker_kind != "none",
        "hook_id": hook_id,
        "script_file": script_file,
        "audio_cue": audio_cue,
        "mimic_slot": mimic_slot or None,
        "material_slot_0": material_slot_0 or None,
        "once": _as_bool(get_ferrix_prop(props, "once"), False),
        "inner_radius": _as_float(raw_inner, 2.0),
        "outer_radius": _as_float(raw_outer, 12.0),
        "occlusion_weight": _as_float(raw_occ, 0.5),
        "range": get_ferrix_prop(props, "range"),
        "intensity": get_ferrix_prop(props, "intensity"),
        "yaw": get_ferrix_prop(props, "yaw"),
        "bounds": get_ferrix_prop(props, "bounds"),
    }


def bucket_glb_filename(
    scene_snake: str,
    timeline: str,
    pack: str = "Core",
    quality_tier: str = "All",
) -> str:
    """Build deterministic lowercase snake_case GLB filename for a mesh bucket."""
    scene_slug = to_snake_case(scene_snake)
    tl_slug = TIMELINE_SLUGS.get(timeline, "core")
    parts = [scene_slug, tl_slug]
    if pack != "Core":
        parts.append(to_snake_case(pack))
    if quality_tier == "RtOnly":
        parts.append("rt_only")
    elif quality_tier == "FallbackBaked":
        parts.append("fallback_baked")
    return "_".join(parts) + ".glb"


def instanced_glb_filename(
    mesh_name: str,
    used_names: set[str] | None = None,
) -> str:
    """Build deterministic lowercase snake_case filename for a shared instanced mesh."""
    base = f"inst_{to_snake_case(mesh_name)}"
    candidate = base
    suffix = 2
    if used_names is not None:
        while candidate in used_names:
            candidate = f"{base}_{suffix}"
            suffix += 1
        used_names.add(candidate)
    return f"{candidate}.glb"


def ron_float(value: float) -> str:
    """Format a finite float deterministically for RON (always includes decimal point)."""
    num = clean_float(value)
    text = f"{num:.6f}".rstrip("0")
    if text.endswith("."):
        text += "0"
    if text in ("-0.0", "-0"):
        return "0.0"
    return text


def ron_bool(value: bool) -> str:
    return "true" if value else "false"


def ron_string(value: str) -> str:
    """Encode a Python string as a valid RON double-quoted string literal."""
    out: list[str] = ['"']
    for ch in value:
        code = ord(ch)
        if ch == "\\":
            out.append("\\\\")
        elif ch == '"':
            out.append('\\"')
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\r":
            out.append("\\r")
        elif ch == "\t":
            out.append("\\t")
        elif code < 0x20:
            out.append(f"\\u{{{code:x}}}")
        else:
            out.append(ch)
    out.append('"')
    return "".join(out)


def ron_option_string(value: str | None) -> str:
    if value is None or value == "":
        return "None"
    return f"Some({ron_string(value)})"


def ron_vec3(v: Sequence[float]) -> str:
    return f"({ron_float(v[0])}, {ron_float(v[1])}, {ron_float(v[2])})"


def ron_quat(q: Sequence[float]) -> str:
    return (
        f"({ron_float(q[0])}, {ron_float(q[1])}, "
        f"{ron_float(q[2])}, {ron_float(q[3])})"
    )


def ron_mesh(rel_path: str) -> str:
    return f"(file: {ron_string(rel_path)})"


def ron_light(color: Sequence[float], intensity: float, range_: float) -> str:
    return (
        f"(color: {ron_vec3(color)}, "
        f"intensity: {ron_float(intensity)}, "
        f"range: {ron_float(range_)})"
    )


def ron_trigger(
    trigger_id: str,
    bounds: Sequence[float],
    timeline: str,
    once: bool,
    script_hook: str,
) -> str:
    return (
        f"(id: {ron_string(trigger_id)}, "
        f"bounds: {ron_vec3(bounds)}, "
        f"timeline: {timeline}, "
        f"once: {ron_bool(once)}, "
        f"script_hook: {ron_string(script_hook)})"
    )


def ron_audio_marker(
    marker_id: str,
    cue_id: str,
    mimic_slot: str | None,
    inner_radius: float,
    outer_radius: float,
    occlusion_weight: float,
    timeline: str,
) -> str:
    return (
        f"(id: {ron_string(marker_id)}, "
        f"cue_id: {ron_string(cue_id)}, "
        f"mimic_slot: {ron_option_string(mimic_slot)}, "
        f"inner_radius: {ron_float(inner_radius)}, "
        f"outer_radius: {ron_float(outer_radius)}, "
        f"occlusion_weight: {ron_float(occlusion_weight)}, "
        f"timeline: {timeline})"
    )


def ron_collider(shape: str) -> str:
    return f"(shape: {shape})"


def ron_body(shape: str, motion: str = "Fixed") -> str:
    return f"(motion: {motion}, shape: {shape})"


def ron_spawn(spawn_id: str, timeline: str, yaw: float) -> str:
    return (
        f"(id: {ron_string(spawn_id)}, "
        f"timeline: {timeline}, "
        f"yaw: {ron_float(yaw)})"
    )


def ron_nav_marker(kind: str) -> str:
    return f"(kind: {kind})"


def ron_material(primary: str) -> str:
    return f"(primary: Some({ron_string(primary)}))"


def format_scene_ron(entities: Sequence[Mapping[str, Any]]) -> str:
    """Format entities into a deterministic Ferrix v1 Scene RON document (LF endings)."""
    sorted_entities = sorted(entities, key=lambda e: int(e["id"]))
    seen_ids: set[int] = set()
    lines: list[str] = [
        "(",
        "    version: 1,",
        "    kind: Scene,",
        "    entities: [",
    ]
    for ent in sorted_entities:
        eid = int(ent["id"])
        if eid < 1:
            raise ValueError(f"SceneId must be positive, got {eid}")
        if eid in seen_ids:
            raise ValueError(f"Duplicate SceneId({eid}) in scene export")
        seen_ids.add(eid)

        lines.append("        (")
        lines.append(f"            id: {eid},")
        name = ent.get("name")
        if name is not None:
            lines.append(f"            name: Some({ron_string(str(name))}),")
        transform = ent.get("transform")
        if transform is not None:
            lines.append("            transform: Some((")
            lines.append(f"                translation: {ron_vec3(transform['translation'])},")
            lines.append(f"                rotation: {ron_quat(transform['rotation'])},")
            lines.append(f"                scale: {ron_vec3(transform['scale'])},")
            lines.append("            )),")
        raw_components = ent.get("components") or {}
        if isinstance(raw_components, Mapping):
            comp_items = sorted(raw_components.items(), key=lambda kv: kv[0])
        else:
            comp_items = sorted(raw_components, key=lambda kv: kv[0])
        if comp_items:
            seen_keys: set[str] = set()
            lines.append("            components: [")
            for key, value_ron in comp_items:
                if key in seen_keys:
                    raise ValueError(f"Duplicate component key {key!r} on SceneId({eid})")
                seen_keys.add(key)
                lines.append(f"                (key: {ron_string(key)}, value: {value_ron}),")
            lines.append("            ],")
        lines.append("        ),")
    lines.extend(["    ],", ")", ""])
    return "\n".join(lines)


def strip_ron_comments_and_strings(text: str) -> str:
    """Strip RON line/block comments and string literals while keeping structure intact."""
    out: list[str] = []
    n = len(text)
    i = 0
    block_depth = 0
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                i += 2
            elif ch == "*" and nxt == "/":
                block_depth -= 1
                i += 2
                out.append(" ")
            elif ch == "\n":
                out.append("\n")
                i += 1
            else:
                i += 1
            continue
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
            continue
        if ch == "/" and nxt == "*":
            block_depth = 1
            i += 2
            continue
        if ch == '"':
            out.append('""')
            i += 1
            while i < n:
                if text[i] == "\\":
                    i += 2
                    continue
                if text[i] == '"':
                    i += 1
                    break
                i += 1
            continue
        if ch == "r" and (nxt == '"' or nxt == "#"):
            j = i + 1
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                out.append('""')
                end_marker = '"' + ("#" * hashes)
                end_pos = text.find(end_marker, j + 1)
                i = (end_pos + len(end_marker)) if end_pos != -1 else n
                continue
        out.append(ch)
        i += 1
    return "".join(out)


def extract_override_scene_ids(ron_text: str) -> list[int]:
    """Extract all positive SceneIds referenced in a .overrides.ron document."""
    cleaned = strip_ron_comments_and_strings(ron_text)
    ids: set[int] = set()
    for pattern in (
        r"\bSceneId\s*\(\s*(\d+)\s*\)",
        r"\b(?:id|scene_id)\s*:\s*(\d+)\b",
        r"(?:^|[{,\n])\s*(\d+)\s*:",
    ):
        for match in re.finditer(pattern, cleaned):
            val = int(match.group(1))
            if val >= 1:
                ids.add(val)
    return sorted(ids)


def check_overrides_orphans(
    overrides_path: Path,
    valid_scene_ids: set[int],
    overrides_rel: str | None = None,
) -> list[str]:
    """Inspect an existing .overrides.ron (read-only) and warn on deleted SceneIds."""
    if not overrides_path.is_file():
        return []
    label = overrides_rel or overrides_path.name
    try:
        text = overrides_path.read_text(encoding="utf-8")
    except OSError as exc:
        return [f"Could not inspect override file '{label}': {exc}"]
    warnings: list[str] = []
    for sid in extract_override_scene_ids(text):
        if sid not in valid_scene_ids:
            warnings.append(
                f"Override file '{label}' references deleted SceneId({sid})"
            )
    return warnings


def sha256_file(path: Path) -> tuple[str, int]:
    """Return ``(lowercase_64_hex_sha256, byte_size)`` for a file."""
    digest = hashlib.sha256()
    total = 0
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(65536)
            if not chunk:
                break
            digest.update(chunk)
            total += len(chunk)
    return digest.hexdigest(), total


def _write_text_atomic(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=str(path.parent), prefix=".ferrix_tmp_")
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(content)
        os.replace(tmp_path, path)
    except Exception:
        try:
            tmp_path.unlink()
        except OSError:
            pass
        raise


def _obj_name(item: Any) -> str:
    if isinstance(item, Mapping):
        return str(item["name"])
    return str(item.name)


def _obj_read_scene_id(item: Any) -> int | None:
    if isinstance(item, Mapping):
        props = item.get("props")
        if isinstance(props, Mapping):
            val = get_ferrix_prop(props, "scene_id")
            if val is not None:
                return parse_scene_id(val)
        return parse_scene_id(get_ferrix_prop(item, "scene_id"))
    for key in ("ferrix.scene_id", "ferrix_scene_id"):
        if key in item:
            parsed = parse_scene_id(item[key])
            if parsed is not None:
                return parsed
    ferrix_pg = getattr(item, "ferrix", None)
    if ferrix_pg is not None and hasattr(ferrix_pg, "scene_id"):
        return parse_scene_id(getattr(ferrix_pg, "scene_id"))
    return None


def _obj_write_scene_id(item: Any, scene_id: int) -> None:
    if isinstance(item, dict):
        if isinstance(item.get("props"), dict):
            item["props"]["ferrix.scene_id"] = scene_id
        else:
            item["ferrix.scene_id"] = scene_id
        return
    stored: int | str = scene_id if scene_id <= _MAX_BLENDER_INT else str(scene_id)
    item["ferrix.scene_id"] = stored
    ferrix_pg = getattr(item, "ferrix", None)
    if ferrix_pg is not None and hasattr(ferrix_pg, "scene_id"):
        if getattr(ferrix_pg, "scene_id", "") != str(scene_id):
            ferrix_pg.scene_id = str(scene_id)


def _extract_id_props(item: Any) -> dict[str, Any]:
    props: dict[str, Any] = {}
    for key in item.keys():
        if key in ("_RNA_UI", "cycles", "cycles_visibility"):
            continue
        val = item[key]
        if isinstance(val, (str, int, float, bool)):
            props[key] = val
        elif hasattr(val, "__len__") and not isinstance(val, (bytes, bytearray)):
            try:
                props[key] = [float(x) for x in val]
            except (TypeError, ValueError):
                pass
    ferrix_pg = getattr(item, "ferrix", None)
    if ferrix_pg is not None:
        for attr in (
            "scene_id",
            "pack",
            "timeline",
            "quality_tier",
            "light_class",
            "marker_kind",
            "hook_id",
            "script_file",
            "audio_cue",
            "mimic_slot",
            "material_slot_0",
            "once",
            "audio_inner_radius",
            "audio_outer_radius",
            "audio_occlusion_weight",
            "inner_radius",
            "outer_radius",
            "occlusion_weight",
        ):
            if hasattr(ferrix_pg, attr) and f"ferrix.{attr}" not in props:
                val = getattr(ferrix_pg, attr)
                if val not in (None, ""):
                    props[f"ferrix.{attr}"] = val
    return props


def build_collection_ancestors(scene: Any) -> dict[Any, list[Any]]:
    """Map every collection under ``scene.collection`` to its ancestor chain (self -> root)."""
    parents: dict[Any, list[Any]] = {}

    def walk(col: Any, chain: list[Any]) -> None:
        current = [col] + chain
        existing = parents.get(col)
        if existing is None:
            parents[col] = list(current)
        else:
            for item in current:
                if item not in existing:
                    existing.append(item)
        for child in col.children:
            walk(child, current)

    walk(scene.collection, [])
    return parents


def object_collections_and_props(
    obj: Any,
    ancestors: Mapping[Any, list[Any]],
) -> tuple[list[str], list[dict[str, Any]]]:
    """Return ancestor collection names and custom property dicts for a Blender object."""
    names: list[str] = []
    cprops: list[dict[str, Any]] = []
    seen: set[Any] = set()
    for col in sorted(obj.users_collection, key=lambda c: c.name):
        chain = ancestors.get(col, [col])
        for item in chain:
            if item in seen:
                continue
            seen.add(item)
            names.append(item.name)
            extracted = _extract_id_props(item)
            if extracted:
                cprops.append(extracted)
    return names, cprops


def _exportable_objects_for_scene(
    scene: Any,
    *,
    visible_only: bool,
) -> tuple[list[Any], dict[str, dict[str, Any]]]:
    ancestors = build_collection_ancestors(scene)
    exportable: list[Any] = []
    routings: dict[str, dict[str, Any]] = {}
    candidates = sorted(scene.objects, key=lambda o: o.name)
    for obj in candidates:
        if visible_only and not obj.visible_get():
            continue
        col_names, col_props = object_collections_and_props(obj, ancestors)
        obj_props = _extract_id_props(obj)
        route = resolve_routing(
            col_names,
            obj_props,
            object_name=obj.name,
            collection_props=col_props,
        )
        if obj.type in ("MESH", "LIGHT") or (obj.type == "EMPTY" and route["is_marker"]):
            exportable.append(obj)
            routings[obj.name] = route
    return exportable, routings


def assign_missing_scene_ids(
    scene: Any,
    *,
    objects: Sequence[Any] | None = None,
    warnings: list[str] | None = None,
) -> dict[str, int]:
    """Assign deterministic monotonic positive ``SceneId``s and sync both RNA and custom props.

    Accepts either a Blender ``bpy.types.Scene`` (operating on all exportable scene objects)
    or a sequence of objects/dicts for pure-Python unit tests. Returns ``{obj_name: scene_id}``.
    """
    all_scan: Sequence[Any]
    if objects is not None:
        targets = list(objects)
        all_scan = list(scene.objects) if (scene is not None and hasattr(scene, "objects")) else targets
    elif isinstance(scene, (list, tuple)):
        targets = list(scene)
        all_scan = targets
    else:
        if scene is None and bpy is not None:
            scene = bpy.context.scene
        targets, _ = _exportable_objects_for_scene(scene, visible_only=False)
        all_scan = list(scene.objects)

    max_id = 0
    for obj in all_scan:
        sid = _obj_read_scene_id(obj)
        if sid is not None and sid > max_id:
            max_id = sid

    ordered = sorted(enumerate(targets), key=lambda pair: (_obj_name(pair[1]), pair[0]))
    assigned: dict[str, int] = {}
    used: set[int] = set()
    for _, obj in ordered:
        name = _obj_name(obj)
        sid = _obj_read_scene_id(obj)
        if sid is not None and sid not in used:
            _obj_write_scene_id(obj, sid)
            assigned[name] = sid
            used.add(sid)
        else:
            max_id += 1
            if sid is not None and sid in used and warnings is not None:
                warnings.append(
                    f"Duplicate SceneId({sid}) on '{name}'; reassigned to SceneId({max_id})"
                )
            _obj_write_scene_id(obj, max_id)
            assigned[name] = max_id
            used.add(max_id)
    return assigned


def next_scene_id(scene: Any) -> int:
    """Return the next unused positive monotonic SceneId across all objects in ``scene``."""
    max_id = 0
    for obj in scene.objects:
        sid = _obj_read_scene_id(obj)
        if sid is not None and sid > max_id:
            max_id = sid
    return max_id + 1


def resolve_scene_name(scene: Any, explicit: str | None = None) -> str:
    """Resolve the lowercase snake_case scene stem from explicit name, blend filename, or scene name."""
    raw = explicit
    if not raw:
        if bpy is not None and bpy.data.filepath:
            raw = Path(bpy.data.filepath).stem
        elif scene is not None and getattr(scene, "name", ""):
            raw = scene.name
        else:
            raw = "scene"
    return to_snake_case(raw)


def _normalize_project_rel_path(raw: str, project_dir: Path) -> str:
    text = raw.strip()
    if not text:
        return ""
    if bpy is not None and text.startswith("//"):
        abs_path = Path(bpy.path.abspath(text)).resolve()
        try:
            return abs_path.relative_to(project_dir).as_posix()
        except ValueError:
            return text.lstrip("/").replace("\\", "/")
    return text.replace("\\", "/")


def _run_gltf_export(filepath: Path, *, apply_modifiers: bool) -> None:
    if bpy is None:
        raise RuntimeError("GLB export requires Blender (bpy)")
    filepath.parent.mkdir(parents=True, exist_ok=True)
    result = bpy.ops.export_scene.gltf(
        filepath=str(filepath),
        export_format="GLB",
        use_selection=True,
        export_yup=True,
        export_apply=apply_modifiers,
        export_materials="EXPORT",
        export_tangents=True,
        export_texcoords=True,
        export_normals=True,
        export_skins=True,
        export_morph=True,
        export_morph_normal=True,
    )
    if "FINISHED" not in result:
        raise RuntimeError(f"GLB export cancelled for {filepath}")


def _mesh_triangle_count(obj: Any, depsgraph: Any) -> int:
    eval_obj = obj.evaluated_get(depsgraph)
    eval_mesh = eval_obj.to_mesh()
    try:
        eval_mesh.calc_loop_triangles()
        return len(eval_mesh.loop_triangles)
    finally:
        eval_obj.to_mesh_clear()


def _mesh_data_triangle_count(mesh_data: Any) -> int:
    mesh_data.calc_loop_triangles()
    return len(mesh_data.loop_triangles)


def _world_transform_ferrix(obj: Any) -> dict[str, tuple[float, ...]]:
    loc, rot, scale = obj.matrix_world.decompose()
    return blender_transform_to_ferrix(
        (loc.x, loc.y, loc.z),
        (rot.x, rot.y, rot.z, rot.w),
        (scale.x, scale.y, scale.z),
    )


def _snapshot_and_reveal_state_collections(
    scene: Any,
) -> tuple[list[tuple[Any, bool]], list[tuple[Any, bool]]]:
    """Temporarily unhide ``STATE_*`` / ``CORE_Base`` collections so timeline preview never drops exports."""
    col_states: list[tuple[Any, bool]] = []
    lc_states: list[tuple[Any, bool]] = []
    seen_cols: set[Any] = set()

    def walk_col(col: Any) -> None:
        if col in seen_cols:
            return
        seen_cols.add(col)
        if col.name in _STATE_COLLECTION_NAMES and col.hide_viewport:
            col_states.append((col, col.hide_viewport))
            col.hide_viewport = False
        for child in col.children:
            walk_col(child)

    def walk_lc(lc: Any) -> None:
        if lc.collection.name in _STATE_COLLECTION_NAMES and lc.hide_viewport:
            lc_states.append((lc, lc.hide_viewport))
            lc.hide_viewport = False
        for child in lc.children:
            walk_lc(child)

    walk_col(scene.collection)
    for vl in getattr(scene, "view_layers", ()):
        walk_lc(vl.layer_collection)
    return col_states, lc_states


def _restore_collection_states(
    col_states: Sequence[tuple[Any, bool]],
    lc_states: Sequence[tuple[Any, bool]],
) -> None:
    for col, hidden in col_states:
        col.hide_viewport = hidden
    for lc, hidden in lc_states:
        lc.hide_viewport = hidden


def export_scene(
    scene: Any,
    project_dir: str,
    scene_name: str | None = None,
    save_ids: bool = False,
) -> dict[str, Any]:
    """Export all visible collections into split/instanced ``.glb`` files and ``scenes/<level>.ron``.

    Never overwrites ``scenes/<level>.overrides.ron``; reports orphan ``SceneId`` warnings.
    Preserves selection, active object, and viewport timeline visibility.
    """
    if bpy is None:
        raise RuntimeError("export_scene requires Blender (bpy)")
    if scene is None:
        scene = bpy.context.scene
    if not project_dir or not str(project_dir).strip():
        raise ValueError("project_dir is required for scene export")

    raw_dir = str(project_dir).strip()
    if raw_dir.startswith("//"):
        raw_dir = bpy.path.abspath(raw_dir)
    proj_path = Path(raw_dir).expanduser().resolve()
    scene_snake = resolve_scene_name(scene, scene_name)

    prev_mode = bpy.context.mode
    if prev_mode != "OBJECT" and bpy.ops.object.mode_set.poll():
        bpy.ops.object.mode_set(mode="OBJECT")

    prev_selected = list(bpy.context.selected_objects)
    prev_active = bpy.context.view_layer.objects.active
    col_states, lc_states = _snapshot_and_reveal_state_collections(scene)

    try:
        warnings: list[str] = []
        exportable, routings = _exportable_objects_for_scene(scene, visible_only=True)

        before_ids = {obj.name: _obj_read_scene_id(obj) for obj in exportable}
        id_map = assign_missing_scene_ids(scene, objects=exportable, warnings=warnings)
        ids_modified = any(before_ids.get(name) != sid for name, sid in id_map.items())

        rendered_meshes = [
            o for o in exportable if o.type == "MESH" and not routings[o.name]["is_marker"]
        ]
        marker_objects = [o for o in exportable if routings[o.name]["is_marker"]]
        light_objects = [
            o for o in exportable if o.type == "LIGHT" and not routings[o.name]["is_marker"]
        ]

        by_mesh_data: dict[Any, list[Any]] = {}
        for obj in rendered_meshes:
            by_mesh_data.setdefault(obj.data, []).append(obj)

        instanced_mesh_blocks: list[tuple[Any, list[Any]]] = []
        instanced_obj_names: set[str] = set()
        for mesh_data, users in sorted(by_mesh_data.items(), key=lambda kv: kv[0].name):
            if len(users) >= 2 and all(u.find_armature() is None for u in users):
                instanced_mesh_blocks.append((mesh_data, sorted(users, key=lambda o: o.name)))
                for u in users:
                    instanced_obj_names.add(u.name)

        non_instanced_meshes = [
            o for o in rendered_meshes if o.name not in instanced_obj_names
        ]

        levels_dir = proj_path / "assets" / "levels" / scene_snake
        levels_dir.mkdir(parents=True, exist_ok=True)
        depsgraph = bpy.context.evaluated_depsgraph_get()

        glb_files: list[dict[str, Any]] = []
        entities: list[dict[str, Any]] = []

        # 1. Bucketed non-instanced meshes split by (timeline, pack, quality_tier).
        buckets: dict[tuple[str, str, str], list[Any]] = {}
        for obj in non_instanced_meshes:
            r = routings[obj.name]
            key = (r["timeline"], r["pack"], r["quality_tier"])
            buckets.setdefault(key, []).append(obj)

        for bucket_key in sorted(buckets.keys()):
            timeline, pack, quality_tier = bucket_key
            bucket_objs = sorted(buckets[bucket_key], key=lambda o: id_map[o.name])
            glb_name = bucket_glb_filename(scene_snake, timeline, pack, quality_tier)
            glb_rel = f"assets/levels/{scene_snake}/{glb_name}"
            glb_abs = levels_dir / glb_name

            bpy.ops.object.select_all(action="DESELECT")
            seen_arms: set[Any] = set()
            for obj in bucket_objs:
                obj.select_set(True)
                arm = obj.find_armature()
                if arm is not None and arm.visible_get() and arm not in seen_arms:
                    seen_arms.add(arm)
                    arm.select_set(True)
            bpy.context.view_layer.objects.active = bucket_objs[0]

            apply_modifiers = all(
                (o.find_armature() is None) and (not o.data.shape_keys)
                for o in bucket_objs
            )
            _run_gltf_export(glb_abs, apply_modifiers=apply_modifiers)
            digest, size_bytes = sha256_file(glb_abs)
            tri_count = sum(_mesh_triangle_count(o, depsgraph) for o in bucket_objs)

            glb_files.append(
                {
                    "path": glb_rel,
                    "sha256": digest,
                    "bytes": size_bytes,
                    "triangles": tri_count,
                    "timeline": timeline,
                    "pack": pack,
                    "quality_tier": quality_tier,
                    "instanced": False,
                }
            )

            mat_slots = [
                _normalize_project_rel_path(routings[o.name]["material_slot_0"], proj_path)
                for o in bucket_objs
                if routings[o.name]["material_slot_0"]
            ]
            unique_mats = [m for m in dict.fromkeys(mat_slots) if m]
            if len(unique_mats) > 1:
                warnings.append(
                    f"Bucket '{glb_name}' contains conflicting material_slot_0 values "
                    f"{unique_mats}; using '{unique_mats[0]}'"
                )

            components: dict[str, str] = {
                "ferrix.mesh": ron_mesh(glb_rel),
                "ferrix.timeline": timeline,
                "ferrix.pack": pack,
                "ferrix.quality_tier": quality_tier,
            }
            if unique_mats:
                components["ferrix.material"] = ron_material(unique_mats[0])

            bucket_entity_id = min(id_map[o.name] for o in bucket_objs)
            bucket_entity_name = (
                bucket_objs[0].name if len(bucket_objs) == 1 else Path(glb_name).stem
            )
            entities.append(
                {
                    "id": bucket_entity_id,
                    "name": bucket_entity_name,
                    "transform": IDENTITY_TRANSFORM,
                    "components": components,
                }
            )

        # 2. Shared instanced meshes exported once at origin + instantiated per placement.
        used_inst_names: set[str] = set()
        for mesh_data, placements in instanced_mesh_blocks:
            glb_name = instanced_glb_filename(mesh_data.name, used_inst_names)
            glb_rel = f"assets/levels/{scene_snake}/{glb_name}"
            glb_abs = levels_dir / glb_name

            temp_obj = bpy.data.objects.new(
                f"__ferrix_inst_{Path(glb_name).stem}", mesh_data
            )
            scene.collection.objects.link(temp_obj)
            try:
                temp_obj.location = (0.0, 0.0, 0.0)
                temp_obj.rotation_euler = (0.0, 0.0, 0.0)
                temp_obj.scale = (1.0, 1.0, 1.0)
                bpy.ops.object.select_all(action="DESELECT")
                temp_obj.select_set(True)
                bpy.context.view_layer.objects.active = temp_obj
                _run_gltf_export(glb_abs, apply_modifiers=not bool(mesh_data.shape_keys))
            finally:
                bpy.data.objects.remove(temp_obj, do_unlink=True)

            digest, size_bytes = sha256_file(glb_abs)
            tri_count = _mesh_data_triangle_count(mesh_data)

            timelines_set = {routings[p.name]["timeline"] for p in placements}
            packs_set = {routings[p.name]["pack"] for p in placements}
            tiers_set = {routings[p.name]["quality_tier"] for p in placements}
            inst_tl = next(iter(timelines_set)) if len(timelines_set) == 1 else "All"
            inst_pack = next(iter(packs_set)) if len(packs_set) == 1 else "Core"
            inst_tier = next(iter(tiers_set)) if len(tiers_set) == 1 else "All"

            glb_files.append(
                {
                    "path": glb_rel,
                    "sha256": digest,
                    "bytes": size_bytes,
                    "triangles": tri_count,
                    "timeline": inst_tl,
                    "pack": inst_pack,
                    "quality_tier": inst_tier,
                    "instanced": True,
                }
            )

            for placement in placements:
                r = routings[placement.name]
                components = {
                    "ferrix.mesh": ron_mesh(glb_rel),
                    "ferrix.timeline": r["timeline"],
                    "ferrix.pack": r["pack"],
                    "ferrix.quality_tier": r["quality_tier"],
                }
                if r["material_slot_0"]:
                    mat_rel = _normalize_project_rel_path(r["material_slot_0"], proj_path)
                    if mat_rel:
                        components["ferrix.material"] = ron_material(mat_rel)
                entities.append(
                    {
                        "id": id_map[placement.name],
                        "name": placement.name,
                        "transform": _world_transform_ferrix(placement),
                        "components": components,
                    }
                )

        # 3. Lights.
        for obj in light_objects:
            r = routings[obj.name]
            light_data = obj.data
            color = (
                float(light_data.color[0]),
                float(light_data.color[1]),
                float(light_data.color[2]),
            )
            default_intensity = max(0.0, float(getattr(light_data, "energy", 3.5)))
            intensity = max(0.0, _as_float(r["intensity"], default_intensity))
            default_range = 12.0
            if getattr(light_data, "use_custom_distance", False):
                cutoff = float(getattr(light_data, "cutoff_distance", 12.0))
                if cutoff > 0.0:
                    default_range = cutoff
            light_range = max(0.01, _as_float(r["range"], default_range))

            components = {
                "ferrix.light": ron_light(color, intensity, light_range),
                "ferrix.light_class": r["light_class"],
                "ferrix.timeline": r["timeline"],
                "ferrix.pack": r["pack"],
                "ferrix.quality_tier": r["quality_tier"],
            }
            entities.append(
                {
                    "id": id_map[obj.name],
                    "name": obj.name,
                    "transform": _world_transform_ferrix(obj),
                    "components": components,
                }
            )

        # 4. Non-rendered gameplay markers.
        for obj in marker_objects:
            r = routings[obj.name]
            kind = r["marker_kind"]
            transform = _world_transform_ferrix(obj)
            components = {
                "ferrix.timeline": r["timeline"],
                "ferrix.pack": r["pack"],
                "ferrix.quality_tier": r["quality_tier"],
            }

            if kind in COLLIDER_SHAPES:
                shape = COLLIDER_SHAPES[kind]
                components["ferrix.collider"] = ron_collider(shape)
                if shape in ("Box", "Capsule"):
                    components["ferrix.body"] = ron_body(shape, motion="Fixed")
            elif kind == "trigger":
                trigger_id = r["hook_id"] or to_snake_case(obj.name)
                raw_bounds = r["bounds"]
                if isinstance(raw_bounds, (list, tuple)) and len(raw_bounds) == 3:
                    bounds = tuple(abs(v) for v in blender_scale_to_ferrix(raw_bounds))
                elif obj.type == "MESH" and any(
                    abs(float(d)) > 1e-6 for d in obj.dimensions
                ):
                    dims = obj.dimensions
                    bounds = (
                        clean_float(abs(float(dims.x))),
                        clean_float(abs(float(dims.z))),
                        clean_float(abs(float(dims.y))),
                    )
                else:
                    display_size = float(getattr(obj, "empty_display_size", 1.0))
                    if not math.isfinite(display_size) or display_size <= 0.0:
                        display_size = 1.0
                    sx, sy, sz = transform["scale"]
                    bounds = (
                        clean_float(abs(sx) * display_size),
                        clean_float(abs(sy) * display_size),
                        clean_float(abs(sz) * display_size),
                    )
                script_hook = _normalize_project_rel_path(r["script_file"], proj_path)
                components["ferrix.trigger"] = ron_trigger(
                    trigger_id=trigger_id,
                    bounds=bounds,
                    timeline=r["timeline"],
                    once=r["once"],
                    script_hook=script_hook,
                )
            elif kind == "audio_emitter":
                marker_id = r["hook_id"] or to_snake_case(obj.name)
                cue_id = r["audio_cue"] or to_snake_case(obj.name)
                inner_r = max(0.0, float(r["inner_radius"]))
                outer_r = max(inner_r, float(r["outer_radius"]))
                occ = max(0.0, min(1.0, float(r["occlusion_weight"])))
                components["ferrix.audio_marker"] = ron_audio_marker(
                    marker_id=marker_id,
                    cue_id=cue_id,
                    mimic_slot=r["mimic_slot"],
                    inner_radius=inner_r,
                    outer_radius=outer_r,
                    occlusion_weight=occ,
                    timeline=r["timeline"],
                )
            elif kind == "spawn_point":
                spawn_id = r["hook_id"] or to_snake_case(obj.name)
                default_yaw = ferrix_quat_to_yaw(transform["rotation"])
                yaw = _as_float(r["yaw"], default_yaw)
                components["ferrix.spawn"] = ron_spawn(
                    spawn_id=spawn_id,
                    timeline=r["timeline"],
                    yaw=yaw,
                )
            elif kind in ("nav_walkable", "nav_obstacle"):
                nav_kind = "Obstacle" if kind == "nav_obstacle" else "Walkable"
                components["ferrix.nav_marker"] = ron_nav_marker(nav_kind)

            entities.append(
                {
                    "id": id_map[obj.name],
                    "name": obj.name,
                    "transform": transform,
                    "components": components,
                }
            )

        scene_ron_rel = f"scenes/{scene_snake}.ron"
        overrides_ron_rel = f"scenes/{scene_snake}.overrides.ron"
        scene_ron_path = proj_path / scene_ron_rel
        overrides_ron_path = proj_path / overrides_ron_rel

        ron_text = format_scene_ron(entities)
        _write_text_atomic(scene_ron_path, ron_text)

        emitted_ids = {int(e["id"]) for e in entities}
        warnings.extend(
            check_overrides_orphans(overrides_ron_path, emitted_ids, overrides_ron_rel)
        )

        for warning in warnings:
            print(f"WARNING: {warning}", file=sys.stderr)

        if save_ids and ids_modified and bpy.data.filepath:
            try:
                from . import server

                with server.suppress_save_post():
                    bpy.ops.wm.save_mainfile()
            except Exception:
                bpy.ops.wm.save_mainfile()

        glb_files.sort(key=lambda item: item["path"])
        return {
            "scene": scene_snake,
            "scene_ron": scene_ron_rel,
            "overrides_ron": overrides_ron_rel,
            "entities": len(entities),
            "glb_files": glb_files,
            "warnings": warnings,
        }
    finally:
        _restore_collection_states(col_states, lc_states)
        if bpy.context.mode == "OBJECT":
            bpy.ops.object.select_all(action="DESELECT")
            for obj in prev_selected:
                try:
                    if obj.name in bpy.data.objects:
                        obj.select_set(True)
                except ReferenceError:
                    pass
            try:
                if prev_active is not None and prev_active.name in bpy.data.objects:
                    bpy.context.view_layer.objects.active = prev_active
            except ReferenceError:
                pass
