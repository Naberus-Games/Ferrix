//! Live 1:1 scene player that loads a Ferrix project's `.ferrix/sandbox.ron`,
//! runs 120 Hz fixed-timestep player movement & entity scripts, and renders with
//! `ferrix_render::scene::SceneRenderer` so Play Mode matches the Editor 1:1.

use ferrix_core::prelude::{
    Entity, FixedClock, Name, Quat, SceneId, SceneRegistry, Transform, Vec3, World,
};
use ferrix_render::scene::{
    PrimitiveShape, SceneEnvironment, SceneLight, SceneObject, SceneRenderer, SceneSpotlight,
};
use ferrix_script::{CompiledScript, ScriptNode, ScriptVm};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

#[derive(Serialize, Deserialize)]
struct Velocity(Vec3);

/// Procedural mesh shape matching `ferrix_editor::MeshShape`.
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

const PLAYER_RADIUS: f32 = 0.34;
const PLAYER_HEIGHT: f32 = 1.72;
const EYE_HEIGHT: f32 = 1.56;
const GRAVITY: f32 = 19.6;

#[derive(Clone, Copy)]
struct SolidBox {
    min: Vec3,
    max: Vec3,
}

impl SolidBox {
    fn from_transform(tf: Transform) -> Self {
        let half = tf.scale.abs() * 0.5;
        Self {
            min: tf.translation - half,
            max: tf.translation + half,
        }
    }

    fn overlaps_player(self, feet: Vec3) -> bool {
        let pmin = Vec3::new(feet.x - PLAYER_RADIUS, feet.y, feet.z - PLAYER_RADIUS);
        let pmax = Vec3::new(
            feet.x + PLAYER_RADIUS,
            feet.y + PLAYER_HEIGHT,
            feet.z + PLAYER_RADIUS,
        );
        pmin.x < self.max.x
            && pmax.x > self.min.x
            && pmin.y < self.max.y
            && pmax.y > self.min.y
            && pmin.z < self.max.z
            && pmax.z > self.min.z
    }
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
    colliders: Vec<SolidBox>,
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
}

impl LiveScene {
    /// Load a `.ferrix/sandbox.ron` scene for live 1:1 playback.
    /// # Errors
    /// Returns a string if the scene file cannot be parsed.
    pub fn load(path: &Path, horror_mood: bool) -> Result<Self, String> {
        let world = load_world(path)?;
        let last_mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
        let (player_pos, yaw) = find_spawn(&world, horror_mood);
        let base_transforms = collect_base_transforms(&world);
        let colliders = collect_colliders(&world);
        let project_root = path
            .parent()
            .and_then(Path::parent)
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        Ok(Self {
            path: path.to_path_buf(),
            project_root,
            horror_mood,
            last_mtime,
            last_poll: Instant::now(),
            world,
            base_transforms,
            colliders,
            collected: HashSet::new(),
            vm: ScriptVm::new(),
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
        })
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
        let step = 1.0_f32 / 120.0;
        for _ in 0..frame.steps {
            self.step_fixed(step, forward, right, jump, turn_x, turn_y, sprint);
        }
    }

    fn poll_reload(&mut self) {
        let mtime = std::fs::metadata(&self.path)
            .ok()
            .and_then(|m| m.modified().ok());
        if mtime.is_some() && mtime != self.last_mtime {
            self.last_mtime = mtime;
            if let Ok(world) = load_world(&self.path) {
                self.base_transforms = collect_base_transforms(&world);
                self.colliders = collect_colliders(&world);
                self.world = world;
                self.ready_ran.clear();
            }
        }
        // Hot-reload any modified `.fx` scripts on disk.
        let paths: Vec<PathBuf> = self.compiled_scripts.keys().cloned().collect();
        for full in paths {
            let cur_mtime = std::fs::metadata(&full)
                .ok()
                .and_then(|m| m.modified().ok());
            let changed = self
                .compiled_scripts
                .get(&full)
                .is_none_or(|(prev, _)| *prev != cur_mtime);
            if changed {
                if let Ok(src) = std::fs::read_to_string(&full) {
                    if let Ok(ast) = self.vm.compile(&src) {
                        self.compiled_scripts.insert(full, (cur_mtime, ast));
                        self.ready_ran.clear();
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
        self.vel.y = (self.vel.y - GRAVITY * dt).max(-22.0);

        self.move_and_collide(dt);

        let horiz_speed = (self.vel.x * self.vel.x + self.vel.z * self.vel.z).sqrt();
        if self.grounded && horiz_speed > 0.25 {
            self.bob_phase += dt * (if sprinting { 11.5 } else { 7.8 });
        }

        if self.flashlight_on {
            self.battery = (self.battery - 0.008 * dt).max(0.0);
            if self.battery <= 0.0 {
                self.flashlight_on = false;
            }
        }

        self.step_scripts(dt);
    }

    fn move_and_collide(&mut self, dt: f32) {
        let dx = self.vel.x * dt;
        if dx.abs() > 1e-6 {
            self.player_pos.x += dx;
            for c in &self.colliders {
                if c.overlaps_player(self.player_pos) {
                    if dx > 0.0 {
                        self.player_pos.x = c.min.x - PLAYER_RADIUS - 0.0005;
                    } else {
                        self.player_pos.x = c.max.x + PLAYER_RADIUS + 0.0005;
                    }
                    self.vel.x = 0.0;
                }
            }
        }

        let dz = self.vel.z * dt;
        if dz.abs() > 1e-6 {
            self.player_pos.z += dz;
            for c in &self.colliders {
                if c.overlaps_player(self.player_pos) {
                    if dz > 0.0 {
                        self.player_pos.z = c.min.z - PLAYER_RADIUS - 0.0005;
                    } else {
                        self.player_pos.z = c.max.z + PLAYER_RADIUS + 0.0005;
                    }
                    self.vel.z = 0.0;
                }
            }
        }

        self.grounded = false;
        let dy = self.vel.y * dt;
        self.player_pos.y += dy;
        for c in &self.colliders {
            if c.overlaps_player(self.player_pos) {
                if dy <= 0.0 {
                    self.player_pos.y = c.max.y;
                    self.vel.y = 0.0;
                    self.grounded = true;
                } else {
                    self.player_pos.y = c.min.y - PLAYER_HEIGHT - 0.0005;
                    self.vel.y = 0.0;
                }
            }
        }
        if self.player_pos.y <= 0.0 {
            self.player_pos.y = 0.0;
            self.vel.y = 0.0;
            self.grounded = true;
        }
    }

    #[allow(clippy::too_many_lines)]
    fn step_scripts(&mut self, dt: f32) {
        let scripted: Vec<(Entity, u64, Script)> = self
            .world
            .query::<Script>()
            .filter_map(|(e, s)| {
                let sid = self.world.get::<SceneId>(e)?.0;
                Some((e, sid, s.clone()))
            })
            .collect();

        for (entity, sid, script) in scripted {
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
                let full = self.project_root.join(&script.file);
                if !self.compiled_scripts.contains_key(&full) {
                    if let Ok(src) = std::fs::read_to_string(&full) {
                        if let Ok(ast) = self.vm.compile(&src) {
                            let mt = std::fs::metadata(&full)
                                .ok()
                                .and_then(|m| m.modified().ok());
                            self.compiled_scripts.insert(full.clone(), (mt, ast));
                        }
                    }
                }
                if let Some((_, compiled)) = self.compiled_scripts.get(&full).cloned() {
                    let (_, rot_y, _) = tf.rotation.to_euler(glam::EulerRot::YXZ);
                    let mut vis = self.world.get::<Visual>(entity).copied();
                    let mut light = self.world.get::<PointLight>(entity).copied();
                    let torso = self.player_pos + Vec3::new(0.0, 0.9, 0.0);
                    let mut node = ScriptNode {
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
                    if self.ready_ran.insert(sid) {
                        let _ = self.vm.call_ready(&compiled, &mut node);
                    }
                    if self.vm.call_process(&compiled, &mut node, dt).is_ok() {
                        tf.translation = Vec3::new(node.pos_x, node.pos_y, node.pos_z);
                        tf.rotation = Quat::from_rotation_y(node.rot_y);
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

    /// Encode the live scene into `renderer` with identical visuals to `ferrix_editor`.
    #[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
    pub fn encode(
        &mut self,
        renderer: &SceneRenderer,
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
        let right_vec = Vec3::new(cy, 0.0, sy);
        let horiz_speed = (self.vel.x * self.vel.x + self.vel.z * self.vel.z).sqrt();
        let bob = if self.grounded {
            self.bob_phase.sin() * 0.042 * (horiz_speed / 3.1).min(1.3)
        } else {
            0.0
        };
        let eye = self.player_pos + Vec3::new(0.0, EYE_HEIGHT + bob, 0.0);
        let view = glam::camera::rh::view::look_at_mat4(eye, eye + look_dir, Vec3::Y);
        let aspect = (width as f32 / height.max(1) as f32).max(0.1);
        let vp =
            glam::camera::rh::proj::directx::perspective(68.0_f32.to_radians(), aspect, 0.05, 80.0)
                * view;

        let spotlight = if self.flashlight_on && self.battery > 0.01 {
            let hand_pos = eye + right_vec * 0.14 - Vec3::Y * 0.12 + look_dir * 0.08;
            Some(SceneSpotlight {
                position: hand_pos.to_array(),
                direction: look_dir.to_array(),
                color: [1.0, 0.95, 0.86],
                intensity: 10.5 * (0.35 + 0.65 * self.battery),
                range: 24.0,
                inner_cos: 11.5_f32.to_radians().cos(),
                outer_cos: 23.0_f32.to_radians().cos(),
            })
        } else {
            None
        };

        let mut ordered: Vec<(Entity, u64, Transform)> = self
            .world
            .query::<SceneId>()
            .filter_map(|(id, sid)| {
                if self.collected.contains(&sid.0) {
                    return None;
                }
                // Hide the Player Spawn helper cylinder during Play Mode.
                if let Some(name) = self.world.get::<Name>(id) {
                    if name.0.eq_ignore_ascii_case("Player Spawn") {
                        return None;
                    }
                }
                let tf = self.world.get::<Transform>(id).copied()?;
                Some((id, sid.0, tf))
            })
            .collect();
        ordered.sort_by_key(|(_, sid, _)| *sid);

        for (id, _, tf) in ordered {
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
                self.lights_buf.push(SceneLight {
                    position: tf.translation.to_array(),
                    range: light.range,
                    color: light.color,
                    intensity: light.intensity * mult,
                });
            }
            if let Some(vis) = self.world.get::<Visual>(id).copied() {
                self.objects_buf.push(SceneObject {
                    model: tf.matrix(),
                    color: vis.color,
                    roughness: vis.roughness,
                    emissive: vis.emissive * mult,
                    shape: vis.shape.to_primitive(),
                    selected: false,
                });
            } else if self.world.get::<PointLight>(id).is_none() {
                let def = Visual::default();
                self.objects_buf.push(SceneObject {
                    model: tf.matrix(),
                    color: def.color,
                    roughness: def.roughness,
                    emissive: def.emissive,
                    shape: def.shape.to_primitive(),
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

fn load_world(path: &Path) -> Result<World, String> {
    let mut registry = SceneRegistry::default();
    registry
        .register::<Velocity>("sandbox.velocity")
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
    registry.load(path).map_err(|e| e.to_string())
}

fn collect_base_transforms(world: &World) -> HashMap<u64, Transform> {
    world
        .query::<SceneId>()
        .filter_map(|(id, sid)| Some((sid.0, *world.get::<Transform>(id)?)))
        .collect()
}

fn collect_colliders(world: &World) -> Vec<SolidBox> {
    world
        .query::<Transform>()
        .filter_map(|(id, tf)| {
            if let Some(name) = world.get::<Name>(id) {
                if name.0.eq_ignore_ascii_case("Player Spawn") {
                    return None;
                }
            }
            if let Some(script) = world.get::<Script>(id) {
                if script.kind == ScriptKind::Pickup {
                    return None;
                }
            }
            if world.get::<PointLight>(id).is_some() {
                return None;
            }
            Some(SolidBox::from_transform(*tf))
        })
        .collect()
}

fn find_spawn(world: &World, horror_mood: bool) -> (Vec3, f32) {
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
