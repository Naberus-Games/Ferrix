"""Blender 5.0 N-Sidebar panels (View3D > Sidebar > Ferrix) and authoring operators."""

from __future__ import annotations

import math
import os
from pathlib import Path
import subprocess
from typing import Any

try:
    import bpy
except ImportError:  # pragma: no cover - pure-Python test environment
    bpy = None  # type: ignore[assignment]

from . import exporter, props, server, validators

_audio_gizmo_handle: Any = None


def _resolve_project_dir_for_scene(scene: Any) -> str:
    if scene is not None and hasattr(scene, "ferrix"):
        raw = str(getattr(scene.ferrix, "project_dir", "") or "").strip()
        if raw:
            if bpy is not None and raw.startswith("//"):
                raw = bpy.path.abspath(raw)
            try:
                return str(Path(raw).expanduser().resolve())
            except OSError:
                return raw
    if bpy is not None:
        return props.detect_project_dir(getattr(bpy.data, "filepath", ""))
    return ""


def _effective_marker_kind(obj: Any, cur_props: dict[str, Any]) -> str:
    explicit = cur_props.get("marker_kind", "none")
    if explicit and explicit != "none":
        return str(explicit)
    col_names = [col.name for col in getattr(obj, "users_collection", ())]
    route = exporter.resolve_routing(col_names, {}, object_name=obj.name)
    return str(route["marker_kind"])


def _tag_view3d_redraw() -> None:
    if bpy is None or bpy.app.background:
        return
    wm = getattr(bpy.context, "window_manager", None)
    if wm is None:
        return
    for window in wm.windows:
        for area in window.screen.areas:
            if area.type == "VIEW_3D":
                area.tag_redraw()


def _circle_lines(center: tuple[float, float, float], radius: float, segments: int = 32) -> list[tuple[float, float, float]]:
    cx, cy, cz = center
    pts: list[tuple[float, float, float]] = []
    if radius <= 0.0:
        return pts
    step = (2.0 * math.pi) / segments
    for plane in range(3):
        for i in range(segments):
            a0 = i * step
            a1 = (i + 1) * step
            c0, s0 = math.cos(a0) * radius, math.sin(a0) * radius
            c1, s1 = math.cos(a1) * radius, math.sin(a1) * radius
            if plane == 0:  # XY
                pts.append((cx + c0, cy + s0, cz))
                pts.append((cx + c1, cy + s1, cz))
            elif plane == 1:  # XZ
                pts.append((cx + c0, cy, cz + s0))
                pts.append((cx + c1, cy, cz + s1))
            else:  # YZ
                pts.append((cx, cy + c0, cz + s0))
                pts.append((cx, cy + c1, cz + s1))
    return pts


def _draw_audio_radii() -> None:  # pragma: no cover - interactive viewport overlay
    if bpy is None or bpy.app.background:
        return
    scene = getattr(bpy.context, "scene", None)
    if scene is None or not hasattr(scene, "ferrix") or not scene.ferrix.show_audio_gizmos:
        return
    try:
        import gpu
        from gpu_extras.batch import batch_for_shader
    except ImportError:
        return

    inner_coords: list[tuple[float, float, float]] = []
    outer_coords: list[tuple[float, float, float]] = []
    for obj in scene.objects:
        if not obj.visible_get():
            continue
        cur = props.read_ferrix_props(obj)
        if _effective_marker_kind(obj, cur) != "audio_emitter":
            continue
        loc = obj.matrix_world.translation
        center = (float(loc.x), float(loc.y), float(loc.z))
        inner_r = max(0.0, float(cur["audio_inner_radius"]))
        outer_r = max(inner_r, float(cur["audio_outer_radius"]))
        inner_coords.extend(_circle_lines(center, inner_r))
        outer_coords.extend(_circle_lines(center, outer_r))

    if not inner_coords and not outer_coords:
        return

    shader = gpu.shader.from_builtin("UNIFORM_COLOR")
    gpu.state.blend_set("ALPHA")
    shader.bind()
    if inner_coords:
        shader.uniform_float("color", (0.2, 0.9, 0.75, 0.85))
        batch_for_shader(shader, "LINES", {"pos": inner_coords}).draw(shader)
    if outer_coords:
        shader.uniform_float("color", (0.85, 0.4, 0.95, 0.55))
        batch_for_shader(shader, "LINES", {"pos": outer_coords}).draw(shader)
    gpu.state.blend_set("NONE")


def _enable_audio_gizmo_handler() -> None:
    global _audio_gizmo_handle
    if bpy is None or bpy.app.background:
        return
    if _audio_gizmo_handle is None:
        _audio_gizmo_handle = bpy.types.SpaceView3D.draw_handler_add(
            _draw_audio_radii, (), "WINDOW", "POST_VIEW"
        )


def _disable_audio_gizmo_handler() -> None:
    global _audio_gizmo_handle
    if bpy is None:
        return
    if _audio_gizmo_handle is not None:
        try:
            bpy.types.SpaceView3D.draw_handler_remove(_audio_gizmo_handle, "WINDOW")
        except ValueError:
            pass
        _audio_gizmo_handle = None


if bpy is not None:

    class FERRIX_OT_toggle(bpy.types.Operator):
        bl_idname = "ferrix.toggle_mcp"
        bl_label = "Toggle Ferrix MCP"
        bl_description = "Start or stop the loopback 127.0.0.1 Ferrix MCP server"

        def execute(self, context: Any) -> set[str]:
            if server.active_port() is not None:
                server.stop()
                self.report({"INFO"}, "Ferrix MCP stopped")
            else:
                server.start()
                self.report({"INFO"}, f"Ferrix MCP listening on 127.0.0.1:{server.active_port()}")
            return {"FINISHED"}

    class FERRIX_OT_detect_project(bpy.types.Operator):
        bl_idname = "ferrix.detect_project"
        bl_label = "Detect Ferrix Project"
        bl_description = "Walk up parent directories from the saved .blend file looking for .ferrix/project.ron"

        def execute(self, context: Any) -> set[str]:
            detected = props.detect_project_dir(bpy.data.filepath)
            if not detected:
                self.report({"WARNING"}, "No .ferrix/project.ron found in parent directories")
                return {"CANCELLED"}
            context.scene.ferrix.project_dir = detected
            self.report({"INFO"}, f"Detected Ferrix project: {detected}")
            return {"FINISHED"}

    class FERRIX_OT_play_here(bpy.types.Operator):
        bl_idname = "ferrix.play_here"
        bl_label = "Play Here in Ferrix"
        bl_description = "Launch ferrix play with the current scene and active viewport timeline"

        dev_overlay: bpy.props.BoolProperty(
            name="Dev Overlay",
            description="Launch with the in-engine debug overlay and spatial wireframes (--dev-overlay)",
            default=False,
        )

        def execute(self, context: Any) -> set[str]:
            project_dir = _resolve_project_dir_for_scene(context.scene)
            if not project_dir or not Path(project_dir).is_dir():
                self.report({"ERROR"}, "Set a valid Ferrix Project Root before launching Play Mode")
                return {"CANCELLED"}
            cli_bin = validators.find_ferrix_cli(project_dir)
            if not cli_bin:
                self.report({"ERROR"}, "ferrix CLI binary not found on PATH or FERRIX_CLI_BIN")
                return {"CANCELLED"}
            scene_snake = exporter.resolve_scene_name(context.scene)
            scene_rel = f"scenes/{scene_snake}.ron"
            scene_abs = Path(project_dir) / scene_rel
            if not scene_abs.is_file():
                try:
                    exporter.export_scene(
                        context.scene,
                        project_dir=project_dir,
                        scene_name=scene_snake,
                        save_ids=False,
                    )
                except Exception as exc:
                    self.report({"ERROR"}, f"Scene '{scene_rel}' missing and auto-export failed: {exc}")
                    return {"CANCELLED"}
            active_timeline = getattr(context.scene.ferrix, "viewport_timeline", "all")
            cmd = [
                cli_bin,
                "play",
                "--project",
                project_dir,
                "--scene",
                scene_rel,
                "--state",
                active_timeline,
            ]
            if self.dev_overlay:
                cmd.append("--dev-overlay")
            try:
                popen_kwargs: dict[str, Any] = {
                    "cwd": project_dir,
                    "env": validators.gui_subprocess_env(),
                }
                if hasattr(os, "setsid"):
                    popen_kwargs["start_new_session"] = True
                subprocess.Popen(cmd, **popen_kwargs)
            except OSError as exc:
                self.report({"ERROR"}, f"Failed to launch Ferrix Play Mode: {exc}")
                return {"CANCELLED"}
            mode_label = "dev-overlay" if self.dev_overlay else "clean"
            self.report(
                {"INFO"},
                f"Launched Ferrix Play Mode ({scene_rel}, state={active_timeline}, {mode_label})",
            )
            return {"FINISHED"}

    class FERRIX_OT_scaffold_collections(bpy.types.Operator):
        bl_idname = "ferrix.scaffold_collections"
        bl_label = "Scaffold Ferrix Collections"
        bl_description = "Create or verify all 12 standardized CORE_*, STATE_*, TIER_*, and MARK_* collections"
        bl_options = {"REGISTER", "UNDO"}

        def execute(self, context: Any) -> set[str]:
            res = props.scaffold_collections(context.scene)
            self.report(
                {"INFO"},
                f"Ferrix collections ready ({len(res['created'])} created, {len(res['existing'])} existing)",
            )
            return {"FINISHED"}

    class FERRIX_OT_regenerate_scene_id(bpy.types.Operator):
        bl_idname = "ferrix.regenerate_scene_id"
        bl_label = "Regenerate SceneId"
        bl_description = "Assign a fresh unique positive monotonic SceneId to the active object"
        bl_options = {"REGISTER", "UNDO"}

        @classmethod
        def poll(cls, context: Any) -> bool:
            return context.active_object is not None

        def execute(self, context: Any) -> set[str]:
            obj = context.active_object
            fresh_id = exporter.next_scene_id(context.scene)
            props.write_ferrix_props(obj, {"scene_id": fresh_id})
            self.report({"INFO"}, f"Assigned SceneId({fresh_id}) to '{obj.name}'")
            return {"FINISHED"}

    class FERRIX_OT_toggle_audio_gizmo(bpy.types.Operator):
        bl_idname = "ferrix.toggle_audio_gizmo"
        bl_label = "Toggle Audio Radius Gizmo"
        bl_description = "Toggle 3D inner/outer attenuation wireframe spheres for spatial audio markers"

        def execute(self, context: Any) -> set[str]:
            sf = context.scene.ferrix
            sf.show_audio_gizmos = not sf.show_audio_gizmos
            if sf.show_audio_gizmos:
                _enable_audio_gizmo_handler()
                obj = context.active_object
                if obj is not None and obj.type == "EMPTY":
                    cur = props.read_ferrix_props(obj)
                    if _effective_marker_kind(obj, cur) == "audio_emitter":
                        obj.empty_display_type = "SPHERE"
                        obj.empty_display_size = max(0.1, float(cur["audio_inner_radius"]))
                self.report({"INFO"}, "Audio radius gizmos enabled")
            else:
                _disable_audio_gizmo_handler()
                self.report({"INFO"}, "Audio radius gizmos disabled")
            _tag_view3d_redraw()
            return {"FINISHED"}

    class FERRIX_OT_validate_scene(bpy.types.Operator):
        bl_idname = "ferrix.validate_scene"
        bl_label = "Validate Scene"
        bl_description = "Run Ferrix pre-flight diagnostics and optional ferrix check on the current scene"

        run_cli_check: bpy.props.BoolProperty(
            name="Run ferrix check",
            description="Also execute ferrix check on the exported RON scene when available",
            default=True,
        )

        def execute(self, context: Any) -> set[str]:
            sf = context.scene.ferrix
            project_dir = _resolve_project_dir_for_scene(context.scene)
            report = validators.validate_scene(
                context.scene,
                project_dir=project_dir or None,
                run_cli_check=self.run_cli_check,
            )
            sf.validation_findings.clear()
            for item in report["findings"]:
                entry = sf.validation_findings.add()
                entry.severity = item["severity"]
                entry.code = item["code"]
                entry.object_name = item["object"]
                entry.message = item["message"]
            sf.validation_ran = True
            sf.validation_ok = bool(report["ok"])
            sf.validation_error_count = int(report["error_count"])
            sf.validation_warning_count = int(report["warning_count"])
            if report["ok"]:
                self.report(
                    {"INFO"},
                    f"Validation passed ({report['warning_count']} warnings)",
                )
            else:
                self.report(
                    {"WARNING"},
                    f"Validation found {report['error_count']} errors, {report['warning_count']} warnings",
                )
            return {"FINISHED"}

    class FERRIX_OT_export_scene(bpy.types.Operator):
        bl_idname = "ferrix.export_scene"
        bl_label = "Export Scene"
        bl_description = "Export multi-collection GLB files and deterministic scenes/<level>.ron (preserves .overrides.ron)"

        def execute(self, context: Any) -> set[str]:
            project_dir = _resolve_project_dir_for_scene(context.scene)
            if not project_dir or not Path(project_dir).is_dir():
                self.report({"ERROR"}, "Set a valid Ferrix Project Root before exporting")
                return {"CANCELLED"}
            try:
                summary = exporter.export_scene(
                    context.scene,
                    project_dir,
                    scene_name=None,
                    save_ids=False,
                )
            except Exception as exc:
                self.report({"ERROR"}, f"Export failed: {exc}")
                return {"CANCELLED"}
            msg = (
                f"Exported {summary['scene_ron']} "
                f"({summary['entities']} entities, {len(summary['glb_files'])} GLBs)"
            )
            context.scene.ferrix.last_export_summary = msg
            self.report({"INFO"}, msg)
            return {"FINISHED"}

    class FERRIX_OT_select_object(bpy.types.Operator):
        bl_idname = "ferrix.select_object"
        bl_label = "Select Object"
        bl_description = "Select and focus the object referenced by a validation finding"
        bl_options = {"REGISTER", "UNDO"}

        object_name: bpy.props.StringProperty(name="Object Name", default="")

        def execute(self, context: Any) -> set[str]:
            obj = context.scene.objects.get(self.object_name) or bpy.data.objects.get(
                self.object_name
            )
            if obj is None:
                self.report({"WARNING"}, f"Object '{self.object_name}' not found")
                return {"CANCELLED"}
            if context.mode != "OBJECT" and bpy.ops.object.mode_set.poll():
                bpy.ops.object.mode_set(mode="OBJECT")
            bpy.ops.object.select_all(action="DESELECT")
            obj.select_set(True)
            context.view_layer.objects.active = obj
            return {"FINISHED"}

    class FERRIX_PT_connection(bpy.types.Panel):
        bl_label = "Bridge & Live Link"
        bl_space_type = "VIEW_3D"
        bl_region_type = "UI"
        bl_category = "Ferrix"
        bl_order = 0

        def draw(self, context: Any) -> None:
            layout = self.layout
            sf = context.scene.ferrix
            port = server.active_port()
            project_dir = _resolve_project_dir_for_scene(context.scene)

            status_box = layout.box()
            if port is not None:
                status_box.label(text=f"MCP Active — 127.0.0.1:{port}", icon="CHECKMARK")
            else:
                status_box.label(text="MCP Stopped", icon="UNLINKED")
            proj_label = Path(project_dir).name if project_dir else "No project detected"
            status_box.label(text=f"Project: {proj_label}", icon="FILE_FOLDER")

            layout.operator(
                "ferrix.toggle_mcp",
                text="Stop MCP" if port is not None else "Start MCP",
                icon="PAUSE" if port is not None else "PLAY",
            )

            proj_row = layout.row(align=True)
            proj_row.prop(sf, "project_dir", text="Project")
            proj_row.operator("ferrix.detect_project", text="", icon="FILE_REFRESH")

            layout.prop(sf, "auto_export_on_save")
            play_row = layout.row(align=True)
            op_play = play_row.operator("ferrix.play_here", text="Play Here", icon="PLAY")
            op_play.dev_overlay = False
            op_dev = play_row.operator("ferrix.play_here", text="Play (Dev)", icon="PREFERENCES")
            op_dev.dev_overlay = True

            if sf.last_export_summary:
                layout.label(text=sf.last_export_summary, icon="INFO")

    class FERRIX_PT_collections(bpy.types.Panel):
        bl_label = "Timeline & Layers"
        bl_space_type = "VIEW_3D"
        bl_region_type = "UI"
        bl_category = "Ferrix"
        bl_order = 1

        def draw(self, context: Any) -> None:
            layout = self.layout
            sf = context.scene.ferrix

            layout.operator(
                "ferrix.scaffold_collections",
                text="Scaffold Ferrix Collections",
                icon="COLLECTION_NEW",
            )

            box = layout.box()
            box.label(text="Viewport State Preview", icon="HIDE_OFF")
            row = box.row(align=True)
            row.prop(sf, "viewport_timeline", expand=True)

    class FERRIX_PT_entity(bpy.types.Panel):
        bl_label = "Entity, Marker & Light"
        bl_space_type = "VIEW_3D"
        bl_region_type = "UI"
        bl_category = "Ferrix"
        bl_order = 2

        def draw(self, context: Any) -> None:
            layout = self.layout
            obj = context.active_object
            if obj is None:
                layout.label(text="Select an object to inspect Ferrix metadata.", icon="INFO")
                return

            fp = obj.ferrix
            sf = context.scene.ferrix
            cur = props.read_ferrix_props(obj)
            eff_marker = _effective_marker_kind(obj, cur)

            id_row = layout.row(align=True)
            sid_text = str(cur["scene_id"]) if cur["scene_id"] is not None else "(unassigned)"
            id_row.label(text=f"SceneId: {sid_text}", icon="LINENUMBERS_ON")
            id_row.operator("ferrix.regenerate_scene_id", text="Regen", icon="FILE_REFRESH")

            layout.prop(fp, "pack")
            layout.prop(fp, "timeline")
            layout.prop(fp, "quality_tier")
            layout.prop(fp, "marker_kind")

            if obj.type == "MESH" and eff_marker == "none":
                layout.prop(fp, "material_slot_0")

            if obj.type == "LIGHT":
                lbox = layout.box()
                lbox.label(text="Light Classification", icon="LIGHT")
                lbox.prop(fp, "light_class")

            if eff_marker == "trigger":
                tbox = layout.box()
                tbox.label(text="Trigger Volume", icon="MOD_WIREFRAME")
                tbox.prop(fp, "hook_id", text="Trigger ID")
                tbox.prop(fp, "script_file", text="Script (.fx)")
                tbox.prop(fp, "once")
            elif eff_marker == "audio_emitter":
                abox = layout.box()
                abox.label(text="Spatial Audio / Mimicry", icon="SPEAKER")
                abox.prop(fp, "hook_id", text="Marker ID")
                abox.prop(fp, "audio_cue")
                abox.prop(fp, "mimic_slot")
                abox.prop(fp, "audio_inner_radius")
                abox.prop(fp, "audio_outer_radius")
                abox.prop(fp, "audio_occlusion_weight")
                abox.operator(
                    "ferrix.toggle_audio_gizmo",
                    text="Hide Audio Radii" if sf.show_audio_gizmos else "Show Audio Radii",
                    icon="MESH_UVSPHERE",
                )
            elif eff_marker.startswith("collider_"):
                cbox = layout.box()
                cbox.label(text="Collision Proxy", icon="MESH_CUBE")
                cbox.prop(fp, "marker_kind", text="Collider Shape")
            elif eff_marker == "spawn_point":
                sbox = layout.box()
                sbox.label(text="Spawn Point", icon="EMPTY_SINGLE_ARROW")
                sbox.prop(fp, "hook_id", text="Spawn ID")
            elif eff_marker in ("nav_walkable", "nav_obstacle"):
                nbox = layout.box()
                nbox.label(text="Navigation Marker", icon="GRID")
                nbox.prop(fp, "marker_kind", text="Nav Role")

    class FERRIX_PT_validate(bpy.types.Panel):
        bl_label = "Pre-Flight & Export"
        bl_space_type = "VIEW_3D"
        bl_region_type = "UI"
        bl_category = "Ferrix"
        bl_order = 3

        def draw(self, context: Any) -> None:
            layout = self.layout
            sf = context.scene.ferrix

            act_row = layout.row(align=True)
            act_row.operator("ferrix.validate_scene", text="Validate Scene", icon="CHECKMARK")
            act_row.operator("ferrix.export_scene", text="Export Scene", icon="EXPORT")

            if not sf.validation_ran:
                layout.label(text="Run Validate Scene to check pre-flight rules.", icon="INFO")
                return

            summary_box = layout.box()
            if sf.validation_ok:
                summary_box.label(
                    text=f"OK — 0 errors, {sf.validation_warning_count} warnings",
                    icon="CHECKMARK",
                )
            else:
                summary_box.label(
                    text=f"{sf.validation_error_count} errors, {sf.validation_warning_count} warnings",
                    icon="ERROR",
                )

            max_display = 50
            for idx, finding in enumerate(sf.validation_findings):
                if idx >= max_display:
                    summary_box.label(
                        text=f"... and {len(sf.validation_findings) - max_display} more findings"
                    )
                    break
                row = summary_box.row(align=True)
                icon = "ERROR" if finding.severity == "error" else "INFO"
                row.label(text=f"[{finding.code}] {finding.message}", icon=icon)
                if finding.object_name:
                    op = row.operator(
                        "ferrix.select_object",
                        text="",
                        icon="RESTRICT_SELECT_OFF",
                    )
                    op.object_name = finding.object_name

    _CLASSES = (
        FERRIX_OT_toggle,
        FERRIX_OT_detect_project,
        FERRIX_OT_play_here,
        FERRIX_OT_scaffold_collections,
        FERRIX_OT_regenerate_scene_id,
        FERRIX_OT_toggle_audio_gizmo,
        FERRIX_OT_validate_scene,
        FERRIX_OT_export_scene,
        FERRIX_OT_select_object,
        FERRIX_PT_connection,
        FERRIX_PT_collections,
        FERRIX_PT_entity,
        FERRIX_PT_validate,
    )
else:
    _CLASSES = ()


def register() -> None:
    if bpy is None:
        return
    for cls in _CLASSES:
        if not getattr(cls, "is_registered", False):
            bpy.utils.register_class(cls)


def unregister() -> None:
    _disable_audio_gizmo_handler()
    if bpy is None:
        return
    for cls in reversed(_CLASSES):
        if getattr(cls, "is_registered", False):
            bpy.utils.unregister_class(cls)
