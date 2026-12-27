---
description: Ferrix Rust game engine contributor and Google Antigravity agent guide — CLI-first runtime, MCP authoring, Blender 5.0 add-on pipeline, MSRV 1.87 invariants, and verification gates.
---
# Working on Ferrix

> **CLI-First + Blender 5.0 + Antigravity Pivot:** Active engine requirements, GPUI Editor/Hub retirement checklists, and Blender 5.0 spatial authoring upgrades are tracked in [`docs/engine-roadmap.md`](docs/engine-roadmap.md), [`docs/blender-addon-spec.md`](docs/blender-addon-spec.md), and [`docs/antigravity-playbook.md`](docs/antigravity-playbook.md) (with Antigravity customizations in `.agents/rules/` and `.agents/skills/`). Legacy GPUI-era PDFs live in `docs/archive/`.

## Repository layout and conventions

- **Layout**: `crates/` (engine, DCC, CLI/hub, and MCP crates),
  `examples/` (`sandbox`, `cube`, `showcase`, `physics`), `docs/` (`engine-roadmap.md`,
  `blender-addon-spec.md`, `antigravity-playbook.md`, `usage.md`,
  `benchmarks.md`, `verification.md`, `docs/archive/`, and `docs/images/`), `.agents/`
  (`rules/` and `skills/`), `assets/icons/`, and `tools/` (Blender 5.0 MCP add-on,
  ANGLE staging, icon/font baking, and release benchmark sweep scripts).
- **Single agent guide**: `AGENTS.md` is the canonical contributor/agent guide
  (do not recreate lowercase `agent.md` symlinks).
- **Licensing & metadata**: Dual-licensed under `MIT OR Apache-2.0`
  (`LICENSE-MIT` + `LICENSE-APACHE`). Every new crate must inherit
  `version.workspace = true`, `edition.workspace = true`,
  `rust-version.workspace = true`, `license.workspace = true`,
  `publish.workspace = true`, and `[lints] workspace = true`.
- **MSRV & portability**: Non-editor runtime/CLI crates must compile and pass
  tests on **Rust 1.87.0** (do not use Rust 1.88+ `let` chains such as
  `if let ... && ...`). `.gitattributes` enforces LF line endings on source,
  WGSL, RON, and config files; keep string matching resilient to CRLF too.

## Performance comes first

**Aim for the highest sustainable FPS possible on every target platform**
while preserving correctness, visual quality, low input latency and smooth
frame pacing. This applies to Windows, Linux, macOS, iOS, Android and consoles.
Optimize for each target's hardware, including x86_64 and ARM64. These are
design targets. Report which devices and backends you actually tested.

- Keep rendering independent of simulation. The default 60 Hz fixed timestep
  must never impose a 60 FPS rendering cap. Respect user-selected frame limits,
  display synchronization and platform power policies.
- Profile CPU and GPU frame times to find the bottleneck. Reuse buffers, batch
  work and avoid per-frame heap allocations, blocking I/O, lock contention,
  unnecessary copies and GPU readbacks in hot paths.
- Compare release builds before and after performance changes. Repeat the same
  workload at the same resolution and quality settings after warm-up. Record
  hardware, backend, frame limits, average FPS, 1% lows and p99 frame time.
  Measure sustained performance under thermal load, particularly on mobile.
- Check for regressions on other targets. Keep platform-specific optimizations
  behind clean interfaces and disclose untested paths. Never present headless
  benchmark timings or cross-compilation as measured rendering performance.

## Working with agents and focused windows

Start with the CLI. Build it in this checkout with
`cargo build --locked -p ferrix_hub --bin ferrix` or install standalone
companion binaries once with `target/debug/ferrix install [--dir DIR] [--with-editor]`
so `ferrix` invokes sibling `ferrix_mcp`, `horror_kit`, and `ferrix_editor`
directly without Cargo overhead (check with `ferrix doctor`, or override via
`FERRIX_BIN_DIR`). Neither the Hub window nor GPUI is required for project
creation, inspection, edits, validation, presets or host builds.

- Inspect `ferrix --help` and `ferrix tools` for commands and JSON schemas.
  Run `ferrix scene query --project DIR` before editing. Use stable IDs.
  For a quick move use `ferrix scene move ID X Y Z --project DIR` to review
  the local translation and diff. Add `--save` to persist an intended edit.
  Query again to verify. Avoid overlapping writers.
- Pipe a JSON request array into `ferrix scene batch --project DIR` for one
  session or use `ferrix mcp --project DIR` for persistent stdio. Use
  `ecs_apply_tx` with the queried revision. Put explicit `scene_diff_sync`
  save last. Each new process starts at revision zero. A dry run expires on
  exit. The visible preview reads disk and cannot see an unsaved MCP world.
- When asked to show or adjust an object, run
  `ferrix open scene --project DIR --select ID` in a background terminal.
  This opens a compact interactive viewport with gizmos and live disk reload.
  Use Tab for panels. Editor autosave settings apply to manual edits.
  Use `open ui|code|assets|timeline` for the requested workspace or
  `play --project DIR` for gameplay. Only use `open editor` for the full layout.
- Use `hud query --project DIR` for the runtime HUD, `hud edit --project DIR [--save]`
  for individual widget transactions (`add`/`update`/`remove`), or `hud apply --project DIR`
  for full-tree replacement (with `--save` syncing both RON and JSON).
- Use `ferrix mesh create --project DIR --shape cube|plane|cylinder|sphere --out assets/NAME.glb`
  (with optional `--subdivide`, `--color`, `--spawn ID --pos X,Y,Z --save`) to generate
  procedural B-Rep `.glb` assets that render directly in the scene editor and Play Mode.
  Use `ferrix prefab save|spawn|list --project DIR` for reusable entity hierarchies,
  `ferrix anim query|set-clip|key|remove-key|sample --project DIR` for keyframe animation
  curves (`ferrix.anim`), `ferrix material list|create|compile --project DIR` for PBR
  material graphs (`assets/materials/*.mat.ron` + `.wgsl`), and
  `ferrix plugin verify|run --project DIR` for sandboxed Wasm plugin execution, and
  `ferrix terrain create|sculpt|sample --project DIR` for procedural heightfield terrain
  (`ferrix.terrain` + `.glb` mesh with 120 Hz heightfield collision), and
  `ferrix sculpt|rig|ik --project DIR` for M8 digital sculpting, skeletal rigging,
  heat-diffusion skinning, weight painting, Two-Bone/FABRIK IK, and Bézier animation baking.
- Use `ferrix scene render --project DIR --out FILE.png [--focus ID]` (or MCP
  `viewport_inspect` with `mode: "scene"`) for full PBR + GLB + light + HUD offscreen
  capture. Use `ferrix play-test --project DIR [--script FILE.json] [--pov FILE.png]`
  or MCP `game_play` (`start`/`step`/`state`/`stop` with `capture_pov: true`) to play
  and assert gameplay headlessly at 120 Hz. Pass `--scene PATH` for non-default scenes.
- Run `ferrix check --project DIR`, save reusable or custom export presets with
  `ferrix preset save --project DIR --name NAME [--target TARGET|custom:SLUG] [--out DIR] [--app-name APP] [--bundle-id ID] [--data-dir SUBDIR] [--include PATH] [--exclude PAT] [--meta K=V] [--hook CMD] [--no-binary]`,
  then `ferrix build --project DIR --preset NAME` (or `--out NEW_DIR`) for a
  native desktop or custom package. Check assets separately with `assets verify`.
  Smoke-test the packaged executable with `--smoke-test --mute` on a display.
- Implement new authoring operations as window-independent functions with
  validation, a scriptable entry point, machine-readable output and tests.
  Share component codecs in `ferrix_scene`. Keep GUI, tool transports and
  project management out of shipped games. Test a rejected edit, a dry run
  and a save/reopen cycle on a temporary project.

## Engine comparison and remaining work

| Workflow | Ferrix today | Next capability to verify |
| --- | --- | --- |
| [Godot command line](https://docs.godotengine.org/en/stable/tutorials/editor/command_line_tutorial.html) | Standalone installable CLI (`ferrix install` / `ferrix doctor --targets`), reusable `.ferrix/export.ron` presets, deterministic release packaging (`ferrix package`/`release` generating Homebrew/winget/Debian manifests, dry-run signing plans, and cross-target matrix probes), project creation, multi-scene `--scene` entry points, scene/prefab/mesh/HUD transactions, script syntax and HUD checks, headless 120 Hz `play-test` assertions, host builds and windowed Play Mode | Signed live release distribution channels (Homebrew tap, winget PR, APT repo) and real cross-compiled target artifacts |
| [Unreal BuildCookRun](https://dev.epicgames.com/documentation/en-us/unreal-engine/build-operations-cooking-packaging-deploying-and-running-projects-in-unreal-engine) | Asset locks, sparse sync, meshlet cooking, content-addressed incremental dependency cook cache (`ferrix_storage::cook_cache`, `ferrix cook` + integrated into `export_project`), host runtime compilation and deterministic package manifests | Target SDK builds, live signing/notarization, deployment and on-device test reports. Mobile bundle layouts alone do not verify mobile execution |
| Automated authoring | Shared editor and MCP scene schema, full-scene PBR + GLB + HUD offscreen capture, headless 120 Hz `game_play` with POV capture, individual HUD widget transactions, prefab save/instantiate, procedural B-Rep `.glb` mesh generation, digital sculpting + dyntopo + Surface Nets voxel remesh (`sculpt_mesh`), skeletal rigging + heat-diffusion auto-weight + weight painting (`rig_mesh`), Two-Bone/FABRIK IK + Bézier sequencer + animated skinned `.glb` baking (`ik_animate`), keyframe animation curve editing (`anim_edit`), reusable Bézier easing presets & multi-track curve overlays (`ferrix_anim::curves` + Timeline `V`/`S`/`M`/overlay/preset editor), multi-texture & tangent-space normal-map PBR material graphs (`ferrix_bmesh::material`, `SceneRenderer` TBN perturbation, editor `Materials` tab & `material_create`), multi-object `.ron` `ferrix.material` slot binding, sandboxed Wasm plugin execution (`plugin_run`), interactive 3D viewport sculpting/rigging/weight-paint/IK gizmos, Export Project preset modal, interactive focused views | Live multi-texture hot-reload from disk asset edits in `Materials` preview and custom user-saved easing preset libraries |
| Runtime coverage | PBR, shadows, physics, audio, navigation, animation, scripts, input, HUD with localization (`ferrix_ui::l10n`) & WCAG 2.1 accessibility/high-contrast/UI-scale/keyboard-focus (`ferrix_ui::a11y`), procedural heightfield terrain (`ferrix_terrain`) + streaming terrain GPU paging (`TerrainPager` + `TerrainGpuPager`), headless `ferrix_net` multiplayer replication (`ferrix.net` scene codec, delta snapshots, spatial interest, prediction/rollback, deterministic loopback), cross-platform upscaler adapter layer (`ferrix_render::upscale::backends`: MetalFX/DLSS/FSR/portable probing & fallback chains, Halton jitter, quality presets), opt-in macOS MetalFX spatial/temporal upscaling (`cube --features metalfx --metalfx`), and recorded Apple M5 Pro Metal release benchmark evidence (`docs/benchmarks.md`, `tools/bench_evidence.py`) | Real network socket/QUIC/relay transport, live Windows/Linux DLSS & FSR hardware runs and benchmarks, and cross-platform/mobile thermal performance evidence |

Distinguish the sandbox's 60 Hz velocity step and cube-only PNG from the
120 Hz gameplay host and real scene preview. Track gaps as work to verify,
and update this table when the implementation and tests land.

## Current implementation

- M0.1 provides a Rust 2024 Cargo workspace and desktop CI configuration.
  Inherit workspace package settings and lints, preserve Rust 1.87 compatibility
  and keep unsafe code forbidden.
- M0.2 provides the archetype ECS in `crates/ferrix_core`. Keep every component
  column aligned with its entity list. Repair the moved entity's location on
  swap removal. Test stale handles and row alignment after storage changes.
- M0.3 provides right-handed transforms (+Y up, -Z forward), SIMD math,
  a fixed clock and double-buffered thread-local scratch memory. Call
  `with_frame` once per worker per frame and handle arena exhaustion.
- M0.4 provides versioned RON scenes and prefabs. Persist unique `SceneId`
  values. Never derive identity from ECS handles, query order or runtime type
  IDs. Use stable component keys and ordered collections. Preserve byte-identical
  round trips and validate prefabs before mutating the destination world.
- `examples/sandbox` loads a scene, instantiates a cube prefab and runs a
  headless simulation.
- M1.1 adds the window-independent wgpu renderer in `crates/ferrix_render`.
  Keep winit and surface presentation in `examples/cube`. Run the GPU and window checks in `docs/verification.md` on supported
  hardware when changing rendering. Prefer hardware adapters over software.
  Windows uses WGL by default for OpenGL. Test the separate ANGLE/D3D11
  variant when changing fallback selection or MSAA resolves (see `docs/verification.md`).

- M1.2 adds the opt-in `ferrix_editor` GPUI shell. Keep its UI and viewport
  worker out of runtime builds. Use current stable for the editor and run
  the editor-feature tests, Clippy and smoke check from `docs/verification.md`.
- M1.3 adds viewport object picking, UE5-style 3D-projected gizmos (`W` Move
  cones + plane quads, `E` Rotate quarter-arcs + swept angle wedge, `R` Scale
  cube caps + plane bands + uniform center handle), World/Local space and grid
  snapping, editable inspector fields, single-step undo/redo history and saving
  to `.ferrix/sandbox.ron` without mutating bundled sandbox assets. Keep the
  transform math and history testable without a window.
- M1.4 adds macOS Metal zero-copy viewport sharing via triple-buffered
  `IOSurface`-backed `CVPixelBuffer` (`crates/ferrix_editor/src/surface/macos.rs`)
  presented through GPUI `surface()`, plus `--bench-viewport` / `--portable`
  benchmarking and CI dependency isolation checks for `sandbox` and `cube`.
  Keep `unsafe_code = "forbid"` in all runtime crates; `ferrix_editor` denies
  `unsafe_code` everywhere except the isolated macOS FFI module. Windows
  (`ID3D12Resource`) and Linux (`VkImage`/DMA-BUF) native bridges remain
  untested and fall back to the portable transfer path.

- M2.1 adds CPU meshlet cooking in `ferrix_render::geometry`. Keep cooking
  outside the frame loop, preserve the 64-vertex and 124-triangle limits,
  and test full-detail coverage, group boundaries and acyclic LOD transitions.

- M2.2 adds the opt-in `cube --visibility` hardware meshlet path. Keep the
  low-to-high 24/24/8/8 instance, meshlet, triangle and material fields in
  sync with the CPU decoder. Reserve triangle 255 for background. Run both
  cube smoke checks and the GPU test when changing the shared shaders.

- M2.3 adds `cube --gi` ground lighting with temporal and spatial reservoir
  reuse. Keep experimental device opt-in outside Ferrix. Validate both WGSL
  paths and run the analytic GI GPU test and resize smoke check. Distinguish
  shader validation from hardware ray-query execution.

- M2.4 adds `ferrix_render::upscale` and portable `--upscale` (cubic) and
  `--upscale-linear` modes. Retain native output for overlays. Keep vendor
  integrations host-provided until safe compatible SDKs are available.
  Check both filters, resize and native rendering. Record internal and
  display dimensions with `--bench-frames` results.
  `--temporal` enables jittered visibility rendering with optional GI.
  Preserve unjittered current-to-previous motion in render pixels. Test
  history reset, motion and the temporal GI resize smoke check.
  Use `--profile-frames` for host and optional GPU pass timings. Keep
  counter resolution and readback outside the measurement loop. Compare
  pacing separately with uninstrumented `--bench-frames` runs.
  In the cube host, compare `--pace` with the same presentation mode and
  queue depth. Test `--low-latency` and `--fullscreen` separately. Keep the
  pacing wait interruptible, update VSync pacing when the window changes
  monitors or resizes, and distinguish acquisition time from display latency.

- M3.1 adds `ferrix_render::character` and `cube --character [model.glb]`.
  Keep glTF decoding and sparse morph packing outside the frame loop. Apply
  position morphs before four-weight skinning. Keep the 64-channel uniform
  layout synchronized with WGSL and preserve asset target order. Test pose
  blending, named facial changes, GPU readback and character resize. Profile
  compute and raster separately from uninstrumented frame benchmarks.

- M3.2 adds `cube --character --refit`. Keep the portable BVH topology fixed
  across frames and resize. Refit unprojected skinned positions before any
  traversal. Synchronize the CPU node layout and four-way shader reduction.
  Validate every GPU bound after animation and morph changes. Profile refit
  separately against the 0.15 ms target and distinguish portable BVH timings
  from native hardware acceleration structure updates.

- M3.3 adds `cube --portrait [model.glb]`. Preserve the M3.1 skinned vertex
  stride and the separate UV and material stream. Keep skin depth rejection
  and diffusion before spatial upscaling. Test pupil, diffusion and hair
  controls independently, including unaffected pixels. Check portrait resize
  and five-pass profiling with `--refit --upscale` on supported devices.

- M3.4 adds the opt-in cube `blend` feature. Keep file watching, Blender
  export, validation, meshlet packing and replacement uploads off the frame
  loop. Preserve the previous model and cache on failed or superseded saves.
  Run cube tests and Clippy with `--features blend`, plus
  `python3 -B tools/test_bundle_assets.py`. On Blender hosts, test a live
  save, failure recovery and resize. Keep raw Blender projects out of bundles.

- M3.5 adds the optional Blender MCP add-on under `tools/blender`. Keep
  the listener opt-in, loopback-only and session-authenticated. Run bpy on
  the main thread. Regenerate `tools.json` with `schema.py` when changing
  tools. Use `python3 -B tools/blender/smoke.py` and its `--window` variant
  with Blender 5 and the Node dependencies installed. Keep the add-on and
  Node packages out of runtime builds and asset bundles.

- M4.1 adds the project-local `ferrix_mcp` stdio server. Reserve stdout for
  MCP, keep the bridge out of game dependencies and use stable scene IDs.
  Validate staged transactions before swapping state. Preserve undo, stale
  revision rejection and external change detection. Only explicit save writes
  the sandbox scene. Run the stdio tests and the ignored PNG capture test
  in `docs/verification.md` on a supported adapter.

- M4.2 adds declarative TOML/RON workspace hot reload (`.ferrix/editor.toml`
  or `.ferrix/editor.ron`) and live WGSL viewport shader recompilation
  (`.ferrix/viewport.wgsl`) in `ferrix_editor`, backed by `CubeProgram::compile`
  in `ferrix_render`. Keep file polling, parsing and shader compilation off
  the UI and viewport frame loops. Validate configs atomically and retain the
  last working workspace and pipeline on error; deleting overrides restores
  defaults. Keep viewport picking and extent calculations synchronized when
  docks, toolbar or status bar change visibility. Run editor tests, Clippy
  with `--features editor`, the `viewport_shader_replacement_and_recovery` GPU
  test, `--smoke-test` and `--bench-viewport` when changing hot reload.

- M4.3 adds `crates/ferrix_ui` (`taffy` 0.16.1 flexbox layout + triple-buffered
  instanced `wgpu 31` SDF vector renderer) and `cube --ui`. Keep `ferrix_ui`
  free of `gpui`, editor and MCP dependencies, preserve Rust 1.87 compatibility
  and `unsafe_code = "forbid"`, and always composite HUD passes post-upscale at
  native display resolution. Reuse `LayoutEngine` buffers and only re-solve on
  tree or viewport/scale changes. Run `ferrix_ui` tests, the
  `ui_renders_crisp_post_upscale_at_native_resolution` GPU test, and `--upscale --ui`
  smoke/benchmark checks when changing UI layout or rendering.

- M4.4 adds the Figma-style visual UI canvas in `ferrix_editor`
  (`canvas.rs` / `canvas_ui.rs`), backed by `ferrix_ui::UiTree` and
  `LayoutEngine`. Keep all drag/resize math, 8px grid snapping, margin anchor
  conversions, `%`/`px` constraint toggles, undo/redo, and atomic
  `.ferrix/hud.ron` + `.ferrix/hud.json` synchronization testable without a
  window. Keep file watching and parsing off the UI frame loop and default to
  3D viewport mode so `--smoke-test` and `--bench-viewport` stay unaffected.

- M5.1 adds `crates/ferrix_storage` for deterministic `assets.lock` manifests,
  SHA-256 zero-copy hardlink deduplication (`~/.cache/ferrix_assets/<sha256>`),
  sparse scene pulls, and sub-10 GB geometry/animation codecs (cluster-local
  16-bit positions, 8-bit octahedral normals/tangents, byte-grouped Zstandard,
  Smallest-Three 32-bit quaternions, and keyframe tolerance reduction). Keep
  `ferrix_storage` headless, Rust 1.87+ compatible, `unsafe_code = "forbid"`,
  and free of GPU, `gpui`, editor and MCP dependencies.

- M5.2 adds `crates/ferrix_hub` with the headless `ferrix` CLI (project
  scaffolding, discovery, `.ferrix/project.ron` engine version pinning, sparse
  asset sync, `gh` auth probing, Blender MCP add-on installer) and the opt-in
  GPUI desktop launcher (`--features hub --bin ferrix_hub`). Keep `gpui` gated
  behind the `hub` feature so default workspace builds remain headless and Rust
  1.87+ compatible. Never log or persist raw GitHub/R2 tokens.

- M5.3 adds `crates/horror_kit` as an isolated vertical-slice gameplay crate
  (120 Hz fixed ECS simulation, procedural corridor renderer with atmospheric
  fog and dynamic flashlight frustum, and post-upscale `ferrix_ui` HUD). Keep
  `horror_kit` Rust 1.87+ compatible, `unsafe_code = "forbid"`, and strictly
  free of `gpui`, `ferrix_editor`, `ferrix_mcp`, `ferrix_hub`, and `rmcp`
  dependencies and symbols (`cargo build -p horror_kit --release --no-default-features`).

- M6.1 adds `crates/ferrix_script` (Rhai-powered Godot-style `.fx` scripting
  with `_ready`/`_process` callbacks and LSP diagnostics/completions/hover/symbols),
  `ferrix_render::scene::SceneRenderer` (GGX PBR multi-primitive renderer with
  8 point lights, focused `SceneSpotlight`, wet-concrete detail, fog, and ACES),
  1:1 live `--scene` + `.ferrix/hud.ron` Play Mode in `horror_kit` with grounded
  120 Hz AABB collision, and the upgraded `ferrix_editor` (`Scene | UI | Code`
  top bar + dedicated Play button, collapsible `res://` Assets tree, editable
  `Visual`/`PointLight`/`Script` components, and multi-tab Code Editor with
  inline ghost autocomplete, per-tab undo/redo, revert, and find). Keep
  `ferrix_script` headless, Rust 1.87+ compatible, and `unsafe_code = "forbid"`.

- M6.2 adds `ferrix.mesh` project-relative static GLB references, embedded
  PBR maps and real-time shadows in the editor and Play Mode. Keep decoding
  and uploads on the asset worker. Refresh idle viewports until loads settle.
  Match WGSL shadow layers to the sun, flashlight and six faces per point light
  in +X, -X, +Y, -Y, +Z, -Z order. Run the `scene_glb_and_shadow_receivers`
  GPU test, editor smoke and a `horror_kit --scene` resize smoke with a GLB.

- M6.3 adds headless `ferrix_physics`. Keep Rapier behind `simulation` and
  register `ferrix.body` and `ferrix.joint` in both scene hosts. Resolve
  joints by stable scene ID. Validate replacement solvers before swapping.
  Keep capsule control, dynamics and script hooks on the 120 Hz clock.
  Run `cargo test -p ferrix_physics --features simulation`, the scene play
  tests, and the release resize smoke with
  `--scene examples/physics/.ferrix/sandbox.ron --upscale --smoke-test`.

- M6.4 adds `ferrix_audio` with `ferrix.audio` emitters and `ferrix.reverb`
  zones. Keep Kira and CPAL behind the playback feature and device setup,
  decoding and mixer commands off the simulation and render threads.
  Preserve silent fallback, stable scene ID ordering and grounded footsteps.
  Run `cargo test --locked -p ferrix_audio --features playback` and the
  physics demo smoke check with audio and with `--mute`. Distinguish offline
  sample tests from actual device playback.

- M6.5 adds MSDF text and pointer widgets to `ferrix_ui`, Canvas and Play Mode.
  Keep atlas generation offline, update metrics and texture together with
  `tools/bake_ui_font.py`, and preserve the font license. Keep glyphs in the
  native HUD pass. Repaint input changes without solving layout. Test clipped
  hits, capture cancellation, menu ordering, RON/JSON round trips and the M4.3
  GPU checks. Smoke-test the physics sample HUD and editor.

- M6.6 adds parent-child scene hierarchy (`ferrix_core::hierarchy`, `"ferrix.parent"`),
  keyframe animation timeline (`crates/ferrix_anim`, `"ferrix.anim"`), `gilrs`-backed
  gamepad input mapping (`crates/ferrix_input` behind `gamepad`), headless NavMesh
  baking/A* pathfinding/string-pulling (`crates/ferrix_nav`, `"ferrix.nav_agent"`),
  and desktop/mobile export packaging (`ferrix_hub::export`, `ferrix export`, and
  one-click editor Export). Keep `ferrix_anim`, `ferrix_input` (default), and
  `ferrix_nav` headless, Rust 1.87+ compatible, `unsafe_code = "forbid"`, and
  free of `gpui`, editor, hub, and MCP dependencies. Exclude raw `.blend` and
  editor-only files from export bundles and verify deterministic SHA-256 manifests.

- M7 adds the sandboxed `wasmtime` WebAssembly plugin runtime (`crates/ferrix_plugin`,
  `runtime` feature with fuel metering, memory caps, SHA-256 verification and host
  bindings), Hub plugin package management and multi-channel toolchain updater with
  rollback (`ferrix_hub::plugins`, `ferrix_hub::updater`, `ferrix plugin|update`),
  headless half-edge B-Rep modeling (`crates/ferrix_bmesh`: Mirror/Array/Catmull-Clark
  Subdivision/CSG Box modifiers, conformal UV unwrap with seam detection, node-based
  PBR material graph -> WGSL compiler, and round-trip `.usda` interchange), plus UI
  Canvas component variants & transition curves and editor B-Rep/plugin integration.
  Keep `ferrix_bmesh` and `ferrix_plugin` headless, Rust 1.87+ compatible,
  `unsafe_code = "forbid"`, and free of `gpui`, editor and MCP dependencies.

- M8 adds full DCC parity over MCP and CLI:
  - Digital sculpting (`ferrix_bmesh::sculpt` + GPU compute `ferrix_render::sculpt` /
    `sculpt.wgsl`): Clay, Flatten, Pinch, Grab, Smooth, and Crease brushes with X/Y/Z
    symmetry, crack-free dynamic topology spatial subdivision (`subdivide_region`),
    and Surface Nets voxel remeshing (`voxel_remesh`).
  - Skeletal rigging (`ferrix_bmesh::rig` + `ferrix_bmesh::glb::encode_skinned_glb`):
    hierarchical bone authoring (`Skeleton`/`Bone`), screened-Poisson heat-diffusion
    auto-skinning (`auto_weight_heat_diffusion`), multi-bone weight painting with
    normalized 4-bone influences (`paint_weight`), and skinned + animated glTF 2.0
    `.glb` export.
  - Non-linear animation sequencer & IK (`ferrix_anim::ik`, `ferrix_anim::sequencer`,
    `Easing::Bezier`): analytic Two-Bone IK with pole vector, iterative FABRIK for
    arbitrary chains, cubic Bézier curve sampling, dope-sheet retiming, and
    uniform skeletal channel baking.
  - Structured MCP tools (`sculpt_mesh`, `rig_mesh`, `ik_animate`) and `ferrix`
    CLI commands (`ferrix sculpt|rig|ik`), verified end-to-end by
    `m8_end_to_end_agent_dcc_pipeline_via_mcp` and GPU compute test
    `gpu_sculpt_grab_and_clay_displace_vertices`.
- M9 (Tracks 1–3) closes the remaining authoring, runtime, and release-pipeline gaps:
  - Multi-texture & normal-map PBR material graphs (`ferrix_bmesh::material`
    `TextureChannel`/`NormalMap`/`PbrSurface` with deterministic binding deduplication,
    `ferrix_render::scene` TBN normal perturbation with pre-allocated 1×1 fallbacks,
    editor `Materials` tab & `material_create` MCP channels).
  - Multi-track curve overlay & Bézier easing presets (`ferrix_anim::curves`
    8 built-in `EasingPreset`s + batch helpers, editor Timeline multi-track overlay,
    `V`/`S`/`M` toggles, active-track highlight, and undoable preset application).
  - Streaming terrain GPU paging (`ferrix_terrain::paging` hysteresis LOD,
    frustum/budget culling, and crack-free 4-edge skirts + `ferrix_render::terrain_paging`
    fixed-budget `TerrainPagePool`/`TerrainGpuPager` with zero steady-state allocations).
  - Headless multiplayer replication (`crates/ferrix_net` + `ferrix_scene` `"ferrix.net"`
    codec: `SceneId`-keyed delta snapshots, Smallest-Three quaternions, spatial
    `InterestGrid`, baseline-ack/keyframe fallback, interpolation, prediction/rollback,
    and deterministic `LoopbackChannel` transport; real network sockets remain to be wired).
  - Localization & accessibility in `ferrix_ui` (`ferrix_ui::l10n` deterministic RON/JSON
    catalogs with BCP-47 fallback, `{name}` interpolation, and `one`/`other` plurals;
    `ferrix_ui::a11y` WCAG 2.1 contrast/AAA high-contrast remapping, `0.75..=2.5` UI scale,
    and `FocusManager` SDF focus-ring repaint without layout re-solve).
  - Incremental dependency cook cache (`ferrix_storage::cook_cache`, `ferrix cook` +
    `export_project`) and release packaging/installers (`ferrix_hub::packaging`,
    `ferrix package`/`release`, `ferrix doctor --targets` for Homebrew/winget/Debian,
    dry-run signing verification, and cross-target matrix probes).
  - Cross-platform upscaler adapter layer (`ferrix_render::upscale::backends`
    `UpscalerKind`/`QualityPreset`/`HaltonJitter`/capability probing & fallback chains,
    `cube --probe-upscalers --upscaler --quality --size --json`, `tools/bench_evidence.py`)
    and recorded Apple M5 Pro (macOS 27.4 Metal) release GPU benchmark evidence in
    `docs/benchmarks.md` (Windows/Linux DLSS & FSR paths remain runtime-probed/untested on macOS).

Keep `ferrix_core` genre-independent and usable headlessly. Keep rendering,
editor dependencies, platform UI and game logic outside the core. The active
Markdown specs in `docs/` (`engine-roadmap.md`, `blender-addon-spec.md`, and
`antigravity-playbook.md`) describe the CLI-first + Blender 5.0 target architecture
(with legacy GPUI specs archived under `docs/archive/`). Keep `AGENTS.md`,
`README.md`, `docs/usage.md`, and `docs/verification.md` aligned with the
implemented subset as phases land.

## Verification

Run these checks before handoff.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
RUSTFLAGS="-Dwarnings" cargo +1.87.0 test --workspace --locked
cargo clippy -p ferrix_editor --all-targets --features editor --locked -- -D warnings
cargo test -p ferrix_editor --features editor --locked
cargo clippy -p ferrix_hub --all-targets --features hub --locked -- -D warnings
cargo test -p ferrix_hub --features hub --locked
```

Run `cargo run -p sandbox` for simulation or scene changes. Run
`cargo bench --bench lifecycle` when changing storage or iteration. It measures
spawn, update and despawn times for 100,000 entities.
