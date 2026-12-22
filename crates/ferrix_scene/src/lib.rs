//! Shared authoring schema. No window or graphics device is required.
pub mod hud;
pub mod prefab;
use ferrix_core::prelude::{SceneRegistry, Vec3};
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Velocity(pub Vec3);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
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

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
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

/// Construct the authoring registry.
/// # Errors
/// Returns conflicting component registrations.
pub fn registry() -> Result<SceneRegistry, String> {
    let mut registry = SceneRegistry::default();
    ferrix_core::hierarchy::register(&mut registry).map_err(|e| e.to_string())?;
    ferrix_anim::register(&mut registry)?;
    ferrix_nav::register(&mut registry)?;
    ferrix_physics::register(&mut registry)?;
    ferrix_audio::register(&mut registry)?;
    ferrix_terrain::register(&mut registry)?;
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
