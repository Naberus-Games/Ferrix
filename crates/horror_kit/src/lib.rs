//! Horror vertical slice and live scene runtime with no editor, GPUI or MCP dependencies.

pub mod corridor;
#[cfg(feature = "dev-overlay")]
pub mod dev_overlay;
pub mod hud;
pub mod pak_mount;
pub mod scene_play;
pub mod sim;
