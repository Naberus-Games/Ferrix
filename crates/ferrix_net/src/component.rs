//! Replicated entity component definitions and `SceneRegistry` registration.

use crate::error::NetError;
use ferrix_core::prelude::SceneRegistry;
use serde::{Deserialize, Serialize};

/// Stable component key for [`Replicated`] in [`SceneRegistry`] RON scenes.
pub const REPLICATED_KEY: &str = "ferrix.net";

/// Default scheduling priority for replicated entities (`0..=255`).
pub const DEFAULT_PRIORITY: u8 = 128;

/// Stable client identifier assigned by a multiplayer host/server.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct ClientId(pub u64);

/// Authority model governing who simulates and owns updates for a replicated entity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NetAuthority {
    /// Server is strictly authoritative; clients interpolate received snapshots.
    #[default]
    Server,
    /// Owning client is authoritative over this entity's state.
    Client,
    /// Client predicts local inputs immediately and reconciles against server snapshots.
    Predicted,
}

impl NetAuthority {
    /// Encode to a stable wire tag byte.
    #[must_use]
    pub const fn to_tag(self) -> u8 {
        match self {
            Self::Server => 0,
            Self::Client => 1,
            Self::Predicted => 2,
        }
    }

    /// Decode from a wire tag byte.
    ///
    /// # Errors
    /// Returns [`NetError::InvalidTag`] if the tag is unrecognized.
    pub const fn from_tag(tag: u8) -> Result<Self, NetError> {
        match tag {
            0 => Ok(Self::Server),
            1 => Ok(Self::Client),
            2 => Ok(Self::Predicted),
            other => Err(NetError::InvalidTag("NetAuthority", other)),
        }
    }
}

/// Transport delivery guarantee associated with a replicated entity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReplicationChannel {
    /// Unreliable sequenced state updates (ideal for high-frequency transforms).
    #[default]
    UnreliableState,
    /// Reliable ordered updates (ideal for critical gameplay state and spawns).
    ReliableOrdered,
    /// Reliable unordered updates (ideal for independent attribute changes).
    ReliableUnordered,
}

impl ReplicationChannel {
    /// Encode to a stable wire tag byte.
    #[must_use]
    pub const fn to_tag(self) -> u8 {
        match self {
            Self::UnreliableState => 0,
            Self::ReliableOrdered => 1,
            Self::ReliableUnordered => 2,
        }
    }

    /// Decode from a wire tag byte.
    ///
    /// # Errors
    /// Returns [`NetError::InvalidTag`] if the tag is unrecognized.
    pub const fn from_tag(tag: u8) -> Result<Self, NetError> {
        match tag {
            0 => Ok(Self::UnreliableState),
            1 => Ok(Self::ReliableOrdered),
            2 => Ok(Self::ReliableUnordered),
            other => Err(NetError::InvalidTag("ReplicationChannel", other)),
        }
    }
}

const fn default_priority() -> u8 {
    DEFAULT_PRIORITY
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Marks a persistent entity (keyed by [`ferrix_core::prelude::SceneId`]) for multiplayer
/// replication. Persisted in scene files under `"ferrix.net"`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replicated {
    /// Authority model for this entity.
    #[serde(default)]
    pub authority: NetAuthority,
    /// Delivery channel used for this entity's replication packets.
    #[serde(default)]
    pub channel: ReplicationChannel,
    /// Scheduling priority (`0` lowest .. `255` highest) when bandwidth or entity caps apply.
    #[serde(default = "default_priority")]
    pub priority: u8,
    /// Optional owning client for [`NetAuthority::Client`] or [`NetAuthority::Predicted`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ClientId>,
    /// When `true`, bypasses spatial interest culling so every client always receives this entity.
    #[serde(default, skip_serializing_if = "is_false")]
    pub always_relevant: bool,
    /// Optional per-entity relevance radius override in world units (must be finite and `> 0.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relevance_radius: Option<f32>,
}

impl Default for Replicated {
    fn default() -> Self {
        Self::server()
    }
}

impl Replicated {
    /// Construct a default server-authoritative replicated component.
    #[must_use]
    pub const fn server() -> Self {
        Self {
            authority: NetAuthority::Server,
            channel: ReplicationChannel::UnreliableState,
            priority: DEFAULT_PRIORITY,
            owner: None,
            always_relevant: false,
            relevance_radius: None,
        }
    }

    /// Construct a client-authoritative replicated component owned by `owner`.
    #[must_use]
    pub const fn client(owner: ClientId) -> Self {
        Self {
            authority: NetAuthority::Client,
            channel: ReplicationChannel::UnreliableState,
            priority: DEFAULT_PRIORITY,
            owner: Some(owner),
            always_relevant: false,
            relevance_radius: None,
        }
    }

    /// Construct a client-predicted, server-reconciled component owned by `owner`.
    #[must_use]
    pub const fn predicted(owner: ClientId) -> Self {
        Self {
            authority: NetAuthority::Predicted,
            channel: ReplicationChannel::UnreliableState,
            priority: 200,
            owner: Some(owner),
            always_relevant: false,
            relevance_radius: None,
        }
    }

    /// Override the replication channel.
    #[must_use]
    pub const fn with_channel(mut self, channel: ReplicationChannel) -> Self {
        self.channel = channel;
        self
    }

    /// Override the scheduling priority (`0..=255`).
    #[must_use]
    pub const fn with_priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    /// Override whether this entity bypasses spatial interest culling.
    #[must_use]
    pub const fn with_always_relevant(mut self, always_relevant: bool) -> Self {
        self.always_relevant = always_relevant;
        self
    }

    /// Override the spatial relevance radius in world units.
    #[must_use]
    pub const fn with_relevance_radius(mut self, radius: f32) -> Self {
        self.relevance_radius = Some(radius);
        self
    }

    /// Validate that all fields contain finite, well-formed values.
    ///
    /// # Errors
    /// Returns [`NetError::NonFiniteValue`] if `relevance_radius` is NaN, infinite, or `<= 0.0`.
    pub fn validate(&self) -> Result<(), NetError> {
        if let Some(radius) = self.relevance_radius {
            if !radius.is_finite() || radius <= 0.0 {
                return Err(NetError::NonFiniteValue("relevance_radius"));
            }
        }
        Ok(())
    }

    /// Bitwise equality helper suitable for delta comparison (treats equal bit patterns identically).
    #[must_use]
    pub fn wire_eq(&self, other: &Self) -> bool {
        self.authority == other.authority
            && self.channel == other.channel
            && self.priority == other.priority
            && self.owner == other.owner
            && self.always_relevant == other.always_relevant
            && self.relevance_radius.map(f32::to_bits) == other.relevance_radius.map(f32::to_bits)
    }
}

/// Register `"ferrix.net"` ([`Replicated`]) with a [`SceneRegistry`].
///
/// # Errors
/// Returns an error if the key is already registered or invalid.
pub fn register(registry: &mut SceneRegistry) -> Result<(), String> {
    registry
        .register::<Replicated>(REPLICATED_KEY)
        .map_err(|e| e.to_string())
}
