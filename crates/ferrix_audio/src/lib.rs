//! Serializable audio components shared by the editor and game.
use ferrix_core::prelude::SceneRegistry;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[cfg(feature = "playback")]
mod footsteps;
#[cfg(feature = "playback")]
mod playback;
#[cfg(feature = "playback")]
pub use playback::SceneAudio;

/// Ground material acoustics used to select realistic multi-variation footstep foley.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FootstepSurface {
    Grass,
    Dirt,
    #[default]
    Stone,
    Wood,
}

impl FootstepSurface {
    #[cfg(feature = "playback")]
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Grass => 0,
            Self::Dirt => 1,
            Self::Stone => 2,
            Self::Wood => 3,
        }
    }

    /// Infer a natural [`FootstepSurface`] from an entity, collider, terrain, or mesh label.
    #[must_use]
    pub fn infer_from_label(label: &str) -> Option<Self> {
        let lower = label.to_ascii_lowercase();
        if lower.contains("grass")
            || lower.contains("meadow")
            || lower.contains("lawn")
            || lower.contains("fern")
            || lower.contains("moss")
            || lower.contains("forest")
            || lower.contains("field")
            || lower.contains("turf")
        {
            return Some(Self::Grass);
        }
        if lower.contains("dirt")
            || lower.contains("trail")
            || lower.contains("path")
            || lower.contains("mud")
            || lower.contains("soil")
            || lower.contains("earth")
            || lower.contains("gravel")
            || lower.contains("sand")
            || lower.contains("ash")
        {
            return Some(Self::Dirt);
        }
        if lower.contains("wood")
            || lower.contains("plank")
            || lower.contains("board")
            || lower.contains("deck")
            || lower.contains("cabin")
            || lower.contains("porch")
            || lower.contains("bridge")
            || lower.contains("timber")
            || lower.contains("log")
        {
            return Some(Self::Wood);
        }
        if lower.contains("stone")
            || lower.contains("rock")
            || lower.contains("boulder")
            || lower.contains("concrete")
            || lower.contains("corridor")
            || lower.contains("tile")
            || lower.contains("brick")
            || lower.contains("asphalt")
            || lower.contains("cobble")
        {
            return Some(Self::Stone);
        }
        None
    }
}

/// One voice per entity. Files are relative to the project root.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Emitter {
    pub file: PathBuf,
    pub volume_db: f32,
    pub range: f32,
    pub autoplay: bool,
    pub looping: bool,
}
impl Default for Emitter {
    fn default() -> Self {
        Self {
            file: PathBuf::new(),
            volume_db: -12.,
            range: 20.,
            autoplay: true,
            looping: false,
        }
    }
}

/// An oriented box defined by the entity transform. Mix fades inside the boundary.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReverbZone {
    pub mix: f32,
    pub fade: f32,
}
impl Default for ReverbZone {
    fn default() -> Self {
        Self {
            mix: 0.35,
            fade: 0.5,
        }
    }
}

/// Register persisted audio components.
/// # Errors
/// Returns an error for duplicate keys.
pub fn register(registry: &mut SceneRegistry) -> Result<(), String> {
    registry
        .register::<Emitter>("ferrix.audio")
        .map_err(|e| e.to_string())?;
    registry
        .register::<ReverbZone>("ferrix.reverb")
        .map_err(|e| e.to_string())
}
