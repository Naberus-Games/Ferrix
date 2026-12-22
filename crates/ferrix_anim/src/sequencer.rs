//! Non-linear animation sequencer: dope-sheet inspection/retiming utilities
//! and skeletal bone-track clips with Bézier curve easing.

use crate::{AnimationClip, Easing, TrackProperty};
use ferrix_core::prelude::{Quat, SceneId, Vec3};
use serde::{Deserialize, Serialize};

/// Dope-sheet summary row for one `(target, property)` track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DopeSheetRow {
    pub target: SceneId,
    pub property: TrackProperty,
    pub key_times: Vec<f32>,
}

/// Extract a sorted dope-sheet summary from an [`AnimationClip`].
#[must_use]
pub fn dope_sheet(clip: &AnimationClip) -> Vec<DopeSheetRow> {
    clip.tracks
        .iter()
        .map(|t| DopeSheetRow {
            target: t.target,
            property: t.property,
            key_times: t.keyframes.iter().map(|k| k.time).collect(),
        })
        .collect()
}

/// Retime all keyframes in `clip` by `scale` and `offset` seconds (clamped >= 0).
pub fn retime_clip(clip: &mut AnimationClip, scale: f32, offset: f32) {
    let scale = scale.max(1e-3);
    let mut max_t = 0.01_f32;
    for track in &mut clip.tracks {
        for key in &mut track.keyframes {
            key.time = (key.time * scale + offset).max(0.0);
            max_t = max_t.max(key.time);
        }
        track.keyframes.sort_by(|a, b| a.time.total_cmp(&b.time));
    }
    clip.duration = (clip.duration * scale + offset).max(max_t);
}

/// Keyframe on a single skeletal bone track.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoneKeyframe {
    pub time: f32,
    #[serde(default)]
    pub translation: Option<[f32; 3]>,
    /// Local bone rotation quaternion (XYZW).
    #[serde(default)]
    pub rotation: Option<[f32; 4]>,
    #[serde(default)]
    pub easing: Easing,
}

/// Keyframed bone track inside a [`SkeletalClip`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoneTrack {
    pub bone_index: usize,
    pub keyframes: Vec<BoneKeyframe>,
}

impl BoneTrack {
    /// Insert or replace a keyframe at `time` (within 1 ms tolerance), keeping keys sorted.
    pub fn upsert_keyframe(&mut self, key: BoneKeyframe) {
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

    /// Evaluate interpolated `(translation, rotation)` at `time` seconds.
    #[must_use]
    pub fn evaluate(&self, time: f32) -> (Option<Vec3>, Option<Quat>) {
        let Some(first) = self.keyframes.first() else {
            return (None, None);
        };
        if self.keyframes.len() == 1 || time <= first.time {
            return (
                first.translation.map(Vec3::from_array),
                first.rotation.map(|q| Quat::from_array(q).normalize()),
            );
        }
        let Some(last) = self.keyframes.last() else {
            return (None, None);
        };
        if time >= last.time {
            return (
                last.translation.map(Vec3::from_array),
                last.rotation.map(|q| Quat::from_array(q).normalize()),
            );
        }
        let idx = self
            .keyframes
            .partition_point(|k| k.time <= time)
            .saturating_sub(1);
        let a = self.keyframes[idx];
        let b = self.keyframes[idx + 1];
        let span = (b.time - a.time).max(1e-6);
        let alpha = a.easing.sample((time - a.time) / span);

        let trans = match (a.translation, b.translation) {
            (Some(ta), Some(tb)) => Some(Vec3::from_array(ta).lerp(Vec3::from_array(tb), alpha)),
            (Some(ta), None) => Some(Vec3::from_array(ta)),
            (None, Some(tb)) => Some(Vec3::from_array(tb)),
            (None, None) => None,
        };
        let rot = match (a.rotation, b.rotation) {
            (Some(ra), Some(rb)) => Some(
                Quat::from_array(ra)
                    .normalize()
                    .slerp(Quat::from_array(rb).normalize(), alpha),
            ),
            (Some(ra), None) => Some(Quat::from_array(ra).normalize()),
            (None, Some(rb)) => Some(Quat::from_array(rb).normalize()),
            (None, None) => None,
        };
        (trans, rot)
    }
}

/// Multi-bone skeletal animation clip supporting Bézier curve easing and uniform baking.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkeletalClip {
    pub name: String,
    pub duration: f32,
    pub looping: bool,
    pub tracks: Vec<BoneTrack>,
}

impl Default for SkeletalClip {
    fn default() -> Self {
        Self {
            name: "Action".into(),
            duration: 1.0,
            looping: true,
            tracks: Vec::new(),
        }
    }
}

/// Uniformly sampled bone channel ready for glTF 2.0 `.glb` export.
#[derive(Clone, Debug, PartialEq)]
pub struct BakedBoneChannel {
    pub bone_index: usize,
    pub times: Vec<f32>,
    pub translations: Option<Vec<[f32; 3]>>,
    pub rotations: Option<Vec<[f32; 4]>>,
}

impl SkeletalClip {
    /// Upsert a keyframe on `bone_index`, creating the track if absent.
    pub fn upsert_key(&mut self, bone_index: usize, key: BoneKeyframe) {
        if key.time > self.duration {
            self.duration = key.time;
        }
        if let Some(track) = self.tracks.iter_mut().find(|t| t.bone_index == bone_index) {
            track.upsert_keyframe(key);
        } else {
            self.tracks.push(BoneTrack {
                bone_index,
                keyframes: vec![key],
            });
            self.tracks.sort_by_key(|t| t.bone_index);
        }
    }

    /// Bake all Bézier/eased bone tracks into uniformly sampled linear keyframes at `fps`.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    pub fn bake_channels(&self, fps: f32) -> Vec<BakedBoneChannel> {
        let fps = fps.clamp(1.0, 120.0);
        let duration = self.duration.max(0.01);
        let steps = ((duration * fps).ceil() as usize).max(1);
        let times: Vec<f32> = (0..=steps)
            .map(|i| (i as f32 / steps as f32) * duration)
            .collect();

        let mut out = Vec::with_capacity(self.tracks.len());
        for track in &self.tracks {
            let has_trans = track.keyframes.iter().any(|k| k.translation.is_some());
            let has_rot = track.keyframes.iter().any(|k| k.rotation.is_some());
            let mut translations = has_trans.then(|| Vec::with_capacity(times.len()));
            let mut rotations = has_rot.then(|| Vec::with_capacity(times.len()));
            for &t in &times {
                let (tr, ro) = track.evaluate(t);
                if let Some(vec) = translations.as_mut() {
                    vec.push(tr.unwrap_or(Vec3::ZERO).to_array());
                }
                if let Some(vec) = rotations.as_mut() {
                    vec.push(ro.unwrap_or(Quat::IDENTITY).to_array());
                }
            }
            out.push(BakedBoneChannel {
                bone_index: track.bone_index,
                times: times.clone(),
                translations,
                rotations,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeletal_clip_evaluates_bezier_and_bakes_channels() {
        let mut clip = SkeletalClip {
            name: "Reach".into(),
            duration: 1.0,
            looping: false,
            tracks: Vec::new(),
        };
        clip.upsert_key(
            0,
            BoneKeyframe {
                time: 0.0,
                translation: Some([0.0, 0.0, 0.0]),
                rotation: Some(Quat::IDENTITY.to_array()),
                easing: Easing::Bezier {
                    out_tangent: [0.42, 0.0],
                    in_tangent: [0.58, 1.0],
                },
            },
        );
        clip.upsert_key(
            0,
            BoneKeyframe {
                time: 1.0,
                translation: Some([0.0, 2.0, 0.0]),
                rotation: Some(Quat::from_rotation_z(90.0_f32.to_radians()).to_array()),
                easing: Easing::Linear,
            },
        );

        let (mid_t, mid_r) = clip.tracks[0].evaluate(0.5);
        assert!((mid_t.unwrap().y - 1.0).abs() < 0.05);
        assert!(mid_r.is_some());

        let baked = clip.bake_channels(10.0);
        assert_eq!(baked.len(), 1);
        assert_eq!(baked[0].times.len(), 11);
        assert_eq!(baked[0].rotations.as_ref().unwrap().len(), 11);
    }
}
