# Ferrix — Antigravity Rules, Skills & Execution Playbook

- **Target Repository:** `Naberus-Games/Ferrix`
- **Supported Antigravity Surfaces:** Antigravity IDE, Antigravity App, Antigravity CLI (`agy`), and Antigravity Mobile (Artifact Picker review)
- **Companion Specs:** [`docs/engine-roadmap.md`](engine-roadmap.md) and [`docs/blender-addon-spec.md`](blender-addon-spec.md)

## 1. Antigravity File & Token Budget Architecture

| Layer | Path in `Ferrix` Repo | Activation & Constraints | Purpose in Ferrix |
| --- | --- | --- | --- |
| **Root Agent Guide** | `AGENTS.md` | Always active (`always_on`); shares 20,000-token rules budget; includes YAML `description` summary fallback | High-level workspace map, CLI commands, MSRV 1.87 & benchmark verification rules |
| **Workspace Rules** | `.agents/rules/*.md` | **Flat immediate `.md` files only**; mandatory snake_case YAML frontmatter (`trigger: always_on`, `glob`, `model_decision`, or `manual`) | Enforces `#![forbid(unsafe_code)]`, zero GPUI re-introduction, Blender collection rules, and episodic depot spoiler guards |
| **Workspace Skills** | `.agents/skills/<name>/SKILL.md` | Progressive disclosure (`< 500 lines` & `< 24 KB`); invoke autonomously or via `/<name>` | Step-by-step runbooks for `/ferrix-engine`, `/ferrix-blender`, and `/ferrix-pack` |
| **MCP Server** | `ferrix mcp --project <dir>` | Native Rust `rmcp` + `schemars` stdio server | Live transactional ECS/scene/HUD edits, 120 Hz `game_play` POV captures, and Blender 5.0 TCP/headless tools |
| **Artifacts (`/plan`)** | Antigravity Artifact Picker | Markdown checklists + offscreen PNG renders (`ferrix scene render` / `--pov`) | Approve/reject plans and visually inspect rendered scenes on desktop or Antigravity Mobile |

## 2. Antigravity Setup & Migration Checklist

- [x] Archive legacy GPUI-era PDFs (`docs/architecture.pdf` and `docs/implementation-plan.pdf`) into `docs/archive/`.
- [x] Add `docs/engine-roadmap.md`, `docs/blender-addon-spec.md`, and `docs/antigravity-playbook.md`.
- [x] Create flat rule files under `.agents/rules/` with snake_case `trigger:` frontmatter:
  - [x] `.agents/rules/ferrix-rust-invariants.md`
  - [x] `.agents/rules/ferrix-blender-pipeline.md`
  - [x] `.agents/rules/ferrix-depot-spoiler-guard.md`
- [x] Create focused workspace skills under `.agents/skills/`:
  - [x] `.agents/skills/ferrix-engine/SKILL.md`
  - [x] `.agents/skills/ferrix-blender/SKILL.md`
  - [x] `.agents/skills/ferrix-pack/SKILL.md`
- [x] Build and install standalone Ferrix CLI & MCP binaries (`cargo build --release --locked -p ferrix_hub --bin ferrix` -> after Phase 1: `-p ferrix_cli -p ferrix_mcp -p horror_kit`, then `ferrix install --dir ~/.local/bin`).
- [x] Register `ferrix` in Antigravity's MCP configuration (`Customizations > MCP` or CLI config) and verify tool discovery with `ferrix doctor`.
- [x] Run Kickoff 1 (`/plan` Phase 1 GPUI Editor/Hub removal) in an isolated Git branch and review the checklist in `/artifact`.

## 3. Antigravity MCP Configuration (`mcp_config.json`)

```json
{
  "mcpServers": {
    "ferrix": {
      "command": "ferrix",
      "args": ["mcp", "--project", ".", "--with-blender"]
    }
  }
}
```

*(`--with-blender` is now supported natively in pure-Rust `ferrix_mcp` with live Blender 5.0 TCP session support and automatic headless `blender --background` fallback; omit `"--with-blender"` if you only need native Ferrix ECS/scene/HUD tools.)*

## 4. Sequential `/plan` Kickoff Prompts for Antigravity

Run these phases sequentially in Antigravity so each PR stays small, reviewable in `/artifact`, and green on CI:

- [x] **Kickoff 1 (Engine Phase 1 — Strip GPUI Editor & Hub):**
  ```text
  /plan Read @docs/engine-roadmap.md (Section 2: Phase 1) and @AGENTS.md. Create a plan to remove crates/ferrix_editor, strip the GPUI ferrix_hub binary and gpui/objc2 dependencies, rename crates/ferrix_hub to crates/ferrix_cli with #![forbid(unsafe_code)], update CI, and verify cargo +1.87.0 test --workspace --locked passes.
  ```
- [x] **Kickoff 2 (Blender Phase 1 & 2 — Pure-Rust Bridge + Multi-Collection Exporter):**
  ```text
  /plan Read @docs/blender-addon-spec.md (Sections 2, 3, and 4). Replace the Node.js tools/blender/server.mjs sidecar with a native Rust TCP + headless bridge in ferrix_mcp and ferrix_cli, replace single-mesh tools/export_glb.py with the multi-collection PBR + .ron scene exporter preserving stable SceneIds and .overrides.ron, and pass headless Blender smoke tests.
  ```
- [x] **Kickoff 3 (Engine Phase 3 — Multi-Timeline Schema & `ferrix_ui` `dev-overlay`):**
  ```text
  /plan Read @docs/engine-roadmap.md (Section 4: Phase 3). Extend ferrix_scene with TimelineState, PackId, QualityTier, LightClass, markers, .overrides.ron layering, and ferrix schema export, then implement the #[cfg(feature = "dev-overlay")] runtime debug overlay in ferrix_ui and horror_kit with live hot-reload and PNG render proof.
  ```
- [x] **Kickoff 4 (Blender Phase 3 & 4 — N-Sidebar Panels & 25+ Antigravity Tools):**
  ```text
  /plan Read @docs/blender-addon-spec.md (Sections 5 and 6). Build the modular Blender 5.0 N-Sidebar panels (Live Link, Timeline Switcher, Entity/LightClass Inspector, Pre-Flight Validator) and expand schema.py / actions.py to the full level, collision-proxy, PBR material, and 52-channel FACS toolset.
  ```
- [x] **Kickoff 5 (Engine Phase 2, 4 & 5 — `ferrix_platform`, General VisBuffer/GI & Depot Packer):** *(Implemented and verified on macOS Apple Silicon; native Windows DX12/Vulkan DLSS/FSR, Linux Vulkan GPU, and mobile/handheld thermal hardware benchmark runs remain pending external target hardware in `docs/engine-roadmap.md`.)*
  ```text
  /plan Read @docs/engine-roadmap.md (Sections 3, 5, and 6). Implement crates/ferrix_platform (shared Demo/Main SaveStore + Storefront), lift MAX_SCENE_ENTITIES=256 and unify VisBuffer + RayQuery ReSTIR GI + FallbackBaked probes in SceneRenderer, and add ferrix audio-sync, strict spoiler-leak validation, and episodic .pak depot cooking.
  ```
