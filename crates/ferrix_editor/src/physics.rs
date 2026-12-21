//! Window-independent edits for the physics inspector.
use crate::{Scene, SceneId, Transform};
use ferrix_core::Entity;
use ferrix_physics::{Body, Joint, JointKind, Motion, Shape};

#[derive(Clone, Copy)]
pub enum Action {
    Motion,
    Shape,
    Sensor,
    Target,
    Kind,
}

impl Scene {
    pub fn detach_joints(&mut self, id: Entity) {
        let Some(&SceneId(target)) = self.world.get::<SceneId>(id) else {
            return;
        };
        let incoming: Vec<_> = self
            .world
            .query::<Joint>()
            .filter_map(|(e, j)| (j.target == target).then_some(e))
            .collect();
        for e in incoming {
            self.world.remove::<Joint>(e);
        }
        self.world.remove::<Joint>(id);
    }

    pub fn edit_physics(&mut self, id: Entity, action: Action) -> Result<(), &'static str> {
        let mut body = self.world.get::<Body>(id).copied().unwrap_or_default();
        match action {
            Action::Motion => {
                body.motion = match self.world.get::<Body>(id).map(|b| b.motion) {
                    None => Motion::Fixed,
                    Some(Motion::Fixed) => Motion::Dynamic,
                    Some(Motion::Dynamic) => Motion::Kinematic,
                    Some(Motion::Kinematic) => {
                        self.detach_joints(id);
                        Motion::Disabled
                    }
                    Some(Motion::Disabled) => {
                        self.world.remove::<Body>(id);
                        return Ok(());
                    }
                };
            }
            Action::Shape => {
                body.shape = match body.shape {
                    Shape::Box => Shape::Sphere,
                    Shape::Sphere => Shape::Capsule,
                    Shape::Capsule => Shape::Cylinder,
                    Shape::Cylinder => Shape::Plane,
                    Shape::Plane => Shape::Box,
                }
            }
            Action::Sensor => body.sensor = !body.sensor,
            Action::Target => {
                let old = self.world.get::<Joint>(id).copied();
                let next = self
                    .world
                    .query::<Body>()
                    .filter_map(|(e, b)| {
                        if e == id || b.motion == Motion::Disabled {
                            return None;
                        }
                        let target = self.world.get::<SceneId>(e)?.0;
                        if old.is_some_and(|j| j.target >= target) {
                            return None;
                        }
                        Some((target, *self.world.get::<Transform>(e)?))
                    })
                    .min_by_key(|(target, _)| *target);
                if let Some((target, other)) = next {
                    let source = self
                        .world
                        .get::<Transform>(id)
                        .ok_or("Add a Transform first")?;
                    let pivot = (source.translation + other.translation) * 0.5;
                    self.world.insert(
                        id,
                        Joint {
                            kind: old.map_or(JointKind::Ball, |j| j.kind),
                            target,
                            anchor: (source.rotation.inverse() * (pivot - source.translation))
                                .to_array(),
                            target_anchor: (other.rotation.inverse() * (pivot - other.translation))
                                .to_array(),
                        },
                    );
                } else if old.is_some() {
                    self.world.remove::<Joint>(id);
                } else {
                    return Err("Add a physics body to another entity first");
                }
                return Ok(());
            }
            Action::Kind => {
                if let Some(j) = self.world.get_mut::<Joint>(id) {
                    j.kind = match j.kind {
                        JointKind::Ball => JointKind::HingeY,
                        JointKind::HingeY => JointKind::Fixed,
                        JointKind::Fixed => JointKind::Ball,
                    };
                }
                return Ok(());
            }
        }
        self.world.insert(id, body);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authored_physics_round_trips() {
        let registry = Scene::registry().unwrap();
        let world = registry
            .from_ron(include_str!(
                "../../../examples/physics/.ferrix/sandbox.ron"
            ))
            .unwrap();
        let save = |world: &ferrix_core::World| {
            registry
                .to_ron(world, ferrix_core::prelude::DocumentKind::Scene)
                .unwrap()
        };
        let text = save(&world);
        let loaded = registry.from_ron(&text).unwrap();
        assert_eq!(save(&loaded), text);
        assert_eq!(loaded.query::<Body>().count(), 5);
        assert_eq!(loaded.query::<ferrix_audio::Emitter>().count(), 2);
        assert_eq!(loaded.query::<ferrix_audio::ReverbZone>().count(), 1);
        assert_eq!(loaded.query::<Joint>().next().unwrap().1.target, 4);
    }

    #[test]
    fn joint_target_is_stable_and_detached_when_disabled() {
        let mut scene = Scene::load().unwrap();
        let cube = scene.cube.unwrap();
        let other = scene
            .world
            .spawn((SceneId(90), Transform::IDENTITY, Body::default()));
        scene.edit_physics(cube, Action::Motion).unwrap();
        scene.edit_physics(cube, Action::Motion).unwrap();
        scene.edit_physics(cube, Action::Target).unwrap();
        assert_eq!(scene.world.get::<Joint>(cube).unwrap().target, 90);
        for _ in 0..3 {
            scene.edit_physics(other, Action::Motion).unwrap();
        }
        assert!(scene.world.get::<Joint>(cube).is_none());
    }
}
