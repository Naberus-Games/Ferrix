# How to Use Ferrix

This guide walks through installing the `ferrix` CLI, creating and editing projects, previewing scenes in Play Mode and Blender 5.0, automating scenes via MCP, authoring 3D assets in-engine, and building/packaging releases.

---

## Table of Contents

1. [Prerequisites & Installation](#1-prerequisites--installation)
2. [Creating & Running a Project](#2-creating--running-a-project)
3. [Play Mode, Offscreen Render, Play-Testing & Blender 5.0](#3-play-mode-offscreen-render-play-testing--blender-50)
4. [CLI & AI-Native MCP Authoring](#4-cli--ai-native-mcp-authoring)
5. [In-Engine 3D DCC: Meshes, Sculpting, Rigging, IK & Terrain](#5-in-engine-3d-dcc-meshes-sculpting-rigging-ik--terrain)
6. [Materials, Animation Curves & Runtime HUD](#6-materials-animation-curves--runtime-hud)
7. [Gameplay Runtime Systems](#7-gameplay-runtime-systems)
8. [Incremental Cooking, Export Presets & Release Packaging](#8-incremental-cooking-export-presets--release-packaging)
9. [Standalone Renderer, Upscalers & Benchmarks](#9-standalone-renderer-upscalers--benchmarks)

---

## 1. Prerequisites & Installation

### Toolchains & System Dependencies

- **Rust**: The entire workspace builds and passes tests on **Rust 1.87+** (`edition = "2024"`) with `#![forbid(unsafe_code)]` (configured via `rust-toolchain.toml`).
- **Linux**: ALSA and udev development headers are required for audio and gamepad crates:
  ```sh
  sudo apt-get update && sudo apt-get install -y libasound2-dev libudev-dev pkg-config
  ```
- **macOS**: Xcode Command Line Tools (Metal is built in; `--features metalfx` uses Apple's `MetalFX.framework` on Apple Silicon).
- **Windows**: MSVC toolchain (`x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc`). DirectX 12, Vulkan, and OpenGL (WGL/ANGLE) are supported.

### Build & Install the Standalone CLI

Build the CLI from the repository root:

```sh
cargo build --locked -p ferrix_cli --bin ferrix
```

Optionally install standalone binaries (`ferrix`, `ferrix_mcp`, and `horror_kit`) so commands run directly without Cargo overhead:

```sh
target/debug/ferrix install --dir ~/.local/bin
ferrix doctor            # verify standalone binaries vs Cargo fallback
ferrix doctor --targets  # inspect installed cross-compilation targets & linkers
```

> You can also point `FERRIX_BIN_DIR` at a custom directory containing the companion binaries.

---

## 2. Creating & Running a Project

Scaffold a new project from one of the built-in templates (`starter`, `horror`, or `empty`):

```sh
ferrix new MyGame --template starter
```

Project layout:
- `.ferrix/project.ron` — project metadata, pinned engine version, and default entry scene (`scenes/main.ron`)
- `scenes/main.ron` — deterministic RON scene document (legacy `.ferrix/sandbox.ron` is also supported)
- `scenes/main.overrides.ron` — optional deterministic sidecar overrides keyed by stable `SceneId` (layers live engine lighting, fog, exposure, transform, and audio tuning on top of Blender-owned `.ron` scenes without mutating them)
- `.ferrix/hud.ron` (+ `.ferrix/hud.json`) — declarative flexbox runtime HUD
- `.ferrix/export.ron` — reusable export presets
- `assets/` — `.glb` meshes, textures, `assets/materials/*.mat.ron` + `.wgsl` shaders
- `prefabs/` — reusable entity hierarchy `.ron` prefabs
- `scripts/` — Godot-style `.fx` Rhai scripts

### Validate, Export Schemas, Play & Headlessly Play-Test

```sh
# Validate scene, hierarchy, HUD RON/JSON, and .fx script syntax
ferrix check --project MyGame

# Run strict 3-gate release validation (Spoiler-Leak, Reference Integrity, Portability)
ferrix check --project MyGame --strict --demo --target steamdeck --json

# Verify Demo/Full-Game save forward-compatibility fixtures (v1 -> v2 -> v3)
ferrix saves test --dir data/saves --json

# Emit JSON Schema 2020-12 files directly from Rust ferrix_scene types
ferrix schema --out schemas/

# Launch windowed 120 Hz Play Mode
ferrix play --project MyGame --mute

# Run headless 120 Hz gameplay assertions with first-person POV capture
ferrix play-test --project MyGame --script play.json --pov pov.png
```

Pass `--scene path/to/level.ron` to any scene/play command to target a non-default scene.

---

## 3. Play Mode, Offscreen Render, Play-Testing & Blender 5.0

Ferrix pairs direct 120 Hz runtime preview and headless verification with **Blender 5.0** spatial authoring:

### Windowed Play Mode & Feature-Gated `dev-overlay` (`ferrix play` / `ferrix open scene`)

```sh
# Launch windowed 120 Hz Play Mode with live disk hot-reload for scenes, overrides, assets, HUD, and .fx scripts
ferrix play       --project MyGame --mute
ferrix open scene --project MyGame --scene scenes/main.ron --upscale --mute

# Launch a specific timeline state, spawn point, test flags RON file, and opt-in runtime debug overlay
ferrix play --project MyGame \
  --scene scenes/wilson_barn.ron \
  --state past \
  --spawn barn_door \
  --flags data/saves/test_ep02.ron \
  --dev-overlay
```

Supported Play Mode options:
- `--state <all|past|present|ash|double_exposure>` — start directly in a specific `TimelineState` (validated before launch).
- `--spawn <spawn_id>` — teleport the player to a named `SpawnPoint` or matching entity name on boot.
- `--flags <path.ron>` — load a test-flags RON file (resolved relative to the project root or current working directory) for rapid episode/state iteration.
- `--dev-overlay` — enable the lightweight runtime debug overlay (`ferrix_ui::dev_overlay` + `horror_kit` `--features dev-overlay`), providing live hot-reload (`.glb`, `.mat.ron`/`.wgsl`, `.ron`/`.overrides.ron`, `.fx`, `.ogg`/`.opus`/`.wav`), freecam + **Drop Player Here**, spawn & timeline switcher, FPS/1% low/frame-time telemetry, toggleable 3D spatial wireframes (triggers, collision proxies, NavMesh, spatial audio spheres, and cyan `ColdLight` vs. amber `FlameAsh` light radius rings), and live environment/entity sliders with one-click atomic **Save to `.overrides.ron`** (preserving Blender-owned base `.ron` scenes). Toggle visibility in-window with `F1` or `` ` ``.
- `--capture-out <file.png>` — save a post-HUD PNG frame (especially useful with `--smoke-test` for automated visual verification).

> **Zero release bloat:** `ferrix_ui`'s `dev-overlay` is strictly feature-gated (`#[cfg(feature = "dev-overlay")]`) with zero `gpui` or `egui` dependencies and is completely stripped from default and `--no-default-features` release builds.

`ferrix open scene` launches the same lightweight `horror_kit` Play Mode runtime (the legacy GPUI desktop editor views were retired in Phase 1).

### Offscreen PBR Render & Headless 120 Hz Play-Testing

```sh
# Capture full PBR + GLB + lighting + HUD offscreen to PNG
ferrix scene render --project MyGame --out preview.png --focus 2

# Run scripted headless 120 Hz gameplay assertions with first-person POV capture
ferrix play-test --project MyGame --script play.json --pov pov.png
```

### Blender 5.0 Spatial Authoring (`tools/blender`)

Use Blender 5.0+ as the primary 3D modeling, rigging, and multi-collection level-layout tool (pure Rust + Python — zero Node.js required):

```sh
# Check Blender 5.0+ executable, manifest version, add-on install, and live MCP socket
ferrix blender doctor --json

# Auto-detect Blender 5.0+ add-ons directory and install ferrix_blender
ferrix blender install

# Run a single Blender MCP tool (live TCP if active, or headless fallback)
ferrix blender exec --blend assets/levels/barn.blend --tool blender_scene --args '{}'

# Incremental multi-collection .blend -> assets/levels/<scene>/*.glb + scenes/<scene>.ron export
# (registers SHA-256 hashes in assets.lock and preserves scenes/<scene>.overrides.ron)
ferrix blender export --project MyGame --changed --json

# Package the Blender 5.0 Extensions archive into target/ferrix_blender.zip
python3 -B tools/blender/package.py

# Live-cook and preview a .blend asset in the standalone renderer
cargo run --release --locked -p cube --features blend -- --watch-blend assets/hero.blend
```

See [blender-addon-spec.md](blender-addon-spec.md) and [verification.md](verification.md#m35-blender-mcp-add-on) for full Blender 5.0 MCP setup, multi-collection export routing, and live-reload workflows.

---

## 4. CLI & AI-Native MCP Authoring

Every scene, HUD, prefab, mesh, animation, material, terrain, sculpt, rig, IK, and plugin operation works headlessly with stable `SceneId`s, atomic validation, dry runs, and machine-readable JSON output.

### JSON Schema 2020-12 Export & Sidecar Overrides (`ferrix schema`)

Export Draft 2020-12 JSON Schemas directly from `ferrix_scene` Rust types so IDEs, validators, and agents can check `.ron`/JSON documents against the exact engine codecs:

```sh
# Writes scene.schema.json, overrides.schema.json, hud.schema.json,
# material.schema.json, save.schema.json, and manifest.schema.json
ferrix schema --out schemas/
```

Runtime tuning edits (fog color/density, exposure, spotlight cones, per-entity transform/material/light/audio/timeline overrides) live in a deterministic `scenes/<level>.overrides.ron` sidecar keyed by stable `SceneId`, layered automatically over `scenes/<level>.ron` without overwriting Blender exports.

### Quick Scene & HUD Commands

```sh
# Query entities and current revision
ferrix scene query --project MyGame

# Dry-run a local translation, then persist with --save
ferrix scene move 2 1 2 0 --project MyGame
ferrix scene move 2 1 2 0 --project MyGame --save

# Render full PBR + GLB + lighting + HUD offscreen to PNG
ferrix scene render --project MyGame --out preview.png --focus 2

# Manage prefabs
ferrix prefab save  --project MyGame --id 2 --name Crate
ferrix prefab spawn --project MyGame --name Crate --pos 3,1,0 --save
ferrix prefab list  --project MyGame

# Query or edit the runtime HUD
ferrix hud query --project MyGame
ferrix hud edit  --project MyGame --save <<'JSON'
{"op":"update","id":"title","text":"Level 1"}
JSON
```

### Batch Transactions

Pipe a JSON array of tool calls into `ferrix scene batch` to execute an atomic multi-step session (put `scene_diff_sync` with `"action": "save"` last to persist; omit it for a dry run):

```sh
ferrix scene batch --project MyGame <<'JSON'
[
  {"name":"ecs_query","arguments":{"id":2}},
  {"name":"ecs_apply_tx","arguments":{"revision":0,"operations":[
    {"op":"rename","id":2,"name":"Crate"},
    {"op":"move","id":2,"translation":[2,1,0]}
  ]}},
  {"name":"scene_diff_sync","arguments":{"action":"save"}}
]
JSON
```

### Persistent MCP Server (for AI Agents)

Start the stdio MCP server for any MCP-compatible client (inspect JSON schemas with `ferrix tools` or `ferrix tools --with-blender`):

```sh
ferrix mcp --project MyGame
ferrix mcp --project MyGame --with-blender
```

Passing `--with-blender` exposes all `blender_*` tools alongside Ferrix's native ECS/scene/HUD tools via the pure-Rust bridge (connecting to an active Blender 5.0 TCP session or automatically falling back to headless `blender --background`; optional flags: `--blender-blend <path>`, `--blender-headless`, `--blender-save`).

Exposed native MCP tools (20 native, 46 with `--with-blender`) include: `ecs_query`, `ecs_apply_tx`, `scene_diff_sync`, `scene_history`, `viewport_inspect`, `playtest_step`, `ui_apply_tx`, `hud_apply_tx`, `prefab_tool`, `mesh_create`, `game_play`, `anim_edit`, `material_create`, `plugin_run`, `terrain_create`, `sculpt_mesh`, `rig_mesh`, `ik_animate`, `validate_depot`, and `override_patch`.

---

## 5. In-Engine 3D DCC: Meshes, Sculpting, Rigging, IK & Terrain

### Procedural B-Rep Meshes (`ferrix_bmesh`)

```sh
ferrix mesh create --project MyGame \
  --shape sphere --subdivide 2 --color 0.8,0.3,0.2 \
  --out assets/orb.glb --spawn 10 --name Orb --pos 0,1.5,0 --save
```

### Digital Sculpting, Dynamic Topology & Voxel Remeshing

```sh
ferrix sculpt create  --project MyGame --name bust --shape sphere --subdivide 3
ferrix sculpt stroke  --project MyGame --name bust --brush clay --center 0,0.5,0.8 --radius 0.4 --strength 0.25
ferrix sculpt dyntopo --project MyGame --name bust --center 0,0.5,0.8 --radius 0.35
ferrix sculpt remesh  --project MyGame --name bust --voxel 0.08
ferrix sculpt unwrap  --project MyGame --name bust
ferrix sculpt export  --project MyGame --name bust --out assets/bust.glb --spawn 20 --pos 0,1,0 --save
```

### Skeletal Rigging, Heat-Diffusion Skinning & IK Animation Baking

```sh
ferrix rig init         --project MyGame --name hero
ferrix rig add-bone     --project MyGame --name hero --bone root  --head 0,0,0 --tail 0,1,0
ferrix rig add-bone     --project MyGame --name hero --bone upper --parent 0 --head 0,1,0 --tail 0,2,0
ferrix rig auto-weight  --project MyGame --name hero
ferrix rig paint-weight --project MyGame --name hero --bone upper --op add --center 0,1.5,0 --radius 0.5 --strength 0.6
ferrix rig export-glb   --project MyGame --name hero --out assets/hero_rigged.glb --spawn 21 --save

ferrix ik solve-two-bone --project MyGame --name hero --target 0.6,1.4,0.3 --pole 0,1,1
ferrix ik key-bone       --project MyGame --name hero --clip wave --time 0.5 --easing bezier
ferrix ik bake-glb       --project MyGame --name hero --clip wave --fps 30 --out assets/hero_wave.glb --save
```

### Heightfield Terrain & Streaming GPU Paging

```sh
ferrix terrain create --project MyGame --id 100 --preset hills --size 128 --height 12 --res 65 --out assets/terrain.glb --save
ferrix terrain sculpt --project MyGame --id 100 --brush raise --pos 10,10 --radius 8 --strength 2.5 --save
ferrix terrain sample --project MyGame --id 100 --pos 10,10
```

At runtime, `ferrix_terrain::TerrainPager` + `ferrix_render::terrain_paging::TerrainGpuPager` stream chunks on demand with hysteresis LOD transitions, crack-free 4-edge skirts, frustum culling, bounded per-frame upload budgets, and fixed-pool LRU GPU slot reuse.

---

## 6. Materials, Animation Curves & Runtime HUD

### Multi-Texture & Normal-Map PBR Materials

Create and compile node-based PBR material graphs (`.mat.ron` + `.wgsl`) supporting albedo, tangent-space normal maps, roughness, and metallic channels (with automatic ORM texture deduplication):

```sh
ferrix material create --project MyGame --name brick --preset solid --color 0.72,0.34,0.24 --roughness 0.65 --apply 2 --save
ferrix material compile --project MyGame --name brick
ferrix material list --project MyGame
```

Wire `TextureSample` (albedo/normal/roughness/metallic) and `NormalMap` nodes into `PbrSurface` in `.mat.ron` files (or via MCP `material_create`), and bind `.mat.ron` slots per entity with the `ferrix.material` component for TBN normal perturbation in `SceneRenderer`.

### Multi-Track Animation Curves & Easing Presets

```sh
ferrix anim set-clip --project MyGame --id 2 --name Bounce --duration 2.0 --save
ferrix anim key      --project MyGame --id 2 --target 2 --prop translation --time 0.0 --value 0,1,0 --easing ease_in_out --save
ferrix anim key      --project MyGame --id 2 --target 2 --prop translation --time 1.0 --value 0,2.5,0 --easing bezier --save
ferrix anim sample   --project MyGame --id 2 --time 0.5
```

`ferrix_anim::curves` provides 8 reusable Bézier easing presets (`Linear`, `EaseIn`, `EaseOut`, `EaseInOut`, `Overshoot`, `BounceBack`, `Snappy`, `Step`) and multi-track curve batch helpers usable from CLI (`ferrix anim`), MCP (`anim_edit`), and Rust.

### Runtime HUD, Localization & Accessibility (`ferrix_ui`)

- **Declarative HUD (`ferrix hud` & MCP `hud_apply_tx`)**: Inspect and update flexbox `UiTree` widgets (`Label`, `Button`, `Slider`, `Menu`, panels) via `ferrix hud query`, `ferrix hud edit`, or `ferrix hud apply`, atomically synchronizing `.ferrix/hud.ron` and `.ferrix/hud.json` for live Play Mode reload.
- **Localization (`ferrix_ui::l10n`)**: Define `LocalizationCatalog` / `StringTable` assets in RON or JSON with BCP-47 fallback chains (`es-MX -> es -> en`), `{name}` placeholder interpolation, `one`/`other` pluralization, and `text_key` bindings on `UiNode`.
- **Accessibility (`ferrix_ui::a11y`)**: Configure `A11ySettings` for `0.75..=2.5` UI scaling, WCAG 2.1 contrast checking and AAA high-contrast remapping, semantic `A11yRole` labels, and `FocusManager` Tab / Shift+Tab / directional keyboard traversal that repaints SDF focus rings without re-solving layout.

---

## 7. Gameplay Runtime Systems

- **Cross-Platform Abstraction (`ferrix_platform`)**: Trait boundaries for `SaveStore` / `LocalSaveStore` (atomic slot writes, optional user-scoped subdirectories, one shared Demo/Full-Game save root, and pure `v1 -> v2 -> v3` forward migrations), `Storefront` / `OfflineStorefront` (deferred Demo -> Full-Game achievements and `ep01`..`ep06` depot entitlements), and `AppLifecycle` / `DefaultLifecycle` (clean suspend/resume audio & render pausing plus gamepad-first UI focus).
- **ECS & Deterministic RON Scenes (`ferrix_core`, `ferrix_scene`)**: Archetype ECS with 64-bit generational handles, `FixedClock` simulation independent of render FPS, double-buffered thread-local scratch arenas (`with_frame`), and byte-identical RON serialization keyed by stable `SceneId`.
- **Scripting (`ferrix_script`)**: Godot-style `.fx` Rhai scripts with `_ready` / `_process` callbacks and built-in LSP completions, diagnostics, hover, and symbols (`ferrix_script::lsp`).
- **Physics (`ferrix_physics`)**: 120 Hz Rapier 3D rigid bodies (`ferrix.body`), joints (`ferrix.joint`), raycasts, sensors, and upright capsule character control.
- **Spatial Audio (`ferrix_audio`)**: Kira/CPAL spatial emitters (`ferrix.audio`), oriented reverb zones (`ferrix.reverb`), and grounded footsteps with silent headless fallback (`--mute`).
- **Navigation & Input (`ferrix_nav`, `ferrix_input`)**: Headless NavMesh baking, A* pathfinding, funnel string-pulling (`ferrix.nav_agent`), and `gilrs` gamepad action mapping.
- **Multiplayer Replication (`ferrix_net`)**: Headless, `SceneId`-keyed `Replicated` (`ferrix.net`) component with server/client/predicted authority, compact binary delta snapshots (quantized transforms + Smallest-Three quaternions), spatial `InterestGrid` culling, client interpolation + `PredictionHistory` rollback/reconciliation, and deterministic `LoopbackChannel` transport for testing.
- **Sandboxed Plugins (`ferrix_plugin`)**: `wasmtime` WebAssembly plugin execution with SHA-256 verification, fuel metering, and memory caps:
  ```sh
  ferrix plugin list   --project MyGame
  ferrix plugin verify --project MyGame --id my_plugin
  ferrix plugin run    --project MyGame --id my_plugin --export compute --arg 2.5
  ```

---

## 8. Incremental Cooking, Export Presets & Release Packaging

### Target-Aware Incremental Cooking, Audio Sync, Save Tests & Episodic `.pak` Depots

`ferrix cook` maintains a content-addressed `.ferrix_cache/cook_manifest.ron` tracking SHA-256 digests of source assets and transitive dependencies (scenes → meshes, materials, scripts), and supports platform-specific cooking (KTX2 UASTC/Zstd textures, streaming Opus audio, and `QualityTier` stripping of `RtOnly` assets on fallback tiers):

```sh
ferrix cook --project MyGame --json                       # incremental host cook
ferrix cook --project MyGame --target steamdeck --json    # fallback cook (strips RtOnly)
ferrix cook --project MyGame --target windows-rt --clean  # clean target rebuild
```

Synchronize `ElevenLabs` voice and Entity mimicry dialogue scripts (`SPEAKER:`, `ENTITY (<VOICE>):`, `[cue_id]` tags) against `assets/audio/*.{opus,ogg,wav}` to emit deterministic `data/dialogue/<episode>.ron` tables:

```sh
ferrix audio-sync --project MyGame --json
ferrix audio-sync --project MyGame --scripts data/dialogue --out data/dialogue --json
```

Verify forward-compatibility of historical Demo and episodic save fixtures (`v1 -> v2 -> v3`):

```sh
ferrix saves test --dir data/saves --json
ferrix saves test --project MyGame --json
```

Stage seekable Zstd-compressed episodic `.pak` archives (`core.pak` + `ep01.pak`..`ep06.pak`, or strictly `core.pak` + `ep01.pak` with `--demo` spoiler-leak guards) and enforce all 3 release gates (Spoiler-Leak, Reference Integrity, Portability):

```sh
ferrix check --project MyGame --strict --demo --target windows-rt --json
ferrix pack --project MyGame --manifest data/manifests/ep01.toml --target windows-rt --out dist/steam/ --json
ferrix pack --project MyGame --demo --target windows-rt --out dist/demo/ --json
```

### Reusable Export Presets & Host Builds

```sh
# Save a named export preset into .ferrix/export.ron
ferrix preset save --project MyGame \
  --name mac-release --target macos-app \
  --app-name MyGame --bundle-id com.example.mygame \
  --out dist/mac

# Validate, cook incrementally, compile runtime binary, and package bundle
ferrix build --project MyGame --preset mac-release
```

Custom distribution layouts are supported via `--target custom:<slug>` with `--data-dir`, `--include`, `--exclude`, `--meta K=V`, and `--hook CMD`. Raw `.blend` and editor-only files are automatically excluded and every bundle includes a deterministic SHA-256 manifest.

### Release Installer & Cross-Target Packaging

Generate deterministic platform distribution manifests and dry-run signing plans:

```sh
ferrix package --project MyGame --format homebrew|winget|deb|all --out dist/pkg --version 0.1.0 --sign-dry-run --json
```

Outputs include:
- **Homebrew**: `ferrix.rb` formula with arm64/x86_64 SHA-256 placeholders
- **Windows winget**: version, installer, and defaultLocale YAML manifests
- **Debian**: `DEBIAN/control` and staging layout
- **Signing plan**: Apple `codesign`/`notarytool`, Windows `signtool`, or GPG detached signature dry-run verification

---

## 9. Standalone Renderer, Upscalers & Benchmarks

Run the standalone `wgpu` rendering host (`examples/cube`) to test forward MSAA, 64-bit meshlet visibility buffer, ReSTIR GI, character skinning/portraits, and spatial/temporal upscaling:

```sh
cargo run --release --locked -p cube
cargo run --release --locked -p cube -- --visibility --gi --upscale
cargo run --release --locked -p cube -- --character
cargo run --release --locked -p cube -- --portrait

# Inspect detected GPU upscalers (MetalFX / DLSS / FSR / Portable) as JSON
cargo run --release --locked -p cube -- --probe-upscalers --json

# macOS Apple Silicon opt-in MetalFX spatial & temporal upscaling
cargo run --release --locked -p cube --features metalfx -- --metalfx --quality quality
cargo run --release --locked -p cube --features metalfx -- --temporal --metalfx --quality quality
```

Reproduce the release GPU benchmark sweep (see [benchmarks.md](benchmarks.md) for measured Apple M5 Pro Metal results):

```sh
python3 -B tools/bench_evidence.py --include-vsync --include-presets --repeats 1
```

For full per-milestone GPU tests, Blender hot-reload workflows, Windows ANGLE builds, and local frame-pacing checks, see [verification.md](verification.md).
