# Ferrix

Ferrix is a Rust game engine with a headless runtime, a native wgpu demo and an
opt-in GPUI editor.

Linux workspace and Play Mode builds require ALSA development headers and
`pkg-config` for CPAL. On Ubuntu install `libasound2-dev pkg-config`.

## Build and edit without opening the editor

From a source checkout, build the CLI once. The following shell example
uses a fresh project directory and a new output directory.

```sh
cargo build --locked -p ferrix_hub --bin ferrix
fx=target/debug/ferrix
"$fx" install --dir ~/.local/bin                   # optional: standalone fast CLI
"$fx" doctor                                       # check standalone vs cargo fallback
"$fx" new MyGame --template starter
"$fx" scene query --project MyGame
"$fx" scene move 2 1 2 0 --project MyGame          # dry run
"$fx" scene move 2 1 2 0 --project MyGame --save
"$fx" check --project MyGame
"$fx" preset save --project MyGame --name mac-release --app-name MyGame --out MyBuild
"$fx" build --project MyGame --preset mac-release
```

When companion binaries (`ferrix_mcp`, `horror_kit`, `ferrix_editor`) are
installed beside `ferrix` (via `ferrix install` or `FERRIX_BIN_DIR` / `PATH`),
`ferrix` runs them directly with zero Cargo overhead; otherwise it falls back to
Cargo in the source checkout. Check validates
the saved scene and hierarchy, HUD RON and any JSON mirror, and syntax of
`.fx` files under `scripts/`. Asset verification and gameplay testing are
separate. Build checks the project and packages the host desktop runtime
with game data. Use `--debug` for faster iteration. The runtime finds bundled
data beside the executable or under macOS Resources. An explicit `--scene`
takes precedence. Use `export` for other package layouts.

Use `ferrix hud query --project DIR` to print the saved runtime HUD as JSON,
`ferrix hud edit --project DIR [--save]` to apply individual widget `add`/`update`/`remove`
operations over stdin, or `ferrix hud apply --project DIR [--save]` to replace the
whole tree. Use `ferrix mesh create` to generate procedural `.glb` meshes under `assets/`
(visible directly in the editor and Play Mode), `ferrix prefab save|spawn|list` for
reusable prefabs, `ferrix scene render --project DIR --out scene.png` for full PBR + HUD
offscreen capture, and `ferrix play-test --project DIR --script play.json --pov pov.png`
to run headless 120 Hz gameplay assertions with first-person POV capture. Pass `--scene PATH`
to target any scene file beyond `.ferrix/sandbox.ron`.

For visual review, run one command in a separate terminal. Each stays open
until its window closes. The focused views reuse the GPUI editor binary.
The scene view starts without the activity rail, main toolbar or side panels.
It tracks saved changes and uses the project's autosave setting for gizmo edits.

```sh
target/debug/ferrix open scene --project MyGame --select 2
target/debug/ferrix open ui --project MyGame
target/debug/ferrix open code --project MyGame
target/debug/ferrix open assets --project MyGame
target/debug/ferrix open timeline --project MyGame
target/debug/ferrix play --project MyGame --mute
```

Use `ferrix tools` for JSON schemas or `ferrix mcp --project MyGame` for stdio.
The same eighteen tools (including `viewport_inspect`, `hud_apply_tx`, `prefab_tool`,
`mesh_create`, `game_play`, `anim_edit`, `material_create`, `plugin_run`,
`terrain_create`, `sculpt_mesh`, `rig_mesh`, and `ik_animate`) accept a JSON array
over stdin in one batch. Results
follow request order. Errors exit nonzero. A save must be last. Omit it to
discard the session. This example previews a rename and a local move.

```sh
target/debug/ferrix scene batch --project MyGame <<'JSON'
[
  {"name":"ecs_query","arguments":{"id":2}},
  {"name":"ecs_apply_tx","arguments":{"revision":0,"operations":[
    {"op":"rename","id":2,"name":"Crate"},
    {"op":"move","id":2,"translation":[2,1,0]}
  ]}},
  {"name":"scene_diff_sync","arguments":{"action":"diff"}}
]
JSON
```

## Open the editor

```sh
cargo run --release --locked -p ferrix_editor --features editor
```

![Ferrix editor showing the sandbox, prefab and transform inspector](docs/editor.png)

Use the workspace stable toolchain for GPUI 0.3. The default runtime and
standalone demo still support Rust 1.87. The editor's optional dependencies
require newer Rust. The editor has been exercised on macOS with Metal.

- Middle-click and drag in the viewport to orbit, **Shift+Middle-drag** to pan,
  scroll to zoom and press **F** to reframe on the selected entity. Left-click
  the cube or anchor marker in the viewport to select it.
- Press **W** (Move), **E** (Rotate), or **R** (Scale) — or use the viewport
  toolbar — to switch Unreal-style 3D gizmos. Hover any axis cone, plane square,
  rotation quarter-arc, outer trackball ring, scale band, or center handle to
  highlight it, then drag directly to transform. Toggle **World / Local** space
  (`Ctrl/Cmd+~` or toolbar) and **Snap** (toolbar, or hold `Ctrl/Cmd` while
  dragging for 0.25 unit / 15° / 0.25× increments). Release to apply; **Escape**
  or right click cancels and restores the original transform.
- Click any Position, Rotation (deg), or Scale field in the inspector to type a
  value directly. Press **Ctrl/Cmd+Z** to undo, **Ctrl/Cmd+Shift+Z** (or
  **Ctrl/Cmd+Y**) to redo, and **Ctrl/Cmd+S** (or **Save**) to write edits to
  `.ferrix/sandbox.ron` without modifying the bundled sandbox assets.
- **Space** plays or pauses the cube preview. **Escape** (outside an active
  edit) resets the preview and camera while leaving authored transforms intact.
- Drag either vertical divider to resize the side panels. **Tab** hides or
  restores them. Expand Sandbox and select an entity to inspect or edit its
  transform. Select an embedded asset to read its RON source.

The [editor](crates/ferrix_editor/src/main.rs) loads `.ferrix/sandbox.ron` when
present, or starts from the bundled sandbox scene and instantiates its cube
prefab. This viewport draws the cube, ground grid, anchor marker and projected
transform gizmos. The [surface bridge](crates/ferrix_editor/src/surface.rs) and
[viewport worker](crates/ferrix_editor/src/viewport.rs) reuse GPU targets,
limit work to one outstanding frame and skip unchanged views. On macOS Metal,
the worker renders into a triple-buffered `IOSurface`-backed `CVPixelBuffer`
using a single-pass NV12 compute dispatch and presents it directly via GPUI's
`surface()` element with zero CPU pixel copies (<0.2 ms exchange target;
measured 0.0004 ms avg / 0.0011 ms p99 on Apple M5 Pro Metal). Pass `--portable` (or set `FERRIX_VIEWPORT_PORTABLE=1`) to
exercise the portable CPU transfer fallback used on non-Metal adapters. Native
zero-copy bridges for Windows (`ID3D12Resource`) and Linux (`VkImage`/DMA-BUF)
remain untested and pending GPUI cross-platform external surface support.

```sh
cargo test --workspace --locked --features editor
cargo clippy --workspace --all-targets --locked --features editor -- -D warnings
cargo run --release --locked -p ferrix_editor --features editor -- --smoke-test
cargo run --release --locked -p ferrix_editor --features editor -- --bench-viewport
```

The smoke test verifies rendered cube pixels, changes camera and panel
dimensions, toggles panels via Tab, exercises W/E/R and G/R/S editing with
cancel and undo/redo, enforces the `< 0.2 ms` zero-copy exchange target on
macOS Metal, waits for the settled viewport frame and exits cleanly. On macOS
use the `capture` feature in place of `editor` to also write a GPUI capture to
`target/editor.png`. The `--bench-viewport` flag runs 60 warm-up frames and 300
measured frames reporting average FPS, 1% lows, p99 frame time and surface
exchange latency (add `--portable` to compare against CPU readback).

## Standalone renderer

![Ferrix cube rendered offscreen on Metal](docs/cube.png)

## Render the cube

```sh
cargo run --release --locked -p cube
```

Resize the window to change the aspect ratio. Press Escape to exit.
The demo uses VSync by default. Append `-- --uncapped` to request a faster
presentation mode where supported. Rotation follows elapsed time independently
of the simulation tick rate.

The [native example](examples/cube/src/main.rs) owns the window and loads the
sandbox cube prefab. It rotates the prefab in place without applying its linear
velocity. The [renderer](crates/ferrix_render/src/lib.rs) draws a procedural
cube and grid into a supplied texture using perspective projection, depth
testing and 4× MSAA. It currently requires an sRGB target and four-sample
color and depth support.

On a machine with a GPU, run the optional pixel test and window resize check.

```sh
cargo test --release --locked -p cube --test gpu -- --ignored
cargo run --release --locked -p cube -- --smoke-test
cargo run --release --locked -p cube -- --visibility --smoke-test
cargo run --release --locked -p cube -- --gi --smoke-test
cargo run --release --locked -p cube -- --gi --upscale --smoke-test
cargo run --release --locked -p cube -- --upscale-linear --smoke-test
cargo run --release --locked -p cube -- --temporal --gi --smoke-test
```

The pixel test compares two rotations offscreen. On storage-capable devices it
also checks visibility IDs, the background clear and resolved color against
the MSAA reference. The window check requests
a portrait resize after 30 frames and exits after 120 presented frames.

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

## Headless simulation and workspace checks

Install Rust through rustup. The default workspace selects stable and supports Rust 1.87 or later.

```sh
cargo run -p sandbox
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo bench --bench lifecycle
```

The benchmark times spawning 100,000 entities, updating their positions, and
despawning them. The second pass reuses slots and storage. These single-pass
wall-clock timings are a smoke test and can vary between runs.

## Runtime

[The ECS](crates/ferrix_core/src/lib.rs) stores each distinct component set
in an archetype with one dense vector per component type. Each entity uses a
32-bit slot index and a 32-bit generation. Handles belong to the world that
issued them. Never persist them or pass them between worlds.

```rust
use ferrix_core::World;

struct Health(u32);
struct Selected;

let mut world = World::new();
let player = world.spawn((Health(100),));
world.insert(player, Selected);
for (_, health) in world.query_mut::<Health>() {
    health.0 = health.0.saturating_sub(5);
}
assert_eq!(world.get::<Health>(player).unwrap().0, 95);
assert!(world.despawn(player));
```

Spawn accepts tuples of up to eight distinct component types. Add more with
`insert`. Queries support a shared or mutable component, or one shared and one
mutable component together. Structural changes can reorder rows. End the query
borrow before making structural changes. See the [sandbox](examples/sandbox/src/main.rs).

## Simulation and frame memory

- [Transform](crates/ferrix_core/src/math.rs) uses right-handed coordinates,
  +Y up and -Z forward. Local points are scaled, rotated by a unit quaternion,
  then translated. Vectors omit translation. Use `matrix()` for a model matrix
  or `transform_points4` for four points sharing one transform.
- [FixedClock](crates/ferrix_core/src/time.rs) accepts elapsed time as a
  `Duration`. Feed it a measured delta once per frame. Run `steps` updates
  using `step_seconds` each, then interpolate between the previous and current
  simulation states using `alpha`. The default is 60 Hz with at most eight
  updates per frame. Excess whole ticks are reported as `dropped_steps`.
  Use `FixedClock::new(hz, max_steps)` to change either setting.
- [with_frame](crates/ferrix_core/src/frame.rs) lazily reserves two alternating
  scratch buffers per participating thread, each with at least 1 MiB capacity.
  Warm each worker before timing. Call once per worker per frame. Pass the
  arena to systems inside the closure. Scratch slices hold Copy values and
  cannot escape the closure. Requests that cannot fit with alignment padding
  return `None`. Persistent state belongs in the world.

## Scenes and prefabs

The sandbox loads [start.ron](examples/sandbox/assets/start.ron), instantiates
[cube.prefab.ron](examples/sandbox/assets/cube.prefab.ron), and checks that a
scene round trip reproduces identical bytes before ticking the simulation.

```rust
use ferrix_core::prelude::*;

fn save_and_reload() -> Result<World, SceneError> {
    let registry = SceneRegistry::default();
    let mut world = World::new();
    world.spawn((SceneId(1), Name("Cube".into()), Transform::IDENTITY));
    registry.save(&world, DocumentKind::Scene, "sandbox.ron")?;
    registry.load("sandbox.ron")
}
```

- Give each persistent entity a unique numeric `SceneId`. Entities without one
  are skipped. Loading creates a fresh world. Resolve new handles by querying
  `SceneId` instead of carrying handles across worlds.
- `Name` and `Transform` are built in. Register additional Serde components on
  both ends with the same key, e.g. `registry.register::<Velocity>("sandbox.velocity")?`.
  Unregistered runtime components are omitted on save. Unknown keys in a file
  fail loading. Use ordered maps and sets in custom serializers.
- Version 1 writes ascending IDs and component keys, fixed field order and LF
  line endings. Saves replace the destination after writing a sibling temporary file.
- To author a prefab, put its entities in a template world and save it with
  `DocumentKind::Prefab`. Pass the RON text to `registry.instantiate(&mut world, text)`.
  It validates the entire template, assigns IDs above the world's current maximum
  and returns a map from template IDs to new handles. Instances are independent
  copies. References inside custom components are not automatically remapped.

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

The [visibility renderer](crates/ferrix_render/src/visibility.rs) cooks the
cube and ground once, selects full detail on the CPU and uploads a single
batch. Hardware rasterization writes depth-tested IDs into a single-sample
`Rg32Uint` texture. From low to high bits, each texel holds instance (24),
meshlet slot (24), local triangle (8) and material (8). Triangle 255 marks
background. These IDs are local to the batch and unrelated to scene IDs.

A [full-screen pass](crates/ferrix_render/src/visibility.wgsl) reconstructs
perspective-correct positions from the visible triangle and applies the
shared cube and grid materials. Only the GPU test reads back pixels.
This preview requires three storage buffers per shader stage. Use the default
4× MSAA path on downlevel OpenGL. The editor also retains that path.
GPU LOD selection, culling and general scene submission remain future work.

## Ground lighting preview (M2.3)

```sh
cargo run --release --locked -p cube -- --gi
```

This enables the visibility path and [one-bounce lighting](crates/ferrix_render/src/gi.wgsl)
on the nearby ground. The rotating cube is the only occluder. Each receiver
evaluates soft direct shadow visibility with four stratified rotated-disk rays
(using interleaved gradient noise and golden-ratio temporal phase) separately
from a cosine-weighted hemisphere diffuse-bounce ReSTIR reservoir that merges
temporal and nearby spatial history with clamped correction weights. The shader
checks ground position and re-evaluates bounce rays against the current
transform, using the unjittered camera for reprojection. Resizing resets both
full-resolution RGBA32Uint history textures (32 bytes per pixel combined).

The demo uses [analytic GPU intersections](crates/ferrix_render/src/analytic.wgsl).
wgpu 31 requires an unsafe opt-in to enable experimental ray queries, so
Ferrix leaves device creation unchanged. An external host can pass a device
already configured with `EXPERIMENTAL_RAY_QUERY` and acceleration structure
limits (`using_minimum_supported_acceleration_structure_values`) and its queue
to `VisibilityRenderer::new_gi`. Check `uses_ray_queries()` for the selected
path. The [hardware path](crates/ferrix_render/src/gi.rs) builds a static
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
after reconstruction at display resolution. The editor remains native.

The [backend interface](crates/ferrix_render/src/upscale.rs) accepts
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
render pixels. The [temporal shader](crates/ferrix_render/src/upscale/temporal.wgsl)
precomputes variance-clipped 3×3 render-pixel color bounds (mean ± 1.25σ
intersected with min/max) in an 8×8 shared-memory compute pass packed into a
render-resolution `Rgba32Uint` texture before the display-resolution pass
reprojects history, rejects inconsistent depth and attenuates history reuse on
lighting changes. Two RGBA16Float history textures use 16 bytes
per display pixel combined, and the motion plus packed bounds attachments use
another 24 bytes per render pixel. Per-frame uniform buffers rotate across
three slots to avoid write-after-read stalls between frames in flight. The
editor and other preview modes skip these targets.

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

The [profiler](examples/cube/src/profile.rs) times surface acquisition,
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

The [showcase demo](examples/showcase/src/main.rs) exercises all implemented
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

![Courier rendered by the Metal GPU test](docs/courier.png)

**Space** pauses playback. **W** blends between walking and idle over a third
of a second. **S** toggles the smile. **Left/Right** select a morph and
**Up/Down** change its weight in quarter steps. The terminal shows the name
and manual weight. Automatic blinks and smiles take the maximum of the manual
and animated weights for named `eyeBlinkLeft/Right` and `mouthSmileLeft/Right`
targets. The [Courier generator](examples/cube/assets/rig.py) defines the 52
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

![Iris, the animated material study rendered on Metal](docs/iris.png)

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

The [material shader](crates/ferrix_render/src/character/portrait.wgsl)
approximates refraction across the air, cornea and aqueous humor interfaces
with a recessed procedural iris and wet highlights. Hair uses two shifted
anisotropic lobes along the deformed strand direction. These materials use
custom tags and opaque geometry. Standard glTF PBR textures, transparent hair
cards and physically calibrated eye optics are outside this preview.

The portrait pass resolves linear color and negative skin depth to RGBA16F.
A [12-tap diffusion pass](crates/ferrix_render/src/character/diffuse.wgsl)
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
and runs the bundled [exporter](tools/export_glb.py) in a separate process.
Use trusted assets only. The exporter never saves the source project.

- Use one visible mesh per project. Rigged meshes follow M3.1 limits.
  Rigid meshes receive one temporary bone. Author at the preview scale,
  roughly two units tall with the base at the origin. The exporter skips
  Blender material graphs and exports active vertex colors. Shape keys are
  controlled by the preview. Baked morph animation is disabled.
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
[bundler](tools/bundle_assets.py) includes only matching GLBs, checks headers
and timestamps, and excludes raw projects, backups and orphaned cache files.
Extract the archive and use `--character assets/hero.glb` in the default build.
The default build omits the watcher and Blender launcher.

## M3.5 Blender MCP add-on

Open a trusted project in Blender 5 in Object Mode. In the 3D View, press
**N**, open **Ferrix** and click **Start MCP**. In a T3 Code session with
the Ferrix Blender server enabled, try “List the visible Blender meshes”
or “Create a two-unit crate at (0, 0, 1), bevel it by 0.04 and unwrap it
at 60 degrees.” Review your edits before saving. **Stop MCP** ends access.
Opening another file stops the connection. Only one local Blender session
should listen at a time.

The [stdio server](tools/blender/server.mjs) uses the MCP SDK. The Python
add-on accepts bounded tool requests on a random IPv4 loopback port and
validates a per-session token stored in the user's home directory. Any
process running as that user can potentially read the token. Start only
for trusted clients. There is no arbitrary Python or shell tool. Blender
runs commands on its main thread. Baking and exporting can pause the UI.
A client timeout does not roll back a command. Inspect the scene before retrying.

| Tool suffix after `blender_` | Operation |
|---|---|
| `scene` | Inspect up to 100 visible meshes, modifiers, UVs and shape keys |
| `primitive`, `mesh`, `transform` | Create a cube, sphere, cylinder or indexed mesh and set local transforms |
| `modifier`, `remove_modifier`, `geometry_nodes` | Bevel, solidify, remove Ferrix-prefixed modifiers or add a face extrusion graph |
| `unwrap`, `pack` | Mark angle seams, unwrap a new UV layer and pack active islands |
| `bake` | Bake four-sample Cycles ambient occlusion into a packed 32–1024 px image |
| `weights`, `facs` | Paint a named vertex group and offset its vertices to make a relative facial key, or set an existing key's value |
| `export` | Export a selected mesh and its armature to a unique GLB in `.ferrix_exports` beside the saved project |

The initial facial controls cover 15 named actions and require authored
weights. The [schemas](tools/blender/ferrix_blender/tools.json) list all
arguments. Direct GLB export uses Blender's exporter. For the M3.4 rigid
skin conversion and live reload, save the single-mesh project with the
watcher running. The add-on does not save the project for you.

### Install or rebuild

From the repository root, use Python 3 and Node 22.18+ with npm.

```sh
npm ci --prefix tools/blender --ignore-scripts
python3 -B tools/blender/package.py
node tools/blender/prop.three.ts ring
```

Install `target/ferrix_blender.zip` through Blender Preferences → Add-ons →
Install from Disk and enable **Ferrix MCP**. Configure a project-scoped
stdio MCP server named `ferrix_blender` with the absolute Node executable as
its command and the absolute path to `tools/blender/server.mjs` as its single
argument. Restart the client session to refresh tool discovery if needed.
The [Three.js generator](tools/blender/prop.three.ts) prints `blender_mesh`
arguments for `crate`, `drum`, `ring` or `ball`.

Run `python3 -B tools/blender/smoke.py` with Blender on PATH or
`FERRIX_BLENDER` set to the executable. Add `--window` for the interactive
timer test. Both install the ZIP in a temporary profile, test an invalid
token, exercise all tools through the SDK and check shutdown. Tested with
Blender 5.2.3 and Node 26.13 on macOS.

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
use `ferrix_mcp::Server::open` and `execute` directly. The GPUI editor reads
saved changes on startup. Avoid simultaneous writers. Save checks for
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

## M4.2 Declarative editor UI and live WGSL hot reload

The GPUI editor watches `.ferrix/` on a background thread for declarative
workspace configuration and viewport shader overrides without blocking the
frame loop.

- **Workspace layout, palette and shortcuts**: place either
  `.ferrix/editor.toml` or `.ferrix/editor.ron` (see
  `crates/ferrix_editor/editor.toml` for the default schema). Partial files
  merge over defaults. Invalid dimensions, out-of-range 24-bit RGB colors,
  unknown fields, or invalid/duplicate shortcuts are rejected as a unit while
  preserving the last valid workspace. Deleting the file restores defaults.
- **Live WGSL viewport shader**: place `.ferrix/viewport.wgsl` containing
  `vertex` and `fragment` entry points against the fixed `@group(0) @binding(0)`
  uniform matrix binding. Compilation and wgpu validation run off the UI and
  render threads. Invalid WGSL or incompatible bindings are rejected and keep
  the current pipeline active; deleting `.ferrix/viewport.wgsl` restores the
  built-in shader.

Verify the editor workspace tests and GPU shader replacement/recovery test:

```sh
cargo test --locked -p ferrix_editor --features editor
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

## M4.4 Figma-style visual UI canvas (`ferrix_editor`)

Switch the editor viewport header from **3D** to **UI Canvas** to visually edit
`ferrix_ui::UiTree` layouts on an interactive 640×360 artboard:

- **Direct manipulation & grid snapping**: drag any node body to reposition or
  drag any of the 8 corner/edge handles to resize, snapping to an 8px grid
  (hold Ctrl/Cmd while dragging to invert snapping, right-click or Escape to
  cancel).
- **Margin anchors & constraint-based sizing**: toggle horizontal (`Left`,
  `Right`, `Stretch`) and vertical (`Top`, `Bottom`, `Stretch`) margin anchors
  with live parent-edge guide lines, switch Width/Height between fixed `px` and
  parent `%` constraints without jumping visual bounds, adjust corner radius,
  toggle child clipping, and add/delete panels with full undo/redo.
- **Direct RON / JSON synchronization**: **Sync RON/JSON** (or `Ctrl/Cmd+S` in
  UI Canvas mode) atomically writes `.ferrix/hud.ron` and `.ferrix/hud.json`.
  The background workspace watcher hot-reloads external edits to either file
  without blocking the frame loop, rejecting malformed trees while preserving
  the active canvas.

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

## M5.2 Ferrix Hub launcher & CLI (`ferrix_hub`)

`crates/ferrix_hub` provides both a headless `ferrix` CLI (Rust 1.87+,
`unsafe_code = "forbid"`, zero `gpui` deps) and an opt-in GPUI 0.3.0 desktop
launcher (`--features hub`):

- Project scaffolding (`ferrix new`), local workspace discovery (`ferrix list`),
  and atomic `.ferrix/project.ron` engine version pinning (`ferrix pin`).
- Sparse scene asset pulling and SHA-256 verification backed by `ferrix_storage`
  (`ferrix assets pull --project <dir> --scene <id>`, `ferrix assets verify`,
  `ferrix cache status`).
- Non-secret GitHub CLI (`gh`) auth detection and Blender AI MCP Add-on
  detection/installation.
- Desktop launcher with Projects, Asset Cache, and Toolchains & MCP tabs,
  editor launch, and `--smoke-test`:

```sh
cargo test --locked -p ferrix_hub
cargo run --release --locked -p ferrix_hub --features hub --bin ferrix_hub
```

## M5.3 Horror vertical slice (`horror_kit`)

`crates/horror_kit` is a standalone vertical-slice game crate built strictly on
`ferrix_core`, `ferrix_render`, and `ferrix_ui` with zero `gpui`,
`ferrix_editor`, `ferrix_mcp`, or `ferrix_hub` dependencies:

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

## M6.1 Lit PBR Scene Editor, 1:1 Live Play Mode, `.fx` Scripting & Built-In Code Editor

Ferrix now unifies the editor viewport, playable runtime, UI Canvas, and
Godot-style scripting into a single live authoring workflow:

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
  - Clicking **Play** in **Ferrix Editor** or **Ferrix Hub** launches your
    project's exact `.ferrix/sandbox.ron` scene and `.ferrix/hud.ron` UI Canvas
    using the same `SceneRenderer` and post-upscale `ferrix_ui` compositor.
  - Grounded 120 Hz player controller with gravity, Spacebar jump, sprint
    stamina, walk/sprint head-bob, an upright Rapier capsule, immediate mouse
    look, and `F` focused
    flashlight cone.
  - Live 1-second hot reload for `.ferrix/sandbox.ron`, `.ferrix/hud.ron`, and
    attached `.fx` scripts while Play Mode is running.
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
- **Modern Editor Shell & Built-In VS Code/Godot-Style Code Editor (`crates/ferrix_editor`)**:
  - Top bar organized as **`Scene | UI | Code`** workspace tabs with a
    dedicated **`Play / Stop`** transport button.
  - Collapsible `res://` **Assets** folder tree (`assets/`, `scripts/`,
    `scenes/`) with `+ Dir`, `+ Prefab`, `+ Script`, drag-and-drop placement
    into the 3D viewport, live external refresh, and right-click context menus.
  - Editable **Transform**, **Material** (shape, color swatches, emissive),
    **Point Light** (intensity, range), and **Script** (presets + `.fx` files)
    components in the Inspector, plus `F2` rename, full entity deletion (no
    forced cube), trackpad orbit/pan/zoom, and Fly Camera mode.
  - Multi-tab **Code** editor with inline ghost-text autocomplete +
    cursor-anchored dropdown (`Tab`), per-tab Undo/Redo (`Cmd+Z`/`Cmd+Shift+Z`),
    **Revert**, Find (`Cmd+F`), toggle comment (`Cmd+/`), duplicate/delete/move
    lines, auto-closing brackets, inline error highlighting, clickable `fn`
    outline chips, and an **API Docs** drawer.
- **Modern Ferrix Hub (`crates/ferrix_hub`)**:
  - Distinct templates (**Empty Workspace**, **Starter 3D**, and **Horror
    Vertical Slice** with a 15-entity lit 3D corridor and editable
    `scripts/battery_pickup.fx` + `scripts/beacon_flicker.fx`).
  - Automatic 1-second external filesystem refresh and compact **`Open` + `···`**
    project menus (Play, Rename, Show in Finder/Explorer, Pin Engine Version,
    two-step Delete).

```sh
cargo test --locked -p ferrix_script
cargo run --release --locked -p ferrix_hub --features hub --bin ferrix_hub
```

## M6.2 · GLB scenes, PBR materials and shadows

Put a self-contained `.glb` in your project's `assets/` directory. In **Assets**,
drag it into the 3D viewport or select **Place**. The inspector shows the file
and lets you tint the material. Choosing a built-in shape replaces the mesh.
Duplicate preserves the reference. **Play** reads the same project-relative
component from `.ferrix/sandbox.ron`. For example, an entity can include
`(key: "ferrix.mesh", value: (file: "assets/room.glb"))` in its components.
The optional `ferrix.visual` color and roughness multiply the imported values.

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

The GPU test uses [a textured triangle](examples/cube/assets/pbr_triangle.glb)
and checks occlusion and recovery for each light type after resize.

```sh
cargo test --release --locked -p cube --test gpu scene_glb_and_shadow_receivers -- --ignored
cargo run --release --locked -p ferrix_editor --features editor -- --smoke-test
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

Try the [physics scene](examples/physics/.ferrix/sandbox.ron). The orange
ball uses a downward ray to control its glow and a collision callback to
bounce. The blue plate lights up on trigger entry and dims on exit. A ball
joint suspends the pendulum from its pivot.

```sh
cargo run --release --locked -p horror_kit -- --scene examples/physics/.ferrix/sandbox.ron
cargo run --release --locked -p ferrix_editor --features editor -- --project examples/physics
```

### Authoring

In the entity inspector, click **Physics → Auto** to cycle through Fixed,
Dynamic, Kinematic, Disabled and back to Auto. Pick the collider shape and
switch **Solid** to **Trigger** to detect overlaps without blocking motion.
Scale sets the full dimensions in metres. Boxes follow entity rotation.
Spheres use the smallest dimension. Cylinders and capsules run along local Y.
Planes are 1 cm thick. GLBs use these same primitive proxies.

Give two entities explicit bodies, including at least one dynamic body for
visible motion. **+ Joint** starts a ball joint at their midpoint. Click the
target to cycle through eligible scene IDs and then detach. Click the joint
type to cycle Ball, HingeY and Fixed. Each source has one outgoing joint.
For precise anchors, density, friction, restitution or initial velocity,
edit the entity's RON components. Anchors use local metres, independent of scale.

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

See [bounce.fx](examples/physics/scripts/bounce.fx) and
[plate.fx](examples/physics/scripts/plate.fx). Run the headless checks with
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

Run the [physics and audio demo](examples/physics/.ferrix/sandbox.ron).
Turn toward the pivot on the left to hear its looping hum. The bouncing
ball plays a chime on each landing. Walk toward the ball to enter the
reverb zone. Walking and sprinting have different footstep rhythms.

```sh
cargo run --release --locked -p horror_kit -- --scene examples/physics/.ferrix/sandbox.ron
cargo run --release --locked -p ferrix_editor --features editor -- --project examples/physics
```

In **Assets**, place a WAV, Ogg Vorbis, MP3 or FLAC file in the viewport.
A green marker represents an audio-only entity in the editor. These markers
have no automatic collider and are hidden in Play Mode. To use an existing
entity, expand the audio folder in Assets, select the entity, and click
**Spatial audio → + Clip**. **Next clip** cycles through visible audio files.
Use the inspector to select autoplay or script control, once or loop,
volume in dB and range in metres. Press **Play** to listen.

**+ Reverb zone** uses the entity's position, rotation and full scale as a
box. The strongest overlapping zone controls the listener's wet mix, fading
inside the boundary. For precise values, use these scene components on
the relevant entities.

```ron
(key: "ferrix.audio", value: (file: "assets/strike.wav", volume_db: -8.0,
    range: 35.0, autoplay: false, looping: false)),
(key: "ferrix.reverb", value: (mix: 0.42, fade: 0.75)),
```

Use `node.play_audio()` to start or restart the attached clip and
`node.stop_audio()` to fade it out. Return `node` from the callback.
See [bounce.fx](examples/physics/scripts/bounce.fx) for a collision example.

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

In the editor's **UI** tab, add a label, button, slider or menu from the
inspector. Click a field to edit it. Cmd/Ctrl+A clears the draft, Enter applies
it and Escape cancels. Separate menu choices with `|`. Changes support undo,
redo and project-local RON/JSON sync. The Canvas previews using GPUI text.
Play Mode uses the baked Inter atlas, so glyph metrics may differ slightly.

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

M6.6 completes the desktop/mobile gameplay authoring loop across core, runtime, CLI and editor:

- **Scene Hierarchy (`ferrix_core::hierarchy`)**: persistent `Parent(SceneId)` (`"ferrix.parent"`) links with cycle prevention, world-preserving reparenting, depth-indented editor hierarchy trees and propagated world transforms in both the 3D viewport and Play Mode.
- **Animation Timeline (`crates/ferrix_anim`)**: RON-serialized `AnimationPlayer` (`"ferrix.anim"`) with multi-track `Step`, `Linear` and `EaseInOut` keyframes for translation, Euler rotation, scale, emissive and light intensity. Toggle **Timeline** in the editor toolbar to scrub, loop, preview and capture keyframes (`+ Key`), or drive playback on the 120 Hz clock and from `.fx` scripts (`node.play_anim()`, `node.stop_anim()`).
- **Gamepads (`crates/ferrix_input`)**: `gilrs`-backed controller polling (gated behind the `gamepad` feature) with smooth radial deadzones, customizable button mappings and Play Mode integration (left stick move, right stick look with HUD sensitivity/invert-Y, South jump, Left Thumb/Trigger sprint, North/Right Bumper flashlight, West interact, Start pause).
- **NavMesh AI (`crates/ferrix_nav`)**: headless 2.5D navigation grid baking from scene floors and obstacles, deterministic A* pathfinding with diagonal corner-cut prevention and line-of-sight string-pulling, `NavAgent` (`"ferrix.nav_agent"`) steering on the 120 Hz clock, editor inspector controls and `.fx` script hooks (`node.nav_set_target(x, y, z)`, `node.nav_stop()`).
- **Desktop & Mobile Export Packaging (`ferrix_hub::export`)**: one-click **Export** button + target selector in the editor toolbar and `ferrix export` CLI subcommand producing deterministic `macos-app`, `linux-bundle`, `windows-bundle`, `ios-bundle` and `android-bundle` packages with sorted SHA-256 `export_manifest.ron` files while strictly excluding raw `.blend` and editor/MCP files.

```sh
cargo test --locked -p ferrix_core -p ferrix_anim -p ferrix_input -p ferrix_nav -p ferrix_hub -p horror_kit
cargo test --locked -p ferrix_input --features gamepad
cargo run --locked -p ferrix_hub --bin ferrix -- export --project examples/physics --target macos-app --out /tmp/ferrix-export
```

## M7 · `wasmtime` plugins, Hub updater, UI Canvas variants & `ferrix_bmesh` modeling

M7 expands Ferrix into a studio-grade authoring platform:

- **Sandboxed WebAssembly Plugins (`crates/ferrix_plugin`)**: zero-trust `wasmtime` runtime (behind the `runtime` feature) with strict fuel metering, memory caps (`StoreLimits`), SHA-256 `plugin.ron` verification, and explicit permission-checked host bindings (`emit_field`, `emit_gizmo_line`, `log_code`).
- **Hub Package Manager & Multi-Channel Updater (`ferrix_hub`)**: search/install/list/remove verified WASM plugins (`ferrix plugin search|list|install|remove`) and switch between `stable`, `beta`, and `nightly` toolchains with atomic rollback (`ferrix update status|switch|rollback`).
- **In-Engine B-Rep Modeling & `.usda` Interchange (`crates/ferrix_bmesh`)**: headless half-edge `BMesh` topology, non-destructive modifiers (`Mirror`, `LinearArray`, `RadialArray`, Catmull-Clark `Subdivide`, `CsgBox`), automatic dihedral seam detection & conformal UV unwrapping, node-based PBR `MaterialGraph` compiling to native WGSL, and round-trip ASCII `.usda` import/export.
- **UI Canvas Variants & Transitions (`ferrix_editor`)**: `Default | Hover | Active | Disabled` component variant pills with per-variant overrides and `Linear | EaseOut | Spring` transition curves, alongside B-Rep modeling and `.usda` export actions in the Entity Inspector.

```sh
cargo test --locked -p ferrix_bmesh -p ferrix_plugin -p ferrix_hub
cargo test --locked -p ferrix_plugin --features runtime
cargo run --locked -p ferrix_hub --bin ferrix -- plugin search shader
```

## Roadmap

M0.1 covers workspace tooling and CI. M0.2 covers the initial ECS. M0.3 adds
transforms, fixed timing and frame memory. M0.4 adds deterministic scene
and prefab serialization. M1.1 adds the standalone cube renderer. M1.2 adds the
GPUI shell and interactive viewport. M1.3 adds object selection, editable
transforms, gizmos, undo/redo and scene saving. M1.4 adds macOS Metal
`IOSurface` zero-copy viewport sharing (<0.2 ms exchange), viewport frame
pacing benchmarks and runtime binary isolation checks. M2.1 adds CPU meshlet cooking
and the LOD DAG. M2.2 adds the opt-in visibility buffer preview. M2.3 adds the
ground lighting preview. M2.4 adds backend selection and portable spatial
and temporal upscaling. Vendor SDK integration and hardware ray validation remain pending.
M3.1 adds compute skinning, clip blending and facial morphs in the character preview.
M3.2 adds an opt-in portable compute refit for skinned triangles.
M3.3 adds screen-space skin diffusion, refractive eyes and anisotropic hair
in the portrait preview.
M3.4 adds opt-in headless Blender cooking, live preview reload and GLB-only bundling.
M3.5 adds the Blender MCP authoring tools and Three.js blockout generator.
M4.1 adds native MCP sandbox transactions, inspection and fixed-step playtests.
M4.2 adds declarative TOML/RON editor workspaces and live WGSL viewport shader hot reload.
M4.3 adds the `ferrix_ui` flexbox layout engine and post-upscale instanced SDF HUD renderer.
M4.4 adds the Figma-style visual UI canvas in `ferrix_editor` with grid snapping, margin anchors, `%`/`px` constraints and live RON/JSON sync.
M5.1 adds `ferrix_storage` with deterministic `assets.lock`, SHA-256 hardlink deduplication, sparse scene pulling, and quantized geometry/animation Zstd codecs.
M5.2 adds `ferrix_hub` with the headless `ferrix` CLI and opt-in GPUI desktop launcher for project scaffolding, engine version pinning, sparse asset sync, and Blender MCP setup.
M5.3 adds the standalone `horror_kit` vertical slice (120 Hz ECS simulation, atmospheric fog, dynamic flashlight frustum, and post-upscale `ferrix_ui` HUD with zero editor/MCP symbols).
M6.1 adds the lit GGX PBR `SceneRenderer` with spotlights and wet-concrete procedural detail, 1:1 live `--scene` + `.ferrix/hud.ron` Play Mode with grounded AABB FPS collision, `ferrix_script` Godot-style `.fx` scripting + LSP, collapsible `res://` asset tree, and the built-in multi-tab VS Code/Godot-style Code Editor with inline autocomplete.

M6.2 adds static GLB meshes, embedded PBR textures and cached directional, spot and point shadows to the editor and Play Mode.

M6.3 adds Rapier 3D bodies, an upright player capsule, raycasts, sensor volumes, joints, editor controls and fixed-step script callbacks.

M6.4 adds Kira spatial emitters, listener reverb zones, movement-driven footsteps and script playback controls.

M6.5 adds baked TrueType MSDF text, buttons, sliders and dropdown menus to the UI Canvas and Play Mode.

M6.6 adds parent-child scene hierarchy propagation, the keyframe Animation Timeline, `gilrs` gamepad mapping, headless NavMesh AI pathfinding and one-click desktop/mobile export packaging.

M7 adds the sandboxed `wasmtime` plugin runtime, Hub plugin manager & multi-channel updater with rollback, `ferrix_bmesh` half-edge modeling / PBR material graph WGSL compiler / `.usda` interchange, and UI Canvas component variants & transitions.

### Next Planned Milestones (Godot / Unreal / Unity Feature Parity)
- **M8 — Full DCC Parity over MCP**: GPU compute digital sculpting & voxel remeshing, skeletal rigging with heat-diffusion weight skinning, dope sheet / Bézier animation graph + FABRIK/Two-Bone IK, all exposed over `ferrix_mcp` endpoints.

- [Architecture and design specification](docs/architecture.pdf)
- [Engine and editor implementation plan](docs/implementation-plan.pdf)

## License

Ferrix is dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in Ferrix by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
