//! Client-side snapshot interpolation buffer and deterministic input prediction /
//! rollback reconciliation ring buffer (`PredictionHistory`).

use crate::codec::WorldSnapshot;
use crate::error::Tick;
use ferrix_core::prelude::{Quat, SceneId, Transform, Vec3};
use std::collections::{BTreeMap, VecDeque};

/// Interpolated transform and optional velocity for a single entity at a render timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InterpolatedEntity {
    pub id: SceneId,
    pub transform: Transform,
    pub velocity: Option<Vec3>,
}

/// Output of sampling an [`InterpolationBuffer`] at a fractional render tick.
#[derive(Clone, Debug, PartialEq)]
pub struct InterpolatedSnapshot {
    /// Effective tick sampled after subtracting the configured interpolation delay.
    pub sampled_tick: f64,
    /// Lower bracketing authoritative snapshot tick.
    pub from_tick: Tick,
    /// Upper bracketing authoritative snapshot tick.
    pub to_tick: Tick,
    /// Interpolation blend factor in `[0.0, 1.0]`.
    pub alpha: f32,
    /// Interpolated entities keyed in deterministic [`SceneId`] order.
    pub entities: BTreeMap<SceneId, InterpolatedEntity>,
}

/// Bounded ring buffer of authoritative server snapshots for smooth client-side interpolation.
#[derive(Clone, Debug)]
pub struct InterpolationBuffer {
    capacity: usize,
    delay_ticks: f64,
    snapshots: BTreeMap<Tick, WorldSnapshot>,
}

impl Default for InterpolationBuffer {
    fn default() -> Self {
        Self::new(32, 2.0)
    }
}

impl InterpolationBuffer {
    /// Construct an interpolation buffer retaining up to `capacity` snapshots with a render
    /// interpolation delay of `delay_ticks` ticks.
    #[must_use]
    pub fn new(capacity: usize, delay_ticks: f64) -> Self {
        let delay = if delay_ticks.is_finite() && delay_ticks >= 0.0 {
            delay_ticks
        } else {
            2.0
        };
        Self {
            capacity: capacity.max(2),
            delay_ticks: delay,
            snapshots: BTreeMap::new(),
        }
    }

    /// Push a newly applied authoritative snapshot into the buffer.
    pub fn push(&mut self, snapshot: WorldSnapshot) {
        self.snapshots.insert(snapshot.tick, snapshot);
        while self.snapshots.len() > self.capacity {
            if let Some(&oldest) = self.snapshots.keys().next() {
                self.snapshots.remove(&oldest);
            }
        }
    }

    /// Number of buffered snapshots currently retained.
    #[must_use]
    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    /// Returns `true` when no snapshots have been buffered yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }

    /// Return the configured interpolation delay in simulation ticks.
    #[must_use]
    pub const fn delay_ticks(&self) -> f64 {
        self.delay_ticks
    }

    /// Sample an interpolated world state at `render_tick` (applying `delay_ticks`).
    ///
    /// Entities present in both bracketing snapshots have their `translation`, `scale`, and
    /// `velocity` linearly interpolated and their `rotation` spherically interpolated (`slerp`).
    /// Entities that only appear in the upper snapshot snap cleanly once `alpha >= 0.5`.
    #[must_use]
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    pub fn sample(&self, render_tick: f64) -> Option<InterpolatedSnapshot> {
        if self.snapshots.is_empty() || !render_tick.is_finite() {
            return None;
        }
        let target = (render_tick - self.delay_ticks).max(0.0);

        let (&first_tick, first_snap) = self.snapshots.iter().next()?;
        let (&last_tick, last_snap) = self.snapshots.iter().next_back()?;

        if target <= first_tick.get() as f64 || first_tick == last_tick {
            return Some(snapshot_as_interpolated(first_snap, target, 0.0));
        }
        if target >= last_tick.get() as f64 {
            return Some(snapshot_as_interpolated(last_snap, target, 1.0));
        }

        let mut lower: Option<(&Tick, &WorldSnapshot)> = None;
        let mut upper: Option<(&Tick, &WorldSnapshot)> = None;
        for (tick, snap) in &self.snapshots {
            if (tick.get() as f64) <= target {
                lower = Some((tick, snap));
            } else {
                upper = Some((tick, snap));
                break;
            }
        }

        let (from_tick, from_snap) = lower.unwrap_or((&first_tick, first_snap));
        let (to_tick, to_snap) = upper.unwrap_or((&last_tick, last_snap));

        let span = (to_tick.get().saturating_sub(from_tick.get())) as f64;
        let alpha = if span > 0.0 {
            ((target - from_tick.get() as f64) / span).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };

        let mut entities = BTreeMap::new();
        for (&id, a) in &from_snap.entities {
            if let Some(b) = to_snap.entities.get(&id) {
                let transform = Transform {
                    translation: a.transform.translation.lerp(b.transform.translation, alpha),
                    rotation: a
                        .transform
                        .rotation
                        .normalize()
                        .slerp(b.transform.rotation.normalize(), alpha)
                        .normalize(),
                    scale: a.transform.scale.lerp(b.transform.scale, alpha),
                };
                let velocity = match (a.velocity, b.velocity) {
                    (Some(va), Some(vb)) => Some(va.lerp(vb, alpha)),
                    (Some(va), None) => Some(va),
                    (None, Some(vb)) => Some(vb),
                    (None, None) => None,
                };
                entities.insert(
                    id,
                    InterpolatedEntity {
                        id,
                        transform,
                        velocity,
                    },
                );
            } else if alpha < 0.5 {
                entities.insert(
                    id,
                    InterpolatedEntity {
                        id,
                        transform: a.transform,
                        velocity: a.velocity,
                    },
                );
            }
        }
        if alpha >= 0.5 {
            for (&id, b) in &to_snap.entities {
                entities.entry(id).or_insert(InterpolatedEntity {
                    id,
                    transform: b.transform,
                    velocity: b.velocity,
                });
            }
        }

        Some(InterpolatedSnapshot {
            sampled_tick: target,
            from_tick: *from_tick,
            to_tick: *to_tick,
            alpha,
            entities,
        })
    }
}

fn snapshot_as_interpolated(
    snap: &WorldSnapshot,
    sampled_tick: f64,
    alpha: f32,
) -> InterpolatedSnapshot {
    let mut entities = BTreeMap::new();
    for (&id, ent) in &snap.entities {
        entities.insert(
            id,
            InterpolatedEntity {
                id,
                transform: ent.transform,
                velocity: ent.velocity,
            },
        );
    }
    InterpolatedSnapshot {
        sampled_tick,
        from_tick: snap.tick,
        to_tick: snap.tick,
        alpha,
        entities,
    }
}

/// One client-predicted input frame stored in [`PredictionHistory`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PredictedFrame<I, S> {
    pub seq: u64,
    pub input: I,
    pub predicted_state: S,
}

/// Outcome of reconciling [`PredictionHistory`] against an authoritative server state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconciliationResult<S> {
    /// `true` when the recorded prediction diverged from the server state and inputs were replayed.
    pub rolled_back: bool,
    /// Number of unacknowledged client inputs replayed on top of the authoritative state.
    pub replayed_inputs: usize,
    /// Resulting reconciled local state at the latest predicted input sequence.
    pub state: S,
}

/// Bounded ring buffer storing unacknowledged client inputs and predicted states for
/// deterministic rollback and server reconciliation.
#[derive(Clone, Debug)]
pub struct PredictionHistory<I, S> {
    capacity: usize,
    frames: VecDeque<PredictedFrame<I, S>>,
}

impl<I, S> PredictionHistory<I, S> {
    /// Create a prediction ring buffer holding up to `capacity` unacknowledged frames.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            frames: VecDeque::with_capacity(cap),
        }
    }

    /// Number of unacknowledged predicted frames currently buffered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` if there are no pending predicted frames.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Maximum ring buffer capacity.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Clear all stored frames.
    pub fn clear(&mut self) {
        self.frames.clear();
    }

    /// Record a newly simulated client input and its predicted post-step state.
    pub fn record(&mut self, seq: u64, input: I, predicted_state: S) {
        if self.frames.len() == self.capacity {
            self.frames.pop_front();
        }
        self.frames.push_back(PredictedFrame {
            seq,
            input,
            predicted_state,
        });
    }

    /// Inspect the oldest pending predicted frame.
    #[must_use]
    pub fn oldest(&self) -> Option<&PredictedFrame<I, S>> {
        self.frames.front()
    }

    /// Inspect the most recent predicted frame.
    #[must_use]
    pub fn latest(&self) -> Option<&PredictedFrame<I, S>> {
        self.frames.back()
    }

    /// Reconcile local prediction history against an authoritative server state at `ack_seq`.
    ///
    /// - Drops all frames with `seq < ack_seq`.
    /// - Compares the recorded frame at `ack_seq` against `authoritative_state` with `matches`.
    /// - When matching, consumes `ack_seq` without rolling back and returns the latest predicted
    ///   state (or `authoritative_state` if no newer inputs remain).
    /// - When diverging (or if `ack_seq` was not found in the window), resets state to
    ///   `authoritative_state` and deterministically replays all remaining frames with
    ///   `seq > ack_seq` via `simulate`, updating their cached `predicted_state`.
    pub fn reconcile<M, F>(
        &mut self,
        ack_seq: u64,
        authoritative_state: S,
        matches: M,
        mut simulate: F,
    ) -> ReconciliationResult<S>
    where
        S: Clone,
        M: FnOnce(&S, &S) -> bool,
        F: FnMut(&S, &I) -> S,
    {
        // Discard frames strictly older than ack_seq.
        while let Some(front) = self.frames.front() {
            if front.seq < ack_seq {
                self.frames.pop_front();
            } else {
                break;
            }
        }

        // Check whether the front frame corresponds to ack_seq.
        let ack_ok = if let Some(front) = self.frames.front() {
            if front.seq == ack_seq {
                let is_match = matches(&front.predicted_state, &authoritative_state);
                self.frames.pop_front();
                Some(is_match)
            } else {
                None
            }
        } else {
            None
        };

        if ack_ok == Some(true) {
            let state = self
                .frames
                .back()
                .map_or(authoritative_state, |f| f.predicted_state.clone());
            return ReconciliationResult {
                rolled_back: false,
                replayed_inputs: 0,
                state,
            };
        }

        // Rollback to authoritative_state and replay every unacknowledged input in order.
        let mut current = authoritative_state;
        let mut replayed = 0usize;
        for frame in &mut self.frames {
            current = simulate(&current, &frame.input);
            frame.predicted_state = current.clone();
            replayed += 1;
        }

        ReconciliationResult {
            rolled_back: true,
            replayed_inputs: replayed,
            state: current,
        }
    }
}

/// Deterministic kinematic state suitable for predicted movement simulation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KinematicState {
    pub position: Vec3,
    pub velocity: Vec3,
    pub yaw: f32,
}

impl Default for KinematicState {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            velocity: Vec3::ZERO,
            yaw: 0.0,
        }
    }
}

impl KinematicState {
    /// Convert kinematic state to a [`Transform`] (yaw around +Y).
    #[must_use]
    pub fn to_transform(self) -> Transform {
        Transform {
            translation: self.position,
            rotation: Quat::from_rotation_y(self.yaw).normalize(),
            scale: Vec3::ONE,
        }
    }

    /// Check whether two kinematic states agree within position and yaw tolerances.
    #[must_use]
    pub fn approx_eq(&self, other: &Self, pos_eps: f32, yaw_eps: f32) -> bool {
        self.position.distance_squared(other.position) <= pos_eps * pos_eps
            && (self.yaw - other.yaw).abs() <= yaw_eps
    }
}

/// Deterministic client movement input sample for one fixed simulation tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MovementInput {
    /// Normalized desired move direction on XZ (or XYZ) plane.
    pub move_dir: Vec3,
    /// Delta yaw angle in radians applied during this tick.
    pub yaw_delta: f32,
    /// Movement speed in world units per second.
    pub speed: f32,
    /// Fixed tick timestep in seconds (e.g. `1.0 / 60.0`).
    pub dt: f32,
}

/// Advance a [`KinematicState`] deterministically by one [`MovementInput`] step.
#[must_use]
pub fn step_kinematic(state: &KinematicState, input: &MovementInput) -> KinematicState {
    let dir = if input.move_dir.length_squared() > 1e-8 {
        input.move_dir.normalize()
    } else {
        Vec3::ZERO
    };
    let velocity = dir * input.speed;
    let position = state.position + velocity * input.dt;
    let yaw = state.yaw + input.yaw_delta;
    KinematicState {
        position,
        velocity,
        yaw,
    }
}
