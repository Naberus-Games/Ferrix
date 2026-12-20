# Ferrix

Ferrix is a Rust game engine with a headless runtime, a native wgpu demo and an
opt-in GPUI editor.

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

- [Architecture and design specification](docs/architecture.pdf)
- [Engine and editor implementation plan](docs/implementation-plan.pdf)
