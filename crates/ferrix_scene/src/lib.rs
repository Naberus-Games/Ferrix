//! Shared authoring schema. No window or graphics device is required.
pub mod hud;
pub mod markers;
pub mod net;
pub mod overrides;
pub mod prefab;
pub mod schemas;
use ferrix_core::prelude::{SceneRegistry, Vec3};
pub use markers::{
    AudioEmitter, AudioMarker, ColliderShape, CollisionProxy, LightClass, NavMarker, NavMarkerKind,
    PackId, QualityTier, SpawnPoint, TimelineState, TriggerVolume, is_non_visual_marker,
};
pub use overrides::{
    EntityOverride, EnvironmentOverrides, SceneOverrides, apply_overrides,
    load_world_with_overrides, overrides_path_for_scene,
};
use schemars::JsonSchema;
pub use schemas::{
    SCHEMA_FILES, SaveFileSchema, TestFlags, generate_all_schemas, load_test_flags,
    write_all_schemas,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Velocity(pub Vec3);

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize, JsonSchema,
)]
pub enum MeshShape {
    #[default]
    Box,
    Plane,
    Cylinder,
    Sphere,
}

impl MeshShape {
    pub const ALL: [Self; 4] = [Self::Box, Self::Plane, Self::Cylinder, Self::Sphere];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Box => "Box",
            Self::Plane => "Plane",
            Self::Cylinder => "Cylinder",
            Self::Sphere => "Sphere",
        }
    }

    #[must_use]
    pub const fn to_primitive(self) -> ferrix_render::scene::PrimitiveShape {
        match self {
            Self::Box => ferrix_render::scene::PrimitiveShape::Box,
            Self::Plane => ferrix_render::scene::PrimitiveShape::Plane,
            Self::Cylinder => ferrix_render::scene::PrimitiveShape::Cylinder,
            Self::Sphere => ferrix_render::scene::PrimitiveShape::Sphere,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, JsonSchema)]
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

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct PointLight {
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
}

impl Default for PointLight {
    fn default() -> Self {
        Self {
            color: [1.0, 0.90, 0.78],
            intensity: 3.5,
            range: 12.0,
        }
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize, JsonSchema,
)]
pub enum ScriptKind {
    #[default]
    Spin,
    Bob,
    Flicker,
    Patrol,
    Pickup,
    Custom,
}

impl ScriptKind {
    pub const ALL: [Self; 6] = [
        Self::Spin,
        Self::Bob,
        Self::Flicker,
        Self::Patrol,
        Self::Pickup,
        Self::Custom,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Spin => "Spin",
            Self::Bob => "Bob",
            Self::Flicker => "Flicker",
            Self::Patrol => "Patrol",
            Self::Pickup => "Pickup",
            Self::Custom => "Custom",
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct Script {
    pub kind: ScriptKind,
    pub speed: f32,
    pub amplitude: f32,
    pub file: String,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            kind: ScriptKind::Spin,
            speed: 45.0,
            amplitude: 0.25,
            file: String::new(),
        }
    }
}

/// Per-entity `.mat.ron` material slot bindings persisted as `"ferrix.material"`.
///
/// Slot `0` (`primary`) drives the entity's default surface shader, while optional
/// indexed overrides in `slots` target multi-part meshes (`1`, `2`, …).
#[derive(
    Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize, JsonSchema,
)]
pub struct MaterialSlots {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub slots: BTreeMap<u32, String>,
}

impl MaterialSlots {
    #[must_use]
    pub fn from_primary(path: impl Into<String>) -> Self {
        Self {
            primary: Some(path.into()),
            slots: BTreeMap::new(),
        }
    }

    pub fn set_slot(&mut self, slot: u32, path: impl Into<String>) {
        let val = path.into();
        if slot == 0 {
            self.primary = (!val.trim().is_empty()).then_some(val);
        } else if val.trim().is_empty() {
            self.slots.remove(&slot);
        } else {
            self.slots.insert(slot, val);
        }
    }

    pub fn clear_slot(&mut self, slot: u32) {
        if slot == 0 {
            self.primary = None;
        } else {
            self.slots.remove(&slot);
        }
    }

    #[must_use]
    pub fn slot(&self, slot: u32) -> Option<&str> {
        if slot == 0 {
            self.primary.as_deref()
        } else {
            self.slots
                .get(&slot)
                .map(String::as_str)
                .or(self.primary.as_deref())
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.primary.is_none() && self.slots.is_empty()
    }

    /// Resolve a project-relative material path safely against `project_root`.
    #[must_use]
    pub fn resolve_slot(&self, project_root: &Path, slot: u32) -> Option<PathBuf> {
        let rel = self.slot(slot)?.trim();
        if rel.is_empty() {
            return None;
        }
        let path = Path::new(rel);
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
        if path.components().all(|c| {
            matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        }) {
            Some(project_root.join(path))
        } else {
            None
        }
    }
}

/// Construct the authoring registry.
/// # Errors
/// Returns conflicting component registrations.
pub fn registry() -> Result<SceneRegistry, String> {
    let mut registry = SceneRegistry::default();
    ferrix_core::hierarchy::register(&mut registry).map_err(|e| e.to_string())?;
    ferrix_anim::register(&mut registry)?;
    ferrix_nav::register(&mut registry)?;
    net::register(&mut registry)?;
    ferrix_physics::register(&mut registry)?;
    ferrix_audio::register(&mut registry)?;
    ferrix_terrain::register(&mut registry)?;
    markers::register(&mut registry)?;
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
    Ok(registry)
}

/// Validate and stage both HUD representations before replacing either file.
/// # Errors
/// Returns validation, encoding or filesystem errors.
pub fn save_hud(
    dir: &std::path::Path,
    tree: &ferrix_ui::UiTree,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::{fs, io::Write};
    if tree.version != ferrix_ui::UiTree::VERSION {
        return Err("unsupported HUD version".into());
    }
    let ron = tree.to_ron()?;
    let json = serde_json::to_string_pretty(tree)?;
    fs::create_dir_all(dir)?;
    let stage = |bytes: &[u8]| -> std::io::Result<tempfile::NamedTempFile> {
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(bytes)?;
        Ok(temp)
    };
    let runtime = dir.join("hud.ron");
    let mirror = dir.join("hud.json");
    let previous = if mirror.try_exists()? {
        Some(stage(&fs::read(&mirror)?)?)
    } else {
        None
    };
    let staged = stage(ron.as_bytes())?;
    stage(json.as_bytes())?.persist(&mirror)?;
    if let Err(err) = staged.persist(runtime) {
        if let Some(old) = previous {
            old.persist(mirror)?;
        } else {
            fs::remove_file(mirror)?;
        }
        return Err(err.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrix_core::prelude::{DocumentKind, Name, SceneId, Transform, World};

    #[test]
    fn material_slots_roundtrip_in_scene_ron() {
        let reg = registry().unwrap();
        let mut world = World::new();
        let mut slots = MaterialSlots::from_primary("assets/materials/brick.mat.ron");
        slots.set_slot(1, "assets/materials/chrome.mat.ron");
        world.spawn((
            SceneId(10),
            Name("Pillar".into()),
            Transform::IDENTITY,
            slots.clone(),
        ));

        let ron_text = reg.to_ron(&world, DocumentKind::Scene).unwrap();
        assert!(ron_text.contains("ferrix.material"));
        assert!(ron_text.contains("assets/materials/brick.mat.ron"));
        assert!(ron_text.contains("assets/materials/chrome.mat.ron"));

        let loaded = reg.from_ron(&ron_text).unwrap();
        let (_, loaded_slots) = loaded.query::<MaterialSlots>().next().unwrap();
        assert_eq!(loaded_slots, &slots);
        assert_eq!(loaded_slots.slot(0), Some("assets/materials/brick.mat.ron"));
        assert_eq!(
            loaded_slots.slot(1),
            Some("assets/materials/chrome.mat.ron")
        );
        assert_eq!(loaded_slots.slot(2), Some("assets/materials/brick.mat.ron"));
    }
}
