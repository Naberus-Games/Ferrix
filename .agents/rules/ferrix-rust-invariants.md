---
trigger: always_on
description: Core Rust 1.87, forbid(unsafe_code), CLI-first zero-GPUI direction, deterministic SceneId RON ordering, and mandatory verification gates for Ferrix.
---
# Ferrix Rust & CLI-First Architecture Invariants

- **CLI + Blender + Thin Overlay Direction**: Follow `@docs/engine-roadmap.md` and `@docs/blender-addon-spec.md`. Do not add new features or dependencies to `gpui`, `gpui_platform`, `egui`, `objc2*`, `crates/ferrix_editor`, or the `ferrix_hub` GPUI window (scheduled for removal in Phase 1). Authoring belongs in `ferrix` CLI, `ferrix_mcp`, `@tools/blender/ferrix_blender`, or the feature-gated `ferrix_ui` `dev-overlay`.
- **Safety & MSRV 1.87.0**: Every crate must inherit workspace package metadata and `[lints] workspace = true` (`#![forbid(unsafe_code)]`, `clippy::all = "deny"`, `clippy::pedantic = "deny"`). Do not use Rust 1.88+ `let`-chains (`if let ... && ...`).
- **Deterministic Scenes**: Persist stable positive `SceneId(u64)` values sorted in deterministic `BTreeMap` / `SceneId` order. Never derive serialized identity from ECS generational handles, hash-map iteration order, or runtime `TypeId`s.
- **Cross-Platform Portability**: Enforce lowercase ASCII `snake_case` for all relative asset paths (`assets/`, `scenes/`, `scripts/`). Isolate OS, save-path, and storefront SDK bindings strictly behind `@crates/ferrix_platform` traits (once created in Phase 2).
- **Mandatory Verification Gate**: Before marking any Rust checklist item complete, pass:
  1. `cargo fmt --all --check`
  2. `cargo clippy --workspace --all-targets --locked -- -D warnings`
  3. `RUSTFLAGS="-Dwarnings" cargo +1.87.0 test --workspace --locked`
