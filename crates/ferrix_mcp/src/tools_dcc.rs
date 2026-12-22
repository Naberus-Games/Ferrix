//! M8 Full DCC Parity MCP tools:
//! - `sculpt_mesh`: `BMesh` creation, sculpting brushes, dyntopo, voxel remesh, UV unwrap, GLB export
//! - `rig_mesh`: skeleton bone authoring, heat-diffusion auto-weight, weight painting, skinned GLB
//! - `ik_animate`: Two-Bone IK, FABRIK, Bézier skeletal clips, dope-sheet retiming, animated GLB

use crate::state::Session;
use ferrix_anim::{
    AnimationPlayer, Easing,
    ik::{solve_fabrik, solve_two_bone_ik},
    sequencer::{BoneKeyframe, SkeletalClip, dope_sheet, retime_clip},
};
use ferrix_bmesh::{
    BMesh,
    glb::{GlbAnimation, GlbAnimationChannel, GlbMaterial, write_glb, write_skinned_glb},
    modifiers::{Modifier, apply_stack},
    rig::{
        Bone, Skeleton, SkinWeights, WeightBrush, WeightBrushOp, auto_weight_heat_diffusion,
        paint_weight, skin_mesh_cpu,
    },
    sculpt::{
        SculptBrush, SculptStroke, SymmetryAxis, apply_stroke, subdivide_region, voxel_remesh,
    },
    uv::unwrap_conformal,
};
use ferrix_core::prelude::{Name, Quat, SceneId, Transform, Vec3};
use ferrix_render::scene::MeshAsset;
use ferrix_scene::{MeshShape, Visual};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

fn sanitize_name(raw: &str) -> Result<String, String> {
    let clean = raw.trim();
    if clean.is_empty()
        || clean.len() > 64
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("name must be 1..=64 ASCII alphanumeric, '-', '_', or '.' characters".into());
    }
    Ok(clean.to_owned())
}

fn safe_rel_path(raw: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(raw.trim());
    if raw.trim().is_empty() || p.is_absolute() {
        return Err("path must be non-empty and project-relative".into());
    }
    if !p
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("path must not contain '..' segments".into());
    }
    Ok(p)
}

fn dcc_dir(root: &Path) -> PathBuf {
    root.join("assets").join("dcc")
}

fn bmesh_path(root: &Path, name: &str) -> Result<PathBuf, String> {
    let clean = sanitize_name(name)?;
    Ok(dcc_dir(root).join(format!("{clean}.bmesh.ron")))
}

fn rig_path(root: &Path, name: &str) -> Result<PathBuf, String> {
    let clean = sanitize_name(name)?;
    Ok(dcc_dir(root).join(format!("{clean}.rig.ron")))
}

fn load_bmesh(root: &Path, name: &str) -> Result<BMesh, String> {
    let path = bmesh_path(root, name)?;
    let text =
        fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    ron::from_str(&text).map_err(|e| format!("invalid bmesh RON: {e}"))
}

fn save_bmesh(root: &Path, name: &str, mesh: &BMesh) -> Result<PathBuf, String> {
    let path = bmesh_path(root, name)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = ron::ser::to_string_pretty(mesh, ron::ser::PrettyConfig::default())
        .map_err(|e| e.to_string())?;
    fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Persisted DCC rig + skin weights + skeletal animation clips (`assets/dcc/<name>.rig.ron`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RigAsset {
    pub skeleton: Skeleton,
    pub weights: Option<SkinWeights>,
    pub clips: Vec<SkeletalClip>,
}

fn load_rig(root: &Path, name: &str) -> Result<RigAsset, String> {
    let path = rig_path(root, name)?;
    let text =
        fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    ron::from_str(&text).map_err(|e| format!("invalid rig RON: {e}"))
}

fn save_rig(root: &Path, name: &str, rig: &RigAsset) -> Result<PathBuf, String> {
    let path = rig_path(root, name)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = ron::ser::to_string_pretty(rig, ron::ser::PrettyConfig::default())
        .map_err(|e| e.to_string())?;
    fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path)
}

fn attach_glb_to_scene(
    session: &mut Session,
    rel_glb: &Path,
    spawn_id: u64,
    pos: [f32; 3],
    entity_name: &str,
    revision: Option<u64>,
) -> Result<Value, String> {
    let rev = revision.ok_or("revision is required when attaching exported GLB to scene")?;
    let root = session.project_root().to_path_buf();
    let mesh_asset = MeshAsset::new(&root, rel_glb.to_path_buf());
    let (status, ()) = session.mutate_world(rev, |_reg, world| {
        let existing = world
            .query::<SceneId>()
            .find_map(|(e, &sid)| (sid.0 == spawn_id).then_some(e));
        if let Some(entity) = existing {
            world.insert(entity, mesh_asset);
            if let Some(tf) = world.get_mut::<Transform>(entity) {
                tf.translation = Vec3::from_array(pos);
            }
        } else {
            world.spawn((
                SceneId(spawn_id),
                Name(entity_name.to_owned()),
                Transform::from_xyz(pos[0], pos[1], pos[2]),
                Visual {
                    shape: MeshShape::Box,
                    color: [0.85, 0.85, 0.9],
                    roughness: 0.45,
                    emissive: 0.0,
                },
                mesh_asset,
            ));
        }
        Ok(())
    })?;
    Ok(status)
}

// ---------------------------------------------------------------------------
// 1. `sculpt_mesh`
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SculptAction {
    Create,
    Stroke,
    Dyntopo,
    Remesh,
    Unwrap,
    Export,
    Info,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SculptMeshReq {
    pub action: SculptAction,
    /// Workspace asset name (stored at `assets/dcc/<name>.bmesh.ron`).
    pub name: String,
    /// Base primitive for `create`: `cube`, `sphere`, `cylinder`, `plane`.
    pub shape: Option<String>,
    /// Optional subdivision levels for `create` (`0..=3`).
    pub subdivide: Option<u8>,
    /// Primitive size / radius (default 1.0).
    pub size: Option<f32>,
    /// Cylinder height (default 2.0).
    pub height: Option<f32>,
    /// Brush mode for `stroke`: `clay`, `flatten`, `pinch`, `grab`, `smooth`, `crease`.
    pub brush: Option<String>,
    /// Brush or dyntopo center `[x, y, z]`.
    pub center: Option<[f32; 3]>,
    /// Stroke displacement vector `[x, y, z]` (used by `grab`).
    pub delta: Option<[f32; 3]>,
    /// Brush or dyntopo radius.
    pub radius: Option<f32>,
    /// Brush strength (`-4.0..=4.0`).
    pub strength: Option<f32>,
    /// Mirror symmetry flags `[x, y, z]` for `stroke`.
    pub symmetry: Option<[bool; 3]>,
    /// Maximum edge length threshold for `dyntopo`.
    pub max_edge_length: Option<f32>,
    /// Target voxel spacing for `remesh`.
    pub voxel_size: Option<f32>,
    /// Dihedral seam angle in degrees for `unwrap` (default 45.0).
    pub seam_angle_deg: Option<f32>,
    /// Output project-relative `.glb` path for `export` (default `assets/<name>.glb`).
    pub out_path: Option<String>,
    /// Material base color `[r, g, b, a]` for `export`.
    pub color: Option<[f32; 4]>,
    /// Optional `SceneId` to attach/spawn exported `.glb` in the scene.
    pub spawn_id: Option<u64>,
    /// Optional world position `[x, y, z]` when spawning/attaching.
    pub pos: Option<[f32; 3]>,
    /// Scene revision (required when `spawn_id` is set).
    pub revision: Option<u64>,
}

fn parse_brush(raw: &str) -> Result<SculptBrush, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "clay" => Ok(SculptBrush::Clay),
        "flatten" => Ok(SculptBrush::Flatten),
        "pinch" => Ok(SculptBrush::Pinch),
        "grab" => Ok(SculptBrush::Grab),
        "smooth" => Ok(SculptBrush::Smooth),
        "crease" => Ok(SculptBrush::Crease),
        other => Err(format!("unknown sculpt brush {other:?}")),
    }
}

/// Execute `sculpt_mesh` MCP tool.
///
/// # Errors
/// Returns validation, mesh, or I/O errors.
#[allow(clippy::too_many_lines)]
pub fn execute_sculpt_mesh(session: &mut Session, req: SculptMeshReq) -> Result<Value, String> {
    let root = session.project_root().to_path_buf();
    let name = sanitize_name(&req.name)?;

    match req.action {
        SculptAction::Create => {
            let size = req.size.unwrap_or(1.0).clamp(0.05, 100.0);
            let height = req.height.unwrap_or(2.0).clamp(0.05, 100.0);
            let shape = req.shape.as_deref().unwrap_or("sphere");
            let mut mesh = match shape.trim().to_ascii_lowercase().as_str() {
                "cube" => BMesh::cube(size),
                "plane" => BMesh::plane(size, size),
                "cylinder" => BMesh::cylinder(size * 0.5, height, 16),
                "sphere" => BMesh::sphere(size * 0.5, 10, 16),
                other => return Err(format!("unknown base shape {other:?}")),
            };
            let levels = req.subdivide.unwrap_or(0).min(3);
            if levels > 0 {
                mesh = apply_stack(&mesh, &[Modifier::Subdivide { levels }]);
            }
            let saved = save_bmesh(&root, &name, &mesh)?;
            let (min, max) = mesh.bounds();
            Ok(json!({
                "action": "create",
                "name": name,
                "path": saved.strip_prefix(&root).unwrap_or(&saved).to_string_lossy(),
                "vertices": mesh.vertices.len(),
                "faces": mesh.faces.len(),
                "bounds_min": min.to_array(),
                "bounds_max": max.to_array(),
            }))
        }
        SculptAction::Stroke => {
            let mut mesh = load_bmesh(&root, &name)?;
            let brush = parse_brush(req.brush.as_deref().unwrap_or("clay"))?;
            let sym = req.symmetry.unwrap_or([false; 3]);
            let stroke = SculptStroke {
                brush,
                center: req.center.ok_or("center is required for stroke")?,
                delta: req.delta.unwrap_or([0.0; 3]),
                radius: req.radius.unwrap_or(0.5),
                strength: req.strength.unwrap_or(0.5),
                symmetry: SymmetryAxis {
                    x: sym[0],
                    y: sym[1],
                    z: sym[2],
                },
            };
            let report = apply_stroke(&mut mesh, &stroke);
            save_bmesh(&root, &name, &mesh)?;
            Ok(json!({
                "action": "stroke",
                "name": name,
                "brush": brush,
                "affected_vertices": report.affected_vertices,
                "max_displacement": report.max_displacement,
                "vertices": mesh.vertices.len(),
                "faces": mesh.faces.len(),
            }))
        }
        SculptAction::Dyntopo => {
            let mut mesh = load_bmesh(&root, &name)?;
            let center = req.center.ok_or("center is required for dyntopo")?;
            let radius = req.radius.unwrap_or(0.6);
            let max_edge = req.max_edge_length.unwrap_or(0.25);
            let report = subdivide_region(&mut mesh, center, radius, max_edge);
            save_bmesh(&root, &name, &mesh)?;
            Ok(json!({
                "action": "dyntopo",
                "name": name,
                "split_faces": report.split_faces,
                "added_vertices": report.added_vertices,
                "total_faces": report.total_faces,
                "vertices": mesh.vertices.len(),
            }))
        }
        SculptAction::Remesh => {
            let mesh = load_bmesh(&root, &name)?;
            let voxel_size = req.voxel_size.unwrap_or(0.2);
            let (remeshed, report) = voxel_remesh(&mesh, voxel_size)?;
            save_bmesh(&root, &name, &remeshed)?;
            Ok(json!({
                "action": "remesh",
                "name": name,
                "resolution": report.resolution,
                "voxel_size": report.voxel_size,
                "vertices": report.vertices,
                "faces": report.faces,
            }))
        }
        SculptAction::Unwrap => {
            let mut mesh = load_bmesh(&root, &name)?;
            let angle = req.seam_angle_deg.unwrap_or(45.0);
            let report = unwrap_conformal(&mut mesh, angle);
            save_bmesh(&root, &name, &mesh)?;
            Ok(json!({
                "action": "unwrap",
                "name": name,
                "seam_edges": report.seam_edges,
                "unwrapped_vertices": report.unwrapped_vertices,
                "uvs_normalized": mesh.uvs_normalized(),
            }))
        }
        SculptAction::Export => {
            let mesh = load_bmesh(&root, &name)?;
            let rel_str = req.out_path.unwrap_or_else(|| format!("assets/{name}.glb"));
            let rel = safe_rel_path(&rel_str)?;
            let full = root.join(&rel);
            let material = GlbMaterial {
                base_color: req.color.unwrap_or([0.8, 0.8, 0.85, 1.0]),
                ..GlbMaterial::default()
            };
            write_glb(&mesh, material, &full)?;
            let scene_update = if let Some(sid) = req.spawn_id {
                Some(attach_glb_to_scene(
                    session,
                    &rel,
                    sid,
                    req.pos.unwrap_or([0.0; 3]),
                    &name,
                    req.revision,
                )?)
            } else {
                None
            };
            Ok(json!({
                "action": "export",
                "name": name,
                "glb_path": rel.to_string_lossy(),
                "vertices": mesh.vertices.len(),
                "faces": mesh.faces.len(),
                "scene": scene_update,
            }))
        }
        SculptAction::Info => {
            let mesh = load_bmesh(&root, &name)?;
            let (min, max) = mesh.bounds();
            Ok(json!({
                "action": "info",
                "name": name,
                "vertices": mesh.vertices.len(),
                "faces": mesh.faces.len(),
                "half_edges": mesh.half_edges.len(),
                "uvs_normalized": mesh.uvs_normalized(),
                "bounds_min": min.to_array(),
                "bounds_max": max.to_array(),
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// 2. `rig_mesh`
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RigAction {
    Init,
    AddBone,
    AutoWeight,
    PaintWeight,
    ExportGlb,
    Info,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BoneSpec {
    pub name: String,
    pub parent: Option<usize>,
    pub head: [f32; 3],
    pub tail: [f32; 3],
    #[serde(default)]
    pub roll_deg: f32,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RigMeshReq {
    pub action: RigAction,
    /// Workspace asset name (pairs `assets/dcc/<name>.bmesh.ron` with `.rig.ron`).
    pub name: String,
    /// Optional initial bone list for `init`.
    pub bones: Option<Vec<BoneSpec>>,
    /// Bone fields for `add_bone`.
    pub bone_name: Option<String>,
    pub parent: Option<usize>,
    pub head: Option<[f32; 3]>,
    pub tail: Option<[f32; 3]>,
    pub roll_deg: Option<f32>,
    /// Heat diffusion iterations for `auto_weight` (default 20).
    pub iterations: Option<usize>,
    /// Weight painting parameters (`paint_weight`).
    pub bone_index: Option<u16>,
    pub op: Option<String>,
    pub center: Option<[f32; 3]>,
    pub radius: Option<f32>,
    pub strength: Option<f32>,
    pub value: Option<f32>,
    /// Output `.glb` path for `export_glb` (default `assets/<name>_rigged.glb`).
    pub out_path: Option<String>,
    pub color: Option<[f32; 4]>,
    pub spawn_id: Option<u64>,
    pub pos: Option<[f32; 3]>,
    pub revision: Option<u64>,
}

fn parse_weight_op(raw: &str) -> Result<WeightBrushOp, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "add" => Ok(WeightBrushOp::Add),
        "subtract" | "sub" => Ok(WeightBrushOp::Subtract),
        "replace" | "set" => Ok(WeightBrushOp::Replace),
        "smooth" => Ok(WeightBrushOp::Smooth),
        other => Err(format!("unknown weight brush op {other:?}")),
    }
}

/// Execute `rig_mesh` MCP tool.
///
/// # Errors
/// Returns validation, rigging, or I/O errors.
#[allow(clippy::too_many_lines, clippy::cast_possible_truncation)]
pub fn execute_rig_mesh(session: &mut Session, req: RigMeshReq) -> Result<Value, String> {
    let root = session.project_root().to_path_buf();
    let name = sanitize_name(&req.name)?;

    match req.action {
        RigAction::Init => {
            let mut skeleton = Skeleton::default();
            if let Some(specs) = req.bones {
                for spec in specs {
                    skeleton.add_bone(Bone {
                        name: spec.name,
                        parent: spec.parent,
                        head: spec.head,
                        tail: spec.tail,
                        roll_deg: spec.roll_deg,
                    })?;
                }
            }
            let rig = RigAsset {
                skeleton,
                weights: None,
                clips: Vec::new(),
            };
            let saved = save_rig(&root, &name, &rig)?;
            Ok(json!({
                "action": "init",
                "name": name,
                "path": saved.strip_prefix(&root).unwrap_or(&saved).to_string_lossy(),
                "bone_count": rig.skeleton.bones.len(),
            }))
        }
        RigAction::AddBone => {
            let mut rig = load_rig(&root, &name).unwrap_or_default();
            let bone = Bone {
                name: req.bone_name.ok_or("bone_name is required for add_bone")?,
                parent: req.parent,
                head: req.head.ok_or("head is required for add_bone")?,
                tail: req.tail.ok_or("tail is required for add_bone")?,
                roll_deg: req.roll_deg.unwrap_or(0.0),
            };
            let idx = rig.skeleton.add_bone(bone)?;
            save_rig(&root, &name, &rig)?;
            Ok(json!({
                "action": "add_bone",
                "name": name,
                "bone_index": idx,
                "bone_count": rig.skeleton.bones.len(),
            }))
        }
        RigAction::AutoWeight => {
            let mesh = load_bmesh(&root, &name)?;
            let mut rig = load_rig(&root, &name)?;
            let iters = req.iterations.unwrap_or(20);
            let weights = auto_weight_heat_diffusion(&mesh, &rig.skeleton, iters)?;
            let count = weights.influences.len();
            rig.weights = Some(weights);
            save_rig(&root, &name, &rig)?;
            Ok(json!({
                "action": "auto_weight",
                "name": name,
                "vertices_weighted": count,
                "bone_count": rig.skeleton.bones.len(),
                "iterations": iters,
            }))
        }
        RigAction::PaintWeight => {
            let mesh = load_bmesh(&root, &name)?;
            let mut rig = load_rig(&root, &name)?;
            let bone_index = if let Some(bi) = req.bone_index {
                bi
            } else if let Some(bname) = req.bone_name.as_deref() {
                rig.skeleton
                    .bone_index(bname)
                    .ok_or_else(|| format!("unknown bone {bname:?}"))? as u16
            } else {
                return Err("bone_index or bone_name is required for paint_weight".into());
            };
            let weights = rig
                .weights
                .as_mut()
                .ok_or("run auto_weight before paint_weight")?;
            let brush = WeightBrush {
                bone_index,
                op: parse_weight_op(req.op.as_deref().unwrap_or("replace"))?,
                center: req.center.ok_or("center is required for paint_weight")?,
                radius: req.radius.unwrap_or(0.5),
                strength: req.strength.unwrap_or(0.8),
                value: req.value.unwrap_or(1.0),
            };
            let modified = paint_weight(&mesh, weights, &brush)?;
            save_rig(&root, &name, &rig)?;
            Ok(json!({
                "action": "paint_weight",
                "name": name,
                "bone_index": bone_index,
                "modified_vertices": modified,
            }))
        }
        RigAction::ExportGlb => {
            let mesh = load_bmesh(&root, &name)?;
            let rig = load_rig(&root, &name)?;
            let weights = rig
                .weights
                .as_ref()
                .ok_or("rig has no skin weights; run auto_weight first")?;
            let rel_str = req
                .out_path
                .unwrap_or_else(|| format!("assets/{name}_rigged.glb"));
            let rel = safe_rel_path(&rel_str)?;
            let full = root.join(&rel);
            let glb_anims: Vec<GlbAnimation> = rig
                .clips
                .iter()
                .map(|clip| GlbAnimation {
                    name: clip.name.clone(),
                    channels: clip
                        .bake_channels(24.0)
                        .into_iter()
                        .map(|ch| GlbAnimationChannel {
                            joint_index: ch.bone_index,
                            times: ch.times,
                            translations: ch.translations,
                            rotations: ch.rotations,
                        })
                        .collect(),
                })
                .collect();
            let material = GlbMaterial {
                base_color: req.color.unwrap_or([0.8, 0.8, 0.85, 1.0]),
                ..GlbMaterial::default()
            };
            write_skinned_glb(&mesh, material, &rig.skeleton, weights, &glb_anims, &full)?;
            let scene_update = if let Some(sid) = req.spawn_id {
                Some(attach_glb_to_scene(
                    session,
                    &rel,
                    sid,
                    req.pos.unwrap_or([0.0; 3]),
                    &name,
                    req.revision,
                )?)
            } else {
                None
            };
            Ok(json!({
                "action": "export_glb",
                "name": name,
                "glb_path": rel.to_string_lossy(),
                "bone_count": rig.skeleton.bones.len(),
                "animation_count": glb_anims.len(),
                "scene": scene_update,
            }))
        }
        RigAction::Info => {
            let rig = load_rig(&root, &name)?;
            Ok(json!({
                "action": "info",
                "name": name,
                "bones": rig.skeleton.bones,
                "has_weights": rig.weights.is_some(),
                "weighted_vertices": rig.weights.as_ref().map_or(0, |w| w.influences.len()),
                "clips": rig.clips.iter().map(|c| json!({
                    "name": c.name,
                    "duration": c.duration,
                    "looping": c.looping,
                    "tracks": c.tracks.len(),
                })).collect::<Vec<_>>(),
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// 3. `ik_animate`
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IkAnimateAction {
    SolveTwoBone,
    SolveFabrik,
    KeyBone,
    BakeGlb,
    DopeSheet,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IkAnimateReq {
    pub action: IkAnimateAction,
    /// Workspace rig/mesh name (for `key_bone`, `bake_glb`, or chain-based `solve_fabrik`).
    pub name: Option<String>,
    /// Two-Bone IK parameters.
    pub root: Option<[f32; 3]>,
    pub upper_len: Option<f32>,
    pub lower_len: Option<f32>,
    pub pole: Option<[f32; 3]>,
    /// Target position `[x, y, z]` for `solve_two_bone`, `solve_fabrik`, or IK-driven `key_bone`.
    pub target: Option<[f32; 3]>,
    /// Explicit joint chain positions for `solve_fabrik`.
    pub joints: Option<Vec<[f32; 3]>>,
    /// Named bone indices chain in `<name>.rig.ron` for `solve_fabrik` or IK-driven `key_bone`.
    pub bone_chain: Option<Vec<usize>>,
    pub max_iterations: Option<usize>,
    pub tolerance: Option<f32>,
    /// Skeletal clip authoring parameters (`key_bone`).
    pub clip_name: Option<String>,
    pub bone_index: Option<usize>,
    pub time: Option<f32>,
    pub translation: Option<[f32; 3]>,
    pub rotation: Option<[f32; 4]>,
    /// Easing: `step`, `linear`, `ease_in_out`, or `bezier`.
    pub easing: Option<String>,
    /// Cubic Bézier out tangent `[x1, y1]` when `easing = "bezier"`.
    pub out_tangent: Option<[f32; 2]>,
    /// Cubic Bézier in tangent `[x2, y2]` when `easing = "bezier"`.
    pub in_tangent: Option<[f32; 2]>,
    /// Bake sampling FPS for `bake_glb` (default 24.0).
    pub fps: Option<f32>,
    pub out_path: Option<String>,
    pub color: Option<[f32; 4]>,
    pub spawn_id: Option<u64>,
    pub pos: Option<[f32; 3]>,
    /// Entity `SceneId` for `dope_sheet`.
    pub entity_id: Option<u64>,
    /// Retime scale factor for `dope_sheet`.
    pub retime_scale: Option<f32>,
    /// Retime offset in seconds for `dope_sheet`.
    pub retime_offset: Option<f32>,
    pub revision: Option<u64>,
}

fn parse_dcc_easing(
    raw: Option<&str>,
    out_tangent: Option<[f32; 2]>,
    in_tangent: Option<[f32; 2]>,
) -> Result<Easing, String> {
    match raw
        .unwrap_or("ease_in_out")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "step" => Ok(Easing::Step),
        "linear" => Ok(Easing::Linear),
        "ease_in_out" | "ease" | "smooth" => Ok(Easing::EaseInOut),
        "bezier" => Ok(Easing::Bezier {
            out_tangent: out_tangent.unwrap_or([0.42, 0.0]),
            in_tangent: in_tangent.unwrap_or([0.58, 1.0]),
        }),
        other => Err(format!("unknown easing {other:?}")),
    }
}

/// Execute `ik_animate` MCP tool.
///
/// # Errors
/// Returns validation, IK, rig, or I/O errors.
#[allow(clippy::too_many_lines)]
pub fn execute_ik_animate(session: &mut Session, req: IkAnimateReq) -> Result<Value, String> {
    let root_dir = session.project_root().to_path_buf();

    match req.action {
        IkAnimateAction::SolveTwoBone => {
            let root = Vec3::from_array(req.root.ok_or("root is required for solve_two_bone")?);
            let target =
                Vec3::from_array(req.target.ok_or("target is required for solve_two_bone")?);
            let pole = Vec3::from_array(req.pole.unwrap_or([0.0, 0.0, 1.0]));
            let res = solve_two_bone_ik(
                root,
                req.upper_len.unwrap_or(1.0),
                req.lower_len.unwrap_or(1.0),
                target,
                pole,
            );
            Ok(json!({
                "action": "solve_two_bone",
                "result": res,
            }))
        }
        IkAnimateAction::SolveFabrik => {
            let target = Vec3::from_array(req.target.ok_or("target is required for solve_fabrik")?);
            let joints: Vec<Vec3> = if let Some(pts) = req.joints {
                pts.into_iter().map(Vec3::from_array).collect()
            } else if let (Some(name), Some(chain)) = (req.name.as_deref(), req.bone_chain.as_ref())
            {
                let rig = load_rig(&root_dir, name)?;
                if chain.is_empty() {
                    return Err("bone_chain cannot be empty".into());
                }
                let mut pts = Vec::with_capacity(chain.len() + 1);
                for &bi in chain {
                    let b = rig
                        .skeleton
                        .bones
                        .get(bi)
                        .ok_or_else(|| format!("bone index {bi} out of range"))?;
                    pts.push(Vec3::from_array(b.head));
                }
                let last_b = &rig.skeleton.bones[*chain.last().expect("non-empty")];
                pts.push(Vec3::from_array(last_b.tail));
                pts
            } else {
                return Err("provide either `joints` or (`name` + `bone_chain`)".into());
            };
            let res = solve_fabrik(
                &joints,
                target,
                req.max_iterations.unwrap_or(24),
                req.tolerance.unwrap_or(1e-3),
            );
            Ok(json!({
                "action": "solve_fabrik",
                "result": res,
            }))
        }
        IkAnimateAction::KeyBone => {
            let name = sanitize_name(req.name.as_deref().ok_or("name is required for key_bone")?)?;
            let mut rig = load_rig(&root_dir, &name)?;
            let clip_name = req.clip_name.unwrap_or_else(|| "Action".into());
            let time = req.time.unwrap_or(0.0).max(0.0);
            let easing = parse_dcc_easing(req.easing.as_deref(), req.out_tangent, req.in_tangent)?;

            let clip_idx = if let Some(idx) = rig.clips.iter().position(|c| c.name == clip_name) {
                idx
            } else {
                rig.clips.push(SkeletalClip {
                    name: clip_name.clone(),
                    duration: time.max(1.0),
                    looping: true,
                    tracks: Vec::new(),
                });
                rig.clips.len() - 1
            };

            let mut keyed_bones = Vec::new();
            if let (Some(chain), Some(target)) = (req.bone_chain.as_ref(), req.target) {
                if chain.is_empty() {
                    return Err("bone_chain cannot be empty".into());
                }
                let mut pts = Vec::with_capacity(chain.len() + 1);
                for &bi in chain {
                    let b = rig
                        .skeleton
                        .bones
                        .get(bi)
                        .ok_or_else(|| format!("bone index {bi} out of range"))?;
                    pts.push(Vec3::from_array(b.head));
                }
                let last_b = &rig.skeleton.bones[*chain.last().expect("non-empty")];
                pts.push(Vec3::from_array(last_b.tail));
                let solved = solve_fabrik(
                    &pts,
                    Vec3::from_array(target),
                    req.max_iterations.unwrap_or(24),
                    req.tolerance.unwrap_or(1e-3),
                );
                let locals = rig.skeleton.rest_local_transforms();
                for (seg_i, &bi) in chain.iter().enumerate() {
                    let world_q = Quat::from_array(solved.rotations[seg_i]).normalize();
                    let local_q = if seg_i == 0 {
                        world_q
                    } else {
                        let parent_q = Quat::from_array(solved.rotations[seg_i - 1]).normalize();
                        (parent_q.inverse() * world_q).normalize()
                    };
                    rig.clips[clip_idx].upsert_key(
                        bi,
                        BoneKeyframe {
                            time,
                            translation: Some(locals[bi].0.to_array()),
                            rotation: Some(local_q.to_array()),
                            easing,
                        },
                    );
                    keyed_bones.push(bi);
                }
            } else {
                let bi = req
                    .bone_index
                    .ok_or("provide `bone_index` or (`bone_chain` + `target`)")?;
                if bi >= rig.skeleton.bones.len() {
                    return Err(format!("bone_index {bi} out of range"));
                }
                rig.clips[clip_idx].upsert_key(
                    bi,
                    BoneKeyframe {
                        time,
                        translation: req.translation,
                        rotation: req.rotation,
                        easing,
                    },
                );
                keyed_bones.push(bi);
            }

            save_rig(&root_dir, &name, &rig)?;
            Ok(json!({
                "action": "key_bone",
                "name": name,
                "clip": clip_name,
                "time": time,
                "keyed_bones": keyed_bones,
                "duration": rig.clips[clip_idx].duration,
            }))
        }
        IkAnimateAction::BakeGlb => {
            let name = sanitize_name(req.name.as_deref().ok_or("name is required for bake_glb")?)?;
            let mesh = load_bmesh(&root_dir, &name)?;
            let rig = load_rig(&root_dir, &name)?;
            let weights = rig
                .weights
                .as_ref()
                .ok_or("rig has no skin weights; run rig_mesh auto_weight first")?;
            let fps = req.fps.unwrap_or(24.0);
            let glb_anims: Vec<GlbAnimation> = rig
                .clips
                .iter()
                .map(|clip| GlbAnimation {
                    name: clip.name.clone(),
                    channels: clip
                        .bake_channels(fps)
                        .into_iter()
                        .map(|ch| GlbAnimationChannel {
                            joint_index: ch.bone_index,
                            times: ch.times,
                            translations: ch.translations,
                            rotations: ch.rotations,
                        })
                        .collect(),
                })
                .collect();

            // Verify CPU skinning succeeds on rest pose before writing.
            let _ = skin_mesh_cpu(
                &mesh,
                &rig.skeleton,
                weights,
                &rig.skeleton.rest_world_matrices(),
            )?;

            let rel_str = req
                .out_path
                .unwrap_or_else(|| format!("assets/{name}_animated.glb"));
            let rel = safe_rel_path(&rel_str)?;
            let full = root_dir.join(&rel);
            let material = GlbMaterial {
                base_color: req.color.unwrap_or([0.8, 0.8, 0.85, 1.0]),
                ..GlbMaterial::default()
            };
            write_skinned_glb(&mesh, material, &rig.skeleton, weights, &glb_anims, &full)?;
            let scene_update = if let Some(sid) = req.spawn_id {
                Some(attach_glb_to_scene(
                    session,
                    &rel,
                    sid,
                    req.pos.unwrap_or([0.0; 3]),
                    &name,
                    req.revision,
                )?)
            } else {
                None
            };
            Ok(json!({
                "action": "bake_glb",
                "name": name,
                "glb_path": rel.to_string_lossy(),
                "fps": fps,
                "animation_count": glb_anims.len(),
                "scene": scene_update,
            }))
        }
        IkAnimateAction::DopeSheet => {
            let id = req
                .entity_id
                .ok_or("entity_id is required for dope_sheet")?;
            let do_retime = req.retime_scale.is_some() || req.retime_offset.is_some();
            if do_retime {
                let rev = req
                    .revision
                    .ok_or("revision is required when retiming dope_sheet")?;
                let scale = req.retime_scale.unwrap_or(1.0);
                let offset = req.retime_offset.unwrap_or(0.0);
                let (commit, (duration, rows)) = session.mutate_world(rev, |_reg, world| {
                    let entity = world
                        .query::<SceneId>()
                        .find_map(|(e, &sid)| (sid.0 == id).then_some(e))
                        .ok_or_else(|| format!("entity {id} not found"))?;
                    let player = world
                        .get_mut::<AnimationPlayer>(entity)
                        .ok_or_else(|| format!("entity {id} has no ferrix.anim component"))?;
                    retime_clip(&mut player.clip, scale, offset);
                    let rows = dope_sheet(&player.clip);
                    let duration = player.clip.duration;
                    Ok((duration, rows))
                })?;
                Ok(json!({
                    "action": "dope_sheet",
                    "entity_id": id,
                    "duration": duration,
                    "rows": rows,
                    "scene": commit,
                }))
            } else {
                let entity = session
                    .world()
                    .query::<SceneId>()
                    .find_map(|(e, &sid)| (sid.0 == id).then_some(e))
                    .ok_or_else(|| format!("entity {id} not found"))?;
                let player = session
                    .world()
                    .get::<AnimationPlayer>(entity)
                    .ok_or_else(|| format!("entity {id} has no ferrix.anim component"))?;
                Ok(json!({
                    "action": "dope_sheet",
                    "entity_id": id,
                    "duration": player.clip.duration,
                    "rows": dope_sheet(&player.clip),
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::Server;
    use serde_json::json;
    use tempfile::tempdir;

    /// M8 Acceptance Gate: agent-driven MCP pipeline programmatically constructing
    /// an asset from initial mesh sculpt through dyntopo, remesh, unwrap, skeletal
    /// rigging, heat-diffusion auto-weight, weight painting, FABRIK and Two-Bone IK,
    /// Bézier animation playback, and animated skinned `.glb` export without
    /// manual intervention.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn m8_end_to_end_agent_dcc_pipeline_via_mcp() {
        let dir = tempdir().unwrap();
        let server = Server::open(dir.path()).unwrap();

        // 1. Create base cylinder mesh for an articulated limb/character asset.
        let r = server
            .execute(
                "sculpt_mesh",
                json!({"action": "create", "name": "hero_arm", "shape": "cylinder", "size": 0.6, "height": 2.0, "subdivide": 1}),
            )
            .unwrap();
        assert!(
            r.structured_content.as_ref().unwrap()["vertices"]
                .as_u64()
                .unwrap()
                > 20
        );

        // 2. Dynamic topology refinement + sculpt strokes (Clay with X symmetry + Smooth).
        let r = server
            .execute(
                "sculpt_mesh",
                json!({"action": "dyntopo", "name": "hero_arm", "center": [0.0, 0.5, 0.0], "radius": 0.9, "max_edge_length": 0.3}),
            )
            .unwrap();
        assert!(
            r.structured_content.as_ref().unwrap()["split_faces"]
                .as_u64()
                .unwrap()
                >= 1
        );

        let r = server
            .execute(
                "sculpt_mesh",
                json!({"action": "stroke", "name": "hero_arm", "brush": "clay", "center": [0.25, 0.3, 0.0], "radius": 0.6, "strength": 0.7, "symmetry": [true, false, false]}),
            )
            .unwrap();
        assert!(
            r.structured_content.as_ref().unwrap()["affected_vertices"]
                .as_u64()
                .unwrap()
                > 0
        );

        let r = server
            .execute(
                "sculpt_mesh",
                json!({"action": "remesh", "name": "hero_arm", "voxel_size": 0.25}),
            )
            .unwrap();
        assert!(
            r.structured_content.as_ref().unwrap()["faces"]
                .as_u64()
                .unwrap()
                >= 24
        );

        let r = server
            .execute(
                "sculpt_mesh",
                json!({"action": "unwrap", "name": "hero_arm", "seam_angle_deg": 45.0}),
            )
            .unwrap();
        assert_eq!(
            r.structured_content.as_ref().unwrap()["uvs_normalized"],
            true
        );

        // 3. Build 3-bone skeleton, run heat-diffusion auto-weight, and paint weights.
        server
            .execute(
                "rig_mesh",
                json!({
                    "action": "init",
                    "name": "hero_arm",
                    "bones": [
                        {"name": "Shoulder", "parent": null, "head": [0.0, -1.0, 0.0], "tail": [0.0, -0.33, 0.0]},
                        {"name": "Elbow", "parent": 0, "head": [0.0, -0.33, 0.0], "tail": [0.0, 0.33, 0.0]},
                        {"name": "Wrist", "parent": 1, "head": [0.0, 0.33, 0.0], "tail": [0.0, 1.0, 0.0]}
                    ]
                }),
            )
            .unwrap();

        let r = server
            .execute(
                "rig_mesh",
                json!({"action": "auto_weight", "name": "hero_arm", "iterations": 16}),
            )
            .unwrap();
        assert!(
            r.structured_content.as_ref().unwrap()["vertices_weighted"]
                .as_u64()
                .unwrap()
                >= 24
        );

        let r = server
            .execute(
                "rig_mesh",
                json!({"action": "paint_weight", "name": "hero_arm", "bone_name": "Wrist", "op": "replace", "center": [0.0, 0.85, 0.0], "radius": 0.4, "strength": 0.8, "value": 0.95}),
            )
            .unwrap();
        assert!(
            r.structured_content.as_ref().unwrap()["modified_vertices"]
                .as_u64()
                .unwrap()
                > 0
        );

        // 4. Solve Two-Bone IK + FABRIK and author Bézier skeletal keyframes.
        let r = server
            .execute(
                "ik_animate",
                json!({"action": "solve_two_bone", "root": [0.0, 0.0, 0.0], "upper_len": 1.0, "lower_len": 1.0, "target": [1.0, 1.0, 0.0], "pole": [0.0, 0.5, 1.0]}),
            )
            .unwrap();
        assert_eq!(
            r.structured_content.as_ref().unwrap()["result"]["reached"],
            true
        );

        server
            .execute(
                "ik_animate",
                json!({"action": "key_bone", "name": "hero_arm", "clip_name": "Reach", "time": 0.0, "bone_chain": [0, 1, 2], "target": [0.0, 1.0, 0.0], "easing": "bezier", "out_tangent": [0.42, 0.0], "in_tangent": [0.58, 1.0]}),
            )
            .unwrap();
        server
            .execute(
                "ik_animate",
                json!({"action": "key_bone", "name": "hero_arm", "clip_name": "Reach", "time": 1.0, "bone_chain": [0, 1, 2], "target": [0.9, 0.4, 0.2], "easing": "linear"}),
            )
            .unwrap();

        // 5. Bake and export animated skinned GLB and attach it to the scene.
        let r = server
            .execute(
                "ik_animate",
                json!({"action": "bake_glb", "name": "hero_arm", "fps": 12.0, "out_path": "assets/hero_arm_anim.glb", "spawn_id": 50, "pos": [0.0, 1.0, 0.0], "revision": 0}),
            )
            .unwrap();
        assert_eq!(r.structured_content.as_ref().unwrap()["animation_count"], 1);
        let glb_bytes = std::fs::read(dir.path().join("assets/hero_arm_anim.glb")).unwrap();
        assert_eq!(&glb_bytes[0..4], b"glTF");
        let json_len = u32::from_le_bytes(glb_bytes[12..16].try_into().unwrap()) as usize;
        let glb_json = std::str::from_utf8(&glb_bytes[20..20 + json_len]).unwrap();
        assert!(glb_json.contains("\"JOINTS_0\""));
        assert!(glb_json.contains("\"animations\""));
        assert!(glb_json.contains("\"Reach\""));

        // 6. Attach a Bézier entity clip and verify dope-sheet retiming + animation sampling.
        let rev = server
            .execute("ecs_query", json!({}))
            .unwrap()
            .structured_content
            .unwrap()["revision"]
            .as_u64()
            .unwrap();
        server
            .execute(
                "anim_edit",
                json!({"action": "set_clip", "id": 50, "revision": rev, "name": "Hover", "duration": 2.0, "looping": true}),
            )
            .unwrap();
        let rev = rev + 1;
        server
            .execute(
                "anim_edit",
                json!({"action": "upsert_key", "id": 50, "revision": rev, "property": "translation", "time": 0.0, "value": [0.0, 1.0, 0.0], "easing": "bezier"}),
            )
            .unwrap();
        let rev = rev + 1;
        server
            .execute(
                "anim_edit",
                json!({"action": "upsert_key", "id": 50, "revision": rev, "property": "translation", "time": 2.0, "value": [0.0, 3.0, 0.0], "easing": "linear"}),
            )
            .unwrap();
        let rev = rev + 1;

        let ds = server
            .execute(
                "ik_animate",
                json!({"action": "dope_sheet", "entity_id": 50, "retime_scale": 0.5, "revision": rev}),
            )
            .unwrap();
        assert!(
            (ds.structured_content.as_ref().unwrap()["duration"]
                .as_f64()
                .unwrap()
                - 1.0)
                .abs()
                < 1e-4
        );

        let sample = server
            .execute(
                "anim_edit",
                json!({"action": "sample", "id": 50, "time": 0.5}),
            )
            .unwrap();
        let y = sample.structured_content.as_ref().unwrap()["tracks"][0]["value"][1]
            .as_f64()
            .unwrap();
        assert!((y - 2.0).abs() < 0.15, "expected ~2.0, got {y}");
    }
}
