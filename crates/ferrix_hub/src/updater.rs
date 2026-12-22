//! Multi-channel toolchain updater (`stable`, `beta`, `nightly`) with atomic rollback.

use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

/// Release channel for Ferrix engine toolchains.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReleaseChannel {
    #[default]
    Stable,
    Beta,
    Nightly,
}

impl ReleaseChannel {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stable" => Some(Self::Stable),
            "beta" => Some(Self::Beta),
            "nightly" => Some(Self::Nightly),
            _ => None,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Nightly => "nightly",
        }
    }
}

/// Recorded toolchain snapshot in the rollback stack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainRecord {
    pub channel: ReleaseChannel,
    pub version: String,
    pub sha256: String,
}

/// Persisted multi-channel updater state (`toolchain_state.ron`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdaterState {
    pub active: ToolchainRecord,
    pub rollback_stack: Vec<ToolchainRecord>,
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            active: ToolchainRecord {
                channel: ReleaseChannel::Stable,
                version: crate::project::DEFAULT_ENGINE_VERSION.to_owned(),
                sha256: "builtin".into(),
            },
            rollback_stack: Vec::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UpdaterError {
    #[error("updater I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("updater state parse failed: {0}")]
    Parse(#[from] ron::error::SpannedError),
    #[error("updater state encode failed: {0}")]
    Encode(#[from] ron::Error),
    #[error("no previous toolchain available for rollback")]
    EmptyRollbackStack,
}

fn state_path(dir: &Path) -> std::path::PathBuf {
    dir.join("toolchain_state.ron")
}

/// Load persisted updater state from `dir`, or return defaults when absent.
///
/// # Errors
/// Returns [`UpdaterError`] if an existing state file cannot be parsed.
pub fn load_updater_state(dir: &Path) -> Result<UpdaterState, UpdaterError> {
    let path = state_path(dir);
    if !path.exists() {
        return Ok(UpdaterState::default());
    }
    let raw = fs::read_to_string(path)?;
    Ok(ron::from_str(&raw)?)
}

fn save_updater_state(dir: &Path, state: &UpdaterState) -> Result<(), UpdaterError> {
    fs::create_dir_all(dir)?;
    let cfg = ron::ser::PrettyConfig::new()
        .new_line("\n")
        .compact_arrays(false);
    let mut text = ron::ser::to_string_pretty(state, cfg)?;
    text.push('\n');
    fs::write(state_path(dir), text)?;
    Ok(())
}

/// Switch active toolchain channel/version, pushing the previous record for rollback.
///
/// # Errors
/// Returns [`UpdaterError`] on I/O or serialization failure.
pub fn switch_channel(
    dir: &Path,
    channel: ReleaseChannel,
    version: &str,
    sha256: &str,
) -> Result<UpdaterState, UpdaterError> {
    let mut state = load_updater_state(dir)?;
    let previous = state.active.clone();
    state.rollback_stack.push(previous);
    state.active = ToolchainRecord {
        channel,
        version: version.to_owned(),
        sha256: sha256.to_owned(),
    };
    save_updater_state(dir, &state)?;
    Ok(state)
}

/// Roll back to the immediately preceding verified toolchain record.
///
/// # Errors
/// Returns [`UpdaterError::EmptyRollbackStack`] if there is no previous record.
pub fn rollback_toolchain(dir: &Path) -> Result<UpdaterState, UpdaterError> {
    let mut state = load_updater_state(dir)?;
    let previous = state
        .rollback_stack
        .pop()
        .ok_or(UpdaterError::EmptyRollbackStack)?;
    state.active = previous;
    save_updater_state(dir, &state)?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_switch_and_rollback_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let initial = load_updater_state(tmp.path()).unwrap();
        assert_eq!(initial.active.channel, ReleaseChannel::Stable);

        let beta =
            switch_channel(tmp.path(), ReleaseChannel::Beta, "0.2.0-beta.1", "abc123").unwrap();
        assert_eq!(beta.active.channel, ReleaseChannel::Beta);
        assert_eq!(beta.rollback_stack.len(), 1);

        let nightly = switch_channel(
            tmp.path(),
            ReleaseChannel::Nightly,
            "0.3.0-nightly",
            "def456",
        )
        .unwrap();
        assert_eq!(nightly.rollback_stack.len(), 2);

        let back = rollback_toolchain(tmp.path()).unwrap();
        assert_eq!(back.active.channel, ReleaseChannel::Beta);
        assert_eq!(back.active.version, "0.2.0-beta.1");
    }
}
