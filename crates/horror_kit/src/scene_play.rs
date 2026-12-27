//! Live 1:1 scene player that loads a Ferrix project scene,
//! runs 120 Hz fixed-timestep player movement & entity scripts, and renders with
//! `ferrix_render::scene::SceneRenderer`.

use ferrix_anim::{AnimationPlayer, TrackOverrides};
use ferrix_core::prelude::{
    Entity, FixedClock, Name, Quat, SceneId, SceneRegistry, Transform, Vec3, World,
    propagate_transforms,
};
use ferrix_nav::{NavAgent, NavAgentRuntime, NavMesh, NavMeshConfig, NavObstacle, NavSurface};
use ferrix_physics::{Body, Motion, Shape, Simulation};
use ferrix_render::scene::{
    PrimitiveShape, SceneEnvironment, SceneLight, SceneObject, SceneRenderer, SceneSpotlight,
};
use ferrix_script::{CompiledScript, Hook, RayHit, ScriptNode, ScriptVm};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

#[derive(Serialize, Deserialize)]
struct Velocity(Vec3);

/// Procedural mesh shape matching `ferrix_scene::MeshShape` / `SceneRenderer` primitives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MeshShape {
    #[default]
    Box,
    Plane,
    Cylinder,
    Sphere,
}

impl MeshShape {
    const fn to_primitive(self) -> PrimitiveShape {
        match self {
            Self::Box => PrimitiveShape::Box,
            Self::Plane => PrimitiveShape::Plane,
            Self::Cylinder => PrimitiveShape::Cylinder,
            Self::Sphere => PrimitiveShape::Sphere,
        }
    }
}

/// Visual material component (`"ferrix.visual"`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Visual {
    pub shape: MeshShape,
    pub color: [f32; 3],
    pub roughness: f32,
    pub emissive: f32,
}

impl Default for Visual {
    fn default() -> Self {
        Self {
            shape: MeshShape::Box,
            color: [0.22, 0.62, 0.88],
            roughness: 0.42,
            emissive: 0.0,
        }
    }
}

/// Dynamic point light component (`"ferrix.light"`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PointLight {
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
}

/// Live entity script behavior (`"ferrix.script"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ScriptKind {
    #[default]
    Spin,
    Bob,
    Flicker,
    Patrol,
    Pickup,
    Custom,
}

/// Script component attached to an entity (`"ferrix.script"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Script {
    pub kind: ScriptKind,
    pub speed: f32,
    pub amplitude: f32,
    pub file: String,
}

/// Per-entity `.mat.ron` material slot bindings (`"ferrix.material"`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterialSlots {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub slots: BTreeMap<u32, String>,
}

impl MaterialSlots {
    fn slot(&self, idx: u32) -> Option<&str> {
        if idx == 0 {
            self.primary.as_deref()
        } else {
            self.slots
                .get(&idx)
                .map(String::as_str)
                .or(self.primary.as_deref())
        }
    }
}

const EYE_HEIGHT: f32 = 1.56;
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

/// Runtime player + live-reloaded ECS scene state.
pub struct LiveScene {
    path: PathBuf,
    project_root: PathBuf,
    horror_mood: bool,
    last_mtime: Option<SystemTime>,
    last_poll: Instant,
    world: World,
    base_transforms: HashMap<u64, Transform>,
    terrains: Vec<(Vec3, ferrix_terrain::Heightfield)>,
    audio: Option<ferrix_audio::SceneAudio>,
    physics: Rc<RefCell<Simulation>>,
    navmesh: NavMesh,
    nav_runtimes: HashMap<u64, NavAgentRuntime>,
    anim_overrides: BTreeMap<SceneId, TrackOverrides>,
    scripts: Vec<ScriptInstance>,
    render_order: Vec<(Entity, u64)>,
    collected: HashSet<u64>,
    vm: ScriptVm,
    compiled_scripts: HashMap<PathBuf, (Option<SystemTime>, CompiledScript)>,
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
    objects_buf: Vec<SceneObject>,
    lights_buf: Vec<SceneLight>,
    loaded_materials: HashSet<String>,
}

impl LiveScene {
    /// Load a `.ferrix/sandbox.ron` scene for live 1:1 playback.
    /// # Errors
    /// Returns a string if the scene file cannot be parsed.
    pub fn load(path: &Path, horror_mood: bool) -> Result<Self, String> {
        let mut world = load_world(path)?;
        start_autoplay_animations(&mut world);
        let terrains = build_terrains(&world);
        let last_mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
        let (mut player_pos, yaw) = find_spawn(&world, horror_mood);
        if let Some(gy) = sample_terrains(&terrains, player_pos.x, player_pos.z) {
            player_pos.y = player_pos.y.max(gy);
        }
        let base_transforms = collect_base_transforms(&world);
        let navmesh = bake_navmesh(&world);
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
        let mut live = Self {
            audio: None,
            render_order: render_order(&world),
            scripts: scripts(&world, &project_root),
            path: path.to_path_buf(),
            project_root,
            horror_mood,
            last_mtime,
            last_poll: Instant::now(),
            world,
            base_transforms,
            terrains,
            physics,
            navmesh,
            nav_runtimes: HashMap::new(),
            anim_overrides: BTreeMap::new(),
            collected: HashSet::new(),
            vm,
            compiled_scripts: HashMap::new(),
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
            objects_buf: Vec::with_capacity(64),
            lights_buf: Vec::with_capacity(8),
            loaded_materials: HashSet::new(),
        };
        live.refresh_scripts();
        Ok(live)
    }

    /// Project root directory resolved from the loaded scene path.
    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.project_root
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
        self.objects_buf.clear();
        self.lights_buf.clear();
        let (_, _, spotlight) = self.pov_camera();
        let world_tfs = propagate_transforms(&self.world);
        for &(id, sid) in &self.render_order {
            if self.collected.contains(&sid) {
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
        let env = if self.horror_mood {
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
                spotlight,
                ..SceneEnvironment::default()
            }
        };
        (&self.objects_buf, &self.lights_buf, env)
    }

    /// Called by the window host so headless scene tests never open an audio device.
    pub fn enable_audio(&mut self) {
        self.audio = ferrix_audio::SceneAudio::new(&self.world, &self.project_root);
    }

    fn eye(&self) -> Vec3 {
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
        let mtime = std::fs::metadata(&self.path)
            .ok()
            .and_then(|m| m.modified().ok());
        if mtime.is_some() && mtime != self.last_mtime {
            self.last_mtime = mtime;
            match load_world(&self.path).and_then(|mut world| {
                start_autoplay_animations(&mut world);
                let physics = build_physics(&world, self.player_pos)?;
                Ok((world, physics))
            }) {
                Ok((world, physics)) => {
                    self.base_transforms = collect_base_transforms(&world);
                    self.terrains = build_terrains(&world);
                    self.navmesh = bake_navmesh(&world);
                    self.nav_runtimes.clear();
                    self.anim_overrides.clear();
                    self.render_order = render_order(&world);
                    self.scripts = scripts(&world, &self.project_root);
                    *self.physics.borrow_mut() = physics;
                    self.world = world;
                    if self.audio.is_some() {
                        self.enable_audio();
                    }
                    self.ready_ran.clear();
                }
                Err(err) => eprintln!("Scene reload rejected: {err}"),
            }
        }
        self.refresh_scripts();
    }

    fn refresh_scripts(&mut self) {
        for instance in &self.scripts {
            if instance.script.file.is_empty() {
                continue;
            }
            let path = &instance.path;
            let modified = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
            if self
                .compiled_scripts
                .get(path)
                .is_some_and(|(old, _)| *old == modified)
            {
                continue;
            }
            if let Ok(src) = std::fs::read_to_string(path) {
                if let Ok(ast) = self.vm.compile(&src) {
                    self.compiled_scripts.insert(path.clone(), (modified, ast));
                    for item in &self.scripts {
                        if item.path == *path {
                            self.ready_ran.remove(&item.id);
                        }
                    }
                }
            }
        }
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
        if let Some(audio) = &mut self.audio {
            audio.movement(self.player_pos, self.grounded, sprinting);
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

    fn step_nav_agents(&mut self, dt: f32) {
        let mut agents: Vec<(u64, Entity, NavAgent, Transform)> = self
            .world
            .query::<NavAgent>()
            .filter_map(|(entity, &agent)| {
                let sid = self.world.get::<SceneId>(entity)?.0;
                if self.collected.contains(&sid) {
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
            if self.collected.contains(&sid) {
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

    /// Encode the live scene into `renderer` via `ferrix_render::scene::SceneRenderer`.
    #[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
    pub fn encode(
        &mut self,
        renderer: &mut SceneRenderer,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) {
        self.objects_buf.clear();
        self.lights_buf.clear();

        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let look_dir = Vec3::new(sy * cp, sp, -cy * cp).normalize_or_zero();
        let eye = self.eye();
        let view = glam::camera::rh::view::look_at_mat4(eye, eye + look_dir, Vec3::Y);
        let aspect = (width as f32 / height.max(1) as f32).max(0.1);
        let vp =
            glam::camera::rh::proj::directx::perspective(68.0_f32.to_radians(), aspect, 0.05, 80.0)
                * view;

        let spotlight = if self.flashlight_on && self.battery > 0.01 {
            Some(SceneSpotlight::flashlight(eye, look_dir, self.battery))
        } else {
            None
        };

        let world_tfs = propagate_transforms(&self.world);

        for &(id, sid) in &self.render_order {
            if self.collected.contains(&sid) {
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

        let env = if self.horror_mood {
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
                spotlight,
                ..SceneEnvironment::default()
            }
        };

        for obj in &self.objects_buf {
            let Some(key) = obj.material.as_deref() else {
                continue;
            };
            if self.loaded_materials.contains(key) {
                continue;
            }
            self.loaded_materials.insert(key.clone());
            let rel_path = Path::new(key);
            let wgsl_path = if rel_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("wgsl"))
            {
                self.project_root.join(rel_path)
            } else {
                let stem = key.strip_suffix(".mat.ron").unwrap_or(key);
                self.project_root.join(format!("{stem}.wgsl"))
            };
            if let Ok(wgsl) = std::fs::read_to_string(&wgsl_path) {
                let tex = ferrix_render::scene::extract_material_texture_path(&wgsl).and_then(
                    |tex_rel| {
                        let full = self.project_root.join(tex_rel);
                        ferrix_render::scene::load_rgba8_texture(&full).ok()
                    },
                );
                let tex_ref = tex.as_ref().map(|(d, w, h)| (d.as_slice(), *w, *h));
                let _ = renderer.set_material_slot(key, &wgsl, tex_ref);
            }
        }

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

fn bake_navmesh(world: &World) -> NavMesh {
    let world_tfs = propagate_transforms(world);
    let mut surfaces = Vec::new();
    let mut obstacles = Vec::new();
    let mut min_x = -12.0_f32;
    let mut max_x = 12.0_f32;
    let mut min_z = -12.0_f32;
    let mut max_z = 12.0_f32;

    for (entity, &tf) in &world_tfs {
        if world.get::<NavAgent>(*entity).is_some()
            || world.get::<PointLight>(*entity).is_some()
            || world
                .get::<Name>(*entity)
                .is_some_and(|n| n.0.eq_ignore_ascii_case("Player Spawn"))
        {
            continue;
        }
        let shape = world
            .get::<Visual>(*entity)
            .map(|v| v.shape)
            .unwrap_or_default();
        let hx = (tf.scale.x.abs() * 0.5).max(0.25);
        let hy = (tf.scale.y.abs() * 0.5).max(0.05);
        let hz = (tf.scale.z.abs() * 0.5).max(0.25);
        if shape == MeshShape::Plane || (tf.translation.y <= 0.1 && hy <= 0.25 && hx >= 2.0) {
            let top_y = tf.translation.y + if shape == MeshShape::Plane { 0.0 } else { hy };
            min_x = min_x.min(tf.translation.x - hx);
            max_x = max_x.max(tf.translation.x + hx);
            min_z = min_z.min(tf.translation.z - hz);
            max_z = max_z.max(tf.translation.z + hz);
            surfaces.push(NavSurface {
                center: [tf.translation.x, top_y, tf.translation.z],
                half_extents: [hx, hz],
            });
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
    NavMesh::bake(
        &surfaces,
        &obstacles,
        NavMeshConfig {
            bounds_min: [min_x - 1.0, -2.0, min_z - 1.0],
            bounds_max: [max_x + 1.0, 8.0, max_z + 1.0],
            ..NavMeshConfig::default()
        },
    )
}

fn load_world(path: &Path) -> Result<World, String> {
    let mut registry = SceneRegistry::default();
    ferrix_core::hierarchy::register(&mut registry).map_err(|e| e.to_string())?;
    ferrix_anim::register(&mut registry)?;
    ferrix_nav::register(&mut registry)?;
    ferrix_physics::register(&mut registry)?;
    ferrix_audio::register(&mut registry)?;
    ferrix_terrain::register(&mut registry)?;
    ferrix_scene::markers::register(&mut registry)?;
    registry
        .register::<Velocity>("sandbox.velocity")
        .map_err(|e| e.to_string())?;
    registry
        .register::<ferrix_render::scene::MeshAsset>("ferrix.mesh")
        .map_err(|e| e.to_string())?;
    registry
        .register::<Visual>("ferrix.visual")
        .map_err(|e| e.to_string())?;
    registry
        .register::<PointLight>("ferrix.light")
        .map_err(|e| e.to_string())?;
    registry
        .register::<Script>("ferrix.script")
        .map_err(|e| e.to_string())?;
    registry
        .register::<MaterialSlots>("ferrix.material")
        .map_err(|e| e.to_string())?;
    let mut world = registry.load(path).map_err(|e| e.to_string())?;
    ferrix_render::scene::MeshAsset::resolve_world(&mut world, path);
    Ok(world)
}

fn audio_only(world: &World, id: Entity) -> bool {
    (world.get::<ferrix_audio::Emitter>(id).is_some()
        || world.get::<ferrix_audio::ReverbZone>(id).is_some())
        && world.get::<Visual>(id).is_none()
        && world.get::<ferrix_render::scene::MeshAsset>(id).is_none()
        && world.get::<PointLight>(id).is_none()
}

fn marker_only(world: &World, id: Entity) -> bool {
    (world.get::<ferrix_scene::CollisionProxy>(id).is_some()
        || world.get::<ferrix_scene::TriggerVolume>(id).is_some()
        || world.get::<ferrix_scene::AudioMarker>(id).is_some()
        || world.get::<ferrix_scene::SpawnPoint>(id).is_some()
        || world.get::<ferrix_scene::NavMarker>(id).is_some())
        && world.get::<Visual>(id).is_none()
        && world.get::<ferrix_render::scene::MeshAsset>(id).is_none()
        && world.get::<PointLight>(id).is_none()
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
            if audio_only(world, id) || marker_only(world, id) {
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
    Simulation::build(world, feet, |id| {
        world.get::<Transform>(id)?;
        if audio_only(world, id) || marker_only(world, id) {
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
        .query::<ferrix_scene::SpawnPoint>()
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_reload_preserves_world_and_solver() {
        let root = std::env::temp_dir().join(format!("ferrix-reload-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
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
        std::fs::remove_file(&path).unwrap();
        let _ = std::fs::remove_dir(root);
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

        let mut reg = SceneRegistry::default();
        ferrix_core::hierarchy::register(&mut reg).unwrap();
        ferrix_anim::register(&mut reg).unwrap();
        ferrix_nav::register(&mut reg).unwrap();
        ferrix_physics::register(&mut reg).unwrap();
        ferrix_audio::register(&mut reg).unwrap();
        reg.register::<Visual>("ferrix.visual").unwrap();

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

        let tmp = std::env::temp_dir().join(format!("ferrix-m66-{}.ron", std::process::id()));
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
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn loads_blender_exported_markers_without_rendering_markers() {
        let dir = std::env::temp_dir().join(format!("ferrix-markers-play-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scene.ron");
        let ron = r#"(
    version: 1,
    kind: Scene,
    entities: [
        (
            id: 1,
            name: Some("RoomWall"),
            transform: Some((
                translation: (0.0, 1.0, -4.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (4.0, 2.0, 0.5),
            )),
            components: [
                (key: "ferrix.timeline", value: Past),
                (key: "ferrix.pack", value: Ep01),
                (key: "ferrix.quality_tier", value: All),
                (key: "ferrix.visual", value: (shape: Box, color: (0.5, 0.5, 0.5), roughness: 0.8, emissive: 0.0)),
            ],
        ),
        (
            id: 2,
            name: Some("WallCollider"),
            transform: Some((
                translation: (0.0, 1.0, -4.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (4.0, 2.0, 0.5),
            )),
            components: [
                (key: "ferrix.collider", value: (shape: Box)),
                (key: "ferrix.body", value: (motion: Fixed, shape: Box)),
            ],
        ),
        (
            id: 3,
            name: Some("AmbushTrigger"),
            transform: Some((
                translation: (0.0, 1.0, -2.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (2.0, 2.0, 2.0),
            )),
            components: [
                (key: "ferrix.trigger", value: (id: "ambush", bounds: (2.0, 2.0, 2.0), timeline: Ash, once: true, script_hook: "")),
            ],
        ),
        (
            id: 4,
            name: Some("WhisperAudio"),
            transform: Some((
                translation: (2.0, 1.5, -1.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.audio_marker", value: (id: "whisp", cue_id: "ent_mimic_mary_01", mimic_slot: Some("mary"), inner_radius: 2.0, outer_radius: 12.0, occlusion_weight: 0.5, timeline: All)),
            ],
        ),
        (
            id: 5,
            name: Some("EntrySpawn"),
            transform: Some((
                translation: (1.5, 0.0, 3.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.spawn", value: (id: "entry", timeline: All, yaw: 0.5)),
            ],
        ),
        (
            id: 6,
            name: Some("WalkNav"),
            transform: Some((
                translation: (0.0, 0.0, 0.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (10.0, 0.1, 10.0),
            )),
            components: [
                (key: "ferrix.nav_marker", value: (kind: Walkable)),
            ],
        ),
        (
            id: 7,
            name: Some("ColdLamp"),
            transform: Some((
                translation: (0.0, 2.5, 0.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            )),
            components: [
                (key: "ferrix.light", value: (color: (0.8, 0.9, 1.0), intensity: 3.0, range: 10.0)),
                (key: "ferrix.light_class", value: ColdLight),
            ],
        ),
    ],
)"#;
        std::fs::write(&path, ron).unwrap();
        let live = LiveScene::load(&path, false).unwrap();
        assert!((live.player_pos.x - 1.5).abs() < 1e-4);
        assert!((live.player_pos.z - 3.0).abs() < 1e-4);
        assert!((live.yaw - 0.5).abs() < 1e-4);
        let rendered_ids: Vec<u64> = live.render_order.iter().map(|&(_, sid)| sid).collect();
        assert_eq!(rendered_ids, vec![1, 7]);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }
}
