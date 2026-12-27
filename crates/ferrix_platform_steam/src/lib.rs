#![forbid(unsafe_code)]
//! Steam platform backend for Ferrix: user-scoped (`{64BitSteamID}`) shared
//! Demo/Full-Game saves with deterministic Steam Cloud manifest tracking and
//! mirror synchronization, pure-Rust Valve `KeyValues` (`.acf` / `.vdf`) parsing,
//! episodic DLC depot detection (`ep01`..`ep06`), offline fallback, and deferred
//! Demo -> Full-Game achievement unlocking.
//!
//! Default builds have zero C++ Steamworks SDK dependencies and zero GPU, UI,
//! CLI, or MCP dependencies. An optional `steam-sdk` feature flag is provided
//! as the integration seam for builds that wire native Steamworks callbacks.

pub mod saves;
pub mod storefront;

use ferrix_platform::PlatformError;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fmt::{self, Write as _},
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
};
use thiserror::Error;

pub use saves::{
    CloudConflictPolicy, CloudConflictResolution, CloudConflictWinner, CloudSlotEntry,
    CloudSyncReport, STEAM_CLOUD_MANIFEST_FILE, SteamCloudManifest, SteamCloudSaveStore,
    SteamCloudStatus,
};
pub use storefront::{
    AcfDepotEntry, AcfManifest, STEAM_ACHIEVEMENTS_CACHE_FILE, SteamAchievementCache,
    SteamAppConfig, SteamDepotMap, SteamStorefront, detect_steam_install_dir,
    parse_app_manifest_acf, read_steam_appid_file, steam_library_folders,
};

/// Steam-specific parsing, identity, or synchronization error.
#[derive(Debug, Error)]
pub enum SteamError {
    #[error("invalid Steam 64-bit user ID {0:?}: expected non-zero unsigned 64-bit integer")]
    InvalidSteamUserId(String),
    #[error("invalid steam_appid.txt value {0:?}: expected non-zero u32")]
    InvalidAppId(String),
    #[error("malformed Valve KeyValues / ACF input: {0}")]
    InvalidAcf(String),
    #[error("Steam Cloud manifest mismatch for {path}: {reason}")]
    ManifestMismatch { path: String, reason: String },
}

impl From<SteamError> for PlatformError {
    fn from(err: SteamError) -> Self {
        match err {
            SteamError::InvalidSteamUserId(raw) => Self::InvalidIdentifier(raw),
            SteamError::InvalidAppId(raw) => Self::Validation {
                path: "steam_appid.txt".to_owned(),
                reason: format!("invalid Steam AppID {raw:?}: expected non-zero u32"),
            },
            SteamError::InvalidAcf(reason) => Self::Validation {
                path: "appmanifest.acf".to_owned(),
                reason,
            },
            SteamError::ManifestMismatch { path, reason } => Self::Validation { path, reason },
        }
    }
}

/// Returns `true` when the crate was compiled with the optional `steam-sdk` feature enabled.
#[must_use]
pub const fn steam_sdk_feature_enabled() -> bool {
    cfg!(feature = "steam-sdk")
}

/// Strongly typed 64-bit Steam user identifier (`{64BitSteamID}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SteamUserId(pub u64);

impl SteamUserId {
    /// Construct and validate a non-zero [`SteamUserId`].
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] when `raw == 0`.
    pub fn new(raw: u64) -> Result<Self, PlatformError> {
        let id = Self(raw);
        id.validate()?;
        Ok(id)
    }

    /// Parse a decimal 64-bit Steam user identifier from `raw`.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] when `raw` is not a valid non-zero `u64`.
    pub fn parse(raw: &str) -> Result<Self, PlatformError> {
        let trimmed = raw.trim();
        let parsed = trimmed
            .parse::<u64>()
            .map_err(|_| SteamError::InvalidSteamUserId(raw.to_owned()))?;
        Self::new(parsed)
    }

    /// Attempt to read a [`SteamUserId`] from `FERRIX_STEAM_USER_ID` or `STEAM_USER_ID`.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        for var in ["FERRIX_STEAM_USER_ID", "STEAM_USER_ID"] {
            if let Ok(value) = std::env::var(var) {
                if let Ok(id) = Self::parse(&value) {
                    return Some(id);
                }
            }
        }
        None
    }

    /// Validate that the identifier is non-zero.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] when the inner value is `0`.
    pub fn validate(self) -> Result<(), PlatformError> {
        if self.0 == 0 {
            return Err(SteamError::InvalidSteamUserId("0".to_owned()).into());
        }
        Ok(())
    }

    /// Return the underlying 64-bit integer value.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Extract the lower 32-bit Steam account ID component.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub const fn account_id(self) -> u32 {
        (self.0 & 0xFFFF_FFFF) as u32
    }

    /// Format this ID as a deterministic per-user directory segment (`<64BitSteamID>`).
    #[must_use]
    pub fn as_dir_name(self) -> String {
        self.0.to_string()
    }
}

impl fmt::Display for SteamUserId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for SteamUserId {
    type Err = PlatformError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl From<SteamUserId> for u64 {
    fn from(value: SteamUserId) -> Self {
        value.0
    }
}

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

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

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) fn to_pretty_ron<T: Serialize>(value: &T) -> Result<String, PlatformError> {
    let config = ron::ser::PrettyConfig::new()
        .depth_limit(usize::MAX)
        .new_line("\n")
        .indentor("  ");
    let mut out = ron::ser::to_string_pretty(value, config)?;
    out.push('\n');
    Ok(out)
}

pub(crate) fn from_ron_str<T: DeserializeOwned>(source: &str) -> Result<T, PlatformError> {
    let options =
        ron::Options::default().with_default_extension(ron::extensions::Extensions::IMPLICIT_SOME);
    Ok(options.from_str(source)?)
}

/// Atomically persist `bytes` to `dest` via a sibling temp file, `sync_all`, and rename.
pub(crate) fn atomic_write_bytes(dest: &Path, bytes: &[u8]) -> Result<(), PlatformError> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("ferrix_steam_file");
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let temp_path: PathBuf = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

    let write_result = (|| -> Result<(), PlatformError> {
        let mut file = fs::File::create(&temp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&temp_path, dest) {
        let _ = fs::remove_file(&temp_path);
        return Err(PlatformError::Io(err));
    }
    Ok(())
}

pub(crate) fn atomic_write_string(dest: &Path, text: &str) -> Result<(), PlatformError> {
    atomic_write_bytes(dest, text.as_bytes())
}
