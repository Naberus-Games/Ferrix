use super::{Body, Joint, JointKind, Motion, Shape};
use ferrix_core::prelude::{Entity, Quat, SceneId, Transform, Vec3, World};
use rapier3d::{
    na::{Quaternion, UnitQuaternion},
    prelude::*,
};
use std::collections::{HashMap, HashSet};

pub const STEP: f32 = 1. / 120.;
const HALF_HEIGHT: f32 = 0.86;
const RADIUS: f32 = 0.34;
const PLAYER: u128 = u128::MAX;
const FLOOR: u128 = PLAYER - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Entity(u64),
    Player,
    Ground,
}
impl Target {
    fn from_data(data: u128) -> Self {
        match data {
            PLAYER => Self::Player,
            FLOOR => Self::Ground,
            _ => Self::Entity(u64::try_from(data).unwrap_or_default()),
        }
    }
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Player => "player".into(),
            Self::Ground => "ground".into(),
            Self::Entity(id) => id.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub target: Target,
    pub distance: f32,
    pub normal: [f32; 3],
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Event {
    pub receiver: u64,
    pub other: Target,
    pub sensor: bool,
    pub entered: bool,
}

struct Binding {
    entity: Entity,
    id: u64,
    handle: RigidBodyHandle,
    collider: ColliderHandle,
    body: Body,
    last: Transform,
}
type Pair = (u128, u128, bool);

pub struct Simulation {
    pipeline: PhysicsPipeline,
    islands: IslandManager,
    broad: BroadPhaseMultiSap,
    narrow: NarrowPhase,
    bodies: RigidBodySet,
    colliders: ColliderSet,
    joints: ImpulseJointSet,
    multibody: MultibodyJointSet,
    ccd: CCDSolver,
    queries: QueryPipeline,
    bindings: Vec<Binding>,
    handles: HashMap<u64, RigidBodyHandle>,
    player: RigidBodyHandle,
    previous: HashSet<Pair>,
    current: HashSet<Pair>,
    pub events: Vec<Event>,
}

fn pose(transform: Transform) -> Isometry<f32> {
    let [x, y, z, w] = transform.rotation.to_array();
    Isometry::from_parts(
        transform.translation.to_array().into(),
        UnitQuaternion::new_normalize(Quaternion::new(w, x, y, z)),
    )
}
fn shape(kind: Shape, scale: Vec3) -> SharedShape {
    let half = (scale.abs() * 0.5).max(Vec3::splat(0.001));
    let radius = half.x.min(half.z);
    match kind {
        Shape::Box => SharedShape::cuboid(half.x, half.y, half.z),
        Shape::Plane => SharedShape::cuboid(half.x, 0.005, half.z),
        Shape::Sphere => SharedShape::ball(half.min_element()),
        Shape::Cylinder => SharedShape::cylinder(half.y, radius),
        Shape::Capsule => SharedShape::capsule_y((half.y - radius).max(0.), radius.min(half.y)),
    }
}
fn valid(t: Transform) -> bool {
    t.translation.is_finite()
        && t.rotation.is_finite()
        && t.rotation.length_squared() > 1e-8
        && t.scale.is_finite()
}

impl Simulation {
    /// Build a complete candidate before replacing the live simulation.
    /// # Errors
    /// Rejects invalid transforms, materials and unresolved joint endpoints.
    pub fn build(
        world: &World,
        feet: Vec3,
        implicit: impl Fn(Entity) -> Option<Body>,
    ) -> Result<Self, String> {
        if !feet.is_finite() {
            return Err("Invalid player spawn".into());
        }
        let mut bodies = RigidBodySet::new();
        let mut colliders = ColliderSet::new();
        let mut handles = HashMap::new();
        let mut bindings = Vec::new();
        let mut entities: Vec<_> = world.query::<SceneId>().collect();
        entities.sort_unstable_by_key(|(_, id)| id.0);
        for (entity, &SceneId(id)) in entities {
            let Some(body) = world
                .get::<Body>(entity)
                .copied()
                .or_else(|| implicit(entity))
            else {
                continue;
            };
            let builder = match body.motion {
                Motion::Fixed => RigidBodyBuilder::fixed(),
                Motion::Dynamic => RigidBodyBuilder::dynamic().ccd_enabled(true),
                Motion::Kinematic => RigidBodyBuilder::kinematic_position_based(),
                Motion::Disabled => continue,
            };
            let t = *world
                .get::<Transform>(entity)
                .ok_or_else(|| format!("Body {id} has no transform"))?;
            if !valid(t)
                || !body.density.is_finite()
                || body.density <= 0.
                || !body.friction.is_finite()
                || body.friction < 0.
                || !(0.0..=1.).contains(&body.restitution)
                || !Vec3::from(body.velocity).is_finite()
            {
                return Err(format!("Invalid physics parameters for {id}"));
            }
            let handle = bodies.insert(builder.position(pose(t)).linvel(body.velocity.into()));
            let collider = colliders.insert_with_parent(
                ColliderBuilder::new(shape(body.shape, t.scale))
                    .density(body.density)
                    .friction(body.friction)
                    .restitution(body.restitution)
                    .sensor(body.sensor)
                    .user_data(id.into())
                    .active_collision_types(if body.sensor {
                        ActiveCollisionTypes::all()
                    } else {
                        ActiveCollisionTypes::default()
                    }),
                handle,
                &mut bodies,
            );
            handles.insert(id, handle);
            bindings.push(Binding {
                entity,
                id,
                handle,
                collider,
                body,
                last: t,
            });
        }
        let joints = build_joints(world, &handles, &bodies)?;
        let player = bodies.insert(
            RigidBodyBuilder::dynamic()
                .translation((feet + Vec3::Y * HALF_HEIGHT).to_array().into())
                .lock_rotations()
                .ccd_enabled(true)
                .can_sleep(false),
        );
        colliders.insert_with_parent(
            ColliderBuilder::capsule_y(HALF_HEIGHT - RADIUS, RADIUS)
                .user_data(PLAYER)
                .mass(75.)
                .friction(0.)
                .friction_combine_rule(CoefficientCombineRule::Min),
            player,
            &mut bodies,
        );
        colliders.insert(ColliderBuilder::halfspace(Vector::y_axis()).user_data(FLOOR));
        let mut queries = QueryPipeline::new();
        queries.update(&colliders);
        Ok(Self {
            bodies,
            colliders,
            player,
            handles,
            joints,
            queries,
            bindings,
            pipeline: PhysicsPipeline::new(),
            islands: IslandManager::new(),
            broad: BroadPhaseMultiSap::new(),
            narrow: NarrowPhase::new(),
            multibody: MultibodyJointSet::new(),
            ccd: CCDSolver::new(),
            previous: HashSet::new(),
            current: HashSet::new(),
            events: Vec::new(),
        })
    }

    #[must_use]
    pub fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        range: f32,
        exclude: Option<u64>,
    ) -> Option<Hit> {
        if !origin.is_finite() || !range.is_finite() || range <= 0. {
            return None;
        }
        let ray = Ray::new(
            origin.to_array().into(),
            direction.try_normalize()?.to_array().into(),
        );
        let enabled = |_: ColliderHandle, c: &Collider| c.is_enabled();
        let mut filter = QueryFilter::default().exclude_sensors().predicate(&enabled);
        filter.exclude_rigid_body = exclude.and_then(|id| self.handles.get(&id).copied());
        let (h, hit) = self.queries.cast_ray_and_get_normal(
            &self.bodies,
            &self.colliders,
            &ray,
            range,
            true,
            filter,
        )?;
        Some(Hit {
            target: Target::from_data(self.colliders[h].user_data),
            distance: hit.time_of_impact,
            normal: hit.normal.into(),
        })
    }
    #[must_use]
    pub fn velocity(&self, id: u64) -> [f32; 3] {
        self.handles
            .get(&id)
            .map_or([0.; 3], |&h| (*self.bodies[h].linvel()).into())
    }
    pub fn set_velocity(&mut self, id: u64, v: [f32; 3]) {
        if let Some(&h) = self.handles.get(&id) {
            if self.bodies[h].is_dynamic() && Vec3::from(v).is_finite() {
                self.bodies[h].set_linvel(v.into(), true);
            }
        }
    }

    /// Advance one 120 Hz tick. Return player feet, velocity and support state.
    pub fn step(
        &mut self,
        world: &mut World,
        removed: &HashSet<u64>,
        velocity: Vec3,
    ) -> (Vec3, Vec3, bool) {
        self.bodies[self.player].set_linvel(velocity.to_array().into(), true);
        for binding in &mut self.bindings {
            let b = &mut self.bodies[binding.handle];
            let Some(&tf) = world.get::<Transform>(binding.entity) else {
                b.set_enabled(false);
                continue;
            };
            let enabled = !removed.contains(&binding.id);
            if enabled != b.is_enabled() {
                b.set_enabled(enabled);
            }
            if !enabled || tf == binding.last || !valid(tf) {
                continue;
            }
            if tf.scale != binding.last.scale {
                self.colliders[binding.collider].set_shape(shape(binding.body.shape, tf.scale));
            }
            if b.is_kinematic() {
                b.set_next_kinematic_position(pose(tf));
            } else {
                b.set_position(pose(tf), true);
            }
            binding.last = tf;
        }
        self.pipeline.step(
            &Vector::new(0., -19.6, 0.),
            &IntegrationParameters {
                dt: STEP,
                ..IntegrationParameters::default()
            },
            &mut self.islands,
            &mut self.broad,
            &mut self.narrow,
            &mut self.bodies,
            &mut self.colliders,
            &mut self.joints,
            &mut self.multibody,
            &mut self.ccd,
            Some(&mut self.queries),
            &(),
            &(),
        );
        for binding in &mut self.bindings {
            let b = &self.bodies[binding.handle];
            if !b.is_dynamic() || !b.is_enabled() {
                continue;
            }
            if let Some(t) = world.get_mut::<Transform>(binding.entity) {
                t.translation = Vec3::from_array((*b.translation()).into());
                let q = b.rotation().quaternion();
                t.rotation = Quat::from_xyzw(q.i, q.j, q.k, q.w);
                binding.last = *t;
            }
        }
        let grounded = self.update_events();
        let player = &self.bodies[self.player];
        (
            Vec3::from_array((*player.translation()).into()) - Vec3::Y * HALF_HEIGHT,
            Vec3::from_array((*player.linvel()).into()),
            grounded,
        )
    }

    fn update_events(&mut self) -> bool {
        self.current.clear();
        self.events.clear();
        let mut grounded = false;
        for pair in self
            .narrow
            .contact_pairs()
            .filter(|p| p.has_any_active_contact)
        {
            let a = self.colliders[pair.collider1].user_data;
            let b = self.colliders[pair.collider2].user_data;
            if a == PLAYER || b == PLAYER {
                let sign = if a == PLAYER { -1. } else { 1. };
                grounded |= pair
                    .manifolds
                    .iter()
                    .any(|m| !m.data.solver_contacts.is_empty() && m.data.normal.y * sign > 0.6);
            }
            self.current.insert((a.min(b), a.max(b), false));
        }
        for (first, second, touching) in self.narrow.intersection_pairs() {
            if touching {
                let a = self.colliders[first].user_data;
                let b = self.colliders[second].user_data;
                self.current.insert((a.min(b), a.max(b), true));
            }
        }
        for &(a, b, sensor) in self.previous.symmetric_difference(&self.current) {
            let entered = self.current.contains(&(a, b, sensor));
            for (id, other) in [(a, b), (b, a)] {
                if let Ok(receiver) = u64::try_from(id) {
                    self.events.push(Event {
                        receiver,
                        other: Target::from_data(other),
                        sensor,
                        entered,
                    });
                }
            }
        }
        self.events.sort_unstable();
        std::mem::swap(&mut self.previous, &mut self.current);
        grounded
    }
}
fn build_joints(
    world: &World,
    handles: &HashMap<u64, RigidBodyHandle>,
    bodies: &RigidBodySet,
) -> Result<ImpulseJointSet, String> {
    let mut joints = ImpulseJointSet::new();
    for (entity, j) in world.query::<Joint>() {
        let id = world
            .get::<SceneId>(entity)
            .ok_or("Joint without SceneId")?
            .0;
        let (Some(&a), Some(&b)) = (handles.get(&id), handles.get(&j.target)) else {
            return Err(format!("Missing body for joint {id} -> {}", j.target));
        };
        if a == b || !Vec3::from(j.anchor).is_finite() || !Vec3::from(j.target_anchor).is_finite() {
            return Err(format!("Invalid joint on {id}"));
        }
        let mut joint: GenericJoint = match j.kind {
            JointKind::Fixed => FixedJointBuilder::new().into(),
            JointKind::Ball => SphericalJointBuilder::new().into(),
            JointKind::HingeY => RevoluteJointBuilder::new(Vector::y_axis()).into(),
        };
        // Preserve authored relative orientation, including a rotated hinge axis.
        joint.local_frame2.rotation =
            bodies[b].rotation().inverse() * bodies[a].rotation() * joint.local_frame1.rotation;
        joint
            .set_local_anchor1(j.anchor.into())
            .set_local_anchor2(j.target_anchor.into())
            .set_contacts_enabled(false);
        joints.insert(a, b, joint, true);
    }
    Ok(joints)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dynamic() -> Body {
        Body {
            motion: Motion::Dynamic,
            ..Body::default()
        }
    }
    fn sim(world: &World) -> Simulation {
        Simulation::build(world, Vec3::new(5., 0.02, 0.), |_| None).unwrap()
    }

    #[test]
    fn falling_body_lands_and_reports_both_edges() {
        let mut world = World::default();
        let entity = world.spawn((SceneId(8), Transform::from_xyz(0., 3., 0.), dynamic()));
        let mut physics = sim(&world);
        let mut enters = 0;
        for _ in 0..180 {
            physics.step(&mut world, &HashSet::new(), Vec3::ZERO);
            enters += physics
                .events
                .iter()
                .filter(|e| e.receiver == 8 && e.entered && e.other == Target::Ground && !e.sensor)
                .count();
        }
        assert_eq!(enters, 1);
        assert!((world.get::<Transform>(entity).unwrap().translation.y - 0.5).abs() < 0.02);
        physics.set_velocity(8, [0., 5., 0.]);
        let mut exited = false;
        for _ in 0..6 {
            physics.step(&mut world, &HashSet::new(), Vec3::ZERO);
            exited |= physics.events.iter().any(|e| !e.entered && e.receiver == 8);
        }
        assert!(exited);
    }

    #[test]
    fn capsule_can_walk_through_trigger_and_stops_at_wall() {
        let mut world = World::default();
        world.spawn((
            SceneId(1),
            Transform::from_xyz(6.1, 0.9, 0.),
            Body {
                sensor: true,
                ..Body::default()
            },
        ));
        world.spawn((
            SceneId(2),
            Transform::from_xyz(8., 0.9, 0.),
            Body::default(),
        ));
        let mut physics = sim(&world);
        let mut edges = Vec::new();
        let mut feet = Vec3::ZERO;
        let mut velocity = Vec3::X * 3.;
        let mut grounded = false;
        for _ in 0..160 {
            velocity.x = 3.;
            (feet, velocity, grounded) = physics.step(&mut world, &HashSet::new(), velocity);
            for e in &physics.events {
                if e.receiver == 1 && e.other == Target::Player && e.sensor {
                    edges.push(e.entered);
                }
            }
        }
        assert_eq!(edges, [true, false]);
        assert!(
            grounded && feet.y.abs() < 0.02 && (feet.x - 7.16).abs() < 0.03,
            "{feet:?} {grounded}"
        );
        let (jump, _, _) = physics.step(&mut world, &HashSet::new(), Vec3::Y * 6.);
        assert!(jump.y > feet.y + 0.035);
    }

    #[test]
    fn ray_tracks_kinematic_rotation_scale_and_removal() {
        let mut world = World::default();
        let entity = world.spawn((
            SceneId(u64::MAX),
            Transform::from_xyz(0., 2., 0.),
            Body {
                motion: Motion::Kinematic,
                ..Body::default()
            },
        ));
        let mut physics = sim(&world);
        let query = |s: &Simulation| s.raycast(Vec3::new(0., 2., 5.), -Vec3::Z * 10., 8., None);
        assert!((query(&physics).unwrap().distance - 4.5).abs() < 0.001);
        let t = world.get_mut::<Transform>(entity).unwrap();
        t.rotation = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        t.scale.x = 4.;
        t.translation.z = 1.;
        physics.step(&mut world, &HashSet::new(), Vec3::ZERO);
        let hit = query(&physics).unwrap();
        assert_eq!(hit.target, Target::Entity(u64::MAX));
        assert!((hit.distance - 2.).abs() < 0.001);
        assert!(
            physics
                .raycast(Vec3::new(0., 2., 5.), -Vec3::Z, 8., Some(u64::MAX))
                .is_none()
        );
        physics.step(&mut world, &HashSet::from([u64::MAX]), Vec3::ZERO);
        assert!(query(&physics).is_none());
    }

    #[test]
    fn all_joint_kinds_hold_and_missing_target_is_rejected() {
        for kind in [JointKind::Fixed, JointKind::Ball, JointKind::HingeY] {
            let mut world = World::default();
            let child = world.spawn((
                SceneId(2),
                Transform::from_xyz(0., 2., 0.),
                dynamic(),
                Joint {
                    target: 1,
                    kind,
                    anchor: [0.; 3],
                    target_anchor: [0., -2., 0.],
                },
            ));
            assert!(Simulation::build(&world, Vec3::ZERO, |_| None).is_err());
            world.spawn((SceneId(1), Transform::from_xyz(0., 4., 0.), Body::default()));
            let mut physics = sim(&world);
            for _ in 0..100 {
                physics.step(&mut world, &HashSet::new(), Vec3::ZERO);
            }
            assert!((world.get::<Transform>(child).unwrap().translation.y - 2.).abs() < 0.01);
        }
    }
}
