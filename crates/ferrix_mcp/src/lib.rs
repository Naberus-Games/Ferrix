//! Native Ferrix MCP service. A single session serializes mutations and owns its world
//! and optional headless 120 Hz gameplay session.
mod authoring;
pub mod blender_bridge;
mod capture;
mod state;
mod tools_dcc;
mod tools_depot;
mod tools_ext;
use authoring::{
    GamePlayReq, HudTx, MeshCreateReq, PlayHost, PrefabReq, execute_hud_tx, execute_mesh_create,
    execute_prefab,
};
pub use authoring::{PlayTestScript, run_play_test};
use base64::{Engine, engine::general_purpose::STANDARD};
pub use capture::{SceneCaptureOptions, scene_png};
use ferrix_core::prelude::Vec3;
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParam, CallToolResult, Content, ListToolsResult, PaginatedRequestParam,
        ServerCapabilities, ServerInfo, Tool,
    },
    service::RequestContext,
};
use schemars::JsonSchema;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use state::{History, Layout, Query, Session, Step, Sync, Transaction};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tools_dcc::{
    IkAnimateReq, RigMeshReq, SculptMeshReq, execute_ik_animate, execute_rig_mesh,
    execute_sculpt_mesh,
};
use tools_depot::{
    OverridePatchReq, ValidateDepotReq, execute_override_patch, execute_validate_depot,
};
use tools_ext::{
    AnimEditReq, MaterialReq, PluginRunReq, TerrainReq, execute_anim_edit, execute_material,
    execute_plugin_run, execute_terrain,
};

#[derive(Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
struct Inspect {
    /// `"scene"` for full PBR `SceneRenderer` + GLBs + lights + HUD, or `"sandbox"` for legacy cube.
    mode: Option<String>,
    /// Optional camera eye position `[x, y, z]`.
    eye: Option<[f32; 3]>,
    /// Optional camera look-at target `[x, y, z]`.
    target: Option<[f32; 3]>,
    /// Optional `SceneId` to frame automatically.
    focus_id: Option<u64>,
    /// Vertical field of view in degrees (default 54).
    fov: Option<f32>,
    /// Output width in pixels (64..=2048, default 768).
    width: Option<u32>,
    /// Output height in pixels (64..=2048, default 512).
    height: Option<u32>,
    /// Show reference floor grid (default true).
    show_grid: Option<bool>,
    /// Composite `.ferrix/hud.ron` over the scene (default true).
    include_hud: Option<bool>,
    /// Optional file path to save the rendered PNG on disk.
    output_path: Option<String>,
}

fn spec<T: JsonSchema>(name: &'static str, description: &'static str) -> Tool {
    Tool::new(
        name,
        description,
        schemars::schema_for!(T)
            .as_object()
            .expect("object schema")
            .clone(),
    )
}

/// Machine-readable schemas for the CLI and MCP transport.
#[must_use]
pub fn tools() -> Vec<Tool> {
    vec![
        spec::<Query>(
            "ecs_query",
            "Read the revision, UI and entities in SceneId order. Optional exact filters are ANDed.",
        ),
        spec::<Transaction>(
            "ecs_apply_tx",
            "Atomically edit the in-memory scene at the queried revision. Use stable positive integer IDs. Move sets local translation only. Unsaved starter requires cube 2. Rotations are normalized XYZW.",
        ),
        spec::<History>(
            "scene_history",
            "Undo or redo one transaction, reload or playtest batch in memory. Disk is unchanged.",
        ),
        spec::<Sync>(
            "scene_diff_sync",
            "Diff in-memory ECS against disk or starter scene. Explicit save or reload requires revision. Save writes the active scene file only.",
        ),
        spec::<Step>(
            "playtest_step",
            "Run 1 to 600 fixed 60 Hz velocity integration ticks on the sandbox world. For full 120 Hz gameplay with physics, scripts and player controls, use game_play.",
        ),
        spec::<Layout>(
            "ui_apply_tx",
            "Replace the inspection overlay with a validated tree of solid RGB panels at the given revision. 768x512, parent-relative pixels, max 128 panels and 8 levels. Empty clears.",
        ),
        spec::<Inspect>(
            "viewport_inspect",
            "Render the scene offscreen to a PNG with metadata. Uses full PBR SceneRenderer (GLBs, lights, shadows, .ferrix/hud.ron) when mode='scene', camera options are set, or scene visuals exist; otherwise renders the legacy sandbox cube.",
        ),
        spec::<HudTx>(
            "hud_apply_tx",
            "Apply individual add/update/remove widget operations to .ferrix/hud.ron without replacing the whole tree. Set save=true to atomically sync .ferrix/hud.ron and .ferrix/hud.json.",
        ),
        spec::<PrefabReq>(
            "prefab_tool",
            "Save an entity subtree to prefabs/<name>.ron, list saved prefabs, or instantiate a prefab into the scene with optional translation and name overrides.",
        ),
        spec::<MeshCreateReq>(
            "mesh_create",
            "Generate a procedural B-Rep mesh (cube/plane/cylinder/sphere + modifiers + UV unwrap), export a standard .glb under assets/, and optionally spawn/attach ferrix.mesh so it renders in the editor and runtime.",
        ),
        spec::<GamePlayReq>(
            "game_play",
            "Play any saved scene headlessly at 120 Hz with real physics, scripts, collision, and player controls (start/step/state/stop) with optional first-person POV PNG capture.",
        ),
        spec::<AnimEditReq>(
            "anim_edit",
            "Inspect, edit, and sample keyframe animation tracks (ferrix.anim) on any entity: query, set_clip, upsert_key, remove_key, and sample.",
        ),
        spec::<MaterialReq>(
            "material_create",
            "Create, list, or compile node-based PBR material graphs (assets/materials/<name>.mat.ron + .wgsl) and optionally apply base visual properties to an entity.",
        ),
        spec::<PluginRunReq>(
            "plugin_run",
            "List, verify SHA-256 manifests, or execute sandboxed Wasm plugin exports (fn(f32)->f32) with fuel and memory limits.",
        ),
        spec::<TerrainReq>(
            "terrain_create",
            "Generate, sculpt, or sample procedural heightfield terrain (ferrix.terrain + .glb mesh) that collides with the 120 Hz player and renders in the editor and Play Mode.",
        ),
        spec::<SculptMeshReq>(
            "sculpt_mesh",
            "Digital sculpting workspace (assets/dcc/<name>.bmesh.ron): create primitives, apply clay/flatten/pinch/grab/smooth/crease strokes with symmetry, dyntopo subdivision, Surface Nets voxel remesh, conformal UV unwrap, and export .glb.",
        ),
        spec::<RigMeshReq>(
            "rig_mesh",
            "Skeletal rigging (assets/dcc/<name>.rig.ron): author bone hierarchies, run heat-diffusion automatic weight skinning, apply normalized multi-bone weight painting brushes, and export skinned .glb.",
        ),
        spec::<IkAnimateReq>(
            "ik_animate",
            "Inverse kinematics & non-linear animation sequencer: solve Two-Bone IK or FABRIK chains, author Bézier bone keyframes, inspect/retime entity dope sheets, and bake animated skinned .glb files.",
        ),
        spec::<ValidateDepotReq>(
            "validate_depot",
            "Run Phase 5 strict depot release validation gates (spoiler-leak, reference integrity, and cross-platform portability) against the project and active/specified scene.",
        ),
        spec::<OverridePatchReq>(
            "override_patch",
            "Atomically merge environment and per-SceneId tuning overrides into scenes/<level>.overrides.ron without mutating the base scene .ron file. Supports dry-run (save=false), entity removal, and orphan SceneId reporting.",
        ),
    ]
}

/// Machine-readable schemas for the CLI and MCP transport, including embedded `blender_*` tools.
#[must_use]
pub fn tools_with_blender() -> Vec<Tool> {
    let mut all = tools();
    all.extend(blender_bridge::blender_tools());
    all
}

fn parse<T: DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| e.to_string())
}

struct ServerState {
    session: Session,
    play: PlayHost,
}

#[derive(Clone)]
pub struct Server {
    state: Arc<Mutex<ServerState>>,
    blender: Option<Arc<blender_bridge::BlenderBridgeConfig>>,
}

/// Resolve the project's default entry scene (`scenes/main.ron` or `.ferrix/project.ron`'s
/// `main_scene`, falling back to legacy `.ferrix/sandbox.ron`).
#[must_use]
pub fn resolve_default_scene(root: &Path) -> PathBuf {
    if let Ok(raw) = std::fs::read_to_string(root.join(".ferrix/project.ron")) {
        if let Some(line) = raw
            .lines()
            .find(|l| l.trim_start().starts_with("main_scene:"))
        {
            if let Some((_, rest)) = line.split_once(':') {
                let trimmed = rest.trim().trim_end_matches(',');
                let inner = trimmed
                    .strip_prefix("Some(")
                    .and_then(|s| s.strip_suffix(')'))
                    .unwrap_or(trimmed)
                    .trim()
                    .trim_matches('"');
                if !inner.is_empty() && inner != "None" {
                    let candidate = root.join(inner);
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }
        }
    }
    let main_scene = root.join("scenes/main.ron");
    if main_scene.is_file() {
        return main_scene;
    }
    let legacy = root.join(".ferrix/sandbox.ron");
    if legacy.is_file() {
        return legacy;
    }
    if root.join(".ferrix/project.ron").is_file() {
        main_scene
    } else {
        legacy
    }
}

impl Server {
    /// Open the project's default entry scene (`scenes/main.ron` or `.ferrix/sandbox.ron`),
    /// falling back to the bundled starter scene.
    /// # Errors
    /// Returns an error for an unreadable or invalid saved scene.
    pub fn open(root: &Path) -> Result<Self, String> {
        Self::open_scene(root, None)
    }

    /// Open a specific scene file within `root` (defaults to `scenes/main.ron` or legacy `.ferrix/sandbox.ron`).
    /// # Errors
    /// Returns an error for an unreadable or invalid saved scene.
    pub fn open_scene(root: &Path, scene: Option<&Path>) -> Result<Self, String> {
        Self::open_scene_with_blender(root, scene, None)
    }

    /// Open a specific scene file within `root` with an optional Blender 5.0+ bridge configuration.
    /// # Errors
    /// Returns an error for an unreadable or invalid saved scene.
    pub fn open_scene_with_blender(
        root: &Path,
        scene: Option<&Path>,
        cfg: Option<blender_bridge::BlenderBridgeConfig>,
    ) -> Result<Self, String> {
        let scene_path = match scene {
            Some(p) if p.is_absolute() => p.to_path_buf(),
            Some(p) => root.join(p),
            None => resolve_default_scene(root),
        };
        let blender = cfg.map(|mut c| {
            if c.project_root.is_none() {
                c.project_root = Some(root.to_path_buf());
            }
            Arc::new(c)
        });
        Ok(Self {
            state: Arc::new(Mutex::new(ServerState {
                session: Session::open_scene(root.to_path_buf(), scene_path)?,
                play: PlayHost::default(),
            })),
            blender,
        })
    }

    /// Execute a typed tool request in this session without a transport.
    /// # Errors
    /// Rejects unknown tools, malformed input, stale revisions and invalid scenes.
    #[allow(clippy::too_many_lines)]
    pub fn execute(&self, name: &str, args: Value) -> Result<CallToolResult, String> {
        if !args.is_object() {
            return Err("expected an argument object".into());
        }
        if name.starts_with("blender_") {
            if let Some(cfg) = &self.blender {
                let value = blender_bridge::call(cfg, name, &args)?;
                return Ok(CallToolResult::structured(value));
            }
            return Err("unknown tool".into());
        }
        let mut guard = self.state.lock().map_err(|_| "session unavailable")?;
        let result = match name {
            "ecs_query" => guard.session.query(&parse(args)?)?,
            "ecs_apply_tx" => guard.session.edit(parse(args)?)?,
            "scene_history" => guard.session.history(&parse(args)?)?,
            "scene_diff_sync" => guard.session.sync(&parse(args)?)?,
            "playtest_step" => guard.session.step(&parse(args)?)?,
            "ui_apply_tx" => guard.session.layout(parse(args)?)?,
            "hud_apply_tx" => {
                let root = guard.session.project_root().to_path_buf();
                execute_hud_tx(&root, parse(args)?)?
            }
            "prefab_tool" => execute_prefab(&mut guard.session, parse(args)?)?,
            "mesh_create" => execute_mesh_create(&mut guard.session, parse(args)?)?,
            "anim_edit" => execute_anim_edit(&mut guard.session, parse(args)?)?,
            "material_create" => execute_material(&mut guard.session, parse(args)?)?,
            "plugin_run" => {
                let root = guard.session.project_root().to_path_buf();
                execute_plugin_run(&root, &parse(args)?)?
            }
            "terrain_create" => execute_terrain(&mut guard.session, parse(args)?)?,
            "sculpt_mesh" => execute_sculpt_mesh(&mut guard.session, parse(args)?)?,
            "rig_mesh" => execute_rig_mesh(&mut guard.session, parse(args)?)?,
            "ik_animate" => execute_ik_animate(&mut guard.session, parse(args)?)?,
            "validate_depot" => execute_validate_depot(&guard.session, &parse(args)?)?,
            "override_patch" => execute_override_patch(&guard.session, &parse(args)?)?,
            "game_play" => {
                let root = guard.session.project_root().to_path_buf();
                let default_scene = guard.session.scene_path().to_path_buf();
                let (meta, png) = guard.play.execute(root, default_scene, parse(args)?)?;
                let mut out = CallToolResult::structured(meta);
                if let Some(bytes) = png {
                    out.content
                        .push(Content::image(STANDARD.encode(bytes), "image/png"));
                }
                return Ok(out);
            }
            "viewport_inspect" => {
                let req: Inspect = parse(args)?;
                let explicit_scene = req.mode.as_deref() == Some("scene")
                    || req.eye.is_some()
                    || req.target.is_some()
                    || req.focus_id.is_some()
                    || req.width.is_some()
                    || req.height.is_some()
                    || req.output_path.is_some();
                let use_scene = match req.mode.as_deref() {
                    Some("sandbox") => false,
                    Some("scene") => true,
                    Some(other) => return Err(format!("unknown inspect mode {other:?}")),
                    None => explicit_scene || guard.session.has_scene_visuals(),
                };
                if use_scene {
                    let width = req.width.unwrap_or(768);
                    let height = req.height.unwrap_or(512);
                    let (meta, focus) = guard.session.inspect_scene(req.focus_id, width, height)?;
                    let default_target = focus.unwrap_or(Vec3::new(0.0, 0.8, 0.0));
                    let target = req.target.map_or(default_target, Vec3::from_array);
                    let eye = req
                        .eye
                        .map_or(target + Vec3::new(5.0, 3.6, 6.5), Vec3::from_array);
                    let opts = SceneCaptureOptions {
                        width,
                        height,
                        eye,
                        target,
                        fov_deg: req.fov.unwrap_or(54.0),
                        show_grid: req.show_grid.unwrap_or(true),
                        include_hud: req.include_hud.unwrap_or(true),
                        spotlight: None,
                    };
                    let bytes = capture::scene_png(
                        guard.session.world(),
                        guard.session.project_root(),
                        &opts,
                        guard.session.panels(),
                    )
                    .map_err(|e| e.to_string())?;
                    if let Some(out_path) = req.output_path {
                        let p = PathBuf::from(&out_path);
                        if let Some(parent) = p.parent() {
                            if !parent.as_os_str().is_empty() {
                                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                            }
                        }
                        fs::write(&p, &bytes).map_err(|e| e.to_string())?;
                    }
                    let mut out = CallToolResult::structured(meta);
                    out.content
                        .push(Content::image(STANDARD.encode(bytes), "image/png"));
                    return Ok(out);
                }
                let (meta, model, panels) = guard.session.inspect()?;
                drop(guard);
                let bytes = capture::png(model, &panels).map_err(|e| e.to_string())?;
                let mut out = CallToolResult::structured(meta);
                out.content
                    .push(Content::image(STANDARD.encode(bytes), "image/png"));
                return Ok(out);
            }
            _ => return Err("unknown tool".into()),
        };
        Ok(CallToolResult::structured(result))
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerInfo {
        let instructions = "Use ecs_query first. Edits stay in memory until scene_diff_sync save. Use viewport_inspect to see the scene and game_play to playtest headlessly at 120 Hz.";
        ServerInfo {
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            instructions: Some(instructions.into()),
            ..ServerInfo::default()
        }
    }
    fn list_tools(
        &self,
        _: Option<PaginatedRequestParam>,
        _: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> {
        let list = if self.blender.is_some() {
            tools_with_blender()
        } else {
            tools()
        };
        std::future::ready(Ok(ListToolsResult::with_all_items(list)))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParam,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let server = self.clone();
        let result = tokio::task::spawn_blocking(move || {
            server.execute(
                &request.name,
                Value::Object(request.arguments.unwrap_or_default()),
            )
        })
        .await
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(result.unwrap_or_else(|e| CallToolResult::structured_error(json!({"error":e}))))
    }
}
