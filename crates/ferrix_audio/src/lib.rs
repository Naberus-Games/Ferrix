//! Serializable audio components shared by the editor and game.
use ferrix_core::prelude::SceneRegistry;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[cfg(feature = "playback")]
mod playback;
#[cfg(feature = "playback")]
pub use playback::SceneAudio;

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
