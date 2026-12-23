//! Deterministic in-memory loopback transport (`LoopbackChannel` / `LoopbackPair`) with
//! simulated latency, jitter, packet loss, reordering, and duplication.
//!
//! Driven by an explicit millisecond simulation clock so end-to-end replication tests run
//! instantaneously with zero socket flakiness and bit-identical repeatability.

use crate::codec::{Reader, WIRE_MAGIC, WIRE_VERSION, write_var_u64};
use crate::component::ClientId;
use crate::error::{NetError, Tick};
use ferrix_core::prelude::Vec3;
use std::collections::VecDeque;

/// Simulated network impairment profile for a [`LoopbackChannel`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NetworkConditions {
    /// Base one-way latency in milliseconds.
    pub latency_ms: u32,
    /// Maximum additional jitter in milliseconds (`0..=jitter_ms`).
    pub jitter_ms: u32,
    /// Probability `[0.0, 1.0]` that an outbound packet is dropped.
    pub packet_loss_rate: f32,
    /// Probability `[0.0, 1.0]` that an outbound packet is delayed by an extra reorder window.
    pub reorder_rate: f32,
    /// Extra delay in milliseconds applied when a packet is reordered.
    pub reorder_delay_ms: u32,
    /// Probability `[0.0, 1.0]` that an outbound packet is delivered twice.
    pub duplicate_rate: f32,
    /// Deterministic PRNG seed controlling impairment rolls.
    pub seed: u64,
}

impl Default for NetworkConditions {
    fn default() -> Self {
        Self::ideal()
    }
}

impl NetworkConditions {
    /// Ideal zero-latency, zero-loss loopback link.
    #[must_use]
    pub const fn ideal() -> Self {
        Self {
            latency_ms: 0,
            jitter_ms: 0,
            packet_loss_rate: 0.0,
            reorder_rate: 0.0,
            reorder_delay_ms: 0,
            duplicate_rate: 0.0,
            seed: 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// Typical home broadband impairment profile (~35 ms one-way, light jitter, 2% loss).
    #[must_use]
    pub const fn broadband(seed: u64) -> Self {
        Self {
            latency_ms: 35,
            jitter_ms: 10,
            packet_loss_rate: 0.02,
            reorder_rate: 0.02,
            reorder_delay_ms: 25,
            duplicate_rate: 0.0,
            seed,
        }
    }

    /// Harsh lossy wireless profile for stress testing recovery and rollback.
    #[must_use]
    pub const fn lossy(seed: u64) -> Self {
        Self {
            latency_ms: 60,
            jitter_ms: 25,
            packet_loss_rate: 0.25,
            reorder_rate: 0.20,
            reorder_delay_ms: 50,
            duplicate_rate: 0.05,
            seed,
        }
    }
}

/// Counters recorded by a [`LoopbackChannel`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChannelStats {
    pub sent: u64,
    pub delivered: u64,
    pub dropped: u64,
    pub reordered: u64,
    pub duplicated: u64,
    pub bytes_sent: u64,
    pub bytes_delivered: u64,
}

#[derive(Clone, Debug)]
struct InFlightPacket {
    deliver_at_ms: u64,
    order: u64,
    payload: Vec<u8>,
}

/// Deterministic `SplitMix64` PRNG so impairment simulation needs zero external RNG crates.
#[derive(Clone, Copy, Debug)]
struct DetRng {
    state: u64,
}

impl DetRng {
    const fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0xA076_1D64_78BD_642F
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[allow(clippy::cast_precision_loss)]
    fn next_f32(&mut self) -> f32 {
        // 24 bits of mantissa precision in [0.0, 1.0).
        let bits = (self.next_u64() >> 40) as u32;
        (bits as f32) / ((1u32 << 24) as f32)
    }

    fn next_u32_inclusive(&mut self, max: u32) -> u32 {
        if max == 0 {
            return 0;
        }
        let span = u64::from(max) + 1;
        #[allow(clippy::cast_possible_truncation)]
        {
            (self.next_u64() % span) as u32
        }
    }
}

/// Unidirectional in-memory simulated network link.
#[derive(Clone, Debug)]
pub struct LoopbackChannel {
    conditions: NetworkConditions,
    rng: DetRng,
    now_ms: u64,
    next_order: u64,
    in_flight: Vec<InFlightPacket>,
    ready: VecDeque<Vec<u8>>,
    stats: ChannelStats,
}

impl LoopbackChannel {
    /// Construct a new loopback channel starting at simulation time `0 ms`.
    #[must_use]
    pub const fn new(conditions: NetworkConditions) -> Self {
        Self {
            conditions,
            rng: DetRng::new(conditions.seed),
            now_ms: 0,
            next_order: 0,
            in_flight: Vec::new(),
            ready: VecDeque::new(),
            stats: ChannelStats {
                sent: 0,
                delivered: 0,
                dropped: 0,
                reordered: 0,
                duplicated: 0,
                bytes_sent: 0,
                bytes_delivered: 0,
            },
        }
    }

    /// Current simulated clock in milliseconds.
    #[must_use]
    pub const fn now_ms(&self) -> u64 {
        self.now_ms
    }

    /// Active impairment profile.
    #[must_use]
    pub const fn conditions(&self) -> NetworkConditions {
        self.conditions
    }

    /// Replace impairment conditions mid-session (useful for testing burst packet loss and recovery).
    pub fn set_conditions(&mut self, conditions: NetworkConditions) {
        self.conditions = conditions;
    }

    /// Return delivery/loss statistics for this channel.
    #[must_use]
    pub const fn stats(&self) -> ChannelStats {
        self.stats
    }

    /// Number of packets currently delayed in flight.
    #[must_use]
    pub fn in_flight_len(&self) -> usize {
        self.in_flight.len()
    }

    /// Enqueue a packet for delivery subject to the configured latency, jitter, loss, and
    /// reordering profile.
    pub fn send(&mut self, payload: Vec<u8>) {
        self.stats.sent += 1;
        self.stats.bytes_sent += payload.len() as u64;

        let loss = self.conditions.packet_loss_rate.clamp(0.0, 1.0);
        if loss > 0.0 && self.rng.next_f32() < loss {
            self.stats.dropped += 1;
            return;
        }

        let jitter = self.rng.next_u32_inclusive(self.conditions.jitter_ms);
        let mut delay_ms = u64::from(self.conditions.latency_ms) + u64::from(jitter);

        let reorder = self.conditions.reorder_rate.clamp(0.0, 1.0);
        if reorder > 0.0 && self.rng.next_f32() < reorder {
            let extra = self
                .conditions
                .reorder_delay_ms
                .max(self.conditions.jitter_ms.max(15));
            delay_ms += u64::from(extra);
            self.stats.reordered += 1;
        }

        let dup = self.conditions.duplicate_rate.clamp(0.0, 1.0);
        if dup > 0.0 && self.rng.next_f32() < dup {
            let dup_order = self.next_order;
            self.next_order += 1;
            let dup_delay = delay_ms + u64::from(self.rng.next_u32_inclusive(10) + 1);
            self.in_flight.push(InFlightPacket {
                deliver_at_ms: self.now_ms.saturating_add(dup_delay),
                order: dup_order,
                payload: payload.clone(),
            });
            self.stats.duplicated += 1;
        }

        let order = self.next_order;
        self.next_order += 1;
        let deliver_at_ms = self.now_ms.saturating_add(delay_ms);
        if deliver_at_ms <= self.now_ms && self.in_flight.is_empty() {
            self.ready.push_back(payload);
        } else {
            self.in_flight.push(InFlightPacket {
                deliver_at_ms,
                order,
                payload,
            });
        }
    }

    /// Advance the simulated channel clock by `dt_ms` and move all due packets to the ready queue
    /// in deterministic `(deliver_at_ms, order)` sequence.
    pub fn advance(&mut self, dt_ms: u64) {
        self.now_ms = self.now_ms.saturating_add(dt_ms);
        self.flush_due();
    }

    /// Pop the next delivered packet ready at or before `now_ms`.
    pub fn recv(&mut self) -> Option<Vec<u8>> {
        self.flush_due();
        let pkt = self.ready.pop_front()?;
        self.stats.delivered += 1;
        self.stats.bytes_delivered += pkt.len() as u64;
        Some(pkt)
    }

    /// Drain all currently ready packets into `out`.
    pub fn drain_ready(&mut self, out: &mut Vec<Vec<u8>>) {
        self.flush_due();
        while let Some(pkt) = self.ready.pop_front() {
            self.stats.delivered += 1;
            self.stats.bytes_delivered += pkt.len() as u64;
            out.push(pkt);
        }
    }

    fn flush_due(&mut self) {
        if self.in_flight.is_empty() {
            return;
        }
        let now = self.now_ms;
        let mut due = Vec::new();
        let mut remaining = Vec::with_capacity(self.in_flight.len());
        for pkt in self.in_flight.drain(..) {
            if pkt.deliver_at_ms <= now {
                due.push(pkt);
            } else {
                remaining.push(pkt);
            }
        }
        self.in_flight = remaining;
        due.sort_by_key(|p| (p.deliver_at_ms, p.order));
        for pkt in due {
            self.ready.push_back(pkt.payload);
        }
    }
}

/// Bidirectional client <-> server loopback transport pair.
#[derive(Clone, Debug)]
pub struct LoopbackPair {
    /// Packets traveling from client to server.
    pub client_to_server: LoopbackChannel,
    /// Packets traveling from server to client.
    pub server_to_client: LoopbackChannel,
}

impl LoopbackPair {
    /// Create a symmetric pair using `conditions` (with distinct derived seeds per direction).
    #[must_use]
    pub const fn symmetric(conditions: NetworkConditions) -> Self {
        let s2c = NetworkConditions {
            seed: conditions.seed.wrapping_add(0x517C_C1B7_2722_0A95),
            ..conditions
        };
        Self {
            client_to_server: LoopbackChannel::new(conditions),
            server_to_client: LoopbackChannel::new(s2c),
        }
    }

    /// Create a pair with independent upstream and downstream impairment profiles.
    #[must_use]
    pub const fn asymmetric(
        client_to_server: NetworkConditions,
        server_to_client: NetworkConditions,
    ) -> Self {
        Self {
            client_to_server: LoopbackChannel::new(client_to_server),
            server_to_client: LoopbackChannel::new(server_to_client),
        }
    }

    /// Advance both directions' simulated clocks by `dt_ms`.
    pub fn advance(&mut self, dt_ms: u64) {
        self.client_to_server.advance(dt_ms);
        self.server_to_client.advance(dt_ms);
    }
}

/// High-level framed protocol messages exchanged over a transport (such as [`LoopbackPair`]).
#[derive(Clone, Debug, PartialEq)]
pub enum NetPacket {
    /// Client acknowledges a received snapshot tick and optionally sends its latest input & focus.
    ClientReport {
        client_id: ClientId,
        ack_tick: Option<Tick>,
        input_seq: u64,
        focus: Vec3,
        input_payload: Vec<u8>,
    },
    /// Server sends a binary-encoded [`crate::codec::SnapshotDelta`].
    ServerSnapshot { delta_bytes: Vec<u8> },
}

const PACKET_TAG_CLIENT_REPORT: u8 = 1;
const PACKET_TAG_SERVER_SNAPSHOT: u8 = 2;
const MAX_PACKET_PAYLOAD: usize = 4 * 1024 * 1024;

/// Encode a [`NetPacket`] into `out` (clears `out` first).
///
/// # Errors
/// Returns [`NetError`] if payload sizes exceed bounds or focus is non-finite.
pub fn encode_packet(packet: &NetPacket, out: &mut Vec<u8>) -> Result<(), NetError> {
    out.clear();
    out.extend_from_slice(&WIRE_MAGIC);
    out.push(WIRE_VERSION);
    match packet {
        NetPacket::ClientReport {
            client_id,
            ack_tick,
            input_seq,
            focus,
            input_payload,
        } => {
            if !focus.is_finite() {
                return Err(NetError::NonFiniteValue("client focus"));
            }
            if input_payload.len() > MAX_PACKET_PAYLOAD {
                return Err(NetError::LimitExceeded("client input payload"));
            }
            out.push(PACKET_TAG_CLIENT_REPORT);
            write_var_u64(client_id.0, out);
            match ack_tick {
                Some(t) => {
                    out.push(1);
                    write_var_u64(t.get(), out);
                }
                None => out.push(0),
            }
            write_var_u64(*input_seq, out);
            out.extend_from_slice(&focus.x.to_le_bytes());
            out.extend_from_slice(&focus.y.to_le_bytes());
            out.extend_from_slice(&focus.z.to_le_bytes());
            write_var_u64(input_payload.len() as u64, out);
            out.extend_from_slice(input_payload);
        }
        NetPacket::ServerSnapshot { delta_bytes } => {
            if delta_bytes.len() > MAX_PACKET_PAYLOAD {
                return Err(NetError::LimitExceeded("server snapshot payload"));
            }
            out.push(PACKET_TAG_SERVER_SNAPSHOT);
            write_var_u64(delta_bytes.len() as u64, out);
            out.extend_from_slice(delta_bytes);
        }
    }
    Ok(())
}

/// Decode a framed [`NetPacket`].
///
/// # Errors
/// Returns [`NetError`] on malformed header, unknown tag, truncated payload, or non-finite focus.
pub fn decode_packet(bytes: &[u8]) -> Result<NetPacket, NetError> {
    let mut r = Reader::new(bytes);
    if r.read_array::<4>()? != WIRE_MAGIC {
        return Err(NetError::InvalidHeader);
    }
    let version = r.read_u8()?;
    if version != WIRE_VERSION {
        return Err(NetError::UnsupportedVersion(version));
    }
    let tag = r.read_u8()?;
    match tag {
        PACKET_TAG_CLIENT_REPORT => {
            let client_id = ClientId(r.read_var_u64()?);
            let has_ack = r.read_u8()?;
            let ack_tick = match has_ack {
                0 => None,
                1 => Some(Tick(r.read_var_u64()?)),
                other => return Err(NetError::InvalidTag("ack_presence", other)),
            };
            let input_seq = r.read_var_u64()?;
            let x = f32::from_le_bytes(r.read_array::<4>()?);
            let y = f32::from_le_bytes(r.read_array::<4>()?);
            let z = f32::from_le_bytes(r.read_array::<4>()?);
            let focus = Vec3::new(x, y, z);
            if !focus.is_finite() {
                return Err(NetError::NonFiniteValue("client focus"));
            }
            let payload_len = usize::try_from(r.read_var_u64()?)
                .map_err(|_| NetError::LimitExceeded("client input payload"))?;
            if payload_len > MAX_PACKET_PAYLOAD {
                return Err(NetError::LimitExceeded("client input payload"));
            }
            let input_payload = r.read_slice(payload_len)?.to_vec();
            Ok(NetPacket::ClientReport {
                client_id,
                ack_tick,
                input_seq,
                focus,
                input_payload,
            })
        }
        PACKET_TAG_SERVER_SNAPSHOT => {
            let len = usize::try_from(r.read_var_u64()?)
                .map_err(|_| NetError::LimitExceeded("server snapshot payload"))?;
            if len > MAX_PACKET_PAYLOAD {
                return Err(NetError::LimitExceeded("server snapshot payload"));
            }
            let delta_bytes = r.read_slice(len)?.to_vec();
            Ok(NetPacket::ServerSnapshot { delta_bytes })
        }
        other => Err(NetError::InvalidTag("NetPacket", other)),
    }
}
