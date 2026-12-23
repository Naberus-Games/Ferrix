//! Skeletal rigging, bone hierarchy authoring, automated heat-diffusion weight
//! skinning, and multi-bone weight painting with normalized 4-bone influences.

use crate::{BMesh, sculpt::vertex_neighbors};
use glam::{Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};

/// Single bone in a [`Skeleton`] hierarchy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bone {
    pub name: String,
    #[serde(default)]
    pub parent: Option<usize>,
    pub head: [f32; 3],
    pub tail: [f32; 3],
    #[serde(default)]
    pub roll_deg: f32,
}

impl Bone {
    /// Rest-pose length of this bone segment.
    #[must_use]
    pub fn length(&self) -> f32 {
        Vec3::from_array(self.head).distance(Vec3::from_array(self.tail))
    }

    /// World-space rest matrix for this bone (origin at `head`, +Y aligned along `head -> tail`).
    #[must_use]
    pub fn rest_world_matrix(&self) -> Mat4 {
        let head = Vec3::from_array(self.head);
        let tail = Vec3::from_array(self.tail);
        let dir = (tail - head).normalize_or_zero();
        let dir = if dir.length_squared() > 1e-6 {
            dir
        } else {
            Vec3::Y
        };
        let rot = Quat::from_rotation_arc(Vec3::Y, dir)
            * Quat::from_axis_angle(Vec3::Y, self.roll_deg.to_radians());
        Mat4::from_rotation_translation(rot.normalize(), head)
    }
}

/// Hierarchical skeletal armature for rigging [`BMesh`] geometry.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Skeleton {
    pub bones: Vec<Bone>,
}

impl Skeleton {
    /// Append a bone after validating name uniqueness, parent index, and non-zero length.
    ///
    /// # Errors
    /// Returns a descriptive error if the bone definition is invalid.
    pub fn add_bone(&mut self, bone: Bone) -> Result<usize, String> {
        if bone.name.trim().is_empty() {
            return Err("bone name cannot be empty".into());
        }
        if self.bones.iter().any(|b| b.name == bone.name) {
            return Err(format!("duplicate bone name {:?}", bone.name));
        }
        if let Some(parent) = bone.parent {
            if parent >= self.bones.len() {
                return Err(format!(
                    "bone {:?} references out-of-range parent index {parent}",
                    bone.name
                ));
            }
        }
        if bone.length() <= 1e-5 {
            return Err(format!("bone {:?} must have non-zero length", bone.name));
        }
        let idx = self.bones.len();
        self.bones.push(bone);
        Ok(idx)
    }

    /// Look up a bone index by name.
    #[must_use]
    pub fn bone_index(&self, name: &str) -> Option<usize> {
        self.bones.iter().position(|b| b.name == name)
    }

    /// World-space rest-pose matrices for all bones.
    #[must_use]
    pub fn rest_world_matrices(&self) -> Vec<Mat4> {
        self.bones.iter().map(Bone::rest_world_matrix).collect()
    }

    /// Inverse bind matrices (`rest_world.inverse()`) for skinning & glTF export.
    #[must_use]
    pub fn inverse_bind_matrices(&self) -> Vec<Mat4> {
        self.rest_world_matrices()
            .into_iter()
            .map(|m| m.inverse())
            .collect()
    }

    /// Rest-pose local `(translation, rotation)` relative to each bone's parent.
    #[must_use]
    pub fn rest_local_transforms(&self) -> Vec<(Vec3, Quat)> {
        let worlds = self.rest_world_matrices();
        self.bones
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let local = match b.parent {
                    Some(p) => worlds[p].inverse() * worlds[i],
                    None => worlds[i],
                };
                let (_, rot, trans) = local.to_scale_rotation_translation();
                (trans, rot.normalize())
            })
            .collect()
    }
}

/// Up to four bone joint influences per vertex, normalized to sum to 1.0.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkinInfluence {
    pub joints: [u16; 4],
    pub weights: [f32; 4],
}

impl Default for SkinInfluence {
    fn default() -> Self {
        Self {
            joints: [0; 4],
            weights: [1.0, 0.0, 0.0, 0.0],
        }
    }
}

impl SkinInfluence {
    /// Clamp weights to `[0, 1]`, sort descending by weight, and normalize so sum == 1.0.
    pub fn normalize(&mut self) {
        let mut pairs: [(u16, f32); 4] = [
            (self.joints[0], self.weights[0].max(0.0)),
            (self.joints[1], self.weights[1].max(0.0)),
            (self.joints[2], self.weights[2].max(0.0)),
            (self.joints[3], self.weights[3].max(0.0)),
        ];
        pairs.sort_by(|a, b| b.1.total_cmp(&a.1));
        let sum: f32 = pairs.iter().map(|(_, w)| *w).sum();
        if sum > 1e-6 {
            for (i, (j, w)) in pairs.into_iter().enumerate() {
                self.joints[i] = j;
                self.weights[i] = w / sum;
            }
        } else {
            self.joints = [pairs[0].0, 0, 0, 0];
            self.weights = [1.0, 0.0, 0.0, 0.0];
        }
    }

    /// Return the current weight assigned to `bone` (0.0 if absent).
    #[must_use]
    pub fn weight_of(&self, bone: u16) -> f32 {
        for i in 0..4 {
            if self.joints[i] == bone && self.weights[i] > 0.0 {
                return self.weights[i];
            }
        }
        0.0
    }

    /// Assign a raw (unnormalized) weight for `bone`, replacing the smallest slot if needed,
    /// then re-normalize all four influences.
    pub fn set_bone_weight(&mut self, bone: u16, weight: f32) {
        let clamped = weight.clamp(0.0, 1.0);
        if let Some(slot) = (0..4).find(|&i| self.joints[i] == bone) {
            self.weights[slot] = clamped;
        } else {
            // Replace the smallest-weight slot.
            let mut min_slot = 0usize;
            for i in 1..4 {
                if self.weights[i] < self.weights[min_slot] {
                    min_slot = i;
                }
            }
            self.joints[min_slot] = bone;
            self.weights[min_slot] = clamped;
        }
        self.normalize();
    }
}

/// Per-vertex skinning weights aligned with `BMesh::vertices`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SkinWeights {
    pub influences: Vec<SkinInfluence>,
}

/// Weight painting brush mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WeightBrushOp {
    Add,
    Subtract,
    Replace,
    Smooth,
}

/// Multi-bone weight painting brush parameters.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeightBrush {
    pub bone_index: u16,
    pub op: WeightBrushOp,
    pub center: [f32; 3],
    pub radius: f32,
    pub strength: f32,
    pub value: f32,
}

/// Distance from point `p` to line segment `(a, b)`.
fn point_segment_distance(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let ab = b - a;
    let len2 = ab.length_squared();
    if len2 <= 1e-8 {
        return p.distance(a);
    }
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

/// Automated heat-diffusion weight skinning.
///
/// Computes bone-segment proximity boundary conditions and runs iterative
/// graph-Laplacian heat diffusion across the mesh connectivity so bone weights
/// transition smoothly across joints, keeping the top 4 normalized influences
/// per vertex.
///
/// # Errors
/// Returns an error if the mesh has no vertices or the skeleton has no bones.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
pub fn auto_weight_heat_diffusion(
    mesh: &BMesh,
    skeleton: &Skeleton,
    iterations: usize,
) -> Result<SkinWeights, String> {
    if mesh.vertices.is_empty() {
        return Err("cannot auto-weight an empty mesh".into());
    }
    if skeleton.bones.is_empty() {
        return Err("cannot auto-weight with an empty skeleton".into());
    }
    let v_count = mesh.vertices.len();
    let b_count = skeleton.bones.len();
    let neighbors = vertex_neighbors(mesh);

    // Compute per-vertex heat equilibrium source H0[b][v] and confidence c[v].
    let mut heat = vec![vec![0.0_f32; v_count]; b_count];
    let mut source = vec![vec![0.0_f32; v_count]; b_count];
    let mut confidence = vec![0.0_f32; v_count];

    for (vi, v) in mesh.vertices.iter().enumerate() {
        let p = Vec3::from_array(v.position);
        let mut min_d = f32::INFINITY;
        let mut dists = Vec::with_capacity(b_count);
        for bone in &skeleton.bones {
            let d =
                point_segment_distance(p, Vec3::from_array(bone.head), Vec3::from_array(bone.tail));
            min_d = min_d.min(d);
            dists.push(d);
        }
        let eps = 1e-4_f32;
        let mut inv_sum = 0.0_f32;
        for (bi, &d) in dists.iter().enumerate() {
            // Sharp inverse-quartic affinity around closest bone(s).
            let w = 1.0 / (d * d + eps).powi(2);
            source[bi][vi] = w;
            inv_sum += w;
        }
        for bi in 0..b_count {
            source[bi][vi] /= inv_sum.max(1e-8);
            heat[bi][vi] = source[bi][vi];
        }
        // Vertices closer to a bone have higher Dirichlet boundary pull.
        confidence[vi] = (1.0 / (1.0 + min_d * min_d * 8.0)).clamp(0.05, 0.85);
    }

    // Iterative screened-Poisson heat diffusion: H' = (1 - c) * avg_nbr(H) + c * H0
    let steps = iterations.clamp(1, 128);
    let mut scratch = vec![0.0_f32; v_count];
    for bi in 0..b_count {
        for _ in 0..steps {
            for vi in 0..v_count {
                let nbrs = &neighbors[vi];
                let diffused = if nbrs.is_empty() {
                    heat[bi][vi]
                } else {
                    let sum: f32 = nbrs.iter().map(|&ni| heat[bi][ni]).sum();
                    sum / (nbrs.len() as f32)
                };
                let c = confidence[vi];
                scratch[vi] = diffused * (1.0 - c) + source[bi][vi] * c;
            }
            heat[bi].copy_from_slice(&scratch);
        }
    }

    // Pick top 4 bone influences per vertex and normalize.
    let mut influences = Vec::with_capacity(v_count);
    let mut ranked = Vec::with_capacity(b_count);
    for vi in 0..v_count {
        ranked.clear();
        for (bi, heat_row) in heat.iter().enumerate() {
            ranked.push((bi as u16, heat_row[vi]));
        }
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut inf = SkinInfluence {
            joints: [0; 4],
            weights: [0.0; 4],
        };
        for (slot, &(j, w)) in ranked.iter().take(4).enumerate() {
            inf.joints[slot] = j;
            inf.weights[slot] = w;
        }
        inf.normalize();
        influences.push(inf);
    }

    Ok(SkinWeights { influences })
}

/// Apply an interactive weight-painting brush to `weights`, maintaining normalized
/// 4-bone weights per vertex. Returns the number of modified vertices.
///
/// # Errors
/// Returns an error if `weights` length does not match `mesh.vertices.len()`.
#[allow(clippy::cast_precision_loss)]
pub fn paint_weight(
    mesh: &BMesh,
    weights: &mut SkinWeights,
    brush: &WeightBrush,
) -> Result<usize, String> {
    if weights.influences.len() != mesh.vertices.len() {
        return Err(format!(
            "skin weights length ({}) does not match mesh vertices ({})",
            weights.influences.len(),
            mesh.vertices.len()
        ));
    }
    if brush.radius <= 1e-6 || brush.strength <= 1e-6 {
        return Ok(0);
    }

    let center = Vec3::from_array(brush.center);
    let strength = brush.strength.clamp(0.0, 1.0);
    let target_val = brush.value.clamp(0.0, 1.0);
    let neighbors = if brush.op == WeightBrushOp::Smooth {
        Some(vertex_neighbors(mesh))
    } else {
        None
    };
    let snapshot: Vec<f32> = weights
        .influences
        .iter()
        .map(|inf| inf.weight_of(brush.bone_index))
        .collect();

    let mut modified = 0usize;
    for (vi, v) in mesh.vertices.iter().enumerate() {
        let p = Vec3::from_array(v.position);
        let dist = p.distance(center);
        let falloff = crate::sculpt::brush_falloff(dist, brush.radius);
        if falloff <= 0.0 {
            continue;
        }
        let alpha = falloff * strength;
        let cur = snapshot[vi];
        let next = match brush.op {
            WeightBrushOp::Add => (cur + alpha * target_val).clamp(0.0, 1.0),
            WeightBrushOp::Subtract => (cur - alpha * target_val).clamp(0.0, 1.0),
            WeightBrushOp::Replace => cur + (target_val - cur) * alpha,
            WeightBrushOp::Smooth => {
                let nbrs = neighbors
                    .as_ref()
                    .and_then(|all| all.get(vi))
                    .map_or(&[][..], Vec::as_slice);
                if nbrs.is_empty() {
                    cur
                } else {
                    let avg: f32 =
                        nbrs.iter().map(|&ni| snapshot[ni]).sum::<f32>() / nbrs.len() as f32;
                    cur + (avg - cur) * alpha
                }
            }
        };
        if (next - cur).abs() > 1e-6 {
            weights.influences[vi].set_bone_weight(brush.bone_index, next);
            modified += 1;
        }
    }

    Ok(modified)
}

/// Evaluate CPU linear blend skinning for a posed skeleton (`pose_world` matrices).
///
/// # Errors
/// Returns an error if counts mismatch.
pub fn skin_mesh_cpu(
    mesh: &BMesh,
    skeleton: &Skeleton,
    weights: &SkinWeights,
    pose_world: &[Mat4],
) -> Result<BMesh, String> {
    if weights.influences.len() != mesh.vertices.len() {
        return Err("weights count does not match mesh vertices".into());
    }
    if pose_world.len() != skeleton.bones.len() {
        return Err("pose_world count does not match skeleton bones".into());
    }
    let inv_binds = skeleton.inverse_bind_matrices();
    let skin_mats: Vec<Mat4> = pose_world
        .iter()
        .zip(&inv_binds)
        .map(|(&pose, &inv)| pose * inv)
        .collect();

    let mut out = mesh.clone();
    for (vi, v) in out.vertices.iter_mut().enumerate() {
        let inf = weights.influences[vi];
        let p = Vec3::from_array(v.position);
        let mut skinned = Vec3::ZERO;
        for slot in 0..4 {
            let w = inf.weights[slot];
            if w > 0.0 {
                if let Some(&m) = skin_mats.get(inf.joints[slot] as usize) {
                    skinned += m.transform_point3(p) * w;
                }
            }
        }
        v.position = skinned.to_array();
    }
    out.recompute_normals();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_arm_skeleton() -> Skeleton {
        let mut skel = Skeleton::default();
        let root = skel
            .add_bone(Bone {
                name: "Upper".into(),
                parent: None,
                head: [0.0, -1.0, 0.0],
                tail: [0.0, 0.0, 0.0],
                roll_deg: 0.0,
            })
            .unwrap();
        skel.add_bone(Bone {
            name: "Lower".into(),
            parent: Some(root),
            head: [0.0, 0.0, 0.0],
            tail: [0.0, 1.0, 0.0],
            roll_deg: 0.0,
        })
        .unwrap();
        skel
    }

    #[test]
    fn heat_diffusion_weights_are_normalized_and_localized() {
        let mesh = BMesh::cylinder(0.3, 2.0, 12);
        let skel = sample_arm_skeleton();
        let weights = auto_weight_heat_diffusion(&mesh, &skel, 20).unwrap();
        assert_eq!(weights.influences.len(), mesh.vertices.len());
        for inf in &weights.influences {
            let sum: f32 = inf.weights.iter().sum();
            assert!((sum - 1.0).abs() < 1e-4, "sum={sum}");
        }
        // Bottom vertices should favor bone 0 ("Upper"), top vertices bone 1 ("Lower").
        let mut bot_b0 = 0.0_f32;
        let mut top_b1 = 0.0_f32;
        for (v, inf) in mesh.vertices.iter().zip(&weights.influences) {
            if v.position[1] < -0.8 {
                bot_b0 += inf.weight_of(0);
            } else if v.position[1] > 0.8 {
                top_b1 += inf.weight_of(1);
            }
        }
        assert!(bot_b0 > 5.0);
        assert!(top_b1 > 5.0);
    }

    #[test]
    fn weight_painting_updates_and_preserves_normalization() {
        let mesh = BMesh::cylinder(0.3, 2.0, 12);
        let skel = sample_arm_skeleton();
        let mut weights = auto_weight_heat_diffusion(&mesh, &skel, 12).unwrap();
        let touched = paint_weight(
            &mesh,
            &mut weights,
            &WeightBrush {
                bone_index: 1,
                op: WeightBrushOp::Replace,
                center: [0.0, -0.9, 0.0],
                radius: 0.6,
                strength: 1.0,
                value: 0.9,
            },
        )
        .unwrap();
        assert!(touched > 0);
        for inf in &weights.influences {
            let sum: f32 = inf.weights.iter().sum();
            assert!((sum - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn cpu_skinning_deforms_rigged_mesh() {
        let mesh = BMesh::cylinder(0.25, 2.0, 8);
        let skel = sample_arm_skeleton();
        let weights = auto_weight_heat_diffusion(&mesh, &skel, 16).unwrap();
        let mut pose = skel.rest_world_matrices();
        // Rotate bone 1 by 45 degrees around Z.
        pose[1] = Mat4::from_rotation_z(45.0_f32.to_radians()) * pose[1];
        let deformed = skin_mesh_cpu(&mesh, &skel, &weights, &pose).unwrap();
        let moved = deformed
            .vertices
            .iter()
            .zip(&mesh.vertices)
            .any(|(a, b)| (a.position[0] - b.position[0]).abs() > 0.1);
        assert!(moved);
    }
}
