"""Pre-flight scene diagnostics and optional ``ferrix check`` CLI integration.

All core diagnostic helpers are pure Python and cleanly importable without ``bpy`` for CI unit tests.
"""

from __future__ import annotations

import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
from typing import Any, Mapping, Sequence

try:
    import bpy
except ImportError:  # pragma: no cover - pure-Python test environment
    bpy = None  # type: ignore[assignment]

from . import exporter, props

SNAKE_CASE_RE = re.compile(r"^[a-z0-9]+(?:_[a-z0-9]+)*$")
SPOILER_EPISODIC_PACKS = frozenset({"ep02", "ep03", "ep04", "ep05", "ep06"})


def is_snake_case(name: str) -> bool:
    """Return True if ``name`` is valid non-empty lowercase ASCII snake_case."""
    if not isinstance(name, str) or not name:
        return False
    return SNAKE_CASE_RE.fullmatch(name) is not None


def has_unapplied_scale(scale: Sequence[float], tol: float = 1e-3) -> bool:
    """Return True if any axis scale deviates from 1.0 by more than ``tol``."""
    return any(abs(float(axis) - 1.0) > tol for axis in scale[:3])


def has_unapplied_rotation(rotation_euler: Sequence[float], tol: float = 1e-3) -> bool:
    """Return True if any Euler axis rotation deviates from 0 (mod 2*pi) by more than ``tol``."""
    two_pi = 2.0 * math.pi
    for axis in rotation_euler[:3]:
        wrapped = ((float(axis) + math.pi) % two_pi) - math.pi
        if abs(wrapped) > tol:
            return True
    return False


def make_finding(severity: str, code: str, obj_name: str, message: str) -> dict[str, str]:
    """Create a structured diagnostic finding dict."""
    return {
        "severity": severity,
        "code": code,
        "object": obj_name,
        "message": message,
    }


def check_unapplied_transforms(
    obj_name: str,
    scale: Sequence[float],
    rotation_euler: Sequence[float],
    *,
    is_static_mesh: bool = True,
    tol: float = 1e-3,
) -> list[dict[str, str]]:
    """Check static meshes for unapplied non-unit scale or non-zero rotation."""
    if not is_static_mesh:
        return []
    findings: list[dict[str, str]] = []
    if has_unapplied_scale(scale, tol=tol):
        findings.append(
            make_finding(
                "warning",
                "UNAPPLIED_SCALE",
                obj_name,
                f"Static mesh '{obj_name}' has unapplied scale ({scale[0]:.3f}, {scale[1]:.3f}, {scale[2]:.3f})",
            )
        )
    if has_unapplied_rotation(rotation_euler, tol=tol):
        findings.append(
            make_finding(
                "warning",
                "UNAPPLIED_ROTATION",
                obj_name,
                f"Static mesh '{obj_name}' has unapplied rotation ({rotation_euler[0]:.3f}, {rotation_euler[1]:.3f}, {rotation_euler[2]:.3f})",
            )
        )
    return findings


def check_missing_uv(
    obj_name: str,
    uv_count: int,
    *,
    is_rendered_mesh: bool = True,
) -> dict[str, str] | None:
    """Check that rendered meshes have at least one UV map."""
    if is_rendered_mesh and int(uv_count) <= 0:
        return make_finding(
            "error",
            "MISSING_UV",
            obj_name,
            f"Rendered mesh '{obj_name}' has no UV layer",
        )
    return None


def check_snake_case_name(obj_name: str) -> dict[str, str] | None:
    """Check that an object name follows lowercase ASCII snake_case."""
    if not is_snake_case(obj_name):
        suggested = exporter.to_snake_case(obj_name)
        return make_finding(
            "warning",
            "NON_SNAKE_CASE",
            obj_name,
            f"Object '{obj_name}' is not lowercase ASCII snake_case (suggested: '{suggested}')",
        )
    return None


def check_scene_ids(records: Sequence[Mapping[str, Any]]) -> list[dict[str, str]]:
    """Check for missing or duplicate positive SceneIds across object records."""
    findings: list[dict[str, str]] = []
    seen: dict[int, str] = {}
    ordered = sorted(records, key=lambda rec: str(rec.get("name", "")))
    for rec in ordered:
        name = str(rec.get("name", ""))
        sid = exporter.parse_scene_id(rec.get("scene_id"))
        if sid is None:
            findings.append(
                make_finding(
                    "warning",
                    "MISSING_SCENE_ID",
                    name,
                    f"Object '{name}' has no assigned positive SceneId",
                )
            )
        elif sid in seen:
            findings.append(
                make_finding(
                    "error",
                    "DUPLICATE_SCENE_ID",
                    name,
                    f"Duplicate SceneId({sid}) on '{name}' (already used by '{seen[sid]}')",
                )
            )
        else:
            seen[sid] = name
    return findings


def check_episodic_pack_rules(
    obj_name: str,
    collections: Sequence[str],
    pack: str,
) -> list[dict[str, str]]:
    """Verify episodic pack boundaries (e.g., ep02..ep06 must not reside in CORE_Base)."""
    findings: list[dict[str, str]] = []
    norm_pack = str(pack or "core").strip().lower()
    lower_cols = {str(c).strip().lower() for c in collections}

    if "core_base" in lower_cols and norm_pack in SPOILER_EPISODIC_PACKS:
        findings.append(
            make_finding(
                "error",
                "EPISODIC_PACK_IN_CORE",
                obj_name,
                f"Object '{obj_name}' in CORE_Base is tagged with spoiler pack '{norm_pack}' (ep02..ep06 cannot live in CORE_Base)",
            )
        )
    if "tier_rt_only" in lower_cols and "tier_fallback_baked" in lower_cols:
        findings.append(
            make_finding(
                "warning",
                "CONFLICTING_QUALITY_TIERS",
                obj_name,
                f"Object '{obj_name}' belongs to both TIER_RT_Only and TIER_Fallback_Baked",
            )
        )
    return findings


def summarize_findings(findings: Sequence[Mapping[str, Any]]) -> dict[str, Any]:
    """Summarize findings into ``{ok, error_count, warning_count, findings}``."""
    normalized = [
        {
            "severity": str(f.get("severity", "warning")),
            "code": str(f.get("code", "")),
            "object": str(f.get("object", "")),
            "message": str(f.get("message", "")),
        }
        for f in findings
    ]
    error_count = sum(1 for f in normalized if f["severity"] == "error")
    warning_count = sum(1 for f in normalized if f["severity"] == "warning")
    return {
        "ok": error_count == 0,
        "error_count": error_count,
        "warning_count": warning_count,
        "findings": normalized,
    }


def validate_records(records: Sequence[Mapping[str, Any]]) -> dict[str, Any]:
    """Run all pure-Python pre-flight validation checks against normalized object records."""
    findings: list[dict[str, str]] = []
    ordered = sorted(records, key=lambda rec: str(rec.get("name", "")))

    for rec in ordered:
        name = str(rec.get("name", ""))
        obj_type = str(rec.get("type", "MESH")).upper()
        collections = list(rec.get("collections", ()))
        is_marker = bool(rec.get("is_marker", False))
        is_rendered_mesh = obj_type == "MESH" and not is_marker
        has_armature = bool(rec.get("has_armature", False))
        has_shape_keys = bool(rec.get("has_shape_keys", False))
        is_static_mesh = is_rendered_mesh and not has_armature and not has_shape_keys

        scale = rec.get("scale", (1.0, 1.0, 1.0))
        rotation_euler = rec.get("rotation_euler", (0.0, 0.0, 0.0))
        uv_count = int(rec.get("uv_count", 1 if not is_rendered_mesh else 0))
        pack = str(rec.get("pack", "core"))

        findings.extend(
            check_unapplied_transforms(
                name, scale, rotation_euler, is_static_mesh=is_static_mesh
            )
        )
        uv_finding = check_missing_uv(name, uv_count, is_rendered_mesh=is_rendered_mesh)
        if uv_finding is not None:
            findings.append(uv_finding)

        name_finding = check_snake_case_name(name)
        if name_finding is not None:
            findings.append(name_finding)

        findings.extend(check_episodic_pack_rules(name, collections, pack))

        marker_kind = str(rec.get("marker_kind", "none"))
        if marker_kind == "audio_emitter":
            inner_r = float(rec.get("audio_inner_radius", 2.0))
            outer_r = float(rec.get("audio_outer_radius", 12.0))
            if outer_r < inner_r:
                findings.append(
                    make_finding(
                        "warning",
                        "INVALID_AUDIO_RADII",
                        name,
                        f"Audio emitter '{name}' outer_radius ({outer_r:.2f}) is smaller than inner_radius ({inner_r:.2f})",
                    )
                )
        elif marker_kind == "trigger":
            script_file = str(rec.get("script_file", "")).strip()
            if script_file and not script_file.lower().endswith(".fx"):
                findings.append(
                    make_finding(
                        "warning",
                        "INVALID_SCRIPT_EXT",
                        name,
                        f"Trigger '{name}' script_file '{script_file}' should end with '.fx'",
                    )
                )

    findings.extend(check_scene_ids(ordered))
    return summarize_findings(findings)


def gui_subprocess_env() -> dict[str, str]:
    """Return an environment with common user toolchain bin dirs appended to ``PATH``.

    macOS/Linux GUI apps (like ``Blender.app`` launched from Finder/Dock) do not inherit
    shell ``PATH`` entries such as ``~/.local/bin``, ``~/.cargo/bin``, or ``/opt/homebrew/bin``.
    """
    env = os.environ.copy()
    home = Path.home()
    extra_dirs = [
        home / ".local" / "bin",
        home / ".cargo" / "bin",
        Path("/opt/homebrew/bin"),
        Path("/usr/local/bin"),
    ]
    current = env.get("PATH", "")
    parts = [p for p in current.split(os.pathsep) if p]
    for directory in extra_dirs:
        s = str(directory)
        if directory.is_dir() and s not in parts:
            parts.append(s)
    env["PATH"] = os.pathsep.join(parts)
    return env


def find_ferrix_cli(project_dir: str | None = None) -> str | None:
    """Locate the ``ferrix`` CLI binary from ``FERRIX_CLI_BIN``, ``PATH``, standard install dirs, or checkout target dir."""
    env_bin = os.environ.get("FERRIX_CLI_BIN")
    if env_bin and Path(env_bin).is_file():
        return str(Path(env_bin).resolve())
    env = gui_subprocess_env()
    found = shutil.which("ferrix", path=env.get("PATH"))
    if found:
        return found

    exe_name = "ferrix.exe" if os.name == "nt" else "ferrix"
    home = Path.home()
    for standard in (
        home / ".local" / "bin" / exe_name,
        home / ".cargo" / "bin" / exe_name,
        Path("/opt/homebrew/bin") / exe_name,
        Path("/usr/local/bin") / exe_name,
    ):
        if standard.is_file():
            return str(standard)

    roots: list[Path] = [Path(__file__).resolve().parent]
    if project_dir:
        roots.append(Path(project_dir).resolve())
    for start in roots:
        for anc in (start, *start.parents):
            for profile in ("release", "debug"):
                candidate = anc / "target" / profile / exe_name
                if candidate.is_file():
                    return str(candidate)
    return None


def run_ferrix_check(
    project_dir: str,
    scene_rel: str | None = None,
    *,
    timeout: float = 30.0,
) -> list[dict[str, str]]:
    """Run ``ferrix check --project <dir> [--scene <rel>]`` and convert failures to findings."""
    proj = Path(project_dir).expanduser().resolve()
    if not proj.is_dir():
        return [
            make_finding(
                "warning",
                "PROJECT_DIR_MISSING",
                "",
                f"Project directory '{proj}' does not exist; skipped ferrix check",
            )
        ]

    if scene_rel:
        scene_file = proj / scene_rel
        if not scene_file.is_file():
            return []
    elif not (proj / ".ferrix" / "project.ron").is_file():
        return []

    cli_bin = find_ferrix_cli(str(proj))
    if cli_bin is None:
        return [
            make_finding(
                "warning",
                "FERRIX_CLI_NOT_FOUND",
                "",
                "ferrix CLI binary not found on PATH or FERRIX_CLI_BIN; skipped ferrix check",
            )
        ]

    cmd = [cli_bin, "check", "--project", str(proj)]
    if scene_rel:
        cmd.extend(["--scene", scene_rel])

    try:
        proc = subprocess.run(
            cmd,
            cwd=str(proj),
            env=gui_subprocess_env(),
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        return [
            make_finding(
                "error",
                "FERRIX_CHECK_ERROR",
                "",
                f"Failed running ferrix check: {exc}",
            )
        ]

    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip() or f"ferrix check exited with code {proc.returncode}"
        return [make_finding("error", "FERRIX_CHECK_FAILED", "", detail[:512])]

    stdout = proc.stdout.strip()
    if stdout:
        try:
            json.loads(stdout.splitlines()[-1])
        except ValueError:
            pass
    return []


def validate_scene(
    scene: Any,
    project_dir: str | None = None,
    run_cli_check: bool = False,
) -> dict[str, Any]:
    """Run pre-flight checks on a Blender scene and optionally invoke ``ferrix check``."""
    if bpy is None:
        raise RuntimeError("validate_scene requires Blender (bpy)")
    if scene is None:
        scene = bpy.context.scene

    ancestors = exporter.build_collection_ancestors(scene)
    records: list[dict[str, Any]] = []
    for obj in sorted(scene.objects, key=lambda o: o.name):
        if obj.hide_viewport:
            continue
        col_names, col_props = exporter.object_collections_and_props(obj, ancestors)
        obj_props = exporter._extract_id_props(obj)
        route = exporter.resolve_routing(
            col_names,
            obj_props,
            object_name=obj.name,
            collection_props=col_props,
        )
        if obj.type not in ("MESH", "LIGHT") and not (
            obj.type == "EMPTY" and route["is_marker"]
        ):
            continue

        euler = obj.matrix_local.to_euler()
        uv_count = len(obj.data.uv_layers) if (obj.type == "MESH" and obj.data) else 0
        has_arm = (obj.find_armature() is not None) if obj.type == "MESH" else False
        has_shapes = bool(obj.data.shape_keys) if (obj.type == "MESH" and obj.data) else False

        records.append(
            {
                "name": obj.name,
                "type": obj.type,
                "collections": col_names,
                "scale": (float(obj.scale[0]), float(obj.scale[1]), float(obj.scale[2])),
                "rotation_euler": (float(euler.x), float(euler.y), float(euler.z)),
                "uv_count": uv_count,
                "has_armature": has_arm,
                "has_shape_keys": has_shapes,
                "is_marker": route["is_marker"],
                "scene_id": exporter._obj_read_scene_id(obj),
                "pack": route["pack"].lower(),
                "marker_kind": route["marker_kind"],
                "audio_inner_radius": route["inner_radius"],
                "audio_outer_radius": route["outer_radius"],
                "script_file": route["script_file"],
            }
        )

    result = validate_records(records)

    if run_cli_check:
        resolved_dir = project_dir
        if not resolved_dir and hasattr(scene, "ferrix") and scene.ferrix.project_dir:
            raw_dir = scene.ferrix.project_dir.strip()
            resolved_dir = bpy.path.abspath(raw_dir) if raw_dir.startswith("//") else raw_dir
        if not resolved_dir:
            resolved_dir = props.detect_project_dir(bpy.data.filepath)
        if resolved_dir:
            scene_snake = exporter.resolve_scene_name(scene)
            scene_rel = f"scenes/{scene_snake}.ron"
            cli_findings = run_ferrix_check(resolved_dir, scene_rel=scene_rel)
            if cli_findings:
                result = summarize_findings(list(result["findings"]) + cli_findings)

    return result
