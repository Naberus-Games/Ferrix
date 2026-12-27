//! Keyframe animation timeline and cutscene sequencer for Ferrix.
//!
//! Headless, deterministic, and RON-serializable so clips can be authored via
//! `ferrix` CLI, `ferrix_mcp`, or Blender, saved inside scene files, and played
//! on the 120 Hz fixed clock in Play Mode.

pub mod curves;
pub mod ik;
pub mod sequencer;

pub use curves::{
    CurveSamplePoint, CurveSampleSeries, EasingPreset, TrackKeyRef, TrackOverlayFlags,
    apply_clip_filtered, apply_easing_preset, apply_easing_to_track, compute_overlay_value_bounds,
    evaluate_overlay_curves, evaluate_tracks_at, is_track_shown, offset_keyframes,
    resolve_visible_tracks, sample_track_channel, scale_keyframe_values, track_channel_count,
};

use ferrix_core::prelude::{Entity, Quat, SceneId, SceneRegistry, Transform, Vec3, World};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Component key for [`AnimationPlayer`] in [`SceneRegistry`].
pub const ANIM_PLAYER_KEY: &str = "ferrix.anim";

/// Interpolation curve between consecutive keyframes.
#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize)]
pub enum Easing {
    Step,
    #[default]
    Linear,
    EaseInOut,
    /// Cubic Bézier curve from `(0, 0)` to `(1, 1)` with normalized control points
    /// `out_tangent` (P1) and `in_tangent` (P2).
    Bezier {
        out_tangent: [f32; 2],
        in_tangent: [f32; 2],
    },
}

fn cubic_bezier_coord(p1: f32, p2: f32, u: f32) -> f32 {
    let inv = 1.0 - u;
    3.0 * inv * inv * u * p1 + 3.0 * inv * u * u * p2 + u * u * u
}

fn cubic_bezier_deriv(p1: f32, p2: f32, u: f32) -> f32 {
    let inv = 1.0 - u;
    3.0 * inv * inv * p1 + 6.0 * inv * u * (p2 - p1) + 3.0 * u * u * (1.0 - p2)
}

/// Evaluate cubic Bézier Y at horizontal fraction `t` in `[0, 1]`.
#[must_use]
pub fn sample_cubic_bezier(out_tangent: [f32; 2], in_tangent: [f32; 2], t: f32) -> f32 {
    let x1 = out_tangent[0].clamp(0.0, 1.0);
    let y1 = out_tangent[1];
    let x2 = in_tangent[0].clamp(0.0, 1.0);
    let y2 = in_tangent[1];
    let t = t.clamp(0.0, 1.0);

    // Solve x(u) = t using Newton-Raphson with bisection safeguard.
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    let mut u = t;
    for _ in 0..8 {
        let x = cubic_bezier_coord(x1, x2, u);
        let err = x - t;
        if err.abs() < 1e-5 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let d = cubic_bezier_deriv(x1, x2, u);
        if d.abs() > 1e-5 {
            let next = u - err / d;
            if next > lo && next < hi {
                u = next;
                continue;
            }
        }
        u = f32::midpoint(lo, hi);
    }
    cubic_bezier_coord(y1, y2, u)
}

impl Easing {
    /// Construct an [`Easing`] from a built-in [`EasingPreset`].
    #[must_use]
    pub const fn from_preset(preset: EasingPreset) -> Self {
        preset.to_easing()
    }

    /// Return the matching built-in [`EasingPreset`], if any.
    #[must_use]
    pub fn matching_preset(self) -> Option<EasingPreset> {
        EasingPreset::from_easing(self)
    }

    /// Remap a normalized segment fraction `t` in `[0.0, 1.0]`.
    #[must_use]
    pub fn sample(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Step => 0.0,
            Self::Linear => t,
            Self::EaseInOut => t * t * (3.0 - 2.0 * t),
            Self::Bezier {
                out_tangent,
                in_tangent,
            } => sample_cubic_bezier(out_tangent, in_tangent, t),
        }
    }
}

/// Animatable property addressed by a [`Track`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TrackProperty {
    Translation,
    RotationEulerDeg,
    Scale,
    Emissive,
    LightIntensity,
}

impl TrackProperty {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Translation => "Pos",
            Self::RotationEulerDeg => "Rot",
            Self::Scale => "Scale",
            Self::Emissive => "Emissive",
            Self::LightIntensity => "Light",
        }
    }
}

/// Single keyframe sample at `time` seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    pub time: f32,
    pub value: [f32; 3],
    #[serde(default)]
    pub easing: Easing,
}

/// Ordered keyframe track targeting an entity by stable [`SceneId`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub target: SceneId,
    pub property: TrackProperty,
    pub keyframes: Vec<Keyframe>,
}

impl Track {
    /// Insert or replace a keyframe at `time` (within 1 ms tolerance), keeping keys sorted.
    pub fn upsert_keyframe(&mut self, key: Keyframe) {
        if let Some(existing) = self
            .keyframes
            .iter_mut()
            .find(|k| (k.time - key.time).abs() < 1e-3)
        {
            *existing = key;
        } else {
            self.keyframes.push(key);
            self.keyframes.sort_by(|a, b| a.time.total_cmp(&b.time));
        }
    }

    /// Remove any keyframe within `tolerance` seconds of `time`. Returns `true` if removed.
    pub fn remove_keyframe_near(&mut self, time: f32, tolerance: f32) -> bool {
        let before = self.keyframes.len();
        self.keyframes.retain(|k| (k.time - time).abs() > tolerance);
        self.keyframes.len() != before
    }

    /// Evaluate the track value at `time` seconds.
    #[must_use]
    pub fn evaluate(&self, time: f32) -> Option<[f32; 3]> {
        let first = self.keyframes.first()?;
        if self.keyframes.len() == 1 || time <= first.time {
            return Some(first.value);
        }
        let last = self.keyframes.last()?;
        if time >= last.time {
            return Some(last.value);
        }
        let idx = self
            .keyframes
            .partition_point(|k| k.time <= time)
            .saturating_sub(1);
        let a = self.keyframes[idx];
        let b = self.keyframes[idx + 1];
        let span = (b.time - a.time).max(1e-6);
        let alpha = a.easing.sample((time - a.time) / span);
        Some([
            a.value[0] + (b.value[0] - a.value[0]) * alpha,
            a.value[1] + (b.value[1] - a.value[1]) * alpha,
            a.value[2] + (b.value[2] - a.value[2]) * alpha,
        ])
    }
}

/// Multi-track animation or cutscene clip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnimationClip {
    pub name: String,
    pub duration: f32,
    pub looping: bool,
    pub tracks: Vec<Track>,
}

impl Default for AnimationClip {
    fn default() -> Self {
        Self {
            name: "Cutscene".into(),
            duration: 4.0,
            looping: true,
            tracks: Vec::new(),
        }
    }
}

impl AnimationClip {
    /// Wrap or clamp `time` according to clip `duration` and `looping`.
    #[must_use]
    pub fn normalize_time(&self, time: f32) -> f32 {
        let duration = self.duration.max(0.01);
        if self.looping {
            time.rem_euclid(duration)
        } else {
            time.clamp(0.0, duration)
        }
    }

    /// Capture an entity's [`Transform`] at `time` into Translation, Rotation, and Scale tracks.
    pub fn capture_transform(&mut self, target: SceneId, time: f32, transform: Transform) {
        let (rx, ry, rz) = transform.rotation.to_euler(glam::EulerRot::XYZ);
        let rot_deg = [rx.to_degrees(), ry.to_degrees(), rz.to_degrees()];
        self.upsert_key(
            target,
            TrackProperty::Translation,
            Keyframe {
                time,
                value: transform.translation.to_array(),
                easing: Easing::EaseInOut,
            },
        );
        self.upsert_key(
            target,
            TrackProperty::RotationEulerDeg,
            Keyframe {
                time,
                value: rot_deg,
                easing: Easing::EaseInOut,
            },
        );
        self.upsert_key(
            target,
            TrackProperty::Scale,
            Keyframe {
                time,
                value: transform.scale.to_array(),
                easing: Easing::Linear,
            },
        );
        if time > self.duration {
            self.duration = time;
        }
    }

    /// Upsert a single keyframe on `(target, property)`, creating the track if absent.
    pub fn upsert_key(&mut self, target: SceneId, property: TrackProperty, key: Keyframe) {
        if let Some(track) = self
            .tracks
            .iter_mut()
            .find(|t| t.target == target && t.property == property)
        {
            track.upsert_keyframe(key);
        } else {
            self.tracks.push(Track {
                target,
                property,
                keyframes: vec![key],
            });
            self.tracks.sort_by_key(|t| (t.target, t.property));
        }
    }
}

/// Component (`"ferrix.anim"`) driving a clip on the scene.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnimationPlayer {
    pub clip: AnimationClip,
    pub speed: f32,
    pub autoplay: bool,
    #[serde(default)]
    pub time: f32,
    #[serde(default)]
    pub playing: bool,
}

impl Default for AnimationPlayer {
    fn default() -> Self {
        Self {
            clip: AnimationClip::default(),
            speed: 1.0,
            autoplay: true,
            time: 0.0,
            playing: false,
        }
    }
}

impl AnimationPlayer {
    /// Advance playback by `dt` seconds. Returns the normalized sample time.
    pub fn advance(&mut self, dt: f32) -> f32 {
        if self.playing {
            let next = self.time + dt * self.speed;
            let duration = self.clip.duration.max(0.01);
            if self.clip.looping {
                self.time = next.rem_euclid(duration);
            } else if next >= duration {
                self.time = duration;
                self.playing = false;
            } else if next <= 0.0 {
                self.time = 0.0;
                self.playing = false;
            } else {
                self.time = next;
            }
        }
        self.clip.normalize_time(self.time)
    }
}

/// Non-transform scalar overrides produced when evaluating a clip.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackOverrides {
    pub emissive: Option<f32>,
    pub light_intensity: Option<f32>,
}

/// Register [`AnimationPlayer`] (`"ferrix.anim"`) in a [`SceneRegistry`].
///
/// # Errors
/// Returns a string error if registration fails.
pub fn register(registry: &mut SceneRegistry) -> Result<(), String> {
    registry
        .register::<AnimationPlayer>(ANIM_PLAYER_KEY)
        .map_err(|e| e.to_string())
}

/// Apply all tracks in `clip` at `time` to matching entities in `world`.
/// Returns per-entity non-transform overrides (emissive, light intensity).
pub fn apply_clip(
    world: &mut World,
    clip: &AnimationClip,
    time: f32,
) -> BTreeMap<SceneId, TrackOverrides> {
    let by_id: BTreeMap<SceneId, Entity> = world
        .query::<SceneId>()
        .map(|(entity, &id)| (id, entity))
        .collect();
    let sample_time = clip.normalize_time(time);
    let mut overrides: BTreeMap<SceneId, TrackOverrides> = BTreeMap::new();

    for track in &clip.tracks {
        let Some(value) = track.evaluate(sample_time) else {
            continue;
        };
        let Some(&entity) = by_id.get(&track.target) else {
            continue;
        };
        match track.property {
            TrackProperty::Translation => {
                if let Some(tf) = world.get_mut::<Transform>(entity) {
                    tf.translation = Vec3::from_array(value);
                }
            }
            TrackProperty::RotationEulerDeg => {
                if let Some(tf) = world.get_mut::<Transform>(entity) {
                    tf.rotation = Quat::from_euler(
                        glam::EulerRot::XYZ,
                        value[0].to_radians(),
                        value[1].to_radians(),
                        value[2].to_radians(),
                    )
                    .normalize();
                }
            }
            TrackProperty::Scale => {
                if let Some(tf) = world.get_mut::<Transform>(entity) {
                    tf.scale = Vec3::from_array(value).max(Vec3::splat(0.01));
                }
            }
            TrackProperty::Emissive => {
                overrides.entry(track.target).or_default().emissive = Some(value[0].max(0.0));
            }
            TrackProperty::LightIntensity => {
                overrides.entry(track.target).or_default().light_intensity =
                    Some(value[0].max(0.0));
            }
        }
    }
    overrides
}

/// Advance all playing [`AnimationPlayer`] components in deterministic [`SceneId`] order
/// and apply their clips to `world`.
pub fn step_world(world: &mut World, dt: f32) -> BTreeMap<SceneId, TrackOverrides> {
    let mut players: Vec<(SceneId, Entity)> = world
        .query::<AnimationPlayer>()
        .filter_map(|(entity, _)| Some((*world.get::<SceneId>(entity)?, entity)))
        .collect();
    players.sort_unstable_by_key(|(id, _)| *id);

    let mut active = Vec::new();
    for (_, entity) in players {
        if let Some(player) = world.get_mut::<AnimationPlayer>(entity) {
            if player.playing {
                let sample = player.advance(dt);
                active.push((player.clip.clone(), sample));
            }
        }
    }
    let mut combined: BTreeMap<SceneId, TrackOverrides> = BTreeMap::new();
    for (clip, sample) in active {
        for (id, ov) in apply_clip(world, &clip, sample) {
            let entry = combined.entry(id).or_default();
            if ov.emissive.is_some() {
                entry.emissive = ov.emissive;
            }
            if ov.light_intensity.is_some() {
                entry.light_intensity = ov.light_intensity;
            }
        }
    }
    combined
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_core::prelude::DocumentKind;

    #[test]
    fn track_interpolation_step_linear_and_ease() {
        let mut track = Track {
            target: SceneId(1),
            property: TrackProperty::Translation,
            keyframes: Vec::new(),
        };
        track.upsert_keyframe(Keyframe {
            time: 0.0,
            value: [0.0, 0.0, 0.0],
            easing: Easing::Linear,
        });
        track.upsert_keyframe(Keyframe {
            time: 2.0,
            value: [10.0, 0.0, 0.0],
            easing: Easing::Step,
        });
        track.upsert_keyframe(Keyframe {
            time: 4.0,
            value: [20.0, 0.0, 0.0],
            easing: Easing::Linear,
        });

        let mid = track.evaluate(1.0).unwrap();
        assert!((mid[0] - 5.0).abs() < 1e-5);
        // Step holds 10.0 between t=2 and t=4.
        let step_mid = track.evaluate(3.0).unwrap();
        assert!((step_mid[0] - 10.0).abs() < 1e-5);
        assert!((track.evaluate(4.0).unwrap()[0] - 20.0).abs() < 1e-5);
    }

    #[test]
    fn apply_clip_updates_world_and_roundtrips_ron() {
        let mut reg = SceneRegistry::default();
        register(&mut reg).unwrap();
        let mut world = World::new();
        let e = world.spawn((SceneId(2), Transform::IDENTITY));
        let mut clip = AnimationClip {
            name: "Lift".into(),
            duration: 2.0,
            looping: false,
            tracks: Vec::new(),
        };
        clip.capture_transform(SceneId(2), 0.0, Transform::from_xyz(0.0, 0.0, 0.0));
        clip.capture_transform(SceneId(2), 2.0, Transform::from_xyz(0.0, 4.0, 0.0));
        clip.upsert_key(
            SceneId(2),
            TrackProperty::Emissive,
            Keyframe {
                time: 0.0,
                value: [1.5, 0.0, 0.0],
                easing: Easing::Linear,
            },
        );
        world.insert(
            e,
            AnimationPlayer {
                clip,
                speed: 1.0,
                autoplay: true,
                time: 0.0,
                playing: true,
            },
        );

        let overrides = step_world(&mut world, 1.0);
        let tf = *world.get::<Transform>(e).unwrap();
        assert!((tf.translation.y - 2.0).abs() < 1e-4);
        assert_eq!(overrides[&SceneId(2)].emissive, Some(1.5));

        let ron1 = reg.to_ron(&world, DocumentKind::Scene).unwrap();
        let loaded = reg.from_ron(&ron1).unwrap();
        let ron2 = reg.to_ron(&loaded, DocumentKind::Scene).unwrap();
        assert_eq!(ron1, ron2);
    }
}
