//! Storefront entitlement and achievement abstraction with an offline no-op
//! backend for local CLI development and DRM-free builds.

use crate::{
    PlatformError,
    saves::{SavePayload, validate_safe_identifier},
};
use std::collections::BTreeSet;

/// Platform storefront abstraction covering user identity, demo/full-game mode,
/// episodic depot entitlements, and deferred Demo -> Full-Game achievements.
pub trait Storefront {
    /// Human-readable storefront backend identifier (e.g. `"offline"`, `"steam"`).
    fn name(&self) -> &'static str;

    /// Optional authenticated storefront user ID (e.g. Steam 64-bit ID).
    fn user_id(&self) -> Option<&str>;

    /// Returns `true` when running a Demo build (which restricts post-`ep01`
    /// depots and defers storefront achievement unlocks into save state).
    fn is_demo_build(&self) -> bool;

    /// Returns `true` when episodic depot/DLC `pack` (e.g. `"core"`, `"ep01"`..`"ep06"`)
    /// is installed and entitled for this build.
    fn is_depot_installed(&self, pack: &str) -> bool;

    /// Set of installed and entitled episodic pack identifiers.
    fn installed_depots(&self) -> BTreeSet<String>;

    /// Unlock achievement `id` on the active storefront.
    ///
    /// Returns `Ok(true)` if newly unlocked, `Ok(false)` if already unlocked or
    /// deferred because the build is in Demo mode.
    ///
    /// # Errors
    /// Returns [`PlatformError::InvalidIdentifier`] if `id` is empty or unsafe.
    fn unlock_achievement(&mut self, id: &str) -> Result<bool, PlatformError>;

    /// Reconcile deferred Demo achievements persisted in `save` against the active
    /// storefront, returning the sorted list of achievements newly unlocked now.
    ///
    /// # Errors
    /// Returns [`PlatformError`] if an achievement ID in `save` is invalid.
    fn sync_deferred_achievements(
        &mut self,
        save: &mut SavePayload,
    ) -> Result<Vec<String>, PlatformError>;
}

/// Clean offline / DRM-free [`Storefront`] implementation for local CLI workflows,
/// automated tests, and itch.io/standalone builds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfflineStorefront {
    user_id: Option<String>,
    is_demo: bool,
    depots: BTreeSet<String>,
    unlocked_achievements: BTreeSet<String>,
}

impl Default for OfflineStorefront {
    fn default() -> Self {
        Self::new(false)
    }
}

impl OfflineStorefront {
    /// Create a new offline storefront defaulting to `{"core", "ep01"}` installed.
    #[must_use]
    pub fn new(is_demo: bool) -> Self {
        Self {
            user_id: None,
            is_demo,
            depots: BTreeSet::from(["core".to_owned(), "ep01".to_owned()]),
            unlocked_achievements: BTreeSet::new(),
        }
    }

    /// Create an offline storefront configured as a Demo build.
    #[must_use]
    pub fn demo() -> Self {
        Self::new(true)
    }

    /// Create an offline storefront configured as a Full-Game build.
    #[must_use]
    pub fn full_game() -> Self {
        Self::new(false)
    }

    /// Attach a local user identifier (for example a test Steam 64-bit ID).
    #[must_use]
    pub fn with_user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    /// Mark an additional episodic pack/depot as installed.
    #[must_use]
    pub fn with_depot(mut self, pack: impl Into<String>) -> Self {
        let normalized = normalize_pack(pack.into().as_str());
        if !normalized.is_empty() {
            self.depots.insert(normalized);
        }
        self
    }

    /// Replace the installed depot set with `packs`.
    #[must_use]
    pub fn with_depots<I, S>(mut self, packs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.depots = packs
            .into_iter()
            .map(|p| normalize_pack(p.into().as_str()))
            .filter(|p| !p.is_empty())
            .collect();
        self
    }

    /// Inspect the set of achievements unlocked in this session.
    #[must_use]
    pub fn unlocked_achievements(&self) -> &BTreeSet<String> {
        &self.unlocked_achievements
    }

    /// Returns `true` if achievement `id` has been unlocked.
    #[must_use]
    pub fn is_achievement_unlocked(&self, id: &str) -> bool {
        self.unlocked_achievements.contains(id)
    }
}

impl Storefront for OfflineStorefront {
    fn name(&self) -> &'static str {
        "offline"
    }

    fn user_id(&self) -> Option<&str> {
        self.user_id.as_deref()
    }

    fn is_demo_build(&self) -> bool {
        self.is_demo
    }

    fn is_depot_installed(&self, pack: &str) -> bool {
        let normalized = normalize_pack(pack);
        if self.is_demo && is_post_demo_pack(&normalized) {
            return false;
        }
        self.depots.contains(&normalized)
    }

    fn installed_depots(&self) -> BTreeSet<String> {
        if self.is_demo {
            self.depots
                .iter()
                .filter(|pack| !is_post_demo_pack(pack))
                .cloned()
                .collect()
        } else {
            self.depots.clone()
        }
    }

    fn unlock_achievement(&mut self, id: &str) -> Result<bool, PlatformError> {
        validate_safe_identifier(id)?;
        if self.is_demo {
            return Ok(false);
        }
        Ok(self.unlocked_achievements.insert(id.to_owned()))
    }

    fn sync_deferred_achievements(
        &mut self,
        save: &mut SavePayload,
    ) -> Result<Vec<String>, PlatformError> {
        let ch1_done = save.flags.get("ch1_completed").copied().unwrap_or(false)
            || save.flags.get("demo_complete").copied().unwrap_or(false);

        if ch1_done {
            save.deferred_achievements
                .insert("ach_ch1_complete".to_owned());
        }

        if self.is_demo {
            return Ok(Vec::new());
        }

        let pending: Vec<String> = save.deferred_achievements.iter().cloned().collect();
        let mut newly_unlocked = Vec::new();
        for id in pending {
            if self.unlock_achievement(&id)? {
                newly_unlocked.push(id.clone());
            }
            save.deferred_achievements.remove(&id);
        }
        Ok(newly_unlocked)
    }
}

fn normalize_pack(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn is_post_demo_pack(pack: &str) -> bool {
    matches!(pack, "ep02" | "ep03" | "ep04" | "ep05" | "ep06")
}
