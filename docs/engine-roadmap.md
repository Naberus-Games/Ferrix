# Ferrix — CLI-First Engine Requirements & Roadmap (Antigravity Edition)

- **Repository Baseline:** `Naberus-Games/Ferrix` (Rust 2024 Edition, MSRV 1.87+, `MIT OR Apache-2.0`)
- **Architectural Direction:** Headless CLI (`ferrix_cli`) + Native MCP (`ferrix_mcp`) + Blender 5.0 Spatial Authoring (`ferrix_blender`) + Feature-Gated In-Engine Debug Overlay (`ferrix_ui` `dev-overlay`) — **Zero GPUI Editor, Zero Desktop Hub**
- **Agent Harness:** Google Antigravity (`AGENTS.md`, `.agents/rules/*.md`, `.agents/skills/*/SKILL.md`, `/plan` checklists)
- **Archived Specs:** Legacy GPUI Editor/Hub PDFs live under `docs/archive/`.

## 1. Architectural Pivot & Current Repository Audit

Maintaining a bespoke desktop visual editor (`crates/ferrix_editor`) and graphical launcher (`crates/ferrix_hub` `--features hub`) in `gpui 0.3.0` introduces dual-toolchain friction, macOS `objc2`/`IOSurface` `unsafe` FFI exceptions, and months of GUI maintenance duplicating 3D workflows that Blender 5.0 already handles natively.

Auditing `Naberus-Games/Ferrix` confirms that the headless runtime, CLI, deterministic RON scene codec, incremental asset cooker, and stdio MCP server are already operational. Removing the GPUI Editor and Hub lets 100% of the core workspace enforce `#![forbid(unsafe_code)]` on Rust 1.87+ while focusing engineering effort on shipping *Hintless* and multi-platform runtime targets.

### 1.1 Existing 19-Crate Audit

| Crate | Current State in Repo | Pivot Decision | Remaining Engine Work Needed |
| --- | --- | --- | --- |
| `ferrix_core` | Archetype ECS, 64-bit generational handles, `FixedClock`, SIMD math (`glam` + `wide`), scratch arenas, RON `SceneRegistry` | **Keep (Core)** | Add schema derivation hooks for new multi-timeline & pack components |
| `ferrix_scene` | Window-independent `Visual`, `PointLight`, `Script`, `MaterialSlots`, `hud`, `net`, `prefab` | **Extend** | Add `TimelineState`, `PackId`, `QualityTier`, `LightClass`, `TriggerVolume`, `AudioEmitter`, `CollisionProxy`, `SpawnPoint`, and `.overrides.ron` merge layer |
| `ferrix_storage` | SHA-256 `AssetLock`, hardlink `AssetCache`, incremental `cook_cache` DAG, 16-bit cluster geometry & smallest-3 anim codecs | **Extend** | Add KTX2 (`UASTC` -> `BC7`/`ASTC`) texture cooking, Opus audio transcoding, and modular `.pak` archive writer (`core.pak`, `ep01.pak`–`ep06.pak`) |
| `ferrix_render` | `wgpu 31.0.1` `SceneRenderer` (forward 4x MSAA + GGX PBR + shadows + TBN normals), `character` (compute skinning + 52 FACS + `<0.15ms` BLAS refit + SSS/eye/hair), `terrain_paging`, `upscale::backends` (`MetalFX`/`DLSS`/`FSR`/`Portable`), cube-only `visibility.rs` & `gi.rs` | **Extend (Priority)** | Lift `MAX_SCENE_ENTITIES = 256` limit; unify `visibility.rs` (64-bit VisBuffer) + `gi.rs` (`RayQuery` ReSTIR) into `SceneRenderer`; add `FallbackBaked` irradiance probes; add multi-mesh glTF hierarchy loader & texture hot-reload |
| `ferrix_ui` | `taffy 0.16.1` flexbox + native `wgpu` MSDF font renderer (`ui.wgsl`), `widgets`, `l10n`, WCAG 2.1 `a11y` (no `gpui` or `vello` bloat) | **Extend** | Build lightweight `#[cfg(feature = "dev-overlay")]` runtime tuning panel (timeline toggle, audio/trigger wireframes, fog/light sliders, `.overrides.ron` save) directly on `ferrix_ui` |
| `ferrix_terrain` | Procedural `Heightfield`, meshlets, and streaming paging | **Keep** | Connect terrain chunks to `PackId` & quality-tier cook rules |
| `ferrix_physics`, `ferrix_audio`, `ferrix_anim`, `ferrix_nav`, `ferrix_input`, `ferrix_script`, `ferrix_net`, `ferrix_plugin` | 120 Hz Rapier physics, Kira/CPAL spatial audio, Bézier/IK anim, A* NavMesh, `gilrs` gamepad, `.fx` Rhai + LSP, delta net replication, `wasmtime` sandboxed plugins | **Keep & Polish** | Add spatial audio occlusion/attenuation sphere debug hooks, ElevenLabs voice/mimicry cue table loader, and controller-first UI focus |
| `horror_kit` | Zero-editor 120 Hz `LiveScene` player (`PlayInput`/`PlaySnapshot`), stamina/battery/flashlight, corridor slice | **Extend** | Wire `dev-overlay` feature, `TimelineState` instant switching (`Past`/`Present`/`Ash`/`DoubleExposure`), and `ColdLight` vs. `FlameAsh` gameplay rules |
| `ferrix_bmesh` | Headless B-Rep modeling, modifiers, UV unwrap, `.glb`/`.usda`, `.mat.ron` -> `.wgsl` material compiler, sculpting, rigging, IK baking | **Keep Headless** | Retain for CLI/MCP procedural greyboxing and `.mat.ron` WGSL compilation; drop all GUI viewport gizmo coupling |
| `ferrix_mcp` | `rmcp` + `schemars` stdio MCP server (18 scene, HUD, prefab, mesh, material, terrain, DCC, and headless 120 Hz `game_play` tools) | **Extend** | Add native Rust TCP client for `~/.ferrix-blender/session.json` (eliminating Node.js `server.mjs`), plus `validate_depot` and `override_patch` tools |
| `ferrix_hub` | Houses **both** `src/bin/ferrix.rs` CLI (`workflow.rs`, `export.rs`, `packaging.rs`, `blender.rs`) **and** `src/bin/ferrix_hub.rs` GPUI launcher (`--features hub`) | **Refactor -> `ferrix_cli`** | Delete `src/bin/ferrix_hub.rs` and `gpui`/`objc2*` dependencies; rename crate to `ferrix_cli` (producing the `ferrix` binary) |
| `ferrix_editor` | 23-file GPUI 0.3.0 visual editor + macOS `IOSurface` FFI (`--features editor`) | **Remove / Archive** | Delete crate and GPUI subcommands (`open editor`, `ui`, `code`, `assets`, `timeline`); replace scene inspection with `ferrix play --dev-overlay` and `ferrix scene render` |
| `ferrix_platform` *(New)* | Not yet separated (`export.rs` generates bundle folders only) | **Create New Crate** | Trait boundary for `SaveStore` (shared Demo/Main saves), `Storefront` (Steam Cloud, deferred achievements, DLC depots), and `AppLifecycle` (mobile/console suspend & gamepad) |

## 2. Phase 1 Checklist — Strip GPUI Editor & Hub into Pure `ferrix_cli`

- [x] Archive or remove `crates/ferrix_editor/` and `assets/icons/ferrix_editor.*` / `ferrix_hub.*` from active workspace members in `Cargo.toml`.
- [x] Delete `crates/ferrix_hub/src/bin/ferrix_hub.rs` and remove the `hub` Cargo feature, `gpui`, `gpui_platform`, and `objc2*` target dependencies from `Cargo.toml` and `crates/ferrix_hub/Cargo.toml`.
- [x] Rename `crates/ferrix_hub` to `crates/ferrix_cli` (keeping `[[bin]] name = "ferrix"`), preserving `project.rs`, `export.rs`, `packaging.rs`, `blender.rs`, `plugins.rs`, `auth.rs`, `updater.rs`, and `workflow.rs`.
- [x] Enforce `#![forbid(unsafe_code)]` across `crates/ferrix_cli` (previously relaxed to `deny` solely for the GPUI macOS Dock icon call).
- [x] Remove GPUI window subcommands (`ferrix open editor`, `open ui`, `open code`, `open assets`, `open timeline`) and redirect `ferrix open scene` directly to `ferrix play` in Phase 1 (`--dev-overlay` hooks into this path in Phase 3).
- [x] Update `ferrix install` and `ferrix doctor` so standalone binary installation installs `ferrix`, `ferrix_mcp`, and `horror_kit` with zero `--with-editor` flag or stable-only GPUI toolchain split.
- [x] Update `.github/workflows/ci.yml` to remove `--features editor` and `--features hub` jobs and verify `RUSTFLAGS="-Dwarnings" cargo +1.87.0 test --workspace --locked` passes across macOS, Linux, and Windows.

## 3. Phase 2 Checklist — Cross-Platform Runtime Abstraction (`crates/ferrix_platform`)

- [x] Create `crates/ferrix_platform` inheriting workspace lints (`#![forbid(unsafe_code)]` in the core trait crate, isolating vendor C-ABI SDK wrappers behind optional feature-gated backend crates).
- [x] Define the `SaveStore` trait supporting atomic slot reads/writes, user-scoped subdirectories (`{64BitSteamID}` when active), and one shared save path across Demo and Full-Game builds (`%LOCALAPPDATA%\Hintless\Saves\` on Windows, `~/Library/Application Support/Hintless/Saves/` on macOS, XDG data dir on Linux).
- [x] Implement a versioned save header and forward-migration registry (`SaveVersion(u32)` + pure migration functions `v1 -> v2 -> v3`) with sample fixture files under `data/saves/` (e.g., `demo_ep01_v1.sav`, `ep02_v2.sav`).
- [x] Add `ferrix saves test --project DIR` to run every historical save fixture through the current loader in CI before any weekly episode update ships.
- [x] Define the `Storefront` trait covering: (a) deferred demo achievements (`ch1_completed = true` stored in save state during demo play, unlocked automatically when full game boots), (b) installed chapter depot / DLC entitlement detection (`ep01`..`ep06`), and (c) clean offline no-op backend for local CLI development and itch.io/DRM-free builds.
- [x] Define `AppLifecycle` and input-focus hooks bridging `winit`, `ferrix_input` (`gilrs` gamepad hot-plug), and `ferrix_ui::a11y` keyboard/controller focus navigation, including clean audio/render pause on mobile/console `Suspended`/`Resumed` events.
- [x] Enforce lowercase ASCII relative asset paths across `ferrix_storage` and `ferrix check` so case-insensitive Windows/macOS dev machines never break Linux, Android, iOS, or console filesystems.

## 4. Phase 3 Checklist — Multi-Timeline Scene Schema, Sidecar Overrides & `dev-overlay`

- [x] Extend `crates/ferrix_scene` with serializable, `schemars::JsonSchema`-derived components:
  - [x] `TimelineState` (`All`, `Past`, `Present`, `Ash`, `DoubleExposure`)
  - [x] `PackId` (`core`, `ep01`, `ep02`, `ep03`, `ep04`, `ep05`, `ep06`)
  - [x] `QualityTier` (`All`, `RtOnly`, `FallbackBaked`)
  - [x] `LightClass` (`ColdLight` for LED/fluorescent/halogen/chemical beacons vs. `FlameAsh` for fire/kerosene/embers)
  - [x] `TriggerVolume` (`id`, `bounds`, `timeline`, `once`, `script_hook`)
  - [x] `AudioEmitter` (`id`, `cue_id`, `mimic_slot`, `inner_radius`, `outer_radius`, `occlusion_weight`, `timeline`)
  - [x] `CollisionProxy` (`Box`, `Capsule`, `ConvexHull`, `TriMesh`) and `SpawnPoint` (`id`, `timeline`, `yaw`)
- [x] Implement deterministic `.overrides.ron` layering in `ferrix_scene`: base `scenes/<level>.ron` stays owned by the Blender exporter while `scenes/<level>.overrides.ron` stores live engine tuning keyed by stable `SceneId`.
- [x] Add `ferrix schema --out schemas/` to emit JSON Schema 2020-12 files (`scene.schema.json`, `overrides.schema.json`, `hud.schema.json`, `material.schema.json`, `save.schema.json`, `manifest.schema.json`) directly from Rust types.
- [x] Build a thin, feature-gated runtime debug overlay (`#[cfg(feature = "dev-overlay")]`) inside `horror_kit` / `ferrix_ui` using existing `taffy` + MSDF widgets (zero `gpui` or `egui` dependency, stripped completely from release builds):
  - [x] Live file-watcher (`mtime` / `notify`) hot-reloading `.glb` meshes, `.mat.ron`/`.wgsl` shaders, `.ron` scenes/overrides, `.fx` scripts, and `.ogg`/`.opus` audio without restarting.
  - [x] Navigation bar: Freecam toggle, **Drop Player Here**, spawn-point teleporter, and instant `TimelineState` switcher (`Past` / `Present` / `Ash` / `DoubleExposure`) + FPS / 1% low / GPU pass timing readout.
  - [x] Spatial debug wireframes: toggleable trigger boxes, collision proxies, NavMesh triangles, spatial audio attenuation spheres, and color-coded `ColdLight` (cyan) vs. `FlameAsh` (amber) light radius markers.
  - [x] Live environment & selected-entity sliders (volumetric fog, exposure, spotlight cone/falloff, audio emitter radius) with a one-click **Save to `.overrides.ron`** button.
- [x] Upgrade `ferrix play` CLI flags: `ferrix play --project DIR --scene scenes/wilson_barn.ron --state past --spawn barn_door --flags data/saves/test_ep02.ron --dev-overlay`.

## 5. Phase 4 Checklist — `SceneRenderer` Scaling, Unified VisBuffer/GI & Target Cooking

- [x] Replace the fixed `MAX_SCENE_ENTITIES = 256` uniform cap (`crates/ferrix_render/src/lib.rs`) with dynamic GPU storage buffers (`binding_array` / `var<storage, read>`) and instanced meshlet batches supporting `10,000+` static/dynamic scene instances.
- [x] Expand `crates/ferrix_render/src/scene/assets.rs` to ingest multi-node, multi-material `.glb` files exported from Blender collections (preserving node transforms, tangent frames, UV0/UV1, skinned armatures, and all 52 ARKit/FACS morph targets).
- [x] Promote `crates/ferrix_render/src/visibility.rs` (64-bit `Rg32Uint` meshlet visibility buffer + GPU frustum/cone/Hi-Z culling) and `crates/ferrix_render/src/gi.rs` (`wgpu::Features::EXPERIMENTAL_RAY_QUERY` TLAS/BLAS ReSTIR diffuse GI + soft direct ray shadows) from `examples/cube` into `SceneRenderer` as the primary `RtOnly` render path.
- [x] Implement the `FallbackBaked` lighting path in `SceneRenderer` (irradiance volume / light-probe grid + contact/cascade shadows + portable/FSR/MetalFX upscaling) for Steam Deck, non-RT PCs, mobile devices, and handheld consoles.
- [x] Add live multi-texture disk hot-reload in `SceneRenderer` (`extract_material_textures` for `albedo`, `normal`, `roughness`, `metallic`, `emissive`) and froxel volumetric flashlight/fog scattering in `horror_kit`.
- [x] Extend `ferrix_storage::cook_cache` (`ferrix cook --project DIR --target windows-rt|linux-rt|macos|steamdeck|ios|android`):
  - [x] Supercompress source `.png`/`.jpg`/`.exr` textures into `.ktx2` (UASTC + Zstd) and transcode to `BC7`/`BC5` for desktop/console or `ASTC 4x4`/`6x6` for mobile.
  - [x] Transcode source `.wav` dialogue and ambience stems into streaming `.opus` (`64–128 kbps`) with loudness metadata.
  - [x] Filter cooked outputs by `QualityTier` (stripping `RtOnly` detail maps and BLAS caches on `fallback` mobile/handheld cooks to stay under the sub-10 GB season footprint).

## 6. Phase 5 Checklist — Episodic `.pak` Depots, ElevenLabs Audio-Sync & Validation Gates

- [x] Implement packed, Zstd-compressed, seekable `.pak` archive builder and reader in `ferrix_storage` (`core.pak` + `ep01.pak`–`ep06.pak`).
- [x] Add `ferrix pack --project DIR --manifest data/manifests/ep01.toml --target windows-rt --out dist/steam/` (plus `--demo` mode packaging only `core.pak` + `ep01.pak`).
- [x] Add `ferrix audio-sync --project DIR`: parses ElevenLabs dialogue scripts (`SPEAKER:` labels, `ENTITY (<VOICE>):` mimicry slots, and `[cue]` tags), verifies every referenced `.opus`/`.ogg` stem exists, measures duration, and generates deterministic `data/dialogue/<episode>.ron` tables.
- [x] Add strict release validation gates to `ferrix check --strict --project DIR` (and MCP `validate_depot`):
  - [x] **Spoiler-Leak Gate:** Fail immediately if `core.pak`, `ep01.pak`, or `--demo` references or bundles any asset tagged `ep02`–`ep06`.
  - [x] **Reference Integrity Gate:** Verify every `SceneId`, `TriggerVolume` hook, `.fx` script path, `.mat.ron` slot, `AudioEmitter` cue, and `SpawnPoint` resolves cleanly.
  - [x] **Portability Gate:** Fail on uppercase characters or spaces in asset paths, raw `.blend` files in `dist/`, or missing `FallbackBaked` equivalents on fallback cooks.
- [ ] Complete hardware verification runs tracked in `docs/benchmarks.md`: record native Windows DX12/Vulkan DLSS & FSR timings, Linux Vulkan timings, and sustained thermal runs alongside the verified Apple M5 Pro MetalFX baseline. *(Not yet verified: current test runs are on macOS Apple Silicon only; native Windows/Linux GPU and mobile/handheld thermal hardware runs remain pending external target hardware.)*

## 7. Running This Roadmap in Google Antigravity

- **Plan Mode (`/plan`):** Invoke `/plan` referencing `@docs/engine-roadmap.md` (one Phase at a time) so Antigravity generates an interactive implementation artifact in `/artifact`.
- **Worktree Discipline:** Execute each Phase in an isolated Git branch/worktree. Require every Antigravity task to pass `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `RUSTFLAGS="-Dwarnings" cargo +1.87.0 test --workspace --locked`, and `ferrix check --project <slice>` before checking off `[x]` items.
- **Headless Visual & Gameplay Proof:** After rendering or scene-schema tasks, run `ferrix scene render --project <dir> --out artifact_preview.png` and `ferrix play-test --project <dir> --pov artifact_pov.png` so screenshots attach directly to the Antigravity review artifact.
