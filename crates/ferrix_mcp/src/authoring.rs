//! Typed AI authoring tools: procedural B-Rep GLB meshes, prefabs, individual HUD widgets,
//! and headless 120 Hz AI gameplay sessions + test assertions.

use crate::{
    capture::{self, SceneCaptureOptions},
    state::Session,
};
use ferrix_bmesh::{
    BMesh,
    glb::{GlbMaterial, write_glb},
    modifiers::{CsgOp, MirrorAxis, Modifier, apply_stack},
    uv::unwrap_conformal,
};
use ferrix_core::prelude::{Name, SceneId, Transform, Vec3};
use ferrix_render::scene::MeshAsset;
use ferrix_scene::{
    MeshShape, Visual,
    hud::{HudOp, apply_hud_ops},
    prefab::{instantiate_prefab, save_prefab},
};
use ferrix_ui::{UiNode, UiTree};
use horror_kit::scene_play::{LiveScene, PlayInput, PlaySnapshot};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

fn validate_relative_path(raw: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(raw);
    if raw.trim().is_empty() || p.is_absolute() {
        return Err("path must be non-empty and project-relative".into());
    }
    if !p
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err("path must not contain parent '..' segments".into());
    }
    Ok(p)
}

// ---------------------------------------------------------------------------
// 1. Individual HUD widget transactions (`hud_apply_tx`)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HudTx {
    /// JSON array of individual HUD widget operations (`add`, `update`, `remove`).
    #[schemars(length(min = 1, max = 64))]
    pub operations: Vec<Value>,
    /// When true, atomically sync both `.ferrix/hud.ron` and `.ferrix/hud.json`.
    #[serde(default)]
    pub save: bool,
}

pub fn execute_hud_tx(project_root: &Path, req: HudTx) -> Result<Value, String> {
    let ops: Vec<HudOp> = req
        .operations
        .into_iter()
        .map(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let hud_dir = project_root.join(".ferrix");
    let hud_path = hud_dir.join("hud.ron");
    let current = if hud_path.is_file() {
        let src = fs::read_to_string(&hud_path).map_err(|e| e.to_string())?;
        UiTree::from_ron(&src).map_err(|e| e.to_string())?
    } else {
        UiTree::new(UiNode::new("hud_root"))
    };
    let next = apply_hud_ops(&current, &ops)?;
    if req.save {
        ferrix_scene::save_hud(&hud_dir, &next).map_err(|e| e.to_string())?;
    }
    Ok(json!({
        "saved": req.save,
        "root_id": next.root.id,
        "child_count": next.root.children.len(),
        "tree": next,
    }))
}

// ---------------------------------------------------------------------------
// 2. Prefab workflows (`prefab_tool`)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrefabAction {
    Save,
    Instantiate,
    List,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrefabReq {
    pub action: PrefabAction,
    /// Prefab name or relative path under `prefabs/` (e.g. `"crate"` -> `prefabs/crate.ron`).
    pub name: Option<String>,
    /// Scene entity ID to export when `action` is `"save"`.
    pub id: Option<u64>,
    /// Current scene revision required when `action` is `"instantiate"`.
    pub revision: Option<u64>,
    /// Optional world-space root translation override when instantiating.
    pub translation: Option<[f32; 3]>,
    /// Optional root entity name override when instantiating.
    pub name_override: Option<String>,
}

fn prefab_path(project_root: &Path, name: &str) -> Result<PathBuf, String> {
    let clean = name.trim();
    if clean.is_empty() {
        return Err("prefab name is required".into());
    }
    let rel = if Path::new(clean)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ron"))
    {
        if clean.contains('/') || clean.contains('\\') {
            validate_relative_path(clean)?
        } else {
            PathBuf::from("prefabs").join(clean)
        }
    } else {
        validate_relative_path(&format!("prefabs/{clean}.ron"))?
    };
    Ok(project_root.join(rel))
}

pub fn execute_prefab(session: &mut Session, req: PrefabReq) -> Result<Value, String> {
    match req.action {
        PrefabAction::List => {
            let dir = session.project_root().join("prefabs");
            let mut items = Vec::new();
            if dir.is_dir() {
                for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
                    let entry = entry.map_err(|e| e.to_string())?;
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) == Some("ron") {
                        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                            items.push(stem.to_owned());
                        }
                    }
                }
            }
            items.sort();
            Ok(json!({ "prefabs": items }))
        }
        PrefabAction::Save => {
            let name = req.name.as_deref().ok_or("prefab name required")?;
            let id = req.id.ok_or("entity id required to save prefab")?;
            let path = prefab_path(session.project_root(), name)?;
            let ids = save_prefab(session.registry(), session.world(), id, &path)?;
            Ok(json!({
                "saved": true,
                "path": path.strip_prefix(session.project_root()).unwrap_or(&path).display().to_string(),
                "entity_ids": ids,
            }))
        }
        PrefabAction::Instantiate => {
            let name = req.name.as_deref().ok_or("prefab name required")?;
            let revision = req
                .revision
                .ok_or("revision required to instantiate prefab")?;
            let path = prefab_path(session.project_root(), name)?;
            let translation = req.translation;
            let name_override = req.name_override;
            let (status, spawned) = session.mutate_world(revision, |reg, world| {
                instantiate_prefab(reg, world, &path, translation, name_override.as_deref())
            })?;
            Ok(json!({
                "revision": status["revision"],
                "count": status["count"],
                "spawned_ids": spawned,
                "undo": status["undo"],
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Procedural B-Rep mesh + GLB export (`mesh_create`)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BMeshShape {
    Cube,
    Plane,
    Cylinder,
    Sphere,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum MeshModifierSpec {
    Mirror {
        axis: String,
        #[serde(default)]
        offset: f32,
    },
    LinearArray {
        count: u32,
        offset: [f32; 3],
    },
    RadialArray {
        count: u32,
        radius: f32,
    },
    Subdivide {
        levels: u8,
    },
    CsgBox {
        mode: String,
        center: [f32; 3],
        half_extents: [f32; 3],
    },
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MeshCreateReq {
    /// Base primitive shape (`cube`, `plane`, `cylinder`, `sphere`).
    pub shape: BMeshShape,
    /// Project-relative output path, e.g. `"assets/pillar.glb"`.
    pub file: String,
    #[serde(default = "default_one")]
    pub size: f32,
    #[serde(default = "default_one")]
    pub height: f32,
    #[serde(default = "default_segments")]
    pub segments: u32,
    #[serde(default)]
    pub modifiers: Vec<MeshModifierSpec>,
    #[serde(default = "default_true")]
    pub uv_unwrap: bool,
    #[serde(default = "default_color")]
    pub color: [f32; 3],
    #[serde(default = "default_roughness")]
    pub roughness: f32,
    #[serde(default)]
    pub metallic: f32,
    /// Optional scene entity ID to spawn (or attach `ferrix.mesh` if it already exists).
    pub spawn_id: Option<u64>,
    pub spawn_name: Option<String>,
    pub translation: Option<[f32; 3]>,
    /// Required when `spawn_id` is set.
    pub revision: Option<u64>,
}

const fn default_one() -> f32 {
    1.0
}
const fn default_segments() -> u32 {
    16
}
const fn default_true() -> bool {
    true
}
const fn default_color() -> [f32; 3] {
    [0.75, 0.78, 0.82]
}
const fn default_roughness() -> f32 {
    0.45
}

fn parse_modifier(spec: &MeshModifierSpec) -> Result<Modifier, String> {
    match spec {
        MeshModifierSpec::Mirror { axis, offset } => {
            let ax = match axis.to_ascii_lowercase().as_str() {
                "x" => MirrorAxis::X,
                "y" => MirrorAxis::Y,
                "z" => MirrorAxis::Z,
                other => return Err(format!("invalid mirror axis {other:?}")),
            };
            Ok(Modifier::Mirror {
                axis: ax,
                offset: *offset,
            })
        }
        MeshModifierSpec::LinearArray { count, offset } => Ok(Modifier::LinearArray {
            count: *count,
            offset: *offset,
        }),
        MeshModifierSpec::RadialArray { count, radius } => Ok(Modifier::RadialArray {
            count: *count,
            radius: *radius,
        }),
        MeshModifierSpec::Subdivide { levels } => Ok(Modifier::Subdivide { levels: *levels }),
        MeshModifierSpec::CsgBox {
            mode,
            center,
            half_extents,
        } => {
            let csg = match mode.to_ascii_lowercase().as_str() {
                "union" => CsgOp::Union,
                "difference" | "subtract" => CsgOp::Difference,
                "intersection" | "intersect" => CsgOp::Intersection,
                other => return Err(format!("invalid csg mode {other:?}")),
            };
            Ok(Modifier::CsgBox {
                op: csg,
                center: *center,
                half_extents: *half_extents,
            })
        }
    }
}

pub fn execute_mesh_create(session: &mut Session, req: MeshCreateReq) -> Result<Value, String> {
    if !req.size.is_finite() || req.size <= 0.0 || !req.height.is_finite() || req.height <= 0.0 {
        return Err("mesh size and height must be positive finite numbers".into());
    }
    let rel = validate_relative_path(&req.file)?;
    if rel.extension().and_then(|e| e.to_str()) != Some("glb") {
        return Err("mesh output file must end with .glb".into());
    }

    let base = match req.shape {
        BMeshShape::Cube => BMesh::cube(req.size),
        BMeshShape::Plane => BMesh::plane(req.size, req.height),
        BMeshShape::Cylinder => BMesh::cylinder(req.size * 0.5, req.height, req.segments),
        BMeshShape::Sphere => {
            BMesh::sphere(req.size * 0.5, (req.segments / 2).max(4), req.segments)
        }
    };
    let mods: Vec<Modifier> = req
        .modifiers
        .iter()
        .map(parse_modifier)
        .collect::<Result<Vec<_>, _>>()?;
    let mut mesh = if mods.is_empty() {
        base
    } else {
        apply_stack(&base, &mods)
    };
    if req.uv_unwrap {
        let _ = unwrap_conformal(&mut mesh, 60.0);
    }

    let full_path = session.project_root().join(&rel);
    let mat = GlbMaterial {
        base_color: [req.color[0], req.color[1], req.color[2], 1.0],
        roughness: req.roughness,
        metallic: req.metallic,
    };
    write_glb(&mesh, mat, &full_path)?;
    let tris = mesh.to_triangles();

    let mut spawned_revision = None;
    if let Some(id) = req.spawn_id {
        let revision = req
            .revision
            .ok_or("revision required when spawn_id is set")?;
        let root = session.project_root().to_path_buf();
        let rel_clone = rel.clone();
        let name = req.spawn_name.unwrap_or_else(|| format!("Mesh {id}"));
        let pos = req.translation.unwrap_or([0.0, 0.5, 0.0]);
        if !pos.iter().all(|v| v.is_finite()) {
            return Err("translation must be finite".into());
        }
        let color = req.color;
        let roughness = req.roughness;
        let (status, ()) = session.mutate_world(revision, |_reg, world| {
            let entity = if let Some((existing, _)) =
                world.query::<SceneId>().find(|(_, sid)| sid.0 == id)
            {
                existing
            } else {
                world.spawn((
                    SceneId(id),
                    Name(name),
                    Transform::from_xyz(pos[0], pos[1], pos[2]),
                ))
            };
            world.insert(entity, MeshAsset::new(&root, rel_clone));
            world.insert(
                entity,
                Visual {
                    shape: MeshShape::Box,
                    color,
                    roughness,
                    emissive: 0.0,
                },
            );
            Ok(())
        })?;
        spawned_revision = status["revision"].as_u64();
    }

    Ok(json!({
        "file": rel.to_string_lossy().replace('\\', "/"),
        "vertices": tris.positions.len(),
        "triangles": tris.indices.len() / 3,
        "spawned_id": req.spawn_id,
        "revision": spawned_revision.unwrap_or_else(|| session.revision()),
    }))
}

// ---------------------------------------------------------------------------
// 4. Headless 120 Hz AI Gameplay Session & Test Runner (`game_play`)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlayAction {
    Start,
    Step,
    State,
    Stop,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GamePlayReq {
    pub action: PlayAction,
    /// Optional project-relative scene path (defaults to the active scene).
    pub scene: Option<String>,
    /// Enable horror flashlight/fog mood on `start`.
    #[serde(default)]
    pub horror_mood: bool,
    /// Number of 120 Hz fixed ticks to advance on `step` (1..=1200, default 60 = 0.5s).
    pub ticks: Option<u32>,
    /// Player controls applied during `step`.
    #[serde(default)]
    pub input: PlayInputSchema,
    /// Capture a first-person POV PNG of the live game state.
    #[serde(default)]
    pub capture_pov: bool,
    /// Optional path to write the captured POV PNG.
    pub output_path: Option<String>,
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
}

const fn default_width() -> u32 {
    768
}
const fn default_height() -> u32 {
    512
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct PlayInputSchema {
    pub forward: f32,
    pub right: f32,
    pub jump: bool,
    pub turn_x: f32,
    pub turn_y: f32,
    pub sprint: bool,
    pub toggle_flashlight: bool,
    pub look_yaw_delta: f32,
    pub look_pitch_delta: f32,
}

impl From<PlayInputSchema> for PlayInput {
    fn from(v: PlayInputSchema) -> Self {
        Self {
            forward: v.forward,
            right: v.right,
            jump: v.jump,
            turn_x: v.turn_x,
            turn_y: v.turn_y,
            sprint: v.sprint,
            toggle_flashlight: v.toggle_flashlight,
            look_yaw_delta: v.look_yaw_delta,
            look_pitch_delta: v.look_pitch_delta,
        }
    }
}

type PlayReply = std::sync::mpsc::Sender<Result<(Value, Option<Vec<u8>>), String>>;

struct PlayCommand {
    project_root: PathBuf,
    default_scene: PathBuf,
    req: GamePlayReq,
    reply: PlayReply,
}

/// Thread-safe handle to a dedicated single-threaded `LiveScene` gameplay runner.
#[derive(Default)]
pub struct PlayHost {
    tx: Option<std::sync::mpsc::Sender<PlayCommand>>,
}

impl PlayHost {
    pub fn execute(
        &mut self,
        project_root: PathBuf,
        default_scene: PathBuf,
        req: GamePlayReq,
    ) -> Result<(Value, Option<Vec<u8>>), String> {
        let tx = self.tx.get_or_insert_with(|| {
            let (tx, rx) = std::sync::mpsc::channel::<PlayCommand>();
            std::thread::spawn(move || {
                let mut live: Option<LiveScene> = None;
                for cmd in rx {
                    let res = execute_game_play(
                        &mut live,
                        &cmd.project_root,
                        &cmd.default_scene,
                        &cmd.req,
                    );
                    let _ = cmd.reply.send(res);
                }
            });
            tx
        });
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        tx.send(PlayCommand {
            project_root,
            default_scene,
            req,
            reply: reply_tx,
        })
        .map_err(|_| "gameplay worker stopped".to_owned())?;
        reply_rx
            .recv()
            .map_err(|_| "gameplay worker closed".to_owned())?
    }
}

fn execute_game_play(
    live: &mut Option<LiveScene>,
    project_root: &Path,
    default_scene: &Path,
    req: &GamePlayReq,
) -> Result<(Value, Option<Vec<u8>>), String> {
    match req.action {
        PlayAction::Start => {
            let scene_path = if let Some(rel) = req.scene.as_deref() {
                project_root.join(validate_relative_path(rel)?)
            } else {
                default_scene.to_path_buf()
            };
            let scene = LiveScene::load(&scene_path, req.horror_mood)?;
            let snap = scene.snapshot();
            *live = Some(scene);
            let png = maybe_capture_pov(live.as_mut(), req)?;
            Ok((json!({"active": true, "state": snap}), png))
        }
        PlayAction::Step => {
            let scene = live
                .as_mut()
                .ok_or("no active play session; call game_play with action='start' first")?;
            let ticks = req.ticks.unwrap_or(60);
            if !(1..=1200).contains(&ticks) {
                return Err("ticks must be between 1 and 1200".into());
            }
            scene.step_headless(ticks, req.input.into());
            let snap = scene.snapshot();
            let png = maybe_capture_pov(Some(scene), req)?;
            Ok((
                json!({"active": true, "ticks_stepped": ticks, "state": snap}),
                png,
            ))
        }
        PlayAction::State => {
            let scene = live
                .as_mut()
                .ok_or("no active play session; call game_play with action='start' first")?;
            let snap = scene.snapshot();
            let png = maybe_capture_pov(Some(scene), req)?;
            Ok((json!({"active": true, "state": snap}), png))
        }
        PlayAction::Stop => {
            *live = None;
            Ok((json!({"active": false}), None))
        }
    }
}

fn maybe_capture_pov(
    scene: Option<&mut LiveScene>,
    req: &GamePlayReq,
) -> Result<Option<Vec<u8>>, String> {
    if !req.capture_pov && req.output_path.is_none() {
        return Ok(None);
    }
    let Some(scene) = scene else {
        return Ok(None);
    };
    let (eye, target, spotlight) = scene.pov_camera();
    let root = scene.project_root().to_path_buf();
    let (objects, lights, env) = scene.collect_drawables();
    let opts = SceneCaptureOptions {
        width: req.width,
        height: req.height,
        eye,
        target,
        fov_deg: 68.0,
        show_grid: env.show_grid,
        include_hud: true,
        spotlight,
    };
    let bytes = capture::drawables_png(objects, lights, env, &root, &opts, &[])
        .map_err(|e| e.to_string())?;
    if let Some(out) = &req.output_path {
        let path = PathBuf::from(out);
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        fs::write(&path, &bytes).map_err(|e| e.to_string())?;
    }
    Ok(Some(bytes))
}

// ---------------------------------------------------------------------------
// 5. Headless Play-Test Script Runner (for `ferrix play-test`)
// ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlayAssertion {
    pub min_x: Option<f32>,
    pub max_x: Option<f32>,
    pub min_y: Option<f32>,
    pub max_y: Option<f32>,
    pub min_z: Option<f32>,
    pub max_z: Option<f32>,
    pub grounded: Option<bool>,
    pub min_collected: Option<u32>,
    pub max_distance_to: Option<(u64, f32)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayScriptStep {
    #[serde(default = "default_step_ticks")]
    pub ticks: u32,
    #[serde(default)]
    pub input: PlayInputSchema,
    #[serde(default)]
    pub assert: Option<PlayAssertion>,
}

const fn default_step_ticks() -> u32 {
    60
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlayTestScript {
    pub horror_mood: bool,
    pub steps: Vec<PlayScriptStep>,
}

impl Default for PlayTestScript {
    fn default() -> Self {
        Self {
            horror_mood: false,
            steps: vec![PlayScriptStep {
                ticks: 60,
                input: PlayInputSchema::default(),
                assert: None,
            }],
        }
    }
}

fn check_assertion(
    step_idx: usize,
    snap: &PlaySnapshot,
    assertion: &PlayAssertion,
) -> Result<(), String> {
    let [px, py, pz] = snap.player_pos;
    if let Some(v) = assertion.min_x {
        if px < v {
            return Err(format!("step {step_idx}: player x {px:.3} < min_x {v}"));
        }
    }
    if let Some(v) = assertion.max_x {
        if px > v {
            return Err(format!("step {step_idx}: player x {px:.3} > max_x {v}"));
        }
    }
    if let Some(v) = assertion.min_y {
        if py < v {
            return Err(format!("step {step_idx}: player y {py:.3} < min_y {v}"));
        }
    }
    if let Some(v) = assertion.max_y {
        if py > v {
            return Err(format!("step {step_idx}: player y {py:.3} > max_y {v}"));
        }
    }
    if let Some(v) = assertion.min_z {
        if pz < v {
            return Err(format!("step {step_idx}: player z {pz:.3} < min_z {v}"));
        }
    }
    if let Some(v) = assertion.max_z {
        if pz > v {
            return Err(format!("step {step_idx}: player z {pz:.3} > max_z {v}"));
        }
    }
    if let Some(expected_grounded) = assertion.grounded {
        if snap.grounded != expected_grounded {
            return Err(format!(
                "step {step_idx}: player grounded={} != expected {expected_grounded}",
                snap.grounded
            ));
        }
    }
    if let Some(min_c) = assertion.min_collected {
        if snap.collected_count < min_c {
            return Err(format!(
                "step {step_idx}: collected {} < min_collected {min_c}",
                snap.collected_count
            ));
        }
    }
    if let Some((entity_id, max_dist)) = assertion.max_distance_to {
        let ent = snap
            .entities
            .iter()
            .find(|e| e.id == entity_id)
            .ok_or_else(|| format!("step {step_idx}: entity {entity_id} not found"))?;
        let dist = (Vec3::from_array(snap.player_pos) - Vec3::from_array(ent.translation)).length();
        if dist > max_dist {
            return Err(format!(
                "step {step_idx}: distance to entity {entity_id} is {dist:.3} > {max_dist}"
            ));
        }
    }
    Ok(())
}

/// Run a headless 120 Hz gameplay test script against `scene_path`, optionally capturing a
/// final first-person POV PNG.
///
/// # Errors
/// Returns an error if the scene fails to load, any assertion fails, or PNG capture fails.
pub fn run_play_test(
    scene_path: &Path,
    script: &PlayTestScript,
    pov_out: Option<&Path>,
) -> Result<Value, String> {
    let mut live = LiveScene::load(scene_path, script.horror_mood)?;
    let mut total_ticks = 0u64;
    for (idx, step) in script.steps.iter().enumerate() {
        if !(1..=2400).contains(&step.ticks) {
            return Err(format!("step {idx}: ticks must be 1..=2400"));
        }
        live.step_headless(step.ticks, step.input.into());
        total_ticks += u64::from(step.ticks);
        let snap = live.snapshot();
        if let Some(a) = &step.assert {
            check_assertion(idx, &snap, a)?;
        }
    }
    let final_snap = live.snapshot();
    if let Some(out) = pov_out {
        let (eye, target, spotlight) = live.pov_camera();
        let root = live.project_root().to_path_buf();
        let (objects, lights, env) = live.collect_drawables();
        let opts = SceneCaptureOptions {
            width: 768,
            height: 512,
            eye,
            target,
            fov_deg: 68.0,
            show_grid: env.show_grid,
            include_hud: true,
            spotlight,
        };
        let bytes = capture::drawables_png(objects, lights, env, &root, &opts, &[])
            .map_err(|e| e.to_string())?;
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        fs::write(out, bytes).map_err(|e| e.to_string())?;
    }
    Ok(json!({
        "passed": true,
        "steps": script.steps.len(),
        "total_ticks": total_ticks,
        "pov_saved": pov_out.map(|p| p.display().to_string()),
        "state": final_snap,
    }))
}
