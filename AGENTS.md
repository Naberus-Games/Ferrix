# Working on Ferrix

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
  Keep winit and surface presentation in `examples/cube`. Run the GPU and window checks in README.md on supported
  hardware when changing rendering. Prefer hardware adapters over software.
  Windows uses WGL by default for OpenGL. Test the separate ANGLE/D3D11
  variant when changing fallback selection or MSAA resolves (see README.md).

- M1.2 adds the opt-in `ferrix_editor` GPUI shell. Keep its UI and viewport
  worker out of runtime builds. Use current stable for the editor and run
  the editor-feature tests, Clippy and smoke check from README.md.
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

Keep `ferrix_core` genre-independent and usable headlessly. Keep rendering,
editor dependencies, platform UI and game logic outside the core. The PDFs in
`docs/` describe the target architecture. Keep this guide and `README.md`
aligned with the implemented subset as milestones land.

## Verification

Run these checks before handoff.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Run `cargo run -p sandbox` for simulation or scene changes. Run
`cargo bench --bench lifecycle` when changing storage or iteration. It measures
spawn, update and despawn times for 100,000 entities.
