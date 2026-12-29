//! Live 1:1 scene player that loads a Ferrix project scene + `.overrides.ron` sidecar,
//! runs 120 Hz fixed-timestep player movement & entity scripts, supports multi-timeline
//! filtering, live asset hot-reload, freecam, and renders with
//! `ferrix_render::scene::SceneRenderer`.

use ferrix_anim::{AnimationPlayer, TrackOverrides};
use ferrix_core::prelude::{
    Entity, FixedClock, Name, Quat, SceneId, Transform, Vec3, World, propagate_transforms,
};
use ferrix_nav::{NavAgent, NavAgentRuntime, NavMesh, NavMeshConfig, NavObstacle, NavSurface};
use ferrix_physics::{Body, Motion, Shape, Simulation};
use ferrix_platform::{AppLifecycle, DefaultLifecycle, InputMode, LifecycleEvent, LifecycleState};
use ferrix_render::scene::{
    DEFAULT_EXPOSURE, MaterialTextureSlice, MaterialTextures, SceneEnvironment, SceneLight,
    SceneObject, SceneRenderer, SceneSpotlight, extract_material_textures, load_rgba8_texture,
};
pub use ferrix_scene::{
    MaterialSlots, MeshShape, PointLight, Script, ScriptKind, Visual,
    markers::{
        AudioEmitter, AudioMarker, ColliderShape, CollisionProxy, LightClass, NavMarker,
        NavMarkerKind, PackId, QualityTier, SpawnPoint, TimelineState, TriggerVolume,
    },
    overrides::{EntityOverride, EnvironmentOverrides, SceneOverrides, overrides_path_for_scene},
    schemas::TestFlags,
};
use ferrix_script::{CompiledScript, Hook, RayHit, ScriptNode, ScriptVm};
use ferrix_ui::{
    SolvedNode,
    a11y::{FocusDirection, FocusManager},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

/// Canonical debug wireframe color for `LightClass::ColdLight` (cyan).
pub const COLD_LIGHT_DEBUG_COLOR: [f32; 4] = [0.15, 0.88, 1.0, 1.0];
/// Canonical debug wireframe color for `LightClass::FlameAsh` (amber).
pub const FLAME_ASH_DEBUG_COLOR: [f32; 4] = [1.0, 0.62, 0.14, 1.0];

const EYE_HEIGHT: f32 = 1.56;
const DEFAULT_SPOTLIGHT_INNER_DEG: f32 = 11.5;
const DEFAULT_SPOTLIGHT_OUTER_DEG: f32 = 23.0;
const AUDIO_EXTENSIONS: [&str; 3] = ["ogg", "opus", "wav"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

/// Active point-light classification metadata exposed for gameplay and debug tooling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightClassInfo {
    pub scene_id: u64,
    pub position: [f32; 3],
    pub range: f32,
    pub class: LightClass,
    /// Effective entity-searing radius (`> 0` for `ColdLight`, `0.0` for `FlameAsh`).
    pub searing_radius: f32,
    /// Canonical wireframe debug color (`COLD_LIGHT_DEBUG_COLOR` or `FLAME_ASH_DEBUG_COLOR`).
    pub debug_color: [f32; 4],
}

/// Summary returned by [`LiveScene::poll_hot_reload`] indicating which asset classes changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HotReloadReport {
    pub scene_reloaded: bool,
    pub overrides_reloaded: bool,
    pub scripts_reloaded: usize,
    pub materials_invalidated: usize,
    pub meshes_invalidated: usize,
    pub audio_reloaded: bool,
}

impl HotReloadReport {
    /// Returns `true` if any watched file triggered a live reload or cache invalidation.
    #[must_use]
    pub const fn any(&self) -> bool {
        self.scene_reloaded
            || self.overrides_reloaded
            || self.scripts_reloaded > 0
            || self.materials_invalidated > 0
            || self.meshes_invalidated > 0
            || self.audio_reloaded
    }
}

struct ScriptInstance {
    entity: Entity,
    id: u64,
    script: Script,
    path: PathBuf,
}

fn scripts(world: &World, root: &Path) -> Vec<ScriptInstance> {
    let mut list: Vec<_> = world
        .query::<Script>()
        .filter_map(|(entity, script)| {
            Some(ScriptInstance {
                entity,
                id: world.get::<SceneId>(entity)?.0,
                script: script.clone(),
                path: root.join(&script.file),
            })
        })
        .collect();
    list.sort_unstable_by_key(|s| s.id);
    list
}

/// Structured per-step player input for headless gameplay tests and AI play sessions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayInput {
    pub forward: f32,
    pub right: f32,
    pub jump: bool,
    pub turn_x: f32,
    pub turn_y: f32,
    pub sprint: bool,
    pub toggle_flashlight: bool,
    /// Immediate yaw delta in radians applied before stepping.
    pub look_yaw_delta: f32,
    /// Immediate pitch delta in radians applied before stepping.
    pub look_pitch_delta: f32,
}

/// Serializable state of one scene entity during gameplay.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntitySnapshot {
    pub id: u64,
    pub name: String,
    pub translation: [f32; 3],
    pub collected: bool,
}

/// Serializable gameplay snapshot returned to headless tests and AI agents.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaySnapshot {
    pub elapsed: f32,
    pub player_pos: [f32; 3],
    pub player_vel: [f32; 3],
    pub eye: [f32; 3],
    pub look_dir: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub grounded: bool,
    pub stamina: f32,
    pub battery: f32,
    pub flashlight_on: bool,
    pub collected_count: u32,
    pub entities: Vec<EntitySnapshot>,
}

fn resolve_project_root(scene_path: &Path) -> PathBuf {
    let mut cur = scene_path.parent();
    while let Some(dir) = cur {
        if dir.join(".ferrix").is_dir() {
            return dir.to_path_buf();
        }
        cur = dir.parent();
    }
    scene_path
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

/// Runtime application lifecycle + controller-first UI focus bridge for `horror_kit`.
///
/// Wraps [`ferrix_platform::DefaultLifecycle`] and [`ferrix_ui::a11y::FocusManager`] so desktop,
/// handheld, console, and mobile hosts can pause/resume audio & rendering cleanly on OS suspend
/// and drive controller-first UI focus on gamepad hot-plug.
#[derive(Debug, Clone, Default)]
pub struct PlayLifecycle {
    lifecycle: DefaultLifecycle,
    focus: FocusManager,
    last_connected_gamepads: usize,
    audio_paused_by_lifecycle: bool,
}

impl PlayLifecycle {
    /// Create a lifecycle bridge starting in [`LifecycleState::Active`] and
    /// [`InputMode::KeyboardMouse`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configure whether losing window focus (`Backgrounded`) should also pause audio output.
    #[must_use]
    pub fn with_pause_audio_in_background(mut self, pause: bool) -> Self {
        self.lifecycle = self.lifecycle.with_pause_audio_in_background(pause);
        self
    }

    /// Handle OS/window suspension (e.g. `winit::application::ApplicationHandler::suspended`).
    pub fn on_suspended(&mut self) -> LifecycleState {
        self.lifecycle.handle_event(LifecycleEvent::Suspended)
    }

    /// Handle OS/window resume (e.g. `winit::application::ApplicationHandler::resumed`).
    pub fn on_resumed(&mut self) -> LifecycleState {
        self.lifecycle.handle_event(LifecycleEvent::Resumed)
    }

    /// Handle `winit::event::WindowEvent::Focused`.
    pub fn on_focus_changed(&mut self, focused: bool) -> LifecycleState {
        let event = if focused {
            LifecycleEvent::FocusGained
        } else {
            LifecycleEvent::FocusLost
        };
        self.lifecycle.handle_event(event)
    }

    /// Switch active input prompts back to keyboard/mouse when keyboard or pointer input arrives.
    pub fn on_keyboard_or_mouse_input(&mut self) {
        self.lifecycle.set_input_mode(InputMode::KeyboardMouse);
    }

    /// Switch active input prompts to gamepad when controller sticks or buttons are used.
    pub fn on_gamepad_activity(&mut self) {
        self.lifecycle.set_input_mode(InputMode::Gamepad);
    }

    /// Reconcile the observed connected gamepad count from `ferrix_input::GamepadHost::poll`,
    /// emitting [`LifecycleEvent::GamepadConnected`] / [`LifecycleEvent::GamepadDisconnected`]
    /// transitions into [`DefaultLifecycle`].
    pub fn sync_gamepad_count(&mut self, connected_count: usize) -> InputMode {
        if connected_count > self.last_connected_gamepads {
            for _ in self.last_connected_gamepads..connected_count {
                let _ = self
                    .lifecycle
                    .handle_event(LifecycleEvent::GamepadConnected);
            }
        } else if connected_count < self.last_connected_gamepads {
            for _ in connected_count..self.last_connected_gamepads {
                let _ = self
                    .lifecycle
                    .handle_event(LifecycleEvent::GamepadDisconnected);
            }
        }
        self.last_connected_gamepads = connected_count;
        self.lifecycle.input_mode()
    }

    /// Current coarse [`LifecycleState`].
    #[must_use]
    pub fn state(&self) -> LifecycleState {
        self.lifecycle.state()
    }

    /// Current active [`InputMode`].
    #[must_use]
    pub fn input_mode(&self) -> InputMode {
        self.lifecycle.input_mode()
    }

    /// Number of connected gamepads tracked by the lifecycle handler.
    #[must_use]
    pub fn connected_gamepads(&self) -> usize {
        self.lifecycle.connected_gamepads()
    }

    /// Returns `true` when audio playback should be paused (e.g. while `Suspended`).
    #[must_use]
    pub fn should_pause_audio(&self) -> bool {
        self.lifecycle.should_pause_audio()
    }

    /// Returns `true` when GPU rendering/presentation should be paused (while `Suspended`).
    #[must_use]
    pub fn should_pause_render(&self) -> bool {
        self.lifecycle.should_pause_render()
    }

    /// Returns `true` when controller-first UI focus rings & directional navigation are active.
    #[must_use]
    pub const fn should_use_controller_focus(&self) -> bool {
        self.lifecycle.should_use_controller_focus()
    }

    /// Borrow the underlying [`FocusManager`] for focus-ring rendering or inspection.
    #[must_use]
    pub const fn focus_manager(&self) -> &FocusManager {
        &self.focus
    }

    /// Mutably borrow the underlying [`FocusManager`].
    pub fn focus_manager_mut(&mut self) -> &mut FocusManager {
        &mut self.focus
    }

    /// Move controller/keyboard UI focus across `nodes` in `direction`.
    pub fn navigate_focus(
        &mut self,
        nodes: &[SolvedNode],
        direction: FocusDirection,
    ) -> Option<&str> {
        self.focus.navigate(nodes, direction)
    }

    /// Synchronize [`LiveScene`] audio pause/resume with [`Self::should_pause_audio`].
    /// Returns `true` if audio is currently paused.
    pub fn sync_scene_audio(&mut self, live: &mut LiveScene) -> bool {
        let want_pause = self.should_pause_audio();
        if want_pause && !self.audio_paused_by_lifecycle {
            live.pause_audio();
            self.audio_paused_by_lifecycle = true;
        } else if !want_pause && self.audio_paused_by_lifecycle {
            live.resume_audio();
            self.audio_paused_by_lifecycle = false;
        }
        self.audio_paused_by_lifecycle
    }
}

struct SurfaceZone {
    min_x: f32,
    max_x: f32,
    min_z: f32,
    max_z: f32,
    top_y: f32,
    area: f32,
    surface: ferrix_audio::FootstepSurface,
}

fn collect_surface_zones(world: &World) -> Vec<SurfaceZone> {
    let world_tfs = propagate_transforms(world);
    let mut zones = Vec::new();
    for (entity, _) in world.query::<SceneId>() {
        let Some(tf) = world_tfs
            .get(&entity)
            .copied()
            .or_else(|| world.get::<Transform>(entity).copied())
        else {
            continue;
        };
        let is_floor_like = world.get::<CollisionProxy>(entity).is_some()
            || world.get::<NavMarker>(entity).is_some()
            || world.get::<Body>(entity).is_some()
            || world.get::<ferrix_terrain::Terrain>(entity).is_some();
        if !is_floor_like {
            continue;
        }
        let surface = world
            .get::<Name>(entity)
            .and_then(|n| ferrix_audio::FootstepSurface::infer_from_label(&n.0))
            .or_else(|| {
                world
                    .get::<ferrix_render::scene::MeshAsset>(entity)
                    .and_then(|m| {
                        ferrix_audio::FootstepSurface::infer_from_label(&m.file.to_string_lossy())
                    })
            })
            .or_else(|| {
                world
                    .get::<ferrix_terrain::Terrain>(entity)
                    .map(|_| ferrix_audio::FootstepSurface::Grass)
            });
        let Some(surface) = surface else {
            continue;
        };
        let hx = (tf.scale.x.abs() * 0.5).max(0.5);
        let hy = (tf.scale.y.abs() * 0.5).max(0.05);
        let hz = (tf.scale.z.abs() * 0.5).max(0.5);
        zones.push(SurfaceZone {
            min_x: tf.translation.x - hx,
            max_x: tf.translation.x + hx,
            min_z: tf.translation.z - hz,
            max_z: tf.translation.z + hz,
            top_y: tf.translation.y + hy,
            area: (hx * 2.0) * (hz * 2.0),
            surface,
        });
    }
    // Prefer tighter/smaller surface patches (e.g. stone boulder or dirt path) over broad ground.
    zones.sort_by(|a, b| a.area.total_cmp(&b.area));
    zones
}

fn infer_default_surface(world: &World) -> ferrix_audio::FootstepSurface {
    for (entity, _) in world.query::<SceneId>() {
        if let Some(name) = world.get::<Name>(entity) {
            if let Some(s) = ferrix_audio::FootstepSurface::infer_from_label(&name.0) {
                if s == ferrix_audio::FootstepSurface::Grass {
                    return s;
                }
            }
        }
    }
    if world.query::<ferrix_terrain::Terrain>().next().is_some() {
        return ferrix_audio::FootstepSurface::Grass;
    }
    ferrix_audio::FootstepSurface::Stone
}

/// Runtime player + live-reloaded ECS scene state.
#[allow(clippy::struct_excessive_bools)]
pub struct LiveScene {
    path: PathBuf,
    overrides_path: PathBuf,
    project_root: PathBuf,
    pak_mount: Option<crate::pak_mount::PakMountedProject>,
    horror_mood: bool,
    last_mtime: Option<SystemTime>,
    last_scene_len: Option<u64>,
    overrides_stamp: Option<FileStamp>,
    last_poll: Instant,
    world: World,
    overrides: SceneOverrides,
    orphan_override_ids: Vec<u64>,
    active_timeline: TimelineState,
    test_flags: TestFlags,
    selected_entity_id: Option<u64>,
    base_transforms: HashMap<u64, Transform>,
    terrains: Vec<(Vec3, ferrix_terrain::Heightfield)>,
    surface_zones: Vec<SurfaceZone>,
    default_surface: ferrix_audio::FootstepSurface,
    audio: Option<ferrix_audio::SceneAudio>,
    audio_enabled: bool,
    audio_paused: bool,
    volumetric_scattering_override: Option<f32>,
    physics: Rc<RefCell<Simulation>>,
    navmesh: NavMesh,
    nav_surfaces: Vec<NavSurface>,
    nav_config: NavMeshConfig,
    nav_runtimes: HashMap<u64, NavAgentRuntime>,
    anim_overrides: BTreeMap<SceneId, TrackOverrides>,
    scripts: Vec<ScriptInstance>,
    render_order: Vec<(Entity, u64)>,
    collected: HashSet<u64>,
    vm: ScriptVm,
    compiled_scripts: HashMap<PathBuf, (Option<FileStamp>, CompiledScript)>,
    material_stamps: HashMap<PathBuf, Option<FileStamp>>,
    mesh_stamps: HashMap<PathBuf, Option<FileStamp>>,
    pending_mesh_invalidations: Vec<PathBuf>,
    audio_stamps: HashMap<PathBuf, Option<FileStamp>>,
    ready_ran: HashSet<u64>,
    clock: FixedClock,
    elapsed: f32,
    pub player_pos: Vec3,
    vel: Vec3,
    grounded: bool,
    bob_phase: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub flashlight_on: bool,
    pub battery: f32,
    pub stamina: f32,
    pub collected_count: u32,
    freecam: bool,
    freecam_pos: Vec3,
    freecam_vertical: f32,
    objects_buf: Vec<SceneObject>,
    lights_buf: Vec<SceneLight>,
    loaded_materials: HashSet<String>,
}

impl LiveScene {
    /// Load a Ferrix `.ron` scene (and sibling `.overrides.ron` sidecar if present)
    /// for live 1:1 playback.
    ///
    /// # Errors
    /// Returns a string if the scene file or existing `.overrides.ron` cannot be parsed.
    #[allow(clippy::too_many_lines)]
    pub fn load(path: &Path, horror_mood: bool) -> Result<Self, String> {
        let (mut world, overrides, orphan_override_ids) = load_world_and_overrides(path)?;
        if !orphan_override_ids.is_empty() {
            eprintln!(
                "Warning: {} orphan SceneId(s) in {}: {:?}",
                orphan_override_ids.len(),
                overrides_path_for_scene(path).display(),
                orphan_override_ids
            );
        }
        start_autoplay_animations(&mut world);
        let terrains = build_terrains(&world);
        let surface_zones = collect_surface_zones(&world);
        let default_surface = infer_default_surface(&world);
        let scene_stamp = file_stamp(path);
        let last_mtime = scene_stamp.and_then(|s| s.modified);
        let last_scene_len = scene_stamp.map(|s| s.len);
        let overrides_path = overrides_path_for_scene(path);
        let overrides_stamp = file_stamp(&overrides_path);
        let (mut player_pos, yaw) = find_spawn(&world, horror_mood);
        if let Some(gy) = sample_terrains(&terrains, player_pos.x, player_pos.z) {
            player_pos.y = player_pos.y.max(gy);
        }
        let base_transforms = collect_base_transforms(&world);
        let (navmesh, nav_surfaces, nav_config) = bake_navmesh(&world);
        let physics = Rc::new(RefCell::new(build_physics(&world, player_pos)?));
        let mut vm = ScriptVm::new();
        let query = physics.clone();
        vm.bind_raycast(move |node, dir, range| {
            let origin = Vec3::new(node.pos_x, node.pos_y, node.pos_z);
            query
                .borrow()
                .raycast(origin, dir.into(), range, Some(node.scene_id))
                .map(|hit| RayHit {
                    id: hit.target.label(),
                    distance: hit.distance,
                    normal: hit.normal,
                })
        });
        let project_root = resolve_project_root(path);
        let selected_entity_id = pick_default_selected_entity(&world);
        let freecam_pos = player_pos + Vec3::Y * EYE_HEIGHT;
        let mut live = Self {
            audio: None,
            audio_enabled: false,
            audio_paused: false,
            volumetric_scattering_override: None,
            render_order: render_order(&world),
            scripts: scripts(&world, &project_root),
            path: path.to_path_buf(),
            overrides_path,
            project_root,
            pak_mount: None,
            horror_mood,
            last_mtime,
            last_scene_len,
            overrides_stamp,
            last_poll: Instant::now(),
            world,
            overrides,
            orphan_override_ids,
            active_timeline: TimelineState::All,
            test_flags: TestFlags::default(),
            selected_entity_id,
            base_transforms,
            terrains,
            surface_zones,
            default_surface,
            physics,
            navmesh,
            nav_surfaces,
            nav_config,
            nav_runtimes: HashMap::new(),
            anim_overrides: BTreeMap::new(),
            collected: HashSet::new(),
            vm,
            compiled_scripts: HashMap::new(),
            material_stamps: HashMap::new(),
            mesh_stamps: HashMap::new(),
            pending_mesh_invalidations: Vec::new(),
            audio_stamps: HashMap::new(),
            ready_ran: HashSet::new(),
            clock: FixedClock::new(120, 8),
            elapsed: 0.0,
            player_pos,
            vel: Vec3::ZERO,
            grounded: true,
            bob_phase: 0.0,
            yaw,
            pitch: 0.0,
            flashlight_on: horror_mood,
            battery: 1.0,
            stamina: 1.0,
            collected_count: 0,
            freecam: false,
            freecam_pos,
            freecam_vertical: 0.0,
            objects_buf: Vec::with_capacity(64),
            lights_buf: Vec::with_capacity(8),
            loaded_materials: HashSet::new(),
        };
        let _ = live.refresh_scripts();
        live.seed_asset_watch_stamps();
        Ok(live)
    }

    /// Mount one or more seekable `.pak` archives via [`crate::pak_mount::PakMountedProject`]
    /// and load `scene_rel` directly from the mounted archives (zero loose project files required).
    ///
    /// # Errors
    /// Returns an error if any `.pak` cannot be mounted, `scene_rel` is absent, or scene parsing
    /// fails.
    pub fn load_from_paks(
        pak_paths: &[PathBuf],
        scene_rel: &str,
        horror_mood: bool,
    ) -> Result<Self, String> {
        let mount = crate::pak_mount::PakMountedProject::mount_paks(pak_paths)?;
        Self::load_from_pak_mount(mount, scene_rel, horror_mood)
    }

    /// Mount all `.pak` archives inside `pak_dir` in canonical priority order (`core.pak`,
    /// `ep01.pak`..`ep06.pak`, ...) and load `scene_rel`.
    ///
    /// # Errors
    /// Returns an error if `pak_dir` cannot be mounted, `scene_rel` is absent, or parsing fails.
    pub fn load_from_pak_dir(
        pak_dir: &Path,
        scene_rel: &str,
        horror_mood: bool,
    ) -> Result<Self, String> {
        let mount = crate::pak_mount::PakMountedProject::mount_pak_dir(pak_dir)?;
        Self::load_from_pak_mount(mount, scene_rel, horror_mood)
    }

    /// Mount `.pak` sources (optional `pak_dir` plus optional explicit override `pak_paths`) and
    /// load `scene_rel` (or auto-resolve the default entry scene when `scene_rel` is `None`).
    ///
    /// # Errors
    /// Returns an error if mounting fails, no scene entry can be resolved, or parsing fails.
    pub fn load_from_pak_sources(
        pak_paths: &[PathBuf],
        pak_dir: Option<&Path>,
        scene_rel: Option<&str>,
        horror_mood: bool,
    ) -> Result<Self, String> {
        let mount = crate::pak_mount::PakMountedProject::mount_sources(pak_paths, pak_dir)?;
        let resolved_rel = match scene_rel {
            Some(rel) => rel.to_owned(),
            None => mount.resolve_default_scene_rel()?,
        };
        Self::load_from_pak_mount(mount, &resolved_rel, horror_mood)
    }

    /// Load `scene_rel` from an already-mounted [`crate::pak_mount::PakMountedProject`],
    /// taking ownership so the hydrated staging root remains alive for the lifetime of the scene.
    ///
    /// # Errors
    /// Returns an error if `scene_rel` is missing from the `.pak` archives or fails to parse.
    pub fn load_from_pak_mount(
        mount: crate::pak_mount::PakMountedProject,
        scene_rel: &str,
        horror_mood: bool,
    ) -> Result<Self, String> {
        let staged_scene = mount.resolve_scene_path(scene_rel)?;
        let mut live = Self::load(&staged_scene, horror_mood)?;
        let root = mount.root_dir().to_path_buf();
        // Ensure MeshAsset paths resolve relative to the mounted project root even for nested scenes.
        for (_, asset) in live.world.query_mut::<ferrix_render::scene::MeshAsset>() {
            if !asset.path.is_file()
                && asset.file.components().all(|c| {
                    matches!(
                        c,
                        std::path::Component::Normal(_) | std::path::Component::CurDir
                    )
                })
            {
                asset.path = std::sync::Arc::new(root.join(&asset.file));
            }
        }
        live.project_root = root;
        live.scripts = scripts(&live.world, &live.project_root);
        let _ = live.refresh_scripts();
        live.seed_asset_watch_stamps();
        live.pak_mount = Some(mount);
        Ok(live)
    }

    /// Borrow the active [`crate::pak_mount::PakMountedProject`] when loaded from `.pak` archives.
    #[must_use]
    pub const fn pak_mount(&self) -> Option<&crate::pak_mount::PakMountedProject> {
        self.pak_mount.as_ref()
    }

    /// Project root directory resolved from the loaded scene path.
    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Currently active narrative [`TimelineState`] layer.
    #[must_use]
    pub const fn active_timeline(&self) -> TimelineState {
        self.active_timeline
    }

    /// Switch the active narrative [`TimelineState`] immediately without reloading the scene.
    pub fn set_timeline(&mut self, timeline: TimelineState) {
        self.active_timeline = timeline;
    }

    /// Current layered [`SceneOverrides`] sidecar data.
    #[must_use]
    pub const fn overrides(&self) -> &SceneOverrides {
        &self.overrides
    }

    /// Path to the sibling `.overrides.ron` sidecar file.
    #[must_use]
    pub fn overrides_path(&self) -> &Path {
        &self.overrides_path
    }

    /// Sorted orphan `SceneId` values reported when layering `.overrides.ron`.
    #[must_use]
    pub fn orphan_override_ids(&self) -> &[u64] {
        &self.orphan_override_ids
    }

    /// Loaded test/save flags (`ferrix play --flags`).
    #[must_use]
    pub const fn flags(&self) -> &TestFlags {
        &self.test_flags
    }

    /// Load narrative test flags from a `.ron` or `.json` file (`ferrix play --flags`).
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or parsed.
    pub fn load_flags(&mut self, path: &Path) -> Result<(), String> {
        let parsed = ferrix_scene::schemas::load_test_flags(path)?;
        self.test_flags = parsed;
        Ok(())
    }

    /// List available spawn point identifiers in deterministic `SceneId` order.
    #[must_use]
    pub fn spawn_points(&self) -> Vec<String> {
        let mut entries: Vec<(u64, String)> = self
            .world
            .query::<SpawnPoint>()
            .filter_map(|(entity, sp)| {
                let sid = self.world.get::<SceneId>(entity)?.0;
                let label = if sp.id.trim().is_empty() {
                    self.world
                        .get::<Name>(entity)
                        .map_or_else(|| format!("spawn_{sid}"), |n| n.0.clone())
                } else {
                    sp.id.clone()
                };
                Some((sid, label))
            })
            .collect();
        entries.sort_unstable_by_key(|(sid, _)| *sid);
        let mut out = Vec::new();
        for (_, name) in entries {
            if !out.iter().any(|existing: &String| existing == &name) {
                out.push(name);
            }
        }
        for (entity, name) in self.world.query::<Name>() {
            if name.0.eq_ignore_ascii_case("Player Spawn")
                && self.world.get::<SpawnPoint>(entity).is_none()
                && !out
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&name.0))
            {
                out.push(name.0.clone());
            }
        }
        if out.is_empty() {
            out.push("Default".to_owned());
        }
        out
    }

    /// Teleport the player (and physics capsule) to the matching [`SpawnPoint::id`] or entity [`Name`].
    ///
    /// Returns `true` when a matching spawn entity was found and applied.
    pub fn spawn_by_id(&mut self, spawn_id: &str) -> bool {
        let target = spawn_id.trim();
        if target.is_empty() {
            return false;
        }
        let world_tfs = propagate_transforms(&self.world);

        // Prefer exact SpawnPoint::id match, then case-insensitive SpawnPoint::id, then Name match.
        let mut candidates: Vec<(u8, u64, Vec3, Option<f32>)> = Vec::new();
        for (entity, sid) in self.world.query::<SceneId>() {
            let Some(&tf) = world_tfs.get(&entity) else {
                continue;
            };
            if let Some(sp) = self.world.get::<SpawnPoint>(entity) {
                if sp.id == target {
                    candidates.push((0, sid.0, tf.translation, Some(sp.yaw)));
                    continue;
                }
                if sp.id.eq_ignore_ascii_case(target) {
                    candidates.push((1, sid.0, tf.translation, Some(sp.yaw)));
                    continue;
                }
            }
            if let Some(name) = self.world.get::<Name>(entity) {
                if name.0 == target {
                    let yaw = self.world.get::<SpawnPoint>(entity).map(|sp| sp.yaw);
                    candidates.push((2, sid.0, tf.translation, yaw));
                } else if name.0.eq_ignore_ascii_case(target) {
                    let yaw = self.world.get::<SpawnPoint>(entity).map(|sp| sp.yaw);
                    candidates.push((3, sid.0, tf.translation, yaw));
                }
            }
        }
        candidates.sort_unstable_by_key(|&(prio, sid, _, _)| (prio, sid));
        let Some(&(_, _, pos, yaw_opt)) = candidates.first() else {
            return false;
        };

        let mut feet = Vec3::new(pos.x, pos.y.max(0.02), pos.z);
        if let Some(gy) = sample_terrains(&self.terrains, feet.x, feet.z) {
            feet.y = feet.y.max(gy);
        }
        self.player_pos = feet;
        self.vel = Vec3::ZERO;
        self.grounded = true;
        if let Some(yaw) = yaw_opt {
            self.yaw = yaw;
        }
        self.pitch = 0.0;
        self.freecam = false;
        self.freecam_pos = feet + Vec3::Y * EYE_HEIGHT;
        if let Ok(sim) = build_physics(&self.world, self.player_pos) {
            *self.physics.borrow_mut() = sim;
        }
        true
    }

    /// Returns `true` when 6-DOF developer freecam mode is active.
    #[must_use]
    pub const fn is_freecam(&self) -> bool {
        self.freecam
    }

    /// Enable or disable 6-DOF developer freecam mode.
    pub fn set_freecam(&mut self, enabled: bool) {
        if enabled && !self.freecam {
            self.freecam_pos = self.eye();
        }
        self.freecam = enabled;
    }

    /// Set vertical movement input (`-1.0..=1.0`) used while freecam is active.
    pub fn set_freecam_vertical(&mut self, vertical: f32) {
        self.freecam_vertical = if vertical.is_finite() {
            vertical.clamp(-1.0, 1.0)
        } else {
            0.0
        };
    }

    /// Snap the player capsule and physics body to the current camera position and exit freecam.
    pub fn drop_player_here(&mut self) {
        let cam = self.eye();
        let mut feet = Vec3::new(cam.x, (cam.y - EYE_HEIGHT).max(0.02), cam.z);
        if let Some(gy) = sample_terrains(&self.terrains, feet.x, feet.z) {
            feet.y = feet.y.max(gy);
        }
        self.player_pos = feet;
        self.vel = Vec3::ZERO;
        self.grounded = false;
        self.freecam = false;
        self.freecam_pos = feet + Vec3::Y * EYE_HEIGHT;
        if let Ok(sim) = build_physics(&self.world, self.player_pos) {
            *self.physics.borrow_mut() = sim;
        }
    }

    /// Active linear exposure multiplier layered from `.overrides.ron` (defaults to `1.0`).
    #[must_use]
    pub fn exposure(&self) -> f32 {
        self.overrides
            .environment
            .exposure
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(DEFAULT_EXPOSURE)
    }

    /// Effective spotlight outer cone half-angle in degrees.
    #[must_use]
    pub fn spotlight_outer_deg(&self) -> f32 {
        self.overrides
            .environment
            .spotlight_outer_deg
            .filter(|v| v.is_finite())
            .unwrap_or(DEFAULT_SPOTLIGHT_OUTER_DEG)
    }

    /// Active [`SceneEnvironment`] combining base mood settings with `.overrides.ron` tuning.
    #[must_use]
    pub fn environment(&self) -> SceneEnvironment {
        let (_, _, mut spotlight) = self.pov_camera();
        let ov = &self.overrides.environment;
        if let Some(ref mut sp) = spotlight {
            if let Some(intensity) = ov.spotlight_intensity {
                sp.intensity = intensity.max(0.0);
            }
            if let Some(range) = ov.spotlight_range {
                sp.range = range.max(0.5);
            }
            let outer_deg = ov
                .spotlight_outer_deg
                .unwrap_or(DEFAULT_SPOTLIGHT_OUTER_DEG)
                .clamp(5.0, 80.0);
            let inner_deg = ov
                .spotlight_inner_deg
                .unwrap_or(DEFAULT_SPOTLIGHT_INNER_DEG)
                .clamp(2.0, outer_deg - 1.0);
            sp.inner_cos = inner_deg.to_radians().cos();
            sp.outer_cos = outer_deg.to_radians().cos();
        }
        let mut env = if self.horror_mood {
            SceneEnvironment {
                fog_color: [0.002, 0.003, 0.005],
                fog_density: 0.088,
                ambient_color: [0.014, 0.018, 0.026],
                sun_intensity: 0.0,
                show_grid: false,
                spotlight,
            }
        } else {
            SceneEnvironment {
                show_grid: false,
                spotlight,
                ..SceneEnvironment::default()
            }
        };
        if let Some(color) = ov.fog_color {
            env.fog_color = color;
        }
        if let Some(density) = ov.fog_density {
            env.fog_density = density.max(0.0);
        }
        if let Some(sun) = ov.sun_intensity {
            env.sun_intensity = sun.max(0.0);
        }
        env
    }

    /// Update live volumetric fog density and record in the `.overrides.ron` sidecar buffer.
    pub fn set_fog_density(&mut self, density: f32) {
        if density.is_finite() {
            self.overrides.environment.fog_density = Some(density.clamp(0.0, 1.0));
        }
    }

    /// Update live exposure multiplier and record in the `.overrides.ron` sidecar buffer.
    pub fn set_exposure(&mut self, exposure: f32) {
        if exposure.is_finite() {
            self.overrides.environment.exposure = Some(exposure.clamp(0.05, 8.0));
        }
    }

    /// Update live flashlight/spotlight outer cone angle (degrees) and record in `.overrides.ron`.
    pub fn set_spotlight_outer_deg(&mut self, outer_deg: f32) {
        if outer_deg.is_finite() {
            let clamped = outer_deg.clamp(8.0, 75.0);
            self.overrides.environment.spotlight_outer_deg = Some(clamped);
            let inner = (clamped * 0.5).clamp(4.0, clamped - 2.0);
            self.overrides.environment.spotlight_inner_deg = Some(inner);
        }
    }

    /// Human-readable label for the selected tuning target shown in `dev-overlay`.
    #[must_use]
    pub fn selected_entity_label(&self) -> String {
        let Some(sid) = self.selected_entity_id else {
            return "Scene Environment".to_owned();
        };
        for (entity, id) in self.world.query::<SceneId>() {
            if id.0 == sid {
                let name = self
                    .world
                    .get::<Name>(entity)
                    .map_or_else(|| format!("Entity #{sid}"), |n| format!("{} (#{sid})", n.0));
                return name;
            }
        }
        "Scene Environment".to_owned()
    }

    /// Outer attenuation radius of the selected audio emitter/marker (or first audio entity).
    #[must_use]
    pub fn selected_audio_outer_radius(&self) -> f32 {
        let Some((entity, _)) = self.find_target_audio_entity() else {
            return 12.0;
        };
        if let Some(marker) = self.world.get::<AudioMarker>(entity) {
            return marker.outer_radius;
        }
        if let Some(emitter) = self.world.get::<ferrix_audio::Emitter>(entity) {
            return emitter.range;
        }
        12.0
    }

    /// Update live spatial audio outer radius on the selected audio entity and record in overrides.
    pub fn set_selected_audio_outer_radius(&mut self, outer_radius: f32) {
        if !outer_radius.is_finite() {
            return;
        }
        let clamped = outer_radius.clamp(1.0, 100.0);
        let Some((entity, sid)) = self.find_target_audio_entity() else {
            return;
        };
        if let Some(marker) = self.world.get_mut::<AudioMarker>(entity) {
            marker.outer_radius = clamped;
            if marker.inner_radius > clamped {
                marker.inner_radius = clamped * 0.5;
            }
        }
        if let Some(emitter) = self.world.get_mut::<ferrix_audio::Emitter>(entity) {
            emitter.range = clamped;
        }
        self.overrides.entity_mut(sid).audio_outer_radius = Some(clamped);
    }

    /// Atomically persist all live tuning overrides to `<scene>.overrides.ron` without mutating
    /// the Blender-owned base `<scene>.ron` file.
    ///
    /// # Errors
    /// Returns an error if validation or atomic disk persistence fails.
    pub fn save_overrides(&mut self) -> Result<PathBuf, String> {
        self.overrides.prune_empty();
        self.overrides.save_atomic(&self.overrides_path)?;
        self.overrides_stamp = file_stamp(&self.overrides_path);
        Ok(self.overrides_path.clone())
    }

    /// Inspect all visible point lights and their [`LightClass`] (`ColdLight` vs. `FlameAsh`).
    #[must_use]
    pub fn active_lights_by_class(&self) -> Vec<LightClassInfo> {
        let world_tfs = propagate_transforms(&self.world);
        let mut out = Vec::new();
        for (entity, sid) in self.world.query::<SceneId>() {
            if self.collected.contains(&sid.0) || !self.entity_visible(entity) {
                continue;
            }
            let light_opt = self.world.get::<PointLight>(entity).copied();
            let class_opt = self.world.get::<LightClass>(entity).copied();
            if light_opt.is_none() && class_opt.is_none() {
                continue;
            }
            let Some(&tf) = world_tfs.get(&entity) else {
                continue;
            };
            let class = class_opt.unwrap_or(LightClass::ColdLight);
            let range = light_opt.map_or(6.0, |l| l.range);
            let (searing_radius, debug_color) = match class {
                LightClass::ColdLight => (range * 0.65, COLD_LIGHT_DEBUG_COLOR),
                LightClass::FlameAsh => (0.0, FLAME_ASH_DEBUG_COLOR),
            };
            out.push(LightClassInfo {
                scene_id: sid.0,
                position: tf.translation.to_array(),
                range,
                class,
                searing_radius,
                debug_color,
            });
        }
        out.sort_unstable_by_key(|info| info.scene_id);
        out
    }

    /// Build 3D world-space debug wireframe [`ferrix_render::scene::DebugLine`] segments for
    /// triggers, collision proxies, `NavMesh` triangles, spatial audio attenuation rings, and
    /// color-coded `ColdLight` (cyan) vs. `FlameAsh` (amber) light radius spheres.
    #[cfg(feature = "dev-overlay")]
    #[must_use]
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    pub fn build_debug_wireframes(
        &self,
        toggles: ferrix_ui::dev_overlay::WireframeToggles,
    ) -> Vec<ferrix_render::scene::DebugLine> {
        use ferrix_render::scene::DebugLine;

        if !toggles.any() {
            return Vec::new();
        }
        let mut lines = Vec::with_capacity(256);
        let world_tfs = propagate_transforms(&self.world);

        if toggles.triggers {
            let color = [0.18, 0.95, 0.42, 0.95];
            for (entity, trigger) in self.world.query::<TriggerVolume>() {
                if !self.entity_visible(entity) {
                    continue;
                }
                let Some(&tf) = world_tfs.get(&entity) else {
                    continue;
                };
                let extents = Vec3::new(
                    if trigger.bounds[0] > 0.01 {
                        trigger.bounds[0]
                    } else {
                        tf.scale.x.abs().max(0.5)
                    },
                    if trigger.bounds[1] > 0.01 {
                        trigger.bounds[1]
                    } else {
                        tf.scale.y.abs().max(0.5)
                    },
                    if trigger.bounds[2] > 0.01 {
                        trigger.bounds[2]
                    } else {
                        tf.scale.z.abs().max(0.5)
                    },
                );
                push_oriented_box(
                    &mut lines,
                    tf.translation,
                    tf.rotation,
                    extents * 0.5,
                    color,
                );
                // Add top-face diagonal X to distinguish triggers from colliders.
                let half = extents * 0.5;
                let a = tf.translation + tf.rotation * Vec3::new(-half.x, half.y, -half.z);
                let b = tf.translation + tf.rotation * Vec3::new(half.x, half.y, half.z);
                let c = tf.translation + tf.rotation * Vec3::new(half.x, half.y, -half.z);
                let d = tf.translation + tf.rotation * Vec3::new(-half.x, half.y, half.z);
                lines.push(DebugLine {
                    start: a.to_array(),
                    end: b.to_array(),
                    color,
                });
                lines.push(DebugLine {
                    start: c.to_array(),
                    end: d.to_array(),
                    color,
                });
            }
        }

        if toggles.colliders {
            let color = [0.25, 0.60, 1.0, 0.90];
            for (entity, _) in self.world.query::<SceneId>() {
                if !self.entity_visible(entity) {
                    continue;
                }
                let proxy = self.world.get::<CollisionProxy>(entity).copied();
                let body = self.world.get::<Body>(entity).copied();
                if proxy.is_none() && body.is_none() {
                    continue;
                }
                let Some(&tf) = world_tfs.get(&entity) else {
                    continue;
                };
                let half = (tf.scale.abs() * 0.5).max(Vec3::splat(0.05));
                if let Some(p) = proxy {
                    match p.shape {
                        ColliderShape::Box | ColliderShape::ConvexHull | ColliderShape::TriMesh => {
                            push_oriented_box(&mut lines, tf.translation, tf.rotation, half, color);
                        }
                        ColliderShape::Capsule => {
                            let radius = half.x.min(half.z).max(0.15);
                            push_cylinder_wireframe(
                                &mut lines,
                                tf.translation,
                                radius,
                                half.y,
                                16,
                                color,
                            );
                        }
                    }
                } else if let Some(b) = body {
                    match b.shape {
                        Shape::Box => {
                            push_oriented_box(&mut lines, tf.translation, tf.rotation, half, color);
                        }
                        Shape::Sphere => {
                            push_sphere_rings(
                                &mut lines,
                                tf.translation,
                                half.min_element().max(0.1),
                                18,
                                color,
                            );
                        }
                        Shape::Capsule | Shape::Cylinder => {
                            let radius = half.x.min(half.z).max(0.15);
                            push_cylinder_wireframe(
                                &mut lines,
                                tf.translation,
                                radius,
                                half.y,
                                16,
                                color,
                            );
                        }
                        Shape::Plane => {
                            push_oriented_box(
                                &mut lines,
                                tf.translation,
                                tf.rotation,
                                Vec3::new(half.x, 0.02, half.z),
                                color,
                            );
                        }
                    }
                }
            }
        }

        if toggles.navmesh {
            let walk_color = [0.12, 0.88, 0.78, 0.78];
            let obs_color = [0.98, 0.35, 0.20, 0.90];
            let stats = self.navmesh.stats();
            let step = (stats.width.max(stats.depth) / 20).max(1);
            let cell = self.nav_config.cell_size.max(0.1);
            let stride = cell * step as f32;
            let mut gz = 0usize;
            while gz < stats.depth {
                let mut gx = 0usize;
                while gx < stats.width {
                    let wx = self.nav_config.bounds_min[0] + (gx as f32 + 0.5) * cell;
                    let wz = self.nav_config.bounds_min[2] + (gz as f32 + 0.5) * cell;
                    if self.navmesh.is_walkable([wx, 0.0, wz]) {
                        let y = self.surface_height_at(wx, wz) + 0.03;
                        let x0 = self.nav_config.bounds_min[0] + gx as f32 * cell;
                        let z0 = self.nav_config.bounds_min[2] + gz as f32 * cell;
                        let x1 = x0 + stride;
                        let z1 = z0 + stride;
                        let p00 = [x0, y, z0];
                        let p10 = [x1, y, z0];
                        let p11 = [x1, y, z1];
                        let p01 = [x0, y, z1];
                        lines.push(DebugLine {
                            start: p00,
                            end: p10,
                            color: walk_color,
                        });
                        lines.push(DebugLine {
                            start: p10,
                            end: p11,
                            color: walk_color,
                        });
                        lines.push(DebugLine {
                            start: p11,
                            end: p01,
                            color: walk_color,
                        });
                        lines.push(DebugLine {
                            start: p01,
                            end: p00,
                            color: walk_color,
                        });
                        // Split cell into two NavMesh triangles.
                        lines.push(DebugLine {
                            start: p00,
                            end: p11,
                            color: walk_color,
                        });
                    }
                    gx += step;
                }
                gz += step;
            }
            for (entity, marker) in self.world.query::<NavMarker>() {
                if !self.entity_visible(entity) {
                    continue;
                }
                let Some(&tf) = world_tfs.get(&entity) else {
                    continue;
                };
                let half = (tf.scale.abs() * 0.5).max(Vec3::splat(0.1));
                match marker.kind {
                    NavMarkerKind::Walkable => {
                        let y = tf.translation.y + 0.04;
                        let p00 = [tf.translation.x - half.x, y, tf.translation.z - half.z];
                        let p10 = [tf.translation.x + half.x, y, tf.translation.z - half.z];
                        let p11 = [tf.translation.x + half.x, y, tf.translation.z + half.z];
                        let p01 = [tf.translation.x - half.x, y, tf.translation.z + half.z];
                        for (a, b) in [(p00, p10), (p10, p11), (p11, p01), (p01, p00), (p00, p11)] {
                            lines.push(DebugLine {
                                start: a,
                                end: b,
                                color: walk_color,
                            });
                        }
                    }
                    NavMarkerKind::Obstacle => {
                        push_oriented_box(&mut lines, tf.translation, tf.rotation, half, obs_color);
                    }
                }
            }
        }

        if toggles.audio {
            let inner_color = [0.65, 0.55, 1.0, 0.95];
            let outer_color = [0.88, 0.32, 0.98, 0.90];
            for (entity, marker) in self.world.query::<AudioMarker>() {
                if !self.entity_visible(entity) {
                    continue;
                }
                let Some(&tf) = world_tfs.get(&entity) else {
                    continue;
                };
                if marker.inner_radius > 0.05 {
                    push_sphere_rings(
                        &mut lines,
                        tf.translation,
                        marker.inner_radius,
                        20,
                        inner_color,
                    );
                }
                if marker.outer_radius > 0.05 {
                    push_sphere_rings(
                        &mut lines,
                        tf.translation,
                        marker.outer_radius,
                        24,
                        outer_color,
                    );
                }
                push_crosshair(&mut lines, tf.translation, 0.25, inner_color);
            }
            for (entity, emitter) in self.world.query::<ferrix_audio::Emitter>() {
                if !self.entity_visible(entity) || self.world.get::<AudioMarker>(entity).is_some() {
                    continue;
                }
                let Some(&tf) = world_tfs.get(&entity) else {
                    continue;
                };
                if emitter.range > 0.05 {
                    push_sphere_rings(&mut lines, tf.translation, emitter.range, 24, outer_color);
                }
                push_crosshair(&mut lines, tf.translation, 0.25, outer_color);
            }
        }

        if toggles.lights {
            for info in self.active_lights_by_class() {
                let center = Vec3::from_array(info.position);
                let color = info.debug_color;
                push_sphere_rings(&mut lines, center, info.range.max(0.25), 24, color);
                push_crosshair(&mut lines, center, 0.3, color);
                if info.searing_radius > 0.1 {
                    push_circle_xz(&mut lines, center, info.searing_radius, 20, color);
                }
            }
        }

        lines
    }

    /// Deterministic headless 120 Hz step loop for AI play sessions and automated gameplay tests.
    pub fn step_headless(&mut self, ticks: u32, input: PlayInput) {
        if input.look_yaw_delta.is_finite() && input.look_pitch_delta.is_finite() {
            self.apply_look(input.look_yaw_delta, input.look_pitch_delta);
        }
        if input.toggle_flashlight {
            self.flashlight_on = !self.flashlight_on;
        }
        let step = ferrix_physics::STEP;
        let forward = if input.forward.is_finite() {
            input.forward.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let right = if input.right.is_finite() {
            input.right.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let turn_x = if input.turn_x.is_finite() {
            input.turn_x.clamp(-4.0, 4.0)
        } else {
            0.0
        };
        let turn_y = if input.turn_y.is_finite() {
            input.turn_y.clamp(-4.0, 4.0)
        } else {
            0.0
        };
        for i in 0..ticks {
            // Jump is edge-triggered on the first tick of the batch.
            self.step_fixed(
                step,
                forward,
                right,
                input.jump && i == 0,
                turn_x,
                turn_y,
                input.sprint,
            );
        }
    }

    /// First-person camera `(eye, target, optional_spotlight)` for offscreen POV capture.
    #[must_use]
    pub fn pov_camera(&self) -> (Vec3, Vec3, Option<SceneSpotlight>) {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let look_dir = Vec3::new(sy * cp, sp, -cy * cp).normalize_or_zero();
        let eye = self.eye();
        let spotlight = if self.flashlight_on && self.battery > 0.01 {
            Some(SceneSpotlight::flashlight(eye, look_dir, self.battery))
        } else {
            None
        };
        (eye, eye + look_dir, spotlight)
    }

    /// Snapshot current player state and live entity transforms for headless inspection/tests.
    #[must_use]
    pub fn snapshot(&self) -> PlaySnapshot {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let look_dir = Vec3::new(sy * cp, sp, -cy * cp).normalize_or_zero();
        let world_tfs = propagate_transforms(&self.world);
        let mut entities: Vec<EntitySnapshot> = self
            .world
            .query::<SceneId>()
            .map(|(e, sid)| {
                let name = self
                    .world
                    .get::<Name>(e)
                    .map_or_else(|| format!("Entity {}", sid.0), |n| n.0.clone());
                let translation = world_tfs
                    .get(&e)
                    .map_or([0.0; 3], |tf| tf.translation.to_array());
                EntitySnapshot {
                    id: sid.0,
                    name,
                    translation,
                    collected: self.collected.contains(&sid.0),
                }
            })
            .collect();
        entities.sort_unstable_by_key(|e| e.id);
        PlaySnapshot {
            elapsed: self.elapsed,
            player_pos: self.player_pos.to_array(),
            player_vel: self.vel.to_array(),
            eye: self.eye().to_array(),
            look_dir: look_dir.to_array(),
            yaw: self.yaw,
            pitch: self.pitch,
            grounded: self.grounded,
            stamina: self.stamina,
            battery: self.battery,
            flashlight_on: self.flashlight_on,
            collected_count: self.collected_count,
            entities,
        }
    }

    /// Collect current live render objects, lights, and environment for offscreen POV capture.
    pub fn collect_drawables(&mut self) -> (&[SceneObject], &[SceneLight], SceneEnvironment) {
        self.fill_drawables();
        let env = self.environment();
        (&self.objects_buf, &self.lights_buf, env)
    }

    /// Called by the window host so headless scene tests never open an audio device.
    pub fn enable_audio(&mut self) {
        self.audio_enabled = true;
        if !self.audio_paused {
            self.audio = ferrix_audio::SceneAudio::new(&self.world, &self.project_root);
        }
    }

    /// Pause live spatial audio playback cleanly (releasing the audio mixer on suspend).
    pub fn pause_audio(&mut self) {
        self.audio_paused = true;
        self.audio = None;
    }

    /// Resume live spatial audio playback if audio was enabled prior to pause.
    pub fn resume_audio(&mut self) {
        self.audio_paused = false;
        if self.audio_enabled && self.audio.is_none() {
            self.audio = ferrix_audio::SceneAudio::new(&self.world, &self.project_root);
        }
    }

    /// Returns `true` while live scene audio is paused (e.g. during OS suspend).
    #[must_use]
    pub const fn is_audio_paused(&self) -> bool {
        self.audio_paused
    }

    /// Effective volumetric flashlight / fog in-scattering factor passed to [`SceneRenderer`].
    ///
    /// Defaults to `0.0` in studio mode (when the flashlight is off), and scales with flashlight
    /// battery and fog density in horror / flashlight mode unless explicitly overridden.
    #[must_use]
    pub fn volumetric_scattering(&self) -> f32 {
        if let Some(explicit) = self.volumetric_scattering_override {
            return explicit;
        }
        if self.flashlight_on && self.battery > 0.0 {
            let base = if self.horror_mood { 0.85 } else { 0.45 };
            let fog_boost = 0.65 + (self.environment().fog_density * 6.0).min(0.85);
            let battery_scale = 0.4 + 0.6 * self.battery.clamp(0.0, 1.0);
            (base * battery_scale * fog_boost).clamp(0.0, 2.0)
        } else if self.horror_mood {
            0.15
        } else {
            0.0
        }
    }

    /// Explicitly override live volumetric flashlight / fog scattering (`0.0..=2.0`).
    pub fn set_volumetric_scattering(&mut self, scattering: f32) {
        let clamped = if scattering.is_finite() {
            scattering.clamp(0.0, 2.0)
        } else {
            0.0
        };
        self.volumetric_scattering_override = Some(clamped);
    }

    fn entity_timeline(&self, entity: Entity) -> TimelineState {
        if let Some(&tl) = self.world.get::<TimelineState>(entity) {
            return tl;
        }
        if let Some(trig) = self.world.get::<TriggerVolume>(entity) {
            return trig.timeline;
        }
        if let Some(audio) = self.world.get::<AudioMarker>(entity) {
            return audio.timeline;
        }
        if let Some(spawn) = self.world.get::<SpawnPoint>(entity) {
            return spawn.timeline;
        }
        TimelineState::All
    }

    fn entity_visible(&self, entity: Entity) -> bool {
        self.entity_timeline(entity)
            .is_visible_in(self.active_timeline)
    }

    fn find_target_audio_entity(&self) -> Option<(Entity, u64)> {
        if let Some(sel) = self.selected_entity_id {
            for (entity, sid) in self.world.query::<SceneId>() {
                if sid.0 == sel
                    && (self.world.get::<AudioMarker>(entity).is_some()
                        || self.world.get::<ferrix_audio::Emitter>(entity).is_some())
                {
                    return Some((entity, sid.0));
                }
            }
        }
        let mut best: Option<(u64, Entity)> = None;
        for (entity, sid) in self.world.query::<SceneId>() {
            let has_audio = self.world.get::<AudioMarker>(entity).is_some()
                || self.world.get::<ferrix_audio::Emitter>(entity).is_some();
            if has_audio && best.is_none_or(|(best_id, _)| sid.0 < best_id) {
                best = Some((sid.0, entity));
            }
        }
        best.map(|(sid, entity)| (entity, sid))
    }

    #[cfg(feature = "dev-overlay")]
    fn surface_height_at(&self, x: f32, z: f32) -> f32 {
        let mut best: Option<f32> = None;
        for s in &self.nav_surfaces {
            if (x - s.center[0]).abs() <= s.half_extents[0] + 0.5
                && (z - s.center[2]).abs() <= s.half_extents[1] + 0.5
            {
                best = Some(best.map_or(s.center[1], |prev| prev.max(s.center[1])));
            }
        }
        best.unwrap_or(0.0)
    }

    fn eye(&self) -> Vec3 {
        if self.freecam {
            return self.freecam_pos;
        }
        let speed = self.vel.x.hypot(self.vel.z);
        let bob = if self.grounded {
            self.bob_phase.sin() * 0.042 * (speed / 3.1).min(1.3)
        } else {
            0.
        };
        self.player_pos + Vec3::Y * (EYE_HEIGHT + bob)
    }

    /// Apply immediate mouse look deltas (radians).
    pub fn apply_look(&mut self, dyaw: f32, dpitch: f32) {
        self.yaw = (self.yaw + dyaw).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch - dpitch).clamp(-1.35, 1.35);
    }

    /// Step the 120 Hz fixed simulation, grounded player physics, scripts, and live file reload.
    #[allow(clippy::too_many_arguments)]
    pub fn advance(
        &mut self,
        dt: Duration,
        forward: f32,
        right: f32,
        jump: bool,
        turn_x: f32,
        turn_y: f32,
        sprint: bool,
        toggle_flashlight: bool,
    ) {
        if self.last_poll.elapsed() >= Duration::from_secs(1) {
            self.last_poll = Instant::now();
            self.poll_reload();
        }
        if toggle_flashlight {
            self.flashlight_on = !self.flashlight_on;
        }
        let frame = self.clock.advance(dt);
        let step = ferrix_physics::STEP;
        for _ in 0..frame.steps {
            self.step_fixed(step, forward, right, jump, turn_x, turn_y, sprint);
        }
        let eye = self.eye();
        if let Some(audio) = &mut self.audio {
            audio.sync(
                &self.world,
                eye,
                Quat::from_rotation_y(-self.yaw) * Quat::from_rotation_x(self.pitch),
                |id| self.collected.contains(&id),
            );
        }
    }

    fn poll_reload(&mut self) {
        let _ = self.poll_hot_reload();
    }

    /// Check watched scene, `.overrides.ron`, `.fx` scripts, `.mat.ron`/`.wgsl` materials,
    /// `.glb` meshes, and `.ogg`/`.opus`/`.wav` audio assets for changes on disk and hot-reload
    /// them cleanly without restarting.
    #[allow(clippy::too_many_lines)]
    pub fn poll_hot_reload(&mut self) -> HotReloadReport {
        let mut report = HotReloadReport::default();

        let scene_stamp = file_stamp(&self.path);
        let scene_mtime = scene_stamp.and_then(|s| s.modified);
        let scene_len = scene_stamp.map(|s| s.len);
        let scene_changed = scene_stamp.is_some()
            && (scene_mtime != self.last_mtime || scene_len != self.last_scene_len);

        let overrides_stamp = file_stamp(&self.overrides_path);
        let overrides_changed = overrides_stamp != self.overrides_stamp;

        if scene_changed || overrides_changed {
            self.last_mtime = scene_mtime;
            self.last_scene_len = scene_len;
            self.overrides_stamp = overrides_stamp;
            match load_world_and_overrides(&self.path).and_then(
                |(mut world, overrides, orphans)| {
                    start_autoplay_animations(&mut world);
                    let physics = build_physics(&world, self.player_pos)?;
                    Ok((world, overrides, orphans, physics))
                },
            ) {
                Ok((world, overrides, orphans, physics)) => {
                    self.base_transforms = collect_base_transforms(&world);
                    self.terrains = build_terrains(&world);
                    self.surface_zones = collect_surface_zones(&world);
                    self.default_surface = infer_default_surface(&world);
                    let (navmesh, nav_surfaces, nav_config) = bake_navmesh(&world);
                    self.navmesh = navmesh;
                    self.nav_surfaces = nav_surfaces;
                    self.nav_config = nav_config;
                    self.nav_runtimes.clear();
                    self.anim_overrides.clear();
                    self.render_order = render_order(&world);
                    self.scripts = scripts(&world, &self.project_root);
                    *self.physics.borrow_mut() = physics;
                    self.world = world;
                    self.overrides = overrides;
                    self.orphan_override_ids = orphans;
                    if self.selected_entity_id.is_none() {
                        self.selected_entity_id = pick_default_selected_entity(&self.world);
                    }
                    if self.audio.is_some() {
                        self.enable_audio();
                    }
                    self.ready_ran.clear();
                    report.scene_reloaded = scene_changed;
                    report.overrides_reloaded = overrides_changed;
                }
                Err(err) => eprintln!("Scene reload rejected: {err}"),
            }
        }

        report.scripts_reloaded = self.refresh_scripts();
        report.materials_invalidated = self.refresh_materials();
        report.meshes_invalidated = self.refresh_meshes();
        report.audio_reloaded = self.refresh_audio();
        report
    }

    fn seed_asset_watch_stamps(&mut self) {
        self.material_stamps.clear();
        for (_, slots) in self.world.query::<MaterialSlots>() {
            for key in material_slot_keys(slots) {
                for watch_path in self.material_watch_paths(&key) {
                    let stamp = file_stamp(&watch_path);
                    self.material_stamps.insert(watch_path, stamp);
                }
            }
        }

        self.mesh_stamps.clear();
        for (_, asset) in self.world.query::<ferrix_render::scene::MeshAsset>() {
            let path = asset.path.as_ref().clone();
            let stamp = file_stamp(&path);
            self.mesh_stamps.insert(path, stamp);
        }

        self.audio_stamps.clear();
        for path in self.watched_audio_paths() {
            let stamp = file_stamp(&path);
            self.audio_stamps.insert(path, stamp);
        }
    }

    fn material_watch_paths(&self, key: &str) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let rel = Path::new(key);
        let direct = self.project_root.join(rel);
        paths.push(direct);
        let wgsl_path = resolve_material_wgsl_path(&self.project_root, key);
        if !paths.contains(&wgsl_path) {
            paths.push(wgsl_path.clone());
        }
        if let Ok(wgsl) = std::fs::read_to_string(&wgsl_path) {
            for tex_ref in extract_material_textures(&wgsl) {
                let tex_path = self.project_root.join(&tex_ref.path);
                if !paths.contains(&tex_path) {
                    paths.push(tex_path);
                }
            }
        }
        paths
    }

    fn watched_audio_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for (_, emitter) in self.world.query::<ferrix_audio::Emitter>() {
            if !emitter.file.as_os_str().is_empty() {
                let full = self.project_root.join(&emitter.file);
                if !paths.contains(&full) {
                    paths.push(full);
                }
            }
        }
        for (_, marker) in self.world.query::<AudioMarker>() {
            let cue = marker.cue_id.trim();
            if cue.is_empty() {
                continue;
            }
            for ext in AUDIO_EXTENSIONS {
                let candidate = self
                    .project_root
                    .join("assets/audio")
                    .join(format!("{cue}.{ext}"));
                if candidate.is_file() && !paths.contains(&candidate) {
                    paths.push(candidate);
                }
            }
        }
        let audio_dir = self.project_root.join("assets/audio");
        if let Ok(entries) = std::fs::read_dir(&audio_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let is_audio = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    AUDIO_EXTENSIONS
                        .iter()
                        .any(|ext| e.eq_ignore_ascii_case(ext))
                });
                if is_audio && !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        paths.sort();
        paths
    }

    fn refresh_materials(&mut self) -> usize {
        let keys: Vec<String> = self
            .world
            .query::<MaterialSlots>()
            .flat_map(|(_, slots)| material_slot_keys(slots))
            .collect();
        let mut invalidated = 0usize;
        for key in keys {
            let mut changed = false;
            for path in self.material_watch_paths(&key) {
                let current = file_stamp(&path);
                if let Some(prev) = self.material_stamps.get(&path) {
                    if *prev != current {
                        changed = true;
                        self.material_stamps.insert(path, current);
                    }
                } else {
                    self.material_stamps.insert(path, current);
                    if current.is_some() {
                        changed = true;
                    }
                }
            }
            if changed {
                self.loaded_materials.remove(&key);
                invalidated += 1;
            }
        }
        invalidated
    }

    fn refresh_meshes(&mut self) -> usize {
        let mesh_paths: Vec<PathBuf> = self
            .world
            .query::<ferrix_render::scene::MeshAsset>()
            .map(|(_, asset)| asset.path.as_ref().clone())
            .collect();
        let mut invalidated = 0usize;
        for path in mesh_paths {
            let current = file_stamp(&path);
            let changed = match self.mesh_stamps.get(&path) {
                Some(prev) => *prev != current,
                None => current.is_some(),
            };
            self.mesh_stamps.insert(path.clone(), current);
            if changed {
                if !self.pending_mesh_invalidations.contains(&path) {
                    self.pending_mesh_invalidations.push(path);
                }
                invalidated += 1;
            }
        }
        invalidated
    }

    fn refresh_audio(&mut self) -> bool {
        let mut changed = false;
        for path in self.watched_audio_paths() {
            let current = file_stamp(&path);
            let differs = match self.audio_stamps.get(&path) {
                Some(prev) => *prev != current,
                None => current.is_some(),
            };
            if differs {
                changed = true;
            }
            self.audio_stamps.insert(path, current);
        }
        if changed && self.audio.is_some() {
            self.enable_audio();
        }
        changed
    }

    fn refresh_scripts(&mut self) -> usize {
        let mut reloaded = 0usize;
        for instance in &self.scripts {
            if instance.script.file.is_empty() {
                continue;
            }
            let path = &instance.path;
            let current = file_stamp(path);
            if self
                .compiled_scripts
                .get(path)
                .is_some_and(|(old, _)| *old == current)
            {
                continue;
            }
            if let Ok(src) = std::fs::read_to_string(path) {
                if let Ok(ast) = self.vm.compile(&src) {
                    self.compiled_scripts.insert(path.clone(), (current, ast));
                    reloaded += 1;
                    for item in &self.scripts {
                        if item.path == *path {
                            self.ready_ran.remove(&item.id);
                        }
                    }
                }
            }
        }
        reloaded
    }

    #[allow(clippy::too_many_arguments)]
    fn step_fixed(
        &mut self,
        dt: f32,
        forward: f32,
        right: f32,
        jump: bool,
        turn_x: f32,
        turn_y: f32,
        sprint: bool,
    ) {
        self.elapsed += dt;
        self.yaw = (self.yaw + turn_x * 2.2 * dt).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + turn_y * 1.6 * dt).clamp(-1.35, 1.35);

        if self.freecam {
            let (sy, cy) = self.yaw.sin_cos();
            let (sp, cp) = self.pitch.sin_cos();
            let look_dir = Vec3::new(sy * cp, sp, -cy * cp).normalize_or_zero();
            let side = Vec3::new(cy, 0.0, sy);
            let up = if jump { 1.0 } else { self.freecam_vertical };
            let wish = (look_dir * forward + side * right + Vec3::Y * up).normalize_or_zero();
            let speed = if sprint { 14.0 } else { 5.5 };
            self.freecam_pos += wish * speed * dt;
            self.anim_overrides = ferrix_anim::step_world(&mut self.world, dt);
            self.step_nav_agents(dt);
            self.step_scripts(dt);
            return;
        }

        let (sy, cy) = self.yaw.sin_cos();
        let fwd = Vec3::new(sy, 0.0, -cy);
        let side = Vec3::new(cy, 0.0, sy);
        let wish = (fwd * forward + side * right).normalize_or_zero();
        let sprinting = sprint && wish.length_squared() > 0.01 && self.stamina > 0.05;
        let max_speed = if sprinting {
            self.stamina = (self.stamina - 0.22 * dt).max(0.0);
            5.4
        } else {
            self.stamina = (self.stamina + 0.25 * dt).min(1.0);
            3.1
        };

        let target_vel = wish * max_speed;
        let accel = if self.grounded { 14.0 } else { 4.5 };
        let blend = (accel * dt).min(1.0);
        self.vel.x += (target_vel.x - self.vel.x) * blend;
        self.vel.z += (target_vel.z - self.vel.z) * blend;

        if jump && self.grounded {
            self.vel.y = 6.0;
            self.grounded = false;
        }
        self.vel.y = self.vel.y.max(-22.);
        self.anim_overrides = ferrix_anim::step_world(&mut self.world, dt);
        self.step_nav_agents(dt);
        self.step_scripts(dt);
        (self.player_pos, self.vel, self.grounded) =
            self.physics
                .borrow_mut()
                .step(&mut self.world, &self.collected, self.vel);
        if let Some(gy) = sample_terrains(&self.terrains, self.player_pos.x, self.player_pos.z) {
            if self.player_pos.y <= gy + 0.02 && self.vel.y <= 0.0 {
                self.player_pos.y = gy;
                self.vel.y = 0.0;
                self.grounded = true;
            }
        }

        let horiz_speed = (self.vel.x * self.vel.x + self.vel.z * self.vel.z).sqrt();
        let surface = self.footstep_surface_at(self.player_pos);
        if let Some(audio) = &mut self.audio {
            audio.movement_on_surface(self.player_pos, self.grounded, sprinting, surface);
        }
        if self.grounded && horiz_speed > 0.25 {
            self.bob_phase += dt * (if sprinting { 11.5 } else { 7.8 });
        }

        if self.flashlight_on {
            self.battery = (self.battery - 0.008 * dt).max(0.0);
            if self.battery <= 0.0 {
                self.flashlight_on = false;
            }
        }
    }

    fn footstep_surface_at(&self, pos: Vec3) -> ferrix_audio::FootstepSurface {
        for z in &self.surface_zones {
            if pos.x >= z.min_x
                && pos.x <= z.max_x
                && pos.z >= z.min_z
                && pos.z <= z.max_z
                && (pos.y - z.top_y).abs() <= 1.25
            {
                return z.surface;
            }
        }
        self.default_surface
    }

    fn step_nav_agents(&mut self, dt: f32) {
        let mut agents: Vec<(u64, Entity, NavAgent, Transform)> = self
            .world
            .query::<NavAgent>()
            .filter_map(|(entity, &agent)| {
                let sid = self.world.get::<SceneId>(entity)?.0;
                if self.collected.contains(&sid) || !self.entity_visible(entity) {
                    return None;
                }
                let tf = *self.world.get::<Transform>(entity)?;
                Some((sid, entity, agent, tf))
            })
            .collect();
        agents.sort_unstable_by_key(|(sid, _, _, _)| *sid);
        let player = self.player_pos.to_array();
        for (sid, entity, agent, mut tf) in agents {
            let runtime = self.nav_runtimes.entry(sid).or_default();
            if let Some((next_pos, yaw)) =
                runtime.step(tf.translation.to_array(), &agent, &self.navmesh, player, dt)
            {
                tf.translation = Vec3::from_array(next_pos);
                tf.rotation = Quat::from_rotation_y(yaw);
                self.world.insert(entity, tf);
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn step_scripts(&mut self, dt: f32) {
        for instance in &self.scripts {
            let (entity, sid, script) = (instance.entity, instance.id, &instance.script);
            if self.collected.contains(&sid) || !self.entity_visible(entity) {
                continue;
            }
            let Some(&base) = self.base_transforms.get(&sid) else {
                continue;
            };
            let Some(mut tf) = self.world.get::<Transform>(entity).copied() else {
                continue;
            };
            if !script.file.is_empty() {
                if let Some((_, compiled)) = self.compiled_scripts.get(&instance.path) {
                    let (rot_y, _, _) = tf.rotation.to_euler(glam::EulerRot::YXZ);
                    let velocity = self.physics.borrow().velocity(sid);
                    let mut vis = self.world.get::<Visual>(entity).copied();
                    let mut light = self.world.get::<PointLight>(entity).copied();
                    let torso = self.player_pos + Vec3::new(0.0, 0.9, 0.0);
                    let mut node = ScriptNode {
                        scene_id: sid,
                        audio_request: None,
                        anim_request: None,
                        nav_target: None,
                        nav_stop: false,
                        velocity,
                        pos_x: tf.translation.x,
                        pos_y: tf.translation.y,
                        pos_z: tf.translation.z,
                        base_x: base.translation.x,
                        base_y: base.translation.y,
                        base_z: base.translation.z,
                        rot_y,
                        scale_x: tf.scale.x,
                        scale_y: tf.scale.y,
                        scale_z: tf.scale.z,
                        emissive: vis.map_or(0.0, |v| v.emissive),
                        light_intensity: light.map_or(0.0, |l| l.intensity),
                        time: self.elapsed,
                        player_dist: (tf.translation - torso).length(),
                        collected: false,
                    };
                    let result = (|| {
                        if self.ready_ran.insert(sid) {
                            self.vm.call_ready(compiled, &mut node)?;
                        }
                        let simulation = self.physics.borrow();
                        let events = &simulation.events;
                        let first = events.partition_point(|event| event.receiver < sid);
                        for event in events[first..].iter().take_while(|e| e.receiver == sid) {
                            let hook = match (event.sensor, event.entered) {
                                (true, true) => Hook::TriggerEnter,
                                (true, false) => Hook::TriggerExit,
                                (false, true) => Hook::CollisionEnter,
                                (false, false) => Hook::CollisionExit,
                            };
                            self.vm
                                .call_event(compiled, &mut node, hook, || event.other.label())?;
                        }
                        self.vm.call_process(compiled, &mut node, dt)?;
                        self.vm.call_physics(compiled, &mut node, dt)
                    })();
                    if result.is_ok() {
                        if let (Some(audio), Some(play)) = (&mut self.audio, node.audio_request) {
                            audio.command(sid, play);
                        }
                        if let Some(play) = node.anim_request {
                            if let Some(player) = self.world.get_mut::<AnimationPlayer>(entity) {
                                player.playing = play;
                            }
                        }
                        if node.nav_stop {
                            if let Some(agent) = self.world.get_mut::<NavAgent>(entity) {
                                agent.active = false;
                            }
                        } else if let Some(target) = node.nav_target {
                            if let Some(agent) = self.world.get_mut::<NavAgent>(entity) {
                                agent.target = Some(target);
                                agent.chase_player = false;
                                agent.active = true;
                            }
                        }
                        if node.velocity.map(f32::to_bits) != velocity.map(f32::to_bits) {
                            self.physics.borrow_mut().set_velocity(sid, node.velocity);
                        }
                        tf.translation = Vec3::new(node.pos_x, node.pos_y, node.pos_z);
                        tf.rotation = Quat::from_rotation_y(node.rot_y - rot_y) * tf.rotation;
                        tf.scale = Vec3::new(node.scale_x, node.scale_y, node.scale_z);
                        self.world.insert(entity, tf);
                        if let Some(ref mut v) = vis {
                            v.emissive = node.emissive;
                            self.world.insert(entity, *v);
                        }
                        if let Some(ref mut l) = light {
                            l.intensity = node.light_intensity;
                            self.world.insert(entity, *l);
                        }
                        if node.collected {
                            self.collected.insert(sid);
                            self.collected_count += 1;
                            self.battery = (self.battery + 0.45).min(1.0);
                        }
                    }
                    continue;
                }
            }
            match script.kind {
                ScriptKind::Spin => {
                    let rad = script.speed.to_radians() * dt;
                    tf.rotation = Quat::from_rotation_y(rad) * tf.rotation;
                    self.world.insert(entity, tf);
                }
                ScriptKind::Bob => {
                    let phase = self.elapsed * script.speed;
                    tf.translation.y = base.translation.y + phase.sin() * script.amplitude;
                    tf.rotation = Quat::from_rotation_y(self.elapsed * 0.8) * base.rotation;
                    self.world.insert(entity, tf);
                }
                ScriptKind::Patrol => {
                    let phase = self.elapsed * script.speed;
                    tf.translation.x = base.translation.x + phase.sin() * script.amplitude;
                    self.world.insert(entity, tf);
                }
                ScriptKind::Pickup => {
                    let phase = self.elapsed * script.speed.max(1.5);
                    tf.translation.y =
                        base.translation.y + phase.sin() * script.amplitude.max(0.08);
                    tf.rotation = Quat::from_rotation_y(self.elapsed * 1.4) * base.rotation;
                    self.world.insert(entity, tf);
                    let torso = self.player_pos + Vec3::new(0.0, 0.9, 0.0);
                    if (tf.translation - torso).length() < 1.5 {
                        self.collected.insert(sid);
                        self.collected_count += 1;
                        self.battery = (self.battery + 0.45).min(1.0);
                    }
                }
                ScriptKind::Flicker | ScriptKind::Custom => {}
            }
        }
    }

    fn fill_drawables(&mut self) {
        self.objects_buf.clear();
        self.lights_buf.clear();
        let world_tfs = propagate_transforms(&self.world);

        for &(id, sid) in &self.render_order {
            if self.collected.contains(&sid) || !self.entity_visible(id) {
                continue;
            }
            let Some(&tf) = world_tfs.get(&id) else {
                continue;
            };
            let anim_ov = self.anim_overrides.get(&SceneId(sid)).copied();
            let flicker = self.world.get::<Script>(id).and_then(|s| {
                if s.kind == ScriptKind::Flicker {
                    let wave = (self.elapsed * s.speed * 7.0).sin()
                        * (self.elapsed * s.speed * 13.0).cos();
                    let factor = (0.65 + 0.35 * wave).clamp(0.15, 1.35);
                    Some(factor)
                } else {
                    None
                }
            });
            let mult = flicker.unwrap_or(1.0);

            if let Some(light) = self.world.get::<PointLight>(id).copied() {
                let intensity = anim_ov
                    .and_then(|ov| ov.light_intensity)
                    .unwrap_or(light.intensity);
                self.lights_buf.push(SceneLight {
                    position: tf.translation.to_array(),
                    range: light.range,
                    color: light.color,
                    intensity: intensity * mult,
                });
            }
            let mesh = self
                .world
                .get::<ferrix_render::scene::MeshAsset>(id)
                .map(|a| a.path.clone());
            let visual = self.world.get::<Visual>(id).copied();
            let mut vis = visual.unwrap_or_default();
            if visual.is_none() && mesh.is_some() {
                vis.color = [1.; 3];
                vis.roughness = 1.;
            }
            if let Some(em) = anim_ov.and_then(|ov| ov.emissive) {
                vis.emissive = em;
            }
            let material = self
                .world
                .get::<MaterialSlots>(id)
                .and_then(|m| m.slot(0))
                .map(|s| std::sync::Arc::new(s.to_owned()));
            if visual.is_some() || mesh.is_some() || self.world.get::<PointLight>(id).is_none() {
                self.objects_buf.push(SceneObject {
                    mesh,
                    material,
                    model: tf.matrix(),
                    color: vis.color,
                    roughness: vis.roughness,
                    emissive: vis.emissive * mult,
                    shape: vis.shape.to_primitive(),
                    selected: false,
                });
            }
        }
    }

    fn ensure_materials_loaded(&mut self, renderer: &mut SceneRenderer) {
        for obj in &self.objects_buf {
            let Some(key) = obj.material.as_deref() else {
                continue;
            };
            if self.loaded_materials.contains(key) {
                continue;
            }
            self.loaded_materials.insert(key.clone());
            let wgsl_path = resolve_material_wgsl_path(&self.project_root, key);
            if let Ok(wgsl) = std::fs::read_to_string(&wgsl_path) {
                let tex_refs = extract_material_textures(&wgsl);
                let mut loaded_tex: Vec<(u32, bool, Vec<u8>, u32, u32)> = Vec::new();
                for tex_ref in tex_refs {
                    let full = self.project_root.join(&tex_ref.path);
                    if let Ok((data, tw, th)) = load_rgba8_texture(&full) {
                        loaded_tex.push((tex_ref.binding, tex_ref.srgb, data, tw, th));
                    }
                }
                let mut textures = MaterialTextures::default();
                for (binding, srgb, data, tw, th) in &loaded_tex {
                    let slice = if *srgb {
                        MaterialTextureSlice::srgb(data, *tw, *th)
                    } else {
                        MaterialTextureSlice::linear(data, *tw, *th)
                    };
                    textures.set_binding(*binding, slice);
                }
                let _ = renderer.set_material_slot_with_textures(key, &wgsl, textures);
            }
        }
    }

    /// Pre-enqueue all scene `.glb` meshes and custom materials into `renderer` before the
    /// first live frame so assets finish decoding in parallel without popping in on screen.
    /// Returns `(loaded, total)` asset count.
    pub fn preload_into(&mut self, renderer: &mut SceneRenderer) -> (usize, usize) {
        self.fill_drawables();
        self.ensure_materials_loaded(renderer);
        renderer.preload_assets(&self.objects_buf)
    }

    /// Encode the live scene into `renderer` via `ferrix_render::scene::SceneRenderer`.
    #[allow(clippy::cast_precision_loss)]
    pub fn encode(
        &mut self,
        renderer: &mut SceneRenderer,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) {
        for invalidated_path in self.pending_mesh_invalidations.drain(..) {
            renderer.invalidate_mesh(&invalidated_path);
        }
        renderer.set_exposure(self.exposure());
        renderer.set_volumetric_scattering(self.volumetric_scattering());
        self.fill_drawables();

        let (eye, look_target, _) = self.pov_camera();
        let view = glam::camera::rh::view::look_at_mat4(eye, look_target, Vec3::Y);
        let aspect = (width as f32 / height.max(1) as f32).max(0.1);
        let vp =
            glam::camera::rh::proj::directx::perspective(68.0_f32.to_radians(), aspect, 0.05, 80.0)
                * view;
        let env = self.environment();

        self.ensure_materials_loaded(renderer);

        renderer.encode(
            encoder,
            queue,
            target,
            &self.objects_buf,
            &self.lights_buf,
            env,
            eye,
            vp,
        );
    }
}

fn resolve_material_wgsl_path(project_root: &Path, key: &str) -> PathBuf {
    let rel_path = Path::new(key);
    if rel_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("wgsl"))
    {
        project_root.join(rel_path)
    } else {
        let stem = key.strip_suffix(".mat.ron").unwrap_or(key);
        project_root.join(format!("{stem}.wgsl"))
    }
}

fn material_slot_keys(slots: &MaterialSlots) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(primary) = &slots.primary {
        if !primary.trim().is_empty() {
            keys.push(primary.clone());
        }
    }
    for path in slots.slots.values() {
        if !path.trim().is_empty() && !keys.contains(path) {
            keys.push(path.clone());
        }
    }
    keys
}

fn pick_default_selected_entity(world: &World) -> Option<u64> {
    let mut audio_ids: Vec<u64> = world
        .query::<SceneId>()
        .filter_map(|(entity, sid)| {
            (world.get::<AudioMarker>(entity).is_some()
                || world.get::<ferrix_audio::Emitter>(entity).is_some())
            .then_some(sid.0)
        })
        .collect();
    audio_ids.sort_unstable();
    if let Some(&first) = audio_ids.first() {
        return Some(first);
    }
    let mut light_ids: Vec<u64> = world
        .query::<SceneId>()
        .filter_map(|(entity, sid)| world.get::<PointLight>(entity).map(|_| sid.0))
        .collect();
    light_ids.sort_unstable();
    light_ids.first().copied()
}

fn start_autoplay_animations(world: &mut World) {
    let ids: Vec<Entity> = world
        .query::<AnimationPlayer>()
        .filter_map(|(e, p)| p.autoplay.then_some(e))
        .collect();
    for entity in ids {
        if let Some(player) = world.get_mut::<AnimationPlayer>(entity) {
            player.playing = true;
        }
    }
}

fn bake_navmesh(world: &World) -> (NavMesh, Vec<NavSurface>, NavMeshConfig) {
    let world_tfs = propagate_transforms(world);
    let mut surfaces = Vec::new();
    let mut obstacles = Vec::new();
    let mut min_x = -12.0_f32;
    let mut max_x = 12.0_f32;
    let mut min_z = -12.0_f32;
    let mut max_z = 12.0_f32;
    let has_proxies = world.query::<CollisionProxy>().next().is_some()
        || world.query::<NavMarker>().next().is_some();

    let mut add_surface = |cx: f32, top_y: f32, cz: f32, hx: f32, hz: f32| {
        min_x = min_x.min(cx - hx);
        max_x = max_x.max(cx + hx);
        min_z = min_z.min(cz - hz);
        max_z = max_z.max(cz + hz);
        surfaces.push(NavSurface {
            center: [cx, top_y, cz],
            half_extents: [hx, hz],
        });
    };

    for (entity, &tf) in &world_tfs {
        if world.get::<NavAgent>(*entity).is_some()
            || world.get::<PointLight>(*entity).is_some()
            || world
                .get::<Name>(*entity)
                .is_some_and(|n| n.0.eq_ignore_ascii_case("Player Spawn"))
        {
            continue;
        }
        let hx = (tf.scale.x.abs() * 0.5).max(0.25);
        let hy = (tf.scale.y.abs() * 0.5).max(0.05);
        let hz = (tf.scale.z.abs() * 0.5).max(0.25);
        if let Some(nav) = world.get::<NavMarker>(*entity) {
            match nav.kind {
                NavMarkerKind::Walkable => {
                    add_surface(tf.translation.x, tf.translation.y, tf.translation.z, hx, hz);
                }
                NavMarkerKind::Obstacle => obstacles.push(NavObstacle {
                    center: tf.translation.to_array(),
                    half_extents: [hx, hy, hz],
                }),
            }
            continue;
        }
        if world.get::<CollisionProxy>(*entity).is_some() {
            if tf.translation.y <= 0.1 && hy <= 0.25 && hx >= 2.0 {
                add_surface(
                    tf.translation.x,
                    tf.translation.y + hy,
                    tf.translation.z,
                    hx,
                    hz,
                );
            } else {
                obstacles.push(NavObstacle {
                    center: tf.translation.to_array(),
                    half_extents: [hx, hy, hz],
                });
            }
            continue;
        }
        if ferrix_scene::is_non_visual_marker(world, *entity)
            || (has_proxies
                && world.get::<Visual>(*entity).is_none()
                && world
                    .get::<ferrix_render::scene::MeshAsset>(*entity)
                    .is_some())
        {
            continue;
        }
        let shape = world
            .get::<Visual>(*entity)
            .map(|v| v.shape)
            .unwrap_or_default();
        if shape == MeshShape::Plane || (tf.translation.y <= 0.1 && hy <= 0.25 && hx >= 2.0) {
            let top_y = tf.translation.y + if shape == MeshShape::Plane { 0.0 } else { hy };
            add_surface(tf.translation.x, top_y, tf.translation.z, hx, hz);
        } else if world.get::<Script>(*entity).is_none() {
            obstacles.push(NavObstacle {
                center: tf.translation.to_array(),
                half_extents: [hx, hy, hz],
            });
        }
    }
    if surfaces.is_empty() {
        surfaces.push(NavSurface {
            center: [0.0, 0.0, 0.0],
            half_extents: [16.0, 16.0],
        });
    }
    let config = NavMeshConfig {
        bounds_min: [min_x - 1.0, -2.0, min_z - 1.0],
        bounds_max: [max_x + 1.0, 8.0, max_z + 1.0],
        ..NavMeshConfig::default()
    };
    let mesh = NavMesh::bake(&surfaces, &obstacles, config);
    (mesh, surfaces, config)
}

fn load_world_and_overrides(path: &Path) -> Result<(World, SceneOverrides, Vec<u64>), String> {
    let registry = ferrix_scene::registry()?;
    let (mut world, overrides, orphans) =
        ferrix_scene::overrides::load_world_with_overrides(&registry, path)?;
    ferrix_render::scene::MeshAsset::resolve_world(&mut world, path);
    Ok((world, overrides, orphans))
}

// Membership changes only when the scene is replaced. Poses change every tick.
fn render_order(world: &World) -> Vec<(Entity, u64)> {
    let mut items: Vec<_> = world
        .query::<SceneId>()
        .filter_map(|(id, sid)| {
            if world
                .get::<Name>(id)
                .is_some_and(|n| n.0.eq_ignore_ascii_case("Player Spawn"))
            {
                return None;
            }
            if ferrix_scene::is_non_visual_marker(world, id) {
                return None;
            }
            Some((id, sid.0))
        })
        .collect();
    items.sort_unstable_by_key(|&(_, sid)| sid);
    items
}

fn build_terrains(world: &World) -> Vec<(Vec3, ferrix_terrain::Heightfield)> {
    let world_tfs = propagate_transforms(world);
    world
        .query::<ferrix_terrain::Terrain>()
        .map(|(entity, spec)| {
            let origin = world_tfs
                .get(&entity)
                .map_or(Vec3::ZERO, |tf| tf.translation);
            (origin, ferrix_terrain::Heightfield::generate(spec))
        })
        .collect()
}

fn sample_terrains(
    terrains: &[(Vec3, ferrix_terrain::Heightfield)],
    x: f32,
    z: f32,
) -> Option<f32> {
    let mut best: Option<f32> = None;
    for (origin, hf) in terrains {
        if let Some(h) = hf.sample_height(x - origin.x, z - origin.z) {
            let world_y = origin.y + h;
            best = Some(best.map_or(world_y, |cur| cur.max(world_y)));
        }
    }
    best
}

fn collect_base_transforms(world: &World) -> HashMap<u64, Transform> {
    world
        .query::<SceneId>()
        .filter_map(|(id, sid)| Some((sid.0, *world.get::<Transform>(id)?)))
        .collect()
}

fn build_physics(world: &World, feet: Vec3) -> Result<Simulation, String> {
    let has_collision_proxies = world.query::<CollisionProxy>().next().is_some();
    Simulation::build(world, feet, |id| {
        world.get::<Transform>(id)?;
        if let Some(proxy) = world.get::<CollisionProxy>(id) {
            let shape = match proxy.shape {
                ColliderShape::Capsule => Shape::Capsule,
                ColliderShape::Box | ColliderShape::ConvexHull | ColliderShape::TriMesh => {
                    Shape::Box
                }
            };
            return Some(Body {
                shape,
                motion: Motion::Fixed,
                ..Body::default()
            });
        }
        if ferrix_scene::is_non_visual_marker(world, id) {
            return None;
        }
        if has_collision_proxies
            && world.get::<Visual>(id).is_none()
            && world.get::<ferrix_render::scene::MeshAsset>(id).is_some()
        {
            return None;
        }
        let script = world.get::<Script>(id);
        if world
            .get::<Name>(id)
            .is_some_and(|n| n.0.eq_ignore_ascii_case("Player Spawn"))
            || script.is_some_and(|s| s.kind == ScriptKind::Pickup)
            || world.get::<PointLight>(id).is_some()
            || world.get::<NavAgent>(id).is_some()
            || world.get::<ferrix_terrain::Terrain>(id).is_some()
        {
            return None;
        }
        let shape = match world.get::<Visual>(id).map(|v| v.shape).unwrap_or_default() {
            MeshShape::Box => Shape::Box,
            MeshShape::Sphere => Shape::Sphere,
            MeshShape::Cylinder => Shape::Cylinder,
            MeshShape::Plane => Shape::Plane,
        };
        Some(Body {
            shape,
            motion: if script.is_some() {
                Motion::Kinematic
            } else {
                Motion::Fixed
            },
            ..Body::default()
        })
    })
}

fn find_spawn(world: &World, horror_mood: bool) -> (Vec3, f32) {
    let mut spawns: Vec<(u64, Vec3, f32)> = world
        .query::<SpawnPoint>()
        .filter_map(|(id, spawn)| {
            let sid = world.get::<SceneId>(id)?.0;
            let tf = world.get::<Transform>(id)?;
            Some((
                sid,
                Vec3::new(
                    tf.translation.x,
                    tf.translation.y.max(0.02),
                    tf.translation.z,
                ),
                spawn.yaw,
            ))
        })
        .collect();
    spawns.sort_unstable_by_key(|(sid, _, _)| *sid);
    if let Some((_, pos, yaw)) = spawns.first().copied() {
        return (pos, yaw);
    }
    for (id, name) in world.query::<Name>() {
        if name.0.eq_ignore_ascii_case("Player Spawn") {
            if let Some(tf) = world.get::<Transform>(id) {
                return (Vec3::new(tf.translation.x, 0.02, tf.translation.z), 0.0);
            }
        }
    }
    if horror_mood {
        (Vec3::new(0.0, 0.02, 1.2), 0.0)
    } else {
        (Vec3::new(0.0, 0.02, 4.5), 0.0)
    }
}

#[cfg(feature = "dev-overlay")]
fn push_oriented_box(
    out: &mut Vec<ferrix_render::scene::DebugLine>,
    center: Vec3,
    rot: Quat,
    half: Vec3,
    color: [f32; 4],
) {
    use ferrix_render::scene::DebugLine;
    let corners = [
        center + rot * Vec3::new(-half.x, -half.y, -half.z),
        center + rot * Vec3::new(half.x, -half.y, -half.z),
        center + rot * Vec3::new(half.x, -half.y, half.z),
        center + rot * Vec3::new(-half.x, -half.y, half.z),
        center + rot * Vec3::new(-half.x, half.y, -half.z),
        center + rot * Vec3::new(half.x, half.y, -half.z),
        center + rot * Vec3::new(half.x, half.y, half.z),
        center + rot * Vec3::new(-half.x, half.y, half.z),
    ];
    let edges = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 0),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 4),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    for (a, b) in edges {
        out.push(DebugLine {
            start: corners[a].to_array(),
            end: corners[b].to_array(),
            color,
        });
    }
}

#[cfg(feature = "dev-overlay")]
#[allow(clippy::cast_precision_loss)]
fn push_circle_xz(
    out: &mut Vec<ferrix_render::scene::DebugLine>,
    center: Vec3,
    radius: f32,
    segments: usize,
    color: [f32; 4],
) {
    use ferrix_render::scene::DebugLine;
    for i in 0..segments {
        let a0 = (i as f32 / segments as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / segments as f32) * std::f32::consts::TAU;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        out.push(DebugLine {
            start: [center.x + c0 * radius, center.y, center.z + s0 * radius],
            end: [center.x + c1 * radius, center.y, center.z + s1 * radius],
            color,
        });
    }
}

#[cfg(feature = "dev-overlay")]
#[allow(clippy::cast_precision_loss)]
fn push_sphere_rings(
    out: &mut Vec<ferrix_render::scene::DebugLine>,
    center: Vec3,
    radius: f32,
    segments: usize,
    color: [f32; 4],
) {
    use ferrix_render::scene::DebugLine;
    push_circle_xz(out, center, radius, segments, color);
    for i in 0..segments {
        let a0 = (i as f32 / segments as f32) * std::f32::consts::TAU;
        let a1 = ((i + 1) as f32 / segments as f32) * std::f32::consts::TAU;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();
        // XY plane ring
        out.push(DebugLine {
            start: [center.x + c0 * radius, center.y + s0 * radius, center.z],
            end: [center.x + c1 * radius, center.y + s1 * radius, center.z],
            color,
        });
        // YZ plane ring
        out.push(DebugLine {
            start: [center.x, center.y + s0 * radius, center.z + c0 * radius],
            end: [center.x, center.y + s1 * radius, center.z + c1 * radius],
            color,
        });
    }
}

#[cfg(feature = "dev-overlay")]
fn push_cylinder_wireframe(
    out: &mut Vec<ferrix_render::scene::DebugLine>,
    center: Vec3,
    radius: f32,
    half_height: f32,
    segments: usize,
    color: [f32; 4],
) {
    use ferrix_render::scene::DebugLine;
    let top = center + Vec3::Y * half_height;
    let bot = center - Vec3::Y * half_height;
    push_circle_xz(out, top, radius, segments, color);
    push_circle_xz(out, bot, radius, segments, color);
    for (dx, dz) in [(radius, 0.0), (-radius, 0.0), (0.0, radius), (0.0, -radius)] {
        out.push(DebugLine {
            start: [center.x + dx, bot.y, center.z + dz],
            end: [center.x + dx, top.y, center.z + dz],
            color,
        });
    }
}

#[cfg(feature = "dev-overlay")]
fn push_crosshair(
    out: &mut Vec<ferrix_render::scene::DebugLine>,
    center: Vec3,
    arm: f32,
    color: [f32; 4],
) {
    use ferrix_render::scene::DebugLine;
    out.push(DebugLine {
        start: [center.x - arm, center.y, center.z],
        end: [center.x + arm, center.y, center.z],
        color,
    });
    out.push(DebugLine {
        start: [center.x, center.y - arm, center.z],
        end: [center.x, center.y + arm, center.z],
        color,
    });
    out.push(DebugLine {
        start: [center.x, center.y, center.z - arm],
        end: [center.x, center.y, center.z + arm],
        color,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn unique_tmp_dir(prefix: &str) -> PathBuf {
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const MULTI_TIMELINE_SCENE: &str = r#"(
    version: 1,
    kind: Scene,
    entities: [
        (
            id: 1,
            name: Some("CoreFloor"),
            transform: Some((
                translation: (0.0, 0.0, 0.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (16.0, 0.2, 16.0),
            )),
            components: [
                (key: "ferrix.timeline", value: All),
                (key: "ferrix.visual", value: (shape: Plane, color: (0.3, 0.3, 0.3), roughness: 0.8, emissive: 0.0)),
            ],
        ),
        (
            id: 2,
            name: Some("PastPillar"),
            transform: Some((
                translation: (-2.0, 1.0, -4.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 2.0, 1.0),
            )),
            components: [
                (key: "ferrix.timeline", value: Past),
                (key: "ferrix.visual", value: (shape: Box, color: (0.6, 0.5, 0.4), roughness: 0.7, emissive: 0.0)),
            ],
        ),
        (
            id: 3,
            name: Some("PresentCrate"),
            transform: Some((
                translation: (2.0, 1.0, -4.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 2.0, 1.0),
            )),
            components: [
                (key: "ferrix.timeline", value: Present),
                (key: "ferrix.visual", value: (shape: Box, color: (0.3, 0.4, 0.6), roughness: 0.7, emissive: 0.0)),
            ],
        ),
        (
            id: 4,
            name: Some("AshObelisk"),
            transform: Some((
                translation: (0.0, 1.5, -6.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 3.0, 1.0),
            )),
            components: [
                (key: "ferrix.timeline", value: Ash),
                (key: "ferrix.visual", value: (shape: Cylinder, color: (0.2, 0.1, 0.1), roughness: 0.9, emissive: 0.3)),
            ],
        ),
        (
            id: 5,
            name: Some("ColdBeacon"),
            transform: Some((
                translation: (-2.5, 2.4, -3.5),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.timeline", value: All),
                (key: "ferrix.light", value: (color: (0.7, 0.95, 1.0), intensity: 4.0, range: 9.0)),
                (key: "ferrix.light_class", value: ColdLight),
            ],
        ),
        (
            id: 6,
            name: Some("FlameLantern"),
            transform: Some((
                translation: (2.5, 2.2, -3.5),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.timeline", value: Past),
                (key: "ferrix.light", value: (color: (1.0, 0.65, 0.25), intensity: 3.5, range: 8.0)),
                (key: "ferrix.light_class", value: FlameAsh),
            ],
        ),
        (
            id: 7,
            name: Some("AmbushTrigger"),
            transform: Some((
                translation: (0.0, 1.0, -2.5),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (2.0, 2.0, 2.0),
            )),
            components: [
                (key: "ferrix.trigger", value: (id: "trig_barn", bounds: (2.0, 2.0, 2.0), timeline: All, once: true, script_hook: "")),
            ],
        ),
        (
            id: 8,
            name: Some("WallCollider"),
            transform: Some((
                translation: (0.0, 1.0, -7.5),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (8.0, 3.0, 0.5),
            )),
            components: [
                (key: "ferrix.collider", value: (shape: Box)),
            ],
        ),
        (
            id: 9,
            name: Some("WhisperAudio"),
            transform: Some((
                translation: (1.5, 1.6, -3.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.audio_marker", value: (id: "whisper_01", cue_id: "vo_mary", mimic_slot: Some("mary"), inner_radius: 1.5, outer_radius: 11.0, occlusion_weight: 0.6, timeline: All)),
            ],
        ),
        (
            id: 10,
            name: Some("StartSpawn"),
            transform: Some((
                translation: (0.0, 0.0, 3.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.spawn", value: (id: "barn_door", timeline: All, yaw: 0.25)),
            ],
        ),
        (
            id: 11,
            name: Some("LoftSpawn"),
            transform: Some((
                translation: (4.0, 2.0, -1.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.spawn", value: (id: "loft_hatch", timeline: Past, yaw: 1.5)),
            ],
        ),
    ],
)"#;

    #[test]
    fn rejected_reload_preserves_world_and_solver() {
        let root = unique_tmp_dir("ferrix-reload");
        let path = root.join("sandbox.ron");
        let src = include_str!("../../../examples/physics/.ferrix/sandbox.ron");
        std::fs::write(&path, src).unwrap();
        let mut live = LiveScene::load(&path, false).unwrap();
        let old = live.physics.borrow().velocity(5);
        std::fs::write(&path, src.replace("target: 4", "target: 999")).unwrap();
        live.last_mtime = None;
        live.poll_reload();
        assert_eq!(
            live.world
                .query::<ferrix_physics::Joint>()
                .next()
                .unwrap()
                .1
                .target,
            4
        );
        assert_eq!(
            live.physics.borrow().velocity(5).map(f32::to_bits),
            old.map(f32::to_bits)
        );
        std::fs::write(&path, src.replace("velocity: (3.0", "velocity: (1.0")).unwrap();
        live.last_mtime = None;
        live.poll_reload();
        assert!((live.physics.borrow().velocity(5)[0] - 1.).abs() < 0.001);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn physics_demo_delivers_script_events_and_raycast() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/physics/.ferrix/sandbox.ron");
        let mut live = LiveScene::load(&path, false).unwrap();
        let find = |id| {
            live.world
                .query::<SceneId>()
                .find(|(_, s)| s.0 == id)
                .unwrap()
                .0
        };
        let ball = find(2);
        let plate = find(3);
        let mut hit = false;
        let mut entered = false;
        let mut exited = false;
        let mut bounced = false;
        for _ in 0..150 {
            live.step_fixed(ferrix_physics::STEP, 0., 0., false, 0., 0., false);
            hit |= live.world.get::<Visual>(ball).unwrap().emissive > 0.2;
            let glowing = live.world.get::<Visual>(plate).unwrap().emissive > 2.;
            entered |= glowing;
            exited |= entered && !glowing;
            bounced |= live.physics.borrow().velocity(2)[1] > 7.;
        }
        assert!(
            hit && entered && exited && bounced,
            "ray {hit}, enter {entered}, exit {exited}, bounce {bounced}"
        );
        assert!(live.grounded);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn m66_hierarchy_animation_and_nav_agent_live_scene() {
        use ferrix_anim::{AnimationClip, Easing, Keyframe, TrackProperty};
        use ferrix_core::prelude::{DocumentKind, Parent};

        let reg = ferrix_scene::registry().unwrap();
        let mut world = World::new();
        world.spawn((
            SceneId(1),
            Name("Floor".into()),
            Transform {
                translation: Vec3::ZERO,
                rotation: Quat::IDENTITY,
                scale: Vec3::new(20.0, 1.0, 20.0),
            },
            Visual {
                shape: MeshShape::Plane,
                ..Visual::default()
            },
        ));
        let mut clip = AnimationClip {
            name: "Slide".into(),
            duration: 1.0,
            looping: false,
            tracks: Vec::new(),
        };
        clip.upsert_key(
            SceneId(2),
            TrackProperty::Translation,
            Keyframe {
                time: 0.0,
                value: [0.0, 1.0, 0.0],
                easing: Easing::Linear,
            },
        );
        clip.upsert_key(
            SceneId(2),
            TrackProperty::Translation,
            Keyframe {
                time: 1.0,
                value: [4.0, 1.0, 0.0],
                easing: Easing::Linear,
            },
        );
        world.spawn((
            SceneId(2),
            Name("Parent".into()),
            Transform::from_xyz(0.0, 1.0, 0.0),
            AnimationPlayer {
                clip,
                speed: 1.0,
                autoplay: true,
                time: 0.0,
                playing: false,
            },
        ));
        world.spawn((
            SceneId(3),
            Name("Child".into()),
            Parent(SceneId(2)),
            Transform::from_xyz(0.0, 2.0, 0.0),
        ));
        world.spawn((
            SceneId(4),
            Name("Scout".into()),
            Transform::from_xyz(-4.0, 0.5, 0.0),
            NavAgent {
                speed: 4.0,
                radius: 0.4,
                stopping_distance: 0.5,
                target: Some([4.0, 0.0, 0.0]),
                chase_player: false,
                active: true,
            },
        ));

        let dir = unique_tmp_dir("ferrix-m66");
        let tmp = dir.join("scene.ron");
        reg.save(&world, DocumentKind::Scene, &tmp).unwrap();
        let mut live = LiveScene::load(&tmp, false).unwrap();
        for _ in 0..120 {
            live.step_fixed(ferrix_physics::STEP, 0.0, 0.0, false, 0.0, 0.0, false);
        }
        let propagated = propagate_transforms(&live.world);
        let child_e = live
            .world
            .query::<SceneId>()
            .find(|(_, s)| s.0 == 3)
            .unwrap()
            .0;
        let scout_e = live
            .world
            .query::<SceneId>()
            .find(|(_, s)| s.0 == 4)
            .unwrap()
            .0;
        let child_pos = propagated[&child_e].translation;
        assert!((child_pos.x - 4.0).abs() < 0.15, "child_pos={child_pos:?}");
        assert!((child_pos.y - 3.0).abs() < 0.15, "child_pos={child_pos:?}");
        let scout_pos = live.world.get::<Transform>(scout_e).unwrap().translation;
        assert!(scout_pos.x > -1.0, "scout_pos={scout_pos:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn loads_blender_exported_markers_without_rendering_markers() {
        let dir = unique_tmp_dir("ferrix-markers-play");
        let path = dir.join("scene.ron");
        std::fs::write(&path, MULTI_TIMELINE_SCENE).unwrap();
        let live = LiveScene::load(&path, false).unwrap();
        assert!((live.player_pos.x - 0.0).abs() < 1e-4);
        assert!((live.player_pos.z - 3.0).abs() < 1e-4);
        assert!((live.yaw - 0.25).abs() < 1e-4);
        let rendered_ids: Vec<u64> = live.render_order.iter().map(|&(_, sid)| sid).collect();
        assert_eq!(rendered_ids, vec![1, 2, 3, 4, 5, 6]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn timeline_switching_filters_meshes_and_lights_and_tracks_light_classes() {
        let dir = unique_tmp_dir("ferrix-timeline");
        let path = dir.join("main.ron");
        std::fs::write(&path, MULTI_TIMELINE_SCENE).unwrap();
        let mut live = LiveScene::load(&path, false).unwrap();

        // All: 4 visual meshes + 2 point lights
        live.set_timeline(TimelineState::All);
        let (objs, lights, _) = live.collect_drawables();
        assert_eq!(objs.len(), 4);
        assert_eq!(lights.len(), 2);

        // Past: CoreFloor (All) + PastPillar (Past) = 2 meshes; ColdBeacon (All) + FlameLantern (Past) = 2 lights
        live.set_timeline(TimelineState::Past);
        let (objs, lights, _) = live.collect_drawables();
        assert_eq!(objs.len(), 2);
        assert_eq!(lights.len(), 2);
        let classes = live.active_lights_by_class();
        assert_eq!(classes.len(), 2);
        assert_eq!(classes[0].class, LightClass::ColdLight);
        assert_eq!(classes[0].debug_color, COLD_LIGHT_DEBUG_COLOR);
        assert!(classes[0].searing_radius > 0.0);
        assert_eq!(classes[1].class, LightClass::FlameAsh);
        assert_eq!(classes[1].debug_color, FLAME_ASH_DEBUG_COLOR);
        assert!(classes[1].searing_radius.abs() < f32::EPSILON);

        // Present: CoreFloor + PresentCrate = 2 meshes; only ColdBeacon (All) = 1 light
        live.set_timeline(TimelineState::Present);
        let (objs, lights, _) = live.collect_drawables();
        assert_eq!(objs.len(), 2);
        assert_eq!(lights.len(), 1);

        // Ash: CoreFloor + AshObelisk = 2 meshes; only ColdBeacon (All) = 1 light
        live.set_timeline(TimelineState::Ash);
        let (objs, lights, _) = live.collect_drawables();
        assert_eq!(objs.len(), 2);
        assert_eq!(lights.len(), 1);

        // DoubleExposure: CoreFloor + PastPillar + PresentCrate = 3 meshes (Ash excluded); 2 lights
        live.set_timeline(TimelineState::DoubleExposure);
        let (objs, lights, _) = live.collect_drawables();
        assert_eq!(objs.len(), 3);
        assert_eq!(lights.len(), 2);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn spawn_by_id_flags_and_freecam_drop_player_work_deterministically() {
        let dir = unique_tmp_dir("ferrix-spawn-flags");
        let path = dir.join("main.ron");
        let flags_path = dir.join("test_ep02.ron");
        std::fs::write(&path, MULTI_TIMELINE_SCENE).unwrap();
        std::fs::write(
            &flags_path,
            "(version: 1, slot: \"ep02\", flags: {\"barn_open\": true}, counters: {\"notes\": 2}, strings: {})\n",
        )
        .unwrap();

        let mut live = LiveScene::load(&path, false).unwrap();
        assert_eq!(live.spawn_points(), vec!["barn_door", "loft_hatch"]);
        assert!(live.spawn_by_id("loft_hatch"));
        assert!((live.player_pos.x - 4.0).abs() < 1e-4);
        assert!((live.player_pos.y - 2.0).abs() < 1e-4);
        assert!((live.player_pos.z - (-1.0)).abs() < 1e-4);
        assert!((live.yaw - 1.5).abs() < 1e-4);
        assert!(!live.spawn_by_id("missing_spawn"));

        // Name fallback match works too.
        assert!(live.spawn_by_id("StartSpawn"));
        assert!((live.player_pos.z - 3.0).abs() < 1e-4);

        // Load test flags.
        live.load_flags(&flags_path).unwrap();
        assert_eq!(live.flags().flags.get("barn_open"), Some(&true));
        assert_eq!(live.flags().counters.get("notes"), Some(&2));

        // Freecam movement + Drop Player Here snaps player and exits freecam.
        live.set_freecam(true);
        assert!(live.is_freecam());
        live.set_freecam_vertical(1.0);
        for _ in 0..60 {
            live.step_fixed(ferrix_physics::STEP, 1.0, 0.0, false, 0.0, 0.0, true);
        }
        let cam_pos = live.eye();
        assert!(cam_pos.y > 2.5, "freecam should ascend: {cam_pos:?}");
        live.drop_player_here();
        assert!(!live.is_freecam());
        assert!((live.player_pos.x - cam_pos.x).abs() < 1e-3);
        assert!((live.player_pos.z - cam_pos.z).abs() < 1e-3);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn overrides_layering_live_tuning_and_atomic_save_leave_base_scene_untouched() {
        let dir = unique_tmp_dir("ferrix-overrides-live");
        let scenes_dir = dir.join("scenes");
        std::fs::create_dir_all(&scenes_dir).unwrap();
        let scene_path = scenes_dir.join("barn.ron");
        std::fs::write(&scene_path, MULTI_TIMELINE_SCENE).unwrap();
        let base_bytes = std::fs::read(&scene_path).unwrap();

        let mut initial_overrides = SceneOverrides::default();
        initial_overrides.environment.fog_density = Some(0.065);
        initial_overrides.environment.exposure = Some(1.35);
        initial_overrides.environment.spotlight_outer_deg = Some(30.0);
        initial_overrides
            .save_atomic(&overrides_path_for_scene(&scene_path))
            .unwrap();

        let mut live = LiveScene::load(&scene_path, false).unwrap();
        assert!((live.environment().fog_density - 0.065).abs() < 1e-5);
        assert!((live.exposure() - 1.35).abs() < 1e-5);
        assert!((live.spotlight_outer_deg() - 30.0).abs() < 1e-5);

        // Live slider adjustments + atomic save.
        live.set_fog_density(0.11);
        live.set_exposure(1.75);
        live.set_spotlight_outer_deg(36.0);
        live.set_selected_audio_outer_radius(24.0);
        let saved = live.save_overrides().unwrap();
        assert_eq!(saved, overrides_path_for_scene(&scene_path));
        assert_eq!(std::fs::read(&scene_path).unwrap(), base_bytes);

        // Reload cleanly picks up all persisted overrides.
        let reloaded = LiveScene::load(&scene_path, false).unwrap();
        assert!((reloaded.environment().fog_density - 0.11).abs() < 1e-5);
        assert!((reloaded.exposure() - 1.75).abs() < 1e-5);
        assert!((reloaded.spotlight_outer_deg() - 36.0).abs() < 1e-5);
        assert!((reloaded.selected_audio_outer_radius() - 24.0).abs() < 1e-5);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn hot_reload_detects_scene_overrides_scripts_materials_meshes_and_audio() {
        let root = unique_tmp_dir("ferrix-hot-reload-all");
        std::fs::create_dir_all(root.join(".ferrix")).unwrap();
        std::fs::create_dir_all(root.join("scenes")).unwrap();
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::create_dir_all(root.join("assets/materials")).unwrap();
        std::fs::create_dir_all(root.join("assets/meshes")).unwrap();
        std::fs::create_dir_all(root.join("assets/audio")).unwrap();

        let script_path = root.join("scripts/spin.fx");
        let mat_ron = root.join("assets/materials/rust.mat.ron");
        let mat_wgsl = root.join("assets/materials/rust.wgsl");
        let glb_path = root.join("assets/meshes/crate.glb");
        let audio_path = root.join("assets/audio/hum.wav");
        let scene_path = root.join("scenes/main.ron");

        std::fs::write(
            &script_path,
            "fn _process(node, dt) { node.rot_y += dt; }\n",
        )
        .unwrap();
        std::fs::write(&mat_ron, "(name: \"rust\")\n").unwrap();
        std::fs::write(&mat_wgsl, "// initial wgsl\n").unwrap();
        std::fs::write(&glb_path, b"glTF_v1").unwrap();
        std::fs::write(&audio_path, b"RIFF_v1").unwrap();

        let scene_ron = r#"(
    version: 1,
    kind: Scene,
    entities: [
        (
            id: 1,
            name: Some("Crate"),
            transform: Some((
                translation: (0.0, 1.0, -3.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.visual", value: (shape: Box, color: (0.6, 0.6, 0.6), roughness: 0.5, emissive: 0.0)),
                (key: "ferrix.mesh", value: (file: "assets/meshes/crate.glb")),
                (key: "ferrix.material", value: (primary: Some("assets/materials/rust.mat.ron"))),
                (key: "ferrix.script", value: (kind: Custom, speed: 1.0, amplitude: 0.0, file: "scripts/spin.fx")),
                (key: "ferrix.audio", value: (file: "assets/audio/hum.wav", volume_db: -8.0, range: 12.0, autoplay: false, looping: false)),
            ],
        ),
    ],
)"#;
        std::fs::write(&scene_path, scene_ron).unwrap();

        let mut live = LiveScene::load(&scene_path, false).unwrap();
        // Clean baseline: nothing changed yet.
        assert!(!live.poll_hot_reload().any());

        // 1. Modify .overrides.ron sidecar.
        let mut ov = SceneOverrides::default();
        ov.environment.exposure = Some(1.6);
        ov.save_atomic(&overrides_path_for_scene(&scene_path))
            .unwrap();
        let r_ov = live.poll_hot_reload();
        assert!(r_ov.overrides_reloaded);
        assert!((live.exposure() - 1.6).abs() < 1e-5);

        // 2. Modify .fx script.
        std::fs::write(
            &script_path,
            "fn _process(node, dt) { node.rot_y += dt * 2.0; }\n",
        )
        .unwrap();
        let r_fx = live.poll_hot_reload();
        assert_eq!(r_fx.scripts_reloaded, 1);

        // 3. Modify .wgsl material shader.
        live.loaded_materials
            .insert("assets/materials/rust.mat.ron".to_owned());
        std::fs::write(&mat_wgsl, "// updated wgsl shader source\n").unwrap();
        let r_mat = live.poll_hot_reload();
        assert_eq!(r_mat.materials_invalidated, 1);
        assert!(
            !live
                .loaded_materials
                .contains("assets/materials/rust.mat.ron")
        );

        // 4. Modify .glb mesh.
        std::fs::write(&glb_path, b"glTF_v2_reexported_from_blender").unwrap();
        let r_glb = live.poll_hot_reload();
        assert_eq!(r_glb.meshes_invalidated, 1);
        assert!(live.pending_mesh_invalidations.contains(&glb_path));

        // 5. Modify .wav audio stem.
        std::fs::write(&audio_path, b"RIFF_v2_updated_audio_stem").unwrap();
        let r_aud = live.poll_hot_reload();
        assert!(r_aud.audio_reloaded);

        // 6. Modify base .ron scene.
        std::fs::write(
            &scene_path,
            scene_ron.replace("0.6, 0.6, 0.6", "0.9, 0.2, 0.25"),
        )
        .unwrap();
        let r_scene = live.poll_hot_reload();
        assert!(r_scene.scene_reloaded);

        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(feature = "dev-overlay")]
    #[test]
    fn debug_wireframes_emit_all_categories_and_color_coded_light_classes() {
        use ferrix_ui::dev_overlay::WireframeToggles;

        let dir = unique_tmp_dir("ferrix-wireframes");
        let path = dir.join("main.ron");
        std::fs::write(&path, MULTI_TIMELINE_SCENE).unwrap();
        let live = LiveScene::load(&path, false).unwrap();

        assert_eq!(
            live.build_debug_wireframes(WireframeToggles::default())
                .len(),
            0
        );

        let triggers = live.build_debug_wireframes(WireframeToggles {
            triggers: true,
            ..WireframeToggles::default()
        });
        assert_eq!(triggers.len(), 14); // 12 box edges + 2 top diagonals

        let colliders = live.build_debug_wireframes(WireframeToggles {
            colliders: true,
            ..WireframeToggles::default()
        });
        assert!(colliders.len() >= 12);

        let navmesh = live.build_debug_wireframes(WireframeToggles {
            navmesh: true,
            ..WireframeToggles::default()
        });
        assert_ne!(navmesh.len(), 0);

        let audio = live.build_debug_wireframes(WireframeToggles {
            audio: true,
            ..WireframeToggles::default()
        });
        assert_ne!(audio.len(), 0);

        let lights = live.build_debug_wireframes(WireframeToggles {
            lights: true,
            ..WireframeToggles::default()
        });
        let has_cold_cyan = lights.iter().any(|l| l.color == COLD_LIGHT_DEBUG_COLOR);
        let has_flame_amber = lights.iter().any(|l| l.color == FLAME_ASH_DEBUG_COLOR);
        assert!(has_cold_cyan, "expected cyan ColdLight wireframe lines");
        assert!(has_flame_amber, "expected amber FlameAsh wireframe lines");

        let all = live.build_debug_wireframes(WireframeToggles::all_enabled());
        assert_eq!(
            all.len(),
            triggers.len() + colliders.len() + navmesh.len() + audio.len() + lights.len()
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn play_lifecycle_pauses_resumes_on_suspend_and_drives_controller_focus() {
        use ferrix_ui::{Dim, Direction, LayoutEngine, LayoutStyle, UiNode, UiTree, Widget};

        let dir = unique_tmp_dir("ferrix-lifecycle-pause");
        let path = dir.join("main.ron");
        std::fs::write(&path, MULTI_TIMELINE_SCENE).unwrap();
        let mut live = LiveScene::load(&path, false).unwrap();

        let mut lc = PlayLifecycle::new();
        assert_eq!(lc.state(), LifecycleState::Active);
        assert_eq!(lc.input_mode(), InputMode::KeyboardMouse);
        assert!(!lc.should_pause_audio());
        assert!(!lc.should_pause_render());
        assert!(!lc.should_use_controller_focus());

        // OS Suspend pauses both audio & rendering and flips LiveScene audio pause flag.
        assert_eq!(lc.on_suspended(), LifecycleState::Suspended);
        assert!(lc.should_pause_audio());
        assert!(lc.should_pause_render());
        assert!(lc.sync_scene_audio(&mut live));
        assert!(live.is_audio_paused());

        // OS Resume restores Active state and unpauses audio & rendering.
        assert_eq!(lc.on_resumed(), LifecycleState::Active);
        assert!(!lc.should_pause_audio());
        assert!(!lc.should_pause_render());
        assert!(!lc.sync_scene_audio(&mut live));
        assert!(!live.is_audio_paused());

        // Window focus loss enters Backgrounded without pausing rendering; optional background audio pause works.
        let mut bg_lc = PlayLifecycle::new().with_pause_audio_in_background(true);
        assert_eq!(bg_lc.on_focus_changed(false), LifecycleState::Backgrounded);
        assert!(bg_lc.should_pause_audio());
        assert!(!bg_lc.should_pause_render());
        assert_eq!(bg_lc.on_focus_changed(true), LifecycleState::Active);
        assert!(!bg_lc.should_pause_audio());

        // Gamepad hot-plug activates controller-first InputMode and navigates FocusManager.
        assert_eq!(lc.sync_gamepad_count(1), InputMode::Gamepad);
        assert_eq!(lc.connected_gamepads(), 1);
        assert!(lc.should_use_controller_focus());

        let tree = UiTree::new(
            UiNode::new("menu")
                .with_layout(LayoutStyle {
                    direction: Direction::Column,
                    width: Dim::Px(320.0),
                    height: Dim::Px(240.0),
                    gap: [0.0, 12.0],
                    ..LayoutStyle::default()
                })
                .with_children(vec![
                    UiNode::new("resume_btn")
                        .with_widget(Widget::Button("Resume".into()))
                        .with_layout(LayoutStyle {
                            width: Dim::Px(200.0),
                            height: Dim::Px(40.0),
                            ..LayoutStyle::default()
                        }),
                    UiNode::new("quit_btn")
                        .with_widget(Widget::Button("Quit".into()))
                        .with_layout(LayoutStyle {
                            width: Dim::Px(200.0),
                            height: Dim::Px(40.0),
                            ..LayoutStyle::default()
                        }),
                ]),
        );
        let mut engine = LayoutEngine::new();
        engine.solve(&tree, 640, 480, 1.0).unwrap();
        assert_eq!(
            lc.navigate_focus(engine.nodes(), FocusDirection::Next),
            Some("resume_btn")
        );
        assert_eq!(
            lc.navigate_focus(engine.nodes(), FocusDirection::Down),
            Some("quit_btn")
        );
        assert_eq!(lc.focus_manager().focused(), Some("quit_btn"));

        // Keyboard input switches back to KeyboardMouse, and disconnecting the last gamepad resets count.
        lc.on_keyboard_or_mouse_input();
        assert_eq!(lc.input_mode(), InputMode::KeyboardMouse);
        lc.on_gamepad_activity();
        assert_eq!(lc.input_mode(), InputMode::Gamepad);
        assert_eq!(lc.sync_gamepad_count(0), InputMode::KeyboardMouse);
        assert_eq!(lc.connected_gamepads(), 0);
        assert!(!lc.should_use_controller_focus());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn volumetric_scattering_defaults_zero_in_studio_and_scales_in_horror_flashlight_mode() {
        let dir = unique_tmp_dir("ferrix-volumetric-scatter");
        let path = dir.join("main.ron");
        std::fs::write(&path, MULTI_TIMELINE_SCENE).unwrap();

        // Studio mode starts with flashlight off and 0.0 volumetric scattering.
        let mut studio = LiveScene::load(&path, false).unwrap();
        assert!(!studio.flashlight_on);
        assert!(studio.volumetric_scattering().abs() < f32::EPSILON);

        // Toggling flashlight on in studio mode activates subtle scattering.
        studio.flashlight_on = true;
        let studio_flash = studio.volumetric_scattering();
        assert!(studio_flash > 0.2 && studio_flash < 1.0);

        // Horror mode starts with flashlight on and stronger volumetric fog in-scattering.
        let mut horror = LiveScene::load(&path, true).unwrap();
        assert!(horror.flashlight_on);
        let horror_flash = horror.volumetric_scattering();
        assert!(horror_flash > studio_flash);

        // Depleting battery or turning flashlight off lowers scattering smoothly.
        horror.battery = 0.25;
        let low_battery = horror.volumetric_scattering();
        assert!(low_battery > 0.15 && low_battery < horror_flash);
        horror.flashlight_on = false;
        let horror_off = horror.volumetric_scattering();
        assert!((horror_off - 0.15).abs() < 1e-5);

        // Explicit override clamps cleanly to 0.0..=2.0.
        horror.set_volumetric_scattering(1.4);
        assert!((horror.volumetric_scattering() - 1.4).abs() < 1e-5);
        horror.set_volumetric_scattering(9.0);
        assert!((horror.volumetric_scattering() - 2.0).abs() < 1e-5);
        horror.set_volumetric_scattering(f32::NAN);
        assert!(horror.volumetric_scattering().abs() < f32::EPSILON);

        let _ = std::fs::remove_dir_all(dir);
    }

    fn minimal_valid_glb_bytes() -> Vec<u8> {
        let mut bin = Vec::new();
        for v in [
            [0.0_f32, 0.0, 0.0],
            [1.0_f32, 0.0, 0.0],
            [0.0_f32, 1.0, 0.0],
        ] {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        for idx in [0u16, 1, 2] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let json_str = format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{}}}],"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":6}}],"accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]}},{{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1}}]}}],"nodes":[{{"mesh":0}}],"scenes":[{{"nodes":[0]}}],"scene":0}}"#,
            bin.len()
        );
        let mut json = json_str.into_bytes();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let total_len = u32::try_from(12 + 8 + json.len() + 8 + bin.len()).unwrap();
        let mut glb = Vec::with_capacity(total_len as usize);
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&total_len.to_le_bytes());
        glb.extend_from_slice(&u32::try_from(json.len()).unwrap().to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb.extend_from_slice(&u32::try_from(bin.len()).unwrap().to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);
        glb
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn live_scene_loads_and_simulates_60_ticks_from_paks_only_after_deleting_source_project() {
        use ferrix_storage::PakBuilder;

        let workspace = unique_tmp_dir("ferrix-pak-only-e2e");
        let src_proj = workspace.join("src_project");
        let pak_dir = workspace.join("dist_paks");
        std::fs::create_dir_all(src_proj.join(".ferrix")).unwrap();
        std::fs::create_dir_all(src_proj.join("scenes")).unwrap();
        std::fs::create_dir_all(src_proj.join("scripts")).unwrap();
        std::fs::create_dir_all(src_proj.join("assets/meshes")).unwrap();
        std::fs::create_dir_all(src_proj.join("assets/materials")).unwrap();

        let scene_ron = r#"(
    version: 1,
    kind: Scene,
    entities: [
        (
            id: 1,
            name: Some("Floor"),
            transform: Some((
                translation: (0.0, 0.0, 0.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (20.0, 0.2, 20.0),
            )),
            components: [
                (key: "ferrix.visual", value: (shape: Plane, color: (0.25, 0.25, 0.28), roughness: 0.85, emissive: 0.0)),
            ],
        ),
        (
            id: 2,
            name: Some("RelicCrate"),
            transform: Some((
                translation: (0.0, 1.0, -4.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.visual", value: (shape: Box, color: (0.4, 0.4, 0.4), roughness: 0.6, emissive: 0.0)),
                (key: "ferrix.mesh", value: (file: "assets/meshes/crate.glb")),
                (key: "ferrix.material", value: (primary: Some("assets/materials/rust.mat.ron"))),
                (key: "ferrix.script", value: (kind: Custom, speed: 1.0, amplitude: 0.0, file: "scripts/pulse.fx")),
            ],
        ),
        (
            id: 3,
            name: Some("Lantern"),
            transform: Some((
                translation: (1.5, 2.5, -3.5),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.light", value: (color: (0.8, 0.9, 1.0), intensity: 4.0, range: 10.0)),
            ],
        ),
        (
            id: 4,
            name: Some("StartSpawn"),
            transform: Some((
                translation: (0.0, 0.0, 2.5),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.spawn", value: (id: "entry", timeline: All, yaw: 0.0)),
            ],
        ),
    ],
)"#;

        let mut overrides = SceneOverrides::default();
        overrides.environment.fog_density = Some(0.075);
        overrides.environment.exposure = Some(1.45);
        overrides.entities.insert(
            2,
            EntityOverride {
                translation: Some([0.5, 1.25, -4.5]),
                color: Some([0.85, 0.35, 0.2]),
                ..EntityOverride::default()
            },
        );
        let hud_ron = ferrix_ui::UiTree::new(ferrix_ui::UiNode::new("pak_hud"))
            .to_ron()
            .unwrap();
        let script_src =
            "fn _process(node, dt) { node.rot_y += dt * 2.5; node.emissive = 1.75; node }\n";
        let glb_bytes = minimal_valid_glb_bytes();

        std::fs::write(src_proj.join("scenes/main.ron"), scene_ron).unwrap();
        overrides
            .save_atomic(&src_proj.join("scenes/main.overrides.ron"))
            .unwrap();
        std::fs::write(src_proj.join(".ferrix/hud.ron"), &hud_ron).unwrap();
        std::fs::write(src_proj.join("scripts/pulse.fx"), script_src).unwrap();
        std::fs::write(
            src_proj.join("assets/materials/rust.mat.ron"),
            "(name: \"rust\")\n",
        )
        .unwrap();
        std::fs::write(
            src_proj.join("assets/materials/rust.wgsl"),
            "// staged material shader\n",
        )
        .unwrap();
        std::fs::write(src_proj.join("assets/meshes/crate.glb"), &glb_bytes).unwrap();

        // Pack core.pak (shared runtime assets) and ep01.pak (scene + overrides + overriding script).
        let core_pak = pak_dir.join("core.pak");
        let ep01_pak = pak_dir.join("ep01.pak");
        let mut core_builder = PakBuilder::new("core").with_demo_guard(true);
        core_builder
            .add_file(
                ".ferrix/hud.ron",
                &src_proj.join(".ferrix/hud.ron"),
                "core",
                "all",
            )
            .unwrap()
            .add_file(
                "assets/meshes/crate.glb",
                &src_proj.join("assets/meshes/crate.glb"),
                "core",
                "all",
            )
            .unwrap()
            .add_file(
                "assets/materials/rust.mat.ron",
                &src_proj.join("assets/materials/rust.mat.ron"),
                "core",
                "all",
            )
            .unwrap()
            .add_file(
                "assets/materials/rust.wgsl",
                &src_proj.join("assets/materials/rust.wgsl"),
                "core",
                "all",
            )
            .unwrap()
            .add_bytes(
                "scripts/pulse.fx",
                "core",
                "all",
                b"fn _process(node, dt) { node.emissive = 0.1; node }\n",
            )
            .unwrap();
        core_builder.write_to(&core_pak).unwrap();

        let mut ep01_builder = PakBuilder::new("ep01").with_demo_guard(true);
        ep01_builder
            .add_file(
                "scenes/main.ron",
                &src_proj.join("scenes/main.ron"),
                "ep01",
                "all",
            )
            .unwrap()
            .add_file(
                "scenes/main.overrides.ron",
                &src_proj.join("scenes/main.overrides.ron"),
                "ep01",
                "all",
            )
            .unwrap()
            .add_file(
                "scripts/pulse.fx",
                &src_proj.join("scripts/pulse.fx"),
                "ep01",
                "all",
            )
            .unwrap();
        ep01_builder.write_to(&ep01_pak).unwrap();

        // Delete the entire source project directory so ZERO loose files remain!
        std::fs::remove_dir_all(&src_proj).unwrap();
        assert!(!src_proj.exists());

        // Load LiveScene exclusively from the two .pak files.
        let mut live = LiveScene::load_from_paks(
            &[core_pak.clone(), ep01_pak.clone()],
            "scenes/main.ron",
            false,
        )
        .unwrap();

        // Verify .overrides.ron from ep01.pak layered cleanly.
        assert!((live.exposure() - 1.45).abs() < 1e-5);
        assert!((live.environment().fog_density - 0.075).abs() < 1e-5);

        let crate_entity = live
            .world
            .query::<SceneId>()
            .find(|(_, sid)| sid.0 == 2)
            .map(|(e, _)| e)
            .unwrap();
        assert_eq!(
            live.world
                .get::<Transform>(crate_entity)
                .unwrap()
                .translation,
            Vec3::new(0.5, 1.25, -4.5)
        );
        assert_eq!(
            live.world.get::<Visual>(crate_entity).unwrap().color,
            [0.85, 0.35, 0.2]
        );

        // Verify MeshAsset resolves to the hydrated GLB (not the deleted source project).
        let mesh_path = live
            .world
            .get::<ferrix_render::scene::MeshAsset>(crate_entity)
            .unwrap()
            .path
            .as_ref()
            .clone();
        assert!(!mesh_path.starts_with(&src_proj));
        assert!(mesh_path.is_file());
        assert_eq!(std::fs::read(&mesh_path).unwrap(), glb_bytes);

        // Verify .ferrix/hud.ron was hydrated from core.pak.
        let staged_hud = live.project_root().join(".ferrix/hud.ron");
        assert!(staged_hud.is_file());
        let parsed_hud =
            ferrix_ui::UiTree::from_ron(&std::fs::read_to_string(&staged_hud).unwrap()).unwrap();
        assert_eq!(parsed_hud.root.id, "pak_hud");

        // Run 60 ticks of 120 Hz simulation and confirm ep01.pak's overriding .fx script ran.
        let initial_z = live.player_pos.z;
        live.step_headless(
            60,
            PlayInput {
                forward: 0.6,
                ..PlayInput::default()
            },
        );
        let snap = live.snapshot();
        assert!((snap.elapsed - 60.0 * ferrix_physics::STEP).abs() < 1e-4);
        assert!(
            snap.player_pos[2] < initial_z - 0.2,
            "player should move forward"
        );
        let crate_vis = live.world.get::<Visual>(crate_entity).unwrap();
        assert!(
            (crate_vis.emissive - 1.75).abs() < 1e-5,
            "expected ep01.pak pulse.fx override to set emissive=1.75, got {}",
            crate_vis.emissive
        );
        let (crate_yaw, _, _) = live
            .world
            .get::<Transform>(crate_entity)
            .unwrap()
            .rotation
            .to_euler(glam::EulerRot::YXZ);
        assert!(
            crate_yaw.abs() > 0.5,
            "expected pulse.fx to rotate crate over 60 ticks, got yaw={crate_yaw}"
        );
        let (objs, lights, _) = live.collect_drawables();
        assert_eq!(objs.len(), 2);
        assert_eq!(lights.len(), 1);

        // Dropping LiveScene cleans up its private runtime staging directory.
        let staged_root = live.project_root().to_path_buf();
        assert!(staged_root.is_dir());
        drop(live);
        assert!(
            !staged_root.exists(),
            "staging directory must be deleted on drop"
        );

        // Directory mount auto-discovers core.pak -> ep01.pak and resolves scenes/main.ron.
        let dir_live = LiveScene::load_from_pak_sources(&[], Some(&pak_dir), None, false).unwrap();
        assert!((dir_live.exposure() - 1.45).abs() < 1e-5);
        assert_eq!(dir_live.pak_mount().unwrap().mounted_paks().len(), 2);

        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn collision_proxy_blocks_player_without_phantom_mesh_box() {
        let root = unique_tmp_dir("ferrix-collider-proxy");
        let scene_dir = root.join("scenes");
        std::fs::create_dir_all(&scene_dir).unwrap();
        let scene_path = scene_dir.join("proxy_test.ron");
        std::fs::write(
            &scene_path,
            r#"(
    version: 1,
    kind: Scene,
    entities: [
        (
            id: 1,
            name: Some("level_core_bucket"),
            transform: Some((translation: (0.0, 0.0, 0.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.0, 1.0, 1.0))),
            components: [
                (key: "ferrix.mesh", value: (file: "assets/level_core.glb")),
            ],
        ),
        (
            id: 2,
            name: Some("col_floor"),
            transform: Some((translation: (0.0, -0.1, 0.0), rotation: (0.0, 0.0, 0.0, 1.0), scale: (16.0, 0.2, 16.0))),
            components: [
                (key: "ferrix.collider", value: (shape: Box)),
            ],
        ),
        (
            id: 3,
            name: Some("col_wall_north"),
            transform: Some((translation: (0.0, 1.5, -2.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (8.0, 3.0, 0.4))),
            components: [
                (key: "ferrix.collider", value: (shape: Box)),
            ],
        ),
        (
            id: 4,
            name: Some("spawn_start"),
            transform: Some((translation: (0.0, 0.0, 1.5), rotation: (0.0, 0.0, 0.0, 1.0), scale: (1.0, 1.0, 1.0))),
            components: [
                (key: "ferrix.spawn", value: (id: "spawn_start", timeline: All, yaw: 0.0)),
            ],
        ),
    ],
)"#,
        )
        .unwrap();

        let mut live = LiveScene::load(&scene_path, false).unwrap();
        // Walk forward past the origin (where level_core_bucket has identity transform)
        // and confirm the player passes freely through z = 0 but stops at the z = -2.5 wall proxy.
        live.step_headless(
            240,
            PlayInput {
                forward: 1.0,
                ..PlayInput::default()
            },
        );
        let z = live.snapshot().player_pos[2];
        assert!(
            z < -0.5,
            "player must pass origin without phantom mesh box collider, got z={z}"
        );
        assert!(
            z > -2.35,
            "CollisionProxy wall at z=-2.5 must block player, got z={z}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
