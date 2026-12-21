//! Shared scene definitions. Only simulation hosts need the Rapier solver.
use ferrix_core::prelude::SceneRegistry;
use serde::{Deserialize, Serialize};

#[cfg(feature = "simulation")]
mod simulation;
#[cfg(feature = "simulation")]
pub use simulation::*;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Motion {
    #[default]
    Fixed,
    Dynamic,
    Kinematic,
    Disabled,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shape {
    #[default]
    Box,
    Sphere,
    Capsule,
    Cylinder,
    Plane,
}

/// Dimensions come from the absolute entity scale in metres.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Body {
    pub motion: Motion,
    pub shape: Shape,
    pub sensor: bool,
    pub density: f32,
    pub friction: f32,
    pub restitution: f32,
    pub velocity: [f32; 3],
}
impl Default for Body {
    fn default() -> Self {
        Self {
            motion: Motion::Fixed,
            shape: Shape::Box,
            sensor: false,
            density: 1.,
            friction: 0.5,
            restitution: 0.,
            velocity: [0.; 3],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JointKind {
    Fixed,
    Ball,
    HingeY,
}

/// One outgoing joint, with anchors in each body's local metre coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Joint {
    pub target: u64,
    pub kind: JointKind,
    #[serde(default)]
    pub anchor: [f32; 3],
    #[serde(default)]
    pub target_anchor: [f32; 3],
}

/// Register the same stable keys in authoring and simulation hosts.
/// # Errors
/// Returns the registry error on a conflicting key.
pub fn register(registry: &mut SceneRegistry) -> Result<(), String> {
    registry
        .register::<Body>("ferrix.body")
        .map_err(|e| e.to_string())?;
    registry
        .register::<Joint>("ferrix.joint")
        .map_err(|e| e.to_string())
}
