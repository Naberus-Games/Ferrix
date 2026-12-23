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
    fmt::Write as _,
    fs,
    path::{Component, Path},
};

/// Relative directory containing incremental cook cache state.
pub const COOK_CACHE_DIR: &str = ".ferrix_cache";
/// Relative path to the versioned RON cook manifest.
pub const COOK_MANIFEST_REL: &str = ".ferrix_cache/cook_manifest.ron";
/// Subdirectory under [`COOK_CACHE_DIR`] holding content-addressed cooked blobs.
pub const COOK_OBJECTS_SUBDIR: &str = "cooked";
/// Default cook recipe version. Bumping this invalidates prior cooked artifacts.
pub const DEFAULT_COOK_RECIPE_VERSION: u32 = 1;

const COOK_MAGIC: &[u8; 4] = b"FRXC";
const ZSTD_LEVEL: i32 = 3;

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
            "png" | "jpg" | "jpeg" | "webp" | "ktx2" | "dds" | "tga" => Some(Self::Texture),
            "wav" | "ogg" | "opus" | "flac" | "mp3" => Some(Self::Audio),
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
            graph.nodes.insert(
                rel.clone(),
                CookNode {
                    path: rel,
                    kind,
                    source_sha256,
                    source_bytes,
                    dependencies,
                    recipe_version,
                },
            );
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
        let mut memo = BTreeMap::new();
        let mut visiting = BTreeSet::new();
        self.compute_fingerprint(path, &mut memo, &mut visiting)
    }

    fn compute_fingerprint(
        &self,
        path: &str,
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
        hasher.update(self.recipe_version.to_le_bytes());
        hasher.update(node.recipe_version.to_le_bytes());
        hasher.update(node.kind.as_str().as_bytes());
        hasher.update(b"\0");
        hasher.update(node.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(node.source_sha256.as_bytes());
        hasher.update(b"\0");

        for dep in &node.dependencies {
            let dep_fp = self.compute_fingerprint(dep, memo, visiting);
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
    pub entries: BTreeMap<String, CookEntry>,
}

impl CookManifest {
    /// Current `cook_manifest.ron` schema version.
    pub const SCHEMA_VERSION: u32 = 1;

    /// Create an empty manifest for `recipe_version`.
    #[must_use]
    pub fn new(recipe_version: u32) -> Self {
        Self {
            schema_version: Self::SCHEMA_VERSION,
            recipe_version,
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
}

impl Default for CookOptions {
    fn default() -> Self {
        Self {
            recipe_version: DEFAULT_COOK_RECIPE_VERSION,
            clean: false,
            prune: true,
        }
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

        for path in order {
            let Some(node) = graph.nodes.get(&path) else {
                continue;
            };
            let fingerprint = graph.transitive_fingerprint(&path);
            let (decision, reason) = if self.options.clean {
                (CookDecision::Cook, CookInvalidationReason::CleanRebuild)
            } else {
                classify_node(project_dir, graph, node, &fingerprint, previous)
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
                if !graph.nodes.contains_key(key) {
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

        let mut new_manifest = CookManifest::new(graph.recipe_version);
        let mut report_items = Vec::with_capacity(plan.items.len());
        let mut cooked = 0usize;
        let mut cached = 0usize;
        let mut total_source_bytes = 0u64;
        let mut total_cooked_bytes = 0u64;

        for item in &plan.items {
            let Some(node) = graph.nodes.get(&item.path) else {
                continue;
            };
            total_source_bytes += node.source_bytes;

            let entry = match item.decision {
                CookDecision::Cached => {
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
                    cooked += 1;
                    cook_single_node(project_dir, node, &item.fingerprint)?
                }
                CookDecision::Skipped => continue,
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
            manifest_path: COOK_MANIFEST_REL.to_owned(),
            manifest_sha256,
            cooked,
            cached,
            skipped: plan.skipped_paths.len(),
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

fn cook_single_node(
    project_dir: &Path,
    node: &CookNode,
    fingerprint: &str,
) -> Result<CookEntry, StorageError> {
    let src_bytes = fs::read(project_dir.join(&node.path))?;
    let compressed = zstd::bulk::compress(&src_bytes, ZSTD_LEVEL)?;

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

    let output_sha256 = sha256_hex(&cooked_bytes);
    let output_bytes = cooked_bytes.len() as u64;
    let output_rel_path = format!("{COOK_CACHE_DIR}/{COOK_OBJECTS_SUBDIR}/{fingerprint}.cook");
    let output_abs = project_dir.join(&output_rel_path);
    if let Some(parent) = output_abs.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = output_abs.with_extension(format!("cook.{}.tmp", std::process::id()));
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
}
