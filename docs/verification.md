# Ferrix Milestone Verification Runbook

Detailed per-milestone verification commands, GPU tests, smoke checks, and local pacing benchmarks preserved from the original README.
For everyday workflows see [How to Use Ferrix](usage.md); for Apple Silicon release numbers see [Benchmarks](benchmarks.md).

### Windows graphics fallback

The cube prefers a hardware DirectX 12 adapter, then Vulkan, then OpenGL,
before software rendering. The console reports the selected device. The
standard Windows build uses native OpenGL (WGL). In PowerShell, set
`$env:WGPU_BACKEND = "gl"` or `"dx12"` to isolate a backend for testing.
Use `Remove-Item Env:WGPU_BACKEND` to restore automatic selection.

For a Direct3D 11 fallback, build the ANGLE variant. wgpu 31 chooses WGL or
ANGLE at compile time. The ANGLE variant keeps DirectX 12 and Vulkan and
translates OpenGL ES through Direct3D 11. Feature level depends on the driver.
Both variants passed the pixel and resize tests in Windows 11 ARM64 on
Parallels. The direct DX12 path selected the CPU there.

Download the matching [Electron v37.10.3 Windows archive](https://github.com/electron/electron/releases/tag/v37.10.3).
With Python 3, the Rust Windows target and its linker installed, run from the
workspace root, for example on Windows ARM64 with MSVC:

```powershell
python tools/build_angle.py aarch64-pc-windows-msvc electron-v37.10.3-win32-arm64.zip
.\target\angle\aarch64-pc-windows-msvc\release\cube.exe --smoke-test
```

For x64 use `x86_64-pc-windows-msvc` and the `win32-x64` archive. The script
checks the ZIP's SHA-256 and stages the matching ANGLE DLLs and license files
alongside the executable. Keep them together. The standard build does not
require these files.


## Meshlet cooking (M2.1)

Call `ferrix_render::geometry::cook(&positions, &indices)` once per material
during asset preparation. Supply packed `[f32; 3]` positions and a `u32` triangle
list. Keep the source vertices for attribute lookup. Building the renderer
requires a C++ compiler for meshopt.

Each meshlet stores a bounding sphere and ranges into two streams. The local
triangle bytes index the meshlet’s slice of global vertex IDs. Meshlets hold
at most 64 vertices and 124 triangles. The cooker partitions by shared edges,
locks group borders during simplification and records each many-to-many
replacement in a level-of-detail DAG. Irreducible regions remain visible.

`mesh.select(tolerance)` iterates meshlet IDs without allocating. Use zero for
original detail or a positive object-space error tolerance for a coarser cut.
This CPU reference scans the hierarchy.

## Visibility buffer preview (M2.2)

```sh
cargo run --release --locked -p cube -- --visibility
```

The [visibility renderer](../crates/ferrix_render/src/visibility.rs) cooks the
cube and ground once, selects full detail on the CPU and uploads a single
batch. Hardware rasterization writes depth-tested IDs into a single-sample
`Rg32Uint` texture. From low to high bits, each texel holds instance (24),
meshlet slot (24), local triangle (8) and material (8). Triangle 255 marks
background. These IDs are local to the batch and unrelated to scene IDs.

A [full-screen pass](../crates/ferrix_render/src/visibility.wgsl) reconstructs
perspective-correct positions from the visible triangle and applies the
shared cube and grid materials. Only the GPU test reads back pixels.
This preview requires three storage buffers per shader stage. Use the default
4× MSAA path on downlevel OpenGL.
GPU LOD selection, culling and general scene submission remain future work.

## Ground lighting preview (M2.3)

```sh
cargo run --release --locked -p cube -- --gi
```

This enables the visibility path and [one-bounce lighting](../crates/ferrix_render/src/gi.wgsl)
on the nearby ground. The rotating cube is the only occluder. Each receiver
evaluates soft direct shadow visibility with four stratified rotated-disk rays
(using interleaved gradient noise and golden-ratio temporal phase) separately
from a cosine-weighted hemisphere diffuse-bounce ReSTIR reservoir that merges
temporal and nearby spatial history with clamped correction weights. The shader
checks ground position and re-evaluates bounce rays against the current
transform, using the unjittered camera for reprojection. Resizing resets both
full-resolution RGBA32Uint history textures (32 bytes per pixel combined).

The demo uses [analytic GPU intersections](../crates/ferrix_render/src/analytic.wgsl).
wgpu 31 requires an unsafe opt-in to enable experimental ray queries, so
Ferrix leaves device creation unchanged. An external host can pass a device
already configured with `EXPERIMENTAL_RAY_QUERY` and acceleration structure
limits (`using_minimum_supported_acceleration_structure_values`) and its queue
to `VisibilityRenderer::new_gi`. Check `uses_ray_queries()` for the selected
path. The [hardware path](../crates/ferrix_render/src/gi.rs) builds a static
cube BLAS and TLAS and transforms rays into cube space.

Both shader variants undergo Naga validation. The Metal GPU test exercises
the analytic path, checks lighting changes and compares warm and cold history.
Hardware traversal, general scene GI and mobile ray budgets remain unverified.

## Upscaling preview (M2.4)

```sh
cargo run --release --locked -p cube -- --gi --upscale
cargo run --release --locked -p cube -- --visibility --upscale-linear
```

Both flags render at two thirds of each output dimension, rounded up.
`--upscale` uses a nine-sample Catmull–Rom filter and `--upscale-linear`
uses one bilinear sample. Omit both for native rendering. All three cube
modes support either filter. The camera uses the display aspect ratio.
Scene rendering and reconstruction share one submission. Draw overlays
after reconstruction at display resolution.

The [backend interface](../crates/ferrix_render/src/upscale.rs) accepts
host-provided implementations. Selection requests MetalFX on Metal,
DLSS on x86-64 NVIDIA Vulkan or DX12, then FSR on Vulkan or DX12.
An unavailable provider falls through to the next choice and ultimately
to portable cubic filtering. The bundled demo supplies no vendor SDKs.
Native vendor integration and frame generation remain pending.

### Portable temporal reconstruction

```sh
cargo run --release --locked -p cube -- --temporal --gi
```

`--temporal` selects the visibility pipeline with or without `--gi`. It takes
precedence over spatial filter flags. The raster pass shifts the projection
through eight subpixel positions and writes current-to-previous motion in
render pixels. The [temporal shader](../crates/ferrix_render/src/upscale/temporal.wgsl)
precomputes variance-clipped 3×3 render-pixel color bounds (mean ± 1.25σ
intersected with min/max) in an 8×8 shared-memory compute pass packed into a
render-resolution `Rgba32Uint` texture before the display-resolution pass
reprojects history, rejects inconsistent depth and attenuates history reuse on
lighting changes. Two RGBA16Float history textures use 16 bytes
per display pixel combined, and the motion plus packed bounds attachments use
another 24 bytes per render pixel. Per-frame uniform buffers rotate across
three slots to avoid write-after-read stalls between frames in flight. Other
preview modes skip these targets.

For a custom host, construct `VisibilityRenderer::new_temporal` and
`upscale::Temporal::new` with matching input sizes. Supply an unjittered
camera to `encode_with_camera`, then pass `temporal_inputs()` to the
upscaler in the same encoder. Submit before encoding the next frame.
Resize both resources together. Call `reset_motion()` before encoding a
camera cut. The temporal test checks history accumulation, motion direction
and reset on the GPU.

### Presentation and frame pacing

The cube requests VSync by default. `--uncapped` requests AutoNoVsync.
Neither mode changes the simulation rate. Two independent switches let you
experiment with timing while keeping the renderer and resolution fixed.

- `--pace` schedules the next redraw with winit's interruptible `WaitUntil` so
  the event loop can service input before surface acquisition. Under VSync,
  when the monitor reports a refresh rate, it anchors to the hardware drawable
  release edge and wakes up to 2 ms ahead of the next refresh (clamped to a
  quarter period) so timer jitter is absorbed before acquisition, gently
  relocking without bursting if a drawable arrives freely. When uncapped (or
  when no refresh rate is reported), it adapts from acquisition wait time with
  about 1.5 ms of headroom and drops delay to zero when drawables arrive
  immediately. The model is still sampled after acquisition.
- `--fullscreen` opens a borderless game fullscreen window (toggleable at
  runtime with `F11`, `Alt+Enter`, `Cmd+Enter`, or `Cmd+Ctrl+F`; `Escape` or
  `Cmd+Q` exits). On macOS this uses instant borderless fullscreen on the
  current desktop (`simple_fullscreen` with Menu Bar and Dock hidden instead of
  a macOS Space transition), allowing Metal to bypass desktop WindowServer
  compositing when paired with `--uncapped` (which also switches the unpaced
  event loop to `ControlFlow::Poll` while visible). While focused in
  fullscreen, the OS cursor is hidden and locked and replaced by a
  native-resolution GPU-rendered pointer driven by raw mouse deltas so moving
  the mouse does not wake WindowServer; switching apps (`Cmd+Tab` / `Alt+Tab`)
  or returning to windowed mode restores the OS cursor cleanly.
- The native-resolution top-left HUD displays smoothed FPS and frame time
  (`ms`) post-upscale in the same overlay pass as the in-game cursor; pass
  `--no-hud` to hide the FPS counter.
- `--low-latency` requests a maximum frame latency of one instead of wgpu's
  default two. On the tested Metal backend this selects two drawables instead
  of three. Platforms can clamp the request. A shorter queue can increase
  frame-time variation. Neither option changes shaders or visual settings.

On an Apple M5 Pro with Metal, `--pace` improves both VSync and uncapped frame
pacing for the temporal GI preview (1280×854 to 1920×1280, three drawables,
`--always-on-top`). In five alternating release runs per setting with
AutoVsync, pacing raised median 1% lows from 84.6 to 105.5 FPS and lowered
median p99 frame time from 9.460 to 9.079 ms while keeping median average FPS
at 120.0 (profiled average acquisition wait fell from 7.825 to 1.281 ms). In
three release runs per setting with AutoNoVsync, pacing raised median 1% lows
from 75.0 to 94.9 FPS and lowered p99 from 13.194 to 9.221 ms (median average
FPS 121.0 to 120.0).

For unlocked fullscreen throughput on the same Apple M5 Pro (3600×2256
borderless fullscreen, `AutoNoVsync`, three drawables), `--fullscreen --uncapped`
measured 467–529 FPS in forward 4× MSAA and `--fullscreen --gi --temporal --uncapped`
(2400×1504 to 3600×2256) measured 437–447 FPS with 131–143 FPS 1% lows and
6.80–6.87 ms p99 (vs. 333 FPS median / 98.4 FPS 1% low / 8.71 ms p99 before the
shared-memory neighborhood compute pass). These short runs do not measure
physical display latency, sustained thermal load or non-Metal backends.

### Windowed frame profiling

For windowed pacing append `--bench-frames` (or `--bench-frames --uncapped`)
to a release run.
Keep the window visible and unchanged. `--always-on-top` can help avoid
occlusion during tests. Resizing or covering the window restarts sampling
when winit reports a size change or occlusion. After 120 warm-up frames the demo
measures 600 intervals between presentations and reports average FPS,
1% low (reciprocal mean of the six slowest intervals) and p99 frame time.
These are host presentation intervals. Display policies may limit cadence
even when requesting AutoNoVsync. Record internal and display sizes when
comparing modes because scaling changes the scene workload.

To compare scheduling, alternate these runs and repeat. Leave both the queue
depth and sync mode unchanged. Test `--low-latency` separately.

```sh
cargo run --release --locked -p cube -- --gi --temporal --bench-frames
cargo run --release --locked -p cube -- --gi --temporal --bench-frames --pace
cargo run --release --locked -p cube -- --gi --temporal --uncapped --bench-frames
cargo run --release --locked -p cube -- --gi --temporal --uncapped --bench-frames --pace
```

To investigate a slow frame, run the same workload with instrumentation.

```sh
cargo run --release --locked -p cube -- --gi --temporal --uncapped --profile-frames
```

The [profiler](../examples/cube/src/profile.rs) times surface acquisition,
encoding and submission, and presentation on the host. The event gap is
the remaining time between presentations, including scheduling and skipped
redraws. With `--pace`, it includes the intentional event-loop wait.
A shorter acquisition wait alone does not establish lower input-to-display
latency. The slowest 1% column uses the same six frame indices for every
stage. GPU timings describe work submitted during those intervals. The
GPU can overlap passes and run behind the CPU, so pass times cannot be
added to host intervals or used alone to identify the cause of a wait.

On devices with timestamp queries, the demo resolves and reads GPU counters
once after measurement ends. Missing or invalid timestamps are excluded
from pass statistics and the sample count is printed. A missing sample in
the slowest six makes that pass's slow-frame average unavailable. Other
devices report host timings only. Profiling adds overhead. Use
`--bench-frames` without profiling for release comparisons.

## Interactive feature showcase

```sh
cargo run --release --locked -p showcase
cargo run --release --locked -p showcase -- --fullscreen --uncapped
```

The [showcase demo](../examples/showcase/src/main.rs) exercises all implemented
runtime and rendering features live in one window without restarting:

- `1`–`5`: Switch between Forward 4× MSAA, Visibility Meshlets, ReSTIR Ground
  GI, GI + Temporal Upscaling, and the **Meshlet DAG LOD + Instanced ECS
  Arena** (procedural wave island cooked via `ferrix_render::geometry::cook`
  surrounded by orbiting `ferrix_core` ECS entities).
- `U`: Cycle Native, Linear, Cubic and Temporal upscaling.
- `V` / `P`: Toggle VSync/Uncapped presentation and edge-locked/adaptive pacing.
- `F11` / `Alt+Enter` / `Cmd+Enter`: Toggle borderless game fullscreen with the
  in-game GPU cursor (`Cmd+Tab` releases capture; `Escape` or `Cmd+Q` quits).
- `C` / `R` / Left-drag / Arrows / Scroll: Interactive orbit/pan/zoom camera
  and preset cuts that trigger temporal history resets.
- `Space`, `+`/`-`, `[`/`]`, `M`, `S`/`L`, `H`: Cycle motion presets, scale live
  ECS entity tiers (17 to 2,049 entities at a decoupled 60 Hz `FixedClock`
  with `FrameArena` matrix extraction), step cooked meshlet DAG LOD cuts,
  toggle per-meshlet cluster colors, verify byte-identical RON round-trips or
  reload the canonical scene, and toggle the telemetry HUD.

Run `cargo run --release --locked -p showcase -- --smoke-test` to exercise all
five modes, upscaler switches, resize, LOD stepping, ECS tier scaling and RON
round-trip verification automatically.

## M3.1 animated character

```sh
cargo run --release --locked -p cube -- --character
cargo run --release --locked -p cube -- --character --smoke-test
cargo run --release --locked -p cube -- --character --uncapped --bench-frames
cargo run --release --locked -p cube -- --character --uncapped --profile-frames
```

![Courier rendered by the Metal GPU test](images/courier.png)

**Space** pauses playback. **W** blends between walking and idle over a third
of a second. **S** toggles the smile. **Left/Right** select a morph and
**Up/Down** change its weight in quarter steps. The terminal shows the name
and manual weight. Automatic blinks and smiles take the maximum of the manual
and animated weights for named `eyeBlinkLeft/Right` and `mouthSmileLeft/Right`
targets. The [Courier generator](../examples/cube/assets/rig.py) defines the 52
custom controls. Run it with Python 3 to regenerate the bundled GLB.

Pass a trusted, self-contained GLB immediately after `--character` to try
another rig. The camera assumes a roughly two-unit-tall model standing at
the origin facing +Z. The library also accepts glTF JSON with one supplied
binary buffer through `Character::load`. This preview supports one skinned
mesh with one indexed triangle primitive, normals, four joint influences,
optional vertex colors and up to 64 position morphs. Match external facial
coefficients to `morph_names()` from mesh `extras.targetNames`. The demo
doesn't include a full ARKit rig, tracking input, textures or material import.

The CPU samples the first two LINEAR or STEP translation, rotation and scale clips,
blends local poses and writes joint matrices. A compute pass applies sparse
morphs before skinning and writes the vertex buffer for the forward pass.
The device needs compute and four storage bindings. Spatial upscaling works
with this mode. Visibility, GI and temporal reconstruction remain separate.
Use the release GPU test above for independent pose and facial pixel checks.
When timestamps are available, profiling reports `skin` and `character`
separately. Use uninstrumented runs to compare pacing.

## M3.2 animated triangle hierarchy

```sh
cargo run --release --locked -p cube -- --character --refit --smoke-test
cargo run --release --locked -p cube -- --character --refit --uncapped --bench-frames
cargo run --release --locked -p cube -- --character --refit --uncapped --profile-frames
```

Use `--refit` to maintain a portable bottom-level acceleration structure
(BLAS) for the animated mesh. Omit it to measure the same animation without
maintenance. Both modes draw the same image. The preview has no ray-based
visual effect. The pinned wgpu 31.0.1 backend issues full native builds even
for `PreferUpdate`, so Ferrix uses its own compute BVH for in-place updates.
Native hardware BLAS updates and hardware ray queries remain unverified.

`CharacterRenderer::new_with_refit` partitions bind-pose triangles once by
centroid, keeping the original raster index order intact. Each frame, skinning
writes unprojected positions. The refit pass takes the bounds of up to eight
triangles per leaf and merges up to four children per internal node. A group
processes up to four levels per dispatch. Courier has 13,760 triangles, 1,720
leaves and 2,295 nodes, requiring two dispatches. Resizing preserves the tree.

After encoding, `hierarchy()` exposes storage buffers for software traversal.
Start at `root`. Node indices below `leaves` reference consecutive triangles
in the reordered u32 index buffer. Other nodes reference consecutive child
nodes. Each 32-byte node stores lower XYZ, first index, upper XYZ and count.
Read each position from the first float4 of a 48-byte skinned vertex.
Consume buffers before encoding the next pose. The release GPU test checks
every bound against the current geometry across poses, morphs and resize.

Use the GPU `refit` timestamp pair for the 0.15 ms per-character target.
Measure frame pacing separately with `--bench-frames`. Adding `--upscale`
profiles four passes across two query sets, resolved after measurement.

## M3.3 portrait materials

```sh
cargo run --release --locked -p cube -- --portrait
cargo run --release --locked -p cube -- --portrait --refit --smoke-test
cargo run --release --locked -p cube -- --portrait --refit --uncapped --bench-frames
cargo run --release --locked -p cube -- --portrait --refit --uncapped --profile-frames
```

![Iris, the animated material study rendered on Metal](images/iris.png)

**Space** freezes the head turn and automatic pupil motion. **D** toggles
screen-space skin diffusion and **H** toggles the hair highlights.
**Up/Down** adjust pupil size manually. **P** resumes the timed dilation
cycle. The cycle uses animation time and does not measure scene brightness.

Iris is an original stylized portrait with 30,195 vertices and 54,832
triangles. Regenerate the bundled asset with
`python3 -B examples/cube/assets/portrait.py`. The preview uses the character
skinning pipeline, optional portable refit and a separate static UV and
material stream. Use `--portrait path/to/model.glb` or `Character::portrait`
with the M3.1 single-primitive layout and the following extra attributes.

| TEXCOORD_1.x per triangle | Material | TEXCOORD_0 |
|---|---|---|
| 0 | Opaque vertex color | Unused |
| 1 | Skin | Unused |
| 2 | Eye | Iris centered at (0, 0), radius 1, +V up |
| 3 | Hair | U across strands, V along strands |

The [material shader](../crates/ferrix_render/src/character/portrait.wgsl)
approximates refraction across the air, cornea and aqueous humor interfaces
with a recessed procedural iris and wet highlights. Hair uses two shifted
anisotropic lobes along the deformed strand direction. These materials use
custom tags and opaque geometry. Standard glTF PBR textures, transparent hair
cards and physically calibrated eye optics are outside this preview.

The portrait pass resolves linear color and negative skin depth to RGBA16F.
A [12-tap diffusion pass](../crates/ferrix_render/src/character/diffuse.wgsl)
combines a Gaussian core with a Cauchy tail. Red scatters farther than blue.
Depth rejection limits bleeding across silhouettes and onto other materials.
The pass runs before spatial upscaling and native-resolution overlays.
Profiling exposes separate skinning, optional refit, raster, diffusion and
optional upscale timings. The GPU test changes each control independently,
checks unaffected regions and restores the original frame after resize.

## M3.4 Blender cooking and live reload

Save a trusted Blender project under the current workspace, for example
`assets/hero.blend`. Start the preview from the workspace root.

```sh
cargo run --release --locked -p cube --features blend -- --watch-blend assets/hero.blend
```

Save edits in Blender with **Ctrl+S** or **Cmd+S**. The preview starts with
Courier and switches to the imported mesh when the first upload is ready.
Pass a directory instead of a file to import all nested Blender projects.
The last successful import is displayed. Use a file to pin the preview to
one source. Add `--portrait` for the M3.3 UV and material layout. This
preview always enables the portable BVH. Spatial upscaling is supported.

The optional `blend` feature uses headless Blender, tested with Blender
5.2.3 LTS. Set `FERRIX_BLENDER` to the executable path to override the
macOS app or `blender` on PATH. The worker disables automatic script execution
and runs the bundled [exporter](../tools/export_glb.py) in a separate process.
Use trusted assets only. The exporter never saves the source project.

- `tools/export_glb.py` supports two modes without the legacy single-mesh
  restriction or dummy armature injection:
  - **Multi-collection scene export (`ferrix blender export --project DIR`)**:
    splits meshes by Ferrix collection (`CORE_Base`, `STATE_Past`,
    `STATE_Present`, `STATE_Ash`, `STATE_DoubleExposure`, `TIER_RT_Only`,
    `TIER_Fallback_Baked`) into lowercase `snake_case` `.glb` files under
    `assets/levels/<scene>/` with full PBR materials, tangents, skins, 52+ FACS
    morphs, and shared-mesh instancing; assigns deterministic monotonic
    `SceneId`s; writes axis-converted transforms, lights (`ferrix.light_class`),
    and non-rendered gameplay markers (`MARK_Collision`, `MARK_Triggers`,
    `MARK_Audio`, `MARK_Spawns`, `MARK_Nav`) into `scenes/<scene>.ron`;
    registers exported `.glb` SHA-256 digests in `assets.lock`; and never
    overwrites `scenes/<scene>.overrides.ron` (warning on orphaned `SceneId`s).
  - **Single-file positional export (`tools/export_glb.py -- <out.glb>`)**:
    used by `cube --features blend` to export visible meshes/armatures directly
    with full PBR, tangents, skins, and morphs.
- The worker polls modification time and size every 180 ms, waits for two
  matching scans and ignores backup files and nested symlinks. It validates
  the staged GLB, packs full-detail meshlets and prepares GPU buffers and
  BVH topology before publication. The forward draw batches all meshlet
  ranges into one index stream. The GLB cache stores the exported geometry,
  not device-specific buffers. Each launch processes the selected sources.
- A save during export invalidates the candidate. Failed imports keep the
  previous cache and model. Fix the source and save again to retry. Removing
  a source leaves its cached GLB on disk. A successful swap retains playback
  time, material settings and matching named morph weights.
- `--smoke-test` waits for an import, resizes and presents 120 frames.
  `--bench-frames` and `--profile-frames` restart warm-up on each swap.
  Measurements cover steady rendering after the swap. They exclude export
  time and any frame hitch during the swap.

For a one-time headless cook and a distribution archive, run both commands
from the same workspace. Replace `assets` with the desired source subtree.

```sh
cargo run --release --locked -p cube --features blend -- --cook-blend assets
python3 -B tools/bundle_assets.py assets target/assets.zip
```

The example above produces `.ferrix_cache/cooked/assets/hero.glb`. The
[bundler](../tools/bundle_assets.py) includes only matching GLBs, checks headers
and timestamps, and excludes raw projects, backups and orphaned cache files.
Extract the archive and use `--character assets/hero.glb` in the default build.
The default build omits the watcher and Blender launcher.

## M3.5 Blender MCP add-on

Open a trusted project in Blender 5.0+ in Object Mode. In the 3D View, press
**N** and open the **Ferrix** sidebar tab, which provides four modular authoring
panels:

- **`FERRIX_PT_connection` (Bridge & Live Link)**: **Start MCP** / **Stop MCP**
  toggle, active port and project badge, `.ferrix/project.ron` project-root
  auto-detection, **Auto-Export on Save (Ctrl+S)** (`bpy.app.handlers.save_post`),
  and **Play Here in Ferrix** (`ferrix play --project <dir> --scene <current> --state <active_timeline> --dev-overlay`).
- **`FERRIX_PT_collections` (Timeline & Layer Switcher)**: one-click **Scaffold
  Ferrix Collections** (`CORE_Base`, `STATE_*`, `TIER_*`, `MARK_*` with Blender
  5.0 color tags) and **Viewport State Preview** toggles (`All`, `Past`,
  `Present`, `Ash`, `DoubleExposure`).
- **`FERRIX_PT_entity` (Entity, Marker & Light Inspector)**: read-only `SceneId`
  (plus regenerate-on-duplicate), `pack`, `timeline`, `quality_tier`,
  `material_slot_0`, and context-sensitive controls for `LightClass`
  (`ColdLight` / `FlameAsh`), trigger `hook_id`/`script_file`/`once`, spatial
  audio `audio_cue`/`mimic_slot`/radii, and collider shape selection.
- **`FERRIX_PT_validate` (Pre-Flight Check)**: checks unapplied scale/rotation,
  missing UVs, non-`snake_case` names, duplicate `SceneId`s, and episodic
  spoiler-pack boundaries, optionally runs `ferrix check`, triggers full scene
  export, and selects failing objects in one click.

Click **Start MCP**, then in an Antigravity or MCP client session running
`ferrix mcp --project <dir> --with-blender`, try “Scaffold the Ferrix
collections” or “Create a two-unit crate at (0, 0, 1), bevel it by 0.04 and
unwrap it at 60 degrees.” Review your edits before saving. **Stop MCP** ends
access. Opening another file stops the connection. Only one local Blender
session should listen at a time.

The pure-Rust bridge in [blender_bridge.rs](../crates/ferrix_mcp/src/blender_bridge.rs)
(exposed via `ferrix mcp --project <dir> --with-blender` and
`ferrix blender exec`) replaces the retired Node.js sidecar completely — zero
Node.js or npm packages are required. The modular Python add-on
(`tools/blender/ferrix_blender/{__init__,server,props,exporter,validators,ui,actions}.py`)
accepts bounded tool requests on a random IPv4 loopback port (`127.0.0.1:<port>`)
and validates a per-session 64-hex token stored alongside `project_dir` in
`~/.ferrix-blender/session.json` (with 512 KiB request and 1 MiB response
limits). When no live Blender GUI session is active (or when
`--blender-headless` / `--headless` or `--blender-blend` / `--blend` is passed),
the Rust bridge automatically falls back to executing
`ferrix_blender.actions.call(tool, args)` via
`blender --background --factory-startup --disable-autoexec`. Any process running
as that user can potentially read the session token. Start only for trusted
clients. There is no arbitrary Python or shell tool. Blender runs commands on
its main thread. Baking and exporting can pause the UI. A client timeout does
not roll back a command. Inspect the scene before retrying.

| Tool suffix after `blender_` | Operation |
|---|---|
| `scene`, `scene_tree` | Inspect up to 100 visible meshes, or query the full collection/object tree with `SceneId`s, `ferrix.*` tags, polycounts, materials and timeline visibility |
| `collection_scaffold`, `move_to_collection` | Create or verify standard Ferrix `CORE_*`/`STATE_*`/`TIER_*`/`MARK_*` collections with color tags and move objects between them |
| `set_ferrix_props`, `assign_scene_ids` | Batch-set `ferrix.*` metadata (`pack`, `timeline`, `quality_tier`, `light_class`, markers, audio, material slot) and assign monotonic positive `SceneId`s |
| `place_marker`, `generate_collision_proxies` | Spawn pre-tagged `MARK_Triggers`/`MARK_Audio`/`MARK_Spawns`/`MARK_Nav` empties or auto-generate box/convex-hull/decimated trimesh colliders in `MARK_Collision` |
| `batch_normalize`, `duplicate_timeline_variant` | Normalize object/mesh/material/image names to lowercase ASCII `snake_case` (optionally applying static transforms) and duplicate props across `STATE_*` timeline variants with distinct `SceneId`s |
| `primitive`, `mesh`, `transform` | Create a cube, sphere, cylinder or indexed mesh and set local transforms |
| `modifier`, `remove_modifier`, `geometry_nodes` | Bevel, solidify, remove Ferrix-prefixed modifiers or add a face extrusion graph |
| `unwrap`, `pack`, `pbr_material` | Mark angle seams, unwrap a new UV layer, pack active islands, and author Principled BSDF materials (with optional `.mat.ron` export) |
| `bake`, `bake_maps` | Bake Cycles ambient occlusion (`bake`) or `AO`/`NORMAL`/`ROUGHNESS` maps up to `4096×4096` (`bake_maps`) |
| `weights`, `facs` | Paint a named vertex group and offset its vertices to create or update any of the **52 standard ARKit / FACS** facial shape keys |
| `validate_scene` | Run pre-export diagnostics (scale/rotation, UVs, `snake_case`, duplicate `SceneId`s, spoiler-pack rules, optional `ferrix check`) returning structured JSON findings |
| `export`, `export_scene` | Export a single mesh to `.ferrix_exports` (`export`) or perform full multi-collection `.glb` + `scenes/<level>.ron` export preserving `.overrides.ron` (`export_scene`) |

The `blender_facs` `channel` enum covers all **52 standard ARKit / FACS**
blendshape names matching `ferrix_render::character`. The
[schemas](../tools/blender/ferrix_blender/tools.json) list all 26 `blender_*`
tool arguments, and
[blender_manifest.toml](../tools/blender/ferrix_blender/blender_manifest.toml)
declares Blender 5.0 Extensions metadata and permissions. For deterministic
multi-collection scene export into `assets/levels/<scene>/` and
`scenes/<scene>.ron`, run `ferrix blender export --project <dir> [--changed] [--save-ids]`
or invoke `blender_export_scene`.

### Install, diagnose, or verify

From the repository root, use Rust and Python 3 (zero Node.js dependencies):

```sh
# Check Blender 5.0+ executable, version, add-on manifest, and live MCP session
ferrix blender doctor --json

# Auto-detect Blender 5.0+ add-ons directory and install ferrix_blender
ferrix blender install

# Regenerate tools.json and package target/ferrix_blender.zip (including blender_manifest.toml)
python3 -B tools/blender/schema.py
python3 -B tools/blender/package.py

# Pure-Python add-on & exporter unit tests + Rust bridge/CLI tests (no Blender required)
python3 -B tools/test_blender_addon.py
python3 -B tools/test_export_glb.py
cargo test --locked -p ferrix_cli -p ferrix_mcp

# End-to-end Blender 5.0+ N-Sidebar + 26-tool MCP + multi-collection export smoke test
FERRIX_BLENDER=/Applications/Blender.app/Contents/MacOS/Blender python3 -B tools/blender/smoke.py
```

Configure a project-scoped stdio MCP server named `ferrix` with `ferrix` as the
command and `["mcp", "--project", ".", "--with-blender"]` as its arguments (or
invoke `ferrix_mcp <project_dir> --with-blender` directly). `smoke.py`
installs `target/ferrix_blender.zip` into a temporary Blender profile, asserts
registration of all 4 N-Sidebar panels and key operators plus `{port, token,
project_dir}` in `session.json`, verifies invalid token rejection on the TCP
socket, exercises all **26** `blender_*` tools (including expanded 52-FACS
channels and `blender_export_scene` with `.overrides.ron` preservation) over
real stdio JSON-RPC through `ferrix_mcp --with-blender`, and runs a
multi-collection `tools/export_glb.py` export verifying `.glb` outputs,
`scenes/<scene>.ron`, untouched `.overrides.ron`, and orphaned-`SceneId`
warnings.

## M4.1 Native Ferrix MCP server

Build the stdio server and run the transport and session tests from the repository root.

```sh
cargo build --release --locked -p ferrix_mcp
cargo test --locked -p ferrix_mcp
# Requires a working wgpu adapter
cargo test --release --locked -p ferrix_mcp --test session -- --ignored
```

For T3 Code, register a project MCP server named `ferrix` with the absolute
path to `target/release/ferrix_mcp` (`.exe` on Windows) as the command and
the absolute project root as its sole argument. The root defaults to the
working directory. Rebuild and restart the server after source changes.
The server uses rmcp 0.10 for Rust 1.87 compatibility and negotiates the
2025-03-26 protocol. It publishes schemars input schemas and checks typed
requests and scene invariants before committing changes.

Each process owns an independent sandbox world loaded from
`.ferrix/sandbox.ron` or the bundled starter and cube prefab. Embedders can
use `ferrix_mcp::Server::open` and `execute` directly. Play Mode reads
saved changes on startup and hot-reloads on disk edits. Avoid simultaneous writers. Save checks for
external changes before atomic replacement, without locking other processes.

Start with `ecs_query` and pass the returned revision to each mutation.
A failed batch leaves the world, revision and history intact. The following
example assumes a fresh session.

| Tool | Arguments | Result |
| --- | --- | --- |
| `ecs_query` | `{"component":"velocity"}` | Entities in stable ID order. Optional exact ID, name and component filters combine. |
| `ecs_apply_tx` | `{"revision":0,"operations":[{"op":"rename","id":2,"name":"Player"}]}` | One undoable batch of 1–128 edits. |
| `playtest_step` | `{"revision":1,"ticks":30,"cube_velocity":[1,0,0]}` | Integrates velocity at 60 Hz for 1–600 ticks. The optional velocity persists. Physics and gameplay state machines are outside this sandbox. |
| `ui_apply_tx` | `{"revision":2,"panels":[{"id":"bar","rect":[8,8,80,12],"rgb":[64,180,255]}]}` | Replaces the session overlay. Nested children use parent-relative pixel rectangles, unique IDs, 8 levels and 128 panels maximum. |
| `viewport_inspect` | `{}` | Returns metadata and an on-demand 768×512 PNG of the grid, cube 2 and overlay. Other entities appear in metadata only. |
| `scene_history` | `{"revision":3,"action":"undo"}` | Restores one previous state. Use `redo` with the next revision to restore the edit. |
| `scene_diff_sync` | `{"action":"diff"}` | Shows changed entities with disk and runtime values. Use `save` or `reload` with the current revision for explicit synchronization. Only ECS data persists. |

Edit operations include `spawn`, `despawn`, `rename`, `transform`, `velocity`
and `remove_velocity`. Use positive JavaScript-safe integer scene IDs.
Saved projects may be empty. The unsaved starter reserves ID 2 for capture.
Use `move` for local translation alone, `set_component` with `id`, `key` and a
`ron` string for registered extras, and `remove_component` with `id` and `key`.
Query results include the current RON values in `components`.
Full transforms require translation,
normalized XYZW rotation and scale. The session supports 4096 entities and
nonblank names up to 256 UTF-8 bytes. Reload resets the tick counter.
Undo changes memory only, so save explicitly to persist a reversal.

## M4.2 Live WGSL shader replacement (GPUI editor UI retired in Phase 1)

The GPUI workspace hot-reload shell in `ferrix_editor` (`.ferrix/editor.toml`)
was retired in Phase 1. Runtime WGSL shader compilation and recovery
(`CubeProgram::compile` in `ferrix_render`) remain intact and verified via the
`cube` GPU test:

```sh
cargo test --release --locked -p cube --test gpu -- --ignored viewport_shader_replacement_and_recovery
```

## M4.3 Screen-space flexbox HUD (`ferrix_ui`)

`crates/ferrix_ui` provides a standalone, editor-free 2D HUD runtime built on
`taffy` 0.16.1 for flexbox layout and a single-pass instanced `wgpu 31` SDF
vector renderer composited post-upscale at native display resolution (keeping
Rust 1.87 compatibility and zero `unsafe` code; `vello 0.12.1` requires Rust
1.89 and an older `wgpu`).

- Declarative versioned `UiTree` with deterministic RON round-trips and
  validation (node count, depth, unique IDs, finite styles).
- `LayoutEngine` solves logical flexbox styles to physical pixels at the
  display scale factor, propagates clip rectangles, and supports clipped
  reverse-paint-order hit testing.
- `UiRenderer` uploads triple-buffered instance rings and draws anti-aliased
  rounded rectangles, borders, and clipped containers with `LoadOp::Load`
  directly onto the native swapchain after spatial or temporal upscaling.

Preview the HUD over an upscaled scene and run the layout and GPU tests:

```sh
cargo run --release --locked -p cube -- --upscale --ui
cargo test --locked -p ferrix_ui
cargo test --release --locked -p cube --test gpu -- --ignored ui_renders_crisp_post_upscale_at_native_resolution
```

## M4.4 Visual UI canvas (GPUI canvas retired in Phase 1)

The GPUI visual UI canvas in `ferrix_editor` was retired in Phase 1. Declarative
HUD layouts (`.ferrix/hud.ron` and `.ferrix/hud.json`) remain authored and
validated through `ferrix hud query|edit|apply` and MCP `hud_apply_tx`, backed
by `ferrix_ui::UiTree` and `LayoutEngine`.

## M5.1 Sub-10 GB storage pipeline & `assets.lock` (`ferrix_storage`)

`crates/ferrix_storage` implements Ferrix's content-addressed asset cache,
deterministic `assets.lock` manifest, and binary compression codecs (Rust 1.87+,
`unsafe_code = "forbid"`, zero GPU or editor dependencies):

- **Deterministic `assets.lock` & SHA-256 hardlink cache**: `AssetLock` stores
  sorted `BTreeMap` entries with SHA-256 checksums, byte sizes, format tags, and
  scene tags. `AssetCache` deduplicates immutable blobs under
  `~/.cache/ferrix_assets/<sha256>` via zero-copy filesystem hardlinks (falling
  back to copy across filesystems) and supports sparse scene-level pulling
  (`pull --scene <scene_id>`) and working-tree checksum verification.
- **Geometry & skeletal animation compression**: cluster-local 16-bit quantized
  positions, 8-bit octahedral normals/tangents, byte-grouped lane transposition,
  Smallest-Three 32-bit quaternions, tolerance-based keyframe reduction, and
  Zstandard stream compression.

Run the storage tests and codec compression benchmark:

```sh
cargo test --locked -p ferrix_storage
cargo run --release --locked -p ferrix_storage -- bench-pack
```

## M5.2 Ferrix CLI (`ferrix_cli`)

`crates/ferrix_cli` (renamed from `ferrix_hub` in Phase 1 after retiring the
opt-in GPUI desktop launcher) provides the headless `ferrix` CLI (Rust 1.87+,
`#![forbid(unsafe_code)]`, zero `gpui` deps):

- Project scaffolding (`ferrix new`), local workspace discovery (`ferrix list`),
  and atomic `.ferrix/project.ron` engine version pinning (`ferrix pin`).
- Sparse scene asset pulling and SHA-256 verification backed by `ferrix_storage`
  (`ferrix assets pull --project <dir> --scene <id>`, `ferrix assets verify`,
  `ferrix cache status`).
- Non-secret GitHub CLI (`gh`) auth detection and Blender 5.0+ toolchain
  diagnostics, add-on installation, live/headless MCP execution, and
  incremental multi-collection scene export (`ferrix blender status|doctor|install|exec|export`).
- Standalone companion binary installation and health checks (`ferrix install`,
  `ferrix doctor`).

```sh
cargo test --locked -p ferrix_cli
cargo run --locked -p ferrix_cli --bin ferrix -- doctor
```

## M5.3 Horror vertical slice (`horror_kit`)

`crates/horror_kit` is a standalone vertical-slice game crate built strictly on
`ferrix_core`, `ferrix_render`, and `ferrix_ui` with zero `gpui`,
`ferrix_cli`, `ferrix_mcp`, or `rmcp` dependencies:

- **120 Hz ECS gameplay simulation**: first-person corridor movement with
  head-bob, sprint stamina drain/recovery, flashlight battery drain and
  low-battery flicker, and view-cone interactables (battery cell pickup and
  emergency fuse box), decoupled from uncapped rendering.
- **Corridor renderer**: procedural architectural corridor with 4× MSAA,
  exponential height + distance atmospheric fog, dynamic flashlight frustum
  with volumetric beam scatter, and a pulsing emergency red beacon.
- **Post-upscale `ferrix_ui` HUD**: native-resolution battery meter, stamina
  meter, and dynamic interaction reticle composited after optional `--upscale`.

Controls: click window to capture mouse look (or `Arrow keys` look, `Tab`/`Esc`
release cursor), `WASD` move, `Shift` sprint, `F` toggle flashlight, `E`
interact, `Escape` (when cursor released) quit.

```sh
cargo run --release --locked --no-default-features -p horror_kit -- --upscale
cargo test --locked -p horror_kit
```

## M6.1 Lit PBR `SceneRenderer`, 1:1 Live Play Mode & `.fx` Scripting

Ferrix unifies offscreen scene rendering, playable 120 Hz runtime execution,
declarative HUDs, and Godot-style scripting into a single live authoring workflow:

- **Lit PBR `SceneRenderer` (`crates/ferrix_render/src/scene.rs`)**:
  - Multi-primitive rendering (**Box**, **Plane**, **Cylinder**, **Sphere**)
    with Cook-Torrance GGX PBR, ACES filmic tone mapping, procedural
    poured-concrete grain, panel seams, contact AO, and glossy wet-floor
    puddles.
  - Up to **8 dynamic point lights**, a focused dual-ring **flashlight
    spotlight** (`SceneSpotlight`), and exponential volumetric distance fog.
  - Preserves custom `.ferrix/viewport.wgsl` hot reload automatically when an
    override shader is present.
- **1:1 Live Play Mode & Grounded 120 Hz FPS Controller (`horror_kit --scene`)**:
  - Running `ferrix play --project DIR` (or `ferrix open scene --project DIR`)
    launches your project's exact scene and `.ferrix/hud.ron` UI tree using the
    same `SceneRenderer` and post-upscale `ferrix_ui` compositor.
  - Grounded 120 Hz player controller with gravity, Spacebar jump, sprint
    stamina, walk/sprint head-bob, an upright Rapier capsule, immediate mouse
    look, and `F` focused flashlight cone.
  - Live 1-second hot reload for `.ferrix/sandbox.ron` / `scenes/main.ron`,
    `.ferrix/hud.ron`, and attached `.fx` scripts while Play Mode is running.
- **Godot-Style `.fx` Scripting Engine & LSP (`crates/ferrix_script`)**:
  - Full Turing-complete scripting language powered by Rhai (`f32_float`,
    `unsafe_code = "forbid"`, Rust 1.87+ compatible) with pre-compiled AST
    execution at 120 Hz.
  - Lifecycle hooks (`fn _ready(node)` and `fn _process(node, dt)`) with direct
    `node.*` transform, material, light, time, player distance, and pickup
    APIs plus math helpers (`sin`, `cos`, `abs`, `clamp`, `lerp`).
  - Built-in LSP module (`ferrix_script::lsp`) providing structured line/column
    diagnostics, context-aware completions (`node.`, hooks, math, user symbols),
    hover signatures, and document symbol outlines.
- **Project Templates (`crates/ferrix_cli`)**:
  - Distinct CLI templates (`ferrix new DIR --template empty|starter|horror`,
    including a 15-entity lit 3D horror corridor with `scripts/battery_pickup.fx`
    and `scripts/beacon_flicker.fx`). The legacy GPUI editor and hub desktop
    shells added in M6.1 were retired in Phase 1.

```sh
cargo test --locked -p ferrix_script
cargo run --locked -p ferrix_cli --bin ferrix -- play --project examples/physics --smoke-test --mute
```

## M6.2 · GLB scenes, PBR materials and shadows

Put a self-contained `.glb` in your project's `assets/` directory and reference
it from a scene entity component—for example,
`(key: "ferrix.mesh", value: (file: "assets/room.glb"))`—via RON, `ferrix scene`,
or MCP `ecs_apply_tx`. The optional `ferrix.visual` color and roughness multiply
the imported values, and both `ferrix scene render` and Play Mode load the same
project-relative reference.

The loader traverses the default scene, bakes node transforms, and uploads
indexed or non-indexed triangles, strips and fans on a background thread.
It uses UV0 and embedded PNG/JPEG images. Base color is sRGB. Normal,
occlusion (R), roughness (G) and metallic (B) are linear. Shared ORM images
can serve both glTF texture slots. The current path is static and opaque,
with repeat sampling. Animation, alpha modes, external files and compressed
geometry are outside this path. The renderer caches each file for its lifetime.
A primitive appears during loading and stays visible on error. Check stderr
for details and reopen the project after replacing a file.

The studio sun covers a 48 m square centered near the camera. Horror projects
preview the player flashlight. Up to eight point lights each use six faces.
The renderer caches 512 × 512 depth layers, refreshes them when projections or
casters change and filters depth comparisons in the lighting pass. The grid
doesn't cast shadows. Use a plane or a mesh as a shadow receiver.

The GPU test uses [a textured triangle](../examples/cube/assets/pbr_triangle.glb)
and checks occlusion and recovery for each light type after resize.

```sh
cargo test --release --locked -p cube --test gpu scene_glb_and_shadow_receivers -- --ignored
cargo run --release --locked -p horror_kit -- --scene .ferrix/sandbox.ron --smoke-test
```

### M6.2 local performance check

Apple M5 Pro, macOS Metal, release `horror_kit --scene .ferrix/sandbox.ron
--bench-frames`, 1920 × 1280 native, AutoVsync, 120 warm-up frames and 600
measured frames. The scene contained the anchor and cube with studio lighting.
The baseline measured 120.0 FPS, 57.0 FPS 1% low and 17.352 ms p99.
The final run measured 120.2 FPS, 58.6 FPS 1% low and 16.873 ms p99.
These short display-synchronized runs check pacing. They do not measure
the cost of a large GLB, eight moving lights or sustained thermal load.

## M6.3 · 3D physics in Play Mode

Try the [physics scene](../examples/physics/.ferrix/sandbox.ron). The orange
ball uses a downward ray to control its glow and a collision callback to
bounce. The blue plate lights up on trigger entry and dims on exit. A ball
joint suspends the pendulum from its pivot.

```sh
cargo run --release --locked -p horror_kit -- --scene examples/physics/.ferrix/sandbox.ron
```

### Authoring

Author bodies and joints via RON scene components (`ferrix.body` and
`ferrix.joint`), `ferrix scene`, or MCP `ecs_apply_tx`. Motion modes include
`Fixed`, `Dynamic`, `Kinematic`, `Disabled`, and `Auto`, with solid or trigger
colliders. Scale sets the full dimensions in metres. Boxes follow entity
rotation. Spheres use the smallest dimension. Cylinders and capsules run along
local Y. Planes are 1 cm thick. GLBs use these same primitive proxies.

Give two entities explicit bodies, including at least one dynamic body for
visible motion, and attach a `Ball`, `HingeY`, or `Fixed` joint targeting a
stable `SceneId`. Each source has one outgoing joint. Anchors use local metres,
independent of scale.

```ron
(key: "ferrix.body", value: (motion: Dynamic, shape: Capsule, density: 2.0,
    friction: 0.5, restitution: 0.1, velocity: (1.0, 0.0, 0.0))),
(key: "ferrix.joint", value: (target: 4, kind: Ball,
    anchor: (0.0, 0.85, 0.0), target_anchor: (0.0, 0.0, 0.0))),
```

Auto follows the visual shape, using fixed bodies for scenery and kinematic
bodies for scripted objects. Spawn markers, lights and pickups have no
automatic body. The player uses a rotation-locked capsule, with gravity
of 19.6 m/s² and a ground plane at Y = 0. Play Mode rebuilds the solver on a
valid scene save, resetting dynamic objects to authored poses and velocities.
An invalid joint or body leaves the running simulation intact.

### Scripting

At 120 Hz, scripts receive contact transitions from the previous step,
then `_process(node, dt)` and `_physics_process(node, dt)` run before the
next integration. Return `node` from each callback. Set `node.vel_x`,
`node.vel_y` or `node.vel_z` in m/s for a dynamic body. Move a kinematic
body by writing its transform. The renderer runs independently.

- `_on_collision_enter(node, other)` and `_on_collision_exit(node, other)`
  report solid contact transitions.
- `_on_trigger_enter(node, other)` and `_on_trigger_exit(node, other)`
  report sensor transitions. Both participants can receive callbacks.
- `other` is a decimal scene ID string, `"ground"` or `"player"`.
  `node.scene_id` is also a string to preserve all 64 bits.
- `node.raycast(x, y, z, range)` casts from the node along a world-space
  direction, skipping sensors and the caller. Check `hit` before reading
  `id`, `distance`, `nx`, `ny` and `nz` on the returned map.

See [bounce.fx](../examples/physics/scripts/bounce.fx) and
[plate.fx](../examples/physics/scripts/plate.fx). Run the headless checks with
`cargo test --locked -p ferrix_physics --features simulation` and
`cargo test --locked -p horror_kit scene_play`.

### M6.3 local pacing check

On an Apple M5 Pro with Metal, release `horror_kit --scene` at native
1920 × 1280 with AutoVsync measured 600 frames after 120 warm-up frames.
The M6.2 sandbox run recorded 120.2 FPS, 58.6 FPS 1% low and 16.873 ms p99.
The same sandbox with Rapier recorded 120.0 FPS, 58.2 FPS 1% low and
16.966 ms p99. The physics demo recorded 120.0 FPS, 58.2 FPS 1% low and
16.872 ms p99. These short, synchronized measurements don't isolate solver
time or establish sustained performance on other hardware.

## M6.4 · Spatial audio in Play Mode

Run the [physics and audio demo](../examples/physics/.ferrix/sandbox.ron).
Turn toward the pivot on the left to hear its looping hum. The bouncing
ball plays a chime on each landing. Walk toward the ball to enter the
reverb zone. Walking and sprinting have different footstep rhythms.

```sh
cargo run --release --locked -p horror_kit -- --scene examples/physics/.ferrix/sandbox.ron
```

Attach WAV, Ogg Vorbis, MP3 or FLAC clips to scene entities via `ferrix.audio`
(setting autoplay or script control, once or loop, volume in dB, and range in
metres). Audio-only entities have no automatic collider and are hidden in Play
Mode. Attach `ferrix.reverb` to define a box reverb zone using the entity's
position, rotation, and full scale; the strongest overlapping zone controls the
listener's wet mix, fading inside the boundary.

```ron
(key: "ferrix.audio", value: (file: "assets/strike.wav", volume_db: -8.0,
    range: 35.0, autoplay: false, looping: false)),
(key: "ferrix.reverb", value: (mix: 0.42, fade: 0.75)),
```

Use `node.play_audio()` to start or restart the attached clip and
`node.stop_audio()` to fade it out. Return `node` from the callback.
See [bounce.fx](../examples/physics/scripts/bounce.fx) for a collision example.

The playback worker decodes project-local clips into memory once per scene
load and shares samples across emitters. The first 64 emitters in scene ID
order each have one voice. Scene reload restarts autoplay. Use short clips
and loops. Missing files are logged and skipped. If device initialization
fails, gameplay continues silently. Pass `--mute` to skip device setup.
The headless mixer tests run with
`cargo test --locked -p ferrix_audio --features playback`.

### M6.4 local pacing check

Apple M5 Pro, macOS Metal, release physics demo at native 1920 × 1280,
AutoVsync, 120 warm-up frames and 600 measured frames per run.
With Kira and two emitters enabled, the demo averaged 119.8 FPS with
a 58.0 FPS 1% low and 16.851 ms p99. With `--mute`, it averaged 120.0 FPS
with a 58.1 FPS 1% low and 17.122 ms p99. These short runs measure frame
pacing. Audio latency and sustained thermal performance remain unmeasured.

## M6.5 · Interactive HUD and TrueType text

Run the sample with a free cursor. Click **Flashlight**, drag **Look sensitivity**
or choose **Inverted Y**. Click outside the controls to capture the mouse and
press Tab to release it. Escape dismisses an open menu or releases capture
before exiting.

```sh
cargo run --release --locked -p horror_kit -- --scene examples/physics/.ferrix/sandbox.ron --upscale
```

Author `Label`, `Button`, `Slider`, and `Menu` widgets in `.ferrix/hud.ron`
(or via `ferrix hud edit|apply` and MCP `hud_apply_tx`, syncing RON and JSON
atomically). Play Mode renders text using the baked Inter MSDF atlas.

| RON widget | Play Mode binding |
| --- | --- |
| `Label("Look sensitivity")` | Single centered line clipped to its bounds |
| `Button("Flashlight")` | ID `flashlight` toggles the light on release inside |
| `Slider(0.5)` | ID `sensitivity` maps 0–1 to 0.25–1.75× mouse gain |
| `Menu(["Normal Y", "Inverted Y"])` | ID `vertical_look` inverts pitch at index 1 |

Other hosts can pass physical pointer events to `UiState::pointer` and handle
`UiAction` by node ID. Use `LayoutEngine::solve_with_state` for geometry changes
and `repaint` after a batch of dirty input. Reset state on tree replacement.
Legacy panels need no new fields. The default `font_size` is 16 logical pixels.

The wgpu 31 HUD pass draws multi-channel signed distance field (MSDF) glyphs
alongside vector shapes at display resolution. The published glyphon 0.12
targets wgpu 30, so this path uses Ferrix's existing instance buffer and WGSL.
The bundled Inter Regular atlas covers printable Latin-1 with pair kerning.
Unsupported characters use `?`. Complex shaping and runtime font loading are
outside this implementation. Rebuild the checked-in atlas with a current
stable toolchain and a licensed TrueType file. The original face comes from
`cosmic-text` 0.14.2, under the SIL OFL in `crates/ferrix_ui/fonts/Inter-LICENSE`.

```sh
cargo install fontdf --version 0.1.0 --locked --features cli
python3 tools/bake_ui_font.py /path/to/Inter-Regular.ttf
cargo test --locked -p ferrix_ui
cargo test --release --locked -p cube --test gpu -- --ignored ui_renders_crisp_post_upscale_at_native_resolution
```

### M6.5 local pacing check

Apple M5 Pro, macOS Metal, release `cube --upscale --ui --bench-frames`,
1280 × 854 cubic to 1920 × 1280, AutoVsync, queue depth 2, 120 warm-up and
600 measured frames per run. The badge changed from a bar to an Online label.

| Badge | Average FPS | 1% low FPS | p99 frame time |
| --- | ---: | ---: | ---: |
| Bar | 119.5 | 55.5 | 17.267 ms |
| MSDF label | 120.0 | 59.1 | 16.543 ms |

A separate instrumented run averaged 0.537 ms CPU encode and submit,
0.132 ms GPU forward and 2.305 ms GPU upscale. The profiler does not isolate
HUD time. These short synchronized runs cannot establish a speedup or
sustained thermal performance.

## M6.6 · Scene hierarchy, animation timeline, gamepads, NavMesh AI and export packaging

M6.6 completes the desktop/mobile gameplay authoring loop across core, runtime, CLI and MCP:

- **Scene Hierarchy (`ferrix_core::hierarchy`)**: persistent `Parent(SceneId)` (`"ferrix.parent"`) links with cycle prevention, world-preserving reparenting, and propagated world transforms in scene rendering and Play Mode.
- **Animation Timeline (`crates/ferrix_anim`)**: RON-serialized `AnimationPlayer` (`"ferrix.anim"`) with multi-track `Step`, `Linear` and `EaseInOut` keyframes for translation, Euler rotation, scale, emissive and light intensity, authored via `ferrix anim` / MCP `anim_edit` and driven on the 120 Hz clock or from `.fx` scripts (`node.play_anim()`, `node.stop_anim()`).
- **Gamepads (`crates/ferrix_input`)**: `gilrs`-backed controller polling (gated behind the `gamepad` feature) with smooth radial deadzones, customizable button mappings and Play Mode integration (left stick move, right stick look with HUD sensitivity/invert-Y, South jump, Left Thumb/Trigger sprint, North/Right Bumper flashlight, West interact, Start pause).
- **NavMesh AI (`crates/ferrix_nav`)**: headless 2.5D navigation grid baking from scene floors and obstacles, deterministic A* pathfinding with diagonal corner-cut prevention and line-of-sight string-pulling, `NavAgent` (`"ferrix.nav_agent"`) steering on the 120 Hz clock, and `.fx` script hooks (`node.nav_set_target(x, y, z)`, `node.nav_stop()`).
- **Desktop & Mobile Export Packaging (`ferrix_cli::export`)**: `ferrix export` and `ferrix build` CLI subcommands producing deterministic `macos-app`, `linux-bundle`, `windows-bundle`, `ios-bundle` and `android-bundle` packages with sorted SHA-256 `export_manifest.ron` files while strictly excluding raw `.blend` and tool/MCP files.

```sh
cargo test --locked -p ferrix_core -p ferrix_anim -p ferrix_input -p ferrix_nav -p ferrix_cli -p horror_kit
cargo test --locked -p ferrix_input --features gamepad
cargo run --locked -p ferrix_cli --bin ferrix -- export --project examples/physics --target macos-app --out /tmp/ferrix-export
```

## M7 · `wasmtime` plugins, CLI updater & `ferrix_bmesh` modeling

M7 expands Ferrix's headless authoring and extension pipeline:

- **Sandboxed WebAssembly Plugins (`crates/ferrix_plugin`)**: zero-trust `wasmtime` runtime (behind the `runtime` feature) with strict fuel metering, memory caps (`StoreLimits`), SHA-256 `plugin.ron` verification, and explicit permission-checked host bindings (`emit_field`, `emit_gizmo_line`, `log_code`).
- **CLI Package Manager & Multi-Channel Updater (`ferrix_cli`)**: search/install/list/remove verified WASM plugins (`ferrix plugin search|list|install|remove`) and switch between `stable`, `beta`, and `nightly` toolchains with atomic rollback (`ferrix update status|switch|rollback`).
- **In-Engine B-Rep Modeling & `.usda` Interchange (`crates/ferrix_bmesh`)**: headless half-edge `BMesh` topology, non-destructive modifiers (`Mirror`, `LinearArray`, `RadialArray`, Catmull-Clark `Subdivide`, `CsgBox`), automatic dihedral seam detection & conformal UV unwrapping, node-based PBR `MaterialGraph` compiling to native WGSL, and round-trip ASCII `.usda` import/export.

```sh
cargo test --locked -p ferrix_bmesh -p ferrix_plugin -p ferrix_cli
cargo test --locked -p ferrix_plugin --features runtime
cargo run --locked -p ferrix_cli --bin ferrix -- plugin search shader
```

