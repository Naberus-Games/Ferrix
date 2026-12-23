#![forbid(unsafe_code)]
//! Ferrix Hub core library: project scaffolding, discovery, toolchain pinning,
//! sparse asset pulling via `ferrix_storage`, GitHub CLI auth detection, and
//! Blender AI MCP Add-on installation.

pub mod auth;
pub mod blender;
pub mod export;
pub mod packaging;
pub mod plugins;
pub mod project;
pub mod updater;

pub use auth::{AuthStatus, detect_gh_auth};
pub use blender::{BlenderAddonStatus, detect_blender_addon, install_blender_addon};
pub use export::{
    CustomExport, ExportError, ExportFileEntry, ExportManifest, ExportOptions, ExportPreset,
    ExportPresetStore, ExportPreview, ExportReport, ExportTarget, cook_project, export_project,
    is_excluded_path, load_export_presets, preview_export, remove_export_preset,
    save_export_presets, upsert_export_preset,
};
pub use packaging::{
    AppleSigningConfig, CrossTargetMatrix, CrossTargetProfile, CrossTargetStatus, DebArchitecture,
    DebStagingReport, GeneratedFile, GpgSigningConfig, PackageFormat, PackageManifest,
    PackageOptions, PackageReport, PackagingError, ReleaseArtifact, ReleaseMetadata, SigningConfig,
    SigningPlan, SigningStep, SigningTool, WindowsSigningConfig, WingetManifests,
    default_cross_target_matrix, package_release, probe_cross_targets, render_cross_matrix_ron,
    render_deb_control, render_homebrew_formula, render_winget_manifests, stage_deb_layout,
    verify_signing_plan, write_homebrew_formula, write_winget_manifests,
};
pub use plugins::{
    CatalogEntry, InstalledPlugin, PluginManagerError, install_plugin, list_installed_plugins,
    remove_plugin, search_catalog,
};
pub use project::{
    CacheSummary, DEFAULT_MAIN_SCENE, DiscoveredProject, HubError, LEGACY_MAIN_SCENE,
    ProjectManifest, ProjectTemplate, create_project, delete_project, discover_projects,
    pin_engine_version, pull_project_scene, rename_project, resolve_main_scene,
    resolve_main_scene_rel, reveal_in_file_manager, set_project_icon, summarize_cache,
    verify_project_assets,
};
pub use updater::{
    ReleaseChannel, ToolchainRecord, UpdaterError, UpdaterState, load_updater_state,
    rollback_toolchain, switch_channel,
};
