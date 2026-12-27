---
trigger: glob
globs:
  - "tools/blender/**"
  - "tools/*.py"
  - "scenes/**"
description: Blender 5.0 add-on main-thread bpy safety, multi-timeline collection hierarchy, pure-Rust MCP bridge, and .overrides.ron protection rules.
---
# Ferrix Blender 5.0 & Scene Pipeline Rules

- **Main-Thread `bpy` & Strict Schema Validation**: All `bpy` mutations inside `@tools/blender/ferrix_blender` must execute on Blender's main timer thread (interactive session) or via headless `blender --background --factory-startup` with strict JSON Schema validation generated from `@tools/blender/schema.py`.
- **No New Node.js Sidecars**: Keep new Blender MCP and batch tooling pure Rust (`@crates/ferrix_mcp` / CLI) + Python (`bpy`), following `@docs/blender-addon-spec.md`.
- **Standardized Collection Routing**: Route level geometry and gameplay markers through `CORE_Base`, `STATE_Past`, `STATE_Present`, `STATE_Ash`, `STATE_DoubleExposure`, `TIER_RT_Only`, `TIER_Fallback_Baked`, `MARK_Collision`, `MARK_Triggers`, `MARK_Audio`, `MARK_Spawns`, and `MARK_Nav`.
- **Protect Engine Overrides**: Re-exporting a `.blend` writes `scenes/<name>.ron` and lowercase `.glb` bundles while preserving existing `ferrix.scene_id` custom properties and **never overwriting** `scenes/<name>.overrides.ron`.
