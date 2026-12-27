//! User-scoped (`<shared_save_root>/<64BitSteamID>/`) Steam Cloud save store
//! implementing [`ferrix_platform::SaveStore`], backed by [`LocalSaveStore`]
//! forward migrations (`v1 -> v2 -> v3`) and deterministic
//! `steam_cloud_manifest.ron` sync state tracking.

use crate::{
    SteamError, SteamUserId, atomic_write_bytes, atomic_write_string, from_ron_str, sha256_hex,
    to_pretty_ron, validate_safe_identifier,
};
use ferrix_platform::{
    LocalSaveStore, MigrationRegistry, PlatformError, SaveHeader, SavePayload, SaveStore,
    default_shared_save_root,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// Deterministic manifest filename stored inside `<shared_save_root>/<64BitSteamID>/`.
pub const STEAM_CLOUD_MANIFEST_FILE: &str = "steam_cloud_manifest.ron";

const CLOUD_MANIFEST_VERSION: u32 = 1;

/// Synchronization state of a save slot relative to Steam Cloud.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SteamCloudStatus {
    /// Local slot matches the last acknowledged Steam Cloud revision.
    Synced,
    /// Local slot was created or updated and awaits upload to Steam Cloud.
    PendingUpload,
    /// Local slot was deleted and awaits deletion propagation to Steam Cloud.
    PendingDelete,
    /// Local and cloud copies diverged prior to conflict resolution.
    Conflict,
}

/// Deterministic conflict resolution strategy used when local and cloud copies diverge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CloudConflictPolicy {
    /// Choose the copy with the higher revision number (tie breaks deterministically to local).
    #[default]
    NewestRevision,
    /// Always keep the local save slot and overwrite the cloud mirror.
    PreferLocal,
    /// Always keep the cloud mirror save slot and overwrite the local copy.
    PreferCloud,
}

/// Side chosen when resolving a Steam Cloud slot conflict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CloudConflictWinner {
    Local,
    Cloud,
}

/// Record describing how a divergent slot was reconciled during mirror sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudConflictResolution {
    pub slot: String,
    pub policy: CloudConflictPolicy,
    pub winner: CloudConflictWinner,
    pub local_revision: u64,
    pub cloud_revision: u64,
    pub resolved_revision: u64,
}

/// Per-slot tracking entry persisted inside `steam_cloud_manifest.ron`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudSlotEntry {
    pub slot: String,
    pub sha256: String,
    pub local_revision: u64,
    pub synced_revision: u64,
    pub status: SteamCloudStatus,
    pub byte_len: u64,
}

/// Deterministic RON manifest (`steam_cloud_manifest.ron`) tracking per-slot
/// SHA-256 digests, revision counters, and Steam Cloud sync status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteamCloudManifest {
    pub version: u32,
    pub app_id: String,
    pub steam_user_id: SteamUserId,
    pub slots: BTreeMap<String, CloudSlotEntry>,
}

impl SteamCloudManifest {
    /// Create an empty manifest for `app_id` and `steam_user_id`.
    #[must_use]
    pub fn new(app_id: impl Into<String>, steam_user_id: SteamUserId) -> Self {
        Self {
            version: CLOUD_MANIFEST_VERSION,
            app_id: app_id.into(),
            steam_user_id,
            slots: BTreeMap::new(),
        }
    }

    /// Serialize this manifest to deterministic pretty-printed RON with LF line endings.
    ///
    /// # Errors
    /// Returns [`PlatformError::RonWrite`] if serialization fails.
    pub fn to_ron(&self) -> Result<String, PlatformError> {
        to_pretty_ron(self)
    }

    /// Parse a [`SteamCloudManifest`] from RON text.
    ///
    /// # Errors
    /// Returns [`PlatformError::RonRead`] if parsing fails.
    pub fn from_ron(source: &str) -> Result<Self, PlatformError> {
        from_ron_str(source)
    }
}

/// Summary of actions taken during [`SteamCloudSaveStore::sync_from_cloud_mirror`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudSyncReport {
    pub uploaded: Vec<String>,
    pub downloaded: Vec<String>,
    pub deleted_locally: Vec<String>,
    pub deleted_remotely: Vec<String>,
    pub unchanged: Vec<String>,
    pub conflicts: Vec<CloudConflictResolution>,
}

/// Steam Cloud-aware [`SaveStore`] scoping slots under
/// `<shared_save_root>/<64BitSteamID>/` (identical across Demo and Full-Game builds).
#[derive(Clone, Debug)]
pub struct SteamCloudSaveStore {
    local: LocalSaveStore,
    steam_user_id: SteamUserId,
    conflict_policy: CloudConflictPolicy,
}

impl SteamCloudSaveStore {
    /// Create a [`SteamCloudSaveStore`] rooted at `shared_root` and scoped to `steam_user_id`.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] if `app_id` is blank or `steam_user_id` is `0`.
    pub fn new(
        app_id: impl Into<String>,
        shared_root: impl Into<PathBuf>,
        steam_user_id: SteamUserId,
    ) -> Result<Self, PlatformError> {
        steam_user_id.validate()?;
        let local = LocalSaveStore::new(app_id, shared_root, Some(steam_user_id.as_dir_name()))?;
        Ok(Self {
            local,
            steam_user_id,
            conflict_policy: CloudConflictPolicy::NewestRevision,
        })
    }

    /// Create a [`SteamCloudSaveStore`] rooted at the OS-standard shared save directory
    /// returned by [`default_shared_save_root`], shared identically between Demo and
    /// Full-Game builds.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] if `app_id` is blank or `steam_user_id` is `0`.
    pub fn shared_default(
        app_id: impl Into<String>,
        steam_user_id: SteamUserId,
    ) -> Result<Self, PlatformError> {
        let app_id = app_id.into();
        let root = default_shared_save_root(&app_id);
        Self::new(app_id, root, steam_user_id)
    }

    /// Override the forward-migration registry delegated to the inner [`LocalSaveStore`].
    #[must_use]
    pub fn with_migrations(mut self, migrations: MigrationRegistry) -> Self {
        self.local = self.local.with_migrations(migrations);
        self
    }

    /// Configure the default conflict resolution policy for this store.
    #[must_use]
    pub const fn with_conflict_policy(mut self, policy: CloudConflictPolicy) -> Self {
        self.conflict_policy = policy;
        self
    }

    /// Application identifier recorded in save headers and `steam_cloud_manifest.ron`.
    #[must_use]
    pub fn app_id(&self) -> &str {
        self.local.app_id()
    }

    /// 64-bit Steam user identifier scoping this store's subdirectory.
    #[must_use]
    pub const fn steam_user_id(&self) -> SteamUserId {
        self.steam_user_id
    }

    /// Default [`CloudConflictPolicy`] configured on this store.
    #[must_use]
    pub const fn conflict_policy(&self) -> CloudConflictPolicy {
        self.conflict_policy
    }

    /// User-scoped save directory (`<shared_save_root>/<64BitSteamID>/`).
    #[must_use]
    pub fn effective_dir(&self) -> PathBuf {
        self.local.effective_dir()
    }

    /// Path to `steam_cloud_manifest.ron` for this Steam user.
    #[must_use]
    pub fn manifest_path(&self) -> PathBuf {
        self.effective_dir().join(STEAM_CLOUD_MANIFEST_FILE)
    }

    /// Compute the filesystem path for a validated save `slot`.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] if `slot` contains unsafe characters.
    pub fn slot_path(&self, slot: &str) -> Result<PathBuf, PlatformError> {
        self.local.slot_path(slot)
    }

    /// Access the underlying [`LocalSaveStore`] used for atomic slot I/O and migrations.
    #[must_use]
    pub const fn local_store(&self) -> &LocalSaveStore {
        &self.local
    }

    /// Load `steam_cloud_manifest.ron` from disk, or return a fresh empty manifest if absent.
    ///
    /// # Errors
    /// Returns [`PlatformError`] if the manifest cannot be read, parsed, or belongs to
    /// a different Steam user.
    pub fn load_manifest(&self) -> Result<SteamCloudManifest, PlatformError> {
        load_manifest_at(&self.manifest_path(), self.app_id(), self.steam_user_id)
    }

    /// Inspect the current [`SteamCloudStatus`] for `slot` (detecting untracked or
    /// externally modified local `.sav` files as [`SteamCloudStatus::PendingUpload`]).
    ///
    /// # Errors
    /// Returns [`PlatformError`] on invalid slot identifier or filesystem errors.
    pub fn slot_status(&self, slot: &str) -> Result<Option<SteamCloudStatus>, PlatformError> {
        validate_safe_identifier(slot)?;
        let manifest = self.load_manifest()?;
        let path = self.slot_path(slot)?;
        let disk_info = read_file_digest(&path)?;
        let entry = manifest.slots.get(slot);

        match (disk_info, entry) {
            (Some((sha, _)), Some(existing)) => {
                if existing.status == SteamCloudStatus::Synced && existing.sha256 == sha {
                    Ok(Some(SteamCloudStatus::Synced))
                } else {
                    Ok(Some(SteamCloudStatus::PendingUpload))
                }
            }
            (Some(_), None) => Ok(Some(SteamCloudStatus::PendingUpload)),
            (None, Some(existing)) => Ok(Some(existing.status)),
            (None, None) => Ok(None),
        }
    }

    /// Return all save slots that require upload to Steam Cloud in deterministic sorted order.
    ///
    /// Includes slots recorded as [`SteamCloudStatus::PendingUpload`], untracked `.sav`
    /// files on disk (for example legacy saves migrated from another build), and files
    /// whose on-disk SHA-256 differs from the manifest.
    ///
    /// # Errors
    /// Returns [`PlatformError`] on manifest or filesystem errors.
    pub fn pending_cloud_uploads(&self) -> Result<Vec<CloudSlotEntry>, PlatformError> {
        let manifest = self.load_manifest()?;
        let disk_slots = scan_sav_files(&self.effective_dir())?;
        let mut names = BTreeSet::new();
        for name in manifest.slots.keys() {
            names.insert(name.clone());
        }
        for name in disk_slots.keys() {
            names.insert(name.clone());
        }

        let mut pending = Vec::new();
        for slot in names {
            let disk = disk_slots.get(&slot);
            let tracked = manifest.slots.get(&slot);
            match (disk, tracked) {
                (Some((sha, byte_len)), Some(existing)) => {
                    if existing.sha256 != *sha {
                        pending.push(CloudSlotEntry {
                            slot,
                            sha256: sha.clone(),
                            local_revision: existing.local_revision.saturating_add(1).max(1),
                            synced_revision: existing.synced_revision,
                            status: SteamCloudStatus::PendingUpload,
                            byte_len: *byte_len,
                        });
                    } else if existing.status != SteamCloudStatus::Synced {
                        pending.push(existing.clone());
                    }
                }
                (Some((sha, byte_len)), None) => {
                    pending.push(CloudSlotEntry {
                        slot,
                        sha256: sha.clone(),
                        local_revision: 1,
                        synced_revision: 0,
                        status: SteamCloudStatus::PendingUpload,
                        byte_len: *byte_len,
                    });
                }
                (None, _) => {}
            }
        }
        Ok(pending)
    }

    /// Return all save slots marked [`SteamCloudStatus::PendingDelete`] awaiting cloud deletion.
    ///
    /// # Errors
    /// Returns [`PlatformError`] on manifest read failure.
    pub fn pending_cloud_deletes(&self) -> Result<Vec<CloudSlotEntry>, PlatformError> {
        let manifest = self.load_manifest()?;
        Ok(manifest
            .slots
            .values()
            .filter(|entry| entry.status == SteamCloudStatus::PendingDelete)
            .cloned()
            .collect())
    }

    /// Mark `slot` as synchronized with Steam Cloud and persist `steam_cloud_manifest.ron`.
    ///
    /// If the slot was [`SteamCloudStatus::PendingDelete`] and no local `.sav` exists,
    /// its tombstone is cleared from the manifest after returning the synced record.
    ///
    /// # Errors
    /// Returns [`PlatformError::SlotNotFound`] if `slot` neither exists on disk nor in
    /// the manifest, or [`PlatformError`] on I/O or validation errors.
    pub fn mark_synced(&self, slot: &str) -> Result<CloudSlotEntry, PlatformError> {
        validate_safe_identifier(slot)?;
        let mut manifest = self.load_manifest()?;
        let path = self.slot_path(slot)?;

        if let Some((sha, byte_len)) = read_file_digest(&path)? {
            let next_rev = manifest.slots.get(slot).map_or(1, |entry| {
                if entry.sha256 == sha && entry.local_revision > 0 {
                    entry.local_revision
                } else {
                    entry.local_revision.saturating_add(1).max(1)
                }
            });
            let entry = CloudSlotEntry {
                slot: slot.to_owned(),
                sha256: sha,
                local_revision: next_rev,
                synced_revision: next_rev,
                status: SteamCloudStatus::Synced,
                byte_len,
            };
            manifest.slots.insert(slot.to_owned(), entry.clone());
            save_manifest_at(&self.manifest_path(), &manifest)?;
            return Ok(entry);
        }

        if let Some(existing) = manifest.slots.remove(slot) {
            let finalized = CloudSlotEntry {
                slot: existing.slot,
                sha256: String::new(),
                local_revision: existing.local_revision,
                synced_revision: existing.local_revision,
                status: SteamCloudStatus::Synced,
                byte_len: 0,
            };
            save_manifest_at(&self.manifest_path(), &manifest)?;
            return Ok(finalized);
        }

        Err(PlatformError::SlotNotFound(slot.to_owned()))
    }

    /// Synchronize slots bidirectionally against a local/offline Steam Cloud mirror
    /// directory (`<mirror_root>/<64BitSteamID>/`) using deterministic conflict resolution.
    ///
    /// - Downloads missing or newer remote slots into the user-scoped local directory
    ///   (ready for automatic `v1 -> v2 -> v3` migration on [`SaveStore::read_slot`]).
    /// - Uploads pending local slots into the cloud mirror.
    /// - Propagates synced deletions cleanly.
    /// - Resolves divergent edits deterministically according to `policy`
    ///   ([`CloudConflictPolicy::NewestRevision`], [`CloudConflictPolicy::PreferLocal`],
    ///   or [`CloudConflictPolicy::PreferCloud`]).
    ///
    /// # Errors
    /// Returns [`PlatformError`] on manifest corruption, unsafe slot names, or I/O errors.
    #[allow(clippy::too_many_lines)]
    pub fn sync_from_cloud_mirror(
        &self,
        mirror_root: &Path,
        policy: CloudConflictPolicy,
    ) -> Result<CloudSyncReport, PlatformError> {
        let local_dir = self.effective_dir();
        let mirror_dir = mirror_root.join(self.steam_user_id.as_dir_name());
        fs::create_dir_all(&local_dir)?;
        fs::create_dir_all(&mirror_dir)?;

        let local_manifest_path = self.manifest_path();
        let mirror_manifest_path = mirror_dir.join(STEAM_CLOUD_MANIFEST_FILE);

        let mut local_manifest =
            load_manifest_at(&local_manifest_path, self.app_id(), self.steam_user_id)?;
        let mut mirror_manifest =
            load_manifest_at(&mirror_manifest_path, self.app_id(), self.steam_user_id)?;

        let local_files = scan_sav_files(&local_dir)?;
        let mirror_files = scan_sav_files(&mirror_dir)?;

        let mut all_slots = BTreeSet::new();
        for key in local_manifest
            .slots
            .keys()
            .chain(mirror_manifest.slots.keys())
            .chain(local_files.keys())
            .chain(mirror_files.keys())
        {
            validate_safe_identifier(key)?;
            all_slots.insert(key.clone());
        }

        let mut report = CloudSyncReport::default();

        for slot in all_slots {
            let local_disk = local_files.get(&slot);
            let mirror_disk = mirror_files.get(&slot);
            let local_entry = local_manifest.slots.get(&slot).cloned();
            let mirror_entry = mirror_manifest.slots.get(&slot).cloned();

            let local_path = local_dir.join(format!("{slot}.sav"));
            let mirror_path = mirror_dir.join(format!("{slot}.sav"));

            let (local_rev, local_synced_rev, local_dirty, local_pending_delete) =
                evaluate_local_state(local_disk, local_entry.as_ref());
            let cloud_rev = evaluate_cloud_revision(mirror_disk, mirror_entry.as_ref());

            match (local_disk, mirror_disk) {
                (Some((local_sha, local_len)), None) => {
                    if !local_dirty && local_synced_rev > 0 {
                        // Deleted remotely while local remained clean.
                        if local_path.exists() {
                            fs::remove_file(&local_path)?;
                        }
                        local_manifest.slots.remove(&slot);
                        mirror_manifest.slots.remove(&slot);
                        report.deleted_locally.push(slot);
                    } else {
                        // Upload new or locally modified slot to cloud mirror.
                        let raw = fs::read(&local_path)?;
                        atomic_write_bytes(&mirror_path, &raw)?;
                        let rev = local_rev.max(1);
                        let synced = synced_entry(&slot, local_sha, rev, *local_len);
                        local_manifest.slots.insert(slot.clone(), synced.clone());
                        mirror_manifest.slots.insert(slot.clone(), synced);
                        report.uploaded.push(slot);
                    }
                }
                (None, Some((cloud_sha, cloud_len))) => {
                    if local_pending_delete {
                        if cloud_rev <= local_synced_rev {
                            // Fast-forward local deletion to cloud mirror.
                            if mirror_path.exists() {
                                fs::remove_file(&mirror_path)?;
                            }
                            local_manifest.slots.remove(&slot);
                            mirror_manifest.slots.remove(&slot);
                            report.deleted_remotely.push(slot);
                        } else {
                            // Conflict: deleted locally while modified in cloud.
                            let winner = resolve_conflict(policy, local_rev, cloud_rev);
                            let resolved_rev = local_rev.max(cloud_rev).saturating_add(1);
                            report.conflicts.push(CloudConflictResolution {
                                slot: slot.clone(),
                                policy,
                                winner,
                                local_revision: local_rev,
                                cloud_revision: cloud_rev,
                                resolved_revision: resolved_rev,
                            });
                            match winner {
                                CloudConflictWinner::Local => {
                                    if mirror_path.exists() {
                                        fs::remove_file(&mirror_path)?;
                                    }
                                    local_manifest.slots.remove(&slot);
                                    mirror_manifest.slots.remove(&slot);
                                    report.deleted_remotely.push(slot);
                                }
                                CloudConflictWinner::Cloud => {
                                    let raw = fs::read(&mirror_path)?;
                                    atomic_write_bytes(&local_path, &raw)?;
                                    let synced =
                                        synced_entry(&slot, cloud_sha, resolved_rev, *cloud_len);
                                    local_manifest.slots.insert(slot.clone(), synced.clone());
                                    mirror_manifest.slots.insert(slot.clone(), synced);
                                    report.downloaded.push(slot);
                                }
                            }
                        }
                    } else {
                        // Fresh download from cloud mirror (e.g. Demo -> Full-Game or new device).
                        let raw = fs::read(&mirror_path)?;
                        atomic_write_bytes(&local_path, &raw)?;
                        let rev = cloud_rev.max(1);
                        let synced = synced_entry(&slot, cloud_sha, rev, *cloud_len);
                        local_manifest.slots.insert(slot.clone(), synced.clone());
                        mirror_manifest.slots.insert(slot.clone(), synced);
                        report.downloaded.push(slot);
                    }
                }
                (Some((local_sha, local_len)), Some((cloud_sha, cloud_len))) => {
                    if local_sha == cloud_sha {
                        let rev = local_rev.max(cloud_rev).max(1);
                        let synced = synced_entry(&slot, local_sha, rev, *local_len);
                        local_manifest.slots.insert(slot.clone(), synced.clone());
                        mirror_manifest.slots.insert(slot.clone(), synced);
                        report.unchanged.push(slot);
                    } else if !local_dirty && cloud_rev > local_synced_rev {
                        // Fast-forward download from cloud.
                        let raw = fs::read(&mirror_path)?;
                        atomic_write_bytes(&local_path, &raw)?;
                        let rev = cloud_rev.max(1);
                        let synced = synced_entry(&slot, cloud_sha, rev, *cloud_len);
                        local_manifest.slots.insert(slot.clone(), synced.clone());
                        mirror_manifest.slots.insert(slot.clone(), synced);
                        report.downloaded.push(slot);
                    } else if local_dirty && cloud_rev <= local_synced_rev {
                        // Fast-forward upload from local.
                        let raw = fs::read(&local_path)?;
                        atomic_write_bytes(&mirror_path, &raw)?;
                        let rev = local_rev.max(1);
                        let synced = synced_entry(&slot, local_sha, rev, *local_len);
                        local_manifest.slots.insert(slot.clone(), synced.clone());
                        mirror_manifest.slots.insert(slot.clone(), synced);
                        report.uploaded.push(slot);
                    } else {
                        // Divergent conflict: resolve deterministically using `policy`.
                        let winner = resolve_conflict(policy, local_rev, cloud_rev);
                        let resolved_rev = local_rev.max(cloud_rev).saturating_add(1);
                        report.conflicts.push(CloudConflictResolution {
                            slot: slot.clone(),
                            policy,
                            winner,
                            local_revision: local_rev,
                            cloud_revision: cloud_rev,
                            resolved_revision: resolved_rev,
                        });
                        match winner {
                            CloudConflictWinner::Local => {
                                let raw = fs::read(&local_path)?;
                                atomic_write_bytes(&mirror_path, &raw)?;
                                let synced =
                                    synced_entry(&slot, local_sha, resolved_rev, *local_len);
                                local_manifest.slots.insert(slot.clone(), synced.clone());
                                mirror_manifest.slots.insert(slot.clone(), synced);
                                report.uploaded.push(slot);
                            }
                            CloudConflictWinner::Cloud => {
                                let raw = fs::read(&mirror_path)?;
                                atomic_write_bytes(&local_path, &raw)?;
                                let synced =
                                    synced_entry(&slot, cloud_sha, resolved_rev, *cloud_len);
                                local_manifest.slots.insert(slot.clone(), synced.clone());
                                mirror_manifest.slots.insert(slot.clone(), synced);
                                report.downloaded.push(slot);
                            }
                        }
                    }
                }
                (None, None) => {
                    // Clean up orphaned tombstones when absent from both sides.
                    local_manifest.slots.remove(&slot);
                    mirror_manifest.slots.remove(&slot);
                }
            }
        }

        save_manifest_at(&local_manifest_path, &local_manifest)?;
        save_manifest_at(&mirror_manifest_path, &mirror_manifest)?;
        Ok(report)
    }
}

impl SaveStore for SteamCloudSaveStore {
    fn save_root(&self) -> &Path {
        self.local.save_root()
    }

    fn read_slot(&self, slot: &str) -> Result<SavePayload, PlatformError> {
        self.local.read_slot(slot)
    }

    fn write_slot(&self, slot: &str, payload: &SavePayload) -> Result<SaveHeader, PlatformError> {
        let header = self.local.write_slot(slot, payload)?;
        let path = self.local.slot_path(slot)?;
        let (sha, byte_len) =
            read_file_digest(&path)?.ok_or_else(|| PlatformError::SlotNotFound(slot.to_owned()))?;

        let mut manifest = self.load_manifest()?;
        let entry = match manifest.slots.get(slot) {
            Some(existing)
                if existing.sha256 == sha && existing.status == SteamCloudStatus::Synced =>
            {
                existing.clone()
            }
            Some(existing) => CloudSlotEntry {
                slot: slot.to_owned(),
                sha256: sha,
                local_revision: existing.local_revision.saturating_add(1).max(1),
                synced_revision: existing.synced_revision,
                status: SteamCloudStatus::PendingUpload,
                byte_len,
            },
            None => CloudSlotEntry {
                slot: slot.to_owned(),
                sha256: sha,
                local_revision: 1,
                synced_revision: 0,
                status: SteamCloudStatus::PendingUpload,
                byte_len,
            },
        };
        manifest.slots.insert(slot.to_owned(), entry);
        save_manifest_at(&self.manifest_path(), &manifest)?;
        Ok(header)
    }

    fn delete_slot(&self, slot: &str) -> Result<bool, PlatformError> {
        let deleted = self.local.delete_slot(slot)?;
        if !deleted {
            return Ok(false);
        }

        let manifest_path = self.manifest_path();
        if manifest_path.is_file() {
            let mut manifest = self.load_manifest()?;
            if let Some(existing) = manifest.slots.get_mut(slot) {
                if existing.synced_revision > 0 {
                    existing.sha256.clear();
                    existing.byte_len = 0;
                    existing.local_revision = existing.local_revision.saturating_add(1);
                    existing.status = SteamCloudStatus::PendingDelete;
                } else {
                    manifest.slots.remove(slot);
                }
                save_manifest_at(&manifest_path, &manifest)?;
            }
        }
        Ok(true)
    }

    fn list_slots(&self) -> Result<Vec<String>, PlatformError> {
        self.local.list_slots()
    }
}

const fn resolve_conflict(
    policy: CloudConflictPolicy,
    local_rev: u64,
    cloud_rev: u64,
) -> CloudConflictWinner {
    match policy {
        CloudConflictPolicy::PreferLocal => CloudConflictWinner::Local,
        CloudConflictPolicy::PreferCloud => CloudConflictWinner::Cloud,
        CloudConflictPolicy::NewestRevision => {
            if cloud_rev > local_rev {
                CloudConflictWinner::Cloud
            } else {
                CloudConflictWinner::Local
            }
        }
    }
}

fn evaluate_local_state(
    disk: Option<&(String, u64)>,
    entry: Option<&CloudSlotEntry>,
) -> (u64, u64, bool, bool) {
    match (disk, entry) {
        (Some((sha, _)), Some(existing)) => {
            let content_changed = existing.sha256 != *sha;
            let local_rev = if content_changed {
                existing.local_revision.saturating_add(1).max(1)
            } else {
                existing.local_revision.max(1)
            };
            let dirty = content_changed || existing.status != SteamCloudStatus::Synced;
            (local_rev, existing.synced_revision, dirty, false)
        }
        (Some(_), None) => (1, 0, true, false),
        (None, Some(existing)) => {
            let pending_del = existing.status == SteamCloudStatus::PendingDelete;
            (
                existing.local_revision,
                existing.synced_revision,
                pending_del,
                pending_del,
            )
        }
        (None, None) => (0, 0, false, false),
    }
}

fn evaluate_cloud_revision(disk: Option<&(String, u64)>, entry: Option<&CloudSlotEntry>) -> u64 {
    match (disk, entry) {
        (Some((sha, _)), Some(existing)) => {
            if existing.sha256 == *sha {
                existing.local_revision.max(1)
            } else {
                existing.local_revision.saturating_add(1).max(1)
            }
        }
        (Some(_), None) => 1,
        (None, _) => 0,
    }
}

fn synced_entry(slot: &str, sha256: &str, revision: u64, byte_len: u64) -> CloudSlotEntry {
    CloudSlotEntry {
        slot: slot.to_owned(),
        sha256: sha256.to_owned(),
        local_revision: revision,
        synced_revision: revision,
        status: SteamCloudStatus::Synced,
        byte_len,
    }
}

fn load_manifest_at(
    path: &Path,
    expected_app_id: &str,
    expected_user: SteamUserId,
) -> Result<SteamCloudManifest, PlatformError> {
    if !path.is_file() {
        return Ok(SteamCloudManifest::new(expected_app_id, expected_user));
    }
    let raw = fs::read_to_string(path)?;
    let manifest = SteamCloudManifest::from_ron(&raw)?;
    if manifest.steam_user_id != expected_user {
        return Err(SteamError::ManifestMismatch {
            path: path.display().to_string(),
            reason: format!(
                "manifest SteamUserId {} does not match store SteamUserId {}",
                manifest.steam_user_id, expected_user
            ),
        }
        .into());
    }
    Ok(manifest)
}

fn save_manifest_at(path: &Path, manifest: &SteamCloudManifest) -> Result<(), PlatformError> {
    let encoded = manifest.to_ron()?;
    atomic_write_string(path, &encoded)
}

fn read_file_digest(path: &Path) -> Result<Option<(String, u64)>, PlatformError> {
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(path)?;
    let byte_len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    Ok(Some((sha256_hex(&bytes), byte_len)))
}

fn scan_sav_files(dir: &Path) -> Result<BTreeMap<String, (String, u64)>, PlatformError> {
    let mut out = BTreeMap::new();
    if !dir.is_dir() {
        return Ok(out);
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);

    for entry in entries {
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
            validate_safe_identifier(stem)?;
            if let Some(digest) = read_file_digest(&path)? {
                out.insert(stem.to_owned(), digest);
            }
        }
    }
    Ok(out)
}
