---
name: ferrix-pack
description: Sync ElevenLabs voice/mimicry stems, test shared Demo/Full-Game save migrations, cook multi-platform assets (Windows RT, macOS MetalFX, Steam Deck, Mobile), and stage episodic .pak depots. Use before packaging demos, weekly SteamPipe episode drops, or cross-platform release bundles.
---
# Ferrix Multi-Platform Cook & Episodic Depot Skill

Follow `@docs/engine-roadmap.md` (Phases 2, 4, and 5) when cooking or packaging Ferrix projects.

## Release Gate Checklist

1. **Voice & Mimicry Sync**: Verify all referenced dialogue and Entity mimicry stems exist (`ferrix audio-sync` once implemented, plus `ferrix assets verify --project <dir>`).
2. **Save Forward-Compatibility**: Verify historical Demo (`ch1_completed = true`) and prior episode save fixtures load cleanly (`ferrix saves test` / save unit tests).
3. **Strict Validation & Spoiler Guard**: Run `ferrix check --project <dir>` (and `--strict` depot checks) to confirm zero `ep02`–`ep06` assets leak into `core.pak`, `ep01.pak`, or `--demo` bundles, and zero raw `.blend` files enter `dist/`.
4. **Incremental Cook & Export**: Run `ferrix cook --project <dir>` and `ferrix build --project <dir> --preset <preset>` (or `ferrix export`), then smoke-test the packaged binary with `--smoke-test --mute`.
