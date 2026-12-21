//! Shared content-addressed asset cache with zero-copy hardlink deduplication
//! and sparse scene-level pulling.
use crate::lock::{AssetEntry, AssetFormat, AssetLock, StorageError, sha256_hex};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

/// How an asset was materialized into a project working directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterializeMode {
    /// Zero-copy filesystem hardlink to `~/.cache/ferrix_assets/<sha256>`.
    HardLinked,
    /// Fallback byte copy (e.g. when cache and working tree are on different filesystems).
    Copied,
    /// Existing working-tree file already matched the expected SHA-256.
    UpToDate,
}

/// Summary of a sparse `pull_scene` operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullReport {
    pub linked: usize,
    pub copied: usize,
    pub skipped: usize,
    pub total_bytes: u64,
}

/// Content-addressed local cache storing immutable blobs at `<root>/<sha256>`.
#[derive(Debug, Clone)]
pub struct AssetCache {
    root: PathBuf,
}

impl AssetCache {
    /// Open or prepare an asset cache at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Default per-user cache location (`~/.cache/ferrix_assets`, or OS temp fallback).
    #[must_use]
    pub fn default_user_cache() -> Self {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|h| PathBuf::from(h).join(".cache"))
            })
            .unwrap_or_else(std::env::temp_dir);
        Self::new(base.join("ferrix_assets"))
    }

    /// Path to the cache root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path to a cached object blob by its SHA-256 hex digest.
    #[must_use]
    pub fn object_path(&self, sha256: &str) -> PathBuf {
        self.root.join(sha256)
    }

    /// Store `bytes` in the cache atomically and return its SHA-256 hex digest.
    /// # Errors
    /// Returns [`StorageError`] on I/O failure.
    pub fn ingest(&self, bytes: &[u8]) -> Result<String, StorageError> {
        let hash = sha256_hex(bytes);
        let dest = self.object_path(&hash);
        if dest.exists() {
            return Ok(hash);
        }
        fs::create_dir_all(&self.root)?;
        let tmp = self
            .root
            .join(format!(".{hash}.{}.tmp", std::process::id()));
        fs::write(&tmp, bytes)?;
        if let Err(err) = fs::rename(&tmp, &dest) {
            let _ = fs::remove_file(&tmp);
            if !dest.exists() {
                return Err(err.into());
            }
        }
        Ok(hash)
    }

    /// Ingest a file from disk and construct a validated [`AssetEntry`].
    /// # Errors
    /// Returns [`StorageError`] on read or cache write failure.
    pub fn ingest_file(
        &self,
        source: &Path,
        format: AssetFormat,
        scenes: BTreeSet<String>,
    ) -> Result<AssetEntry, StorageError> {
        let bytes = fs::read(source)?;
        let size = bytes.len() as u64;
        let sha256 = self.ingest(&bytes)?;
        Ok(AssetEntry {
            sha256,
            size,
            format,
            scenes,
        })
    }

    /// Materialize a cached object into `dest`, preferring a zero-copy hardlink.
    /// # Errors
    /// Returns [`StorageError`] if the cached object is missing, corrupted, or cannot be linked/copied.
    pub fn materialize(
        &self,
        expected_sha256: &str,
        dest: &Path,
    ) -> Result<MaterializeMode, StorageError> {
        let obj = self.object_path(expected_sha256);
        if !obj.exists() {
            return Err(StorageError::MissingObject(expected_sha256.to_owned()));
        }
        if dest.exists() {
            let existing = fs::read(dest)?;
            if sha256_hex(&existing) == expected_sha256 {
                return Ok(MaterializeMode::UpToDate);
            }
            fs::remove_file(dest)?;
        }
        let cached_bytes = fs::read(&obj)?;
        let actual = sha256_hex(&cached_bytes);
        if actual != expected_sha256 {
            return Err(StorageError::ChecksumMismatch {
                path: obj.display().to_string(),
                expected: expected_sha256.to_owned(),
                actual,
            });
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::hard_link(&obj, dest).is_ok() {
            Ok(MaterializeMode::HardLinked)
        } else {
            fs::copy(&obj, dest)?;
            Ok(MaterializeMode::Copied)
        }
    }

    /// Sparse scene-level pull: materialize only assets tagged with `scene_id` (or `*` for all).
    /// # Errors
    /// Returns [`StorageError`] if the lockfile is invalid or any required object is missing/corrupt.
    pub fn pull_scene(
        &self,
        lock: &AssetLock,
        scene_id: &str,
        workdir: &Path,
    ) -> Result<PullReport, StorageError> {
        lock.validate()?;
        let mut report = PullReport::default();
        for (logical, entry) in &lock.assets {
            if scene_id != "*" && !entry.scenes.contains(scene_id) {
                continue;
            }
            let dest = workdir.join(logical);
            match self.materialize(&entry.sha256, &dest)? {
                MaterializeMode::HardLinked => report.linked += 1,
                MaterializeMode::Copied => report.copied += 1,
                MaterializeMode::UpToDate => report.skipped += 1,
            }
            report.total_bytes += entry.size;
        }
        Ok(report)
    }

    /// Verify all materialized assets in `workdir` against `lock` (optionally scoped to `scene_id`).
    /// # Errors
    /// Returns [`StorageError`] on missing files or checksum mismatch.
    pub fn verify_workdir(
        lock: &AssetLock,
        workdir: &Path,
        scene_id: Option<&str>,
    ) -> Result<usize, StorageError> {
        lock.validate()?;
        let mut checked = 0usize;
        for (logical, entry) in &lock.assets {
            if let Some(scene) = scene_id {
                if scene != "*" && !entry.scenes.contains(scene) {
                    continue;
                }
            }
            let path = workdir.join(logical);
            if !path.exists() {
                return Err(StorageError::MissingAsset(logical.clone()));
            }
            let bytes = fs::read(&path)?;
            let actual = sha256_hex(&bytes);
            if actual != entry.sha256 {
                return Err(StorageError::ChecksumMismatch {
                    path: logical.clone(),
                    expected: entry.sha256.clone(),
                    actual,
                });
            }
            checked += 1;
        }
        Ok(checked)
    }
}
