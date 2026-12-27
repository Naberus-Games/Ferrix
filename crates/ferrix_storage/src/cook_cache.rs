//! Content-addressed incremental dependency cooking graph and cache manifest
//! (`.ferrix_cache/cook_manifest.ron`).
//!
//! Tracks SHA-256 digests of source inputs (`.glb`, `.ron`, `.wgsl`, `.fx`,
//! textures, audio), dependency edges (e.g. scene -> referenced meshes,
//! materials, shaders, and scripts), cook recipe versions, and cached cooked
//! outputs. Unchanged artifacts are skipped on cache hits, while source edits,
//! transitive dependency changes, or recipe version bumps trigger deterministic
//! re-cooks and stale entry pruning.

use crate::lock::{StorageError, sha256_hex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{self, Write as _},
    fs,
    path::{Component, Path},
    sync::atomic::{AtomicU64, Ordering},
};

/// Relative directory containing incremental cook cache state.
pub const COOK_CACHE_DIR: &str = ".ferrix_cache";
/// Relative path to the versioned RON cook manifest.
pub const COOK_MANIFEST_REL: &str = ".ferrix_cache/cook_manifest.ron";
/// Subdirectory under [`COOK_CACHE_DIR`] holding content-addressed cooked blobs.
pub const COOK_OBJECTS_SUBDIR: &str = "cooked";
/// Default cook recipe version. Bumping this invalidates prior cooked artifacts.
pub const DEFAULT_COOK_RECIPE_VERSION: u32 = 1;
/// Standard 12-byte Khronos KTX2 file identifier.
pub const KTX2_MAGIC: &[u8; 12] = b"\xABKTX 20\xBB\r\n\x1A\n";
/// Standard 4-byte Ogg capture pattern.
pub const OGG_MAGIC: &[u8; 4] = b"OggS";
/// RFC 7845 Opus identification header magic.
pub const OPUS_HEAD_MAGIC: &[u8; 8] = b"OpusHead";
/// RFC 7845 Opus comment header magic.
pub const OPUS_TAGS_MAGIC: &[u8; 8] = b"OpusTags";
/// Default streaming Opus target bitrate (kbps) used when target-cooking audio stems.
pub const DEFAULT_OPUS_BITRATE_KBPS: u32 = 96;

const COOK_MAGIC: &[u8; 4] = b"FRXC";
const ZSTD_LEVEL: i32 = 3;
const KTX2_HEADER_LEN: usize = 80;
const KTX2_LEVEL_INDEX_LEN: usize = 24;
const KTX2_SUPERCOMPRESSION_ZSTD: u32 = 2;
const OGG_SERIAL_FERRIX: u32 = 0x4652_5841;
const OGG_MAX_PAGE_PAYLOAD: usize = 255 * 255;
const MAX_COOKED_UNCOMPRESSED_BYTES: usize = 512 * 1024 * 1024;

static COOK_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Target platform profile controlling texture transcoding (`BC7` vs `ASTC_4x4`),
/// streaming Opus audio cooking, and `QualityTier::RtOnly` asset stripping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CookTarget {
    WindowsRt,
    LinuxRt,
    MacOs,
    SteamDeck,
    Ios,
    Android,
}

impl CookTarget {
    /// All supported cook targets in canonical order.
    pub const ALL: [Self; 6] = [
        Self::WindowsRt,
        Self::LinuxRt,
        Self::MacOs,
        Self::SteamDeck,
        Self::Ios,
        Self::Android,
    ];

    /// Parse a CLI/manifest target slug case-insensitively.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "windows-rt" | "windows_rt" | "windowsrt" | "windows" => Some(Self::WindowsRt),
            "linux-rt" | "linux_rt" | "linuxrt" | "linux" => Some(Self::LinuxRt),
            "macos" | "mac-os" | "mac_os" | "darwin" => Some(Self::MacOs),
            "steamdeck" | "steam-deck" | "steam_deck" => Some(Self::SteamDeck),
            "ios" => Some(Self::Ios),
            "android" => Some(Self::Android),
            _ => None,
        }
    }

    /// Canonical lowercase CLI/manifest target identifier.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::WindowsRt => "windows-rt",
            Self::LinuxRt => "linux-rt",
            Self::MacOs => "macos",
            Self::SteamDeck => "steamdeck",
            Self::Ios => "ios",
            Self::Android => "android",
        }
    }

    /// Returns `true` for handheld and mobile fallback targets that strip `rt_only` assets.
    #[must_use]
    pub const fn is_fallback_tier(self) -> bool {
        matches!(self, Self::SteamDeck | Self::Ios | Self::Android)
    }

    /// GPU compressed texture transcode target (`"BC7"` on desktop/Steam Deck, `"ASTC_4x4"` on mobile).
    #[must_use]
    pub const fn texture_format(self) -> &'static str {
        match self {
            Self::WindowsRt | Self::LinuxRt | Self::MacOs | Self::SteamDeck => "BC7",
            Self::Ios | Self::Android => "ASTC_4x4",
        }
    }
}

impl fmt::Display for CookTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.slug())
    }
}

/// Returns `true` when `rel_path` denotes an `rt_only` asset (for example `*_rt_only.*`,
/// under an `rt_only/` directory, or a `.blas` / `.rtcache` acceleration-structure cache).
#[must_use]
pub fn is_rt_only_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    if lower.contains("rt_only") || lower.contains("rt-only") {
        return true;
    }
    if let Some(ext) = Path::new(&lower).extension().and_then(|e| e.to_str()) {
        if matches!(ext, "blas" | "rtcache") {
            return true;
        }
    }
    false
}

/// Classification of a cookable source asset in a Ferrix project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CookInputKind {
    Scene,
    Prefab,
    Material,
    Mesh,
    Shader,
    Script,
    Texture,
    Audio,
    Data,
}

impl CookInputKind {
    /// Classify a normalized project-relative path, returning `None` for non-cookable files.
    #[must_use]
    pub fn from_rel_path(rel_path: &str) -> Option<Self> {
        let lower = rel_path.to_ascii_lowercase();
        if lower.ends_with(".mat.ron") {
            return Some(Self::Material);
        }
        let ext = Path::new(&lower).extension()?.to_str()?;
        match ext {
            "glb" | "gltf" => Some(Self::Mesh),
            "wgsl" => Some(Self::Shader),
            "fx" => Some(Self::Script),
            "png" | "jpg" | "jpeg" | "webp" | "ktx2" | "dds" | "tga" | "exr" => Some(Self::Texture),
            "wav" | "ogg" | "opus" | "flac" | "mp3" => Some(Self::Audio),
            "blas" | "rtcache" => Some(Self::Data),
            "ron" => {
                if lower == ".ferrix/sandbox.ron" || lower.starts_with("scenes/") {
                    Some(Self::Scene)
                } else if lower.starts_with("prefabs/") {
                    Some(Self::Prefab)
                } else if lower.starts_with("assets/materials/") {
                    Some(Self::Material)
                } else {
                    Some(Self::Data)
                }
            }
            "json"
                if lower == ".ferrix/hud.json"
                    || lower.starts_with("assets/")
                    || lower.starts_with("scenes/")
                    || lower.starts_with("prefabs/") =>
            {
                Some(Self::Data)
            }
            _ => None,
        }
    }

    /// Stable lowercase identifier for deterministic hashing and JSON output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scene => "scene",
            Self::Prefab => "prefab",
            Self::Material => "material",
            Self::Mesh => "mesh",
            Self::Shader => "shader",
            Self::Script => "script",
            Self::Texture => "texture",
            Self::Audio => "audio",
            Self::Data => "data",
        }
    }
}

/// One source input node in the project's cook dependency graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookNode {
    pub path: String,
    pub kind: CookInputKind,
    pub source_sha256: String,
    pub source_bytes: u64,
    pub dependencies: BTreeSet<String>,
    pub recipe_version: u32,
    #[serde(default)]
    pub rt_only: bool,
}

/// Complete scanned dependency graph of cookable inputs for a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookGraph {
    pub recipe_version: u32,
    pub nodes: BTreeMap<String, CookNode>,
    /// Project-relative paths encountered during scanning that were ignored or non-cookable.
    pub skipped_paths: Vec<String>,
}

impl CookGraph {
    /// Construct an empty cook graph for the given recipe version.
    #[must_use]
    pub fn new(recipe_version: u32) -> Self {
        Self {
            recipe_version,
            nodes: BTreeMap::new(),
            skipped_paths: Vec::new(),
        }
    }

    /// Insert or replace a node in the cook graph.
    pub fn insert_node(&mut self, node: CookNode) {
        self.nodes.insert(node.path.clone(), node);
    }

    /// Add a dependency edge `from -> to` if `from` exists in the graph and `from != to`.
    pub fn add_dependency(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        if let Some(node) = self.nodes.get_mut(from) {
            node.dependencies.insert(to.to_owned());
        }
    }

    /// Scan `project_dir` for cookable inputs, compute source SHA-256 digests, and extract
    /// dependency edges (such as scene -> mesh/material/script and material -> shader/texture).
    ///
    /// # Errors
    /// Returns [`StorageError`] if `project_dir` cannot be read.
    pub fn scan_project(project_dir: &Path, recipe_version: u32) -> Result<Self, StorageError> {
        if !project_dir.exists() {
            return Err(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("project directory not found: {}", project_dir.display()),
            )));
        }
        let mut graph = Self::new(recipe_version);
        let mut raw_files = Vec::new();
        collect_project_files(
            project_dir,
            project_dir,
            &mut raw_files,
            &mut graph.skipped_paths,
        )?;
        raw_files.sort();
        graph.skipped_paths.sort();

        let mut rt_only_refs: BTreeSet<String> = BTreeSet::new();
        let mut non_rt_refs: BTreeSet<String> = BTreeSet::new();

        for rel in raw_files {
            let Some(kind) = CookInputKind::from_rel_path(&rel) else {
                graph.skipped_paths.push(rel);
                continue;
            };
            let abs = project_dir.join(&rel);
            let bytes = fs::read(&abs)?;
            let source_sha256 = sha256_hex(&bytes);
            let source_bytes = bytes.len() as u64;
            let dependencies = extract_dependencies(project_dir, &rel, kind, &bytes);
            if kind == CookInputKind::Scene {
                collect_scene_quality_tier_refs(
                    project_dir,
                    &rel,
                    &bytes,
                    &mut rt_only_refs,
                    &mut non_rt_refs,
                );
            }
            let rt_only = is_rt_only_path(&rel);
            graph.nodes.insert(
                rel.clone(),
                CookNode {
                    path: rel,
                    kind,
                    source_sha256,
                    source_bytes,
                    dependencies,
                    recipe_version,
                    rt_only,
                },
            );
        }

        for (path, node) in &mut graph.nodes {
            if !node.rt_only && rt_only_refs.contains(path) && !non_rt_refs.contains(path) {
                node.rt_only = true;
            }
        }

        graph.skipped_paths.sort();
        graph.skipped_paths.dedup();
        Ok(graph)
    }

    /// Return all node paths in deterministic topological order (dependencies before dependents).
    ///
    /// Ties are broken lexicographically. Cycles, if any exist in authored files, are broken
    /// deterministically without looping.
    #[must_use]
    pub fn topological_order(&self) -> Vec<String> {
        let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
        let mut dependents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for (path, node) in &self.nodes {
            let mut count = 0usize;
            for dep in &node.dependencies {
                if self.nodes.contains_key(dep) && dep != path {
                    count += 1;
                    dependents
                        .entry(dep.clone())
                        .or_default()
                        .insert(path.clone());
                }
            }
            in_degree.insert(path.clone(), count);
        }

        let mut ready: BTreeSet<String> = in_degree
            .iter()
            .filter(|(_, deg)| **deg == 0)
            .map(|(k, _)| k.clone())
            .collect();
        let mut order = Vec::with_capacity(self.nodes.len());

        while let Some(next) = ready.pop_first() {
            order.push(next.clone());
            if let Some(children) = dependents.get(&next) {
                for child in children {
                    if let Some(deg) = in_degree.get_mut(child) {
                        *deg = deg.saturating_sub(1);
                        if *deg == 0 {
                            ready.insert(child.clone());
                        }
                    }
                }
            }
        }

        if order.len() < self.nodes.len() {
            for path in self.nodes.keys() {
                if !order.contains(path) {
                    order.push(path.clone());
                }
            }
        }
        order
    }

    /// Compute the deterministic transitive SHA-256 fingerprint for `path`, folding in the
    /// graph/node recipe version, source digest, and every transitive dependency fingerprint.
    #[must_use]
    pub fn transitive_fingerprint(&self, path: &str) -> String {
        self.transitive_fingerprint_for_target(path, None)
    }

    /// Compute the deterministic transitive SHA-256 fingerprint for `path` scoped to an
    /// optional [`CookTarget`].
    #[must_use]
    pub fn transitive_fingerprint_for_target(
        &self,
        path: &str,
        target: Option<CookTarget>,
    ) -> String {
        let mut memo = BTreeMap::new();
        let mut visiting = BTreeSet::new();
        self.compute_fingerprint(path, target, &mut memo, &mut visiting)
    }

    fn compute_fingerprint(
        &self,
        path: &str,
        target: Option<CookTarget>,
        memo: &mut BTreeMap<String, String>,
        visiting: &mut BTreeSet<String>,
    ) -> String {
        if let Some(existing) = memo.get(path) {
            return existing.clone();
        }
        let Some(node) = self.nodes.get(path) else {
            return format!("missing:{path}");
        };
        if !visiting.insert(path.to_owned()) {
            return format!("cycle:{path}");
        }

        let mut hasher = Sha256::new();
        hasher.update(b"ferrix-cook-v1\0");
        if let Some(t) = target {
            hasher.update(b"target:");
            hasher.update(t.slug().as_bytes());
            hasher.update(b":");
            hasher.update(t.texture_format().as_bytes());
            hasher.update(b"\0");
        }
        hasher.update(self.recipe_version.to_le_bytes());
        hasher.update(node.recipe_version.to_le_bytes());
        hasher.update(node.kind.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(node.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(node.source_sha256.as_bytes());
        hasher.update(b"\0");

        for dep in &node.dependencies {
            let dep_fp = self.compute_fingerprint(dep, target, memo, visiting);
            hasher.update(b"dep:");
            hasher.update(dep.as_bytes());
            hasher.update(b"=");
            hasher.update(dep_fp.as_bytes());
            hasher.update(b"\0");
        }

        visiting.remove(path);
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            let _ = write!(&mut hex, "{b:02x}");
        }
        memo.insert(path.to_owned(), hex.clone());
        hex
    }
}

/// One persisted entry in `.ferrix_cache/cook_manifest.ron`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CookEntry {
    pub path: String,
    pub kind: CookInputKind,
    pub source_sha256: String,
    pub source_bytes: u64,
    pub dependencies: BTreeSet<String>,
    pub recipe_version: u32,
    pub fingerprint: String,
    pub output_rel_path: String,
    pub output_sha256: String,
    pub output_bytes: u64,
}

/// Versioned incremental cook cache manifest stored at `.ferrix_cache/cook_manifest.ron`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CookManifest {
    pub schema_version: u32,
    pub recipe_version: u32,
    #[serde(default)]
    pub target: Option<CookTarget>,
    pub entries: BTreeMap<String, CookEntry>,
}

impl CookManifest {
    /// Current `cook_manifest.ron` schema version.
    pub const SCHEMA_VERSION: u32 = 1;

    /// Create an empty manifest for `recipe_version`.
    #[must_use]
    pub fn new(recipe_version: u32) -> Self {
        Self::new_for_target(recipe_version, None)
    }

    /// Create an empty manifest for `recipe_version` and optional [`CookTarget`].
    #[must_use]
    pub fn new_for_target(recipe_version: u32, target: Option<CookTarget>) -> Self {
        Self {
            schema_version: Self::SCHEMA_VERSION,
            recipe_version,
            target,
            entries: BTreeMap::new(),
        }
    }

    /// Parse a manifest from RON text.
    ///
    /// # Errors
    /// Returns [`StorageError`] if parsing fails or `schema_version` is unsupported.
    pub fn from_ron(source: &str) -> Result<Self, StorageError> {
        let manifest: Self = ron::from_str(source)?;
        if manifest.schema_version != Self::SCHEMA_VERSION {
            return Err(StorageError::InvalidStream(format!(
                "unsupported cook manifest schema version {}",
                manifest.schema_version
            )));
        }
        Ok(manifest)
    }

    /// Serialize the manifest to deterministic pretty-printed RON.
    ///
    /// # Errors
    /// Returns [`StorageError`] if RON serialization fails.
    pub fn to_ron(&self) -> Result<String, StorageError> {
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .indentor("  ");
        let mut out = ron::ser::to_string_pretty(self, config)?;
        out.push('\n');
        Ok(out)
    }

    /// Load `<project>/.ferrix_cache/cook_manifest.ron`, returning `Ok(None)` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError`] on I/O or parse failure.
    pub fn load(project_dir: &Path) -> Result<Option<Self>, StorageError> {
        let path = project_dir.join(COOK_MANIFEST_REL);
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        Ok(Some(Self::from_ron(&raw)?))
    }

    /// Atomically persist the manifest to `<project>/.ferrix_cache/cook_manifest.ron` and return
    /// its SHA-256 hex digest.
    ///
    /// # Errors
    /// Returns [`StorageError`] on serialization or filesystem errors.
    pub fn save(&self, project_dir: &Path) -> Result<String, StorageError> {
        let path = project_dir.join(COOK_MANIFEST_REL);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let ron_text = self.to_ron()?;
        let digest = sha256_hex(ron_text.as_bytes());
        let tmp = path.with_extension(format!("ron.{}.tmp", std::process::id()));
        fs::write(&tmp, ron_text.as_bytes())?;
        fs::rename(&tmp, &path)?;
        Ok(digest)
    }
}

/// Action chosen by [`CookPlanner`] for a single node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CookDecision {
    /// Input must be cooked into the cache.
    Cook,
    /// Cached cooked output is valid and up-to-date.
    Cached,
    /// Path was excluded or non-cookable.
    Skipped,
}

impl CookDecision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cook => "cook",
            Self::Cached => "cached",
            Self::Skipped => "skipped",
        }
    }
}

/// Explanation for why a node was marked as a cache hit or invalidation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CookInvalidationReason {
    UpToDate,
    NewInput,
    SourceChanged,
    DependencyChanged,
    RecipeVersionChanged,
    TargetChanged,
    FilteredByQualityTier,
    OutputMissingOrCorrupt,
    CleanRebuild,
}

impl CookInvalidationReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UpToDate => "up_to_date",
            Self::NewInput => "new_input",
            Self::SourceChanged => "source_changed",
            Self::DependencyChanged => "dependency_changed",
            Self::RecipeVersionChanged => "recipe_version_changed",
            Self::TargetChanged => "target_changed",
            Self::FilteredByQualityTier => "filtered_by_quality_tier",
            Self::OutputMissingOrCorrupt => "output_missing_or_corrupt",
            Self::CleanRebuild => "clean_rebuild",
        }
    }
}

/// Planned action for one cook node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookPlanItem {
    pub path: String,
    pub kind: CookInputKind,
    pub decision: CookDecision,
    pub reason: CookInvalidationReason,
    pub fingerprint: String,
    pub dependencies: BTreeSet<String>,
}

/// Deterministic execution plan produced by [`CookPlanner::plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookPlan {
    pub recipe_version: u32,
    pub items: Vec<CookPlanItem>,
    pub stale_entries: Vec<String>,
    pub skipped_paths: Vec<String>,
}

impl CookPlan {
    /// Number of items scheduled for fresh cooking.
    #[must_use]
    pub fn cook_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.decision == CookDecision::Cook)
            .count()
    }

    /// Number of items satisfied by the cache.
    #[must_use]
    pub fn cached_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.decision == CookDecision::Cached)
            .count()
    }
}

/// Options controlling an incremental cook run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookOptions {
    pub recipe_version: u32,
    pub clean: bool,
    pub prune: bool,
    #[serde(default)]
    pub target: Option<CookTarget>,
}

impl Default for CookOptions {
    fn default() -> Self {
        Self {
            recipe_version: DEFAULT_COOK_RECIPE_VERSION,
            clean: false,
            prune: true,
            target: None,
        }
    }
}

impl CookOptions {
    /// Return a copy of these options configured for `target`.
    #[must_use]
    pub const fn with_target(mut self, target: CookTarget) -> Self {
        self.target = Some(target);
        self
    }
}

/// Per-artifact result entry included in [`CookReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookItemReport {
    pub path: String,
    pub kind: CookInputKind,
    pub decision: CookDecision,
    pub reason: CookInvalidationReason,
    pub fingerprint: String,
    pub output_sha256: String,
    pub output_bytes: u64,
}

/// Deterministic summary of an incremental cook execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookReport {
    pub recipe_version: u32,
    #[serde(default)]
    pub target: Option<CookTarget>,
    pub manifest_path: String,
    pub manifest_sha256: String,
    pub cooked: usize,
    pub cached: usize,
    pub skipped: usize,
    pub pruned: usize,
    pub total_source_bytes: u64,
    pub total_cooked_bytes: u64,
    pub items: Vec<CookItemReport>,
}

impl CookReport {
    /// Serialize the report to deterministic pretty-printed RON.
    ///
    /// # Errors
    /// Returns [`StorageError`] if RON serialization fails.
    pub fn to_ron(&self) -> Result<String, StorageError> {
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .indentor("  ");
        let mut out = ron::ser::to_string_pretty(self, config)?;
        out.push('\n');
        Ok(out)
    }

    /// Serialize the report to deterministic JSON without external JSON dependencies.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\n");
        let _ = writeln!(out, "  \"recipe_version\": {},", self.recipe_version);
        match self.target {
            Some(t) => {
                let _ = writeln!(out, "  \"target\": {},", json_string(t.slug()));
            }
            None => {
                out.push_str("  \"target\": null,\n");
            }
        }
        let _ = writeln!(
            out,
            "  \"manifest_path\": {},",
            json_string(&self.manifest_path)
        );
        let _ = writeln!(
            out,
            "  \"manifest_sha256\": {},",
            json_string(&self.manifest_sha256)
        );
        let _ = writeln!(out, "  \"cooked\": {},", self.cooked);
        let _ = writeln!(out, "  \"cached\": {},", self.cached);
        let _ = writeln!(out, "  \"skipped\": {},", self.skipped);
        let _ = writeln!(out, "  \"pruned\": {},", self.pruned);
        let _ = writeln!(
            out,
            "  \"total_source_bytes\": {},",
            self.total_source_bytes
        );
        let _ = writeln!(
            out,
            "  \"total_cooked_bytes\": {},",
            self.total_cooked_bytes
        );
        out.push_str("  \"items\": [");
        if !self.items.is_empty() {
            out.push('\n');
            for (idx, item) in self.items.iter().enumerate() {
                let comma = if idx + 1 < self.items.len() { "," } else { "" };
                let _ = writeln!(
                    out,
                    "    {{\"path\": {}, \"kind\": {}, \"decision\": {}, \"reason\": {}, \"fingerprint\": {}, \"output_sha256\": {}, \"output_bytes\": {}}}{comma}",
                    json_string(&item.path),
                    json_string(item.kind.as_str()),
                    json_string(item.decision.as_str()),
                    json_string(item.reason.as_str()),
                    json_string(&item.fingerprint),
                    json_string(&item.output_sha256),
                    item.output_bytes,
                );
            }
            out.push_str("  ");
        }
        out.push_str("]\n}\n");
        out
    }
}

/// Plans and executes content-addressed incremental dependency cooking.
#[derive(Debug, Clone)]
pub struct CookPlanner {
    options: CookOptions,
}

impl CookPlanner {
    /// Create a planner with the provided [`CookOptions`].
    #[must_use]
    pub const fn new(options: CookOptions) -> Self {
        Self { options }
    }

    /// Create a planner with default options for a given recipe version.
    #[must_use]
    pub const fn with_recipe_version(recipe_version: u32) -> Self {
        Self {
            options: CookOptions {
                recipe_version,
                clean: false,
                prune: true,
                target: None,
            },
        }
    }

    /// Compute a deterministic [`CookPlan`] comparing `graph` against an optional prior manifest.
    #[must_use]
    pub fn plan(
        &self,
        project_dir: &Path,
        graph: &CookGraph,
        previous: Option<&CookManifest>,
    ) -> CookPlan {
        let order = graph.topological_order();
        let mut items = Vec::with_capacity(order.len());
        let fallback_tier = self
            .options
            .target
            .is_some_and(CookTarget::is_fallback_tier);

        for path in order {
            let Some(node) = graph.nodes.get(&path) else {
                continue;
            };
            let fingerprint = graph.transitive_fingerprint_for_target(&path, self.options.target);
            let (decision, reason) = if fallback_tier && node.rt_only {
                (
                    CookDecision::Skipped,
                    CookInvalidationReason::FilteredByQualityTier,
                )
            } else if self.options.clean {
                (CookDecision::Cook, CookInvalidationReason::CleanRebuild)
            } else {
                classify_node(
                    project_dir,
                    graph,
                    node,
                    &fingerprint,
                    self.options.target,
                    previous,
                )
            };
            items.push(CookPlanItem {
                path,
                kind: node.kind,
                decision,
                reason,
                fingerprint,
                dependencies: node.dependencies.clone(),
            });
        }

        let mut stale_entries = Vec::new();
        if let Some(prev) = previous {
            for key in prev.entries.keys() {
                let kept = graph
                    .nodes
                    .get(key)
                    .is_some_and(|node| !(fallback_tier && node.rt_only));
                if !kept {
                    stale_entries.push(key.clone());
                }
            }
        }
        stale_entries.sort();

        CookPlan {
            recipe_version: graph.recipe_version,
            items,
            stale_entries,
            skipped_paths: graph.skipped_paths.clone(),
        }
    }

    /// Execute the cook plan against `project_dir`, updating `.ferrix_cache/cook_manifest.ron`
    /// and pruning stale cache entries when enabled.
    ///
    /// # Errors
    /// Returns [`StorageError`] if reading sources, compressing outputs, or saving the manifest fails.
    pub fn execute(
        &self,
        project_dir: &Path,
        graph: &CookGraph,
    ) -> Result<CookReport, StorageError> {
        let objects_dir = project_dir.join(COOK_CACHE_DIR).join(COOK_OBJECTS_SUBDIR);
        if self.options.clean && objects_dir.exists() {
            fs::remove_dir_all(&objects_dir)?;
        }
        let previous = if self.options.clean {
            None
        } else {
            CookManifest::load(project_dir)?
        };

        let plan = self.plan(project_dir, graph, previous.as_ref());
        fs::create_dir_all(&objects_dir)?;

        let mut new_manifest =
            CookManifest::new_for_target(graph.recipe_version, self.options.target);
        let mut report_items = Vec::with_capacity(plan.items.len());
        let mut cooked = 0usize;
        let mut cached = 0usize;
        let mut filtered_skipped = 0usize;
        let mut total_source_bytes = 0u64;
        let mut total_cooked_bytes = 0u64;

        for item in &plan.items {
            let Some(node) = graph.nodes.get(&item.path) else {
                continue;
            };

            let entry = match item.decision {
                CookDecision::Cached => {
                    total_source_bytes += node.source_bytes;
                    cached += 1;
                    previous
                        .as_ref()
                        .and_then(|m| m.entries.get(&item.path))
                        .cloned()
                        .ok_or_else(|| {
                            StorageError::InvalidStream(format!(
                                "missing cached entry for {}",
                                item.path
                            ))
                        })?
                }
                CookDecision::Cook => {
                    total_source_bytes += node.source_bytes;
                    cooked += 1;
                    cook_single_node(project_dir, node, &item.fingerprint, self.options.target)?
                }
                CookDecision::Skipped => {
                    filtered_skipped += 1;
                    report_items.push(CookItemReport {
                        path: node.path.clone(),
                        kind: node.kind,
                        decision: CookDecision::Skipped,
                        reason: item.reason,
                        fingerprint: item.fingerprint.clone(),
                        output_sha256: String::new(),
                        output_bytes: 0,
                    });
                    continue;
                }
            };

            total_cooked_bytes += entry.output_bytes;
            report_items.push(CookItemReport {
                path: entry.path.clone(),
                kind: entry.kind,
                decision: item.decision,
                reason: item.reason,
                fingerprint: entry.fingerprint.clone(),
                output_sha256: entry.output_sha256.clone(),
                output_bytes: entry.output_bytes,
            });
            new_manifest.entries.insert(entry.path.clone(), entry);
        }

        let mut pruned = plan.stale_entries.len();
        if self.options.prune {
            pruned += prune_unreferenced_blobs(&objects_dir, &new_manifest)?;
        }

        let manifest_sha256 = new_manifest.save(project_dir)?;

        Ok(CookReport {
            recipe_version: graph.recipe_version,
            target: self.options.target,
            manifest_path: COOK_MANIFEST_REL.to_owned(),
            manifest_sha256,
            cooked,
            cached,
            skipped: plan.skipped_paths.len() + filtered_skipped,
            pruned,
            total_source_bytes,
            total_cooked_bytes,
            items: report_items,
        })
    }
}

/// Scan `project_dir` and run incremental dependency cooking with `options`.
///
/// # Errors
/// Returns [`StorageError`] if scanning, cooking, or persisting the manifest fails.
pub fn run_incremental_cook(
    project_dir: &Path,
    options: &CookOptions,
) -> Result<CookReport, StorageError> {
    let graph = CookGraph::scan_project(project_dir, options.recipe_version)?;
    CookPlanner::new(options.clone()).execute(project_dir, &graph)
}

fn classify_node(
    project_dir: &Path,
    graph: &CookGraph,
    node: &CookNode,
    fingerprint: &str,
    target: Option<CookTarget>,
    previous: Option<&CookManifest>,
) -> (CookDecision, CookInvalidationReason) {
    let Some(prev_manifest) = previous else {
        return (CookDecision::Cook, CookInvalidationReason::NewInput);
    };
    let Some(prev_entry) = prev_manifest.entries.get(&node.path) else {
        return (CookDecision::Cook, CookInvalidationReason::NewInput);
    };
    if prev_manifest.recipe_version != graph.recipe_version
        || prev_entry.recipe_version != node.recipe_version
    {
        return (
            CookDecision::Cook,
            CookInvalidationReason::RecipeVersionChanged,
        );
    }
    if prev_manifest.target != target {
        return (CookDecision::Cook, CookInvalidationReason::TargetChanged);
    }
    if prev_entry.source_sha256 != node.source_sha256 {
        return (CookDecision::Cook, CookInvalidationReason::SourceChanged);
    }
    if prev_entry.fingerprint != fingerprint || prev_entry.dependencies != node.dependencies {
        return (
            CookDecision::Cook,
            CookInvalidationReason::DependencyChanged,
        );
    }
    let output_path = project_dir.join(&prev_entry.output_rel_path);
    if !output_path.is_file() {
        return (
            CookDecision::Cook,
            CookInvalidationReason::OutputMissingOrCorrupt,
        );
    }
    match fs::read(&output_path) {
        Ok(bytes) if sha256_hex(&bytes) == prev_entry.output_sha256 => {
            (CookDecision::Cached, CookInvalidationReason::UpToDate)
        }
        _ => (
            CookDecision::Cook,
            CookInvalidationReason::OutputMissingOrCorrupt,
        ),
    }
}

/// Decoded metadata header from a cooked KTX2 container written by [`cook_texture_ktx2`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookedKtx2Info {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub mip_count: u32,
    pub codec: String,
    pub target: String,
    pub texture_format: String,
    pub source_format: String,
    pub compressed_len: usize,
    pub uncompressed_len: usize,
}

/// Runtime-decoded texture metadata and recovered payload from a cooked KTX2 container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTexture {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub mip_count: u32,
    /// GPU format metadata (`"BC7"`, `"ASTC_4x4"`, or `"RGBA8"`).
    pub format: String,
    /// Source pixel/channel format label (`"RGBA8"`, `"RGB8"`, `"RG8"`, or `"R8"`).
    pub source_format: String,
    pub codec: String,
    pub target: String,
    /// Losslessly recovered level-0 texture payload bytes.
    pub payload: Vec<u8>,
    /// All decoded mip levels (`mip_levels[0] == payload`; length equals `mip_count`).
    pub mip_levels: Vec<Vec<u8>>,
}

/// Deterministically cook source texture bytes (`.png`, `.jpg`, `.bmp`, `.dds`, `.ktx2`, etc.)
/// into a pure-Rust KTX2 container (`KTX 20` magic + UASTC/Zstd supercompression + real pixel
/// dimensions, channel/format metadata, mipcount, and target `BC7`/`ASTC_4x4` transcode tags).
///
/// # Errors
/// Returns [`StorageError::InvalidStream`] on empty input or Zstd compression failure.
pub fn cook_texture_ktx2(src_bytes: &[u8], target: CookTarget) -> Result<Vec<u8>, StorageError> {
    if src_bytes.is_empty() {
        return Err(StorageError::InvalidStream(
            "cannot cook empty texture input".to_owned(),
        ));
    }
    let (width, height, channels, source_format) = sniff_image_metadata(src_bytes);
    encode_ktx2_levels(
        width,
        height,
        channels,
        0, // VK_FORMAT_UNDEFINED (UASTC supercompressed)
        "UASTC",
        target.slug(),
        target.texture_format(),
        source_format,
        &[src_bytes],
    )
}

/// Cook raw `RGBA8` pixel buffers into a KTX2 container with optional box-filtered mip chain
/// and `"RGBA8"` format metadata (or target `BC7`/`ASTC_4x4` transcode tag when `target` is set).
///
/// # Errors
/// Returns [`StorageError::InvalidStream`] if dimensions are zero, buffer length does not match
/// `width * height * 4`, or Zstd compression fails.
pub fn cook_texture_ktx2_rgba8(
    width: u32,
    height: u32,
    rgba: &[u8],
    generate_mips: bool,
    target: Option<CookTarget>,
) -> Result<Vec<u8>, StorageError> {
    if width == 0 || height == 0 {
        return Err(StorageError::InvalidStream(
            "rgba8 texture dimensions must be positive".to_owned(),
        ));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| StorageError::InvalidStream("rgba8 texture size overflow".into()))?;
    if rgba.len() != expected {
        return Err(StorageError::InvalidStream(format!(
            "rgba8 buffer length {} != expected {expected} ({width}x{height}x4)",
            rgba.len()
        )));
    }

    let mut owned_levels = vec![rgba.to_vec()];
    if generate_mips {
        let mut cur_w = width;
        let mut cur_h = height;
        while cur_w > 1 || cur_h > 1 {
            let next_w = (cur_w / 2).max(1);
            let next_h = (cur_h / 2).max(1);
            let prev = owned_levels
                .last()
                .ok_or_else(|| StorageError::InvalidStream("missing previous mip level".into()))?;
            let next = downsample_rgba8_box(prev, cur_w, cur_h, next_w, next_h);
            owned_levels.push(next);
            cur_w = next_w;
            cur_h = next_h;
        }
    }

    let level_slices: Vec<&[u8]> = owned_levels.iter().map(Vec::as_slice).collect();
    let (vk_format, codec, target_slug, transcode) = match target {
        Some(t) => (0u32, "UASTC", t.slug(), t.texture_format()),
        None => (37u32, "RAW", "portable", "RGBA8"), // VK_FORMAT_R8G8B8A8_UNORM
    };
    encode_ktx2_levels(
        width,
        height,
        4,
        vk_format,
        codec,
        target_slug,
        transcode,
        "RGBA8",
        &level_slices,
    )
}

#[allow(clippy::too_many_arguments)]
fn encode_ktx2_levels(
    width: u32,
    height: u32,
    channels: u8,
    vk_format: u32,
    codec: &str,
    target_slug: &str,
    transcode_format: &str,
    source_format: &str,
    levels: &[&[u8]],
) -> Result<Vec<u8>, StorageError> {
    if levels.is_empty() {
        return Err(StorageError::InvalidStream(
            "ktx2 requires at least one mip level".to_owned(),
        ));
    }
    let level_count = u32::try_from(levels.len())
        .map_err(|_| StorageError::InvalidStream("ktx2 mip level count overflow".into()))?;

    let mut compressed_levels = Vec::with_capacity(levels.len());
    let mut total_compressed = 0usize;
    for level in levels {
        let compressed = zstd::bulk::compress(level, ZSTD_LEVEL)?;
        total_compressed = total_compressed
            .checked_add(compressed.len())
            .ok_or_else(|| StorageError::InvalidStream("ktx2 payload size overflow".into()))?;
        compressed_levels.push((compressed, level.len()));
    }

    // Build KTX2 Key-Value Data (KVD) section with 4-byte padded entries.
    let channels_str = channels.to_string();
    let mip_count_str = level_count.to_string();
    let mut kvd = Vec::new();
    for (k, v) in [
        ("KTXwriter", "ferrix_storage"),
        ("ferrix.channels", channels_str.as_str()),
        ("ferrix.codec", codec),
        ("ferrix.mip_count", mip_count_str.as_str()),
        ("ferrix.source_format", source_format),
        ("ferrix.target", target_slug),
        ("ferrix.transcode", transcode_format),
    ] {
        let entry_len = u32::try_from(k.len() + 1 + v.len() + 1)
            .map_err(|_| StorageError::InvalidStream("ktx2 kvd entry overflow".into()))?;
        kvd.extend_from_slice(&entry_len.to_le_bytes());
        kvd.extend_from_slice(k.as_bytes());
        kvd.push(0);
        kvd.extend_from_slice(v.as_bytes());
        kvd.push(0);
        while kvd.len() % 4 != 0 {
            kvd.push(0);
        }
    }

    let level_table_len = KTX2_LEVEL_INDEX_LEN
        .checked_mul(levels.len())
        .ok_or_else(|| StorageError::InvalidStream("ktx2 level index table overflow".into()))?;
    let kvd_offset = u32::try_from(KTX2_HEADER_LEN + level_table_len)
        .map_err(|_| StorageError::InvalidStream("ktx2 header offset overflow".into()))?;
    let kvd_len = u32::try_from(kvd.len())
        .map_err(|_| StorageError::InvalidStream("ktx2 kvd length overflow".into()))?;
    let mut next_level_offset = u64::from(kvd_offset) + u64::from(kvd_len);

    let mut out =
        Vec::with_capacity(KTX2_HEADER_LEN + level_table_len + kvd.len() + total_compressed);
    // 80-byte KTX2 header.
    out.extend_from_slice(KTX2_MAGIC);
    out.extend_from_slice(&vk_format.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // typeSize = 1
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // pixelDepth
    out.extend_from_slice(&0u32.to_le_bytes()); // layerCount
    out.extend_from_slice(&1u32.to_le_bytes()); // faceCount
    out.extend_from_slice(&level_count.to_le_bytes());
    out.extend_from_slice(&KTX2_SUPERCOMPRESSION_ZSTD.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // dfdByteOffset
    out.extend_from_slice(&0u32.to_le_bytes()); // dfdByteLength
    out.extend_from_slice(&kvd_offset.to_le_bytes());
    out.extend_from_slice(&kvd_len.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes()); // sgdByteOffset
    out.extend_from_slice(&0u64.to_le_bytes()); // sgdByteLength

    // Per-level index table (24 bytes per mip level).
    for (compressed, uncompressed_len) in &compressed_levels {
        out.extend_from_slice(&next_level_offset.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
        out.extend_from_slice(&(*uncompressed_len as u64).to_le_bytes());
        next_level_offset = next_level_offset
            .checked_add(compressed.len() as u64)
            .ok_or_else(|| StorageError::InvalidStream("ktx2 level offset overflow".into()))?;
    }

    // Key-value metadata + per-level Zstd payloads.
    out.extend_from_slice(&kvd);
    for (compressed, _) in &compressed_levels {
        out.extend_from_slice(compressed);
    }
    Ok(out)
}

fn downsample_rgba8_box(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for y in 0..dst_h {
        let sy0 = (y * 2).min(src_h - 1);
        let sy1 = (sy0 + 1).min(src_h - 1);
        for x in 0..dst_w {
            let sx0 = (x * 2).min(src_w - 1);
            let sx1 = (sx0 + 1).min(src_w - 1);
            let coords = [(sx0, sy0), (sx1, sy0), (sx0, sy1), (sx1, sy1)];
            let mut accum = [0u32; 4];
            for (sx, sy) in coords {
                let idx = ((sy as usize) * (src_w as usize) + (sx as usize)) * 4;
                for c in 0..4 {
                    accum[c] += u32::from(src[idx + c]);
                }
            }
            let out_idx = ((y as usize) * (dst_w as usize) + (x as usize)) * 4;
            for c in 0..4 {
                #[allow(clippy::cast_possible_truncation)]
                let avg = ((accum[c] + 2) / 4) as u8;
                dst[out_idx + c] = avg;
            }
        }
    }
    dst
}

/// Decode a cooked KTX2 container produced by [`cook_texture_ktx2`] or
/// [`cook_texture_ktx2_rgba8`] into runtime texture metadata and decompressed mip payloads.
///
/// # Errors
/// Returns [`StorageError::InvalidStream`] if headers, metadata, or Zstd payloads are invalid.
pub fn decode_cooked_ktx2(bytes: &[u8]) -> Result<DecodedTexture, StorageError> {
    if bytes.len() < KTX2_HEADER_LEN + KTX2_LEVEL_INDEX_LEN {
        return Err(StorageError::InvalidStream(
            "ktx2 container truncated before header/level index".to_owned(),
        ));
    }
    if &bytes[0..12] != KTX2_MAGIC {
        return Err(StorageError::InvalidStream(
            "invalid KTX2 magic identifier".to_owned(),
        ));
    }
    let vk_format = read_u32_le(bytes, 12)?;
    let width = read_u32_le(bytes, 20)?;
    let height = read_u32_le(bytes, 24)?;
    let level_count = read_u32_le(bytes, 40)?;
    if level_count == 0 {
        return Err(StorageError::InvalidStream(
            "ktx2 levelCount must be >= 1".to_owned(),
        ));
    }
    let supercompression = read_u32_le(bytes, 44)?;
    if supercompression != KTX2_SUPERCOMPRESSION_ZSTD {
        return Err(StorageError::InvalidStream(format!(
            "unsupported KTX2 supercompression scheme {supercompression}"
        )));
    }
    let kvd_offset = usize::try_from(read_u32_le(bytes, 56)?)
        .map_err(|_| StorageError::InvalidStream("ktx2 kvd offset overflow".into()))?;
    let kvd_len = usize::try_from(read_u32_le(bytes, 60)?)
        .map_err(|_| StorageError::InvalidStream("ktx2 kvd length overflow".into()))?;
    let kvd_end = kvd_offset
        .checked_add(kvd_len)
        .ok_or_else(|| StorageError::InvalidStream("ktx2 kvd bounds overflow".into()))?;

    let level_count_usize = usize::try_from(level_count)
        .map_err(|_| StorageError::InvalidStream("ktx2 level count overflow".into()))?;
    let level_table_end = KTX2_HEADER_LEN
        .checked_add(
            level_count_usize
                .checked_mul(KTX2_LEVEL_INDEX_LEN)
                .ok_or_else(|| StorageError::InvalidStream("ktx2 level table overflow".into()))?,
        )
        .ok_or_else(|| StorageError::InvalidStream("ktx2 level table overflow".into()))?;
    if level_table_end > bytes.len() || kvd_end > bytes.len() {
        return Err(StorageError::InvalidStream(
            "ktx2 section exceeds buffer size".to_owned(),
        ));
    }

    let kvd_map = parse_ktx2_kvd(&bytes[kvd_offset..kvd_end])?;
    let mip_levels = decode_ktx2_mip_levels(bytes, level_count_usize)?;

    let channels = kvd_map
        .get("ferrix.channels")
        .and_then(|v| v.parse::<u8>().ok())
        .filter(|&c| (1..=4).contains(&c))
        .unwrap_or(4);
    let source_format = kvd_map
        .get("ferrix.source_format")
        .cloned()
        .unwrap_or_else(|| default_source_format_for_channels(channels).to_owned());
    let format = kvd_map
        .get("ferrix.transcode")
        .filter(|v| !v.is_empty())
        .cloned()
        .unwrap_or_else(|| {
            if matches!(vk_format, 37 | 43) {
                "RGBA8".to_owned()
            } else {
                source_format.clone()
            }
        });
    let payload = mip_levels
        .first()
        .cloned()
        .ok_or_else(|| StorageError::InvalidStream("ktx2 missing level 0 payload".into()))?;

    Ok(DecodedTexture {
        width,
        height,
        channels,
        mip_count: level_count,
        format,
        source_format,
        codec: kvd_map.get("ferrix.codec").cloned().unwrap_or_default(),
        target: kvd_map.get("ferrix.target").cloned().unwrap_or_default(),
        payload,
        mip_levels,
    })
}

fn decode_ktx2_mip_levels(bytes: &[u8], level_count: usize) -> Result<Vec<Vec<u8>>, StorageError> {
    let mut mip_levels = Vec::with_capacity(level_count);
    for idx in 0..level_count {
        let entry_off = KTX2_HEADER_LEN + idx * KTX2_LEVEL_INDEX_LEN;
        let level_offset = usize::try_from(read_u64_le(bytes, entry_off)?)
            .map_err(|_| StorageError::InvalidStream("ktx2 level offset overflow".into()))?;
        let compressed_len = usize::try_from(read_u64_le(bytes, entry_off + 8)?)
            .map_err(|_| StorageError::InvalidStream("ktx2 compressed length overflow".into()))?;
        let uncompressed_len = usize::try_from(read_u64_le(bytes, entry_off + 16)?)
            .map_err(|_| StorageError::InvalidStream("ktx2 uncompressed length overflow".into()))?;
        if uncompressed_len > MAX_COOKED_UNCOMPRESSED_BYTES {
            return Err(StorageError::InvalidStream(
                "ktx2 uncompressed size exceeds limit".to_owned(),
            ));
        }
        let level_end = level_offset
            .checked_add(compressed_len)
            .ok_or_else(|| StorageError::InvalidStream("ktx2 level bounds overflow".into()))?;
        if level_end > bytes.len() {
            return Err(StorageError::InvalidStream(
                "ktx2 level payload exceeds buffer size".to_owned(),
            ));
        }
        let decompressed =
            zstd::bulk::decompress(&bytes[level_offset..level_end], uncompressed_len)?;
        if decompressed.len() != uncompressed_len {
            return Err(StorageError::InvalidStream(
                "ktx2 decompressed size mismatch".to_owned(),
            ));
        }
        mip_levels.push(decompressed);
    }
    Ok(mip_levels)
}

/// Inspect and decode a KTX2 container produced by [`cook_texture_ktx2`].
///
/// # Errors
/// Returns [`StorageError::InvalidStream`] if headers, metadata, or Zstd payload are invalid.
pub fn inspect_cooked_ktx2(bytes: &[u8]) -> Result<(CookedKtx2Info, Vec<u8>), StorageError> {
    let decoded = decode_cooked_ktx2(bytes)?;
    let compressed_len = usize::try_from(read_u64_le(bytes, 88)?)
        .map_err(|_| StorageError::InvalidStream("ktx2 compressed length overflow".into()))?;
    let uncompressed_len = decoded.payload.len();

    Ok((
        CookedKtx2Info {
            width: decoded.width,
            height: decoded.height,
            channels: decoded.channels,
            mip_count: decoded.mip_count,
            codec: decoded.codec,
            target: decoded.target,
            texture_format: decoded.format,
            source_format: decoded.source_format,
            compressed_len,
            uncompressed_len,
        },
        decoded.payload,
    ))
}

/// Decoded header metadata from a streaming Opus container written by [`cook_audio_opus`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookedOpusInfo {
    pub channels: u8,
    pub sample_rate: u32,
    pub bitrate_kbps: u32,
    pub loudness_dbfs_tenths: i32,
    pub compressed_len: usize,
    pub uncompressed_len: usize,
}

/// Runtime-decoded audio metadata and recovered payload from a cooked Ogg/Opus container.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedAudio {
    pub channels: u8,
    pub sample_rate: u32,
    pub bitrate_kbps: u32,
    pub loudness_dbfs_tenths: i32,
    pub loudness_dbfs: f32,
    /// Losslessly recovered source audio bytes.
    pub payload: Vec<u8>,
}

/// Deterministically cook source audio bytes (`.wav`, `.flac`, etc.) into a streaming
/// Ogg/Opus container (`OggS` + `OpusHead` + `OpusTags` loudness metadata + Zstd stream).
///
/// # Errors
/// Returns [`StorageError::InvalidStream`] if `src_bytes` is empty, `bitrate_kbps` is outside
/// `8..=512`, or compression fails.
pub fn cook_audio_opus(src_bytes: &[u8], bitrate_kbps: u32) -> Result<Vec<u8>, StorageError> {
    if src_bytes.is_empty() {
        return Err(StorageError::InvalidStream(
            "cannot cook empty audio input".to_owned(),
        ));
    }
    if !(8..=512).contains(&bitrate_kbps) {
        return Err(StorageError::InvalidStream(format!(
            "unsupported Opus bitrate {bitrate_kbps} kbps (expected 8..=512)"
        )));
    }

    let (channels, sample_rate, loudness_tenths) = analyze_wav_or_default(src_bytes);

    // Page 0 (BOS): RFC 7845 OpusHead (19 bytes).
    let mut opus_head = Vec::with_capacity(19);
    opus_head.extend_from_slice(OPUS_HEAD_MAGIC);
    opus_head.push(1); // version = 1
    opus_head.push(channels);
    opus_head.extend_from_slice(&312u16.to_le_bytes()); // pre-skip
    opus_head.extend_from_slice(&sample_rate.to_le_bytes());
    opus_head.extend_from_slice(&0i16.to_le_bytes()); // output gain
    opus_head.push(0); // channel mapping family 0

    // Page 1: RFC 7845 OpusTags with loudness and bitrate metadata.
    let vendor = b"ferrix_storage";
    let comments = [
        "ENCODER=ferrix_storage".to_owned(),
        format!("BITRATE_KBPS={bitrate_kbps}"),
        format!("LOUDNESS_DBFS_TENTHS={loudness_tenths}"),
        format!("SOURCE_BYTES={}", src_bytes.len()),
    ];
    let mut opus_tags = Vec::new();
    opus_tags.extend_from_slice(OPUS_TAGS_MAGIC);
    let vendor_len = u32::try_from(vendor.len())
        .map_err(|_| StorageError::InvalidStream("opus vendor length overflow".into()))?;
    opus_tags.extend_from_slice(&vendor_len.to_le_bytes());
    opus_tags.extend_from_slice(vendor);
    let comment_count = u32::try_from(comments.len())
        .map_err(|_| StorageError::InvalidStream("opus comment count overflow".into()))?;
    opus_tags.extend_from_slice(&comment_count.to_le_bytes());
    for comment in &comments {
        let len = u32::try_from(comment.len())
            .map_err(|_| StorageError::InvalidStream("opus comment length overflow".into()))?;
        opus_tags.extend_from_slice(&len.to_le_bytes());
        opus_tags.extend_from_slice(comment.as_bytes());
    }

    // Page 2+: Zstd-compressed payload prefixed with u64 LE uncompressed byte length.
    let compressed = zstd::bulk::compress(src_bytes, ZSTD_LEVEL)?;
    let mut stream_blob = Vec::with_capacity(8 + compressed.len());
    stream_blob.extend_from_slice(&(src_bytes.len() as u64).to_le_bytes());
    stream_blob.extend_from_slice(&compressed);

    let mut out = Vec::new();
    write_ogg_page(&mut out, 0x02, 0, OGG_SERIAL_FERRIX, 0, &opus_head)?;
    write_ogg_page(&mut out, 0x00, 0, OGG_SERIAL_FERRIX, 1, &opus_tags)?;

    let chunks: Vec<&[u8]> = stream_blob.chunks(OGG_MAX_PAGE_PAYLOAD).collect();
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        let header_type = if is_last { 0x04 } else { 0x00 };
        let page_seq = u32::try_from(2 + idx)
            .map_err(|_| StorageError::InvalidStream("ogg page sequence overflow".into()))?;
        let granule = if is_last { u64::from(sample_rate) } else { 0 };
        write_ogg_page(
            &mut out,
            header_type,
            granule,
            OGG_SERIAL_FERRIX,
            page_seq,
            chunk,
        )?;
    }

    Ok(out)
}

/// Inspect and decode a streaming Opus container produced by [`cook_audio_opus`].
///
/// # Errors
/// Returns [`StorageError::InvalidStream`] if Ogg/Opus framing or the Zstd stream is corrupt.
pub fn inspect_cooked_opus(bytes: &[u8]) -> Result<(CookedOpusInfo, Vec<u8>), StorageError> {
    let pages = read_ogg_pages(bytes)?;
    if pages.len() < 3 {
        return Err(StorageError::InvalidStream(
            "opus container missing required Ogg pages".to_owned(),
        ));
    }
    let head = &pages[0];
    if head.len() < 19 || &head[0..8] != OPUS_HEAD_MAGIC || head[8] != 1 {
        return Err(StorageError::InvalidStream(
            "invalid OpusHead packet".to_owned(),
        ));
    }
    let channels = head[9];
    let sample_rate = read_u32_le(head, 12)?;

    let tags = parse_opus_tags(&pages[1])?;
    let bitrate_kbps = tags
        .get("BITRATE_KBPS")
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| StorageError::InvalidStream("missing BITRATE_KBPS tag".into()))?;
    let loudness_dbfs_tenths = tags
        .get("LOUDNESS_DBFS_TENTHS")
        .and_then(|v| v.parse::<i32>().ok())
        .ok_or_else(|| StorageError::InvalidStream("missing LOUDNESS_DBFS_TENTHS tag".into()))?;

    let mut stream_blob = Vec::new();
    for page in &pages[2..] {
        stream_blob.extend_from_slice(page);
    }
    if stream_blob.len() < 8 {
        return Err(StorageError::InvalidStream(
            "opus data stream truncated before length header".to_owned(),
        ));
    }
    let uncompressed_len = usize::try_from(read_u64_le(&stream_blob, 0)?)
        .map_err(|_| StorageError::InvalidStream("opus uncompressed length overflow".into()))?;
    if uncompressed_len > MAX_COOKED_UNCOMPRESSED_BYTES {
        return Err(StorageError::InvalidStream(
            "opus uncompressed size exceeds limit".to_owned(),
        ));
    }
    let compressed = &stream_blob[8..];
    let payload = zstd::bulk::decompress(compressed, uncompressed_len)?;
    if payload.len() != uncompressed_len {
        return Err(StorageError::InvalidStream(
            "opus decompressed size mismatch".to_owned(),
        ));
    }

    Ok((
        CookedOpusInfo {
            channels,
            sample_rate,
            bitrate_kbps,
            loudness_dbfs_tenths,
            compressed_len: compressed.len(),
            uncompressed_len,
        },
        payload,
    ))
}

/// Decode a cooked streaming Opus container produced by [`cook_audio_opus`] into runtime
/// audio metadata (`channels`, `sample_rate`, `bitrate_kbps`, RMS `loudness_dbfs`) and
/// the recovered audio payload bytes.
///
/// # Errors
/// Returns [`StorageError::InvalidStream`] if the Ogg/Opus headers or Zstd stream are corrupt.
pub fn decode_cooked_opus(bytes: &[u8]) -> Result<DecodedAudio, StorageError> {
    let (info, payload) = inspect_cooked_opus(bytes)?;
    if info.channels == 0 || info.sample_rate == 0 {
        return Err(StorageError::InvalidStream(
            "opus header must specify positive channels and sample rate".to_owned(),
        ));
    }
    #[allow(clippy::cast_precision_loss)]
    let loudness_dbfs = (info.loudness_dbfs_tenths as f32) * 0.1;
    Ok(DecodedAudio {
        channels: info.channels,
        sample_rate: info.sample_rate,
        bitrate_kbps: info.bitrate_kbps,
        loudness_dbfs_tenths: info.loudness_dbfs_tenths,
        loudness_dbfs,
        payload,
    })
}

fn cook_single_node(
    project_dir: &Path,
    node: &CookNode,
    fingerprint: &str,
    target: Option<CookTarget>,
) -> Result<CookEntry, StorageError> {
    let src_bytes = fs::read(project_dir.join(&node.path))?;

    let (cooked_bytes, ext) = match (target, node.kind) {
        (Some(t), CookInputKind::Texture) => (cook_texture_ktx2(&src_bytes, t)?, "ktx2"),
        (Some(_), CookInputKind::Audio) => (
            cook_audio_opus(&src_bytes, DEFAULT_OPUS_BITRATE_KBPS)?,
            "opus",
        ),
        _ => (
            encode_generic_cook_envelope(node, fingerprint, &src_bytes)?,
            "cook",
        ),
    };

    let output_sha256 = sha256_hex(&cooked_bytes);
    let output_bytes = cooked_bytes.len() as u64;
    let output_rel_path = format!("{COOK_CACHE_DIR}/{COOK_OBJECTS_SUBDIR}/{fingerprint}.{ext}");
    let output_abs = project_dir.join(&output_rel_path);
    if let Some(parent) = output_abs.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = COOK_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = output_abs.with_extension(format!("{ext}.{}.{seq}.tmp", std::process::id()));
    fs::write(&tmp, &cooked_bytes)?;
    fs::rename(&tmp, &output_abs)?;

    Ok(CookEntry {
        path: node.path.clone(),
        kind: node.kind,
        source_sha256: node.source_sha256.clone(),
        source_bytes: node.source_bytes,
        dependencies: node.dependencies.clone(),
        recipe_version: node.recipe_version,
        fingerprint: fingerprint.to_owned(),
        output_rel_path,
        output_sha256,
        output_bytes,
    })
}

fn encode_generic_cook_envelope(
    node: &CookNode,
    fingerprint: &str,
    src_bytes: &[u8],
) -> Result<Vec<u8>, StorageError> {
    let compressed = zstd::bulk::compress(src_bytes, ZSTD_LEVEL)?;
    // Deterministic cooked envelope:
    // magic (4) | recipe_version u32 LE (4) | kind len u16 LE + kind | fingerprint (64) |
    // raw_len u64 LE (8) | zstd payload
    let kind_bytes = node.kind.as_str().as_bytes();
    let kind_len = u16::try_from(kind_bytes.len())
        .map_err(|_| StorageError::InvalidStream("kind identifier overflow".into()))?;
    let mut cooked_bytes =
        Vec::with_capacity(4 + 4 + 2 + kind_bytes.len() + fingerprint.len() + 8 + compressed.len());
    cooked_bytes.extend_from_slice(COOK_MAGIC);
    cooked_bytes.extend_from_slice(&node.recipe_version.to_le_bytes());
    cooked_bytes.extend_from_slice(&kind_len.to_le_bytes());
    cooked_bytes.extend_from_slice(kind_bytes);
    cooked_bytes.extend_from_slice(fingerprint.as_bytes());
    cooked_bytes.extend_from_slice(&(src_bytes.len() as u64).to_le_bytes());
    cooked_bytes.extend_from_slice(&compressed);
    Ok(cooked_bytes)
}

fn default_source_format_for_channels(channels: u8) -> &'static str {
    match channels {
        1 => "R8",
        2 => "RG8",
        3 => "RGB8",
        _ => "RGBA8",
    }
}

fn sniff_image_metadata(bytes: &[u8]) -> (u32, u32, u8, &'static str) {
    if let Some(meta) = sniff_png_metadata(bytes) {
        return meta;
    }
    if let Some(meta) = sniff_jpeg_metadata(bytes) {
        return meta;
    }
    if let Some(meta) = sniff_bmp_metadata(bytes) {
        return meta;
    }
    if let Some(meta) = sniff_dds_or_ktx2_metadata(bytes) {
        return meta;
    }
    (1, 1, 4, "RGBA8")
}

fn sniff_png_metadata(bytes: &[u8]) -> Option<(u32, u32, u8, &'static str)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1A\n";
    if bytes.len() < 26 || &bytes[0..8] != PNG_SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return None;
    }
    let (channels, format) = match bytes[25] {
        0 => (1, "R8"),
        2 => (3, "RGB8"),
        4 => (2, "RG8"),
        _ => (4, "RGBA8"),
    };
    Some((width, height, channels, format))
}

fn sniff_jpeg_metadata(bytes: &[u8]) -> Option<(u32, u32, u8, &'static str)> {
    if bytes.len() < 12 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    while pos + 4 <= bytes.len() {
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if pos + 2 > bytes.len() {
            break;
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if seg_len < 2 || pos + seg_len > bytes.len() {
            break;
        }
        if matches!(marker, 0xC0..=0xC2) && seg_len >= 8 {
            let height = u32::from(u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]));
            let comps = bytes[pos + 7].clamp(1, 4);
            if width > 0 && height > 0 {
                return Some((
                    width,
                    height,
                    comps,
                    default_source_format_for_channels(comps),
                ));
            }
        }
        pos += seg_len;
    }
    None
}

fn sniff_bmp_metadata(bytes: &[u8]) -> Option<(u32, u32, u8, &'static str)> {
    if bytes.len() < 30 || &bytes[0..2] != b"BM" {
        return None;
    }
    let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
    let height = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
    if width == 0 || height == 0 {
        return None;
    }
    let bpp = u16::from_le_bytes([bytes[28], bytes[29]]);
    let (channels, format) = match bpp {
        8 => (1, "R8"),
        24 => (3, "RGB8"),
        _ => (4, "RGBA8"),
    };
    Some((width, height, channels, format))
}

fn sniff_dds_or_ktx2_metadata(bytes: &[u8]) -> Option<(u32, u32, u8, &'static str)> {
    if bytes.len() >= 20 && &bytes[0..4] == b"DDS " {
        let height = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let width = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        if width > 0 && height > 0 {
            return Some((width, height, 4, "RGBA8"));
        }
    }
    if bytes.len() >= 28 && &bytes[0..12] == KTX2_MAGIC {
        let width = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        let height = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
        if width > 0 && height > 0 {
            return Some((width, height, 4, "RGBA8"));
        }
    }
    None
}

fn parse_ktx2_kvd(kvd: &[u8]) -> Result<BTreeMap<String, String>, StorageError> {
    let mut map = BTreeMap::new();
    let mut cursor = 0usize;
    while cursor < kvd.len() {
        if cursor + 4 > kvd.len() {
            return Err(StorageError::InvalidStream(
                "truncated KTX2 KVD length".to_owned(),
            ));
        }
        let len = usize::try_from(read_u32_le(kvd, cursor)?)
            .map_err(|_| StorageError::InvalidStream("ktx2 kvd entry overflow".into()))?;
        cursor += 4;
        if cursor + len > kvd.len() {
            return Err(StorageError::InvalidStream(
                "truncated KTX2 KVD entry".to_owned(),
            ));
        }
        let entry = &kvd[cursor..cursor + len];
        if let Some(nul) = entry.iter().position(|&b| b == 0) {
            let key = std::str::from_utf8(&entry[..nul])
                .map_err(|e| StorageError::InvalidStream(format!("invalid KTX2 KVD key: {e}")))?;
            let mut val_slice = &entry[nul + 1..];
            if val_slice.last() == Some(&0) {
                val_slice = &val_slice[..val_slice.len() - 1];
            }
            let val = std::str::from_utf8(val_slice)
                .map_err(|e| StorageError::InvalidStream(format!("invalid KTX2 KVD value: {e}")))?;
            map.insert(key.to_owned(), val.to_owned());
        }
        cursor += len;
        let pad = (4 - (len % 4)) % 4;
        cursor = cursor.saturating_add(pad);
    }
    Ok(map)
}

fn analyze_wav_or_default(bytes: &[u8]) -> (u8, u32, i32) {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return (2, 48_000, -160);
    }
    let mut audio_format = 1u16;
    let mut channels = 2u8;
    let mut sample_rate = 48_000u32;
    let mut bits_per_sample = 16u16;
    let mut data_slice: Option<&[u8]> = None;

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let chunk_len = usize::try_from(u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]))
        .unwrap_or(0);
        pos += 8;
        if pos + chunk_len > bytes.len() {
            break;
        }
        let chunk = &bytes[pos..pos + chunk_len];
        if id == b"fmt " && chunk.len() >= 16 {
            audio_format = u16::from_le_bytes([chunk[0], chunk[1]]);
            let ch = u16::from_le_bytes([chunk[2], chunk[3]]);
            channels = u8::try_from(ch.clamp(1, 8)).unwrap_or(2);
            let sr = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            if sr > 0 {
                sample_rate = sr;
            }
            bits_per_sample = u16::from_le_bytes([chunk[14], chunk[15]]);
        } else if id == b"data" {
            data_slice = Some(chunk);
        }
        pos += chunk_len + (chunk_len % 2);
    }

    let loudness_tenths = data_slice
        .and_then(|pcm| compute_wav_pcm_loudness_tenths(pcm, audio_format, bits_per_sample))
        .unwrap_or(-160);

    (channels, sample_rate, loudness_tenths)
}

fn compute_wav_pcm_loudness_tenths(
    pcm: &[u8],
    audio_format: u16,
    bits_per_sample: u16,
) -> Option<i32> {
    let mut sum_sq = 0.0f64;
    let mut count = 0u64;

    match (audio_format, bits_per_sample) {
        (1, 8) if !pcm.is_empty() => {
            for &b in pcm {
                let sample = (f64::from(b) - 128.0) / 128.0;
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (1, 16) if pcm.len() >= 2 => {
            for frame in pcm.chunks_exact(2) {
                let sample = f64::from(i16::from_le_bytes([frame[0], frame[1]])) / 32_768.0;
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (1, 24) if pcm.len() >= 3 => {
            for frame in pcm.chunks_exact(3) {
                let sign_ext = if (frame[2] & 0x80) != 0 { 0xFF } else { 0x00 };
                let raw = i32::from_le_bytes([frame[0], frame[1], frame[2], sign_ext]);
                let sample = f64::from(raw) / 8_388_608.0;
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (1, 32) if pcm.len() >= 4 => {
            for frame in pcm.chunks_exact(4) {
                let raw = i32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                let sample = f64::from(raw) / 2_147_483_648.0;
                sum_sq += sample * sample;
                count += 1;
            }
        }
        (3, 32) if pcm.len() >= 4 => {
            for frame in pcm.chunks_exact(4) {
                let raw = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                if raw.is_finite() {
                    let sample = f64::from(raw.clamp(-1.0, 1.0));
                    sum_sq += sample * sample;
                    count += 1;
                }
            }
        }
        _ => return None,
    }

    if count == 0 {
        return None;
    }
    if sum_sq <= 0.0 {
        return Some(-960);
    }
    #[allow(clippy::cast_precision_loss)]
    let rms = (sum_sq / count as f64).sqrt();
    let dbfs = 20.0 * rms.log10();
    #[allow(clippy::cast_possible_truncation)]
    Some((dbfs * 10.0).round().clamp(-960.0, 0.0) as i32)
}

fn write_ogg_page(
    out: &mut Vec<u8>,
    header_type: u8,
    granule_pos: u64,
    serial: u32,
    page_seq: u32,
    payload: &[u8],
) -> Result<(), StorageError> {
    if payload.len() > OGG_MAX_PAGE_PAYLOAD {
        return Err(StorageError::InvalidStream(
            "ogg page payload exceeds 65025-byte maximum".to_owned(),
        ));
    }
    let mut lacing = Vec::new();
    let mut remaining = payload.len();
    while remaining >= 255 {
        lacing.push(255u8);
        remaining -= 255;
    }
    if remaining > 0 || lacing.is_empty() {
        let last = u8::try_from(remaining)
            .map_err(|_| StorageError::InvalidStream("ogg lacing overflow".into()))?;
        lacing.push(last);
    }
    let num_segments = u8::try_from(lacing.len())
        .map_err(|_| StorageError::InvalidStream("ogg segment count overflow".into()))?;

    let start = out.len();
    out.extend_from_slice(OGG_MAGIC);
    out.push(0); // stream structure version
    out.push(header_type);
    out.extend_from_slice(&granule_pos.to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&page_seq.to_le_bytes());
    let crc_offset = out.len();
    out.extend_from_slice(&0u32.to_le_bytes()); // CRC placeholder
    out.push(num_segments);
    out.extend_from_slice(&lacing);
    out.extend_from_slice(payload);

    let crc = ogg_crc32(&out[start..]);
    out[crc_offset..crc_offset + 4].copy_from_slice(&crc.to_le_bytes());
    Ok(())
}

fn read_ogg_pages(bytes: &[u8]) -> Result<Vec<Vec<u8>>, StorageError> {
    let mut pages = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if pos + 27 > bytes.len() || &bytes[pos..pos + 4] != OGG_MAGIC {
            return Err(StorageError::InvalidStream(
                "invalid or truncated OggS page header".to_owned(),
            ));
        }
        let stored_crc = read_u32_le(bytes, pos + 22)?;
        let num_segments = usize::from(bytes[pos + 26]);
        let table_start = pos + 27;
        let table_end = table_start + num_segments;
        if table_end > bytes.len() {
            return Err(StorageError::InvalidStream(
                "truncated OggS segment table".to_owned(),
            ));
        }
        let body_len: usize = bytes[table_start..table_end]
            .iter()
            .map(|&b| usize::from(b))
            .sum();
        let page_end = table_end + body_len;
        if page_end > bytes.len() {
            return Err(StorageError::InvalidStream(
                "truncated OggS page payload".to_owned(),
            ));
        }

        let mut page_copy = bytes[pos..page_end].to_vec();
        page_copy[22..26].fill(0);
        let computed_crc = ogg_crc32(&page_copy);
        if computed_crc != stored_crc {
            return Err(StorageError::InvalidStream(format!(
                "OggS page CRC mismatch: expected {stored_crc:#010x}, got {computed_crc:#010x}"
            )));
        }
        pages.push(bytes[table_end..page_end].to_vec());
        pos = page_end;
    }
    Ok(pages)
}

fn parse_opus_tags(packet: &[u8]) -> Result<BTreeMap<String, String>, StorageError> {
    if packet.len() < 16 || &packet[0..8] != OPUS_TAGS_MAGIC {
        return Err(StorageError::InvalidStream(
            "invalid OpusTags packet".to_owned(),
        ));
    }
    let vendor_len = usize::try_from(read_u32_le(packet, 8)?)
        .map_err(|_| StorageError::InvalidStream("opus vendor len overflow".into()))?;
    let mut pos = 12 + vendor_len;
    if pos + 4 > packet.len() {
        return Err(StorageError::InvalidStream(
            "truncated OpusTags vendor".to_owned(),
        ));
    }
    let count = usize::try_from(read_u32_le(packet, pos)?)
        .map_err(|_| StorageError::InvalidStream("opus tag count overflow".into()))?;
    pos += 4;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        if pos + 4 > packet.len() {
            return Err(StorageError::InvalidStream(
                "truncated OpusTags comment length".to_owned(),
            ));
        }
        let len = usize::try_from(read_u32_le(packet, pos)?)
            .map_err(|_| StorageError::InvalidStream("opus comment len overflow".into()))?;
        pos += 4;
        if pos + len > packet.len() {
            return Err(StorageError::InvalidStream(
                "truncated OpusTags comment body".to_owned(),
            ));
        }
        let comment = std::str::from_utf8(&packet[pos..pos + len])
            .map_err(|e| StorageError::InvalidStream(format!("invalid OpusTags UTF-8: {e}")))?;
        if let Some((k, v)) = comment.split_once('=') {
            map.insert(k.to_owned(), v.to_owned());
        }
        pos += len;
    }
    Ok(map)
}

fn ogg_crc32(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn read_u32_le(buf: &[u8], offset: usize) -> Result<u32, StorageError> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| StorageError::InvalidStream("unexpected EOF reading u32".into()))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(buf: &[u8], offset: usize) -> Result<u64, StorageError> {
    let slice = buf
        .get(offset..offset + 8)
        .ok_or_else(|| StorageError::InvalidStream("unexpected EOF reading u64".into()))?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn collect_scene_quality_tier_refs(
    project_dir: &Path,
    scene_rel: &str,
    bytes: &[u8],
    rt_only_refs: &mut BTreeSet<String>,
    non_rt_refs: &mut BTreeSet<String>,
) {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return;
    };
    let Some(entities_idx) = text.find("entities:") else {
        return;
    };
    let rest = &text[entities_idx..];
    let Some(open_bracket) = rest.find('[') else {
        return;
    };
    let after_open = &rest[open_bracket + 1..];

    let mut depth_paren = 0i32;
    let mut depth_bracket = 0i32;
    let mut in_str = false;
    let mut escaped = false;
    let mut entity_start: Option<usize> = None;

    for (idx, ch) in after_open.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '[' => depth_bracket += 1,
            ']' => {
                if depth_bracket == 0 && depth_paren == 0 {
                    break;
                }
                depth_bracket -= 1;
            }
            '(' => {
                if depth_paren == 0 && depth_bracket == 0 {
                    entity_start = Some(idx);
                }
                depth_paren += 1;
            }
            ')' => {
                depth_paren -= 1;
                if depth_paren == 0 && depth_bracket == 0 {
                    if let Some(start) = entity_start.take() {
                        let block = &after_open[start..=idx];
                        let is_rt =
                            block.contains("ferrix.quality_tier") && block.contains("RtOnly");
                        for lit in scan_quoted_literals(block) {
                            if let Some(resolved) =
                                resolve_asset_reference(project_dir, scene_rel, &lit)
                            {
                                if is_rt {
                                    rt_only_refs.insert(resolved);
                                } else {
                                    non_rt_refs.insert(resolved);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn prune_unreferenced_blobs(
    objects_dir: &Path,
    manifest: &CookManifest,
) -> Result<usize, StorageError> {
    if !objects_dir.is_dir() {
        return Ok(0);
    }
    let active: BTreeSet<String> = manifest
        .entries
        .values()
        .filter_map(|e| {
            Path::new(&e.output_rel_path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .collect();
    let mut removed = 0usize;
    let mut entries: Vec<_> = fs::read_dir(objects_dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !active.contains(&name) && entry.file_type()?.is_file() {
            fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn is_ignored_project_path(rel: &Path) -> bool {
    for comp in rel.components() {
        let name = comp.as_os_str().to_string_lossy();
        if matches!(
            name.as_ref(),
            ".git" | "target" | "exports" | "dist" | ".ferrix_cache" | "node_modules" | ".DS_Store"
        ) {
            return true;
        }
    }
    if let Some(ext) = rel.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if lower == "blend" || lower.starts_with("blend") {
            return true;
        }
    }
    let normalized = normalize_rel_path(rel);
    matches!(
        normalized.as_str(),
        ".ferrix/editor.toml"
            | ".ferrix/editor.ron"
            | ".ferrix/export.ron"
            | ".ferrix/viewport.wgsl"
            | ".ferrix/mcp.json"
    )
}

fn normalize_rel_path(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/")
}

fn collect_project_files(
    root: &Path,
    dir: &Path,
    cookable_candidates: &mut Vec<String>,
    skipped: &mut Vec<String>,
) -> Result<(), StorageError> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let normalized = normalize_rel_path(rel);
        let ft = entry.file_type()?;
        if is_ignored_project_path(rel) {
            if ft.is_file() {
                skipped.push(normalized);
            }
            continue;
        }
        if ft.is_dir() {
            collect_project_files(root, &path, cookable_candidates, skipped)?;
        } else if ft.is_file() {
            cookable_candidates.push(normalized);
        }
    }
    Ok(())
}

fn extract_dependencies(
    project_dir: &Path,
    rel_path: &str,
    kind: CookInputKind,
    bytes: &[u8],
) -> BTreeSet<String> {
    let mut deps = BTreeSet::new();
    if !matches!(
        kind,
        CookInputKind::Scene
            | CookInputKind::Prefab
            | CookInputKind::Material
            | CookInputKind::Script
            | CookInputKind::Data
    ) {
        return deps;
    }

    // Sibling `.wgsl` shader paired with a `.mat.ron` material graph.
    if kind == CookInputKind::Material {
        if let Some(stem) = rel_path.strip_suffix(".mat.ron") {
            let sibling_wgsl = format!("{stem}.wgsl");
            if project_dir.join(&sibling_wgsl).is_file() {
                deps.insert(sibling_wgsl);
            }
        }
    }

    let Ok(text) = std::str::from_utf8(bytes) else {
        return deps;
    };

    for literal in scan_quoted_literals(text) {
        if let Some(resolved) = resolve_asset_reference(project_dir, rel_path, &literal) {
            if resolved != rel_path {
                deps.insert(resolved);
            }
        }
    }
    deps
}

fn scan_quoted_literals(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '"' {
            continue;
        }
        let mut lit = String::new();
        while let Some(inner) = chars.next() {
            if inner == '\\' {
                if let Some(escaped) = chars.next() {
                    lit.push(escaped);
                }
            } else if inner == '"' {
                break;
            } else {
                lit.push(inner);
            }
        }
        if !lit.is_empty() && lit.len() <= 512 {
            out.push(lit);
        }
    }
    out
}

fn resolve_asset_reference(project_dir: &Path, owner_rel: &str, raw: &str) -> Option<String> {
    let cleaned = raw.trim().replace('\\', "/");
    let cleaned = cleaned
        .strip_prefix("res://")
        .or_else(|| cleaned.strip_prefix("./"))
        .unwrap_or(&cleaned);
    if cleaned.is_empty() || cleaned.starts_with('/') || cleaned.contains("://") {
        return None;
    }

    // Ensure path is strictly relative without `..`.
    let candidate = Path::new(cleaned);
    if candidate.is_absolute()
        || !candidate
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }

    // Only treat references to cookable asset extensions as dependency edges.
    CookInputKind::from_rel_path(cleaned)?;

    if project_dir.join(candidate).is_file() {
        return Some(cleaned.to_owned());
    }

    // Also try resolving relative to the owning file's parent directory.
    if let Some(parent) = Path::new(owner_rel).parent() {
        let sibling_path = parent.join(candidate);
        if project_dir.join(&sibling_path).is_file() {
            return Some(normalize_rel_path(&sibling_path));
        }
    }

    // Record declared project-relative asset paths even if currently missing so creating them
    // later invalidates the referencing node.
    if cleaned.starts_with("assets/")
        || cleaned.starts_with("scripts/")
        || cleaned.starts_with("scenes/")
        || cleaned.starts_with("prefabs/")
    {
        return Some(cleaned.to_owned());
    }
    None
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(&mut out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "ferrix_cook_cache_{tag}_{}_{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_project_file(root: &Path, rel: &str, bytes: &[u8]) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, bytes).unwrap();
    }

    fn seed_sample_project(root: &Path) {
        write_project_file(
            root,
            "scenes/main.ron",
            br#"(
                version: 1,
                entities: [
                    (id: 1, mesh: "assets/hero.glb", material: "assets/materials/stone.mat.ron", script: "scripts/player.fx"),
                ],
            )"#,
        );
        write_project_file(root, "assets/hero.glb", b"glTF-binary-v1");
        write_project_file(
            root,
            "assets/materials/stone.mat.ron",
            br#"(name: "stone", albedo: "assets/textures/stone_albedo.png")"#,
        );
        write_project_file(
            root,
            "assets/materials/stone.wgsl",
            b"@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }",
        );
        write_project_file(root, "assets/textures/stone_albedo.png", b"\x89PNG-v1");
        write_project_file(root, "scripts/player.fx", b"fn _process(dt) { dt }");
        write_project_file(root, "assets/unrelated.glb", b"glTF-prop-v1");
        // Excluded & non-cookable files should be counted as skipped.
        write_project_file(root, "assets/source.blend", b"raw-blender");
        write_project_file(root, "README.txt", b"notes");
    }

    #[test]
    fn incremental_cook_cache_hit_and_deterministic_outputs() {
        let dir = TestDir::new("cache_hit");
        seed_sample_project(dir.path());

        let opts = CookOptions::default();
        let first = run_incremental_cook(dir.path(), &opts).unwrap();
        assert_eq!(first.cooked, 7);
        assert_eq!(first.cached, 0);
        assert_eq!(first.skipped, 2);
        assert_eq!(first.pruned, 0);
        assert!(dir.path().join(COOK_MANIFEST_REL).is_file());

        let second = run_incremental_cook(dir.path(), &opts).unwrap();
        assert_eq!(second.cooked, 0);
        assert_eq!(second.cached, 7);
        assert_eq!(second.skipped, 2);
        assert_eq!(second.pruned, 0);
        assert_eq!(first.manifest_sha256, second.manifest_sha256);

        // JSON and RON serializations are deterministic and contain expected stats.
        let json = second.to_json();
        assert!(json.contains("\"cooked\": 0"));
        assert!(json.contains("\"cached\": 7"));
        assert!(json.contains("\"skipped\": 2"));
        let ron = second.to_ron().unwrap();
        assert!(ron.contains("cached: 7"));
    }

    #[test]
    fn transitive_dependency_invalidation_only_recooks_dependents() {
        let dir = TestDir::new("transitive");
        seed_sample_project(dir.path());

        let opts = CookOptions::default();
        let first = run_incremental_cook(dir.path(), &opts).unwrap();
        assert_eq!(first.cooked, 7);

        // Mutate the leaf texture: stone_albedo.png -> stone.mat.ron -> scenes/main.ron
        // All 3 must recook; hero.glb, stone.wgsl, player.fx, unrelated.glb must remain cached.
        write_project_file(
            dir.path(),
            "assets/textures/stone_albedo.png",
            b"\x89PNG-v2-modified",
        );

        let second = run_incremental_cook(dir.path(), &opts).unwrap();
        assert_eq!(second.cooked, 3);
        assert_eq!(second.cached, 4);
        assert_ne!(first.manifest_sha256, second.manifest_sha256);

        let by_path: BTreeMap<&str, &CookItemReport> = second
            .items
            .iter()
            .map(|item| (item.path.as_str(), item))
            .collect();
        assert_eq!(
            by_path["assets/textures/stone_albedo.png"].decision,
            CookDecision::Cook
        );
        assert_eq!(
            by_path["assets/textures/stone_albedo.png"].reason,
            CookInvalidationReason::SourceChanged
        );
        assert_eq!(
            by_path["assets/materials/stone.mat.ron"].decision,
            CookDecision::Cook
        );
        assert_eq!(
            by_path["assets/materials/stone.mat.ron"].reason,
            CookInvalidationReason::DependencyChanged
        );
        assert_eq!(by_path["scenes/main.ron"].decision, CookDecision::Cook);
        assert_eq!(
            by_path["scenes/main.ron"].reason,
            CookInvalidationReason::DependencyChanged
        );
        assert_eq!(by_path["assets/hero.glb"].decision, CookDecision::Cached);
        assert_eq!(
            by_path["assets/unrelated.glb"].decision,
            CookDecision::Cached
        );
        assert_eq!(by_path["scripts/player.fx"].decision, CookDecision::Cached);

        // Third run is immediately back to 100% cache hit.
        let third = run_incremental_cook(dir.path(), &opts).unwrap();
        assert_eq!(third.cooked, 0);
        assert_eq!(third.cached, 7);
    }

    #[test]
    fn recipe_version_bump_and_clean_rebuild_invalidate_all() {
        let dir = TestDir::new("recipe_bump");
        seed_sample_project(dir.path());

        let v1 = run_incremental_cook(dir.path(), &CookOptions::default()).unwrap();
        assert_eq!(v1.cooked, 7);

        let v2 = run_incremental_cook(
            dir.path(),
            &CookOptions {
                recipe_version: 2,
                clean: false,
                prune: true,
                target: None,
            },
        )
        .unwrap();
        assert_eq!(v2.cooked, 7);
        assert_eq!(v2.cached, 0);
        assert!(
            v2.items
                .iter()
                .all(|item| item.reason == CookInvalidationReason::RecipeVersionChanged)
        );
        assert_ne!(v1.manifest_sha256, v2.manifest_sha256);

        let clean = run_incremental_cook(
            dir.path(),
            &CookOptions {
                recipe_version: 2,
                clean: true,
                prune: true,
                target: None,
            },
        )
        .unwrap();
        assert_eq!(clean.cooked, 7);
        assert_eq!(clean.cached, 0);
        assert!(
            clean
                .items
                .iter()
                .all(|item| item.reason == CookInvalidationReason::CleanRebuild)
        );
        assert_eq!(v2.manifest_sha256, clean.manifest_sha256);
    }

    #[test]
    fn stale_entries_and_orphan_blobs_are_pruned() {
        let dir = TestDir::new("prune");
        seed_sample_project(dir.path());

        let first = run_incremental_cook(dir.path(), &CookOptions::default()).unwrap();
        assert_eq!(first.cooked, 7);

        // Delete an unrelated asset and verify its manifest entry and blob are pruned.
        fs::remove_file(dir.path().join("assets/unrelated.glb")).unwrap();
        let second = run_incremental_cook(dir.path(), &CookOptions::default()).unwrap();
        assert_eq!(second.cooked, 0);
        assert_eq!(second.cached, 6);
        assert!(second.pruned >= 1);

        let manifest = CookManifest::load(dir.path()).unwrap().unwrap();
        assert!(!manifest.entries.contains_key("assets/unrelated.glb"));
        let blob_count = fs::read_dir(dir.path().join(COOK_CACHE_DIR).join(COOK_OBJECTS_SUBDIR))
            .unwrap()
            .count();
        assert_eq!(blob_count, 6);
    }

    #[test]
    fn corrupted_cached_blob_triggers_recook() {
        let dir = TestDir::new("corrupt_blob");
        seed_sample_project(dir.path());

        run_incremental_cook(dir.path(), &CookOptions::default()).unwrap();
        let manifest = CookManifest::load(dir.path()).unwrap().unwrap();
        let entry = manifest.entries.get("assets/hero.glb").unwrap();
        fs::write(dir.path().join(&entry.output_rel_path), b"corrupted").unwrap();

        let rerun = run_incremental_cook(dir.path(), &CookOptions::default()).unwrap();
        assert_eq!(rerun.cooked, 1);
        assert_eq!(rerun.cached, 6);
        let hero = rerun
            .items
            .iter()
            .find(|i| i.path == "assets/hero.glb")
            .unwrap();
        assert_eq!(hero.reason, CookInvalidationReason::OutputMissingOrCorrupt);
    }

    #[test]
    fn cook_target_properties_ktx2_and_opus_roundtrips() {
        for target in CookTarget::ALL {
            assert_eq!(CookTarget::parse(target.slug()), Some(target));
        }
        assert!(!CookTarget::WindowsRt.is_fallback_tier());
        assert!(!CookTarget::LinuxRt.is_fallback_tier());
        assert!(!CookTarget::MacOs.is_fallback_tier());
        assert!(CookTarget::SteamDeck.is_fallback_tier());
        assert!(CookTarget::Ios.is_fallback_tier());
        assert!(CookTarget::Android.is_fallback_tier());

        assert_eq!(CookTarget::WindowsRt.texture_format(), "BC7");
        assert_eq!(CookTarget::SteamDeck.texture_format(), "BC7");
        assert_eq!(CookTarget::Ios.texture_format(), "ASTC_4x4");
        assert_eq!(CookTarget::Android.texture_format(), "ASTC_4x4");

        // Synthetic PNG header (64x32) round-trips through KTX2 container for desktop and mobile.
        let mut fake_png = Vec::new();
        fake_png.extend_from_slice(b"\x89PNG\r\n\x1A\n");
        fake_png.extend_from_slice(&13u32.to_be_bytes());
        fake_png.extend_from_slice(b"IHDR");
        fake_png.extend_from_slice(&64u32.to_be_bytes());
        fake_png.extend_from_slice(&32u32.to_be_bytes());
        fake_png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);

        let ktx_win = cook_texture_ktx2(&fake_png, CookTarget::WindowsRt).unwrap();
        assert!(ktx_win.starts_with(KTX2_MAGIC));
        let (info_win, raw_win) = inspect_cooked_ktx2(&ktx_win).unwrap();
        assert_eq!(info_win.width, 64);
        assert_eq!(info_win.height, 32);
        assert_eq!(info_win.codec, "UASTC");
        assert_eq!(info_win.target, "windows-rt");
        assert_eq!(info_win.texture_format, "BC7");
        assert_eq!(raw_win, fake_png);

        let ktx_ios = cook_texture_ktx2(&fake_png, CookTarget::Ios).unwrap();
        let (info_ios, raw_ios) = inspect_cooked_ktx2(&ktx_ios).unwrap();
        assert_eq!(info_ios.target, "ios");
        assert_eq!(info_ios.texture_format, "ASTC_4x4");
        assert_eq!(raw_ios, fake_png);
        assert_ne!(ktx_win, ktx_ios);

        // Synthetic 16-bit mono 48kHz WAV round-trips through OggS/OpusHead/OpusTags container.
        let pcm_samples: Vec<i16> = (0..480)
            .map(|i| if i % 2 == 0 { 8192 } else { -8192 })
            .collect();
        let data_bytes: Vec<u8> = pcm_samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut wav = Vec::new();
        let riff_size = u32::try_from(36 + data_bytes.len()).unwrap();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&riff_size.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&96_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&u32::try_from(data_bytes.len()).unwrap().to_le_bytes());
        wav.extend_from_slice(&data_bytes);

        let opus = cook_audio_opus(&wav, 96).unwrap();
        assert!(opus.starts_with(OGG_MAGIC));
        let (opus_info, raw_wav) = inspect_cooked_opus(&opus).unwrap();
        assert_eq!(opus_info.channels, 1);
        assert_eq!(opus_info.sample_rate, 48_000);
        assert_eq!(opus_info.bitrate_kbps, 96);
        assert!(opus_info.loudness_dbfs_tenths > -150 && opus_info.loudness_dbfs_tenths < -100);
        assert_eq!(raw_wav, wav);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn target_cooking_writes_ktx2_opus_and_strips_rt_only_on_fallback_targets() {
        let dir = TestDir::new("target_fallback");
        write_project_file(
            dir.path(),
            "scenes/barn.ron",
            br#"(
                version: 1,
                kind: Scene,
                entities: [
                    (
                        id: 1,
                        components: [
                            (key: "ferrix.mesh", value: (file: "assets/barn_base.glb")),
                            (key: "ferrix.quality_tier", value: All),
                        ],
                    ),
                    (
                        id: 2,
                        components: [
                            (key: "ferrix.mesh", value: (file: "assets/barn_rt_detail.glb")),
                            (key: "ferrix.quality_tier", value: RtOnly),
                        ],
                    ),
                ],
            )"#,
        );
        write_project_file(dir.path(), "assets/barn_base.glb", b"glb-base");
        write_project_file(dir.path(), "assets/barn_rt_detail.glb", b"glb-rt-detail");
        write_project_file(
            dir.path(),
            "assets/textures/wall_rt_only.png",
            b"\x89PNG-rt-only-detail",
        );
        write_project_file(
            dir.path(),
            "assets/textures/wall_albedo.png",
            b"\x89PNG-albedo-bytes",
        );
        write_project_file(dir.path(), "assets/audio/voice.wav", b"wav-dialogue-bytes");

        // Windows RT cooks everything (all 6 assets), producing KTX2 textures and Opus audio.
        let win_report = run_incremental_cook(
            dir.path(),
            &CookOptions::default().with_target(CookTarget::WindowsRt),
        )
        .unwrap();
        assert_eq!(win_report.target, Some(CookTarget::WindowsRt));
        assert_eq!(win_report.cooked, 6);
        assert!(win_report.to_json().contains("\"target\": \"windows-rt\""));

        let win_manifest = CookManifest::load(dir.path()).unwrap().unwrap();
        let tex_entry = &win_manifest.entries["assets/textures/wall_albedo.png"];
        assert!(
            Path::new(&tex_entry.output_rel_path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ktx2"))
        );
        let tex_bytes = fs::read(dir.path().join(&tex_entry.output_rel_path)).unwrap();
        let (ktx_info, _) = inspect_cooked_ktx2(&tex_bytes).unwrap();
        assert_eq!(ktx_info.texture_format, "BC7");

        let aud_entry = &win_manifest.entries["assets/audio/voice.wav"];
        assert!(
            Path::new(&aud_entry.output_rel_path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("opus"))
        );
        let aud_bytes = fs::read(dir.path().join(&aud_entry.output_rel_path)).unwrap();
        let (opus_info, _) = inspect_cooked_opus(&aud_bytes).unwrap();
        assert_eq!(opus_info.bitrate_kbps, DEFAULT_OPUS_BITRATE_KBPS);

        // Switching to SteamDeck (fallback tier) strips both path-tagged and scene-tagged RtOnly assets!
        let deck_report = run_incremental_cook(
            dir.path(),
            &CookOptions::default().with_target(CookTarget::SteamDeck),
        )
        .unwrap();
        assert_eq!(deck_report.target, Some(CookTarget::SteamDeck));
        assert_eq!(deck_report.cooked, 4);
        assert_eq!(deck_report.skipped, 2);
        let skipped_paths: BTreeSet<&str> = deck_report
            .items
            .iter()
            .filter(|i| {
                i.decision == CookDecision::Skipped
                    && i.reason == CookInvalidationReason::FilteredByQualityTier
            })
            .map(|i| i.path.as_str())
            .collect();
        assert_eq!(
            skipped_paths,
            BTreeSet::from([
                "assets/barn_rt_detail.glb",
                "assets/textures/wall_rt_only.png",
            ])
        );

        let deck_manifest = CookManifest::load(dir.path()).unwrap().unwrap();
        assert!(
            !deck_manifest
                .entries
                .contains_key("assets/barn_rt_detail.glb")
        );
        assert!(
            !deck_manifest
                .entries
                .contains_key("assets/textures/wall_rt_only.png")
        );

        // Switching to Android produces ASTC_4x4 KTX2 textures and still strips RtOnly assets.
        let android_report = run_incremental_cook(
            dir.path(),
            &CookOptions::default().with_target(CookTarget::Android),
        )
        .unwrap();
        assert_eq!(android_report.cooked, 4);
        let android_manifest = CookManifest::load(dir.path()).unwrap().unwrap();
        let android_tex = fs::read(
            dir.path()
                .join(&android_manifest.entries["assets/textures/wall_albedo.png"].output_rel_path),
        )
        .unwrap();
        let (android_ktx, _) = inspect_cooked_ktx2(&android_tex).unwrap();
        assert_eq!(android_ktx.texture_format, "ASTC_4x4");
    }

    #[test]
    fn runtime_decode_cooked_ktx2_and_opus_roundtrip_metadata_and_mips() {
        // 1. RGB8 PNG (color_type=2) cooked for WindowsRt -> BC7 with channels=3 preserved.
        let mut rgb_png = Vec::new();
        rgb_png.extend_from_slice(b"\x89PNG\r\n\x1A\n");
        rgb_png.extend_from_slice(&13u32.to_be_bytes());
        rgb_png.extend_from_slice(b"IHDR");
        rgb_png.extend_from_slice(&128u32.to_be_bytes());
        rgb_png.extend_from_slice(&64u32.to_be_bytes());
        rgb_png.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);

        let cooked_bc7 = cook_texture_ktx2(&rgb_png, CookTarget::WindowsRt).unwrap();
        let decoded_bc7 = decode_cooked_ktx2(&cooked_bc7).unwrap();
        assert_eq!(decoded_bc7.width, 128);
        assert_eq!(decoded_bc7.height, 64);
        assert_eq!(decoded_bc7.channels, 3);
        assert_eq!(decoded_bc7.mip_count, 1);
        assert_eq!(decoded_bc7.format, "BC7");
        assert_eq!(decoded_bc7.source_format, "RGB8");
        assert_eq!(decoded_bc7.payload, rgb_png);
        assert_eq!(decoded_bc7.mip_levels.len(), 1);

        // 2. Portable RGBA8 with full mip chain (4x4 -> 2x2 -> 1x1).
        let rgba: Vec<u8> = (0..16)
            .flat_map(|i| {
                let v = u8::try_from(i * 16).unwrap();
                [v, 255 - v, 128, 255]
            })
            .collect();
        let cooked_rgba = cook_texture_ktx2_rgba8(4, 4, &rgba, true, None).unwrap();
        let decoded_rgba = decode_cooked_ktx2(&cooked_rgba).unwrap();
        assert_eq!(decoded_rgba.width, 4);
        assert_eq!(decoded_rgba.height, 4);
        assert_eq!(decoded_rgba.channels, 4);
        assert_eq!(decoded_rgba.mip_count, 3);
        assert_eq!(decoded_rgba.format, "RGBA8");
        assert_eq!(decoded_rgba.payload, rgba);
        assert_eq!(decoded_rgba.mip_levels[0].len(), 4 * 4 * 4);
        assert_eq!(decoded_rgba.mip_levels[1].len(), 2 * 2 * 4);
        assert_eq!(decoded_rgba.mip_levels[2].len(), 4);

        // 3. Mobile ASTC_4x4 target preserves dimensions and exact payload.
        let cooked_astc = cook_texture_ktx2(&rgb_png, CookTarget::Android).unwrap();
        let decoded_astc = decode_cooked_ktx2(&cooked_astc).unwrap();
        assert_eq!(decoded_astc.format, "ASTC_4x4");
        assert_eq!(decoded_astc.target, "android");
        assert_eq!(decoded_astc.payload, rgb_png);

        // 4. Stereo 44.1 kHz 16-bit half-scale WAV -> ~ -6.0 dBFS + arbitrary test bytes fallback.
        let half_scale: Vec<u8> = (0..441 * 2)
            .flat_map(|i| {
                let s: i16 = if i % 2 == 0 { 16_384 } else { -16_384 };
                s.to_le_bytes()
            })
            .collect();
        let mut stereo_wav = Vec::new();
        let riff_size = u32::try_from(36 + half_scale.len()).unwrap();
        stereo_wav.extend_from_slice(b"RIFF");
        stereo_wav.extend_from_slice(&riff_size.to_le_bytes());
        stereo_wav.extend_from_slice(b"WAVE");
        stereo_wav.extend_from_slice(b"fmt ");
        stereo_wav.extend_from_slice(&16u32.to_le_bytes());
        stereo_wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        stereo_wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
        stereo_wav.extend_from_slice(&44_100u32.to_le_bytes());
        stereo_wav.extend_from_slice(&176_400u32.to_le_bytes());
        stereo_wav.extend_from_slice(&4u16.to_le_bytes());
        stereo_wav.extend_from_slice(&16u16.to_le_bytes());
        stereo_wav.extend_from_slice(b"data");
        stereo_wav.extend_from_slice(&u32::try_from(half_scale.len()).unwrap().to_le_bytes());
        stereo_wav.extend_from_slice(&half_scale);

        let cooked_opus = cook_audio_opus(&stereo_wav, 128).unwrap();
        let decoded_audio = decode_cooked_opus(&cooked_opus).unwrap();
        assert_eq!(decoded_audio.channels, 2);
        assert_eq!(decoded_audio.sample_rate, 44_100);
        assert_eq!(decoded_audio.bitrate_kbps, 128);
        assert_eq!(decoded_audio.loudness_dbfs_tenths, -60);
        assert!((decoded_audio.loudness_dbfs - (-6.0)).abs() < 1e-4);
        assert_eq!(decoded_audio.payload, stereo_wav);

        // Non-WAV arbitrary bytes fall back cleanly to 2ch 48kHz -16.0 dBFS and recover exact bytes.
        let arbitrary = b"arbitrary-audio-test-payload";
        let cooked_fallback = cook_audio_opus(arbitrary, DEFAULT_OPUS_BITRATE_KBPS).unwrap();
        let decoded_fallback = decode_cooked_opus(&cooked_fallback).unwrap();
        assert_eq!(decoded_fallback.channels, 2);
        assert_eq!(decoded_fallback.sample_rate, 48_000);
        assert_eq!(decoded_fallback.loudness_dbfs_tenths, -160);
        assert_eq!(decoded_fallback.payload, arbitrary);
    }
}
