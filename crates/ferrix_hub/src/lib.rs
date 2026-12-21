//! Ferrix Hub core library: project scaffolding, discovery, toolchain pinning,
//! sparse asset pulling via `ferrix_storage`, GitHub CLI auth detection, and
//! Blender AI MCP Add-on installation.

pub mod auth;
pub mod blender;
pub mod export;
pub mod project;

pub use auth::{AuthStatus, detect_gh_auth};
pub use blender::{BlenderAddonStatus, detect_blender_addon, install_blender_addon};
pub use export::{
    ExportError, ExportFileEntry, ExportManifest, ExportOptions, ExportReport, ExportTarget,
    export_project, is_excluded_path,
};
pub use project::{
    CacheSummary, DiscoveredProject, HubError, ProjectManifest, ProjectTemplate, create_project,
    delete_project, discover_projects, pin_engine_version, pull_project_scene, rename_project,
    reveal_in_file_manager, summarize_cache, verify_project_assets,
};
