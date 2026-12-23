//! Server baseline-ack tracking and client delta application state machines.

use crate::codec::{QuantizationConfig, SnapshotDelta, WorldSnapshot};
use crate::component::ClientId;
use crate::error::{NetError, Tick};
use crate::interest::{ClientInterest, InterestGrid};
use std::collections::BTreeMap;

/// Default number of historical snapshots retained per peer for delta baseline resolution.
pub const DEFAULT_HISTORY_WINDOW: usize = 64;

#[derive(Clone, Debug)]
struct ClientPeerState {
    interest: ClientInterest,
    last_acked_tick: Option<Tick>,
    last_processed_input: u64,
    sent_history: BTreeMap<Tick, WorldSnapshot>,
}

/// Authoritative server-side replication tracker managing per-client interest, baseline
/// acknowledgements, and delta generation with automatic keyframe fallback.
#[derive(Clone, Debug)]
pub struct ReplicationServer {
    quantization: QuantizationConfig,
    history_window: usize,
    clients: BTreeMap<ClientId, ClientPeerState>,
}

impl Default for ReplicationServer {
    fn default() -> Self {
        Self::new(QuantizationConfig::default(), DEFAULT_HISTORY_WINDOW)
    }
}

impl ReplicationServer {
    /// Create a new replication server with the given quantization config and history window.
    #[must_use]
    pub fn new(quantization: QuantizationConfig, history_window: usize) -> Self {
        Self {
            quantization,
            history_window: history_window.max(1),
            clients: BTreeMap::new(),
        }
    }

    /// Register or replace a client's interest settings.
    ///
    /// # Errors
    /// Returns [`NetError::InvalidConfig`] if the interest settings are invalid.
    pub fn register_client(&mut self, interest: ClientInterest) -> Result<(), NetError> {
        interest.validate()?;
        self.clients.insert(
            interest.client_id,
            ClientPeerState {
                interest,
                last_acked_tick: None,
                last_processed_input: 0,
                sent_history: BTreeMap::new(),
            },
        );
        Ok(())
    }

    /// Remove a client and discard its replication history.
    pub fn unregister_client(&mut self, client_id: ClientId) -> bool {
        self.clients.remove(&client_id).is_some()
    }

    /// Update a registered client's interest volume (e.g. as their avatar moves).
    ///
    /// # Errors
    /// Returns [`NetError::UnknownClient`] or [`NetError::InvalidConfig`].
    pub fn update_client_interest(&mut self, interest: ClientInterest) -> Result<(), NetError> {
        interest.validate()?;
        let peer = self
            .clients
            .get_mut(&interest.client_id)
            .ok_or(NetError::UnknownClient(interest.client_id))?;
        peer.interest = interest;
        Ok(())
    }

    /// Record the latest input sequence processed on the server for `client_id`.
    ///
    /// # Errors
    /// Returns [`NetError::UnknownClient`] if the client is not registered.
    pub fn record_client_input(
        &mut self,
        client_id: ClientId,
        input_seq: u64,
    ) -> Result<(), NetError> {
        let peer = self
            .clients
            .get_mut(&client_id)
            .ok_or(NetError::UnknownClient(client_id))?;
        if input_seq > peer.last_processed_input {
            peer.last_processed_input = input_seq;
        }
        Ok(())
    }

    /// Record a client's acknowledgement of a previously sent snapshot tick.
    ///
    /// Ignores stale acknowledgements older than the currently tracked baseline. When a valid
    /// newer tick is acknowledged, all strictly older baseline snapshots for that client are pruned.
    ///
    /// # Errors
    /// Returns [`NetError::UnknownClient`] if the client is not registered.
    pub fn ack_snapshot(&mut self, client_id: ClientId, ack_tick: Tick) -> Result<bool, NetError> {
        let peer = self
            .clients
            .get_mut(&client_id)
            .ok_or(NetError::UnknownClient(client_id))?;
        if let Some(prev) = peer.last_acked_tick {
            if ack_tick <= prev {
                return Ok(false);
            }
        }
        if !peer.sent_history.contains_key(&ack_tick) {
            return Ok(false);
        }
        peer.last_acked_tick = Some(ack_tick);
        peer.sent_history.retain(|&tick, _| tick >= ack_tick);
        Ok(true)
    }

    /// Return the currently acknowledged baseline tick for `client_id`, if any.
    #[must_use]
    pub fn last_acked_tick(&self, client_id: ClientId) -> Option<Tick> {
        self.clients
            .get(&client_id)
            .and_then(|peer| peer.last_acked_tick)
    }

    /// Build the next [`SnapshotDelta`] for `client_id` against `full_snapshot` filtered by `grid`.
    ///
    /// Uses the client's last acknowledged baseline when available in history; automatically emits
    /// a full keyframe when no baseline is acknowledged or the baseline aged out of the window.
    ///
    /// # Errors
    /// Returns [`NetError::UnknownClient`] or codec errors.
    pub fn build_delta_for_client(
        &mut self,
        client_id: ClientId,
        full_snapshot: &WorldSnapshot,
        grid: &InterestGrid,
    ) -> Result<SnapshotDelta, NetError> {
        let peer = self
            .clients
            .get_mut(&client_id)
            .ok_or(NetError::UnknownClient(client_id))?;

        let filtered = grid.filter_snapshot(full_snapshot, &peer.interest);
        let baseline = peer
            .last_acked_tick
            .and_then(|tick| peer.sent_history.get(&tick));

        let delta = filtered.diff(baseline, peer.last_processed_input, self.quantization)?;

        peer.sent_history.insert(filtered.tick, filtered);
        while peer.sent_history.len() > self.history_window {
            if let Some(&oldest_tick) = peer.sent_history.keys().next() {
                peer.sent_history.remove(&oldest_tick);
                if peer.last_acked_tick == Some(oldest_tick) {
                    peer.last_acked_tick = None;
                }
            }
        }

        Ok(delta)
    }
}

/// Result of attempting to apply a received [`SnapshotDelta`] on a [`ReplicationClient`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// Snapshot was applied and became the new latest authoritative state.
    Applied {
        tick: Tick,
        keyframe: bool,
        ack_input_seq: u64,
    },
    /// Packet arrived out of order and was older than or equal to the already-applied tick.
    StaleDropped { tick: Tick, latest: Tick },
    /// Delta referenced a baseline tick missing from client history (e.g. lost packet).
    MissingBaseline { tick: Tick, expected_baseline: Tick },
}

/// Diagnostic counters tracked by [`ReplicationClient`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientReplicationStats {
    pub keyframes_applied: u64,
    pub deltas_applied: u64,
    pub stale_dropped: u64,
    pub missing_baseline_dropped: u64,
}

/// Client-side replication receiver that applies keyframes and baseline deltas while handling
/// packet loss and reordering deterministically.
#[derive(Clone, Debug)]
pub struct ReplicationClient {
    quantization: QuantizationConfig,
    history_window: usize,
    received_history: BTreeMap<Tick, WorldSnapshot>,
    latest_tick: Option<Tick>,
    last_ack_input_seq: u64,
    stats: ClientReplicationStats,
}

impl Default for ReplicationClient {
    fn default() -> Self {
        Self::new(QuantizationConfig::default(), DEFAULT_HISTORY_WINDOW)
    }
}

impl ReplicationClient {
    /// Create a new replication client with the given quantization config and history window.
    #[must_use]
    pub fn new(quantization: QuantizationConfig, history_window: usize) -> Self {
        Self {
            quantization,
            history_window: history_window.max(1),
            received_history: BTreeMap::new(),
            latest_tick: None,
            last_ack_input_seq: 0,
            stats: ClientReplicationStats::default(),
        }
    }

    /// Return the latest applied tick (to echo back to the server as the ack baseline).
    #[must_use]
    pub const fn latest_tick(&self) -> Option<Tick> {
        self.latest_tick
    }

    /// Return the latest applied [`WorldSnapshot`], if any.
    #[must_use]
    pub fn latest_snapshot(&self) -> Option<&WorldSnapshot> {
        self.latest_tick
            .and_then(|tick| self.received_history.get(&tick))
    }

    /// Return the highest input sequence acknowledged by the server.
    #[must_use]
    pub const fn last_ack_input_seq(&self) -> u64 {
        self.last_ack_input_seq
    }

    /// Return diagnostic statistics for this client receiver.
    #[must_use]
    pub const fn stats(&self) -> ClientReplicationStats {
        self.stats
    }

    /// Apply an incoming [`SnapshotDelta`] to the client's history.
    ///
    /// Out-of-order stale deltas and deltas whose baseline is missing are safely ignored rather
    /// than corrupting state; callers should keep acknowledging [`Self::latest_tick`] so the
    /// server converges on a shared baseline or emits a keyframe.
    ///
    /// # Errors
    /// Returns [`NetError`] if delta application fails due to malformed data.
    pub fn apply_delta(&mut self, delta: &SnapshotDelta) -> Result<ApplyOutcome, NetError> {
        if let Some(latest) = self.latest_tick {
            if delta.tick <= latest {
                self.stats.stale_dropped += 1;
                return Ok(ApplyOutcome::StaleDropped {
                    tick: delta.tick,
                    latest,
                });
            }
        }

        let (next_snapshot, keyframe) = if let Some(base_tick) = delta.baseline_tick {
            let Some(base) = self.received_history.get(&base_tick) else {
                self.stats.missing_baseline_dropped += 1;
                return Ok(ApplyOutcome::MissingBaseline {
                    tick: delta.tick,
                    expected_baseline: base_tick,
                });
            };
            let applied = base.apply_delta(delta, self.quantization)?;
            self.stats.deltas_applied += 1;
            (applied, false)
        } else {
            let empty = WorldSnapshot::new(Tick(0));
            let applied = empty.apply_delta(delta, self.quantization)?;
            self.stats.keyframes_applied += 1;
            (applied, true)
        };

        self.latest_tick = Some(delta.tick);
        if delta.ack_input_seq > self.last_ack_input_seq {
            self.last_ack_input_seq = delta.ack_input_seq;
        }
        self.received_history.insert(delta.tick, next_snapshot);
        while self.received_history.len() > self.history_window {
            if let Some(&oldest) = self.received_history.keys().next() {
                self.received_history.remove(&oldest);
            }
        }

        Ok(ApplyOutcome::Applied {
            tick: delta.tick,
            keyframe,
            ack_input_seq: delta.ack_input_seq,
        })
    }
}
