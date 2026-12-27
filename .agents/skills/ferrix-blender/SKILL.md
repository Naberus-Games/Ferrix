---
name: ferrix-blender
description: Author, tag, batch-process, validate, and export Blender 5.0 (.blend) multi-timeline scenes, collision proxies, horror markers, and 52-FACS characters into Ferrix (.glb + .ron). Use whenever creating or modifying 3D assets, collections, or Blender add-on operators under tools/blender/. Do NOT use for post-export fog or audio slider tweaks that belong in .overrides.ron.
---
# Ferrix Blender 5.0 Authoring & Export Skill

Follow `@docs/blender-addon-spec.md` when updating `tools/blender/ferrix_blender/` or authoring `.blend` scenes.

## Decision Tree: Live GUI vs. Headless Batch

- **Is `~/.ferrix-blender/session.json` active (check `ferrix blender status` / `doctor`)?**
  - **Yes (User has Blender 5.0 open with MCP active):** Invoke `blender_*` MCP tools so mutations run on Blender's main thread and push clean `Ctrl+Z` Undo steps in the open viewport.
  - **No (Headless / Bulk / CI task):** Run headless Blender (`blender --background <file.blend> --factory-startup --python ...` or `ferrix blender exec` / `export`) so tasks complete deterministically without GUI interaction.

## Checklist for Add-on & Scene Changes

1. Update `@tools/blender/schema.py` first whenever tool inputs change, then regenerate `@tools/blender/ferrix_blender/tools.json` and `@target/ferrix_blender.zip` via `python3 -B tools/blender/package.py`.
2. Route all scene objects into standardized collections (`CORE_Base`, `STATE_Past`, `STATE_Present`, `STATE_Ash`, `STATE_DoubleExposure`, `TIER_RT_Only`, `TIER_Fallback_Baked`, `MARK_Collision`, `MARK_Triggers`, `MARK_Audio`, `MARK_Spawns`, `MARK_Nav`).
3. Normalize names to lowercase ASCII `snake_case`, preserve existing `ferrix.scene_id` values, and never overwrite `scenes/<level>.overrides.ron`.
4. Run smoke verification (`python3 -B tools/blender/smoke.py`) and render an in-engine verification frame (`ferrix scene render`) before completing the task.
