//! Versioned save headers, pure forward-migration registry, atomic local save
//! storage, shared Demo/Full-Game save root resolution, and fixture testing.

use crate::PlatformError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{self, Write as _},
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

/// Current latest save format version supported by this build.
pub const LATEST_SAVE_VERSION: u32 = 3;

/// Version tag persisted on every save header and payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SaveVersion(pub u32);

impl Default for SaveVersion {
    fn default() -> Self {
        Self(LATEST_SAVE_VERSION)
    }
}

impl fmt::Display for SaveVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.0)
    }
}

/// Authenticated metadata header stored alongside each serialized [`SavePayload`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveHeader {
    pub version: SaveVersion,
    pub app_id: String,
    pub slot: String,
    pub sha256: String,
}

/// Deterministic gameplay save payload shared between Demo and Full-Game builds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavePayload {
    pub version: SaveVersion,
    pub slot: String,
    pub active_scene: String,
    pub active_timeline: String,
    pub flags: BTreeMap<String, bool>,
    pub counters: BTreeMap<String, i64>,
    pub strings: BTreeMap<String, String>,
    pub unlocked_chapters: BTreeSet<String>,
    pub deferred_achievements: BTreeSet<String>,
}

impl Default for SavePayload {
    fn default() -> Self {
        Self {
            version: SaveVersion(LATEST_SAVE_VERSION),
            slot: String::new(),
            active_scene: String::new(),
            active_timeline: "present".to_owned(),
            flags: BTreeMap::new(),
            counters: BTreeMap::new(),
            strings: BTreeMap::new(),
            unlocked_chapters: BTreeSet::new(),
            deferred_achievements: BTreeSet::new(),
        }
    }
}

impl SavePayload {
    /// Create a fresh save payload at [`LATEST_SAVE_VERSION`] for `slot`.
    #[must_use]
    pub fn new(slot: impl Into<String>) -> Self {
        Self {
            slot: slot.into(),
            ..Self::default()
        }
    }

    /// Serialize this payload to canonical deterministic RON with LF line endings.
    ///
    /// # Errors
    /// Returns [`PlatformError::RonWrite`] if RON encoding fails.
    pub fn to_ron(&self) -> Result<String, PlatformError> {
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .indentor("  ");
        let mut out = ron::ser::to_string_pretty(self, config)?;
        out.push('\n');
        Ok(out)
    }

    /// Parse a bare [`SavePayload`] from RON text.
    ///
    /// # Errors
    /// Returns [`PlatformError::RonRead`] if parsing fails.
    pub fn from_ron(source: &str) -> Result<Self, PlatformError> {
        let options = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
        Ok(options.from_str(source)?)
    }

    /// Validate version bounds and basic invariants of a migrated payload.
    ///
    /// # Errors
    /// Returns [`PlatformError`] if version or slot invariants are violated.
    pub fn validate(&self) -> Result<(), PlatformError> {
        if self.version.0 == 0 {
            return Err(PlatformError::UnsupportedVersion {
                found: 0,
                latest: LATEST_SAVE_VERSION,
            });
        }
        if self.version.0 > LATEST_SAVE_VERSION {
            return Err(PlatformError::DowngradeRejected {
                found: self.version.0,
                latest: LATEST_SAVE_VERSION,
            });
        }
        validate_safe_identifier(&self.slot)?;
        Ok(())
    }
}

/// On-disk save envelope combining [`SaveHeader`] checksum verification and [`SavePayload`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveDocument {
    pub header: SaveHeader,
    pub payload: SavePayload,
}

impl SaveDocument {
    /// Wrap `payload` in a checksummed [`SaveDocument`] for `app_id`.
    ///
    /// # Errors
    /// Returns [`PlatformError`] if identifiers or RON serialization fail.
    pub fn new(app_id: impl Into<String>, payload: SavePayload) -> Result<Self, PlatformError> {
        let app_id = app_id.into();
        if app_id.trim().is_empty() {
            return Err(PlatformError::InvalidIdentifier(app_id));
        }
        payload.validate()?;
        let canonical = payload.to_ron()?;
        let sha256 = sha256_hex(canonical.as_bytes());
        let header = SaveHeader {
            version: payload.version,
            app_id,
            slot: payload.slot.clone(),
            sha256,
        };
        Ok(Self { header, payload })
    }

    /// Verify that `header.sha256` matches the canonical RON digest of `payload`
    /// and that header metadata matches payload metadata.
    ///
    /// # Errors
    /// Returns [`PlatformError::ChecksumMismatch`] or [`PlatformError::Validation`] on mismatch.
    pub fn verify_checksum(&self) -> Result<(), PlatformError> {
        if self.header.version != self.payload.version {
            return Err(PlatformError::Validation {
                path: self.header.slot.clone(),
                reason: format!(
                    "header version {} does not match payload version {}",
                    self.header.version, self.payload.version
                ),
            });
        }
        let canonical = self.payload.to_ron()?;
        let actual = sha256_hex(canonical.as_bytes());
        if actual != self.header.sha256 {
            return Err(PlatformError::ChecksumMismatch {
                slot: self.header.slot.clone(),
                expected: self.header.sha256.clone(),
                actual,
            });
        }
        Ok(())
    }

    /// Serialize to canonical pretty-printed RON with LF line endings.
    ///
    /// # Errors
    /// Returns [`PlatformError::RonWrite`] if RON encoding fails.
    pub fn to_ron(&self) -> Result<String, PlatformError> {
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .indentor("  ");
        let mut out = ron::ser::to_string_pretty(self, config)?;
        out.push('\n');
        Ok(out)
    }

    /// Parse a checksummed [`SaveDocument`] from RON text.
    ///
    /// # Errors
    /// Returns [`PlatformError::RonRead`] if parsing fails.
    pub fn from_ron(source: &str) -> Result<Self, PlatformError> {
        let options = ron::Options::default()
            .with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
        Ok(options.from_str(source)?)
    }
}

/// Pure forward-migration function advancing a [`SavePayload`] by one schema version.
pub type MigrationFn = fn(&mut SavePayload) -> Result<(), PlatformError>;

/// Deterministic registry of sequential forward save migrations (`v1 -> v2 -> v3`).
#[derive(Clone, Debug)]
pub struct MigrationRegistry {
    steps: BTreeMap<u32, MigrationFn>,
}

impl Default for MigrationRegistry {
    fn default() -> Self {
        Self::with_builtin_migrations()
    }
}

impl MigrationRegistry {
    /// Create an empty migration registry with no registered steps.
    #[must_use]
    pub fn new() -> Self {
        Self {
            steps: BTreeMap::new(),
        }
    }

    /// Construct the default registry containing built-in `v1 -> v2` and `v2 -> v3` steps.
    #[must_use]
    pub fn with_builtin_migrations() -> Self {
        let mut registry = Self::new();
        registry.register(1, migrate_v1_to_v2);
        registry.register(2, migrate_v2_to_v3);
        registry
    }

    /// Register a forward migration step transforming `from_version` into `from_version + 1`.
    pub fn register(&mut self, from_version: u32, step: MigrationFn) {
        self.steps.insert(from_version, step);
    }

    /// Migrate `payload` forward to [`LATEST_SAVE_VERSION`].
    ///
    /// # Errors
    /// Returns [`PlatformError::UnsupportedVersion`] for `v0`,
    /// [`PlatformError::DowngradeRejected`] for versions above [`LATEST_SAVE_VERSION`],
    /// or [`PlatformError::MissingMigration`] if a required step is missing.
    pub fn migrate(&self, payload: SavePayload) -> Result<SavePayload, PlatformError> {
        let (migrated, _) = self.migrate_with_trace(payload)?;
        Ok(migrated)
    }

    /// Migrate `payload` forward to [`LATEST_SAVE_VERSION`], returning the upgraded payload
    /// alongside the sequence of versions reached by each applied step.
    ///
    /// # Errors
    /// Returns [`PlatformError`] if the version is unsupported, would require a downgrade,
    /// or a migration step fails.
    pub fn migrate_with_trace(
        &self,
        mut payload: SavePayload,
    ) -> Result<(SavePayload, Vec<SaveVersion>), PlatformError> {
        if payload.version.0 == 0 {
            return Err(PlatformError::UnsupportedVersion {
                found: 0,
                latest: LATEST_SAVE_VERSION,
            });
        }
        if payload.version.0 > LATEST_SAVE_VERSION {
            return Err(PlatformError::DowngradeRejected {
                found: payload.version.0,
                latest: LATEST_SAVE_VERSION,
            });
        }

        let mut trace = Vec::new();
        while payload.version.0 < LATEST_SAVE_VERSION {
            let from = payload.version.0;
            let to = from + 1;
            let Some(step) = self.steps.get(&from) else {
                return Err(PlatformError::MissingMigration { from, to });
            };
            step(&mut payload)?;
            payload.version = SaveVersion(to);
            trace.push(payload.version);
        }
        Ok((payload, trace))
    }
}

#[allow(clippy::unnecessary_wraps)]
fn migrate_v1_to_v2(payload: &mut SavePayload) -> Result<(), PlatformError> {
    if payload.flags.get("demo_complete").copied().unwrap_or(false) {
        payload.flags.insert("ch1_completed".to_owned(), true);
        payload
            .deferred_achievements
            .insert("ach_ch1_complete".to_owned());
    }
    if payload.active_timeline.trim().is_empty() {
        "present".clone_into(&mut payload.active_timeline);
    }
    payload.version = SaveVersion(2);
    Ok(())
}

#[allow(clippy::unnecessary_wraps)]
fn migrate_v2_to_v3(payload: &mut SavePayload) -> Result<(), PlatformError> {
    if payload.flags.get("ch1_completed").copied().unwrap_or(false) {
        payload.unlocked_chapters.insert("ep01".to_owned());
    }
    if payload.active_timeline.trim().is_empty() {
        "present".clone_into(&mut payload.active_timeline);
    }
    payload.version = SaveVersion(3);
    Ok(())
}

/// Resolve the single shared save root directory used by both Demo and Full-Game builds:
///
/// - Windows: `%LOCALAPPDATA%\<App>\Saves\`
/// - macOS: `~/Library/Application Support/<App>/Saves/`
/// - Linux / other Unix: `$XDG_DATA_HOME/<App>/Saves/` or `~/.local/share/<App>/Saves/`
#[must_use]
pub fn default_shared_save_root(app_id: &str) -> PathBuf {
    let app = sanitize_app_dir(app_id);
    #[cfg(target_os = "windows")]
    {
        resolve_windows_save_root(
            &app,
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            std::env::var_os("USERPROFILE").map(PathBuf::from),
        )
    }
    #[cfg(target_os = "macos")]
    {
        resolve_macos_save_root(&app, std::env::var_os("HOME").map(PathBuf::from))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        resolve_linux_save_root(
            &app,
            std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
            std::env::var_os("HOME").map(PathBuf::from),
        )
    }
}

fn sanitize_app_dir(app_id: &str) -> String {
    let trimmed = app_id.trim();
    if trimmed.is_empty() {
        "Ferrix".to_owned()
    } else {
        trimmed.replace(['/', '\\'], "_")
    }
}

#[cfg(any(target_os = "windows", test))]
fn resolve_windows_save_root(
    app: &str,
    local_app_data: Option<PathBuf>,
    user_profile: Option<PathBuf>,
) -> PathBuf {
    if let Some(base) = local_app_data {
        if !base.as_os_str().is_empty() {
            return base.join(app).join("Saves");
        }
    }
    if let Some(profile) = user_profile {
        if !profile.as_os_str().is_empty() {
            return profile
                .join("AppData")
                .join("Local")
                .join(app)
                .join("Saves");
        }
    }
    std::env::temp_dir().join(app).join("Saves")
}

#[cfg(any(target_os = "macos", test))]
fn resolve_macos_save_root(app: &str, home: Option<PathBuf>) -> PathBuf {
    if let Some(base) = home {
        if !base.as_os_str().is_empty() {
            return base
                .join("Library")
                .join("Application Support")
                .join(app)
                .join("Saves");
        }
    }
    std::env::temp_dir().join(app).join("Saves")
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn resolve_linux_save_root(
    app: &str,
    xdg_data_home: Option<PathBuf>,
    home: Option<PathBuf>,
) -> PathBuf {
    if let Some(xdg) = xdg_data_home {
        if !xdg.as_os_str().is_empty() {
            return xdg.join(app).join("Saves");
        }
    }
    if let Some(base) = home {
        if !base.as_os_str().is_empty() {
            return base.join(".local").join("share").join(app).join("Saves");
        }
    }
    std::env::temp_dir().join(app).join("Saves")
}

/// Platform-independent interface for atomic, user-scoped save slot storage.
pub trait SaveStore {
    /// Base save directory configured for this store.
    fn save_root(&self) -> &Path;

    /// Read, verify, and forward-migrate a save slot to [`LATEST_SAVE_VERSION`].
    ///
    /// # Errors
    /// Returns [`PlatformError`] if the slot is missing, corrupt, or invalid.
    fn read_slot(&self, slot: &str) -> Result<SavePayload, PlatformError>;

    /// Atomically persist `payload` into `slot`, returning the written [`SaveHeader`].
    ///
    /// # Errors
    /// Returns [`PlatformError`] on validation, serialization, or I/O failure.
    fn write_slot(&self, slot: &str, payload: &SavePayload) -> Result<SaveHeader, PlatformError>;

    /// Remove `slot` if it exists, returning `true` when a file was deleted.
    ///
    /// # Errors
    /// Returns [`PlatformError`] on invalid slot name or filesystem failure.
    fn delete_slot(&self, slot: &str) -> Result<bool, PlatformError>;

    /// List all stored save slot names in deterministic sorted order.
    ///
    /// # Errors
    /// Returns [`PlatformError`] on filesystem read errors.
    fn list_slots(&self) -> Result<Vec<String>, PlatformError>;
}

/// Filesystem-backed [`SaveStore`] using atomic temp-file + rename persistence
/// and optional per-user subdirectories (for example `{64BitSteamID}`).
#[derive(Clone, Debug)]
pub struct LocalSaveStore {
    app_id: String,
    root: PathBuf,
    user_id: Option<String>,
    migrations: MigrationRegistry,
}

impl LocalSaveStore {
    /// Construct a [`LocalSaveStore`] rooted at `root` with an optional user scope.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] if `app_id` or `user_id` is invalid.
    pub fn new(
        app_id: impl Into<String>,
        root: impl Into<PathBuf>,
        user_id: Option<String>,
    ) -> Result<Self, PlatformError> {
        let app_id = app_id.into();
        if app_id.trim().is_empty() {
            return Err(PlatformError::InvalidIdentifier(app_id));
        }
        if let Some(ref uid) = user_id {
            validate_safe_identifier(uid)?;
        }
        Ok(Self {
            app_id,
            root: root.into(),
            user_id,
            migrations: MigrationRegistry::with_builtin_migrations(),
        })
    }

    /// Construct a [`LocalSaveStore`] at the shared platform save root for `app_id`.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] if `app_id` or `user_id` is invalid.
    pub fn shared_default(
        app_id: impl Into<String>,
        user_id: Option<String>,
    ) -> Result<Self, PlatformError> {
        let app_id = app_id.into();
        let root = default_shared_save_root(&app_id);
        Self::new(app_id, root, user_id)
    }

    /// Override the migration registry used when reading save slots.
    #[must_use]
    pub fn with_migrations(mut self, migrations: MigrationRegistry) -> Self {
        self.migrations = migrations;
        self
    }

    /// Application identifier recorded in written [`SaveHeader`] records.
    #[must_use]
    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    /// Optional user scope (e.g. Steam 64-bit ID) isolating per-user save slots.
    #[must_use]
    pub fn user_id(&self) -> Option<&str> {
        self.user_id.as_deref()
    }

    /// Effective directory where `.sav` files are read and written.
    #[must_use]
    pub fn effective_dir(&self) -> PathBuf {
        match &self.user_id {
            Some(uid) => self.root.join(uid),
            None => self.root.clone(),
        }
    }

    /// Compute the filesystem path for a validated save `slot`.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] if `slot` contains unsafe characters.
    pub fn slot_path(&self, slot: &str) -> Result<PathBuf, PlatformError> {
        validate_safe_identifier(slot)?;
        Ok(self.effective_dir().join(format!("{slot}.sav")))
    }
}

impl SaveStore for LocalSaveStore {
    fn save_root(&self) -> &Path {
        &self.root
    }

    fn read_slot(&self, slot: &str) -> Result<SavePayload, PlatformError> {
        let path = self.slot_path(slot)?;
        if !path.is_file() {
            return Err(PlatformError::SlotNotFound(slot.to_owned()));
        }
        let raw = fs::read_to_string(&path)?;
        let (payload, _) = parse_and_migrate_save(&raw, &self.migrations)?;
        Ok(payload)
    }

    fn write_slot(&self, slot: &str, payload: &SavePayload) -> Result<SaveHeader, PlatformError> {
        let dest = self.slot_path(slot)?;
        let mut stored = payload.clone();
        if stored.slot.is_empty() {
            slot.clone_into(&mut stored.slot);
        }
        let doc = SaveDocument::new(&self.app_id, stored)?;
        let encoded = doc.to_ron()?;

        let dir = self.effective_dir();
        fs::create_dir_all(&dir)?;

        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        temp.write_all(encoded.as_bytes())?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist(&dest).map_err(|err| err.error)?;

        Ok(doc.header)
    }

    fn delete_slot(&self, slot: &str) -> Result<bool, PlatformError> {
        let path = self.slot_path(slot)?;
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(path)?;
        Ok(true)
    }

    fn list_slots(&self) -> Result<Vec<String>, PlatformError> {
        let dir = self.effective_dir();
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut slots = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let path = entry.path();
            let is_sav = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sav"));
            if !is_sav {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                slots.push(stem.to_owned());
            }
        }
        slots.sort();
        Ok(slots)
    }
}

/// Outcome of validating and migrating a single save fixture file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveFixtureResult {
    pub path: String,
    pub ok: bool,
    pub source_version: Option<u32>,
    pub target_version: Option<u32>,
    pub steps_applied: usize,
    pub slot: Option<String>,
    pub unlocked_chapters: BTreeSet<String>,
    pub deferred_achievements: BTreeSet<String>,
    pub error: Option<String>,
}

/// Aggregate result returned by [`test_save_fixtures`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveFixtureReport {
    pub directory: String,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub ok: bool,
    pub fixtures: Vec<SaveFixtureResult>,
}

impl SaveFixtureReport {
    /// Returns `true` when every discovered fixture passed migration and validation.
    #[must_use]
    pub const fn all_passed(&self) -> bool {
        self.ok
    }
}

/// Run every `.sav` and `.ron` save fixture under `dir` through the built-in
/// [`MigrationRegistry`] and validator.
///
/// # Errors
/// Returns [`PlatformError::Io`] if `dir` does not exist or cannot be scanned.
pub fn test_save_fixtures(dir: &Path) -> Result<SaveFixtureReport, PlatformError> {
    if !dir.is_dir() {
        return Err(PlatformError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("save fixtures directory not found: {}", dir.display()),
        )));
    }

    let mut files = Vec::new();
    collect_fixture_files(dir, dir, &mut files)?;
    files.sort();

    let registry = MigrationRegistry::with_builtin_migrations();
    let mut fixtures = Vec::with_capacity(files.len());
    let mut passed = 0usize;
    let mut failed = 0usize;

    for rel in files {
        let full = dir.join(&rel);
        let result = run_single_fixture(&rel, &full, &registry);
        if result.ok {
            passed += 1;
        } else {
            failed += 1;
        }
        fixtures.push(result);
    }

    let total = fixtures.len();
    Ok(SaveFixtureReport {
        directory: dir.display().to_string(),
        total,
        passed,
        failed,
        ok: failed == 0,
        fixtures,
    })
}

fn run_single_fixture(
    rel: &str,
    full_path: &Path,
    registry: &MigrationRegistry,
) -> SaveFixtureResult {
    let raw = match fs::read_to_string(full_path) {
        Ok(text) => text,
        Err(err) => {
            return SaveFixtureResult {
                path: rel.to_owned(),
                ok: false,
                source_version: None,
                target_version: None,
                steps_applied: 0,
                slot: None,
                unlocked_chapters: BTreeSet::new(),
                deferred_achievements: BTreeSet::new(),
                error: Some(err.to_string()),
            };
        }
    };

    let parsed = match parse_raw_save(&raw) {
        Ok(p) => p,
        Err(err) => {
            return SaveFixtureResult {
                path: rel.to_owned(),
                ok: false,
                source_version: None,
                target_version: None,
                steps_applied: 0,
                slot: None,
                unlocked_chapters: BTreeSet::new(),
                deferred_achievements: BTreeSet::new(),
                error: Some(err.to_string()),
            };
        }
    };

    let source_version = parsed.version.0;
    let (migrated, trace) = match registry.migrate_with_trace(parsed) {
        Ok(ok) => ok,
        Err(err) => {
            return SaveFixtureResult {
                path: rel.to_owned(),
                ok: false,
                source_version: Some(source_version),
                target_version: None,
                steps_applied: 0,
                slot: None,
                unlocked_chapters: BTreeSet::new(),
                deferred_achievements: BTreeSet::new(),
                error: Some(err.to_string()),
            };
        }
    };

    if let Err(err) = validate_migrated_payload(rel, &migrated) {
        return SaveFixtureResult {
            path: rel.to_owned(),
            ok: false,
            source_version: Some(source_version),
            target_version: Some(migrated.version.0),
            steps_applied: trace.len(),
            slot: Some(migrated.slot),
            unlocked_chapters: migrated.unlocked_chapters,
            deferred_achievements: migrated.deferred_achievements,
            error: Some(err.to_string()),
        };
    }

    SaveFixtureResult {
        path: rel.to_owned(),
        ok: true,
        source_version: Some(source_version),
        target_version: Some(migrated.version.0),
        steps_applied: trace.len(),
        slot: Some(migrated.slot),
        unlocked_chapters: migrated.unlocked_chapters,
        deferred_achievements: migrated.deferred_achievements,
        error: None,
    }
}

fn validate_migrated_payload(rel: &str, payload: &SavePayload) -> Result<(), PlatformError> {
    payload.validate()?;
    if payload.version.0 != LATEST_SAVE_VERSION {
        return Err(PlatformError::Validation {
            path: rel.to_owned(),
            reason: format!(
                "expected latest version v{LATEST_SAVE_VERSION}, got {}",
                payload.version
            ),
        });
    }
    if payload.active_timeline.trim().is_empty() {
        return Err(PlatformError::Validation {
            path: rel.to_owned(),
            reason: "migrated save must define non-empty active_timeline".to_owned(),
        });
    }
    let encoded_a = payload.to_ron()?;
    let reparsed = SavePayload::from_ron(&encoded_a)?;
    let encoded_b = reparsed.to_ron()?;
    if encoded_a != encoded_b {
        return Err(PlatformError::Validation {
            path: rel.to_owned(),
            reason: "save payload RON round-trip was not byte-identical".to_owned(),
        });
    }
    Ok(())
}

fn collect_fixture_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<String>,
) -> Result<(), PlatformError> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_fixture_files(root, &path, out)?;
        } else if ft.is_file() {
            let is_fixture = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("sav") || ext.eq_ignore_ascii_case("ron")
                });
            if is_fixture {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    Ok(())
}

fn parse_raw_save(source: &str) -> Result<SavePayload, PlatformError> {
    if let Ok(doc) = SaveDocument::from_ron(source) {
        doc.verify_checksum()?;
        return Ok(doc.payload);
    }
    SavePayload::from_ron(source)
}

fn parse_and_migrate_save(
    source: &str,
    registry: &MigrationRegistry,
) -> Result<(SavePayload, Vec<SaveVersion>), PlatformError> {
    let payload = parse_raw_save(source)?;
    registry.migrate_with_trace(payload)
}

pub(crate) fn validate_safe_identifier(raw: &str) -> Result<(), PlatformError> {
    if raw.is_empty()
        || raw.len() > 128
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(PlatformError::InvalidIdentifier(raw.to_owned()));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_save_root_resolvers_match_platform_conventions() {
        let win = resolve_windows_save_root(
            "Hintless",
            Some(PathBuf::from("C:/Users/Alice/AppData/Local")),
            None,
        );
        assert_eq!(
            win,
            PathBuf::from("C:/Users/Alice/AppData/Local/Hintless/Saves")
        );

        let mac = resolve_macos_save_root("Hintless", Some(PathBuf::from("/Users/alice")));
        assert_eq!(
            mac,
            PathBuf::from("/Users/alice/Library/Application Support/Hintless/Saves")
        );

        let linux_xdg = resolve_linux_save_root(
            "Hintless",
            Some(PathBuf::from("/home/alice/.xdg_data")),
            Some(PathBuf::from("/home/alice")),
        );
        assert_eq!(
            linux_xdg,
            PathBuf::from("/home/alice/.xdg_data/Hintless/Saves")
        );

        let linux_home =
            resolve_linux_save_root("Hintless", None, Some(PathBuf::from("/home/alice")));
        assert_eq!(
            linux_home,
            PathBuf::from("/home/alice/.local/share/Hintless/Saves")
        );
    }

    #[test]
    fn migration_v1_to_v3_and_downgrade_rejection() {
        let registry = MigrationRegistry::with_builtin_migrations();
        let mut v1 = SavePayload {
            version: SaveVersion(1),
            slot: "demo_slot".into(),
            active_scene: "scenes/wilson_barn.ron".into(),
            active_timeline: String::new(),
            flags: BTreeMap::from([("demo_complete".into(), true)]),
            counters: BTreeMap::new(),
            strings: BTreeMap::new(),
            unlocked_chapters: BTreeSet::new(),
            deferred_achievements: BTreeSet::new(),
        };

        let (v3, trace) = registry.migrate_with_trace(v1.clone()).unwrap();
        assert_eq!(v3.version, SaveVersion(LATEST_SAVE_VERSION));
        assert_eq!(trace, vec![SaveVersion(2), SaveVersion(3)]);
        assert_eq!(v3.active_timeline, "present");
        assert_eq!(v3.flags.get("ch1_completed"), Some(&true));
        assert!(v3.unlocked_chapters.contains("ep01"));
        assert!(v3.deferred_achievements.contains("ach_ch1_complete"));

        // Future save versions must never be silently downgraded.
        v1.version = SaveVersion(LATEST_SAVE_VERSION + 1);
        assert!(matches!(
            registry.migrate(v1),
            Err(PlatformError::DowngradeRejected { .. })
        ));
    }
}
