<div align="center">

# Ferrix

**A genre-agnostic Rust game engine with an archetype ECS, native `wgpu` PBR/meshlet renderer, GPUI visual editor, in-engine 3D DCC tools, and an AI-native MCP & CLI workflow.**

[![CI](https://github.com/Jonathen-Colon/Ferrix/actions/workflows/ci.yml/badge.svg)](https://github.com/Jonathen-Colon/Ferrix/actions/workflows/ci.yml)
[![Status: Early Pre-Alpha](https://img.shields.io/badge/status-very%20early%20%2F%20pre--alpha-yellow.svg)](#platform--verification-status)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust MSRV: 1.87+](https://img.shields.io/badge/rust-1.87%2B-orange.svg)](Cargo.toml)

![Ferrix GPUI visual editor showing the lit 3D viewport, hierarchy, and inspector](docs/images/editor.png)

</div>

> [!WARNING]
> **Very Early / Pre-Alpha Software:** Ferrix is in active, early-stage development. APIs, scene/asset schemas, CLI flags, and editor workflows are experimental and will change frequently without notice. It is not yet ready for production games—expect rough edges, breaking changes, and incomplete platform coverage.

---

## Why Ferrix?

Ferrix is built around three core design principles:

1. **Performance & strict runtime isolation**: All runtime crates enforce `#![forbid(unsafe_code)]`, target Rust 1.87+, decouple rendering from fixed-step simulation (no 60 FPS render cap), and keep `gpui`, editor UI, hub tooling, and MCP servers completely out of shipped game binaries.
2. **Agent-native & scriptable first**: Every authoring action — scene/prefab edits, HUD layout, PBR material graphs, keyframe curves, procedural meshes, sculpting, rigging, IK baking, terrain, cooking, and headless 120 Hz play-testing — is available via both the `ferrix` CLI and an embedded stdio MCP server (`ferrix mcp`) with deterministic RON serialization and stable `SceneId`s.
3. **Full visual studio in Rust**: When you want interactive tools, `ferrix_editor` provides a native GPUI desktop shell (with zero-copy macOS `IOSurface` Metal viewport sharing at `<0.2 ms` exchange latency), UE5-style 3D gizmos, a Figma-style UI Canvas, a node-based PBR Material Graph with live WGSL preview, a multi-track Bézier Timeline, and a built-in `.fx` Code Editor.

---

## Key Capabilities

- **Core & Determinism**: Cache-coherent archetype ECS with 64-bit generational handles, portable SIMD transforms (`glam` + `wide`), double-buffered thread-local scratch arenas, and byte-identical RON scene/prefab round trips.
- **Rendering & Upscaling**: `wgpu 31` forward MSAA + GGX PBR `SceneRenderer` with directional/spot/point shadows, CPU/GPU meshlet LOD DAG cooking & 64-bit visibility buffer, ReSTIR GI preview, compute character skinning + 52-channel FACS morphs + portrait SSS/eye/hair shaders, streaming terrain GPU paging, and cross-platform upscaler adapters (portable cubic/linear/temporal, opt-in macOS `MetalFX`, and runtime-probed DLSS/FSR fallback chains).
- **In-Engine 3D DCC**: Half-edge B-Rep modeling (`ferrix_bmesh`) with modifiers, conformal UV unwrap, `.usda` interchange, multi-texture + tangent-space normal-map PBR material graphs -> WGSL, GPU/CPU digital sculpting + dynamic topology + Surface Nets voxel remeshing, skeletal rigging + heat-diffusion auto-skinning + weight painting, and Two-Bone/FABRIK IK + Bézier animation baking.
- **Gameplay Runtime**: 120 Hz Rapier 3D physics, Kira/CPAL spatial audio + reverb zones, `ferrix_script` Godot-style `.fx` Rhai scripting with LSP, NavMesh A* + string-pulling, `gilrs` gamepad input, `ferrix_ui` post-upscale flexbox + MSDF text HUD with localization (`l10n`) & WCAG 2.1 accessibility (`a11y`), headless `ferrix_net` multiplayer replication (delta snapshots, spatial interest, prediction/rollback), and `wasmtime` sandboxed Wasm plugins.
- **Asset Pipeline & Distribution**: Content-addressed SHA-256 asset deduplication (`assets.lock`), incremental dependency cook cache (`ferrix cook`), reusable export presets (`ferrix preset` / `ferrix build`), and deterministic Homebrew/winget/Debian release packaging (`ferrix package`).

---

## Quick Start

> **Linux prerequisite**: install ALSA and udev development headers before building:
> `sudo apt-get update && sudo apt-get install -y libasound2-dev libudev-dev pkg-config`

### 1. Build the CLI & Create a Project

```sh
cargo build --locked -p ferrix_hub --bin ferrix
fx=target/debug/ferrix

# Optional: install standalone companion binaries for zero Cargo overhead
"$fx" install --dir ~/.local/bin --with-editor
"$fx" doctor

# Scaffold, inspect, edit, validate, and build a new project
"$fx" new MyGame --template starter
"$fx" scene query --project MyGame
"$fx" scene move 2 1 2 0 --project MyGame --save
"$fx" check --project MyGame
"$fx" preset save --project MyGame --name dev --app-name MyGame --out dist/dev
"$fx" build --project MyGame --preset dev
```

### 2. Open the Editor or Focused Windows

```sh
# Full visual editor on your project (or run directly on the bundled sandbox)
"$fx" open editor --project MyGame
cargo run --release --locked -p ferrix_editor --features editor

# Compact focused views with live disk reload
"$fx" open scene    --project MyGame --select 2
"$fx" open ui       --project MyGame
"$fx" open timeline --project MyGame
"$fx" open code     --project MyGame
"$fx" play          --project MyGame --mute
```

### 3. Run the Standalone Renderer & Showcase

```sh
cargo run -p sandbox                                       # headless 60 Hz ECS simulation
cargo run --release --locked -p cube                       # native wgpu renderer
cargo run --release --locked -p cube -- --visibility --gi  # meshlet visibility buffer + GI
cargo run --release --locked -p cube -- --character        # skinned FACS hero character
cargo run --release --locked -p cube -- --portrait         # SSS skin, eye refraction & hair
cargo run --release --locked -p cube --features metalfx -- --metalfx  # macOS MetalFX
```

<div align="center">

| Standalone PBR / Meshlets | Compute Skinned Character | Portrait SSS / Eye / Hair |
| :---: | :---: | :---: |
| ![Cube renderer](docs/images/cube.png) | ![Skinned character](docs/images/courier.png) | ![Portrait materials](docs/images/iris.png) |

</div>

---

## Minimal Rust ECS & Scene Example

```rust
use ferrix_core::prelude::*;

struct Health(u32);

fn main() -> Result<(), SceneError> {
    let mut world = World::new();
    let hero = world.spawn((
        SceneId(1),
        Name("Hero".into()),
        Transform::IDENTITY,
        Health(100),
    ));

    for (_, hp) in world.query_mut::<Health>() {
        hp.0 = hp.0.saturating_sub(10);
    }
    assert_eq!(world.get::<Health>(hero).unwrap().0, 90);

    let registry = SceneRegistry::default();
    registry.save(&world, DocumentKind::Scene, "scenes/main.ron")?;
    let _reloaded = registry.load("scenes/main.ron")?;
    Ok(())
}
```

---

## Documentation

| Document | Contents |
| --- | --- |
| **[CLI-First Engine Roadmap](docs/engine-roadmap.md)** | 19-crate baseline audit, GPUI Editor/Hub removal, `ferrix_platform`, multi-timeline schema, `dev-overlay`, VisBuffer/GI scaling, and Antigravity checklists |
| **[Blender 5.0 Add-on Spec](docs/blender-addon-spec.md)** | Pure-Rust MCP/headless Blender bridge, multi-collection `CORE_*`/`STATE_*`/`TIER_*`/`MARK_*` `.glb` + `.ron` exporter, N-Sidebar UI, and 25+ agent tools |
| **[Antigravity Playbook](docs/antigravity-playbook.md)** | Google Antigravity `.agents/rules/`, `.agents/skills/`, MCP wiring, and sequential `/plan` kickoff prompts |
| **[How to Use Ferrix](docs/usage.md)** | Guide to the `ferrix` CLI, MCP server, 3D DCC tools, materials, animation curves, gameplay systems, cooking, and packaging |
| **[Benchmarks & Upscalers](docs/benchmarks.md)** | Cross-platform upscaler capability matrix (`MetalFX` / `DLSS` / `FSR` / Portable) and measured Apple M5 Pro Metal release timings |
| **[Verification Runbook](docs/verification.md)** | Full per-milestone GPU tests, smoke checks, Blender `.blend` live reload & MCP add-on setup, Windows ANGLE builds, and pacing benchmarks |
| **[AGENTS.md](AGENTS.md)** | Contributor & AI agent operating guide, engineering invariants, and remaining verification tracker |
| **[Archived GPUI Specs](docs/archive/)** | Legacy GPUI Editor & Hub PDFs (`architecture.pdf`, `implementation-plan.pdf`) |

---

## Workspace Crates

| Layer | Crates |
| --- | --- |
| **Core & Scene** | [`ferrix_core`](crates/ferrix_core), [`ferrix_scene`](crates/ferrix_scene), [`ferrix_storage`](crates/ferrix_storage) |
| **Rendering & UI** | [`ferrix_render`](crates/ferrix_render), [`ferrix_ui`](crates/ferrix_ui), [`ferrix_terrain`](crates/ferrix_terrain) |
| **Gameplay Runtime** | [`ferrix_physics`](crates/ferrix_physics), [`ferrix_audio`](crates/ferrix_audio), [`ferrix_anim`](crates/ferrix_anim), [`ferrix_nav`](crates/ferrix_nav), [`ferrix_input`](crates/ferrix_input), [`ferrix_script`](crates/ferrix_script), [`ferrix_net`](crates/ferrix_net), [`ferrix_plugin`](crates/ferrix_plugin), [`horror_kit`](crates/horror_kit) |
| **In-Engine DCC** | [`ferrix_bmesh`](crates/ferrix_bmesh) |
| **Editor, Hub & MCP** | [`ferrix_editor`](crates/ferrix_editor) *(opt-in GPUI)*, [`ferrix_hub`](crates/ferrix_hub) *(CLI + opt-in GPUI launcher)*, [`ferrix_mcp`](crates/ferrix_mcp) |
| **Examples** | [`sandbox`](examples/sandbox), [`cube`](examples/cube), [`showcase`](examples/showcase) |

---

## Platform & Verification Status

| Platform / Path | Status |
| --- | --- |
| **macOS Apple Silicon (Metal)** | Fully verified: headless workspace (Rust 1.87 + stable), `ferrix_editor` zero-copy `IOSurface`, GPU tests, Play Mode, `MetalFX` spatial/temporal upscaling, and recorded release benchmarks ([docs/benchmarks.md](docs/benchmarks.md)) |
| **Linux (`x86_64` & `aarch64`)** | CI-verified workspace tests (Rust 1.87 + stable), Clippy, AddressSanitizer, and runtime dependency isolation; Vulkan/DMA-BUF native editor bridge falls back to portable transfer |
| **Windows (`x86_64` & `aarch64`)** | CI-verified workspace tests (Rust 1.87 + stable); `cube` WGL and ANGLE/D3D11 fallbacks verified; native DX12 editor bridge and live DLSS/FSR hardware runs remain untested |
| **Mobile (iOS / Android)** | Deterministic bundle layouts & manifests implemented; on-device SDK builds and thermal profiling remain to be verified |

---

## Development & Verification

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
RUSTFLAGS="-Dwarnings" cargo +1.87.0 test --workspace --locked
cargo run -p sandbox

# Editor & Hub (requires stable toolchain)
cargo clippy -p ferrix_editor --all-targets --features editor --locked -- -D warnings
cargo test   -p ferrix_editor --features editor --locked
cargo clippy -p ferrix_hub    --all-targets --features hub    --locked -- -D warnings
cargo test   -p ferrix_hub    --features hub    --locked
```

---

## License

Ferrix is dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in Ferrix by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
