---
name: ferrix-engine
description: Build, validate, schema-sync, visually render, and headlessly play-test Ferrix Rust engine crates and game scenes at 120 Hz. Use when editing Rust engine crates, WGSL shaders, RON scenes, or verifying gameplay. Do NOT use for editing raw .blend geometry (use ferrix-blender).
---
# Ferrix Engine Build & Headless Verification Skill

Follow `@docs/engine-roadmap.md` and `@AGENTS.md` when working on Ferrix runtime, rendering, CLI, or MCP crates.

## Workflow

1. **Sync Schemas First**: Whenever serializable components in `ferrix_scene` or platform configs change, regenerate JSON schemas (`ferrix tools` / `ferrix schema --out schemas/`) before editing `.ron` files.
2. **Inspect Before Mutating**: Run `ferrix scene query --project <dir> [--scene <path>]` to inspect existing `SceneId`s and revision numbers before applying edits.
3. **Mutate Atomically & Validate**:
   - Apply scene/HUD transactions via `ferrix scene batch` or `ferrix mcp`, ending with an explicit save (`scene_diff_sync` / `--save`).
   - Validate scene, hierarchy, HUD, and `.fx` scripts with `ferrix check --project <dir> [--scene <path>]`.
4. **Capture Visual & 120 Hz Gameplay Proof**:
   - Offscreen PBR render: `ferrix scene render --project <dir> [--scene <path>] --out artifact_preview.png`
   - Headless 120 Hz playtest: `ferrix play-test --project <dir> [--scene <path>] [--script test.json] --pov artifact_pov.png`
5. **Run Mandatory Rust Gates**:
   - `cargo fmt --all --check`
   - `cargo clippy --workspace --all-targets --locked -- -D warnings`
   - `RUSTFLAGS="-Dwarnings" cargo +1.87.0 test --workspace --locked`
   - Attach `artifact_preview.png` / `artifact_pov.png` to your Antigravity review artifact when visual or gameplay behavior changed.
