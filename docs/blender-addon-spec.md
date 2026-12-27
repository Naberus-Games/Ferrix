# Ferrix — Blender 5.0 Add-on & Scene Pipeline Spec (Antigravity Edition)

- **Repository Baseline:** `tools/blender/ferrix_blender/`, `tools/export_glb.py`, `crates/ferrix_hub/src/blender.rs`
- **Target DCC Baseline:** Blender 5.0+ (Interactive N-Sidebar + Localhost Main-Thread MCP + Headless `blender --background` CLI)
- **Role in Architecture:** Primary 3D spatial, level, timeline-variant, collision/trigger marker, and character authoring environment (replacing `crates/ferrix_editor`)

## 1. Audit of Existing Blender Tooling

Ferrix already includes a clean, zero-dependency Python socket add-on for Blender 5.0 (`tools/blender/ferrix_blender/`) and a Rust installer helper (`crates/ferrix_hub/src/blender.rs`). However, it was originally scoped as a **single-prop helper** alongside `ferrix_editor`, rather than the primary level editor.

### 1.1 Baseline Audit Table

| Existing File | What Exists Today | Current Limitation | Required Upgrade |
| --- | --- | --- | --- |
| `tools/blender/ferrix_blender/__init__.py` | Blender `5.0.0` add-on (`View3D > Sidebar > Ferrix`); non-blocking `127.0.0.1:0` socket server polled every `25 ms` on Blender's main thread; writes `{port, token}` to `~/.ferrix-blender/session.json` (`0700`); 512 KiB req / 1 MiB resp caps | UI only has a single `Start MCP / Stop MCP` button; only supports 1 active local session; no custom Ferrix properties or `Ctrl+S` auto-export hook | Expand UI into modular authoring panels, add `save_post` live-export toggle, include workspace project path in `session.json`, and add Blender 5.0 `blender_manifest.toml` |
| `tools/blender/ferrix_blender/actions.py` & `tools.json` | 13 strict JSON-schema-validated tools (`scene`, `primitive`, `mesh`, `transform`, `modifier` [BEVEL/SOLIDIFY], `remove_modifier`, `geometry_nodes`, `unwrap`, `pack`, `bake` [AO], `weights`, `facs` [15 channels], `export`) with undo push | Single-mesh focus; no collection/hierarchy management; no game markers (triggers, audio, spawns, colliders); `facs` limited to 15 channels (renderer supports 52+); `blender_export` writes random UUID `.glb` files | Expand to 25+ level, collection, marker, PBR material, 52-channel ARKit/FACS, collision-proxy, validation, and deterministic scene export tools |
| `tools/blender/server.mjs` & `package.json` | Node.js `>=22.18` stdio MCP relay (`@modelcontextprotocol/sdk` + `three` for `prop.three.ts`) forwarding calls to `~/.ferrix-blender/session.json` | Forces a Node.js + npm dependency into an otherwise pure Rust + Python engine stack; cannot execute headless `.blend` edits when Blender GUI is closed | Replace `server.mjs` directly inside Rust `ferrix_mcp` / `ferrix blender` (live TCP mode + automatic headless `blender --background` batch fallback) |
| `tools/export_glb.py` | Headless disposable Blender script exporting `.glb` | **Hard fails if `len(meshes) != 1`**; sets `export_materials="NONE"`; disables morphs; injects a fake 1-bone armature onto rigid static meshes; emits no `.ron` scene data | Replace with multi-object, collection-aware scene exporter preserving PBR materials, tangents, instances, armatures/52 FACS morphs, and deterministic `scenes/<level>.ron` sidecars |
| `crates/ferrix_hub/src/blender.rs` | `detect_blender_addon` and `install_blender_addon` copying `tools/blender/ferrix_blender` into Blender's `addons` directory | Only checks basic status via `ferrix blender status`; does not auto-detect OS Blender 5.0 binary/extension paths or run headless batch cooks | Move to `crates/ferrix_cli/src/blender.rs` and add `ferrix blender install`, `doctor`, `export`, and `exec` subcommands |

## 2. Blender 5.0 Collection & Custom Property Architecture

### 2.1 Standardized Collection Naming & Export Routing

| Collection Name | Purpose | Export Behavior |
| --- | --- | --- |
| `CORE_Base` | Shared structural geometry (walls, terrain socket, rafters, stairs, door frames) | Exports to `<scene>_core.glb` (`timeline: All`, default `pack: core` or level pack) |
| `STATE_Past` | Renovated/intact props, clean trim, warm hearth fixtures | Exports to `<scene>_past.glb` (`timeline: Past`) |
| `STATE_Present` | Overgrown vines, rotted boards, crime-scene tape, debris | Exports to `<scene>_present.glb` (`timeline: Present`) |
| `STATE_Ash` | Ash-coma nightmare props, looping hallway blockers, decal meshes | Exports to `<scene>_ash.glb` (`timeline: Ash`) |
| `STATE_DoubleExposure` | Ghosted echo props visible only during timeline-bleed sequences | Exports to `<scene>_bleed.glb` (`timeline: DoubleExposure`) |
| `TIER_RT_Only` | High-poly micro-detail meshes & RT-only hero reflection proxies | Stripped automatically when `ferrix cook` targets `fallback` (mobile/handhelds) |
| `TIER_Fallback_Baked` | Light-probe volume bounds & baked irradiance proxy cards | Active only when `QualityTier::FallbackBaked` is selected |
| `MARK_Collision` | Simplified box, capsule, convex, or trimesh collision proxies | **Not rendered**; serialized directly as `CollisionProxy` entries in `scenes/<scene>.ron` |
| `MARK_Triggers` | Empty cubes/spheres defining gameplay & scare trigger volumes | **Not rendered**; serialized as `TriggerVolume` entries in `scenes/<scene>.ron` |
| `MARK_Audio` | Empty spheres defining spatial audio & Entity voice-mimicry emitters | **Not rendered**; serialized as `AudioEmitter` entries with inner/outer radii in `scenes/<scene>.ron` |
| `MARK_Spawns` / `MARK_Nav` | Empty arrows for player/NPC spawns and NavMesh walk/blocker tags | **Not rendered**; serialized as `SpawnPoint` and `NavSurface`/`NavObstacle` entries in `scenes/<scene>.ron` |

### 2.2 Object & Collection Custom Properties (`object.ferrix`)

Every tagged object in Blender stores typed `bpy.props` synced against `schemas/scene.schema.json`:

- `scene_id` (`IntProperty` / `StringProperty` u64): Persistent positive integer `SceneId`. Assigned once and preserved across re-exports so `scenes/<scene>.overrides.ron` in-engine edits never break.
- `pack` (`EnumProperty`): `core`, `ep01`, `ep02`, `ep03`, `ep04`, `ep05`, `ep06`.
- `timeline` (`EnumProperty`): `inherit` (from parent collection), `all`, `past`, `present`, `ash`, `double_exposure`.
- `quality_tier` (`EnumProperty`): `inherit`, `all`, `rt_only`, `fallback_baked`.
- `light_class` (`EnumProperty` on Blender Light objects): `cold_light` (LED, tactical flashlight, fluorescent arc, halogen, chemical beacon — sears/repels Entity) vs. `flame_ash` (fireplace, torch, burning quarry embers — feeds Entity).
- `marker_kind` (`EnumProperty`): `none`, `collider_box`, `collider_capsule`, `collider_convex`, `collider_trimesh`, `trigger`, `audio_emitter`, `spawn_point`, `nav_walkable`, `nav_obstacle`.
- `hook_id` / `script_file`: Trigger identifier (`trig_rafter_ambush`) and optional `.fx` Rhai script path (`scripts/barn_ambush.fx`).
- `audio_cue` / `mimic_slot`: Dialogue or SFX stem ID (`ent_mimic_mary_01`) and optional mimicry speaker tag (`mary`, `cassidy`, `hazel`, `emma`, `danny`).
- `material_slot_0`: Optional explicit `.mat.ron` override path (`assets/materials/wet_fieldstone.mat.ron`).

## 3. Phase 1 Checklist — Pure-Rust MCP Bridge & Headless CLI (Drop Node.js)

- [x] Implement a native Rust TCP session client inside `crates/ferrix_mcp` (`src/blender_bridge.rs`) that reads `~/.ferrix-blender/session.json`, validates the 64-char hex token, enforces the 512 KiB / 1 MiB newline-delimited JSON protocol, and exposes all `blender_*` tools directly through `ferrix mcp` (or `ferrix mcp --with-blender`).
- [x] Add automatic **Headless Batch Fallback** to the Rust bridge: when no live Blender GUI session is running (or when `--headless` is passed), execute the exact same `actions.call(name, args)` payload via `blender --background <file.blend> --factory-startup --python ...`.
- [x] Upgrade `crates/ferrix_cli/src/blender.rs` with cross-platform Blender 5.0 binary & extensions path auto-detection (macOS `/Applications/Blender.app/Contents/MacOS/Blender` & `~/Library/Application Support/Blender/5.0/`, Windows `%APPDATA%\Blender Foundation\Blender\5.0\`, Linux `~/.config/blender/5.0/`).
- [x] Add CLI subcommands:
  - [x] `ferrix blender doctor` (checks Blender 5.0+ executable, installed add-on version, and live MCP socket status)
  - [x] `ferrix blender install` (packages and installs `ferrix_blender` directly without GPUI Hub)
  - [x] `ferrix blender exec --blend <path> --tool <name> --args '<json>' [--save-blend]`
  - [x] `ferrix blender export --project <dir> [--changed]` (incremental hash-checked `.blend` -> `.glb` + `.ron` cook)
- [x] Add `tools/blender/ferrix_blender/blender_manifest.toml` conforming to Blender 5.0's Extensions specification (`permissions.network` and `permissions.files`).
- [x] Remove `tools/blender/server.mjs`, `tools/blender/smoke.mjs`, `tools/blender/package.json`, `tools/blender/package-lock.json`, and `tools/blender/prop.three.ts` (replacing `smoke.mjs` with pure-Python/Rust smoke tests).

## 4. Phase 2 Checklist — Multi-Object Collection Exporter & `.ron` Sidecar

- [x] Remove the single-mesh restriction (`len(meshes) != 1`) in `tools/export_glb.py` and remove dummy armature injection on rigid static geometry.
- [x] Implement persistent `SceneId` assignment (`assign_missing_scene_ids()`): scan the `.blend` file for monotonic maximum `ferrix.scene_id`, assign unique positive `u64` IDs to untagged exportable objects, and sort all exported entities by `SceneId`.
- [x] Enable full PBR & character fidelity in glTF 2.0 export:
  - [x] `export_format="GLB"`, `export_yup=True`, `export_apply=True` (for static meshes without shape keys/armatures)
  - [x] `export_materials="EXPORT"`, `export_tangents=True`, `export_texcoords=True`, `export_normals=True`
  - [x] `export_skins=True`, `export_morph=True`, `export_morph_normal=True` (preserving all 52+ ARKit/FACS blendshapes for `ferrix_render::character`)
  - [x] Shared-mesh instancing (`o.data` shared across placements exports once and instantiates multiple transforms in `scenes/<level>.ron`)
- [x] Split exported `.glb` files cleanly by `(Collection State, PackId, QualityTier)` into `assets/levels/<scene>/` using lowercase snake_case filenames and auto-register SHA-256 hashes with `ferrix_storage::AssetLock`.
- [x] Export non-rendered gameplay markers (`MARK_Collision`, `MARK_Triggers`, `MARK_Audio`, `MARK_Spawns`, `MARK_Nav`) and Blender Lights (`light_class: ColdLight | FlameAsh`) into `scenes/<scene>.ron` with Blender-to-Ferrix axis conversion.
- [x] Protect engine-side tuning: never overwrite `scenes/<scene>.overrides.ron` during Blender export; emit a warning if an override references a deleted `SceneId`.

## 5. Phase 3 Checklist — Blender 5.0 N-Sidebar Authoring Panels

- [x] Split `tools/blender/ferrix_blender/` cleanly into modular files (`__init__.py`, `server.py`, `props.py`, `exporter.py`, `validators.py`, `actions.py`, `ui.py`, `tools.json`, `blender_manifest.toml`).
- [x] Build **`FERRIX_PT_connection` (Bridge & Live Link Panel)**:
  - [x] `Start MCP` / `Stop MCP` toggle + active port/project badge.
  - [x] Project root picker (`ferrix_project_dir`) auto-detected from `.ferrix/project.ron`.
  - [x] **`Auto-Export on Save (Ctrl+S)`** checkbox (`bpy.app.handlers.save_post`) triggering fast incremental `.glb` + `.ron` export.
  - [x] **`Play Here in Ferrix`** button spawning `ferrix play --project <dir> --scene <current> --state <active_timeline> --dev-overlay`.
- [x] Build **`FERRIX_PT_collections` (Timeline & Layer Switcher Panel)**:
  - [x] **`Scaffold Ferrix Collections`** operator creating `CORE_Base`, `STATE_Past`, `STATE_Present`, `STATE_Ash`, `TIER_RT_Only`, `TIER_Fallback_Baked`, and `MARK_*` with color-coded Blender 5.0 collection tags.
  - [x] One-click **Viewport State Preview** radio buttons (`Past` | `Present` | `Ash` | `All`) toggling collection viewport visibility.
- [x] Build **`FERRIX_PT_entity` (Entity, Marker & Light Inspector)**:
  - [x] Read-only `SceneId` (+ regenerate on duplicate), `pack`, `timeline`, and `quality_tier`.
  - [x] Context-sensitive controls for `LightClass`, `Trigger ID` + `.fx` script picker, `Audio Cue` + `Mimic Slot` + 3D radius wireframes, and collider shape selector.
- [x] Build **`FERRIX_PT_validate` (Pre-Flight Check Panel)**:
  - [x] Checks unapplied scale/rotation, UV presence, lowercase snake_case, and spoiler-pack rules, plus runs `ferrix check --json` and selects failing objects in one click.

## 6. Phase 4 Checklist — Expanded MCP & Headless Tool Suite for Antigravity (`schema.py`)

- [x] **Scene & Hierarchy Tools:**
  - [x] `blender_scene_tree`: Inspect collections, objects, `SceneId`s, custom `ferrix.*` tags, polycounts, materials, and active timeline visibility.
  - [x] `blender_collection_scaffold`: Create or verify standard Ferrix `CORE_*` / `STATE_*` / `TIER_*` / `MARK_*` collections.
  - [x] `blender_move_to_collection`: Move one or more objects into a target Ferrix collection.
  - [x] `blender_set_ferrix_props`: Batch-set `pack`, `timeline`, `quality_tier`, `light_class`, `marker_kind`, `hook_id`, `script_file`, `audio_cue`, `mimic_slot`, or `material_slot_0`.
  - [x] `blender_assign_scene_ids`: Assign deterministic `SceneId`s to all untagged scene objects and return the ID map.
- [x] **Level Blockout, Markers & Horror Helpers:**
  - [x] `blender_place_marker`: Spawn a pre-tagged `MARK_Triggers`, `MARK_Audio`, `MARK_Spawns`, or `MARK_Nav` empty with exact bounds/radii and Ferrix metadata.
  - [x] `blender_generate_collision_proxies`: Auto-generate box, convex-hull, or decimated trimesh colliders in `MARK_Collision`.
  - [x] `blender_batch_normalize`: Convert object/mesh/material/image names to lowercase ASCII `snake_case` and optionally apply scale/transforms on static props.
  - [x] `blender_duplicate_timeline_variant`: Copy base architectural props from `STATE_Past` into `STATE_Present` or `STATE_Ash` with distinct `SceneId`s.
- [x] **Materials, Baking & Hero Character Upgrades:**
  - [x] `blender_pbr_material`: Create or update a Principled BSDF material ready for glTF 2.0 + `.mat.ron` export.
  - [x] `blender_bake_maps`: Cycles baking of `AO`, `NORMAL`, and `ROUGHNESS` maps up to `4096x4096` into `assets/textures/`.
  - [x] `blender_facs`: Expand `channel` enum in `schema.py` from 15 channels to all **52 standard ARKit / FACS blendshape names** matching `ferrix_render::character`.
- [x] **Validation & Export Tools:**
  - [x] `blender_validate_scene`: Pre-export diagnostics returning structured JSON findings.
  - [x] `blender_export_scene`: Full multi-collection `.glb` + `scenes/<level>.ron` export returning file paths, triangle counts, and SHA-256 hashes.

## 7. Verification Gate Before Checking `[x]`

Every add-on change must pass:

```sh
python3 -B tools/blender/schema.py
python3 -B tools/blender/package.py
python3 -B tools/blender/smoke.py
cargo test -p ferrix_cli -p ferrix_mcp --locked
```
