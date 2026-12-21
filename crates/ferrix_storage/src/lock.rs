//! Deterministic `assets.lock` manifest with SHA-256 verification and scene tags.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    path::{Component, Path},
};
use thiserror::Error;

/// Errors returned by asset lock validation, cache I/O, or compression codecs.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("invalid asset path {0:?}: must be relative without '..' or backslashes")]
    InvalidPath(String),
    #[error("invalid SHA-256 hex digest {0:?}")]
    InvalidSha256(String),
    #[error("asset {0:?} must declare at least one non-blank scene tag")]
    EmptyScenes(String),
    #[error("checksum mismatch for {path:?}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("missing cached object {0} in asset cache")]
    MissingObject(String),
    #[error("missing materialized asset {0:?} in working directory")]
    MissingAsset(String),
    #[error("unsupported or corrupt packed stream: {0}")]
    InvalidStream(String),
    #[error("RON parse error: {0}")]
    RonRead(#[from] ron::error::SpannedError),
    #[error("RON write error: {0}")]
    RonWrite(#[from] ron::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Asset payload format recorded in `assets.lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AssetFormat {
    PackedMesh,
    PackedAnim,
    Ktx2,
    Opus,
    Glb,
    Raw,
}

/// One content-addressed entry in `assets.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetEntry {
    pub sha256: String,
    pub size: u64,
    pub format: AssetFormat,
    pub scenes: BTreeSet<String>,
}

/// Versioned, deterministically sorted `assets.lock` manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetLock {
    pub version: u32,
    pub assets: BTreeMap<String, AssetEntry>,
}

impl Default for AssetLock {
    fn default() -> Self {
        Self::new()
    }
}

impl AssetLock {
    /// Current `assets.lock` schema version.
    pub const VERSION: u32 = 1;

    /// Create an empty `assets.lock`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            version: Self::VERSION,
            assets: BTreeMap::new(),
        }
    }

    /// Insert or replace an asset entry after validating path, digest, and scene tags.
    /// # Errors
    /// Returns [`StorageError`] if any field is invalid.
    pub fn insert(&mut self, logical_path: String, entry: AssetEntry) -> Result<(), StorageError> {
        validate_entry(&logical_path, &entry)?;
        self.assets.insert(logical_path, entry);
        Ok(())
    }

    /// Validate all entries in the lockfile.
    /// # Errors
    /// Returns [`StorageError`] on the first invalid entry.
    pub fn validate(&self) -> Result<(), StorageError> {
        for (path, entry) in &self.assets {
            validate_entry(path, entry)?;
        }
        Ok(())
    }

    /// Parse and validate an `assets.lock` RON document.
    /// # Errors
    /// Returns [`StorageError`] on parse or validation failure.
    pub fn from_ron(source: &str) -> Result<Self, StorageError> {
        let lock: Self = ron::from_str(source)?;
        lock.validate()?;
        Ok(lock)
    }

    /// Serialize to deterministic pretty-printed RON.
    /// # Errors
    /// Returns [`StorageError`] on validation or formatting failure.
    pub fn to_ron(&self) -> Result<String, StorageError> {
        self.validate()?;
        let config = ron::ser::PrettyConfig::new()
            .depth_limit(usize::MAX)
            .new_line("\n")
            .indentor("  ");
        Ok(ron::ser::to_string_pretty(self, config)?)
    }

    /// Total uncompressed/stored byte size of all entries (or entries matching `scene_id`).
    #[must_use]
    pub fn total_bytes(&self, scene_id: Option<&str>) -> u64 {
        self.assets
            .values()
            .filter(|e| scene_id.is_none_or(|s| s == "*" || e.scenes.contains(s)))
            .map(|e| e.size)
            .sum()
    }
}

/// Compute lowercase 64-character SHA-256 hex digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn validate_entry(path: &str, entry: &AssetEntry) -> Result<(), StorageError> {
    if path.is_empty() || path.contains('\\') || path.starts_with('/') {
        return Err(StorageError::InvalidPath(path.to_owned()));
    }
    let p = Path::new(path);
    if p.is_absolute() || !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(StorageError::InvalidPath(path.to_owned()));
    }
    if entry.sha256.len() != 64
        || !entry
            .sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(StorageError::InvalidSha256(entry.sha256.clone()));
    }
    if entry.scenes.is_empty() || entry.scenes.iter().any(|s| s.trim().is_empty()) {
        return Err(StorageError::EmptyScenes(path.to_owned()));
    }
    Ok(())
}
