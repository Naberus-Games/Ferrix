//! Compact deterministic binary snapshot and delta codec.
//!
//! Entities are keyed by stable [`SceneId`] in ascending order so identical world states always
//! serialize to identical byte streams. Transforms are compressed with quantized coordinates
//! (plus zigzag-varint position deltas relative to acknowledged baselines) and Smallest-Three
//! 32-bit quaternions.

use crate::component::{ClientId, NetAuthority, Replicated, ReplicationChannel};
use crate::error::{NetError, Tick};
use ferrix_core::prelude::{Quat, SceneId, Transform, Vec3, World};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Magic header identifying a `ferrix_net` binary snapshot/delta payload.
pub const WIRE_MAGIC: [u8; 4] = *b"FNET";
/// Wire format protocol version.
pub const WIRE_VERSION: u8 = 1;

/// Safety cap on entities in a single decoded delta packet.
pub const MAX_ENTITIES_PER_PACKET: usize = 65_536;
/// Safety cap on custom component tags per entity.
pub const MAX_CUSTOM_TAGS_PER_ENTITY: usize = 256;
/// Safety cap on a single custom component payload in bytes.
pub const MAX_CUSTOM_PAYLOAD_BYTES: usize = 65_536;

const INV_SQRT2: f32 = std::f32::consts::FRAC_1_SQRT_2;
const SCALE_10BIT: f32 = 511.0 / INV_SQRT2;

/// Bitmask indicating which fields changed in an [`EntityDelta`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FieldMask(u8);

impl FieldMask {
    /// Empty mask (no fields modified).
    pub const NONE: Self = Self(0);
    /// Translation field is present.
    pub const TRANSLATION: Self = Self(1 << 0);
    /// Rotation field (Smallest-Three `u32`) is present.
    pub const ROTATION: Self = Self(1 << 1);
    /// Scale field is present (omitted on spawns when equal to `Vec3::ONE`).
    pub const SCALE: Self = Self(1 << 2);
    /// Velocity field is present.
    pub const VELOCITY: Self = Self(1 << 3);
    /// [`Replicated`] metadata field is present.
    pub const REPLICATED: Self = Self(1 << 4);
    /// Custom component payload delta is present.
    pub const CUSTOM: Self = Self(1 << 5);
    /// When set alongside `TRANSLATION`, translation is stored as a signed delta from baseline.
    pub const RELATIVE_TRANSLATION: Self = Self(1 << 6);

    /// Construct from raw byte bits.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    /// Return the raw bitmask byte.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Check whether all bits in `flag` are set.
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    /// Return a new mask with `flag` bits set.
    #[must_use]
    pub const fn with(self, flag: Self) -> Self {
        Self(self.0 | flag.0)
    }

    /// True if no dirty field bits are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Quantization precision settings shared between server and client codecs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuantizationConfig {
    /// World-unit step per quantized position increment (default `0.001` = 1 mm).
    pub position_precision: f32,
    /// Step per quantized scale increment (default `0.001`).
    pub scale_precision: f32,
    /// Step per quantized velocity increment (default `0.001`).
    pub velocity_precision: f32,
}

impl Default for QuantizationConfig {
    fn default() -> Self {
        Self {
            position_precision: 0.001,
            scale_precision: 0.001,
            velocity_precision: 0.001,
        }
    }
}

impl QuantizationConfig {
    /// Validate that all precision values are finite and strictly positive.
    ///
    /// # Errors
    /// Returns [`NetError::InvalidConfig`] if any precision is non-finite or `<= 0.0`.
    pub fn validate(&self) -> Result<(), NetError> {
        if !self.position_precision.is_finite() || self.position_precision <= 0.0 {
            return Err(NetError::InvalidConfig("position_precision must be > 0"));
        }
        if !self.scale_precision.is_finite() || self.scale_precision <= 0.0 {
            return Err(NetError::InvalidConfig("scale_precision must be > 0"));
        }
        if !self.velocity_precision.is_finite() || self.velocity_precision <= 0.0 {
            return Err(NetError::InvalidConfig("velocity_precision must be > 0"));
        }
        Ok(())
    }
}

/// Encode a unit quaternion using the Smallest-Three 32-bit format:
/// 2-bit index of the largest-magnitude component + three 10-bit signed components.
///
/// Because the omitted largest component is normalized to positive sign, `q` and `-q`
/// produce the exact same `u32`, making equality checks canonical for delta encoding.
///
/// # Errors
/// Returns [`NetError::NonFiniteValue`] if `q` contains NaN/infinity or is near-zero length.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn encode_smallest_three(q: Quat) -> Result<u32, NetError> {
    if !q.is_finite() || q.length_squared() <= 1e-12 {
        return Err(NetError::NonFiniteValue("quaternion"));
    }
    let q = q.normalize();
    let arr = [q.x, q.y, q.z, q.w];
    let mut largest = 0usize;
    let mut max_abs = arr[0].abs();
    for (i, &v) in arr.iter().enumerate().skip(1) {
        if v.abs() > max_abs {
            max_abs = v.abs();
            largest = i;
        }
    }
    let sign = if arr[largest] < 0.0 { -1.0 } else { 1.0 };
    let mut packed = (largest as u32) << 30;
    let mut shift = 20u32;
    for (i, &v) in arr.iter().enumerate() {
        if i == largest {
            continue;
        }
        let s = (v * sign).clamp(-INV_SQRT2, INV_SQRT2);
        let q10 = ((s * SCALE_10BIT).round() as i32).clamp(-511, 511);
        let u10 = (q10 + 511) as u32;
        packed |= (u10 & 0x3ff) << shift;
        shift = shift.saturating_sub(10);
    }
    Ok(packed)
}

/// Decode a Smallest-Three 32-bit packed quaternion back to a unit [`Quat`].
#[must_use]
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub fn decode_smallest_three(packed: u32) -> Quat {
    let largest = ((packed >> 30) & 0x3) as usize;
    let mut c = [0.0f32; 4];
    let mut sum_sq = 0.0f32;
    let mut shift = 20u32;
    for (i, slot) in c.iter_mut().enumerate() {
        if i == largest {
            continue;
        }
        let u10 = ((packed >> shift) & 0x3ff) as u16;
        let val = (f32::from(u10) - 511.0) / SCALE_10BIT;
        *slot = val;
        sum_sq += val * val;
        shift = shift.saturating_sub(10);
    }
    c[largest] = (1.0 - sum_sq).max(0.0).sqrt();
    Quat::from_xyzw(c[0], c[1], c[2], c[3]).normalize()
}

/// Quantize a finite `Vec3` into signed 32-bit grid units.
///
/// # Errors
/// Returns [`NetError::NonFiniteValue`] for non-finite coordinates or [`NetError::LimitExceeded`]
/// if the quantized value overflows `i32`.
#[allow(clippy::cast_possible_truncation)]
pub fn quantize_vec3(v: Vec3, precision: f32) -> Result<[i32; 3], NetError> {
    if !v.is_finite() {
        return Err(NetError::NonFiniteValue("vec3"));
    }
    if !precision.is_finite() || precision <= 0.0 {
        return Err(NetError::InvalidConfig(
            "quantization precision must be > 0",
        ));
    }
    let inv = 1.0 / f64::from(precision);
    let mut out = [0i32; 3];
    for (slot, coord) in out.iter_mut().zip([v.x, v.y, v.z]) {
        let scaled = (f64::from(coord) * inv).round();
        if scaled < f64::from(i32::MIN) || scaled > f64::from(i32::MAX) {
            return Err(NetError::LimitExceeded("quantized vec3 overflow"));
        }
        *slot = scaled as i32;
    }
    Ok(out)
}

/// Dequantize signed 32-bit grid units back to a `Vec3`.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn dequantize_vec3(q: [i32; 3], precision: f32) -> Vec3 {
    let p = f64::from(precision);
    Vec3::new(
        (f64::from(q[0]) * p) as f32,
        (f64::from(q[1]) * p) as f32,
        (f64::from(q[2]) * p) as f32,
    )
}

/// Full replicated state for a single entity at a given [`Tick`].
#[derive(Clone, Debug, PartialEq)]
pub struct EntityState {
    pub id: SceneId,
    pub transform: Transform,
    pub velocity: Option<Vec3>,
    pub replicated: Replicated,
    /// Arbitrary deterministic game-defined replicated payloads keyed by stable component tag.
    pub custom: BTreeMap<u16, Vec<u8>>,
}

impl EntityState {
    /// Create a new replicated entity state with default identity scale and no velocity/custom data.
    #[must_use]
    pub fn new(id: SceneId, transform: Transform, replicated: Replicated) -> Self {
        Self {
            id,
            transform,
            velocity: None,
            replicated,
            custom: BTreeMap::new(),
        }
    }

    /// Attach a linear velocity vector.
    #[must_use]
    pub fn with_velocity(mut self, velocity: Vec3) -> Self {
        self.velocity = Some(velocity);
        self
    }

    /// Insert a custom replicated component payload under `tag`.
    #[must_use]
    pub fn with_custom(mut self, tag: u16, bytes: Vec<u8>) -> Self {
        self.custom.insert(tag, bytes);
        self
    }

    /// Validate that transform, velocity, and replicated settings are finite.
    ///
    /// # Errors
    /// Returns [`NetError`] if any field is non-finite or exceeds limits.
    pub fn validate(&self) -> Result<(), NetError> {
        if !self.transform.translation.is_finite()
            || !self.transform.scale.is_finite()
            || !self.transform.rotation.is_finite()
            || self.transform.rotation.length_squared() <= 1e-12
        {
            return Err(NetError::NonFiniteValue("transform"));
        }
        if let Some(vel) = self.velocity {
            if !vel.is_finite() {
                return Err(NetError::NonFiniteValue("velocity"));
            }
        }
        self.replicated.validate()?;
        if self.custom.len() > MAX_CUSTOM_TAGS_PER_ENTITY {
            return Err(NetError::LimitExceeded("custom component tag count"));
        }
        for payload in self.custom.values() {
            if payload.len() > MAX_CUSTOM_PAYLOAD_BYTES {
                return Err(NetError::LimitExceeded("custom component payload size"));
            }
        }
        Ok(())
    }
}

/// Complete deterministic snapshot of replicated entities at a specific [`Tick`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorldSnapshot {
    pub tick: Tick,
    pub entities: BTreeMap<SceneId, EntityState>,
}

impl WorldSnapshot {
    /// Construct an empty snapshot at `tick`.
    #[must_use]
    pub fn new(tick: Tick) -> Self {
        Self {
            tick,
            entities: BTreeMap::new(),
        }
    }

    /// Insert or replace an entity state in the snapshot.
    pub fn insert(&mut self, state: EntityState) {
        self.entities.insert(state.id, state);
    }

    /// Capture all entities carrying `(SceneId, Transform, Replicated)` from a [`World`].
    ///
    /// # Errors
    /// Returns [`NetError::DuplicateSceneId`] if two entities share a [`SceneId`], or validation
    /// errors if any replicated entity has non-finite data.
    pub fn from_world(tick: Tick, world: &World) -> Result<Self, NetError> {
        let mut snap = Self::new(tick);
        for (entity, &id) in world.query::<SceneId>() {
            let Some(&replicated) = world.get::<Replicated>(entity) else {
                continue;
            };
            let transform = world
                .get::<Transform>(entity)
                .copied()
                .unwrap_or(Transform::IDENTITY);
            let state = EntityState::new(id, transform, replicated);
            state.validate()?;
            if snap.entities.insert(id, state).is_some() {
                return Err(NetError::DuplicateSceneId(id));
            }
        }
        Ok(snap)
    }

    /// Synchronize a [`World`] to match this snapshot: spawns missing entities, updates existing
    /// transforms and [`Replicated`] components, and despawns replicated entities absent from the
    /// snapshot. Non-replicated entities in `world` are left untouched.
    pub fn apply_to_world(&self, world: &mut World) {
        let mut existing: BTreeMap<SceneId, ferrix_core::Entity> = BTreeMap::new();
        for (entity, &id) in world.query::<SceneId>() {
            if world.get::<Replicated>(entity).is_some() {
                existing.insert(id, entity);
            }
        }

        // Despawn replicated entities no longer present in the snapshot.
        let to_despawn: Vec<ferrix_core::Entity> = existing
            .iter()
            .filter(|(id, _)| !self.entities.contains_key(id))
            .map(|(_, &entity)| entity)
            .collect();
        for entity in to_despawn {
            world.despawn(entity);
        }

        // Spawn or update entities present in the snapshot in deterministic SceneId order.
        for (&id, state) in &self.entities {
            if let Some(&entity) = existing.get(&id) {
                world.insert(entity, state.transform);
                world.insert(entity, state.replicated);
            } else {
                world.spawn((id, state.transform, state.replicated));
            }
        }
    }

    /// Compute a compact [`SnapshotDelta`] transforming `baseline` into `self`.
    ///
    /// Pass `baseline: None` to emit a full keyframe snapshot.
    ///
    /// # Errors
    /// Returns [`NetError`] if quantization config or any entity value is invalid.
    pub fn diff(
        &self,
        baseline: Option<&Self>,
        ack_input_seq: u64,
        config: QuantizationConfig,
    ) -> Result<SnapshotDelta, NetError> {
        config.validate()?;
        let mut spawns_and_updates = Vec::new();
        let mut despawns = Vec::new();

        if let Some(base) = baseline {
            for &id in base.entities.keys() {
                if !self.entities.contains_key(&id) {
                    despawns.push(id);
                }
            }
        }

        let unit_scale_q = quantize_vec3(Vec3::ONE, config.scale_precision)?;

        for (&id, cur) in &self.entities {
            cur.validate()?;
            let prev = baseline.and_then(|b| b.entities.get(&id));
            let delta = diff_entity(cur, prev, unit_scale_q, config)?;
            if !delta.mask.is_empty() {
                spawns_and_updates.push(delta);
            }
        }

        Ok(SnapshotDelta {
            tick: self.tick,
            baseline_tick: baseline.map(|b| b.tick),
            ack_input_seq,
            spawns_and_updates,
            despawns,
        })
    }

    /// Apply a [`SnapshotDelta`] to `self` (as the baseline) and produce the resulting snapshot.
    ///
    /// When `delta.baseline_tick` is `None`, `self` is ignored and a fresh snapshot is built from
    /// the keyframe delta.
    ///
    /// # Errors
    /// Returns [`NetError::BaselineMismatch`] if `delta.baseline_tick` is `Some(t)` with `t != self.tick`.
    pub fn apply_delta(
        &self,
        delta: &SnapshotDelta,
        config: QuantizationConfig,
    ) -> Result<Self, NetError> {
        config.validate()?;
        let mut next = if let Some(expected) = delta.baseline_tick {
            if expected != self.tick {
                return Err(NetError::BaselineMismatch {
                    expected: Some(expected),
                    actual: self.tick,
                });
            }
            self.clone()
        } else {
            Self::new(delta.tick)
        };
        next.tick = delta.tick;

        for id in &delta.despawns {
            next.entities.remove(id);
        }

        for ent_delta in &delta.spawns_and_updates {
            let entry = next.entities.entry(ent_delta.id).or_insert_with(|| {
                EntityState::new(ent_delta.id, Transform::IDENTITY, Replicated::default())
            });

            if let Some(pos) = ent_delta.translation {
                let abs_q = match pos {
                    QuantizedPosition::Absolute(q) => q,
                    QuantizedPosition::Relative(dq) => {
                        let base_q =
                            quantize_vec3(entry.transform.translation, config.position_precision)?;
                        let mut summed = [0i32; 3];
                        for i in 0..3 {
                            let s = i64::from(base_q[i]) + i64::from(dq[i]);
                            if s < i64::from(i32::MIN) || s > i64::from(i32::MAX) {
                                return Err(NetError::LimitExceeded(
                                    "relative translation overflow",
                                ));
                            }
                            #[allow(clippy::cast_possible_truncation)]
                            {
                                summed[i] = s as i32;
                            }
                        }
                        summed
                    }
                };
                entry.transform.translation = dequantize_vec3(abs_q, config.position_precision);
            }

            if let Some(rot_packed) = ent_delta.rotation {
                entry.transform.rotation = decode_smallest_three(rot_packed);
            }

            if let Some(scale_q) = ent_delta.scale {
                entry.transform.scale = dequantize_vec3(scale_q, config.scale_precision);
            }

            if let Some(vel_opt) = ent_delta.velocity {
                entry.velocity = vel_opt.map(|q| dequantize_vec3(q, config.velocity_precision));
            }

            if let Some(rep) = ent_delta.replicated {
                rep.validate()?;
                entry.replicated = rep;
            }

            if let Some(custom) = &ent_delta.custom {
                for tag in &custom.removals {
                    entry.custom.remove(tag);
                }
                for (&tag, bytes) in &custom.upserts {
                    entry.custom.insert(tag, bytes.clone());
                }
            }
        }

        Ok(next)
    }

    /// Return a deterministic SHA-256 digest of the canonical quantized snapshot bytes.
    ///
    /// # Errors
    /// Returns [`NetError`] if encoding fails.
    pub fn digest(&self, config: QuantizationConfig) -> Result<[u8; 32], NetError> {
        let delta = self.diff(None, 0, config)?;
        let mut buf = Vec::new();
        encode_delta(&delta, &mut buf)?;
        let hash = Sha256::digest(&buf);
        let mut out = [0u8; 32];
        out.copy_from_slice(&hash);
        Ok(out)
    }
}

/// Translation payload inside an [`EntityDelta`]: either absolute quantized coordinates or a
/// compact delta relative to the baseline's quantized position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantizedPosition {
    Absolute([i32; 3]),
    Relative([i32; 3]),
}

/// Custom component delta for a single entity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CustomDelta {
    pub upserts: BTreeMap<u16, Vec<u8>>,
    pub removals: Vec<u16>,
}

/// Per-entity dirty fields inside a [`SnapshotDelta`].
#[derive(Clone, Debug, PartialEq)]
pub struct EntityDelta {
    pub id: SceneId,
    pub mask: FieldMask,
    pub translation: Option<QuantizedPosition>,
    pub rotation: Option<u32>,
    pub scale: Option<[i32; 3]>,
    pub velocity: Option<Option<[i32; 3]>>,
    pub replicated: Option<Replicated>,
    pub custom: Option<CustomDelta>,
}

/// Wire-serializable snapshot or delta packet.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotDelta {
    pub tick: Tick,
    pub baseline_tick: Option<Tick>,
    pub ack_input_seq: u64,
    pub spawns_and_updates: Vec<EntityDelta>,
    pub despawns: Vec<SceneId>,
}

impl SnapshotDelta {
    /// Returns `true` if this is a full keyframe snapshot (`baseline_tick == None`).
    #[must_use]
    pub const fn is_keyframe(&self) -> bool {
        self.baseline_tick.is_none()
    }
}

fn diff_entity(
    cur: &EntityState,
    prev: Option<&EntityState>,
    unit_scale_q: [i32; 3],
    config: QuantizationConfig,
) -> Result<EntityDelta, NetError> {
    if let Some(prev) = prev {
        diff_entity_against_baseline(cur, prev, config)
    } else {
        diff_entity_spawn(cur, unit_scale_q, config)
    }
}

fn diff_entity_against_baseline(
    cur: &EntityState,
    prev: &EntityState,
    config: QuantizationConfig,
) -> Result<EntityDelta, NetError> {
    let cur_pos = quantize_vec3(cur.transform.translation, config.position_precision)?;
    let prev_pos = quantize_vec3(prev.transform.translation, config.position_precision)?;
    let cur_rot = encode_smallest_three(cur.transform.rotation)?;
    let prev_rot = encode_smallest_three(prev.transform.rotation)?;
    let cur_scale = quantize_vec3(cur.transform.scale, config.scale_precision)?;
    let prev_scale = quantize_vec3(prev.transform.scale, config.scale_precision)?;
    let cur_vel = match cur.velocity {
        Some(v) => Some(quantize_vec3(v, config.velocity_precision)?),
        None => None,
    };
    let prev_vel = match prev.velocity {
        Some(v) => Some(quantize_vec3(v, config.velocity_precision)?),
        None => None,
    };

    let mut mask = FieldMask::NONE;
    let mut translation = None;
    if cur_pos != prev_pos {
        let dx = i32::try_from(i64::from(cur_pos[0]) - i64::from(prev_pos[0]));
        let dy = i32::try_from(i64::from(cur_pos[1]) - i64::from(prev_pos[1]));
        let dz = i32::try_from(i64::from(cur_pos[2]) - i64::from(prev_pos[2]));
        if let (Ok(dx), Ok(dy), Ok(dz)) = (dx, dy, dz) {
            mask = mask
                .with(FieldMask::TRANSLATION)
                .with(FieldMask::RELATIVE_TRANSLATION);
            translation = Some(QuantizedPosition::Relative([dx, dy, dz]));
        } else {
            mask = mask.with(FieldMask::TRANSLATION);
            translation = Some(QuantizedPosition::Absolute(cur_pos));
        }
    }

    let rotation = if cur_rot == prev_rot {
        None
    } else {
        mask = mask.with(FieldMask::ROTATION);
        Some(cur_rot)
    };

    let scale = if cur_scale == prev_scale {
        None
    } else {
        mask = mask.with(FieldMask::SCALE);
        Some(cur_scale)
    };

    let velocity = if cur_vel == prev_vel {
        None
    } else {
        mask = mask.with(FieldMask::VELOCITY);
        Some(cur_vel)
    };

    let replicated = if cur.replicated.wire_eq(&prev.replicated) {
        None
    } else {
        mask = mask.with(FieldMask::REPLICATED);
        Some(cur.replicated)
    };

    let mut cdelta = CustomDelta::default();
    for (&tag, bytes) in &cur.custom {
        let unchanged = prev.custom.get(&tag).is_some_and(|old| old == bytes);
        if !unchanged {
            cdelta.upserts.insert(tag, bytes.clone());
        }
    }
    for &tag in prev.custom.keys() {
        if !cur.custom.contains_key(&tag) {
            cdelta.removals.push(tag);
        }
    }
    let custom = if cdelta.upserts.is_empty() && cdelta.removals.is_empty() {
        None
    } else {
        mask = mask.with(FieldMask::CUSTOM);
        Some(cdelta)
    };

    Ok(EntityDelta {
        id: cur.id,
        mask,
        translation,
        rotation,
        scale,
        velocity,
        replicated,
        custom,
    })
}

fn diff_entity_spawn(
    cur: &EntityState,
    unit_scale_q: [i32; 3],
    config: QuantizationConfig,
) -> Result<EntityDelta, NetError> {
    let cur_pos = quantize_vec3(cur.transform.translation, config.position_precision)?;
    let cur_rot = encode_smallest_three(cur.transform.rotation)?;
    let cur_scale = quantize_vec3(cur.transform.scale, config.scale_precision)?;
    let cur_vel = match cur.velocity {
        Some(v) => Some(quantize_vec3(v, config.velocity_precision)?),
        None => None,
    };

    let mut mask = FieldMask::TRANSLATION.with(FieldMask::ROTATION);
    let scale = if cur_scale == unit_scale_q {
        None
    } else {
        mask = mask.with(FieldMask::SCALE);
        Some(cur_scale)
    };
    let velocity = if cur_vel.is_some() {
        mask = mask.with(FieldMask::VELOCITY);
        Some(cur_vel)
    } else {
        None
    };
    let replicated = if cur.replicated.wire_eq(&Replicated::default()) {
        None
    } else {
        mask = mask.with(FieldMask::REPLICATED);
        Some(cur.replicated)
    };
    let custom = if cur.custom.is_empty() {
        None
    } else {
        mask = mask.with(FieldMask::CUSTOM);
        Some(CustomDelta {
            upserts: cur.custom.clone(),
            removals: Vec::new(),
        })
    };

    Ok(EntityDelta {
        id: cur.id,
        mask,
        translation: Some(QuantizedPosition::Absolute(cur_pos)),
        rotation: Some(cur_rot),
        scale,
        velocity,
        replicated,
        custom,
    })
}

/// Encode a [`SnapshotDelta`] into a reusable byte buffer `out` (clears `out` first).
///
/// # Errors
/// Returns [`NetError`] if any entity count or payload exceeds wire limits.
pub fn encode_delta(delta: &SnapshotDelta, out: &mut Vec<u8>) -> Result<(), NetError> {
    if delta.spawns_and_updates.len() > MAX_ENTITIES_PER_PACKET
        || delta.despawns.len() > MAX_ENTITIES_PER_PACKET
    {
        return Err(NetError::LimitExceeded("entity count per packet"));
    }

    out.clear();
    out.extend_from_slice(&WIRE_MAGIC);
    out.push(WIRE_VERSION);

    let header_flags = u8::from(delta.baseline_tick.is_some());
    out.push(header_flags);
    write_var_u64(delta.tick.get(), out);
    if let Some(base) = delta.baseline_tick {
        write_var_u64(base.get(), out);
    }
    write_var_u64(delta.ack_input_seq, out);

    write_var_u64(delta.despawns.len() as u64, out);
    for id in &delta.despawns {
        write_var_u64(id.0, out);
    }

    write_var_u64(delta.spawns_and_updates.len() as u64, out);
    for ent in &delta.spawns_and_updates {
        encode_entity_delta(ent, out)?;
    }

    Ok(())
}

fn encode_entity_delta(ent: &EntityDelta, out: &mut Vec<u8>) -> Result<(), NetError> {
    write_var_u64(ent.id.0, out);
    out.push(ent.mask.bits());

    if ent.mask.contains(FieldMask::TRANSLATION) {
        let pos = ent
            .translation
            .ok_or(NetError::InvalidConfig("missing translation for mask"))?;
        let coords = match pos {
            QuantizedPosition::Absolute(q) | QuantizedPosition::Relative(q) => q,
        };
        for c in coords {
            write_var_i32(c, out);
        }
    }

    if ent.mask.contains(FieldMask::ROTATION) {
        let rot = ent
            .rotation
            .ok_or(NetError::InvalidConfig("missing rotation for mask"))?;
        out.extend_from_slice(&rot.to_le_bytes());
    }

    if ent.mask.contains(FieldMask::SCALE) {
        let sc = ent
            .scale
            .ok_or(NetError::InvalidConfig("missing scale for mask"))?;
        for c in sc {
            write_var_i32(c, out);
        }
    }

    if ent.mask.contains(FieldMask::VELOCITY) {
        let vel = ent
            .velocity
            .ok_or(NetError::InvalidConfig("missing velocity for mask"))?;
        match vel {
            None => out.push(0),
            Some(v) => {
                out.push(1);
                for c in v {
                    write_var_i32(c, out);
                }
            }
        }
    }

    if ent.mask.contains(FieldMask::REPLICATED) {
        let rep = ent
            .replicated
            .ok_or(NetError::InvalidConfig("missing replicated for mask"))?;
        rep.validate()?;
        encode_replicated(rep, out);
    }

    if ent.mask.contains(FieldMask::CUSTOM) {
        let custom = ent
            .custom
            .as_ref()
            .ok_or(NetError::InvalidConfig("missing custom delta for mask"))?;
        if custom.upserts.len() > MAX_CUSTOM_TAGS_PER_ENTITY
            || custom.removals.len() > MAX_CUSTOM_TAGS_PER_ENTITY
        {
            return Err(NetError::LimitExceeded("custom tag count"));
        }
        write_var_u64(custom.upserts.len() as u64, out);
        for (&tag, payload) in &custom.upserts {
            if payload.len() > MAX_CUSTOM_PAYLOAD_BYTES {
                return Err(NetError::LimitExceeded("custom payload size"));
            }
            out.extend_from_slice(&tag.to_le_bytes());
            write_var_u64(payload.len() as u64, out);
            out.extend_from_slice(payload);
        }
        write_var_u64(custom.removals.len() as u64, out);
        for &tag in &custom.removals {
            out.extend_from_slice(&tag.to_le_bytes());
        }
    }

    Ok(())
}

/// Decode a binary [`SnapshotDelta`] produced by [`encode_delta`].
///
/// # Errors
/// Returns [`NetError`] on malformed headers, unsupported versions, truncated inputs, or limit
/// violations.
pub fn decode_delta(bytes: &[u8]) -> Result<SnapshotDelta, NetError> {
    let mut r = Reader::new(bytes);
    let magic = r.read_array::<4>()?;
    if magic != WIRE_MAGIC {
        return Err(NetError::InvalidHeader);
    }
    let version = r.read_u8()?;
    if version != WIRE_VERSION {
        return Err(NetError::UnsupportedVersion(version));
    }

    let header_flags = r.read_u8()?;
    let has_baseline = (header_flags & 1) != 0;
    let tick = Tick(r.read_var_u64()?);
    let baseline_tick = if has_baseline {
        Some(Tick(r.read_var_u64()?))
    } else {
        None
    };
    let ack_input_seq = r.read_var_u64()?;

    let despawn_count =
        usize::try_from(r.read_var_u64()?).map_err(|_| NetError::LimitExceeded("despawn count"))?;
    if despawn_count > MAX_ENTITIES_PER_PACKET {
        return Err(NetError::LimitExceeded("despawn count"));
    }
    let mut despawns = Vec::with_capacity(despawn_count);
    for _ in 0..despawn_count {
        despawns.push(SceneId(r.read_var_u64()?));
    }

    let update_count =
        usize::try_from(r.read_var_u64()?).map_err(|_| NetError::LimitExceeded("update count"))?;
    if update_count > MAX_ENTITIES_PER_PACKET {
        return Err(NetError::LimitExceeded("update count"));
    }
    let mut spawns_and_updates = Vec::with_capacity(update_count);
    for _ in 0..update_count {
        spawns_and_updates.push(decode_entity_delta(&mut r)?);
    }

    Ok(SnapshotDelta {
        tick,
        baseline_tick,
        ack_input_seq,
        spawns_and_updates,
        despawns,
    })
}

fn decode_entity_delta(r: &mut Reader<'_>) -> Result<EntityDelta, NetError> {
    let id = SceneId(r.read_var_u64()?);
    let mask = FieldMask::from_bits(r.read_u8()?);

    let translation = if mask.contains(FieldMask::TRANSLATION) {
        let coords = [r.read_var_i32()?, r.read_var_i32()?, r.read_var_i32()?];
        if mask.contains(FieldMask::RELATIVE_TRANSLATION) {
            Some(QuantizedPosition::Relative(coords))
        } else {
            Some(QuantizedPosition::Absolute(coords))
        }
    } else {
        None
    };

    let rotation = if mask.contains(FieldMask::ROTATION) {
        Some(u32::from_le_bytes(r.read_array::<4>()?))
    } else {
        None
    };

    let scale = if mask.contains(FieldMask::SCALE) {
        Some([r.read_var_i32()?, r.read_var_i32()?, r.read_var_i32()?])
    } else {
        None
    };

    let velocity = if mask.contains(FieldMask::VELOCITY) {
        let present = r.read_u8()?;
        match present {
            0 => Some(None),
            1 => Some(Some([
                r.read_var_i32()?,
                r.read_var_i32()?,
                r.read_var_i32()?,
            ])),
            other => return Err(NetError::InvalidTag("velocity_presence", other)),
        }
    } else {
        None
    };

    let replicated = if mask.contains(FieldMask::REPLICATED) {
        Some(decode_replicated(r)?)
    } else {
        None
    };

    let custom = if mask.contains(FieldMask::CUSTOM) {
        let upsert_count = usize::try_from(r.read_var_u64()?)
            .map_err(|_| NetError::LimitExceeded("custom upsert count"))?;
        if upsert_count > MAX_CUSTOM_TAGS_PER_ENTITY {
            return Err(NetError::LimitExceeded("custom upsert count"));
        }
        let mut upserts = BTreeMap::new();
        for _ in 0..upsert_count {
            let tag = u16::from_le_bytes(r.read_array::<2>()?);
            let len = usize::try_from(r.read_var_u64()?)
                .map_err(|_| NetError::LimitExceeded("custom payload size"))?;
            if len > MAX_CUSTOM_PAYLOAD_BYTES {
                return Err(NetError::LimitExceeded("custom payload size"));
            }
            let payload = r.read_slice(len)?.to_vec();
            upserts.insert(tag, payload);
        }
        let removal_count = usize::try_from(r.read_var_u64()?)
            .map_err(|_| NetError::LimitExceeded("custom removal count"))?;
        if removal_count > MAX_CUSTOM_TAGS_PER_ENTITY {
            return Err(NetError::LimitExceeded("custom removal count"));
        }
        let mut removals = Vec::with_capacity(removal_count);
        for _ in 0..removal_count {
            removals.push(u16::from_le_bytes(r.read_array::<2>()?));
        }
        Some(CustomDelta { upserts, removals })
    } else {
        None
    };

    Ok(EntityDelta {
        id,
        mask,
        translation,
        rotation,
        scale,
        velocity,
        replicated,
        custom,
    })
}

fn encode_replicated(rep: Replicated, out: &mut Vec<u8>) {
    let mut flags = (rep.authority.to_tag() & 0x3) | ((rep.channel.to_tag() & 0x3) << 2);
    if rep.owner.is_some() {
        flags |= 1 << 4;
    }
    if rep.always_relevant {
        flags |= 1 << 5;
    }
    if rep.relevance_radius.is_some() {
        flags |= 1 << 6;
    }
    out.push(flags);
    out.push(rep.priority);
    if let Some(owner) = rep.owner {
        write_var_u64(owner.0, out);
    }
    if let Some(radius) = rep.relevance_radius {
        out.extend_from_slice(&radius.to_le_bytes());
    }
}

fn decode_replicated(r: &mut Reader<'_>) -> Result<Replicated, NetError> {
    let flags = r.read_u8()?;
    let authority = NetAuthority::from_tag(flags & 0x3)?;
    let channel = ReplicationChannel::from_tag((flags >> 2) & 0x3)?;
    let has_owner = (flags & (1 << 4)) != 0;
    let always_relevant = (flags & (1 << 5)) != 0;
    let has_radius = (flags & (1 << 6)) != 0;
    let priority = r.read_u8()?;
    let owner = if has_owner {
        Some(ClientId(r.read_var_u64()?))
    } else {
        None
    };
    let relevance_radius = if has_radius {
        Some(f32::from_le_bytes(r.read_array::<4>()?))
    } else {
        None
    };
    let rep = Replicated {
        authority,
        channel,
        priority,
        owner,
        always_relevant,
        relevance_radius,
    };
    rep.validate()?;
    Ok(rep)
}

#[allow(clippy::cast_possible_truncation)]
pub(crate) fn write_var_u64(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

#[allow(clippy::cast_sign_loss)]
fn write_var_i32(value: i32, out: &mut Vec<u8>) {
    let zigzag = ((value << 1) ^ (value >> 31)) as u32;
    write_var_u64(u64::from(zigzag), out);
}

pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8, NetError> {
        let &b = self.bytes.get(self.pos).ok_or(NetError::UnexpectedEof)?;
        self.pos += 1;
        Ok(b)
    }

    pub(crate) fn read_slice(&mut self, len: usize) -> Result<&'a [u8], NetError> {
        let end = self.pos.checked_add(len).ok_or(NetError::UnexpectedEof)?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(NetError::UnexpectedEof)?;
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn read_array<const N: usize>(&mut self) -> Result<[u8; N], NetError> {
        let slice = self.read_slice(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    pub(crate) fn read_var_u64(&mut self) -> Result<u64, NetError> {
        let mut value = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = self.read_u8()?;
            let low = u64::from(byte & 0x7f);
            if shift == 63 && low > 1 {
                return Err(NetError::InvalidVarint);
            }
            value |= low << shift;
            if (byte & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
        }
        Err(NetError::InvalidVarint)
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    fn read_var_i32(&mut self) -> Result<i32, NetError> {
        let raw = self.read_var_u64()?;
        let zigzag = u32::try_from(raw).map_err(|_| NetError::InvalidVarint)?;
        let decoded = ((zigzag >> 1) as i32) ^ -((zigzag & 1) as i32);
        Ok(decoded)
    }
}
