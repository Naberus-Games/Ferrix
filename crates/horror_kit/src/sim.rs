//! 120 Hz genre-specific ECS gameplay simulation: first-person camera rig,
//! flashlight battery & flicker, sprint stamina, corridor collision, and interactables.
use ferrix_core::prelude::{Entity, FixedClock, Name, Transform, Vec3, World};
use glam::Mat4;
use std::time::Duration;

/// Corridor playable bounds in meters (centered on X=0, running along -Z).
pub const CORRIDOR_HALF_WIDTH: f32 = 2.05;
pub const CORRIDOR_MIN_Z: f32 = -22.5;
pub const CORRIDOR_MAX_Z: f32 = 2.5;
pub const EYE_HEIGHT: f32 = 1.65;

/// First-person player state stored as a `ferrix_core` ECS component.
#[derive(Debug, Clone, Copy)]
pub struct PlayerRig {
    pub yaw: f32,
    pub pitch: f32,
    pub bob_phase: f32,
    pub stamina: f32,
    pub battery: f32,
    pub flashlight_on: bool,
    pub elapsed: f32,
}

impl Default for PlayerRig {
    fn default() -> Self {
        Self {
            yaw: 0.0,
            pitch: -0.04,
            bob_phase: 0.0,
            stamina: 1.0,
            battery: 0.85,
            flashlight_on: true,
            elapsed: 0.0,
        }
    }
}

/// Interactive prop (e.g. battery cell or emergency fuse box).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractKind {
    BatteryCell,
    FuseBox,
}

#[derive(Debug, Clone, Copy)]
pub struct Interactable {
    pub kind: InteractKind,
    pub consumed: bool,
}

/// Per-frame player control inputs sampled by the host window.
#[derive(Debug, Clone, Copy, Default)]
pub struct InputState {
    pub forward: f32,
    pub right: f32,
    pub turn_x: f32,
    pub turn_y: f32,
    pub sprint: bool,
    pub toggle_flashlight: bool,
    pub interact: bool,
}

/// Snapshot passed to the renderer and HUD each frame (decoupled from 60 Hz ticks).
#[derive(Debug, Clone, Copy)]
pub struct FrameSnapshot {
    pub eye: Vec3,
    pub forward: Vec3,
    pub flashlight_intensity: f32,
    pub battery: f32,
    pub stamina: f32,
    pub beacon_active: bool,
    pub can_interact: bool,
    pub elapsed: f32,
}

impl FrameSnapshot {
    /// Right-handed perspective view-projection matrix (`+Y` up, `-Z` forward).
    #[must_use]
    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        let view = glam::camera::rh::view::look_at_mat4(self.eye, self.eye + self.forward, Vec3::Y);
        let fov = 62.0_f32.to_radians();
        glam::camera::rh::proj::directx::perspective(fov, aspect.max(0.1), 0.08, 60.0) * view
    }
}

/// Self-contained vertical-slice simulation world.
pub struct HorrorWorld {
    pub world: World,
    pub clock: FixedClock,
    pub player: Entity,
    pub beacon_active: bool,
    interactables: Vec<Entity>,
}

impl Default for HorrorWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl HorrorWorld {
    /// Initialize the ECS world with the player rig, a spare battery cell, and a fuse box.
    #[must_use]
    pub fn new() -> Self {
        let mut world = World::new();
        let player = world.spawn((
            Name("Player".into()),
            Transform::from_xyz(0.0, EYE_HEIGHT, 1.2),
            PlayerRig::default(),
        ));
        let battery = world.spawn((
            Name("Battery Cell".into()),
            Transform::from_xyz(-1.3, 0.9, -6.5),
            Interactable {
                kind: InteractKind::BatteryCell,
                consumed: false,
            },
        ));
        let fuse_box = world.spawn((
            Name("Emergency Fuse Box".into()),
            Transform::from_xyz(1.8, 1.35, -16.0),
            Interactable {
                kind: InteractKind::FuseBox,
                consumed: false,
            },
        ));
        Self {
            world,
            clock: FixedClock::new(120, 8),
            player,
            beacon_active: true,
            interactables: vec![battery, fuse_box],
        }
    }

    /// Advance the fixed 120 Hz simulation by `dt` without capping rendering FPS.
    pub fn advance(&mut self, dt: Duration, input: InputState) -> u16 {
        let frame = self.clock.advance(dt);
        let mut one_shot = input;
        for _ in 0..frame.steps {
            self.step_fixed(frame.step_seconds, one_shot);
            one_shot.toggle_flashlight = false;
            one_shot.interact = false;
        }
        frame.steps
    }

    /// Apply immediate mouse-look delta in radians (`dx` yaw, `dy` pitch) without waiting
    /// for the next fixed simulation tick.
    pub fn apply_look_delta(&mut self, dx: f32, dy: f32) {
        if let Some(rig) = self.world.get_mut::<PlayerRig>(self.player) {
            rig.yaw -= dx;
            rig.pitch = (rig.pitch - dy).clamp(-1.15, 1.15);
        }
    }

    /// Execute a single deterministic fixed-timestep update.
    ///
    /// # Panics
    /// Panics if the player entity has been despawned from `world`.
    pub fn step_fixed(&mut self, dt: f32, input: InputState) {
        let mut rig = *self
            .world
            .get::<PlayerRig>(self.player)
            .expect("player rig");
        let mut tf = *self
            .world
            .get::<Transform>(self.player)
            .expect("player transform");

        rig.elapsed += dt;
        rig.yaw -= input.turn_x * 1.9 * dt;
        rig.pitch = (rig.pitch + input.turn_y * 1.5 * dt).clamp(-1.15, 1.15);

        if input.toggle_flashlight {
            rig.flashlight_on = !rig.flashlight_on;
        }

        let (sy, cy) = rig.yaw.sin_cos();
        let flat_forward = Vec3::new(-sy, 0.0, -cy);
        let flat_right = Vec3::new(cy, 0.0, -sy);
        let wish = flat_forward * input.forward + flat_right * input.right;
        let moving = wish.length_squared() > 1e-4;
        let sprinting = moving && input.sprint && rig.stamina > 0.05;

        if sprinting {
            rig.stamina = (rig.stamina - 0.24 * dt).max(0.0);
        } else {
            rig.stamina = (rig.stamina + 0.16 * dt).min(1.0);
        }

        let speed = if sprinting { 4.8 } else { 2.6 };
        if moving {
            let step = wish.normalize() * speed * dt;
            tf.translation.x =
                (tf.translation.x + step.x).clamp(-CORRIDOR_HALF_WIDTH, CORRIDOR_HALF_WIDTH);
            tf.translation.z = (tf.translation.z + step.z).clamp(CORRIDOR_MIN_Z, CORRIDOR_MAX_Z);
            rig.bob_phase += dt * if sprinting { 11.5 } else { 7.5 };
        }
        tf.translation.y = EYE_HEIGHT + rig.bob_phase.sin() * if moving { 0.035 } else { 0.006 };

        if rig.flashlight_on && rig.battery > 0.0 {
            rig.battery = (rig.battery - 0.012 * dt).max(0.0);
            if rig.battery <= 0.0 {
                rig.flashlight_on = false;
            }
        }

        *self
            .world
            .get_mut::<PlayerRig>(self.player)
            .expect("player rig") = rig;
        *self
            .world
            .get_mut::<Transform>(self.player)
            .expect("player transform") = tf;

        if input.interact {
            self.try_interact();
        }
    }

    fn try_interact(&mut self) {
        let Some(target) = self.focused_interactable() else {
            return;
        };
        let kind = {
            let Some(item) = self.world.get_mut::<Interactable>(target) else {
                return;
            };
            if item.consumed {
                return;
            }
            item.consumed = true;
            item.kind
        };
        match kind {
            InteractKind::BatteryCell => {
                if let Some(rig) = self.world.get_mut::<PlayerRig>(self.player) {
                    rig.battery = (rig.battery + 0.5).min(1.0);
                    rig.flashlight_on = true;
                }
            }
            InteractKind::FuseBox => {
                self.beacon_active = !self.beacon_active;
            }
        }
    }

    /// Return the nearest unconsumed interactable inside reach (2.8m) and forward view cone.
    #[must_use]
    pub fn focused_interactable(&self) -> Option<Entity> {
        let rig = *self.world.get::<PlayerRig>(self.player)?;
        let eye = self.world.get::<Transform>(self.player)?.translation;
        let forward = look_direction(rig.yaw, rig.pitch);
        let mut best: Option<(Entity, f32)> = None;
        for &entity in &self.interactables {
            let Some(item) = self.world.get::<Interactable>(entity) else {
                continue;
            };
            if item.consumed {
                continue;
            }
            let Some(tf) = self.world.get::<Transform>(entity) else {
                continue;
            };
            let to = tf.translation - eye;
            let dist = to.length();
            if dist <= 2.8
                && dist > 1e-3
                && to.normalize().dot(forward) > 0.72
                && best.is_none_or(|(_, d)| dist < d)
            {
                best = Some((entity, dist));
            }
        }
        best.map(|(e, _)| e)
    }

    /// Build a read-only frame snapshot for the renderer and HUD.
    ///
    /// # Panics
    /// Panics if the player entity has been despawned from `world`.
    #[must_use]
    pub fn snapshot(&self) -> FrameSnapshot {
        let rig = *self
            .world
            .get::<PlayerRig>(self.player)
            .expect("player rig");
        let eye = self
            .world
            .get::<Transform>(self.player)
            .expect("player transform")
            .translation;
        let flicker = if !rig.flashlight_on || rig.battery <= 0.0 {
            0.0
        } else if rig.battery < 0.22 {
            let wave = (rig.elapsed * 29.0).sin() * (rig.elapsed * 13.7).cos();
            if wave > 0.35 { 0.25 } else { 0.9 }
        } else {
            1.0
        };
        FrameSnapshot {
            eye,
            forward: look_direction(rig.yaw, rig.pitch),
            flashlight_intensity: flicker,
            battery: rig.battery,
            stamina: rig.stamina,
            beacon_active: self.beacon_active,
            can_interact: self.focused_interactable().is_some(),
            elapsed: rig.elapsed,
        }
    }
}

fn look_direction(yaw: f32, pitch: f32) -> Vec3 {
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    Vec3::new(-sy * cp, sp, -cy * cp).normalize()
}
