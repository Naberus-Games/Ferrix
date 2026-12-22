//! Inverse Kinematics (IK) solvers: analytic Two-Bone IK with pole vector
//! and iterative FABRIK for arbitrary-length skeletal chains.

use ferrix_core::prelude::{Quat, Vec3};
use serde::{Deserialize, Serialize};

/// Result of an analytic Two-Bone IK solve.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TwoBoneIkResult {
    pub root_pos: [f32; 3],
    pub mid_pos: [f32; 3],
    pub end_pos: [f32; 3],
    /// World orientation quaternion (XYZW) aligning +Y along `root -> mid`.
    pub upper_rot: [f32; 4],
    /// World orientation quaternion (XYZW) aligning +Y along `mid -> end`.
    pub lower_rot: [f32; 4],
    pub reached: bool,
}

/// Analytic law-of-cosines Two-Bone IK solver with a pole-vector bend hint.
///
/// Ideal for arms and legs: computes the exact elbow/knee hinge position and
/// upper/lower bone world orientations (`+Y` along each bone segment).
#[must_use]
pub fn solve_two_bone_ik(
    root: Vec3,
    upper_len: f32,
    lower_len: f32,
    target: Vec3,
    pole: Vec3,
) -> TwoBoneIkResult {
    let l1 = upper_len.max(1e-4);
    let l2 = lower_len.max(1e-4);
    let to_target = target - root;
    let raw_dist = to_target.length();
    let max_reach = (l1 + l2) * 0.9999;
    let min_reach = (l1 - l2).abs() + 1e-4;
    let reached = raw_dist <= max_reach + 1e-3 && raw_dist >= min_reach - 1e-3;
    let dist = raw_dist.clamp(min_reach, max_reach);

    let dir = if raw_dist > 1e-6 {
        to_target / raw_dist
    } else {
        Vec3::Y
    };

    // Orthogonalize pole direction against root->target axis.
    let mut bend_dir = pole - root;
    bend_dir -= dir * bend_dir.dot(dir);
    if bend_dir.length_squared() <= 1e-8 {
        // Fallback orthogonal vector if pole is collinear with target axis.
        let fallback = if dir.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
        bend_dir = dir.cross(fallback).cross(dir);
    }
    bend_dir = bend_dir.normalize_or_zero();

    // Law of cosines for angle at root between dir and upper bone.
    let cos_angle = ((l1 * l1 + dist * dist - l2 * l2) / (2.0 * l1 * dist)).clamp(-1.0, 1.0);
    let sin_angle = (1.0 - cos_angle * cos_angle).max(0.0).sqrt();

    let mid = root + dir * (l1 * cos_angle) + bend_dir * (l1 * sin_angle);
    let end = root + dir * dist;

    let upper_dir = (mid - root).normalize_or_zero();
    let lower_dir = (end - mid).normalize_or_zero();
    let upper_rot = Quat::from_rotation_arc(
        Vec3::Y,
        if upper_dir.length_squared() > 1e-6 {
            upper_dir
        } else {
            Vec3::Y
        },
    )
    .normalize();
    let lower_rot = Quat::from_rotation_arc(
        Vec3::Y,
        if lower_dir.length_squared() > 1e-6 {
            lower_dir
        } else {
            Vec3::Y
        },
    )
    .normalize();

    TwoBoneIkResult {
        root_pos: root.to_array(),
        mid_pos: mid.to_array(),
        end_pos: end.to_array(),
        upper_rot: upper_rot.to_array(),
        lower_rot: lower_rot.to_array(),
        reached,
    }
}

/// Result of an iterative FABRIK solve on an N-joint chain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FabrikResult {
    pub positions: Vec<[f32; 3]>,
    /// Per-segment world orientation quaternions (XYZW, length = `positions.len().saturating_sub(1)`).
    pub rotations: Vec<[f32; 4]>,
    pub iterations: usize,
    pub error: f32,
    pub reached: bool,
}

/// Forward And Backward Reaching Inverse Kinematics (FABRIK) for an arbitrary
/// chain of joint positions `joint_positions[0..n]` (fixed root at index 0,
/// end-effector at index `n - 1`).
#[must_use]
pub fn solve_fabrik(
    joint_positions: &[Vec3],
    target: Vec3,
    max_iterations: usize,
    tolerance: f32,
) -> FabrikResult {
    if joint_positions.len() < 2 {
        return FabrikResult {
            positions: joint_positions.iter().map(|v| (*v).to_array()).collect(),
            rotations: Vec::new(),
            iterations: 0,
            error: 0.0,
            reached: true,
        };
    }

    let n = joint_positions.len();
    let lengths: Vec<f32> = (0..(n - 1))
        .map(|i| {
            joint_positions[i]
                .distance(joint_positions[i + 1])
                .max(1e-5)
        })
        .collect();
    let total_len: f32 = lengths.iter().sum();
    let root = joint_positions[0];
    let tol = tolerance.max(1e-5);
    let max_iters = max_iterations.clamp(1, 256);

    let mut pos = joint_positions.to_vec();
    let mut iterations = 0usize;

    if root.distance(target) >= total_len {
        // Target is beyond full reach: stretch chain straight toward target.
        let dir = (target - root).normalize_or_zero();
        let dir = if dir.length_squared() > 1e-6 {
            dir
        } else {
            Vec3::Y
        };
        for i in 0..(n - 1) {
            pos[i + 1] = pos[i] + dir * lengths[i];
        }
        iterations = 1;
    } else {
        for iter in 0..max_iters {
            iterations = iter + 1;
            if pos[n - 1].distance(target) <= tol {
                break;
            }
            // Forward pass: pull end-effector to target.
            pos[n - 1] = target;
            for i in (0..(n - 1)).rev() {
                let dir = (pos[i] - pos[i + 1]).normalize_or_zero();
                let dir = if dir.length_squared() > 1e-6 {
                    dir
                } else {
                    Vec3::Y
                };
                pos[i] = pos[i + 1] + dir * lengths[i];
            }
            // Backward pass: re-anchor root and pull forward.
            pos[0] = root;
            for i in 0..(n - 1) {
                let dir = (pos[i + 1] - pos[i]).normalize_or_zero();
                let dir = if dir.length_squared() > 1e-6 {
                    dir
                } else {
                    Vec3::Y
                };
                pos[i + 1] = pos[i] + dir * lengths[i];
            }
        }
    }

    let error = pos[n - 1].distance(target);
    let rotations: Vec<[f32; 4]> = (0..(n - 1))
        .map(|i| {
            let dir = (pos[i + 1] - pos[i]).normalize_or_zero();
            let dir = if dir.length_squared() > 1e-6 {
                dir
            } else {
                Vec3::Y
            };
            Quat::from_rotation_arc(Vec3::Y, dir).normalize().to_array()
        })
        .collect();

    FabrikResult {
        positions: pos.into_iter().map(|v| v.to_array()).collect(),
        rotations,
        iterations,
        error,
        reached: error <= tol * 2.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_bone_ik_reaches_target_and_preserves_bone_lengths() {
        let root = Vec3::ZERO;
        let target = Vec3::new(1.0, 1.0, 0.0);
        let pole = Vec3::new(0.0, 0.5, 1.0);
        let res = solve_two_bone_ik(root, 1.0, 1.0, target, pole);
        assert!(res.reached);
        let mid = Vec3::from_array(res.mid_pos);
        let end = Vec3::from_array(res.end_pos);
        assert!((root.distance(mid) - 1.0).abs() < 1e-3);
        assert!((mid.distance(end) - 1.0).abs() < 1e-3);
        assert!(end.distance(target) < 1e-3);
        // Pole vector pushed elbow toward +Z.
        assert!(mid.z > 0.1);
    }

    #[test]
    fn fabrik_converges_on_four_bone_chain() {
        let joints = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 2.0, 0.0),
            Vec3::new(0.0, 3.0, 0.0),
        ];
        let target = Vec3::new(1.5, 1.5, 0.5);
        let res = solve_fabrik(&joints, target, 32, 1e-3);
        assert!(res.reached, "error={}", res.error);
        assert_eq!(res.positions.len(), 4);
        assert_eq!(res.rotations.len(), 3);
        // Check root stayed pinned and bone lengths preserved.
        assert_eq!(res.positions[0], [0.0, 0.0, 0.0]);
        for i in 0..3 {
            let a = Vec3::from_array(res.positions[i]);
            let b = Vec3::from_array(res.positions[i + 1]);
            assert!((a.distance(b) - 1.0).abs() < 1e-3);
        }
    }
}
