//! Cross-platform runtime abstraction for Ferrix: versioned atomic save
//! storage with forward migrations, storefront entitlements and deferred
//! achievements, and application lifecycle / input-mode tracking.
//!
//! All core traits and local backends are pure Rust, Rust 1.87+ compatible,
//! `#![forbid(unsafe_code)]`, and free of GPU, UI, CLI, or MCP dependencies.

pub mod lifecycle;
pub mod saves;
pub mod storefront;

use thiserror::Error;

/// Errors returned by [`saves`], [`storefront`], or [`lifecycle`] operations.
#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("invalid identifier {0:?}: must be non-empty safe ASCII")]
    InvalidIdentifier(String),
    #[error("save slot {0:?} not found")]
    SlotNotFound(String),
    #[error("unsupported save version {found}: expected 1..={latest}")]
    UnsupportedVersion { found: u32, latest: u32 },
    #[error("cannot downgrade save from version {found} to latest {latest}")]
    DowngradeRejected { found: u32, latest: u32 },
    #[error("missing save migration step from v{from} to v{to}")]
    MissingMigration { from: u32, to: u32 },
    #[error("save checksum mismatch for slot {slot:?}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        slot: String,
        expected: String,
        actual: String,
    },
    #[error("save validation failed for {path:?}: {reason}")]
    Validation { path: String, reason: String },
    #[error("RON parse error: {0}")]
    RonRead(#[from] ron::error::SpannedError),
    #[error("RON write error: {0}")]
    RonWrite(#[from] ron::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub use lifecycle::{AppLifecycle, DefaultLifecycle, InputMode, LifecycleEvent, LifecycleState};
pub use saves::{
    LATEST_SAVE_VERSION, LocalSaveStore, MigrationFn, MigrationRegistry, SaveDocument,
    SaveFixtureReport, SaveFixtureResult, SaveHeader, SavePayload, SaveStore, SaveVersion,
    default_shared_save_root, test_save_fixtures,
};
pub use storefront::{OfflineStorefront, Storefront};
