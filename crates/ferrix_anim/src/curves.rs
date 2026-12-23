//! Reusable Bézier easing presets, multi-track curve evaluation, and batch-edit
//! helpers for headless animation authoring and curve overlay editors.

use crate::{AnimationClip, Easing, Track, TrackOverrides, TrackProperty};
use ferrix_core::prelude::{Entity, Quat, SceneId, Transform, Vec3, World};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Reusable curve easing presets backed by exact [`Easing`] / cubic Bézier parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EasingPreset {
    /// Constant velocity linear interpolation.
    Linear,
    /// Slow start accelerating into the next keyframe.
    EaseIn,
    /// Fast start decelerating smoothly into the next keyframe.
    EaseOut,
    /// Symmetric smooth S-curve acceleration and deceleration.
    EaseInOut,
    /// Smoothly overshoots the target value before settling.
    Overshoot,
    /// Anticipatory pullback below start followed by an elastic overshoot settle.
    BounceBack,
    /// Rapid initial snap with a crisp, tight settle.
    Snappy,
    /// Instant hold until the next keyframe.
    Step,
}

impl EasingPreset {
    /// All built-in easing presets in canonical toolbar order.
    pub const ALL: [Self; 8] = [
        Self::Linear,
        Self::EaseIn,
        Self::EaseOut,
        Self::EaseInOut,
        Self::Overshoot,
        Self::BounceBack,
        Self::Snappy,
        Self::Step,
    ];

    /// Convert this preset to its concrete [`Easing`] representation.
    #[must_use]
    pub const fn to_easing(self) -> Easing {
        match self {
            Self::Linear => Easing::Linear,
            Self::EaseIn => Easing::Bezier {
                out_tangent: [0.42, 0.0],
                in_tangent: [1.0, 1.0],
            },
            Self::EaseOut => Easing::Bezier {
                out_tangent: [0.0, 0.0],
                in_tangent: [0.58, 1.0],
            },
            Self::EaseInOut => Easing::Bezier {
                out_tangent: [0.42, 0.0],
                in_tangent: [0.58, 1.0],
            },
            Self::Overshoot => Easing::Bezier {
                out_tangent: [0.34, 1.56],
                in_tangent: [0.64, 1.0],
            },
            Self::BounceBack => Easing::Bezier {
                out_tangent: [0.68, -0.55],
                in_tangent: [0.27, 1.55],
            },
            Self::Snappy => Easing::Bezier {
                out_tangent: [0.16, 1.0],
                in_tangent: [0.30, 1.0],
            },
            Self::Step => Easing::Step,
        }
    }

    /// Return the normalized `(out_tangent, in_tangent)` cubic Bézier control points
    /// if this preset is represented as a Bézier curve.
    #[must_use]
    pub const fn bezier_tangents(self) -> Option<([f32; 2], [f32; 2])> {
        match self.to_easing() {
            Easing::Bezier {
                out_tangent,
                in_tangent,
            } => Some((out_tangent, in_tangent)),
            Easing::Step | Easing::Linear | Easing::EaseInOut => None,
        }
    }

    /// Human-readable preset name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Linear => "Linear",
            Self::EaseIn => "Ease In",
            Self::EaseOut => "Ease Out",
            Self::EaseInOut => "Ease In-Out",
            Self::Overshoot => "Overshoot",
            Self::BounceBack => "Bounce/Back",
            Self::Snappy => "Snappy",
            Self::Step => "Step",
        }
    }

    /// Compact toolbar label.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Linear => "Lin",
            Self::EaseIn => "In",
            Self::EaseOut => "Out",
            Self::EaseInOut => "InOut",
            Self::Overshoot => "Over",
            Self::BounceBack => "Back",
            Self::Snappy => "Snap",
            Self::Step => "Step",
        }
    }

    /// Stable machine-readable identifier for CLI/MCP/config serialization.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::EaseIn => "ease_in",
            Self::EaseOut => "ease_out",
            Self::EaseInOut => "ease_in_out",
            Self::Overshoot => "overshoot",
            Self::BounceBack => "bounce_back",
            Self::Snappy => "snappy",
            Self::Step => "step",
        }
    }

    /// Parse a preset from a slug or common alias (case-insensitive).
    #[must_use]
    pub fn from_slug(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        match norm.as_str() {
            "linear" | "lin" => Some(Self::Linear),
            "ease_in" | "easein" | "in" => Some(Self::EaseIn),
            "ease_out" | "easeout" | "out" => Some(Self::EaseOut),
            "ease_in_out" | "easeinout" | "ease" | "smooth" | "inout" => Some(Self::EaseInOut),
            "overshoot" | "over" => Some(Self::Overshoot),
            "bounce_back" | "bounce/back" | "bounce" | "back" => Some(Self::BounceBack),
            "snappy" | "snap" => Some(Self::Snappy),
            "step" | "hold" | "constant" => Some(Self::Step),
            _ => None,
        }
    }

    /// Match a concrete [`Easing`] back to a built-in [`EasingPreset`], if it matches
    /// within floating-point tolerance (`1e-3`).
    #[must_use]
    pub fn from_easing(easing: Easing) -> Option<Self> {
        match easing {
            Easing::Step => Some(Self::Step),
            Easing::Linear => Some(Self::Linear),
            Easing::EaseInOut => Some(Self::EaseInOut),
            Easing::Bezier {
                out_tangent,
                in_tangent,
            } => {
                for preset in Self::ALL {
                    if let Some((po, pi)) = preset.bezier_tangents() {
                        let match_out = (out_tangent[0] - po[0]).abs() < 1e-3
                            && (out_tangent[1] - po[1]).abs() < 1e-3;
                        let match_in = (in_tangent[0] - pi[0]).abs() < 1e-3
                            && (in_tangent[1] - pi[1]).abs() < 1e-3;
                        if match_out && match_in {
                            return Some(preset);
                        }
                    }
                }
                None
            }
        }
    }

    /// Evaluate the preset's curve at normalized segment fraction `t` in `[0.0, 1.0]`.
    #[must_use]
    pub fn sample(self, t: f32) -> f32 {
        self.to_easing().sample(t)
    }
}

impl From<EasingPreset> for Easing {
    fn from(preset: EasingPreset) -> Self {
        preset.to_easing()
    }
}

/// Number of meaningful channels for a [`TrackProperty`] (`1` for scalars, `3` for vectors).
#[must_use]
pub const fn track_channel_count(property: TrackProperty) -> usize {
    match property {
        TrackProperty::Translation | TrackProperty::RotationEulerDeg | TrackProperty::Scale => 3,
        TrackProperty::Emissive | TrackProperty::LightIntensity => 1,
    }
}

/// Stable index reference to a keyframe inside an [`AnimationClip`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TrackKeyRef {
    pub track: usize,
    pub key: usize,
}

/// Per-track visibility, solo, and mute flags for multi-track curve overlay mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackOverlayFlags {
    pub visible: bool,
    pub solo: bool,
    pub muted: bool,
}

impl Default for TrackOverlayFlags {
    fn default() -> Self {
        Self {
            visible: true,
            solo: false,
            muted: false,
        }
    }
}

/// Return `true` if `track_idx` should be displayed/active given per-track overlay flags.
///
/// Semantics:
/// - Muted tracks are always excluded.
/// - If any track in `flags` has `solo == true`, only tracks with `solo && visible && !muted`
///   are shown.
/// - Otherwise, tracks with `visible && !muted` are shown (defaulting to visible when `flags`
///   is shorter than the track count).
#[must_use]
pub fn is_track_shown(track_idx: usize, flags: &[TrackOverlayFlags]) -> bool {
    let any_solo = flags.iter().any(|f| f.solo);
    let flag = flags.get(track_idx).copied().unwrap_or_default();
    if flag.muted || !flag.visible {
        return false;
    }
    if any_solo { flag.solo } else { true }
}

/// Resolve the ordered list of track indices currently visible under `flags`.
#[must_use]
pub fn resolve_visible_tracks(track_count: usize, flags: &[TrackOverlayFlags]) -> Vec<usize> {
    (0..track_count)
        .filter(|&idx| is_track_shown(idx, flags))
        .collect()
}

/// Single `(time, value)` sample along an evaluated curve channel.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurveSamplePoint {
    pub time: f32,
    pub value: f32,
}

/// Sampled polyline series for one `(track, channel)` in a multi-track overlay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurveSampleSeries {
    pub track_index: usize,
    pub target: SceneId,
    pub property: TrackProperty,
    pub channel: usize,
    pub samples: Vec<CurveSamplePoint>,
}

/// Sample a single channel of `track` across all its keyframe segments in `(time, value)` space.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn sample_track_channel(
    track: &Track,
    channel: usize,
    samples_per_segment: usize,
) -> Vec<CurveSamplePoint> {
    if track.keyframes.is_empty() {
        return Vec::new();
    }
    let ch = channel.min(2);
    if track.keyframes.len() == 1 {
        let k = track.keyframes[0];
        return vec![CurveSamplePoint {
            time: k.time,
            value: k.value[ch],
        }];
    }
    let steps = samples_per_segment.max(2);
    let mut out = Vec::new();
    for pair in track.keyframes.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let dt = b.time - a.time;
        let dv = b.value[ch] - a.value[ch];
        if matches!(a.easing, Easing::Step) {
            if out.is_empty() {
                out.push(CurveSamplePoint {
                    time: a.time,
                    value: a.value[ch],
                });
            }
            out.push(CurveSamplePoint {
                time: b.time,
                value: a.value[ch],
            });
            out.push(CurveSamplePoint {
                time: b.time,
                value: b.value[ch],
            });
            continue;
        }
        let start = usize::from(!out.is_empty());
        for i in start..=steps {
            let frac = i as f32 / steps as f32;
            let alpha = a.easing.sample(frac);
            out.push(CurveSamplePoint {
                time: a.time + dt * frac,
                value: a.value[ch] + dv * alpha,
            });
        }
    }
    out
}

/// Evaluate a subset of tracks in `clip` at `time` (normalized via `clip.normalize_time`).
#[must_use]
pub fn evaluate_tracks_at(
    clip: &AnimationClip,
    track_indices: &[usize],
    time: f32,
) -> Vec<(usize, SceneId, TrackProperty, [f32; 3])> {
    let sample_time = clip.normalize_time(time);
    let mut out = Vec::with_capacity(track_indices.len());
    for &idx in track_indices {
        if let Some(track) = clip.tracks.get(idx) {
            if let Some(val) = track.evaluate(sample_time) {
                out.push((idx, track.target, track.property, val));
            }
        }
    }
    out
}

/// Evaluate sampled curve polylines for all requested `(track, channel)` pairs in deterministic order.
#[must_use]
pub fn evaluate_overlay_curves(
    clip: &AnimationClip,
    track_indices: &[usize],
    channel_mask: [bool; 3],
    samples_per_segment: usize,
) -> Vec<CurveSampleSeries> {
    let mut series = Vec::new();
    for &idx in track_indices {
        let Some(track) = clip.tracks.get(idx) else {
            continue;
        };
        let chan_count = track_channel_count(track.property);
        for (ch, &enabled) in channel_mask.iter().enumerate().take(chan_count) {
            if !enabled && (chan_count > 1 || !channel_mask.iter().any(|&b| b)) {
                continue;
            }
            // For scalar tracks, always plot channel 0 if any channel is enabled.
            if chan_count == 1 && ch > 0 {
                continue;
            }
            let samples = sample_track_channel(track, ch, samples_per_segment);
            series.push(CurveSampleSeries {
                track_index: idx,
                target: track.target,
                property: track.property,
                channel: ch,
                samples,
            });
        }
    }
    series
}

/// Compute the `(min_value, max_value)` range across all visible overlay tracks and channels,
/// including cubic Bézier overshoot/undershoot extrema.
#[must_use]
pub fn compute_overlay_value_bounds(
    clip: &AnimationClip,
    track_indices: &[usize],
    channel_mask: [bool; 3],
    samples_per_segment: usize,
) -> Option<(f32, f32)> {
    let curves = evaluate_overlay_curves(clip, track_indices, channel_mask, samples_per_segment);
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for series in &curves {
        for pt in &series.samples {
            if pt.value.is_finite() {
                lo = lo.min(pt.value);
                hi = hi.max(pt.value);
            }
        }
    }
    if lo.is_finite() && hi.is_finite() {
        Some((lo, hi))
    } else {
        None
    }
}

/// Apply only the selected `active_tracks` of `clip` at `time` to matching entities in `world`.
/// Useful for previewing soloed or unmuted tracks without modifying the clip.
pub fn apply_clip_filtered(
    world: &mut World,
    clip: &AnimationClip,
    time: f32,
    active_tracks: &[usize],
) -> BTreeMap<SceneId, TrackOverrides> {
    let by_id: BTreeMap<SceneId, Entity> = world
        .query::<SceneId>()
        .map(|(entity, &id)| (id, entity))
        .collect();
    let sample_time = clip.normalize_time(time);
    let mut overrides: BTreeMap<SceneId, TrackOverrides> = BTreeMap::new();

    for &idx in active_tracks {
        let Some(track) = clip.tracks.get(idx) else {
            continue;
        };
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

/// Apply `preset` to every valid keyframe in `targets`. Returns the number of keyframes changed.
pub fn apply_easing_preset(
    clip: &mut AnimationClip,
    targets: &[TrackKeyRef],
    preset: EasingPreset,
) -> usize {
    let easing = preset.to_easing();
    let unique: BTreeSet<TrackKeyRef> = targets.iter().copied().collect();
    let mut changed = 0usize;
    for target in unique {
        if let Some(track) = clip.tracks.get_mut(target.track) {
            if let Some(key) = track.keyframes.get_mut(target.key) {
                if key.easing != easing {
                    key.easing = easing;
                    changed += 1;
                }
            }
        }
    }
    changed
}

/// Apply `preset` to every keyframe on `track_idx`. Returns the number of keyframes changed.
pub fn apply_easing_to_track(
    clip: &mut AnimationClip,
    track_idx: usize,
    preset: EasingPreset,
) -> usize {
    let easing = preset.to_easing();
    let Some(track) = clip.tracks.get_mut(track_idx) else {
        return 0;
    };
    let mut changed = 0usize;
    for key in &mut track.keyframes {
        if key.easing != easing {
            key.easing = easing;
            changed += 1;
        }
    }
    changed
}

/// Batch-offset the time (clamped `>= 0.0`) and value of all selected keyframes, keeping each
/// affected track sorted by time and extending `clip.duration` as needed.
/// Returns the updated [`TrackKeyRef`] positions after sorting.
pub fn offset_keyframes(
    clip: &mut AnimationClip,
    targets: &[TrackKeyRef],
    time_delta: f32,
    value_delta: [f32; 3],
) -> Vec<TrackKeyRef> {
    let mut by_track: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for target in targets {
        by_track.entry(target.track).or_default().insert(target.key);
    }

    let mut updated = Vec::new();
    for (ti, key_indices) in by_track {
        let Some(track) = clip.tracks.get_mut(ti) else {
            continue;
        };
        let mut tagged: Vec<(bool, crate::Keyframe)> = track
            .keyframes
            .iter()
            .enumerate()
            .map(|(ki, &k)| {
                if key_indices.contains(&ki) {
                    let mut nk = k;
                    nk.time = (nk.time + time_delta).max(0.0);
                    nk.value[0] += value_delta[0];
                    nk.value[1] += value_delta[1];
                    nk.value[2] += value_delta[2];
                    if nk.time > clip.duration {
                        clip.duration = nk.time;
                    }
                    (true, nk)
                } else {
                    (false, k)
                }
            })
            .collect();
        tagged.sort_by(|a, b| a.1.time.total_cmp(&b.1.time));
        track.keyframes.clear();
        for (new_ki, (was_selected, k)) in tagged.into_iter().enumerate() {
            track.keyframes.push(k);
            if was_selected {
                updated.push(TrackKeyRef {
                    track: ti,
                    key: new_ki,
                });
            }
        }
    }
    updated
}

/// Scale keyframe values around `pivot` by `factor` on enabled channels for all `targets`.
/// Returns the number of keyframes modified.
pub fn scale_keyframe_values(
    clip: &mut AnimationClip,
    targets: &[TrackKeyRef],
    pivot: f32,
    factor: f32,
    channel_mask: [bool; 3],
) -> usize {
    let unique: BTreeSet<TrackKeyRef> = targets.iter().copied().collect();
    let mut modified = 0usize;
    for target in unique {
        if let Some(track) = clip.tracks.get_mut(target.track) {
            let chan_count = track_channel_count(track.property);
            if let Some(key) = track.keyframes.get_mut(target.key) {
                let mut touched = false;
                for (ch, &enabled) in channel_mask.iter().enumerate().take(chan_count) {
                    if enabled {
                        let next = pivot + (key.value[ch] - pivot) * factor;
                        if (next - key.value[ch]).abs() > 1e-6 {
                            key.value[ch] = next;
                            touched = true;
                        }
                    }
                }
                if touched {
                    modified += 1;
                }
            }
        }
    }
    modified
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ANIM_PLAYER_KEY, AnimationPlayer, Keyframe, register};
    use ferrix_core::prelude::{DocumentKind, SceneRegistry};

    fn multi_track_clip() -> AnimationClip {
        let mut clip = AnimationClip {
            name: "MultiOverlay".into(),
            duration: 2.0,
            looping: false,
            tracks: Vec::new(),
        };
        clip.upsert_key(
            SceneId(1),
            TrackProperty::Translation,
            Keyframe {
                time: 0.0,
                value: [0.0, 1.0, 2.0],
                easing: EasingPreset::Linear.to_easing(),
            },
        );
        clip.upsert_key(
            SceneId(1),
            TrackProperty::Translation,
            Keyframe {
                time: 2.0,
                value: [4.0, 5.0, -2.0],
                easing: EasingPreset::Linear.to_easing(),
            },
        );
        clip.upsert_key(
            SceneId(2),
            TrackProperty::RotationEulerDeg,
            Keyframe {
                time: 0.0,
                value: [0.0, 0.0, 0.0],
                easing: EasingPreset::Overshoot.to_easing(),
            },
        );
        clip.upsert_key(
            SceneId(2),
            TrackProperty::RotationEulerDeg,
            Keyframe {
                time: 2.0,
                value: [90.0, 45.0, 0.0],
                easing: EasingPreset::Linear.to_easing(),
            },
        );
        clip.upsert_key(
            SceneId(3),
            TrackProperty::Emissive,
            Keyframe {
                time: 0.0,
                value: [0.5, 0.0, 0.0],
                easing: EasingPreset::Step.to_easing(),
            },
        );
        clip.upsert_key(
            SceneId(3),
            TrackProperty::Emissive,
            Keyframe {
                time: 2.0,
                value: [3.0, 0.0, 0.0],
                easing: EasingPreset::Linear.to_easing(),
            },
        );
        clip
    }

    #[test]
    fn all_easing_presets_behave_as_expected_and_roundtrip_slugs() {
        for preset in EasingPreset::ALL {
            let easing = preset.to_easing();
            assert_eq!(EasingPreset::from_easing(easing), Some(preset));
            assert_eq!(EasingPreset::from_slug(preset.slug()), Some(preset));
            assert_ne!(preset.label(), "");
            assert_ne!(preset.short_label(), "");

            let start = preset.sample(0.0);
            let end = preset.sample(1.0);
            assert!(start.abs() < 1e-4, "{preset:?} start={start}");
            if preset == EasingPreset::Step {
                assert!(end.abs() < 1e-4);
            } else {
                assert!((end - 1.0).abs() < 1e-4, "{preset:?} end={end}");
            }
        }

        // Characteristic curve profiles:
        // Linear: midpoint == 0.5
        assert!((EasingPreset::Linear.sample(0.5) - 0.5).abs() < 1e-4);
        // EaseIn: slow start -> midpoint < 0.38
        assert!(EasingPreset::EaseIn.sample(0.5) < 0.38);
        // EaseOut: fast start -> midpoint > 0.62
        assert!(EasingPreset::EaseOut.sample(0.5) > 0.62);
        // EaseInOut: symmetric -> midpoint ~ 0.5, quarter < 0.25, three-quarter > 0.75
        assert!((EasingPreset::EaseInOut.sample(0.5) - 0.5).abs() < 0.02);
        assert!(EasingPreset::EaseInOut.sample(0.25) < 0.20);
        assert!(EasingPreset::EaseInOut.sample(0.75) > 0.80);
        // Overshoot: exceeds 1.0 before settling back to 1.0
        let max_over = (1_u8..20)
            .map(|i| EasingPreset::Overshoot.sample(f32::from(i) / 20.0))
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(max_over > 1.05, "overshoot peak was {max_over}");
        // BounceBack: dips below 0.0 (anticipation) AND overshoots above 1.0
        let min_back = (1_u8..20)
            .map(|i| EasingPreset::BounceBack.sample(f32::from(i) / 20.0))
            .fold(f32::INFINITY, f32::min);
        let max_back = (1_u8..20)
            .map(|i| EasingPreset::BounceBack.sample(f32::from(i) / 20.0))
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(min_back < -0.02, "bounce/back dip was {min_back}");
        assert!(max_back > 1.02, "bounce/back peak was {max_back}");
        // Snappy: reaches > 0.80 by t = 0.35
        assert!(EasingPreset::Snappy.sample(0.35) > 0.80);
        // Step: holds 0.0 throughout segment
        assert!(EasingPreset::Step.sample(0.99).abs() < 1e-6);
    }

    #[test]
    fn preset_aliases_and_custom_bezier_matching() {
        assert_eq!(
            EasingPreset::from_slug("bounce"),
            Some(EasingPreset::BounceBack)
        );
        assert_eq!(
            EasingPreset::from_slug("Back"),
            Some(EasingPreset::BounceBack)
        );
        assert_eq!(
            EasingPreset::from_slug("ease-in-out"),
            Some(EasingPreset::EaseInOut)
        );
        assert_eq!(
            EasingPreset::from_slug("smooth"),
            Some(EasingPreset::EaseInOut)
        );
        assert_eq!(EasingPreset::from_slug("unknown_curve"), None);

        // Legacy Easing::EaseInOut maps to EasingPreset::EaseInOut
        assert_eq!(
            EasingPreset::from_easing(Easing::EaseInOut),
            Some(EasingPreset::EaseInOut)
        );
        // Arbitrary custom Bezier returns None
        let custom = Easing::Bezier {
            out_tangent: [0.11, 0.77],
            in_tangent: [0.88, 0.22],
        };
        assert_eq!(EasingPreset::from_easing(custom), None);
    }

    #[test]
    fn deterministic_ron_roundtrip_for_all_presets_and_overlay_flags() {
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        struct OverlayMeta {
            presets: Vec<EasingPreset>,
            flags: Vec<TrackOverlayFlags>,
            refs: Vec<TrackKeyRef>,
        }

        let mut reg = SceneRegistry::default();
        register(&mut reg).unwrap();
        reg.register::<OverlayMeta>("test.overlay_meta").unwrap();

        let mut clip = AnimationClip {
            name: "PresetShowcase".into(),
            duration: 8.0,
            looping: true,
            tracks: Vec::new(),
        };
        for (idx, preset) in EasingPreset::ALL.iter().copied().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let t = idx as f32;
            clip.upsert_key(
                SceneId(10),
                TrackProperty::Translation,
                Keyframe {
                    time: t,
                    value: [t, t * 2.0, -t],
                    easing: preset.to_easing(),
                },
            );
        }

        let mut world = World::new();
        let _e = world.spawn((
            SceneId(10),
            Transform::IDENTITY,
            AnimationPlayer {
                clip,
                speed: 1.0,
                autoplay: false,
                time: 0.0,
                playing: false,
            },
            OverlayMeta {
                presets: EasingPreset::ALL.to_vec(),
                flags: vec![
                    TrackOverlayFlags::default(),
                    TrackOverlayFlags {
                        visible: true,
                        solo: true,
                        muted: false,
                    },
                    TrackOverlayFlags {
                        visible: false,
                        solo: false,
                        muted: true,
                    },
                ],
                refs: vec![TrackKeyRef { track: 0, key: 2 }],
            },
        ));

        assert_eq!(ANIM_PLAYER_KEY, "ferrix.anim");
        let ron1 = reg.to_ron(&world, DocumentKind::Scene).unwrap();
        let loaded = reg.from_ron(&ron1).unwrap();
        let ron2 = reg.to_ron(&loaded, DocumentKind::Scene).unwrap();
        assert_eq!(ron1, ron2);

        // Verify all 8 presets survived intact
        let loaded_entity = loaded
            .query::<SceneId>()
            .find_map(|(ent, &sid)| if sid == SceneId(10) { Some(ent) } else { None })
            .unwrap();
        let player = loaded.get::<AnimationPlayer>(loaded_entity).unwrap();
        let loaded_presets: Vec<Option<EasingPreset>> = player.clip.tracks[0]
            .keyframes
            .iter()
            .map(|k| k.easing.matching_preset())
            .collect();
        let expected: Vec<Option<EasingPreset>> = EasingPreset::ALL.into_iter().map(Some).collect();
        assert_eq!(loaded_presets, expected);
    }

    #[test]
    fn visibility_solo_and_mute_resolution() {
        let mut flags = vec![TrackOverlayFlags::default(); 3];
        assert_eq!(resolve_visible_tracks(3, &flags), vec![0, 1, 2]);

        // Hide track 1
        flags[1].visible = false;
        assert_eq!(resolve_visible_tracks(3, &flags), vec![0, 2]);

        // Mute track 2
        flags[2].muted = true;
        assert_eq!(resolve_visible_tracks(3, &flags), vec![0]);

        // Solo track 1 (if visible) overrides track 0
        flags[1].visible = true;
        flags[1].solo = true;
        assert_eq!(resolve_visible_tracks(3, &flags), vec![1]);

        // Soloing a second track shows both
        flags[0].solo = true;
        assert_eq!(resolve_visible_tracks(3, &flags), vec![0, 1]);

        // Muting a soloed track excludes it
        flags[1].muted = true;
        assert_eq!(resolve_visible_tracks(3, &flags), vec![0]);
    }

    #[test]
    fn multi_track_overlay_evaluation_bounds_and_filtered_apply() {
        let clip = multi_track_clip();
        let visible = vec![0, 1, 2];

        // Evaluate all visible tracks at t = 1.0
        let pose = evaluate_tracks_at(&clip, &visible, 1.0);
        assert_eq!(pose.len(), 3);
        assert!((pose[0].3[0] - 2.0).abs() < 1e-4);
        // Track 1 uses Overshoot on 0 -> 90, so at t=1.0 (midpoint) it overshoots > 90
        assert!(pose[1].3[0] > 90.0);
        // Track 2 uses Step on 0.5 -> 3.0, so at t=1.0 it holds 0.5
        assert!((pose[2].3[0] - 0.5).abs() < 1e-4);

        // Overlay curves: Track 0 (3 ch) + Track 1 (3 ch) + Track 2 (scalar 1 ch) = 7 series
        let series = evaluate_overlay_curves(&clip, &visible, [true, true, true], 12);
        assert_eq!(series.len(), 7);
        // Bounds include the Overshoot peak > 90.0 and negative Z (-2.0)
        let (lo, hi) = compute_overlay_value_bounds(&clip, &visible, [true, true, true], 16)
            .expect("bounds should exist");
        assert!((lo - (-2.0)).abs() < 1e-4);
        assert!(hi > 95.0, "expected overshoot peak in bounds, got {hi}");

        // Filtered world apply only mutates active tracks
        let mut world = World::new();
        let e1 = world.spawn((SceneId(1), Transform::IDENTITY));
        let e2 = world.spawn((SceneId(2), Transform::IDENTITY));
        let _e3 = world.spawn((SceneId(3), Transform::IDENTITY));

        let overrides = apply_clip_filtered(&mut world, &clip, 1.0, &[0, 2]);
        assert!((world.get::<Transform>(e1).unwrap().translation.x - 2.0).abs() < 1e-4);
        // Track 1 (SceneId(2)) was excluded so rotation stays identity
        assert_eq!(world.get::<Transform>(e2).unwrap().rotation, Quat::IDENTITY);
        assert_eq!(overrides[&SceneId(3)].emissive, Some(0.5));
    }

    #[test]
    fn batch_edit_helpers_presets_offsets_and_scaling() {
        let mut clip = multi_track_clip();
        let targets = vec![
            TrackKeyRef { track: 0, key: 0 },
            TrackKeyRef { track: 1, key: 0 },
            TrackKeyRef { track: 2, key: 0 },
        ];

        // Batch apply Snappy preset across 3 tracks
        let changed = apply_easing_preset(&mut clip, &targets, EasingPreset::Snappy);
        assert_eq!(changed, 3);
        for t in &targets {
            assert_eq!(
                clip.tracks[t.track].keyframes[t.key].easing,
                EasingPreset::Snappy.to_easing()
            );
        }
        // Re-applying same preset returns 0 changes
        assert_eq!(
            apply_easing_preset(&mut clip, &targets, EasingPreset::Snappy),
            0
        );

        // Apply BounceBack to entire track 0
        assert_eq!(
            apply_easing_to_track(&mut clip, 0, EasingPreset::BounceBack),
            2
        );

        // Batch offset key (0, 0) past key (0, 1) and verify sorting + updated refs
        let updated = offset_keyframes(
            &mut clip,
            &[TrackKeyRef { track: 0, key: 0 }],
            2.5,
            [1.0, 0.0, 0.0],
        );
        assert_eq!(updated, vec![TrackKeyRef { track: 0, key: 1 }]);
        assert!((clip.tracks[0].keyframes[0].time - 2.0).abs() < 1e-4);
        assert!((clip.tracks[0].keyframes[1].time - 2.5).abs() < 1e-4);
        assert!((clip.tracks[0].keyframes[1].value[0] - 1.0).abs() < 1e-4);
        assert!((clip.duration - 2.5).abs() < 1e-4);

        // Scale values on channel X only around pivot 0.0 by 2.0x
        let scaled = scale_keyframe_values(
            &mut clip,
            &[TrackKeyRef { track: 0, key: 1 }],
            0.0,
            2.0,
            [true, false, false],
        );
        assert_eq!(scaled, 1);
        assert!((clip.tracks[0].keyframes[1].value[0] - 2.0).abs() < 1e-4);
        assert!((clip.tracks[0].keyframes[1].value[1] - 1.0).abs() < 1e-4);
    }
}
