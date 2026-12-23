//! Prefab save and instantiation helpers shared by the CLI, MCP server, and editor.

use ferrix_core::prelude::{
    DocumentKind, Entity, Name, Parent, SceneId, SceneRegistry, Transform, Vec3, World,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

/// Save `root_id` (and all of its hierarchy descendants) from `world` to a prefab RON file.
///
/// # Errors
/// Returns an error if `root_id` does not exist or serialization/IO fails.
pub fn save_prefab(
    registry: &SceneRegistry,
    world: &World,
    root_id: u64,
    path: &Path,
) -> Result<Vec<u64>, String> {
    let mut by_id = BTreeMap::new();
    for (e, sid) in world.query::<SceneId>() {
        by_id.insert(sid.0, e);
    }
    if !by_id.contains_key(&root_id) {
        return Err(format!("unknown scene id {root_id}"));
    }

    // Collect root + all descendants via ferrix.parent links.
    let mut included = BTreeSet::new();
    included.insert(root_id);
    loop {
        let mut added = false;
        for (&sid, &e) in &by_id {
            if !included.contains(&sid) {
                if let Some(parent) = world.get::<Parent>(e) {
                    if included.contains(&parent.0.0) {
                        included.insert(sid);
                        added = true;
                    }
                }
            }
        }
        if !added {
            break;
        }
    }

    // Copy the subset into a clean temporary world and serialize as DocumentKind::Prefab.
    let mut subset = World::new();
    for &sid in &included {
        let src = by_id[&sid];
        let dst = subset.spawn((SceneId(sid),));
        if let Some(name) = world.get::<Name>(src) {
            subset.insert(dst, name.clone());
        }
        if let Some(tf) = world.get::<Transform>(src) {
            subset.insert(dst, *tf);
        }
        let extras = registry.extras(world, src).map_err(|e| e.to_string())?;
        for (key, ron) in extras {
            // Strip parent link on the prefab root so the prefab is self-contained.
            if sid == root_id && key == "ferrix.parent" {
                continue;
            }
            registry
                .edit_extra(&mut subset, dst, &key, Some(&ron))
                .map_err(|e| e.to_string())?;
        }
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    registry
        .save(&subset, DocumentKind::Prefab, path)
        .map_err(|e| e.to_string())?;
    Ok(included.into_iter().collect())
}

/// Instantiate a prefab RON file into `world`, remapping internal `ferrix.parent` links
/// and optionally overriding the root entity's translation and name.
///
/// Returns the newly assigned `SceneId`s in ascending order (root first if single-root).
///
/// # Errors
/// Returns an error if the prefab file is missing, invalid, or violates hierarchy rules.
pub fn instantiate_prefab(
    registry: &SceneRegistry,
    world: &mut World,
    path: &Path,
    translation: Option<[f32; 3]>,
    name_override: Option<&str>,
) -> Result<Vec<u64>, String> {
    if let Some(t) = translation {
        if !t.iter().all(|v| v.is_finite()) {
            return Err("prefab translation must be finite".into());
        }
    }
    if let Some(n) = name_override {
        if n.trim().is_empty() || n.len() > 256 {
            return Err("prefab name override must be non-empty and <= 256 bytes".into());
        }
    }

    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let handles = registry
        .instantiate(world, &text)
        .map_err(|e| e.to_string())?;

    // Map old prefab local SceneId -> newly assigned SceneId.
    let mut id_map = BTreeMap::new();
    for (&local_id, &entity) in &handles {
        let new_id = world
            .get::<SceneId>(entity)
            .ok_or("instantiated prefab entity missing SceneId")?
            .0;
        id_map.insert(local_id.0, new_id);
    }

    // Remap internal Parent links and identify root entities (those without a parent in the prefab).
    let mut roots: Vec<Entity> = Vec::new();
    for &entity in handles.values() {
        if let Some(parent) = world.get::<Parent>(entity).copied() {
            if let Some(&mapped) = id_map.get(&parent.0.0) {
                world.insert(entity, Parent(SceneId(mapped)));
            } else {
                roots.push(entity);
            }
        } else {
            roots.push(entity);
        }
    }

    if let Some(t) = translation {
        let offset = Vec3::from_array(t);
        for &root in &roots {
            let mut tf = world.get::<Transform>(root).copied().unwrap_or_default();
            tf.translation = offset;
            world.insert(root, tf);
        }
    }
    if let (Some(name), Some(&first_root)) = (name_override, roots.first()) {
        world.insert(first_root, Name(name.to_owned()));
    }

    ferrix_core::hierarchy::validate_hierarchy(world).map_err(|e| e.to_string())?;
    let mut spawned: Vec<u64> = id_map.into_values().collect();
    spawned.sort_unstable();
    Ok(spawned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MeshShape, Visual};

    #[test]
    fn prefab_save_and_instantiate_remaps_children_and_preserves_components() {
        let reg = crate::registry().unwrap();
        let mut world = World::new();
        let parent = world.spawn((
            SceneId(10),
            Name("Turret".into()),
            Transform::from_xyz(1.0, 0.0, 0.0),
            Visual {
                shape: MeshShape::Cylinder,
                color: [0.8, 0.2, 0.2],
                roughness: 0.3,
                emissive: 0.0,
            },
        ));
        let _child = world.spawn((
            SceneId(11),
            Name("Barrel".into()),
            Transform::from_xyz(0.0, 1.0, 0.0),
            Parent(SceneId(10)),
        ));
        let _unrelated = world.spawn((SceneId(12), Name("Floor".into())));
        let _ = parent;

        let dir = tempfile::tempdir().unwrap();
        let prefab_path = dir.path().join("prefabs/turret.ron");
        let saved = save_prefab(&reg, &world, 10, &prefab_path).unwrap();
        assert_eq!(saved, vec![10, 11]);

        let spawned = instantiate_prefab(
            &reg,
            &mut world,
            &prefab_path,
            Some([5.0, 0.0, -3.0]),
            Some("Turret_B"),
        )
        .unwrap();
        assert_eq!(spawned, vec![13, 14]);

        let mut by_id = BTreeMap::new();
        for (e, sid) in world.query::<SceneId>() {
            by_id.insert(sid.0, e);
        }
        assert_eq!(world.get::<Name>(by_id[&13]).unwrap().0, "Turret_B");
        assert_eq!(
            world.get::<Transform>(by_id[&13]).unwrap().translation,
            Vec3::new(5.0, 0.0, -3.0)
        );
        assert_eq!(world.get::<Parent>(by_id[&14]).unwrap().0, SceneId(13));
        assert_eq!(
            world.get::<Visual>(by_id[&13]).unwrap().shape,
            MeshShape::Cylinder
        );
    }
}
