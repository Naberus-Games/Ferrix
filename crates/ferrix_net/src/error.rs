//! Error types for `ferrix_net`.

use crate::component::ClientId;
use ferrix_core::prelude::SceneId;

/// Monotonic simulation tick index used across snapshots, deltas, and prediction.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(transparent)]
pub struct Tick(pub u64);

impl Tick {
    /// Return the next tick, saturating at `u64::MAX`.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// Return the raw tick number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Errors produced by snapshot codecs, replication state machines, and configuration validation.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NetError {
    /// Packet or snapshot header magic bytes did not match `FNET`.
    #[error("invalid ferrix_net packet header")]
    InvalidHeader,
    /// Protocol version byte is unsupported by this build.
    #[error("unsupported ferrix_net protocol version {0}")]
    UnsupportedVersion(u8),
    /// Binary stream ended before the expected payload could be read.
    #[error("unexpected end of binary stream")]
    UnexpectedEof,
    /// Trailing garbage or invalid varint encoding was encountered.
    #[error("malformed varint encoding")]
    InvalidVarint,
    /// Enum discriminant byte was outside the valid range.
    #[error("invalid {0} tag: {1}")]
    InvalidTag(&'static str, u8),
    /// A floating-point value was NaN, infinite, or otherwise invalid.
    #[error("non-finite or invalid numeric value for {0}")]
    NonFiniteValue(&'static str),
    /// A decoded count, payload size, or coordinate exceeded safety bounds.
    #[error("limit exceeded: {0}")]
    LimitExceeded(&'static str),
    /// A delta's baseline tick did not match the target snapshot's tick.
    #[error("delta baseline mismatch: expected {expected:?}, actual {actual:?}")]
    BaselineMismatch {
        expected: Option<Tick>,
        actual: Tick,
    },
    /// World contained duplicate persistent [`SceneId`] entries.
    #[error("duplicate scene ID {0:?}")]
    DuplicateSceneId(SceneId),
    /// Referenced client is not registered with the replication server.
    #[error("unknown client {0:?}")]
    UnknownClient(ClientId),
    /// Configuration parameter failed validation.
    #[error("invalid configuration: {0}")]
    InvalidConfig(&'static str),
}
