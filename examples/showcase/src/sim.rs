//! Fixed-timestep ECS simulation exercising `ferrix_core` (`World`, `FixedClock`,
//! `FrameArena` scratch extraction, SIMD math, and versioned RON scenes/prefabs).
use ferrix_core::prelude::*;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const START_SCENE: &str = include_str!("../assets/showcase.ron");
const ORBITER_PREFAB: &str = include_str!("../assets/orbiter.prefab.ron");
const ORBITER_TIERS: [usize; 6] = [16, 48, 128, 384, 1024, 2048];
pub const MAX_GPU_INSTANCES: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spin(pub Vec3);

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Orbit {
    pub radius: f32,
    pub speed: f32,
    pub phase: f32,
    pub height: f32,
    pub bob_amp: f32,
}

#[derive(Clone, Copy)]
struct PrevTransform(Transform);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionMode {
    Spin,
    Orbit,
    Bounce,
    Still,
}

impl MotionMode {
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Spin => Self::Orbit,
            Self::Orbit => Self::Bounce,
            Self::Bounce => Self::Still,
            Self::Still => Self::Spin,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Spin => "SPIN",
            Self::Orbit => "ORBIT",
            Self::Bounce => "BOUNCE",
            Self::Still => "STILL",
        }
    }
}

pub struct Simulation {
    registry: SceneRegistry,
    world: World,
    hero: Entity,
    orbiters: Vec<Entity>,
    tier: usize,
    clock: FixedClock,
    elapsed: f32,
    alpha: f32,
    motion: MotionMode,
    ticks: u64,
    hero_matrix: Mat4,
    instance_matrices: Vec<[f32; 16]>,
}

impl Simulation {
    /// Load the canonical RON scene and instantiate initial orbiter prefabs.
    ///
    /// # Errors
    /// Propagates RON registration or scene loading errors.
    pub fn new() -> Result<Self, SceneError> {
        let mut registry = SceneRegistry::default();
        registry.register::<Spin>("showcase.spin")?;
        registry.register::<Orbit>("showcase.orbit")?;

        let mut sim = Self {
            registry,
            world: World::new(),
            hero: Entity::from_dummy_placeholder(),
            orbiters: Vec::with_capacity(MAX_GPU_INSTANCES),
            tier: 1, // 48 orbiters by default
            clock: FixedClock::default(),
            elapsed: 0.0,
            alpha: 1.0,
            motion: MotionMode::Spin,
            ticks: 0,
            hero_matrix: Transform::from_xyz(0.0, 1.0, 0.0).matrix(),
            instance_matrices: Vec::with_capacity(MAX_GPU_INSTANCES),
        };
        sim.reload_scene()?;
        Ok(sim)
    }

    /// Reset the ECS world from the bundled canonical RON scene + prefab tier.
    ///
    /// # Errors
    /// Propagates scene or prefab validation errors.
    pub fn reload_scene(&mut self) -> Result<String, SceneError> {
        let mut world = self.registry.from_ron(START_SCENE)?;
        let hero = world
            .query::<SceneId>()
            .find(|(_, id)| **id == SceneId(1))
            .map(|(e, _)| e)
            .ok_or(SceneError::Kind(DocumentKind::Scene))?;
        if let Some(&t) = world.get::<Transform>(hero) {
            world.insert(hero, PrevTransform(t));
        }
        self.world = world;
        self.hero = hero;
        self.orbiters.clear();
        self.elapsed = 0.0;
        self.alpha = 1.0;
        self.ticks = 0;
        self.sync_orbiter_count()?;
        self.extract_render_transforms();
        Ok(format!("SCENE RELOAD {} ENT", self.world.len()))
    }

    /// Serialize the current world to RON, reload it into a fresh world, and
    /// verify a byte-identical round-trip.
    ///
    /// # Errors
    /// Returns a `SceneError` if encoding or decoding fails.
    pub fn verify_ron_roundtrip(&self) -> Result<String, SceneError> {
        let first = self.registry.to_ron(&self.world, DocumentKind::Scene)?;
        let restored = self.registry.from_ron(&first)?;
        let second = self.registry.to_ron(&restored, DocumentKind::Scene)?;
        if first != second {
            return Err(SceneError::Kind(DocumentKind::Scene));
        }
        Ok(format!("RON OK {}B {} ENT", first.len(), restored.len()))
    }

    pub fn cycle_motion(&mut self) -> MotionMode {
        self.motion = self.motion.next();
        self.motion
    }

    #[must_use]
    pub fn motion(&self) -> MotionMode {
        self.motion
    }

    /// Increase or decrease the live ECS entity count tier.
    ///
    /// # Errors
    /// Propagates prefab instantiation errors.
    pub fn step_entity_tier(&mut self, delta: isize) -> Result<String, SceneError> {
        let max_tier = ORBITER_TIERS.len() - 1;
        let next = if delta > 0 {
            (self.tier + 1).min(max_tier)
        } else {
            self.tier.saturating_sub(1)
        };
        self.tier = next;
        self.sync_orbiter_count()?;
        self.extract_render_transforms();
        Ok(format!("ECS TIER {} ENT", self.world.len()))
    }

    fn sync_orbiter_count(&mut self) -> Result<(), SceneError> {
        let target = ORBITER_TIERS[self.tier];
        while self.orbiters.len() > target {
            if let Some(entity) = self.orbiters.pop() {
                let removed = self.world.despawn(entity);
                debug_assert!(removed && !self.world.contains(entity));
            }
        }
        while self.orbiters.len() < target {
            let i = self.orbiters.len();
            let entity = if i < 64 {
                // Instantiate from the versioned RON prefab for the primary ring.
                self.registry.instantiate(&mut self.world, ORBITER_PREFAB)?[&SceneId(1)]
            } else {
                // Fast archetype batch spawn for larger stress tiers.
                self.world.spawn((
                    Transform::from_xyz(0.0, 1.0, 0.0),
                    Orbit {
                        radius: 2.8,
                        speed: 0.9,
                        phase: 0.0,
                        height: 0.9,
                        bob_amp: 0.2,
                    },
                    Spin(Vec3::new(0.7, 1.2, 0.35)),
                ))
            };
            self.configure_orbiter(entity, i, target);
            self.orbiters.push(entity);
        }
        // Re-distribute orbital phases evenly across the current tier.
        let total = self.orbiters.len();
        for i in 0..total {
            let entity = self.orbiters[i];
            self.configure_orbiter(entity, i, total);
        }
        Ok(())
    }

    #[allow(clippy::cast_precision_loss)]
    fn configure_orbiter(&mut self, entity: Entity, index: usize, total: usize) {
        let ring = index % 4;
        let frac = index as f32 / total.max(1) as f32;
        let angle = frac * std::f32::consts::TAU * (1.0 + ring as f32 * 0.5);
        let radius = 2.85 + ring as f32 * 0.85 + ((index as f32 * 1.618).fract() - 0.5) * 0.35;
        let height = 0.55 + ring as f32 * 0.42 + (angle * 2.0).sin() * 0.18;
        let speed =
            (0.45 + (3 - ring) as f32 * 0.18) * if ring.is_multiple_of(2) { 1.0 } else { -1.0 };
        let scale = (0.24 - ring as f32 * 0.025).max(0.11);
        let orbit = Orbit {
            radius,
            speed,
            phase: angle,
            height,
            bob_amp: 0.16 + ring as f32 * 0.04,
        };
        let pos = orbit_position(orbit, self.elapsed);
        let transform = Transform {
            translation: pos,
            rotation: Quat::from_euler(glam::EulerRot::YXZ, angle, angle * 0.5, 0.0),
            scale: Vec3::splat(scale),
        };
        self.world.insert(entity, orbit);
        self.world.insert(entity, transform);
        self.world.insert(entity, PrevTransform(transform));
    }

    /// Advance the decoupled 60 Hz simulation clock and extract interpolated
    /// render transforms through `ferrix_core::frame::with_frame`.
    pub fn update(&mut self, dt: Duration) {
        let frame = self.clock.advance(dt);
        #[allow(clippy::cast_possible_truncation)]
        {
            self.alpha = frame.alpha as f32;
        }
        for _ in 0..frame.steps {
            self.step_fixed(frame.step_seconds);
        }
        self.extract_render_transforms();
    }

    fn step_fixed(&mut self, dt: f32) {
        self.ticks += 1;
        if self.motion != MotionMode::Still {
            self.elapsed += dt;
        }
        // Snapshot previous transforms for smooth interpolation between 60 Hz ticks.
        for (_, current, prev) in self.world.query_pair_mut::<Transform, PrevTransform>() {
            prev.0 = *current;
        }

        // Update hero cube according to active motion preset.
        if let Some(transform) = self.world.get_mut::<Transform>(self.hero) {
            let t = self.elapsed;
            match self.motion {
                MotionMode::Spin => {
                    transform.translation = Vec3::new(0.0, 1.0, 0.0);
                    transform.rotation = Quat::from_rotation_y(t * 0.75);
                }
                MotionMode::Orbit => {
                    transform.translation = Vec3::new(
                        (t * 0.85).cos() * 1.15,
                        1.05 + (t * 2.1).sin() * 0.25,
                        (t * 0.85).sin() * 1.15,
                    );
                    transform.rotation = Quat::from_rotation_y(t * 1.1)
                        * Quat::from_rotation_x((t * 0.7).sin() * 0.35);
                }
                MotionMode::Bounce => {
                    let bounce = (t * 2.4).sin().abs();
                    transform.translation = Vec3::new(0.0, 0.62 + bounce * 1.15, 0.0);
                    transform.rotation = Quat::from_rotation_y(t * 0.9)
                        * Quat::from_rotation_z((t * 1.5).cos() * 0.3);
                }
                MotionMode::Still => {}
            }
        }

        if self.motion == MotionMode::Still {
            return;
        }

        // Update all orbiting ECS entities using `query_pair_mut`.
        let elapsed = self.elapsed;
        for (_, orbit, transform) in self.world.query_pair_mut::<Orbit, Transform>() {
            transform.translation = orbit_position(*orbit, elapsed);
        }
        for (_, spin, transform) in self.world.query_pair_mut::<Spin, Transform>() {
            let delta = Quat::from_euler(
                glam::EulerRot::YXZ,
                spin.0.y * dt,
                spin.0.x * dt,
                spin.0.z * dt,
            );
            transform.rotation = (delta * transform.rotation).normalize();
        }
    }

    fn extract_render_transforms(&mut self) {
        let alpha = self.alpha;
        let hero = self.hero;
        let hero_prev = self.world.get::<PrevTransform>(hero).map(|p| p.0);
        let hero_curr = self.world.get::<Transform>(hero).copied();
        if let (Some(prev), Some(curr)) = (hero_prev, hero_curr) {
            self.hero_matrix = interpolate(prev, curr, alpha).matrix();
        }

        let count = self.orbiters.len().min(MAX_GPU_INSTANCES);
        self.instance_matrices.clear();
        with_frame(|arena| {
            let Some(scratch) = arena.try_slice(count, Mat4::IDENTITY) else {
                return;
            };
            for (slot, &entity) in scratch.iter_mut().zip(self.orbiters.iter().take(count)) {
                if let (Some(prev), Some(curr)) = (
                    self.world.get::<PrevTransform>(entity),
                    self.world.get::<Transform>(entity),
                ) {
                    *slot = interpolate(prev.0, *curr, alpha).matrix();
                }
            }
            self.instance_matrices
                .extend(scratch.iter().map(Mat4::to_cols_array));
        });
    }

    #[must_use]
    pub fn hero_matrix(&self) -> Mat4 {
        self.hero_matrix
    }

    #[must_use]
    pub fn orbiter_matrices(&self) -> &[[f32; 16]] {
        &self.instance_matrices
    }

    #[must_use]
    pub fn entity_count(&self) -> usize {
        self.world.len()
    }

    #[must_use]
    pub fn ticks(&self) -> u64 {
        self.ticks
    }
}

fn orbit_position(orbit: Orbit, elapsed: f32) -> Vec3 {
    let angle = orbit.phase + elapsed * orbit.speed;
    Vec3::new(
        angle.cos() * orbit.radius,
        orbit.height + (elapsed * 2.0 + orbit.phase * 3.0).sin() * orbit.bob_amp,
        angle.sin() * orbit.radius,
    )
}

fn interpolate(a: Transform, b: Transform, alpha: f32) -> Transform {
    Transform {
        translation: a.translation.lerp(b.translation, alpha),
        rotation: a.rotation.slerp(b.rotation, alpha).normalize(),
        scale: a.scale.lerp(b.scale, alpha),
    }
}

trait DummyEntity {
    fn from_dummy_placeholder() -> Self;
}

impl DummyEntity for Entity {
    fn from_dummy_placeholder() -> Self {
        let mut temp = World::new();
        temp.spawn(())
    }
}

#[test]
fn simulation_ron_roundtrip_and_fixed_steps() {
    let mut sim = Simulation::new().unwrap();
    assert_eq!(sim.entity_count(), 49);
    assert!(sim.verify_ron_roundtrip().unwrap().starts_with("RON OK"));
    for _ in 0..6 {
        sim.update(Duration::from_millis(16));
    }
    assert!(sim.ticks() >= 5);
    assert_eq!(sim.orbiter_matrices().len(), 48);
    assert!(sim.step_entity_tier(1).unwrap().contains("129 ENT"));
    assert!(sim.step_entity_tier(-1).unwrap().contains("49 ENT"));
}
