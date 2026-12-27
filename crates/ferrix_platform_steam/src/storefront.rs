//! Steam storefront implementation ([`SteamStorefront`]), pure-Rust Valve
//! `KeyValues` (`.acf` / `.vdf`) parser, Steam installation & `steam_appid.txt`
//! discovery, episodic DLC depot mapping (`ep01`..`ep06`), offline fallback,
//! and deferred Demo -> Full-Game achievement unlocking with local cache
//! persistence (`steam_achievements_cache.ron`).

use crate::{
    SteamError, SteamUserId, atomic_write_string, from_ron_str, to_pretty_ron,
    validate_safe_identifier,
};
use ferrix_platform::{PlatformError, SavePayload, Storefront};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// Deterministic offline achievement cache filename written by [`SteamStorefront`].
pub const STEAM_ACHIEVEMENTS_CACHE_FILE: &str = "steam_achievements_cache.ron";

const ACHIEVEMENT_CACHE_VERSION: u32 = 1;
const MAX_VDF_DEPTH: usize = 64;

/// Mapping between numeric Steam depot IDs and lowercase Ferrix episodic pack names
/// (for example `core`, `ep01`..`ep06`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SteamDepotMap {
    depot_to_pack: BTreeMap<u32, String>,
}

impl SteamDepotMap {
    /// Construct an empty [`SteamDepotMap`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            depot_to_pack: BTreeMap::new(),
        }
    }

    /// Construct a [`SteamDepotMap`] from an iterator of `(depot_id, pack_name)` pairs.
    #[must_use]
    pub fn from_entries<I, S>(entries: I) -> Self
    where
        I: IntoIterator<Item = (u32, S)>,
        S: Into<String>,
    {
        let mut map = Self::new();
        for (depot_id, pack) in entries {
            map.insert(depot_id, pack);
        }
        map
    }

    /// Insert or replace a mapping from `depot_id` to normalized pack name `pack`.
    pub fn insert(&mut self, depot_id: u32, pack: impl Into<String>) {
        let normalized = normalize_pack(pack.into().as_str());
        if !normalized.is_empty() {
            self.depot_to_pack.insert(depot_id, normalized);
        }
    }

    /// Look up the Ferrix pack name mapped to `depot_id`.
    #[must_use]
    pub fn pack_for_depot(&self, depot_id: u32) -> Option<&str> {
        self.depot_to_pack.get(&depot_id).map(String::as_str)
    }

    /// Look up the first Steam depot ID mapped to `pack` (case-insensitive).
    #[must_use]
    pub fn depot_for_pack(&self, pack: &str) -> Option<u32> {
        let normalized = normalize_pack(pack);
        self.depot_to_pack
            .iter()
            .find_map(|(&depot_id, name)| (name == &normalized).then_some(depot_id))
    }

    /// Resolve a set of installed numeric Steam depot IDs into normalized Ferrix pack names.
    #[must_use]
    pub fn resolve_packs(&self, depot_ids: &BTreeSet<u32>) -> BTreeSet<String> {
        depot_ids
            .iter()
            .filter_map(|id| self.depot_to_pack.get(id))
            .map(|pack| normalize_pack(pack))
            .filter(|pack| !pack.is_empty())
            .collect()
    }

    /// Borrow the underlying sorted `BTreeMap<u32, String>`.
    #[must_use]
    pub const fn entries(&self) -> &BTreeMap<u32, String> {
        &self.depot_to_pack
    }

    /// Consume this wrapper and return the underlying `BTreeMap<u32, String>`.
    #[must_use]
    pub fn into_inner(self) -> BTreeMap<u32, String> {
        self.depot_to_pack
    }
}

impl From<BTreeMap<u32, String>> for SteamDepotMap {
    fn from(raw: BTreeMap<u32, String>) -> Self {
        Self::from_entries(raw)
    }
}

impl From<SteamDepotMap> for BTreeMap<u32, String> {
    fn from(value: SteamDepotMap) -> Self {
        value.depot_to_pack
    }
}

/// Steam application configuration mapping `AppIDs`, Demo mode, episodic DLC depots,
/// and internal save/achievement keys to Steam API achievement names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamAppConfig {
    pub app_id: u32,
    pub demo_app_id: Option<u32>,
    pub is_demo: bool,
    pub depot_to_pack: BTreeMap<u32, String>,
    pub achievement_map: BTreeMap<String, String>,
}

impl SteamAppConfig {
    /// Create a minimal [`SteamAppConfig`] for `app_id`.
    #[must_use]
    pub const fn new(app_id: u32, is_demo: bool) -> Self {
        Self {
            app_id,
            demo_app_id: None,
            is_demo,
            depot_to_pack: BTreeMap::new(),
            achievement_map: BTreeMap::new(),
        }
    }

    /// Configure the companion Steam Demo `AppID`.
    #[must_use]
    pub const fn with_demo_app_id(mut self, demo_app_id: u32) -> Self {
        self.demo_app_id = Some(demo_app_id);
        self
    }

    /// Register a single Steam depot ID -> Ferrix pack mapping (e.g. `ep01`..`ep06`).
    #[must_use]
    pub fn with_depot(mut self, depot_id: u32, pack: impl Into<String>) -> Self {
        let normalized = normalize_pack(pack.into().as_str());
        if !normalized.is_empty() {
            self.depot_to_pack.insert(depot_id, normalized);
        }
        self
    }

    /// Replace `depot_to_pack` from a [`SteamDepotMap`].
    #[must_use]
    pub fn with_depot_map(mut self, map: SteamDepotMap) -> Self {
        self.depot_to_pack = map.into_inner();
        self
    }

    /// Map a logical save flag or internal achievement key (for example `"ch1_completed"`)
    /// to its Steamworks API achievement name (for example `"ACH_CH1_COMPLETE"`).
    #[must_use]
    pub fn with_achievement(
        mut self,
        internal_key: impl Into<String>,
        steam_api_name: impl Into<String>,
    ) -> Self {
        self.achievement_map
            .insert(internal_key.into(), steam_api_name.into());
        self
    }

    /// Active `AppID` for this build (`demo_app_id` when in Demo mode if set, else `app_id`).
    #[must_use]
    pub const fn active_app_id(&self) -> u32 {
        if self.is_demo {
            match self.demo_app_id {
                Some(demo_id) => demo_id,
                None => self.app_id,
            }
        } else {
            self.app_id
        }
    }

    /// Return a normalized [`SteamDepotMap`] view of `self.depot_to_pack`.
    #[must_use]
    pub fn depot_map(&self) -> SteamDepotMap {
        SteamDepotMap::from(self.depot_to_pack.clone())
    }

    /// Resolve a logical flag, deferred achievement key, or Steam API name into the
    /// canonical Steam achievement identifier.
    #[must_use]
    pub fn resolve_achievement_id(&self, raw: &str) -> String {
        if let Some(mapped) = self.achievement_map.get(raw) {
            return mapped.clone();
        }
        for (key, value) in &self.achievement_map {
            if key.eq_ignore_ascii_case(raw) || value.eq_ignore_ascii_case(raw) {
                return value.clone();
            }
        }
        raw.to_owned()
    }
}

/// Depot entry extracted from `InstalledDepots` in a Steam `appmanifest_<appid>.acf`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcfDepotEntry {
    pub depot_id: u32,
    pub manifest_id: Option<String>,
    pub size_bytes: Option<u64>,
    pub dlc_app_id: Option<u32>,
}

/// Structured representation of a parsed Steam `steamapps/appmanifest_<appid>.acf` file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcfManifest {
    pub app_id: u32,
    pub name: String,
    pub install_dir: String,
    pub state_flags: u32,
    pub build_id: Option<u64>,
    pub last_owner: Option<SteamUserId>,
    pub installed_depots: BTreeMap<u32, AcfDepotEntry>,
    pub mounted_depots: BTreeMap<u32, String>,
}

impl AcfManifest {
    /// Returns `true` when Steam's `StateFullyInstalled` flag (`0x4`) is set.
    #[must_use]
    pub const fn is_fully_installed(&self) -> bool {
        (self.state_flags & 4) != 0
    }

    /// Return the sorted union of depot IDs present in `InstalledDepots` and `MountedDepots`.
    #[must_use]
    pub fn all_depot_ids(&self) -> BTreeSet<u32> {
        let mut ids: BTreeSet<u32> = self.installed_depots.keys().copied().collect();
        ids.extend(self.mounted_depots.keys().copied());
        ids
    }

    /// Returns `true` if `depot_id` is listed in either `InstalledDepots` or `MountedDepots`.
    #[must_use]
    pub fn has_depot(&self, depot_id: u32) -> bool {
        self.installed_depots.contains_key(&depot_id) || self.mounted_depots.contains_key(&depot_id)
    }
}

/// Deterministic offline cache persisted as `steam_achievements_cache.ron`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteamAchievementCache {
    pub version: u32,
    pub app_id: u32,
    pub steam_user_id: Option<SteamUserId>,
    pub unlocked: BTreeSet<String>,
}

impl SteamAchievementCache {
    /// Create an empty cache for `app_id`.
    #[must_use]
    pub const fn new(app_id: u32, steam_user_id: Option<SteamUserId>) -> Self {
        Self {
            version: ACHIEVEMENT_CACHE_VERSION,
            app_id,
            steam_user_id,
            unlocked: BTreeSet::new(),
        }
    }

    /// Serialize to canonical pretty-printed RON with LF line endings.
    ///
    /// # Errors
    /// Returns [`PlatformError::RonWrite`] if encoding fails.
    pub fn to_ron(&self) -> Result<String, PlatformError> {
        to_pretty_ron(self)
    }

    /// Parse a [`SteamAchievementCache`] from RON text.
    ///
    /// # Errors
    /// Returns [`PlatformError::RonRead`] if parsing fails.
    pub fn from_ron(source: &str) -> Result<Self, PlatformError> {
        from_ron_str(source)
    }
}

/// Steam [`Storefront`] backend supporting `.acf` depot detection, Demo/Full-Game
/// entitlement gating, clean offline fallback, and offline achievement cache persistence.
#[derive(Clone, Debug)]
pub struct SteamStorefront {
    config: SteamAppConfig,
    steam_user_id: Option<SteamUserId>,
    user_id_str: Option<String>,
    offline_fallback: bool,
    detected_appid_file: Option<u32>,
    app_manifest: Option<AcfManifest>,
    installed_depot_ids: BTreeSet<u32>,
    installed_packs: BTreeSet<String>,
    unlocked_achievements: BTreeSet<String>,
    achievement_cache_path: Option<PathBuf>,
}

impl SteamStorefront {
    /// Construct a deterministic offline-ready [`SteamStorefront`] without scanning host directories.
    ///
    /// Defaults to offline baseline packs `{"core", "ep01"}` until an `.acf` manifest,
    /// Steam directory, or explicit depot override is supplied.
    #[must_use]
    pub fn new(config: SteamAppConfig) -> Self {
        Self {
            config,
            steam_user_id: None,
            user_id_str: None,
            offline_fallback: true,
            detected_appid_file: None,
            app_manifest: None,
            installed_depot_ids: BTreeSet::new(),
            installed_packs: default_offline_packs(),
            unlocked_achievements: BTreeSet::new(),
            achievement_cache_path: None,
        }
    }

    /// Auto-detect Steam installation state (`steam_appid.txt`, `appmanifest_<appid>.acf`,
    /// optional `libraryfolders.vdf`, and optional `steam_achievements_cache.ron`),
    /// falling back cleanly to offline mode when Steam client files are absent.
    ///
    /// # Errors
    /// Returns [`PlatformError`] if an existing `steam_appid.txt`, `.acf` manifest, or
    /// `steam_achievements_cache.ron` file is present on disk but malformed.
    pub fn detect(
        config: SteamAppConfig,
        app_dir: Option<&Path>,
        steam_dir: Option<&Path>,
        cache_dir: Option<&Path>,
    ) -> Result<Self, PlatformError> {
        let mut storefront = Self::new(config);

        if let Some(dir) = app_dir {
            storefront.detected_appid_file = read_steam_appid_file(dir)?;
        }

        if let Some(env_uid) = SteamUserId::from_env() {
            storefront.set_steam_user_id(env_uid);
        }

        let resolved_steam = steam_dir
            .map(Path::to_path_buf)
            .or_else(detect_steam_install_dir);
        if let Some(root) = resolved_steam {
            if let Some(manifest) =
                load_app_manifest_from_steam_dir(&root, storefront.config.active_app_id())?
            {
                storefront.apply_manifest(manifest);
            }
        }

        if let Some(dir) = cache_dir {
            storefront = storefront.with_achievement_cache_dir(dir)?;
        }

        Ok(storefront)
    }

    /// Attach a Steam 64-bit user ID to this storefront session.
    #[must_use]
    pub fn with_steam_user_id(mut self, user_id: SteamUserId) -> Self {
        self.set_steam_user_id(user_id);
        self
    }

    /// Load `appmanifest_<active_app_id>.acf` from a Steam installation root (including
    /// any secondary folders declared in `steamapps/libraryfolders.vdf`).
    ///
    /// If the manifest is absent, stays cleanly in offline fallback mode.
    ///
    /// # Errors
    /// Returns [`PlatformError`] if the located `.acf` file is malformed or unreadable.
    pub fn with_steam_dir(mut self, steam_dir: impl AsRef<Path>) -> Result<Self, PlatformError> {
        if let Some(manifest) =
            load_app_manifest_from_steam_dir(steam_dir.as_ref(), self.config.active_app_id())?
        {
            self.apply_manifest(manifest);
        }
        Ok(self)
    }

    /// Apply a pre-parsed [`AcfManifest`], updating installed depots and optional `last_owner`.
    #[must_use]
    pub fn with_app_manifest(mut self, manifest: AcfManifest) -> Self {
        self.apply_manifest(manifest);
        self
    }

    /// Override installed Steam depot IDs explicitly (useful for automated tests) and map
    /// them to Ferrix packs through `config.depot_to_pack`.
    #[must_use]
    pub fn with_installed_depot_ids<I>(mut self, depot_ids: I) -> Self
    where
        I: IntoIterator<Item = u32>,
    {
        let ids: BTreeSet<u32> = depot_ids.into_iter().collect();
        let packs = self.config.depot_map().resolve_packs(&ids);
        self.installed_depot_ids = ids;
        self.installed_packs = packs;
        self.offline_fallback = false;
        self
    }

    /// Override installed Ferrix pack names directly (for local/offline testing).
    #[must_use]
    pub fn with_installed_packs<I, S>(mut self, packs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.installed_packs = packs
            .into_iter()
            .map(|p| normalize_pack(p.into().as_str()))
            .filter(|p| !p.is_empty())
            .collect();
        self
    }

    /// Configure the exact path for `steam_achievements_cache.ron` and load any existing
    /// cached unlocks from disk.
    ///
    /// # Errors
    /// Returns [`PlatformError`] if an existing cache file cannot be read or parsed.
    pub fn with_achievement_cache_path(
        mut self,
        path: impl Into<PathBuf>,
    ) -> Result<Self, PlatformError> {
        let path = path.into();
        if path.is_file() {
            let raw = fs::read_to_string(&path)?;
            let cache = SteamAchievementCache::from_ron(&raw)?;
            for id in cache.unlocked {
                let canonical = self.config.resolve_achievement_id(&id);
                self.unlocked_achievements.insert(canonical);
            }
        }
        self.achievement_cache_path = Some(path);
        Ok(self)
    }

    /// Configure `steam_achievements_cache.ron` inside `dir` and load any existing unlocks.
    ///
    /// # Errors
    /// Returns [`PlatformError`] if an existing cache file cannot be read or parsed.
    pub fn with_achievement_cache_dir(self, dir: impl AsRef<Path>) -> Result<Self, PlatformError> {
        self.with_achievement_cache_path(dir.as_ref().join(STEAM_ACHIEVEMENTS_CACHE_FILE))
    }

    /// Active [`SteamAppConfig`] for this storefront.
    #[must_use]
    pub const fn config(&self) -> &SteamAppConfig {
        &self.config
    }

    /// Authenticated or detected [`SteamUserId`], if known.
    #[must_use]
    pub const fn steam_user_id(&self) -> Option<SteamUserId> {
        self.steam_user_id
    }

    /// Returns `true` when operating in clean offline fallback mode (no Steam manifest or SDK).
    #[must_use]
    pub const fn is_offline_fallback(&self) -> bool {
        self.offline_fallback
    }

    /// `AppID` discovered from `steam_appid.txt`, if present.
    #[must_use]
    pub const fn detected_appid_file(&self) -> Option<u32> {
        self.detected_appid_file
    }

    /// Parsed [`AcfManifest`] loaded from Steam, if any.
    #[must_use]
    pub const fn app_manifest(&self) -> Option<&AcfManifest> {
        self.app_manifest.as_ref()
    }

    /// Raw numeric Steam depot IDs detected as installed or mounted.
    #[must_use]
    pub const fn installed_depot_ids(&self) -> &BTreeSet<u32> {
        &self.installed_depot_ids
    }

    /// Canonical Steam achievement identifiers currently unlocked in this session/cache.
    #[must_use]
    pub const fn unlocked_achievements(&self) -> &BTreeSet<String> {
        &self.unlocked_achievements
    }

    /// Returns `true` when achievement `id` (either logical key or Steam API name) is unlocked.
    #[must_use]
    pub fn is_achievement_unlocked(&self, id: &str) -> bool {
        let resolved = self.config.resolve_achievement_id(id);
        self.unlocked_achievements.contains(&resolved) || self.unlocked_achievements.contains(id)
    }

    /// Configured filesystem path for `steam_achievements_cache.ron`, if any.
    #[must_use]
    pub fn achievement_cache_path(&self) -> Option<&Path> {
        self.achievement_cache_path.as_deref()
    }

    /// Atomically persist the current unlocked achievement set into
    /// `steam_achievements_cache.ron` (when a cache path is configured).
    ///
    /// # Errors
    /// Returns [`PlatformError`] on serialization or filesystem errors.
    pub fn save_achievement_cache(&self) -> Result<(), PlatformError> {
        let Some(ref path) = self.achievement_cache_path else {
            return Ok(());
        };
        let cache = SteamAchievementCache {
            version: ACHIEVEMENT_CACHE_VERSION,
            app_id: self.config.active_app_id(),
            steam_user_id: self.steam_user_id,
            unlocked: self.unlocked_achievements.clone(),
        };
        let encoded = cache.to_ron()?;
        atomic_write_string(path, &encoded)
    }

    fn set_steam_user_id(&mut self, user_id: SteamUserId) {
        self.steam_user_id = Some(user_id);
        self.user_id_str = Some(user_id.as_dir_name());
    }

    fn apply_manifest(&mut self, manifest: AcfManifest) {
        let depot_ids = manifest.all_depot_ids();
        let packs = self.config.depot_map().resolve_packs(&depot_ids);
        if self.steam_user_id.is_none() {
            if let Some(owner) = manifest.last_owner {
                self.set_steam_user_id(owner);
            }
        }
        self.installed_depot_ids = depot_ids;
        self.installed_packs = packs;
        self.app_manifest = Some(manifest);
        self.offline_fallback = false;
    }
}

impl Storefront for SteamStorefront {
    fn name(&self) -> &'static str {
        "steam"
    }

    fn user_id(&self) -> Option<&str> {
        self.user_id_str.as_deref()
    }

    fn is_demo_build(&self) -> bool {
        self.config.is_demo
    }

    fn is_depot_installed(&self, pack: &str) -> bool {
        let normalized = normalize_pack(pack);
        if self.config.is_demo && is_post_demo_pack(&normalized) {
            return false;
        }
        self.installed_packs.contains(&normalized)
    }

    fn installed_depots(&self) -> BTreeSet<String> {
        if self.config.is_demo {
            self.installed_packs
                .iter()
                .filter(|pack| !is_post_demo_pack(pack))
                .cloned()
                .collect()
        } else {
            self.installed_packs.clone()
        }
    }

    fn unlock_achievement(&mut self, id: &str) -> Result<bool, PlatformError> {
        validate_safe_identifier(id)?;
        let resolved = self.config.resolve_achievement_id(id);
        validate_safe_identifier(&resolved)?;
        if self.config.is_demo {
            return Ok(false);
        }
        let newly_unlocked = self.unlocked_achievements.insert(resolved);
        if newly_unlocked {
            self.save_achievement_cache()?;
        }
        Ok(newly_unlocked)
    }

    fn sync_deferred_achievements(
        &mut self,
        save: &mut SavePayload,
    ) -> Result<Vec<String>, PlatformError> {
        // 1. Collect flag-triggered achievements from `config.achievement_map`.
        let mut flag_triggered: Vec<String> = self
            .config
            .achievement_map
            .keys()
            .filter(|flag| save.flags.get(*flag).copied().unwrap_or(false))
            .cloned()
            .collect();

        // Preserve default Demo chapter-1 trigger parity with `OfflineStorefront`.
        let ch1_done = save.flags.get("ch1_completed").copied().unwrap_or(false)
            || save.flags.get("demo_complete").copied().unwrap_or(false);
        if ch1_done {
            if self.config.achievement_map.contains_key("ch1_completed") {
                if !flag_triggered.iter().any(|k| k == "ch1_completed") {
                    flag_triggered.push("ch1_completed".to_owned());
                }
            } else {
                flag_triggered.push("ach_ch1_complete".to_owned());
            }
        }

        if self.config.is_demo {
            for trigger in flag_triggered {
                validate_safe_identifier(&trigger)?;
                save.deferred_achievements.insert(trigger);
            }
            return Ok(Vec::new());
        }

        // 2. Full-Game mode: unlock both explicitly deferred entries and triggered flags.
        let pending_deferred: Vec<String> = save.deferred_achievements.iter().cloned().collect();
        let mut newly_unlocked = BTreeSet::new();

        for raw in pending_deferred {
            validate_safe_identifier(&raw)?;
            let resolved = self.config.resolve_achievement_id(&raw);
            validate_safe_identifier(&resolved)?;
            if self.unlocked_achievements.insert(resolved.clone()) {
                newly_unlocked.insert(resolved);
            }
            save.deferred_achievements.remove(&raw);
        }

        for trigger in flag_triggered {
            validate_safe_identifier(&trigger)?;
            let resolved = self.config.resolve_achievement_id(&trigger);
            validate_safe_identifier(&resolved)?;
            if self.unlocked_achievements.insert(resolved.clone()) {
                newly_unlocked.insert(resolved);
            }
            save.deferred_achievements.remove(&trigger);
        }

        if !newly_unlocked.is_empty() {
            self.save_achievement_cache()?;
        }

        Ok(newly_unlocked.into_iter().collect())
    }
}

/// Read an optional `steam_appid.txt` file inside `dir`.
///
/// Returns `Ok(None)` when `steam_appid.txt` is absent (clean offline fallback).
///
/// # Errors
/// Returns [`PlatformError::Validation`] if the file exists but does not contain a
/// valid non-zero `u32`, or [`PlatformError::Io`] on unreadable files.
pub fn read_steam_appid_file(dir: &Path) -> Result<Option<u32>, PlatformError> {
    let path = dir.join("steam_appid.txt");
    match fs::read_to_string(&path) {
        Ok(raw) => {
            let trimmed = raw.trim_start_matches('\u{feff}').trim();
            let first_token = trimmed.split_whitespace().next().unwrap_or("");
            let app_id = first_token
                .parse::<u32>()
                .map_err(|_| SteamError::InvalidAppId(trimmed.to_owned()))?;
            if app_id == 0 {
                return Err(SteamError::InvalidAppId(trimmed.to_owned()).into());
            }
            Ok(Some(app_id))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(PlatformError::Io(err)),
    }
}

/// Probe standard OS-specific locations (plus `STEAM_DIR` / `STEAM_INSTALL_DIR`
/// environment overrides) for an existing Steam installation directory.
///
/// Returns `None` cleanly when Steam is not installed on this machine.
#[must_use]
pub fn detect_steam_install_dir() -> Option<PathBuf> {
    let env_candidates = [
        std::env::var_os("STEAM_DIR").map(PathBuf::from),
        std::env::var_os("STEAM_INSTALL_DIR").map(PathBuf::from),
    ];

    let platform_candidates = platform_steam_candidates();
    first_existing_dir(
        env_candidates
            .into_iter()
            .flatten()
            .chain(platform_candidates),
    )
}

/// Discover Steam library root folders starting from `steam_dir`, including any extra
/// library paths declared in `<steam_dir>/steamapps/libraryfolders.vdf`.
///
/// # Errors
/// Returns [`PlatformError`] if `libraryfolders.vdf` exists on disk but is malformed.
pub fn steam_library_folders(steam_dir: &Path) -> Result<Vec<PathBuf>, PlatformError> {
    let mut folders = vec![steam_dir.to_path_buf()];
    let vdf_path = steam_dir.join("steamapps").join("libraryfolders.vdf");
    if !vdf_path.is_file() {
        return Ok(folders);
    }

    let raw = fs::read_to_string(&vdf_path)?;
    let root = parse_vdf(&raw)?;
    let Some(VdfValue::Section(table)) = root.get("libraryfolders") else {
        return Ok(folders);
    };

    for value in table.values() {
        let candidate = match value {
            VdfValue::String(path_str) => Some(PathBuf::from(path_str)),
            VdfValue::Section(entry) => entry
                .get("path")
                .and_then(VdfValue::as_str)
                .map(PathBuf::from),
        };
        if let Some(path) = candidate {
            if !path.as_os_str().is_empty() && !folders.contains(&path) {
                folders.push(path);
            }
        }
    }
    Ok(folders)
}

/// Parse a Steam `steamapps/appmanifest_<appid>.acf` file in pure Rust.
///
/// Extracts `AppID`, name, install directory, state flags, build ID, last owner,
/// `InstalledDepots`, and `MountedDepots`.
///
/// # Errors
/// Returns [`PlatformError::Validation`] if the `KeyValues` syntax is malformed,
/// `"AppState"` is missing, or numeric identifiers cannot be parsed.
pub fn parse_app_manifest_acf(source: &str) -> Result<AcfManifest, PlatformError> {
    let root = parse_vdf(source)?;
    let Some(VdfValue::Section(app_state)) = root.get("appstate") else {
        return Err(
            SteamError::InvalidAcf("missing top-level \"AppState\" section".to_owned()).into(),
        );
    };

    let app_id_raw = app_state
        .get("appid")
        .and_then(VdfValue::as_str)
        .ok_or_else(|| SteamError::InvalidAcf("missing required \"appid\" field".to_owned()))?;
    let app_id = parse_non_zero_u32(app_id_raw, "appid")?;

    let name = app_state
        .get("name")
        .and_then(VdfValue::as_str)
        .unwrap_or("")
        .to_owned();
    let install_dir = app_state
        .get("installdir")
        .and_then(VdfValue::as_str)
        .unwrap_or("")
        .to_owned();

    let state_flags = match app_state.get("stateflags").and_then(VdfValue::as_str) {
        Some(raw) if !raw.trim().is_empty() => raw.trim().parse::<u32>().map_err(|_| {
            SteamError::InvalidAcf(format!("invalid numeric \"StateFlags\" value {raw:?}"))
        })?,
        _ => 0,
    };

    let build_id = match app_state.get("buildid").and_then(VdfValue::as_str) {
        Some(raw) if !raw.trim().is_empty() => Some(raw.trim().parse::<u64>().map_err(|_| {
            SteamError::InvalidAcf(format!("invalid numeric \"buildid\" value {raw:?}"))
        })?),
        _ => None,
    };

    let last_owner = match app_state.get("lastowner").and_then(VdfValue::as_str) {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed == "0" {
                None
            } else {
                Some(SteamUserId::parse(trimmed)?)
            }
        }
        None => None,
    };

    let installed_depots = match app_state.get("installeddepots") {
        Some(VdfValue::Section(depots)) => parse_installed_depots(depots)?,
        _ => BTreeMap::new(),
    };
    let mounted_depots = match app_state.get("mounteddepots") {
        Some(VdfValue::Section(depots)) => parse_mounted_depots(depots)?,
        _ => BTreeMap::new(),
    };

    Ok(AcfManifest {
        app_id,
        name,
        install_dir,
        state_flags,
        build_id,
        last_owner,
        installed_depots,
        mounted_depots,
    })
}

fn parse_installed_depots(
    depots: &BTreeMap<String, VdfValue>,
) -> Result<BTreeMap<u32, AcfDepotEntry>, PlatformError> {
    let mut installed = BTreeMap::new();
    for (depot_key, value) in depots {
        let depot_id = parse_non_zero_u32(depot_key, "InstalledDepots key")?;
        let entry = match value {
            VdfValue::Section(fields) => {
                let manifest_id = fields
                    .get("manifest")
                    .and_then(VdfValue::as_str)
                    .map(str::to_owned);
                let size_bytes = match fields.get("size").and_then(VdfValue::as_str) {
                    Some(raw) if !raw.trim().is_empty() => {
                        Some(raw.trim().parse::<u64>().map_err(|_| {
                            SteamError::InvalidAcf(format!("invalid depot {depot_id} size {raw:?}"))
                        })?)
                    }
                    _ => None,
                };
                let dlc_app_id = match fields.get("dlcappid").and_then(VdfValue::as_str) {
                    Some(raw) if !raw.trim().is_empty() => {
                        Some(parse_non_zero_u32(raw, "dlcappid")?)
                    }
                    _ => None,
                };
                AcfDepotEntry {
                    depot_id,
                    manifest_id,
                    size_bytes,
                    dlc_app_id,
                }
            }
            VdfValue::String(manifest_id) => AcfDepotEntry {
                depot_id,
                manifest_id: Some(manifest_id.clone()),
                size_bytes: None,
                dlc_app_id: None,
            },
        };
        installed.insert(depot_id, entry);
    }
    Ok(installed)
}

fn parse_mounted_depots(
    depots: &BTreeMap<String, VdfValue>,
) -> Result<BTreeMap<u32, String>, PlatformError> {
    let mut mounted = BTreeMap::new();
    for (depot_key, value) in depots {
        let depot_id = parse_non_zero_u32(depot_key, "MountedDepots key")?;
        let manifest_id = match value {
            VdfValue::String(s) => s.clone(),
            VdfValue::Section(fields) => fields
                .get("manifest")
                .and_then(VdfValue::as_str)
                .unwrap_or("")
                .to_owned(),
        };
        mounted.insert(depot_id, manifest_id);
    }
    Ok(mounted)
}

fn load_app_manifest_from_steam_dir(
    steam_dir: &Path,
    app_id: u32,
) -> Result<Option<AcfManifest>, PlatformError> {
    let manifest_name = format!("appmanifest_{app_id}.acf");
    for library in steam_library_folders(steam_dir)? {
        let candidate = library.join("steamapps").join(&manifest_name);
        if candidate.is_file() {
            let raw = fs::read_to_string(&candidate)?;
            return Ok(Some(parse_app_manifest_acf(&raw)?));
        }
    }
    Ok(None)
}

fn default_offline_packs() -> BTreeSet<String> {
    BTreeSet::from(["core".to_owned(), "ep01".to_owned()])
}

fn normalize_pack(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn is_post_demo_pack(pack: &str) -> bool {
    matches!(pack, "ep02" | "ep03" | "ep04" | "ep05" | "ep06")
}

fn parse_non_zero_u32(raw: &str, field: &str) -> Result<u32, PlatformError> {
    let trimmed = raw.trim();
    let value = trimmed
        .parse::<u32>()
        .map_err(|_| SteamError::InvalidAcf(format!("invalid numeric {field} value {raw:?}")))?;
    if value == 0 {
        return Err(SteamError::InvalidAcf(format!("{field} must be non-zero")).into());
    }
    Ok(value)
}

fn first_existing_dir<I>(candidates: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
{
    candidates
        .into_iter()
        .find(|path| !path.as_os_str().is_empty() && path.is_dir())
}

fn platform_steam_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        macos_steam_candidates(std::env::var_os("HOME").map(PathBuf::from))
    }
    #[cfg(target_os = "windows")]
    {
        windows_steam_candidates(
            std::env::var_os("PROGRAMFILES(X86)").map(PathBuf::from),
            std::env::var_os("PROGRAMFILES").map(PathBuf::from),
        )
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_steam_candidates(
            std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
            std::env::var_os("HOME").map(PathBuf::from),
        )
    }
}

#[cfg(any(target_os = "macos", test))]
fn macos_steam_candidates(home: Option<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(base) = home {
        if !base.as_os_str().is_empty() {
            out.push(
                base.join("Library")
                    .join("Application Support")
                    .join("Steam"),
            );
        }
    }
    out
}

#[cfg(any(target_os = "windows", test))]
fn windows_steam_candidates(
    program_files_x86: Option<PathBuf>,
    program_files: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(dir) = program_files_x86 {
        if !dir.as_os_str().is_empty() {
            out.push(dir.join("Steam"));
        }
    }
    if let Some(dir) = program_files {
        if !dir.as_os_str().is_empty() {
            out.push(dir.join("Steam"));
        }
    }
    out.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
    out.push(PathBuf::from(r"C:\Program Files\Steam"));
    out
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn linux_steam_candidates(xdg_data_home: Option<PathBuf>, home: Option<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(xdg) = xdg_data_home {
        if !xdg.as_os_str().is_empty() {
            out.push(xdg.join("Steam"));
        }
    }
    if let Some(base) = home {
        if !base.as_os_str().is_empty() {
            out.push(base.join(".local").join("share").join("Steam"));
            out.push(base.join(".steam").join("steam"));
            out.push(base.join(".steam").join("root"));
            out.push(
                base.join(".var")
                    .join("app")
                    .join("com.valvesoftware.Steam")
                    .join(".local")
                    .join("share")
                    .join("Steam"),
            );
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Pure-Rust Valve KeyValues (VDF / ACF) parser
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum VdfValue {
    String(String),
    Section(BTreeMap<String, VdfValue>),
}

impl VdfValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            Self::Section(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum VdfToken {
    LBrace,
    RBrace,
    Text(String),
}

fn tokenize_vdf(source: &str) -> Result<Vec<VdfToken>, PlatformError> {
    let cleaned = source.trim_start_matches('\u{feff}');
    let mut chars = cleaned.chars().peekable();
    let mut tokens = Vec::new();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '/' {
            chars.next();
            if chars.peek() == Some(&'/') {
                chars.next();
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
                continue;
            }
            return Err(SteamError::InvalidAcf(
                "unexpected '/' outside string or comment".to_owned(),
            )
            .into());
        }
        if ch == '{' {
            chars.next();
            tokens.push(VdfToken::LBrace);
            continue;
        }
        if ch == '}' {
            chars.next();
            tokens.push(VdfToken::RBrace);
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut buf = String::new();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '"' {
                    closed = true;
                    break;
                }
                if c == '\\' {
                    let Some(escaped) = chars.next() else {
                        return Err(SteamError::InvalidAcf(
                            "unterminated escape sequence in quoted string".to_owned(),
                        )
                        .into());
                    };
                    match escaped {
                        '"' => buf.push('"'),
                        '\\' => buf.push('\\'),
                        'n' => buf.push('\n'),
                        'r' => buf.push('\r'),
                        't' => buf.push('\t'),
                        other => {
                            buf.push('\\');
                            buf.push(other);
                        }
                    }
                } else {
                    buf.push(c);
                }
            }
            if !closed {
                return Err(SteamError::InvalidAcf("unterminated quoted string".to_owned()).into());
            }
            tokens.push(VdfToken::Text(buf));
            continue;
        }

        // Unquoted token (terminated by whitespace, braces, quote, or comment).
        let mut buf = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() || c == '{' || c == '}' || c == '"' {
                break;
            }
            if c == '/' {
                let mut clone = chars.clone();
                clone.next();
                if clone.peek() == Some(&'/') {
                    break;
                }
            }
            buf.push(c);
            chars.next();
        }
        tokens.push(VdfToken::Text(buf));
    }

    Ok(tokens)
}

fn parse_vdf(source: &str) -> Result<BTreeMap<String, VdfValue>, PlatformError> {
    let tokens = tokenize_vdf(source)?;
    let mut pos = 0usize;
    let map = parse_vdf_entries(&tokens, &mut pos, false, 0)?;
    if pos != tokens.len() {
        return Err(
            SteamError::InvalidAcf("unexpected trailing tokens after VDF root".to_owned()).into(),
        );
    }
    Ok(map)
}

fn parse_vdf_entries(
    tokens: &[VdfToken],
    pos: &mut usize,
    expect_closing_brace: bool,
    depth: usize,
) -> Result<BTreeMap<String, VdfValue>, PlatformError> {
    if depth > MAX_VDF_DEPTH {
        return Err(SteamError::InvalidAcf("exceeded maximum VDF nesting depth".to_owned()).into());
    }

    let mut entries = BTreeMap::new();
    while *pos < tokens.len() {
        match &tokens[*pos] {
            VdfToken::RBrace => {
                if expect_closing_brace {
                    *pos += 1;
                    return Ok(entries);
                }
                return Err(SteamError::InvalidAcf(
                    "unexpected closing '}' at root level".to_owned(),
                )
                .into());
            }
            VdfToken::LBrace => {
                return Err(SteamError::InvalidAcf(
                    "unexpected '{' where a key was expected".to_owned(),
                )
                .into());
            }
            VdfToken::Text(key) => {
                let normalized_key = key.to_ascii_lowercase();
                *pos += 1;
                if *pos >= tokens.len() {
                    return Err(
                        SteamError::InvalidAcf(format!("missing value for key {key:?}")).into(),
                    );
                }
                let value = match &tokens[*pos] {
                    VdfToken::Text(val) => {
                        *pos += 1;
                        VdfValue::String(val.clone())
                    }
                    VdfToken::LBrace => {
                        *pos += 1;
                        let nested = parse_vdf_entries(tokens, pos, true, depth + 1)?;
                        VdfValue::Section(nested)
                    }
                    VdfToken::RBrace => {
                        return Err(SteamError::InvalidAcf(format!(
                            "unexpected '}}' where value for key {key:?} was expected"
                        ))
                        .into());
                    }
                };
                entries.insert(normalized_key, value);
            }
        }
    }

    if expect_closing_brace {
        return Err(SteamError::InvalidAcf("unclosed '{' block before EOF".to_owned()).into());
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_install_candidate_paths_cover_all_desktop_platforms() {
        let mac = macos_steam_candidates(Some(PathBuf::from("/Users/alice")));
        assert_eq!(
            mac,
            vec![PathBuf::from(
                "/Users/alice/Library/Application Support/Steam"
            )]
        );

        let win = windows_steam_candidates(
            Some(PathBuf::from("D:/Program Files (x86)")),
            Some(PathBuf::from("D:/Program Files")),
        );
        assert_eq!(
            win[0],
            PathBuf::from("D:/Program Files (x86)").join("Steam")
        );
        assert_eq!(win[1], PathBuf::from("D:/Program Files").join("Steam"));

        let linux = linux_steam_candidates(
            Some(PathBuf::from("/home/deck/.xdg")),
            Some(PathBuf::from("/home/deck")),
        );
        assert!(linux.contains(&PathBuf::from("/home/deck/.xdg/Steam")));
        assert!(linux.contains(&PathBuf::from("/home/deck/.local/share/Steam")));
        assert!(linux.contains(&PathBuf::from("/home/deck/.steam/steam")));
    }
}
