//! Episodic `.pak` depot packing (`ferrix pack`) and strict 3-gate release
//! validation (`ferrix check --strict`).
//!
//! Enforces:
//! 1. **Spoiler-Leak Gate**: blocks `ep02`..`ep06` entities or asset paths from
//!    leaking into `core.pak`, `ep01.pak`, or `--demo` bundles.
//! 2. **Reference Integrity Gate**: verifies unique positive `SceneId`s and
//!    resolves `TriggerVolume::script_hook`, `Script::file`, `MaterialSlots`,
//!    `MeshAsset`, `AudioMarker` cues, `Emitter` audio files, and `SpawnPoint` IDs.
//! 3. **Portability Gate**: enforces lowercase ASCII relative asset paths
//!    (`validate_portable_rel_path`), forbids raw `.blend` files under `dist/`
//!    or `exports/`, and checks `FallbackBaked` coverage on fallback cook targets.

use crate::export::is_excluded_path;
use crate::project::{CliError, resolve_main_scene};
use ferrix_scene::{
    MaterialSlots, Script,
    markers::{AudioMarker, PackId, QualityTier, SpawnPoint, TriggerVolume},
    overrides::{SceneOverrides, overrides_path_for_scene},
    schemas::{MeshAssetSchema, RuntimeAudioEmitterSchema, SceneDocumentKind},
};
use ferrix_storage::{
    CookTarget, PakBuilder, PakReader, PakWriteReport, StorageError, is_post_demo_episode,
    is_rt_only_path, path_contains_spoiler_episode, validate_portable_rel_path,
};
use ron::value::RawValue;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

/// Current schema version for episodic depot manifests.
pub const DEPOT_MANIFEST_VERSION: u32 = 1;

const AUDIO_EXTENSIONS: [&str; 3] = ["opus", "ogg", "wav"];
const CANONICAL_ASSET_DIRS: [&str; 5] = ["assets", "scenes", "scripts", "prefabs", "data"];

// ---------------------------------------------------------------------------
// Episodic depot manifest (.toml / .ron / auto-derived)
// ---------------------------------------------------------------------------

/// Declarative episodic depot manifest loaded from `data/manifests/<episode>.toml`
/// (or `.ron`) or auto-derived from a project directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DepotManifest {
    pub version: u32,
    pub name: String,
    /// Primary episode pack identifier (e.g. `"core"`, `"ep01"`..`"ep06"`).
    pub pack: String,
    /// Optional project-relative scenes included in this depot.
    pub scenes: Vec<String>,
    /// Optional project-relative include files or directory prefixes.
    pub include: Vec<String>,
    /// Optional exclude prefixes or `*.ext` patterns.
    pub exclude: Vec<String>,
    /// Optional explicit per-pack path lists (`"core" -> [...]`, `"ep01" -> [...]`).
    pub packs: BTreeMap<String, Vec<String>>,
}

impl Default for DepotManifest {
    fn default() -> Self {
        Self {
            version: DEPOT_MANIFEST_VERSION,
            name: String::new(),
            pack: "ep01".to_owned(),
            scenes: Vec::new(),
            include: Vec::new(),
            exclude: Vec::new(),
            packs: BTreeMap::new(),
        }
    }
}

impl DepotManifest {
    /// Validate manifest version and pack identifier invariants.
    ///
    /// # Errors
    /// Returns [`CliError`] if `version == 0` or `pack` is empty.
    pub fn validate(&self) -> Result<(), CliError> {
        if self.version == 0 {
            return Err(invalid_data("depot manifest version must be >= 1"));
        }
        if self.pack.trim().is_empty() {
            return Err(invalid_data("depot manifest pack must not be empty"));
        }
        Ok(())
    }

    /// Load a depot manifest from a `.toml` or `.ron` file.
    ///
    /// # Errors
    /// Returns [`CliError`] on I/O, parse, or validation errors.
    pub fn load(path: &Path) -> Result<Self, CliError> {
        let raw = fs::read_to_string(path)?;
        let is_ron = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("ron"));
        if is_ron {
            Self::from_ron(&raw)
        } else {
            Self::from_toml(&raw)
        }
    }

    /// Parse a depot manifest from RON text.
    ///
    /// # Errors
    /// Returns [`CliError`] on parse or validation failure.
    pub fn from_ron(source: &str) -> Result<Self, CliError> {
        let options = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
        let mut parsed: Self = options.from_str(source)?;
        parsed.pack = parsed.pack.trim().to_ascii_lowercase();
        parsed.validate()?;
        Ok(parsed)
    }

    /// Parse a depot manifest from TOML text without external TOML crate dependencies.
    ///
    /// Supports top-level keys (`version`, `name`, `pack`, `scenes`, `include`, `exclude`),
    /// multi-line string arrays, `#` comments, and `[packs.<pack_id>]` sections (`include = [...]`
    /// or `files = [...]`).
    ///
    /// # Errors
    /// Returns [`CliError`] on malformed TOML or validation failure.
    pub fn from_toml(source: &str) -> Result<Self, CliError> {
        let mut manifest = Self::default();
        let mut section: Option<String> = None;
        let statements = collect_toml_statements(source)?;

        for (line_no, stmt) in statements {
            if let Some(header) = stmt.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                let name = header.trim().trim_matches('[').trim_matches(']').trim();
                if name.is_empty() {
                    return Err(invalid_data(format!(
                        "line {line_no}: empty TOML section header"
                    )));
                }
                section = Some(name.to_owned());
                continue;
            }
            let Some((raw_key, raw_val)) = stmt.split_once('=') else {
                return Err(invalid_data(format!(
                    "line {line_no}: expected key = value in depot manifest TOML"
                )));
            };
            let key = raw_key.trim().trim_matches('"').trim_matches('\'');
            let val = raw_val.trim();

            if let Some(sec) = section.as_deref() {
                if let Some(pack_id) = sec.strip_prefix("packs.") {
                    let norm_pack = pack_id.trim().to_ascii_lowercase();
                    if matches!(key, "include" | "files" | "paths" | "scenes") {
                        let list = parse_toml_string_array(val, line_no)?;
                        manifest.packs.entry(norm_pack).or_default().extend(list);
                    }
                    continue;
                }
                if sec != "depot" && sec != "manifest" {
                    continue;
                }
            }

            match key {
                "version" => {
                    manifest.version = val.parse::<u32>().map_err(|_| {
                        invalid_data(format!("line {line_no}: invalid version {val:?}"))
                    })?;
                }
                "name" => manifest.name = parse_toml_string(val, line_no)?,
                "pack" | "episode" | "pack_id" => {
                    manifest.pack = parse_toml_string(val, line_no)?.trim().to_ascii_lowercase();
                }
                "scenes" => manifest.scenes = parse_toml_string_array(val, line_no)?,
                "include" | "files" => manifest.include = parse_toml_string_array(val, line_no)?,
                "exclude" => manifest.exclude = parse_toml_string_array(val, line_no)?,
                _ => {}
            }
        }

        manifest.validate()?;
        Ok(manifest)
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_double {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '#' && !in_double && !in_single {
            return &line[..idx];
        }
    }
    line
}

fn bracket_balance(text: &str) -> i32 {
    let mut depth = 0i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_double {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if !in_double && !in_single {
            if ch == '[' {
                depth += 1;
            } else if ch == ']' {
                depth -= 1;
            }
        }
    }
    depth
}

fn collect_toml_statements(source: &str) -> Result<Vec<(usize, String)>, CliError> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut start_line = 0usize;
    let mut open_depth = 0i32;

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let cleaned = strip_toml_comment(raw_line).trim();
        if cleaned.is_empty() {
            continue;
        }
        if current.is_empty() {
            start_line = line_no;
            current.push_str(cleaned);
        } else {
            current.push(' ');
            current.push_str(cleaned);
        }
        open_depth += bracket_balance(cleaned);
        if open_depth < 0 {
            return Err(invalid_data(format!(
                "line {line_no}: unexpected closing ']'"
            )));
        }
        if open_depth == 0 {
            statements.push((start_line, std::mem::take(&mut current)));
        }
    }

    if !current.is_empty() {
        return Err(invalid_data(format!(
            "line {start_line}: unclosed '[' in depot manifest TOML"
        )));
    }
    Ok(statements)
}

fn parse_toml_string(raw: &str, line_no: usize) -> Result<String, CliError> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => {
                        return Err(invalid_data(format!(
                            "line {line_no}: trailing backslash in string"
                        )));
                    }
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }
    if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
    {
        return Ok(inner.to_owned());
    }
    Err(invalid_data(format!(
        "line {line_no}: expected quoted TOML string, got {trimmed:?}"
    )))
}

fn parse_toml_string_array(raw: &str, line_no: usize) -> Result<Vec<String>, CliError> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| invalid_data(format!("line {line_no}: expected TOML array [...]")))?;
    let mut items = Vec::new();
    let mut token = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for ch in inner.chars() {
        if escaped {
            token.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && in_double {
            token.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            token.push(ch);
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
            token.push(ch);
        } else if ch == ',' && !in_double && !in_single {
            let part = token.trim();
            if !part.is_empty() {
                items.push(parse_toml_string(part, line_no)?);
            }
            token.clear();
        } else {
            token.push(ch);
        }
    }
    let tail = token.trim();
    if !tail.is_empty() {
        items.push(parse_toml_string(tail, line_no)?);
    }
    Ok(items)
}

// ---------------------------------------------------------------------------
// Depot packing (`ferrix pack`)
// ---------------------------------------------------------------------------

/// Options controlling [`pack_depot`].
#[derive(Clone, Debug)]
pub struct DepotPackOptions {
    pub project_dir: PathBuf,
    /// Optional explicit `.toml` or `.ron` depot manifest; auto-derived if `None`.
    pub manifest: Option<PathBuf>,
    /// Optional cook target (`windows-rt`, `linux-rt`, `macos`, `steamdeck`, `ios`, `android`).
    pub target: Option<CookTarget>,
    /// Output directory where `core.pak` and episode `.pak` archives are written.
    pub out_dir: PathBuf,
    /// When `true`, packages strictly `core.pak` + `ep01.pak` and enforces Demo spoiler guards.
    pub demo: bool,
}

/// Summary returned by [`pack_depot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepotPackReport {
    pub project_dir: String,
    pub out_dir: String,
    pub target: Option<String>,
    pub demo: bool,
    pub manifest_source: String,
    pub total_entries: usize,
    pub stripped_rt_only: usize,
    pub paks: Vec<PakWriteReport>,
}

/// Pack a project into seekable, Zstd-compressed `.pak` depots (`core.pak` + episode `.pak`s,
/// or strictly `core.pak` + `ep01.pak` when `options.demo == true`).
///
/// # Errors
/// Returns [`CliError`] if the project/manifest is missing, a Demo spoiler leak is detected,
/// an asset violates portability/raw-`.blend` rules, or writing `.pak` files fails.
pub fn pack_depot(options: &DepotPackOptions) -> Result<DepotPackReport, CliError> {
    if !options.project_dir.exists() {
        return Err(not_found(format!(
            "project directory not found: {}",
            options.project_dir.display()
        )));
    }

    let (manifest, manifest_source) = match &options.manifest {
        Some(path) => {
            let resolved = if path.is_absolute() {
                path.clone()
            } else {
                options.project_dir.join(path)
            };
            (
                DepotManifest::load(&resolved)?,
                normalize_rel(&options.project_dir, &resolved),
            )
        }
        None => (
            DepotManifest {
                name: options
                    .project_dir
                    .file_name()
                    .map_or_else(|| "ferrix".to_owned(), |s| s.to_string_lossy().into_owned()),
                ..DepotManifest::default()
            },
            "auto-derived".to_owned(),
        ),
    };

    if options.demo && is_post_demo_episode(&manifest.pack) {
        return Err(CliError::Storage(StorageError::SpoilerLeak {
            pack_id: "demo".to_owned(),
            asset_path: manifest_source,
            asset_pack: manifest.pack,
        }));
    }

    let fallback_tier = options.target.is_some_and(CookTarget::is_fallback_tier);
    let mut staged_by_pack: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut stripped_rt_only = 0usize;

    if manifest.packs.is_empty() {
        collect_auto_or_flat_packs(
            &options.project_dir,
            &manifest,
            options.manifest.is_some(),
            options.demo,
            fallback_tier,
            &mut staged_by_pack,
            &mut stripped_rt_only,
        )?;
    } else {
        collect_explicit_packs(
            &options.project_dir,
            &manifest,
            options.demo,
            fallback_tier,
            &mut staged_by_pack,
            &mut stripped_rt_only,
        )?;
    }

    // Verify scenes staged into `core` / `ep01` (or any pack when `demo == true`) do not
    // reference `PackId::Ep02..=Ep06` entities or post-demo asset paths.
    verify_staged_scenes_for_spoilers(&options.project_dir, &staged_by_pack, options.demo)?;

    fs::create_dir_all(&options.out_dir)?;
    let target_slug = options.target.map(|t| t.slug().to_owned());
    let mut paks = Vec::new();
    let mut total_entries = 0usize;

    for (pack_id, files) in &staged_by_pack {
        if options.demo && is_post_demo_episode(pack_id) {
            continue;
        }
        if files.is_empty() {
            continue;
        }
        let mut builder = PakBuilder::new(pack_id)
            .with_demo_guard(options.demo)
            .with_target(target_slug.clone());
        for (rel_path, quality_tier) in files {
            let disk_path = options.project_dir.join(rel_path);
            builder.add_file(rel_path, &disk_path, pack_id, quality_tier)?;
        }
        let pak_path = options.out_dir.join(format!("{pack_id}.pak"));
        let report = builder.write_to(&pak_path)?;
        total_entries += report.entry_count;
        paks.push(report);
    }

    Ok(DepotPackReport {
        project_dir: options.project_dir.display().to_string(),
        out_dir: options.out_dir.display().to_string(),
        target: target_slug,
        demo: options.demo,
        manifest_source,
        total_entries,
        stripped_rt_only,
        paks,
    })
}

fn collect_explicit_packs(
    project_dir: &Path,
    manifest: &DepotManifest,
    demo: bool,
    fallback_tier: bool,
    staged: &mut BTreeMap<String, BTreeMap<String, String>>,
    stripped_rt_only: &mut usize,
) -> Result<(), CliError> {
    for (pack_id, entries) in &manifest.packs {
        let norm_pack = pack_id.trim().to_ascii_lowercase();
        if demo && is_post_demo_episode(&norm_pack) {
            return Err(CliError::Storage(StorageError::SpoilerLeak {
                pack_id: "demo".to_owned(),
                asset_path: format!("packs.{norm_pack}"),
                asset_pack: norm_pack,
            }));
        }
        for spec in entries {
            let expanded = expand_manifest_entry(project_dir, spec, &manifest.exclude)?;
            for rel in expanded {
                let tier = infer_asset_quality_tier(&rel);
                if fallback_tier && tier == "rt_only" {
                    *stripped_rt_only += 1;
                    continue;
                }
                staged
                    .entry(norm_pack.clone())
                    .or_default()
                    .insert(rel, tier.to_owned());
            }
        }
    }
    Ok(())
}

fn collect_auto_or_flat_packs(
    project_dir: &Path,
    manifest: &DepotManifest,
    has_explicit_manifest: bool,
    demo: bool,
    fallback_tier: bool,
    staged: &mut BTreeMap<String, BTreeMap<String, String>>,
    stripped_rt_only: &mut usize,
) -> Result<(), CliError> {
    let mut rel_files = BTreeSet::new();
    let has_explicit_paths = !manifest.scenes.is_empty() || !manifest.include.is_empty();

    if has_explicit_paths {
        for spec in manifest.scenes.iter().chain(manifest.include.iter()) {
            for rel in expand_manifest_entry(project_dir, spec, &manifest.exclude)? {
                rel_files.insert(rel);
            }
        }
    } else {
        collect_packable_project_files(
            project_dir,
            project_dir,
            &manifest.exclude,
            &mut rel_files,
        )?;
    }

    let scene_hints = extract_scene_asset_hints(project_dir, &rel_files);

    for rel in rel_files {
        let quality_tier = scene_hints
            .quality_tiers
            .get(&rel)
            .copied()
            .unwrap_or_else(|| infer_asset_quality_tier(&rel));

        if fallback_tier && quality_tier == "rt_only" {
            *stripped_rt_only += 1;
            continue;
        }

        let pack_id = classify_file_pack(&rel, &manifest.pack, &scene_hints.pack_overrides);
        if demo && is_post_demo_episode(&pack_id) {
            if has_explicit_manifest {
                return Err(CliError::Storage(StorageError::SpoilerLeak {
                    pack_id: "demo".to_owned(),
                    asset_path: rel,
                    asset_pack: pack_id,
                }));
            }
            // In auto-derived demo mode, skip standalone post-demo episode files so only
            // `core.pak` + `ep01.pak` are built (scenes referencing them are caught below).
            continue;
        }

        staged
            .entry(pack_id)
            .or_default()
            .insert(rel, quality_tier.to_owned());
    }
    Ok(())
}

fn expand_manifest_entry(
    project_dir: &Path,
    spec: &str,
    excludes: &[String],
) -> Result<Vec<String>, CliError> {
    let normalized = spec.trim().replace('\\', "/");
    let clean = normalized.trim_start_matches("./").trim_end_matches('/');
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    let abs = project_dir.join(clean);
    if !abs.exists() {
        return Err(not_found(format!(
            "depot manifest entry not found: {clean}"
        )));
    }
    let mut out = Vec::new();
    if abs.is_file() {
        if !matches_any_exclude(clean, excludes) {
            out.push(clean.to_owned());
        }
    } else if abs.is_dir() {
        let mut set = BTreeSet::new();
        collect_dir_files_filtered(project_dir, &abs, excludes, &mut set)?;
        out.extend(set);
    }
    Ok(out)
}

fn collect_dir_files_filtered(
    root: &Path,
    dir: &Path,
    excludes: &[String],
    out: &mut BTreeSet<String>,
) -> Result<(), CliError> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let norm = rel.to_string_lossy().replace('\\', "/");
        if matches_any_exclude(&norm, excludes) {
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_dir_files_filtered(root, &path, excludes, out)?;
        } else if ft.is_file() {
            out.insert(norm);
        }
    }
    Ok(())
}

fn collect_packable_project_files(
    root: &Path,
    dir: &Path,
    excludes: &[String],
    out: &mut BTreeSet<String>,
) -> Result<(), CliError> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let norm = rel.to_string_lossy().replace('\\', "/");
        if is_depot_excluded_path(rel) || matches_any_exclude(&norm, excludes) {
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_packable_project_files(root, &path, excludes, out)?;
        } else if ft.is_file() && is_packable_project_file(&norm) {
            out.insert(norm);
        }
    }
    Ok(())
}

fn is_depot_excluded_path(rel: &Path) -> bool {
    if is_excluded_path(rel) {
        return true;
    }
    for comp in rel.components() {
        let name = comp.as_os_str().to_string_lossy();
        if matches!(name.as_ref(), "dist" | "exports" | "schemas") {
            return true;
        }
    }
    false
}

fn is_packable_project_file(norm: &str) -> bool {
    norm == "assets.lock"
        || norm == ".ferrix/project.ron"
        || norm == ".ferrix/sandbox.ron"
        || norm == ".ferrix/hud.ron"
        || norm == ".ferrix/hud.json"
        || norm.starts_with("scenes/")
        || norm.starts_with("assets/")
        || norm.starts_with("scripts/")
        || norm.starts_with("prefabs/")
        || norm.starts_with("data/dialogue/")
}

fn matches_any_exclude(norm: &str, patterns: &[String]) -> bool {
    for pat in patterns {
        let clean = pat.trim().replace('\\', "/");
        let clean = clean.trim_start_matches("./");
        if clean.is_empty() {
            continue;
        }
        if let Some(ext) = clean.strip_prefix("*.") {
            if Path::new(norm)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
            {
                return true;
            }
        } else {
            let trimmed = clean.trim_end_matches('/');
            if norm == trimmed
                || norm
                    .strip_prefix(trimmed)
                    .is_some_and(|rest| rest.starts_with('/'))
            {
                return true;
            }
        }
    }
    false
}

fn classify_file_pack(
    rel: &str,
    default_episode: &str,
    pack_overrides: &BTreeMap<String, String>,
) -> String {
    if let Some(ep) = path_episode_token(rel) {
        return ep.to_owned();
    }
    if let Some(pack) = pack_overrides.get(rel) {
        return pack.clone();
    }
    if rel.starts_with("scenes/") || rel == ".ferrix/sandbox.ron" {
        return default_episode.to_owned();
    }
    "core".to_owned()
}

fn path_episode_token(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    for segment in lower.split(['/', '\\', '_', '-', '.']) {
        match segment {
            "ep01" => return Some("ep01"),
            "ep02" => return Some("ep02"),
            "ep03" => return Some("ep03"),
            "ep04" => return Some("ep04"),
            "ep05" => return Some("ep05"),
            "ep06" => return Some("ep06"),
            _ => {}
        }
    }
    None
}

fn infer_asset_quality_tier(rel: &str) -> &'static str {
    if is_rt_only_path(rel) {
        "rt_only"
    } else if rel.to_ascii_lowercase().contains("fallback")
        || rel.to_ascii_lowercase().contains("baked")
    {
        "fallback_baked"
    } else {
        "all"
    }
}

#[derive(Default)]
struct SceneAssetHints {
    pack_overrides: BTreeMap<String, String>,
    quality_tiers: BTreeMap<String, &'static str>,
}

fn extract_scene_asset_hints(project_dir: &Path, rel_files: &BTreeSet<String>) -> SceneAssetHints {
    let mut hints = SceneAssetHints::default();
    for rel in rel_files {
        if !is_scene_file_rel(rel) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(project_dir.join(rel)) else {
            continue;
        };
        let Ok(doc) = parse_raw_scene(&raw) else {
            continue;
        };
        for entity in &doc.entities {
            let parsed = inspect_entity_components(entity);
            let pack_str = parsed.pack.map(pack_id_slug);
            let tier_str = parsed.quality_tier.map(quality_tier_slug);
            for asset_rel in parsed.referenced_paths() {
                if let Some(p) = pack_str {
                    hints
                        .pack_overrides
                        .entry(asset_rel.clone())
                        .or_insert_with(|| p.to_owned());
                }
                if let Some(t) = tier_str {
                    hints.quality_tiers.entry(asset_rel).or_insert(t);
                }
            }
        }
    }
    hints
}

fn verify_staged_scenes_for_spoilers(
    project_dir: &Path,
    staged: &BTreeMap<String, BTreeMap<String, String>>,
    demo: bool,
) -> Result<(), CliError> {
    for (pack_id, files) in staged {
        let enforce = demo || matches!(pack_id.as_str(), "core" | "ep01");
        if !enforce {
            continue;
        }
        for rel in files.keys() {
            if !is_scene_file_rel(rel) {
                continue;
            }
            let raw = fs::read_to_string(project_dir.join(rel))?;
            let doc = parse_raw_scene(&raw).map_err(|e| invalid_data(format!("{rel}: {e}")))?;
            for entity in &doc.entities {
                let parsed = inspect_entity_components(entity);
                if let Some(pack) = parsed.pack {
                    if is_spoiler_pack(pack) {
                        return Err(CliError::Storage(StorageError::SpoilerLeak {
                            pack_id: pack_id.clone(),
                            asset_path: format!("{rel}#SceneId({})", entity.id),
                            asset_pack: pack_id_slug(pack).to_owned(),
                        }));
                    }
                }
                for path in parsed.referenced_paths() {
                    if let Some(ep) = path_contains_spoiler_episode(&path) {
                        return Err(CliError::Storage(StorageError::SpoilerLeak {
                            pack_id: pack_id.clone(),
                            asset_path: path,
                            asset_pack: ep.to_owned(),
                        }));
                    }
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Strict 3-gate release validator (`ferrix check --strict`)
// ---------------------------------------------------------------------------

/// Release validation gate classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationGate {
    SpoilerLeak,
    ReferenceIntegrity,
    Portability,
}

impl ValidationGate {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SpoilerLeak => "spoiler_leak",
            Self::ReferenceIntegrity => "reference_integrity",
            Self::Portability => "portability",
        }
    }
}

/// Severity of an individual release validation finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Error,
    Warning,
}

/// One diagnostic reported by [`validate_project_strict`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationFinding {
    pub gate: ValidationGate,
    pub severity: FindingSeverity,
    pub path_or_id: String,
    pub message: String,
}

/// Structured report returned by [`validate_project_strict`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrictCheckReport {
    pub ok: bool,
    pub demo: bool,
    pub target: Option<String>,
    pub scenes_checked: usize,
    pub error_count: usize,
    pub warning_count: usize,
    pub findings: Vec<ValidationFinding>,
}

impl StrictCheckReport {
    /// Push a finding and update aggregate counts and `ok`.
    pub fn push(&mut self, finding: ValidationFinding) {
        match finding.severity {
            FindingSeverity::Error => {
                self.error_count += 1;
                self.ok = false;
            }
            FindingSeverity::Warning => {
                self.warning_count += 1;
            }
        }
        self.findings.push(finding);
    }
}

/// Run all 3 Phase 5 strict release validation gates against `project_dir`:
/// 1. **Spoiler-Leak Gate** (`core.pak`, `ep01.pak`, `--demo` vs `ep02`..`ep06`)
/// 2. **Reference Integrity Gate** (unique `SceneId`s, `.fx`, `.mat.ron`, `.glb`, audio cues, `SpawnPoint`s)
/// 3. **Portability Gate** (lowercase ASCII asset paths, no `.blend` in `dist/`/`exports/`, `FallbackBaked` coverage)
#[must_use]
pub fn validate_project_strict(
    project_dir: &Path,
    scene: Option<&Path>,
    demo_mode: bool,
    target: Option<CookTarget>,
) -> StrictCheckReport {
    let mut report = StrictCheckReport {
        ok: true,
        demo: demo_mode,
        target: target.map(|t| t.slug().to_owned()),
        scenes_checked: 0,
        error_count: 0,
        warning_count: 0,
        findings: Vec::new(),
    };

    if !project_dir.is_dir() {
        report.push(ValidationFinding {
            gate: ValidationGate::ReferenceIntegrity,
            severity: FindingSeverity::Error,
            path_or_id: project_dir.display().to_string(),
            message: "project directory does not exist".to_owned(),
        });
        return report;
    }

    let scene_paths = collect_scenes_to_validate(project_dir, scene, &mut report);
    let audio_index = index_project_audio(project_dir);
    let dialogue_cues = index_dialogue_table_cues(project_dir);

    for scene_path in &scene_paths {
        report.scenes_checked += 1;
        validate_single_scene(
            project_dir,
            scene_path,
            demo_mode,
            target,
            &audio_index,
            &dialogue_cues,
            &mut report,
        );
    }

    check_project_spoiler_gate(project_dir, demo_mode, &mut report);
    check_project_portability_gate(project_dir, &mut report);

    report
}

fn collect_scenes_to_validate(
    project_dir: &Path,
    explicit_scene: Option<&Path>,
    report: &mut StrictCheckReport,
) -> Vec<PathBuf> {
    if let Some(s) = explicit_scene {
        let abs = if s.is_absolute() {
            s.to_path_buf()
        } else {
            project_dir.join(s)
        };
        if !abs.is_file() {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: normalize_rel(project_dir, &abs),
                message: "specified scene file does not exist".to_owned(),
            });
            return Vec::new();
        }
        return vec![abs];
    }

    let mut scenes = BTreeSet::new();
    let scenes_dir = project_dir.join("scenes");
    if scenes_dir.is_dir() {
        collect_scene_ron_recursive(&scenes_dir, &mut scenes);
    }
    if scenes.is_empty() {
        let fallback = resolve_main_scene(project_dir);
        if fallback.is_file() {
            scenes.insert(fallback);
        }
    }
    scenes.into_iter().collect()
}

fn collect_scene_ron_recursive(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_scene_ron_recursive(&path, out);
        } else if path.is_file() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let is_ron = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("ron"));
            if is_ron && !name.to_ascii_lowercase().ends_with(".overrides.ron") {
                out.insert(path);
            }
        }
    }
}

fn load_scene_for_validation(
    scene_path: &Path,
    scene_rel: &str,
    report: &mut StrictCheckReport,
) -> Option<RawSceneDocument> {
    let raw = match fs::read_to_string(scene_path) {
        Ok(text) => text,
        Err(err) => {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: scene_rel.to_owned(),
                message: format!("failed to read scene: {err}"),
            });
            return None;
        }
    };
    match parse_raw_scene(&raw) {
        Ok(parsed) => Some(parsed),
        Err(err) => {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: scene_rel.to_owned(),
                message: format!("invalid scene RON: {err}"),
            });
            None
        }
    }
}

fn validate_single_scene(
    project_dir: &Path,
    scene_path: &Path,
    demo_mode: bool,
    target: Option<CookTarget>,
    audio_index: &[PathBuf],
    dialogue_cues: &BTreeMap<String, String>,
    report: &mut StrictCheckReport,
) {
    let scene_rel = normalize_rel(project_dir, scene_path);
    let scene_is_demo_scope = demo_mode
        || matches!(path_episode_token(&scene_rel), Some("ep01"))
        || path_episode_token(&scene_rel).is_none();

    if demo_mode {
        if let Some(ep) = path_contains_spoiler_episode(&scene_rel) {
            report.push(ValidationFinding {
                gate: ValidationGate::SpoilerLeak,
                severity: FindingSeverity::Error,
                path_or_id: scene_rel.clone(),
                message: format!("demo check forbids post-demo scene tagged {ep}"),
            });
        }
    }

    let Some(doc) = load_scene_for_validation(scene_path, &scene_rel, report) else {
        return;
    };

    let mut seen_ids = BTreeSet::new();
    let mut rt_only_entities = Vec::new();
    let mut fallback_baked_count = 0usize;
    let mut pending_parents: Vec<(u64, u64)> = Vec::new();

    for entity in &doc.entities {
        let entity_ref = format!("{scene_rel}#SceneId({})", entity.id);
        if entity.id == 0 {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: entity_ref.clone(),
                message: "SceneId(0) is invalid; persistent IDs must be positive".to_owned(),
            });
        } else if !seen_ids.insert(entity.id) {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: entity_ref.clone(),
                message: format!("duplicate SceneId({}) in {scene_rel}", entity.id),
            });
        }

        let parsed = inspect_entity_components(entity);
        if let Some(parent_id) = parsed.parent_id {
            pending_parents.push((entity.id, parent_id));
        }
        validate_entity_components(
            project_dir,
            &entity_ref,
            &parsed,
            demo_mode,
            scene_is_demo_scope,
            audio_index,
            dialogue_cues,
            report,
        );

        match parsed.quality_tier {
            Some(QualityTier::RtOnly) => rt_only_entities.push(entity.id),
            Some(QualityTier::FallbackBaked) => fallback_baked_count += 1,
            Some(QualityTier::All) | None => {}
        }
    }

    for (child_id, parent_id) in pending_parents {
        if !seen_ids.contains(&parent_id) {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: format!("{scene_rel}#SceneId({child_id})"),
                message: format!("ferrix.parent references missing SceneId({parent_id})"),
            });
        }
    }

    // Check optional sidecar `.overrides.ron` for validity and orphan IDs.
    validate_scene_sidecar(project_dir, scene_path, &scene_rel, &seen_ids, report);

    // Gate 3 (Portability): fallback tier target must have FallbackBaked coverage when RtOnly
    // entities are present in the scene.
    if let Some(cook_target) = target {
        if cook_target.is_fallback_tier()
            && !rt_only_entities.is_empty()
            && fallback_baked_count == 0
        {
            report.push(ValidationFinding {
                gate: ValidationGate::Portability,
                severity: FindingSeverity::Error,
                path_or_id: scene_rel,
                message: format!(
                    "target {:?} requires FallbackBaked coverage when {} RtOnly entity/entities are authored (found 0 FallbackBaked)",
                    cook_target.slug(),
                    rt_only_entities.len()
                ),
            });
        }
    }
}

fn validate_scene_sidecar(
    project_dir: &Path,
    scene_path: &Path,
    scene_rel: &str,
    seen_ids: &BTreeSet<u64>,
    report: &mut StrictCheckReport,
) {
    let sidecar = overrides_path_for_scene(scene_path);
    if !sidecar.is_file() {
        return;
    }
    let sidecar_rel = normalize_rel(project_dir, &sidecar);
    match SceneOverrides::load(&sidecar) {
        Ok(overrides) => {
            for &oid in overrides.entities.keys() {
                if !seen_ids.contains(&oid) {
                    report.push(ValidationFinding {
                        gate: ValidationGate::ReferenceIntegrity,
                        severity: FindingSeverity::Warning,
                        path_or_id: format!("{sidecar_rel}#SceneId({oid})"),
                        message: format!(
                            "override references orphan SceneId({oid}) absent from {scene_rel}"
                        ),
                    });
                }
            }
        }
        Err(err) => {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: sidecar_rel,
                message: format!("invalid scene overrides RON: {err}"),
            });
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn validate_entity_components(
    project_dir: &Path,
    entity_ref: &str,
    parsed: &ParsedEntityComponents,
    demo_mode: bool,
    scene_is_demo_scope: bool,
    audio_index: &[PathBuf],
    dialogue_cues: &BTreeMap<String, String>,
    report: &mut StrictCheckReport,
) {
    for err in &parsed.parse_errors {
        report.push(ValidationFinding {
            gate: ValidationGate::ReferenceIntegrity,
            severity: FindingSeverity::Error,
            path_or_id: entity_ref.to_owned(),
            message: err.clone(),
        });
    }

    // Gate 1: Spoiler-Leak checks on entity pack tag and referenced paths.
    let entity_is_core_or_ep01 = matches!(parsed.pack, Some(PackId::Core | PackId::Ep01));
    if let Some(pack) = parsed.pack {
        if (demo_mode || scene_is_demo_scope) && is_spoiler_pack(pack) {
            report.push(ValidationFinding {
                gate: ValidationGate::SpoilerLeak,
                severity: FindingSeverity::Error,
                path_or_id: entity_ref.to_owned(),
                message: format!(
                    "entity tagged ferrix.pack {:?} leaks post-demo episode content",
                    pack_id_slug(pack)
                ),
            });
        }
    }

    for asset_path in parsed.referenced_paths() {
        if (demo_mode || entity_is_core_or_ep01)
            && path_contains_spoiler_episode(&asset_path).is_some()
        {
            let ep = path_contains_spoiler_episode(&asset_path).unwrap_or("ep02+");
            report.push(ValidationFinding {
                gate: ValidationGate::SpoilerLeak,
                severity: FindingSeverity::Error,
                path_or_id: asset_path.clone(),
                message: format!("{entity_ref} references post-demo {ep} asset {asset_path:?}"),
            });
        }
        if let Err(err) = validate_portable_rel_path(&asset_path) {
            report.push(ValidationFinding {
                gate: ValidationGate::Portability,
                severity: FindingSeverity::Error,
                path_or_id: asset_path,
                message: format!("{entity_ref} references non-portable path: {err}"),
            });
        }
    }

    // Gate 2: Reference Integrity checks.
    if let Some(trigger) = &parsed.trigger {
        let hook = trigger.script_hook.trim();
        if !hook.is_empty() && !resolve_safe_project_file(project_dir, hook) {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: format!("{entity_ref}:{hook}"),
                message: format!("TriggerVolume::script_hook file not found: {hook:?}"),
            });
        }
    }

    if let Some(script) = &parsed.script {
        let file = script.file.trim();
        if !file.is_empty() && !resolve_safe_project_file(project_dir, file) {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: format!("{entity_ref}:{file}"),
                message: format!("Script::file not found: {file:?}"),
            });
        }
    }

    if let Some(materials) = &parsed.materials {
        if let Some(primary) = materials
            .primary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !resolve_safe_project_file(project_dir, primary) {
                report.push(ValidationFinding {
                    gate: ValidationGate::ReferenceIntegrity,
                    severity: FindingSeverity::Error,
                    path_or_id: format!("{entity_ref}:{primary}"),
                    message: format!("MaterialSlots primary file not found: {primary:?}"),
                });
            }
        }
        for (&slot_idx, slot_path) in &materials.slots {
            let trimmed = slot_path.trim();
            if !trimmed.is_empty() && !resolve_safe_project_file(project_dir, trimmed) {
                report.push(ValidationFinding {
                    gate: ValidationGate::ReferenceIntegrity,
                    severity: FindingSeverity::Error,
                    path_or_id: format!("{entity_ref}:{trimmed}"),
                    message: format!("MaterialSlots[{slot_idx}] file not found: {trimmed:?}"),
                });
            }
        }
    }

    if let Some(mesh) = &parsed.mesh {
        let file = mesh.file.trim();
        if file.is_empty() || !resolve_safe_project_file(project_dir, file) {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: format!("{entity_ref}:{file}"),
                message: format!("MeshAsset .glb file not found: {file:?}"),
            });
        }
    }

    if let Some(emitter) = &parsed.audio_emitter {
        let file = emitter.file.trim();
        if !file.is_empty() && !resolve_safe_project_file(project_dir, file) {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: format!("{entity_ref}:{file}"),
                message: format!("Audio Emitter file not found: {file:?}"),
            });
        }
    }

    if let Some(marker) = &parsed.audio_marker {
        let cue = marker.cue_id.trim();
        if !cue.is_empty()
            && !resolve_audio_marker_cue(project_dir, cue, audio_index, dialogue_cues)
        {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: format!("{entity_ref}:{cue}"),
                message: format!(
                    "AudioMarker cue_id {cue:?} did not resolve under assets/audio/ or data/dialogue/"
                ),
            });
        }
    }

    if let Some(spawn) = &parsed.spawn {
        if spawn.id.trim().is_empty() {
            report.push(ValidationFinding {
                gate: ValidationGate::ReferenceIntegrity,
                severity: FindingSeverity::Error,
                path_or_id: entity_ref.to_owned(),
                message: "SpawnPoint must have a non-empty id".to_owned(),
            });
        }
    }
}

fn check_project_spoiler_gate(project_dir: &Path, demo_mode: bool, report: &mut StrictCheckReport) {
    // 1. Inspect any existing `.pak` files under `dist/` and `exports/`.
    for out_root_name in ["dist", "exports"] {
        let out_root = project_dir.join(out_root_name);
        if !out_root.is_dir() {
            continue;
        }
        let mut pak_files = Vec::new();
        collect_files_by_predicate(&out_root, &mut pak_files, &|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pak"))
        });
        for pak_path in pak_files {
            let rel = normalize_rel(project_dir, &pak_path);
            let stem = pak_path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();

            if demo_mode && is_post_demo_episode(&stem) {
                report.push(ValidationFinding {
                    gate: ValidationGate::SpoilerLeak,
                    severity: FindingSeverity::Error,
                    path_or_id: rel.clone(),
                    message: format!("demo build contains post-demo archive {rel:?}"),
                });
            }

            if demo_mode || matches!(stem.as_str(), "core" | "ep01") {
                match PakReader::open(&pak_path) {
                    Ok(reader) => {
                        for (entry_path, entry) in &reader.index().entries {
                            if is_post_demo_episode(&entry.pack)
                                || path_contains_spoiler_episode(entry_path).is_some()
                            {
                                report.push(ValidationFinding {
                                    gate: ValidationGate::SpoilerLeak,
                                    severity: FindingSeverity::Error,
                                    path_or_id: format!("{rel}::{entry_path}"),
                                    message: format!(
                                        "archive {rel:?} bundles post-demo spoiler asset {entry_path:?} (pack={:?})",
                                        entry.pack
                                    ),
                                });
                            }
                        }
                    }
                    Err(err) => {
                        report.push(ValidationFinding {
                            gate: ValidationGate::SpoilerLeak,
                            severity: FindingSeverity::Error,
                            path_or_id: rel,
                            message: format!("failed to inspect .pak archive: {err}"),
                        });
                    }
                }
            }
        }
    }

    // 2. When `--demo` is active, scan project asset/scene/script/prefab/dialogue files for any
    //    `ep02`..`ep06` paths.
    if demo_mode {
        for dir in discover_project_content_dirs(project_dir) {
            let mut files = Vec::new();
            collect_files_by_predicate(&dir, &mut files, &|_| true);
            for abs in files {
                let rel = normalize_rel(project_dir, &abs);
                if rel.starts_with("data/saves/") {
                    continue;
                }
                if let Some(ep) = path_contains_spoiler_episode(&rel) {
                    report.push(ValidationFinding {
                        gate: ValidationGate::SpoilerLeak,
                        severity: FindingSeverity::Error,
                        path_or_id: rel.clone(),
                        message: format!(
                            "demo check forbids asset/scene path tagged {ep}: {rel:?}"
                        ),
                    });
                }
            }
        }
    }
}

fn check_project_portability_gate(project_dir: &Path, report: &mut StrictCheckReport) {
    // 1. Validate lowercase ASCII relative paths across assets/scenes/scripts/prefabs/data.
    for dir in discover_project_content_dirs(project_dir) {
        let mut files = Vec::new();
        collect_files_by_predicate(&dir, &mut files, &|_| true);
        for abs in files {
            let file_name = abs.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            if file_name == ".DS_Store" {
                continue;
            }
            let rel = normalize_rel(project_dir, &abs);
            if let Err(err) = validate_portable_rel_path(&rel) {
                report.push(ValidationFinding {
                    gate: ValidationGate::Portability,
                    severity: FindingSeverity::Error,
                    path_or_id: rel,
                    message: format!("non-portable relative asset path: {err}"),
                });
            }
        }
    }

    // 2. Reject raw `.blend` / `.blend1` files under `dist/` or `exports/`.
    for out_name in ["dist", "exports"] {
        let out_dir = project_dir.join(out_name);
        if !out_dir.is_dir() {
            continue;
        }
        let mut blend_files = Vec::new();
        collect_files_by_predicate(&out_dir, &mut blend_files, &|p| {
            p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                let lower = e.to_ascii_lowercase();
                lower == "blend" || lower.starts_with("blend")
            })
        });
        for abs in blend_files {
            let rel = normalize_rel(project_dir, &abs);
            report.push(ValidationFinding {
                gate: ValidationGate::Portability,
                severity: FindingSeverity::Error,
                path_or_id: rel.clone(),
                message: format!(
                    "raw Blender project file must not exist under {out_name}/: {rel:?}"
                ),
            });
        }
    }
}

fn discover_project_content_dirs(project_dir: &Path) -> Vec<PathBuf> {
    let mut dirs = BTreeSet::new();
    if let Ok(entries) = fs::read_dir(project_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if CANONICAL_ASSET_DIRS.contains(&lower.as_str()) {
                dirs.insert(path);
            }
        }
    }
    dirs.into_iter().collect()
}

fn collect_files_by_predicate(dir: &Path, out: &mut Vec<PathBuf>, pred: &impl Fn(&Path) -> bool) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut sorted: Vec<_> = entries.flatten().collect();
    sorted.sort_by_key(fs::DirEntry::file_name);
    for entry in sorted {
        let path = entry.path();
        if path.is_dir() {
            collect_files_by_predicate(&path, out, pred);
        } else if path.is_file() && pred(&path) {
            out.push(path);
        }
    }
}

fn index_project_audio(project_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let audio_dir = project_dir.join("assets/audio");
    if audio_dir.is_dir() {
        collect_files_by_predicate(&audio_dir, &mut out, &|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        });
    }
    out
}

fn index_dialogue_table_cues(project_dir: &Path) -> BTreeMap<String, String> {
    let mut cues = BTreeMap::new();
    let dlg_dir = project_dir.join("data/dialogue");
    if !dlg_dir.is_dir() {
        return cues;
    }
    let mut ron_files = Vec::new();
    collect_files_by_predicate(&dlg_dir, &mut ron_files, &|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("ron"))
    });
    for path in ron_files {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(table) = crate::audio_sync::DialogueTable::from_ron(&raw) else {
            continue;
        };
        for line in table.lines {
            cues.insert(line.cue_id, line.audio_path);
        }
    }
    cues
}

fn resolve_audio_marker_cue(
    project_dir: &Path,
    cue_id: &str,
    audio_index: &[PathBuf],
    dialogue_cues: &BTreeMap<String, String>,
) -> bool {
    if resolve_safe_project_file(project_dir, cue_id) {
        return true;
    }
    if let Some(audio_path) = dialogue_cues.get(cue_id) {
        if resolve_safe_project_file(project_dir, audio_path) {
            return true;
        }
    }
    let audio_root = project_dir.join("assets/audio");
    if resolve_safe_project_file(&audio_root, cue_id) {
        return true;
    }
    for ext in AUDIO_EXTENSIONS {
        if resolve_safe_project_file(&audio_root, &format!("{cue_id}.{ext}")) {
            return true;
        }
    }
    audio_index.iter().any(|p| {
        p.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem == cue_id)
    })
}

fn resolve_safe_project_file(root: &Path, rel: &str) -> bool {
    let path = Path::new(rel);
    if path.is_absolute() {
        return false;
    }
    let safe = path
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    safe && root.join(path).is_file()
}

// ---------------------------------------------------------------------------
// Raw RON scene inspection (no direct ferrix_core dependency required)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RawSceneDocument {
    version: u32,
    #[allow(dead_code)]
    kind: SceneDocumentKind,
    #[serde(default)]
    entities: Vec<RawSceneRecord>,
}

#[derive(Deserialize)]
struct RawSceneRecord {
    id: u64,
    #[serde(default)]
    #[allow(dead_code)]
    name: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    transform: Option<Box<RawValue>>,
    #[serde(default)]
    components: Vec<RawSceneExtra>,
}

#[derive(Deserialize)]
struct RawSceneExtra {
    key: String,
    value: Box<RawValue>,
}

#[derive(Default)]
struct ParsedEntityComponents {
    pack: Option<PackId>,
    quality_tier: Option<QualityTier>,
    trigger: Option<TriggerVolume>,
    script: Option<Script>,
    materials: Option<MaterialSlots>,
    mesh: Option<MeshAssetSchema>,
    audio_marker: Option<AudioMarker>,
    audio_emitter: Option<RuntimeAudioEmitterSchema>,
    spawn: Option<SpawnPoint>,
    parent_id: Option<u64>,
    parse_errors: Vec<String>,
}

impl ParsedEntityComponents {
    fn referenced_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(m) = &self.mesh {
            if !m.file.trim().is_empty() {
                out.push(m.file.trim().to_owned());
            }
        }
        if let Some(s) = &self.script {
            if !s.file.trim().is_empty() {
                out.push(s.file.trim().to_owned());
            }
        }
        if let Some(t) = &self.trigger {
            if !t.script_hook.trim().is_empty() {
                out.push(t.script_hook.trim().to_owned());
            }
        }
        if let Some(mats) = &self.materials {
            if let Some(p) = &mats.primary {
                if !p.trim().is_empty() {
                    out.push(p.trim().to_owned());
                }
            }
            for p in mats.slots.values() {
                if !p.trim().is_empty() {
                    out.push(p.trim().to_owned());
                }
            }
        }
        if let Some(a) = &self.audio_emitter {
            if !a.file.trim().is_empty() {
                out.push(a.file.trim().to_owned());
            }
        }
        out
    }
}

fn parse_raw_scene(source: &str) -> Result<RawSceneDocument, String> {
    let options =
        ron::Options::default().with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
    let doc: RawSceneDocument = options
        .from_str(source)
        .map_err(|e| format!("RON parse failed: {e}"))?;
    if doc.version == 0 {
        return Err("scene version must be >= 1".to_owned());
    }
    Ok(doc)
}

fn decode_component<T: serde::de::DeserializeOwned>(raw: &RawValue) -> Result<T, String> {
    let options =
        ron::Options::default().with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
    options
        .from_str::<T>(raw.get_ron())
        .map_err(|e| e.to_string())
}

fn inspect_entity_components(record: &RawSceneRecord) -> ParsedEntityComponents {
    let mut parsed = ParsedEntityComponents::default();
    for extra in &record.components {
        match extra.key.as_str() {
            "ferrix.pack" => match decode_component::<PackId>(&extra.value) {
                Ok(v) => parsed.pack = Some(v),
                Err(e) => parsed
                    .parse_errors
                    .push(format!("invalid ferrix.pack: {e}")),
            },
            "ferrix.quality_tier" => match decode_component::<QualityTier>(&extra.value) {
                Ok(v) => parsed.quality_tier = Some(v),
                Err(e) => parsed
                    .parse_errors
                    .push(format!("invalid ferrix.quality_tier: {e}")),
            },
            "ferrix.trigger" => match decode_component::<TriggerVolume>(&extra.value) {
                Ok(v) => parsed.trigger = Some(v),
                Err(e) => parsed
                    .parse_errors
                    .push(format!("invalid ferrix.trigger: {e}")),
            },
            "ferrix.script" => match decode_component::<Script>(&extra.value) {
                Ok(v) => parsed.script = Some(v),
                Err(e) => parsed
                    .parse_errors
                    .push(format!("invalid ferrix.script: {e}")),
            },
            "ferrix.material" => match decode_component::<MaterialSlots>(&extra.value) {
                Ok(v) => parsed.materials = Some(v),
                Err(e) => parsed
                    .parse_errors
                    .push(format!("invalid ferrix.material: {e}")),
            },
            "ferrix.mesh" => match decode_component::<MeshAssetSchema>(&extra.value) {
                Ok(v) => parsed.mesh = Some(v),
                Err(e) => parsed
                    .parse_errors
                    .push(format!("invalid ferrix.mesh: {e}")),
            },
            "ferrix.audio_marker" => match decode_component::<AudioMarker>(&extra.value) {
                Ok(v) => parsed.audio_marker = Some(v),
                Err(e) => parsed
                    .parse_errors
                    .push(format!("invalid ferrix.audio_marker: {e}")),
            },
            "ferrix.audio" => match decode_component::<RuntimeAudioEmitterSchema>(&extra.value) {
                Ok(v) => parsed.audio_emitter = Some(v),
                Err(e) => parsed
                    .parse_errors
                    .push(format!("invalid ferrix.audio: {e}")),
            },
            "ferrix.spawn" => match decode_component::<SpawnPoint>(&extra.value) {
                Ok(v) => parsed.spawn = Some(v),
                Err(e) => parsed
                    .parse_errors
                    .push(format!("invalid ferrix.spawn: {e}")),
            },
            "ferrix.parent" => {
                if let Ok(pid) = decode_component::<u64>(&extra.value) {
                    parsed.parent_id = Some(pid);
                }
            }
            _ => {}
        }
    }
    parsed
}

const fn is_spoiler_pack(pack: PackId) -> bool {
    matches!(
        pack,
        PackId::Ep02 | PackId::Ep03 | PackId::Ep04 | PackId::Ep05 | PackId::Ep06
    )
}

const fn pack_id_slug(pack: PackId) -> &'static str {
    match pack {
        PackId::Core => "core",
        PackId::Ep01 => "ep01",
        PackId::Ep02 => "ep02",
        PackId::Ep03 => "ep03",
        PackId::Ep04 => "ep04",
        PackId::Ep05 => "ep05",
        PackId::Ep06 => "ep06",
    }
}

const fn quality_tier_slug(tier: QualityTier) -> &'static str {
    match tier {
        QualityTier::All => "all",
        QualityTier::RtOnly => "rt_only",
        QualityTier::FallbackBaked => "fallback_baked",
    }
}

fn is_scene_file_rel(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let is_ron = Path::new(&lower)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ron"));
    (lower.starts_with("scenes/") || lower == ".ferrix/sandbox.ron")
        && is_ron
        && !lower.ends_with(".overrides.ron")
}

fn normalize_rel(root: &Path, abs: &Path) -> String {
    abs.strip_prefix(root)
        .unwrap_or(abs)
        .to_string_lossy()
        .replace('\\', "/")
}

fn invalid_data(msg: impl Into<String>) -> CliError {
    CliError::Io(io::Error::new(io::ErrorKind::InvalidData, msg.into()))
}

fn not_found(msg: impl Into<String>) -> CliError {
    CliError::Io(io::Error::new(io::ErrorKind::NotFound, msg.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{ProjectTemplate, create_project};

    #[test]
    fn parses_toml_and_ron_depot_manifests() {
        let toml_src = r#"
# Episode 1 depot manifest
version = 1
name = "hintless-ep01"
pack = "ep01"
scenes = [
    "scenes/main.ron",
    "scenes/wilson_barn.ron",
]
exclude = ["*.blend", "*.blend1"]

[packs.core]
include = [".ferrix/project.ron", "assets/shared/"]

[packs.ep01]
include = ["scenes/main.ron", "assets/barn.glb"]
"#;
        let parsed = DepotManifest::from_toml(toml_src).unwrap();
        assert_eq!(parsed.version, 1);
        assert_eq!(parsed.name, "hintless-ep01");
        assert_eq!(parsed.pack, "ep01");
        assert_eq!(
            parsed.scenes,
            vec!["scenes/main.ron", "scenes/wilson_barn.ron"]
        );
        assert_eq!(parsed.exclude, vec!["*.blend", "*.blend1"]);
        assert_eq!(
            parsed.packs["core"],
            vec![".ferrix/project.ron", "assets/shared/"]
        );
        assert_eq!(
            parsed.packs["ep01"],
            vec!["scenes/main.ron", "assets/barn.glb"]
        );

        let ron_src = r#"(
            version: 1,
            name: "hintless-ron",
            pack: "ep01",
            scenes: ["scenes/main.ron"],
        )"#;
        let parsed_ron = DepotManifest::from_ron(ron_src).unwrap();
        assert_eq!(parsed_ron.name, "hintless-ron");
        assert_eq!(parsed_ron.scenes, vec!["scenes/main.ron"]);
    }

    #[test]
    fn pack_depot_builds_clean_demo_paks_and_reads_back_via_pak_reader() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("demo_game");
        create_project(&proj, "DemoGame", ProjectTemplate::Starter, "0.2.0").unwrap();
        fs::write(proj.join("assets/barn_wall.glb"), b"glb-barn-wall-bytes").unwrap();
        fs::write(proj.join("assets/barn_wall_rt_only.glb"), b"rt-only-detail").unwrap();

        let out_dir = tmp.path().join("dist/demo");
        let report = pack_depot(&DepotPackOptions {
            project_dir: proj.clone(),
            manifest: None,
            target: Some(CookTarget::SteamDeck),
            out_dir: out_dir.clone(),
            demo: true,
        })
        .unwrap();

        assert!(report.demo);
        assert_eq!(report.target.as_deref(), Some("steamdeck"));
        assert_eq!(report.stripped_rt_only, 1);

        let pack_ids: Vec<&str> = report.paks.iter().map(|p| p.pack_id.as_str()).collect();
        assert_eq!(pack_ids, vec!["core", "ep01"]);

        let mut core_reader = PakReader::open(&out_dir.join("core.pak")).unwrap();
        assert!(core_reader.verify_all().unwrap() >= 2);
        assert_eq!(
            core_reader.read_entry("assets/barn_wall.glb").unwrap(),
            b"glb-barn-wall-bytes"
        );
        assert!(
            core_reader
                .read_entry("assets/barn_wall_rt_only.glb")
                .is_err()
        );

        let mut ep01_reader = PakReader::open(&out_dir.join("ep01.pak")).unwrap();
        assert_eq!(ep01_reader.verify_all().unwrap(), 1);
        let scene_bytes = ep01_reader.read_entry("scenes/main.ron").unwrap();
        assert_eq!(scene_bytes, fs::read(proj.join("scenes/main.ron")).unwrap());
    }

    #[test]
    fn pack_depot_rejects_demo_spoiler_leak_in_scene_and_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("leak_game");
        create_project(&proj, "LeakGame", ProjectTemplate::Starter, "0.2.0").unwrap();

        // Inject an Ep02 entity into scenes/main.ron.
        fs::write(
            proj.join("scenes/main.ron"),
            r#"(
    version: 1,
    kind: Scene,
    entities: [
        (
            id: 1,
            name: Some("SpoilerProp"),
            components: [
                (key: "ferrix.pack", value: Ep02),
            ],
        ),
    ],
)
"#,
        )
        .unwrap();

        let err = pack_depot(&DepotPackOptions {
            project_dir: proj.clone(),
            manifest: None,
            target: Some(CookTarget::WindowsRt),
            out_dir: tmp.path().join("dist/demo_fail"),
            demo: true,
        })
        .unwrap_err();
        assert!(
            matches!(err, CliError::Storage(StorageError::SpoilerLeak { .. })),
            "expected SpoilerLeak error, got: {err}"
        );

        // Explicit manifest targeting ep02 with --demo is also rejected.
        let manifest_path = proj.join("data/manifests/ep02.toml");
        fs::create_dir_all(manifest_path.parent().unwrap()).unwrap();
        fs::write(
            &manifest_path,
            "version = 1\nname = \"ep02\"\npack = \"ep02\"\nscenes = [\"scenes/main.ron\"]\n",
        )
        .unwrap();
        let err = pack_depot(&DepotPackOptions {
            project_dir: proj,
            manifest: Some(manifest_path),
            target: None,
            out_dir: tmp.path().join("dist/demo_fail2"),
            demo: true,
        })
        .unwrap_err();
        assert!(
            matches!(err, CliError::Storage(StorageError::SpoilerLeak { .. })),
            "expected SpoilerLeak error for ep02 manifest in demo mode, got: {err}"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn strict_validator_enforces_all_three_release_gates() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("strict_game");
        create_project(&proj, "StrictGame", ProjectTemplate::HorrorSlice, "0.2.0").unwrap();

        // Clean HorrorSlice template passes all 3 gates, including demo + fallback target.
        let clean = validate_project_strict(&proj, None, true, Some(CookTarget::SteamDeck));
        assert!(
            clean.ok,
            "expected clean HorrorSlice to pass strict gates, findings: {:?}",
            clean.findings
        );

        // 1. Spoiler-Leak Gate: Ep02 entity + ep03 asset path.
        fs::write(proj.join("assets/ep03_reveal.glb"), b"spoiler").unwrap();
        let spoiler_report = validate_project_strict(&proj, None, true, None);
        assert!(!spoiler_report.ok);
        assert!(
            spoiler_report
                .findings
                .iter()
                .any(|f| f.gate == ValidationGate::SpoilerLeak && f.path_or_id.contains("ep03"))
        );
        fs::remove_file(proj.join("assets/ep03_reveal.glb")).unwrap();

        // 2. Reference Integrity Gate: duplicate SceneId, broken trigger hook, broken script,
        //    broken material, broken mesh, unresolved audio cue, broken emitter, empty SpawnPoint.
        fs::write(
            proj.join("scenes/main.ron"),
            r#"(
    version: 1,
    kind: Scene,
    entities: [
        (
            id: 1,
            name: Some("BrokenRefs"),
            components: [
                (key: "ferrix.trigger", value: (id: "t1", bounds: (1.0, 1.0, 1.0), timeline: All, once: true, script_hook: "scripts/missing_hook.fx")),
                (key: "ferrix.script", value: (kind: Custom, speed: 1.0, amplitude: 1.0, file: "scripts/missing.fx")),
                (key: "ferrix.material", value: (primary: Some("assets/materials/missing.mat.ron"))),
                (key: "ferrix.mesh", value: (file: "assets/missing.glb")),
                (key: "ferrix.audio_marker", value: (id: "a1", cue_id: "missing_cue_01", mimic_slot: None, inner_radius: 1.0, outer_radius: 8.0, occlusion_weight: 0.5, timeline: All)),
                (key: "ferrix.audio", value: (file: "assets/audio/missing.ogg", volume_db: -6.0, range: 12.0, autoplay: false, looping: false)),
                (key: "ferrix.spawn", value: (id: "   ", timeline: All, yaw: 0.0)),
                (key: "ferrix.quality_tier", value: RtOnly),
            ],
        ),
        (
            id: 1,
            name: Some("DuplicateId"),
            components: [
                (key: "ferrix.pack", value: Ep02),
            ],
        ),
    ],
)
"#,
        )
        .unwrap();

        let broken = validate_project_strict(&proj, None, true, Some(CookTarget::SteamDeck));
        assert!(!broken.ok);
        let has_msg = |gate: ValidationGate, needle: &str| {
            broken
                .findings
                .iter()
                .any(|f| f.gate == gate && f.message.contains(needle))
        };
        assert!(has_msg(ValidationGate::SpoilerLeak, "ep02"));
        assert!(has_msg(
            ValidationGate::ReferenceIntegrity,
            "duplicate SceneId(1)"
        ));
        assert!(has_msg(ValidationGate::ReferenceIntegrity, "script_hook"));
        assert!(has_msg(ValidationGate::ReferenceIntegrity, "Script::file"));
        assert!(has_msg(ValidationGate::ReferenceIntegrity, "MaterialSlots"));
        assert!(has_msg(ValidationGate::ReferenceIntegrity, "MeshAsset"));
        assert!(has_msg(ValidationGate::ReferenceIntegrity, "AudioMarker"));
        assert!(has_msg(ValidationGate::ReferenceIntegrity, "Audio Emitter"));
        assert!(has_msg(ValidationGate::ReferenceIntegrity, "SpawnPoint"));
        assert!(has_msg(ValidationGate::Portability, "FallbackBaked"));

        // 3. Portability Gate: uppercase filename + raw .blend under dist/.
        fs::write(proj.join("assets/BadName.glb"), b"glb").unwrap();
        fs::create_dir_all(proj.join("dist")).unwrap();
        fs::write(proj.join("dist/leaked.blend"), b"BLENDER").unwrap();
        let port = validate_project_strict(&proj, None, false, None);
        assert!(
            port.findings
                .iter()
                .any(|f| f.gate == ValidationGate::Portability && f.path_or_id.contains("BadName"))
        );
        assert!(port.findings.iter().any(
            |f| f.gate == ValidationGate::Portability && f.path_or_id.contains("leaked.blend")
        ));
    }
}
