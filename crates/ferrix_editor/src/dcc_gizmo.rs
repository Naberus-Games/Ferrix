//! Interactive 3D viewport sculpting, skeletal rigging, weight painting, and IK
//! gizmo state, ray-casting, projection, and undo/redo history.
//!
//! Completely independent of GPUI so all math, hit-testing, strokes, skinning,
//! and IK solving are unit-testable headlessly.

use crate::transform::{Screen, ring_basis};
use ferrix_anim::ik::{FabrikResult, TwoBoneIkResult, solve_fabrik, solve_two_bone_ik};
use ferrix_bmesh::{
    BMesh,
    glb::{GlbAnimation, GlbMaterial, write_glb, write_skinned_glb},
    rig::{
        Bone, Skeleton, SkinWeights, WeightBrush, WeightBrushOp, auto_weight_heat_diffusion,
        paint_weight, skin_mesh_cpu,
    },
    sculpt::{
        DyntopoReport, RemeshReport, SculptBrush, SculptReport, SculptStroke, SymmetryAxis,
        apply_stroke, subdivide_region, voxel_remesh,
    },
};
use ferrix_core::prelude::{Transform, Vec3};
use glam::Vec2;
use serde::{Deserialize, Serialize};
use std::f32::consts::TAU;
use std::path::{Path, PathBuf};

const MAX_UNDO_HISTORY: usize = 64;
const BONE_JOINT_HIT_PX: f32 = 11.0;
const BONE_SEGMENT_HIT_PX: f32 = 8.5;
const IK_HANDLE_HIT_PX: f32 = 13.0;

/// Active 3D viewport DCC interaction mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewportDccMode {
    #[default]
    Object,
    Sculpt,
    Rig,
    WeightPaint,
    IkPose,
}

impl ViewportDccMode {
    pub const ALL: [Self; 5] = [
        Self::Object,
        Self::Sculpt,
        Self::Rig,
        Self::WeightPaint,
        Self::IkPose,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Object => "Object",
            Self::Sculpt => "Sculpt",
            Self::Rig => "Rig",
            Self::WeightPaint => "Weight",
            Self::IkPose => "IK Pose",
        }
    }

    #[must_use]
    pub const fn is_dcc(self) -> bool {
        !matches!(self, Self::Object)
    }
}

/// All available sculpting brushes in UI order.
pub const SCULPT_BRUSHES: [SculptBrush; 6] = [
    SculptBrush::Clay,
    SculptBrush::Flatten,
    SculptBrush::Pinch,
    SculptBrush::Grab,
    SculptBrush::Smooth,
    SculptBrush::Crease,
];

/// Human-readable label for a [`SculptBrush`].
#[must_use]
pub const fn sculpt_brush_label(brush: SculptBrush) -> &'static str {
    match brush {
        SculptBrush::Clay => "Clay",
        SculptBrush::Flatten => "Flatten",
        SculptBrush::Pinch => "Pinch",
        SculptBrush::Grab => "Grab",
        SculptBrush::Smooth => "Smooth",
        SculptBrush::Crease => "Crease",
    }
}

/// All available weight-painting brush operations in UI order.
pub const WEIGHT_BRUSH_OPS: [WeightBrushOp; 4] = [
    WeightBrushOp::Add,
    WeightBrushOp::Subtract,
    WeightBrushOp::Replace,
    WeightBrushOp::Smooth,
];

/// Human-readable label for a [`WeightBrushOp`].
#[must_use]
pub const fn weight_op_label(op: WeightBrushOp) -> &'static str {
    match op {
        WeightBrushOp::Add => "Add",
        WeightBrushOp::Subtract => "Sub",
        WeightBrushOp::Replace => "Replace",
        WeightBrushOp::Smooth => "Smooth",
    }
}

/// Inverse kinematics solver algorithm for `ViewportDccMode::IkPose`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum IkSolverKind {
    #[default]
    TwoBone,
    Fabrik,
}

impl IkSolverKind {
    pub const ALL: [Self; 2] = [Self::TwoBone, Self::Fabrik];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TwoBone => "Two-Bone",
            Self::Fabrik => "FABRIK",
        }
    }
}

/// Result of ray-casting a viewport ray against the active [`BMesh`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)]
pub struct MeshRayHit {
    /// Hit position in world space.
    pub world_pos: Vec3,
    /// Surface normal in world space (normalized).
    pub world_normal: Vec3,
    /// Hit position in mesh-local space.
    pub local_pos: Vec3,
    /// Surface normal in mesh-local space (normalized).
    pub local_normal: Vec3,
    /// Ray parameter distance in world space.
    pub distance: f32,
    /// Triangle index in `mesh.to_triangles()`.
    pub triangle_index: usize,
}

/// Interactive handle on a skeletal bone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoneHandle {
    Head(usize),
    Tail(usize),
    Segment(usize),
}

impl BoneHandle {
    #[must_use]
    pub const fn bone_index(self) -> usize {
        match self {
            Self::Head(i) | Self::Tail(i) | Self::Segment(i) => i,
        }
    }
}

/// Interactive handle in IK Pose mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IkHandle {
    Target,
    Pole,
}

/// 2D viewport projection of a bone for overlay rendering.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
pub struct ProjectedBone {
    pub index: usize,
    pub name: String,
    pub parent: Option<usize>,
    pub head_2d: Vec2,
    pub tail_2d: Vec2,
    pub head_3d: Vec3,
    pub tail_3d: Vec3,
    pub selected: bool,
    pub hover: Option<BoneHandle>,
}

/// 2D viewport projection of a vertex's skin weight for heatmap visualization.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)]
pub struct WeightHeatmapDot {
    pub vertex_index: usize,
    pub pos_2d: Vec2,
    pub weight: f32,
    /// Packed `0xRRGGBBAA` color.
    pub color_rgba: u32,
}

/// 2D viewport projection of IK handles and solved chain.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectedIkGizmo {
    pub target_2d: Option<Vec2>,
    pub pole_2d: Option<Vec2>,
    pub chain_2d: Vec<Vec2>,
    pub hovered: Option<IkHandle>,
    pub active: Option<IkHandle>,
    pub reached: bool,
}

/// Configurable sculpting brush settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SculptSettings {
    pub brush: SculptBrush,
    pub radius: f32,
    pub strength: f32,
    /// Falloff softness multiplier in `[0.25, 2.0]` (1.0 = default quartic).
    pub falloff: f32,
    pub symmetry: SymmetryAxis,
    pub dyntopo_max_edge: f32,
    pub voxel_size: f32,
}

impl Default for SculptSettings {
    fn default() -> Self {
        Self {
            brush: SculptBrush::Clay,
            radius: 0.45,
            strength: 0.5,
            falloff: 1.0,
            symmetry: SymmetryAxis {
                x: true,
                y: false,
                z: false,
            },
            dyntopo_max_edge: 0.35,
            voxel_size: 0.25,
        }
    }
}

/// Configurable weight-painting brush settings.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeightPaintSettings {
    pub op: WeightBrushOp,
    pub radius: f32,
    pub strength: f32,
    pub value: f32,
    pub auto_weight_iterations: usize,
}

impl Default for WeightPaintSettings {
    fn default() -> Self {
        Self {
            op: WeightBrushOp::Add,
            radius: 0.5,
            strength: 0.65,
            value: 1.0,
            auto_weight_iterations: 20,
        }
    }
}

/// Undo/redo snapshot covering mesh, skeleton, weights, and IK pose state.
#[derive(Clone, Debug, PartialEq)]
struct DccSnapshot {
    mesh: BMesh,
    skeleton: Skeleton,
    weights: Option<SkinWeights>,
    selected_bone: Option<usize>,
    ik_target: Vec3,
    ik_pole: Vec3,
    ik_chain: Vec<usize>,
}

/// Active pointer drag gesture inside DCC mode.
#[derive(Clone, Debug)]
enum ActiveDrag {
    Sculpt {
        snapshot: DccSnapshot,
        last_local: Vec3,
        grab_origin_world: Vec3,
        grab_plane_normal: Vec3,
        changed: bool,
    },
    Bone {
        snapshot: DccSnapshot,
        handle: BoneHandle,
        plane_origin: Vec3,
        plane_normal: Vec3,
        start_hit: Vec3,
        orig_head: Vec3,
        orig_tail: Vec3,
        changed: bool,
    },
    WeightPaint {
        snapshot: DccSnapshot,
        changed: bool,
    },
    Ik {
        snapshot: DccSnapshot,
        handle: IkHandle,
        plane_origin: Vec3,
        plane_normal: Vec3,
        start_hit: Vec3,
        orig_pos: Vec3,
        changed: bool,
    },
}

/// Master state for interactive 3D viewport sculpting, rigging, weight painting,
/// and IK posing.
#[derive(Clone, Debug)]
pub struct DccViewportState {
    pub mode: ViewportDccMode,
    /// World transform of the active DCC mesh/armature object.
    pub mesh_transform: Transform,
    /// Active editable B-Rep mesh.
    pub mesh: BMesh,
    /// Active skeletal armature.
    pub skeleton: Skeleton,
    /// Per-vertex skinning weights aligned with `mesh.vertices`.
    pub weights: Option<SkinWeights>,
    /// Currently selected bone index in `skeleton.bones`.
    pub selected_bone: Option<usize>,
    /// Sculpting brush parameters.
    pub sculpt: SculptSettings,
    /// Weight-painting brush parameters.
    pub weight_paint: WeightPaintSettings,
    /// Active IK solver algorithm.
    pub ik_solver: IkSolverKind,
    /// Ordered bone indices forming the active IK chain (root -> end).
    pub ik_chain: Vec<usize>,
    /// World-space IK end-effector target handle position.
    pub ik_target: Vec3,
    /// World-space IK pole-vector bend hint handle position.
    pub ik_pole: Vec3,
    /// Most recent solved IK joint positions (in mesh-local space).
    pub solved_ik_joints: Vec<Vec3>,
    /// Whether the last IK solve reached the target.
    pub ik_reached: bool,
    /// Current surface hit under the cursor (`Sculpt` / `WeightPaint`).
    pub hover_hit: Option<MeshRayHit>,
    /// Currently hovered bone handle (Rig mode).
    pub hover_bone: Option<BoneHandle>,
    /// Currently hovered IK handle (IK Pose mode).
    pub hover_ik: Option<IkHandle>,
    /// Human-readable status or error message for the tool strip.
    pub status: String,
    /// Monotonic counter incremented whenever mesh/rig/pose changes (for viewport sync).
    pub revision: u64,
    active_drag: Option<ActiveDrag>,
    undo_stack: Vec<DccSnapshot>,
    redo_stack: Vec<DccSnapshot>,
}

impl Default for DccViewportState {
    fn default() -> Self {
        let mesh = BMesh::sphere(1.0, 12, 18);
        let skeleton = default_armature();
        let ik_chain: Vec<usize> = (0..skeleton.bones.len()).collect();
        let ik_target = skeleton
            .bones
            .last()
            .map_or(Vec3::new(0.0, 1.0, 0.0), |b| Vec3::from_array(b.tail));
        let ik_pole = Vec3::new(0.0, 0.25, 1.2);
        Self {
            mode: ViewportDccMode::Object,
            mesh_transform: Transform::IDENTITY,
            mesh,
            skeleton,
            weights: None,
            selected_bone: Some(0),
            sculpt: SculptSettings::default(),
            weight_paint: WeightPaintSettings::default(),
            ik_solver: IkSolverKind::TwoBone,
            ik_chain,
            ik_target,
            ik_pole,
            solved_ik_joints: Vec::new(),
            ik_reached: true,
            hover_hit: None,
            hover_bone: None,
            hover_ik: None,
            status: "Ready".into(),
            revision: 0,
            active_drag: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }
}

/// Build a starter 2-bone vertical armature (`Root` -> `Upper`).
#[must_use]
pub fn default_armature() -> Skeleton {
    let mut skel = Skeleton::default();
    if let Ok(root) = skel.add_bone(Bone {
        name: "Root".into(),
        parent: None,
        head: [0.0, -0.8, 0.0],
        tail: [0.0, 0.0, 0.0],
        roll_deg: 0.0,
    }) {
        let _ = skel.add_bone(Bone {
            name: "Upper".into(),
            parent: Some(root),
            head: [0.0, 0.0, 0.0],
            tail: [0.0, 0.8, 0.0],
            roll_deg: 0.0,
        });
    }
    skel
}

/// Map a normalized bone weight in `[0, 1]` to a classic DCC heatmap RGBA color
/// (`0xRRGGBBAA`): blue (0.0) -> cyan (0.25) -> green (0.5) -> yellow (0.75) -> red (1.0).
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn weight_to_heatmap_rgba(weight: f32) -> u32 {
    let w = weight.clamp(0.0, 1.0);
    let (r, g, b) = if w < 0.25 {
        let t = w / 0.25;
        (0.08, 0.25 + 0.75 * t, 1.0)
    } else if w < 0.5 {
        let t = (w - 0.25) / 0.25;
        (0.08, 1.0, 1.0 - t)
    } else if w < 0.75 {
        let t = (w - 0.5) / 0.25;
        (t, 1.0, 0.05)
    } else {
        let t = (w - 0.75) / 0.25;
        (1.0, 1.0 - t * 0.85, 0.05)
    };
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    let alpha = if w <= 1e-3 { 0x88 } else { 0xee };
    (to_u8(r) << 24) | (to_u8(g) << 16) | (to_u8(b) << 8) | alpha
}

fn segment_distance_2d(point: Vec2, start: Vec2, end: Vec2) -> f32 {
    let delta = end - start;
    let len_sq = delta.length_squared();
    if len_sq < 1e-6 {
        return point.distance(start);
    }
    let t = ((point - start).dot(delta) / len_sq).clamp(0.0, 1.0);
    point.distance(start + delta * t)
}

/// Möller–Trumbore ray-vs-triangle intersection returning `(t, geometric_normal)`.
#[allow(clippy::many_single_char_names)]
fn ray_triangle_intersect(
    ray_o: Vec3,
    ray_d: Vec3,
    a: Vec3,
    b: Vec3,
    c: Vec3,
) -> Option<(f32, Vec3)> {
    let e1 = b - a;
    let e2 = c - a;
    let h = ray_d.cross(e2);
    let det = e1.dot(h);
    if det.abs() < 1e-7 {
        return None;
    }
    let inv_det = 1.0 / det;
    let s = ray_o - a;
    let u = inv_det * s.dot(h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = inv_det * ray_d.dot(q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = inv_det * e2.dot(q);
    if t <= 1e-5 {
        return None;
    }
    let mut normal = e1.cross(e2).normalize_or_zero();
    if normal.dot(ray_d) > 0.0 {
        normal = -normal;
    }
    Some((t, normal))
}

/// Raycast a screen pixel `pos` against `mesh` placed at `transform`.
#[must_use]
pub fn raycast_mesh(
    screen: Screen,
    pos: Vec2,
    mesh: &BMesh,
    transform: Transform,
) -> Option<MeshRayHit> {
    let tris = mesh.to_triangles();
    if tris.positions.is_empty() || tris.indices.len() < 3 {
        return None;
    }
    let (world_origin, world_dir) = screen.ray(pos);
    let model = transform.matrix();
    let inv_model = model.inverse();
    let local_origin = inv_model.transform_point3(world_origin);
    let local_dir = inv_model.transform_vector3(world_dir).normalize_or_zero();
    if local_dir.length_squared() < 1e-8 {
        return None;
    }

    let mut best: Option<(f32, Vec3, Vec3, usize)> = None;
    let tri_count = tris.indices.len() / 3;
    for t_idx in 0..tri_count {
        let i0 = tris.indices[t_idx * 3] as usize;
        let i1 = tris.indices[t_idx * 3 + 1] as usize;
        let i2 = tris.indices[t_idx * 3 + 2] as usize;
        let a = Vec3::from_array(tris.positions[i0]);
        let b = Vec3::from_array(tris.positions[i1]);
        let c = Vec3::from_array(tris.positions[i2]);
        if let Some((t_local, n_local)) = ray_triangle_intersect(local_origin, local_dir, a, b, c) {
            let local_hit = local_origin + local_dir * t_local;
            let world_hit = model.transform_point3(local_hit);
            let dist_world = world_hit.distance(world_origin);
            if best.is_none_or(|(best_d, _, _, _)| dist_world < best_d) {
                best = Some((dist_world, local_hit, n_local, t_idx));
            }
        }
    }

    let (distance, local_pos, local_normal, triangle_index) = best?;
    let world_pos = model.transform_point3(local_pos);
    let world_normal = model.transform_vector3(local_normal).normalize_or_zero();
    Some(MeshRayHit {
        world_pos,
        world_normal: if world_normal.length_squared() > 1e-6 {
            world_normal
        } else {
            Vec3::Y
        },
        local_pos,
        local_normal,
        distance,
        triangle_index,
    })
}

/// Project a 3D tangent-plane brush ring onto the viewport as 2D polygon points.
#[must_use]
pub fn project_brush_ring(
    screen: Screen,
    center_world: Vec3,
    normal_world: Vec3,
    radius_world: f32,
    segments: usize,
) -> Vec<Vec2> {
    let segs = segments.max(12);
    let normal = if normal_world.length_squared() > 1e-6 {
        normal_world.normalize()
    } else {
        Vec3::Y
    };
    let (u, v) = ring_basis(normal);
    let mut pts = Vec::with_capacity(segs + 1);
    for i in 0..=segs {
        #[allow(clippy::cast_precision_loss)]
        let theta = TAU * (i as f32 / segs as f32);
        let (sin, cos) = theta.sin_cos();
        let p3 = center_world + (u * cos + v * sin) * radius_world;
        if let Some(p2) = screen.project(p3) {
            pts.push(p2);
        }
    }
    pts
}

impl DccViewportState {
    /// Create a new DCC gizmo state with a custom mesh and transform.
    #[must_use]
    #[allow(dead_code)]
    pub fn with_mesh(mesh: BMesh, transform: Transform) -> Self {
        let mut state = Self {
            mesh,
            mesh_transform: transform,
            ..Self::default()
        };
        state.sync_ik_handles_from_chain();
        state
    }

    /// Switch the active viewport DCC mode and clear transient drag/hover state.
    pub fn set_mode(&mut self, mode: ViewportDccMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.active_drag = None;
        self.hover_hit = None;
        self.hover_bone = None;
        self.hover_ik = None;
        if mode == ViewportDccMode::IkPose {
            self.ensure_ik_chain();
            self.sync_ik_handles_from_chain();
        }
        if mode == ViewportDccMode::WeightPaint && self.weights.is_none() {
            let _ = self.auto_weight(self.weight_paint.auto_weight_iterations);
        }
        self.status = format!("{} mode", mode.label());
    }

    /// Returns `true` when any interactive DCC mode (`Sculpt`, `Rig`, `WeightPaint`, `IkPose`) is active.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.mode.is_dcc()
    }

    /// Returns `true` if a pointer drag is currently in progress.
    #[must_use]
    pub const fn has_active_drag(&self) -> bool {
        self.active_drag.is_some()
    }

    /// Cancel an active drag gesture, restoring the pre-drag snapshot if modified.
    pub fn cancel_interaction(&mut self) {
        if let Some(drag) = self.active_drag.take() {
            let (snapshot, changed) = match drag {
                ActiveDrag::Sculpt {
                    snapshot, changed, ..
                }
                | ActiveDrag::Bone {
                    snapshot, changed, ..
                }
                | ActiveDrag::WeightPaint { snapshot, changed }
                | ActiveDrag::Ik {
                    snapshot, changed, ..
                } => (snapshot, changed),
            };
            if changed {
                self.restore(snapshot);
            }
            self.status = "Cancelled DCC edit".into();
        }
    }

    /// Concise status summary for the editor status bar.
    #[must_use]
    pub fn status_text(&self) -> String {
        format!("[{}] {}", self.mode.label(), self.status)
    }

    /// Save the current mesh (or rigged/skinned mesh in Rig/WeightPaint/IkPose mode)
    /// into `<project_root>/assets/`.
    ///
    /// # Errors
    /// Returns validation, auto-weight, or filesystem errors.
    pub fn save_glb(&mut self, project_root: &Path) -> Result<PathBuf, String> {
        let assets_dir = project_root.join("assets");
        match self.mode {
            ViewportDccMode::Rig | ViewportDccMode::WeightPaint | ViewportDccMode::IkPose => {
                let path = assets_dir.join("dcc_rigged.glb");
                self.save_skinned_glb(&path, &[])?;
                Ok(path)
            }
            ViewportDccMode::Object | ViewportDccMode::Sculpt => {
                let path = assets_dir.join("dcc_sculpt.glb");
                self.save_mesh_glb(&path)?;
                Ok(path)
            }
        }
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    fn snapshot(&self) -> DccSnapshot {
        DccSnapshot {
            mesh: self.mesh.clone(),
            skeleton: self.skeleton.clone(),
            weights: self.weights.clone(),
            selected_bone: self.selected_bone,
            ik_target: self.ik_target,
            ik_pole: self.ik_pole,
            ik_chain: self.ik_chain.clone(),
        }
    }

    fn restore(&mut self, snap: DccSnapshot) {
        self.mesh = snap.mesh;
        self.skeleton = snap.skeleton;
        self.weights = snap.weights;
        self.selected_bone = snap.selected_bone;
        self.ik_target = snap.ik_target;
        self.ik_pole = snap.ik_pole;
        self.ik_chain = snap.ik_chain;
        self.revision = self.revision.wrapping_add(1);
    }

    fn push_undo(&mut self, snap: DccSnapshot) {
        if self.undo_stack.len() >= MAX_UNDO_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(snap);
        self.redo_stack.clear();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Undo the last sculpt, rig, weight-paint, or IK edit.
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.redo_stack.push(current);
        self.restore(prev);
        self.status = "Undid DCC edit".into();
        true
    }

    /// Redo the last undone DCC edit.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.undo_stack.push(current);
        self.restore(next);
        self.status = "Redid DCC edit".into();
        true
    }

    /// World-space position for a mesh-local point.
    #[must_use]
    pub fn local_to_world(&self, local: Vec3) -> Vec3 {
        self.mesh_transform.matrix().transform_point3(local)
    }

    /// Mesh-local position for a world-space point.
    #[must_use]
    pub fn world_to_local(&self, world: Vec3) -> Vec3 {
        self.mesh_transform
            .matrix()
            .inverse()
            .transform_point3(world)
    }

    // =========================================================================
    // Unified viewport pointer dispatch
    // =========================================================================

    /// Handle viewport pointer hover or active drag movement.
    /// Returns `true` if the DCC gizmo consumed the event or changed visual state.
    pub fn pointer_move(&mut self, screen: Screen, local_pos: Vec2, pressed: bool) -> bool {
        if !self.mode.is_dcc() {
            return false;
        }
        if pressed && self.active_drag.is_some() {
            return match self.mode {
                ViewportDccMode::Sculpt => self.update_sculpt_stroke(screen, local_pos).is_some(),
                ViewportDccMode::Rig => self.update_bone_drag(screen, local_pos),
                ViewportDccMode::WeightPaint => {
                    self.update_weight_stroke(screen, local_pos).is_some()
                }
                ViewportDccMode::IkPose => self.update_ik_drag(screen, local_pos),
                ViewportDccMode::Object => false,
            };
        }
        if !pressed && self.active_drag.is_some() {
            let _ = self.pointer_up(screen, local_pos);
        }
        match self.mode {
            ViewportDccMode::Sculpt | ViewportDccMode::WeightPaint => {
                let hit = raycast_mesh(screen, local_pos, &self.mesh, self.mesh_transform);
                let changed = self.hover_hit != hit;
                self.hover_hit = hit;
                changed
            }
            ViewportDccMode::Rig => {
                let hit = self.hit_test_bone(screen, local_pos);
                let changed = self.hover_bone != hit;
                self.hover_bone = hit;
                changed
            }
            ViewportDccMode::IkPose => {
                let hit = self.hit_test_ik_handle(screen, local_pos);
                let changed = self.hover_ik != hit;
                self.hover_ik = hit;
                changed
            }
            ViewportDccMode::Object => false,
        }
    }

    /// Handle viewport primary pointer press. Returns `true` if consumed.
    pub fn pointer_down(&mut self, screen: Screen, local_pos: Vec2) -> bool {
        match self.mode {
            ViewportDccMode::Object => false,
            ViewportDccMode::Sculpt => self.begin_sculpt_stroke(screen, local_pos),
            ViewportDccMode::Rig => self.begin_bone_drag(screen, local_pos),
            ViewportDccMode::WeightPaint => self.begin_weight_stroke(screen, local_pos),
            ViewportDccMode::IkPose => self.begin_ik_drag(screen, local_pos),
        }
    }

    /// Handle viewport primary pointer release. Returns `true` if a drag ended.
    pub fn pointer_up(&mut self, _screen: Screen, _local_pos: Vec2) -> bool {
        match self.mode {
            ViewportDccMode::Object => false,
            ViewportDccMode::Sculpt => self.end_sculpt_stroke(),
            ViewportDccMode::Rig => self.end_bone_drag(),
            ViewportDccMode::WeightPaint => self.end_weight_stroke(),
            ViewportDccMode::IkPose => self.end_ik_drag(),
        }
    }

    // =========================================================================
    // Sculpt Mode
    // =========================================================================

    /// Apply a single sculpting brush dab at a mesh-local position and delta,
    /// recording an undo snapshot.
    #[allow(dead_code)]
    pub fn apply_sculpt_stroke_at(
        &mut self,
        local_center: Vec3,
        local_delta: Vec3,
    ) -> SculptReport {
        let snap = self.snapshot();
        let report = self.apply_sculpt_stroke_raw(local_center, local_delta);
        if report.affected_vertices > 0 {
            self.push_undo(snap);
            self.status = format!(
                "{}: {} verts (max {:.3})",
                sculpt_brush_label(self.sculpt.brush),
                report.affected_vertices,
                report.max_displacement
            );
        }
        report
    }

    fn apply_sculpt_stroke_raw(&mut self, local_center: Vec3, local_delta: Vec3) -> SculptReport {
        let effective_radius =
            (self.sculpt.radius * self.sculpt.falloff.clamp(0.25, 2.0)).max(0.02);
        let stroke = SculptStroke {
            brush: self.sculpt.brush,
            center: local_center.to_array(),
            delta: local_delta.to_array(),
            radius: effective_radius,
            strength: self.sculpt.strength.clamp(-4.0, 4.0),
            symmetry: self.sculpt.symmetry,
        };
        apply_stroke(&mut self.mesh, &stroke)
    }

    /// Begin an interactive sculpt drag stroke from viewport pixel `pos`.
    pub fn begin_sculpt_stroke(&mut self, screen: Screen, pos: Vec2) -> bool {
        let Some(hit) = raycast_mesh(screen, pos, &self.mesh, self.mesh_transform) else {
            return false;
        };
        self.hover_hit = Some(hit);
        let snapshot = self.snapshot();
        let view_dir = -screen.ray(screen.size * 0.5).1;
        let mut changed = false;

        if self.sculpt.brush != SculptBrush::Grab {
            let report = self.apply_sculpt_stroke_raw(hit.local_pos, Vec3::ZERO);
            if report.affected_vertices > 0 {
                changed = true;
                self.revision = self.revision.wrapping_add(1);
                self.status = format!(
                    "{}: {} verts",
                    sculpt_brush_label(self.sculpt.brush),
                    report.affected_vertices
                );
            }
        }

        self.active_drag = Some(ActiveDrag::Sculpt {
            snapshot,
            last_local: hit.local_pos,
            grab_origin_world: hit.world_pos,
            grab_plane_normal: view_dir,
            changed,
        });
        true
    }

    /// Continue an active sculpt drag stroke at viewport pixel `pos`.
    pub fn update_sculpt_stroke(&mut self, screen: Screen, pos: Vec2) -> Option<SculptReport> {
        let (last_local, grab_origin_world, grab_plane_normal) = match &self.active_drag {
            Some(ActiveDrag::Sculpt {
                last_local,
                grab_origin_world,
                grab_plane_normal,
                ..
            }) => (*last_local, *grab_origin_world, *grab_plane_normal),
            _ => return None,
        };

        let (center_local, delta_local, new_grab_world) = if self.sculpt.brush == SculptBrush::Grab
        {
            let plane_hit = screen.intersect_plane(pos, grab_origin_world, grab_plane_normal)?;
            let new_local = self.world_to_local(plane_hit);
            let delta = new_local - last_local;
            if delta.length_squared() < 1e-8 {
                return None;
            }
            (last_local, delta, plane_hit)
        } else {
            let hit = raycast_mesh(screen, pos, &self.mesh, self.mesh_transform)?;
            self.hover_hit = Some(hit);
            let delta = hit.local_pos - last_local;
            (hit.local_pos, delta, hit.world_pos)
        };

        let report = self.apply_sculpt_stroke_raw(center_local, delta_local);
        if let Some(ActiveDrag::Sculpt {
            last_local: prev,
            grab_origin_world: grab_o,
            changed,
            ..
        }) = &mut self.active_drag
        {
            *prev = if self.sculpt.brush == SculptBrush::Grab {
                center_local + delta_local
            } else {
                center_local
            };
            *grab_o = new_grab_world;
            if report.affected_vertices > 0 {
                *changed = true;
                self.revision = self.revision.wrapping_add(1);
                self.status = format!(
                    "{}: {} verts (max {:.3})",
                    sculpt_brush_label(self.sculpt.brush),
                    report.affected_vertices,
                    report.max_displacement
                );
            }
        }
        Some(report)
    }

    /// End the active sculpt stroke and push an undo snapshot if the mesh changed.
    pub fn end_sculpt_stroke(&mut self) -> bool {
        let Some(ActiveDrag::Sculpt {
            snapshot, changed, ..
        }) = self.active_drag.take()
        else {
            return false;
        };
        if changed {
            self.push_undo(snapshot);
        }
        true
    }

    /// Trigger dynamic topology local subdivision around `center` (or hover hit / mesh origin).
    pub fn trigger_dyntopo_subdivide(&mut self, center_local: Option<[f32; 3]>) -> DyntopoReport {
        let center = center_local
            .or_else(|| self.hover_hit.map(|h| h.local_pos.to_array()))
            .unwrap_or([0.0, 0.0, 0.0]);
        let snap = self.snapshot();
        let report = subdivide_region(
            &mut self.mesh,
            center,
            self.sculpt.radius.max(0.1) * 1.5,
            self.sculpt.dyntopo_max_edge.max(0.05),
        );
        if report.split_faces > 0 {
            // Topology changed: invalidate stale skin weights length.
            self.weights = None;
            self.push_undo(snap);
            self.status = format!(
                "Dyntopo: +{} verts ({} faces)",
                report.added_vertices, report.total_faces
            );
        } else {
            self.status = "Dyntopo: edges already below target length".into();
        }
        report
    }

    /// Trigger Surface Nets voxel remeshing of the active mesh with undo support.
    ///
    /// # Errors
    /// Returns an error if voxel remeshing fails (e.g., empty or open mesh).
    pub fn trigger_voxel_remesh(&mut self) -> Result<RemeshReport, String> {
        let snap = self.snapshot();
        let (remeshed, report) = voxel_remesh(&self.mesh, self.sculpt.voxel_size)?;
        self.mesh = remeshed;
        self.weights = None;
        self.push_undo(snap);
        self.status = format!(
            "Voxel Remesh: {} verts, {} quads",
            report.vertices, report.faces
        );
        Ok(report)
    }

    /// Export the current sculpted mesh as a binary glTF 2.0 `.glb` file.
    ///
    /// # Errors
    /// Returns mesh validation or filesystem errors.
    pub fn save_mesh_glb(&mut self, path: &Path) -> Result<(), String> {
        write_glb(&self.mesh, GlbMaterial::default(), path)?;
        self.status = format!("Saved GLB: {}", path.display());
        Ok(())
    }

    // =========================================================================
    // Rig & Weight Paint Modes
    // =========================================================================

    /// Project all skeleton bones onto the viewport for overlay rendering.
    #[must_use]
    pub fn project_bones(&self, screen: Screen) -> Vec<ProjectedBone> {
        let mut out = Vec::with_capacity(self.skeleton.bones.len());
        for (i, bone) in self.skeleton.bones.iter().enumerate() {
            let head_3d = self.local_to_world(Vec3::from_array(bone.head));
            let tail_3d = self.local_to_world(Vec3::from_array(bone.tail));
            let (Some(head_2d), Some(tail_2d)) = (screen.project(head_3d), screen.project(tail_3d))
            else {
                continue;
            };
            out.push(ProjectedBone {
                index: i,
                name: bone.name.clone(),
                parent: bone.parent,
                head_2d,
                tail_2d,
                head_3d,
                tail_3d,
                selected: self.selected_bone == Some(i),
                hover: self.hover_bone.filter(|h| h.bone_index() == i),
            });
        }
        out
    }

    /// Hit-test skeletal bone head/tail joints and segments in screen space.
    #[must_use]
    pub fn hit_test_bone(&self, screen: Screen, pos: Vec2) -> Option<BoneHandle> {
        let eye = screen.camera.eye();
        // Priority 1: Joint spheres (Tail then Head so child tails are easy to grab).
        let mut best_joint: Option<(f32, f32, BoneHandle)> = None;
        for (i, bone) in self.skeleton.bones.iter().enumerate() {
            let tail_3d = self.local_to_world(Vec3::from_array(bone.tail));
            if let Some(tail_2d) = screen.project(tail_3d) {
                let d = pos.distance(tail_2d);
                if d <= BONE_JOINT_HIT_PX {
                    let depth = eye.distance_squared(tail_3d);
                    if best_joint.is_none_or(|(bd, bdepth, _)| {
                        d < bd - 1.5 || ((d - bd).abs() <= 1.5 && depth < bdepth)
                    }) {
                        best_joint = Some((d, depth, BoneHandle::Tail(i)));
                    }
                }
            }
            let head_3d = self.local_to_world(Vec3::from_array(bone.head));
            if let Some(head_2d) = screen.project(head_3d) {
                let d = pos.distance(head_2d);
                if d <= BONE_JOINT_HIT_PX {
                    let depth = eye.distance_squared(head_3d);
                    if best_joint.is_none_or(|(bd, bdepth, _)| {
                        d < bd - 1.5 || ((d - bd).abs() <= 1.5 && depth < bdepth)
                    }) {
                        best_joint = Some((d, depth, BoneHandle::Head(i)));
                    }
                }
            }
        }
        if let Some((_, _, handle)) = best_joint {
            return Some(handle);
        }

        // Priority 2: Bone segments.
        let mut best_seg: Option<(f32, f32, usize)> = None;
        for (i, bone) in self.skeleton.bones.iter().enumerate() {
            let head_3d = self.local_to_world(Vec3::from_array(bone.head));
            let tail_3d = self.local_to_world(Vec3::from_array(bone.tail));
            let (Some(h2), Some(t2)) = (screen.project(head_3d), screen.project(tail_3d)) else {
                continue;
            };
            let d = segment_distance_2d(pos, h2, t2);
            if d <= BONE_SEGMENT_HIT_PX {
                let depth = eye.distance_squared((head_3d + tail_3d) * 0.5);
                if best_seg.is_none_or(|(bd, bdepth, _)| {
                    d < bd - 1.5 || ((d - bd).abs() <= 1.5 && depth < bdepth)
                }) {
                    best_seg = Some((d, depth, i));
                }
            }
        }
        best_seg.map(|(_, _, i)| BoneHandle::Segment(i))
    }

    /// Select a bone by index (if valid).
    pub fn select_bone(&mut self, index: Option<usize>) {
        self.selected_bone = index.filter(|&i| i < self.skeleton.bones.len());
    }

    /// Begin dragging a bone head, tail, or entire segment.
    pub fn begin_bone_drag(&mut self, screen: Screen, pos: Vec2) -> bool {
        let Some(handle) = self.hit_test_bone(screen, pos) else {
            return false;
        };
        let idx = handle.bone_index();
        let Some(bone) = self.skeleton.bones.get(idx) else {
            return false;
        };
        self.selected_bone = Some(idx);
        let orig_head = Vec3::from_array(bone.head);
        let orig_tail = Vec3::from_array(bone.tail);
        let anchor_local = match handle {
            BoneHandle::Head(_) => orig_head,
            BoneHandle::Tail(_) => orig_tail,
            BoneHandle::Segment(_) => (orig_head + orig_tail) * 0.5,
        };
        let plane_origin = self.local_to_world(anchor_local);
        let plane_normal = -screen.ray(screen.size * 0.5).1;
        let Some(start_hit) = screen.intersect_plane(pos, plane_origin, plane_normal) else {
            return false;
        };
        let snapshot = self.snapshot();
        self.active_drag = Some(ActiveDrag::Bone {
            snapshot,
            handle,
            plane_origin,
            plane_normal,
            start_hit,
            orig_head,
            orig_tail,
            changed: false,
        });
        self.status = format!("Selected bone '{}'", bone.name);
        true
    }

    /// Update an active bone head/tail/segment drag.
    pub fn update_bone_drag(&mut self, screen: Screen, pos: Vec2) -> bool {
        let (handle, plane_origin, plane_normal, start_hit, orig_head, orig_tail) =
            match &self.active_drag {
                Some(ActiveDrag::Bone {
                    handle,
                    plane_origin,
                    plane_normal,
                    start_hit,
                    orig_head,
                    orig_tail,
                    ..
                }) => (
                    *handle,
                    *plane_origin,
                    *plane_normal,
                    *start_hit,
                    *orig_head,
                    *orig_tail,
                ),
                _ => return false,
            };

        let Some(cur_hit) = screen.intersect_plane(pos, plane_origin, plane_normal) else {
            return false;
        };
        let world_delta = cur_hit - start_hit;
        let local_delta = self
            .mesh_transform
            .matrix()
            .inverse()
            .transform_vector3(world_delta);
        if local_delta.length_squared() < 1e-8 {
            return false;
        }

        let idx = handle.bone_index();
        let Some(bone) = self.skeleton.bones.get_mut(idx) else {
            return false;
        };
        match handle {
            BoneHandle::Head(_) => {
                let candidate = orig_head + local_delta;
                if candidate.distance(orig_tail) > 0.05 {
                    bone.head = candidate.to_array();
                }
            }
            BoneHandle::Tail(_) => {
                let candidate = orig_tail + local_delta;
                if candidate.distance(orig_head) > 0.05 {
                    bone.tail = candidate.to_array();
                }
            }
            BoneHandle::Segment(_) => {
                bone.head = (orig_head + local_delta).to_array();
                bone.tail = (orig_tail + local_delta).to_array();
            }
        }
        if let Some(ActiveDrag::Bone { changed, .. }) = &mut self.active_drag {
            *changed = true;
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// End the active bone drag and push an undo snapshot if moved.
    pub fn end_bone_drag(&mut self) -> bool {
        let Some(ActiveDrag::Bone {
            snapshot, changed, ..
        }) = self.active_drag.take()
        else {
            return false;
        };
        if changed {
            self.push_undo(snapshot);
            self.sync_ik_handles_from_chain();
        }
        true
    }

    /// Add a new child bone extending from the currently selected bone's tail
    /// (or a root bone if no bone is selected).
    ///
    /// # Errors
    /// Returns an error if the generated bone name or geometry is invalid.
    pub fn add_child_bone(&mut self, custom_name: Option<&str>) -> Result<usize, String> {
        let snap = self.snapshot();
        let parent = self
            .selected_bone
            .filter(|&i| i < self.skeleton.bones.len());
        let (head, tail) = if let Some(p) = parent {
            let pb = &self.skeleton.bones[p];
            let h = Vec3::from_array(pb.tail);
            let dir = (Vec3::from_array(pb.tail) - Vec3::from_array(pb.head)).normalize_or_zero();
            let dir = if dir.length_squared() > 1e-6 {
                dir
            } else {
                Vec3::Y
            };
            let len = pb.length().clamp(0.25, 1.0);
            (h.to_array(), (h + dir * len).to_array())
        } else {
            ([0.0, 0.0, 0.0], [0.0, 0.6, 0.0])
        };

        let name = if let Some(n) = custom_name {
            n.to_string()
        } else {
            let mut n = self.skeleton.bones.len() + 1;
            loop {
                let candidate = format!("Bone_{n}");
                if self.skeleton.bone_index(&candidate).is_none() {
                    break candidate;
                }
                n += 1;
            }
        };

        let idx = self.skeleton.add_bone(Bone {
            name: name.clone(),
            parent,
            head,
            tail,
            roll_deg: 0.0,
        })?;
        self.selected_bone = Some(idx);
        self.ensure_ik_chain();
        self.sync_ik_handles_from_chain();
        self.push_undo(snap);
        self.status = format!("Added bone '{name}'");
        Ok(idx)
    }

    /// Delete the currently selected bone, reparenting its children to its parent
    /// and remapping bone indices cleanly.
    ///
    /// # Errors
    /// Returns an error if no bone is selected.
    pub fn delete_selected_bone(&mut self) -> Result<(), String> {
        let Some(remove_idx) = self
            .selected_bone
            .filter(|&i| i < self.skeleton.bones.len())
        else {
            return Err("no bone selected to delete".into());
        };
        let snap = self.snapshot();
        let removed_parent = self.skeleton.bones[remove_idx].parent;
        let removed_name = self.skeleton.bones[remove_idx].name.clone();
        self.skeleton.bones.remove(remove_idx);

        // Fix parent pointers in remaining bones.
        for bone in &mut self.skeleton.bones {
            bone.parent = match bone.parent {
                Some(p) if p == remove_idx => {
                    removed_parent.map(|rp| if rp > remove_idx { rp - 1 } else { rp })
                }
                Some(p) if p > remove_idx => Some(p - 1),
                other => other,
            };
        }

        // Remap skin weights if present.
        if let Some(weights) = &mut self.weights {
            let max_bone = self.skeleton.bones.len().saturating_sub(1);
            #[allow(clippy::cast_possible_truncation)]
            let rem_u16 = remove_idx as u16;
            #[allow(clippy::cast_possible_truncation)]
            let max_u16 = max_bone as u16;
            for inf in &mut weights.influences {
                for slot in 0..4 {
                    if inf.joints[slot] == rem_u16 {
                        inf.joints[slot] = 0;
                        inf.weights[slot] = 0.0;
                    } else if inf.joints[slot] > rem_u16 {
                        inf.joints[slot] = (inf.joints[slot] - 1).min(max_u16);
                    }
                }
                inf.normalize();
            }
        }

        self.selected_bone = if self.skeleton.bones.is_empty() {
            None
        } else {
            Some(remove_idx.min(self.skeleton.bones.len() - 1))
        };
        self.ik_chain.clear();
        self.ensure_ik_chain();
        self.sync_ik_handles_from_chain();
        self.push_undo(snap);
        self.status = format!("Deleted bone '{removed_name}'");
        Ok(())
    }

    /// Run screened-Poisson heat-diffusion auto-skinning for the current mesh
    /// and skeleton.
    ///
    /// # Errors
    /// Returns an error if the mesh or skeleton is empty.
    pub fn auto_weight(&mut self, iterations: usize) -> Result<usize, String> {
        let snap = self.snapshot();
        let weights = auto_weight_heat_diffusion(&self.mesh, &self.skeleton, iterations)?;
        let count = weights.influences.len();
        self.weights = Some(weights);
        self.push_undo(snap);
        self.status = format!(
            "Auto-weighted {count} verts ({} bones)",
            self.skeleton.bones.len()
        );
        Ok(count)
    }

    /// Apply a weight-painting brush at a mesh-local position for the selected bone.
    ///
    /// # Errors
    /// Returns an error if no bone is selected or skin weights cannot be initialized.
    #[allow(clippy::cast_possible_truncation)]
    pub fn apply_weight_brush_at(&mut self, local_center: Vec3) -> Result<usize, String> {
        let bone_idx = self
            .selected_bone
            .filter(|&i| i < self.skeleton.bones.len())
            .ok_or_else(|| "select a bone before painting weights".to_string())?;
        if self.weights.is_none()
            || self
                .weights
                .as_ref()
                .is_some_and(|w| w.influences.len() != self.mesh.vertices.len())
        {
            self.weights = Some(auto_weight_heat_diffusion(
                &self.mesh,
                &self.skeleton,
                self.weight_paint.auto_weight_iterations,
            )?);
        }
        let brush = WeightBrush {
            bone_index: bone_idx as u16,
            op: self.weight_paint.op,
            center: local_center.to_array(),
            radius: self.weight_paint.radius.max(0.02),
            strength: self.weight_paint.strength.clamp(0.0, 1.0),
            value: self.weight_paint.value.clamp(0.0, 1.0),
        };
        let weights = self
            .weights
            .as_mut()
            .ok_or_else(|| "skin weights unavailable".to_string())?;
        let modified = paint_weight(&self.mesh, weights, &brush)?;
        if modified > 0 {
            self.revision = self.revision.wrapping_add(1);
            self.status = format!(
                "Weight {}: {} verts on '{}'",
                weight_op_label(self.weight_paint.op),
                modified,
                self.skeleton.bones[bone_idx].name
            );
        }
        Ok(modified)
    }

    /// Begin an interactive weight-painting brush stroke.
    pub fn begin_weight_stroke(&mut self, screen: Screen, pos: Vec2) -> bool {
        let Some(hit) = raycast_mesh(screen, pos, &self.mesh, self.mesh_transform) else {
            return false;
        };
        self.hover_hit = Some(hit);
        let snapshot = self.snapshot();
        let changed = self
            .apply_weight_brush_at(hit.local_pos)
            .is_ok_and(|n| n > 0);
        self.active_drag = Some(ActiveDrag::WeightPaint { snapshot, changed });
        true
    }

    /// Continue an active weight-painting brush stroke.
    pub fn update_weight_stroke(&mut self, screen: Screen, pos: Vec2) -> Option<usize> {
        if !matches!(self.active_drag, Some(ActiveDrag::WeightPaint { .. })) {
            return None;
        }
        let hit = raycast_mesh(screen, pos, &self.mesh, self.mesh_transform)?;
        self.hover_hit = Some(hit);
        let modified = self.apply_weight_brush_at(hit.local_pos).ok()?;
        if modified > 0
            && let Some(ActiveDrag::WeightPaint { changed, .. }) = &mut self.active_drag
        {
            *changed = true;
        }
        Some(modified)
    }

    /// End the active weight-painting stroke and push an undo snapshot if modified.
    pub fn end_weight_stroke(&mut self) -> bool {
        let Some(ActiveDrag::WeightPaint { snapshot, changed }) = self.active_drag.take() else {
            return false;
        };
        if changed {
            self.push_undo(snapshot);
        }
        true
    }

    /// Project per-vertex weight heatmap dots for the currently selected bone.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn project_weight_heatmap(&self, screen: Screen) -> Vec<WeightHeatmapDot> {
        let (Some(bone_idx), Some(weights)) = (self.selected_bone, self.weights.as_ref()) else {
            return Vec::new();
        };
        if weights.influences.len() != self.mesh.vertices.len() {
            return Vec::new();
        }
        let bone_u16 = bone_idx as u16;
        let mut dots = Vec::with_capacity(self.mesh.vertices.len());
        for (vi, (v, inf)) in self
            .mesh
            .vertices
            .iter()
            .zip(&weights.influences)
            .enumerate()
        {
            let world_p = self.local_to_world(Vec3::from_array(v.position));
            if let Some(pos_2d) = screen.project(world_p) {
                let w = inf.weight_of(bone_u16);
                dots.push(WeightHeatmapDot {
                    vertex_index: vi,
                    pos_2d,
                    weight: w,
                    color_rgba: weight_to_heatmap_rgba(w),
                });
            }
        }
        dots
    }

    /// Export the rigged mesh (with skeleton & skin weights) to a skinned `.glb`.
    /// Auto-computes heat-diffusion weights if they haven't been generated yet.
    ///
    /// # Errors
    /// Returns validation, auto-weight, or filesystem errors.
    pub fn save_skinned_glb(
        &mut self,
        path: &Path,
        animations: &[GlbAnimation],
    ) -> Result<(), String> {
        if self.weights.is_none()
            || self
                .weights
                .as_ref()
                .is_some_and(|w| w.influences.len() != self.mesh.vertices.len())
        {
            self.weights = Some(auto_weight_heat_diffusion(
                &self.mesh,
                &self.skeleton,
                self.weight_paint.auto_weight_iterations,
            )?);
        }
        let weights = self
            .weights
            .as_ref()
            .ok_or_else(|| "skin weights unavailable".to_string())?;
        write_skinned_glb(
            &self.mesh,
            GlbMaterial::default(),
            &self.skeleton,
            weights,
            animations,
            path,
        )?;
        self.status = format!("Saved skinned GLB: {}", path.display());
        Ok(())
    }

    // =========================================================================
    // IK Pose Mode
    // =========================================================================

    /// Ensure `ik_chain` contains a valid chain of bone indices from the skeleton.
    pub fn ensure_ik_chain(&mut self) {
        let valid = !self.ik_chain.is_empty()
            && self
                .ik_chain
                .iter()
                .all(|&idx| idx < self.skeleton.bones.len());
        if valid {
            return;
        }
        self.ik_chain.clear();
        if self.skeleton.bones.is_empty() {
            return;
        }
        // Build chain ending at selected bone (or last bone) walking up parent links.
        let tip = self
            .selected_bone
            .filter(|&i| i < self.skeleton.bones.len())
            .unwrap_or(self.skeleton.bones.len() - 1);
        let mut chain = Vec::new();
        let mut cur = Some(tip);
        while let Some(idx) = cur {
            if chain.contains(&idx) {
                break;
            }
            chain.push(idx);
            cur = self.skeleton.bones[idx].parent;
        }
        chain.reverse();
        self.ik_chain = chain;
    }

    /// Reset IK target & pole handle positions to match the current chain's end-effector.
    pub fn sync_ik_handles_from_chain(&mut self) {
        self.ensure_ik_chain();
        let Some(&last_idx) = self.ik_chain.last() else {
            return;
        };
        let end_local = Vec3::from_array(self.skeleton.bones[last_idx].tail);
        self.ik_target = self.local_to_world(end_local);
        let root_local = Vec3::from_array(self.skeleton.bones[self.ik_chain[0]].head);
        let mid_local = (root_local + end_local) * 0.5;
        self.ik_pole = self.local_to_world(mid_local + Vec3::new(0.0, 0.0, 1.0));
        self.solved_ik_joints = self.chain_joint_positions_local();
    }

    /// Collect the `N + 1` joint positions (`head` of each bone + `tail` of final bone)
    /// in mesh-local space for the active IK chain.
    #[must_use]
    pub fn chain_joint_positions_local(&self) -> Vec<Vec3> {
        let mut pts = Vec::with_capacity(self.ik_chain.len() + 1);
        for &bi in &self.ik_chain {
            if let Some(bone) = self.skeleton.bones.get(bi) {
                pts.push(Vec3::from_array(bone.head));
            }
        }
        if let Some(&last) = self.ik_chain.last()
            && let Some(bone) = self.skeleton.bones.get(last)
        {
            pts.push(Vec3::from_array(bone.tail));
        }
        pts
    }

    /// Hit-test the IK target and pole-vector diamond handles in screen space.
    #[must_use]
    pub fn hit_test_ik_handle(&self, screen: Screen, pos: Vec2) -> Option<IkHandle> {
        if let Some(t2) = screen.project(self.ik_target)
            && pos.distance(t2) <= IK_HANDLE_HIT_PX
        {
            return Some(IkHandle::Target);
        }
        if self.ik_solver == IkSolverKind::TwoBone
            && let Some(p2) = screen.project(self.ik_pole)
            && pos.distance(p2) <= IK_HANDLE_HIT_PX
        {
            return Some(IkHandle::Pole);
        }
        None
    }

    /// Project the IK target handle, pole handle, and solved joint chain onto the viewport.
    #[must_use]
    pub fn project_ik_gizmo(&self, screen: Screen) -> ProjectedIkGizmo {
        let target_2d = screen.project(self.ik_target);
        let pole_2d = if self.ik_solver == IkSolverKind::TwoBone {
            screen.project(self.ik_pole)
        } else {
            None
        };
        let joints = if self.solved_ik_joints.is_empty() {
            self.chain_joint_positions_local()
        } else {
            self.solved_ik_joints.clone()
        };
        let chain_2d = joints
            .iter()
            .filter_map(|&p| screen.project(self.local_to_world(p)))
            .collect();
        let active = match &self.active_drag {
            Some(ActiveDrag::Ik { handle, .. }) => Some(*handle),
            _ => None,
        };
        ProjectedIkGizmo {
            target_2d,
            pole_2d,
            chain_2d,
            hovered: self.hover_ik,
            active,
            reached: self.ik_reached,
        }
    }

    /// Solve the active IK chain using `TwoBone` or `Fabrik` and apply the solved
    /// joint positions back onto `self.skeleton`.
    pub fn solve_ik(&mut self) -> bool {
        self.ensure_ik_chain();
        if self.ik_chain.is_empty() {
            return false;
        }
        let target_local = self.world_to_local(self.ik_target);
        let pole_local = self.world_to_local(self.ik_pole);

        match self.ik_solver {
            IkSolverKind::TwoBone if self.ik_chain.len() >= 2 => {
                let b0 = self.ik_chain[0];
                let b1 = self.ik_chain[1];
                let root = Vec3::from_array(self.skeleton.bones[b0].head);
                let l1 = self.skeleton.bones[b0].length();
                let l2 = self.skeleton.bones[b1].length();
                let res: TwoBoneIkResult =
                    solve_two_bone_ik(root, l1, l2, target_local, pole_local);
                self.skeleton.bones[b0].head = res.root_pos;
                self.skeleton.bones[b0].tail = res.mid_pos;
                self.skeleton.bones[b1].head = res.mid_pos;
                self.skeleton.bones[b1].tail = res.end_pos;
                self.solved_ik_joints = vec![
                    Vec3::from_array(res.root_pos),
                    Vec3::from_array(res.mid_pos),
                    Vec3::from_array(res.end_pos),
                ];
                self.ik_reached = res.reached;
                self.revision = self.revision.wrapping_add(1);
                self.status = format!(
                    "Two-Bone IK ({})",
                    if res.reached { "reached" } else { "clamped" }
                );
                true
            }
            _ => {
                let joints = self.chain_joint_positions_local();
                if joints.len() < 2 {
                    return false;
                }
                let res: FabrikResult = solve_fabrik(&joints, target_local, 24, 1e-3);
                for (seg, &bi) in self.ik_chain.iter().enumerate() {
                    if seg + 1 < res.positions.len() {
                        self.skeleton.bones[bi].head = res.positions[seg];
                        self.skeleton.bones[bi].tail = res.positions[seg + 1];
                    }
                }
                self.solved_ik_joints =
                    res.positions.iter().map(|&p| Vec3::from_array(p)).collect();
                self.ik_reached = res.reached;
                self.revision = self.revision.wrapping_add(1);
                self.status = format!("FABRIK ({} iters, err {:.3})", res.iterations, res.error);
                true
            }
        }
    }

    /// Begin dragging an IK target or pole handle.
    pub fn begin_ik_drag(&mut self, screen: Screen, pos: Vec2) -> bool {
        let Some(handle) = self.hit_test_ik_handle(screen, pos) else {
            return false;
        };
        let orig_pos = match handle {
            IkHandle::Target => self.ik_target,
            IkHandle::Pole => self.ik_pole,
        };
        let plane_normal = -screen.ray(screen.size * 0.5).1;
        let Some(start_hit) = screen.intersect_plane(pos, orig_pos, plane_normal) else {
            return false;
        };
        let snapshot = self.snapshot();
        self.active_drag = Some(ActiveDrag::Ik {
            snapshot,
            handle,
            plane_origin: orig_pos,
            plane_normal,
            start_hit,
            orig_pos,
            changed: false,
        });
        true
    }

    /// Update an active IK handle drag and live-solve the chain.
    pub fn update_ik_drag(&mut self, screen: Screen, pos: Vec2) -> bool {
        let (handle, plane_origin, plane_normal, start_hit, orig_pos) = match &self.active_drag {
            Some(ActiveDrag::Ik {
                handle,
                plane_origin,
                plane_normal,
                start_hit,
                orig_pos,
                ..
            }) => (*handle, *plane_origin, *plane_normal, *start_hit, *orig_pos),
            _ => return false,
        };
        let Some(cur_hit) = screen.intersect_plane(pos, plane_origin, plane_normal) else {
            return false;
        };
        let next_pos = orig_pos + (cur_hit - start_hit);
        match handle {
            IkHandle::Target => self.ik_target = next_pos,
            IkHandle::Pole => self.ik_pole = next_pos,
        }
        let solved = self.solve_ik();
        if solved && let Some(ActiveDrag::Ik { changed, .. }) = &mut self.active_drag {
            *changed = true;
        }
        solved
    }

    /// End the active IK drag and push an undo snapshot if the pose changed.
    pub fn end_ik_drag(&mut self) -> bool {
        let Some(ActiveDrag::Ik {
            snapshot, changed, ..
        }) = self.active_drag.take()
        else {
            return false;
        };
        if changed {
            self.push_undo(snapshot);
        }
        true
    }

    /// Evaluate CPU linear-blend skinning of `self.mesh` using the current posed
    /// skeleton against a rest-pose reference skeleton.
    ///
    /// # Errors
    /// Returns an error if skin weights are missing or counts mismatch.
    #[allow(dead_code)]
    pub fn preview_skinned_mesh(&self, rest_skeleton: &Skeleton) -> Result<BMesh, String> {
        let weights = self
            .weights
            .as_ref()
            .ok_or_else(|| "run Auto-Weight before previewing skinning".to_string())?;
        let pose_world = self.skeleton.rest_world_matrices();
        skin_mesh_cpu(&self.mesh, rest_skeleton, weights, &pose_world)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::Camera;

    fn test_screen() -> Screen {
        Screen {
            camera: Camera::default(),
            size: Vec2::new(800.0, 600.0),
        }
    }

    #[test]
    fn sculpt_stroke_displaces_with_symmetry_and_undo_redo() {
        let mut state =
            DccViewportState::with_mesh(BMesh::sphere(1.0, 10, 16), Transform::IDENTITY);
        state.set_mode(ViewportDccMode::Sculpt);
        state.sculpt.brush = SculptBrush::Clay;
        state.sculpt.radius = 0.65;
        state.sculpt.strength = 0.8;
        state.sculpt.symmetry = SymmetryAxis {
            x: true,
            y: false,
            z: false,
        };

        let original_verts = state.mesh.vertices.clone();
        let report = state.apply_sculpt_stroke_at(Vec3::new(0.8, 0.2, 0.0), Vec3::ZERO);
        assert!(report.affected_vertices > 0);
        assert!(report.max_displacement > 0.01);
        assert!(state.can_undo());

        // Both +X and -X hemispheres moved due to X symmetry.
        let pos_moved = state
            .mesh
            .vertices
            .iter()
            .zip(&original_verts)
            .any(|(a, b)| {
                b.position[0] > 0.4
                    && Vec3::from_array(a.position).distance(Vec3::from_array(b.position)) > 1e-4
            });
        let neg_moved = state
            .mesh
            .vertices
            .iter()
            .zip(&original_verts)
            .any(|(a, b)| {
                b.position[0] < -0.4
                    && Vec3::from_array(a.position).distance(Vec3::from_array(b.position)) > 1e-4
            });
        assert!(pos_moved && neg_moved);

        let sculpted_verts = state.mesh.vertices.clone();
        assert!(state.undo());
        assert_eq!(state.mesh.vertices, original_verts);
        assert!(state.can_redo());

        assert!(state.redo());
        assert_eq!(state.mesh.vertices, sculpted_verts);
    }

    #[test]
    fn sculpt_raycast_dyntopo_remesh_and_glb_save() {
        let screen = test_screen();
        let mut state = DccViewportState::with_mesh(BMesh::cube(1.8), Transform::IDENTITY);
        state.set_mode(ViewportDccMode::Sculpt);
        assert!(state.is_active());

        let center_px = screen.project(Vec3::ZERO).unwrap();
        let hit = raycast_mesh(screen, center_px, &state.mesh, state.mesh_transform).unwrap();
        assert!(hit.distance > 0.1);
        let ring = project_brush_ring(screen, hit.world_pos, hit.world_normal, 0.4, 24);
        assert!(ring.len() >= 20);

        // Drag stroke via pointer API
        assert!(state.pointer_down(screen, center_px));
        assert!(state.has_active_drag());
        let _ = state.pointer_move(screen, center_px + Vec2::new(6.0, -4.0), true);
        assert!(state.pointer_up(screen, center_px + Vec2::new(6.0, -4.0)));
        assert!(state.can_undo());

        // Dyntopo subdivide increases vertex/face count and supports undo
        let before_faces = state.mesh.faces.len();
        state.sculpt.radius = 1.5;
        state.sculpt.dyntopo_max_edge = 0.4;
        let dyn_rep = state.trigger_dyntopo_subdivide(Some([0.0, 0.9, 0.0]));
        assert!(dyn_rep.split_faces >= 1);
        assert!(state.mesh.faces.len() > before_faces);
        assert!(state.undo());
        assert_eq!(state.mesh.faces.len(), before_faces);

        // Voxel remesh produces a closed quad surface
        state.sculpt.voxel_size = 0.4;
        let remesh_rep = state.trigger_voxel_remesh().unwrap();
        assert!(remesh_rep.vertices >= 24);
        assert!(remesh_rep.faces >= 24);

        // GLB export writes valid glTF header
        let tmp = std::env::temp_dir().join("ferrix_dcc_gizmo_sculpt_test.glb");
        state.save_mesh_glb(&tmp).unwrap();
        let bytes = std::fs::read(&tmp).unwrap();
        assert_eq!(&bytes[0..4], b"glTF");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn rig_bone_picking_editing_add_delete_and_undo() {
        let screen = test_screen();
        let mut state = DccViewportState::default();
        state.set_mode(ViewportDccMode::Rig);
        assert_eq!(state.skeleton.bones.len(), 2);

        let projected = state.project_bones(screen);
        assert_eq!(projected.len(), 2);

        // Hit-test Upper bone tail and drag it
        let tail_px = projected[1].tail_2d;
        let hit = state.hit_test_bone(screen, tail_px);
        assert_eq!(hit, Some(BoneHandle::Tail(1)));

        let orig_tail = state.skeleton.bones[1].tail;
        assert!(state.pointer_down(screen, tail_px));
        assert!(state.pointer_move(screen, tail_px + Vec2::new(40.0, -20.0), true));
        assert!(state.pointer_up(screen, tail_px + Vec2::new(40.0, -20.0)));
        assert_ne!(state.skeleton.bones[1].tail, orig_tail);

        // Undo restores bone tail
        assert!(state.undo());
        assert_eq!(state.skeleton.bones[1].tail, orig_tail);

        // Add child bone & delete it
        state.select_bone(Some(1));
        let child_idx = state.add_child_bone(Some("Hand")).unwrap();
        assert_eq!(child_idx, 2);
        assert_eq!(state.skeleton.bones[2].parent, Some(1));
        state.delete_selected_bone().unwrap();
        assert_eq!(state.skeleton.bones.len(), 2);
    }

    #[test]
    fn auto_weight_and_weight_painting_preserve_normalization() {
        let screen = test_screen();
        let mut state =
            DccViewportState::with_mesh(BMesh::cylinder(0.3, 1.8, 12), Transform::IDENTITY);
        state.set_mode(ViewportDccMode::WeightPaint);
        assert!(state.weights.is_some());

        // Heatmap projection yields one dot per visible vertex with valid RGBA
        let dots = state.project_weight_heatmap(screen);
        assert_eq!(dots.len(), state.mesh.vertices.len());
        assert_ne!(weight_to_heatmap_rgba(0.0), weight_to_heatmap_rgba(1.0));

        // Paint bone 1 onto bottom vertices and confirm weights stay normalized
        state.select_bone(Some(1));
        state.weight_paint.op = WeightBrushOp::Replace;
        state.weight_paint.radius = 0.7;
        state.weight_paint.strength = 1.0;
        state.weight_paint.value = 0.9;
        let modified = state
            .apply_weight_brush_at(Vec3::new(0.0, -0.7, 0.0))
            .unwrap();
        assert!(modified > 0);
        for inf in &state.weights.as_ref().unwrap().influences {
            let sum: f32 = inf.weights.iter().sum();
            assert!((sum - 1.0).abs() < 1e-4, "weight sum={sum}");
        }

        // Skinned GLB export
        let tmp = std::env::temp_dir().join("ferrix_dcc_gizmo_skinned_test.glb");
        state.save_skinned_glb(&tmp, &[]).unwrap();
        let bytes = std::fs::read(&tmp).unwrap();
        assert_eq!(&bytes[0..4], b"glTF");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn two_bone_and_fabrik_ik_handle_drag_solving_and_undo() {
        let screen = test_screen();
        let mut state = DccViewportState::default();
        state.set_mode(ViewportDccMode::IkPose);
        state.ik_solver = IkSolverKind::TwoBone;

        // Grab target handle and drag it in screen space
        let target_px = screen.project(state.ik_target).unwrap();
        assert_eq!(
            state.hit_test_ik_handle(screen, target_px),
            Some(IkHandle::Target)
        );

        let orig_end = state.skeleton.bones[1].tail;
        assert!(state.pointer_down(screen, target_px));
        assert!(state.pointer_move(screen, target_px + Vec2::new(60.0, 25.0), true));
        assert!(state.pointer_up(screen, target_px + Vec2::new(60.0, 25.0)));
        assert_ne!(state.skeleton.bones[1].tail, orig_end);
        // Bone lengths preserved by Two-Bone IK
        let l0 = state.skeleton.bones[0].length();
        let l1 = state.skeleton.bones[1].length();
        assert!((l0 - 0.8).abs() < 1e-2, "l0={l0}");
        assert!((l1 - 0.8).abs() < 1e-2, "l1={l1}");

        // Undo restores pre-IK pose
        assert!(state.undo());
        assert_eq!(state.skeleton.bones[1].tail, orig_end);

        // Cancel mid-drag restores pose without pushing undo
        assert!(state.pointer_down(screen, target_px));
        assert!(state.pointer_move(screen, target_px + Vec2::new(50.0, 10.0), true));
        state.cancel_interaction();
        assert!(!state.has_active_drag());
        assert_eq!(state.skeleton.bones[1].tail, orig_end);

        // Add a 3rd bone and solve with FABRIK
        state.select_bone(Some(1));
        let _ = state.add_child_bone(Some("Forearm")).unwrap();
        state.ik_chain = vec![0, 1, 2];
        state.ik_solver = IkSolverKind::Fabrik;
        state.ik_target = Vec3::new(0.8, 0.5, 0.3);
        assert!(state.solve_ik());
        assert_eq!(state.solved_ik_joints.len(), 4);
        assert!(state.ik_reached);
        let proj = state.project_ik_gizmo(screen);
        assert!(proj.target_2d.is_some());
        assert_eq!(proj.chain_2d.len(), 4);
        assert!(state.status_text().contains("IK Pose"));
    }
}
