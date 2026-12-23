# Ferrix Upscaler Adapter & Release Benchmark Evidence

This document records the cross-platform upscaler capability matrix in `ferrix_render::upscale::backends` and real, measured release GPU benchmark results collected on macOS Apple Silicon using `tools/bench_evidence.py` and `examples/cube`.

> **Disclosure on untested targets:** All measured rendering timings in this report were captured in release builds on a single macOS Apple Silicon host (`Apple M5 Pro`, Metal backend). Windows and Linux native vendor upscalers — NVIDIA DLSS (Streamline / NGX), AMD FidelityFX FSR Redstone, and AMD FidelityFX FSR 3.1.6 — are **runtime-probed and deterministic-fallback tested in unit tests only**; their native SDK execution paths remain **untested on Windows/Linux GPUs** until validated on target hardware.

---

## 1. Cross-Platform Upscaler Architecture (`ferrix_render::upscale::backends`)

`ferrix_render` enforces `#![forbid(unsafe_code)]`. All vendor capability detection, deterministic fallback resolution, quality-preset render scaling, and Halton(2, 3) subpixel jitter generation live in safe Rust (`crates/ferrix_render/src/upscale/backends.rs`), while opt-in native FFI bindings (such as macOS `MetalFX` in `examples/cube/src/metalfx.rs` behind `--features metalfx`) remain isolated to host binaries.

### Backend Matrix & Deterministic Fallback Chains

| `UpscalerKind` | SDK / Implementation | Target Platform / API | Temporal | Fallback Chain | Verification Status |
| --- | --- | --- | :---: | --- | --- |
| `MetalFxTemporal` | Apple `MTLFXTemporalScaler` | macOS `Metal` (Apple Silicon, `--features metalfx`) | Yes | `MetalFxTemporal -> PortableCubic` | **Tested** on macOS Apple M5 Pro |
| `MetalFxSpatial` | Apple `MTLFXSpatialScaler` | macOS `Metal` (Apple Silicon / AMD, `--features metalfx`) | No | `MetalFxSpatial -> PortableCubic` | **Tested** on macOS Apple M5 Pro |
| `Dlss` | NVIDIA DLSS (Streamline / NGX) | Windows / Linux `x86_64` (`DX12` / `Vulkan`, NVIDIA) | Yes | `Dlss -> Fsr31 -> PortableCubic` | Runtime-probed only (**untested on macOS host**) |
| `FsrRedstone` | AMD FidelityFX FSR Redstone | Windows / Linux `x86_64` (`DX12` / `Vulkan`, AMD) | Yes | `FsrRedstone -> Fsr31 -> PortableCubic` | Runtime-probed only (**untested on macOS host**) |
| `Fsr31` | AMD FidelityFX FSR 3.1.6 | Windows / Linux (`DX12` / `Vulkan`, AMD/NVIDIA/Intel) | Yes | `Fsr31 -> PortableCubic` | Runtime-probed only (**untested on macOS host**) |
| `PortableCubic` | Ferrix WGSL Bicubic (Catmull-Rom) | All `wgpu` platforms/APIs | No | `PortableCubic` | **Tested** on macOS Apple M5 Pro |
| `PortableLinear` | Ferrix WGSL Bilinear | All `wgpu` platforms/APIs | No | `PortableLinear` | **Tested** on macOS Apple M5 Pro |

### Quality Presets & Halton(2, 3) Jitter Phase Scaling

| `QualityPreset` | Upscale Ratio | Linear Scale Factor | Example Render Size (`1920x1280` Display) | Halton Jitter Phases (`8 * ratio^2`, clamped `[8, 64]`) |
| --- | ---: | ---: | --- | ---: |
| `Performance` | `2.0x` | `0.5000` | `960x640` | `32` |
| `Balanced` | `1.7x` | `0.5882` | `1130x753` | `23` |
| `Quality` (default) | `1.5x` | `0.6667` | `1280x854` | `18` |
| `UltraQuality` | `1.3x` | `0.7692` | `1477x985` | `14` |
| `NativeAA` | `1.0x` | `1.0000` | `1920x1280` | `8` |

---

## 2. Measured Hardware & Test Environment

All timings below were recorded with release builds (`cargo build --release --locked -p cube` and `cargo build --release --locked -p cube --features metalfx`) via:

```bash
python3 -B tools/bench_evidence.py --include-vsync --include-presets --repeats 1
```

| Field | Measured Value |
| --- | --- |
| Machine | MacBook Pro (`Mac17,13`) |
| SoC / CPU | Apple M5 Pro — 18 CPU cores (6 Super, 12 Performance) |
| GPU | Apple M5 Pro — 20 GPU cores, Apple vendor (`0x106b`) |
| Unified Memory | 48 GB |
| OS | macOS 27.4 (`Build 26D5036l`, `arm64`) |
| Graphics Backend | `wgpu` Metal (`Metal 4` support) |
| Display | Built-in PROLED XDR Display (`3024 x 1986 Retina`, 120 Hz ProMotion) |
| Window Size | `960x640` logical (`1920x1280` physical pixels at 2x Retina scale) |
| Present Modes Reported | `[Fifo, Immediate]` |
| Rust Toolchain | `rustc 1.100.1 (20ddd0171 2026-11-25)` (release builds); Rust `1.87.0` MSRV verified for unit tests |
| Measurement Protocol | `120` warm-up frames followed by `600` measured frames per run (`--bench-frames --json`) |

### Live Capability Probe Output (`cube --probe-upscalers --json`)

- **Portable release build** (`metalfx_feature_compiled: false`):
  - `adapter`: `"Apple M5 Pro"`, `vendor`: `"apple"`, `graphics_api`: `"Metal"`, `os`: `"macos"`, `arch`: `"aarch64"`
  - `preferred_spatial`: `"portable-cubic"`, `preferred_temporal`: `"portable-cubic"`
  - `metalfx-spatial` / `metalfx-temporal`: `supported_on_hardware: true`, `runtime_available: false` (`MetalFX.framework detected; rebuild host with --features metalfx`)
  - `dlss` / `fsr-redstone` / `fsr-3.1`: `supported_on_hardware: false`, `runtime_available: false`, `verified_on_this_host: false`
- **MetalFX release build** (`--features metalfx`, `metalfx_feature_compiled: true`):
  - `preferred_spatial`: `"metalfx-spatial"`, `preferred_temporal`: `"metalfx-temporal"`
  - `metalfx-spatial` / `metalfx-temporal`: `supported_on_hardware: true`, `runtime_available: true`, `verified_on_this_host: true`
  - `dlss` / `fsr-redstone` / `fsr-3.1`: `supported_on_hardware: false`, `runtime_available: false`, `verified_on_this_host: false`

---

## 3. Release Benchmark Results (Measured on Apple M5 Pro, Metal)

### 3.1 Uncapped Sweep (`--uncapped`, `AutoNoVsync`, `Quality` Preset, `1920x1280` Display)

| Mode | Active Upscaler | Render Size | Display Size | Present Mode | Avg FPS | 1% Low FPS | Avg (ms) | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Native (Forward MSAA) | `native` | `1920x1280` | `1920x1280` | `AutoNoVsync` | 120.0 | 94.3 | 8.334 | 8.333 | 8.475 | 8.560 |
| Portable Cubic (`--upscale`) | `portable-cubic` | `1280x854` | `1920x1280` | `AutoNoVsync` | 120.0 | 116.1 | 8.333 | 8.332 | 8.457 | 8.516 |
| Portable Linear (`--upscale-linear`) | `portable-linear` | `1280x854` | `1920x1280` | `AutoNoVsync` | 121.2 | 97.8 | 8.250 | 8.330 | 8.449 | 8.550 |
| Portable Temporal (`--temporal`) | `portable-temporal` | `1280x854` | `1920x1280` | `AutoNoVsync` | 121.4 | 94.0 | 8.236 | 8.337 | 8.836 | 9.504 |
| MetalFX Spatial (`--metalfx`) | `metalfx-spatial` | `1280x854` | `1920x1280` | `AutoNoVsync` | 120.0 | 115.1 | 8.332 | 8.335 | 8.468 | 8.572 |
| MetalFX Temporal (`--temporal --metalfx`) | `metalfx-temporal` | `1280x854` | `1920x1280` | `AutoNoVsync` | 120.0 | 107.7 | 8.333 | 8.333 | 8.543 | 8.764 |

### 3.2 VSync Sweep (`AutoVsync`, `Quality` Preset, `1920x1280` Display)

| Mode | Active Upscaler | Render Size | Display Size | Present Mode | Avg FPS | 1% Low FPS | Avg (ms) | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Native (Forward MSAA) | `native` | `1920x1280` | `1920x1280` | `AutoVsync` | 120.0 | 104.4 | 8.334 | 8.341 | 8.718 | 9.431 |
| Portable Cubic (`--upscale`) | `portable-cubic` | `1280x854` | `1920x1280` | `AutoVsync` | 120.0 | 100.3 | 8.333 | 8.335 | 9.429 | 9.743 |
| Portable Linear (`--upscale-linear`) | `portable-linear` | `1280x854` | `1920x1280` | `AutoVsync` | 120.0 | 100.2 | 8.334 | 8.355 | 9.298 | 9.831 |
| Portable Temporal (`--temporal`) | `portable-temporal` | `1280x854` | `1920x1280` | `AutoVsync` | 120.0 | 100.9 | 8.334 | 8.343 | 9.217 | 9.759 |
| MetalFX Spatial (`--metalfx`) | `metalfx-spatial` | `1280x854` | `1920x1280` | `AutoVsync` | 120.0 | 111.9 | 8.333 | 8.330 | 8.484 | 8.703 |
| MetalFX Temporal (`--temporal --metalfx`) | `metalfx-temporal` | `1280x854` | `1920x1280` | `AutoVsync` | 120.0 | 110.8 | 8.333 | 8.334 | 8.485 | 8.684 |

### 3.3 Quality Preset Sweep (`MetalFX Spatial`, `AutoNoVsync`, `1920x1280` Display)

| Preset | Active Upscaler | Render Size | Display Size | Avg FPS | 1% Low FPS | Avg (ms) | p50 (ms) | p99 (ms) |
| --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| `performance` | `metalfx-spatial` | `960x640` | `1920x1280` | 119.1 | 56.0 | 8.396 | 8.332 | 12.579 |
| `balanced` | `metalfx-spatial` | `1130x753` | `1920x1280` | 120.0 | 107.9 | 8.333 | 8.335 | 8.857 |
| `quality` | `metalfx-spatial` | `1280x854` | `1920x1280` | 120.0 | 115.1 | 8.333 | 8.332 | 8.581 |
| `ultra-quality` | `metalfx-spatial` | `1477x985` | `1920x1280` | 120.6 | 92.0 | 8.292 | 8.330 | 8.950 |
| `native-aa` | `metalfx-spatial` | `1920x1280` | `1920x1280` | 120.0 | 70.6 | 8.333 | 8.328 | 13.619 |

### 3.4 Separate GPU/CPU Pass Profiling Observation (`--profile-frames`)

To separate GPU pass cost from macOS WindowServer presentation pacing, a separate instrumented `--profile-frames` run (native `1920x1280`, `AutoVsync`) measured:

- `CPU event gap`: avg `0.027 ms`, p99 `0.054 ms`
- `CPU acquire`: avg `7.982 ms`, p99 `9.056 ms` (waiting on macOS 120 Hz ProMotion drawable cadence)
- `CPU encode + submit`: avg `0.322 ms`, p99 `0.651 ms`
- `CPU present`: avg `0.022 ms`, p99 `0.042 ms`
- `GPU forward`: avg `1.019 ms`, p99 `4.121 ms`

### Observations

1. **120 Hz ProMotion Compositor Pacing on macOS:** Even when requesting `AutoNoVsync` (`Immediate`), windowed `CAMetalLayer` presentation on macOS 27.4 / ProMotion paces drawable acquisition at the 120 Hz display cadence (`~8.33 ms/frame`), so average FPS across all modes locks to `~120.0 FPS` on Apple M5 Pro.
2. **Tighter Tail Latency & 1% Lows with MetalFX:** Under `AutoVsync`, both `MetalFX Spatial` (`111.9 FPS` 1% low, `8.703 ms` p99) and `MetalFX Temporal` (`110.8 FPS` 1% low, `8.684 ms` p99) achieved tighter p99 frame times and higher 1% lows than native `1920x1280` MSAA (`104.4 FPS` 1% low, `9.431 ms` p99) and portable WGSL passes (`~100.2-100.9 FPS` 1% low, `9.74-9.83 ms` p99).
3. **Lightweight Scene Headroom:** Because the cube preview scene only consumes `~1.0 ms` of GPU time at native `1920x1280` on the 20-core Apple M5 Pro GPU, all modes stay well inside the `8.33 ms` 120 Hz budget; heavier PBR/GI scenes or higher display resolutions (4K+) will expose larger absolute GPU-time deltas between native, `Quality`, `Balanced`, and `Performance` render scales.
4. **Desktop Noise in Single-Repeat Presets:** Single-repeat windowed runs (`--repeats 1`) can show isolated WindowServer/OS jitter spikes (visible in the `performance` `max_ms = 38.47 ms` / `56.0 FPS` 1% low outlier). For formal release comparisons, run `tools/bench_evidence.py --repeats 3` on an idle desktop with `--fullscreen` or fixed compositor focus.

---

## 4. Untested Paths & Reproducibility

- **Windows (DX12 / Vulkan) & Linux (Vulkan):**
  - NVIDIA `DLSS` (Streamline / NGX), AMD `FSR Redstone`, and AMD `FSR 3.1.6` capability probing and deterministic fallback chains (`Dlss -> Fsr31 -> PortableCubic`, `FsrRedstone -> Fsr31 -> PortableCubic`) are covered by unit tests in `crates/ferrix_render/src/upscale/backends.rs`.
  - Host FFI bindings and real GPU benchmarks for NVIDIA RTX / AMD RDNA / Intel Arc hardware on Windows and Linux have **not** been executed or measured in this report.
- **Reproducing on macOS or Linux/Windows:**
  ```bash
  # Inspect detected adapter & upscaler capabilities as JSON
  cargo run --release -p cube --features metalfx -- --probe-upscalers --json

  # Run full reproducible release sweep (portable + MetalFX on macOS)
  python3 -B tools/bench_evidence.py --include-vsync --include-presets --repeats 3 --json-out bench.json
  ```
