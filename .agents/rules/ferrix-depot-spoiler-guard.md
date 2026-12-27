---
trigger: glob
globs:
  - "**/manifests/**"
  - "crates/ferrix_storage/**"
  - "crates/ferrix_hub/**"
  - "crates/ferrix_cli/**"
  - "data/saves/**"
description: Prevents episodic spoiler leaks into core or demo depots and enforces shared Demo/Full-Game save forward compatibility.
---
# Episodic Depot & Save Compatibility Guardrails

- **Zero Spoiler Leaks**: `core.pak`, `ep01.pak`, and `--demo` builds must never reference or package meshes, textures, `.fx` scripts, dialogue tables, or audio stems tagged `ep02` through `ep06`, and must never ship raw `.blend` source files. Always run strict asset/depot checks after modifying manifests or export/cook pipelines.
- **Shared Save Forward Compatibility**: Demo and Full-Game builds share one `SaveStore` directory and versioned schema (including deferred demo flags such as `ch1_completed = true`). Any modification to serialized save structs requires a pure versioned migration function and regression fixture tests.
