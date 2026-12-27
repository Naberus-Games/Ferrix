//! Phase 5 release validation (`validate_depot`) and non-destructive sidecar
//! override patching (`override_patch`) MCP tools.

use crate::state::Session;
use ferrix_core::prelude::{Entity, Name, SceneId, SceneRegistry, World};
use ferrix_render::scene::MeshAsset;
use ferrix_scene::{
    AudioMarker, EntityOverride, EnvironmentOverrides, MaterialSlots, PackId, QualityTier,
    SceneOverrides, Script, ScriptKind, SpawnPoint, TriggerVolume, overrides_path_for_scene,
};
use ferrix_script::ScriptVm;
use ferrix_storage::{CookTarget, path_contains_spoiler_episode, validate_portable_rel_path};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
};

/// Request payload for `validate_depot`.
#[derive(Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ValidateDepotReq {
    /// Enforce Demo / `ep01` spoiler-leak restrictions (forbids `PackId::Ep02..=Ep06` and `ep02`..`ep06` paths).
    pub demo: Option<bool>,
    /// Optional project-relative or absolute scene `.ron` path (defaults to the session's active scene).
    pub scene: Option<String>,
    /// Optional target platform profile (`windows-rt`, `linux-rt`, `macos`, `steamdeck`, `ios`, `android`).
    pub target: Option<String>,
}

/// Request payload for `override_patch`.
#[derive(Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct OverridePatchReq {
    /// Optional project-relative or absolute scene `.ron` path (defaults to the session's active scene).
    pub scene: Option<String>,
    /// Optional environment tuning overrides to merge (non-`None` fields replace existing values).
    pub environment: Option<EnvironmentOverrides>,
    /// Optional per-`SceneId` entity overrides to merge into `scenes/<level>.overrides.ron`.
    pub entities: Option<BTreeMap<u64, EntityOverride>>,
    /// Optional `SceneId` keys to remove from `scenes/<level>.overrides.ron`.
    pub remove_entities: Option<Vec<u64>>,
    /// Persist atomically to disk when `true` (default `true`; set `false` for dry-run validation).
    pub save: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum GateKind {
    SpoilerLeak,
    ReferenceIntegrity,
    Portability,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FindingSeverity {
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct DepotFinding {
    gate: GateKind,
    severity: FindingSeverity,
    path_or_id: String,
    message: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AudioEmitterRecord {
    file: PathBuf,
}

enum LoadedScene<'a> {
    Borrowed(&'a World),
    Owned(World),
}

impl LoadedScene<'_> {
    fn world(&self) -> &World {
        match self {
            Self::Borrowed(w) => w,
            Self::Owned(w) => w,
        }
    }
}

fn push_finding(
    findings: &mut Vec<DepotFinding>,
    gate: GateKind,
    severity: FindingSeverity,
    path_or_id: impl Into<String>,
    message: impl Into<String>,
) {
    findings.push(DepotFinding {
        gate,
        severity,
        path_or_id: path_or_id.into(),
        message: message.into(),
    });
}

fn resolve_scene_path(session: &Session, explicit: Option<&str>) -> Result<PathBuf, String> {
    match explicit {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("scene path must be non-empty".into());
            }
            let path = Path::new(trimmed);
            if path.is_absolute() {
                Ok(path.to_path_buf())
            } else {
                ensure_no_parent_traversal(path)?;
                Ok(session.project_root().join(path))
            }
        }
        None => Ok(session.scene_path().to_path_buf()),
    }
}

fn load_scene_for_inspection<'a>(
    session: &'a Session,
    explicit_scene: Option<&str>,
    scene_path: &Path,
) -> Result<LoadedScene<'a>, String> {
    if explicit_scene.is_some() {
        let world = session
            .registry()
            .load(scene_path)
            .map_err(|e| format!("failed to load scene {}: {e}", scene_path.display()))?;
        return Ok(LoadedScene::Owned(world));
    }
    if session.revision() == 0 && scene_path.is_file() {
        let world = session
            .registry()
            .load(scene_path)
            .map_err(|e| format!("failed to load scene {}: {e}", scene_path.display()))?;
        return Ok(LoadedScene::Owned(world));
    }
    Ok(LoadedScene::Borrowed(session.world()))
}

fn ensure_no_parent_traversal(path: &Path) -> Result<(), String> {
    if path.components().all(|c| {
        matches!(
            c,
            Component::Normal(_) | Component::CurDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        Ok(())
    } else {
        Err(format!(
            "path {:?} must not contain '..' segments",
            path.to_string_lossy()
        ))
    }
}

fn resolve_under_project(project_root: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("path is empty".into());
    }
    if trimmed.contains('\\') {
        return Err(format!(
            "path {trimmed:?} must use forward slashes instead of backslashes"
        ));
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return Err(format!("path {trimmed:?} must be project-relative"));
    }
    if !rel
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!("path {trimmed:?} must not escape the project root"));
    }
    Ok(project_root.join(rel))
}

fn display_rel_path(project_root: &Path, full: &Path) -> String {
    let chosen = full.strip_prefix(project_root).unwrap_or(full);
    chosen.to_string_lossy().replace('\\', "/")
}

const fn is_spoiler_pack(pack: PackId) -> bool {
    matches!(
        pack,
        PackId::Ep02 | PackId::Ep03 | PackId::Ep04 | PackId::Ep05 | PackId::Ep06
    )
}

fn is_core_or_ep01_scene(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    lower
        .split(['/', '\\', '_', '-', '.'])
        .any(|tok| matches!(tok, "core" | "ep01" | "demo"))
}

fn is_blend_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    if lower == "blend" {
        return true;
    }
    if let Some(suffix) = lower.strip_prefix("blend") {
        return !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn entity_label(world: &World, entity: Entity, sid: u64) -> String {
    match world.get::<Name>(entity) {
        Some(name) => format!("SceneId({sid}, {:?})", name.0),
        None => format!("SceneId({sid})"),
    }
}

fn sorted_scene_entities(world: &World) -> Vec<(u64, Entity)> {
    let mut rows: Vec<(u64, Entity)> = world
        .query::<SceneId>()
        .map(|(entity, sid)| (sid.0, entity))
        .collect();
    rows.sort_by_key(|(sid, _)| *sid);
    rows
}

fn read_audio_emitter_file(
    registry: &SceneRegistry,
    world: &World,
    entity: Entity,
) -> Result<Option<PathBuf>, String> {
    let extras = registry
        .extras(world, entity)
        .map_err(|e| format!("failed to inspect entity components: {e}"))?;
    let Some(raw_ron) = extras.get("ferrix.audio") else {
        return Ok(None);
    };
    let options =
        ron::Options::default().with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
    let record: AudioEmitterRecord = options
        .from_str(raw_ron)
        .map_err(|e| format!("invalid ferrix.audio component: {e}"))?;
    Ok(Some(record.file))
}

fn walk_dir_preserving_case(
    dir: &Path,
    prefix: &str,
    out_dirs: &mut Vec<String>,
    out_files: &mut Vec<String>,
) -> Result<(), String> {
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
        .map_err(|e| format!("failed to read directory {}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to iterate directory {}: {e}", dir.display()))?;
    entries.sort_by_key(fs::DirEntry::file_name);

    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".DS_Store" {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry
            .file_type()
            .map_err(|e| format!("failed to inspect {}: {e}", entry.path().display()))?;
        if kind.is_dir() {
            out_dirs.push(rel.clone());
            walk_dir_preserving_case(&entry.path(), &rel, out_dirs, out_files)?;
        } else if kind.is_file() {
            out_files.push(rel);
        }
    }
    Ok(())
}

fn collect_project_files(
    project_root: &Path,
    target_roots: &[&str],
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    if !project_root.is_dir() {
        return Ok((dirs, files));
    }
    let mut top_entries: Vec<fs::DirEntry> = fs::read_dir(project_root)
        .map_err(|e| {
            format!(
                "failed to read project root {}: {e}",
                project_root.display()
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            format!(
                "failed to iterate project root {}: {e}",
                project_root.display()
            )
        })?;
    top_entries.sort_by_key(fs::DirEntry::file_name);

    for entry in top_entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if !target_roots.iter().any(|wanted| *wanted == lower) {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(|e| format!("failed to inspect {}: {e}", entry.path().display()))?;
        if kind.is_dir() {
            dirs.push(name.clone());
            walk_dir_preserving_case(&entry.path(), &name, &mut dirs, &mut files)?;
        }
    }
    Ok((dirs, files))
}

fn collect_entity_referenced_paths(
    registry: &SceneRegistry,
    world: &World,
    entity: Entity,
) -> Result<Vec<(&'static str, String)>, String> {
    let mut refs = Vec::new();
    if let Some(mesh) = world.get::<MeshAsset>(entity) {
        let raw = mesh.file.to_string_lossy().trim().to_owned();
        if !raw.is_empty() {
            refs.push(("ferrix.mesh", raw));
        }
    }
    if let Some(slots) = world.get::<MaterialSlots>(entity) {
        if let Some(primary) = slots.primary.as_deref() {
            let trimmed = primary.trim();
            if !trimmed.is_empty() {
                refs.push(("ferrix.material[0]", trimmed.to_owned()));
            }
        }
        for path in slots.slots.values() {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                refs.push(("ferrix.material", trimmed.to_owned()));
            }
        }
    }
    if let Some(script) = world.get::<Script>(entity) {
        let trimmed = script.file.trim();
        if !trimmed.is_empty() {
            refs.push(("ferrix.script", trimmed.to_owned()));
        }
    }
    if let Some(trigger) = world.get::<TriggerVolume>(entity) {
        let trimmed = trigger.script_hook.trim();
        if !trimmed.is_empty() {
            refs.push(("ferrix.trigger.script_hook", trimmed.to_owned()));
        }
    }
    if let Some(audio_file) = read_audio_emitter_file(registry, world, entity)? {
        let raw = audio_file.to_string_lossy().trim().to_owned();
        if !raw.is_empty() {
            refs.push(("ferrix.audio", raw));
        }
    }
    Ok(refs)
}

struct ValidationContext<'a> {
    project_root: &'a Path,
    registry: &'a SceneRegistry,
    world: &'a World,
    entities: &'a [(u64, Entity)],
    scene_rel: &'a str,
    content_dirs: &'a [String],
    content_files: &'a [String],
    dist_files: &'a [String],
}

fn check_spoiler_leak_gate(
    ctx: &ValidationContext<'_>,
    demo: bool,
    findings: &mut Vec<DepotFinding>,
) -> Result<(), String> {
    let enforce_scene = demo || is_core_or_ep01_scene(ctx.scene_rel);
    if !enforce_scene {
        return Ok(());
    }

    if demo {
        if let Some(ep) = path_contains_spoiler_episode(ctx.scene_rel) {
            push_finding(
                findings,
                GateKind::SpoilerLeak,
                FindingSeverity::Error,
                ctx.scene_rel,
                format!("demo validation cannot target post-demo scene ({ep})"),
            );
        }
    }

    for &(sid, entity) in ctx.entities {
        let label = entity_label(ctx.world, entity, sid);
        if let Some(&pack) = ctx.world.get::<PackId>(entity) {
            if is_spoiler_pack(pack) {
                push_finding(
                    findings,
                    GateKind::SpoilerLeak,
                    FindingSeverity::Error,
                    format!("SceneId({sid})"),
                    format!("entity {label} is tagged {pack:?}, forbidden in demo/core/ep01"),
                );
            }
        }
        for (kind, raw) in collect_entity_referenced_paths(ctx.registry, ctx.world, entity)? {
            if let Some(ep) = path_contains_spoiler_episode(&raw) {
                push_finding(
                    findings,
                    GateKind::SpoilerLeak,
                    FindingSeverity::Error,
                    format!("SceneId({sid}):{raw}"),
                    format!("entity {label} ({kind}) references post-demo episode {ep}"),
                );
            }
        }
        if let Some(marker) = ctx.world.get::<AudioMarker>(entity) {
            if let Some(ep) = path_contains_spoiler_episode(&marker.cue_id) {
                push_finding(
                    findings,
                    GateKind::SpoilerLeak,
                    FindingSeverity::Error,
                    format!("SceneId({sid}):{}", marker.cue_id),
                    format!("entity {label} audio cue references post-demo episode {ep}"),
                );
            }
        }
    }

    if demo {
        for rel in ctx.content_files.iter().chain(ctx.dist_files.iter()) {
            if let Some(ep) = path_contains_spoiler_episode(rel) {
                push_finding(
                    findings,
                    GateKind::SpoilerLeak,
                    FindingSeverity::Error,
                    rel.clone(),
                    format!("project asset {rel:?} references post-demo episode {ep} in demo mode"),
                );
            }
        }
    }
    Ok(())
}

fn check_file_reference(
    project_root: &Path,
    sid: u64,
    label: &str,
    component_name: &str,
    raw: &str,
    findings: &mut Vec<DepotFinding>,
) -> Option<PathBuf> {
    let trimmed = raw.trim();
    match resolve_under_project(project_root, trimmed) {
        Ok(resolved) if resolved.is_file() => Some(resolved),
        Ok(_) => {
            push_finding(
                findings,
                GateKind::ReferenceIntegrity,
                FindingSeverity::Error,
                format!("SceneId({sid}):{trimmed}"),
                format!("entity {label} references missing {component_name} file {trimmed:?}"),
            );
            None
        }
        Err(reason) => {
            push_finding(
                findings,
                GateKind::ReferenceIntegrity,
                FindingSeverity::Error,
                format!("SceneId({sid}):{trimmed}"),
                format!("entity {label} has invalid {component_name} path: {reason}"),
            );
            None
        }
    }
}

fn validate_fx_syntax(
    vm: &ScriptVm,
    path: &Path,
    path_or_id: &str,
    findings: &mut Vec<DepotFinding>,
) {
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("fx"))
    {
        return;
    }
    match fs::read_to_string(path) {
        Ok(source) => {
            if let Err(err) = vm.validate(&source) {
                push_finding(
                    findings,
                    GateKind::ReferenceIntegrity,
                    FindingSeverity::Error,
                    path_or_id,
                    format!("invalid .fx script syntax: {err}"),
                );
            }
        }
        Err(err) => {
            push_finding(
                findings,
                GateKind::ReferenceIntegrity,
                FindingSeverity::Error,
                path_or_id,
                format!("failed to read .fx script: {err}"),
            );
        }
    }
}

#[allow(clippy::too_many_lines)]
fn check_reference_integrity_gate(
    ctx: &ValidationContext<'_>,
    findings: &mut Vec<DepotFinding>,
) -> Result<(), String> {
    if let Err(err) = ferrix_core::hierarchy::validate_hierarchy(ctx.world) {
        push_finding(
            findings,
            GateKind::ReferenceIntegrity,
            FindingSeverity::Error,
            ctx.scene_rel,
            format!("invalid scene hierarchy: {err}"),
        );
    }

    let vm = ScriptVm::new();
    let mut seen_scene_ids = BTreeSet::new();
    let mut seen_spawn_ids = BTreeSet::new();

    for &(sid, entity) in ctx.entities {
        let label = entity_label(ctx.world, entity, sid);
        if sid == 0 || !seen_scene_ids.insert(sid) {
            push_finding(
                findings,
                GateKind::ReferenceIntegrity,
                FindingSeverity::Error,
                format!("SceneId({sid})"),
                format!("entity {label} has invalid or duplicate SceneId"),
            );
        }

        if let Some(mesh) = ctx.world.get::<MeshAsset>(entity) {
            let raw = mesh.file.to_string_lossy();
            let _ = check_file_reference(
                ctx.project_root,
                sid,
                &label,
                "MeshAsset",
                raw.as_ref(),
                findings,
            );
        }

        if let Some(slots) = ctx.world.get::<MaterialSlots>(entity) {
            if let Some(primary) = slots.primary.as_deref() {
                let _ = check_file_reference(
                    ctx.project_root,
                    sid,
                    &label,
                    "MaterialSlots[0]",
                    primary,
                    findings,
                );
            }
            for (slot_idx, path) in &slots.slots {
                let comp = format!("MaterialSlots[{slot_idx}]");
                let _ = check_file_reference(ctx.project_root, sid, &label, &comp, path, findings);
            }
        }

        if let Some(script) = ctx.world.get::<Script>(entity) {
            let trimmed = script.file.trim();
            if trimmed.is_empty() {
                if script.kind == ScriptKind::Custom {
                    push_finding(
                        findings,
                        GateKind::ReferenceIntegrity,
                        FindingSeverity::Error,
                        format!("SceneId({sid})"),
                        format!("entity {label} has Custom Script with empty file path"),
                    );
                }
            } else if let Some(resolved) =
                check_file_reference(ctx.project_root, sid, &label, "Script", trimmed, findings)
            {
                validate_fx_syntax(
                    &vm,
                    &resolved,
                    &format!("SceneId({sid}):{trimmed}"),
                    findings,
                );
            }
        }

        if let Some(trigger) = ctx.world.get::<TriggerVolume>(entity) {
            let hook = trigger.script_hook.trim();
            if !hook.is_empty() {
                if let Some(resolved) = check_file_reference(
                    ctx.project_root,
                    sid,
                    &label,
                    "TriggerVolume::script_hook",
                    hook,
                    findings,
                ) {
                    validate_fx_syntax(&vm, &resolved, &format!("SceneId({sid}):{hook}"), findings);
                }
            }
        }

        if let Some(audio_file) = read_audio_emitter_file(ctx.registry, ctx.world, entity)? {
            let raw = audio_file.to_string_lossy();
            let _ = check_file_reference(
                ctx.project_root,
                sid,
                &label,
                "Emitter",
                raw.as_ref(),
                findings,
            );
        }

        if let Some(spawn) = ctx.world.get::<SpawnPoint>(entity) {
            let trimmed = spawn.id.trim();
            if trimmed.is_empty() {
                push_finding(
                    findings,
                    GateKind::ReferenceIntegrity,
                    FindingSeverity::Error,
                    format!("SceneId({sid})"),
                    format!("entity {label} has empty SpawnPoint id"),
                );
            } else if !seen_spawn_ids.insert(trimmed.to_owned()) {
                push_finding(
                    findings,
                    GateKind::ReferenceIntegrity,
                    FindingSeverity::Error,
                    format!("SceneId({sid}):{trimmed}"),
                    format!("duplicate SpawnPoint id {trimmed:?}"),
                );
            }
        }
    }

    Ok(())
}

fn check_portability_gate(
    ctx: &ValidationContext<'_>,
    target: Option<CookTarget>,
    findings: &mut Vec<DepotFinding>,
) -> Result<(), String> {
    let mut reported_paths = BTreeSet::new();

    for rel in ctx.content_files {
        if let Err(err) = validate_portable_rel_path(rel) {
            if reported_paths.insert(rel.clone()) {
                push_finding(
                    findings,
                    GateKind::Portability,
                    FindingSeverity::Error,
                    rel.clone(),
                    err.to_string(),
                );
            }
        }
    }

    for dir_rel in ctx.content_dirs {
        if let Err(err) = validate_portable_rel_path(dir_rel) {
            let already_covered = ctx
                .content_files
                .iter()
                .any(|f| f.starts_with(&format!("{dir_rel}/")) && reported_paths.contains(f));
            if !already_covered && reported_paths.insert(dir_rel.clone()) {
                push_finding(
                    findings,
                    GateKind::Portability,
                    FindingSeverity::Error,
                    dir_rel.clone(),
                    err.to_string(),
                );
            }
        }
    }

    for &(sid, entity) in ctx.entities {
        for (kind, raw) in collect_entity_referenced_paths(ctx.registry, ctx.world, entity)? {
            if let Err(err) = validate_portable_rel_path(&raw) {
                if reported_paths.insert(raw.clone()) {
                    push_finding(
                        findings,
                        GateKind::Portability,
                        FindingSeverity::Error,
                        format!("SceneId({sid}):{raw}"),
                        format!("non-portable {kind} reference: {err}"),
                    );
                }
            }
        }
    }

    for rel in ctx.dist_files {
        if is_blend_file(Path::new(rel)) {
            push_finding(
                findings,
                GateKind::Portability,
                FindingSeverity::Error,
                rel.clone(),
                format!("raw Blender file {rel:?} is forbidden under dist/ or exports/"),
            );
        }
    }

    if let Some(cook_target) = target {
        if cook_target.is_fallback_tier() {
            let has_fallback_baked = ctx
                .world
                .query::<QualityTier>()
                .any(|(_, tier)| *tier == QualityTier::FallbackBaked);
            if !has_fallback_baked {
                for &(sid, entity) in ctx.entities {
                    if ctx.world.get::<QualityTier>(entity) == Some(&QualityTier::RtOnly) {
                        let label = entity_label(ctx.world, entity, sid);
                        push_finding(
                            findings,
                            GateKind::Portability,
                            FindingSeverity::Error,
                            format!("SceneId({sid})"),
                            format!(
                                "entity {label} is QualityTier::RtOnly with no FallbackBaked coverage for target {:?}",
                                cook_target.slug()
                            ),
                        );
                    }
                }
            }
        }
    }

    Ok(())
}

/// Execute `validate_depot` across Spoiler-Leak, Reference Integrity, and Portability gates.
///
/// # Errors
/// Returns an error if the target slug is unknown, the scene cannot be loaded,
/// or project directories cannot be read.
pub fn execute_validate_depot(session: &Session, req: &ValidateDepotReq) -> Result<Value, String> {
    let demo = req.demo.unwrap_or(false);
    let target = match req.target.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(CookTarget::parse(raw).ok_or_else(|| {
            format!(
                "unknown target {raw:?}; expected one of: windows-rt, linux-rt, macos, steamdeck, ios, android"
            )
        })?),
        None => None,
    };

    let project_root = session.project_root();
    let scene_path = resolve_scene_path(session, req.scene.as_deref())?;
    let scene_rel = display_rel_path(project_root, &scene_path);
    let loaded = load_scene_for_inspection(session, req.scene.as_deref(), &scene_path)?;
    let world = loaded.world();
    let entities = sorted_scene_entities(world);

    let (content_dirs, content_files) =
        collect_project_files(project_root, &["assets", "scenes", "scripts"])?;
    let (_, dist_files) = collect_project_files(project_root, &["dist", "exports"])?;

    let ctx = ValidationContext {
        project_root,
        registry: session.registry(),
        world,
        entities: &entities,
        scene_rel: &scene_rel,
        content_dirs: &content_dirs,
        content_files: &content_files,
        dist_files: &dist_files,
    };

    let mut findings = Vec::new();
    check_spoiler_leak_gate(&ctx, demo, &mut findings)?;
    check_reference_integrity_gate(&ctx, &mut findings)?;
    check_portability_gate(&ctx, target, &mut findings)?;

    let error_count = findings
        .iter()
        .filter(|f| f.severity == FindingSeverity::Error)
        .count();
    let warning_count = findings
        .iter()
        .filter(|f| f.severity == FindingSeverity::Warning)
        .count();

    Ok(json!({
        "ok": error_count == 0,
        "demo": demo,
        "target": target.map(CookTarget::slug),
        "scene": scene_rel,
        "error_count": error_count,
        "warning_count": warning_count,
        "findings": findings,
    }))
}

fn merge_environment(dst: &mut EnvironmentOverrides, src: &EnvironmentOverrides) {
    if src.fog_color.is_some() {
        dst.fog_color = src.fog_color;
    }
    if src.fog_density.is_some() {
        dst.fog_density = src.fog_density;
    }
    if src.exposure.is_some() {
        dst.exposure = src.exposure;
    }
    if src.sun_intensity.is_some() {
        dst.sun_intensity = src.sun_intensity;
    }
    if src.spotlight_intensity.is_some() {
        dst.spotlight_intensity = src.spotlight_intensity;
    }
    if src.spotlight_range.is_some() {
        dst.spotlight_range = src.spotlight_range;
    }
    if src.spotlight_inner_deg.is_some() {
        dst.spotlight_inner_deg = src.spotlight_inner_deg;
    }
    if src.spotlight_outer_deg.is_some() {
        dst.spotlight_outer_deg = src.spotlight_outer_deg;
    }
}

fn merge_entity_override(dst: &mut EntityOverride, src: &EntityOverride) {
    if src.translation.is_some() {
        dst.translation = src.translation;
    }
    if src.color.is_some() {
        dst.color = src.color;
    }
    if src.roughness.is_some() {
        dst.roughness = src.roughness;
    }
    if src.emissive.is_some() {
        dst.emissive = src.emissive;
    }
    if src.light_color.is_some() {
        dst.light_color = src.light_color;
    }
    if src.light_intensity.is_some() {
        dst.light_intensity = src.light_intensity;
    }
    if src.light_range.is_some() {
        dst.light_range = src.light_range;
    }
    if src.light_class.is_some() {
        dst.light_class = src.light_class;
    }
    if src.audio_inner_radius.is_some() {
        dst.audio_inner_radius = src.audio_inner_radius;
    }
    if src.audio_outer_radius.is_some() {
        dst.audio_outer_radius = src.audio_outer_radius;
    }
    if src.audio_occlusion_weight.is_some() {
        dst.audio_occlusion_weight = src.audio_occlusion_weight;
    }
    if src.audio_volume_db.is_some() {
        dst.audio_volume_db = src.audio_volume_db;
    }
    if src.timeline.is_some() {
        dst.timeline = src.timeline;
    }
}

/// Execute `override_patch`, atomically updating `scenes/<level>.overrides.ron`
/// without ever mutating the base `scenes/<level>.ron` file.
///
/// # Errors
/// Returns an error if the scene path or overrides file is invalid, any `SceneId`
/// is `0`, numeric values are non-finite, or atomic persistence fails.
pub fn execute_override_patch(session: &Session, req: &OverridePatchReq) -> Result<Value, String> {
    let project_root = session.project_root();
    let scene_path = resolve_scene_path(session, req.scene.as_deref())?;
    let loaded = load_scene_for_inspection(session, req.scene.as_deref(), &scene_path)?;
    let base_ids: BTreeSet<u64> = loaded
        .world()
        .query::<SceneId>()
        .map(|(_, sid)| sid.0)
        .collect();

    let overrides_path = overrides_path_for_scene(&scene_path);
    let mut overrides = SceneOverrides::load_or_default(&overrides_path)?;

    if let Some(env_patch) = &req.environment {
        merge_environment(&mut overrides.environment, env_patch);
    }

    if let Some(entity_patches) = &req.entities {
        for (&scene_id, patch) in entity_patches {
            if scene_id == 0 {
                return Err("SceneId must be a positive integer (got 0)".into());
            }
            let target = overrides.entity_mut(scene_id);
            merge_entity_override(target, patch);
        }
    }

    if let Some(removals) = &req.remove_entities {
        for &scene_id in removals {
            overrides.entities.remove(&scene_id);
        }
    }

    overrides.prune_empty();
    overrides.validate()?;

    let orphan_ids: Vec<u64> = overrides
        .entities
        .keys()
        .copied()
        .filter(|id| !base_ids.contains(id))
        .collect();
    let warnings: Vec<String> = orphan_ids
        .iter()
        .map(|id| format!("override targets orphan SceneId({id}) not found in base scene"))
        .collect();

    let save = req.save.unwrap_or(true);
    if save {
        overrides.save_atomic(&overrides_path)?;
    }

    Ok(json!({
        "overrides_path": display_rel_path(project_root, &overrides_path),
        "saved": save,
        "entity_count": overrides.entities.len(),
        "orphan_ids": orphan_ids,
        "warnings": warnings,
        "overrides": overrides,
    }))
}
