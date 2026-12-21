//! Parent-child scene hierarchy and world-space transform propagation.
use crate::{
    Entity, World,
    math::Transform,
    scene::{SceneError, SceneId, SceneRegistry},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Component key for [`Parent`] in [`SceneRegistry`].
pub const PARENT_KEY: &str = "ferrix.parent";

/// References an entity's parent by its stable [`SceneId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Parent(pub SceneId);

/// Hierarchy validation failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HierarchyError {
    #[error("entity {0:?} references missing parent {1:?}")]
    MissingParent(SceneId, SceneId),
    #[error("parent cycle detected involving entity {0:?}")]
    Cycle(SceneId),
}

/// Register the [`Parent`] component (`"ferrix.parent"`) for RON scene persistence.
///
/// # Errors
/// Returns [`SceneError`] if the key or type is already registered.
pub fn register(registry: &mut SceneRegistry) -> Result<(), SceneError> {
    registry.register::<Parent>(PARENT_KEY)
}

/// Build a map from stable [`SceneId`] to live [`Entity`].
#[must_use]
pub fn id_map(world: &World) -> BTreeMap<SceneId, Entity> {
    world
        .query::<SceneId>()
        .map(|(entity, &id)| (id, entity))
        .collect()
}

/// Validate that every [`Parent`] references an existing entity and forms no cycles.
///
/// # Errors
/// Returns [`HierarchyError::MissingParent`] or [`HierarchyError::Cycle`].
pub fn validate_hierarchy(world: &World) -> Result<(), HierarchyError> {
    let by_id = id_map(world);
    for (entity, parent) in world.query::<Parent>() {
        let Some(&child_id) = world.get::<SceneId>(entity) else {
            continue;
        };
        if !by_id.contains_key(&parent.0) {
            return Err(HierarchyError::MissingParent(child_id, parent.0));
        }
        let mut cursor = Some(parent.0);
        let mut visited = BTreeSet::new();
        visited.insert(child_id);
        while let Some(pid) = cursor {
            if !visited.insert(pid) {
                return Err(HierarchyError::Cycle(child_id));
            }
            cursor = by_id
                .get(&pid)
                .and_then(|&pe| world.get::<Parent>(pe))
                .map(|p| p.0);
        }
    }
    Ok(())
}

/// Return `true` if setting `child`'s parent to `new_parent` would introduce a cycle.
#[must_use]
pub fn would_create_cycle(world: &World, child: SceneId, new_parent: SceneId) -> bool {
    if child == new_parent {
        return true;
    }
    let by_id = id_map(world);
    let mut cursor = Some(new_parent);
    let mut visited = BTreeSet::new();
    visited.insert(child);
    while let Some(id) = cursor {
        if !visited.insert(id) {
            return true;
        }
        cursor = by_id
            .get(&id)
            .and_then(|&entity| world.get::<Parent>(entity))
            .map(|p| p.0);
    }
    false
}

/// Reparent `child_entity` to `new_parent` (or root when `None`), preserving its world transform.
/// Returns `false` if the reparenting would create a cycle or `child_entity` lacks a `SceneId`.
pub fn set_parent_preserving_world(
    world: &mut World,
    child_entity: Entity,
    new_parent: Option<SceneId>,
) -> bool {
    let Some(&child_id) = world.get::<SceneId>(child_entity) else {
        return false;
    };
    if let Some(pid) = new_parent {
        if would_create_cycle(world, child_id, pid) {
            return false;
        }
        if !world.query::<SceneId>().any(|(_, &id)| id == pid) {
            return false;
        }
    }
    let world_map = propagate_transforms(world);
    let current_world = world_map
        .get(&child_entity)
        .copied()
        .or_else(|| world.get::<Transform>(child_entity).copied());

    if let Some(pid) = new_parent {
        world.insert(child_entity, Parent(pid));
        if let Some(cw) = current_world {
            let parent_entity = world
                .query::<SceneId>()
                .find(|(_, id)| **id == pid)
                .map(|(e, _)| e);
            let parent_world = parent_entity
                .and_then(|pe| world_map.get(&pe).copied())
                .unwrap_or(Transform::IDENTITY);
            world.insert(child_entity, Transform::local_from_world(parent_world, cw));
        }
    } else {
        world.remove::<Parent>(child_entity);
        if let Some(cw) = current_world {
            world.insert(child_entity, cw);
        }
    }
    true
}

/// Propagate local [`Transform`] components through [`Parent`] links into world space.
///
/// Entities with missing parents or cycles fall back cleanly to treating the broken link as root.
#[must_use]
pub fn propagate_transforms(world: &World) -> HashMap<Entity, Transform> {
    let by_id = id_map(world);
    let mut resolved: HashMap<Entity, Transform> = HashMap::new();
    let entities: Vec<Entity> = world.query::<Transform>().map(|(e, _)| e).collect();
    let mut stack = Vec::new();
    let mut active = Vec::new();

    for start in entities {
        if resolved.contains_key(&start) {
            continue;
        }
        stack.clear();
        active.clear();
        let mut cursor = start;
        loop {
            if resolved.contains_key(&cursor) {
                break;
            }
            if active.contains(&cursor) {
                // Break cycle gracefully.
                break;
            }
            active.push(cursor);
            stack.push(cursor);
            let next = world
                .get::<Parent>(cursor)
                .and_then(|p| by_id.get(&p.0).copied())
                .filter(|&pe| world.get::<Transform>(pe).is_some());
            match next {
                Some(pe) => cursor = pe,
                None => break,
            }
        }
        while let Some(entity) = stack.pop() {
            let local = world
                .get::<Transform>(entity)
                .copied()
                .unwrap_or(Transform::IDENTITY);
            let parent_world = world
                .get::<Parent>(entity)
                .and_then(|p| by_id.get(&p.0).copied())
                .and_then(|pe| resolved.get(&pe).copied());
            let world_tf = match parent_world {
                Some(pw) => pw.mul_transform(local),
                None => local,
            };
            resolved.insert(entity, world_tf);
        }
    }
    resolved
}

fn visit_tree(
    id: SceneId,
    depth: usize,
    by_id: &BTreeMap<SceneId, Entity>,
    children: &BTreeMap<Option<SceneId>, Vec<SceneId>>,
    visited: &mut BTreeSet<SceneId>,
    out: &mut Vec<(Entity, usize)>,
) {
    if !visited.insert(id) {
        return;
    }
    if let Some(&entity) = by_id.get(&id) {
        out.push((entity, depth));
    }
    if let Some(kids) = children.get(&Some(id)) {
        for &kid in kids {
            visit_tree(kid, depth + 1, by_id, children, visited, out);
        }
    }
}

/// Return persistent entities in deterministic depth-first hierarchy order with nesting depth.
#[must_use]
pub fn hierarchy_tree(world: &World) -> Vec<(Entity, usize)> {
    let by_id = id_map(world);
    let mut children: BTreeMap<Option<SceneId>, Vec<SceneId>> = BTreeMap::new();
    for (&id, &entity) in &by_id {
        let parent_id = world
            .get::<Parent>(entity)
            .map(|p| p.0)
            .filter(|pid| *pid != id && by_id.contains_key(pid));
        children.entry(parent_id).or_default().push(id);
    }

    let mut out = Vec::with_capacity(by_id.len());
    let mut visited = BTreeSet::new();

    if let Some(roots) = children.get(&None) {
        for &root in roots {
            visit_tree(root, 0, &by_id, &children, &mut visited, &mut out);
        }
    }
    // Include any entities trapped in a cycle so nothing disappears from the tree.
    for &id in by_id.keys() {
        if !visited.contains(&id) {
            visit_tree(id, 0, &by_id, &children, &mut visited, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{Quat, Vec3};
    use crate::scene::DocumentKind;
    use std::f32::consts::FRAC_PI_2;

    #[test]
    fn parent_child_transform_propagation_and_reparent() {
        let mut world = World::new();
        let parent = world.spawn((
            SceneId(1),
            Transform {
                translation: Vec3::new(10.0, 0.0, 0.0),
                rotation: Quat::from_rotation_y(FRAC_PI_2),
                scale: Vec3::splat(2.0),
            },
        ));
        let child = world.spawn((
            SceneId(2),
            Parent(SceneId(1)),
            Transform::from_xyz(1.0, 0.0, 0.0),
        ));
        let grandchild = world.spawn((
            SceneId(3),
            Parent(SceneId(2)),
            Transform::from_xyz(0.0, 1.0, 0.0),
        ));

        assert_eq!(validate_hierarchy(&world), Ok(()));
        let propagated = propagate_transforms(&world);
        let cw = propagated[&child];
        // Parent rotated +90 deg around Y maps +X to -Z, scaled by 2 -> (10, 0, -2)
        assert!((cw.translation - Vec3::new(10.0, 0.0, -2.0)).length() < 1e-4);
        assert!((cw.scale - Vec3::splat(2.0)).length() < 1e-4);

        let gw = propagated[&grandchild];
        assert!((gw.translation - Vec3::new(10.0, 2.0, -2.0)).length() < 1e-4);

        // Tree order is parent (0) -> child (1) -> grandchild (2).
        assert_eq!(
            hierarchy_tree(&world),
            vec![(parent, 0), (child, 1), (grandchild, 2)]
        );

        // Cycle prevention.
        assert!(would_create_cycle(&world, SceneId(1), SceneId(3)));
        assert!(!set_parent_preserving_world(
            &mut world,
            parent,
            Some(SceneId(3))
        ));

        // Reparent grandchild to root, preserving world transform.
        assert!(set_parent_preserving_world(&mut world, grandchild, None));
        let after = propagate_transforms(&world)[&grandchild];
        assert!((after.translation - gw.translation).length() < 1e-4);
        assert!(world.get::<Parent>(grandchild).is_none());
    }

    #[test]
    fn parent_component_ron_round_trip() {
        let mut reg = SceneRegistry::default();
        register(&mut reg).unwrap();
        let mut world = World::new();
        world.spawn((SceneId(1), Transform::IDENTITY));
        world.spawn((
            SceneId(2),
            Parent(SceneId(1)),
            Transform::from_xyz(1.0, 2.0, 3.0),
        ));

        let ron1 = reg.to_ron(&world, DocumentKind::Scene).unwrap();
        let loaded = reg.from_ron(&ron1).unwrap();
        let ron2 = reg.to_ron(&loaded, DocumentKind::Scene).unwrap();
        assert_eq!(ron1, ron2);
    }
}
